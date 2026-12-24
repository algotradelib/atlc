// Small programs at the edges of the generated code (tests/generated/programs/), each the regression test of one
// defect the generated code had.
#include "replay.hpp"

#include <contraction.hpp>
#include <int_compare.hpp>
#include <integers.hpp>
#include <lazy.hpp>
#include <literal_types.hpp>
#include <literal_types_noshare.hpp>
#include <literal_types_real_first.hpp>
#include <literal_types_real_first_noshare.hpp>
#include <loop_edge.hpp>
#include <missing_open.hpp>
#include <skip_value.hpp>
#include <universe_function.hpp>
#include <xs_guard.hpp>
#include <xs_reductions.hpp>

#include <catch2/catch_test_macros.hpp>

#include <stdexcept>

namespace {

namespace atl = algotradelib;
namespace t = atlc_test;

/** One daily bar of `symbol` closing at `close`, with or without an open. */
atl::strategy::BarEvent bar_of(const std::string& symbol, std::int64_t close, bool open) {
  atl::Bar bar;
  bar.timestamp_ = std::chrono::system_clock::time_point{} + std::chrono::hours(24 * 18262);
  bar.high_ = bar.low_ = bar.close_ = atl::Decimal64(close, 0);
  if (open) {
    bar.open_ = bar.close_;
  }
  bar.volume_ = atl::Decimal64(1000, 0);
  return atl::strategy::make_bar_event(
    t::id_of(symbol), atl::BarInterval{1, atl::BarUnit::DAY}, atl::BarStamp::OPEN, bar
  );
}

/** The shares `on_bar` targets on one bar at `price`, or nothing. */
template <class S>
std::optional<std::string> target_of(S& strategy, bool open = true, std::int64_t price = 10000) {
  atl::strategy::MinimalContext ctx;
  strategy.on_bar(ctx, bar_of("A", price, open));
  if (ctx.targets().empty()) {
    return std::nullopt;
  }
  return ctx.targets().back().target_quantity_.str();
}

} // namespace

TEST_CASE("a comparison with a missing open is undefined: `!= ... ? ... : keep` states nothing") {
  atls::MissingOpen strategy(t::id_of("A"));
  CHECK(target_of(strategy, false) == std::nullopt);
  CHECK(target_of(strategy, true) == std::optional<std::string>("10"));
}

TEST_CASE("integer arithmetic is 64-bit, and a result past 64 bits throws instead of trading") {
  const auto id = t::id_of("A");
  const auto with = [&id](double which, double c) {
    return t::with(atls::Integers(id), {{"which", which}, {"c", c}});
  };
  // Two literals whose product needs more than 32 bits.
  auto product = with(0, 0);
  CHECK(target_of(product) == std::optional<std::string>("2500000000"));
  // 3037000499 squared is 9,223,372,030,926,249,001; 5,928,526,806 more is the largest 64-bit integer.
  auto plus = with(1, 5928526806);
  CHECK(target_of(plus) == std::optional<std::string>("5928526806"));
  auto plus_over = with(1, 5928526807);
  CHECK_THROWS_AS(target_of(plus_over), std::overflow_error);
  // The exception leaves the backtester: the run stops.
  CHECK_THROWS_AS(t::run(with(1, 5928526807), {"A"}, t::daily_events({t::walk("A", 1, 5)})), std::overflow_error);
  // -square - 5,928,526,807 is the smallest 64-bit integer; one less does not fit, nor does its negation.
  auto minus = with(2, 5928526807);
  CHECK(target_of(minus) == std::optional<std::string>("-5928526807"));
  auto minus_over = with(2, 5928526808);
  CHECK_THROWS_AS(target_of(minus_over), std::overflow_error);
  auto negate = with(3, 5928526806);
  CHECK(target_of(negate) == std::optional<std::string>("5928526806"));
  auto negate_over = with(3, 5928526807);
  CHECK_THROWS_AS(target_of(negate_over), std::overflow_error);
  // The largest integer literal and default (9e15), and a product in a state's initial value.
  auto literals = with(4, 0);
  CHECK(target_of(literals) == std::optional<std::string>("7"));
  // A negative default past 32 bits keeps its sign on every compiler (MSVC included).
  auto negative = with(5, 0);
  CHECK(target_of(negative) == std::optional<std::string>("-3037000499"));
  // 3037000500 squared does not fit: the state's initial value throws when the strategy is set up.
  atls::Integers::Params over;
  over.a_ = 3037000500;
  over.b_ = 3037000500;
  CHECK_THROWS_AS(atls::Integers(id, over), std::overflow_error);
}

TEST_CASE("a cross-sectional value passed to a function") {
  const std::vector<t::Series> all{t::walk("A", 21, 30), t::walk("B", 22, 30)};
  const std::vector<atl::InstrumentId> ids{t::id_of("A"), t::id_of("B")};
  const auto outcome = t::run(atls::UniverseFunction(ids), {"A", "B"}, t::daily_events(all));
  REQUIRE(outcome.result_.executions_.size() >= 2);
  // Both instruments buy a hundredth of the first day's mean close, truncated.
  const double mean = (std::stod(all[0].bars_[0].close_.str()) + std::stod(all[1].bars_[0].close_.str())) / 2;
  const auto shares = std::to_string(static_cast<std::int64_t>(mean / 100));
  CHECK(outcome.result_.executions_[0].fill_.quantity_.str() == shares);
  CHECK(outcome.result_.executions_[1].fill_.quantity_.str() == shares);
}

TEST_CASE("state initialization, on_start and on_stop round a * b + c twice, as the handlers do") {
  atls::Contraction strategy(t::id_of("A"));
  atl::strategy::MinimalContext ctx;
  CHECK(strategy.st_at_setup_ == 0.0);
  strategy.on_start(ctx);
  CHECK(strategy.st_at_start_ == 0.0);
  strategy.on_stop(ctx);
  CHECK(strategy.st_at_stop_ == 0.0);
}

TEST_CASE("integers above 2^53 are compared as integers") {
  // x == 18,000,000,000,000,000 and x - 1 round to one double; as integers x is greater.
  const std::vector<std::optional<std::string>> expected{std::nullopt, "10", std::nullopt, std::nullopt, "10", "10"};
  for (std::size_t which = 0; which < expected.size(); ++which) {
    INFO("comparison " << which);
    auto strategy = t::with(atls::IntCompare(t::id_of("A")), {{"which", static_cast<double>(which)}});
    CHECK(target_of(strategy) == expected[which]);
  }
}

TEST_CASE("an int and a real literal of one value feed different fits in either order and sharing mode") {
  const auto id = t::id_of("A");
  const auto second_target = [](auto strategy) {
    CHECK(target_of(strategy, true, 10000) == std::nullopt);
    return target_of(strategy, true, 20000);
  };
  CHECK(second_target(atls::LiteralTypes(id)) == std::optional<std::string>("1"));
  CHECK(second_target(atls::LiteralTypesNoshare(id)) == std::optional<std::string>("1"));
  CHECK(second_target(atls::LiteralTypesRealFirst(id)) == std::optional<std::string>("-1"));
  CHECK(second_target(atls::LiteralTypesRealFirstNoshare(id)) == std::optional<std::string>("-1"));
}

TEST_CASE("a loop ending at the largest 64-bit integer runs once and stops") {
  atls::LoopEdge strategy(t::id_of("A"));
  // The handler's loop ran once (10), and the function's loop ended (7).
  CHECK(target_of(strategy) == std::optional<std::string>("17"));
}

TEST_CASE("an unselected arm and an undecided right side are not evaluated") {
  const auto id = t::id_of("A");
  const auto with = [&id](double which) {
    return t::with(atls::Lazy(id), {{"which", which}});
  };
  // `open != 1 ? n * n : keep`: false, or undefined, runs neither n * n nor anything else.
  auto unused = with(0);
  CHECK(target_of(unused, true, 1) == std::nullopt);
  CHECK(target_of(unused, false) == std::nullopt);
  CHECK_THROWS_AS(target_of(unused, true, 2), std::overflow_error);
  // `open > 1 and n * n > 0`: a defined false left side decides it.
  auto both = with(1);
  CHECK(target_of(both, true, 1) == std::nullopt);
  CHECK_THROWS_AS(target_of(both, true, 2), std::overflow_error);
  // `open <= 1 or n * n > 0`: a defined true left side decides it.
  auto either = with(2);
  CHECK(target_of(either, true, 1) == std::optional<std::string>("2"));
  CHECK_THROWS_AS(target_of(either, true, 2), std::overflow_error);
}

TEST_CASE("under skip, a value's condition on a missing input is undefined: neither arm runs") {
  const auto id = t::id_of("A");
  auto small = t::with(atls::SkipValue(id), {{"which", 0}});
  auto unused = t::with(atls::SkipValue(id), {{"which", 1}});
  // A missing open: `x > 1 ? 7 : 8` is undefined, and `x != 1 ? n * n : 9` runs neither arm.
  CHECK(target_of(small, false) == std::nullopt);
  CHECK(target_of(unused, false) == std::nullopt);
  // An open of 1: each condition is false.
  CHECK(target_of(small, true, 1) == std::optional<std::string>("8"));
  CHECK(target_of(unused, true, 1) == std::optional<std::string>("9"));
}

TEST_CASE("a condition does not guard what a cross-sectional reduction evaluates") {
  // One instrument with an open of 1 takes no arm, but xs_sum(n * n) is computed before the statement.
  atls::XsGuard strategy({t::id_of("A")});
  atl::strategy::MinimalContext ctx;
  atl::strategy::BarSlice slice;
  slice.bars_ = {bar_of("A", 1, true)};
  slice.period_end_ = slice.bars_[0].period_end_;
  CHECK_THROWS_AS(strategy.on_bars(ctx, slice), std::overflow_error);
}

TEST_CASE("inside a reduction's argument a condition still guards, and around it does not filter the instruments") {
  atls::XsReductions strategy({t::id_of("A"), t::id_of("B")});
  atl::strategy::MinimalContext ctx;
  atl::strategy::BarSlice slice;
  // Both close at 10,000; A opens at 1, B at 2.
  slice.bars_ = {bar_of("A", 10000, true), bar_of("B", 10000, true)};
  slice.bars_[0].bar_.open_ = atl::Decimal64(1, 0);
  slice.bars_[1].bar_.open_ = atl::Decimal64(2, 0);
  slice.period_end_ = slice.bars_[0].period_end_;
  REQUIRE_NOTHROW(strategy.on_bars(ctx, slice));
  REQUIRE(ctx.targets().size() == 2);
  // A: `xs_sum(close != 10000 ? n * n : 7)` runs no n * n and adds 7 for each instrument.
  CHECK(ctx.targets()[0].target_quantity_.str() == "14");
  // B: `open > 1 ? xs_sum(1) : keep` counts both instruments, not only those whose open is above 1.
  CHECK(ctx.targets()[1].target_quantity_.str() == "2");
}
