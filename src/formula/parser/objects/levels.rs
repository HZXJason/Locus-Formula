//! Named horizontal levels are constant-valued series. The normal output
//! register carries input overrides, while FILL reuses the same key.
use super::super::{blocks::StateSlot, PlotStyleMods, Stmt};
use super::{
    eval_const_number, plots::plot_args, try_extract_color, Compiler, Expr, FormulaError, Span,
};

impl PlotStyleMods {
    pub(in crate::formula::parser) fn styled_level(args: &[Expr]) -> bool {
        args.len() > 3
            || args.iter().any(|a| matches!(a, Expr::Named { .. }))
            || args.first().is_some_and(|v| eval_const_number(v).is_err())
            || args
                .get(1)
                .is_some_and(|v| matches!(v, Expr::Str(..)) && try_extract_color(v).is_none())
            || args
                .iter()
                .skip(1)
                .any(|v| matches!(v, Expr::Ident(s, _) if s.eq_ignore_ascii_case("DOTTED")))
    }

    pub(in crate::formula::parser) fn level_output(
        name: Option<String>,
        args: &[Expr],
        span: Span,
    ) -> Result<Stmt, FormulaError> {
        const FULL: &[&str] = &[
            "PRICE",
            "TITLE",
            "COLOR",
            "LINESTYLE",
            "LINEWIDTH",
            "EDITABLE",
            "DISPLAY",
        ];
        const SHORT: &[&str] = &[
            "PRICE",
            "COLOR",
            "LINESTYLE",
            "LINEWIDTH",
            "TITLE",
            "EDITABLE",
            "DISPLAY",
        ];
        let short = args.get(1).and_then(try_extract_color).is_some()
            && !matches!(args.get(2), Some(Expr::Color(..)));
        let signature = if short { SHORT } else { FULL };
        let mut price = None;
        let mut mods = Self {
            level: true,
            ..Default::default()
        };
        for (_, key, value) in plot_args("HLINE", signature, args, 1, span)? {
            match (key, value) {
                ("PRICE", _) => price = Some(value.clone()),
                ("LINESTYLE", Expr::Ident(s, at))
                    if matches!(
                        s.to_ascii_uppercase().as_str(),
                        "SOLID" | "DASHED" | "DOTTED" | "DOTLINE" | "TRUE" | "FALSE"
                    ) =>
                {
                    let normalized = match s.to_ascii_uppercase().as_str() {
                        "FALSE" | "SOLID" => "SOLID",
                        "DOTTED" => "DOTTED",
                        _ => "DASHED",
                    };
                    mods.series_option(key, &Expr::Str(normalized.into(), *at))?;
                }
                ("DISPLAY", Expr::Ident(s, at))
                    if s.eq_ignore_ascii_case("ALL") || s.eq_ignore_ascii_case("NONE") =>
                {
                    mods.series_option(key, &Expr::Str(s.clone(), *at))?;
                }
                _ => mods.series_option(key, value)?,
            }
        }
        Ok(Stmt::Output {
            name,
            expr: price.expect("required PRICE"),
            mods,
            span,
        })
    }
}

impl Compiler<'_> {
    // Old HLINE shorthand is metadata on scripts with other plots. If
    // levels are the entire indicator, materialize real aligned outputs.
    pub(in crate::formula::parser) fn materialize_levels(
        &mut self,
        state: &mut Vec<StateSlot>,
    ) -> Result<(), FormulaError> {
        if !self.outputs.is_empty()
            || !self.objects.plan.is_empty()
            || !self.objects.pending.is_empty()
        {
            return Ok(());
        }
        let span = Span { line: 1, col: 1 };
        for line in std::mem::take(&mut self.reference_lines) {
            let mods = PlotStyleMods {
                level: true,
                color: Some(line.color),
                line_dash: line.dashed.unwrap_or(true).then(|| vec![4., 4.]),
                label: Some(line.value.to_string()),
                ..Default::default()
            };
            let expr = Expr::Number(line.value, span, false);
            self.compile_stmt(
                Stmt::Output {
                    name: None,
                    expr,
                    mods,
                    span,
                },
                state,
            )?;
        }
        Ok(())
    }
}
