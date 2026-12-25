//! One compact operand per drawing. The order agrees with FORMULA_LABEL_STYLES
//! and FORMULA_STROKE_STYLES in the shared chart protocol.
use super::super::strings::Op;
use super::{error, Compiler, Expr, FormulaError, ObjectColumn, Scalar};

const LABELS: [&str; 21] = [
    "none",
    "xcross",
    "cross",
    "triangleup",
    "triangledown",
    "flag",
    "circle",
    "arrowup",
    "arrowdown",
    "label_up",
    "label_down",
    "label_left",
    "label_right",
    "label_lower_left",
    "label_lower_right",
    "label_upper_left",
    "label_upper_right",
    "label_center",
    "square",
    "diamond",
    "text_outline",
];

const STROKES: [&str; 6] = [
    "solid",
    "dotted",
    "dashed",
    "arrow_left",
    "arrow_right",
    "arrow_both",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Style {
    Label,
    Horizontal,
    Location,
    LabelSize,
    BoxSize,
    Valign,
    Wrap,
    Family,
    Align,
    Formatting,
    Line,
    Border,
}

impl Style {
    pub(super) fn for_kind(name: &str) -> Option<Self> {
        match name {
            "LABELS" => Some(Self::Label),
            "LINES" | "POLYLINES" => Some(Self::Line),
            "BOXES" => Some(Self::Border),
            _ => None,
        }
    }

    pub(in super::super) fn code(self, name: &str) -> Option<u8> {
        let values: &[&str] = match self {
            Self::Label => &LABELS,
            Self::Horizontal => &["bar_index", "timestamp"],
            Self::Location => &["price", "abovebar", "belowbar"],
            Self::Valign => &["center", "top", "bottom"],
            Self::Wrap => &["none", "auto"],
            Self::LabelSize | Self::BoxSize => {
                let sizes = if self == Self::BoxSize {
                    [0, 8, 10, 14, 20, 36]
                } else {
                    [0, 7, 10, 12, 18, 24]
                };
                return ["auto", "tiny", "small", "normal", "large", "huge"]
                    .iter()
                    .position(|s| name.eq_ignore_ascii_case(s))
                    .map(|i| sizes[i]);
            }
            Self::Family => &["default", "monospace"],
            Self::Align => &["center", "left", "right"],
            Self::Formatting => {
                if name.is_empty() {
                    return Some(0);
                }
                if [
                    "bolditalic",
                    "italicbold",
                    "bold italic",
                    "italic bold",
                    "bold+italic",
                    "italic+bold",
                ]
                .iter()
                .any(|s| name.eq_ignore_ascii_case(s))
                {
                    return Some(3);
                }
                &["none", "bold", "italic"]
            }
            Self::Line => &STROKES,
            Self::Border => &STROKES[..3],
        };
        values
            .iter()
            .position(|item| name.eq_ignore_ascii_case(item))
            .map(|i| i as u8)
    }

    fn invalid(self, expr: &Expr) -> FormulaError {
        let message = match self {
            Self::Label => {
                "Unknown label STYLE. Use a shape such as LABEL_UP, CIRCLE or TEXT_OUTLINE"
            }
            Self::Horizontal => "XLOC expects BAR_INDEX or TIMESTAMP for an individual object",
            Self::Location => "YLOC expects PRICE, ABOVEBAR or BELOWBAR",
            Self::Valign => "TEXT_VALIGN expects TOP, CENTER or BOTTOM",
            Self::Wrap => "TEXT_WRAP expects NONE or AUTO",
            Self::LabelSize | Self::BoxSize => {
                "SIZE expects a positive INT or AUTO, TINY, SMALL, NORMAL, LARGE or HUGE"
            }
            Self::Family => "TEXT_FONT_FAMILY expects DEFAULT or MONOSPACE",
            Self::Align => "TEXTALIGN expects LEFT, CENTER or RIGHT",
            Self::Formatting => {
                "TEXT_FORMATTING expects NONE, BOLD, ITALIC or a combination of BOLD and ITALIC"
            }
            Self::Line => "Use SOLID, DOTTED, DASHED, ARROW_LEFT, ARROW_RIGHT or ARROW_BOTH",
            Self::Border => "Use SOLID, DOTTED or DASHED on a box border",
        };
        error(expr.span(), message)
    }

    fn literal_with(self, expr: &Expr, ident: impl Fn(&str) -> Option<u8>) -> Option<u8> {
        match expr {
            Expr::Str(s, _) => self.code(s),
            Expr::Ident(s, _) => ident(s),
            Expr::Chain { first, rest } if self == Self::Formatting => {
                let [(super::BinaryOp::Add, second, _)] = rest.as_slice() else {
                    return None;
                };
                let (Expr::Ident(a, _), Expr::Ident(b, _)) = (first.as_ref(), second) else {
                    return None;
                };
                Some(ident(a)? | ident(b)?)
            }
            _ => None,
        }
    }

    pub(super) fn literal(self, expr: &Expr) -> Option<u8> {
        self.literal_with(expr, |id| self.code(id))
    }

    // Only the static declaration takes bare words unconditionally. On
    // dynamic commands a case-sensitive variable can carry the style.
    fn pool_literal(self, expr: &Expr) -> Option<u8> {
        self.literal_with(expr, |id| self.code(&super::super::mode::public_name(id)))
    }

    pub(super) fn pool_style(self, expr: &Expr) -> Result<u8, FormulaError> {
        self.pool_literal(expr).ok_or_else(|| self.invalid(expr))
    }
}

// Normalize the legacy positional stroke into the same pool option.
pub(super) fn stroke(
    args: &[Expr],
    kind: Style,
    code: &mut Option<u8>,
) -> Result<(u8, bool), FormulaError> {
    let width = args
        .first()
        .map(|e| super::integer(e, 6, "Stroke width"))
        .transpose()?
        .unwrap_or(1);
    if let Some(expr) = args.get(1) {
        if code.is_some() {
            return Err(error(expr.span(), "Duplicate stroke STYLE"));
        }
        *code = Some(kind.pool_style(expr)?);
    }
    let dashed = *code == Some(2);
    // Preserve the original wire representation for solid/dashed pools.
    if dashed || *code == Some(0) {
        *code = None;
    }
    Ok((width as u8, dashed))
}

// During capture the receiving drawing type may still be generic. Only
// bare style tokens are constants. A computed style captures its operands.
pub(in super::super) fn capture_argument(arg: &Expr) -> Option<&Expr> {
    if let Expr::Named { name, value, .. } = arg {
        if let Some(kind) = Style::typography(name, true) {
            return kind.literal(value).is_none().then_some(value);
        }
        if name == "TEXT_POINTS" {
            return Style::BoxSize.literal(value).is_none().then_some(value);
        }
        if name == "POSITION" && super::tables::anchor_token(value) {
            return None;
        }
        if name == "EXTEND" {
            return super::Extension::literal(value).is_none().then_some(value);
        }
        if name == "XLOC" {
            return Style::Horizontal.literal(value).is_none().then_some(value);
        }
        if name == "YLOC" {
            return Style::Location.literal(value).is_none().then_some(value);
        }
        if name == "STYLE" {
            return (Style::Line.literal(value).is_none() && Style::Label.literal(value).is_none())
                .then_some(value);
        }
        // Named table properties and constructor options are syntax. The
        // drawing compiler validates the name and type after expansion.
        return Some(value);
    }
    Some(arg)
}

impl Compiler<'_> {
    pub(super) fn drawing_style_column(
        &mut self,
        pool: usize,
        expr: &Expr,
    ) -> Result<usize, FormulaError> {
        let kind = match self.objects.plan.pools[pool].style {
            super::ObjectStyle::Label { .. } => Style::Label,
            super::ObjectStyle::Box { .. } => Style::Border,
            super::ObjectStyle::Line { .. } | super::ObjectStyle::Polyline { .. } => Style::Line,
            _ => return Err(error(expr.span(), "Unsupported drawing STYLE")),
        };
        self.style_column(kind, expr)
    }

    pub(super) fn style_column(&mut self, kind: Style, expr: &Expr) -> Result<usize, FormulaError> {
        if let Some(code) = kind.literal(expr) {
            let field = self.objects.plan.columns.len();
            self.objects
                .plan
                .columns
                .push(ObjectColumn::Literal(f64::from(code)));
            return Ok(field);
        }
        if matches!(expr, Expr::Str(..)) {
            return Err(kind.invalid(expr));
        }
        let span = expr.span();
        let src = self.scalar_expr(expr)?;
        if matches!(kind, Style::LabelSize | Style::BoxSize) && self.scalars.get(src) == Scalar::Int
        {
            let code = self.emit_math_unary(super::super::MathUnaryOp::PositiveInt, src, span)?;
            if let Some(value) = self.const_value(code) {
                if !value.is_finite() {
                    return Err(kind.invalid(expr));
                }
                if self.scalars.qualifier(code) == super::super::Qualifier::Const {
                    let field = self.objects.plan.columns.len();
                    self.objects.plan.columns.push(ObjectColumn::Literal(value));
                    return Ok(field);
                }
            }
            return Ok(self.event_column(code, false, span));
        }
        if !matches!(self.scalars.get(src), Scalar::Text | Scalar::Missing) {
            return Err(kind.invalid(expr));
        }
        // One operation for a dynamic string, including a computed string.
        // No comparison chain or extra dictionary entries per drawing.
        let code = self.text_op(Op::DrawingStyle(kind), src, None, span)?;
        Ok(self.event_column(code, false, span))
    }
}

// Pool entries are direct defaults. Entries on a command are indices into
// that plan's existing operand columns. Omitted fields inherit independently.
#[derive(Clone, Copy, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
/// Text attributes for labels and boxes. In a pool or resolved appearance, fields hold direct
/// values. In an object command they index the plan's operand columns.
pub struct Typography {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Font size in points. Zero selects automatic sizing. Named presets have distinct label and
    /// box scales.
    pub size: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Horizontal alignment code. Zero centers, one aligns left and two aligns right.
    pub align: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Font family code. Zero uses the default family and one requests monospace.
    pub family: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Text emphasis mask. Bit 0 enables bold, bit 1 enables italic and zero clears both.
    pub format: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Vertical box alignment code. Zero centers, one aligns to the top and two to the bottom.
    pub valign: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Box text wrapping code. Zero disables wrapping and one selects automatic wrapping.
    pub wrap: Option<usize>,
}

impl Style {
    fn typography(name: &str, area: bool) -> Option<Self> {
        Some(match name {
            "SIZE" | "TEXT_SIZE" if area => Self::BoxSize,
            "SIZE" | "TEXT_SIZE" => Self::LabelSize,
            "TEXT_VALIGN" if area => Self::Valign,
            "TEXT_WRAP" if area => Self::Wrap,
            "TEXTALIGN" | "TEXT_HALIGN" => Self::Align,
            "TEXT_FONT_FAMILY" => Self::Family,
            "TEXT_FORMATTING" => Self::Formatting,
            _ => return None,
        })
    }
}

impl Typography {
    pub(super) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub(super) fn apply(
        &mut self,
        name: &str,
        expr: &Expr,
        area: bool,
        compiler: Option<&mut Compiler<'_>>,
    ) -> Result<bool, FormulaError> {
        let Some(kind) = Style::typography(name, area) else {
            return Ok(false);
        };
        let slot = match kind {
            Style::LabelSize | Style::BoxSize => &mut self.size,
            Style::Valign => &mut self.valign,
            Style::Wrap => &mut self.wrap,
            Style::Align => &mut self.align,
            Style::Family => &mut self.family,
            Style::Formatting => &mut self.format,
            _ => unreachable!(),
        };
        if slot.is_some() {
            return Err(error(
                expr.span(),
                format!("Duplicate drawing property '{name}'"),
            ));
        }
        *slot = Some(match compiler {
            Some(c) => c.style_column(kind, expr)?,
            None if matches!(kind, Style::LabelSize | Style::BoxSize)
                && kind.pool_literal(expr).is_none() =>
            {
                super::integer(expr, super::super::scalars::MAX_EXACT_INT as usize, "SIZE")?
            }
            None => usize::from(kind.pool_style(expr)?),
        });
        Ok(true)
    }
}
