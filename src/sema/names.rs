//! Names and blocks: declarations, reserved names, unknown names with suggestions, and each block kind at most once.

use crate::builtins;
use crate::frontend::ast::*;
use crate::frontend::diag::{Code, Diag};

use super::*;

/// The bar fields.
const FIELDS: [&str; 11] = [
    "open",
    "high",
    "low",
    "close",
    "volume",
    "buy_volume",
    "sell_volume",
    "bid_price",
    "bid_quantity",
    "ask_price",
    "ask_quantity",
];

/// The names no declaration may take: every built-in's, and the language's own.
pub(super) fn is_reserved(name: &str) -> bool {
    builtins::is_builtin_name(name)
        || FIELDS.contains(&name)
        || ["held", "keep", "fill", "lower", "upper", "bars", "periods"].contains(&name)
}

/// The keywords and alternative tokens of C++20, and `final`, `override`, `import`, `module`.
const CPP_KEYWORDS: &str = "alignas alignof and and_eq asm auto bitand bitor bool break case catch char char8_t char16_t \
    char32_t class compl concept const consteval constexpr constinit const_cast continue co_await co_return co_yield \
    decltype default delete do double dynamic_cast else enum explicit export extern false final float for friend goto if \
    import inline int long module mutable namespace new noexcept not not_eq nullptr operator or or_eq override private \
    protected public register reinterpret_cast requires return short signed sizeof static static_assert static_cast \
    struct switch template this thread_local throw true try typedef typeid typename union unsigned using virtual void \
    volatile wchar_t while xor xor_eq";

pub(super) fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            cur[j] = (prev[j] + 1)
                .min(cur[j - 1] + 1)
                .min(prev[j - 1] + if a[i - 1] == b[j - 1] { 0 } else { 1 });
        }
        prev = cur;
    }
    prev[b.len()]
}

impl Checker<'_> {
    pub(super) fn declare(&mut self, ident: &Ident, name: Name) -> bool {
        if !self.not_reserved(ident) {
            return false;
        }
        if let Some((_, prev)) = self.names.get(&ident.name) {
            let prev = *prev;
            self.err(
                Diag::new(
                    Code::DuplicateName,
                    format!("`{}` is declared twice", ident.name),
                    ident.span,
                    "second declaration",
                )
                .also(prev, "first declared here"),
            );
            return false;
        }
        self.names.insert(ident.name.clone(), (name, ident.span));
        true
    }

    /// Refuses a built-in's name (or `lower`, `upper`) for anything a program declares: also arguments,
    /// loop variables, the names `enter` and `leave` give their values, and an indicator's window and states
    /// (the prototype checked only the top-level declarations and locals). An indicator's values are read as
    /// `ind(...).name` and may take a built-in's name (`value real ema`).
    pub(super) fn not_reserved(&mut self, ident: &Ident) -> bool {
        if is_reserved(&ident.name) {
            self.err(Diag::new(
                Code::BuiltInName,
                format!("`{}` is a built-in name", ident.name),
                ident.span,
                "choose another name",
            ));
            return false;
        }
        true
    }

    /// Refuses, for a name the C++ of an external indicator or function uses as written, a C++ keyword or a spelling
    /// C++ reserves (`_` and an uppercase letter first, or `__` anywhere).
    pub(super) fn cpp_name(&mut self, ident: &Ident) -> bool {
        let n = ident.name.as_str();
        let reserved = n.contains("__") || n.starts_with('_') && n[1..].starts_with(|c: char| c.is_ascii_uppercase());
        if !reserved && !CPP_KEYWORDS.split_whitespace().any(|k| k == n) {
            return true;
        }
        self.err(
            Diag::new(
                Code::ExternName,
                format!("`{}` cannot name C++ code", n),
                ident.span,
                "choose another name",
            )
            .note(if reserved {
                "C++ reserves names with `__`, or with `_` and an uppercase letter first"
            } else {
                "it is a C++ keyword"
            }),
        );
        false
    }

    pub(super) fn unknown(&mut self, n: &str, span: Span) {
        let mut d = Diag::new(Code::UnknownName, format!("unknown name `{}`", n), span, "not declared");
        let mut best: Option<(&str, usize)> = None;
        // In a measure: the curve and the measures before it; elsewhere: every name but a measure.
        let mut known: Vec<String> = match self.measure {
            Some(i) => self.ir.measures[..i]
                .iter()
                .map(|m| m.name.clone())
                .chain(super::measures::curve_names().map(String::from))
                .collect(),
            None => self
                .names
                .iter()
                .filter(|(_, (name, _))| !matches!(name, Name::Measure(_)))
                .map(|(k, _)| k.clone())
                .chain(FIELDS.iter().chain(&["held", "keep"]).map(|s| s.to_string()))
                .collect(),
        };
        // Sorted, so that of several names at the same distance the suggestion is always the same one.
        known.sort();
        for k in &known {
            let dist = edit_distance(n, k);
            if dist <= 2 && best.is_none_or(|b| dist < b.1) {
                best = Some((k.as_str(), dist));
            }
        }
        if let Some((k, _)) = best {
            d = d.note(format!("did you mean `{}`?", k));
        }
        self.err(d);
    }

    /// Each block kind at most once (`indicator` excepted).
    pub(super) fn duplicate_blocks(&mut self, program: &Program) {
        let mut seen: HashMap<&'static str, Span> = HashMap::new();
        for item in program.items.iter() {
            let (key, span) = match item {
                Item::Params(_, s) => ("params", *s),
                Item::Series(_, s) => ("series", *s),
                Item::State(_, s) => ("state", *s),
                Item::Handler(k, _, s) => (k.name(), *s),
                Item::Instruments(_, s) => ("instruments", *s),
                Item::Universe(s) => ("universe", *s),
                Item::Data(_, s) => ("data", *s),
                Item::Options(_, s) => ("options", *s),
                Item::Functions(_, s) => ("functions", *s),
                Item::Measures(_, s) => ("measures", *s),
                Item::Indicator(_) => continue,
            };
            if let Some(prev) = seen.get(key) {
                self.err(
                    Diag::new(
                        Code::DuplicateBlock,
                        format!("a second `{}`", key),
                        Span::new(span.start, span.start + key.len()),
                        "second",
                    )
                    .also(Span::new(prev.start, prev.start + key.len()), "first here"),
                );
            }
            seen.insert(key, span);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{errors, message, ok};
    use super::edit_distance;
    use crate::frontend::diag::Code;

    #[test]
    fn declarations() {
        assert_eq!(
            errors("params { int close = 1; } on_bar { target(1); }"),
            [Code::BuiltInName]
        );
        assert_eq!(
            errors("params { int lower = 1; } on_bar { target(1); }"),
            [Code::BuiltInName]
        );
        assert_eq!(
            errors("params { int a = 1; } state { int a = 0; } on_bar { target(1); }"),
            [Code::DuplicateName]
        );
        assert_eq!(
            errors("on_bar { int a = 1; int a = 2; target(a); }"),
            [Code::ShadowedName]
        );
        // Every declaration: arguments, loop variables, an indicator's window, states, values and step names
        // (a departure: the prototype accepted these).
        assert_eq!(
            errors("functions { real f(real close) { return close; } } on_bar { target(f(1)); }"),
            [Code::BuiltInName]
        );
        assert_eq!(
            errors("indicator g(real lower) { value real v = lower; } on_bar { target(1); }"),
            [Code::BuiltInName]
        );
        assert_eq!(
            errors("on_bar { for (held in 1:2) { } target(1); }"),
            [Code::BuiltInName]
        );
        assert_eq!(
            errors("functions { real f(real x) { for (keep in 1:2) { } return x; } } on_bar { target(f(1)); }"),
            [Code::BuiltInName]
        );
        assert_eq!(
            errors(
                "indicator g(real x) { window ma[2]; state real abs = 0; enter(log) { abs = log; } leave(upper) { abs = 0; } value real v = abs; } on_bar { target(1); }"
            ),
            [Code::BuiltInName; 4]
        );
        // Values are read as `g(...).ema`, so they may take a built-in's name.
        ok(
            "indicator g(real x) { value real ema = x; value real twice = ema * 2; } series { real a = g(close).ema; } on_bar { target(a); }",
        );
        // Contextual indicator words are names everywhere, even in an indicator.
        ok(
            "indicator g(real window) { value real update = window; } series { real a = g(close); } on_bar { target(a); }",
        );
        // Contextual indicator words are ordinary names outside an indicator.
        ok("params { int<lower=1> window = 3; } series { real value = ma(close, window); } on_bar { target(value); }");
    }

    #[test]
    fn blocks_at_most_once() {
        assert_eq!(
            errors("on_bar { target(1); } on_bar { target(2); }"),
            [Code::DuplicateBlock]
        );
        assert_eq!(
            errors("series { } series { } on_bar { target(1); }"),
            [Code::DuplicateBlock]
        );
        ok(
            "indicator a(real x) { value real v = x; } indicator b(real x) { value real v = x; } \
            series { real p = a(close); real q = b(close); } on_bar { target(p + q); }",
        );
    }

    #[test]
    fn unknown_names_suggest_the_nearest_deterministically() {
        assert_eq!(errors("on_bar { target(clse); }"), [Code::UnknownName]);
        let suggest = |src: &str| crate::check(src).unwrap_err()[0].notes.clone();
        assert_eq!(suggest("on_bar { target(clse); }"), ["did you mean `close`?"]);
        // `ab` and `bb` are both one edit from `cb`: the first in order wins, every time.
        for _ in 0..20 {
            assert_eq!(
                suggest("params { int bb = 1; int ab = 1; } on_bar { target(cb); }"),
                ["did you mean `ab`?"]
            );
        }
        assert!(suggest("on_bar { target(zzzzzz); }").is_empty());
        assert_eq!(message("on_bar { target(zzzzzz); }"), "unknown name `zzzzzz`");
    }

    #[test]
    fn distance() {
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(edit_distance("same", "same"), 0);
    }
}
