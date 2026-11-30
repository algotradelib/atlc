# Instruments

A program sees instruments in one of three ways.

## One instrument (no block)

Bar fields are bare names (`close`); `target(shares)`.
Handlers: `on_start`, `on_bar`, `on_fill`, `on_stop` ([program structure](program-structure.md), "Handlers and when they run").

## Named instruments: `instruments { y; x; }`

- Names are the program's inputs, like Stan's `data {}`; the run maps each to a loaded symbol (cmdatl's `instruments.NAME`).
- Fields are read `y.close`, positions `y.held` (in `on_bar`); targets are `target(y, shares)`.
- Series are one value per period, so they may combine instruments (`real spread = y.close - hedge * x.close;`).
- A period missing any named instrument is skipped.
- `on_fill`, `on_open` and `on_close` are not available.

## A universe: `universe {}`

- The same program runs for every instrument the run gives (or the ones `[instruments]` selects); state is per instrument, and so is every series except the shared values a series reduction makes, which have one history for the universe ("Cross-sectional values in series" below).
- Cross-sectional operators combine instruments at one moment, over the values that are defined: `xs_mean(x)`, `xs_sum(x)`, `xs_count(x)`, `xs_rank(x)`.
  In a handler they combine the active instruments, those the handler runs for (that period's bar, past the warm-up, in `on_open` an opening price, and a holding that can be read when the program reads `held`), and are allowed only at the top level, never under `if` or `for`; in `series {}`, see "Cross-sectional values in series" below.
  A statement's reductions are computed, over every active instrument, before the statement runs on any of them, whatever the conditions around them (`c ? xs_sum(x) : keep`, `c and xs_mean(x) > 0`): a condition cannot guard what a reduction evaluates, so an `int` overflow in its argument stops the run even where no instrument takes that arm.
- Each top-level statement of a handler runs across every instrument before the next statement.
- `periods` counts every period so far (a point at the open is none); `bars` counts this instrument's periods (see below).
- Missing bars follow the program's missing-value policy ([missing values](missing-values.md)):
  - under `restart`, each instrument runs on its own bars, and `bars` counts them;
  - under `skip` and `poison`, every instrument takes every period: a period without its bar is a row of undefined values that advances the series and `bars` (so `bars == periods`), but does not run that instrument's handlers or count it in cross-sectional operators.
- `on_fill`, `on_start` and `on_stop` are not available.

### Cross-sectional values in series

A universe's series may call the cross-sectional operators, so that a value across instruments has a history (`lag(xs_sum(x), 1)`, `roll_zscore(xs_sum(x), n)`); one-instrument and named programs must not.
The checker infers each series' kind; nothing is declared:

| Kind | Made by | Value |
| --- | --- | --- |
| per instrument | bar fields, `data {}`, and what reads them | one per instrument |
| shared | `xs_sum`, `xs_mean`, `xs_count`, and an expression of shared values, literals and parameters | one per period, the same for every instrument |
| per instrument after a cross-section | `xs_rank`, and anything that reads a per-instrument value after a cross-section (`abs(xs_rank(x))`, `xs_sum(x) + close`) | one per instrument |

- Any node with a per-instrument operand is per instrument; literals, parameters and pure expressions of them (`p * 2`) take no side, so `ma(xs_sum(x) + p * 2, n)` is shared.
  A window or lag over literals and parameters alone (`lag(p, 1)`) is per instrument, as before, and so is what reads it.
  The same holds for every input of `?:`, calls, `roll_ols` and user indicators: an indicator over shared values (with literals and parameters) is one for the program, one over any per-instrument value one per instrument, and all values of one call read one instance.
- A reduction's members are the instruments with a bar this period whose argument is defined: not the handlers' active instruments, so a reduction counts an instrument before its warm-up, and before its argument's lookback where the argument is defined anyway (`xs_sum(defined(close[3]) ? close[3] : 0)` adds 0).
  Under `skip` and `poison` an instrument without this period's bar is no member, even where its `data {}` value is defined.
- A period with no member makes `xs_sum` and `xs_count` undefined, where a handler's are 0 (a sum of members that is 0 stays defined); `xs_mean` and `xs_rank` are undefined there, as in handlers.
  `xs_count` counts the defined arguments, zeros included.
  `xs_rank` ranks from 1 in ascending order, equal values by universe order (not by the slice's order); sums add in universe order.
- A reduction is one level deeper than its argument (a rank, then a sum over the top k is two): each period computes the reductions of each depth over the values of the depths before, so a sum over the top k reads the same period's ranks.
- Clocks: a shared value moves once per period delivered to the universe (a slice; a point at the open moves nothing); a per-instrument value moves on its instrument's clock (above, "Missing bars").
  Under `restart` an instrument without this period's bar keeps every value, ranks included, and its windows do not move; under `skip` and `poison` it takes an undefined rank and its later values move with the period.
- Series stay computed every period, conditions around a reduction included; `on_bar` and `on_close` run after the last depth, `on_open` before the opening bar enters any series (so it reads the last period's values), and each reads a shared value like any series.

## Session handlers: `on_open` and `on_close`

- Universe programs only, instead of `on_bar`: either or both.
- They run on whatever bars the run feeds, by the run's session window (the library's `SessionEdges`): `on_open` on the bar that opens each session, `on_close` on the bar that closes it.
  - On minute or hourly bars, the session's first bar (known at its end, a period after the open) and the first bar whose period holds the close: of start-stamped KRX minute bars the 15:29 bar (15:29 to 15:30), of end-stamped ones the bar stamped 15:30.
  - On daily bars split at the open (cmdatl's `bars.open_point`), the point at the open and the day's bar at the close.
  - On plain daily bars a session is one bar, which runs both: `on_open`'s targets are replaced by `on_close`'s, so cmdatl asks for `bars.open_point` or intraday bars.
  - A session with no bar reaching its close runs no `on_close`.
- In `on_open`, only the opening bar's `open` is new: reading its `close`, `high` or `low` must not compile, and series hold the values of the bar before it (a shared series, those of the last period before the open); the bar enters the series after `on_open`.
- A point at the open (one price, a daily bar stamped at the open) enters no series; every other bar does, whether or not a handler runs on it.
- `held` may be read in both.
- When a target fills is the run's fill rule: at the next bar's open by default, or at the price the handler decided on with a decision-close rule (cmdatl's `fill_header` and `fill_function`).

Not available yet: session handlers for one-instrument and named programs, and with `on_bar` in one program.
