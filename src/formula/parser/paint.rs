//! Lower paint directives to ordinary numeric outputs with chart metadata.
//! A preview, replay or correction updates an aligned mask or palette index.
//! No chart mutation or separate expression evaluator runs on the host.
use super::{
    hex_to_translucent_rgba, try_extract_color, Compiler, Expr, FormulaError,
    IndicatorOutputSchema, IndicatorPaint, IndicatorPlotType, IrOp, Parser, PlotStyleMods, Reg,
    Span, Stmt, MAX_FORMULA_OUTPUTS,
};

pub(super) fn tint(color: String) -> String {
    if color.starts_with('#') && color.len() != 9 {
        hex_to_translucent_rgba(&color, 0.10)
    } else {
        color
    }
}

// Invalid CSS silently retains the preceding brush on Canvas. For new
// directives validate components before forwarding any user-supplied RGB.
pub(super) fn valid_paint(color: &str) -> bool {
    if color.starts_with('#') {
        return true; // Hex digits and length were checked by try_extract_color.
    }
    let Some((kind, values)) = color.strip_suffix(')').and_then(|s| s.split_once('(')) else {
        return false;
    };
    let mut components = values.split(',').map(str::trim);
    for _ in 0..3 {
        if !components.next().is_some_and(|s| s.parse::<u8>().is_ok()) {
            return false;
        }
    }
    if kind == "rgba"
        && !components
            .next()
            .and_then(|v| v.parse::<f64>().ok())
            .is_some_and(|a| (0.0..=1.0).contains(&a))
    {
        return false;
    }
    components.next().is_none()
}

impl Parser {
    pub(super) fn parse_paint(&mut self, name: &str, span: Span) -> Result<Stmt, FormulaError> {
        self.advance();
        let open = self.advance().span;
        let mut mods = PlotStyleMods {
            paint: Some(if name == "BGCOLOR" {
                IndicatorPaint::Background
            } else {
                IndicatorPaint::Candle
            }),
            plot_type: Some(IndicatorPlotType::Hidden),
            ..Default::default()
        };
        let mut positional = Vec::new();
        let mut named_ink = None;
        let mut named = false;
        for arg in self.parse_call_args(open)? {
            let at = arg.span();
            if let Expr::Named {
                name: key, value, ..
            } = arg
            {
                named = true;
                let key = key.to_ascii_uppercase();
                match key.as_str() {
                    "COLOR" if named_ink.is_none() => named_ink = Some(*value),
                    "TITLE" | "SHOW_LAST" | "OFFSET" | "EDITABLE" | "DISPLAY" => {
                        mods.series_option(&key, &value)?;
                    }
                    "FORCE_OVERLAY" if name == "BGCOLOR" => mods.series_option(&key, &value)?,
                    _ => {
                        return Err(FormulaError::new(
                            format!("Unexpected {name} parameter '{key}'"),
                            at.line,
                            at.col,
                        ))
                    }
                }
            } else if named {
                return Err(FormulaError::new(
                    format!("{name} expects positional arguments before named settings"),
                    at.line,
                    at.col,
                ));
            } else {
                positional.push(arg);
            }
        }
        if let Some(ink) = named_ink {
            positional.push(ink);
        }
        if !(1..=2).contains(&positional.len()) {
            return Err(FormulaError::new(
                format!("{name} expects [condition,] color and optional named settings"),
                span.line,
                span.col,
            ));
        }
        if !mods.series.iter().any(|(k, _)| k == "TITLE") {
            mods.label = Some(format!("{name} · {}", span.line));
        }
        let ink = positional.pop().unwrap();
        let Some(cond) = positional.pop() else {
            // A color-only call has no separate condition. Derive its signal
            // from the selector itself, without evaluating the color twice.
            mods.ink_mask = true;
            mods.series_option("COLOR", &ink)?;
            return Ok(Stmt::Output {
                name: None,
                expr: Expr::Number(1., span, false),
                mods,
                span,
            });
        };
        // Preserve the default tint and exact schema of legacy two-argument calls.
        let (color, color_if) = match try_extract_color(&ink) {
            Some(c) if valid_paint(&c) => (Some(if name == "BGCOLOR" { tint(c) } else { c }), None),
            Some(_) => {
                let s = ink.span();
                return Err(FormulaError::new(
                    format!("{name} requires a valid color"),
                    s.line,
                    s.col,
                ));
            }
            None => (
                None,
                Some(Box::new(Expr::Call {
                    name: "COLORBY".into(),
                    args: vec![ink],
                    span,
                })),
            ),
        };
        Ok(Stmt::Output {
            name: None,
            expr: Expr::Call {
                name: "IF".to_owned(),
                args: vec![
                    cond,
                    Expr::Number(1., span, false),
                    Expr::Number(0., span, false),
                ],
                span,
            },
            mods: PlotStyleMods {
                color,
                color_if,
                ..mods
            },
            span,
        })
    }
}

pub(super) struct Palette {
    output: usize,
    selector: Reg,
    colors: Vec<String>,
    span: Span,
    style: &'static str,
}

impl Compiler<'_> {
    pub(super) fn compile_palette(
        &mut self,
        output: usize,
        plot: &IndicatorPlotType,
        rule: &Expr,
        fixed: bool,
        paint: bool,
        level: bool,
    ) -> Result<(String, Reg), FormulaError> {
        let span = rule.span();
        if fixed {
            return Err(FormulaError::new(
                "Use either COLORIF/COLORBY or a fixed plot color",
                span.line,
                span.col,
            ));
        }
        if !paint
            && !matches!(
                plot,
                IndicatorPlotType::Line
                    | IndicatorPlotType::Dot
                    | IndicatorPlotType::Histogram
                    | IndicatorPlotType::VolumeBar
            )
        {
            return Err(FormulaError::new(
                "COLORIF/COLORBY requires a visible line, dot or bar plot",
                span.line,
                span.col,
            ));
        }
        let (style, selector, colors, default) = match rule {
            Expr::Call { name, args, .. } if name.eq_ignore_ascii_case("COLORBY") => {
                let [expr] = args.as_slice() else {
                    return Err(FormulaError::new(
                        "Expected COLORBY(color)",
                        span.line,
                        span.col,
                    ));
                };
                let src = self.scalar_expr(expr)?;
                if level && self.scalars.qualifier(src) > super::Qualifier::Input {
                    return Err(FormulaError::new(
                        "HLINE color expects a constant or INPUT",
                        span.line,
                        span.col,
                    ));
                }
                if !matches!(
                    self.scalars.get(src),
                    super::Scalar::Color | super::Scalar::Missing
                ) {
                    return Err(FormulaError::new(
                        "COLORBY expects a COLOR value",
                        span.line,
                        span.col,
                    ));
                }
                // Color ids in fields are stable across bars. Reserve slot
                // zero for NA so a gap never uses the previous color.
                let colors = self.scalars.palette();
                let fallback = self.emit_const(0., span)?;
                let selector = self.emit(IrOp::Nz { src, fallback }, span)?;
                let default = colors.get(1).unwrap_or(&colors[0]).clone();
                ("COLORBY", selector, colors, default)
            }
            _ => {
                let mut colors = Vec::new();
                let selector = self.palette_index(rule, &mut colors)?;
                let default = colors[0].clone();
                ("COLORIF", selector, colors, default)
            }
        };
        self.palettes.push(Palette {
            output,
            selector,
            colors,
            span,
            style,
        });
        Ok((default, selector))
    }

    fn palette_index(
        &mut self,
        rule: &Expr,
        colors: &mut Vec<String>,
    ) -> Result<Reg, FormulaError> {
        let span = rule.span();
        if let Expr::Call { name, args, .. } = rule {
            if name.eq_ignore_ascii_case("COLORIF") {
                if args.len() != 3 {
                    return Err(FormulaError::new(
                        "Expected COLORIF(condition, trueColor, falseColor)",
                        span.line,
                        span.col,
                    ));
                }
                let cond = self.compile_expr(&args[0])?;
                let then_r = self.palette_index(&args[1], colors)?;
                let else_r = self.palette_index(&args[2], colors)?;
                return self.emit(
                    IrOp::If {
                        cond,
                        then_r,
                        else_r,
                    },
                    span,
                );
            }
        }
        let color = try_extract_color(rule)
            .filter(|s| valid_paint(s))
            .ok_or_else(|| {
                FormulaError::new(
                    "Expected a color literal or nested COLORIF",
                    span.line,
                    span.col,
                )
            })?;
        let index = if let Some(i) = colors.iter().position(|s| s == &color) {
            i
        } else {
            if colors.len() >= 16 {
                return Err(FormulaError::new(
                    "COLORIF supports up to 16 distinct colors per plot",
                    span.line,
                    span.col,
                ));
            }
            colors.push(color);
            colors.len() - 1
        };
        self.emit_const(index as f64, span)
    }

    // Append after all normal channels so changing a line's color style never
    // renumbers a later anonymous plot, marker or hidden FILL boundary.
    pub(super) fn append_palettes(&mut self) -> Result<(), FormulaError> {
        let dynamic = super::colors::needed(&self.ops);
        for palette in self.palettes.drain(..) {
            if self.outputs.len() >= MAX_FORMULA_OUTPUTS {
                return Err(FormulaError::new(
                    format!(
                        "{} needs one extra output (max {MAX_FORMULA_OUTPUTS})",
                        palette.style
                    ),
                    palette.span.line,
                    palette.span.col,
                ));
            }
            let mut key = format!("color_{}", palette.output + 1);
            while self.used_output_keys.contains_key(&key) {
                key.push('_');
            }
            self.used_output_keys.insert(key.clone(), 1);
            let plot = &mut self.outputs[palette.output];
            plot.color_by = Some(crate::series::IndicatorColorBy {
                key: key.clone(),
                // A computed value can equal a literal introduced later.
                colors: if dynamic && palette.style == "COLORBY" {
                    self.scalars.palette()
                } else {
                    palette.colors
                },
            });
            let default_color = plot.default_color.clone();
            self.outputs.push(IndicatorOutputSchema {
                key,
                label: format!("{} · {}", palette.style, palette.span.line),
                plot_type: IndicatorPlotType::Hidden,
                default_color,
                line_width: 1.,
                line_dash: None,
                paint: Some(IndicatorPaint::Palette),
                plot_style: None,
                color_by: None,
            });
            self.output_regs.push(palette.selector);
        }
        Ok(())
    }
}
