//! FILL/BAND masks and brushes are independent. Reuse object columns for
//! series stops so plots, colors and gradients see the same replay clock.
use super::super::paint;
use super::{
    error, plots::plot_args, try_extract_color, Compiler, Expr, FormulaError,
    IndicatorOutputSchema, IndicatorPaint, IndicatorPlotType, Scalar, Span, MAX_FORMULA_OUTPUTS,
};
use crate::series::{IndicatorBandBrush, IndicatorBandFillSchema};

const FLAT: &[&str] = &[
    "UPPER",
    "LOWER",
    "COLOR",
    "LAYER",
    "FILLGAPS",
    "SHOW_LAST",
    "TITLE",
    "EDITABLE",
    "DISPLAY",
];
const GRADIENT: &[&str] = &[
    "UPPER",
    "LOWER",
    "TOP_VALUE",
    "BOTTOM_VALUE",
    "TOP_COLOR",
    "BOTTOM_COLOR",
    "LAYER",
    "FILLGAPS",
    "SHOW_LAST",
    "TITLE",
    "EDITABLE",
    "DISPLAY",
];

impl Compiler<'_> {
    // A named boundary keeps its existing output and alert reference.
    // Expressions, including horizontal levels, need a private price series.
    fn band_boundary(&mut self, expr: &Expr) -> Result<String, FormulaError> {
        let span = expr.span();
        if let Expr::Ident(name, _) = expr {
            if self.env.contains_key(&name.to_ascii_uppercase()) {
                return self.ensure_output_key_for_var(name, span);
            }
        }
        let r = self.compile_expr(expr)?;
        if self.outputs.len() >= MAX_FORMULA_OUTPUTS {
            return Err(error(
                span,
                format!("FILL boundaries exceed {MAX_FORMULA_OUTPUTS} outputs"),
            ));
        }
        let key = self.output_key(format!("band_{}", self.outputs.len() + 1));
        self.outputs.push(IndicatorOutputSchema {
            key: key.clone(),
            label: format!("FILL · {}", span.line),
            plot_type: IndicatorPlotType::Hidden,
            default_color: "#94a3b8".into(),
            line_width: 1.,
            line_dash: None,
            paint: Some(IndicatorPaint::Geometry),
            plot_style: None,
            color_by: None,
        });
        self.output_regs.push(r);
        Ok(key)
    }

    fn band_ink(&mut self, expr: &Expr) -> Result<usize, FormulaError> {
        self.objects.band_colors = true;
        self.object_symbol(Some(expr), Scalar::Color)
            .map(|f| f.expect("supplied fill color"))
    }

    pub(in crate::formula::parser) fn compile_band(
        &mut self,
        args: &[Expr],
        span: Span,
    ) -> Result<(), FormulaError> {
        let gradient = args
            .iter()
            .take_while(|v| !matches!(v, Expr::Named { .. }))
            .count()
            >= 6
            || args.iter().any(
                |v| matches!(v,Expr::Named{name,..} if GRADIENT[2..6].contains(&name.as_str())),
            );
        let (signature, min) = if gradient { (GRADIENT, 6) } else { (FLAT, 2) };
        let mut boundaries = [String::new(), String::new()];
        let mut color = "rgba(56, 189, 248, 0.08)".to_owned();
        let mut brush = IndicatorBandBrush::default();
        let mut stops = [0; 4];
        let mut layer = 1;
        for (slot, key, value) in plot_args("FILL", signature, args, min, span)? {
            match key {
                "UPPER" | "LOWER" => boundaries[slot] = self.band_boundary(value)?,
                "COLOR" => match try_extract_color(value) {
                    Some(s) if paint::valid_paint(&s) => color = paint::tint(s),
                    Some(_) => return Err(error(value.span(), "Invalid FILL color")),
                    None => brush.ink = Some(self.band_ink(value)?),
                },
                "TOP_VALUE" | "BOTTOM_VALUE" => {
                    stops[slot - 2] = self.object_column(value, false)?
                }
                "TOP_COLOR" | "BOTTOM_COLOR" => stops[slot - 2] = self.band_ink(value)?,
                "LAYER" => match value {
                    Expr::Number(n, ..)
                        if n.fract() == 0. && (1.0..=f64::from(u8::MAX)).contains(n) =>
                    {
                        layer = *n as u8
                    }
                    _ => {
                        return Err(error(
                            value.span(),
                            "FILL layer must be an integer literal from 1 to 255",
                        ))
                    }
                },
                "TITLE" => brush.title = Some(self.plot_text(value, key)?),
                "EDITABLE" => brush.editable = Some(self.plot_bool(value, key)?),
                "DISPLAY" => {
                    let display = match value {
                        Expr::Ident(name, _)
                            if name.eq_ignore_ascii_case("ALL")
                                || name.eq_ignore_ascii_case("NONE") =>
                        {
                            name.clone()
                        }
                        _ => self.plot_text(value, key)?,
                    };
                    brush.visible = Some(match display.to_ascii_uppercase().as_str() {
                        "ALL" => true,
                        "NONE" => false,
                        _ => return Err(error(value.span(), "FILL DISPLAY expects ALL or NONE")),
                    });
                }
                "FILLGAPS" => brush.fill_gaps = self.plot_bool(value, key)?,
                "SHOW_LAST" => {
                    brush.show_last = Some(self.plot_integer(value, key, 1, i32::MAX)?)
                }
                _ => unreachable!("checked fill arguments"),
            }
        }
        if gradient {
            brush.gradient = Some(stops);
        }
        let styled = gradient
            || brush.ink.is_some()
            || brush.fill_gaps
            || brush.show_last.is_some()
            || brush.title.is_some()
            || brush.editable.is_some()
            || brush.visible.is_some();
        let [upper_key, lower_key] = boundaries;
        let band = IndicatorBandFillSchema {
            upper_key,
            lower_key,
            color,
            brush: styled.then_some(brush),
        };
        if layer == 1 {
            self.band_fill = Some(band);
        } else {
            self.extra_band_fills.insert(layer, band);
        }
        Ok(())
    }
}
