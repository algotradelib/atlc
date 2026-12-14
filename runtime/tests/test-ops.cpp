// The runtime against its own recompute paths and the undefined-value rules: rings wrap, running sums match the
// window summed again on whole numbers, the monotonic queue matches a scan; and each indicator's arithmetic in
// each mode is the algorithm the reference names (docs/reference/types-and-definedness.md, "Arithmetic").
#include <atls/ops.hpp>
#include <atls/universe.hpp>

#include <catch2/catch_test_macros.hpp>

#include <cmath>
#include <random>
#include <vector>

// The expected values below are computed here, so they must round as the runtime does.
#if defined(__clang__)
#pragma clang fp contract(off)
#endif

namespace {

namespace ops = atls::ops;

std::vector<double> walk(std::size_t n, unsigned seed) {
  std::mt19937 rng(seed);
  std::vector<double> out;
  double x = 10000;
  for (std::size_t i = 0; i < n; ++i) {
    x += static_cast<double>(static_cast<int>(rng() % 101) - 50);
    out.push_back(x);
  }
  return out;
}

// Prices in cents, which a double cannot hold exactly: where running sums and sums again differ.
std::vector<double> cents(std::size_t n, unsigned seed) {
  std::mt19937 rng(seed);
  std::vector<double> out;
  long c = 2658;
  for (std::size_t i = 0; i < n; ++i) {
    c += static_cast<long>(rng() % 41) - 20;
    out.push_back(static_cast<double>(c) / 100);
  }
  return out;
}

bool same(double a, double b) {
  return (std::isnan(a) && std::isnan(b)) || a == b;
}

} // namespace

TEST_CASE("a ring returns what was pushed, k pushes ago, across wraps") {
  ops::Ring ring;
  ring.reset(3);
  for (int i = 1; i <= 10; ++i) {
    ring.push(i);
    CHECK(ring.ago(0) == i);
    if (i >= 3) {
      CHECK(ring.ago(2) == i - 2);
    }
  }
  CHECK(ring.seen() == 10);
  ring.clear();
  CHECK(ring.seen() == 0);
}

TEST_CASE("incremental indicators equal the recomputed window on whole numbers") {
  for (std::size_t n : {1u, 2u, 3u, 7u, 20u}) {
    const auto xs = walk(500, static_cast<unsigned>(n));
    ops::Ring ring;
    ring.reset(n + 2);
    ops::Sma sma;
    ops::TsSum sum;
    ops::RsiCutler rsi;
    ops::Lag lag;
    ops::TsMax high;
    ops::TsMin low;
    sma.set(n);
    sum.set(n);
    rsi.set(n);
    lag.set(n);
    high.set(n);
    low.set(n);
    for (std::size_t i = 0; i < xs.size(); ++i) {
      if (i == 250) {
        // A restart, as an undefined input causes.
        ring.clear();
        sma.reset();
        sum.reset();
        rsi.reset();
        high.reset();
        low.reset();
      }
      ring.push(xs[i]);
      CHECK(same(sma.update(ring), sma.recompute(ring)));
      CHECK(same(sum.update(ring), sum.recompute(ring)));
      CHECK(same(rsi.update(ring), rsi.recompute(ring)));
      CHECK(same(lag.update(ring), ring.seen() > n ? xs[i - n] : ops::NaN));
      CHECK(same(high.update(xs[i]), high.recompute(ring)));
      CHECK(same(low.update(xs[i]), low.recompute(ring)));
    }
  }
}

TEST_CASE("subtraction-free sums equal the recomputed window on whole numbers, and leave no residue") {
  for (std::size_t n : {1u, 2u, 3u, 7u, 20u}) {
    const auto xs = walk(500, static_cast<unsigned>(n) + 100);
    ops::Ring ring;
    ring.reset(n + 2);
    ops::Sma sma;
    ops::SmaExact exact;
    ops::TsSum sum;
    ops::TsSumExact sum_exact;
    ops::RsiCutler rsi;
    ops::RsiCutlerExact rsi_exact;
    sma.set(n);
    exact.set(n);
    sum.set(n);
    sum_exact.set(n);
    rsi.set(n);
    rsi_exact.set(n);
    for (double x : xs) {
      ring.push(x);
      CHECK(same(exact.update(x), sma.recompute(ring)));
      CHECK(same(sum_exact.update(x), sum.recompute(ring)));
      CHECK(same(rsi_exact.update(x), rsi.recompute(ring)));
    }
  }
  // A running sum leaves a residue on non-integers; the window sum does not.
  ops::SmaExact one;
  one.set(1);
  ops::Ring ring;
  ring.reset(2);
  ops::Sma running;
  running.set(1);
  bool residue = false;
  for (double x : {0.1, 0.7, 1.3, 0.2, 0.9}) {
    ring.push(x);
    CHECK(one.update(x) == x);
    residue |= running.update(ring) != x;
  }
  CHECK(residue);
}

TEST_CASE("the EMA is seeded with the mean of the first n values") {
  ops::Ema ema;
  ema.set(3);
  CHECK(std::isnan(ema.update(1)));
  CHECK(std::isnan(ema.update(2)));
  CHECK(ema.update(3) == 2);
  CHECK(ema.update(6) == 0.5 * 6 + 0.5 * 2);
}

TEST_CASE("Wilder's RSI follows TA-Lib and restarts as new and gives 50 or 100 or 0 exactly") {
  const std::vector<double> xs = {
    44.34, 44.09, 44.15, 43.61, 44.33, 44.83, 45.10, 45.42, 45.84, 46.08, 45.89, 46.03, 45.61, 46.28, 46.28, 46.00,
    46.03, 46.41, 46.22, 45.64
  };
  // TA-Lib cec9aef, TA_RSI period 5, default compatibility, unstable period 0.
  const std::vector<double> talib = {
    61.835748792270437, 67.185877466251299, 72.828890799656079, 78.807947019867569, 81.686467690524438,
    72.007551341740168, 74.761893195367747, 54.61120176955643, 70.478039546870207, 70.478039546870193,
    57.380019673965911, 58.415069010933607, 69.964393193095091, 59.616192564093375, 38.108493392512557
  };
  const std::size_t n = 5;
  ops::Rsi rsi;
  ops::RsiCutler cutler;
  ops::Ring ring;
  rsi.set(n);
  cutler.set(n);
  ring.reset(n + 2);
  for (std::size_t i = 0; i < xs.size(); ++i) {
    ring.push(xs[i]);
    const double v = rsi.update(xs[i]);
    const double c = cutler.update(ring);
    if (i < n) {
      CHECK(std::isnan(v));
    } else {
      CHECK(std::fabs(v - talib[i - n]) <= 1e-9);
    }
    if (i == n) {
      CHECK(std::fabs(v - c) <= 1e-9);
    }
  }
  rsi.reset();
  ops::Rsi fresh;
  fresh.set(n);
  for (double x : xs) {
    CHECK(same(rsi.update(x), fresh.update(x)));
  }
  ops::Rsi flat;
  flat.set(3);
  for (int i = 0; i < 6; ++i) {
    CHECK(same(flat.update(10), i < 3 ? ops::NaN : 50));
  }
  ops::Rsi one;
  one.set(1);
  CHECK(std::isnan(one.update(100.00)));
  CHECK(one.update(105.14) == 100);
  CHECK(one.update(99.87) == 0);
  ops::Rsi up;
  ops::Rsi down;
  up.set(n);
  down.set(n);
  for (std::size_t i = 0; i < 12; ++i) {
    const double step = 0.07 * static_cast<double>(i);
    CHECK(same(up.update(26.58 + step), i < n ? ops::NaN : 100));
    CHECK(same(down.update(26.58 - step), i < n ? ops::NaN : 0));
  }
}

TEST_CASE("three-valued operators and the target rule") {
  CHECK(ops::and3(0, ops::NaN) == 0);
  CHECK(std::isnan(ops::and3(1, ops::NaN)));
  CHECK(ops::or3(ops::NaN, 1) == 1);
  CHECK(std::isnan(ops::or3(0, ops::NaN)));
  CHECK(std::isnan(ops::div(1, 0)));
  CHECK(std::isnan(ops::pick(ops::NaN, 1, 2)));
  ops::Target t;
  t.state(ops::NaN);
  CHECK(!t.stated());
  t.state(2e12);
  CHECK(!t.stated());
  t.state(-2.7);
  CHECK(t.stated());
  CHECK(t.shares() == -2);
}

TEST_CASE("the functions follow the undefined rules") {
  CHECK(ops::sign_of(-2.5) == -1);
  CHECK(ops::sign_of(0) == 0);
  CHECK(ops::sign_of(3) == 1);
  CHECK(std::isnan(ops::sign_of(ops::NaN)));
  CHECK(std::isnan(ops::log_of(0)));
  CHECK(std::isnan(ops::log_of(-1)));
  CHECK(ops::log_of(1) == 0);
  CHECK(std::isnan(ops::sqrt_of(-1)));
  CHECK(ops::round_of(2.5) == 3);
  CHECK(ops::round_of(-2.5) == -3);
  CHECK(ops::round_of(2.4999) == 2);
  CHECK(ops::floor_of(-0.5) == -1);
  CHECK(ops::whole("n", 3) == 3);
  CHECK_THROWS_AS(ops::whole("n", 2.5), std::invalid_argument);
  CHECK_THROWS_AS(ops::whole("n", 1e16), std::invalid_argument);
}

TEST_CASE("integer arithmetic is exact in 64 bits, and a result past them throws") {
  constexpr std::int64_t max = std::numeric_limits<std::int64_t>::max();
  constexpr std::int64_t min = std::numeric_limits<std::int64_t>::min();
  CHECK(ops::add_int(max - 1, 1) == max);
  CHECK(ops::add_int(min + 1, -1) == min);
  CHECK_THROWS_AS(ops::add_int(max, 1), std::overflow_error);
  CHECK_THROWS_AS(ops::add_int(min, -1), std::overflow_error);
  CHECK(ops::sub_int(min + 1, 1) == min);
  CHECK(ops::sub_int(-1, max) == min);
  CHECK_THROWS_AS(ops::sub_int(min, 1), std::overflow_error);
  CHECK_THROWS_AS(ops::sub_int(0, min), std::overflow_error);
  // Suffixed: MSVC reads an unsuffixed literal past 32 bits as unsigned long, so `-3037000499` would be positive.
  CHECK(ops::mul_int(3037000499LL, 3037000499LL) == 9223372030926249001LL);
  CHECK(ops::mul_int(-3037000499LL, 3037000499LL) == -9223372030926249001LL);
  CHECK(ops::mul_int(min / 2, 2) == min);
  CHECK(ops::mul_int(-1, max) == -max);
  CHECK(ops::mul_int(0, min) == 0);
  CHECK_THROWS_AS(ops::mul_int(3037000500LL, 3037000500LL), std::overflow_error);
  CHECK_THROWS_AS(ops::mul_int(-3037000500LL, 3037000500LL), std::overflow_error);
  CHECK_THROWS_AS(ops::mul_int(-3037000500LL, -3037000500LL), std::overflow_error);
  CHECK_THROWS_AS(ops::mul_int(min, -1), std::overflow_error);
  CHECK_THROWS_AS(ops::mul_int(-1, min), std::overflow_error);
  CHECK(ops::neg_int(max) == min + 1);
  CHECK_THROWS_AS(ops::neg_int(min), std::overflow_error);
  CHECK(ops::abs_int(min + 1) == max);
  CHECK_THROWS_AS(ops::abs_int(min), std::overflow_error);
}

TEST_CASE("stdev and z-score: running sums agree with two passes, and a flat window has no z-score") {
  for (std::size_t n : {2u, 3u, 20u, 90u}) {
    const auto xs = walk(600, static_cast<unsigned>(n + 100));
    ops::Ring ring;
    ring.reset(n + 1);
    ops::Stdev sd;
    ops::Zscore z;
    sd.set(n);
    z.set(n);
    sd.reset();
    z.reset();
    for (std::size_t i = 0; i < xs.size(); ++i) {
      ring.push(xs[i]);
      const double a = sd.update(ring);
      const double b = sd.recompute(ring);
      const double c = z.update(ring);
      const double d = z.recompute(ring);
      if (i + 1 < n) {
        CHECK(std::isnan(a));
        CHECK(std::isnan(c));
      } else if (b > 0) {
        // A flat window is where running sums leave a residue; skipped.
        CHECK(std::fabs(a - b) <= 1e-8 * (1 + b));
        CHECK(std::fabs(c - d) <= 1e-7);
      }
    }
  }
  ops::Ring ring;
  ring.reset(4);
  ops::Zscore z;
  z.set(3);
  z.reset();
  for (int i = 0; i < 5; ++i) {
    ring.push(7);
    CHECK(std::isnan(z.update(ring)));
  }
}

TEST_CASE("a partial window sum is defined once its minimum count is in") {
  ops::TsSumMin sum;
  sum.set(4, 2);
  sum.reset();
  const std::vector<double> xs{1, 2, 3, 4, 5, 6};
  const std::vector<double> want{ops::NaN, 3, 6, 10, 14, 18};
  for (std::size_t i = 0; i < xs.size(); ++i) {
    CHECK(same(sum.update(xs[i]), want[i]));
  }
}

TEST_CASE("running least squares agree with the window solved again") {
  for (std::size_t n : {2u, 5u, 20u, 60u}) {
    const auto ys = walk(800, static_cast<unsigned>(n));
    const auto xs = walk(800, static_cast<unsigned>(n + 7));
    ops::OlsSums sums;
    ops::OlsLlt<> llt;
    sums.set(n);
    llt.set(n);
    sums.reset();
    llt.reset();
    for (std::size_t i = 0; i < ys.size(); ++i) {
      sums.update(ys[i], xs[i]);
      llt.update(ys[i], xs[i]);
      const double a = sums.slope();
      const double b = llt.slope();
      const double c = sums.intercept();
      const double d = llt.intercept();
      if (i + 1 < n) {
        CHECK(std::isnan(a));
        CHECK(std::isnan(b));
        CHECK(std::isnan(c));
        CHECK(std::isnan(d));
      } else if (!std::isnan(a)) {
        // A zero denominator gives NaN here, and the singular solve an arbitrary number.
        CHECK(std::fabs(a - b) <= 1e-6 * (1 + std::fabs(b)));
        CHECK(std::fabs(c - d) <= 1e-4 * (1 + std::fabs(d)));
      }
    }
  }
}

TEST_CASE("skip windows: the values that exist in the last n slots, by every route") {
  std::mt19937 rng(7);
  for (std::size_t n : {1u, 2u, 5u, 20u, 90u}) {
    const auto xs = walk(700, static_cast<unsigned>(n) + 100);
    for (std::size_t min : {std::size_t{1}, n}) {
      ops::Ring ring;
      ring.reset(n + 1);
      ops::SmaSkip sma;
      ops::TsSumSkip sum;
      ops::StdevPopSkip pop;
      ops::StdevSkip sd;
      ops::ZscoreSkip z;
      for (
        auto* s :
        {static_cast<ops::SkipSums*>(&sma), static_cast<ops::SkipSums*>(&sum), static_cast<ops::SkipSums*>(&pop),
          static_cast<ops::SkipSums*>(&sd), static_cast<ops::SkipSums*>(&z)}
      ) {
        s->set(n);
        s->set_min(min);
        s->reset();
      }
      std::vector<double> seen;
      for (const double x0 : xs) {
        const double x = rng() % 5 == 0 ? ops::NaN : x0;
        seen.push_back(x);
        ring.push(x);
        const double a = sma.update(ring);
        const double t = sum.update(ring);
        const double p = pop.update(ring);
        const double s = sd.update(ring);
        const double zu = z.update(ring);
        // The window summed directly.
        double total = 0;
        std::size_t count = 0;
        if (seen.size() >= n) {
          for (std::size_t k = seen.size() - n; k < seen.size(); ++k) {
            if (!std::isnan(seen[k])) {
              total += seen[k];
              ++count;
            }
          }
        }
        const bool defined = seen.size() >= n && count >= min && count > 0;
        CHECK(std::isnan(a) == !defined);
        CHECK(same(a, sma.recompute(ring)));
        CHECK(same(t, sum.recompute(ring)));
        if (defined) {
          CHECK(a == total / static_cast<double>(count));
          CHECK(t == total);
          // On whole numbers the running sums are exact; the two passes agree to rounding.
          CHECK(std::fabs(p - pop.recompute(ring)) <= 1e-9 * (1 + p));
          CHECK(std::isnan(s) == (count < 2));
          if (count == 1) {
            CHECK(p == 0);
          }
          if (count >= 2 && s > 0 && !std::isnan(x)) {
            CHECK(std::fabs(zu - z.recompute(ring)) <= 1e-7);
          }
        }
        if (std::isnan(x)) {
          CHECK(std::isnan(zu));
        }
      }
    }
  }
}

// The reference's table, row by row: in each mode the generated code calls the method named here (the printer's
// tests check that), and each method computes the algorithm the table names, to the bit, on prices in cents.
TEST_CASE("each indicator's arithmetic is the algorithm the reference names") {
  const std::size_t n = 20;
  const auto xs = cents(400, 11);
  ops::Ring ring;
  ring.reset(n + 2);
  ops::Sma sma;
  ops::SmaExact sma_exact;
  ops::TsSum sum;
  ops::RsiCutler rsi;
  ops::Stdev sd;
  ops::StdevPop pop;
  ops::Zscore z;
  ops::Ema ema;
  ops::Rsi wilder;
  for (
    auto* w :
    {static_cast<ops::Window*>(&sma), static_cast<ops::Window*>(&sum), static_cast<ops::Window*>(&rsi),
      static_cast<ops::Window*>(&sd), static_cast<ops::Window*>(&pop), static_cast<ops::Window*>(&ema),
      static_cast<ops::Window*>(&wilder)}
  ) {
    w->set(n);
  }
  sma_exact.set(n);
  z.set(n);
  // The running sums, written out: add the newest value, subtract the oldest.
  double s = 0;
  double q = 0;
  double up = 0;
  double down = 0;
  double e = 0;
  double gains = 0;
  double losses = 0;
  bool residue = false;
  for (std::size_t i = 0; i < xs.size(); ++i) {
    const double x = xs[i];
    ring.push(x);
    s += x;
    q += x * x;
    if (i >= 1) {
      const double d = x - xs[i - 1];
      (d > 0 ? up : down) += std::fabs(d);
    }
    if (i >= n) {
      const double old = xs[i - n];
      s -= old;
      q -= old * old;
    }
    if (i >= n + 1) {
      const double d = xs[i - n] - xs[i - n - 1];
      (d > 0 ? up : down) -= std::fabs(d);
    }
    // Summed again, oldest first, and two passes.
    double again = 0;
    for (std::size_t k = i + 1 - std::min(i + 1, n); k <= i; ++k) {
      again += xs[k];
    }
    const double mean = again / static_cast<double>(n);
    double squares = 0;
    for (std::size_t k = i + 1 - std::min(i + 1, n); k <= i; ++k) {
      squares += (xs[k] - mean) * (xs[k] - mean);
    }
    const double nd = static_cast<double>(n);
    const bool full = i + 1 >= n;
    // incremental: running sums (ma, roll_sum, rsi_cutler, roll_stdev, roll_stdev_biased, roll_zscore).
    CHECK(same(sma.update(ring), full ? s / nd : ops::NaN));
    CHECK(same(sum.update(ring), full ? s : ops::NaN));
    CHECK(same(rsi.update(ring), i >= n ? (up + down == 0 ? 50 : 100 * up / (up + down)) : ops::NaN));
    CHECK(same(sd.update(ring), full ? std::sqrt((q - s * s / nd) / (nd - 1)) : ops::NaN));
    CHECK(same(pop.update(ring), full ? std::sqrt(std::max(0.0, (q - s * s / nd) / nd)) : ops::NaN));
    const double zd = std::sqrt((q - s * s / nd) / (nd - 1));
    CHECK(same(z.update(ring), full && zd > 0 ? (x - s / nd) / zd : ops::NaN));
    // naive: summed again (ma, roll_sum) and two passes (roll_stdev, roll_stdev_biased, roll_zscore).
    CHECK(same(sma.recompute(ring), full ? mean : ops::NaN));
    CHECK(same(sum.recompute(ring), full ? again : ops::NaN));
    CHECK(same(sd.recompute(ring), full ? std::sqrt(squares / (nd - 1)) : ops::NaN));
    CHECK(same(pop.recompute(ring), full ? std::sqrt(squares / nd) : ops::NaN));
    // exact: no subtraction, so no residue: equal to a sum again up to the order of its additions.
    const double exact = sma_exact.update(x);
    if (full) {
      CHECK(std::fabs(exact - mean) <= 1e-12 * mean);
      residue |= s / nd != mean;
    }
    // ema: its recurrence, in every mode.
    if (i + 1 < n) {
      e += x;
    } else if (i + 1 == n) {
      e = (e + x) / nd;
    } else {
      const double alpha = 2.0 / (nd + 1.0);
      e = alpha * x + (1 - alpha) * e;
    }
    CHECK(same(ema.update(x), i + 1 >= n ? e : ops::NaN));
    // rsi: Wilder's recurrence, in every mode.
    if (i >= 1) {
      const double d = x - xs[i - 1];
      const double gain = d > 0 ? d : 0.0;
      const double loss = d > 0 ? 0.0 : std::fabs(d);
      if (i <= n) {
        gains += gain;
        losses += loss;
        if (i == n) {
          gains /= nd;
          losses /= nd;
        }
      } else {
        gains = (gains * (nd - 1) + gain) / nd;
        losses = (losses * (nd - 1) + loss) / nd;
      }
    }
    const double wilder_value = gains + losses == 0 ? 50 : 100 * (gains / (gains + losses));
    CHECK(same(wilder.update(x), i >= n ? wilder_value : ops::NaN));
  }
  // Prices in cents leave running sums apart from sums again, which is what makes the modes differ at all.
  CHECK(residue);
}

// A day whose price equals its average to the cent: the comparison is decided by the arithmetic, as the
// reference says, and each mode decides it its own way.
TEST_CASE("a tie at decimal equality is decided by the mode's arithmetic") {
  ops::Ring ring;
  ring.reset(3);
  ops::Sma running;
  ops::Sma again;
  ops::SmaExact exact;
  running.set(2);
  again.set(2);
  exact.set(2);
  double incremental = ops::NaN;
  double naive = ops::NaN;
  double subtraction_free = ops::NaN;
  for (const double x : {0.1, 0.2, 0.3}) {
    ring.push(x);
    incremental = running.update(ring);
    naive = again.recompute(ring);
    subtraction_free = exact.update(x);
  }
  // The window is 0.20 and 0.30: in decimal its average is 0.25, and so is the price.
  const double price = 0.25;
  // Running sums keep 0.1's rounding residue after it left: the average comes out above 0.25.
  CHECK(incremental == 0.25000000000000006);
  CHECK(price < incremental);
  // Summed again, and without subtraction, the window holds no residue: no trade on `price < average`.
  CHECK(naive == 0.25);
  CHECK(subtraction_free == 0.25);
  CHECK(!(price < naive));
  CHECK(!(price < subtraction_free));
}

namespace {

// A stand-in for a compiled single-instrument strategy.
struct Slot {
  static constexpr bool reads_bar_history = false;
  atls::atl::InstrumentId instrument_;
  int bars_{0};
  template <class Ctx>
  void on_bar(Ctx&, const atls::atl::strategy::BarEvent&) {
    ++bars_;
  }
};

atls::atl::strategy::BarEvent bar_of(const char* symbol) {
  atls::atl::strategy::BarEvent bar;
  bar.instrument_ = atls::atl::InstrumentId{atls::atl::Country::KR, atls::atl::Venue::COMBINED, symbol};
  return bar;
}

} // namespace

TEST_CASE("a universe forwards each bar to the slot of its instrument") {
  int ctx = 0;
  atls::Universe<Slot> each;
  each.slots_ = {Slot{bar_of("A").instrument_}, Slot{bar_of("B").instrument_}};
  each.on_bar(ctx, bar_of("B"));
  each.on_bar(ctx, bar_of("B"));
  each.on_bar(ctx, bar_of("C"));
  CHECK(each.slots_[0].bars_ == 0);
  CHECK(each.slots_[1].bars_ == 2);
  atls::UniverseBars<Slot> slices;
  slices.slots_ = each.slots_;
  atls::atl::strategy::BarSlice slice;
  slice.bars_ = {bar_of("A"), bar_of("B"), bar_of("C")};
  slices.on_bars(ctx, slice);
  CHECK(slices.slots_[0].bars_ == 1);
  CHECK(slices.slots_[1].bars_ == 3);
  static_assert(!atls::Universe<Slot>::reads_bar_history);
}
