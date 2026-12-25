//! Lower fixed or historically observed currency pairs onto daily REQUEST
//! clocks. Only the selector executes in the caller (including loop scans).
use super::alternatives::{ReadPaths, Selector};
use super::{
    error, Binding, Compiler, Expr, Expression, FormulaError, IrOp, Merge, Reg, Scalar, Span,
    Target, MAX_TARGETS, SLOT_BASE,
};
use crate::formula::parser::{target_text::TargetText, BarField, BinaryOp};
use crate::formula::request::Rate;
use std::sync::Arc;

type Options = Vec<(TargetText, Option<Reg>, Selector)>;

impl Compiler<'_> {
    pub(in crate::formula::parser) fn rate_arguments<'a>(
        &self,
        key: &str,
        args: &'a [Expr],
        span: Span,
        shadowed: bool,
    ) -> Result<Option<[Option<&'a Expr>; 3]>, FormulaError> {
        let args = match key {
            "CURRENCY_RATE"
                if !self.functions.contains_key(key)
                    && !self.records.contains(key)
                    && self.scalar_type(key).is_none() =>
            {
                args
            }
            ".CURRENCY_RATE"
                if !shadowed
                    && !self.env.contains_key("REQUEST")
                    && matches!(args.first(),Some(Expr::Ident(s,_)) if s.eq_ignore_ascii_case("REQUEST")) =>
            {
                &args[1..]
            }
            _ => return Ok(None),
        };
        let mut slots = [None; 3];
        let mut named = false;
        for (i, arg) in args.iter().enumerate() {
            let (slot, value) = match arg {
                Expr::Named { name, value, span } => {
                    named = true;
                    let n = match name.as_str() {
                        "FROM" => 0,
                        "TO" => 1,
                        "IGNORE_INVALID_CURRENCY" => 2,
                        _ => return Err(error(*span, "Unknown CURRENCY_RATE argument")),
                    };
                    (n, value.as_ref())
                }
                _ if named || i >= 3 => {
                    return Err(error(
                        arg.span(),
                        "CURRENCY_RATE expects from, to and optional ignore_invalid_currency",
                    ))
                }
                _ => (i, arg),
            };
            if slots[slot].replace(value).is_some() {
                return Err(error(value.span(), "Duplicate CURRENCY_RATE argument"));
            }
        }
        if slots[0].is_none() || slots[1].is_none() {
            return Err(error(span, "CURRENCY_RATE requires from and to"));
        }
        Ok(Some(slots))
    }

    pub(super) fn currencies(
        &mut self,
        expr: &Expr,
        paths: &mut ReadPaths,
    ) -> Result<(Reg, Options), FormulaError> {
        let at = expr.span();
        let reg = self.scalar_expr(expr)?;
        if self.scalars.get(reg) != Scalar::Text {
            return Err(error(at, "CURRENCY_RATE expects text currency codes"));
        }
        if self.history_menus.contains(&(at.line, at.col)) {
            return Ok((reg, Vec::new()));
        }
        let series = self.scalars.qualifier(reg) == super::super::Qualifier::Series;
        let mut options = Options::new();
        for leaf in self.request_leaves(reg, at, paths)? {
            let code = match TargetText::compile(self, leaf.reg, at) {
                Ok(code) => code,
                Err(_) if series => return Ok((reg, Vec::new())),
                Err(e) => return Err(e),
            };
            if let Some((_, _, selector)) = options.iter_mut().find(|(name, _, _)| *name == code) {
                if *selector != leaf.selector {
                    *selector = Selector::Any;
                }
                continue;
            }
            let guard = if reg == leaf.reg {
                None
            } else {
                Some(self.emit(
                    IrOp::Binary {
                        op: BinaryOp::SymbolEq,
                        lhs: reg,
                        rhs: leaf.reg,
                    },
                    at,
                )?)
            };
            options.push((code, guard, leaf.selector));
        }
        Ok((reg, options))
    }

    pub(in crate::formula::parser) fn currency_rate(
        &mut self,
        args: [Option<&Expr>; 3],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        if !self.external.is_empty() {
            return Err(error(
                span,
                "CURRENCY_RATE requires a chart or request context",
            ));
        }
        let mut paths = ReadPaths::default();
        let (from_reg, from) = self.currencies(args[0].expect("from currency"), &mut paths)?;
        let (to_reg, to) = self.currencies(args[1].expect("to currency"), &mut paths)?;
        let (optional, currency_flag) =
            self.request_flag(args[2], "ignore_invalid_currency", true)?;
        let mut pairs = Vec::new();
        if from.is_empty() || to.is_empty() {
            // Observe both endpoints simultaneously. A cross product can
            // require unrelated markets or an invalid pair that never ran.
            match self.discover_pairs(from_reg, to_reg, None, span)? {
                None => pairs.push((None, None, Vec::new())),
                Some(keys) => {
                    for key in keys {
                        let pair = Rate::Pair {
                            from: TargetText::literal(key.symbol),
                            to: TargetText::literal(key.interval),
                        };
                        pairs.push((
                            Some(pair),
                            Some(key.guard),
                            key.parent.into_iter().collect(),
                        ));
                    }
                }
            }
        } else {
            for (src, left, a) in &from {
                for (dst, right, b) in &to {
                    if a.intersect(*b).is_none() {
                        continue;
                    }
                    if pairs.len() == MAX_TARGETS {
                        return Err(error(
                            span,
                            "CURRENCY_RATE exceeds the request target or result limit",
                        ));
                    }
                    let guard = match (*left, *right) {
                        (Some(l), Some(r)) => Some(self.binary_expr(BinaryOp::And, l, r, span)?),
                        (l, r) => l.or(r),
                    };
                    let pair = Rate::Pair {
                        from: src.clone(),
                        to: dst.clone(),
                    };
                    pairs.push((Some(pair), guard, Vec::new()));
                }
            }
        }
        let first = self.ops.len();
        let root = self.emit(IrOp::Bar(BarField::Close), span)?;
        self.request_loops.record(&self.ops, first, &[root], span)?;
        let mut value = self.typed_constant(f64::NAN, Scalar::Float, span)?;
        for (pair, guard, parents) in pairs {
            let rate = self.rate_slot(root, pair, optional, parents, span)?;
            if currency_flag.is_some() {
                let IrOp::External(slot) = self.ops[usize::from(rate)] else {
                    unreachable!()
                };
                self.request_check(
                    rate,
                    slot,
                    guard,
                    super::Check::Currency,
                    currency_flag,
                    span,
                )?;
            }
            value = if let Some(cond) = guard {
                self.emit(
                    IrOp::If {
                        cond,
                        then_r: rate,
                        else_r: value,
                    },
                    span,
                )?
            } else {
                rate
            };
        }
        Ok(Binding::Series(value))
    }

    fn rate_slot(
        &mut self,
        root: Reg,
        rate: Option<Rate>,
        optional: bool,
        parents: Vec<Arc<Target>>,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        if self.requests.len() >= super::MAX_RESULTS {
            return Err(error(span, "Too many REQUEST results (maximum 128)"));
        }
        let mut target = if rate.is_some() {
            Target::parse("CURRENCY_RATE", "1D", optional).expect("daily rate")
        } else {
            Target::dormant(true)
        };
        target.rate = rate;
        let slot = SLOT_BASE + self.requests.len() as u8;
        self.requests.push(Expression {
            target,
            parents,
            root,
            slot,
            caller_scope: self.lists.scope,
            target_scope: None,
            isolation: None,
            receiver: self.ops.len() as Reg,
            capture: None,
            merge: Merge::Rate { inverse: false },
            delivery: super::Delivery::Confirmed,
            history_limit: None,
            span,
        });
        self.emit(IrOp::External(slot), span)
    }

    // Apply a single rate to the completed target expression. In particular,
    // MA(C, n) averages n original prices, even across a change of fixing.
    pub(super) fn convert_requested_prices(
        &mut self,
        roots: &mut [Reg],
        span: Span,
    ) -> Result<(), FormulaError> {
        let prices = price_columns(&self.ops);
        let mut conversion = None;
        for root in roots {
            if !prices[usize::from(*root)]
                || !matches!(self.scalars.get(*root), Scalar::Float | Scalar::Int)
            {
                continue;
            }
            let factor = if let Some(reg) = conversion {
                reg
            } else {
                let close = self.emit(IrOp::Bar(BarField::Close), span)?;
                let reg = self.rate_slot(close, Some(Rate::Conversion), false, Vec::new(), span)?;
                conversion = Some(reg);
                reg
            };
            *root = self.binary_expr(BinaryOp::Mul, *root, factor, span)?;
        }
        Ok(())
    }
}

// Propagate price units along the value edges only. A price in a branch
// test, lookup index or window length cannot turn a counter into money.
fn price_columns(ops: &[IrOp]) -> Vec<bool> {
    use crate::formula::parser::{rolling::Kind, MathUnaryOp as Math, UnaryOp};
    use IrOp::*;
    let mut price = vec![false; ops.len()];
    for (i, &op) in ops.iter().enumerate() {
        let has = |r: Reg| price[usize::from(r)];
        price[i] = match op {
            Bar(
                BarField::Open
                | BarField::Close
                | BarField::High
                | BarField::Low
                | BarField::Hl2
                | BarField::Hlc3
                | BarField::Ohlc4
                | BarField::Hlcc4,
            )
            | Tr
            | Atr { .. } => true,
            Binary { op, lhs, rhs } => match op {
                BinaryOp::Add | BinaryOp::Sub => has(lhs) || has(rhs),
                BinaryOp::Mul => has(lhs) != has(rhs),
                BinaryOp::Div => has(lhs) && !has(rhs),
                BinaryOp::Mod | BinaryOp::FloorMod => has(lhs),
                _ => false,
            },
            Max { lhs, rhs } | Min { lhs, rhs } => has(lhs) || has(rhs),
            If { then_r, else_r, .. } => has(then_r) || has(else_r),
            Select {
                selected, fallback, ..
            } => has(selected) || has(fallback),
            Nz { src, fallback } => has(src) || has(fallback),
            Clamp { x, .. } => has(x),
            MarkerVal { price, .. } => has(price),
            Rolling {
                kind: Kind::HighBars | Kind::LowBars | Kind::Variance,
                ..
            } => false,
            MathUnary {
                op: Math::Float | Math::Int | Math::Abs | Math::Floor | Math::Ceil | Math::Round,
                src,
            }
            | Unary {
                op: UnaryOp::Neg,
                src,
            }
            | WindowInput { src: Some(src), .. }
            | PineExtreme {
                src, offset: false, ..
            }
            | Rolling { src, .. }
            | Scan { src, .. }
            | Sample { src, .. }
            | Hold { src, .. }
            | History { src, .. }
            | Ref { src, .. }
            | Diff { src, .. }
            | Ma { src, .. }
            | Sum { src, .. }
            | Ema { src, .. }
            | EmaSma { src, .. }
            | TdxSma { src, .. }
            | Rma { src, .. }
            | Wma { src, .. }
            | Dma { src, .. }
            | Std { src, .. }
            | Avedev { src, .. }
            | Hhv { src, .. }
            | Llv { src, .. }
            | Slope { src, .. }
            | LinReg { src, .. }
            | ValueWhen { src, .. } => has(src),
            _ => false,
        }
    }
    price
}
