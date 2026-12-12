//! The C++ printer: one struct per program that passes `ATL_ASSERT_STRATEGY`, calling only into the runtime
//! (`atls/ops.hpp`) for rings and indicators.

use std::collections::HashMap;
use std::fmt::Write;

use crate::builtins;
use crate::frontend::ast::{BinOp, Side, Ty, UnOp};
use crate::ir::*;

use super::{Indicators, Options};

/// A ring: its member name, its input node, and the indicators reading it with the slots each needs beyond its
/// window.
type RingOwner = (String, usize, Vec<(usize, i64)>);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Repr {
    Plain,
    Checked,
}

/// Who owns a node of a universe with a series reduction, and on whose clock it moves.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Own {
    /// Literals, parameters and pure expressions of them: no clock, computed once a period in the strategy.
    Neutral,
    /// One value a period for every instrument (`xs_sum`, and what reads only such values): the strategy's member.
    Shared,
    /// One value per instrument (bar fields, `xs_rank`, and what reads one): the lane's member, on the lane's clock.
    Lane,
}

/// A universe with a live series reduction: each node's owner and depth (a reduction is one deeper than its argument,
/// any other node as deep as its deepest input).
struct Staged {
    own: Vec<Own>,
    depth: Vec<usize>,
    /// The deepest live node.
    top: usize,
}

impl Staged {
    /// `None` when no live node is a series reduction: the universe is printed as it was before series reductions.
    fn of(ir: &Ir) -> Option<Staged> {
        let n = ir.nodes.len();
        if !(0..n).any(|i| ir.live[i] && matches!(ir.nodes[i].kind, NodeKind::Xs(..))) {
            return None;
        }
        let (mut own, mut depth) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for node in &ir.nodes {
            let inputs = node.kind.inputs();
            let deepest = inputs.iter().map(|&a| depth[a]).max().unwrap_or(0);
            let joined = if inputs.iter().any(|&a| own[a] == Own::Lane) {
                Own::Lane
            } else if inputs.iter().any(|&a| own[a] == Own::Shared) {
                Own::Shared
            } else {
                Own::Neutral
            };
            let (d, o) = match &node.kind {
                NodeKind::Field(..) | NodeKind::Data(_) => (0, Own::Lane),
                NodeKind::Num(_) | NodeKind::Bool(_) | NodeKind::Param(_) => (0, Own::Neutral),
                NodeKind::Xs(XsOp::Rank, _) => (deepest + 1, Own::Lane),
                NodeKind::Xs(..) => (deepest + 1, Own::Shared),
                NodeKind::Unary(..)
                | NodeKind::Binary(..)
                | NodeKind::Ternary(..)
                | NodeKind::Call(..)
                | NodeKind::UCall(..) => (deepest, joined),
                // A window over neutral values alone moves on the lane's clock, as it did before.
                NodeKind::Ind(..) | NodeKind::Partial(..) | NodeKind::Pair(..) | NodeKind::UInd { .. } => {
                    (deepest, if joined == Own::Neutral { Own::Lane } else { joined })
                }
            };
            depth.push(d);
            own.push(o);
        }
        let top = (0..n).filter(|&i| ir.live[i]).map(|i| depth[i]).max().unwrap_or(0);
        Some(Staged { own, depth, top })
    }
}

/// A series reduction's value from this period's scan (`rs<i>_sum`, `rs<i>_n`): undefined over no member.
fn xs_result(op: XsOp, i: usize) -> String {
    match op {
        XsOp::Sum => format!("(rs{i}_n > 0 ? rs{i}_sum : atls::ops::NaN)"),
        XsOp::Count => format!("(rs{i}_n > 0 ? static_cast<double>(rs{i}_n) : atls::ops::NaN)"),
        XsOp::Mean => format!("(rs{i}_n > 0 ? rs{i}_sum / static_cast<double>(rs{i}_n) : atls::ops::NaN)"),
        XsOp::Rank => unreachable!("a rank is scattered into the lanes"),
    }
}

#[derive(Clone, Debug)]
struct V {
    code: String,
    ty: Ty,
    repr: Repr,
}

/// The runtime's checked integer operation for `+`, `-` or `*`.
fn int_op(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "add",
        BinOp::Sub => "sub",
        _ => "mul",
    }
}

/// A condition without the parentheses around the whole of it, for `if (...)`.
fn bare(code: &str) -> &str {
    let Some(inner) = code.strip_prefix('(').and_then(|c| c.strip_suffix(')')) else {
        return code;
    };
    let mut depth = 0i32;
    for ch in inner.chars() {
        depth += match ch {
            '(' => 1,
            ')' => -1,
            _ => 0,
        };
        if depth < 0 {
            return code;
        }
    }
    inner
}

fn checked(v: &V) -> String {
    match (v.ty, v.repr) {
        (Ty::Bool, Repr::Plain) => format!("({} ? 1.0 : 0.0)", v.code),
        (Ty::Int, _) => format!("static_cast<double>({})", v.code),
        _ => v.code.clone(),
    }
}

fn plain(v: &V) -> String {
    match (v.ty, v.repr) {
        (Ty::Bool, Repr::Checked) => format!("({} != 0)", v.code),
        _ => v.code.clone(),
    }
}

fn num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else if v.is_infinite() {
        if v > 0.0 {
            "std::numeric_limits<double>::infinity()".into()
        } else {
            "-std::numeric_limits<double>::infinity()".into()
        }
    } else {
        // Debug prints the shortest text that reads back as the same double: `0.05`, `1e300`.
        format!("{:?}", v)
    }
}

/// A whole number as a C++ integer literal: every `int` the language accepts (up to 9e15) prints as digits, and one
/// past 32 bits as a `long long` (`LL`): MSVC types an unsuffixed decimal literal that does not fit its 32-bit `long`
/// as `unsigned long`, so `-3037000499` would negate an unsigned value.
fn inum(v: f64) -> String {
    let n = v as i64;
    // By magnitude: `-2147483648` is `-` applied to 2147483648, which does not fit 32 bits either.
    if n.unsigned_abs() <= i32::MAX as u64 {
        format!("{n}")
    } else {
        format!("{n}LL")
    }
}

fn dnum(v: f64) -> String {
    let s = num(v);
    if s.chars().all(|c| c.is_ascii_digit() || c == '-') {
        format!("{}.0", s)
    } else {
        s
    }
}

pub struct Printer<'a> {
    ir: &'a Ir,
    o: &'a Options,
    out: String,
    node_repr: Vec<Repr>,
    local_repr: HashMap<usize, Repr>,
    in_on_bar: bool,
    tmp: usize,
    /// Prefix of a lane's members in a universe handler (`L.`), empty elsewhere.
    prefix: String,
    /// Emitting a universe lane's `update`: series are members, assigned rather than declared.
    lane: bool,
    /// The code of each cross-sectional value, by id, once computed.
    xs_code: HashMap<usize, String>,
    /// Members the handlers need (universe: one value per instrument), declared at the end.
    members: Vec<String>,
    /// Inside a function or indicator body: its locals, arguments and states.
    fn_locals: Option<&'a [Local]>,
    uargs: Vec<(String, Ty)>,
    ustates: Vec<(String, Ty)>,
    uvalues: Vec<String>,
    /// Every real and bool three-valued (function and indicator bodies, whatever the arguments).
    force_checked: bool,
    /// In an indicator body: the int arguments known nonzero.
    unonzero_args: Vec<usize>,
    /// A universe with a live series reduction; `None` otherwise.
    staged: Option<Staged>,
    /// With `staged`: the owner, and the depth if one, of the nodes, rings and objects being printed.
    filter: Option<(Own, Option<usize>)>,
    /// With `staged`: printing a lane's member function, which reads the strategy's values through `shared`.
    lane_scope: bool,
    /// With `staged`: the depths past 0 whose lane values have an update of their own (`update<d>`).
    lane_depths: Vec<usize>,
}

pub fn print(ir: &Ir, o: &Options) -> String {
    let mut p = Printer {
        ir,
        o,
        out: String::new(),
        node_repr: vec![],
        local_repr: HashMap::new(),
        in_on_bar: false,
        tmp: 0,
        prefix: String::new(),
        lane: false,
        xs_code: HashMap::new(),
        members: vec![],
        fn_locals: None,
        uargs: vec![],
        ustates: vec![],
        uvalues: vec![],
        force_checked: false,
        unonzero_args: vec![],
        staged: None,
        filter: None,
        lane_scope: false,
        lane_depths: vec![],
    };
    p.node_repr = ir
        .nodes
        .iter()
        .map(|n| {
            if n.ty == Ty::Int || n.class == Class::Always {
                Repr::Plain
            } else {
                Repr::Checked
            }
        })
        .collect();
    p.program();
    p.out
}

fn ring_need(ind: Ind, mode: Indicators, policy: Policy) -> Option<i64> {
    // Extra slots beyond the window the ring must hold, or None if the indicator keeps its own state.
    builtins::ring_slots(ind, mode, policy)
}

/// The policy of an indicator node.
fn policy_of(kind: &NodeKind) -> Policy {
    match kind {
        NodeKind::Ind(_, _, _, m) => m.policy,
        _ => Policy::Restart,
    }
}

impl<'a> Printer<'a> {
    fn param_ref(&self, i: usize) -> String {
        format!("params_.{}_", self.ir.params[i].name)
    }

    fn cty(ty: Ty) -> &'static str {
        match ty {
            Ty::Int => "std::int64_t",
            Ty::Real => "double",
            Ty::Bool => "bool",
        }
    }

    /// The type of a constant expression: `int` unless a `real` literal, a `real` param or `/` is in it.
    fn cexpr_ty(&self, c: &CExpr) -> Ty {
        match c {
            CExpr::Num(_) | CExpr::Max(_) => Ty::Int,
            CExpr::Real(_) | CExpr::Bin(BinOp::Div, _, _) => Ty::Real,
            CExpr::Param(i) => self.ir.params[*i].ty,
            CExpr::Neg(a) => self.cexpr_ty(a),
            CExpr::Bin(_, a, b) => {
                if self.cexpr_ty(a) == Ty::Int && self.cexpr_ty(b) == Ty::Int {
                    Ty::Int
                } else {
                    Ty::Real
                }
            }
        }
    }

    /// A constant expression in C++: integer arithmetic checked for overflow for ints, doubles otherwise.
    fn cexpr(&self, c: &CExpr) -> String {
        match c {
            CExpr::Num(v) => inum(*v),
            CExpr::Real(v) => dnum(*v),
            CExpr::Param(i) => self.param_ref(*i),
            CExpr::Neg(a) if self.cexpr_ty(a) == Ty::Int => format!("atls::ops::neg_int({})", self.cexpr(a)),
            CExpr::Neg(a) => format!("(-{})", self.cexpr(a)),
            CExpr::Bin(BinOp::Div, a, b) => format!("(static_cast<double>({}) / {})", self.cexpr(a), self.cexpr(b)),
            CExpr::Bin(op, a, b) if self.cexpr_ty(c) == Ty::Int => {
                format!("atls::ops::{}_int({}, {})", int_op(*op), self.cexpr(a), self.cexpr(b))
            }
            CExpr::Bin(op, a, b) => format!("({} {} {})", self.cexpr(a), op.text(), self.cexpr(b)),
            CExpr::Max(v) => {
                let parts: Vec<String> = v
                    .iter()
                    .map(|x| format!("static_cast<std::int64_t>({})", self.cexpr(x)))
                    .collect();
                format!("std::max<std::int64_t>({{{}}})", parts.join(", "))
            }
        }
    }

    fn size_expr(&self, c: &CExpr) -> String {
        format!("static_cast<std::size_t>({})", self.cexpr(c))
    }

    fn live_inds(&self) -> Vec<usize> {
        (0..self.ir.nodes.len())
            .filter(|&i| self.ir.live[i] && matches!(self.ir.nodes[i].kind, NodeKind::Ind(..)) && self.in_filter(i))
            .collect()
    }

    /// Whether node `i` is among those being printed: always, unless a staged universe prints one owner (and depth).
    fn in_filter(&self, i: usize) -> bool {
        match (&self.staged, self.filter) {
            (Some(s), Some((own, depth))) => s.own[i] == own && depth.is_none_or(|d| s.depth[i] == d),
            _ => true,
        }
    }

    /// In a staged universe, a strategy-owned value: read through `shared` from a lane's member function.
    fn strategy_member(&self, i: usize) -> Option<String> {
        let s = self.staged.as_ref()?;
        if s.own[i] == Own::Lane {
            return None;
        }
        let name = self.node_name(i);
        Some(if self.lane_scope {
            format!("shared.{name}")
        } else {
            name
        })
    }

    /// Whether the members being printed include the state (a lane's, not a staged universe's strategy).
    fn owns_state(&self) -> bool {
        self.staged.is_none() || self.lane_scope
    }

    /// Ring owners: (ring name, input node, [(indicator node, extra)]). Shared: one per input and policy
    /// (`ring3_` for restart, `ring3s_` for skip, `ring3p_` for poison).
    fn rings(&self) -> Vec<RingOwner> {
        let mode = self.o.indicators;
        let mut out: Vec<RingOwner> = vec![];
        for i in self.live_inds() {
            if let NodeKind::Ind(ind, input, _, miss) = &self.ir.nodes[i].kind
                && let Some(extra) = ring_need(*ind, mode, miss.policy)
            {
                if self.o.share_rings {
                    let name = Self::ring_name(*input, miss.policy);
                    if let Some(r) = out.iter_mut().find(|r| r.0 == name) {
                        r.2.push((i, extra));
                        continue;
                    }
                    out.push((name, *input, vec![(i, extra)]));
                } else {
                    out.push((format!("ring{}_", i), *input, vec![(i, extra)]));
                }
            }
        }
        out
    }

    fn ring_name(input: usize, policy: Policy) -> String {
        match policy {
            Policy::Restart => format!("ring{}_", input),
            Policy::Skip => format!("ring{}s_", input),
            Policy::Poison => format!("ring{}p_", input),
        }
    }

    fn ring_capacity(&self, members: &[(usize, i64)]) -> CExpr {
        let mut terms = vec![];
        for (i, extra) in members {
            if let NodeKind::Ind(_, _, w, _) = &self.ir.nodes[*i].kind {
                let t = if *extra == 0 {
                    w.clone()
                } else {
                    match w {
                        CExpr::Num(v) => CExpr::Num(v + *extra as f64),
                        _ => CExpr::Bin(BinOp::Add, Box::new(w.clone()), Box::new(CExpr::Num(*extra as f64))),
                    }
                };
                if !terms.contains(&t) {
                    terms.push(t);
                }
            }
        }
        if terms.len() == 1 {
            terms.pop().unwrap()
        } else {
            CExpr::Max(terms)
        }
    }

    fn ind_type(&self, i: usize) -> String {
        let NodeKind::Ind(ind, _, _, miss) = &self.ir.nodes[i].kind else {
            unreachable!()
        };
        builtins::window_class(*ind, self.o.indicators, miss.policy).to_string()
    }

    fn node_name(&self, i: usize) -> String {
        if let Some((name, _)) = self.ir.series.iter().find(|s| s.1 == i) {
            return format!("s_{}", name);
        }
        match &self.ir.nodes[i].kind {
            // No `_` inside a field's part: `x.buy_volume` and `x_buy.volume` must not meet.
            NodeKind::Field(k, f) => match &self.ir.mode {
                Mode::Named(names) => format!("f_{}_{}", names[*k], f.name().replace('_', "")),
                _ => format!("f_{}", f.name().replace('_', "")),
            },
            NodeKind::Data(k) => format!("d_{}", self.ir.data[*k]),
            _ => format!("n{}", i),
        }
    }

    fn kept_name(&self, i: usize) -> String {
        format!("kept_{}_", self.node_name(i))
    }

    /// A node's value, read in the current handler.
    fn node_v(&self, i: usize) -> V {
        let n = &self.ir.nodes[i];
        match &n.kind {
            NodeKind::Num(v) => V {
                code: if n.ty == Ty::Int { inum(*v) } else { dnum(*v) },
                ty: n.ty,
                repr: Repr::Plain,
            },
            NodeKind::Bool(b) => V {
                code: b.to_string(),
                ty: Ty::Bool,
                repr: Repr::Plain,
            },
            NodeKind::Param(p) => V {
                code: self.param_ref(*p),
                ty: n.ty,
                repr: Repr::Plain,
            },
            _ => V {
                code: if self.in_on_bar {
                    self.strategy_member(i)
                        .unwrap_or_else(|| format!("{}{}", self.prefix, self.node_name(i)))
                } else {
                    self.kept_name(i)
                },
                ty: n.ty,
                repr: self.node_repr[i],
            },
        }
    }

    fn local(&self, i: usize) -> &Local {
        match self.fn_locals {
            Some(l) => &l[i],
            None => &self.ir.locals[i],
        }
    }

    fn result_repr(&self, ty: Ty, maybe: bool) -> Repr {
        if self.force_checked && ty != Ty::Int {
            return Repr::Checked;
        }
        if ty == Ty::Int || !maybe {
            Repr::Plain
        } else {
            Repr::Checked
        }
    }

    fn unary(&self, op: UnOp, a: &V, ty: Ty, repr: Repr) -> V {
        let code = match (op, repr) {
            (UnOp::Neg, Repr::Plain) if ty == Ty::Int => format!("atls::ops::neg_int({})", plain(a)),
            (UnOp::Neg, Repr::Plain) => format!("(-{})", plain(a)),
            (UnOp::Neg, Repr::Checked) => format!("(-{})", checked(a)),
            (UnOp::Not, Repr::Plain) => format!("(!{})", plain(a)),
            (UnOp::Not, Repr::Checked) => format!("atls::ops::not3({})", checked(a)),
        };
        V { code, ty, repr }
    }

    fn binary(&self, op: BinOp, a: &V, b: &V, ty: Ty, repr: Repr) -> V {
        let code = match repr {
            Repr::Plain => match op {
                BinOp::And => format!("({} && {})", plain(a), plain(b)),
                BinOp::Or => format!("({} || {})", plain(a), plain(b)),
                BinOp::Div => format!("(static_cast<double>({}) / {})", plain(a), plain(b)),
                BinOp::Add | BinOp::Sub | BinOp::Mul if ty == Ty::Int => {
                    format!("atls::ops::{}_int({}, {})", int_op(op), plain(a), plain(b))
                }
                _ => format!("({} {} {})", plain(a), op.text(), plain(b)),
            },
            Repr::Checked => {
                let (x, y) = (checked(a), checked(b));
                match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul => format!("({} {} {})", x, op.text(), y),
                    BinOp::Div => format!("atls::ops::div({}, {})", x, y),
                    BinOp::Lt => format!("atls::ops::lt({}, {})", x, y),
                    BinOp::Le => format!("atls::ops::le({}, {})", x, y),
                    BinOp::Gt => format!("atls::ops::gt({}, {})", x, y),
                    BinOp::Ge => format!("atls::ops::ge({}, {})", x, y),
                    BinOp::Eq => format!("atls::ops::eq({}, {})", x, y),
                    BinOp::Ne => format!("atls::ops::ne({}, {})", x, y),
                    BinOp::And => format!("atls::ops::and3({}, {})", x, y),
                    BinOp::Or => format!("atls::ops::or3({}, {})", x, y),
                }
            }
        };
        V { code, ty, repr }
    }

    fn ternary(&self, c: &V, a: &V, b: &V, ty: Ty, repr: Repr) -> V {
        let code = match repr {
            Repr::Plain => {
                let cast = if ty == Ty::Real { "static_cast<double>" } else { "" };
                format!("({} ? {}({}) : {}({}))", plain(c), cast, plain(a), cast, plain(b))
            }
            Repr::Checked => format!("atls::ops::pick({}, {}, {})", checked(c), checked(a), checked(b)),
        };
        V { code, ty, repr }
    }

    fn call(&self, b: Builtin, args: &[V], ty: Ty, repr: Repr) -> V {
        let args: Vec<builtins::CppArg> = args
            .iter()
            .map(|a| builtins::CppArg {
                plain: plain(a),
                checked: checked(a),
            })
            .collect();
        let (code, ty, three) = builtins::function_cpp(b, &args, ty, repr == Repr::Checked);
        V {
            code,
            ty,
            repr: if three { Repr::Checked } else { Repr::Plain },
        }
    }

    fn series_node_code(&self, i: usize) -> Option<String> {
        let n = &self.ir.nodes[i];
        let repr = self.node_repr[i];
        let v = match &n.kind {
            NodeKind::Unary(op, a) => self.unary(*op, &self.node_v(*a), n.ty, repr),
            NodeKind::Binary(op, a, b) => self.binary(*op, &self.node_v(*a), &self.node_v(*b), n.ty, repr),
            NodeKind::Ternary(c, a, b) => {
                self.ternary(&self.node_v(*c), &self.node_v(*a), &self.node_v(*b), n.ty, repr)
            }
            NodeKind::Call(b, args) => {
                let vs: Vec<V> = args.iter().map(|a| self.node_v(*a)).collect();
                self.call(*b, &vs, n.ty, repr)
            }
            NodeKind::UCall(f, args) => {
                let vs: Vec<V> = args.iter().map(|a| self.node_v(*a)).collect();
                self.user_call(*f, &vs)
            }
            _ => return None,
        };
        Some(if v.repr == repr {
            v.code
        } else if repr == Repr::Checked {
            checked(&v)
        } else {
            plain(&v)
        })
    }

    /// Inside a user body: an expression built from whole numbers only (ints are never undefined), so it
    /// needs no three-valued operators even where reals are all checked.
    fn whole_only(e: &HExpr) -> bool {
        match &e.kind {
            HKind::Num(_) | HKind::Bool(_) => true,
            HKind::Unary(_, a) => Self::whole_only(a),
            HKind::Binary(op, a, b) => op != &BinOp::Div && Self::whole_only(a) && Self::whole_only(b),
            HKind::Ternary(c, a, b) => Self::whole_only(c) && Self::whole_only(a) && Self::whole_only(b),
            _ => e.ty == Ty::Int,
        }
    }

    /// How an expression's value is held: plain, or three-valued in a double.
    fn repr_of(&self, e: &HExpr) -> Repr {
        if self.force_checked && !e.maybe && Self::whole_only(e) {
            Repr::Plain
        } else {
            self.result_repr(e.ty, e.maybe)
        }
    }

    /// Whether evaluating `e` can throw: it has integer arithmetic (overflow) or calls a function (whose body may).
    /// Where it cannot, evaluating an unused arm or side changes nothing, so the eager form stays.
    fn may_throw(e: &HExpr) -> bool {
        match &e.kind {
            HKind::Binary(BinOp::Add | BinOp::Sub | BinOp::Mul, _, _) | HKind::Unary(UnOp::Neg, _)
                if e.ty == Ty::Int =>
            {
                true
            }
            HKind::Call(b, _) if e.ty == Ty::Int && builtins::int_result_may_throw(*b) => true,
            HKind::UserCall(..) => true,
            HKind::Unary(_, a) | HKind::Xs(_, a, _) | HKind::Reduce(_, a) => Self::may_throw(a),
            HKind::Binary(_, a, b) => Self::may_throw(a) || Self::may_throw(b),
            HKind::Ternary(c, a, b) => Self::may_throw(c) || Self::may_throw(a) || Self::may_throw(b),
            HKind::Call(_, args) => args.iter().any(Self::may_throw),
            _ => false,
        }
    }

    fn hexpr(&mut self, e: &HExpr) -> V {
        let repr = self.repr_of(e);
        match &e.kind {
            HKind::Num(v) => V {
                code: if e.ty == Ty::Int { inum(*v) } else { dnum(*v) },
                ty: e.ty,
                repr: Repr::Plain,
            },
            HKind::Bool(b) => V {
                code: b.to_string(),
                ty: Ty::Bool,
                repr: Repr::Plain,
            },
            HKind::Param(i) => V {
                code: self.param_ref(*i),
                ty: e.ty,
                repr: Repr::Plain,
            },
            HKind::Node(i) => self.node_v(*i),
            HKind::State(i) => V {
                code: format!("{}st_{}_", self.prefix, self.ir.state[*i].name),
                ty: e.ty,
                repr: if self.ir.state[*i].ty == Ty::Real {
                    Repr::Checked
                } else {
                    Repr::Plain
                },
            },
            HKind::Local(i) => V {
                code: if self.local(*i).top {
                    format!("lv_{}_[ln]", self.local(*i).name)
                } else {
                    format!("l_{}", self.local(*i).name)
                },
                ty: e.ty,
                repr: *self.local_repr.get(i).unwrap_or(&Repr::Plain),
            },
            HKind::Held => V {
                code: if self.ir.mode == Mode::Universe {
                    "L.held_"
                } else {
                    "held"
                }
                .to_string(),
                ty: Ty::Real,
                repr: Repr::Plain,
            },
            HKind::HeldOf(k) => V {
                code: format!("held_{}", self.inst_name(*k)),
                ty: Ty::Real,
                repr: Repr::Plain,
            },
            HKind::Bars => V {
                code: "static_cast<std::int64_t>(L.bars_)".into(),
                ty: Ty::Int,
                repr: Repr::Plain,
            },
            HKind::Periods => V {
                code: "static_cast<std::int64_t>(periods_)".into(),
                ty: Ty::Int,
                repr: Repr::Plain,
            },
            HKind::OpenNow => V {
                code: format!("{}open_now_", self.prefix),
                ty: Ty::Real,
                repr: Repr::Plain,
            },
            HKind::Data(k) => V {
                code: format!("{}dv_{}_", self.prefix, self.ir.data[*k]),
                ty: Ty::Real,
                repr: Repr::Plain,
            },
            HKind::Xs(_, _, id) => V {
                code: self
                    .xs_code
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| format!("/* xs{} not computed */", id)),
                ty: Ty::Real,
                repr: if e.maybe { Repr::Checked } else { Repr::Plain },
            },
            HKind::Keep => V {
                code: "atls::ops::NaN".into(),
                ty: Ty::Real,
                repr: Repr::Checked,
            },
            HKind::FillPrice => V {
                code: "fill_price".into(),
                ty: Ty::Real,
                repr: Repr::Plain,
            },
            HKind::FillQuantity => V {
                code: "fill_quantity".into(),
                ty: Ty::Real,
                repr: Repr::Plain,
            },
            HKind::FillBuy => V {
                code: "fill_buy".into(),
                ty: Ty::Bool,
                repr: Repr::Plain,
            },
            HKind::Unary(op, a) => {
                let a = self.hexpr(a);
                self.unary(*op, &a, e.ty, repr)
            }
            HKind::Binary(BinOp::Div, a, b) if self.force_checked && self.unonzero(b) => {
                // A divisor known nonzero (a number, or a window length): no check.
                let (a, b) = (self.hexpr(a), self.hexpr(b));
                V {
                    code: format!("({} / {})", checked(&a), checked(&b)),
                    ty: Ty::Real,
                    repr: Repr::Checked,
                }
            }
            HKind::Binary(op @ (BinOp::And | BinOp::Or), a, b) if repr == Repr::Checked && Self::may_throw(b) => {
                // The right side runs only when the left does not decide the result (a defined false for `and`, a
                // defined true for `or`).
                let (x, y) = (self.hexpr(a), self.hexpr(b));
                let (y, decided) = (checked(&y), if *op == BinOp::And { "0.0" } else { "1.0" });
                let code = if x.repr == Repr::Plain {
                    if *op == BinOp::And {
                        format!("({} ? {} : 0.0)", plain(&x), y)
                    } else {
                        format!("({} ? 1.0 : {})", plain(&x), y)
                    }
                } else {
                    let (test, f) = if *op == BinOp::And {
                        ("left_ == 0", "and3")
                    } else {
                        ("left_ != 0", "or3")
                    };
                    format!(
                        "[&]() -> double {{ ATLS_NO_FMA const double left_ = {}; return !std::isnan(left_) && {test} ? {decided} : atls::ops::{f}(left_, {y}); }}()",
                        checked(&x)
                    )
                };
                V { code, ty: e.ty, repr }
            }
            HKind::Binary(op, a, b) => {
                let (a, b) = (self.hexpr(a), self.hexpr(b));
                self.binary(*op, &a, &b, e.ty, repr)
            }
            HKind::Ternary(c, a, b)
                if repr == Repr::Checked
                    && self.repr_of(c) == Repr::Checked
                    && b.kind == HKind::Keep
                    && matches!(&c.kind, HKind::Binary(op, _, _) if op.is_comparison() && *op != BinOp::Ne) =>
            {
                // `x < y ? v : keep` on a condition that may be undefined: an undefined comparison and a false one both
                // give `keep`, so the comparison needs no three-valued form (NaN compares false). Not `!=`: NaN != y
                // is true. Not a condition that is never undefined (between ints, say): it is compared as it is
                // typed, below.
                let HKind::Binary(op, x, y) = &c.kind else {
                    unreachable!()
                };
                let (x, y, a) = (self.hexpr(x), self.hexpr(y), self.hexpr(a));
                V {
                    code: format!(
                        "(({} {} {}) ? {} : atls::ops::NaN)",
                        checked(&x),
                        op.text(),
                        checked(&y),
                        checked(&a)
                    ),
                    ty: e.ty,
                    repr: Repr::Checked,
                }
            }
            HKind::Ternary(c, a, b) if repr == Repr::Checked && (Self::may_throw(a) || Self::may_throw(b)) => {
                // Only the arm the condition selects runs, and neither when it is undefined.
                let (c, a, b) = (self.hexpr(c), self.hexpr(a), self.hexpr(b));
                let code = if c.repr == Repr::Plain {
                    format!("({} ? {} : {})", plain(&c), checked(&a), checked(&b))
                } else {
                    format!(
                        "[&]() -> double {{ ATLS_NO_FMA const double cond_ = {}; return std::isnan(cond_) ? atls::ops::NaN : (cond_ != 0 ? {} : {}); }}()",
                        c.code,
                        checked(&a),
                        checked(&b)
                    )
                };
                V { code, ty: e.ty, repr }
            }
            HKind::Ternary(c, a, b) => {
                let (c, a, b) = (self.hexpr(c), self.hexpr(a), self.hexpr(b));
                self.ternary(&c, &a, &b, e.ty, repr)
            }
            HKind::Call(b, args) => {
                let vs: Vec<V> = args.iter().map(|a| self.hexpr(a)).collect();
                self.call(*b, &vs, e.ty, repr)
            }
            HKind::UserCall(f, args) => {
                let vs: Vec<V> = args.iter().map(|a| self.hexpr(a)).collect();
                self.user_call(*f, &vs)
            }
            HKind::UArg(i) => {
                let (name, ty) = self.uargs[*i].clone();
                V {
                    code: format!("a_{}", name),
                    ty,
                    repr: if ty == Ty::Int { Repr::Plain } else { Repr::Checked },
                }
            }
            HKind::UState(i) => {
                let (name, ty) = self.ustates[*i].clone();
                V {
                    code: format!("s_{}", name),
                    ty,
                    repr: if ty == Ty::Int { Repr::Plain } else { Repr::Checked },
                }
            }
            HKind::UValue(i) => V {
                code: format!("v_{}", self.uvalues[*i]),
                ty: Ty::Real,
                repr: Repr::Checked,
            },
            HKind::UCount => V {
                code: "static_cast<std::int64_t>(count_)".into(),
                ty: Ty::Int,
                repr: Repr::Plain,
            },
            HKind::Curve(c) => V {
                code: match c {
                    Curve::Equity => "p.equity_",
                    Curve::Ret => "p.ret_",
                    Curve::Drawdown => "p.drawdown_",
                    Curve::PeriodsPerYear => "atls::measures::periods_per_year(in)",
                    Curve::Fills => "atls::measures::fills(in)",
                }
                .into(),
                ty: Ty::Real,
                repr: Repr::Checked,
            },
            HKind::Measure(i) => V {
                code: format!("m_{}", self.ir.measures[*i].name),
                ty: Ty::Real,
                repr: Repr::Checked,
            },
            HKind::Reduce(op, a) => {
                let a = self.hexpr(a);
                V {
                    code: format!(
                        "atls::measures::{}(in, [&]([[maybe_unused]] const atls::measures::Point& p) -> double {{ return {}; }})",
                        builtins::reduction_cpp(*op),
                        checked(&a)
                    ),
                    ty: Ty::Real,
                    repr: Repr::Checked,
                }
            }
        }
    }

    /// A call of a function of `functions {}`: reals and bools passed as doubles (three-valued).
    fn user_call(&self, f: usize, args: &[V]) -> V {
        let def = &self.ir.functions[f];
        let parts: Vec<String> = args
            .iter()
            .zip(&def.args)
            .map(|(v, (_, ty))| if *ty == Ty::Int { plain(v) } else { checked(v) })
            .collect();
        let code = format!("f_{}({})", def.name, parts.join(", "));
        if def.ret == Ty::Int {
            V {
                code,
                ty: Ty::Int,
                repr: Repr::Plain,
            }
        } else {
            V {
                code,
                ty: def.ret,
                repr: Repr::Checked,
            }
        }
    }

    fn line(&mut self, indent: usize, text: &str) {
        let _ = writeln!(self.out, "{}{}", "  ".repeat(indent), text);
    }

    fn stmts(&mut self, stmts: &[HStmt], indent: usize) {
        for s in stmts {
            match s {
                HStmt::Local { id, value } => {
                    let v = self.hexpr(value);
                    let l = self.local(*id).clone();
                    let (ty, code) = match (l.ty, v.repr) {
                        (Ty::Bool, Repr::Checked) => ("double", v.code.clone()),
                        (Ty::Real, _) => ("double", checked(&v)),
                        (t, _) => (Self::cty(t), plain(&v)),
                    };
                    self.local_repr.insert(
                        *id,
                        if l.ty == Ty::Bool {
                            v.repr
                        } else if l.ty == Ty::Real {
                            Repr::Checked
                        } else {
                            Repr::Plain
                        },
                    );
                    let name = l.name.clone();
                    if l.top {
                        self.members.push(format!("std::vector<{}> lv_{}_;", ty, name));
                        self.line(indent, &format!("lv_{}_[ln] = {};", name, code));
                    } else {
                        self.line(indent, &format!("[[maybe_unused]] const {} l_{} = {};", ty, name, code));
                    }
                }
                HStmt::Assign { state, value } => {
                    let v = self.hexpr(value);
                    let st = &self.ir.state[*state];
                    let code = if st.ty == Ty::Real { checked(&v) } else { plain(&v) };
                    let name = st.name.clone();
                    let prefix = self.prefix.clone();
                    self.line(indent, &format!("{}st_{}_ = {};", prefix, name, code));
                }
                HStmt::Target(k, value) => {
                    let v = self.hexpr(value);
                    let code = if v.ty == Ty::Int {
                        format!("static_cast<std::int64_t>({})", plain(&v))
                    } else {
                        format!("static_cast<double>({})", checked(&v))
                    };
                    let who = match &self.ir.mode {
                        Mode::Single => "target".to_string(),
                        Mode::Named(_) => format!("target_{}", self.inst_name(*k)),
                        Mode::Universe => "tg_[ln]".to_string(),
                    };
                    self.line(indent, &format!("{}.state({});", who, code));
                }
                HStmt::Order {
                    side,
                    inst,
                    quantity,
                    limit,
                } => {
                    let (id, basis) = match &self.ir.mode {
                        Mode::Single => ("instrument_".to_string(), "bar.bar_.close_".to_string()),
                        Mode::Named(_) => (
                            format!("ids_[{inst}]"),
                            format!("bar_{}->bar_.close_", self.inst_name(*inst)),
                        ),
                        Mode::Universe => ("ids_[ln]".to_string(), "lanes_[ln].price_".to_string()),
                    };
                    let side = match side {
                        Side::Buy => "atl::OrderSide::BUY",
                        Side::Sell => "atl::OrderSide::SELL",
                    };
                    let q = self.hexpr(quantity);
                    let ty = if q.ty == Ty::Int { "std::int64_t" } else { "double" };
                    let q = format!("static_cast<{ty}>({})", plain(&q));
                    let (method, price) = match limit {
                        None => ("submit", basis),
                        Some(limit) => {
                            let p = self.hexpr(limit);
                            ("submit_at", format!("static_cast<double>({})", plain(&p)))
                        }
                    };
                    self.line(
                        indent,
                        &format!("pricing_.{method}(ctx, {id}, {side}, {q}, {price}, tag_);"),
                    );
                }
                HStmt::If { cond, then, els } => {
                    let c = self.hexpr(cond);
                    if c.repr == Repr::Plain {
                        self.line(indent, &format!("if ({}) {{", bare(&c.code)));
                        self.stmts(then, indent + 1);
                        if !els.is_empty() {
                            self.line(indent, "} else {");
                            self.stmts(els, indent + 1);
                        }
                        self.line(indent, "}");
                    } else {
                        // An undefined condition takes neither branch.
                        self.tmp += 1;
                        let t = format!("c{}", self.tmp);
                        self.line(indent, &format!("const double {} = {};", t, c.code));
                        self.line(indent, &format!("if (!std::isnan({})) {{", t));
                        self.line(indent + 1, &format!("if ({} != 0) {{", t));
                        self.stmts(then, indent + 2);
                        if !els.is_empty() {
                            self.line(indent + 1, "} else {");
                            self.stmts(els, indent + 2);
                        }
                        self.line(indent + 1, "}");
                        self.line(indent, "}");
                    }
                }
                HStmt::Return(value) => {
                    let v = self.hexpr(value);
                    let code = if v.ty == Ty::Int { plain(&v) } else { checked(&v) };
                    self.line(indent, &format!("return {};", code));
                }
                HStmt::UAssign { state, value } => {
                    let v = self.hexpr(value);
                    let (name, ty) = self.ustates[*state].clone();
                    let code = if ty == Ty::Int { plain(&v) } else { checked(&v) };
                    self.line(indent, &format!("s_{} = {};", name, code));
                }
                HStmt::UFor { var, from, to, body } => {
                    let name = self.local(*var).name.clone();
                    self.local_repr.insert(*var, Repr::Plain);
                    let (f, t) = (self.hexpr(from), self.hexpr(to));
                    self.inclusive_loop(indent, &name, &plain(&f), &plain(&t), body);
                }
                HStmt::For { var, from, to, body } => {
                    let name = self.local(*var).name.clone();
                    self.local_repr.insert(*var, Repr::Plain);
                    let (f, t) = (self.cexpr(from), self.cexpr(to));
                    self.inclusive_loop(indent, &name, &f, &t, body);
                }
            }
        }
    }

    /// `for (name in from:to)`: the bounds evaluated once, and no increment past the last value (which may be the
    /// largest 64-bit integer).
    fn inclusive_loop(&mut self, indent: usize, name: &str, from: &str, to: &str, body: &[HStmt]) {
        self.line(
            indent,
            &format!("for (std::int64_t l_{name} = {from}, e_{name} = {to}; l_{name} <= e_{name}; ++l_{name}) {{"),
        );
        self.stmts(body, indent + 1);
        self.line(indent + 1, &format!("if (l_{name} == e_{name}) {{"));
        self.line(indent + 2, "break;");
        self.line(indent + 1, "}");
        self.line(indent, "}");
    }

    fn handler_reads_fill(stmts: &[HStmt]) -> bool {
        format!("{:?}", stmts).contains("Fill")
    }

    fn inst_name(&self, k: usize) -> String {
        match &self.ir.mode {
            Mode::Named(names) => names[k].clone(),
            _ => "main".into(),
        }
    }

    fn inst_count(&self) -> usize {
        match &self.ir.mode {
            Mode::Named(names) => names.len(),
            _ => 1,
        }
    }

    /// Live indicator-like objects that keep their own buffers: partial sums, pair fits and user indicators (one per
    /// distinct instance, at its first live value).
    fn live_objs(&self) -> Vec<usize> {
        let mut seen: Vec<String> = vec![];
        let mut out = vec![];
        for i in 0..self.ir.nodes.len() {
            if !self.ir.live[i] || !self.in_filter(i) {
                continue;
            }
            match &self.ir.nodes[i].kind {
                NodeKind::Partial(..) => out.push(i),
                NodeKind::Pair(..) | NodeKind::UInd { .. } => {
                    let key = self.instance_key(i);
                    if !seen.contains(&key) {
                        seen.push(key);
                        out.push(i);
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// What identifies one user indicator instance: everything but the value read.
    fn uind_key(&self, i: usize) -> String {
        match &self.ir.nodes[i].kind {
            NodeKind::UInd {
                def,
                inputs,
                consts,
                miss,
                ..
            } => format!("u {} {:?} {:?} {:?}", def, inputs, consts, miss),
            _ => String::new(),
        }
    }

    /// What identifies one fit over a pair: its inputs and window, not the value read.
    fn pair_key(&self, i: usize) -> String {
        match &self.ir.nodes[i].kind {
            NodeKind::Pair(p, a, b, w) => format!("p {} {} {} {:?}", p.name(), a, b, w),
            _ => String::new(),
        }
    }

    /// The instance key of a user indicator's value or a pair's value.
    fn instance_key(&self, i: usize) -> String {
        match &self.ir.nodes[i].kind {
            NodeKind::Pair(..) => self.pair_key(i),
            _ => self.uind_key(i),
        }
    }

    /// The node whose member holds this value's instance: the first live node with the same instance.
    fn instance_owner(&self, i: usize) -> usize {
        let key = self.instance_key(i);
        (0..self.ir.nodes.len())
            .find(|&j| self.ir.live[j] && self.instance_key(j) == key)
            .unwrap_or(i)
    }

    fn uind_type(def: &IndIr, policy: Policy) -> String {
        format!("Ind_{}_{}", def.name, policy.name())
    }

    fn obj_type(&self, i: usize) -> String {
        let naive = self.o.indicators == Indicators::Naive;
        match &self.ir.nodes[i].kind {
            NodeKind::Partial(..) => builtins::partial_class().into(),
            NodeKind::Pair(p, ..) => builtins::pair_class(*p, naive).into(),
            NodeKind::UInd { def, miss, .. } => Self::uind_type(&self.ir.indicators[*def], miss.policy),
            _ => unreachable!(),
        }
    }

    /// The source of a bar field, by mode.
    fn field_code(&self, k: usize, f: Field) -> String {
        if f.flow() {
            // Defined only where the trades proved the minute and every trade had a side.
            let (guard, ev) = match &self.ir.mode {
                _ if self.lane && self.ir.period_clock => ("bar != nullptr && ", "bar->".to_string()),
                Mode::Named(_) => ("", format!("bar_{}->", self.inst_name(k))),
                _ => ("", "bar.".to_string()),
            };
            let side = if f == Field::BuyVolume { "buy_" } else { "sell_" };
            return format!(
                "{guard}{ev}flow_ && {ev}flow_->unknown_.coefficient() == 0 ? atls::ops::to_double({ev}flow_->{side}) : atls::ops::NaN"
            );
        }
        if f.book() {
            // Defined only where the bar carries a top and the top has this side.
            let (guard, ev) = match &self.ir.mode {
                _ if self.lane && self.ir.period_clock => ("bar != nullptr && ", "bar->".to_string()),
                Mode::Named(_) => ("", format!("bar_{}->", self.inst_name(k))),
                _ => ("", "bar.".to_string()),
            };
            let member = format!("{}_", f.name());
            return format!(
                "{guard}{ev}top_of_book_ && {ev}top_of_book_->{member} ? atls::ops::to_double(*{ev}top_of_book_->{member}) : atls::ops::NaN"
            );
        }
        if self.lane && self.ir.period_clock {
            // A period without this instrument's bar is a row of undefined values.
            return if f == Field::Open {
                "bar != nullptr && bar->bar_.open_ ? atls::ops::to_double(*bar->bar_.open_) : atls::ops::NaN"
                    .to_string()
            } else {
                format!(
                    "bar != nullptr ? atls::ops::to_double(bar->bar_.{}_) : atls::ops::NaN",
                    f.name()
                )
            };
        }
        let bar = match &self.ir.mode {
            Mode::Named(_) => format!("bar_{}->bar_", self.inst_name(k)),
            _ => "bar.bar_".to_string(),
        };
        if f == Field::Open {
            format!("{b}.open_ ? atls::ops::to_double(*{b}.open_) : atls::ops::NaN", b = bar)
        } else {
            format!("atls::ops::to_double({}.{}_)", bar, f.name())
        }
    }

    /// A declaration of a value computed every bar: a local in `on_bar`, a member's assignment in a lane.
    fn decl(&mut self, indent: usize, ty: &str, name: &str, code: &str) {
        if self.lane {
            self.line(indent, &format!("{} = {};", name, code));
        } else {
            self.line(indent, &format!("const {} {} = {};", ty, name, code));
        }
    }

    /// Fields, series and indicator updates, in dependency order.
    fn series_lines(&mut self, indent: usize) {
        let ir = self.ir;
        let o = self.o;
        let rings = self.rings();
        let inds = self.live_inds();
        for i in 0..ir.nodes.len() {
            if !ir.live[i] {
                continue;
            }
            let n = &ir.nodes[i];
            let emit = self.in_filter(i);
            match &n.kind {
                // Another owner's or depth's value: only the windows over it that are printed here move.
                _ if !emit => {}
                NodeKind::Field(k, f) => {
                    let code = self.field_code(*k, *f);
                    let name = self.node_name(i);
                    self.decl(indent, "double", &name, &code);
                }
                NodeKind::Data(k) => {
                    let code = format!("dv_{}_", self.ir.data[*k]);
                    let name = self.node_name(i);
                    self.decl(indent, "double", &name, &code);
                }
                NodeKind::Num(_) | NodeKind::Bool(_) | NodeKind::Param(_) => {}
                NodeKind::Ind(_, input, _, _) => {
                    if !o.share_rings {
                        let own = format!("ring{}_", i);
                        self.ind_update(
                            &[i],
                            *input,
                            rings.iter().find(|r| r.0 == own).map(|r| r.0.clone()),
                            indent,
                        );
                    }
                }
                NodeKind::Partial(input, _, _) => {
                    let x = checked(&self.node_v(*input));
                    let check = ir.nodes[*input].class != Class::Always;
                    self.obj_update(indent, i, &[x], check, "update");
                }
                NodeKind::Pair(p, a, b, _) => {
                    let owner = self.instance_owner(i);
                    if owner == i {
                        let (x, y) = (checked(&self.node_v(*a)), checked(&self.node_v(*b)));
                        let check = ir.nodes[*a].class != Class::Always || ir.nodes[*b].class != Class::Always;
                        let update = format!("obj{}_.update({}, {});", i, x, y);
                        if check {
                            self.line(indent, &format!("if (std::isnan({}) || std::isnan({})) {{", x, y));
                            self.line(indent + 1, &format!("obj{}_.reset();", i));
                            self.line(indent, "} else {");
                            self.line(indent + 1, &update);
                            self.line(indent, "}");
                        } else {
                            self.line(indent, &update);
                        }
                    }
                    let name = self.node_name(i);
                    let code = format!("obj{}_.{}()", owner, builtins::pair_accessor(*p));
                    self.decl(indent, "double", &name, &code);
                }
                NodeKind::UInd {
                    inputs,
                    miss,
                    value,
                    def,
                    ..
                } => {
                    let owner = self.instance_owner(i);
                    if owner == i {
                        let xs: Vec<String> = inputs.iter().map(|&a| checked(&self.node_v(a))).collect();
                        // The C++ class of an external indicator is never given an undefined value.
                        let check =
                            ir.indicators[*def].external || inputs.iter().any(|&a| ir.nodes[a].class != Class::Always);
                        let nan: Vec<String> = xs.iter().map(|x| format!("std::isnan({})", x)).collect();
                        let args = xs.join(", ");
                        match miss.policy {
                            Policy::Skip => self.line(indent, &format!("obj{}_.step_skip({});", i, args)),
                            Policy::Restart if check => {
                                self.line(indent, &format!("if ({}) {{", nan.join(" || ")));
                                self.line(indent + 1, &format!("obj{}_.reset();", i));
                                self.line(indent, "} else {");
                                self.line(indent + 1, &format!("obj{}_.step({});", i, args));
                                self.line(indent, "}");
                            }
                            Policy::Poison if check => {
                                let lbs: Vec<CExpr> = inputs.iter().map(|&a| ir.nodes[a].lookback.clone()).collect();
                                let lb = if lbs.len() == 1 {
                                    self.cexpr(&lbs[0])
                                } else {
                                    self.cexpr(&CExpr::Max(lbs))
                                };
                                self.line(indent, &format!("if (obj{}_.poisoned_ || {}) {{", i, nan.join(" || ")));
                                self.line(
                                    indent + 1,
                                    &format!(
                                        "if (!obj{i}_.poisoned_ && {clock} >= static_cast<std::size_t>({lb})) {{",
                                        i = i,
                                        clock = self.clock(),
                                        lb = lb
                                    ),
                                );
                                self.line(indent + 2, &format!("obj{}_.poisoned_ = true;", i));
                                self.line(indent + 1, "}");
                                self.line(indent + 1, &format!("obj{}_.reset();", i));
                                self.line(indent, "} else {");
                                self.line(indent + 1, &format!("obj{}_.step({});", i, args));
                                self.line(indent, "}");
                            }
                            _ => self.line(indent, &format!("obj{}_.step({});", i, args)),
                        }
                    }
                    let name = self.node_name(i);
                    let code = format!("obj{}_.v_{}", owner, ir.indicators[*def].values[*value].name);
                    self.decl(indent, "double", &name, &code);
                }
                NodeKind::Xs(op, _) => {
                    assert!(
                        self.staged.is_some(),
                        "a series reduction is printed by the staged universe"
                    );
                    // A shared value takes this period's scan; a rank was scattered into the lanes before this pass.
                    if *op != XsOp::Rank {
                        let name = self.node_name(i);
                        self.decl(indent, "double", &name, &xs_result(*op, i));
                    }
                }
                _ => {
                    let code = self.series_node_code(i).unwrap();
                    let ty = if self.node_repr[i] == Repr::Plain {
                        Self::cty(n.ty)
                    } else {
                        "double"
                    };
                    let name = self.node_name(i);
                    self.decl(indent, ty, &name, &code);
                }
            }
            if o.share_rings {
                for policy in [Policy::Restart, Policy::Skip, Policy::Poison] {
                    let consumers: Vec<usize> = inds
                        .iter()
                        .copied()
                        .filter(|&k| matches!(&ir.nodes[k].kind, NodeKind::Ind(_, inp, _, m) if *inp == i && m.policy == policy))
                        .collect();
                    if !consumers.is_empty() {
                        let name = Self::ring_name(i, policy);
                        let ring = rings.iter().find(|r| r.0 == name).map(|r| r.0.clone());
                        self.ind_update(&consumers, i, ring, indent);
                    }
                }
            }
        }
    }

    /// An object indicator's update: restart on an undefined input, else take the inputs.
    fn obj_update(&mut self, indent: usize, i: usize, args: &[String], check: bool, f: &str) {
        let name = self.node_name(i);
        if !self.lane {
            self.line(indent, &format!("double {};", name));
        }
        let call = format!("{} = obj{}_.{}({});", name, i, f, args.join(", "));
        if check {
            let cond: Vec<String> = args.iter().map(|a| format!("std::isnan({})", a)).collect();
            self.line(indent, &format!("if ({}) {{", cond.join(" || ")));
            self.line(indent + 1, &format!("obj{}_.reset();", i));
            self.line(indent + 1, &format!("{} = atls::ops::NaN;", name));
            self.line(indent, "} else {");
            self.line(indent + 1, &call);
            self.line(indent, "}");
        } else {
            self.line(indent, &call);
        }
    }

    /// The warm-up: the longest lookback any live node needs, or the stated one if longer.
    fn warmup_code(&self) -> String {
        let ir = self.ir;
        let mut terms: Vec<CExpr> = vec![];
        let read_roots: Vec<usize> = (0..ir.nodes.len())
            .filter(|&i| {
                ir.live[i]
                    && !matches!(
                        ir.nodes[i].kind,
                        NodeKind::Num(_) | NodeKind::Bool(_) | NodeKind::Param(_)
                    )
            })
            .collect();
        for i in read_roots {
            match ir.nodes[i].lookback.clone() {
                CExpr::Max(v) => {
                    for x in v {
                        if !terms.contains(&x) {
                            terms.push(x);
                        }
                    }
                }
                x => {
                    if !terms.contains(&x) {
                        terms.push(x);
                    }
                }
            }
        }
        if let Some(w) = &ir.warmup {
            terms.push(w.clone());
        }
        terms.retain(|t| !matches!(t, CExpr::Num(v) if *v <= 1.0));
        match terms.len() {
            0 => "1".to_string(),
            1 => self.cexpr(&terms[0]),
            _ => self.cexpr(&CExpr::Max(terms)),
        }
    }

    /// Sets `history_` after `warmup_`: the gate itself when the whole-window history is the same expression, else the larger of the two.
    fn history_line(&mut self, indent: usize) {
        let w = self.warmup_code();
        let h = self.cexpr(&self.ir.history);
        if h == w {
            self.line(indent, "history_ = warmup_;");
        } else {
            self.line(
                indent,
                &format!("history_ = std::max(warmup_, static_cast<std::size_t>({}));", h),
            );
        }
    }

    /// Sizes and resets the rings and indicators (into a lane's members when `lane`).
    fn reset_lines(&mut self, indent: usize) {
        let ir = self.ir;
        let rings = self.rings();
        for &i in &self.live_inds() {
            if let NodeKind::Ind(ind, _, w, miss) = &ir.nodes[i].kind {
                let s = self.size_expr(w);
                self.line(indent, &format!("ind{}_.set({});", i, s));
                if miss.policy == Policy::Skip && builtins::min_refused(*ind).is_none() {
                    let m = self.size_expr(&miss.min);
                    self.line(indent, &format!("ind{}_.set_min({});", i, m));
                }
                self.line(indent, &format!("ind{}_.reset();", i));
            }
        }
        for i in self.live_objs() {
            match &ir.nodes[i].kind {
                NodeKind::Partial(_, w, m) => {
                    let (w, m) = (self.size_expr(w), self.size_expr(m));
                    self.line(indent, &format!("obj{}_.set({}, {});", i, w, m));
                }
                NodeKind::Pair(_, _, _, w) => {
                    let w = self.size_expr(w);
                    self.line(indent, &format!("obj{}_.set({});", i, w));
                }
                NodeKind::UInd { consts, .. } => {
                    let cs: Vec<String> = consts
                        .iter()
                        .map(|c| format!("static_cast<std::int64_t>({})", self.cexpr(c)))
                        .collect();
                    self.line(indent, &format!("obj{}_.set({});", i, cs.join(", ")));
                    self.line(indent, &format!("obj{}_.poisoned_ = false;", i));
                }
                _ => {}
            }
            self.line(indent, &format!("obj{}_.reset();", i));
        }
        for (r, _, members) in &rings {
            let cap = self.size_expr(&self.ring_capacity(members));
            self.line(indent, &format!("{}.reset({});", r, cap));
            self.line(indent, &format!("{}.clear();", r));
        }
        for p in self.poison_flags() {
            self.line(indent, &format!("{} = false;", p));
        }
        let states = if self.owns_state() { &ir.state[..] } else { &[] };
        for st in states {
            let v = self.cexpr(&st.init);
            let v = match st.ty {
                Ty::Bool => format!("({} != 0)", v),
                Ty::Real => format!("static_cast<double>({})", v),
                Ty::Int => v,
            };
            self.line(indent, &format!("st_{}_ = {};", st.name, v));
        }
    }

    /// Ring, indicator and state members.
    fn object_members(&mut self, indent: usize) {
        let ir = self.ir;
        for (r, _, _) in &self.rings() {
            self.line(indent, &format!("atls::ops::Ring {};", r));
        }
        for p in self.poison_flags() {
            self.line(indent, &format!("bool {}{{false}};", p));
        }
        for &i in &self.live_inds() {
            let ty = self.ind_type(i);
            let NodeKind::Ind(ind, input, w, miss) = &ir.nodes[i].kind else {
                unreachable!()
            };
            let policy = if miss.policy == Policy::Restart {
                String::new()
            } else {
                format!(", missing = {}", miss.policy.name())
            };
            let comment = format!(
                "{}({}, {}{})",
                ind.name(),
                self.node_name(*input),
                self.cexpr(w),
                policy
            );
            self.line(indent, &format!("{} ind{}_;  // {}", ty, i, comment));
        }
        for i in self.live_objs() {
            let ty = self.obj_type(i);
            self.line(indent, &format!("{} obj{}_;", ty, i));
        }
        let states = if self.owns_state() { &ir.state[..] } else { &[] };
        for st in states {
            self.line(indent, &format!("{} st_{}_{{}};", Self::cty(st.ty), st.name));
        }
    }

    /// One flag per input with poisoned indicators: set by the first missing value after the input's warm-up.
    fn poison_flags(&self) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for i in self.live_inds() {
            if let NodeKind::Ind(_, input, _, m) = &self.ir.nodes[i].kind
                && m.policy == Policy::Poison
            {
                let name = if self.o.share_rings {
                    format!("poisoned{}_", input)
                } else {
                    format!("poisoned{}_", i)
                };
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        out
    }

    fn header(&mut self) {
        let o = self.o;
        self.line(
            0,
            &format!(
                "// Generated by atlc {} from {}. Do not edit.",
                crate::VERSION,
                o.source_name
            ),
        );
        self.line(
            0,
            &format!(
                "// --indicators {} --share {} --history {}",
                o.indicators.name(),
                if o.share_rings { "on" } else { "off" },
                if o.drop_history { "drop" } else { "keep" }
            ),
        );
        self.line(0, "#pragma once");
        self.line(0, "");
        self.line(0, "#include <atls/ops.hpp>");
        if !self.ir.measures.is_empty() {
            self.line(0, "#include <atls/measures.hpp>");
        }
        self.line(0, "");
        self.line(0, "namespace atls {");
        self.line(0, "");
        self.line(0, "namespace atl = algotradelib;");
        self.line(0, "");
        self.extern_decls();
        self.line(0, &format!("/** The strategy in `{}`, compiled. */", o.source_name));
        self.line(0, &format!("struct {} {{", o.name));
    }

    fn params_struct(&mut self) {
        let ir = self.ir;
        self.line(
            1,
            "/** The parameters: constructor fields, so one binary runs every point of a grid. */",
        );
        self.line(1, "struct Params {");
        for p in &ir.params {
            let val = match p.ty {
                Ty::Int => inum(p.default),
                Ty::Real => dnum(p.default),
                Ty::Bool => (p.default != 0.0).to_string(),
            };
            self.line(2, &format!("{} {}_{{{}}};", Self::cty(p.ty), p.name, val));
        }
        self.line(1, "};");
        self.line(0, "");
        if self.o.drop_history {
            self.line(
                1,
                "/** Series keep their own lookback, so the runner keeps no bar history. */",
            );
            self.line(1, "static constexpr bool reads_bar_history = false;");
            self.line(0, "");
        }
        self.line(
            1,
            &format!("static constexpr bool reads_top_of_book = {};", ir.reads_book()),
        );
        let mode = match &ir.mode {
            Mode::Single => "single",
            Mode::Named(_) => "named",
            Mode::Universe => "universe",
        };
        self.line(
            1,
            "/** How the program sees instruments, for a runner: single, named or universe. */",
        );
        self.line(1, &format!("static constexpr const char* atls_mode = \"{}\";", mode));
        self.line(
            1,
            "/** Whether the program has `on_open` or `on_close`, run on the bars that open and close each session. */",
        );
        self.line(1, &format!("static constexpr bool atls_session = {};", ir.session));
        self.line(
            1,
            "/** Whether the program has `on_open`, and whether it has `on_close`. */",
        );
        self.line(
            1,
            &format!(
                "static constexpr bool atls_on_open = {};",
                ir.handlers.on_open.is_some()
            ),
        );
        self.line(
            1,
            &format!(
                "static constexpr bool atls_on_close = {};",
                ir.handlers.on_close.is_some()
            ),
        );
        let names: Vec<String> = match &ir.mode {
            Mode::Named(n) => n.iter().map(|x| format!("\"{}\"", x)).collect(),
            _ => vec![],
        };
        self.line(1, "/** The names in `instruments {}`, in order; empty otherwise. */");
        self.line(
            1,
            &format!(
                "static std::vector<std::string> atls_instruments() {{ return {{{}}}; }}",
                names.join(", ")
            ),
        );
        self.line(
            1,
            "/** Whether the program has `data {}`, whose values arrive through `on_data`. */",
        );
        self.line(
            1,
            &format!("static constexpr bool atls_reads_data = {};", !ir.data.is_empty()),
        );
        self.line(
            1,
            "/** The names in `data {}`, in order (a record's `name_` indexes them); empty otherwise. */",
        );
        let dn: Vec<String> = ir.data.iter().map(|n| format!("\"{}\"", n)).collect();
        self.line(
            1,
            &format!(
                "static std::vector<std::string> atls_data() {{ return {{{}}}; }}",
                dn.join(", ")
            ),
        );
        self.line(1, "/** The parameter names, in order. */");
        let pn: Vec<String> = ir.params.iter().map(|p| format!("\"{}\"", p.name)).collect();
        self.line(
            1,
            &format!(
                "static std::vector<std::string> atls_params() {{ return {{{}}}; }}",
                pn.join(", ")
            ),
        );
        self.line(0, "");
        self.line(
            1,
            "/** History requested by a live runner, including the newest decision bar: the gate, or more where a window decides before it is whole. */",
        );
        self.line(1, "std::size_t warmup_bars() const { return history_; }");
        if ir.session {
            self.line(
                1,
                "/** Sessions a bar has opened and closed so far, for a runner to tell a program that met none. */",
            );
            self.line(1, "std::size_t session_opens() const { return edges_.opened(); }");
            self.line(1, "std::size_t session_closes() const { return edges_.closed(); }");
            self.line(
                1,
                "/** Bars wholly outside their session (pre-market or after-hours), which still enter the series. */",
            );
            self.line(
                1,
                "std::size_t session_outside_bars() const { return edges_.outside(); }",
            );
        }
        self.line(0, "");
    }

    fn set_method(&mut self) {
        let ir = self.ir;
        self.line(
            1,
            "/** Sets one parameter by name and checks the bounds again; an unknown name throws. */",
        );
        // A program without parameters only refuses the name.
        let value = if ir.params.is_empty() {
            "[[maybe_unused]] double value"
        } else {
            "double value"
        };
        self.line(1, &format!("void set(std::string_view name, {value}) {{"));
        let mut first = true;
        for p in &ir.params {
            let conv = match p.ty {
                Ty::Int => "atls::ops::whole(name, value)".to_string(),
                Ty::Real => "value".to_string(),
                Ty::Bool => "value != 0".to_string(),
            };
            self.line(
                2,
                &format!("{}if (name == \"{}\") {{", if first { "" } else { "} else " }, p.name),
            );
            self.line(3, &format!("params_.{}_ = {};", p.name, conv));
            first = false;
        }
        if first {
            self.line(
                2,
                "throw std::invalid_argument(\"the program has no parameter '\" + std::string(name) + \"'\");",
            );
        } else {
            self.line(2, "} else {");
            self.line(
                3,
                "throw std::invalid_argument(\"the program has no parameter '\" + std::string(name) + \"'\");",
            );
            self.line(2, "}");
            self.line(2, "setup();");
        }
        self.line(1, "}");
        self.line(0, "");
    }

    fn bound_checks(&mut self, indent: usize) {
        let ir = self.ir;
        for (i, p) in ir.params.iter().enumerate() {
            for (bound, cmp, word) in [(&p.lower, "<", "below its lower"), (&p.upper, ">", "above its upper")] {
                if let Some((c, text)) = bound {
                    let b = self.cexpr(c);
                    let me = self.param_ref(i);
                    self.line(indent, &format!("if ({} {} {}) {{", me, cmp, b));
                    self.line(indent + 1, &format!(
                        "throw std::invalid_argument(\"{} = \" + atls::ops::text({}) + \" is {} bound {} = \" + atls::ops::text({}));",
                        p.name, me, word, text.replace('"', "'"), b
                    ));
                    self.line(indent, "}");
                }
            }
        }
    }

    /// Submits a stated target, priced as a limit from `basis` (the price of the event that ran the handler) when the
    /// pricing says so; `net` is the exact net position the handler already read, if it read one.
    fn submit_lines(&mut self, indent: usize, target: &str, id: &str, basis: &str, net: Option<&str>) {
        self.line(indent, &format!("if ({}.stated()) {{", target));
        self.line(indent + 1, "atl::strategy::TargetPosition order;");
        self.line(indent + 1, &format!("order.instrument_ = {};", id));
        self.line(indent + 1, "order.tag_ = tag_;");
        self.line(
            indent + 1,
            &format!("order.target_quantity_ = atl::Decimal64({}.shares(), 0);", target),
        );
        let net = net.map(|n| format!(", {n}")).unwrap_or_default();
        self.line(
            indent + 1,
            &format!("if (!pricing_.limit() || pricing_.price(ctx, order, {basis}{net})) {{"),
        );
        self.line(indent + 2, "ctx.submit(order);");
        self.line(indent + 1, "}");
        self.line(indent, "}");
    }

    /// `set_order_pricing` and `pricing_refusals`.
    fn pricing_methods(&mut self) {
        let (each, all) = if self.ir.orders {
            ("target, and every order without its own limit,", "targets and orders")
        } else {
            ("target", "targets")
        };
        self.line(
            1,
            &format!("/** Prices every {each} from now on as a market order or a limit (`atls::ops::OrderPricing::set`); kept across `set` and `setup()`. */"),
        );
        self.line(
            1,
            "void set_order_pricing(atl::OrderType type, const atl::Decimal64& offset) { pricing_.set(type, offset); }",
        );
        self.line(0, "");
        self.line(1, &format!("/** The {all} limit pricing did not submit, by reason. */"));
        self.line(
            1,
            "const atls::ops::PricingRefusals& pricing_refusals() const { return pricing_.refusals(); }",
        );
        self.line(0, "");
    }

    fn program(&mut self) {
        if self.ir.mode == Mode::Universe {
            return self.program_universe();
        }
        let ir = self.ir;
        let o = self.o;
        let named = matches!(ir.mode, Mode::Named(_));
        self.header();
        self.params_struct();
        self.user_defs();
        // Constructors
        if named {
            self.line(
                1,
                "/** Trades the named instruments, in the order of `instruments {}`, with the default parameters. */",
            );
            self.line(
                1,
                &format!(
                    "explicit {}(std::vector<atl::InstrumentId> ids) : ids_(std::move(ids)) {{",
                    o.name
                ),
            );
            self.line(2, &format!("if (ids_.size() != {}) {{", self.inst_count()));
            self.line(
                3,
                &format!(
                    "throw std::invalid_argument(\"the program names {} instruments\");",
                    self.inst_count()
                ),
            );
            self.line(2, "}");
            self.line(2, "setup();");
            self.line(1, "}");
        } else {
            self.line(1, "/** Trades `instrument` with the default parameters. */");
            self.line(
                1,
                &format!(
                    "explicit {}(atl::InstrumentId instrument) : instrument_(std::move(instrument)) {{",
                    o.name
                ),
            );
            self.line(2, "setup();");
            self.line(1, "}");
            self.line(0, "");
            self.line(1, "/** Trades the one instrument in `ids`, for a runner. */");
            self.line(
                1,
                &format!(
                    "explicit {}(std::vector<atl::InstrumentId> ids) : {}(ids.at(0)) {{}}",
                    o.name, o.name
                ),
            );
            self.line(0, "");
            self.line(
                1,
                "/** Trades `instrument` with `params`; throws `std::invalid_argument` if a bound is violated. */",
            );
            self.line(1, &format!("{}(atl::InstrumentId instrument, Params params) : instrument_(std::move(instrument)), params_(params) {{", o.name));
            self.line(2, "setup();");
            self.line(1, "}");
        }
        self.line(0, "");
        self.set_method();
        self.pricing_methods();
        if let Some(body) = &ir.handlers.on_start {
            self.line(1, "/** `on_start`. */");
            self.line(1, "template <class Ctx>");
            self.line(1, "void on_start(Ctx&) {");
            self.fp_contract();
            self.in_on_bar = false;
            self.stmts(body, 2);
            self.line(1, "}");
            self.line(0, "");
        }
        // on_bar / on_bars
        self.line(1, "/** Series every bar, then `on_bar` once the warm-up is over. */");
        self.line(1, "template <class Ctx>");
        if named {
            self.line(1, "void on_bars(Ctx& ctx, const atl::strategy::BarSlice& slice) {");
        } else {
            self.line(1, "void on_bar(Ctx& ctx, const atl::strategy::BarEvent& bar) {");
        }
        self.fp_contract();
        if named {
            self.line(2, "// A period missing any named instrument is skipped.");
            for k in 0..self.inst_count() {
                let n = self.inst_name(k);
                self.line(2, &format!("const auto* bar_{} = slice.find(ids_[{}]);", n, k));
                self.line(2, &format!("if (bar_{} == nullptr) {{", n));
                self.line(3, "return;");
                self.line(2, "}");
            }
        } else {
            self.line(2, "if (!(bar.instrument_ == instrument_)) {");
            self.line(3, "return;");
            self.line(2, "}");
        }
        self.data_sample(2, "", if named { "slice.period_end_" } else { "bar.period_end_" });
        self.line(2, "++bars_;");
        self.in_on_bar = true;
        self.series_lines(2);
        for &k in &ir.kept {
            let v = self.node_v(k);
            if matches!(
                ir.nodes[k].kind,
                NodeKind::Num(_) | NodeKind::Bool(_) | NodeKind::Param(_)
            ) {
                continue;
            }
            let name = self.kept_name(k);
            self.line(2, &format!("{} = {};", name, v.code));
        }
        self.line(2, "if (bars_ < warmup_) {");
        self.line(3, "return;");
        self.line(2, "}");
        if ir.uses_held {
            if named {
                for k in 0..self.inst_count() {
                    let n = self.inst_name(k);
                    self.line(
                        2,
                        &format!("const auto net_{} = ctx.portfolio().net_quantity_of(ids_[{}]);", n, k),
                    );
                    self.line(2, &format!("if (!net_{}) {{", n));
                    self.line(3, "return;");
                    self.line(2, "}");
                    self.line(
                        2,
                        &format!(
                            "[[maybe_unused]] const double held_{n} = atls::ops::to_double(*net_{n});",
                            n = n
                        ),
                    );
                }
            } else {
                self.line(2, "const auto net = ctx.portfolio().net_quantity_of(instrument_);");
                self.line(2, "if (!net) {");
                self.line(3, "return;");
                self.line(2, "}");
                self.line(2, "const double held = atls::ops::to_double(*net);");
            }
        }
        if named {
            for k in 0..self.inst_count() {
                let n = self.inst_name(k);
                self.line(2, &format!("atls::ops::Target target_{};", n));
            }
        } else {
            self.line(2, "atls::ops::Target target;");
        }
        if let Some(body) = &ir.handlers.on_bar {
            self.stmts(body, 2);
        }
        if named {
            for k in 0..self.inst_count() {
                let n = self.inst_name(k);
                let net = format!("*net_{n}");
                self.submit_lines(
                    2,
                    &format!("target_{n}"),
                    &format!("ids_[{k}]"),
                    &format!("bar_{n}->bar_.close_"),
                    ir.uses_held.then_some(net.as_str()),
                );
            }
        } else {
            self.submit_lines(
                2,
                "target",
                "instrument_",
                "bar.bar_.close_",
                ir.uses_held.then_some("*net"),
            );
        }
        self.line(1, "}");
        self.line(0, "");
        self.in_on_bar = false;
        if let Some(body) = &ir.handlers.on_fill {
            self.line(1, "/** `on_fill`, for this instrument's fills. */");
            self.line(1, "template <class Ctx>");
            self.line(1, "void on_fill(Ctx&, const atl::strategy::Fill& fill) {");
            self.fp_contract();
            self.line(2, "if (!(fill.instrument_ == instrument_)) {");
            self.line(3, "return;");
            self.line(2, "}");
            if Self::handler_reads_fill(body) {
                self.line(
                    2,
                    "[[maybe_unused]] const double fill_price = atls::ops::to_double(fill.price_);",
                );
                self.line(
                    2,
                    "[[maybe_unused]] const double fill_quantity = atls::ops::to_double(fill.quantity_);",
                );
                self.line(
                    2,
                    "[[maybe_unused]] const bool fill_buy = fill.side_ == atl::OrderSide::BUY;",
                );
            }
            self.stmts(body, 2);
            self.line(1, "}");
            self.line(0, "");
        }
        if !ir.data.is_empty() {
            let check = if named {
                "if (r.instrument_) {\n      throw std::invalid_argument(\"a program with instruments {} takes data values that name no instrument\");\n    }"
            } else {
                "if (r.instrument_ && !(*r.instrument_ == instrument_)) {\n      throw std::invalid_argument(\"a data record names another instrument than the program's\");\n    }"
            };
            self.on_data_method(check, "this->add_data(r.name_, event.known_at_, r.value_);");
            self.add_data_method(1);
        }
        if let Some(body) = &ir.handlers.on_stop {
            self.line(1, "/** `on_stop`. */");
            self.line(1, "template <class Ctx>");
            self.line(1, "void on_stop(Ctx&) {");
            self.fp_contract();
            self.stmts(body, 2);
            self.line(1, "}");
            self.line(0, "");
        }
        self.line(
            1,
            "/** Checks the bounds, sizes the rings and resets every series and state. */",
        );
        self.line(1, "void setup() {");
        self.fp_contract();
        self.bound_checks(2);
        self.line(2, "bars_ = 0;");
        self.reset_lines(2);
        for n in &ir.data {
            self.line(2, &format!("data_{}_ = atls::DataTape{{}};", n));
            self.line(2, &format!("dv_{}_ = atls::ops::NaN;", n));
        }
        let w = self.warmup_code();
        self.line(2, &format!("warmup_ = static_cast<std::size_t>({});", w));
        self.history_line(2);
        self.line(1, "}");
        self.line(0, "");
        // Members
        if named {
            self.line(1, "std::vector<atl::InstrumentId> ids_;");
        } else {
            self.line(1, "atl::InstrumentId instrument_;");
        }
        self.line(1, "Params params_;");
        self.line(1, &format!("std::string tag_{{\"{}\"}};", o.name.to_lowercase()));
        self.line(1, "atls::ops::OrderPricing pricing_;");
        self.line(1, "std::size_t bars_{0};");
        self.line(1, "std::size_t warmup_{0};");
        self.line(1, "std::size_t history_{0};");
        self.data_members(1);
        self.object_members(1);
        for &k in &ir.kept {
            if matches!(
                ir.nodes[k].kind,
                NodeKind::Num(_) | NodeKind::Bool(_) | NodeKind::Param(_)
            ) {
                continue;
            }
            let ty = if self.node_repr[k] == Repr::Plain {
                Self::cty(ir.nodes[k].ty)
            } else {
                "double"
            };
            let name = self.kept_name(k);
            self.line(1, &format!("{} {}{{}};", ty, name));
        }
        self.measure_functions();
        self.line(0, "};");
        self.line(0, "");
        self.line(0, "} // namespace atls");
    }

    /// One static function per measure, of the signature cmdatl's measure hook calls. Each earlier measure it reads
    /// is computed once, before the curve is walked.
    fn measure_functions(&mut self) {
        fn reads(e: &HExpr, out: &mut Vec<usize>) {
            match &e.kind {
                HKind::Measure(j) => out.push(*j),
                HKind::Unary(_, a) | HKind::Reduce(_, a) => reads(a, out),
                HKind::Binary(_, a, b) => {
                    reads(a, out);
                    reads(b, out);
                }
                HKind::Ternary(c, a, b) => [c, a, b].iter().for_each(|x| reads(x, out)),
                HKind::Call(_, args) | HKind::UserCall(_, args) => args.iter().for_each(|a| reads(a, out)),
                _ => {}
            }
        }
        let ir = self.ir;
        for m in &ir.measures {
            self.line(0, "");
            self.line(
                1,
                &format!(
                    "/** The measure `{}`, from `measures {{}}`: computed after the replay; NaN where it is undefined. */",
                    m.name
                ),
            );
            self.line(
                1,
                &format!(
                    "static double measure_{}([[maybe_unused]] const atl::backtest::MeasureInput& in) {{",
                    m.name
                ),
            );
            self.fp_contract();
            let mut earlier = vec![];
            reads(&m.expr, &mut earlier);
            earlier.sort_unstable();
            earlier.dedup();
            for j in earlier {
                let n = &ir.measures[j].name;
                self.line(2, &format!("const double m_{n} = measure_{n}(in);"));
            }
            let v = self.hexpr(&m.expr);
            self.line(2, &format!("return {};", checked(&v)));
            self.line(1, "}");
        }
    }

    /// The cross-sectional values one statement reads, innermost first.
    fn xs_in(s: &HStmt, out: &mut Vec<(XsOp, HExpr, usize)>) {
        fn walk(e: &HExpr, out: &mut Vec<(XsOp, HExpr, usize)>) {
            match &e.kind {
                HKind::Xs(op, a, id) => {
                    walk(a, out);
                    out.push((*op, (**a).clone(), *id));
                }
                HKind::Unary(_, a) => walk(a, out),
                HKind::Binary(_, a, b) => {
                    walk(a, out);
                    walk(b, out);
                }
                HKind::Ternary(a, b, c) => {
                    walk(a, out);
                    walk(b, out);
                    walk(c, out);
                }
                HKind::Call(_, args) | HKind::UserCall(_, args) => args.iter().for_each(|a| walk(a, out)),
                _ => {}
            }
        }
        match s {
            HStmt::Local { value, .. } | HStmt::Assign { value, .. } | HStmt::Target(_, value) => walk(value, out),
            HStmt::Order { quantity, limit, .. } => std::iter::once(quantity).chain(limit).for_each(|e| walk(e, out)),
            HStmt::If { cond, then, els } => {
                walk(cond, out);
                then.iter().chain(els.iter()).for_each(|t| Self::xs_in(t, out));
            }
            HStmt::For { body, .. } | HStmt::UFor { body, .. } => body.iter().for_each(|t| Self::xs_in(t, out)),
            HStmt::Return(value) | HStmt::UAssign { value, .. } => walk(value, out),
        }
    }

    /// A universe handler: each top-level statement runs across every active instrument before the next,
    /// so a cross-sectional value sees every instrument's earlier values.
    /// A universe's lanes take the slice's bars: each instrument's series move, and those past their warm-up are
    /// active.
    fn lane_updates(&mut self, indent: usize) {
        if self.staged.is_some() {
            return self.staged_updates(indent);
        }
        let ir = self.ir;
        let bar = if ir.period_clock { "bar" } else { "*bar" };
        self.line(indent, "for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {");
        self.line(indent + 1, "active_[ln] = 0;");
        self.line(indent + 1, "tg_[ln] = atls::ops::Target{};");
        self.line(indent + 1, "const auto* bar = slice.find(ids_[ln]);");
        self.line(indent + 1, "if (bar == nullptr) {");
        if ir.period_clock {
            // Every instrument takes every period: a missing bar is a row of undefined values.
            self.line(indent + 2, "lanes_[ln].update(params_, nullptr);");
        }
        self.line(indent + 2, "continue;");
        self.line(indent + 1, "}");
        self.line(indent + 1, "lanes_[ln].price_ = bar->bar_.close_;");
        self.line(indent + 1, &format!("lanes_[ln].update(params_, {});", bar));
        self.line(indent + 1, "active_[ln] = lanes_[ln].bars_ >= warmup_ ? 1 : 0;");
        self.held_lines(indent + 1);
        self.line(indent, "}");
    }

    /// The period of a universe with a series reduction: the strategy's neutral values, the lanes' values of depth 0
    /// (each lane's clock moves once), then for each depth the reductions of that depth in one scan over the lanes with a
    /// bar this period, the strategy's values of that depth and the lanes' values of that depth.
    fn staged_updates(&mut self, indent: usize) {
        let ir = self.ir;
        let top = self.staged.as_ref().map_or(0, |s| s.top);
        self.strategy_pass(indent, Own::Neutral, 0);
        let bar = if ir.period_clock { "bar" } else { "*bar" };
        self.line(indent, "for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {");
        self.line(indent + 1, "active_[ln] = 0;");
        self.line(indent + 1, "fresh_[ln] = 0;");
        self.line(indent + 1, "tg_[ln] = atls::ops::Target{};");
        self.line(indent + 1, "const auto* bar = slice.find(ids_[ln]);");
        self.line(indent + 1, "if (bar == nullptr) {");
        if ir.period_clock {
            self.line(indent + 2, "lanes_[ln].update(params_, nullptr, *this);");
        }
        self.line(indent + 2, "continue;");
        self.line(indent + 1, "}");
        self.line(indent + 1, "fresh_[ln] = 1;");
        self.line(indent + 1, "lanes_[ln].price_ = bar->bar_.close_;");
        self.line(indent + 1, &format!("lanes_[ln].update(params_, {}, *this);", bar));
        self.line(indent + 1, "active_[ln] = lanes_[ln].bars_ >= warmup_ ? 1 : 0;");
        self.held_lines(indent + 1);
        self.line(indent, "}");
        for d in 1..=top {
            self.reduction_scan(indent, d);
            self.strategy_pass(indent, Own::Shared, d);
            if self.lane_depths.contains(&d) {
                self.line(indent, "for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {");
                if !ir.period_clock {
                    // Restart: a lane without a bar keeps its values.
                    self.line(indent + 1, "if (!fresh_[ln]) {");
                    self.line(indent + 2, "continue;");
                    self.line(indent + 1, "}");
                }
                self.line(indent + 1, &format!("lanes_[ln].update{d}(params_, *this);"));
                self.line(indent, "}");
            }
        }
    }

    /// A staged lane's member functions past depth 0, `update<d>`, for each depth with lane values or windows over them;
    /// they run after the depth's reductions and strategy values, and do not move the lane's clock.
    fn lane_depth_updates(&mut self, shared: &str) {
        let top = self.staged.as_ref().map_or(0, |s| s.top);
        for d in 1..=top {
            self.filter = Some((Own::Lane, Some(d)));
            let saved = std::mem::take(&mut self.out);
            self.series_lines(3);
            let body = std::mem::replace(&mut self.out, saved);
            if body.is_empty() {
                continue;
            }
            self.lane_depths.push(d);
            self.line(0, "");
            self.line(
                2,
                &format!("/** This instrument's series of depth {d}, after the reductions they read. */"),
            );
            self.line(
                2,
                &format!("void update{d}([[maybe_unused]] const Params& params_{shared}) {{"),
            );
            self.fp_contract();
            self.out.push_str(&body);
            self.line(2, "}");
        }
    }

    /// A staged universe's strategy-owned values (neutral and shared), each with its type.
    fn strategy_values(&self) -> Vec<(usize, &'static str)> {
        let ir = self.ir;
        let Some(s) = &self.staged else {
            return vec![];
        };
        (0..ir.nodes.len())
            .filter(|&i| {
                ir.live[i]
                    && s.own[i] != Own::Lane
                    && !matches!(
                        ir.nodes[i].kind,
                        NodeKind::Num(_) | NodeKind::Bool(_) | NodeKind::Param(_)
                    )
            })
            .map(|i| {
                let ty = if self.node_repr[i] == Repr::Plain {
                    Self::cty(ir.nodes[i].ty)
                } else {
                    "double"
                };
                (i, ty)
            })
            .collect()
    }

    /// In a staged universe's `setup()`: the strategy's values, rings and indicators reset, and no lane fresh.
    fn staged_setup(&mut self, indent: usize) {
        self.filter = Some((Own::Shared, None));
        self.reset_lines(indent);
        self.filter = None;
        for (i, _) in self.strategy_values() {
            let name = self.node_name(i);
            self.line(indent, &format!("{name} = {{}};"));
        }
        self.line(indent, "fresh_.assign(ids_.size(), 0);");
    }

    /// A staged universe's strategy members: which lanes have a bar this period, the strategy's values, their rings and
    /// indicators, and each rank's sorted values.
    fn staged_members(&mut self, indent: usize) {
        let ir = self.ir;
        self.line(indent, "std::vector<unsigned char> fresh_;");
        for (i, ty) in self.strategy_values() {
            let name = self.node_name(i);
            self.line(indent, &format!("{ty} {name}{{}};"));
        }
        self.filter = Some((Own::Shared, None));
        self.object_members(indent);
        self.filter = None;
        for i in 0..ir.nodes.len() {
            if ir.live[i] && matches!(ir.nodes[i].kind, NodeKind::Xs(XsOp::Rank, _)) {
                self.line(indent, &format!("std::vector<std::pair<double, std::size_t>> rs{i}_;"));
            }
        }
    }

    /// The strategy's values of one owner and depth, in dependency order, in the strategy's scope.
    fn strategy_pass(&mut self, indent: usize, own: Own, depth: usize) {
        self.filter = Some((own, Some(depth)));
        let (lane, on_bar) = (self.lane, self.in_on_bar);
        self.lane = true;
        self.in_on_bar = true;
        self.series_lines(indent);
        self.lane = lane;
        self.in_on_bar = on_bar;
        self.filter = None;
    }

    /// The series reductions of one depth: one scan over the lanes with a bar this period, accumulating each sum and
    /// count and collecting each rank's values (members: the defined arguments), then each rank sorted and scattered.
    fn reduction_scan(&mut self, indent: usize, d: usize) {
        let ir = self.ir;
        let Some(staged) = &self.staged else {
            return;
        };
        let xs: Vec<(usize, XsOp, usize)> = (0..ir.nodes.len())
            .filter(|&i| ir.live[i] && staged.depth[i] == d)
            .filter_map(|i| match ir.nodes[i].kind {
                NodeKind::Xs(op, a) => Some((i, op, a)),
                _ => None,
            })
            .collect();
        if xs.is_empty() {
            return;
        }
        for &(i, op, _) in &xs {
            match op {
                XsOp::Rank => self.line(indent, &format!("rs{i}_.clear();")),
                XsOp::Count => self.line(indent, &format!("std::size_t rs{i}_n = 0;")),
                XsOp::Sum | XsOp::Mean => {
                    self.line(indent, &format!("double rs{i}_sum = 0;"));
                    self.line(indent, &format!("std::size_t rs{i}_n = 0;"));
                }
            }
        }
        let ranks: Vec<String> = xs
            .iter()
            .filter(|x| x.1 == XsOp::Rank)
            .map(|x| self.node_name(x.0))
            .collect();
        self.line(indent, "for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {");
        self.line(indent + 1, "[[maybe_unused]] auto& L = lanes_[ln];");
        self.line(indent + 1, "if (!fresh_[ln]) {");
        if ir.period_clock {
            // Skip and poison: a lane without a bar takes an undefined rank, and restart keeps it.
            for r in &ranks {
                self.line(indent + 2, &format!("L.{r} = atls::ops::NaN;"));
            }
        }
        self.line(indent + 2, "continue;");
        self.line(indent + 1, "}");
        for r in &ranks {
            self.line(indent + 1, &format!("L.{r} = atls::ops::NaN;"));
        }
        let (prefix, on_bar) = (std::mem::replace(&mut self.prefix, "L.".into()), self.in_on_bar);
        self.in_on_bar = true;
        for &(i, op, a) in &xs {
            let v = checked(&self.node_v(a));
            self.line(indent + 1, &format!("const double v{i} = {v};"));
            self.line(indent + 1, &format!("if (!std::isnan(v{i})) {{"));
            match op {
                XsOp::Rank => self.line(indent + 2, &format!("rs{i}_.emplace_back(v{i}, ln);")),
                XsOp::Count => self.line(indent + 2, &format!("++rs{i}_n;")),
                XsOp::Sum | XsOp::Mean => {
                    self.line(indent + 2, &format!("rs{i}_sum += v{i};"));
                    self.line(indent + 2, &format!("++rs{i}_n;"));
                }
            }
            self.line(indent + 1, "}");
        }
        self.prefix = prefix;
        self.in_on_bar = on_bar;
        self.line(indent, "}");
        for &(i, op, _) in &xs {
            if op == XsOp::Rank {
                // Ascending from 1, ties by universe order (the lane's index).
                let name = self.node_name(i);
                self.line(indent, &format!("std::sort(rs{i}_.begin(), rs{i}_.end());"));
                self.line(indent, &format!("for (std::size_t k = 0; k < rs{i}_.size(); ++k) {{"));
                self.line(
                    indent + 1,
                    &format!("lanes_[rs{i}_[k].second].{name} = static_cast<double>(k + 1);"),
                );
                self.line(indent, "}");
            }
        }
    }

    /// In a lane loop: an active instrument whose holding cannot be read takes no part.
    fn held_lines(&mut self, indent: usize) {
        if !self.ir.uses_held {
            return;
        }
        self.line(indent, "if (active_[ln]) {");
        self.line(
            indent + 1,
            "const auto net = ctx.portfolio().net_quantity_of(ids_[ln]);",
        );
        self.line(indent + 1, "if (!net) {");
        self.line(indent + 2, "active_[ln] = 0;");
        self.line(indent + 1, "} else {");
        self.line(indent + 2, "lanes_[ln].net_ = *net;");
        self.line(indent + 2, "lanes_[ln].held_ = atls::ops::to_double(*net);");
        self.line(indent + 1, "}");
        self.line(indent, "}");
    }

    /// Submits the target of every active instrument.
    fn submit_all(&mut self, indent: usize) {
        let ir = self.ir;
        self.line(indent, "for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {");
        self.line(indent + 1, "if (!active_[ln]) {");
        self.line(indent + 2, "continue;");
        self.line(indent + 1, "}");
        self.submit_lines(
            indent + 1,
            "tg_[ln]",
            "ids_[ln]",
            "lanes_[ln].price_",
            ir.uses_held.then_some("lanes_[ln].net_"),
        );
        self.line(indent, "}");
    }

    /// `on_bars` of a universe with `on_open`/`on_close`: the library's `SessionEdges` says which slice opens the
    /// session and which closes it, by the runner's session window, whatever the interval. `on_open` runs on the
    /// opening slice before its bars enter the series (only `open` is new), `on_close` on the closing slice after
    /// they do; a point (one price at the open, as a daily bar split at the open) enters no series.
    fn session_on_bars(&mut self) {
        let ir = self.ir;
        self.line(2, "const auto edge = edges_.next(slice.bars_.front(), ctx.session());");
        if let Some(body) = &ir.handlers.on_open {
            self.line(2, "if (edge.opens_) {");
            self.line(3, "for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {");
            self.line(4, "active_[ln] = 0;");
            self.line(4, "tg_[ln] = atls::ops::Target{};");
            self.line(4, "const auto* bar = slice.find(ids_[ln]);");
            // An instrument whose opening bar has no open takes no part in `on_open`.
            self.line(4, "if (bar == nullptr || !bar->bar_.open_) {");
            self.line(5, "continue;");
            self.line(4, "}");
            self.line(4, "lanes_[ln].open_now_ = atls::ops::to_double(*bar->bar_.open_);");
            self.line(4, "lanes_[ln].price_ = *bar->bar_.open_;");
            self.line(4, "active_[ln] = lanes_[ln].bars_ >= warmup_ ? 1 : 0;");
            self.held_lines(4);
            self.line(3, "}");
            self.in_on_bar = true;
            self.universe_body(body, 3);
            self.submit_all(3);
            self.line(2, "}");
        }
        self.line(2, "if (!edge.point_) {");
        self.line(3, "++periods_;");
        self.lane_updates(3);
        self.line(2, "}");
        if let Some(body) = &ir.handlers.on_close {
            self.line(2, "if (edge.closes_) {");
            self.in_on_bar = true;
            self.universe_body(body, 3);
            self.submit_all(3);
            self.line(2, "}");
        }
    }

    fn universe_body(&mut self, body: &[HStmt], indent: usize) {
        for s in body {
            let mut xs = vec![];
            Self::xs_in(s, &mut xs);
            for (op, arg, id) in xs {
                self.prefix = "L.".into();
                let v = self.hexpr(&arg);
                let a = checked(&v);
                match builtins::cross_section_reduce(op) {
                    builtins::Reduce::Order => {
                        self.members.push(format!("std::vector<double> xs{}_;", id));
                        self.line(indent, "xs_sort_.clear();");
                        self.line(indent, "for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {");
                        self.line(indent + 1, &format!("xs{}_[ln] = atls::ops::NaN;", id));
                        self.line(indent + 1, "if (!active_[ln]) {");
                        self.line(indent + 2, "continue;");
                        self.line(indent + 1, "}");
                        self.line(indent + 1, "[[maybe_unused]] auto& L = lanes_[ln];");
                        self.line(indent + 1, &format!("const double v = {};", a));
                        self.line(indent + 1, "if (!std::isnan(v)) {");
                        self.line(indent + 2, "xs_sort_.emplace_back(v, ln);");
                        self.line(indent + 1, "}");
                        self.line(indent, "}");
                        self.line(indent, "std::sort(xs_sort_.begin(), xs_sort_.end());");
                        self.line(indent, "for (std::size_t k = 0; k < xs_sort_.size(); ++k) {");
                        self.line(
                            indent + 1,
                            &format!("xs{}_[xs_sort_[k].second] = static_cast<double>(k + 1);", id),
                        );
                        self.line(indent, "}");
                        self.xs_code.insert(id, format!("xs{}_[ln]", id));
                    }
                    builtins::Reduce::Accumulate { sum, count, result } => {
                        // Only what the operator reads: a sum, a count, or both for the mean.
                        let (sum, count) = (*sum, *count);
                        if sum {
                            self.line(indent, &format!("double xs{}_sum = 0;", id));
                        }
                        if count {
                            self.line(indent, &format!("std::size_t xs{}_n = 0;", id));
                        }
                        self.line(indent, "for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {");
                        self.line(indent + 1, "if (!active_[ln]) {");
                        self.line(indent + 2, "continue;");
                        self.line(indent + 1, "}");
                        self.line(indent + 1, "[[maybe_unused]] auto& L = lanes_[ln];");
                        self.line(indent + 1, &format!("const double v = {};", a));
                        self.line(indent + 1, "if (!std::isnan(v)) {");
                        if sum {
                            self.line(indent + 2, &format!("xs{}_sum += v;", id));
                        }
                        if count {
                            self.line(indent + 2, &format!("++xs{}_n;", id));
                        }
                        self.line(indent + 1, "}");
                        self.line(indent, "}");
                        let code = result.replace("{i}", &id.to_string());
                        self.line(indent, &format!("const double xs{} = {};", id, code));
                        self.xs_code.insert(id, format!("xs{}", id));
                    }
                }
            }
            self.prefix = "L.".into();
            self.line(indent, "for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {");
            self.line(indent + 1, "if (!active_[ln]) {");
            self.line(indent + 2, "continue;");
            self.line(indent + 1, "}");
            self.line(indent + 1, "[[maybe_unused]] auto& L = lanes_[ln];");
            self.stmts(std::slice::from_ref(s), indent + 1);
            self.line(indent, "}");
        }
        self.prefix.clear();
    }

    /// `data {}`'s members: each value's received records not yet passed by a bar, and its value at the current bar.
    fn data_members(&mut self, indent: usize) {
        for n in self.ir.data.clone() {
            self.line(indent, &format!("atls::DataTape data_{}_;", n));
            self.line(indent, &format!("double dv_{}_{{atls::ops::NaN}};", n));
        }
    }

    /// Takes each value of `data {}` as known by `end`, the current bar's period end, before its series and handlers.
    fn data_sample(&mut self, indent: usize, owner: &str, end: &str) {
        for n in self.ir.data.clone() {
            self.line(
                indent,
                &format!("{o}dv_{n}_ = {o}data_{n}_.at({e});", o = owner, n = n, e = end),
            );
        }
    }

    /// `add_data`: one received value into its tape.
    fn add_data_method(&mut self, indent: usize) {
        self.line(
            indent,
            "/** Keeps one received value of `data {}` until the bars reach it. */",
        );
        self.line(
            indent,
            "void add_data(std::size_t name, std::chrono::system_clock::time_point at, double value) {",
        );
        for (k, n) in self.ir.data.clone().iter().enumerate() {
            self.line(indent + 1, &format!("if (name == {}) {{", k));
            self.line(indent + 2, &format!("data_{}_.add(at, value);", n));
            self.line(indent + 2, "return;");
            self.line(indent + 1, "}");
        }
        self.line(
            indent + 1,
            "throw std::invalid_argument(\"a data record names no value of data {}: name \" + std::to_string(name));",
        );
        self.line(indent, "}");
        self.line(0, "");
    }

    /// `on_data`: the record type, and the handler that checks a record's instrument and keeps its value.
    fn on_data_method(&mut self, check: &str, body: &str) {
        self.line(1, "/** The record `on_data` takes. */");
        self.line(1, "using data_type = atls::DataRecord;");
        self.line(0, "");
        self.line(
            1,
            "/** Keeps a value of `data {}`: series and handlers read, at each bar, the latest known by its end. */",
        );
        self.line(1, "template <class Ctx>");
        self.line(
            1,
            "void on_data(Ctx&, const atl::strategy::DataEvent<atls::DataRecord>& event) {",
        );
        self.line(2, "const auto& r = event.record_;");
        // The first line of each piece is unindented; the rest carry their own indentation.
        for l in check.lines().chain(body.lines()).filter(|l| !l.is_empty()) {
            let text = if l.starts_with(' ') {
                l.to_string()
            } else {
                format!("    {}", l)
            };
            self.line(0, &text);
        }
        self.line(1, "}");
        self.line(0, "");
    }

    fn program_universe(&mut self) {
        let ir = self.ir;
        let o = self.o;
        // A live series reduction stages the period by depth; without one the universe is printed as before.
        self.staged = Staged::of(ir);
        let staged = self.staged.is_some();
        self.header();
        self.params_struct();
        self.user_defs();
        // The lane: one instrument's series, indicators and state.
        self.line(1, "/** One instrument's series, indicators and state. */");
        self.line(1, "struct Lane {");
        self.line(2, "std::size_t bars_{0};");
        self.line(
            2,
            "atl::Decimal64 price_{};  // the price of this instrument's last event, for limit pricing",
        );
        if ir.session {
            self.line(2, "double open_now_{atls::ops::NaN};");
        }
        self.data_members(2);
        if !ir.data.is_empty() {
            self.add_data_method(2);
        }
        if ir.uses_held {
            self.line(2, "double held_{0};");
            self.line(2, "atl::Decimal64 net_{};");
        }
        if staged {
            self.filter = Some((Own::Lane, None));
            self.lane_scope = true;
        }
        for i in 0..ir.nodes.len() {
            if !ir.live[i]
                || matches!(
                    ir.nodes[i].kind,
                    NodeKind::Num(_) | NodeKind::Bool(_) | NodeKind::Param(_)
                )
                || !self.in_filter(i)
            {
                continue;
            }
            let ty = if self.node_repr[i] == Repr::Plain {
                Self::cty(ir.nodes[i].ty)
            } else {
                "double"
            };
            let name = self.node_name(i);
            self.line(2, &format!("{} {}{{}};", ty, name));
        }
        self.object_members(2);
        self.line(0, "");
        self.line(2, "/** Sizes the rings and resets every series and state. */");
        self.line(2, "void setup([[maybe_unused]] const Params& params_) {");
        self.fp_contract();
        self.line(3, "bars_ = 0;");
        self.reset_lines(3);
        self.line(2, "}");
        self.line(0, "");
        // A staged lane's updates read the strategy's values through `shared`.
        let shared = if staged {
            format!(", [[maybe_unused]] const {}& shared", o.name)
        } else {
            String::new()
        };
        if ir.period_clock {
            self.line(2, "/** Takes this instrument's bar, or a missing period (`nullptr`): fields, then series in dependency order. */");
            self.line(
                2,
                &format!(
                    "void update([[maybe_unused]] const Params& params_, const atl::strategy::BarEvent* bar{shared}) {{"
                ),
            );
        } else {
            self.line(
                2,
                "/** Takes this instrument's bar: fields, then series in dependency order. */",
            );
            self.line(
                2,
                &format!(
                    "void update([[maybe_unused]] const Params& params_, const atl::strategy::BarEvent& bar{shared}) {{"
                ),
            );
        }
        self.fp_contract();
        self.line(3, "++bars_;");
        self.lane = true;
        self.in_on_bar = true;
        if staged {
            self.filter = Some((Own::Lane, Some(0)));
        }
        self.series_lines(3);
        self.line(2, "}");
        if staged {
            self.lane_depth_updates(&shared);
        }
        self.lane = false;
        self.filter = None;
        self.lane_scope = false;
        self.line(1, "};");
        self.line(0, "");
        self.line(
            1,
            "/** Trades every instrument in `ids` with the default parameters. */",
        );
        self.line(
            1,
            &format!(
                "explicit {}(std::vector<atl::InstrumentId> ids) : ids_(std::move(ids)) {{",
                o.name
            ),
        );
        self.line(2, "setup();");
        self.line(1, "}");
        self.line(0, "");
        self.set_method();
        self.pricing_methods();
        self.line(
            1,
            "/** Each instrument's series, then the handlers across every instrument past its warm-up. */",
        );
        self.line(1, "template <class Ctx>");
        self.line(1, "void on_bars(Ctx& ctx, const atl::strategy::BarSlice& slice) {");
        self.fp_contract();
        if !ir.data.is_empty() {
            self.line(2, "for (auto& lane : lanes_) {");
            self.data_sample(3, "lane.", "slice.period_end_");
            self.line(2, "}");
        }
        if ir.session {
            self.session_on_bars();
        } else {
            self.line(2, "++periods_;");
            self.lane_updates(2);
            self.in_on_bar = true;
            if let Some(body) = &ir.handlers.on_bar {
                self.universe_body(body, 2);
            }
            self.submit_all(2);
        }
        self.line(1, "}");
        self.line(0, "");
        self.in_on_bar = false;
        if !ir.data.is_empty() {
            self.on_data_method(
                "",
                "if (!r.instrument_) {\n      for (auto& lane : lanes_) {\n        lane.add_data(r.name_, event.known_at_, r.value_);\n      }\n      return;\n    }\n    for (std::size_t ln = 0; ln < lanes_.size(); ++ln) {\n      if (ids_[ln] == *r.instrument_) {\n        lanes_[ln].add_data(r.name_, event.known_at_, r.value_);\n        return;\n      }\n    }\n    throw std::invalid_argument(\"a data record names an instrument outside the universe\");",
            );
        }
        self.line(1, "/** Checks the bounds and resets every instrument. */");
        self.line(1, "void setup() {");
        self.fp_contract();
        self.bound_checks(2);
        self.line(2, "periods_ = 0;");
        if ir.session {
            self.line(2, "edges_ = atl::strategy::SessionEdges{};");
        }
        self.line(2, "lanes_.assign(ids_.size(), Lane{});");
        self.line(2, "for (auto& lane : lanes_) {");
        self.line(3, "lane.setup(params_);");
        self.line(2, "}");
        self.line(2, "active_.assign(ids_.size(), 0);");
        self.line(2, "tg_.assign(ids_.size(), atls::ops::Target{});");
        if staged {
            self.staged_setup(2);
        }
        let members = self.members.clone();
        for m in &members {
            // `std::vector<T> name_;` -> `name_.assign(n, T{})`
            let name = m.trim_end_matches(';').rsplit(' ').next().unwrap_or("").to_string();
            self.line(2, &format!("{}.assign(ids_.size(), {{}});", name));
        }
        let w = self.warmup_code();
        self.line(2, &format!("warmup_ = static_cast<std::size_t>({});", w));
        self.history_line(2);
        self.line(1, "}");
        self.line(0, "");
        self.line(1, "std::vector<atl::InstrumentId> ids_;");
        self.line(1, "Params params_;");
        self.line(1, &format!("std::string tag_{{\"{}\"}};", o.name.to_lowercase()));
        self.line(1, "atls::ops::OrderPricing pricing_;");
        self.line(1, "std::size_t warmup_{0};");
        self.line(1, "std::size_t history_{0};");
        self.line(1, "std::size_t periods_{0};");
        if ir.session {
            self.line(1, "atl::strategy::SessionEdges edges_;");
        }
        self.line(1, "std::vector<Lane> lanes_;");
        self.line(1, "std::vector<unsigned char> active_;");
        self.line(1, "std::vector<atls::ops::Target> tg_;");
        self.line(1, "std::vector<std::pair<double, std::size_t>> xs_sort_;");
        if staged {
            self.staged_members(1);
        }
        for m in &members {
            self.line(1, m);
        }
        self.measure_functions();
        self.line(0, "};");
        self.line(0, "");
        self.line(0, "} // namespace atls");
    }

    /// The functions of `functions {}` (static members) and one struct per user indicator and policy used.
    fn user_defs(&mut self) {
        let ir = self.ir;
        for f in &ir.functions {
            let args: Vec<String> = f
                .args
                .iter()
                .map(|(n, t)| format!("{} a_{}", if *t == Ty::Int { "std::int64_t" } else { "double" }, n))
                .collect();
            self.line(
                1,
                &format!(
                    "/** `{}`, from `functions {{}}`: an undefined argument makes the call undefined. */",
                    f.name
                ),
            );
            self.line(
                1,
                &format!(
                    "static {} f_{}({}) {{",
                    if f.ret == Ty::Int { "std::int64_t" } else { "double" },
                    f.name,
                    args.join(", ")
                ),
            );
            self.fp_contract();
            let nan: Vec<String> = f
                .args
                .iter()
                .filter(|a| a.1 != Ty::Int)
                .map(|a| format!("std::isnan(a_{})", a.0))
                .collect();
            if !nan.is_empty() {
                self.line(2, &format!("if ({}) {{", nan.join(" || ")));
                self.line(3, "return atls::ops::NaN;");
                self.line(2, "}");
            }
            if f.external {
                let args: Vec<String> = f
                    .args
                    .iter()
                    .map(|(n, t)| {
                        if *t == Ty::Bool {
                            format!("a_{n} != 0")
                        } else {
                            format!("a_{n}")
                        }
                    })
                    .collect();
                let call = format!("atls::user::{}({})", f.name, args.join(", "));
                self.line(
                    2,
                    &format!(
                        "return {};",
                        if f.ret == Ty::Bool {
                            format!("{call} ? 1.0 : 0.0")
                        } else {
                            call
                        }
                    ),
                );
            }
            self.enter_user(&f.locals, f.args.clone(), vec![], vec![]);
            self.stmts(&f.body, 2);
            self.leave_user();
            self.line(1, "}");
            self.line(0, "");
        }
        let mut done: Vec<String> = vec![];
        for i in 0..ir.nodes.len() {
            if !ir.live[i] {
                continue;
            }
            if let NodeKind::UInd { def, miss, .. } = &ir.nodes[i].kind {
                let ty = Self::uind_type(&ir.indicators[*def], miss.policy);
                if !done.contains(&ty) {
                    done.push(ty);
                    self.indicator_struct(*def, miss.policy);
                }
            }
        }
    }

    /// Whether a divisor inside a user body is known nonzero.
    fn unonzero(&self, b: &HExpr) -> bool {
        match &b.kind {
            HKind::Num(v) => *v != 0.0,
            HKind::UArg(i) => self.unonzero_args.contains(i),
            _ => false,
        }
    }

    fn enter_user(
        &mut self,
        locals: &'a [Local],
        args: Vec<(String, Ty)>,
        states: Vec<(String, Ty)>,
        values: Vec<String>,
    ) {
        self.fn_locals = Some(locals);
        self.uargs = args;
        self.ustates = states;
        self.uvalues = values;
        self.force_checked = true;
        self.local_repr.clear();
    }

    fn leave_user(&mut self) {
        self.fn_locals = None;
        self.uargs.clear();
        self.ustates.clear();
        self.uvalues.clear();
        self.force_checked = false;
        self.local_repr.clear();
    }

    /// The declarations of the program's external C++ in `atls::user`, and a check that each class is defined.
    fn extern_decls(&mut self) {
        let ir = self.ir;
        // Inside `atls::user`, where `std` may name the user's class.
        let cty = |t: Ty| match t {
            Ty::Int => "::std::int64_t",
            Ty::Real => "double",
            Ty::Bool => "bool",
        };
        let classes: Vec<&str> = ir
            .indicators
            .iter()
            .filter(|d| d.external)
            .map(|d| d.name.as_str())
            .collect();
        let fns: Vec<&FnIr> = ir.functions.iter().filter(|f| f.external).collect();
        if classes.is_empty() && fns.is_empty() {
            return;
        }
        self.line(0, "namespace user {");
        for c in &classes {
            self.line(0, &format!("class {c};"));
        }
        for f in &fns {
            let args: Vec<&str> = f.args.iter().map(|a| cty(a.1)).collect();
            self.line(0, &format!("{} {}({});", cty(f.ret), f.name, args.join(", ")));
        }
        self.line(0, "} // namespace user");
        self.line(0, "");
        for c in &classes {
            self.line(0, &format!("static_assert(atls::ops::is_complete<user::{c}>::value, \"atls::user::{c} is not defined: include a header that defines it before this one (with cmdatl, the run spec's header key)\");"));
        }
        if !classes.is_empty() {
            self.line(0, "");
        }
    }

    /// An external indicator as a struct with the interface of a user indicator's: the C++ class `atls::user::NAME`,
    /// built from the int arguments on the first step after a reset, its values hidden until the warm-up has passed.
    fn extern_struct(&mut self, d: usize, policy: Policy) {
        let ir = self.ir;
        let def = &ir.indicators[d];
        let name_of = |&k: &usize| format!("a_{}", def.args[k].0);
        let consts: Vec<String> = def.const_args().iter().map(name_of).collect();
        let series: Vec<String> = def.series_args().iter().map(name_of).collect();
        self.enter_user(&def.locals, def.args.clone(), vec![], vec![]);
        let warm = def
            .warmup
            .as_ref()
            .map(|(_, h)| format!("static_cast<std::size_t>({})", plain(&self.hexpr(h))));
        self.leave_user();
        self.line(
            1,
            &format!(
                "/** The external indicator `{}` with `missing = {}`: the C++ class `atls::user::{0}`. */",
                def.name,
                policy.name()
            ),
        );
        self.line(1, &format!("struct {} {{", Self::uind_type(def, policy)));
        for c in &consts {
            self.line(2, &format!("std::int64_t {c}{{0}};"));
        }
        self.line(2, &format!("std::optional<atls::user::{}> u_;", def.name));
        self.line(2, "std::size_t steps_{0};");
        self.line(2, "bool poisoned_{false};");
        for v in &def.values {
            self.line(2, &format!("double v_{}{{atls::ops::NaN}};", v.name));
        }
        let params: Vec<String> = consts.iter().map(|c| format!("std::int64_t p{}", &c[1..])).collect();
        self.line(2, &format!("void set({}) {{", params.join(", ")));
        for c in &consts {
            self.line(3, &format!("{c} = p{};", &c[1..]));
        }
        self.line(2, "}");
        self.line(2, "void reset() {");
        self.line(3, "u_.reset();");
        self.line(3, "steps_ = 0;");
        for v in &def.values {
            self.line(3, &format!("v_{} = atls::ops::NaN;", v.name));
        }
        self.line(2, "}");
        self.line(
            2,
            "/** One step on defined inputs: the class's update, then its values once the warm-up has passed. */",
        );
        let sargs: Vec<String> = series.iter().map(|s| format!("double {s}")).collect();
        self.line(2, &format!("void step({}) {{", sargs.join(", ")));
        self.fp_contract();
        self.line(3, "if (!u_) {");
        self.line(4, &format!("u_.emplace({});", consts.join(", ")));
        self.line(3, "}");
        self.line(3, &format!("u_->update({});", series.join(", ")));
        self.line(3, "++steps_;");
        if let Some(w) = &warm {
            self.line(3, &format!("if (steps_ < {w}) {{"));
            self.line(4, "return;");
            self.line(3, "}");
        }
        for v in &def.values {
            self.line(3, &format!("v_{n} = static_cast<double>(u_->{n}());", n = v.name));
        }
        self.line(2, "}");
        self.line(1, "};");
        self.line(0, "");
    }

    /// A user indicator as a struct: fixed arguments, the window's rings, states, values, and the step.
    fn indicator_struct(&mut self, d: usize, policy: Policy) {
        let ir = self.ir;
        let def = &ir.indicators[d];
        if def.external {
            self.extern_struct(d, policy);
            return;
        }
        let ty = Self::uind_type(def, policy);
        let states: Vec<(String, Ty)> = def.states.iter().map(|s| (s.name.clone(), s.ty)).collect();
        let values: Vec<String> = def.values.iter().map(|v| v.name.clone()).collect();
        let series = def.series_args();
        let consts = def.const_args();
        let cty = |t: Ty| if t == Ty::Int { "std::int64_t" } else { "double" };
        self.enter_user(&def.locals, def.args.clone(), states.clone(), values.clone());
        self.unonzero_args = def.nonzero.clone();
        self.line(
            1,
            &format!(
                "/** The indicator `{}` with `missing = {}`, from its definition. */",
                def.name,
                policy.name()
            ),
        );
        self.line(1, &format!("struct {} {{", ty));
        for &c in &consts {
            self.line(2, &format!("std::int64_t a_{}{{0}};", def.args[c].0));
        }
        if def.window.is_some() {
            for &s in &series {
                self.line(2, &format!("atls::ops::Ring w_{}_;", def.args[s].0));
            }
        }
        self.line(2, "std::size_t count_{0};");
        self.line(2, "std::size_t steps_{0};");
        self.line(2, "bool poisoned_{false};");
        for st in &def.states {
            self.line(2, &format!("{} s_{}{{0}};", cty(st.ty), st.name));
        }
        for v in &def.values {
            self.line(2, &format!("double v_{}{{atls::ops::NaN}};", v.name));
        }
        let size = def.window.as_ref().map(|(_, _, h)| {
            let v = self.hexpr(h);
            format!("static_cast<std::size_t>({})", plain(&v))
        });
        let warm = def.warmup.as_ref().map(|(_, h)| {
            let v = self.hexpr(h);
            format!("static_cast<std::size_t>({})", plain(&v))
        });
        // set
        let params: Vec<String> = consts
            .iter()
            .map(|&c| format!("std::int64_t {}", def.args[c].0))
            .collect();
        self.line(2, &format!("void set({}) {{", params.join(", ")));
        for &c in &consts {
            self.line(3, &format!("a_{n} = {n};", n = def.args[c].0));
        }
        if let Some(sz) = &size {
            for &s in &series {
                self.line(3, &format!("w_{}_.reset({} + 1);", def.args[s].0, sz));
            }
        }
        self.line(2, "}");
        // reset
        self.line(2, "void reset() {");
        self.fp_contract();
        if size.is_some() {
            for &s in &series {
                self.line(3, &format!("w_{}_.clear();", def.args[s].0));
            }
        }
        self.line(3, "count_ = 0;");
        self.line(3, "steps_ = 0;");
        for st in &def.states {
            let v = self.hexpr(&st.init);
            let code = if st.ty == Ty::Int { plain(&v) } else { checked(&v) };
            self.line(3, &format!("s_{} = {};", st.name, code));
        }
        for v in &def.values {
            self.line(3, &format!("v_{} = atls::ops::NaN;", v.name));
        }
        self.line(2, "}");
        let sargs: Vec<String> = series.iter().map(|&s| format!("double a_{}", def.args[s].0)).collect();
        let snames: Vec<String> = series.iter().map(|&s| format!("a_{}", def.args[s].0)).collect();
        // step: defined inputs
        self.line(2, "/** One step on defined inputs: update, the window, the values. */");
        self.line(2, &format!("void step({}) {{", sargs.join(", ")));
        self.fp_contract();
        self.step_body(d, &size, false);
        self.line(2, "}");
        if policy == Policy::Skip {
            self.line(
                2,
                "/** One step that may be missing: a missing step takes its slot in the window, runs `leave` for a valid tuple leaving it and computes the values again, but runs no `update` or `enter`. */",
            );
            self.line(2, &format!("void step_skip({}) {{", sargs.join(", ")));
            self.fp_contract();
            let nan: Vec<String> = snames.iter().map(|n| format!("std::isnan({})", n)).collect();
            self.line(3, &format!("const bool ok = !({});", nan.join(" || ")));
            self.step_body(d, &size, true);
            self.line(2, "}");
        }
        // values
        // The values need not read the current input.
        let vargs: Vec<String> = sargs.iter().map(|a| format!("[[maybe_unused]] {a}")).collect();
        self.line(2, &format!("void values({}) {{", vargs.join(", ")));
        self.fp_contract();
        let mut cond = vec![];
        if let Some(sz) = &size {
            cond.push(format!("w_{}_.seen() < {}", def.args[series[0]].0, sz));
        }
        if let Some(w) = &warm {
            cond.push(format!("steps_ < {}", w));
        }
        if !cond.is_empty() {
            self.line(3, &format!("if ({}) {{", cond.join(" || ")));
            for v in &def.values {
                self.line(4, &format!("v_{} = atls::ops::NaN;", v.name));
            }
            self.line(4, "return;");
            self.line(3, "}");
        }
        for v in &def.values {
            let x = self.hexpr(&v.expr);
            self.line(3, &format!("v_{} = {};", v.name, checked(&x)));
        }
        self.line(2, "}");
        self.line(1, "};");
        self.line(0, "");
        self.leave_user();
        self.unonzero_args.clear();
    }

    /// The body of a step: `update`, the window (enter the new values, leave the oldest), the values.
    fn step_body(&mut self, d: usize, size: &Option<String>, skip: bool) {
        let ir = self.ir;
        let def = &ir.indicators[d];
        let series = def.series_args();
        let snames: Vec<String> = series.iter().map(|&s| format!("a_{}", def.args[s].0)).collect();
        let (ind, guard) = if skip { (4, true) } else { (3, false) };
        if !def.update.is_empty() {
            if guard {
                self.line(3, "if (ok) {");
            }
            self.line(ind, "{");
            self.stmts(&def.update, ind + 1);
            self.line(ind, "}");
            if guard {
                self.line(3, "}");
            }
        }
        if let Some(sz) = size {
            for (k, &s) in series.iter().enumerate() {
                let v = if skip {
                    format!("ok ? {} : atls::ops::NaN", snames[k])
                } else {
                    snames[k].clone()
                };
                self.line(3, &format!("w_{}_.push({});", def.args[s].0, v));
            }
            if guard {
                self.line(3, "if (ok) {");
            }
            self.line(ind, "{");
            if let Some((ids, body)) = &def.enter {
                for (k, id) in ids.iter().enumerate() {
                    let name = def.locals[*id].name.clone();
                    self.local_repr.insert(*id, Repr::Checked);
                    self.line(
                        ind + 1,
                        &format!("[[maybe_unused]] const double l_{} = {};", name, snames[k]),
                    );
                }
                self.stmts(body, ind + 1);
            }
            if def.uses_count {
                self.line(ind + 1, "++count_;");
            }
            self.line(ind, "}");
            if guard {
                self.line(3, "}");
            }
            let first = def.args[series[0]].0.clone();
            self.line(3, &format!("if (w_{}_.seen() > {}) {{", first, sz));
            let olds: Vec<String> = series
                .iter()
                .map(|&s| format!("w_{}_.ago({})", def.args[s].0, sz))
                .collect();
            if skip {
                self.line(4, &format!("if (!std::isnan({})) {{", olds[0]));
            }
            let li = if skip { 5 } else { 4 };
            if let Some((ids, body)) = &def.leave {
                for (k, id) in ids.iter().enumerate() {
                    let name = def.locals[*id].name.clone();
                    self.local_repr.insert(*id, Repr::Checked);
                    self.line(li, &format!("[[maybe_unused]] const double l_{} = {};", name, olds[k]));
                }
                self.stmts(body, li);
            }
            if def.uses_count {
                self.line(li, "--count_;");
            }
            if skip {
                self.line(4, "}");
            }
            self.line(3, "}");
        }
        if skip {
            self.line(3, "if (ok) {");
            self.line(4, "++steps_;");
            self.line(3, "}");
        } else {
            self.line(3, "++steps_;");
        }
        self.line(3, &format!("values({});", snames.join(", ")));
    }

    /// No fused multiply-add: `a * b - c` rounds twice, as the interpreter does, whatever the
    /// includer's flags (clang fuses by default, which changed targets in the fuzz).
    fn fp_contract(&mut self) {
        self.line(0, "#if defined(__clang__)");
        self.line(2, "#pragma clang fp contract(off)");
        self.line(0, "#endif");
    }

    /// The count a poison threshold is measured in: the bars the values have taken, or for a staged universe's
    /// strategy-owned values the periods delivered.
    fn clock(&self) -> &'static str {
        if self.staged.is_some() && !self.lane_scope {
            "periods_"
        } else {
            "bars_"
        }
    }

    /// Updates indicators over one input that share a policy. Restart: an undefined input restarts them
    /// all. Skip: the undefined value takes its slot and is left out. Poison: the first undefined value
    /// after the input's own warm-up makes them undefined for good.
    fn ind_update(&mut self, consumers: &[usize], input: usize, ring: Option<String>, at: usize) {
        let ir = self.ir;
        let mode = self.o.indicators;
        let policy = consumers
            .first()
            .map(|&c| policy_of(&ir.nodes[c].kind))
            .unwrap_or(Policy::Restart);
        let naive = mode == Indicators::Naive;
        let input_v = self.node_v(input);
        let x = checked(&input_v);
        let check = ir.nodes[input].class != Class::Always;
        if !self.lane {
            for &c in consumers {
                let name = self.node_name(c);
                self.line(at, &format!("double {};", name));
            }
        }
        let mut body: Vec<String> = vec![];
        let share = self.o.share_rings;
        let own_ring = |c: usize| -> String {
            if share {
                ring.clone().unwrap()
            } else {
                format!("ring{}_", c)
            }
        };
        let mut pushed = false;
        for &c in consumers {
            let NodeKind::Ind(ind, _, _, _) = &ir.nodes[c].kind else {
                continue;
            };
            let name = self.node_name(c);
            match ring_need(*ind, mode, policy) {
                Some(_) => {
                    let r = own_ring(c);
                    if !share || !pushed {
                        body.push(format!("{}.push({});", r, x));
                        pushed = share;
                    }
                    let f = if naive { "recompute" } else { "update" };
                    body.push(format!("{} = ind{}_.{}({});", name, c, f, r));
                }
                None if policy == Policy::Skip && builtins::skip_keeps_value(*ind) => {
                    // A missing value is skipped: the indicator keeps its last value.
                    body.push(format!(
                        "{n} = std::isnan({x}) ? ind{c}_.value_ : ind{c}_.update({x});",
                        n = name,
                        x = x,
                        c = c
                    ));
                }
                None => body.push(format!("{} = ind{}_.update({});", name, c, x)),
            }
        }
        if policy == Policy::Skip || !check {
            for b in &body {
                self.line(at, b);
            }
            return;
        }
        let restart_lines = |p: &mut Self, depth: usize| {
            let mut cleared = false;
            for &c in consumers {
                let NodeKind::Ind(ind, _, _, _) = &ir.nodes[c].kind else {
                    continue;
                };
                if ring_need(*ind, mode, policy).is_some() {
                    let r = own_ring(c);
                    if !share || !cleared {
                        p.line(depth, &format!("{}.clear();", r));
                        cleared = share;
                    }
                }
                let name = p.node_name(c);
                p.line(depth, &format!("ind{}_.reset();", c));
                p.line(depth, &format!("{} = atls::ops::NaN;", name));
            }
        };
        if policy == Policy::Poison {
            let flag = if share {
                format!("poisoned{}_", input)
            } else {
                format!("poisoned{}_", consumers[0])
            };
            let lb = self.cexpr(&ir.nodes[input].lookback);
            self.line(at, &format!("if ({} || std::isnan({})) {{", flag, x));
            self.line(
                at + 1,
                &format!(
                    "if (!{f} && {clock} >= static_cast<std::size_t>({lb})) {{",
                    f = flag,
                    clock = self.clock(),
                    lb = lb
                ),
            );
            self.line(at + 2, &format!("{} = true;", flag));
            self.line(at + 1, "}");
            restart_lines(self, at + 1);
        } else {
            self.line(at, &format!("if (std::isnan({})) {{", x));
            restart_lines(self, at + 1);
        }
        self.line(at, "} else {");
        for b in &body {
            self.line(at + 1, b);
        }
        self.line(at, "}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn integer_literals_past_32_bits_are_long_long() {
        assert_eq!(super::inum(2147483647.0), "2147483647");
        assert_eq!(super::inum(-2147483647.0), "-2147483647");
        assert_eq!(super::inum(-2147483648.0), "-2147483648LL");
        assert_eq!(super::inum(2147483648.0), "2147483648LL");
        assert_eq!(super::inum(-3037000499.0), "-3037000499LL");
        assert_eq!(super::inum(9e15), "9000000000000000LL");
    }
}
