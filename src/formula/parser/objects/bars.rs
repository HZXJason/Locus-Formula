//! Bar plots are aligned views of SSA columns. They have no object IDs and
//! never overwrite market OHLC, even if displayed in the main pane.
use super::plots::{plot_args, PlotOptions};
use super::{error, Compiler, Expr, FormulaError, Scalar, Span};
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Host rendering convention for one synthetic OHLC series.
pub enum BarPlotKind {
    /// Candlestick body, wicks and optional outline.
    Candle,
    /// OHLC bar with opening and closing ticks.
    Bar,
}

/// Prices, style colors, show_last and precision index ObjectPlan.columns.
/// A literal is stored inline in the column table. Inputs must still use
/// runtime slots so the default metadata remains valid after specialization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BarPlot {
    /// Which OHLC representation the host should draw.
    pub kind: BarPlotKind,
    #[serde(flatten)]
    /// Display surfaces, precision and other presentation hints.
    pub options: PlotOptions,
    /// Four operand indices in open, high, low, close order.
    pub prices: [usize; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional body or bar color column.
    pub color: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional wick color column for candlesticks.
    pub wick_color: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional outline color column for candlesticks.
    pub border_color: Option<usize>,
}
const CANDLE: &[&str] = &[
    "OPEN",
    "HIGH",
    "LOW",
    "CLOSE",
    "TITLE",
    "COLOR",
    "WICKCOLOR",
    "EDITABLE",
    "SHOW_LAST",
    "BORDERCOLOR",
    "DISPLAY",
    "FORMAT",
    "PRECISION",
    "FORCE_OVERLAY",
];
const BAR: &[&str] = &[
    "OPEN",
    "HIGH",
    "LOW",
    "CLOSE",
    "TITLE",
    "COLOR",
    "EDITABLE",
    "SHOW_LAST",
    "DISPLAY",
    "FORMAT",
    "PRECISION",
    "FORCE_OVERLAY",
];

impl Compiler<'_> {
    pub(in super::super) fn bar_plot(
        &mut self,
        candles: bool,
        args: &[Expr],
        at: Span,
    ) -> Result<(), FormulaError> {
        let (name, signature, kind) = if candles {
            ("PLOTCANDLE", CANDLE, BarPlotKind::Candle)
        } else {
            ("PLOTBAR", BAR, BarPlotKind::Bar)
        };

        let mut plot = BarPlot {
            kind,
            options: self.plot_options(name, at)?,
            prices: [0; 4],
            color: None,
            wick_color: None,
            border_color: None,
        };
        for (slot, key, value) in plot_args(name, signature, args, 4, at)? {
            match key {
                "OPEN" | "HIGH" | "LOW" | "CLOSE" => {
                    let col = self.object_column(value, false)?;
                    if self.bool_column(col) {
                        return Err(error(
                            value.span(),
                            format!("{key} expects a numeric price"),
                        ));
                    }
                    plot.prices[slot] = col;
                }
                "COLOR" | "WICKCOLOR" | "BORDERCOLOR" => {
                    let field = self.object_symbol(Some(value), Scalar::Color)?;
                    match key {
                        "WICKCOLOR" => plot.wick_color = field,
                        "BORDERCOLOR" => plot.border_color = field,
                        _ => plot.color = field,
                    }
                }

                _ => self.plot_option(&mut plot.options, key, value)?,
            }
        }
        self.objects.plan.bar_plots.push(plot);
        Ok(())
    }
}
