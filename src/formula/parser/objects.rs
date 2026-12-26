//! Typed drawing collections. Predicates and coordinates are ordinary SSA
//! values. Queries and repeated edits use native state alongside the chart.
//! A column denotes an event input, never an extra expression interpreter.
use super::{
    eval_const_number, paint::valid_paint, try_extract_color, try_extract_marker_position,
    BarField, BinaryOp, Binding, Compiler, Expr, FormulaError, IndicatorOutputSchema,
    IndicatorPaint, IndicatorPlotType, IrOp, Reg, Scalar, Span, MAX_FORMULA_OUTPUTS,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

mod bands;
mod bars;
mod enumeration;
mod extension;
mod fills;
pub(crate) mod handles;
pub use extension::Extension;
pub(crate) mod styles;
pub use styles::Typography;
use styles::{stroke, Style};
mod label_layout;
mod levels;
pub use label_layout::LabelLayout;
mod markers;
mod owners;
mod plots;
mod points;
pub(super) mod port;
mod repeated;
mod series;
mod tables;
pub use bars::{BarPlot, BarPlotKind};
pub use markers::{MarkerKind, MarkerLocation, MarkerPlot, MarkerShape, MarkerSize};
pub(super) use owners::Owners;
pub use plots::{PlotDisplay, PlotFormat, PlotOptions};
pub use repeated::DrawingRegion;
pub(crate) use tables::MAX_TABLE_CELLS;
pub use tables::{TableAction, TableEdit, TableField};
pub(crate) mod queries;

pub(crate) const MAX_POOLS: usize = u32::BITS as usize;
pub(crate) const MAX_PER_KIND: usize = 500;
pub(crate) const MAX_POLYLINES: usize = 100;
const MAX_INLINE_PATH_POINTS: usize = 32;
pub(crate) const MAX_PATH_POINTS: usize = 10_000;
pub(crate) const MAX_PATH_VERTICES: usize = 100_000;
// Up to three f64 values per vertex, including commas and JSON brackets.
pub(crate) const MAX_PATH_BYTES: usize = 80 * MAX_PATH_POINTS;
pub(crate) const MAX_TABLES: usize = 9;
const MAX_OBJECTS: usize = 4 * MAX_PER_KIND + MAX_POLYLINES + MAX_TABLES;
// Ordinary commands and paths share the same bounded wide point.
pub(crate) const MAX_CHART_COLUMNS: usize = MAX_FORMULA_OUTPUTS;
// Command indices are also carried in LFE1 loop events. Do not impose a
// second, smaller command limit on programs that fit the instruction budget.
pub(crate) const MAX_COMMANDS: usize = super::MAX_FORMULA_OPS;
const _: () = assert!(MAX_COMMANDS <= u32::MAX as usize);
const LEGACY_ID_STRIDE: u32 = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
/// Static geometry and paint defaults for every object in a drawing pool. Per-event operands can
/// override individual properties.
pub enum ObjectStyle {
    /// A screen-anchored grid. All table pools together reserve up to 100,000 cell addresses.
    Table {
        /// Maximum columns per table. An instance may request fewer at creation.
        columns: usize,
        /// Maximum rows reserved per table.
        rows: usize,
        /// Lowercase vertical and horizontal anchor joined by an underscore, e.g. `top_right`.
        position: String,
        /// Background paint for the whole grid.
        fill: String,
        /// Paint for the outside frame.
        frame: String,
        #[serde(rename = "frameWidth")]
        /// Outside frame width in pixels, from 0 through 12.
        frame_width: u8,
        /// Paint for the internal cell dividers.
        border: String,
        #[serde(rename = "borderWidth")]
        /// Divider width in pixels, from 0 through 12.
        border_width: u8,
    },
    /// A sequence of vertices, optionally filled or closed by a path command.
    Polyline {
        /// Paint for the interior of the path.
        fill: String,
        /// Default path stroke width in pixels, from 1 through 6.
        width: u8,
        /// Draw dashes when no more specific stroke code is set.
        dashed: bool,
    },
    /// A filled region following two live line handles.
    Linefill {
        /// Pool index used to resolve the first line key by default.
        first: usize,
        /// Pool index used to resolve the second line key by default.
        second: usize,
        /// Candidate line pools for each endpoint when either can vary.
        #[serde(
            default,
            rename = "lineOwners",
            skip_serializing_if = "Option::is_none"
        )]
        line_owners: Option<[u32; 2]>,
    },
    /// A segment between two vertices, optionally extended by the host.
    Line {
        /// Default line width in pixels, from 1 through 6.
        width: u8,
        /// Use a dashed segment when the stroke code is absent.
        dashed: bool,
    },
    /// A rectangle with optional annotation and independently colored border.
    Box {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Initial text inside the rectangle.
        text: Option<String>,
        #[serde(default, rename = "textColor", skip_serializing_if = "Option::is_none")]
        /// Default foreground paint for the annotation.
        text_color: Option<String>,
        /// Paint for the interior of the rectangle.
        fill: String,
        /// Border width in pixels, from 1 through 6.
        width: u8,
        /// Use a dashed rectangle outline.
        dashed: bool,
    },
    /// A text or symbol annotation on a single vertex.
    Label {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Optional hover text supplied by the formula.
        tooltip: Option<String>,
        /// Initial label text, up to 64 characters. A shape can stand alone.
        text: String,
        /// Place the annotation above its anchor when true and below it when false.
        above: bool,
        #[serde(
            default,
            rename = "labelStyle",
            skip_serializing_if = "Option::is_none"
        )]
        /// Shape code in order 0–20. The sequence is none, X cross, cross, up triangle, down
        /// triangle, flag, circle, up arrow, down arrow, up label, down label, left label, right
        /// label, lower left label, lower right label, upper left label, upper right label,
        /// centered label, square, diamond, outlined text.
        label_style: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Vertical placement code. Zero means price, one above the bar, two below it.
        yloc: Option<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
/// Bounded collection of one drawing kind. Inserting a new key at capacity evicts the oldest
/// object. Replacing an existing key preserves its order.
pub struct ObjectPool {
    /// Identifier of the collection in the compiled plan.
    pub name: String,
    /// Slots reserved by this pool. Across pools the limit is 100 polylines, 9 tables and 500 of
    /// each other kind.
    pub capacity: usize,
    #[serde(
        default,
        rename = "autoIds",
        skip_serializing_if = "std::ops::Not::not"
    )]
    /// Whether constructors issue their own keys. Automatic objects may retain missing
    /// coordinates.
    pub auto_ids: bool,
    /// Index-mode pools share an event column containing the actual Rust
    /// bar index. It can differ from the local row of a cropped chart.
    #[serde(default, rename = "indexBase", skip_serializing_if = "Option::is_none")]
    pub index_base: Option<usize>,
    /// Accept any exact UTC millisecond value. Only the chart projects it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timestamp: bool,
    /// Absolute BAR_INDEX shared by pools whose objects can switch XLOC.
    #[serde(
        default,
        rename = "switchBase",
        skip_serializing_if = "Option::is_none"
    )]
    pub switch_base: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Default direction for extending lines or boxes beyond their anchors.
    pub extend: Option<Extension>,
    #[serde(
        default,
        rename = "strokeStyle",
        skip_serializing_if = "Option::is_none"
    )]
    /// Stroke code ordered as solid, dotted, dashed, left arrow, right arrow and both arrows. A
    /// box supports only the first three. Solid and dashed defaults may use just the dashed flag.
    pub stroke_style: Option<u8>,
    #[serde(default, skip_serializing_if = "Typography::is_empty")]
    /// Resolved default text style. Command operands override each field independently.
    pub typography: Typography,
    /// Primary paint, such as a line stroke, box border or table text color.
    pub color: String,
    #[serde(flatten)]
    /// Shape-specific defaults shared by this pool.
    pub style: ObjectStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Implicit source for a drawing operand that needs no output slot.
pub enum ObjectInput {
    /// Opening time of the current point in UTC Unix milliseconds.
    Time,
    /// An undefined operand, decoded as NaN.
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
/// How to read one event operand. Slots index the complete indicator point, including hidden
/// drawing columns. Commands refer to positions in the plan's column list.
pub enum ObjectColumn {
    /// Read an ordinary numeric output or the slot carrying an auxiliary payload.
    Slot {
        /// Zero-based position in the indicator point.
        slot: usize,
    },
    // Must precede Flag in this untagged union. base is an absolute
    // BAR_INDEX output slot, independent of the local chart buffer.
    /// Reconstruct an automatic object key as `bar_index * stride + ordinal`. An unset event bit
    /// yields NaN.
    Issued {
        /// Output slot containing a packed 32-bit event mask.
        flags: usize,
        /// Zero-based bit position in the mask, counted from the least significant bit.
        bit: u8,
        /// Output slot carrying the absolute bar index.
        base: usize,
        /// Constructor number within the bar's key range.
        ordinal: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Number of keys reserved per bar. Older plans omit the field and use 64.
        stride: Option<u32>,
    },
    /// Decode one condition as zero or one. An unavailable mask or invalid bit yields NaN.
    Flag {
        /// Output slot containing a packed 32-bit event mask.
        flags: usize,
        /// Zero-based bit position in the mask, counted from the least significant bit.
        bit: u8,
    },
    /// Use a built-in point attribute or a missing value.
    Input(ObjectInput),
    /// A constant numeric operand shared by all events.
    Literal(f64),
}

impl ObjectColumn {
    /// Decode a drawing operand directly from a native stream or history point.
    pub fn value(self, point: &crate::series::IndicatorPoint) -> f64 {
        match self {
            Self::Input(ObjectInput::Time) => point.time as f64,
            Self::Input(ObjectInput::Missing) => f64::NAN,
            Self::Literal(value) => value,
            Self::Slot { slot } => point.value_at(slot).unwrap_or(f64::NAN),
            Self::Issued {
                flags,
                bit,
                base,
                ordinal,
                stride,
            } => {
                if (Self::Flag { flags, bit }).value(point) != 1. {
                    return f64::NAN;
                }
                point.value_at(base).unwrap_or(f64::NAN)
                    * f64::from(stride.unwrap_or(LEGACY_ID_STRIDE))
                    + f64::from(ordinal)
            }
            Self::Flag { flags, bit } => point
                .value_at(flags)
                .filter(|v| bit < 32 && v.is_finite())
                .map_or(f64::NAN, |v| f64::from((v as u32 >> bit) & 1)),
        }
    }
}

/// A drawing operation evaluated for one event. Operand indices address
/// `ObjectPlan.columns`. A table edit indexes `ObjectPlan.table_edits`, and
/// the path limit is a count of vertices. Missing edits leave properties unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum ObjectAction {
    /// Construct a table, optionally reducing the dimensions reserved by its pool.
    Panel {
        /// Column holding the new table's integer key.
        key: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Optional column for the actual column count, from one through the reserved maximum.
        columns: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Optional column for the actual row count, from one through the reserved maximum.
        rows: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Optional index of the initial style edit in the table-edit list.
        edit: Option<usize>,
    },
    /// Apply an edit to an existing table.
    Grid {
        /// Column selecting the live table by key.
        key: usize,
        /// Index into the plan's table edits.
        edit: usize,
    },
    /// Short paths alternate X and price columns. Packed paths store the
    /// active prefix in one immutable event column (x/y or index/time/y).
    Path {
        /// Column holding the polyline key.
        key: usize,
        /// First coordinate column for inline paths, or one string column containing the packed
        /// coordinates.
        points: usize,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        /// When true, decode a flat JSON array of coordinate pairs or index/time/price triples
        /// from the event.
        packed: bool,
        /// Column giving the number of active vertices.
        count: usize,
        /// Compile-time vertex ceiling. The runtime also caps a path at 10,000 vertices.
        limit: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Boolean operand column requesting smooth interpolation.
        curved: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Boolean operand column requesting a closing edge from the last point to the first.
        closed: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Optional column specifying a stroke width of 1–6 pixels.
        width: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Boolean operand column selecting a dashed path.
        dashed: Option<usize>,
    },
    /// Link two existing lines. The scene discards the fill if either line disappears.
    Link {
        /// Column holding the new fill's integer key.
        key: usize,
        /// Column holding the first line's key.
        first: usize,
        /// Column holding the second line's key.
        second: usize,
    },
    /// Create or replace a label, box or line using pool defaults.
    Put {
        /// Column containing the destination object key.
        key: usize,
        /// Column specifying the first x coordinate as an absolute bar index or UTC milliseconds,
        /// according to the active axis.
        time: usize,
        /// Column containing the first unscaled price.
        price: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Optional column specifying the line or border width in pixels, from 1 through 6.
        width: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Column selecting extension mode using the numeric codes of `Extension`.
        extend: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        /// Optional pair of columns for the second x coordinate and price. Labels have one vertex.
        end: Option<[usize; 2]>,
    },
    /// Patch an existing object without changing its creation order. A failed coordinate or style
    /// validation discards the candidate edit.
    Set {
        /// Column containing the key of the existing object.
        key: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Column with a replacement horizontal coordinate on the selected axis.
        x1: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Column with the replacement anchor or first endpoint price.
        y1: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Column with a replacement horizontal coordinate on the selected axis.
        x2: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Column with the replacement second endpoint price.
        y2: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Column with the replacement width in pixels, from 1 through 6.
        width: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Boolean column replacing the dash setting and clearing an explicit stroke code.
        dashed: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Boolean column requesting placement above the anchor.
        above: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Column selecting extension mode using the numeric codes of `Extension`.
        extend: Option<usize>,
    },
    /// Duplicate a live object into another key in the same pool.
    Copy {
        /// Column containing the source key.
        key: usize,
        /// Column containing the destination key. Copying onto the same key has no effect.
        target: usize,
    },
    /// Remove one object if the key is still live.
    Delete {
        /// Column containing the object key to remove.
        key: usize,
    },
    /// Empty the command's pool and invalidate references to its objects.
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
/// Operation plus condition and style operands. Omitted properties use pool defaults on creation
/// and preserve prior values on edits. Explicit missing colors resolve to transparent.
pub struct ObjectCommand {
    /// Zero-based pool index for the command. A reference edit can resolve its owner dynamically.
    pub pool: usize,
    /// Bit set of possible automatic pools for a reference-based edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owners: Option<u32>,
    /// Condition column. A finite nonzero value activates an ordinary command. Repeated commands
    /// replay accepted events directly.
    pub when: usize,
    // Omitted styles inherit the pool on PUT and retain the object on SET.
    // An explicit NA in a color column means transparent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Column for replacement text, read from a literal dictionary or dynamic payload.
    pub text: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Column supplying hover text.
    pub tooltip: Option<usize>,
    #[serde(
        default,
        rename = "forceOverlay",
        skip_serializing_if = "Option::is_none"
    )]
    /// Request projection onto the main price pane, independent of the host's default pane.
    pub force_overlay: Option<bool>,
    #[serde(default, rename = "textColor", skip_serializing_if = "Option::is_none")]
    /// Color operand column for label or box text.
    pub text_color: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Primary color operand column, used for strokes, labels and linked fills.
    pub color: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Column supplying an interior fill color.
    pub fill: Option<usize>,
    #[serde(default, rename = "styleCode", skip_serializing_if = "Option::is_none")]
    /// Operand column for a label shape or line/border stroke code, selected by pool kind.
    pub style_code: Option<usize>,
    #[serde(default, rename = "ylocCode", skip_serializing_if = "Option::is_none")]
    /// Column selecting price (0), above-bar (1) or below-bar (2) placement.
    pub yloc_code: Option<usize>,
    #[serde(default, rename = "xlocCode", skip_serializing_if = "Option::is_none")]
    /// Column selecting absolute bar index (0) or Unix milliseconds (1). A switch requires
    /// replacement x coordinates.
    pub xloc_code: Option<usize>,
    #[serde(default, skip_serializing_if = "Typography::is_empty")]
    /// Column indices for style overrides. Each referenced value uses the corresponding pool style
    /// encoding.
    pub typography: Typography,
    #[serde(flatten)]
    /// The operation executed when this command fires.
    pub action: ObjectAction,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
/// Immutable drawing schema shared by all runs of a compiled formula. Use the full point stream
/// with this plan, since the numeric SDK filters out auxiliary columns.
pub struct ObjectPlan {
    #[serde(
        default,
        rename = "labelLayout",
        skip_serializing_if = "Option::is_none"
    )]
    /// Optional instance-level hints for label placement and sizing.
    pub label_layout: Option<LabelLayout>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Ordered command ranges driven by sparse loop events.
    pub repeats: Vec<DrawingRegion>,
    /// Declarations of the object pools in index order. At most 32 pools fit in an owner mask.
    pub pools: Vec<ObjectPool>,
    /// Ordered drawing operations. A repeated range may emit multiple operations for one bar.
    pub commands: Vec<ObjectCommand>,
    /// Shared operands used by commands, plots and layout hints.
    pub columns: Vec<ObjectColumn>,
    #[serde(default, rename = "tableEdits", skip_serializing_if = "Vec::is_empty")]
    /// Table operations indexed by panel and grid commands.
    pub table_edits: Vec<TableEdit>,
    #[serde(default, rename = "barPlots", skip_serializing_if = "Vec::is_empty")]
    /// Sampled OHLC plots independent of the input candles and live object pools.
    pub bar_plots: Vec<BarPlot>,
    #[serde(default, rename = "markerPlots", skip_serializing_if = "Vec::is_empty")]
    /// Sampled marker definitions independent of object lifetimes.
    pub marker_plots: Vec<MarkerPlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Dictionary indexed by nonnegative text operands. A negative string slot can carry a
    /// point-local payload.
    pub texts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Dictionary indexed by nonnegative color operands. Negative integers from −2³² through −1
    /// encode RGBA as `-1 - value`.
    pub colors: Vec<String>,
}
impl ObjectPlan {
    /// Whether there are no commands, sampled plots or event columns to process.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
            && self.bar_plots.is_empty()
            && self.marker_plots.is_empty()
            && self.columns.is_empty()
    }
}

#[derive(Default)]
pub(super) struct Builder {
    plan: ObjectPlan,
    band_colors: bool,
    path_points: usize,
    pools: HashMap<String, usize>,
    // Reuse only stable source names. Register equality can change after
    // INPUT specialization, while column identity must not.
    names: HashMap<String, usize>,
    symbols: HashMap<String, usize>,
    only_conditions: HashSet<usize>,
    pending: Vec<(usize, Reg, Span)>,
    tracked: HashMap<usize, Reg>,
    synced_fills: HashMap<usize, [super::lists::ListRef; 2]>,
    event_regs: HashMap<usize, Reg>,
    handle_fields: HashMap<Reg, usize>,
    issued: HashMap<usize, u32>,
    id_stride: Option<Reg>,
    constructors: Vec<(Reg, Reg, u32)>,
    repeated_ids: bool,
    enumerations: Vec<(Owners, Reg)>,
    fields: Vec<Vec<usize>>,
    repeated_columns: HashSet<usize>,
    accepted: Vec<(usize, Reg, Span)>,
}

fn error(at: Span, message: impl Into<String>) -> FormulaError {
    FormulaError::new(message, at.line, at.col)
}

pub(super) fn command_arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "CLEAROBJ" => (2, 2),
        "DELOBJ" => (2, 3),
        "COPYOBJ" => (4, 4),
        "SETOBJ" => (3, 21),
        "PUTLABEL" => (5, 17),
        "PUTBOX" => (7, 20),
        "PUTLINE" => (7, 11),
        "PUTOBJ" => (4, 18),
        _ => {
            return tables::arity(name)
                .map(|(min, max)| (min - 1, max))
                .or_else(|| handles::arity(name))
        }
    })
}

fn reference_edit(name: &str, args: &[Expr]) -> bool {
    (name == "DELOBJ" && args.len() == 2)
        || (name == "SETOBJ" && matches!(args.get(2), Some(Expr::Named { .. })))
}

pub(super) fn check_command(name: &str, args: &[Expr], at: Span) -> Result<(), FormulaError> {
    let Some((min, max)) = command_arity(name) else {
        return Err(error(at, format!("Unknown statement '{name}'")));
    };
    if !(min..=max).contains(&args.len()) {
        let expected = if min == max {
            min.to_string()
        } else {
            format!("{min} to {max}")
        };
        return Err(error(at, format!("{name} expects {expected} arguments")));
    }
    let direct = reference_edit(name, args);
    if !direct && tables::arity(name).is_none() && !matches!(args[0], Expr::Ident(..)) {
        return Err(error(args[0].span(), "Expected a named drawing collection"));
    }
    if name == "SETOBJ" {
        let start = if direct { 2 } else { 3 };
        if args.len() == start {
            return Err(error(at, "SETOBJ expects at least one named property"));
        }
        if let Some(arg) = args[start..]
            .iter()
            .find(|a| !matches!(a, Expr::Named { .. }))
        {
            return Err(error(
                arg.span(),
                "SETOBJ expects named properties such as X2 := BAR_TIME",
            ));
        }
    }
    Ok(())
}

// A bare keyword in a pool declaration is static even when a variable has
// the same spelling. Never decode a quoted literal or a dynamic command here.
fn pool_keyword(expr: &Expr) -> Option<String> {
    let mut word = match expr {
        Expr::Ident(id, _) => super::mode::public_name(id),
        Expr::Str(s, _) => s.clone(),
        _ => return None,
    };
    word.make_ascii_uppercase();
    Some(word)
}

fn color(expr: &Expr) -> Result<String, FormulaError> {
    try_extract_color(expr)
        .filter(|v| valid_paint(v))
        .ok_or_else(|| error(expr.span(), "Expected a valid object color literal"))
}

fn integer(expr: &Expr, limit: usize, label: &str) -> Result<usize, FormulaError> {
    eval_const_number(expr)
        .ok()
        .filter(|v| v.fract() == 0. && *v >= 1. && *v <= limit as f64)
        .map(|v| v as usize)
        .ok_or_else(|| {
            error(
                expr.span(),
                format!("{label} must be a constant integer in 1..{limit}"),
            )
        })
}

impl Builder {
    pub(super) fn command_count(&self) -> usize {
        self.plan.commands.len()
    }

    pub(super) fn rebind(&mut self, name: &str, span: Span) -> Result<(), FormulaError> {
        let key = name.to_ascii_uppercase();
        if self.pools.contains_key(&key) {
            return Err(error(
                span,
                format!("Cannot rebind object collection '{name}'"),
            ));
        }
        self.names.remove(&key);
        self.symbols.remove(&key);
        Ok(())
    }

    pub(super) fn is_pool(&self, key: &str) -> bool {
        self.pools.contains_key(key)
    }
}

impl Compiler<'_> {
    pub(super) fn declare_objects(
        &mut self,
        name: String,
        kind: &str,
        args: &[Expr],
        at: Span,
    ) -> Result<(), FormulaError> {
        let key = name.to_ascii_uppercase();
        if self.env.contains_key(&key) || self.objects.is_pool(&key) {
            return Err(error(at, format!("Duplicate object collection '{name}'")));
        }
        let extension::Options {
            args,
            axis,
            style_code,
            yloc,
            typography,
            text,
            text_color,
            tooltip,
            extend,
            auto_ids,
        } = extension::options(kind, args)?;
        if kind == "TABLES" && !auto_ids {
            return Err(error(at, "TABLES requires automatic IDs"));
        }
        if kind == "POLYLINES" && !auto_ids {
            return Err(error(at, "POLYLINES requires automatic IDs"));
        }
        let fill = if kind == "LINEFILLS" {
            if axis != queries::Axis::BarTime || extend.is_some() || !auto_ids {
                return Err(error(
                    at,
                    "LINEFILLS inherits coordinates from automatic lines",
                ));
            }
            Some(self.linefill_style(args, at)?)
        } else {
            None
        };
        if auto_ids {
            self.validate_handle_name(&key, at)?;
        }
        let index_base = if axis == queries::Axis::BarIndex {
            Some(self.index_column(at)?)
        } else {
            None
        };
        let plan = &mut self.objects.plan;
        if plan.pools.len() >= MAX_POOLS {
            return Err(error(at, format!("At most {MAX_POOLS} object collections")));
        }
        let label_style = if kind == "LABELS" { style_code } else { None };
        let mut stroke_style = if kind == "LABELS" { None } else { style_code };
        let (color, style) = match (kind, args.len()) {
            ("LINEFILLS", 3..=4) => (color(args.last().unwrap())?, fill.unwrap()),
            ("LINES", 2..=4) => {
                let (width, dashed) = stroke(&args[2..], Style::Line, &mut stroke_style)?;
                (color(&args[1])?, ObjectStyle::Line { width, dashed })
            }
            ("TABLES", 4..=10) => tables::style(args)?,
            ("POLYLINES", 2..=5) => {
                let (width, dashed) = stroke(
                    args.get(3..).unwrap_or_default(),
                    Style::Line,
                    &mut stroke_style,
                )?;
                let fill = args
                    .get(2)
                    .map(color)
                    .transpose()?
                    .unwrap_or_else(|| "#00000000".into());
                (
                    color(&args[1])?,
                    ObjectStyle::Polyline {
                        fill,
                        width,
                        dashed,
                    },
                )
            }
            ("BOXES", 3..=5) => {
                let (width, dashed) = stroke(&args[3..], Style::Border, &mut stroke_style)?;
                (
                    color(&args[1])?,
                    ObjectStyle::Box {
                        text,
                        text_color,
                        fill: color(&args[2])?,
                        width,
                        dashed,
                    },
                )
            }
            ("LABELS", 3..=4) => {
                let Expr::Str(text, _) = &args[1] else {
                    return Err(error(args[1].span(), "LABELS expects quoted text"));
                };
                if (text.trim().is_empty() && label_style.is_none())
                    || text.chars().count() > 64
                    || text.chars().any(|ch| ch.is_control() && ch != '\n')
                {
                    return Err(error(
                        args[1].span(),
                        "LABELS requires up to 64 printable characters. Empty text requires STYLE",
                    ));
                }
                let above = match args.get(3) {
                    None => true,
                    Some(e) => try_extract_marker_position(e)
                        .ok_or_else(|| error(e.span(), "Use ABOVE or BELOW"))?,
                };
                (
                    color(&args[2])?,
                    ObjectStyle::Label {
                        tooltip,
                        text: text.clone(),
                        above,
                        label_style,
                        yloc,
                    },
                )
            }
            _ => return Err(error(at, format!("Wrong number of arguments for {kind}"))),
        };
        let limit = match kind {
            "POLYLINES" => MAX_POLYLINES,
            "TABLES" => MAX_TABLES,
            _ => MAX_PER_KIND,
        };
        let capacity = integer(&args[0], limit, "Object capacity")?;
        let used: usize = plan
            .pools
            .iter()
            .filter(|p| std::mem::discriminant(&p.style) == std::mem::discriminant(&style))
            .map(|p| p.capacity)
            .sum();
        if used + capacity > limit {
            return Err(error(
                args[0].span(),
                format!("Total {kind} capacity exceeds {limit} objects ({used} reserved)"),
            ));
        }
        if kind == "TABLES" {
            tables::check_capacity(&plan.pools, &style, capacity, at)?;
        }
        self.objects.pools.insert(key, plan.pools.len());
        plan.pools.push(ObjectPool {
            name,
            capacity,
            index_base,
            timestamp: axis == queries::Axis::Timestamp,
            switch_base: None,
            auto_ids,
            extend,
            stroke_style,
            typography,
            color,
            style,
        });
        Ok(())
    }

    fn event_column(&mut self, reg: Reg, gate: bool, span: Span) -> usize {
        // An operand can call a helper that appends columns of its own.
        // Reserve the index only after the expression has been lowered.
        let field = self.objects.plan.columns.len();
        self.objects
            .plan
            .columns
            .push(ObjectColumn::Slot { slot: 0 });
        if gate {
            self.objects.only_conditions.insert(field);
        }
        self.objects.pending.push((field, reg, span));
        if self.request_loops.open.is_some() {
            self.objects.repeated_columns.insert(field);
        }
        field
    }

    fn object_column(&mut self, expr: &Expr, gate: bool) -> Result<usize, FormulaError> {
        if gate {
            if let Some(path) = self.list_guard(expr.span())? {
                let predicate = self.compile_expr(expr)?;
                let active = self.binary_expr(BinaryOp::And, path, predicate, expr.span())?;
                return Ok(self.event_column(active, true, expr.span()));
            }
        } else if let Expr::Number(n, ..) = expr {
            if !n.is_finite() {
                return Err(error(expr.span(), "Object operand must be finite"));
            }
            let field = self.objects.plan.columns.len();
            self.objects.plan.columns.push(ObjectColumn::Literal(*n));
            return Ok(field);
        }
        let mut cache_key = None;
        if let Expr::Ident(name, _) = expr {
            let key = name.to_ascii_uppercase();
            // Captures of the built-in time point at its Bar instruction.
            // A shadowing argument and a lag must retain their own values.
            if !gate
                && key == "BAR_TIME"
                && match self.env.get(&key) {
                    Some(Binding::Series(r)) => {
                        matches!(self.ops[*r as usize], IrOp::Bar(BarField::Time))
                    }
                    None => !self.objects.is_pool(&key),
                    _ => false,
                }
            {
                let field = self.objects.plan.columns.len();
                self.objects
                    .plan
                    .columns
                    .push(ObjectColumn::Input(ObjectInput::Time));
                return Ok(field);
            }
            if let Some(&field) = self.objects.names.get(&key) {
                if !gate {
                    self.objects.only_conditions.remove(&field);
                }
                return Ok(field);
            }
            if self.call_depth == 0 && !self.global_control {
                if let Some(slot) = self
                    .output_key_by_var
                    .get(&key)
                    .and_then(|k| self.outputs.iter().position(|o| o.key == *k))
                {
                    let field = self.objects.plan.columns.len();
                    self.objects.plan.columns.push(ObjectColumn::Slot { slot });
                    self.objects.names.insert(key, field);
                    return Ok(field);
                }
            }
            cache_key = Some(key);
        }
        let reg = self.compile_expr(expr)?;
        // A literal missing coordinate is a valid placeholder on an
        // automatic drawing. Use a wire tag, never a non-JSON f64 or a
        // new price column for every empty constructor argument.
        if !gate && matches!(self.ops[reg as usize], IrOp::Const(v) if v.value().is_nan()) {
            let field = self.objects.plan.columns.len();
            self.objects
                .plan
                .columns
                .push(ObjectColumn::Input(ObjectInput::Missing));
            return Ok(field);
        }
        if !gate && matches!(self.ops[reg as usize], IrOp::Bar(BarField::BarIndex)) {
            if let Some(field) = self
                .objects
                .plan
                .pools
                .iter()
                .find_map(|p| p.index_base.or(p.switch_base))
            {
                return Ok(field);
            }
        }
        let field = self.event_column(reg, gate, expr.span());
        if let Some(key) = cache_key {
            self.objects.names.insert(key, field);
        }
        Ok(field)
    }

    fn object_symbol(
        &mut self,
        expr: Option<&Expr>,
        expected: Scalar,
    ) -> Result<Option<usize>, FormulaError> {
        let Some(expr) = expr else { return Ok(None) };
        let span = expr.span();
        let reg = self.scalar_expr(expr)?;
        let actual = self.scalars.get(reg);
        if actual != expected && actual != Scalar::Missing {
            return Err(error(
                span,
                format!("Drawing expects {}, got {}", expected.name(), actual.name()),
            ));
        }
        let index = self.objects.plan.columns.len();
        // Never specialize the column layout on parameter values.
        if matches!(expr, Expr::Str(..) | Expr::Color(..))
            || (expected == Scalar::Bool
                && self.scalars.qualifier(reg) == super::Qualifier::Const
                && self.const_value(reg).is_some_and(f64::is_finite))
        {
            self.objects.plan.columns.push(ObjectColumn::Literal(
                self.const_value(reg).expect("literal"),
            ));
        } else {
            if let Expr::Ident(name, _) = expr {
                let key = name.to_ascii_uppercase();
                if let Some(&field) = self.objects.symbols.get(&key) {
                    return Ok(Some(field));
                }
                self.objects.symbols.insert(key, index);
            }
            self.objects
                .plan
                .columns
                .push(ObjectColumn::Slot { slot: 0 });
            self.objects.pending.push((index, reg, span));
            if self.request_loops.open.is_some() {
                self.objects.repeated_columns.insert(index);
            }
        }
        Ok(Some(index))
    }

    fn object_key(&mut self, expr: &Expr) -> Result<usize, FormulaError> {
        if let Ok(id) = eval_const_number(expr) {
            if id.fract() != 0. || id.abs() > super::scalars::MAX_EXACT_INT {
                return Err(error(expr.span(), "Object key must be an exact integer"));
            }
        }
        self.object_column(expr, false)
    }

    fn index_column(&mut self, span: Span) -> Result<usize, FormulaError> {
        if let Some(field) = self
            .objects
            .plan
            .pools
            .iter()
            .find_map(|p| p.index_base.or(p.switch_base))
        {
            return Ok(field);
        }
        let first = self.ops.len();
        let index = self.emit(IrOp::Bar(BarField::BarIndex), span)?;
        self.request_loops.record(&self.ops, first, &[], span)?;
        let field = self.event_column(index, false, span);
        self.objects.repeated_columns.remove(&field);
        Ok(field)
    }

    fn xloc_column(&mut self, pool: usize, expr: &Expr) -> Result<usize, FormulaError> {
        let code = self.style_column(Style::Horizontal, expr)?;
        let base = self.index_column(expr.span())?;
        self.objects.plan.pools[pool].switch_base = Some(base);
        Ok(code)
    }

    fn patch_object(
        &mut self,
        owners: Owners,
        when: usize,
        key: usize,
        properties: &[Expr],
        at: Span,
    ) -> Result<(), FormulaError> {
        let pool = owners.first();
        let label = matches!(
            self.objects.plan.pools[pool].style,
            ObjectStyle::Label { .. }
        );
        let area = matches!(self.objects.plan.pools[pool].style, ObjectStyle::Box { .. });
        let (mut x1, mut y1, mut x2, mut y2) = (None, None, None, None);
        let (mut color, mut fill, mut text, mut text_color) = (None, None, None, None);
        let (mut width, mut dashed, mut above) = (None, None, None);
        let mut extend = None;
        let mut style_code = None;
        let mut yloc_code = None;
        let mut xloc_code = None;
        let mut points = [None, None];
        let mut typography = Typography::default();
        let mut tooltip = None;
        for arg in properties {
            let Expr::Named { name, value, span } = arg else {
                return Err(error(
                    arg.span(),
                    "SETOBJ expects named properties such as X2 := BAR_TIME",
                ));
            };
            if matches!(
                self.objects.plan.pools[pool].style,
                ObjectStyle::Linefill { .. }
            ) && name != "COLOR"
            {
                return Err(error(*span, "SETOBJ on a line fill only accepts COLOR"));
            }
            if (label || area) && typography.apply(name, value, area, Some(self))? {
                continue;
            }
            let point = match name.as_str() {
                "POINT" if label => Some((&mut x1, &mut y1)),
                "FIRST" if !label => Some((&mut x1, &mut y1)),
                "SECOND" if !label => Some((&mut x2, &mut y2)),
                "TOPLEFT" if area => Some((&mut x1, &mut y1)),
                "BOTTOMRIGHT" if area => Some((&mut x2, &mut y2)),
                _ => None,
            };
            if let Some((x, y)) = point {
                if x.is_some() || y.is_some() {
                    return Err(error(
                        *span,
                        format!("Duplicate coordinate in SETOBJ property '{name}'"),
                    ));
                }
                let slot = usize::from(matches!(name.as_str(), "SECOND" | "BOTTOMRIGHT"));
                let point = self.variable_point(value)?;
                // Preserve argument order. Select between frozen X values only
                // after any following XLOC expression has run.
                *y = Some(self.event_column(point.price, false, *span));
                points[slot] = Some(point);
                continue;
            }
            let (slot, kind) = match name.as_str() {
                "X" if label => (&mut x1, None),
                "Y" if label => (&mut y1, None),
                "LEFT" if area => (&mut x1, None),
                "TOP" if area => (&mut y1, None),
                "RIGHT" if area => (&mut x2, None),
                "BOTTOM" if area => (&mut y2, None),
                "X1" if !label => (&mut x1, None),
                "Y1" if !label => (&mut y1, None),
                "X2" if !label => (&mut x2, None),
                "Y2" if !label => (&mut y2, None),
                "COLOR" => (&mut color, Some(Scalar::Color)),
                "FILL" if label || area => (&mut fill, Some(Scalar::Color)),
                "TEXT" if label || area => (&mut text, Some(Scalar::Text)),
                "TOOLTIP" if label => (&mut tooltip, Some(Scalar::Text)),
                "TEXT_COLOR" if area => (&mut text_color, Some(Scalar::Color)),
                "STYLE" => {
                    if dashed.is_some() {
                        return Err(error(*span, "Choose one of STYLE or DASHED"));
                    }
                    if style_code.is_some() {
                        return Err(error(*span, "Duplicate SETOBJ property 'STYLE'"));
                    }
                    style_code = Some(self.drawing_style_column(pool, value)?);
                    continue;
                }
                "XLOC" => {
                    if xloc_code.is_some() {
                        return Err(error(*span, "Duplicate SETOBJ property 'XLOC'"));
                    }
                    xloc_code = Some(self.xloc_column(pool, value)?);
                    continue;
                }
                "YLOC" if label => {
                    if yloc_code.is_some() {
                        return Err(error(*span, "Duplicate SETOBJ property 'YLOC'"));
                    }
                    yloc_code = Some(self.style_column(Style::Location, value)?);
                    continue;
                }
                "ABOVE" if label => (&mut above, Some(Scalar::Bool)),
                "DASHED" if style_code.is_some() => {
                    return Err(error(*span, "Choose one of STYLE or DASHED"))
                }
                "DASHED" if !label => (&mut dashed, Some(Scalar::Bool)),
                "EXTEND" if !label => {
                    if extend.is_some() {
                        return Err(error(*span, "Duplicate SETOBJ property 'EXTEND'"));
                    }
                    extend = Some(self.extension_column(value)?);
                    continue;
                }
                "WIDTH" if !label => {
                    if eval_const_number(value).is_ok() {
                        integer(value, 6, "Stroke width")?;
                    }
                    (&mut width, None)
                }
                _ => {
                    return Err(error(
                        *span,
                        format!("Unknown SETOBJ property '{name}' for this collection"),
                    ))
                }
            };
            if slot.is_some() {
                return Err(error(*span, format!("Duplicate SETOBJ property '{name}'")));
            }
            *slot = match kind {
                Some(kind) => self.object_symbol(Some(value), kind)?,
                None => Some(self.object_column(value, false)?),
            };
        }
        if xloc_code.is_some() {
            let base = self.objects.plan.pools[pool].switch_base;
            for candidate in owners.iter() {
                self.objects.plan.pools[candidate].switch_base = base;
            }
        }
        if points.iter().any(Option::is_some) {
            let mode = if let Some(code) = xloc_code {
                self.event_reg(code, at)?
            } else {
                let id = self.event_reg(key, at)?;
                self.read_owners(owners, queries::Query::Get(id, queries::Property::Axis), at)?
            };
            for (point, x) in points.into_iter().zip([&mut x1, &mut x2]) {
                if let Some(point) = point {
                    if x.is_some() {
                        return Err(error(point.span, "Duplicate coordinate in SETOBJ"));
                    }
                    *x = Some(self.point_x_column(point, mode)?);
                }
            }
        }
        if xloc_code.is_some() && (x1.is_none() || (!label && x2.is_none())) {
            return Err(error(
                at,
                "Changing XLOC requires the new horizontal coordinates for the entire object",
            ));
        }
        self.objects.plan.commands.push(ObjectCommand {
            pool,
            owners: owners.mask(),
            when,
            text,
            text_color,
            tooltip,
            force_overlay: None,
            color,
            fill,
            style_code,
            yloc_code,
            xloc_code,
            typography,
            action: ObjectAction::Set {
                key,
                x1,
                y1,
                x2,
                y2,
                width,
                dashed,
                above,
                extend,
            },
        });
        Ok(())
    }

    pub(super) fn object_command(
        &mut self,
        name: &str,
        args: &[Expr],
        at: Span,
    ) -> Result<(), FormulaError> {
        check_command(name, args, at)?;
        if handles::arity(name).is_some() {
            return self.new_drawing(name, args, at).map(|_| ());
        }
        self.with_object_names(|c| c.lower_object(name, args))?;
        // Nested commands in arguments are emitted before this one.
        if self.objects.plan.commands.len() > MAX_COMMANDS {
            return Err(error(at, format!("At most {MAX_COMMANDS} object commands")));
        }
        self.track_last_edit(at)
    }

    fn lower_object(&mut self, name: &str, args: &[Expr]) -> Result<(), FormulaError> {
        if let Some(bounds) = tables::arity(name) {
            return self.table_edit(name, args, bounds);
        }
        if reference_edit(name, args) {
            let at = args[0].span();
            let (id, owners) = self.drawing_reference(name, &args[0])?;
            let key = self.handle_field(id, at);
            let when = self.object_column(&args[1], true)?;
            if name == "SETOBJ" {
                match self.objects.plan.pools[owners.first()].style {
                    ObjectStyle::Table { .. } => {
                        return Err(error(at, "Use SETTABLE to edit a table"))
                    }
                    ObjectStyle::Polyline { .. } => {
                        return Err(error(
                            at,
                            "Polylines are immutable. Delete and recreate the path",
                        ))
                    }
                    _ => return self.patch_object(owners, when, key, &args[2..], at),
                }
            }
            self.plain_command(owners, when, ObjectAction::Delete { key });
            return Ok(());
        }
        let Expr::Ident(id, span) = &args[0] else {
            unreachable!("checked command")
        };
        let key = id.to_ascii_uppercase();
        let pool = match self.env.get(&key) {
            Some(Binding::Drawing(pool)) => *pool,
            None if self.call_depth == 0 => self
                .objects
                .pool_index(&key)
                .ok_or_else(|| error(*span, format!("Unknown drawing collection '{id}'")))?,
            _ => {
                return Err(error(
                    *span,
                    format!("Expected a drawing collection for '{id}'"),
                ))
            }
        };
        if matches!(
            self.objects.plan.pools[pool].style,
            ObjectStyle::Table { .. }
        ) && !matches!(name, "CLEAROBJ" | "DELOBJ")
        {
            return Err(error(
                *span,
                "Use TABLECELL, SETCELL or SETTABLE to edit a table",
            ));
        }
        if matches!(
            self.objects.plan.pools[pool].style,
            ObjectStyle::Polyline { .. }
        ) && !matches!(name, "CLEAROBJ" | "DELOBJ")
        {
            return Err(error(
                *span,
                "Polylines are immutable. Delete and recreate the path",
            ));
        }
        match (name, &self.objects.plan.pools[pool].style) {
            ("CLEAROBJ" | "DELOBJ" | "SETOBJ" | "COPYOBJ" | "PUTOBJ", _)
            | ("PUTLINE", ObjectStyle::Line { .. })
            | ("PUTBOX", ObjectStyle::Box { .. })
            | ("PUTLABEL", ObjectStyle::Label { .. }) => (),
            _ => return Err(error(*span, format!("Wrong collection type for {name}"))),
        }
        if self.objects.plan.pools[pool].auto_ids
            && !matches!(name, "SETOBJ" | "CLEAROBJ" | "DELOBJ")
        {
            return Err(error(
                *span,
                "Automatic IDs require NEWLINE, NEWBOX, NEWLABEL, NEWOBJ or COPY(handle)",
            ));
        }
        let when = self.object_column(&args[1], true)?;
        let action = match name {
            "SETOBJ" => {
                let key = self.drawing_key_column(pool, &args[2])?;
                return self.patch_object(Owners::one(pool), when, key, &args[3..], args[2].span());
            }
            "CLEAROBJ" => ObjectAction::Clear,
            "DELOBJ" => ObjectAction::Delete {
                key: self.drawing_key_column(pool, &args[2])?,
            },
            "COPYOBJ" => ObjectAction::Copy {
                key: self.object_key(&args[2])?,
                target: self.object_key(&args[3])?,
            },
            _ => {
                let key = self.object_key(&args[2])?;
                let cmd = self.put_command(pool, when, key, name == "PUTOBJ", &args[3..])?;
                self.objects.plan.commands.push(cmd);
                return Ok(());
            }
        };
        self.plain_command(Owners::one(pool), when, action);
        Ok(())
    }

    fn plain_command(&mut self, owners: Owners, when: usize, action: ObjectAction) {
        self.objects.plan.commands.push(ObjectCommand {
            pool: owners.first(),
            owners: owners.mask(),
            when,
            action,
            text: None,
            text_color: None,
            force_overlay: None,
            tooltip: None,
            color: None,
            fill: None,
            style_code: None,
            yloc_code: None,
            xloc_code: None,
            typography: Typography::default(),
        });
    }

    fn with_object_names<T>(
        &mut self,
        lower: impl FnOnce(&mut Self) -> Result<T, FormulaError>,
    ) -> Result<T, FormulaError> {
        // Locals and captured bindings can share spellings with outputs or
        // previous loop iterations. Reuse names only within this command.
        if self.call_depth == 0 && !self.global_control {
            return lower(self);
        }
        let names = std::mem::take(&mut self.objects.names);
        let symbols = std::mem::take(&mut self.objects.symbols);
        let result = lower(self);
        self.objects.names = names;
        self.objects.symbols = symbols;
        result
    }

    pub(super) fn finish_objects(&mut self) -> Result<ObjectPlan, FormulaError> {
        // A plot made entirely of literals still needs an aligned channel
        // for chart history, input changes and replay truncation.
        if (!self.objects.plan.bar_plots.is_empty() || !self.objects.plan.marker_plots.is_empty())
            && self.outputs.is_empty()
            && self.objects.pending.is_empty()
        {
            let span = Span { line: 1, col: 1 };
            let r = self.emit_const(1., span)?;
            self.event_column(r, false, span);
        }
        // Preserve IDs in existing plans. Wider static programs need a
        // common stride even for constructors issued before command 65.
        let mut stride = None;
        if self.objects.repeated_ids {
            // Static programs keep their original compact bar/ordinal IDs.
            // A repeated constructor requires a common clock for every site.
            // Every repeated issue spends a step. All other sites can issue
            // at most once. Pick the stride once, before any projection, so
            // history and realtime always use the same, disjoint ID ranges.
            let steps = self
                .header
                .as_ref()
                .and_then(|h| h.max_last_bar_steps)
                .unwrap_or(super::DEFAULT_LOOP_STEPS);
            let stride = (steps + self.objects.constructors.len() + 1).next_power_of_two();
            const { assert!(super::MAX_LAST_BAR_STEPS + MAX_COMMANDS < (1 << 31)) };
            for &(raw, index, site) in &self.objects.constructors {
                self.ops[raw as usize] = IrOp::Repeat(super::Repeat::Issue {
                    index,
                    site,
                    stride: stride as u32,
                });
            }
            self.objects.issued.clear();
        } else if let Some(&(_, _, last)) = self.objects.constructors.last() {
            if last > LEGACY_ID_STRIDE {
                let reg = self.objects.id_stride.expect("constructor stride");
                self.ops[reg as usize] = IrOp::Const(super::Literal::number(f64::from(last)));
                self.const_regs.insert(reg, f64::from(last));
                stride = Some(last);
            }
        }
        // Several constructors on the same bar share a sequence number.
        // Publish just the acceptance bits and a single absolute index.
        let issue_base = if self.objects.issued.len() >= 2 {
            Some(self.index_column(self.objects.pending[0].2)?)
        } else {
            None
        };
        let mut builder = std::mem::take(&mut self.objects);
        for &field in &builder.repeated_columns {
            builder.only_conditions.remove(&field);
            builder.plan.columns[field] = ObjectColumn::Input(ObjectInput::Missing);
        }
        builder
            .pending
            .retain(|(field, ..)| !builder.repeated_columns.contains(field));
        builder.apply_native_gates();
        if issue_base.is_some() {
            builder
                .only_conditions
                .extend(builder.issued.keys().copied());
        }
        // Each f64 can represent all u32 values exactly. Share a mask among
        // private activation columns, leaving named numeric results intact.
        // Comparisons, NA truthiness and clock semantics stay in Rust SSA.
        let mut flags: Option<(usize, u8)> = None;
        let mut zero = None;
        for (field, mut reg, span) in builder.pending {
            let slot = self.outputs.len();
            if builder.only_conditions.len() > 1 && builder.only_conditions.contains(&field) {
                let (mask, bit) = flags.unwrap_or((slot, 0));
                let off = match zero {
                    Some(r) => r,
                    None => {
                        let r = self.emit_const(0., span)?;
                        zero = Some(r);
                        r
                    }
                };
                let on = self.emit_const(f64::from(1u32 << bit), span)?;
                reg = self.emit(
                    IrOp::If {
                        cond: reg,
                        then_r: on,
                        else_r: off,
                    },
                    span,
                )?;
                builder.plan.columns[field] = ObjectColumn::Flag { flags: mask, bit };
                flags = if bit == 31 {
                    None
                } else {
                    Some((mask, bit + 1))
                };
                if bit > 0 {
                    let lhs = self.output_regs[mask];
                    self.output_regs[mask] = self.emit(
                        IrOp::Binary {
                            op: BinaryOp::Add,
                            lhs,
                            rhs: reg,
                        },
                        span,
                    )?;
                    continue;
                }
            } else {
                builder.plan.columns[field] = ObjectColumn::Slot { slot };
            }
            if slot >= MAX_CHART_COLUMNS {
                return Err(error(
                    span,
                    format!("Drawing inputs and formula outputs exceed {MAX_CHART_COLUMNS} columns. Reuse a named series or a plotted value"),
                ));
            }
            let mut key = format!("geom_{}", field + 1);
            while self.used_output_keys.contains_key(&key) {
                key.push('_');
            }
            self.used_output_keys.insert(key.clone(), 1);
            self.outputs.push(IndicatorOutputSchema {
                key,
                label: format!("OBJECT · {}", span.line),
                plot_type: IndicatorPlotType::Hidden,
                default_color: "#94a3b8".into(),
                line_width: 1.,
                line_dash: None,
                paint: Some(IndicatorPaint::Geometry),
                plot_style: None,
                color_by: None,
            });
            self.output_regs.push(reg);
        }
        if let Some(field) = issue_base {
            let ObjectColumn::Slot { slot: base } = builder.plan.columns[field] else {
                unreachable!("the absolute index always has its own numeric slot")
            };
            for (field, ordinal) in builder.issued {
                let ObjectColumn::Flag { flags, bit } = builder.plan.columns[field] else {
                    unreachable!("issued key has an acceptance bit")
                };
                builder.plan.columns[field] = ObjectColumn::Issued {
                    flags,
                    bit,
                    base,
                    ordinal,
                    stride,
                };
            }
        }
        if !builder.plan.table_edits.is_empty()
            || builder
                .plan
                .commands
                .iter()
                .any(|c| c.text.is_some() || c.tooltip.is_some())
        {
            builder.plan.texts = self.scalars.texts();
            if let Some(count) = self.static_texts {
                builder.plan.texts.truncate(count);
            }
        }
        if builder.band_colors
            || !builder.plan.table_edits.is_empty()
            || builder
                .plan
                .marker_plots
                .iter()
                .any(|plot| plot.color.is_some() || plot.second_color.is_some())
            || builder.plan.bar_plots.iter().any(|plot| {
                plot.color.is_some() || plot.border_color.is_some() || plot.wick_color.is_some()
            })
            || builder
                .plan
                .commands
                .iter()
                .any(|c| c.color.is_some() || c.fill.is_some() || c.text_color.is_some())
        {
            builder.plan.colors = self.scalars.palette();
        }
        Ok(builder.plan)
    }
}
