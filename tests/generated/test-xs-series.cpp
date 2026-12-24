// Cross-sectional reductions in series (tests/generated/programs/xs-series*.atls): each instrument's target, period
// by period, against values computed by hand, the same in every variant (arithmetic, sharing, history).
#include "replay.hpp"

#include <xs_series_poison_exact.hpp>
#include <xs_series_poison_incremental.hpp>
#include <xs_series_poison_keep.hpp>
#include <xs_series_poison_naive.hpp>
#include <xs_series_poison_noshare.hpp>
#include <xs_series_rank_exact.hpp>
#include <xs_series_rank_incremental.hpp>
#include <xs_series_rank_keep.hpp>
#include <xs_series_rank_naive.hpp>
#include <xs_series_rank_noshare.hpp>
#include <xs_series_restart_exact.hpp>
#include <xs_series_restart_incremental.hpp>
#include <xs_series_restart_keep.hpp>
#include <xs_series_restart_naive.hpp>
#include <xs_series_restart_noshare.hpp>
#include <xs_series_session.hpp>
#include <xs_series_session_noshare.hpp>
#include <xs_series_skip_exact.hpp>
#include <xs_series_skip_incremental.hpp>
#include <xs_series_skip_keep.hpp>
#include <xs_series_skip_naive.hpp>
#include <xs_series_skip_noshare.hpp>

#include <catch2/catch_test_macros.hpp>

#include <string>
#include <vector>

namespace {

namespace atl = algotradelib;
namespace t = atlc_test;

using Rows = std::vector<std::string>;

/** One bar of `symbol` on `day` (days after 2020-01-01) closing at `close`, with that open or none. */
atl::strategy::BarEvent bar(const std::string& symbol, int day, std::int64_t close, bool open = true) {
  atl::Bar b;
  b.timestamp_ = std::chrono::system_clock::time_point{} + std::chrono::hours(24 * (18262 + day));
  b.high_ = b.low_ = b.close_ = atl::Decimal64(close, 0);
  if (open) {
    b.open_ = b.close_;
  }
  b.volume_ = atl::Decimal64(1000, 0);
  return atl::strategy::make_bar_event(
    t::id_of(symbol), atl::BarInterval{1, atl::BarUnit::DAY}, atl::BarStamp::OPEN, b
  );
}

/** One period's slice of `bars`, in the order given. */
atl::strategy::BarSlice slice(std::vector<atl::strategy::BarEvent> bars) {
  atl::strategy::BarSlice out;
  out.period_end_ = bars.front().period_end_;
  out.interval_ = bars.front().interval_;
  out.bars_ = std::move(bars);
  return out;
}

std::vector<atl::InstrumentId> ids_of(const std::vector<std::string>& symbols) {
  std::vector<atl::InstrumentId> out;
  for (const auto& s : symbols) {
    out.push_back(t::id_of(s));
  }
  return out;
}

/** Each period's targets of `symbols` in order (`-` for none), periods separated by ` / `. */
template <class S>
std::string trace(
  S& strategy, const std::vector<atl::strategy::BarSlice>& periods, const std::vector<std::string>& symbols
) {
  std::string out;
  for (const auto& period : periods) {
    atl::strategy::MinimalContext ctx;
    strategy.on_bars(ctx, period);
    std::string row;
    for (const auto& symbol : symbols) {
      std::string value = "-";
      for (const auto& target : ctx.targets()) {
        if (target.instrument_.symbol_ == symbol) {
          value = target.target_quantity_.str();
        }
      }
      row += (row.empty() ? "" : " ") + value;
    }
    out += (out.empty() ? "" : " / ") + row;
  }
  return out;
}

/** The trace of each value `which` picks, from 0. */
template <class S>
Rows traces(
  const std::vector<atl::strategy::BarSlice>& periods, const std::vector<std::string>& symbols, std::size_t n
) {
  Rows out;
  for (std::size_t which = 0; which < n; ++which) {
    auto s = t::with(S(ids_of(symbols)), {{"which", static_cast<double>(which)}});
    out.push_back(trace(s, periods, symbols));
  }
  return out;
}

/** The same traces, as expected, from every variant. */
template <class... S>
void check(
  const std::vector<atl::strategy::BarSlice>& periods, const std::vector<std::string>& symbols, const Rows& expected
) {
  for (const auto& got : {traces<S>(periods, symbols, expected.size())...}) {
    for (std::size_t which = 0; which < expected.size(); ++which) {
      INFO("which = " << which);
      CHECK(got[which] == expected[which]);
    }
  }
}

const std::vector<std::string> ABC{"A", "B", "C"};

/**
 * A and B from day 1, C from day 5, B missing on day 4, no open on day 6, and on day 8 three equal closes handed
 * over in reverse order.
 */
std::vector<atl::strategy::BarSlice> sparse() {
  return {
    slice({bar("A", 1, 1), bar("B", 1, 2)}),
    slice({bar("A", 2, 2), bar("B", 2, 4)}),
    slice({bar("A", 3, 3), bar("B", 3, 1)}),
    slice({bar("A", 4, 6)}),
    slice({bar("A", 5, 5), bar("B", 5, 3), bar("C", 5, 7)}),
    slice({bar("A", 6, 4, false), bar("B", 6, 5, false), bar("C", 6, 2, false)}),
    slice({bar("A", 7, 8), bar("B", 7, 6), bar("C", 7, 9)}),
    slice({bar("C", 8, 1), bar("B", 8, 1), bar("A", 8, 1)}),
  };
}

/** Eight periods' rows, the first two before the warm-up of 3. */
std::string rows(
  const std::string& p3, const std::string& p4, const std::string& p5, const std::string& p6, const std::string& p7,
  const std::string& p8
) {
  return "- - - / - - - / " + p3 + " / " + p4 + " / " + p5 + " / " + p6 + " / " + p7 + " / " + p8;
}

} // namespace

TEST_CASE("series reductions under restart: members with a bar, each lane on its own bars, the late lane's own gate") {
  // s = xs_sum(open) over 3, 6, 4, 6, 15, (none), 23, 3; n = xs_count(open). A lane is active from its third bar:
  // A from day 3, B on days 3 and 5 to 8, C from day 7.
  check<
    atls::XsSeriesRestartIncremental, atls::XsSeriesRestartNaive, atls::XsSeriesRestartExact,
    atls::XsSeriesRestartNoshare, atls::XsSeriesRestartKeep
  >(sparse(), ABC,
    {
      // s, and n: undefined on day 6, where no instrument has an open.
      rows("4 4 -", "6 - -", "15 15 -", "- - -", "23 23 23", "3 3 3"),
      rows("2 2 -", "1 - -", "3 3 -", "- - -", "3 3 3", "3 3 3"),
      // lag(s, 1) and roll_sum(s, 2) on the delivered periods, restarting after day 6.
      rows("6 6 -", "4 - -", "6 6 -", "- - -", "- - -", "23 23 23"),
      rows("10 10 -", "10 - -", "21 21 -", "- - -", "- - -", "26 26 26"),
      // lag(xs_rank(close), 1) on each lane's own bars: B's day-3 rank on day 5; ties on day 8 by universe order.
      rows("1 2 -", "2 - -", "1 1 -", "2 1 -", "2 3 1", "2 1 3"),
      // roll_sum(s + p * 2, 2) is shared (the delivered periods); roll_sum(lag(p, 1) + s, 2) is the lane's: B on day 5
      // adds day 3, A day 4.
      rows("22 22 -", "22 - -", "33 33 -", "- - -", "- - -", "38 38 38"),
      rows("16 16 -", "16 - -", "27 25 -", "- - -", "- - -", "32 32 32"),
      // xs_sum(defined(close[1]) ? close[1] : 100): C's first bar adds 100, before its own lookback.
      rows("6 6 -", "3 - -", "107 107 -", "15 15 -", "11 11 11", "23 23 23"),
      // The handler's xs_count(close) counts the active lanes only.
      rows("2 2 -", "1 - -", "2 2 -", "2 2 -", "3 3 3", "3 3 3"),
      // xs_sum(close * 0) is a defined 0, even on day 6.
      rows("0 0 -", "0 - -", "0 0 -", "0 0 -", "0 0 0", "0 0 0"),
      // roll_sum(xs_sum(close[2]), 1).
      rows("3 3 -", "2 - -", "7 7 -", "7 7 -", "15 15 15", "11 11 11"),
    });
}

TEST_CASE("series reductions under skip: every lane takes every period, a missing one an undefined rank") {
  check<
    atls::XsSeriesSkipIncremental, atls::XsSeriesSkipNaive, atls::XsSeriesSkipExact, atls::XsSeriesSkipNoshare,
    atls::XsSeriesSkipKeep
  >(sparse(), ABC,
    {
      rows("4 4 -", "6 - -", "15 15 15", "- - -", "23 23 23", "3 3 3"),
      rows("2 2 -", "1 - -", "3 3 3", "- - -", "3 3 3", "3 3 3"),
      // Day 6's sum takes its slot, undefined.
      rows("6 6 -", "4 - -", "6 6 6", "15 15 15", "- - -", "23 23 23"),
      rows("10 10 -", "10 - -", "21 21 21", "15 15 15", "23 23 23", "26 26 26"),
      // B's rank on day 4 and C's before day 5 are undefined.
      rows("1 2 -", "2 - -", "1 - -", "2 1 3", "2 3 1", "2 1 3"),
      rows("22 22 -", "22 - -", "33 33 33", "21 21 21", "29 29 29", "38 38 38"),
      rows("16 16 -", "16 - -", "27 27 27", "18 18 18", "26 26 26", "32 32 32"),
      // On day 5, B's close[1] (day 4) and C's are undefined: 6 + 100 + 100.
      rows("6 6 -", "3 - -", "206 206 206", "15 15 15", "11 11 11", "23 23 23"),
      rows("2 2 -", "1 - -", "3 3 3", "3 3 3", "3 3 3", "3 3 3"),
      rows("0 0 -", "0 - -", "0 0 0", "0 0 0", "0 0 0", "0 0 0"),
      rows("3 3 -", "2 - -", "4 4 4", "6 6 6", "15 15 15", "11 11 11"),
    });
}

TEST_CASE("series reductions under poison: a window latches on a missing input past its lookback, set() clears it") {
  const Rows expected{
    rows("4 4 -", "6 - -", "15 15 15", "- - -", "23 23 23", "3 3 3"),
    rows("2 2 -", "1 - -", "3 3 3", "- - -", "3 3 3", "3 3 3"),
    // Day 6's undefined sum latches the windows over it; the sum itself recovers on day 7.
    rows("6 6 -", "4 - -", "6 6 6", "- - -", "- - -", "- - -"),
    rows("10 10 -", "10 - -", "21 21 21", "- - -", "- - -", "- - -"),
    // B's lag of its rank latches on day 4, C's on day 1.
    rows("1 2 -", "2 - -", "1 - -", "2 - -", "2 - -", "2 - -"),
    rows("22 22 -", "22 - -", "33 33 33", "- - -", "- - -", "- - -"),
    rows("16 16 -", "16 - -", "27 27 27", "- - -", "- - -", "- - -"),
    // B's close[1] and close[2] latch on day 4, C's on day 1: from day 5 only A's close is read.
    rows("6 6 -", "3 - -", "206 206 206", "205 205 205", "204 204 204", "208 208 208"),
    rows("2 2 -", "1 - -", "3 3 3", "3 3 3", "3 3 3", "3 3 3"),
    rows("0 0 -", "0 - -", "0 0 0", "0 0 0", "0 0 0", "0 0 0"),
    // xs_sum(close[2]) is undefined on days 1 and 2, before its lookback of 3: no latch.
    rows("3 3 -", "2 - -", "3 3 3", "6 6 6", "5 5 5", "4 4 4"),
  };
  check<
    atls::XsSeriesPoisonIncremental, atls::XsSeriesPoisonNaive, atls::XsSeriesPoisonExact, atls::XsSeriesPoisonNoshare,
    atls::XsSeriesPoisonKeep
  >(sparse(), ABC, expected);
  // The same replay after set(), which calls setup(): the strategy's windows and their latches start again.
  auto s = t::with(atls::XsSeriesPoisonIncremental(ids_of(ABC)), {{"which", 2}});
  CHECK(trace(s, sparse(), ABC) == expected[2]);
  s.set("which", 2);
  CHECK(trace(s, sparse(), ABC) == expected[2]);
}

TEST_CASE("series ranks under skip: universe order on ties, a sum of the period's ranks, mixed inputs per lane") {
  const std::vector<atl::strategy::BarSlice> periods{
    slice({bar("B", 1, 1), bar("C", 1, 5), bar("A", 1, 3)}),
    slice({bar("C", 2, 2), bar("B", 2, 2), bar("A", 2, 2)}),
    slice({bar("A", 3, 3), bar("B", 3, 4), bar("C", 3, 2)}),
    slice({bar("A", 4, 1), bar("C", 4, 7)}),
  };
  check<
    atls::XsSeriesRankIncremental, atls::XsSeriesRankNaive, atls::XsSeriesRankExact, atls::XsSeriesRankNoshare,
    atls::XsSeriesRankKeep
  >(periods, ABC,
    {
      // r = xs_rank(close): day 2's equal closes by universe order, not the slice's.
      "- - - / 1 2 3 / 2 3 1 / 1 - 2",
      // xs_sum(r <= 2 ? close : 0), after the same period's ranks.
      "- - - / 4 4 4 / 5 5 5 / 8 - 8",
      // m = xs_mean(close).
      "- - - / 2 2 2 / 3 3 3 / 4 - 4",
      // spread(close, m).d and .t: one instance per lane.
      "- - - / 0 0 0 / 0 1 -1 / -3 - 3",
      "- - - / 4 4 4 / 6 7 5 / 5 - 11",
      // round(roll_ols(close, m, 2).slope) and .intercept, per lane.
      "- - - / 1 -1 3 / 1 2 0 / -2 - 5",
      "- - - / 0 4 -4 / 0 -2 2 / 9 - -13",
    });
}

TEST_CASE("a shared series in session handlers: the opening point moves no series") {
  std::vector<t::Series> all{{"A", {}}, {"B", {}}};
  for (int d = 0; d < 3; ++d) {
    all[0].bars_.push_back(bar("A", d, 10 * (d + 1)).bar_);
    all[1].bars_.push_back(bar("B", d, d + 1).bar_);
  }
  std::vector<atl::strategy::BarSlice> slices;
  for (const auto& e : t::session_events(all)) {
    if (slices.empty() || slices.back().period_end_ != e.period_end_) {
      slices.push_back(slice({e}));
    } else {
      slices.back().bars_.push_back(e);
    }
  }
  REQUIRE(slices.size() == 6);
  // Each day's open point, then its close; active from the second close. The third open reads the second close's s
  // and lag(s, 1).
  check<atls::XsSeriesSession, atls::XsSeriesSessionNoshare>(
    slices, {"A", "B"},
    {
      "- - / - - / - - / 22 22 / 22 22 / 33 33",
      "- - / - - / - - / 11 11 / 11 11 / 22 22",
    }
  );
}
