//! Optional native projection of an indicator's drawing columns. A chart
//! keeps one tracker per formula instance, replacing it on changes of symbol,
//! program or input clock. Plain indicator and alert sessions own no tracker.
//!
//! Keep the committed prefix here and pass a live point to `preview`. Time
//! projection, clipping, scaling and label placement belong to the chart.
mod commands;
mod row;
mod snapshot;
mod table;
pub use table::{Cell, Table};

use super::{
    parser::{Extension, ObjectPlan, ObjectPool, ObjectStyle, Typography},
    CompiledFormula, FormulaRuntimeError,
};
use crate::memory::Reservation;
use crate::series::IndicatorPoint;
use std::{collections::VecDeque, sync::Arc};

#[derive(Debug, thiserror::Error)]
/// Failure to project a point or allocate a scene. Formula-level failures are reported separately
/// by `SceneState::error`.
pub enum SceneError {
    #[error("Chart drawing memory budget exceeded")]
    /// The required buffers could not be reserved within the drawing memory budget.
    Budget,
    #[error("Drawing plan or point does not match the compiled formula")]
    /// The program, point layout, object limits or encoded event data were inconsistent.
    Layout,
    #[error("Expected strictly increasing chart times. Use sync for corrections")]
    /// A point or prefix boundary conflicts with the current history clock.
    Time,
}

fn reserve(bytes: usize) -> Result<Reservation, SceneError> {
    Reservation::new(bytes).map_err(|_| SceneError::Budget)
}

/// An exact candle is validated against the prefix visible at the command.
/// `row` is local to this buffer. `BarIndex` is always the absolute index
/// emitted by the source (and can be outside a cropped window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// A missing horizontal coordinate. The handle can remain live without a drawable point.
    Missing,
    /// A UTC time matching a candle in the history prefix visible to the event.
    BarTime {
        /// UTC Unix milliseconds of the matched candle.
        time: i64,
        /// Zero-based row in this tracker's history, including the current candle.
        row: usize,
    },
    /// Exact UTC Unix milliseconds, with projection left to the host even between candles.
    Timestamp(i64),
    /// Absolute bar index. New anchors can be 10,000 bars back through 500 bars ahead relative to
    /// the event's index.
    BarIndex(i64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// An unprojected drawing coordinate. The host converts time and price to screen coordinates.
pub struct Vertex {
    /// Horizontal position and its underlying coordinate system.
    pub x: Anchor,
    /// Unscaled vertical value. A hidden vertex or bar-relative label can have no price.
    pub price: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Stable identity of an object in a particular scene. Look up the handle again after a deletion
/// or pool eviction.
pub struct Handle {
    /// Zero-based index in the drawing plan's pools.
    pub pool: usize,
    /// Integer key within the pool, represented exactly by the numeric event operand.
    pub key: i64,
}

#[derive(Debug, Clone)]
/// Geometry after interpreting drawing commands and before host projection.
pub enum Geometry {
    /// Line through two vertices. The appearance controls extension beyond the endpoints.
    Line(Vertex, Vertex),
    /// Rectangle defined by two opposite corners.
    Box(Vertex, Vertex),
    /// Single label anchor. Its appearance determines vertical placement.
    Label(Vertex),
    /// Ordered path whose missing vertices remain explicit.
    Polyline {
        /// Shared array of at most 10,000 vertices.
        points: Arc<[Vertex]>,
        /// Request smooth interpolation through the path.
        curved: bool,
        /// Connect the final vertex back to the first.
        closed: bool,
    },
    /// Fill between live line handles. Resolve both against the same snapshot.
    Linefill(Handle, Handle),
    /// Shared screen-anchored table with independently populated cells.
    Table(Arc<Table>),
}

/// Resolved visual attributes. Color strings carry the host paint, including
/// an optional alpha component. The host applies the final pixel scaling.
#[derive(Debug, Clone)]
pub struct Appearance {
    /// Primary paint such as the line stroke or border.
    pub color: Arc<str>,
    /// Optional paint for the interior of a filled shape.
    pub fill: Option<Arc<str>>,
    /// Line or border thickness in pixels.
    pub width: u8,
    /// Dashed appearance used when no explicit stroke code is set.
    pub dashed: bool,
    /// Stroke code in solid, dotted, dashed, left-arrow, right-arrow, both-arrows order.
    pub stroke_style: Option<u8>,
    /// Direction in which the host should continue a line or box.
    pub extend: Extension,
    /// Whether a label prefers placement above the anchor.
    pub above: bool,
    /// Optional glyph code from 0 through 20 using the label order in `ObjectStyle`.
    pub label_style: Option<u8>,
    /// Label position code. Zero uses price, one selects above the bar, two below it.
    pub yloc: Option<u8>,
    /// Resolved text of the label or box.
    pub text: Option<Arc<str>>,
    /// Optional foreground paint for the text.
    pub text_color: Option<Arc<str>>,
    /// Hover text, if supplied.
    pub tooltip: Option<Arc<str>>,
    /// Direct text style values after applying the event's overrides.
    pub typography: Typography,
}

impl Appearance {
    fn from_pool(pool: &ObjectPool) -> Self {
        let mut out = Self {
            color: pool.color.as_str().into(),
            fill: None,
            width: 1,
            dashed: false,
            stroke_style: pool.stroke_style,
            extend: pool.extend.unwrap_or(Extension::None),
            above: false,
            label_style: None,
            yloc: None,
            text: None,
            text_color: None,
            tooltip: None,
            typography: pool.typography,
        };
        match &pool.style {
            ObjectStyle::Box {
                width,
                dashed,
                fill,
                text,
                text_color,
            } => {
                out.width = *width;
                out.dashed = *dashed;
                out.fill = Some(fill.as_str().into());
                out.text = text.as_deref().map(Into::into);
                out.text_color = text_color.as_deref().map(Into::into);
            }
            ObjectStyle::Label {
                text,
                above,
                label_style,
                yloc,
                tooltip,
            } => {
                out.text = Some(text.as_str().into());
                out.tooltip = tooltip.as_deref().map(Into::into);
                out.above = *above;
                out.label_style = *label_style;
                out.yloc = *yloc;
            }
            ObjectStyle::Line { width, dashed } | ObjectStyle::Polyline { width, dashed, .. } => {
                out.width = *width;
                out.dashed = *dashed;
                if let ObjectStyle::Polyline { fill, .. } = &pool.style {
                    out.fill = Some(fill.as_str().into());
                }
            }
            _ => {}
        }
        out
    }
}

#[derive(Debug, Clone)]
/// A live object with resolved geometry and appearance in a scene snapshot.
pub struct Drawing {
    /// Identity used for updates, deletion and line-fill dependencies.
    pub id: Handle,
    /// Whether the formula explicitly requests the main price pane.
    pub force_overlay: bool,
    /// Anchors or table content for this object.
    pub geometry: Geometry,
    /// Visual attributes resolved from the pool and subsequent commands.
    pub style: Appearance,
    // Retain the selected axis even when every coordinate is currently NA.
    xloc: Option<u8>,
    payload: Option<Arc<Reservation>>,
}

impl Drawing {
    fn charge(&mut self) -> Result<(), SceneError> {
        let bytes = self.style.text.as_ref().map_or(0, |s| s.len())
            + self.style.tooltip.as_ref().map_or(0, |s| s.len())
            + match &self.geometry {
                Geometry::Polyline { points, .. } => size_of_val(&**points),
                _ => 0,
            };
        self.payload = if bytes == 0 {
            None
        } else {
            Some(Arc::new(reserve(bytes)?))
        };
        Ok(())
    }
}

type Pool = Arc<VecDeque<Arc<Drawing>>>;

/// Snapshot with read-only access. Unchanged pools, drawings and table pages
/// are shared. It is safe to keep a frame while preparing the next one.
#[derive(Debug)]
pub struct SceneState {
    pools: Vec<Pool>,
    bars: usize,
    last: Option<i64>,
    error: Option<FormulaRuntimeError>,
    _slots: Reservation,
}

impl SceneState {
    fn empty(plan: &ObjectPlan) -> Result<Self, SceneError> {
        use super::parser::objects::{MAX_PER_KIND, MAX_POLYLINES, MAX_TABLES, MAX_TABLE_CELLS};
        let mut bytes = plan.pools.len() * (size_of::<Pool>() + 64);
        let mut cells_left = MAX_TABLE_CELLS;
        for (i, p) in plan.pools.iter().enumerate() {
            let limit = match p.style {
                ObjectStyle::Table { .. } => MAX_TABLES,
                ObjectStyle::Polyline { .. } => MAX_POLYLINES,
                _ => MAX_PER_KIND,
            };
            let used: usize = plan.pools[..i]
                .iter()
                .filter(|q| std::mem::discriminant(&q.style) == std::mem::discriminant(&p.style))
                .map(|q| q.capacity)
                .sum();
            if p.capacity == 0 || p.capacity > limit - used {
                return Err(SceneError::Layout);
            }
            bytes += p.capacity * (size_of::<Drawing>() + 160);
            if let ObjectStyle::Table { columns, rows, .. } = &p.style {
                let count = columns.checked_mul(*rows).ok_or(SceneError::Layout)?;
                if count == 0 || count > cells_left / p.capacity {
                    return Err(SceneError::Layout);
                }
                cells_left -= count * p.capacity;
                bytes += table::directory_bytes(count) * p.capacity;
            }
        }
        let slots = reserve(bytes)?;
        Ok(Self {
            pools: plan
                .pools
                .iter()
                .map(|_| Arc::new(VecDeque::new()))
                .collect(),
            bars: 0,
            last: None,
            error: None,
            _slots: slots,
        })
    }

    fn fork(&self) -> Result<Self, SceneError> {
        Ok(Self {
            _slots: reserve(self._slots.bytes())?,
            pools: self.pools.clone(),
            bars: self.bars,
            last: self.last,
            error: self.error.clone(),
        })
    }

    /// Number of processed points in this snapshot, including a preview point when present.
    pub fn bars(&self) -> usize {
        self.bars
    }
    /// Opening time of the last processed candle in UTC Unix milliseconds, or none before the
    /// first point.
    pub fn time(&self) -> Option<i64> {
        self.last
    }
    /// Runtime fault of the latest point. A faulted point advances the clock without applying its
    /// drawing commands.
    pub fn error(&self) -> Option<&FormulaRuntimeError> {
        self.error.as_ref()
    }

    /// Live objects in creation order, oldest first. An update in place
    /// never changes the order. A stale handle resolves to None.
    pub fn objects(&self, pool: usize) -> impl DoubleEndedIterator<Item = &Drawing> {
        self.pools
            .get(pool)
            .into_iter()
            .flat_map(|p| p.iter().map(AsRef::as_ref))
    }

    /// Find a live object by pool and key. A stale handle or unknown pool returns none.
    pub fn get(&self, id: Handle) -> Option<&Drawing> {
        self.objects(id.pool).find(|d| d.id.key == id.key)
    }

    /// At each screen position the newest table wins. A main-pane
    /// indicator can pass None to consider local and forced overlays together.
    pub fn panel(&self, position: &str, overlay: Option<bool>) -> Option<&Drawing> {
        self.pools
            .iter()
            .flat_map(|pool| pool.iter())
            .map(AsRef::as_ref)
            .filter(|d| {
                overlay.is_none_or(|v| v == d.force_overlay)
                    && matches!(&d.geometry,Geometry::Table(t) if t.position.as_ref()==position)
            })
            .filter(|d| d.id.key > -1)
            .reduce(|a, b| if b.id.key > a.id.key { b } else { a })
    }

    fn apply(
        &mut self,
        plan: &ObjectPlan,
        p: &IndicatorPoint,
        history: row::History<'_>,
    ) -> Result<(), SceneError> {
        if self.last.is_some_and(|time| time >= p.time) {
            return Err(SceneError::Time);
        }
        self.error = p.formula_error().cloned();
        if self.error.is_none() {
            row::Row::new(plan, p, history, self.bars).apply(self)?;
        }
        self.bars += 1;
        self.last = Some(p.time);
        Ok(())
    }
}

/// One checkpoint suffices for recent corrections. Older changes replay
/// only the caller's prefix. No point history or price arrays are retained.
pub struct SceneTracker {
    program: Arc<CompiledFormula>,
    state: SceneState,
    checkpoint: Option<SceneState>,
    // Only exact BAR_TIME pools need a calendar. No copies on preview.
    times: Option<Vec<i64>>,
    clock_budget: Reservation,
}

impl SceneTracker {
    /// Allocate an empty tracker after validating the program's pool counts, capacities and table
    /// addresses. Keep a separate tracker per formula stream.
    pub fn new(program: Arc<CompiledFormula>) -> Result<Self, SceneError> {
        let plan = &program.object_plan;
        if plan.pools.len() > super::parser::objects::MAX_POOLS
            || plan.commands.len() > super::parser::objects::MAX_COMMANDS
        {
            return Err(SceneError::Layout);
        }
        let needs_times = plan.pools.iter().any(|pool| {
            pool.index_base.is_none()
                && !pool.timestamp
                && matches!(
                    pool.style,
                    ObjectStyle::Box { .. }
                        | ObjectStyle::Line { .. }
                        | ObjectStyle::Polyline { .. }
                        | ObjectStyle::Label { .. }
                )
        });
        Ok(Self {
            state: SceneState::empty(plan)?,
            checkpoint: None,
            program,
            times: needs_times.then(Vec::new),
            clock_budget: reserve(0)?,
        })
    }

    /// Drawing layout used to decode the full indicator point stream.
    pub fn plan(&self) -> &ObjectPlan {
        &self.program.object_plan
    }
    /// Most recently committed snapshot. Live previews leave this state intact.
    pub fn state(&self) -> &SceneState {
        &self.state
    }

    /// Forget history, drawings, runtime faults and the correction checkpoint. The compiled
    /// drawing plan and allocated clock capacity are retained.
    pub fn reset(&mut self) {
        self.checkpoint = None;
        self.state.last = None;
        self.state.error = None;
        self.state.bars = 0;
        for pool in &mut self.state.pools {
            *pool = Arc::new(VecDeque::new());
        }
        if let Some(times) = &mut self.times {
            times.clear();
        }
    }

    fn ensure_clock(&mut self, n: usize) -> Result<(), SceneError> {
        if let Some(times) = &mut self.times {
            if times.capacity() < n {
                let cap = n
                    .checked_next_power_of_two()
                    .ok_or(SceneError::Budget)?
                    .max(64);
                self.clock_budget
                    .resize(cap.saturating_mul(size_of::<i64>()))
                    .map_err(|_| SceneError::Budget)?;
                times
                    .try_reserve_exact(cap - times.len())
                    .map_err(|_| SceneError::Budget)?;
            }
        }
        Ok(())
    }

    fn validate(&self, point: &IndicatorPoint) -> Result<(), SceneError> {
        if (point.len as usize != self.program.outputs.len()
            || point.values.len() < point.len as usize)
            && point.formula_error().is_none()
        {
            return Err(SceneError::Layout);
        }
        Ok(())
    }

    /// Evaluate a disposable live frame against the last confirmed state.
    pub fn preview(&self, point: &IndicatorPoint) -> Result<SceneState, SceneError> {
        self.validate(point)?;
        let mut frame = self.state.fork()?;
        frame.apply(
            self.plan(),
            point,
            row::History::Times(self.times.as_deref().unwrap_or_default()),
        )?;
        Ok(frame)
    }

    /// Return false for a duplicate or stale close. Errors never partially
    /// install a frame. Runtime faults remain visible on the returned state.
    pub fn commit(&mut self, point: &IndicatorPoint) -> Result<bool, SceneError> {
        if self.state.last.is_some_and(|t| point.time <= t) {
            return Ok(false);
        }
        let next = self.preview(point)?;
        self.ensure_clock(next.bars)?;
        if let Some(times) = &mut self.times {
            times.push(point.time);
        }
        if next.bars % 256 == 0 {
            self.checkpoint = next.fork().ok();
        }
        self.state = next;
        Ok(true)
    }

    /// Replace confirmed history from the earliest changed row. Pass 0
    /// after prepending, switching symbols, or changing the time axis.
    /// A shorter slice rewinds. A failed rebuild leaves the old chart intact.
    pub fn sync(
        &mut self,
        points: &[IndicatorPoint],
        first_changed: usize,
    ) -> Result<(), SceneError> {
        let unchanged = first_changed.min(points.len()).min(self.state.bars);
        let prefix = if unchanged == self.state.bars {
            Some(&self.state)
        } else {
            self.checkpoint.as_ref().filter(|p| p.bars <= unchanged)
        };
        let mut next = match prefix {
            Some(p) => p.fork()?,
            None => SceneState::empty(self.plan())?,
        };
        let start = next.bars;
        if start != 0 && next.last != Some(points[start - 1].time) {
            return Err(SceneError::Time);
        }
        let mut checkpoint = None;
        for i in start..points.len() {
            self.validate(&points[i])?;
            if i + 1 == points.len() || (i != 0 && i % 256 == 0) {
                checkpoint = next.fork().ok();
            }
            next.apply(self.plan(), &points[i], row::History::Points(&points[..i]))?;
        }
        self.ensure_clock(next.bars)?;
        if let Some(times) = &mut self.times {
            times.truncate(start);
            times.extend(points[start..].iter().map(|p| p.time));
        }
        if checkpoint.is_some() || self.checkpoint.as_ref().is_some_and(|c| c.bars > unchanged) {
            self.checkpoint = checkpoint;
        }
        self.state = next;
        Ok(())
    }
}
