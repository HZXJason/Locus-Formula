//! Fixed periods keep the streaming monoids. A series period changes the
//! suffix read by a call, never the amount of history committed on a bar.
use super::{
    BarField, Compiler, Expr, FormulaError, IrOp, Reg, Scalar, Span, MAX_AVEDEV_PERIOD,
    MAX_FORMULA_PERIOD,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Mean,
    Sum,
    Weighted,
    High,
    Low,
    HighBars,
    LowBars,
    Deviation,
    Variance,
    MeanDeviation,
}

impl Compiler<'_> {
    pub(super) fn rolling_call(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        use Kind::*;
        let kind = match name {
            "MA" | "SMA" => Mean,
            "SUM" => Sum,
            "WMA" => Weighted,
            "HHV" | "HIGHEST" => High,
            "LLV" | "LOWEST" => Low,
            "HHVBARS" | "HIGHESTBARS" => HighBars,
            "LLVBARS" | "LOWESTBARS" => LowBars,
            "STD" | "STDP" | "STDEV" => Deviation,
            "VAR" | "VARIANCE" => Variance,
            "AVEDEV" => MeanDeviation,
            _ => unreachable!(),
        };
        let (src, period_expr) = if args.len() == 1 {
            let field = if matches!(kind, High | HighBars) {
                BarField::High
            } else {
                BarField::Low
            };
            (self.emit(IrOp::Bar(field), span)?, &args[0])
        } else {
            (self.compile_expr(&args[0])?, &args[1])
        };
        let mut length = self.compile_expr(period_expr)?;
        let option = if let Some(expr) = args.get(2) {
            let r = self.compile_expr(expr)?;
            if self.scalars.get(r) != Scalar::Bool {
                let pos = expr.span();
                return Err(FormulaError::new(
                    format!("{name} third argument must be BOOL"),
                    pos.line,
                    pos.col,
                ));
            }
            Some(r)
        } else {
            None
        };
        let skip_na = match name {
            "VARIANCE" => true,
            "STDEV" => option.is_some(),
            _ => match option {
                None => false,
                Some(r) => self.const_value(r).map(super::is_truthy).ok_or_else(|| {
                    FormulaError::new(
                        format!("{name} skip-NA flag must be constant"),
                        span.line,
                        span.col,
                    )
                })?,
            },
        };
        let max = if kind == MeanDeviation {
            MAX_AVEDEV_PERIOD
        } else {
            MAX_FORMULA_PERIOD
        };
        let sample = matches!(name, "STD" | "VAR");
        // The counter of an unrolled loop can appear constant in one iteration
        // but select a different suffix of the very same ring in the next.
        let shared_length = self.shared_calls.is_some() && !matches!(period_expr, Expr::Number(..));
        let limit = if let Some(v) = self.const_value(length) {
            let min = match kind {
                High | HighBars | Low | LowBars | Sum if !skip_na => 0,
                _ if sample => 2,
                _ => 1,
            };
            let period = self.require_period(length, min, max, name, span)?;
            if !skip_na && (!shared_length || period == 0) {
                let op = match kind {
                    Mean => IrOp::Ma { src, period },
                    Sum => IrOp::Sum { src, period },
                    Weighted => IrOp::Wma { src, period },
                    High => IrOp::Hhv { src, period },
                    Low => IrOp::Llv { src, period },
                    HighBars => IrOp::HhvBars { src, period },
                    LowBars => IrOp::LlvBars { src, period },
                    Deviation => IrOp::Std {
                        src,
                        period,
                        sample,
                    },
                    Variance => IrOp::Var { src, period },
                    MeanDeviation => IrOp::Avedev { src, period },
                };
                return self.emit(op, span);
            }
            if v != period as f64 {
                length = self.emit_const(period as f64, span)?;
            }
            if shared_length {
                max
            } else {
                period
            }
        } else {
            if self.scalars.get(length) != Scalar::Int {
                let pos = period_expr.span();
                return Err(FormulaError::new(
                    format!("{name} dynamic period must be INT"),
                    pos.line,
                    pos.col,
                ));
            }
            if shared_length {
                max
            } else {
                self.integer_bound(length).unwrap_or(max).clamp(1, max)
            }
        };
        let biased = if matches!(kind, Deviation | Variance) {
            Some(match option {
                Some(r) => r,
                None => self.typed_constant(if sample { 0. } else { 1. }, Scalar::Bool, span)?,
            })
        } else {
            None
        };
        self.emit(
            IrOp::Rolling {
                kind,
                src,
                length,
                limit,
                biased,
                skip_na,
            },
            span,
        )
    }
}
