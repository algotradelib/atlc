#pragma once

#include "./expr.hpp"

#include <algotradelib/analytics>
#include <algotradelib/strategy>

#include <algorithm>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <optional>
#include <stdexcept>
#include <string>
#include <utility>

/**
 * @file
 * @brief The target rule and how targets and orders are priced: `Target`, `PricingRefusals` and `OrderPricing`.
 */

namespace atls {
namespace ops {

/**
 * @brief What a handler states this bar: the last defined target, as whole shares truncated toward zero.
 *   An undefined, infinite or larger than 1e12 value states nothing.
 */
class Target {
public:
  /** @brief The largest number of shares a target may state. */
  static constexpr double MAX_SHARES = 1e12;

  /**
   * @brief States a real-valued target.
   * @param value The shares.
   */
  void state(double value) {
    if (std::isfinite(value) && std::fabs(value) <= MAX_SHARES) {
      stated_ = true;
      shares_ = static_cast<std::int64_t>(std::trunc(value));
    }
  }

  /**
   * @brief States a whole number of shares.
   * @param value The shares.
   */
  void state(std::int64_t value) {
    if (value <= static_cast<std::int64_t>(MAX_SHARES) && value >= -static_cast<std::int64_t>(MAX_SHARES)) {
      stated_ = true;
      shares_ = value;
    }
  }

  /** @brief Whether anything was stated. */
  bool stated() const {
    return stated_;
  }
  /** @brief The shares stated. */
  std::int64_t shares() const {
    return shares_;
  }

private:
  bool stated_{false};
  std::int64_t shares_{0};
};

/** @brief How many targets and orders were not submitted for want of a limit price, by reason. */
struct PricingRefusals {
  /** @brief The price of the event that ran the handler was missing or not positive. */
  std::size_t no_basis_price_{0};
  /** @brief The instrument had no reference data, or its price grid is unknown. */
  std::size_t no_price_grid_{0};
  /** @brief The limit was undefined, or its arithmetic or rounding onto the grid did not fit a decimal. */
  std::size_t price_not_representable_{0};
  /** @brief The limit, before or after rounding onto the grid, was not positive. */
  std::size_t price_not_positive_{0};
  /** @brief The net position, summed over every holding row, did not fit a decimal. */
  std::size_t net_not_representable_{0};

  /**
   * @brief Every refusal.
   * @return The sum of the counts.
   */
  std::size_t total() const {
    return no_basis_price_ + no_price_grid_ + price_not_representable_ + price_not_positive_ + net_not_representable_;
  }
};

/**
 * @brief How a stated target becomes an order: a market order (the default), or a limit priced from the price of the
 *   event that ran the handler.
 *
 * The limit is `basis × (1 + offset)` for a buy and `basis × (1 − offset)` for a sell, computed exactly, then put on
 * the instrument's tick grid on the safe side (`Price::rounded`: a buy down, a sell up). The side compares the target
 * with the net position summed over every holding row. A target equal to the position is submitted without a limit,
 * so that the runner still cancels unwanted working orders. A target that cannot be priced is not submitted and is
 * counted by reason (`refusals()`): a requested limit never becomes a market order.
 * An order of `buy` or `sell` is priced the same way, by its own side, or at the program's own limit.
 */
class OrderPricing {
public:
  /** @brief The decimal places of a program's own limit where the instrument has no price grid. */
  static constexpr std::uint8_t FREE_PRICE_SCALE = 8;

  /**
   * @brief Sets the pricing.
   * @param type `OrderType::MARKET` or `OrderType::LIMIT`.
   * @param offset The limit's offset, at least 0 and below 0.3; 0 with `MARKET`.
   * @throws std::invalid_argument For another type, an offset outside its range, an offset with `MARKET`, or an
   *   offset whose `1 ± offset` does not fit a decimal.
   */
  void set(atl::OrderType type, const atl::Decimal64& offset) {
    if (type != atl::OrderType::MARKET && type != atl::OrderType::LIMIT) {
      throw std::invalid_argument("order pricing: the order type is market or limit");
    }
    if (!atl::strategy::OffsetPricing::in_range(offset)) {
      throw std::invalid_argument("order pricing: the offset is at least 0 and below 0.3, not " + offset.str());
    }
    if (type == atl::OrderType::MARKET && offset.coefficient() != 0) {
      throw std::invalid_argument("order pricing: an offset prices a limit, not a market order");
    }
    const auto pricing = atl::strategy::OffsetPricing::of(offset);
    if (!pricing) {
      throw std::invalid_argument(
        "order pricing: 1 plus or minus the offset " + offset.str() + " does not fit a decimal"
      );
    }
    limit_ = type == atl::OrderType::LIMIT;
    pricing_ = *pricing;
  }

  /**
   * @brief Whether targets are priced as limits.
   * @return `true` after `set` with `OrderType::LIMIT`.
   */
  bool limit() const {
    return limit_;
  }

  /**
   * @brief Prices a target as a limit, reading the net position.
   * @param ctx The runner's context: its portfolio and the instrument's reference data.
   * @param order The target; its `limit_` is set when it is priced.
   * @param basis The price of the event that ran the handler.
   * @return Whether to submit the target; `false` after counting a refusal.
   */
  template <class Ctx>
  bool price(Ctx& ctx, atl::strategy::TargetPosition& order, const atl::Decimal64& basis) {
    const auto net = ctx.portfolio().net_quantity_of(order.instrument_);
    if (!net) {
      ++refusals_.net_not_representable_;
      return false;
    }
    return price(ctx, order, basis, *net);
  }

  /**
   * @brief Prices a target as a limit, against a net position the handler already read.
   * @param ctx The runner's context: the instrument's reference data.
   * @param order The target; its `limit_` is set when it is priced.
   * @param basis The price of the event that ran the handler.
   * @param net The net position, summed over every holding row.
   * @return Whether to submit the target; `false` after counting a refusal.
   */
  template <class Ctx>
  bool price(Ctx& ctx, atl::strategy::TargetPosition& order, const atl::Decimal64& basis, const atl::Decimal64& net) {
    const auto side = atl::strategy::OffsetPricing::side_of(net, order.target_quantity_);
    if (!side) {
      return true;
    }
    order.limit_ = limit_from(ctx, order.instrument_, *side, basis);
    return order.limit_.has_value();
  }

  /**
   * @brief Submits an order priced as targets are, unless its quantity is below one share or its limit is refused.
   * @param ctx The runner's context.
   * @param instrument The instrument.
   * @param side Buy or sell.
   * @param quantity The shares, a `double` or a `std::int64_t`, truncated as a target's.
   * @param basis The price of the event that ran the handler.
   * @param tag The order's tag.
   */
  template <class Ctx, class Quantity>
  void submit(
    Ctx& ctx, const atl::InstrumentId& instrument, atl::OrderSide side, Quantity quantity, const atl::Decimal64& basis,
    const std::string& tag
  ) {
    const auto size = size_of(quantity);
    if (!size) {
      return;
    }
    if (!limit_) {
      ctx.submit(atl::strategy::OrderIntent::market(instrument, side, *size).with_tag(tag));
    } else if (auto limit = limit_from(ctx, instrument, side, basis)) {
      ctx.submit(atl::strategy::OrderIntent::limit(instrument, side, *size, std::move(*limit)).with_tag(tag));
    }
  }

  /**
   * @brief Submits an order at the program's own limit, unless its quantity is below one share or the limit is refused.
   * @param ctx The runner's context.
   * @param instrument The instrument.
   * @param side Buy or sell.
   * @param quantity The shares, a `double` or a `std::int64_t`, truncated as a target's.
   * @param limit The limit, put on the tick grid with a buy rounded down and a sell up.
   * @param tag The order's tag.
   */
  template <class Ctx, class Quantity>
  void submit_at(
    Ctx& ctx, const atl::InstrumentId& instrument, atl::OrderSide side, Quantity quantity, double limit,
    const std::string& tag
  ) {
    const auto size = size_of(quantity);
    if (!size) {
      return;
    }
    if (auto price = limit_at(ctx, instrument, side, limit)) {
      ctx.submit(atl::strategy::OrderIntent::limit(instrument, side, *size, std::move(*price)).with_tag(tag));
    }
  }

  /**
   * @brief The targets and orders not submitted, by reason, since the strategy was made.
   * @return The counts.
   */
  const PricingRefusals& refusals() const {
    return refusals_;
  }

private:
  using Price = atl::strategy::Price;

  // Whole shares, or nothing below one.
  template <class Quantity>
  static std::optional<atl::strategy::SizeSpec> size_of(Quantity quantity) {
    Target shares;
    shares.state(quantity);
    if (shares.shares() <= 0) {
      return std::nullopt;
    }
    return atl::strategy::SizeSpec::quantity(atl::Decimal64(shares.shares(), 0));
  }

  // The decimal places that hold every tick and band of a grid.
  static std::uint8_t scale_of(const atl::PriceRule& rule) {
    if (rule.bands_.empty()) {
      return FREE_PRICE_SCALE;
    }
    std::uint8_t scale = 0;
    for (const auto& band : rule.bands_) {
      scale = std::max(scale, atl::decimal_normalized(band.from_).scale());
      scale = std::max(scale, atl::decimal_normalized(band.tick_).scale());
    }
    return scale;
  }

  // The run's limit: the basis and the offset.
  template <class Ctx>
  std::optional<Price> limit_from(
    Ctx& ctx, const atl::InstrumentId& id, atl::OrderSide side, const atl::Decimal64& basis
  ) {
    decltype(ctx.instrument(id)) instrument{};
    if (basis.coefficient() > 0) {
      instrument = ctx.instrument(id);
    }
    atl::strategy::PricingRefusal refusal{};
    auto limit = pricing_.limit(side, basis, instrument ? &instrument->price_rule_ : nullptr, refusal);
    switch (refusal) {
      case atl::strategy::PricingRefusal::NONE:
        break;
      case atl::strategy::PricingRefusal::NO_BASIS_PRICE:
        ++refusals_.no_basis_price_;
        break;
      case atl::strategy::PricingRefusal::NO_PRICE_GRID:
        ++refusals_.no_price_grid_;
        break;
      case atl::strategy::PricingRefusal::NOT_REPRESENTABLE:
        ++refusals_.price_not_representable_;
        break;
      case atl::strategy::PricingRefusal::NOT_POSITIVE:
        ++refusals_.price_not_positive_;
        break;
    }
    return limit;
  }

  // The program's limit.
  template <class Ctx>
  std::optional<Price> limit_at(Ctx& ctx, const atl::InstrumentId& id, atl::OrderSide side, double limit) {
    if (!std::isfinite(limit)) {
      ++refusals_.price_not_representable_;
      return std::nullopt;
    }
    if (limit <= 0) {
      ++refusals_.price_not_positive_;
      return std::nullopt;
    }
    return on_grid(ctx, id, [&](const atl::PriceRule& rule) {
      const auto wanted = atl::analytics::round_scalar_to_tick(limit, rule, side, scale_of(rule));
      return wanted ? Price::checked(atl::decimal_normalized(*wanted), rule) : std::nullopt;
    });
  }

  // `round` on the instrument's grid, or nothing after counting why there is no positive price.
  template <class Ctx, class Round>
  std::optional<Price> on_grid(Ctx& ctx, const atl::InstrumentId& id, const Round& round) {
    const auto instrument = ctx.instrument(id);
    if (!instrument || !instrument->price_rule_.grid_known()) {
      ++refusals_.no_price_grid_;
      return std::nullopt;
    }
    std::optional<Price> limit = round(instrument->price_rule_);
    if (!limit) {
      ++refusals_.price_not_representable_;
      return std::nullopt;
    }
    if (limit->value().coefficient() <= 0) {
      ++refusals_.price_not_positive_;
      return std::nullopt;
    }
    return limit;
  }

  bool limit_{false};
  atl::strategy::OffsetPricing pricing_{*atl::strategy::OffsetPricing::of(atl::Decimal64(0, 0))};
  PricingRefusals refusals_;
};

} // namespace ops
} // namespace atls
