//! Conversion of timeframe strings is independent from calendar aggregation.
//! These values describe nominal lengths, never a session closing timestamp.
use super::{
    context::Property, strings::Op, BarField, Compiler, Expr, FormulaError, IrOp, Reg, Scalar, Span,
};
use crate::model::{CustomTimeframeUnit as Unit, Timeframe};

const DAY: u32 = 86_400;
const WEEK: u32 = 7 * DAY;
const MONTH: u32 = 2_628_003;
const SUBMINUTE: [u32; 6] = [1, 5, 10, 15, 30, 45];

pub(super) fn duration(tf: Timeframe) -> f64 {
    match tf {
        Timeframe::Mo1 => f64::from(MONTH),
        Timeframe::Custom(n, Unit::Month) => f64::from(n) * f64::from(MONTH),
        _ => (tf.duration_ms() / 1000) as f64,
    }
}

pub(super) fn seconds(text: &str) -> Option<u32> {
    Some(duration(interval(text)?) as u32)
}

pub(super) fn interval(text: &str) -> Option<Timeframe> {
    let split = text.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, unit) = text.split_at(split);
    let n = if digits.is_empty() && !unit.is_empty() {
        1
    } else {
        digits.parse::<u32>().ok()?
    };
    let unit = match unit {
        "S" | "s" if SUBMINUTE.contains(&n) => Unit::Second,
        "" | "m" if (1..=1440).contains(&n) => Unit::Minute,
        "H" | "h" if (1..=24).contains(&n) => Unit::Hour,
        "D" | "d" if (1..=365).contains(&n) => Unit::Day,
        "W" | "w" if (1..=52).contains(&n) => Unit::Week,
        "M" | "mo" if (1..=12).contains(&n) => Unit::Month,
        _ => return None,
    };
    // 7D and 1W may have different anchors. A calendar query does not
    // require that the provider can subscribe to the requested duration.
    if n > 999 || (n == 7 && unit == Unit::Day) {
        Some(Timeframe::Custom(n, unit))
    } else {
        Timeframe::from_parts(n, unit)
    }
}

pub(in crate::formula) fn from_seconds(input: f64) -> Option<String> {
    if !input.is_finite() || input.fract() != 0. {
        return None;
    }
    let n = input.max(1.) as u32;
    if let Some(s) = SUBMINUTE.iter().find(|&&s| n <= s) {
        return Some(format!("{s}S"));
    }
    if n.is_multiple_of(MONTH) && n / MONTH <= 12 {
        return Some(format!("{}M", n / MONTH));
    }
    if n < DAY {
        return Some(n.div_ceil(60).to_string());
    }
    // Prefer the larger unit on an exact match. Rounding to 7 days
    // from just below a week preserves the day-based interval.
    if n.is_multiple_of(WEEK) && n / WEEK <= 52 {
        return Some(format!("{}W", n / WEEK));
    }
    if n <= 365 * DAY {
        return Some(format!("{}D", n.div_ceil(DAY)));
    }
    Some("12M".into())
}

pub(super) fn namespace(args: &[Expr]) -> bool {
    matches!(args.first(),Some(Expr::Ident(key,_)) if key.eq_ignore_ascii_case("timeframe"))
}

pub(super) fn signature<'a>(
    member: &str,
    args: &'a [Expr],
    span: Span,
) -> Result<Option<&'a Expr>, FormulaError> {
    let fail = |msg: &str| FormulaError::new(msg, span.line, span.col);
    let expected = match member {
        ".IN_SECONDS" if args.is_empty() => return Ok(None),
        ".IN_SECONDS" | ".CHANGE" => "timeframe",
        ".FROM_SECONDS" => "seconds",
        _ => return Err(fail("Unknown timeframe function")),
    };
    match args {
        [Expr::Named { name, value, .. }] if name.eq_ignore_ascii_case(expected) => Ok(Some(value)),
        [Expr::Named { .. }] => Err(fail(&format!("Expected argument {expected}"))),
        [expr] => Ok(Some(expr)),
        _ => Err(fail(&format!("Expected one {expected} argument"))),
    }
}

impl Compiler<'_> {
    pub(super) fn timeframe_call(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let current = IrOp::Bar(BarField::Property(Property::PeriodSeconds));
        let Some(arg) = signature(name, args, span)? else {
            return self.emit(current, span);
        };
        if name == ".CHANGE" {
            let src = self.boundary(super::boundaries::Edge::Open, Some(arg), span)?;
            let previous = self.emit(IrOp::Ref { src, lag: 1 }, span)?;
            return self.binary_expr(
                super::BinaryOp::Compare9(super::Relation::Different),
                src,
                previous,
                span,
            );
        }
        let src = self.scalar_expr(arg)?;
        if name == ".FROM_SECONDS" {
            let src = self.checked_scalar(name, Some(Scalar::Int), src, arg.span())?;
            return self.text_op(Op::FromSeconds, src, None, span);
        }
        let src = self.checked_scalar(name, Some(Scalar::Text), src, arg.span())?;
        match self.ops[usize::from(src)] {
            IrOp::Bar(BarField::Property(Property::Period)) => self.emit(current, span),
            IrOp::Bar(BarField::Property(Property::MainPeriod)) => {
                self.emit(IrOp::Bar(BarField::Property(Property::MainSeconds)), span)
            }
            IrOp::Const(v) => {
                if let Some(text) = self.scalars.literal_text(v.value()) {
                    if text.is_empty() {
                        return self.emit(current, span);
                    }
                    if seconds(text).is_none() {
                        return Err(FormulaError::new(
                            "Invalid time-based interval for timeframe.in_seconds",
                            span.line,
                            span.col,
                        ));
                    }
                }
                self.text_op(Op::InSeconds, src, None, span)
            }
            _ => {
                let fallback = self.emit(current, span)?;
                self.text_op(Op::InSeconds, src, Some(fallback), span)
            }
        }
    }
}
