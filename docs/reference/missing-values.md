# Missing values

A value is missing when its bar is absent or the value is NaN.
An infinity is not missing (it comes from arithmetic overflow; a division by zero is undefined instead), and `target` refuses it.
How a window treats a missing value is a property of the strategy, because it changes decisions.

```atls
options { missing = skip; } // the program's default
series { real z = roll_zscore(close, 20, missing = restart); } // one indicator's own policy
```

| Policy | A window with a missing value |
| --- | --- |
| `restart` (default) | starts again after it: the indicator is undefined until the window is full of values |
| `skip` | uses the values present: once n slots have passed, it is defined when at least `min` of them hold a value (`min = 1` by default; a smaller `min` never shortens the n slots) |
| `poison` | is undefined from then on, for the rest of the run; a series' own warm-up does not poison it |

## Per indicator

| Built-in | Policies | Under `skip` |
| --- | --- | --- |
| `ma`, `roll_sum` | `restart`, `skip`, `poison` | mean or sum of the values present |
| `roll_stdev`, `roll_stdev_biased` | `restart`, `skip`, `poison` | over the values present; `roll_stdev` needs at least two |
| `roll_zscore` | `restart`, `skip`, `poison` | needs a positive deviation and a defined newest value |
| `lag`, `x[k]` | `restart`, `skip`, `poison` | the value in that exact slot, which may be missing; `min =` is refused |
| `ema` | `restart`, `skip`, `poison` | a missing value is ignored and the previous output kept; defined once n values have been seen; `min =` is refused |
| `rsi`, `rsi_cutler`, `roll_max`, `roll_min` | `restart`, `poison` | not available |
| `roll_ols`, `roll_sum(x, n, m)` | always `restart` | not available; another program default does not change them, and a `missing =` argument is refused |
| an external indicator | `restart`, `poison` | not available: a call under a program default of `skip` must state another policy ([functions and indicators](functions-and-indicators.md), "External C++") |

Under `skip` the lookback of `ma`, `roll_sum`, `roll_stdev`, `roll_stdev_biased` and `roll_zscore` is max(n, L + min - 1), with L the input's lookback; `lag` keeps L + k.
For `ema` the lookback is a lower bound only: the value is defined once n values have been seen, however many periods that takes.
Refusing `min =` on `lag` and `ema` is intended behaviour (the prototype accepted and ignored it).

A measure's reductions skip undefined values and take no policy: neither a `missing =` argument nor `options { missing }` applies to them ([built-ins](builtins.md), "Reductions").

## In universes

Under `skip` and `poison`, a universe runs on a period clock: every instrument takes every period ([instruments](instruments.md)).
Under `restart`, each instrument runs on its own bars.

A shared series (a cross-sectional reduction in `series {}`, and what reads only such values) moves once per period delivered to the universe, under every policy, and its windows take the same policies over it: a period with no member makes a reduction undefined, which restarts a `restart` window, takes its slot in a `skip` window and latches a `poison` one at or after its input's lookback (before it, the window restarts: after two empty periods, `roll_sum(xs_sum(close[2]), 1, missing = poison)` first has a value in the third if an instrument with a bar then has a defined `close[2]`).
A `poison` window or indicator latches when any of its inputs is missing at or after the largest of their lookbacks, counted on its own clock (delivered periods for a shared one, the instrument's for one per instrument); its own warm-up is not a missing value.
Only windows and indicators latch: a reduction or an arithmetic expression whose input was missing is defined again on the next defined input.

For comparison with other tools: `skip` is how Chan's MATLAB `smartMovingAvg` and `smartMovingStd` treat missing values; `restart` is pandas' `rolling` with its default minimum; `poison` is what a running sum that adds a NaN does.
