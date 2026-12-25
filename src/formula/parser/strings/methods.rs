//! Scalar namespace adapters. Keep all target-dependent values as operands
//! so subqueries bind timezones and text on their own clocks.
use super::super::{
    context::Property, sessions::Zone, BarField, Binding, Compiler, Expr, FormulaError, IrOp,
    LanguageMode, Reg, Scalar, Span,
};
use super::{Op, DFA_LIMIT, REGEX_LIMIT};
use chrono::{Datelike, TimeZone, Timelike};
use std::sync::Arc;
type ResultOf<T> = Result<T, FormulaError>;
fn error(at: Span, msg: impl Into<String>) -> FormulaError {
    FormulaError::new(msg.into(), at.line, at.col)
}

pub(in crate::formula::parser) fn namespace(args: &[Expr]) -> Option<&'static str> {
    let Some(Expr::Ident(key, _)) = args.first() else {
        return None;
    };
    ["STR", "MATH", "COLOR", "ARRAY", "MATRIX", "MAP"]
        .into_iter()
        .find(|name| key.eq_ignore_ascii_case(name))
}

pub(in crate::formula::parser) fn constant(mode: LanguageMode, key: &str) -> Option<&'static str> {
    let v5 = mode == LanguageMode::PineV5;
    Some(match key {
        "AQUA" => "#00bcd4",
        "BLACK" => "#363a45",
        "BLUE" => "#2196f3",
        "FUCHSIA" => "#e040fb",
        "GRAY" => "#787b86",
        "GREEN" => "#4caf50",
        "LIME" => "#00e676",
        "MAROON" => "#880e4f",
        "NAVY" => "#311b92",
        "OLIVE" => "#808000",
        "ORANGE" => "#ff9800",
        "PURPLE" => "#9c27b0",
        "RED" => {
            if v5 {
                "#ff5252"
            } else {
                "#f23645"
            }
        }
        "SILVER" => "#b2b5be",
        "TEAL" => {
            if v5 {
                "#00897b"
            } else {
                "#089981"
            }
        }
        "WHITE" => "#ffffff",
        "YELLOW" => {
            if v5 {
                "#ffeb3b"
            } else {
                "#fdd835"
            }
        }
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Part {
    Year,
    Month,
    Week,
    Day,
    Weekday,
    Hour,
    Minute,
    Second,
}
pub(in crate::formula::parser) fn part(name: &str) -> Option<Part> {
    Some(match name {
        "YEAR" => Part::Year,
        "MONTH" => Part::Month,
        "WEEKOFYEAR" => Part::Week,
        "DAYOFMONTH" => Part::Day,
        "DAYOFWEEK" => Part::Weekday,
        "HOUR" => Part::Hour,
        "MINUTE" => Part::Minute,
        "SECOND" => Part::Second,
        _ => return None,
    })
}

fn zoned(time: f64, zone: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    if !time.is_finite() || time.fract() != 0. {
        return None;
    }
    let stamp = time as i64;
    Some(match Zone::parse(zone)? {
        Zone::Named(tz) => tz.timestamp_millis_opt(stamp).single()?.fixed_offset(),
        Zone::Offset(tz) => tz.timestamp_millis_opt(stamp).single()?,
    })
}
/// Normalize out-of-range months and days before interpreting the wall
/// clock in the target symbol's timezone. No machine-local time is used.
pub(super) fn timestamp(year: f64, parts: [f64; 5], zone: &str) -> Option<f64> {
    use chrono::{NaiveDate, TimeDelta};
    if year.fract() != 0.0 || parts.iter().any(|v| v.fract() != 0.0) {
        return None;
    }
    let [month, day, hour, minute, second] = parts.map(|v| v as i64);
    let zero = month.checked_sub(1)?;
    let year = i32::try_from((year as i64).checked_add(zero.div_euclid(12))?).ok()?;
    let start =
        NaiveDate::from_ymd_opt(year, zero.rem_euclid(12) as u32 + 1, 1)?.and_hms_opt(0, 0, 0)?;
    let seconds = day
        .checked_sub(1)?
        .checked_mul(24)?
        .checked_add(hour)?
        .checked_mul(60)?
        .checked_add(minute)?
        .checked_mul(60)?
        .checked_add(second)?;
    let wall = start.checked_add_signed(TimeDelta::try_seconds(seconds)?)?;
    let stamp = match Zone::parse(zone)? {
        Zone::Named(tz) => tz.from_local_datetime(&wall).earliest()?.timestamp_millis(),
        Zone::Offset(tz) => tz.from_local_datetime(&wall).single()?.timestamp_millis(),
    };
    Some(stamp as f64)
}

pub(super) fn clock(time: f64, zone: &str, p: Part) -> Option<f64> {
    let d = zoned(time, zone)?;
    Some(match p {
        Part::Year => d.year() as f64,
        Part::Month => d.month() as f64,
        Part::Week => d.iso_week().week() as f64,
        Part::Day => d.day() as f64,
        Part::Weekday => d.weekday().number_from_sunday() as f64,
        Part::Hour => d.hour() as f64,
        Part::Minute => d.minute() as f64,
        Part::Second => d.second() as f64,
    })
}

// The format is validated once and stored in the literal dictionary. Only
// translate supported tokens. Do not feed arbitrary format flags to chrono.
pub(super) fn date_pattern(mut text: &str) -> Option<String> {
    if text.len() > 128 || text.is_empty() {
        return None;
    }
    let mut out = String::new();
    while !text.is_empty() {
        if let Some((token, fmt)) = [
            ("yyyy", "%Y"),
            ("EEEE", "%A"),
            ("EEE", "%a"),
            ("yy", "%y"),
            ("MM", "%m"),
            ("dd", "%d"),
            ("HH", "%H"),
            ("mm", "%M"),
            ("ss", "%S"),
            ("SSS", "%3f"),
        ]
        .into_iter()
        .find(|(x, _)| text.starts_with(x))
        {
            out.push_str(fmt);
            text = &text[token.len()..];
        } else if let Some(rest) = text.strip_prefix('\'') {
            let (literal, tail) = rest.split_once('\'')?;
            out.push_str(&literal.replace('%', "%%"));
            text = tail;
        } else {
            let ch = text.chars().next()?;
            if ch.is_ascii_alphabetic() {
                return None;
            }
            if ch == '%' {
                out.push('%');
            }
            out.push(ch);
            text = &text[ch.len_utf8()..];
        }
    }
    Some(out)
}
pub(super) fn format_date(time: f64, zone: &str, pattern: &str) -> Option<String> {
    let d = zoned(time, zone)?;
    Some(d.format(pattern).to_string())
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn standard_field(
        &mut self,
        ns: &str,
        name: &str,
        span: Span,
    ) -> ResultOf<Option<Reg>> {
        let r = match ns {
            "COLOR" => {
                let code = constant(self.mode, name)
                    .ok_or_else(|| error(span, format!("Unknown color.{name}")))?;
                self.color_literal(code, span)?
            }
            "DAYOFWEEK" => {
                let n = [
                    "SUNDAY",
                    "MONDAY",
                    "TUESDAY",
                    "WEDNESDAY",
                    "THURSDAY",
                    "FRIDAY",
                    "SATURDAY",
                ]
                .iter()
                .position(|k| *k == name)
                .ok_or_else(|| error(span, "Unknown dayofweek constant"))?;
                self.emit_const((n + 1) as f64, span)?
            }
            "FORMAT" if matches!(name, "VOLUME" | "PERCENT" | "MINTICK") => {
                self.string_literal(&name.to_ascii_lowercase(), span)?
            }
            _ => return Ok(None),
        };
        Ok(Some(r))
    }
    fn string_arg(&mut self, expr: &Expr) -> ResultOf<Reg> {
        let r = self.scalar_expr(expr)?;
        self.checked_scalar("str", Some(Scalar::Text), r, expr.span())
    }
    pub(in crate::formula::parser) fn fixed_text(&mut self, expr: &Expr) -> ResultOf<String> {
        let r = self.string_arg(expr)?;
        self.const_value(r)
            .and_then(|v| self.scalars.literal_text(v))
            .map(str::to_owned)
            .ok_or_else(|| error(expr.span(), "Expected fixed text or an input setting"))
    }
    fn clock_zone(&mut self, arg: Option<&Expr>, span: Span) -> ResultOf<Reg> {
        if let Some(arg) = arg {
            let value = match arg {
                Expr::Named { name, value, .. } if name == "TIMEZONE" => value.as_ref(),
                _ => arg,
            };
            let r = self.string_arg(value)?;
            if let Some(id) = self.const_value(r) {
                if self
                    .scalars
                    .literal_text(id)
                    .and_then(Zone::parse)
                    .is_none()
                {
                    return Err(error(value.span(), "Expected an IANA or UTC timezone"));
                }
            }
            Ok(r)
        } else {
            self.emit(IrOp::Bar(BarField::Property(Property::Timezone)), span)
        }
    }
    pub(in crate::formula::parser) fn clock_part(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> ResultOf<Reg> {
        let stamp = match args.first() {
            Some(expr) => self.scalar_expr(expr)?,
            None => self.emit(IrOp::Bar(BarField::Time), span)?,
        };
        let stamp = self.checked_scalar(name, Some(Scalar::Int), stamp, span)?;
        let zone = self.clock_zone(args.get(1), span)?;
        self.text_op(Op::Clock(part(name).unwrap()), stamp, Some(zone), span)
    }
    pub(in crate::formula::parser) fn calendar_timestamp(
        &mut self,
        args: &[Expr],
        span: Span,
    ) -> ResultOf<Reg> {
        let mut parts = [None; 6];
        let mut tz = None;
        let mut pos = 0;
        for (i, arg) in args.iter().enumerate() {
            let (label, value) = match arg {
                Expr::Named { name, value, .. } => (Some(name.as_str()), value.as_ref()),
                other => (None, other),
            };
            let reg = self.scalar_expr(value)?;
            if label == Some("TIMEZONE")
                || (label.is_none() && i == 0 && self.scalars.get(reg) == Scalar::Text)
            {
                if tz
                    .replace(self.checked_scalar(
                        "timestamp",
                        Some(Scalar::Text),
                        reg,
                        value.span(),
                    )?)
                    .is_some()
                {
                    return Err(error(arg.span(), "Duplicate timestamp timezone"));
                }
                continue;
            }
            let slot = if let Some(key) = label {
                ["YEAR", "MONTH", "DAY", "HOUR", "MINUTE", "SECOND"]
                    .iter()
                    .position(|s| *s == key)
                    .ok_or_else(|| error(arg.span(), "Unknown timestamp parameter"))?
            } else {
                pos
            };
            pos += 1;
            if slot >= 6 || parts[slot].is_some() {
                return Err(error(arg.span(), "Duplicate or extra timestamp parameter"));
            }
            parts[slot] =
                Some(self.checked_scalar("timestamp", Some(Scalar::Int), reg, value.span())?);
        }
        let [Some(year), Some(month), Some(day), h, m, s] = parts else {
            return Err(error(span, "timestamp requires year, month and day"));
        };
        let zone = match tz {
            Some(r) => r,
            None => self.clock_zone(None, span)?,
        };
        let zero = self.typed_constant(0., Scalar::Int, span)?;
        let op = Op::Timestamp([
            month,
            day,
            h.unwrap_or(zero),
            m.unwrap_or(zero),
            s.unwrap_or(zero),
        ]);
        self.text_op(op, year, Some(zone), span)
    }

    fn time_format(&mut self, args: &[Expr], span: Span) -> ResultOf<Reg> {
        let stamp = self.scalar_expr(&args[0])?;
        let stamp = self.checked_scalar("str.format_time", Some(Scalar::Int), stamp, span)?;
        let fmt = match args.get(1) {
            Some(expr) => {
                let format = self.string_arg(expr)?;
                if let Some(text) = self
                    .const_value(format)
                    .and_then(|v| self.scalars.literal_text(v))
                {
                    text.to_owned()
                } else {
                    let zone = self.clock_zone(args.get(2), span)?;
                    return self.text_op(Op::DynamicDate(format), stamp, Some(zone), span);
                }
            }
            None => "yyyy-MM-dd'T'HH:mm:ss".to_owned(),
        };
        let fmt =
            date_pattern(&fmt).ok_or_else(|| error(span, "Unsupported str.format_time pattern"))?;
        let id = u16::try_from(self.scalars.intern_text(&fmt))
            .map_err(|_| error(span, "Too many text literals"))?;
        let zone = self.clock_zone(args.get(2), span)?;
        self.text_op(Op::Date(id), stamp, Some(zone), span)
    }
    fn regex_match(&mut self, args: &[Expr], span: Span) -> ResultOf<Reg> {
        let src = self.string_arg(&args[0])?;
        let pattern = self.fixed_text(&args[1])?;
        let at = args[1].span();
        if pattern.len() > 512 {
            return Err(error(at, "str.match pattern exceeds 512 UTF-8 bytes"));
        }
        let slot = if let Some(i) = self.patterns.iter().position(|re| re.as_str() == pattern) {
            i
        } else {
            if self.patterns.len() >= 8 {
                return Err(error(at, "str.match allows at most 8 distinct patterns"));
            }
            let re = regex::RegexBuilder::new(&pattern)
                .nest_limit(32)
                .size_limit(REGEX_LIMIT)
                .dfa_size_limit(DFA_LIMIT)
                .build()
                .map_err(|e| error(at, format!("Invalid str.match pattern: {e}")))?;
            self.patterns.push(Arc::new(re));
            self.patterns.len() - 1
        };
        self.text_op(Op::Match(slot as u8), src, None, span)
    }
    fn format_arg(&mut self, r: Reg, pattern: Option<&str>, span: Span) -> ResultOf<Reg> {
        let kind = self.scalars.get(r);
        let op = match kind {
            Scalar::Text if pattern.is_none() => return Ok(r),
            Scalar::Bool if pattern.is_none() => Op::Boolean,
            Scalar::Enum(id) if pattern.is_none() => return self.enum_title(id, r, span),
            Scalar::Float | Scalar::Int | Scalar::Missing => Op::Number,
            _ => {
                return Err(error(
                    span,
                    "str.format expects text, a number or a Boolean",
                ))
            }
        };
        let pattern = pattern
            .map(|p| {
                let (kind, style) = p
                    .split_once(',')
                    .map_or((p, None), |(k, s)| (k, Some(s.trim())));
                let p = match (kind.trim(), style) {
                    ("number", None) => "#,##0.###",
                    ("number", Some("integer")) => "#,##0",
                    ("number", Some("percent")) => "#,##0%",
                    ("number", Some(pattern)) => pattern,
                    _ => return Err(error(span, "Unsupported str.format number pattern")),
                };
                if super::decimal(1., p).is_none() {
                    return Err(error(span, "Unsupported str.format number pattern"));
                }
                self.string_literal(p, span)
            })
            .transpose()?;
        self.text_op(op, r, pattern, span)
    }

    // Compile indexed templates into ordinary text operations. Repeated
    // placeholders share the argument register, including stateful calls.
    pub(in crate::formula::parser) fn format_text(
        &mut self,
        args: &[Expr],
        span: Span,
    ) -> ResultOf<Reg> {
        let template = self.fixed_text(&args[0])?;
        let values = args[1..]
            .iter()
            .map(|expr| self.scalar_expr(expr))
            .collect::<ResultOf<Vec<_>>>()?;
        let mut chars = template.chars().peekable();
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut quoted = false;
        while let Some(c) = chars.next() {
            if c == '\'' && self.mode != super::super::LanguageMode::Legacy {
                if chars.next_if_eq(&'\'').is_some() {
                    literal.push(c);
                } else {
                    quoted = !quoted;
                }
                continue;
            }
            if !quoted && c == '}' {
                return Err(error(span, "Unmatched str.format brace"));
            }
            if quoted || c != '{' {
                literal.push(c);
                continue;
            }
            if parts.len() >= 128 {
                return Err(error(span, "Malformed or oversized str.format template"));
            }
            if !literal.is_empty() {
                parts.push(self.string_literal(&literal, span)?);
                literal.clear();
            }
            let mut token = String::new();
            loop {
                match chars.next() {
                    Some('}') => break,
                    Some(c) => token.push(c),
                    None => return Err(error(span, "Unclosed str.format placeholder")),
                }
            }
            let (index, pattern) = token
                .split_once(',')
                .map_or((token.as_str(), None), |(i, p)| (i, Some(p.trim())));
            let r = index
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|i| values.get(i))
                .copied()
                .ok_or_else(|| error(span, "Unknown str.format argument index"))?;
            parts.push(self.format_arg(r, pattern, span)?);
        }
        if quoted {
            return Err(error(span, "Unclosed str.format quote"));
        }
        if !literal.is_empty() || parts.is_empty() {
            parts.push(self.string_literal(&literal, span)?);
        }
        let mut result = parts[0];
        for &r in &parts[1..] {
            result = self.text_op(Op::Concat, result, Some(r), span)?;
        }
        Ok(result)
    }

    pub(in crate::formula::parser) fn standard_call(
        &mut self,
        ns: &str,
        member: &str,
        args: &[Expr],
        results: usize,
        span: Span,
    ) -> ResultOf<Vec<Binding>> {
        let op = &member[1..];
        let n = args.len();
        if matches!(ns, "ARRAY" | "MAP" | "MATRIX") && n > 0 && results <= 1 {
            let receiver = self.binding(&args[0])?;
            let tail = &args[1..];
            let b = match (ns, receiver) {
                ("ARRAY", Binding::List(root))
                    if super::super::lists::queries::accepts(op, tail.len()) && results == 1 =>
                {
                    self.list_query(root, op, tail, span)?
                }
                ("ARRAY", Binding::List(root))
                    if super::super::lists::edits::accepts(op, tail.len()) =>
                {
                    self.list_edit(root, op, tail, span)?
                }
                ("MATRIX", Binding::Matrix(root)) => self.matrix_call(root, op, tail, span)?,
                ("MAP", Binding::Map(map)) if super::super::maps::arity(op) == Some(n) => {
                    self.map_call(op, map, tail, span)?
                }
                _ => return Err(error(span, format!("Invalid {ns}{member} call"))),
            };
            return Ok(if results == 0 { vec![] } else { vec![b] });
        }
        Self::check_results(member, 1, results, span)?;
        if ns == "STR" && op == "SPLIT" && (2..=3).contains(&n) {
            return self.split_list(args, span).map(|list| vec![list]);
        }
        let r = match (ns, op, n) {
            ("STR", "REPLACE", 3..=4) | ("STR", "REPLACE_ALL", 3) => {
                self.replace_text(op, args, span)?
            }
            ("STR", "MATCH", 2) => self.regex_match(args, span)?,
            ("STR", "FORMAT", 1..=33) => self.format_text(args, span)?,
            ("STR", "FORMAT_TIME", 1..=3) => self.time_format(args, span)?,
            ("STR", "SUBSTRING", 2..=3) | ("STR", "REPEAT", 2) => {
                let text = self.string_arg(&args[0])?;
                let mut r = text;
                let mut indices = Vec::new();
                for expr in &args[1..] {
                    let n = self.scalar_expr(expr)?;
                    indices.push(self.checked_scalar(op, Some(Scalar::Int), n, expr.span())?);
                }
                if op == "REPEAT" {
                    self.text_op(Op::Repeat, text, Some(indices[0]), span)?
                } else {
                    if let Some(&end) = indices.get(1) {
                        r = self.text_op(Op::Take, r, Some(end), span)?;
                    }
                    self.text_op(Op::Drop, r, Some(indices[0]), span)?
                }
            }
            _ => {
                let name = match (ns, op) {
                    (
                        "MATH",
                        "ABS" | "SQRT" | "LOG" | "LOG10" | "EXP" | "SIGN" | "FLOOR" | "CEIL"
                        | "ROUND" | "ROUND_TO_MINTICK" | "SIN" | "COS" | "ASIN" | "ACOS" | "ATAN"
                        | "MAX" | "MIN" | "POW" | "SUM",
                    ) => op,
                    ("COLOR", "RGB") => "RGB",
                    ("COLOR", "NEW") => "COLORNEW",
                    ("COLOR", "FROM_GRADIENT") => "GRADIENT",
                    ("COLOR", "R") => "COLORR",
                    ("COLOR", "G") => "COLORG",
                    ("COLOR", "B") => "COLORB",
                    ("COLOR", "T") => "COLORT",
                    ("STR", "TOSTRING" | "TONUMBER") => op,
                    ("STR", "LENGTH") => "STRLEN",
                    ("STR", "LOWER") => "STRLOWER",
                    ("STR", "UPPER") => "STRUPPER",
                    ("STR", "TRIM") => "STRTRIM",
                    ("STR", "POS") => "STRPOS",
                    ("STR", "STARTSWITH") => "STRSTARTSWITH",
                    ("STR", "ENDSWITH") => "STRENDSWITH",
                    ("STR", "CONTAINS") => "STRCONTAINS",
                    _ => {
                        return Err(error(
                            span,
                            format!("Unsupported {ns}{member} call or argument count"),
                        ))
                    }
                };
                self.check_signature(name, n, span)?;
                self.compile_call(name, args, span)?
            }
        };
        Ok(vec![Binding::Series(r)])
    }
}
