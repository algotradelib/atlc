//! What the checker produces and the printer reads: parameters, the series DAG (evaluated every bar,
//! children before parents), state, and typed handler statements.

use crate::frontend::ast::{BinOp, HandlerKind, Side, Span, Ty, UnOp};

pub use crate::builtins::{Builtin, CumOp, Ind, PairInd, XsOp};

/// An expression fixed before the run: numbers and params only.
#[derive(Clone, Debug, PartialEq)]
pub enum CExpr {
    /// A whole number: an `int` literal, or one the checker computes (window lengths, lookbacks).
    Num(f64),
    /// A `real` literal (written with `.` or an exponent), so the printer keeps its arithmetic in doubles.
    Real(f64),
    Param(usize),
    Neg(Box<CExpr>),
    Bin(BinOp, Box<CExpr>, Box<CExpr>),
    Max(Vec<CExpr>),
}

impl CExpr {
    pub fn key(&self) -> String {
        format!("{:?}", self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Open,
    High,
    Low,
    Close,
    Volume,
    /// Buyer-initiated volume, from a trade stream.
    BuyVolume,
    /// Seller-initiated volume, from a trade stream.
    SellVolume,
    /// The best bid's price at the bar's end, from a book stream.
    BidPrice,
    /// The best bid's quantity at the bar's end, from a book stream.
    BidQuantity,
    /// The best offer's price at the bar's end, from a book stream.
    AskPrice,
    /// The best offer's quantity at the bar's end, from a book stream.
    AskQuantity,
}

impl Field {
    pub fn name(self) -> &'static str {
        match self {
            Field::Open => "open",
            Field::High => "high",
            Field::Low => "low",
            Field::Close => "close",
            Field::Volume => "volume",
            Field::BuyVolume => "buy_volume",
            Field::SellVolume => "sell_volume",
            Field::BidPrice => "bid_price",
            Field::BidQuantity => "bid_quantity",
            Field::AskPrice => "ask_price",
            Field::AskQuantity => "ask_quantity",
        }
    }

    /// Whether a bar may lack it: `open`, the trade flow and the top of the book.
    pub fn maybe(self) -> bool {
        self == Field::Open || self.flow() || self.book()
    }

    /// Whether it comes from the event's trade flow rather than the bar.
    pub fn flow(self) -> bool {
        matches!(self, Field::BuyVolume | Field::SellVolume)
    }

    /// Whether it comes from the event's top of the book rather than the bar.
    pub fn book(self) -> bool {
        matches!(
            self,
            Field::BidPrice | Field::BidQuantity | Field::AskPrice | Field::AskQuantity
        )
    }
}

/// What an indicator does with an undefined (missing) input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Policy {
    /// The window starts again after the missing value (v0's rule).
    Restart,
    /// The missing value takes its slot in the window but is left out of the result: a mean over the
    /// values that exist, divided by their count.
    Skip,
    /// The indicator is undefined from the first missing value on, for good.
    Poison,
}

impl Policy {
    pub fn from_name(s: &str) -> Option<Policy> {
        Some(match s {
            "restart" => Policy::Restart,
            "skip" => Policy::Skip,
            "poison" => Policy::Poison,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Policy::Restart => "restart",
            Policy::Skip => "skip",
            Policy::Poison => "poison",
        }
    }
}

/// An indicator's missing-value policy, and for `skip` the fewest values that must exist in the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Miss {
    pub policy: Policy,
    pub min: CExpr,
}

impl Default for Miss {
    fn default() -> Self {
        Miss {
            policy: Policy::Restart,
            min: CExpr::Num(1.0),
        }
    }
}

/// When a series value is defined (not NaN).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// From the first bar: close, high, low, volume, constants, and arithmetic on them without `/`.
    Always,
    /// Once its lookback is reached, and from then on: an indicator over an always or eventually
    /// defined input.
    Eventually,
    /// May be undefined on any bar: `open`, a division by something that may be zero.
    Maybe,
}

/// How the program sees instruments.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Mode {
    /// One instrument, fields read bare (`close`).
    #[default]
    Single,
    /// Named inputs from `instruments {}`, fields read qualified (`y.close`); series are one value a bar.
    Named(Vec<String>),
    /// The same program for every instrument the run gives: series per instrument, `xs_*` across them.
    Universe,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NodeKind {
    /// A bar field of an instrument (its index in `instruments {}`, 0 otherwise).
    Field(usize, Field),
    /// A value of `data {}` (its index there), as known by the bar's end.
    Data(usize),
    Num(f64),
    Bool(bool),
    Param(usize),
    Unary(UnOp, usize),
    Binary(BinOp, usize, usize),
    Ternary(usize, usize, usize),
    Call(Builtin, Vec<usize>),
    /// An indicator over one input, its window and its missing-value policy.
    Ind(Ind, usize, CExpr, Miss),
    /// `roll_sum(x, n, min)`: defined once `min` values are in the window.
    Partial(usize, CExpr, CExpr),
    Pair(PairInd, usize, usize, CExpr),
    /// A call of a function of `functions {}`.
    UCall(usize, Vec<usize>),
    /// One value of a user indicator: its definition, series inputs, fixed arguments, policy, value.
    UInd {
        def: usize,
        inputs: Vec<usize>,
        consts: Vec<CExpr>,
        miss: Miss,
        value: usize,
    },
    /// A cross-sectional reduction in a universe's series: over the instruments with a bar this period whose argument
    /// is defined, undefined when there is none.
    Xs(XsOp, usize),
}

impl NodeKind {
    /// The nodes this one reads, in order.
    pub fn inputs(&self) -> Vec<usize> {
        match self {
            NodeKind::Field(..) | NodeKind::Data(_) | NodeKind::Num(_) | NodeKind::Bool(_) | NodeKind::Param(_) => {
                vec![]
            }
            NodeKind::Unary(_, a) | NodeKind::Ind(_, a, _, _) | NodeKind::Partial(a, _, _) | NodeKind::Xs(_, a) => {
                vec![*a]
            }
            NodeKind::Binary(_, a, b) | NodeKind::Pair(_, a, b, _) => vec![*a, *b],
            NodeKind::Ternary(a, b, c) => vec![*a, *b, *c],
            NodeKind::Call(_, args) | NodeKind::UCall(_, args) => args.clone(),
            NodeKind::UInd { inputs, .. } => inputs.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: NodeKind,
    pub ty: Ty,
    pub class: Class,
    pub lookback: CExpr,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub ty: Ty,
    pub default: f64,
    pub lower: Option<(CExpr, String)>,
    pub upper: Option<(CExpr, String)>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct StateVar {
    pub name: String,
    pub ty: Ty,
    pub init: CExpr,
    /// A real state may hold an undefined value when some assignment may be undefined.
    pub maybe: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Local {
    pub name: String,
    pub ty: Ty,
    pub maybe: bool,
    /// Declared at a universe handler's top level: one value per instrument, readable by later statements.
    pub top: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HKind {
    Num(f64),
    Bool(bool),
    Param(usize),
    Node(usize),
    State(usize),
    Local(usize),
    Held,
    /// `y.held` in a program with `instruments {}`.
    HeldOf(usize),
    /// The opening bar's `open`, in `on_open`.
    OpenNow,
    /// A value of `data {}` (its index there), as known by the end of the bar the handler runs on.
    Data(usize),
    /// In a universe handler: this instrument's bars so far.
    Bars,
    /// In a universe handler: the periods so far (bars that entered the series; a point at the open is none).
    Periods,
    /// A cross-sectional value: the operator, its per-instrument argument, and its id.
    Xs(XsOp, Box<HExpr>, usize),
    Keep,
    FillPrice,
    FillQuantity,
    FillBuy,
    Unary(UnOp, Box<HExpr>),
    Binary(BinOp, Box<HExpr>, Box<HExpr>),
    Ternary(Box<HExpr>, Box<HExpr>, Box<HExpr>),
    Call(Builtin, Vec<HExpr>),
    /// A call of a function of `functions {}`.
    UserCall(usize, Vec<HExpr>),
    /// In a function or indicator: an argument.
    UArg(usize),
    /// In an indicator: a state.
    UState(usize),
    /// In an indicator's values: an earlier value.
    UValue(usize),
    /// In an indicator: how many values its window holds (missing ones left out).
    UCount,
    /// In a measure: a value of the equity curve (per point inside a reduction, or one for the replay).
    Curve(Curve),
    /// In a measure: an earlier measure.
    Measure(usize),
    /// In a measure: a reduction over the curve's points of its argument.
    Reduce(CumOp, Box<HExpr>),
}

/// What a measure reads of the finished replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Curve {
    /// The curve's level at a point.
    Equity,
    /// The period return at a point.
    Ret,
    /// The decline from the largest level so far, as a fraction of it.
    Drawdown,
    /// The run's periods per year.
    PeriodsPerYear,
    /// The number of executions.
    Fills,
}

impl Curve {
    /// One value per point of the curve, read inside a reduction.
    pub fn per_point(self) -> bool {
        matches!(self, Curve::Equity | Curve::Ret | Curve::Drawdown)
    }
}

/// A measure of `measures {}`: one number computed from the finished replay.
#[derive(Clone, Debug)]
pub struct Measure {
    pub name: String,
    pub expr: HExpr,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HExpr {
    pub kind: HKind,
    pub ty: Ty,
    /// May be undefined at run time (NaN for a real, unknown for a bool).
    pub maybe: bool,
}

#[derive(Clone, Debug)]
pub enum HStmt {
    Local {
        id: usize,
        value: HExpr,
    },
    Assign {
        state: usize,
        value: HExpr,
    },
    /// The instrument (index in `instruments {}`, 0 otherwise) and the shares.
    Target(usize, HExpr),
    /// One order: the instrument as in `Target`, the shares and the program's own limit price.
    Order {
        side: Side,
        inst: usize,
        quantity: HExpr,
        limit: Option<HExpr>,
    },
    If {
        cond: HExpr,
        then: Vec<HStmt>,
        els: Vec<HStmt>,
    },
    For {
        var: usize,
        from: CExpr,
        to: CExpr,
        body: Vec<HStmt>,
    },
    /// In a function: `return x;`.
    Return(HExpr),
    /// In an indicator: assigns a state.
    UAssign {
        state: usize,
        value: HExpr,
    },
    /// In a function or indicator: a loop over bounds computed once (whole numbers, so it ends).
    UFor {
        var: usize,
        from: HExpr,
        to: HExpr,
        body: Vec<HStmt>,
    },
}

/// A function of `functions {}`, checked. It runs only on defined arguments: an undefined real or bool
/// argument makes the call undefined without running the body.
#[derive(Clone, Debug)]
pub struct FnIr {
    pub name: String,
    pub args: Vec<(String, Ty)>,
    pub ret: Ty,
    pub body: Vec<HStmt>,
    pub locals: Vec<Local>,
    /// The body may return an undefined value even on defined arguments.
    pub may_undef: bool,
    /// `extern`: the body is the C++ function `atls::user::NAME`.
    pub external: bool,
}

/// A state of a user indicator.
#[derive(Clone, Debug)]
pub struct UStateIr {
    pub name: String,
    pub ty: Ty,
    pub init: HExpr,
    pub maybe: bool,
}

/// A value of a user indicator.
#[derive(Clone, Debug)]
pub struct UValueIr {
    pub name: String,
    pub ty: Ty,
    pub expr: HExpr,
}

/// A user indicator, checked. Real arguments are series (the window holds them), int arguments fixed.
#[derive(Clone, Debug)]
pub struct IndIr {
    pub name: String,
    pub args: Vec<(String, Ty)>,
    /// The window's name, its length as written (for call sites) and over the fixed arguments.
    pub window: Option<(String, crate::frontend::ast::Expr, HExpr)>,
    pub warmup: Option<(crate::frontend::ast::Expr, HExpr)>,
    pub states: Vec<UStateIr>,
    pub update: Vec<HStmt>,
    /// The locals naming each series argument, and the body.
    pub enter: Option<(Vec<usize>, Vec<HStmt>)>,
    pub leave: Option<(Vec<usize>, Vec<HStmt>)>,
    pub values: Vec<UValueIr>,
    pub locals: Vec<Local>,
    /// Int arguments known to be at least 1 at every call (the window's length when it is one argument).
    pub nonzero: Vec<usize>,
    /// Some part reads `w.count`.
    pub uses_count: bool,
    /// `extern`: the body is the C++ class `atls::user::NAME`, and the values are its accessors.
    pub external: bool,
}

impl IndIr {
    /// The positions of the series (real) arguments.
    pub fn series_args(&self) -> Vec<usize> {
        (0..self.args.len()).filter(|&i| self.args[i].1 == Ty::Real).collect()
    }
    /// The positions of the fixed (int) arguments.
    pub fn const_args(&self) -> Vec<usize> {
        (0..self.args.len()).filter(|&i| self.args[i].1 == Ty::Int).collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Handlers {
    pub on_start: Option<Vec<HStmt>>,
    pub on_bar: Option<Vec<HStmt>>,
    pub on_fill: Option<Vec<HStmt>>,
    pub on_stop: Option<Vec<HStmt>>,
    pub on_open: Option<Vec<HStmt>>,
    pub on_close: Option<Vec<HStmt>>,
}

impl Handlers {
    pub fn get(&self, k: HandlerKind) -> &Option<Vec<HStmt>> {
        match k {
            HandlerKind::OnStart => &self.on_start,
            HandlerKind::OnBar => &self.on_bar,
            HandlerKind::OnFill => &self.on_fill,
            HandlerKind::OnStop => &self.on_stop,
            HandlerKind::OnOpen => &self.on_open,
            HandlerKind::OnClose => &self.on_close,
            HandlerKind::User | HandlerKind::Measures => &None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Ir {
    pub params: Vec<Param>,
    pub nodes: Vec<Node>,
    pub series: Vec<(String, usize)>,
    pub state: Vec<StateVar>,
    pub locals: Vec<Local>,
    pub warmup: Option<CExpr>,
    /// The history a live runner requests, including the newest decision bar: the warm-up, or more where a window decides before it is whole.
    pub history: CExpr,
    pub handlers: Handlers,
    pub uses_held: bool,
    /// Whether a handler has `buy` or `sell`.
    pub orders: bool,
    /// Nodes read by a handler other than `on_bar`, kept in members.
    pub kept: Vec<usize>,
    /// Nodes any handler reads, and everything they depend on.
    pub live: Vec<bool>,
    pub warnings: Vec<crate::frontend::diag::Diag>,
    pub mode: Mode,
    /// `on_open`/`on_close` instead of `on_bar`: run on the bars that open and close each session.
    pub session: bool,
    /// The names in `data {}`, in order.
    pub data: Vec<String>,
    /// How many `xs_*` values the handlers compute.
    pub xs_count: usize,
    /// The program's missing-value policy (`options { missing = ...; }`), restart by default.
    pub missing: Policy,
    /// A universe whose policy is skip or poison: every instrument takes every period, and a period
    /// without its bar is a row of undefined values (restart keeps each instrument on its own bars).
    pub period_clock: bool,
    pub functions: Vec<FnIr>,
    pub indicators: Vec<IndIr>,
    /// The measures of `measures {}`, in order.
    pub measures: Vec<Measure>,
}

impl Ir {
    /// Whether a computed value reads a book field (`bid_price` and the like): an unread series does not count.
    pub fn reads_book(&self) -> bool {
        self.nodes
            .iter()
            .zip(&self.live)
            .any(|(n, live)| *live && matches!(n.kind, NodeKind::Field(_, f) if f.book()))
    }
}

impl Default for Ir {
    fn default() -> Self {
        Ir {
            params: vec![],
            nodes: vec![],
            series: vec![],
            state: vec![],
            locals: vec![],
            warmup: None,
            history: CExpr::Num(1.0),
            handlers: Handlers::default(),
            uses_held: false,
            orders: false,
            kept: vec![],
            live: vec![],
            warnings: vec![],
            mode: Mode::Single,
            session: false,
            data: vec![],
            xs_count: 0,
            missing: Policy::Restart,
            period_clock: false,
            functions: vec![],
            indicators: vec![],
            measures: vec![],
        }
    }
}
