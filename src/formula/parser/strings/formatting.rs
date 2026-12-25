use super::{Compiler, Expr, FormulaError, Op, Reg, Scalar, Span, MAX_BYTES};

// Convert the tick index to integer price units before inserting the decimal
// point. This preserves 0.25, 0.05 and the venue's explicit trailing zeroes.
pub(super) fn price(value: f64, step: f64, scale: f64) -> Option<String> {
    if !step.is_finite() || step <= 0. || !scale.is_finite() || scale < 1. {
        return None;
    }
    let rounded = super::super::tick_index(value * scale / step);
    if !rounded.is_finite() {
        return None;
    }
    let units = rounded as i128 * step as i128;
    let scale = scale as i128;
    if scale == 1 {
        return Some(units.to_string());
    }
    let sign = if units < 0 { "-" } else { "" };
    let width = scale.ilog10() as usize;
    let whole = units.abs() / scale;
    let fraction = units.abs() % scale;
    Some(format!("{sign}{whole}.{fraction:0width$}"))
}

pub(super) fn replace(
    source: &str,
    target: &str,
    replacement: &str,
    occurrence: Option<f64>,
) -> Option<String> {
    if let Some(n) = occurrence {
        if !n.is_finite() || n < 0. || n.fract() != 0. {
            return None;
        }
        let Some((i, _)) = source.match_indices(target).nth(n as usize) else {
            return Some(source.to_owned());
        };
        let size = (source.len() - target.len()).checked_add(replacement.len())?;
        if size > MAX_BYTES {
            return None;
        }
        let mut out = String::with_capacity(size);
        out.push_str(&source[..i]);
        out.push_str(replacement);
        out.push_str(&source[i + target.len()..]);
        return Some(out);
    }
    // Check expansion before allocation, including empty targets on UTF-8 boundaries.
    if replacement.len() > target.len() {
        let count = source.matches(target).count();
        let extra = count.checked_mul(replacement.len() - target.len())?;
        if source.len().checked_add(extra)? > MAX_BYTES {
            return None;
        }
    }
    Some(source.replace(target, replacement))
}

impl Compiler<'_> {
    pub(super) fn replace_text(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let keys = ["SOURCE", "TARGET", "REPLACEMENT", "OCCURRENCE"];
        let mut slots = [None; 4];
        let mut named = false;
        let error = |msg: &str| FormulaError::new(format!("str.{name} {msg}"), span.line, span.col);
        for (index, arg) in args.iter().enumerate() {
            let (slot, expr) = match arg {
                Expr::Named {
                    name: key, value, ..
                } => {
                    named = true;
                    let i = keys
                        .iter()
                        .position(|k| k.eq_ignore_ascii_case(key))
                        .ok_or_else(|| error("unknown argument"))?;
                    (i, value.as_ref())
                }
                _ if named => return Err(error("positional argument after named argument")),
                _ => (index, arg),
            };
            if slots[slot].is_some() {
                return Err(error("duplicate argument"));
            }
            let reg = self.scalar_expr(expr)?;
            let kind = if slot == 3 { Scalar::Int } else { Scalar::Text };
            slots[slot] = Some(self.checked_scalar(name, Some(kind), reg, expr.span())?);
        }
        let [Some(src), Some(target), Some(replacement), n] = slots else {
            return Err(error("expects source, target and replacement"));
        };
        let occurrence = match n {
            Some(r) if self.const_value(r).is_some_and(|x| x < 0.) => {
                return Err(error("expects a nonnegative occurrence"))
            }
            None if name == "REPLACE" => Some(self.emit_const(0., span)?),
            _ => n,
        };
        self.text_op(
            Op::Replace {
                replacement,
                occurrence,
            },
            src,
            Some(target),
            span,
        )
    }
}
