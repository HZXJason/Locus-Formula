//! Bind PLOT metadata once. All sample values and palette selectors still
//! travel through the ordinary output registers and binary buffers.
use super::super::{PlotStyleMods, Qualifier};
use super::{
    error, try_extract_color, valid_paint, Compiler, Expr, FormulaError, IndicatorPlotType, Scalar,
};
use crate::series::{FormulaPlotKind as Kind, FormulaPlotSetting as Setting, FormulaPlotStyle};

// One exact numeric field per plot, even if all five visual settings are
// input-bound. Never store compiler-local string IDs in an instance's plan.

fn options_code(style: &FormulaPlotStyle, dash: Option<&[f32]>) -> u32 {
    let kind = match style.kind {
        Kind::Line => 0,
        Kind::Linebr => 1,
        Kind::Stepline => 2,
        Kind::Steplinebr => 3,
        Kind::SteplineDiamond => 4,
        Kind::Area => 5,
        Kind::Areabr => 6,
        Kind::Columns => 7,
        Kind::Histogram => 8,
        Kind::Circles => 9,
        Kind::Cross => 10,
        Kind::Hline => 11,
        Kind::Paint => unreachable!("paint binds separate flags"),
    };
    let stroke = match dash {
        Some([5., 3.]) => 1,
        Some([1., 3.]) => 2,
        Some([2., 3.]) => 3,
        _ => 0,
    };
    style.display.unwrap_or(super::PlotDisplay::all(true)).code(
        style.editable.unwrap_or(true),
        style.format.unwrap_or(super::PlotFormat::Inherit),
    ) | kind << 7
        | stroke << 11
}

impl PlotStyleMods {
    pub(in crate::formula::parser) fn is_series_option(key: &str) -> bool {
        matches!(
            key.to_ascii_uppercase().as_str(),
            "STYLE"
                | "HISTBASE"
                | "JOIN"
                | "LINEWIDTH"
                | "LINESTYLE"
                | "TITLE"
                | "COLOR"
                | "OFFSET"
                | "SHOW_LAST"
                | "TRACKPRICE"
                | "DISPLAY"
                | "PRECISION"
                | "EDITABLE"
                | "FORMAT"
                | "FORCE_OVERLAY"
        )
    }

    pub(in crate::formula::parser) fn series_option(
        &mut self,
        key: &str,
        value: &Expr,
    ) -> Result<(), FormulaError> {
        let key = key.to_ascii_uppercase();
        if !Self::is_series_option(&key) {
            return Err(error(
                value.span(),
                format!("Unknown PLOT parameter '{key}'"),
            ));
        }
        if self.series.iter().any(|(k, _)| *k == key) {
            return Err(error(
                value.span(),
                format!("Duplicate PLOT parameter '{key}'"),
            ));
        }
        self.series.push((key, value.clone()));
        Ok(())
    }
}

impl Compiler<'_> {
    fn series_field(&mut self, r: super::super::Reg, at: super::Span) -> usize {
        self.objects
            .pending
            .iter()
            .find_map(|&(col, reg, _)| {
                (reg == r && !self.objects.only_conditions.contains(&col)).then_some(col)
            })
            .unwrap_or_else(|| self.event_column(r, false, at))
    }

    pub(in crate::formula::parser) fn resolve_series_style(
        &mut self,
        mods: &mut PlotStyleMods,
    ) -> Result<Option<Box<FormulaPlotStyle>>, FormulaError> {
        let initial = self.header.as_ref();
        let precision = initial.and_then(|h| h.precision);
        let format = initial
            .map(|h| h.format)
            .filter(|f| *f != super::PlotFormat::Inherit);
        if mods.series.is_empty()
            && !mods.level
            && (mods.plot_type.is_some()
                || mods.paint.is_some()
                || (precision.is_none() && format.is_none()))
        {
            return Ok(None);
        }
        let paint = mods.paint.is_some();
        if mods.plot_type.is_some() && !paint {
            return Err(error(
                mods.series[0].1.span(),
                "Use PLOT or NAME: expr with explicit series options, without a legacy plot type",
            ));
        }
        let mut style = FormulaPlotStyle {
            kind: if paint {
                Kind::Paint
            } else if mods.level {
                Kind::Hline
            } else {
                Kind::Line
            },
            hist_base: 0.,
            join: false,
            offset: None,
            show_last: None,
            track_price: None,
            precision,
            display: None,
            editable: None,
            format,
            force_overlay: None,
            fields: Default::default(),
        };
        let mut binding = None;
        let mut dash = None;
        for (key, value) in std::mem::take(&mut mods.series) {
            let at = value.span();
            let key = key.as_str();
            match key {
                "TITLE" => {
                    if mods.label.is_some() {
                        return Err(error(at, "Duplicate PLOT title"));
                    }
                    mods.label = Some(self.plot_text(&value, key)?);
                }
                "COLOR" => {
                    if mods.color.is_some() || mods.color_if.is_some() {
                        return Err(error(at, "Duplicate PLOT color"));
                    }
                    if let Some(c) = try_extract_color(&value) {
                        if !valid_paint(&c) {
                            return Err(error(at, "Invalid PLOT color"));
                        }
                        mods.color = Some(c);
                    } else {
                        mods.color_if = Some(Box::new(Expr::Call {
                            name: "COLORBY".into(),
                            args: vec![value],
                            span: at,
                        }));
                    }
                }
                "STYLE" => {
                    style.kind = match self.input_text(&value, key, &mut binding)?.to_ascii_uppercase().as_str() {
                        "LINE" => Kind::Line,
                        "LINEBR" => Kind::Linebr,
                        "STEPLINE" => Kind::Stepline,
                        "STEPLINEBR" => Kind::Steplinebr,
                        "STEPLINE_DIAMOND" => Kind::SteplineDiamond,
                        "AREA" => Kind::Area,
                        "AREABR" => Kind::Areabr,
                        "HISTOGRAM" => Kind::Histogram,
                        "COLUMNS" => Kind::Columns,
                        "CIRCLES" => Kind::Circles,
                        "CROSS" => Kind::Cross,
                        _ => return Err(error(at, concat!("Unknown PLOT style. Use LINE, LINEBR, STEPLINE, ",
                            "STEPLINEBR, STEPLINE_DIAMOND, AREA, AREABR, HISTOGRAM, COLUMNS, CIRCLES or CROSS"))),
                    };
                }
                "DISPLAY" if paint => {
                    let mut source = None;
                    let display = self.input_display(&value, true, &mut source)?;
                    if source.is_some() {
                        let r = self.emit_const(f64::from(display.pane), at)?;
                        style.fields.insert(Setting::Pane, self.series_field(r, at));
                    }
                    style.display = Some(display);
                }
                "DISPLAY" => {
                    style.display = Some(self.input_display(&value, false, &mut binding)?);
                }
                "FORMAT" => {
                    style.format = Some(super::PlotFormat::parse(
                        &self.input_text(&value, key, &mut binding)?,
                        at,
                    )?);
                }
                "FORCE_OVERLAY" => style.force_overlay = Some(self.plot_bool(&value, key)?),
                "EDITABLE" if paint => {
                    let mut source = None;
                    let flag = self.input_bool(&value, key, &mut source)?;
                    if source.is_some() {
                        let r = self.emit_const(f64::from(flag), at)?;
                        style
                            .fields
                            .insert(Setting::Editable, self.series_field(r, at));
                    }
                    style.editable = Some(flag);
                }
                "EDITABLE" => style.editable = Some(self.input_bool(&value, key, &mut binding)?),
                "HISTBASE" | "LINEWIDTH" | "JOIN" | "TRACKPRICE" | "OFFSET" | "SHOW_LAST"
                | "PRECISION" => {
                    let r = self.scalar_expr(&value)?;
                    let t = self.scalars.get(r);
                    let q = self.scalars.qualifier(r);
                    if key == "OFFSET" && q == Qualifier::Simple && t == Scalar::Int {
                        // Timeframe and symbol properties are only known on the chart.
                        style
                            .fields
                            .insert(Setting::Offset, self.series_field(r, at));
                        continue;
                    }
                    let n = self
                        .const_value(r)
                        .filter(|n| n.is_finite())
                        .ok_or_else(|| {
                            error(at, format!("{key} expects a constant or INPUT value"))
                        })?;
                    let setting = match key {
                        "PRECISION" if t == Scalar::Int && (0.0..=16.0).contains(&n) => {
                            style.precision = Some(n as u8);
                            Setting::Precision
                        }
                        "HISTBASE" if matches!(t, Scalar::Int | Scalar::Float) => {
                            style.hist_base = n;
                            Setting::HistBase
                        }
                        "JOIN" if t == Scalar::Bool => {
                            style.join = n != 0.;
                            Setting::Join
                        }
                        "TRACKPRICE" if t == Scalar::Bool => {
                            style.track_price = Some(n != 0.);
                            Setting::TrackPrice
                        }
                        "OFFSET"
                            if t == Scalar::Int
                                && (i32::MIN as f64..=i32::MAX as f64).contains(&n) =>
                        {
                            style.offset = Some(n as i32);
                            Setting::Offset
                        }
                        "SHOW_LAST" if t == Scalar::Int && (1.0..=i32::MAX as f64).contains(&n) => {
                            style.show_last = Some(n as u32);
                            Setting::ShowLast
                        }
                        "LINEWIDTH" if t == Scalar::Int && (1.0..=i32::MAX as f64).contains(&n) => {
                            if mods.line_width.is_some() {
                                return Err(error(at, "Duplicate PLOT width"));
                            }
                            mods.line_width = Some(n as f32);
                            Setting::LineWidth
                        }
                        _ => {
                            let expected = match key {
                                "OFFSET" => "a signed INT",
                                "PRECISION" => "an INT in 0..16",
                                "HISTBASE" => "a number",
                                "JOIN" | "TRACKPRICE" => "a BOOL",
                                _ => "a positive INT",
                            };
                            return Err(error(at, format!("{key} expects {expected}")));
                        }
                    };
                    // Catalog metadata describes defaults. Recompilation for an
                    // instance can change the input value without changing the
                    // column layout. Only input-dependent settings need a slot.
                    if q == Qualifier::Input {
                        let field = self.series_field(r, at);
                        style.fields.insert(setting, field);
                    }
                }
                "LINESTYLE" => {
                    if mods.line_dash.is_some() {
                        return Err(error(at, "Duplicate PLOT line style"));
                    }
                    dash = match self
                        .input_text(&value, key, &mut binding)?
                        .to_ascii_uppercase()
                        .as_str()
                    {
                        "SOLID" => None,
                        "DASHED" => Some(vec![5., 3.]),
                        "DOTTED" => Some(vec![1., 3.]),
                        _ => return Err(error(at, "LINESTYLE expects SOLID, DASHED or DOTTED")),
                    };
                }
                _ => unreachable!("validated series option"),
            }
        }
        if mods.level || paint {
            let pane = style.display.is_none_or(|display| display.pane);
            style.display = Some(super::PlotDisplay {
                pane,
                status_line: false,
                price_scale: false,
                data_window: false,
            });
            if paint {
                return Ok(Some(Box::new(style)));
            }
            if mods.color_if.is_none() {
                mods.color.get_or_insert_with(|| "#94a3b8".into());
            }
        }
        mods.plot_type = Some(match style.kind {
            Kind::Histogram | Kind::Columns => IndicatorPlotType::Histogram,
            Kind::Circles | Kind::Cross => IndicatorPlotType::Dot,
            _ => IndicatorPlotType::Line,
        });
        if matches!(
            style.kind,
            Kind::Hline
                | Kind::Line
                | Kind::Linebr
                | Kind::Stepline
                | Kind::SteplineDiamond
                | Kind::Area
        ) {
            mods.line_dash = mods.line_dash.take().or(dash);
        } else {
            mods.line_dash = None;
        }
        if let Some(at) = binding {
            let code = options_code(&style, mods.line_dash.as_deref());
            let reg = self.emit_const(f64::from(code), at)?;
            style
                .fields
                .insert(Setting::Options, self.series_field(reg, at));
        }
        mods.line_width.get_or_insert(1.);
        Ok(Some(Box::new(style)))
    }
}
