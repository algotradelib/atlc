//! `series {}` and `state {}`: series expressions become nodes of the series DAG.

use crate::builtins::{self, Definedness};
use crate::frontend::ast::*;
use crate::frontend::diag::{Code, Diag};
use crate::ir::*;

use super::*;

impl Checker<'_> {
    pub(super) fn add_node(&mut self, kind: NodeKind, ty: Ty, class: Class, lookback: CExpr) -> usize {
        // The type is part of the identity: an `int` and a `real` literal of one value are different expressions.
        let key = format!("{:?} {:?}", kind, ty);
        // Bar fields are the inputs: always one node each, so handlers and series agree. A series reduction is one value
        // per expression, so that identical calls over it share one instance.
        let cons = self.opts.share
            || self.cons_inputs
            || matches!(kind, NodeKind::Field(..) | NodeKind::Data(..) | NodeKind::Xs(..));
        if cons && let Some(&id) = self.consed.get(&key) {
            return id;
        }
        let id = self.ir.nodes.len();
        self.ir.nodes.push(Node {
            kind,
            ty,
            class,
            lookback,
        });
        if cons {
            self.consed.insert(key, id);
        }
        id
    }

    pub(super) fn series_decl(&mut self, d: &VarDecl) {
        let Some(id) = self.sexpr(&d.init) else {
            self.poison(&d.name);
            return;
        };
        let ty = self.ir.nodes[id].ty;
        if !self.assignable(d.ty, ty, false, d.init.span, &d.name.name) {
            self.poison(&d.name);
            return;
        }
        if d.ty == Ty::Int {
            self.err(
                Diag::new(
                    Code::IntSeries,
                    "a series is `real` or `bool`",
                    d.ty_span,
                    "write `real`",
                )
                .note("bar values are reals; whole-number series are not supported"),
            );
            self.poison(&d.name);
            return;
        }
        if self.declare(&d.name, Name::Series(id, d.name.span)) {
            self.ir.series.push((d.name.name.clone(), id));
        }
    }

    pub(super) fn sexpr(&mut self, e: &Expr) -> Option<usize> {
        match &e.kind {
            ExprKind::Num(v, int) => Some(self.add_node(
                NodeKind::Num(*v),
                if *int { Ty::Int } else { Ty::Real },
                Class::Always,
                CExpr::Num(1.0),
            )),
            ExprKind::Bool(b) => Some(self.add_node(NodeKind::Bool(*b), Ty::Bool, Class::Always, CExpr::Num(1.0))),
            ExprKind::Name(n) => {
                if let Some(f) = field_of(n) {
                    if !self.bare_fields(n, e.span) {
                        return None;
                    }
                    let class = if f.maybe() || self.ir.period_clock {
                        Class::Maybe
                    } else {
                        Class::Always
                    };
                    return Some(self.add_node(NodeKind::Field(0, f), Ty::Real, class, CExpr::Num(1.0)));
                }
                match self.names.get(n).cloned() {
                    Some((Name::Poisoned, _)) => None,
                    Some((Name::Param(i), _)) => {
                        let ty = self.ir.params[i].ty;
                        Some(self.add_node(NodeKind::Param(i), ty, Class::Always, CExpr::Num(1.0)))
                    }
                    Some((Name::Series(id, _), _)) => Some(id),
                    Some((Name::Data(k), _)) => {
                        Some(self.add_node(NodeKind::Data(k), Ty::Real, Class::Maybe, CExpr::Num(1.0)))
                    }
                    Some((Name::State(_), decl)) => {
                        self.err(
                            Diag::new(
                                Code::SeriesReadsState,
                                format!("series cannot read state `{}`", n),
                                e.span,
                                "state is written by handlers",
                            )
                            .also(decl, "declared in `state {}`")
                            .note("series are computed from bars and params only, before any handler runs"),
                        );
                        None
                    }
                    Some((Name::Local, _)) => None,
                    Some((Name::Measure(_), decl)) => {
                        self.measure_read(n, e.span, decl, false);
                        None
                    }
                    Some((Name::Function(_) | Name::Indicator(_), decl)) => {
                        self.err(
                            Diag::new(
                                Code::FunctionAsValue,
                                format!("`{}` is called with arguments", n),
                                e.span,
                                "not a value",
                            )
                            .also(decl, "declared here"),
                        );
                        None
                    }
                    Some((Name::Instrument(_), _)) => {
                        self.err(
                            Diag::new(
                                Code::InstrumentAsValue,
                                format!("`{}` is an instrument", n),
                                e.span,
                                "read one of its fields",
                            )
                            .note(format!("write `{}.close` (or open, high, low, volume)", n)),
                        );
                        None
                    }
                    None => {
                        if n == "held" {
                            self.err(
                                Diag::new(
                                    Code::SeriesReadsHeld,
                                    "series cannot read `held`",
                                    e.span,
                                    "the position is read in handlers",
                                )
                                .note("series are computed from bars and params only"),
                            );
                        } else if n == "keep" {
                            self.err(Diag::new(
                                Code::KeepInSeries,
                                "`keep` is a handler value",
                                e.span,
                                "not a series",
                            ));
                        } else {
                            self.unknown(n, e.span);
                        }
                        None
                    }
                }
            }
            ExprKind::Unary(op, a) => {
                let a = self.sexpr(a)?;
                let ta = self.ir.nodes[a].ty;
                let ty = self.unary_ty(*op, ta, e.span)?;
                let (class, lb) = (self.ir.nodes[a].class, self.ir.nodes[a].lookback.clone());
                Some(self.add_node(NodeKind::Unary(*op, a), ty, class, lb))
            }
            ExprKind::Binary(op, a, b) => {
                let (sa, sb) = (a.span, b.span);
                let a = self.sexpr(a);
                let b = self.sexpr(b);
                let (a, b) = (a?, b?);
                let ty = self.binary_ty(*op, self.ir.nodes[a].ty, self.ir.nodes[b].ty, sa, sb, e.span)?;
                let mut class = self.ir.nodes[a].class.max(self.ir.nodes[b].class);
                if *op == BinOp::Div && !self.node_nonzero(b) {
                    class = Class::Maybe;
                }
                let lb = self.lookback_max(&[a, b]);
                Some(self.add_node(NodeKind::Binary(*op, a, b), ty, class, lb))
            }
            ExprKind::Ternary(c, a, b) => {
                let cs = c.span;
                let (c, a2, b2) = (self.sexpr(c), self.sexpr(a), self.sexpr(b));
                let (c, x, y) = (c?, a2?, b2?);
                if self.ir.nodes[c].ty != Ty::Bool {
                    self.err(Diag::new(
                        Code::ConditionNotBool,
                        "a condition must be `bool`",
                        cs,
                        format!("this is `{}`", self.ir.nodes[c].ty.name()),
                    ));
                    return None;
                }
                let mut ty = self.ternary_ty(self.ir.nodes[x].ty, self.ir.nodes[y].ty, a.span, b.span)?;
                let class = self.ir.nodes[c]
                    .class
                    .max(self.ir.nodes[x].class)
                    .max(self.ir.nodes[y].class);
                if ty == Ty::Int && class != Class::Always {
                    // An int that may be undefined is carried as a real (NaN).
                    ty = Ty::Real;
                }
                let lb = self.lookback_max(&[c, x, y]);
                Some(self.add_node(NodeKind::Ternary(c, x, y), ty, class, lb))
            }
            ExprKind::Index(x, k) => {
                let ind = builtins::indexed_window();
                let miss = self.miss_of(ind, &[], None, e.span)?;
                self.indicator(ind, x, k, e.span, true, miss)
            }
            ExprKind::Named(k, _) => {
                self.err(Diag::new(
                    Code::NamedArgumentOutsideCall,
                    format!("`{} = ...` outside a call's arguments", k.name),
                    e.span,
                    "not an expression",
                ));
                None
            }
            ExprKind::Member(call, value) => {
                if let ExprKind::Call(name, args) = &call.kind
                    && builtins::is_pair(&name.name)
                {
                    if !self.no_named(&name.name, args) {
                        return None;
                    }
                    return self.pair(name, args, Some(value), e.span);
                }
                if let ExprKind::Call(name, args) = &call.kind
                    && let Some((Name::Indicator(d), _)) = self.names.get(&name.name).cloned()
                {
                    return self.user_indicator(d, args, Some(value), e.span);
                }
                self.err(
                    Diag::new(
                        Code::MemberNotIndicator,
                        format!("`.{}` reads a value of an indicator", value.name),
                        e.span,
                        "not one",
                    )
                    .note("write `name(args).value` for an indicator with several values"),
                );
                None
            }
            ExprKind::Call(name, args) if matches!(self.names.get(&name.name), Some((Name::Indicator(_), _))) => {
                let Some((Name::Indicator(d), _)) = self.names.get(&name.name).cloned() else {
                    return None;
                };
                self.user_indicator(d, args, None, e.span)
            }
            ExprKind::Call(name, args) if matches!(self.names.get(&name.name), Some((Name::Function(_), _))) => {
                let Some((Name::Function(f), _)) = self.names.get(&name.name).cloned() else {
                    return None;
                };
                if !self.no_named(&name.name, args) {
                    return None;
                }
                let mut ids = vec![];
                for a in args {
                    ids.push(self.sexpr(a));
                }
                let ids: Vec<usize> = ids.into_iter().collect::<Option<_>>()?;
                let tys: Vec<Ty> = ids.iter().map(|&i| self.ir.nodes[i].ty).collect();
                let ret = self.fn_args_ok(f, &tys, args, e.span)?;
                let mut class = ids
                    .iter()
                    .map(|&i| self.ir.nodes[i].class)
                    .max()
                    .unwrap_or(Class::Always);
                if self.ir.functions[f].may_undef {
                    class = Class::Maybe;
                }
                let lb = self.lookback_max(&ids);
                Some(self.add_node(NodeKind::UCall(f, ids), ret, class, lb))
            }
            ExprKind::Call(name, args) => {
                if let Some(ind) = Ind::from_name(&name.name) {
                    let (pos, named) = Self::split_args(args);
                    if builtins::has_partial_form(ind) && pos.len() == 3 {
                        if !self.no_named(&format!("{}(x, n, m)", ind.name()), args) {
                            return None;
                        }
                        return self.partial(ind, pos[0], pos[1], pos[2]);
                    }
                    if pos.len() != 2 {
                        self.err(Diag::new(
                            Code::IndicatorArity,
                            format!("`{}` takes (series, window)", name.name),
                            e.span,
                            format!("{} argument(s)", pos.len()),
                        ));
                        return None;
                    }
                    let window = self.cexpr(pos[1], &format!("`{}`'s window", ind.name()), true)?.0;
                    let miss = self.miss_of(ind, &named, Some(&window), e.span)?;
                    return self.indicator(ind, pos[0], pos[1], e.span, false, miss);
                }
                if !self.no_named(&name.name, args) {
                    return None;
                }
                if builtins::is_pair(&name.name) {
                    return self.pair(name, args, None, e.span);
                }
                if builtins::in_reduction_family(&name.name) {
                    self.reduction_elsewhere(name, e.span);
                    return None;
                }
                if builtins::in_cross_section_family(&name.name) {
                    if self.ir.mode == Mode::Universe {
                        return self.series_xs(name, args, e.span);
                    }
                    self.err(
                        Diag::new(
                            Code::XsInSeries,
                            format!("`{}` in `series {{}}` needs `universe {{}}`", name.name),
                            e.span,
                            "no cross-section here",
                        )
                        .note("a cross-sectional value combines every instrument of a universe at one moment"),
                    );
                    return None;
                }
                let b = self.builtin(name, args.len(), e.span)?;
                let mut ids = vec![];
                for a in args {
                    ids.push(self.sexpr(a));
                }
                let ids: Vec<usize> = ids.into_iter().collect::<Option<_>>()?;
                let tys: Vec<Ty> = ids.iter().map(|&i| self.ir.nodes[i].ty).collect();
                let ty = self.builtin_ty(b, &tys, args)?;
                let mut class = ids
                    .iter()
                    .map(|&i| self.ir.nodes[i].class)
                    .max()
                    .unwrap_or(Class::Always);
                match builtins::function_definedness(b) {
                    Definedness::Propagates => {}
                    Definedness::Always => class = Class::Always,
                    Definedness::Maybe => class = Class::Maybe,
                }
                let lb = self.lookback_max(&ids);
                Some(self.add_node(NodeKind::Call(b, ids), ty, class, lb))
            }
            ExprKind::Field(obj, field) => {
                if let Some((Name::Instrument(i), _)) = self.names.get(&obj.name).cloned() {
                    if let Some(f) = field_of(&field.name) {
                        let class = if f.maybe() { Class::Maybe } else { Class::Always };
                        return Some(self.add_node(NodeKind::Field(i, f), Ty::Real, class, CExpr::Num(1.0)));
                    }
                    self.err(
                        Diag::new(
                            Code::NotASeriesField,
                            format!("`{}.{}` is not a series", obj.name, field.name),
                            field.span,
                            "fields: open, high, low, close, volume, buy_volume, sell_volume, bid_price, bid_quantity, ask_price, ask_quantity",
                        )
                        .note("an instrument's position, `y.held`, is read in handlers"),
                    );
                    return None;
                }
                self.err(
                    Diag::new(
                        Code::FieldsInSeries,
                        format!("`{}` is not available in `series {{}}`", obj.name),
                        e.span,
                        "no fields here",
                    )
                    .note("`fill.*` is read in `on_fill`"),
                );
                None
            }
        }
    }

    /// `xs_sum(x)` and the other cross-sectional reductions in a universe's series: one value per period over the
    /// instruments with a bar whose argument is defined, undefined when there is none; the argument's lookback.
    fn series_xs(&mut self, name: &Ident, args: &[Expr], span: Span) -> Option<usize> {
        let Some(op) = builtins::cross_section(&name.name) else {
            self.err(
                Diag::new(
                    Code::UnknownFunction,
                    format!("unknown function `{}`", name.name),
                    name.span,
                    "not a function",
                )
                .note(builtins::unknown_cross_section_note()),
            );
            return None;
        };
        if args.len() != 1 {
            self.err(Diag::new(
                Code::FunctionArity,
                format!("`{}` takes one argument", name.name),
                span,
                format!("{} given", args.len()),
            ));
            return None;
        }
        let merging = std::mem::replace(&mut self.cons_inputs, true);
        let a = self.sexpr(&args[0]);
        self.cons_inputs = merging;
        let a = a?;
        if !self.ir.nodes[a].ty.numeric() {
            self.err(
                Diag::new(
                    Code::ArgumentType,
                    format!("`{}` needs a number", name.name),
                    args[0].span,
                    format!("this is `{}`", self.ir.nodes[a].ty.name()),
                )
                .note("write `c ? 1 : 0` to count a condition"),
            );
            return None;
        }
        let lb = self.ir.nodes[a].lookback.clone();
        Some(self.add_node(NodeKind::Xs(op, a), Ty::Real, Class::Maybe, lb))
    }

    pub(super) fn real_input(&mut self, id: usize, e: &Expr, what: &str) -> bool {
        if !self.ir.nodes[id].ty.numeric() {
            self.err(Diag::new(
                Code::SeriesNotNumeric,
                format!("`{}` needs a real series", what),
                e.span,
                format!("this is `{}`", self.ir.nodes[id].ty.name()),
            ));
            return false;
        }
        true
    }

    /// One declaration of `state {}`: initialized from literals and parameters.
    pub(super) fn state_decl(&mut self, d: &VarDecl) {
        let ty = d.ty;
        let init = match &d.init.kind {
            ExprKind::Bool(b) => Some((CExpr::Num(if *b { 1.0 } else { 0.0 }), Ty::Bool)),
            _ => self.cexpr(&d.init, "a state's initial value", false),
        };
        match init {
            Some((init, ity)) if self.assignable(ty, ity, false, d.init.span, &d.name.name) => {
                let id = self.ir.state.len();
                self.ir.state.push(StateVar {
                    name: d.name.name.clone(),
                    ty,
                    init,
                    maybe: false,
                    span: d.name.span,
                });
                self.declare(&d.name, Name::State(id));
            }
            _ => self.poison(&d.name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{errors, ok};
    use super::super::testing_ir::series;
    use crate::frontend::ast::Ty;
    use crate::frontend::diag::Code;
    use crate::ir::{Class, Ind, NodeKind, XsOp};
    use crate::sema::{Options, check};

    #[test]
    fn identical_expressions_share_one_node() {
        let src = "series { real a = ma(close, 5); real b = ma(close, 5) + 1; } on_bar { target(a + b); }";
        let ir = ok(src);
        let NodeKind::Binary(_, left, _) = series(&ir, "b").kind else {
            panic!()
        };
        assert_eq!(left, ir.series[0].1);
        // Without sharing, only bar fields are merged.
        let program = crate::frontend::parse(src).unwrap();
        let ir = check(&program, &Options { share: false }).unwrap();
        let smas = ir
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Ind(Ind::Sma, ..)))
            .count();
        assert_eq!(smas, 2);
        let fields = ir
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Field(..)))
            .count();
        assert_eq!(fields, 1);
    }

    #[test]
    fn series_rules() {
        let ir = ok("series { bool up = close > open; real n = up ? 1 : 0; } on_bar { target(n); }");
        assert_eq!(series(&ir, "up").ty, Ty::Bool);
        assert_eq!(series(&ir, "n").ty, Ty::Real);
        assert_eq!(errors("series { int n = 1; } on_bar { target(1); }"), [Code::IntSeries]);
        assert_eq!(
            errors("state { real s = 0; } series { real a = s; } on_bar { target(a); }"),
            [Code::SeriesReadsState]
        );
        assert_eq!(
            errors("series { real a = held; } on_bar { target(a); }"),
            [Code::SeriesReadsHeld]
        );
        assert_eq!(
            errors("series { real a = keep; } on_bar { target(a); }"),
            [Code::KeepInSeries]
        );
        assert_eq!(
            errors("series { real a = b; real b = close; } on_bar { target(a + b); }"),
            [Code::UnknownName]
        );
        assert_eq!(
            errors("series { real a = close > 1 ? 1 : 2; real b = a ? 1 : 2; } on_bar { target(b); }"),
            [Code::ConditionNotBool]
        );
        assert_eq!(
            errors("series { real a = xs_rank(close); } on_bar { target(a); }"),
            [Code::XsInSeries]
        );
        assert_eq!(
            errors("instruments { y; } series { real a = xs_sum(y.close); } on_bar { target(y, a); }"),
            [Code::XsInSeries]
        );
        assert_eq!(
            errors("universe {} series { real a = xs_rank(close, 2); } on_bar { target(a); }"),
            [Code::FunctionArity]
        );
        assert_eq!(
            errors("universe {} series { real a = xs_sum(close > 1); } on_bar { target(a); }"),
            [Code::ArgumentType]
        );
        assert_eq!(
            errors("universe {} series { real a = xs_median(close); } on_bar { target(a); }"),
            [Code::UnknownFunction]
        );
        assert_eq!(
            errors("universe {} series { real a = xs_sum(x = close); } on_bar { target(a); }"),
            [Code::NamedArgumentNotAllowed]
        );
        // In a universe a series reduction is one value per period, undefined over no defined argument.
        let ir = ok("universe {} series { real r = xs_rank(close[2]); real n = xs_count(r); } on_bar { target(n); }");
        assert!(matches!(series(&ir, "n").kind, NodeKind::Xs(XsOp::Count, _)));
        assert_eq!(series(&ir, "n").class, Class::Maybe);
        assert_eq!(super::super::testing_ir::lookback(&ir, "n"), 3.0);
        assert_eq!(
            errors("series { real a = ma(close, 5, 1, 2); } on_bar { target(a); }"),
            [Code::IndicatorArity]
        );
        assert_eq!(
            errors("series { real a = roll_ols(close > 1, open, 5).slope; } on_bar { target(a); }"),
            [Code::SeriesNotNumeric]
        );
        // A failed declaration is poisoned: reading it reports nothing more.
        assert_eq!(
            errors("series { real a = nope; real b = a + 1; } on_bar { target(b); }"),
            [Code::UnknownName]
        );
    }
}
