# atlc

<!-- badges: start -->
[![Release](https://img.shields.io/github/v/release/algotradelib/atlc)](https://github.com/algotradelib/atlc/releases/latest)
[![rust-check](https://github.com/algotradelib/atlc/actions/workflows/rust-check.yaml/badge.svg?branch=main)](https://github.com/algotradelib/atlc/actions/workflows/rust-check.yaml?query=branch%3Amain)
[![cpp-check](https://github.com/algotradelib/atlc/actions/workflows/cpp-check.yaml/badge.svg?branch=main)](https://github.com/algotradelib/atlc/actions/workflows/cpp-check.yaml?query=branch%3Amain)
[![codecov](https://codecov.io/gh/algotradelib/atlc/graph/badge.svg)](https://codecov.io/gh/algotradelib/atlc)
<!-- badges: end -->

The compiler for atls, a short strategy language for [algotradelib](https://github.com/algotradelib/algotradelib).
You write a strategy in a few checked blocks; `atlc` turns it into a C++ strategy for the library's runner.
In the prototype, compiled strategies ran as fast in a backtest as the same strategies written by hand in C++.

```atls
// Buy when the price falls well below its recent mean; sell when it comes back.
params {
  int<lower=2> lookback = 20;
  real<lower=0> entry = 2;
  real exit = 0;
  int<lower=0> quantity = 100;
}
series {
  real z = roll_zscore(close, lookback);
}
on_bar {
  if (z < -entry) {
    target(quantity);
  } else if (z > exit) {
    target(0);
  }
}
```

Status: in development, before its first release; the language may change without notice.

```sh
atlc check mean-reversion.atls # parse and check
atlc build mean-reversion.atls -o mean-reversion.hpp # write the C++ strategy
atlc reference # the language reference
```

To backtest or trade a program from the command line, use [cmdatl](https://github.com/algotradelib/cmdatl).
To compile it in your own C++ project, see [the generated C++](docs/reference/generated-code.md).
More programs are in [`examples/`](examples).

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/algotradelib/install/main/install.sh | sh -s -- atlc
```

The [installer](https://github.com/algotradelib/install) has the supported systems and the options.
With Rust, `cargo install --git https://github.com/algotradelib/atlc` builds it instead.

Compiling the C++ it writes needs a C++17 compiler and [algotradelib](https://github.com/algotradelib/algotradelib#install).

## The language

| Block | What it holds |
| --- | --- |
| `params {}` | Typed parameters with bounds |
| `series {}` | Values computed every bar, with built-in indicators such as `ma` and `roll_zscore` |
| `state {}` | Values kept from bar to bar |
| `on_bar`, `on_fill`, ... | Handlers, which state a `target` position or send orders with `buy` and `sell` |
| `instruments {}`, `universe {}` | Several instruments |
| `functions {}`, `indicator` | Your own functions and indicators |

A program cannot read a future bar.
The [language reference](docs/reference/README.md) has the rest.

![atlc and algotradelib](docs/architecture.png)

## Acknowledgements

This project was developed with the assistance of generative AI tools.

## Disclaimer

atlc is released under the MIT license; see [LICENSE](LICENSE).
The software is provided as is, without warranty of any kind, and the authors are not liable for any loss, including trading losses, arising from its use.
Nothing in this repository is investment advice.
