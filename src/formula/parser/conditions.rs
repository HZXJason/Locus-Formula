//! Conditional expressions share the SSA graph and its write barriers.
//! Only operations with observable state need a clock. Pure arithmetic can
//! still be folded and shared with a sibling branch.
use super::lists::history::{Identity, Lag};
use super::{
    BinaryOp, Binding, Compiler, Expr, FormulaError, IrOp, MathUnaryOp, Parser, Reg, Scalar, Span,
    TokenKind, UnaryOp, MAX_FORMULA_HISTORY, MAX_FORMULA_PERIOD,
};
use std::collections::HashSet;

mod depth;
pub(super) use depth::Limits;
mod final_values;
pub(super) use final_values::FinalValues;

impl Parser {
    pub(super) fn parse_choice(&mut self) -> Result<Expr, FormulaError> {
        let test = self.parse_or()?;
        if self.peek().kind != TokenKind::Question {
            return Ok(test);
        }
        let span = self.advance().span;
        self.skip_newlines();
        let yes = self.parse_expr()?;
        self.skip_newlines();
        if self.peek().kind != TokenKind::Colon {
            let at = self.peek().span;
            return Err(FormulaError::new(
                "Expected ':' after the true expression",
                at.line,
                at.col,
            ));
        }
        self.advance();
        self.skip_newlines();
        let no = self.parse_expr()?;
        Ok(Expr::Choice {
            test: Box::new(test),
            yes: Box::new(yes),
            no: Box::new(no),
            span,
        })
    }
}

/// A parameter is local even when its argument names a global series.
/// Captured globals retain the chart clock.
pub(super) struct CallScope {
    when: Option<Reg>,
    path: Vec<(Reg, bool)>,
    // Keep lexical names and their pending writes, but stop a target
    // history from inheriting the activity of its requesting branch.
    request_boundary: bool,
    runtime: bool,
    // Names inherited from the surrounding lexical scope. At a function
    // boundary these are captured globals and have no local parent.
    pub(super) globals: HashSet<String>,
    parent: Option<Box<CallScope>>,
    history_limits: Limits,
    pending: Vec<final_values::Pending>,
}

impl CallScope {
    pub(super) fn function(globals: HashSet<String>, path: &[(Reg, bool)], runtime: bool) -> Self {
        Self {
            when: None,
            path: path.to_vec(),
            request_boundary: false,
            runtime,
            globals,
            parent: None,
            history_limits: Limits::default(),
            pending: Vec::new(),
        }
    }

    fn clock(
        &mut self,
        c: &mut Compiler<'_>,
        key: Option<&str>,
        span: Span,
    ) -> Result<Option<Reg>, FormulaError> {
        let mut frame = self;
        while !frame.request_boundary && key.is_some_and(|name| frame.globals.contains(name)) {
            let Some(parent) = frame.parent.as_deref_mut() else {
                return Ok(None);
            };
            frame = parent;
        }
        if frame.request_boundary {
            return Ok(None);
        }
        // Materialize the path only for a scope that actually needs a
        // sampled history. Reuse the register for subsequent offsets.
        if !frame.path.is_empty() {
            let saved = std::mem::replace(&mut c.branch_path, std::mem::take(&mut frame.path));
            let active = c.list_guard(span);
            c.branch_path = saved;
            frame.when = active?;
        }
        Ok(frame.when)
    }
}

impl Compiler<'_> {
    pub(super) fn with_block_history<T>(
        &mut self,
        body: &[super::blocks::Local],
        active: Option<Reg>,
        lower: impl FnOnce(&mut Self) -> Result<T, FormulaError>,
    ) -> Result<T, FormulaError> {
        // Local annotations shadow the caller only until this block exits.
        // Restore just the names declared by this block, including untyped VAR.
        let saved: Vec<_> = body
            .iter()
            .filter_map(|s| s.declaration())
            .map(|(name, _)| (name, self.declarations.get(name).copied()))
            .collect();
        let result = self.scoped_history(body, active, lower);
        for (name, rule) in saved {
            if let Some(rule) = rule {
                self.declarations.insert(name.clone(), rule);
            } else {
                self.declarations.remove(name);
            }
        }
        result
    }

    fn scoped_history<T>(
        &mut self,
        body: &[super::blocks::Local],
        active: Option<Reg>,
        lower: impl FnOnce(&mut Self) -> Result<T, FormulaError>,
    ) -> Result<T, FormulaError> {
        // SHARED has one frame per written call across all iterations.
        if self.shared_calls.is_some() {
            return lower(self);
        }
        let mut scope = CallScope::function(
            self.env.keys().cloned().collect(),
            &self.branch_path,
            self.request_loops.open.is_some(),
        );
        if let Some(reg) = active {
            if !scope.path.contains(&(reg, true)) {
                scope.path.push((reg, true));
            }
        }
        for stmt in body {
            if let Some((name, _)) = stmt.declaration() {
                scope.globals.remove(name);
            }
        }
        scope.parent = self.call_scope.take().map(Box::new);
        self.call_scope = Some(scope);
        let result = lower(self).and_then(|value| {
            self.close_named_history()?;
            Ok(value)
        });
        self.call_scope = self
            .call_scope
            .take()
            .and_then(|scope| scope.parent.map(|b| *b));
        result
    }

    pub(super) fn choice(
        &mut self,
        test: &Expr,
        yes: &Expr,
        no: &Expr,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let cond = self.condition(test)?;
        let a = self.chosen(cond, true, yes, span)?;
        let b = self.chosen(cond, false, no, span)?;
        self.merge_binding(cond, &a, &b, span, "?:")
    }

    pub(super) fn chosen(
        &mut self,
        cond: Reg,
        active: bool,
        expr: &Expr,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let when = if self.branch_path.is_empty() {
            if active {
                cond
            } else {
                self.emit(
                    IrOp::Unary {
                        op: UnaryOp::Not,
                        src: cond,
                    },
                    span,
                )?
            }
        } else {
            self.branch_path.push((cond, active));
            let guard = self.list_guard(span);
            self.branch_path.pop();
            guard?.expect("nonempty path")
        };
        self.with_clock(when, |c| c.binding(expr))
    }

    // FIXNAN must evaluate its argument exactly once, including any
    // mutation or window in it. The same sampled operation powers both
    // forms of VALUEWHEN. The offset counts matches, not chart bars.
    pub(super) fn event_value(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let (cond, src) = if name == "FIXNAN" {
            let src = self.scalar_expr(&args[0])?;
            self.check_missing_argument(src, span)?;
            let valid = self.emit_math_unary(MathUnaryOp::Valid, src, span)?;
            (valid, src)
        } else {
            let cond = self.condition(&args[0])?;
            let src = self.scalar_expr(&args[1])?;
            (cond, src)
        };
        let kind = self.scalars.get(src);
        if matches!(kind, Scalar::Handle(_)) {
            return Err(FormulaError::new(
                format!("{name} cannot retain drawing IDs"),
                span.line,
                span.col,
            ));
        }
        let occurrence = if let Some(expr) = args.get(2) {
            let id = self.scalar_expr(expr)?;
            let Some(n) = self.const_value(id).filter(|n| {
                self.scalars.get(id) == Scalar::Int
                    && (0.0..=MAX_FORMULA_PERIOD as f64).contains(n)
                    && n.fract() == 0.
            }) else {
                let at = expr.span();
                return Err(FormulaError::new(format!("VALUEWHEN occurrence must be a constant or INPUT INT from 0 to {MAX_FORMULA_PERIOD}"),at.line,at.col));
            };
            n as usize
        } else {
            0
        };
        let value = self.emit(
            IrOp::ValueWhen {
                cond,
                src,
                occurrence,
            },
            span,
        )?;
        if kind == Scalar::Bool
            && (self.mode == super::LanguageMode::PineV6
                || args.len() == 3 && self.mode == super::LanguageMode::Legacy)
        {
            // Pine v6 boolean histories start at false. Keep the implicit
            // two-argument call's prehistory compatible with old formulas.
            self.emit_math_unary(MathUnaryOp::Bool, value, span)
        } else {
            Ok(value)
        }
    }

    // Argument three of REQUEST is a new evaluation context. Its own
    // conditionals can establish sampled clocks again. The selector and
    // the uses of its result stay under the caller's original clock.
    pub(super) fn with_request_clock<T>(
        &mut self,
        compile: impl FnOnce(&mut Self) -> Result<T, FormulaError>,
    ) -> Result<T, FormulaError> {
        let path = std::mem::take(&mut self.branch_path);
        let loop_open = self.request_loops.open.take();
        // SHARED applies to the caller's call sites only. Registering a
        // window here would let a different target own its samples.
        let shared = self.shared_calls.take();
        let when = self.when.take();
        let previous = self
            .call_scope
            .as_mut()
            .map(|s| std::mem::replace(&mut s.request_boundary, true));
        let result = compile(self);
        if let (Some(scope), Some(flag)) = (&mut self.call_scope, previous) {
            scope.request_boundary = flag;
        }
        self.when = when;
        self.shared_calls = shared;
        self.request_loops.open = loop_open;
        self.branch_path = path;
        result
    }

    pub(super) fn with_clock<T>(
        &mut self,
        when: Reg,
        compile: impl FnOnce(&mut Self) -> Result<T, FormulaError>,
    ) -> Result<T, FormulaError> {
        // The one register represents the full path for nested mutations,
        // scalar feedback, and rolling state reached from user functions.
        let outer = std::mem::replace(&mut self.branch_path, vec![(when, true)]);
        let previous = self.when.replace(when);
        let value = compile(self);
        self.when = previous;
        self.branch_path = outer;
        value
    }

    // The [] syntax requires an integer. Keep the existing REF function's
    // resolved-period conversion for old formulas.
    pub(super) fn history_binding(
        &mut self,
        base: &Expr,
        lag: &Expr,
        span: Span,
        fixed: bool,
    ) -> Result<Binding, FormulaError> {
        let source = self.binding(base)?;
        let index = self.compile_expr(lag)?;
        if !fixed && self.scalars.get(index) != Scalar::Int {
            let at = lag.span();
            return Err(FormulaError::new(
                "History offset must be an INT",
                at.line,
                at.col,
            ));
        }
        let offset = if fixed {
            Some(self.require_period(index, 0, MAX_FORMULA_HISTORY, "REF", span)?)
        } else if self.const_value(index).is_some() {
            Some(self.require_period(
                index,
                0,
                MAX_FORMULA_HISTORY,
                "History offset",
                lag.span(),
            )?)
        } else {
            None
        };
        let bounded = if let Some(depth) = offset {
            Some(Lag { depth, index: None })
        } else {
            self.dynamic_depth(base, index, lag.span())?
                .map(|depth| Lag {
                    depth,
                    index: Some(index),
                })
        };
        // Stable identities and scalars retain the legacy dynamic fallback.
        let lag = bounded.unwrap_or(Lag {
            depth: MAX_FORMULA_PERIOD,
            index: Some(index),
        });
        if matches!(
            source,
            Binding::Record { .. } | Binding::List(_) | Binding::Matrix(_) | Binding::Map(_)
        ) {
            if offset == Some(0) && self.shared_calls.is_none() {
                return Ok(source);
            }
            if let Binding::Record { pool, id } = source {
                let n = bounded.ok_or_else(|| {
                    FormulaError::new(
                        "Record history requires a bounded INT offset, e.g. MIN(N, 20)",
                        span.line,
                        span.col,
                    )
                })?;
                let prior = self.reference_history(base, id, Identity::Record(pool), n, span)?;
                return Ok(Binding::Record { pool, id: prior });
            }
            if let Some(shape) = self.collection_type(&source) {
                let (id, safe) = self.storage_id(shape, &source, span)?;
                if !safe || self.shared_calls.is_some() || self.late_name(base).is_some() {
                    let Some(n) = bounded else {
                        // A field may be proven stable only after later assignments.
                        self.require_stable_history(id, span);
                        let prior = self.history_value(base, id, lag, span, true)?;
                        return self.collection_view(shape, prior, true, span);
                    };
                    let prior =
                        self.reference_history(base, id, Identity::Collection(shape), n, span)?;
                    return self.collection_view(shape, prior, false, span);
                }
                // A retained storage site has one stable index for the life of
                // this compiled program. Use the same chart clock as scalars.
                let prior = self.history_value(base, id, lag, span, true)?;
                return self.collection_view(shape, prior, true, span);
            }
        }
        let value = source.scalar(base.span())?;
        // Preserve statement-time REF on legacy scalar formulas.
        let result = self.history_value(base, value, lag, span, !fixed)?;
        if self.scalars.get(value) == Scalar::Bool
            && (self.mode == super::LanguageMode::PineV6
                || !fixed && self.mode == super::LanguageMode::Legacy)
        {
            return self
                .emit_math_unary(MathUnaryOp::Bool, result, span)
                .map(Binding::Series);
        }
        Ok(Binding::Series(result))
    }

    fn history_value(
        &mut self,
        base: &Expr,
        value: Reg,
        lag: Lag,
        span: Span,
        final_value: bool,
    ) -> Result<Reg, FormulaError> {
        let Some(index) = lag.index else {
            return self.history_fixed(base, value, lag.depth, span, final_value);
        };
        let depth = lag.depth.max(1);
        let result = if let Some(previous) = self.previous_sample(base, value, span, final_value)? {
            // The feedback slot already supplies lag one. Clamp the valid
            // input range before subtracting to preserve the history limit.
            let zero = self.emit_const(0., span)?;
            let one = self.emit_const(1., span)?;
            let limit = self.emit_const(depth as f64, span)?;
            let current = self.binary_expr(BinaryOp::Eq, index, zero, span)?;
            let valid = self.binary_expr(BinaryOp::Le, index, limit, span)?;
            let shifted = self.binary_expr(BinaryOp::Sub, index, one, span)?;
            let offset = self.emit(
                IrOp::If {
                    cond: valid,
                    then_r: shifted,
                    else_r: index,
                },
                span,
            )?;
            let old = self.emit(
                IrOp::History {
                    src: previous,
                    index: offset,
                    limit: depth,
                },
                span,
            )?;
            self.emit(
                IrOp::If {
                    cond: current,
                    then_r: value,
                    else_r: old,
                },
                span,
            )?
        } else {
            let src = self.history_input(base, value, span)?;
            self.emit(
                IrOp::History {
                    src,
                    index,
                    limit: depth,
                },
                span,
            )?
        };
        Ok(result)
    }

    fn history_fixed(
        &mut self,
        expr: &Expr,
        src: Reg,
        lag: usize,
        span: Span,
        final_value: bool,
    ) -> Result<Reg, FormulaError> {
        // Even a zero offset can vary across unrolled iterations. Record
        // this evaluation so that a later nonzero read has its true history.
        if let Some(previous) = self.previous_sample(expr, src, span, final_value && lag > 0)? {
            return match lag {
                0 => Ok(src),
                1 => Ok(previous),
                _ => self.emit(
                    IrOp::Ref {
                        src: previous,
                        lag: lag - 1,
                    },
                    span,
                ),
            };
        }
        if lag == 0 {
            return Ok(src);
        }
        let src = self.history_input(expr, src, span)?;
        self.emit(IrOp::Ref { src, lag }, span)
    }

    pub(super) fn history_clock(&mut self, expr: &Expr) -> Result<Option<Reg>, FormulaError> {
        let name = if let Expr::Ident(name, _) = expr {
            let name = name.to_ascii_uppercase();
            if !self.env.contains_key(&name) {
                return Ok(None);
            }
            Some(name)
        } else {
            None
        };
        let Some(mut scope) = self.call_scope.take() else {
            return Ok(None);
        };
        let result = scope.clock(self, name.as_deref(), expr.span());
        self.call_scope = Some(scope);
        result
    }

    // A local alias or parameter can have exactly the same register as a
    // chart field. Its lexical owner determines whether skipped bars carry.
    fn runtime_sample(&self, expr: &Expr, src: Reg) -> bool {
        let Some(start) = self.request_loops.open else {
            return false;
        };
        let Expr::Ident(name, _) = expr else {
            return true;
        };
        let key = name.to_ascii_uppercase();
        if !self.env.contains_key(&key) {
            return false;
        }
        let mut scope = self.call_scope.as_ref();
        while let Some(owner) = scope {
            if !owner.runtime || owner.request_boundary {
                break;
            }
            if !owner.globals.contains(&key) {
                return true;
            }
            scope = owner.parent.as_deref();
        }
        // The loop counter and traversed item are bound before the body
        // scope opens, and can be overwritten by its final header check.
        usize::from(src) >= start
    }

    fn history_input(&mut self, expr: &Expr, src: Reg, span: Span) -> Result<Reg, FormulaError> {
        if self.runtime_sample(expr, src) {
            let when = match self.list_guard(span)? {
                Some(when) => when,
                None => self.emit_const(1., span)?,
            };
            return self.emit(IrOp::Hold { when, src }, span);
        }
        let Some(when) = self.history_clock(expr)? else {
            return Ok(src);
        };
        // Pine local [n] looks up the last committed value as of n chart
        // bars ago, not the value from n calls ago. A missed call carries.
        self.emit(IrOp::Hold { when, src }, span)
    }
}

impl IrOp {
    // A Sample on the first input makes a window's clock part of the
    // identity used by dependency analysis and common expression elimination.
    // REF is indexed on the chart clock. TR and OBV are global built-ins.
    pub(crate) fn sampled_input(&mut self) -> Option<&mut Reg> {
        use IrOp::*;
        match self {
            Diff { src, .. }
            | Roc { src, .. }
            | Rolling { src, .. }
            | PineExtreme { src, .. }
            | Ma { src, .. }
            | Sum { src, .. }
            | Ema { src, .. }
            | EmaSma { src, .. }
            | TdxSma { src, .. }
            | Rma { src, .. }
            | Wma { src, .. }
            | Dma { src, .. }
            | Std { src, .. }
            | Var { src, .. }
            | Avedev { src, .. }
            | Hhv { src, .. }
            | Llv { src, .. }
            | HhvBars { src, .. }
            | LlvBars { src, .. }
            | Slope { src, .. }
            | LinReg { src, .. }
            | Rsi { src, .. } => Some(src),
            Count { cond, .. }
            | Exist { cond, .. }
            | Every { cond, .. }
            | BarsLast { cond }
            | BarsSince { cond }
            | ValueWhen { cond, .. } => Some(cond),
            CrossUp { a, .. } | CrossDown { a, .. } => Some(a),
            _ => None,
        }
    }

    pub(crate) fn window(mut self, ops: &[IrOp]) -> Option<(Option<Reg>, Option<Reg>)> {
        let input = match self {
            Self::Atr { when, .. } => when?,
            _ => *self.sampled_input()?,
        };
        match ops[usize::from(input)] {
            Self::WindowInput { owner, when, .. } => Some((owner, when)),
            _ => None,
        }
    }

    pub(crate) fn clock(mut self, ops: &[IrOp]) -> Option<Reg> {
        if let Self::Atr { when, .. } = self {
            return when.filter(|r| !matches!(ops[usize::from(*r)], Self::WindowInput { .. }));
        }
        let input = *self.sampled_input()?;
        match ops[input as usize] {
            Self::Sample { when, .. } => Some(when),
            _ => None,
        }
    }
}
