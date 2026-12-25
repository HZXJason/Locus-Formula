//! Tables have normal drawing lifetimes. Only event operands use SSA
//! columns. The immutable layout and field descriptors live in the plan.
use super::super::strings::Op;
use super::styles::Style;
use super::{
    color, error, eval_const_number, integer, Binding, Compiler, Expr, FormulaError, ObjectAction,
    ObjectColumn, ObjectCommand, ObjectStyle, Owners, Scalar, Span,
};
use serde::{Deserialize, Serialize};

// The native plan reserves grid addresses. The chart materializes only
// populated cells. Count every table slot, including those in other pools.
pub(crate) const MAX_TABLE_CELLS: usize = 100_000;

pub(super) fn check_capacity(
    pools: &[super::ObjectPool],
    style: &ObjectStyle,
    capacity: usize,
    at: Span,
) -> Result<(), FormulaError> {
    let cells = |kind: &ObjectStyle| match kind {
        ObjectStyle::Table { columns, rows, .. } => columns.saturating_mul(*rows),
        _ => 0,
    };
    let used: usize = pools
        .iter()
        .map(|pool| pool.capacity * cells(&pool.style))
        .sum();
    if cells(style) > (MAX_TABLE_CELLS - used) / capacity {
        return Err(error(at,format!(
            "All TABLES groups share {MAX_TABLE_CELLS} cells ({used} reserved). Reduce capacity, columns or rows"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Mutation to apply to a table or an inclusive range of its cells.
pub enum TableAction {
    /// Replace the cell's content and presentation while preserving an existing merged span.
    Cell,
    /// Change only the supplied cell properties.
    Patch,
    /// Update table-level presentation without touching cells.
    Set,
    /// Combine a rectangle under its upper-left owner. Overlapping merges are ignored.
    Merge,
    /// Reset cells in the rectangle. Merged addresses remain associated with their owner.
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Property selector paired with a drawing operand in a table edit.
pub enum TableField {
    /// Table anchor combining top, middle or bottom with left, center or right.
    Position,
    /// Table or cell background paint, according to the edit action.
    Bgcolor,
    /// Paint for the table's outside frame.
    FrameColor,
    /// Paint for internal cell dividers.
    BorderColor,
    /// Outside frame thickness in pixels, from zero through twelve.
    FrameWidth,
    /// Internal divider thickness in pixels, from zero through twelve.
    BorderWidth,
    /// Text displayed in the cell.
    Text,
    /// Foreground paint for the cell text.
    TextColor,
    /// Cell width as a percentage of available width, with zero selecting automatic sizing.
    Width,
    /// Cell height as a percentage of available height, with zero selecting automatic sizing.
    Height,
    /// Horizontal text alignment within the cell.
    TextHalign,
    /// Vertical text alignment within the cell.
    TextValign,
    /// Numeric text size in pixels.
    TextSize,
    /// Text size in points. The scene converts these to pixels using 96 pixels per 72 points.
    TextPoints,
    /// Text family selector, including monospace.
    TextFontFamily,
    /// Text emphasis such as bold, italic or both.
    TextFormatting,
    /// Hover text associated with this cell.
    Tooltip,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
/// Table operation referenced by a drawing command. All coordinate and property values are read
/// from the plan's operand columns.
pub struct TableEdit {
    /// Operation establishing how the coordinates and fields are interpreted.
    pub action: TableAction,
    /// Indices of columns supplying zero-based column and row coordinates, optionally followed by
    /// the inclusive opposite corner. A table-wide edit has none.
    pub coords: Vec<usize>,
    /// Ordered property changes, each pairing a field with its operand column index.
    pub fields: Vec<(TableField, usize)>,
}

pub(super) fn arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "TABLECELL" => (5, 16),
        "SETCELL" => (6, 16),
        "SETTABLE" => (4, 9),
        "MERGECELLS" => (7, 7),
        "CLEARCELLS" => (5, 7),
        _ => return None,
    })
}

fn width(arg: Option<&Expr>) -> Result<u8, FormulaError> {
    let Some(arg) = arg else { return Ok(0) };
    eval_const_number(arg)
        .ok()
        .filter(|v| v.fract() == 0. && (0.0..=12.).contains(v))
        .map(|v| v as u8)
        .ok_or_else(|| {
            error(
                arg.span(),
                "Table stroke must be a constant integer in 0..12",
            )
        })
}

fn valid_anchor(name: &str) -> bool {
    matches!(
        name.split_once('_'),
        Some(("top" | "middle" | "bottom", "left" | "center" | "right"))
    )
}

pub(super) fn anchor_token(expr: &Expr) -> bool {
    matches!(expr, Expr::Ident(name,_) if valid_anchor(&name.to_ascii_lowercase()))
}

pub(super) fn style(args: &[Expr]) -> Result<(String, ObjectStyle), FormulaError> {
    let Some(mut position) = super::pool_keyword(&args[1]) else {
        return Err(error(
            args[1].span(),
            "Expected a screen anchor such as TOP_RIGHT",
        ));
    };
    position.make_ascii_lowercase();
    if !valid_anchor(&position) {
        return Err(error(
            args[1].span(),
            "Use TOP, MIDDLE or BOTTOM with LEFT, CENTER or RIGHT",
        ));
    }
    let columns = integer(&args[2], MAX_TABLE_CELLS, "Column count")?;
    let rows = integer(&args[3], MAX_TABLE_CELLS, "Row count")?;
    let paint = |index: usize, default: &str| {
        args.get(index)
            .map(color)
            .transpose()
            .map(|v| v.unwrap_or_else(|| default.into()))
    };
    Ok((
        paint(5, "#e2e8f0")?,
        ObjectStyle::Table {
            columns,
            rows,
            position,
            fill: paint(4, "#00000000")?,
            frame: paint(6, "#00000000")?,
            frame_width: width(args.get(7))?,
            border: paint(8, "#00000000")?,
            border_width: width(args.get(9))?,
        },
    ))
}

impl TableField {
    fn parse(name: &str, whole: bool, span: Span) -> Result<Self, FormulaError> {
        Ok(match name {
            "BGCOLOR" => Self::Bgcolor,
            "POSITION" if whole => Self::Position,
            "FRAME_COLOR" if whole => Self::FrameColor,
            "FRAME_WIDTH" if whole => Self::FrameWidth,
            "BORDER_COLOR" if whole => Self::BorderColor,
            "BORDER_WIDTH" if whole => Self::BorderWidth,
            "TEXT" if !whole => Self::Text,
            "TEXT_COLOR" if !whole => Self::TextColor,
            "WIDTH" if !whole => Self::Width,
            "HEIGHT" if !whole => Self::Height,
            "TEXT_HALIGN" if !whole => Self::TextHalign,
            "TEXT_VALIGN" if !whole => Self::TextValign,
            "TEXT_SIZE" if !whole => Self::TextSize,
            "TEXT_POINTS" if !whole => Self::TextPoints,
            "TEXT_FONT_FAMILY" if !whole => Self::TextFontFamily,
            "TEXT_FORMATTING" if !whole => Self::TextFormatting,
            "TOOLTIP" if !whole => Self::Tooltip,
            _ => return Err(error(span, format!("Unsupported table property '{name}'"))),
        })
    }
    fn is_size(self) -> bool {
        matches!(self, Self::TextSize | Self::TextPoints)
    }

    // Preserve the text-based table wire format for pre-existing scripts.
    fn token(self, expr: &Expr) -> Option<Expr> {
        let text = match self {
            Self::TextFormatting if matches!(expr, Expr::Chain { .. }) => {
                let code = Style::Formatting.literal(expr)?;
                ["", "bold", "italic", "bold italic"][usize::from(code)].to_owned()
            }
            _ => {
                let Expr::Ident(name, _) = expr else {
                    return None;
                };
                let valid = match self {
                    Self::TextHalign => Style::Align.code(name).is_some(),
                    Self::TextValign => Style::Valign.code(name).is_some(),
                    Self::TextFontFamily => Style::Family.code(name).is_some(),
                    Self::TextFormatting => Style::Formatting.code(name).is_some(),
                    Self::Position => anchor_token(expr),
                    _ => false,
                };
                if !valid {
                    return None;
                }
                name.to_ascii_lowercase()
            }
        };
        Some(Expr::Str(text, expr.span()))
    }

    fn scalar(self) -> Scalar {
        match self {
            Self::Bgcolor | Self::FrameColor | Self::BorderColor | Self::TextColor => Scalar::Color,
            Self::FrameWidth | Self::BorderWidth | Self::TextSize | Self::TextPoints => Scalar::Int,
            Self::Width | Self::Height => Scalar::Float,
            _ => Scalar::Text,
        }
    }
}

impl Compiler<'_> {
    fn table_value_bound(&self, value: &Expr) -> bool {
        let bound = |expr: &Expr| matches!(expr,Expr::Ident(id,_) if self.env.contains_key(&id.to_ascii_uppercase()));
        match value {
            Expr::Chain { first, rest } if rest.len() == 1 => bound(first) && bound(&rest[0].1),
            _ => bound(value),
        }
    }

    // Earlier table scripts could already use variables called Normal,
    // Right, etc. Preserve lexical bindings before considering a preset.
    pub(in super::super) fn capture_drawing_argument<'a>(
        &self,
        command: &str,
        arg: &'a Expr,
    ) -> Option<&'a Expr> {
        if command == "NEWTABLE" || arity(command).is_some() {
            if let Expr::Named { value, .. } = arg {
                if self.table_value_bound(value) {
                    return Some(value);
                }
            }
        }
        super::styles::capture_argument(arg)
    }

    fn table_number(
        &mut self,
        expr: &Expr,
        kind: Scalar,
        limit: Option<usize>,
    ) -> Result<usize, FormulaError> {
        let reg = self.scalar_expr(expr)?;
        self.table_number_port(reg, kind, limit, expr.span())
    }

    fn table_number_port(
        &mut self,
        reg: super::Reg,
        kind: Scalar,
        limit: Option<usize>,
        span: Span,
    ) -> Result<usize, FormulaError> {
        let reg = self.checked_scalar("Table value", Some(kind), reg, span)?;
        if self.scalars.qualifier(reg) == super::super::Qualifier::Const {
            if let Some(v) = self.const_value(reg).filter(|v| v.is_finite()) {
                if v < 0. || limit.is_some_and(|size| v >= size as f64) {
                    return Err(error(span, "Table coordinate or size is outside its range"));
                }
                let index = self.objects.plan.columns.len();
                self.objects.plan.columns.push(ObjectColumn::Literal(v));
                return Ok(index);
            }
        }
        Ok(self.event_column(reg, false, span))
    }

    fn bind_table_field(
        &mut self,
        fields: &mut Vec<(TableField, usize)>,
        mut field: TableField,
        value: &Expr,
    ) -> Result<(), FormulaError> {
        if fields
            .iter()
            .any(|(f, _)| *f == field || (field.is_size() && f.is_size()))
        {
            return Err(error(value.span(), "Duplicate table property"));
        }
        let bound = self.table_value_bound(value);
        let token = if bound { None } else { field.token(value) };
        let value = token.as_ref().unwrap_or(value);
        let port = match field.scalar() {
            _ if field.is_size() => {
                // Preset names use the same point scale as box text. A legacy
                // numeric TEXT_SIZE keeps its pixel unit. Evaluate only once.
                if !bound
                    && (Style::BoxSize.literal(value).is_some() || matches!(value, Expr::Str(..)))
                {
                    field = TableField::TextPoints;
                    self.style_column(Style::BoxSize, value)?
                } else {
                    let source = self.scalar_expr(value)?;
                    if self.scalars.get(source) == Scalar::Text {
                        field = TableField::TextPoints;
                        let code = self.text_op(
                            Op::DrawingStyle(Style::BoxSize),
                            source,
                            None,
                            value.span(),
                        )?;
                        self.event_column(code, false, value.span())
                    } else {
                        self.table_number_port(source, Scalar::Int, None, value.span())?
                    }
                }
            }
            kind @ (Scalar::Text | Scalar::Color) => self
                .object_symbol(Some(value), kind)?
                .expect("supplied table field"),
            kind => self.table_number(value, kind, None)?,
        };
        fields.push((field, port));
        Ok(())
    }

    // TABLES reserves the maximum geometry. NEWTABLE evaluates its own
    // dimensions and initial style once, in source order, before issuing
    // an ID. Reuse the SETTABLE field schema without a second event.
    pub(super) fn panel_command(
        &mut self,
        pool: usize,
        key: usize,
        args: &[Expr],
    ) -> Result<ObjectCommand, FormulaError> {
        let ObjectStyle::Table {
            columns: max_cols,
            rows: max_rows,
            ..
        } = self.objects.plan.pools[pool].style
        else {
            unreachable!("checked table")
        };
        let (mut columns, mut rows, mut force_overlay) = (None, None, None);
        let mut fields = Vec::new();
        for arg in args {
            let Expr::Named { name, value, span } = arg else {
                return Err(error(
                    arg.span(),
                    "NEWTABLE expects named properties such as ROWS, COLUMNS or FORCE_OVERLAY",
                ));
            };
            match name.as_str() {
                "FORCE_OVERLAY" if force_overlay.is_none() => {
                    force_overlay = Some(self.plot_bool(value, name)?)
                }
                "FORCE_OVERLAY" => return Err(error(*span, "Duplicate FORCE_OVERLAY")),
                "COLUMNS" | "ROWS" => {
                    let (slot, limit) = if name == "COLUMNS" {
                        (&mut columns, max_cols)
                    } else {
                        (&mut rows, max_rows)
                    };
                    if slot.is_some() {
                        return Err(error(
                            *span,
                            format!("Duplicate NEWTABLE property '{name}'"),
                        ));
                    }
                    let port = self.table_number(value, Scalar::Int, Some(limit + 1))?;
                    if matches!(self.objects.plan.columns[port], ObjectColumn::Literal(0.)) {
                        return Err(error(*span, format!("NEWTABLE {name} must be positive")));
                    }
                    *slot = Some(port);
                }
                _ => self.bind_table_field(
                    &mut fields,
                    TableField::parse(name, true, *span)?,
                    value,
                )?,
            }
        }
        let edit = (!fields.is_empty()).then(|| {
            let index = self.objects.plan.table_edits.len();
            self.objects.plan.table_edits.push(TableEdit {
                action: TableAction::Set,
                coords: vec![],
                fields,
            });
            index
        });
        Ok(ObjectCommand {
            owners: None,
            style_code: None,
            yloc_code: None,
            xloc_code: None,
            text_color: None,
            force_overlay,
            tooltip: None,
            typography: Default::default(),
            pool,
            when: key,
            action: ObjectAction::Panel {
                key,
                columns,
                rows,
                edit,
            },
            text: None,
            color: None,
            fill: None,
        })
    }

    pub(super) fn table_edit(
        &mut self,
        name: &str,
        args: &[Expr],
        (min, max): (usize, usize),
    ) -> Result<(), FormulaError> {
        let span = args[0].span();
        let (owners, direct) = match self.binding(&args[0])? {
            Binding::Drawing(pool) => (Owners::one(pool), None),
            Binding::Series(id) => match self.scalars.get(id) {
                Scalar::Handle(owners) => (owners, Some(id)),
                _ => return Err(error(span, format!("{name} expects a table or collection"))),
            },
            _ => return Err(error(span, format!("{name} expects a table or collection"))),
        };
        if !(min..=max).contains(&(args.len() + usize::from(direct.is_some()))) {
            return Err(error(span, format!("Wrong number of arguments for {name}")));
        }
        let pool = owners.first();
        // A constant outside every candidate is a compile error. The selected
        // table's actual (possibly smaller) dimensions are checked at playback.
        let (mut columns, mut rows) = (0, 0);
        for i in owners.iter() {
            let ObjectStyle::Table {
                columns: w,
                rows: h,
                ..
            } = self.objects.plan.pools[i].style
            else {
                return Err(error(span, format!("{name} expects TABLES")));
            };
            columns = columns.max(w);
            rows = rows.max(h);
        }
        let when = self.object_column(&args[1], true)?;
        let (key, tail) = match direct {
            Some(id) => (self.handle_field(id, span), &args[2..]),
            None => (self.drawing_key_column(pool, &args[2])?, &args[3..]),
        };
        let (action, n) = match name {
            "TABLECELL" => (TableAction::Cell, 2),
            "SETCELL" => (TableAction::Patch, 2),
            "SETTABLE" => (TableAction::Set, 0),
            "MERGECELLS" => (TableAction::Merge, 4),
            "CLEARCELLS" => (TableAction::Clear, tail.len()),
            _ => unreachable!("table method"),
        };
        let mut coords = Vec::with_capacity(n);
        for (i, expr) in tail[..n].iter().enumerate() {
            coords.push(self.table_number(
                expr,
                Scalar::Int,
                Some(if i % 2 == 0 { columns } else { rows }),
            )?);
        }
        let mut fields = Vec::new();
        for (i, expr) in tail[n..].iter().enumerate() {
            let (field, value) = match expr {
                Expr::Named { name, value, span } => (
                    TableField::parse(name, action == TableAction::Set, *span)?,
                    value.as_ref(),
                ),
                _ if action == TableAction::Cell && i == 0 => (TableField::Text, expr),
                _ => return Err(error(expr.span(), "Expected a named table property")),
            };
            self.bind_table_field(&mut fields, field, value)?;
        }
        let edit = self.objects.plan.table_edits.len();
        self.objects.plan.table_edits.push(TableEdit {
            action,
            coords,
            fields,
        });
        self.objects.plan.commands.push(ObjectCommand {
            owners: owners.mask(),
            style_code: None,
            yloc_code: None,
            xloc_code: None,
            text_color: None,
            force_overlay: None,
            tooltip: None,
            typography: Default::default(),
            pool,
            when,
            action: ObjectAction::Grid { key, edit },
            text: None,
            color: None,
            fill: None,
        });
        Ok(())
    }
}
