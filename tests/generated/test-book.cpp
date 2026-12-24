// Programs reading the top of the book (tests/generated/programs/book.atls): a bar acts only on a whole top, alone,
// with named instruments, and in a universe on a period clock.
#include "replay.hpp"

#include <book_named.hpp>
#include <book_single.hpp>
#include <book_universe.hpp>

#include <catch2/catch_test_macros.hpp>

#include <chrono>
#include <optional>
#include <string>

namespace {

namespace atl = algotradelib;
namespace t = atlc_test;
using Clock = std::chrono::system_clock;

ATL_ASSERT_STRATEGY(atls::BookSingle, atl::strategy::MinimalContext);
ATL_ASSERT_STRATEGY(atls::BookUniverse, atl::strategy::MinimalContext);

/** `m` minutes after 09:00 KST on the test's day. */
Clock::time_point minute(int m) {
  return Clock::time_point{} + std::chrono::hours(24 * 20425) + std::chrono::minutes(m);
}

/** A top bidding 100 for `bid_quantity` and, when `ask_quantity` is given, offering 101 for it. */
atl::TopOfBook top(int bid_quantity, std::optional<int> ask_quantity) {
  atl::TopOfBook top;
  top.bid_price_ = atl::Decimal64(100, 0);
  top.bid_quantity_ = atl::Decimal64(bid_quantity, 0);
  if (ask_quantity) {
    top.ask_price_ = atl::Decimal64(101, 0);
    top.ask_quantity_ = atl::Decimal64(*ask_quantity, 0);
  }
  return top;
}

/** A close-stamped one-minute bar of `symbol` ending at `end`, carrying `book` as its top. */
atl::strategy::BarEvent bar_at(const std::string& symbol, Clock::time_point end, std::optional<atl::TopOfBook> book) {
  atl::Bar bar;
  bar.timestamp_ = end;
  bar.open_ = atl::Decimal64(100, 0);
  bar.high_ = bar.low_ = bar.close_ = atl::Decimal64(100, 0);
  bar.volume_ = atl::Decimal64(1000, 0);
  auto event = atl::strategy::make_bar_event(
    t::id_of(symbol), atl::BarInterval{1, atl::BarUnit::MINUTE}, atl::BarStamp::CLOSE, bar
  );
  event.top_of_book_ = book;
  return event;
}

/** A slice of the given bars, all ending at `end`. */
atl::strategy::BarSlice slice_of(Clock::time_point end, std::vector<atl::strategy::BarEvent> bars) {
  atl::strategy::BarSlice slice;
  slice.period_end_ = end;
  slice.interval_ = atl::BarInterval{1, atl::BarUnit::MINUTE};
  slice.bars_ = std::move(bars);
  return slice;
}

/** Feeds one bar to `on_bar` and returns what it targeted. */
std::optional<std::string> bar(
  atls::BookSingle& strategy, atl::strategy::MinimalContext& ctx, const atl::strategy::BarEvent& event
) {
  const auto before = ctx.targets().size();
  strategy.on_bar(ctx, event);
  if (ctx.targets().size() == before) {
    return std::nullopt;
  }
  return ctx.targets().back().target_quantity_.str();
}

} // namespace

TEST_CASE("book: the program states it reads the top of the book") {
  STATIC_REQUIRE(atls::BookSingle::reads_top_of_book);
  STATIC_REQUIRE(atl::strategy::reads_top_of_book_v<atls::BookNamed>);
  STATIC_REQUIRE(atl::strategy::reads_top_of_book_v<atls::BookUniverse>);
}

TEST_CASE("book: a bar acts on a whole top, and a bar without one or with one side changes nothing") {
  atls::BookSingle strategy(t::id_of("A"));
  atl::strategy::MinimalContext ctx;
  CHECK(bar(strategy, ctx, bar_at("A", minute(1), std::nullopt)) == std::nullopt);
  CHECK(bar(strategy, ctx, bar_at("A", minute(2), top(3, std::nullopt))) == std::nullopt);
  // A spread of 1 and bids three times the offers; then offers outweighing bids.
  CHECK(bar(strategy, ctx, bar_at("A", minute(3), top(3, 1))) == std::optional<std::string>("1"));
  CHECK(bar(strategy, ctx, bar_at("A", minute(4), top(1, 3))) == std::optional<std::string>("0"));
  CHECK(bar(strategy, ctx, bar_at("A", minute(5), std::nullopt)) == std::nullopt);
}

TEST_CASE("book: a named instrument reads its own bar's top") {
  atls::BookNamed strategy({t::id_of("A"), t::id_of("B")});
  atl::strategy::MinimalContext ctx;
  strategy.on_bars(ctx, slice_of(minute(1), {bar_at("A", minute(1), std::nullopt), bar_at("B", minute(1), top(3, 1))}));
  CHECK(ctx.targets().empty());
  strategy.on_bars(ctx, slice_of(minute(2), {bar_at("A", minute(2), top(3, 1)), bar_at("B", minute(2), std::nullopt)}));
  REQUIRE(ctx.targets().size() == 1);
  CHECK(ctx.targets()[0].instrument_.symbol_ == "A");
  CHECK(ctx.targets()[0].target_quantity_.str() == "1");
}

TEST_CASE("book: in a universe on a period clock, an absent bar's fields are undefined") {
  atls::BookUniverse strategy({t::id_of("A"), t::id_of("B")});
  atl::strategy::MinimalContext ctx;
  // B has no bar this period: only A acts.
  strategy.on_bars(ctx, slice_of(minute(1), {bar_at("A", minute(1), top(3, 1))}));
  REQUIRE(ctx.targets().size() == 1);
  CHECK(ctx.targets()[0].instrument_.symbol_ == "A");
  // B's top with offers outweighing bids; A's bar has no top.
  strategy.on_bars(ctx, slice_of(minute(2), {bar_at("A", minute(2), std::nullopt), bar_at("B", minute(2), top(1, 3))}));
  REQUIRE(ctx.targets().size() == 2);
  CHECK(ctx.targets()[1].instrument_.symbol_ == "B");
  CHECK(ctx.targets()[1].target_quantity_.str() == "0");
}
