//! Lower the supported ta.* overloads into the same SSA used by chart, batch,
//! replay and request projections. Keep legacy unqualified operators unchanged.
use super::{
    boundaries, rolling::Kind, BarField as F, BinaryOp as B, Binding, Compiler, Expr, FormulaError,
    IrOp, Literal, MathUnaryOp as Math, Reg, Scalar, Span, MAX_FORMULA_PERIOD,
};
type ResultOf<T> = Result<T, FormulaError>;

pub(super) fn namespace(args: &[Expr]) -> bool {
    matches!(args.first(), Some(Expr::Ident(s,_)) if s.eq_ignore_ascii_case("TA"))
}
fn error(span: Span, msg: impl Into<String>) -> FormulaError {
    FormulaError::new(msg.into(), span.line, span.col)
}
pub(super) fn check_field(field: &str, span: Span) -> ResultOf<()> {
    match field {
        "TR" | "VWAP" => Ok(()),
        _ => Err(error(span, format!("Unknown ta.{field} field"))),
    }
}

pub(super) fn result_width(member: &str, n: usize) -> usize {
    match member {
        ".MACD" | ".DMI" => 3,
        ".SUPERTREND" => 2,
        ".VWAP" if n == 3 => 3,
        _ => 1,
    }
}

// Argument expressions must run once, in the order written, even when named.
pub(super) fn arguments<'a>(
    name: &str,
    args: &'a [Expr],
    results: usize,
    span: Span,
) -> ResultOf<Vec<(usize, &'a Expr)>> {
    let n = args.len();
    let (keys, min): (&[&str], usize) = match name {
        ".TR" => (&["HANDLE_NA"], 1),
        ".ATR" => (&["LENGTH"], 1),
        ".EMA" | ".RMA" | ".SMA" | ".WMA" | ".RSI" => (&["SOURCE", "LENGTH"], 2),
        ".STOCH" => (&["SOURCE", "PEAK", "VALLEY", "PERIOD"], 4),
        ".STDEV" | ".VARIANCE" => (&["SOURCE", "LENGTH", "BIASED"], 2),
        ".CROSS" | ".CROSSOVER" | ".CROSSUNDER" => (&["SOURCE1", "SOURCE2"], 2),
        ".MACD" => (&["SOURCE", "FASTLEN", "SLOWLEN", "SIGLEN"], 4),
        ".DMI" => (&["DILENGTH", "ADXSMOOTHING"], 2),
        ".SUPERTREND" => (&["FACTOR", "ATRPERIOD"], 2),
        ".VWAP" => (&["SOURCE", "ANCHOR", "STDEV_MULT"], 1),
        ".PIVOTHIGH" | ".PIVOTLOW" if n == 2 => (&["LEFTBARS", "RIGHTBARS"], 2),
        ".PIVOTHIGH" | ".PIVOTLOW" => (&["SOURCE", "LEFTBARS", "RIGHTBARS"], 3),
        ".HIGHEST" | ".LOWEST" | ".HIGHESTBARS" | ".LOWESTBARS" if n == 1 => (&["LENGTH"], 1),
        ".HIGHEST" | ".LOWEST" | ".HIGHESTBARS" | ".LOWESTBARS" => (&["SOURCE", "LENGTH"], 2),
        ".LINREG" => (&["SOURCE", "LENGTH", "OFFSET"], 3),
        ".CHANGE" => (&["SOURCE", "LENGTH"], 1),
        _ => return Err(error(span, format!("Unsupported ta{name} function"))),
    };
    Compiler::check_results(&format!("ta{name}"), result_width(name, n), results, span)?;
    if !(min..=keys.len()).contains(&n) {
        return Err(error(
            span,
            format!("ta{name} expects {min}..={} arguments", keys.len()),
        ));
    }
    let mut named = false;
    let mut used = [false; 4];
    let mut slots = Vec::with_capacity(n);
    for (i, arg) in args.iter().enumerate() {
        let (slot, expr) = match arg {
            Expr::Named {
                name: key, value, ..
            } => {
                named = true;
                let key = match (name, key.as_str()) {
                    (".STOCH", "HIGH") => "PEAK",
                    (".STOCH", "LOW") => "VALLEY",
                    (".STOCH", "LENGTH") => "PERIOD",
                    _ => key,
                };
                let index = keys
                    .iter()
                    .position(|k| k.eq_ignore_ascii_case(key))
                    .ok_or_else(|| error(arg.span(), format!("Unknown ta{name} argument {key}")))?;
                (index, value.as_ref())
            }
            _ if named => {
                return Err(error(
                    arg.span(),
                    "Positional argument after named argument",
                ))
            }
            _ => (i, arg),
        };
        if used[slot] {
            return Err(error(
                arg.span(),
                format!("Duplicate ta{name} argument {}", keys[slot]),
            ));
        }
        used[slot] = true;
        slots.push((slot, expr));
    }
    if let Some(k) = used[..n].iter().position(|x| !*x) {
        return Err(error(
            span,
            format!("ta{name} missing argument {}", keys[k]),
        ));
    }
    Ok(slots)
}

impl Compiler<'_> {
    pub(super) fn ta_field(&mut self, field: &str, span: Span) -> ResultOf<Reg> {
        check_field(field, span)?;
        let mut ta = Ta { c: self, span };
        if field == "TR" {
            return ta.tr(None);
        }
        let src = ta.bar(F::Hlc3)?;
        Ok(ta.vwap(&[src])?[0])
    }
    pub(super) fn ta_values(
        &mut self,
        name: &str,
        args: &[Expr],
        results: usize,
        span: Span,
    ) -> ResultOf<Vec<Binding>> {
        let slots = arguments(name, args, results, span)?;
        let mut regs = [0; 4];
        for (idx, arg) in slots {
            let r = self.scalar_expr(arg)?;
            let kind = self.scalars.get(r);
            let bool_arg = matches!(
                (name, idx),
                (".VWAP", 1) | (".STDEV" | ".VARIANCE", 2) | (".TR", 0)
            );
            if bool_arg {
                if kind != Scalar::Bool {
                    return Err(error(arg.span(), format!("ta{name} expects BOOL")));
                }
            } else if !matches!(kind, Scalar::Float | Scalar::Int | Scalar::Missing)
                && !(name == ".CHANGE" && idx == 0 && kind == Scalar::Bool)
            {
                return Err(error(
                    arg.span(),
                    format!("ta{name} expects numeric arguments"),
                ));
            }
            regs[idx] = r;
        }
        let mut ta = Ta { c: self, span };
        let values = ta.lower(name, &regs[..args.len()])?;
        Ok(values.into_iter().map(Binding::Series).collect())
    }
}

struct Ta<'a, 'b> {
    c: &'a mut Compiler<'b>,
    span: Span,
}
impl Ta<'_, '_> {
    fn emit(&mut self, op: IrOp) -> ResultOf<Reg> {
        self.c.emit(op, self.span)
    }
    fn bar(&mut self, f: F) -> ResultOf<Reg> {
        self.emit(IrOp::Bar(f))
    }
    fn num(&mut self, n: f64) -> ResultOf<Reg> {
        self.c.emit_const(n, self.span)
    }
    fn lag(&mut self, src: Reg, lag: usize) -> ResultOf<Reg> {
        if lag == 0 {
            return Ok(src);
        }
        self.emit(IrOp::Ref { src, lag })
    }
    fn math(&mut self, op: Math, src: Reg) -> ResultOf<Reg> {
        self.c.emit_math_unary(op, src, self.span)
    }
    fn bin(&mut self, op: B, lhs: Reg, rhs: Reg) -> ResultOf<Reg> {
        self.emit(IrOp::Binary { op, lhs, rhs })
    }
    fn choose(&mut self, cond: Reg, then_r: Reg, else_r: Reg) -> ResultOf<Reg> {
        self.emit(IrOp::If {
            cond,
            then_r,
            else_r,
        })
    }
    fn when(&mut self, cond: Reg, src: Reg) -> ResultOf<Reg> {
        let na = self.num(f64::NAN)?;
        self.choose(cond, src, na)
    }
    fn integer(&self, r: Reg) -> ResultOf<()> {
        if self.c.scalars.get(r) != Scalar::Int {
            return Err(error(self.span, "Expected INT period or offset"));
        }
        Ok(())
    }
    fn period(&self, r: Reg, min: usize) -> ResultOf<usize> {
        self.integer(r)?;
        self.c
            .require_period(r, min, MAX_FORMULA_PERIOD, "ta", self.span)
    }
    fn carry(&mut self, src: Reg) -> ResultOf<Reg> {
        let cond = self.math(Math::Valid, src)?;
        self.emit(IrOp::ValueWhen {
            cond,
            src,
            occurrence: 0,
        })
    }
    fn smooth(&mut self, src: Reg, length: Reg, ema: bool) -> ResultOf<Reg> {
        let v = self.smooth_sample(src, length, ema)?;
        self.carry(v)
    }
    fn smooth_sample(&mut self, src: Reg, length: Reg, ema: bool) -> ResultOf<Reg> {
        let period = self.period(length, 1)?;
        self.emit(if ema && self.c.mode != super::LanguageMode::Legacy {
            IrOp::EmaSma { src, period }
        } else if ema {
            IrOp::Ema { src, period }
        } else {
            IrOp::Rma { src, period }
        })
    }
    fn tr(&mut self, handle_na: Option<Reg>) -> ResultOf<Reg> {
        let tr = self.emit(IrOp::Tr)?;
        if handle_na.is_some_and(|r| self.c.const_value(r) == Some(1.)) {
            return Ok(tr);
        }
        let close = self.bar(F::Close)?;
        let prev = self.lag(close, 1)?;
        let valid = self.math(Math::Valid, prev)?;
        let include = if let Some(flag) = handle_na {
            self.bin(B::Or, valid, flag)?
        } else {
            valid
        };
        self.when(include, tr)
    }
    fn atr(&mut self, length: Reg) -> ResultOf<Reg> {
        let tr = self.emit(IrOp::Tr)?;
        self.smooth(tr, length, false)
    }
    fn cross(&mut self, name: &str, a: Reg, b: Reg) -> ResultOf<Reg> {
        // Compare rounded operands separately in explicit modes. Encode the
        // relation for the existing call-clock-aware edge detector.
        let (a, b) = if self.c.mode != super::LanguageMode::Legacy {
            let gt = self.bin(self.c.mode.rounded_comparison(B::Gt), a, b)?;
            let lt = self.bin(self.c.mode.rounded_comparison(B::Lt), a, b)?;
            let sign = self.bin(B::Sub, gt, lt)?;
            let va = self.math(Math::Valid, a)?;
            let vb = self.math(Math::Valid, b)?;
            let ok = self.bin(B::And, va, vb)?;
            (self.when(ok, sign)?, self.num(0.)?)
        } else {
            (a, b)
        };
        if name == ".CROSSOVER" {
            return self.emit(IrOp::CrossUp { a, b });
        }
        if name == ".CROSSUNDER" {
            return self.emit(IrOp::CrossDown { a, b });
        }
        let up = self.emit(IrOp::CrossUp { a, b })?;
        let down = self.emit(IrOp::CrossDown { a, b })?;
        self.bin(B::Or, up, down)
    }
    fn window(&mut self, name: &str, args: &[Reg], pine: bool) -> ResultOf<Reg> {
        use Kind::*;
        let kind = match name {
            ".SMA" => Mean,
            ".WMA" => Weighted,
            ".STDEV" => Deviation,
            ".VARIANCE" => Variance,
            ".HIGHEST" => High,
            ".LOWEST" => Low,
            ".HIGHESTBARS" => HighBars,
            ".LOWESTBARS" => LowBars,
            _ => unreachable!(),
        };
        let (src, length) = if args.len() == 1 {
            (
                self.bar(if matches!(kind, High | HighBars) {
                    F::High
                } else {
                    F::Low
                })?,
                args[0],
            )
        } else {
            (args[0], args[1])
        };
        self.integer(length)?;
        let fixed = self
            .c
            .const_value(length)
            .map(|_| self.period(length, 1))
            .transpose()?;
        let skip_na = !matches!(kind, High | HighBars | Low | LowBars);
        let constant = fixed.filter(|_| self.c.shared_calls.is_none());
        // Permit a larger, explicitly declared history only for bounded
        // dynamic Pine extrema. Never expand unbounded or shared windows.
        let ceiling = if pine && !skip_na && fixed.is_none() {
            self.c
                .header
                .as_ref()
                .and_then(|h| h.max_bars_back)
                .unwrap_or_default()
                .max(MAX_FORMULA_PERIOD)
        } else {
            MAX_FORMULA_PERIOD
        };
        let limit = if self.c.shared_calls.is_some() {
            MAX_FORMULA_PERIOD
        } else {
            fixed
                .or_else(|| self.c.integer_bound(length))
                .unwrap_or(MAX_FORMULA_PERIOD)
                .clamp(1, ceiling)
        };
        if pine && !skip_na {
            return self.emit(IrOp::PineExtreme {
                src,
                length,
                limit,
                fixed: constant.is_some(),
                high: matches!(kind, High | HighBars),
                offset: matches!(kind, HighBars | LowBars),
            });
        }
        if pine && kind == Weighted {
            // SW1: wait for N observations, weight the last N bars with
            // interior holes forward-filled, and mask a missing current bar.
            let valid = self.math(Math::Valid, src)?;
            let count = self.emit(IrOp::Count {
                cond: valid,
                period: 0,
            })?;
            let enough = self.bin(B::Ge, count, length)?;
            let ready = self.bin(B::And, valid, enough)?;
            let filled = self.carry(src)?;
            let average = self.emit(match constant {
                Some(period) => IrOp::Wma {
                    src: filled,
                    period,
                },
                None => IrOp::Rolling {
                    kind,
                    src: filled,
                    length,
                    limit,
                    biased: None,
                    skip_na: false,
                },
            })?;
            return self.when(ready, average);
        }
        let op = if let Some(period) = constant.filter(|_| !skip_na) {
            match kind {
                High => IrOp::Hhv { src, period },
                Low => IrOp::Llv { src, period },
                HighBars => IrOp::HhvBars { src, period },
                LowBars => IrOp::LlvBars { src, period },
                _ => unreachable!(),
            }
        } else {
            let biased = if matches!(kind, Deviation | Variance) {
                Some(match args.get(2) {
                    Some(&r) => r,
                    None => self.c.typed_constant(1., Scalar::Bool, self.span)?,
                })
            } else {
                None
            };
            IrOp::Rolling {
                kind,
                src,
                length,
                limit,
                biased,
                skip_na,
            }
        };
        let value = self.emit(op)?;
        if matches!(kind, HighBars | LowBars) {
            let zero = self.num(0.)?;
            self.bin(B::Sub, zero, value)
        } else {
            Ok(value)
        }
    }
    fn lower(&mut self, name: &str, a: &[Reg]) -> ResultOf<Vec<Reg>> {
        let src = a[0];
        let pine = self.c.mode != super::LanguageMode::Legacy;
        let r = match name {
            ".EMA" | ".RMA" if pine => self.smooth_sample(src, a[1], name == ".EMA")?,
            ".EMA" | ".RMA" => self.smooth(src, a[1], name == ".EMA")?,
            ".RSI" => {
                let period = self.period(a[1], 1)?;
                let value = self.emit(IrOp::Rsi {
                    src,
                    period,
                    exact_zero: true,
                    consecutive: pine,
                })?;
                if pine {
                    value
                } else {
                    self.carry(value)?
                }
            }
            ".STOCH" => {
                let high = self.window(".HIGHEST", &[a[1], a[3]], false)?;
                let low = self.window(".LOWEST", &[a[2], a[3]], false)?;
                let offset = self.bin(B::Sub, src, low)?;
                let range = self.bin(B::Sub, high, low)?;
                let hundred = self.num(100.)?;
                let scaled = self.bin(B::Mul, hundred, offset)?;
                self.bin(B::Ratio, scaled, range)?
            }
            ".TR" => self.tr(Some(src))?,
            ".ATR" => self.atr(src)?,
            ".CROSS" | ".CROSSOVER" | ".CROSSUNDER" => self.cross(name, src, a[1])?,
            ".MACD" => {
                // A carried plot value is not a new sample for the signal EMA.
                let fast = self.smooth_sample(src, a[1], true)?;
                let slow = self.smooth_sample(src, a[2], true)?;
                let sample = self.bin(B::Sub, fast, slow)?;
                let signal = self.smooth_sample(sample, a[3], true)?;
                let (macd, signal) = if pine {
                    (sample, signal)
                } else {
                    (self.carry(sample)?, self.carry(signal)?)
                };
                let hist = self.bin(B::Sub, macd, signal)?;
                return Ok(vec![macd, signal, hist]);
            }
            ".SUPERTREND" => return self.supertrend(src, a[1]),
            ".DMI" => return self.dmi(src, a[1]),
            ".VWAP" => return self.vwap(a),
            ".PIVOTHIGH" | ".PIVOTLOW" => self.pivot(name == ".PIVOTHIGH", a)?,
            ".LINREG" => {
                let period = self.period(a[1], 2)?;
                self.integer(a[2])?;
                let offset = self
                    .c
                    .const_value(a[2])
                    .filter(|v| v.abs() <= MAX_FORMULA_PERIOD as f64)
                    .ok_or_else(|| {
                        error(self.span, "ta.linreg offset must be a bounded simple INT")
                    })?;
                let end = self.emit(IrOp::LinReg { src, period })?;
                if offset == 0. {
                    end
                } else {
                    let slope = self.emit(IrOp::Slope { src, period })?;
                    let change = self.bin(B::Mul, slope, a[2])?;
                    self.bin(B::Sub, end, change)?
                }
            }
            ".CHANGE" => {
                let lag = if a.len() == 2 {
                    self.period(a[1], 1)?
                } else {
                    1
                };
                if self.c.scalars.get(src) == Scalar::Bool {
                    let prev = self.lag(src, lag)?;
                    let prev = if self.c.mode == super::LanguageMode::PineV6 {
                        self.math(Math::Bool, prev)?
                    } else {
                        prev
                    };
                    self.bin(B::Ne, prev, src)?
                } else {
                    self.emit(IrOp::Diff { src, lag })?
                }
            }
            _ => self.window(name, a, pine)?,
        };
        Ok(vec![r])
    }

    fn pivot(&mut self, high: bool, args: &[Reg]) -> ResultOf<Reg> {
        let src = if args.len() == 2 {
            self.bar(if high { F::High } else { F::Low })?
        } else {
            args[0]
        };
        // Pine compares the rounded operands, including adjacent plateau
        // candidates. The lagged value below must retain its original precision.
        let key = if self.c.mode == super::LanguageMode::Legacy {
            src
        } else {
            self.math(Math::PineOrderKey, src)?
        };
        let left = args[args.len() - 2];
        let right = args[args.len() - 1];
        self.integer(left)?;
        self.integer(right)?;
        let valid = self.math(Math::Valid, src)?;
        let fixed = |reg| {
            self.c
                .const_value(reg)
                .map(|_| self.period(reg, 0))
                .transpose()
        };
        let (Some(left), Some(right)) = (fixed(left)?, fixed(right)?) else {
            let zero = self.num(0.)?;
            let one = self.num(1.)?;
            let before = self.bin(B::Ge, left, zero)?;
            let after = self.bin(B::Ge, right, zero)?;
            let nonnegative = self.bin(B::And, before, after)?;
            let span = self.bin(B::Add, left, right)?;
            let length = self.bin(B::Add, span, one)?;
            let limit = MAX_FORMULA_PERIOD;
            let read = |kind, src| IrOp::Rolling {
                kind,
                src,
                length,
                limit,
                biased: None,
                skip_na: false,
            };
            let offset = self.emit(read(if high { Kind::HighBars } else { Kind::LowBars }, key))?;
            let hit = self.bin(B::Eq, offset, right)?;
            let count = self.emit(read(Kind::Sum, valid))?;
            let full = self.bin(B::Eq, count, length)?;
            let ready = self.bin(B::And, full, nonnegative)?;
            let confirmed = self.bin(B::And, ready, hit)?;
            let value = self.emit(IrOp::History {
                src,
                index: right,
                limit,
            })?;
            return self.when(confirmed, value);
        };
        let period = left + right + 1;
        if period > MAX_FORMULA_PERIOD {
            return Err(error(
                self.span,
                "Pivot window exceeds the formula period limit",
            ));
        }
        // The newest equal extremum wins a plateau. Confirmation and alerts
        // stay on this bar regardless of the eventual plot offset.
        let offset = self.emit(if high {
            IrOp::HhvBars { src: key, period }
        } else {
            IrOp::LlvBars { src: key, period }
        })?;
        let back = self.num(right as f64)?;
        let hit = self.bin(B::Eq, offset, back)?;
        let count = self.emit(IrOp::Count {
            cond: valid,
            period,
        })?;
        let expected = self.num(period as f64)?;
        let ready = self.bin(B::Eq, count, expected)?;
        let confirmed = self.bin(B::And, ready, hit)?;
        let value = self.lag(src, right)?;
        self.when(confirmed, value)
    }

    // Delayed writes share VAR's rollback, conditional and request semantics.
    // A preview can read the last committed state but cannot advance it.
    fn previous(&mut self) -> ResultOf<Reg> {
        self.emit(IrOp::Previous {
            seed: Literal(f64::NAN.to_bits()),
            intrabar: false,
        })
    }
    fn store(&mut self, previous: Reg, src: Reg) -> ResultOf<()> {
        let src = self.c.guarded_update(previous, src, self.span)?;
        self.emit(IrOp::Store { previous, src })?;
        Ok(())
    }
    fn trail(&mut self, band: Reg, last_close: Reg, upper: bool) -> ResultOf<(Reg, Reg)> {
        let last = self.previous()?;
        let zero = self.num(0.)?;
        let prev = self.emit(IrOp::Nz {
            src: last,
            fallback: zero,
        })?;
        let inside = self.bin(if upper { B::Lt } else { B::Gt }, band, prev)?;
        let broken = self.bin(if upper { B::Gt } else { B::Lt }, last_close, prev)?;
        let replace = self.bin(B::Or, inside, broken)?;
        let next = self.choose(replace, band, prev)?;
        let valid = self.math(Math::Valid, band)?;
        let next = self.when(valid, next)?;
        self.store(last, next)?;
        Ok((next, prev))
    }
    fn supertrend(&mut self, factor: Reg, length: Reg) -> ResultOf<Vec<Reg>> {
        let atr = self.atr(length)?;
        let half = self.bin(B::Mul, atr, factor)?;
        let mid = self.bar(F::Hl2)?;
        let close = self.bar(F::Close)?;
        let last_close = self.lag(close, 1)?;
        let high = self.bin(B::Add, mid, half)?;
        let low = self.bin(B::Sub, mid, half)?;
        let (upper, prev_upper) = self.trail(high, last_close, true)?;
        let (lower, _) = self.trail(low, last_close, false)?;
        let last_line = self.previous()?;
        let was_down = self.bin(B::ExactEq, last_line, prev_upper)?;
        let up = self.bin(B::Gt, close, upper)?;
        let down = self.bin(B::Lt, close, lower)?;
        let one = self.num(1.)?;
        let neg = self.num(-1.)?;
        let from_down = self.choose(up, neg, one)?;
        let from_up = self.choose(down, one, neg)?;
        let dir = self.choose(was_down, from_down, from_up)?;
        // The trail, line and readiness all belong to the last committed call.
        let ready = self.math(Math::Valid, last_line)?;
        let direction = self.choose(ready, dir, one)?;
        let bear = self.bin(B::Eq, direction, one)?;
        let line = self.choose(bear, upper, lower)?;
        self.store(last_line, line)?;
        Ok(vec![line, direction])
    }
    fn movement(&mut self, delta: Reg, other: Reg, range: Reg, len: Reg) -> ResultOf<Reg> {
        let zero = self.num(0.)?;
        let winner = self.bin(B::Gt, delta, other)?;
        let positive = self.bin(B::Gt, delta, zero)?;
        let active = self.bin(B::And, winner, positive)?;
        let part = self.choose(active, delta, zero)?;
        let ok = self.math(Math::Valid, delta)?;
        let dm = self.when(ok, part)?;
        let avg = self.smooth(dm, len, false)?;
        let scale = self.num(100.)?;
        let numerator = self.bin(B::Mul, scale, avg)?;
        let pct = self.bin(B::Ratio, numerator, range)?;
        self.carry(pct)
    }
    fn dmi(&mut self, len: Reg, smoothing: Reg) -> ResultOf<Vec<Reg>> {
        let tr = self.tr(None)?;
        let range = self.smooth(tr, len, false)?;
        let high = self.bar(F::High)?;
        let low = self.bar(F::Low)?;
        let ph = self.lag(high, 1)?;
        let pl = self.lag(low, 1)?;
        let rise = self.bin(B::Sub, high, ph)?;
        let fall = self.bin(B::Sub, pl, low)?;
        let plus = self.movement(rise, fall, range, len)?;
        let minus = self.movement(fall, rise, range, len)?;
        let sum = self.bin(B::Add, plus, minus)?;
        let zero = self.num(0.)?;
        let one = self.num(1.)?;
        let positive = self.bin(B::Gt, sum, zero)?;
        let denom = self.choose(positive, sum, one)?;
        let diff = self.bin(B::Sub, plus, minus)?;
        let abs = self.math(Math::Abs, diff)?;
        let dx = self.bin(B::Ratio, abs, denom)?;
        let mean = self.smooth(dx, smoothing, false)?;
        let scale = self.num(100.)?;
        let adx = self.bin(B::Mul, scale, mean)?;
        Ok(vec![plus, minus, adx])
    }

    fn vwap(&mut self, args: &[Reg]) -> ResultOf<Vec<Reg>> {
        let src = args[0];
        let reset = if let Some(&anchor) = args.get(1) {
            anchor
        } else {
            let day = self
                .c
                .boundary(boundaries::Edge::TradingDay, None, self.span)?;
            let last = self.lag(day, 1)?;
            let first = self.math(Math::IsNan, last)?;
            let changed = self.bin(B::Ne, day, last)?;
            self.bin(B::Or, first, changed)?
        };
        // Before the first anchor weight is NA. Zero weight denotes an
        // open segment which hasn't received a positive-volume sample.
        let weight = self.previous()?;
        let mean = self.previous()?;
        let zero = self.num(0.)?;
        let w = self.choose(reset, zero, weight)?;
        let m = self.choose(reset, zero, mean)?;
        let vol = self.bar(F::Volume)?;
        let ok = self.math(Math::Valid, src)?;
        let positive = self.bin(B::Gt, vol, zero)?;
        let take = self.bin(B::And, ok, positive)?;
        let sum = self.bin(B::Add, w, vol)?;
        let next_w = self.choose(take, sum, w)?;
        let delta = self.bin(B::Sub, src, m)?;
        let fraction = self.bin(B::Ratio, vol, sum)?;
        let adj = self.bin(B::Mul, delta, fraction)?;
        let updated = self.bin(B::Add, m, adj)?;
        let next_m = self.choose(take, updated, m)?;
        self.store(weight, next_w)?;
        self.store(mean, next_m)?;
        let ready = self.bin(B::Gt, next_w, zero)?;
        let value = self.when(ready, next_m)?;
        let Some(&mult) = args.get(2) else {
            return Ok(vec![value]);
        };
        // Weighted Welford update, avoiding cancellation for narrow bands
        // around a large price. Only allocate this state for the tuple form.
        let m2 = self.previous()?;
        let old = self.choose(reset, zero, m2)?;
        let residual = self.bin(B::Sub, src, next_m)?;
        let cross = self.bin(B::Mul, delta, residual)?;
        let term = self.bin(B::Mul, vol, cross)?;
        let new = self.bin(B::Add, old, term)?;
        let next = self.choose(take, new, old)?;
        self.store(m2, next)?;
        let variance = self.bin(B::Ratio, next, next_w)?;
        let variance = self.emit(IrOp::Max {
            lhs: variance,
            rhs: zero,
        })?;
        let sd = self.math(Math::Sqrt, variance)?;
        let width = self.bin(B::Mul, sd, mult)?;
        let upper = self.bin(B::Add, value, width)?;
        let lower = self.bin(B::Sub, value, width)?;
        Ok(vec![value, upper, lower])
    }
}
