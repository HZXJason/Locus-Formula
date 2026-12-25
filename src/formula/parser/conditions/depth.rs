//! Fixed and proven offsets size their own storage. An explicit depth is a
//! fallback for data-dependent offsets at subsequent reads in this scope.
use super::super::{Qualifier, MAX_FORMULA_HISTORY};
use super::{BinaryOp, Compiler, Expr, FormulaError, IrOp, Reg, Scalar, Span};
use std::collections::HashMap;

#[derive(Default)]
pub(in crate::formula::parser) struct Limits {
    all: Option<usize>,
    names: HashMap<String, usize>,
}

fn canonical(name: &str) -> &str {
    match name {
        "OPEN" => "O",
        "HIGH" => "H",
        "LOW" => "L",
        "CLOSE" => "C",
        "VOL" | "VOLUME" => "V",
        "TIME" => "BAR_TIME",
        "BARPOS" | "BARINDEX" => "BAR_INDEX",
        "TYP" | "TYPICAL" => "HLC3",
        _ => name,
    }
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn configure_history(
        &mut self,
        args: &[Expr],
        span: Span,
    ) -> Result<(), FormulaError> {
        let (key, size) = match args {
            [n] if self.call_scope.is_none() => (None, n),
            [var @ Expr::Ident(name, _), n] => {
                // Validate the name now. The declaration never evaluates the index
                // or allocates a ring of its own.
                self.binding(var)?;
                let name = name.to_ascii_uppercase();
                let key = if self.env.contains_key(&name) {
                    name
                } else {
                    canonical(&name).to_string()
                };
                (Some(key), n)
            }
            _ => {
                return Err(FormulaError::new(
                    "MAX_BARS_BACK expects (variable, depth) or a top-level (depth)",
                    span.line,
                    span.col,
                ))
            }
        };
        let r = self.scalar_expr(size)?;
        let pos = size.span();
        if self.scalars.get(r) != Scalar::Int || self.scalars.qualifier(r) != Qualifier::Const {
            return Err(FormulaError::new(
                "MAX_BARS_BACK expects a constant INT depth",
                pos.line,
                pos.col,
            ));
        }
        let n = self.require_period(r, 1, MAX_FORMULA_HISTORY, "MAX_BARS_BACK", pos)?;
        if let Some(key) = key {
            let limits = self
                .call_scope
                .as_mut()
                .map(|s| &mut s.history_limits)
                .unwrap_or(&mut self.history_limits);
            limits
                .names
                .entry(key)
                .and_modify(|d| *d = (*d).max(n))
                .or_insert(n);
        } else {
            self.history_limits.all = Some(self.history_limits.all.unwrap_or(0).max(n));
        }
        Ok(())
    }

    fn declared_depth(&self, base: &Expr) -> Option<usize> {
        let fallback = self
            .history_limits
            .all
            .or_else(|| self.header.as_ref()?.max_bars_back);
        let Expr::Ident(name, _) = base else {
            return fallback;
        };
        let name = name.to_ascii_uppercase();
        let mut scope = self.call_scope.as_ref();
        while let Some(frame) = scope {
            if let Some(&n) = frame.history_limits.names.get(&name) {
                return Some(n);
            }
            if self.env.contains_key(&name) && !frame.globals.contains(&name) {
                return fallback;
            }
            scope = frame.parent.as_deref();
        }
        self.history_limits
            .names
            .get(&name)
            .or_else(|| self.history_limits.names.get(canonical(&name)))
            .copied()
            .or(fallback)
    }

    pub(super) fn dynamic_depth(
        &mut self,
        base: &Expr,
        index: Reg,
        span: Span,
    ) -> Result<Option<usize>, FormulaError> {
        if let Some(n) = self.integer_bound(index) {
            return Ok(Some(n));
        }
        let Some(n) = self.declared_depth(base) else {
            return Ok(None);
        };
        // Keep the old NA policy on unannotated reads. Explicit buffers
        // surface an overshoot only on the branch that actually read it.
        let high = self.emit_const(n as f64, span)?;
        let over = self.binary_expr(BinaryOp::Gt, index, high, span)?;
        let no = self.emit_const(0., span)?;
        let when = self.guarded_update(no, over, span)?;
        let message =
            self.string_literal(&format!("History offset exceeds MAX_BARS_BACK ({n})"), span)?;
        self.emit(
            IrOp::Raise {
                when: Some(when),
                reason: super::super::RaiseReason::Message(message),
                line: span.line as u32,
                column: span.col as u32,
                scope: self.lists.scope,
            },
            span,
        )?;
        Ok(Some(n))
    }
}
