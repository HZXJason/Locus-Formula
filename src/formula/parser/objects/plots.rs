//! Shared option types and argument binding for native series drawings.
use super::super::Qualifier;
use super::{error, Compiler, Expr, FormulaError, ObjectColumn, Scalar, Span};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Numeric display hint. Formatting never changes the underlying sample.
pub enum PlotFormat {
    /// Use the enclosing indicator or host format.
    Inherit,
    /// Display the number as a price.
    Price,
    /// Display using percentage notation.
    Percent,
    /// Use the host's volume number format.
    Volume,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Independent destinations for a plot. A hidden plot can still have computed values.
pub struct PlotDisplay {
    /// Draw the plot in its assigned pane.
    pub pane: bool,
    /// Include its value in the compact chart status line.
    pub status_line: bool,
    /// Show a value marker on the price axis.
    pub price_scale: bool,
    /// Include the sampled value in the host's data inspector.
    pub data_window: bool,
}

impl PlotDisplay {
    pub(super) fn all(on: bool) -> Self {
        Self {
            pane: on,
            status_line: on,
            price_scale: on,
            data_window: on,
        }
    }

    // The low seven bits of input-bound options are shared by all plot families.
    pub(super) fn code(self, editable: bool, format: PlotFormat) -> u32 {
        let format = match format {
            PlotFormat::Inherit => 0,
            PlotFormat::Price => 1,
            PlotFormat::Percent => 2,
            PlotFormat::Volume => 3,
        };
        u32::from(self.pane)
            | u32::from(self.price_scale) << 1
            | u32::from(self.status_line) << 2
            | u32::from(self.data_window) << 3
            | u32::from(editable) << 4
            | format << 5
    }

    pub(super) fn parse(s: &str, at: Span) -> Result<Self, FormulaError> {
        let s = s.trim();
        let mut display = Self::all(false);
        if s.eq_ignore_ascii_case("NONE") {
            return Ok(display);
        }
        let mut add = true;
        let mut rest = s;
        loop {
            let end = rest.find(['|', '+', '-']).unwrap_or(rest.len());
            match rest[..end].trim().to_ascii_uppercase().as_str() {
                "ALL" => display = Self::all(add),
                "PANE" => display.pane = add,
                "PRICE_SCALE" => display.price_scale = add,
                "STATUS_LINE" => display.status_line = add,
                "DATA_WINDOW" => display.data_window = add,
                _ => return Err(error(
                    at,
                    "DISPLAY expects ALL, NONE or PANE, PRICE_SCALE, STATUS_LINE and DATA_WINDOW joined by |, + or -",
                )),
            }
            if end == rest.len() {
                return Ok(display);
            }
            add = rest.as_bytes()[end] != b'-';
            rest = &rest[end + 1..];
        }
    }
}

impl PlotFormat {
    pub(in crate::formula::parser) fn parse(s: &str, at: Span) -> Result<Self, FormulaError> {
        match s.trim().to_ascii_uppercase().as_str() {
            "INHERIT" => Ok(Self::Inherit),
            "PRICE" => Ok(Self::Price),
            "PERCENT" => Ok(Self::Percent),
            "VOLUME" => Ok(Self::Volume),
            _ => Err(error(
                at,
                "FORMAT expects INHERIT, PRICE, PERCENT or VOLUME",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Presentation metadata shared by OHLC and marker plots. Numeric options reference columns so
/// parameter specialization can change their values.
pub struct PlotOptions {
    /// Plot title used by legends and inspection tools.
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional operand index specifying the final positive number of bars to show.
    pub show_last: Option<usize>,
    /// Permit host-side editing of the presentation.
    pub editable: bool,
    /// Requested display surfaces.
    pub display: PlotDisplay,
    /// Requested number formatting for readouts.
    pub format: PlotFormat,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional column specifying a precision of zero through sixteen decimal places.
    pub precision: Option<usize>,
    /// Draw in the main price pane even if the formula has a separate pane.
    pub force_overlay: bool,
}

/// Bind before compiling expressions. Retain evaluation order, including
/// calls that change a record or collection in a named argument.
pub(super) fn plot_args<'a>(
    name: &str,
    signature: &'static [&'static str],
    args: &'a [Expr],
    required: usize,
    at: Span,
) -> Result<Vec<(usize, &'static str, &'a Expr)>, FormulaError> {
    debug_assert!(signature.len() <= 16);
    let mut bound = Vec::with_capacity(args.len().min(signature.len()));
    let mut seen = 0u16;
    let mut named = false;
    for (i, arg) in args.iter().enumerate() {
        let (slot, value) = match arg {
            Expr::Named {
                name: key,
                value,
                span,
            } => {
                named = true;
                let slot = signature
                    .iter()
                    .position(|&p| p == key)
                    .ok_or_else(|| error(*span, format!("Unknown {name} parameter '{key}'")))?;
                (slot, value.as_ref())
            }
            _ if named => {
                return Err(error(
                    arg.span(),
                    "Positional arguments must precede named arguments",
                ))
            }
            _ if i >= signature.len() => {
                return Err(error(arg.span(), format!("Too many {name} arguments")))
            }
            _ => (i, arg),
        };
        let key = signature[slot];
        if seen & (1 << slot) != 0 {
            return Err(error(
                arg.span(),
                format!("Duplicate {name} argument '{key}'"),
            ));
        }
        seen |= 1 << slot;

        bound.push((slot, key, value));
    }
    if seen & ((1 << required) - 1) != (1 << required) - 1 {
        let keys = signature[..required].join(", ").to_ascii_lowercase();
        return Err(error(at, format!("{name} requires {keys}")));
    }
    Ok(bound)
}

impl Compiler<'_> {
    pub(super) fn plot_integer(
        &mut self,
        value: &Expr,
        key: &str,
        min: i32,
        max: i32,
    ) -> Result<usize, FormulaError> {
        let at = value.span();
        let r = self.scalar_expr(value)?;
        let n = self
            .const_value(r)
            .filter(|n| self.scalars.get(r) == Scalar::Int && (min as f64..=max as f64).contains(n))
            .ok_or_else(|| {
                error(
                    at,
                    format!("{key} expects a constant INT or INPUT in {min}..{max}"),
                )
            })?;
        if self.scalars.qualifier(r) != Qualifier::Const {
            return Ok(self.event_column(r, false, at));
        }
        let id = self.objects.plan.columns.len();
        self.objects.plan.columns.push(ObjectColumn::Literal(n));
        Ok(id)
    }

    pub(super) fn input_option(
        &mut self,
        value: &Expr,
        key: &str,
        binding: &mut Option<Span>,
    ) -> Result<(Scalar, f64), FormulaError> {
        let r = self.scalar_expr(value)?;
        let q = self.scalars.qualifier(r);
        let n = self
            .const_value(r)
            .filter(|n| q <= Qualifier::Input && n.is_finite())
            .ok_or_else(|| {
                error(
                    value.span(),
                    format!("{key} expects a constant or INPUT value"),
                )
            })?;
        if q == Qualifier::Input {
            *binding = Some(value.span());
        }
        Ok((self.scalars.get(r), n))
    }

    pub(super) fn input_text(
        &mut self,
        value: &Expr,
        key: &str,
        binding: &mut Option<Span>,
    ) -> Result<String, FormulaError> {
        let (kind, n) = self.input_option(value, key, binding)?;
        if kind == Scalar::Text {
            if let Some(text) = self.scalars.literal_text(n) {
                return Ok(text.to_owned());
            }
        }
        Err(error(
            value.span(),
            format!("{key} expects a constant or INPUT STRING"),
        ))
    }

    pub(super) fn input_bool(
        &mut self,
        value: &Expr,
        key: &str,
        binding: &mut Option<Span>,
    ) -> Result<bool, FormulaError> {
        let (kind, n) = self.input_option(value, key, binding)?;
        if kind != Scalar::Bool {
            return Err(error(
                value.span(),
                format!("{key} expects a constant or INPUT BOOL"),
            ));
        }
        Ok(n != 0.)
    }

    pub(super) fn input_display(
        &mut self,
        value: &Expr,
        simple: bool,
        binding: &mut Option<Span>,
    ) -> Result<PlotDisplay, FormulaError> {
        let (kind, n) = self.input_option(value, "DISPLAY", binding)?;
        if kind == Scalar::Bool {
            return Ok(PlotDisplay::all(n != 0.));
        }
        if kind == Scalar::Text {
            if let Some(text) = self.scalars.literal_text(n) {
                if !simple
                    || text.trim().eq_ignore_ascii_case("ALL")
                    || text.trim().eq_ignore_ascii_case("NONE")
                {
                    return PlotDisplay::parse(text, value.span());
                }
            }
        }
        Err(error(
            value.span(),
            if simple {
                "DISPLAY expects ALL, NONE or an input BOOL"
            } else {
                "DISPLAY expects a display list or an input BOOL"
            },
        ))
    }

    pub(super) fn plot_text(&mut self, value: &Expr, key: &str) -> Result<String, FormulaError> {
        let r = self.scalar_expr(value)?;
        if self.scalars.get(r) == Scalar::Text && self.scalars.qualifier(r) == Qualifier::Const {
            if let Some(i) = self.const_value(r).filter(|n| n.is_finite()) {
                if let Some(s) = self.scalars.texts().get(i as usize) {
                    return Ok(s.clone());
                }
            }
        }
        Err(error(
            value.span(),
            format!("{key} expects a constant STRING"),
        ))
    }

    pub(super) fn plot_bool(&mut self, value: &Expr, key: &str) -> Result<bool, FormulaError> {
        let r = self.scalar_expr(value)?;
        if self.scalars.get(r) == Scalar::Bool && self.scalars.qualifier(r) == Qualifier::Const {
            if let Some(n) = self.const_value(r) {
                return Ok(n != 0.);
            }
        }
        Err(error(value.span(), format!("{key} expects TRUE or FALSE")))
    }

    pub(super) fn plot_options(
        &mut self,
        name: &str,
        at: Span,
    ) -> Result<PlotOptions, FormulaError> {
        let plan = &self.objects.plan;
        let serial = plan.bar_plots.len() + plan.marker_plots.len() + 1;
        if serial > super::MAX_CHART_COLUMNS {
            return Err(error(at, "Too many formula plots (max 255)"));
        }
        let precision = self
            .header
            .as_ref()
            .and_then(|h| h.precision)
            .map(|digits| {
                let columns = &mut self.objects.plan.columns;
                let index = columns.len();
                columns.push(ObjectColumn::Literal(f64::from(digits)));
                index
            });
        Ok(PlotOptions {
            title: format!("{name} {serial}"),
            editable: true,
            show_last: None,
            display: PlotDisplay::all(true),
            format: self
                .header
                .as_ref()
                .map_or(PlotFormat::Inherit, |h| h.format),
            precision,
            force_overlay: false,
        })
    }

    pub(super) fn bool_column(&self, col: usize) -> bool {
        // Pending columns do not have final output slots until finish_objects.
        if let ObjectColumn::Slot { slot } = self.objects.plan.columns[col] {
            let reg = self
                .objects
                .pending
                .iter()
                .find(|(field, _, _)| *field == col)
                .map(|(_, r, _)| *r)
                .unwrap_or_else(|| self.output_regs[slot]);
            return self.scalars.get(reg) == Scalar::Bool;
        }
        false
    }

    pub(super) fn plot_format(&mut self, value: &Expr) -> Result<PlotFormat, FormulaError> {
        PlotFormat::parse(&self.plot_text(value, "FORMAT")?, value.span())
    }

    pub(super) fn plot_option(
        &mut self,
        plot: &mut PlotOptions,
        key: &str,
        value: &Expr,
    ) -> Result<(), FormulaError> {
        match key {
            "TITLE" => plot.title = self.plot_text(value, key)?,
            "EDITABLE" => plot.editable = self.plot_bool(value, key)?,
            "SHOW_LAST" => plot.show_last = Some(self.plot_integer(value, key, 1, i32::MAX)?),
            "DISPLAY" => {
                plot.display = PlotDisplay::parse(&self.plot_text(value, key)?, value.span())?
            }
            "PRECISION" => plot.precision = Some(self.plot_integer(value, key, 0, 16)?),
            "FORMAT" => plot.format = self.plot_format(value)?,
            "FORCE_OVERLAY" => plot.force_overlay = self.plot_bool(value, key)?,

            _ => unreachable!("common plot option"),
        }
        Ok(())
    }
}
