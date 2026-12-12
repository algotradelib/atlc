//! The atls grammar of `docs/reference/syntax.md` as an LR(1) grammar for LALRPOP (`atls.lalrpop`).
//!
//! Building this package generates the parser, and LALRPOP refuses a grammar with a conflict, so a
//! successful build proves the grammar unambiguous. The tests compare it with atlc's hand-written parser,
//! the reference implementation: both accept and refuse the same programs at the syntax stage and build the
//! same tree, except for the forms the hand parser accepts only to explain them later.

use atlc::frontend::ast::{BinOp, Expr, ExprKind, Ident, Program};
use atlc::frontend::lexer::{Tok, lex};
use atlc::frontend::parser::KEYWORDS;

lalrpop_util::lalrpop_mod!(
    #[allow(clippy::all, unused)]
    atls,
    "/atls.rs"
);

/// A terminal of the grammar: keywords and the words reserved in indicators and bounds are told apart
/// from names here, since LALRPOP matches tokens by pattern.
#[derive(Clone, Debug, PartialEq)]
pub enum T {
    Num(f64, bool),
    Ident(String),
    /// A string, which no rule takes.
    Str,
    Kw(&'static str),
    P(&'static str),
}

/// Reserved only inside an indicator (`window value update enter leave`), in bounds (`lower upper`), where an
/// item or a function begins (`extern`), or in an order (`buy sell limit`).
pub const CONTEXTUAL: [&str; 11] = [
    "window", "value", "update", "enter", "leave", "lower", "upper", "extern", "buy", "sell", "limit",
];

fn terminal(tok: Tok) -> T {
    match tok {
        Tok::Num(v, int) => T::Num(v, int),
        Tok::Ident(s) => match KEYWORDS.iter().chain(&CONTEXTUAL).find(|k| **k == s) {
            Some(k) => T::Kw(k),
            None => T::Ident(s),
        },
        Tok::Str(_) => T::Str,
        Tok::Punct(p) => T::P(p),
        Tok::Eof => unreachable!("the end of the file is not passed to the parser"),
    }
}

/// Parses with the generated parser: the tree, or `None` when the program is not in the grammar.
pub fn parse(source: &str) -> Option<Program> {
    let tokens = lex(source).ok()?;
    let input = tokens
        .into_iter()
        .filter(|t| t.tok != Tok::Eof)
        .map(|t| Ok::<_, ()>((t.span.start, terminal(t.tok), t.span.end)));
    atls::ProgramParser::new().parse(input).ok()
}

/// An expression read as the instrument of an order: a bare name, without parentheses.
pub(crate) fn instrument(e: Expr) -> Option<Ident> {
    match e.kind {
        ExprKind::Name(name) if e.span.end - e.span.start == name.len() => Some(Ident { name, span: e.span }),
        _ => None,
    }
}

pub(crate) fn bin(op: BinOp, a: Expr, b: Expr) -> Expr {
    let span = a.span.to(b.span);
    Expr {
        kind: ExprKind::Binary(op, Box::new(a), Box::new(b)),
        span,
    }
}
