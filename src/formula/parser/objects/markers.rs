//! Signal plots are sampled series. They have no object IDs, mutation log
//! or garbage collection. Offsets move presentation only.
use super::plots::{plot_args, PlotOptions};
use super::{error, Compiler, Expr, FormulaError, Scalar, Span};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
/// Interpretation of the series supplied to a sampled marker plot.
pub enum MarkerKind {
    /// Place a predefined symbol on qualifying samples.
    Shape,
    /// Draw a single Unicode character at each qualifying sample.
    Char,
    /// Draw arrows from a signed numeric series with separate positive and negative paints.
    Arrow,
}

macro_rules! plot_choices {
    ($name:ident { $($variant:ident),+ }) => {
        #[derive(Debug,Clone,Copy,PartialEq,Serialize,Deserialize)]
        #[serde(rename_all="lowercase")]
        /// Named choice used by a marker plot. Shapes select the glyph, locations select its
        /// anchor and sizes are relative to the host's default scale.
        pub enum $name {
            $(
                /// Select this option by its case-insensitive name. JSON uses lowercase.
                $variant
            ),+
        }
        impl $name {
            fn parse(s:&str, key:&str, at:Span)->Result<Self,FormulaError>{
                $(if s.eq_ignore_ascii_case(stringify!($variant)) {return Ok(Self::$variant);})+
                Err(error(at,format!("Unknown {key} '{s}'")))
            }
        }
    }
}
plot_choices!(MarkerShape {
    XCross,
    Cross,
    Circle,
    TriangleUp,
    TriangleDown,
    Flag,
    ArrowUp,
    ArrowDown,
    LabelUp,
    LabelDown,
    Square,
    Diamond
});
plot_choices!(MarkerLocation {
    AboveBar,
    BelowBar,
    Top,
    Bottom,
    Absolute
});
plot_choices!(MarkerSize {
    Auto,
    Tiny,
    Small,
    Normal,
    Large,
    Huge
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// A shape, character or signed arrow sampled from each bar. All numeric references address the
/// drawing plan's operand columns.
pub struct MarkerPlot {
    #[serde(flatten)]
    /// Common plot visibility and formatting options.
    pub options: PlotOptions,
    /// Interpretation of the sampled series.
    pub kind: MarkerKind,
    /// Column providing the trigger, absolute price or signed arrow magnitude.
    pub series: usize,
    /// Whether the source expression has Boolean type. Arrow plots require a numeric series.
    pub boolean: bool,
    /// Predefined symbol used for shape markers.
    pub shape: MarkerShape,
    /// Character for a character plot. An empty string draws no glyph.
    pub glyph: String,
    /// Placement relative to the candle or pane. Absolute placement takes the vertical coordinate
    /// from the series.
    pub location: MarkerLocation,
    /// Relative glyph size. Auto lets the host determine the size.
    pub size: MarkerSize,
    /// Constant annotation attached to a shape or character.
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Color operand for the marker or the upward arrow.
    pub color: Option<usize>,
    // Text color or the down arrow's color.
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Color operand for annotation text or the downward arrow.
    pub second_color: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Column containing a signed display shift in bars. It does not move the sampled data.
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional column giving the minimum positive arrow height in pixels.
    pub min_height: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional column giving the maximum positive arrow height in pixels.
    pub max_height: Option<usize>,
}

const SHAPE: &[&str] = &[
    "SERIES",
    "TITLE",
    "STYLE",
    "LOCATION",
    "COLOR",
    "OFFSET",
    "TEXT",
    "TEXTCOLOR",
    "EDITABLE",
    "SIZE",
    "SHOW_LAST",
    "DISPLAY",
    "FORMAT",
    "PRECISION",
    "FORCE_OVERLAY",
];
const CHAR: &[&str] = &[
    "SERIES",
    "TITLE",
    "CHAR",
    "LOCATION",
    "COLOR",
    "OFFSET",
    "TEXT",
    "TEXTCOLOR",
    "EDITABLE",
    "SIZE",
    "SHOW_LAST",
    "DISPLAY",
    "FORMAT",
    "PRECISION",
    "FORCE_OVERLAY",
];
const ARROW: &[&str] = &[
    "SERIES",
    "TITLE",
    "COLORUP",
    "COLORDOWN",
    "OFFSET",
    "MINHEIGHT",
    "MAXHEIGHT",
    "EDITABLE",
    "SHOW_LAST",
    "DISPLAY",
    "FORMAT",
    "PRECISION",
    "FORCE_OVERLAY",
];

impl Compiler<'_> {
    pub(in super::super) fn marker_plot(
        &mut self,
        name: &str,
        args: &[Expr],
        at: Span,
    ) -> Result<(), FormulaError> {
        let (signature, kind) = match name {
            "PLOTSHAPE" => (SHAPE, MarkerKind::Shape),
            "PLOTCHAR" => (CHAR, MarkerKind::Char),
            "PLOTARROW" => (ARROW, MarkerKind::Arrow),
            _ => unreachable!("marker directive"),
        };
        let mut plot = MarkerPlot {
            options: self.plot_options(name, at)?,
            kind,
            series: 0,
            boolean: false,
            shape: MarkerShape::XCross,
            glyph: "★".into(),
            location: MarkerLocation::AboveBar,
            size: MarkerSize::Auto,
            text: String::new(),
            color: None,
            second_color: None,
            offset: None,
            min_height: None,
            max_height: None,
        };
        for (_, key, value) in plot_args(name, signature, args, 1, at)? {
            match key {
                "SERIES" => {
                    plot.series = self.object_column(value, false)?;
                    plot.boolean = self.bool_column(plot.series);
                    if plot.boolean && kind == MarkerKind::Arrow {
                        return Err(error(
                            value.span(),
                            "PLOTARROW expects a signed numeric series",
                        ));
                    }
                }
                "STYLE" => {
                    plot.shape =
                        MarkerShape::parse(&self.plot_text(value, key)?, key, value.span())?
                }
                "CHAR" => {
                    plot.glyph = self.plot_text(value, key)?;
                    if plot.glyph.chars().count() > 1 || plot.glyph.contains(['\r', '\n']) {
                        return Err(error(
                            value.span(),
                            "CHAR expects a single Unicode character or an empty string",
                        ));
                    }
                }
                "LOCATION" => {
                    plot.location =
                        MarkerLocation::parse(&self.plot_text(value, key)?, key, value.span())?
                }
                "SIZE" => {
                    plot.size = MarkerSize::parse(&self.plot_text(value, key)?, key, value.span())?
                }
                "TEXT" => plot.text = self.plot_text(value, key)?,
                "COLOR" | "COLORUP" => {
                    plot.color = self.object_symbol(Some(value), Scalar::Color)?
                }
                "TEXTCOLOR" | "COLORDOWN" => {
                    plot.second_color = self.object_symbol(Some(value), Scalar::Color)?
                }
                "OFFSET" => {
                    plot.offset = Some(self.plot_integer(value, key, i32::MIN, i32::MAX)?)
                }
                "MINHEIGHT" => {
                    plot.min_height = Some(self.plot_integer(value, key, 1, i32::MAX)?)
                }
                "MAXHEIGHT" => {
                    plot.max_height = Some(self.plot_integer(value, key, 1, i32::MAX)?)
                }
                _ => self.plot_option(&mut plot.options, key, value)?,
            }
        }
        self.objects.plan.marker_plots.push(plot);
        Ok(())
    }
}
