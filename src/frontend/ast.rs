//! The syntax tree, as parsed. Every node keeps its byte span for diagnostics.

/// A byte range in the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Span { start, end }
    }
    pub fn to(self, other: Span) -> Span {
        Span::new(self.start.min(other.start), self.end.max(other.end))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Int,
    Real,
    Bool,
}

impl Ty {
    pub fn name(self) -> &'static str {
        match self {
            Ty::Int => "int",
            Ty::Real => "real",
            Ty::Bool => "bool",
        }
    }
    pub fn numeric(self) -> bool {
        matches!(self, Ty::Int | Ty::Real)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

impl BinOp {
    pub fn text(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::And => "and",
            BinOp::Or => "or",
        }
    }
    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    /// A number; `true` when written without a decimal point or exponent (an int literal).
    Num(f64, bool),
    Bool(bool),
    Name(String),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(Ident, Vec<Expr>),
    /// `x[k]`: sugar for `lag(x, k)`.
    Index(Box<Expr>, Box<Expr>),
    /// `fill.price`
    Field(Ident, Ident),
    /// `name = value` as a call's argument: `ma(close, 20, missing = skip)`.
    Named(Ident, Box<Expr>),
    /// `mean_sd(close, 20).sd`: one value of an indicator (`roll_ols(y, x, 20).slope`).
    Member(Box<Expr>, Ident),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParamDecl {
    pub ty: Ty,
    pub ty_span: Span,
    pub lower: Option<Expr>,
    pub upper: Option<Expr>,
    pub name: Ident,
    pub default: Expr,
    pub span: Span,
}

/// `real announced;` in `data {}`: a value from outside the bars, read as the latest known.
#[derive(Clone, Debug, PartialEq)]
pub struct DataDecl {
    pub ty: Ty,
    pub ty_span: Span,
    pub name: Ident,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VarDecl {
    pub ty: Ty,
    pub ty_span: Span,
    pub name: Ident,
    pub init: Expr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Local(VarDecl),
    Assign {
        name: Ident,
        value: Expr,
        span: Span,
    },
    /// `target(x);`, or `target(y, x);` naming an instrument of `instruments {}`.
    Target {
        inst: Option<Ident>,
        value: Expr,
        span: Span,
    },
    /// `buy(5);`, `sell(y, 5);` or `buy(5, limit = p);`: one order.
    Order {
        side: Side,
        inst: Option<Ident>,
        quantity: Expr,
        limit: Option<Expr>,
        span: Span,
    },
    If {
        cond: Expr,
        then: Vec<Stmt>,
        els: Option<Vec<Stmt>>,
        span: Span,
    },
    For {
        var: Ident,
        from: Expr,
        to: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    /// Parsed only to be refused with a clear message.
    While {
        cond: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    /// `return x;`, in a function of `functions {}`.
    Return {
        value: Expr,
        span: Span,
    },
    Expr {
        expr: Expr,
        span: Span,
    },
}

/// An order's side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    /// The statement's word.
    pub fn name(self) -> &'static str {
        match self {
            Side::Buy => "buy",
            Side::Sell => "sell",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HandlerKind {
    OnStart,
    OnBar,
    OnFill,
    OnStop,
    /// At the session's open: only today's `open` is known; series hold the last close's values.
    OnOpen,
    /// At the session's close, after the day's series; a target fills at the close.
    OnClose,
    /// The body of a function of `functions {}` or of a user indicator: sees only its own names.
    User,
    /// A measure's expression, computed after the replay: sees the curve and earlier measures.
    Measures,
}

impl HandlerKind {
    pub fn name(self) -> &'static str {
        match self {
            HandlerKind::OnStart => "on_start",
            HandlerKind::OnBar => "on_bar",
            HandlerKind::OnFill => "on_fill",
            HandlerKind::OnStop => "on_stop",
            HandlerKind::OnOpen => "on_open",
            HandlerKind::OnClose => "on_close",
            HandlerKind::User => "a function or indicator",
            HandlerKind::Measures => "measures",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Params(Vec<ParamDecl>, Span),
    Series(Vec<VarDecl>, Span),
    State(Vec<VarDecl>, Span),
    Handler(HandlerKind, Vec<Stmt>, Span),
    /// `instruments { y; x; }`: named inputs, read as `y.close`.
    Instruments(Vec<Ident>, Span),
    /// `universe {}`: the same program for every instrument the run gives, with cross-sectional operators.
    Universe(Span),
    /// `data { real announced; }`: values from outside the bars, each read as the latest known by a bar's end.
    Data(Vec<DataDecl>, Span),
    /// `options { missing = skip; warmup = n + 1; }`: choices that are part of the strategy (they change decisions).
    Options(Vec<(Ident, Expr)>, Span),
    /// `functions { real clip(real z, real cap) { ... } }`: pure functions.
    Functions(Vec<FunctionDef>, Span),
    /// `indicator mean_sd(real x, int n) { ... }`: a streaming indicator for `series {}`.
    Indicator(IndicatorDef),
    /// `measures { real sharpe = cum_mean(ret) / cum_stdev(ret); }`: numbers computed from the finished replay.
    Measures(Vec<VarDecl>, Span),
}

/// A typed argument of a function or indicator.
#[derive(Clone, Debug, PartialEq)]
pub struct Arg {
    pub ty: Ty,
    pub name: Ident,
}

/// `real clip(real z, real cap) { ... }`, or `extern real clip(real z, real cap);`, whose body is the C++ function
/// `atls::user::clip` (its `body` is empty).
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionDef {
    pub ret: Ty,
    pub name: Ident,
    pub args: Vec<Arg>,
    pub body: Vec<Stmt>,
    pub external: bool,
    pub span: Span,
}

/// One part of an indicator's body.
#[derive(Clone, Debug, PartialEq)]
pub enum IndPart {
    /// `window w[n];`: the last n values of the indicator's real arguments, with the missing-value policy.
    Window { name: Ident, size: Expr, span: Span },
    /// `state real s = 0;`
    State(VarDecl),
    /// `update { ... }`: once a step, before the window takes the step's values.
    Update(Vec<Stmt>, Span),
    /// `enter(v) { ... }`: a value enters the window (never a missing one).
    Enter(Vec<Ident>, Vec<Stmt>, Span),
    /// `leave(v) { ... }`: a value leaves the window.
    Leave(Vec<Ident>, Vec<Stmt>, Span),
    /// `value real mean = ...;`: what the indicator reports after each step.
    Value(VarDecl),
    /// `warmup n;`: steps before the values are defined, for an indicator without a window.
    Warmup(Expr, Span),
    /// `value real slope;` in an external indicator: a value its C++ class reports.
    ExternValue(Ty, Span, Ident),
}

/// `indicator NAME(real x, int n) { ... }`: real arguments are series, int arguments are fixed.
/// With `extern`, the body is the C++ class `atls::user::NAME` and the parts are `warmup` and `ExternValue`.
#[derive(Clone, Debug, PartialEq)]
pub struct IndicatorDef {
    pub name: Ident,
    pub args: Vec<Arg>,
    pub parts: Vec<IndPart>,
    pub external: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Program {
    pub items: Vec<Item>,
}
