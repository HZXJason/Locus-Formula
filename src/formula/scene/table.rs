//! A table only copies a page when that page is edited. Covered cells
//! resolve to the upper-left slot, including after a clear of their text.
use super::{
    reserve,
    row::{integer, Row},
    SceneError,
};
use crate::formula::parser::{ObjectStyle, TableAction, TableEdit, TableField};
use crate::memory::Reservation;
use std::sync::Arc;

const PAGE: usize = 128;
const SLOT_BYTES: usize = size_of::<Address>() + size_of::<Cell>() + 48;

pub(super) fn directory_bytes(count: usize) -> usize {
    count.div_ceil(PAGE) * size_of::<Option<Arc<Page>>>()
}

// The reservation follows the shared page. Copy-on-write must be fallible
// so a rejected edit can leave committed and outstanding preview pages intact.
#[derive(Debug)]
struct Page {
    slots: Box<[Address]>,
    _lease: Reservation,
}

#[derive(Clone, Debug)]
/// Resolved table cell. A merged range stores its content in the upper-left cell even after the
/// text is cleared.
pub struct Cell {
    /// Number of columns covered, including the owner column.
    pub across: usize,
    /// Number of rows covered, including the owner row.
    pub down: usize,
    /// Whether the cell is populated. Clearing a merge can leave an inactive owner.
    pub active: bool,
    /// Text currently displayed in the cell.
    pub text: Arc<str>,
    /// Text available on hover, empty when unspecified.
    pub tooltip: Arc<str>,
    /// Optional text paint. An absent override lets the host use the table default.
    pub color: Option<Arc<str>>,
    /// Optional cell background paint.
    pub fill: Option<Arc<str>>,
    /// Resolved text size in pixels. Point-valued commands are converted at 96 pixels per inch.
    pub size: f64,
    /// Percentage of the available width from zero to 100. Zero requests automatic sizing.
    pub width: f64,
    /// Percentage of the available height from zero to 100. Zero requests automatic sizing.
    pub height: f64,
    /// Horizontal alignment, one of left, center or right.
    pub horizontal: Arc<str>,
    /// Lowercase vertical alignment token, initially center.
    pub vertical: Arc<str>,
    /// Lowercase emphasis token, for example `bold italic`.
    pub formatting: Arc<str>,
    /// Whether the cell requests a fixed-width typeface.
    pub monospace: bool,
    payload: Option<Arc<Reservation>>,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            across: 1,
            down: 1,
            active: false,
            text: "".into(),
            tooltip: "".into(),
            color: None,
            fill: None,
            size: 12.,
            width: 0.,
            height: 0.,
            horizontal: "center".into(),
            vertical: "center".into(),
            formatting: "".into(),
            monospace: false,
            payload: None,
        }
    }
}

impl Cell {
    fn clear(&mut self) {
        *self = Self {
            across: self.across,
            down: self.down,
            ..Self::default()
        };
    }

    fn write(&mut self, row: &Row<'_>, edit: &TableEdit) -> Result<(), SceneError> {
        use TableField::*;
        if edit.action == TableAction::Cell {
            self.clear();
        }
        self.active = true;
        for &(field, col) in &edit.fields {
            let value = row.at(col);
            let word = || row.string(col).unwrap_or("").to_ascii_lowercase();
            match field {
                Text => self.text = row.string(col).unwrap_or("").into(),
                Tooltip => self.tooltip = row.string(col).unwrap_or("").into(),
                TextColor => self.color = Some(row.color(col)),
                Bgcolor => self.fill = Some(row.color(col)),
                TextSize | TextPoints if integer(value).is_some() && value >= 0. => {
                    self.size = if field == TextPoints {
                        value * 96. / 72.
                    } else {
                        value
                    };
                }
                Width if (0. ..=100.).contains(&value) => self.width = value,
                Height if (0. ..=100.).contains(&value) => self.height = value,
                TextHalign => {
                    let side = word();
                    if matches!(side.as_str(), "left" | "right" | "center") {
                        self.horizontal = side.into();
                    }
                }
                TextValign => {
                    self.vertical = row
                        .string(col)
                        .unwrap_or("center")
                        .to_ascii_lowercase()
                        .into()
                }
                TextFontFamily => self.monospace = word() == "monospace",
                TextFormatting => self.formatting = word().into(),
                _ => {}
            }
        }
        let bytes =
            self.text.len() + self.tooltip.len() + self.vertical.len() + self.formatting.len();
        self.payload = Some(Arc::new(reserve(bytes)?));
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
struct Address {
    owner: Option<usize>,
    cell: Option<Arc<Cell>>,
}

#[derive(Clone, Debug)]
/// Screen-anchored grid in a scene snapshot. Cell addresses are zero-based, and unchanged backing
/// pages can be shared across snapshots.
pub struct Table {
    /// Active column count, bounded by the pool's declared maximum.
    pub columns: usize,
    /// Active row count, bounded by the pool's declared maximum.
    pub rows: usize,
    /// Lowercase screen anchor, for example `bottom_left`.
    pub position: Arc<str>,
    /// Paint for the outside frame.
    pub frame: Arc<str>,
    /// Paint for internal cell dividers.
    pub border: Arc<str>,
    /// Table-wide background paint.
    pub fill: Arc<str>,
    /// Outside frame width in pixels, from zero through twelve.
    pub frame_width: f64,
    /// Internal divider width in pixels, from zero through twelve.
    pub border_width: f64,
    pages: Vec<Option<Arc<Page>>>,
}

impl Table {
    pub(super) fn new(style: &ObjectStyle, cols: Option<f64>, height: Option<f64>) -> Option<Self> {
        let ObjectStyle::Table {
            columns,
            rows,
            position,
            frame,
            border,
            fill,
            frame_width,
            border_width,
        } = style
        else {
            return None;
        };
        let dimension = |v: Option<f64>, max: usize| {
            let n = integer(v.unwrap_or(max as f64))? as usize;
            (1..=max).contains(&n).then_some(n)
        };
        let columns = dimension(cols, *columns)?;
        let rows = dimension(height, *rows)?;
        Some(Self {
            columns,
            rows,
            position: position.as_str().into(),
            frame: frame.as_str().into(),
            border: border.as_str().into(),
            fill: fill.as_str().into(),
            frame_width: (*frame_width).into(),
            border_width: (*border_width).into(),
            pages: vec![None; (columns * rows).div_ceil(PAGE)],
        })
    }

    fn at(&self, i: usize) -> Option<&Address> {
        self.pages
            .get(i / PAGE)?
            .as_ref()
            .map(|p| &p.slots[i % PAGE])
    }

    fn edit(&mut self, i: usize) -> Result<&mut Address, SceneError> {
        let entry = &mut self.pages[i / PAGE];
        if entry.as_mut().and_then(Arc::get_mut).is_none() {
            let len = PAGE.min(self.columns * self.rows - i / PAGE * PAGE);
            let lease = reserve(len * SLOT_BYTES + size_of::<Page>() + 16)?;
            let slots = match entry {
                Some(old) => old.slots.clone(),
                None => vec![Address::default(); len].into_boxed_slice(),
            };
            *entry = Some(Arc::new(Page {
                slots,
                _lease: lease,
            }));
        }
        let page = entry
            .as_mut()
            .and_then(Arc::get_mut)
            .ok_or(SceneError::Layout)?;
        Ok(&mut page.slots[i % PAGE])
    }

    /// A covered coordinate returns the cell owning the merged rectangle.
    pub fn cell(&self, column: usize, row: usize) -> Option<&Cell> {
        if column >= self.columns || row >= self.rows {
            return None;
        }
        let i = row * self.columns + column;
        let slot = self.at(i)?;
        self.at(slot.owner.unwrap_or(i))?.cell.as_deref()
    }

    /// Actual populated cells, excluding duplicate merged addresses.
    pub fn cells(&self) -> impl Iterator<Item = (usize, usize, &Cell)> {
        self.snapshot_cells().filter(|(_, _, cell)| cell.active)
    }

    // A cleared merge must still own the covered addresses on the next tick.
    pub(super) fn snapshot_cells(&self) -> impl Iterator<Item = (usize, usize, &Cell)> {
        self.pages
            .iter()
            .enumerate()
            .filter_map(|(p, page)| Some((p, page.as_deref()?)))
            .flat_map(move |(p, page)| {
                page.slots.iter().enumerate().filter_map(move |(i, slot)| {
                    let offset = p * PAGE + i;
                    Some((
                        offset % self.columns,
                        offset / self.columns,
                        slot.cell
                            .as_deref()
                            .filter(|c| c.active || c.across > 1 || c.down > 1)?,
                    ))
                })
            })
    }

    pub(super) fn apply(&mut self, row: &Row<'_>, edit: &TableEdit) -> Result<(), SceneError> {
        if edit.action == TableAction::Set {
            use TableField::*;
            for &(field, col) in &edit.fields {
                let v = row.at(col);
                match field {
                    Position => {
                        let name = row.string(col).unwrap_or("").to_ascii_lowercase();
                        if matches!(
                            name.split_once('_'),
                            Some(("top" | "middle" | "bottom", "left" | "center" | "right"))
                        ) {
                            self.position = name.into();
                        }
                    }
                    Bgcolor => self.fill = row.color(col),
                    FrameColor => self.frame = row.color(col),
                    BorderColor => self.border = row.color(col),
                    FrameWidth if (0. ..=12.).contains(&v) => self.frame_width = v,
                    BorderWidth if (0. ..=12.).contains(&v) => self.border_width = v,
                    _ => {}
                }
            }
            return Ok(());
        }
        let coord = |i: usize| {
            edit.coords
                .get(i)
                .and_then(|&field| integer(row.at(field)))
                .and_then(|n| usize::try_from(n).ok())
        };
        let (Some(x), Some(y)) = (coord(0), coord(1)) else {
            return Ok(());
        };
        let (Some(right), Some(bottom)) = (
            if edit.coords.len() > 2 {
                coord(2)
            } else {
                Some(x)
            },
            if edit.coords.len() > 3 {
                coord(3)
            } else {
                Some(y)
            },
        ) else {
            return Ok(());
        };
        if x > right || y > bottom || right >= self.columns || bottom >= self.rows {
            return Ok(());
        }
        let columns = self.columns;
        let id = y * columns + x;
        let range = || (y..=bottom).flat_map(move |r| (x..=right).map(move |c| r * columns + c));
        match edit.action {
            TableAction::Merge => {
                if (x == right && y == bottom)
                    || range().any(|i| self.at(i).is_some_and(|slot| slot.owner.is_some()))
                {
                    return Ok(());
                }
                let cell = Arc::make_mut(self.edit(id)?.cell.get_or_insert_with(Default::default));
                cell.across = right - x + 1;
                cell.down = bottom - y + 1;
                for i in range() {
                    let slot = self.edit(i)?;
                    slot.owner = Some(id);
                    if i != id {
                        slot.cell = None;
                    }
                }
            }
            TableAction::Clear => {
                for i in range() {
                    let Some(slot) = self.at(i) else { continue };
                    let owner = slot.owner.unwrap_or(i);
                    if self
                        .at(owner)
                        .and_then(|s| s.cell.as_ref())
                        .is_some_and(|c| c.active)
                    {
                        if let Some(cell) = &mut self.edit(owner)?.cell {
                            Arc::make_mut(cell).clear();
                        }
                    }
                }
            }
            TableAction::Cell | TableAction::Patch => {
                if self
                    .at(id)
                    .and_then(|s| s.owner)
                    .is_some_and(|owner| owner != id)
                {
                    return Ok(());
                }
                Arc::make_mut(self.edit(id)?.cell.get_or_insert_with(Default::default))
                    .write(row, edit)?;
            }
            TableAction::Set => {}
        }
        Ok(())
    }
}
