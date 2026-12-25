use super::{
    Compiler, Expr, FormulaError, IndicatorOutputSchema, IndicatorPlotType, IrOp, Scalar, Span,
    MAX_FORMULA_OUTPUTS,
};
use crate::formula::alerts::{
    AlertConditionSchema, EventKind, Frequency, Level, Site, MAX_MESSAGE_BYTES, MAX_SITES,
};

fn error(s: Span, text: impl Into<String>) -> FormulaError {
    FormulaError::new(text, s.line, s.col)
}

/// These declarations allow just one dynamic input. The remaining arguments
/// are compile-time metadata; never execute an expression to extract a label.
fn layout<'a, const N: usize>(
    args: &'a [Expr],
    keys: [&str; N],
    at: Span,
) -> Result<[Option<&'a Expr>; N], FormulaError> {
    let mut out = [None; N];
    let mut named = false;
    for (i, a) in args.iter().enumerate() {
        let (index, value) = match a {
            Expr::Named { name, value, .. } => {
                named = true;
                (
                    keys.iter()
                        .position(|k| k.eq_ignore_ascii_case(name))
                        .ok_or_else(|| error(a.span(), format!("Unknown argument {name}")))?,
                    value.as_ref(),
                )
            }
            _ if named || i >= N => return Err(error(a.span(), "Unexpected positional argument")),
            _ => (i, a),
        };
        if out[index].replace(value).is_some() {
            return Err(error(
                a.span(),
                format!("Duplicate argument {}", keys[index]),
            ));
        }
    }
    if out[0].is_none() {
        return Err(error(at, format!("Missing argument {}", keys[0])));
    }
    Ok(out)
}
fn literal(e: Option<&Expr>, fallback: &str, limit: usize) -> Result<String, FormulaError> {
    match e {
        None => Ok(fallback.to_owned()),
        Some(Expr::Str(text, _)) if text.len() <= limit => Ok(text.clone()),
        Some(v) => Err(error(
            v.span(),
            format!("Expected a constant string up to {limit} bytes"),
        )),
    }
}
fn frequency(expr: Option<&Expr>) -> Result<Frequency, FormulaError> {
    let Some(e) = expr else {
        return Ok(Frequency::OncePerBar);
    };
    if let Expr::Field { base, field, .. } = e {
        if matches!(&**base,Expr::Ident(name,_) if name.eq_ignore_ascii_case("ALERT")) {
            match field.to_ascii_uppercase().as_str() {
                "FREQ_ALL" => return Ok(Frequency::All),
                "FREQ_ONCE_PER_BAR" => return Ok(Frequency::OncePerBar),
                "FREQ_ONCE_PER_BAR_CLOSE" => return Ok(Frequency::OncePerBarClose),
                _ => {}
            }
        }
    }
    Err(error(
        e.span(),
        "Expected alert.freq_all, alert.freq_once_per_bar or alert.freq_once_per_bar_close",
    ))
}
impl Compiler<'_> {
    pub(super) fn alert_condition(&mut self, args: &[Expr], at: Span) -> Result<(), FormulaError> {
        if self.lists.scope != 0 || self.global_control || self.call_depth != 0 {
            return Err(error(at, "ALERTCONDITION requires the chart's top level"));
        }
        let [cond, name, msg] = layout(args, ["CONDITION", "TITLE", "MESSAGE"], at)?;
        let title = literal(name, "Alert", 256)?;
        let message = literal(msg, &title, MAX_MESSAGE_BYTES)?;
        let test = self.condition(cond.unwrap())?;
        let yes = self.emit_const(1., at)?;
        let no = self.emit_const(0., at)?;
        let value = self.emit(
            IrOp::If {
                cond: test,
                then_r: yes,
                else_r: no,
            },
            at,
        )?;
        self.conditions.push((
            AlertConditionSchema {
                slot: 0,
                key: String::new(),
                title,
                message,
            },
            value,
        ));
        Ok(())
    }
    // Append after ordinary plots so positional plot references stay stable.
    pub(super) fn finish_conditions(&mut self) -> Result<(), FormulaError> {
        if self.conditions.is_empty() {
            return Ok(());
        }
        if self.outputs.len() + self.conditions.len() > MAX_FORMULA_OUTPUTS {
            return Err(error(
                Span { line: 1, col: 1 },
                "ALERTCONDITION exceeds formula output capacity",
            ));
        }
        for index in 0..self.conditions.len() {
            let base = format!("alert_condition_{}", index + 1);
            let mut key = self.output_key(base.clone());
            while self.outputs.iter().any(|o| o.key == key) {
                key = self.output_key(base.clone());
            }
            let (cond, reg) = &mut self.conditions[index];
            cond.key = key.clone();
            cond.slot = self.outputs.len();
            self.outputs.push(IndicatorOutputSchema {
                key,
                label: cond.title.clone(),
                plot_type: IndicatorPlotType::Hidden,
                default_color: "#94a3b8".into(),
                line_width: 1.,
                line_dash: None,
                paint: None,
                plot_style: None,
                color_by: None,
            });
            self.output_regs.push(*reg);
        }
        Ok(())
    }
    pub(super) fn event_args<'a>(
        &self,
        name: &str,
        args: &'a [Expr],
        at: Span,
        shadowed_log: bool,
    ) -> Result<Option<(EventKind, &'a [Expr])>, FormulaError> {
        if name.eq_ignore_ascii_case("ALERT")
            && !self
                .functions
                .get("ALERT")
                .is_some_and(|fs| fs.iter().any(|f| f.ordinal < self.visible_functions))
        {
            let [message, freq] = layout(args, ["MESSAGE", "FREQ"], at)?;
            return Ok(Some((
                EventKind::Alert(frequency(freq)?),
                std::slice::from_ref(message.unwrap()),
            )));
        }
        if shadowed_log
            || self.env.contains_key("LOG")
            || !matches!(args.first(),Some(Expr::Ident(v,_)) if v.eq_ignore_ascii_case("LOG"))
        {
            return Ok(None);
        }
        let level = match name.to_ascii_uppercase().as_str() {
            ".INFO" => Level::Info,
            ".WARNING" => Level::Warning,
            ".ERROR" => Level::Error,
            _ => return Ok(None),
        };
        if args.len() < 2 {
            return Err(error(at, "Log needs a message"));
        }
        Ok(Some((EventKind::Log(level), &args[1..])))
    }
    pub(super) fn emit_event(
        &mut self,
        kind: EventKind,
        args: &[Expr],
        at: Span,
    ) -> Result<(), FormulaError> {
        if self.lists.scope != 0 {
            return Err(error(at, "Events are only allowed on the chart clock"));
        }
        if self.event_count >= MAX_SITES {
            return Err(error(at, format!("More than {MAX_SITES} event sites")));
        }
        let message = if args.len() == 1 {
            let r = self.scalar_expr(&args[0])?;
            self.checked_scalar("ALERT / LOG", Some(Scalar::Text), r, args[0].span())?
        } else {
            self.format_text(args, at)?
        };
        let when = self.list_guard(at)?;
        let site = Site {
            id: self.event_count as u8,
            kind,
            line: at.line as u32,
            column: at.col as u32,
        };
        self.event_count += 1;
        self.emit(
            IrOp::EmitEvent {
                site,
                when,
                message,
            },
            at,
        )?;
        Ok(())
    }
}
