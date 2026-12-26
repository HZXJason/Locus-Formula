//! State for queried drawing pools. Use the existing fixed bank and snapshot
//! boundary. Store each supplied X value and its absolute chart index.
//! Price extrapolation uses bar spacing even across overnight/session gaps.
use super::{Change, IrOp, Ring};
use crate::formula::parser::objects::queries::{Axis, Edit, Port, Property, Query, ROW_WIDTH};
use std::collections::VecDeque;

const KEY: usize = 0;
const TIME1: usize = 1;
const Y1: usize = 2;
const TIME2: usize = 3;
const Y2: usize = 4;
// A label has no second price. Store its optional location here so a
// subsequent SET can clear Y without losing the anchor, even after COPY.
const LABEL_YLOC: usize = Y2;
const INDEX1: usize = 5;
const INDEX2: usize = 6;
const TEXT: usize = 7;
const AXIS: usize = 8;
// Link rows store only a key and two references. Geometry is always
// resolved from the referenced drawings by the chart.
const LINE1: usize = 1;
const LINE2: usize = 2;

fn exact(x: f64) -> bool {
    x.abs() <= 9_007_199_254_740_991. && x.fract() == 0.
}

// Only needed for an expression other than the current bar's time. Runs
// preserve exact membership in irregular or gapped history. Each completed
// run spans at least two bars. A time outside the retained prefix is rejected.
const RUNS: usize = 5_001;

#[derive(Debug, Clone, Copy)]
struct Run {
    start: i64,
    first: usize,
    stride: i64,
}

#[derive(Debug)]
pub(super) struct Timeline {
    runs: VecDeque<Run>,
}

impl Clone for Timeline {
    fn clone(&self) -> Self {
        let mut runs = VecDeque::with_capacity(self.runs.capacity());
        runs.extend(self.runs.iter().copied());
        Self { runs }
    }
}

fn needs_times(ops: &[IrOp]) -> bool {
    ops.iter().any(
        |op| matches!(op,IrOp::ListWrite {change: Change::Draw { edit, axis: Axis::BarTime, .. }, ..} if edit.needs_times(ops)),
    )
}

pub(in super::super) fn budget(ops: &[IrOp]) -> usize {
    if needs_times(ops) {
        RUNS * size_of::<Run>() * 4
    } else {
        0
    }
}

impl Timeline {
    pub(super) fn new(ops: &[IrOp]) -> Self {
        let cap = if needs_times(ops) { RUNS } else { 0 };
        Self {
            runs: VecDeque::with_capacity(cap),
        }
    }

    pub(super) fn reset(&mut self) {
        self.runs.clear();
    }

    pub(super) fn push(&mut self, time: i64, index: usize) {
        if self.runs.capacity() == 0 {
            return;
        }
        if let Some(last) = self.runs.back_mut() {
            if let Some(delta) = time.checked_sub(last.start).filter(|x| *x > 0) {
                if last.stride == 0 {
                    last.stride = delta;
                    return;
                }
                if last.stride.checked_mul((index - last.first) as i64) == Some(delta) {
                    return;
                }
            }
        }
        if self.runs.len() == RUNS {
            self.runs.pop_front();
        }
        self.runs.push_back(Run {
            start: time,
            first: index,
            stride: 0,
        });
    }
}

#[derive(Clone, Copy)]
pub(super) struct Clock<'a> {
    pub(super) times: &'a Timeline,
    pub(super) endpoint_loops: &'a [bool],
    pub(super) loop_steps: usize,
    pub(super) index: usize,
    pub(super) time: i64,
}

impl Clock<'_> {
    fn position(self, stamp: f64, axis: Axis) -> Option<f64> {
        if axis == Axis::Timestamp {
            // UTC anchors have no fixed bar index. Never look at a future
            // candle or synthesize a price from a projected screen position.
            return exact(stamp).then_some(f64::NAN);
        }
        if axis == Axis::BarIndex {
            // These are geometric anchors, never indices into the price buffer.
            let offset = stamp - self.index as f64;
            return (exact(stamp) && (-10_000.0..=500.0).contains(&offset)).then_some(stamp);
        }
        if !exact(stamp) {
            return None;
        }
        let t = stamp as i64;
        if t == self.time {
            return Some(self.index as f64);
        }
        if t > self.time {
            return None;
        }
        let runs = &self.times.runs;
        let end = runs.partition_point(|r| r.start <= t);
        let run = runs.get(end.checked_sub(1)?)?;
        let delta = t.checked_sub(run.start)?;
        if delta == 0 {
            return Some(run.first as f64);
        }
        if run.stride <= 0 || delta % run.stride != 0 {
            return None;
        }
        let offset = usize::try_from(delta / run.stride).ok()?;
        let index = run.first.checked_add(offset)?;
        (index < runs.get(end).map_or(self.index, |r| r.first)).then_some(index as f64)
    }
}

impl Ring {
    // Drawing rows are contiguous in creation order. Replacement keeps age.
    fn row(&self, i: usize) -> usize {
        self.base + i * ROW_WIDTH
    }

    // Both inputs are in creation order. Merge backwards into the fixed
    // storage of the read-only list, without a temporary array or sorting.
    pub(super) fn merge_drawing_keys(&mut self, cells: &mut [f64], drawings: Ring, reset: bool) {
        let mut left = if reset { 0 } else { self.len };
        let mut right = drawings.len;
        debug_assert_eq!(self.start, 0);
        debug_assert!(left + right <= self.capacity);
        self.len = left + right;
        while right > 0 {
            let key = cells[drawings.row(right - 1) + KEY];
            let dst = self.base + left + right - 1;
            if left > 0 && cells[self.base + left - 1] > key {
                left -= 1;
                cells[dst] = cells[self.base + left];
            } else {
                right -= 1;
                cells[dst] = key;
            }
        }
    }

    fn lookup(&self, cells: &[f64], key: f64) -> Option<usize> {
        if !exact(key) {
            return None;
        }
        (0..self.len)
            .rev()
            .map(|i| self.row(i))
            .find(|&base| cells[base + KEY] == key)
    }

    // Automatic IDs increase in creation order, including multiple
    // constructors in the same bar. Edits never re-sort them.
    fn has_auto(&self, cells: &[f64], key: f64, merged: bool) -> bool {
        let stride = if merged { 1 } else { ROW_WIDTH };
        let mut lo = 0;
        let mut hi = self.len;
        while lo < hi {
            let mid = (lo + hi) / 2;
            let value = cells[self.base + mid * stride + KEY];
            if value == key {
                return true;
            }
            if value < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        false
    }

    pub(super) fn retain_fills(
        &mut self,
        cells: &mut [f64],
        parents: [Ring; 2],
        merged: [bool; 2],
    ) {
        let mut kept = 0;
        for offset in 0..self.len {
            let row = self.row(offset);
            if parents[0].has_auto(cells, cells[row + LINE1], merged[0])
                && parents[1].has_auto(cells, cells[row + LINE2], merged[1])
            {
                if kept != offset {
                    cells.copy_within(row..row + ROW_WIDTH, self.row(kept));
                }
                kept += 1;
            }
        }
        self.len = kept;
    }

    fn erase(&mut self, cells: &mut [f64], base: usize) {
        let end = self.row(self.len);
        cells.copy_within(base + ROW_WIDTH..end, base);
        self.len -= 1;
    }

    fn put(&mut self, cells: &mut [f64], entry: &[f64; ROW_WIDTH]) {
        let base = self.lookup(cells, entry[KEY]).unwrap_or_else(|| {
            if self.len == self.capacity {
                self.erase(cells, self.row(0));
            }
            let at = self.row(self.len);
            self.len += 1;
            at
        });
        cells[base..base + ROW_WIDTH].copy_from_slice(entry);
    }

    pub(super) fn drawing_edit(
        &mut self,
        edit: Edit,
        axis: Axis,
        auto_ids: bool,
        cells: &mut [f64],
        regs: &[f64],
        clock: Clock<'_>,
    ) -> Option<()> {
        let value = |r: u32| regs[r as usize];
        let optional = |r: Port| r.get().map(value);
        // A missing coordinate can be filled in later. Other invalid
        // coordinates still reject the whole edit, including style.
        let valid_price =
            |n: f64, located: bool| n.is_finite() || ((auto_ids || located) && n.is_nan());
        let mode =
            |choice: Port, fallback: f64| Axis::from_code(optional(choice).unwrap_or(fallback));
        let position = |t: f64, axis: Axis| {
            if auto_ids && t.is_nan() {
                Some(f64::NAN)
            } else {
                clock.position(t, axis)
            }
        };
        match edit {
            Edit::Clear => self.len = 0,
            Edit::Touch(key) => {
                self.lookup(cells, value(key))?;
            }
            Edit::Create(key) => {
                // Geometry and table cells are already captured as versioned
                // columns. Only the live IDs need native storage.
                if !exact(value(key)) {
                    return None;
                }
                let mut row = [f64::NAN; ROW_WIDTH];
                row[KEY] = value(key);
                self.put(cells, &row);
            }
            Edit::Link(key, first, second) => {
                let (key, a, b) = (value(key), value(first), value(second));
                if !exact(key) || !exact(a) || !exact(b) || a == b {
                    return None;
                }
                // A replacement is a fresh ID at the end of the collection.
                if let Some(at) = (0..self.len).map(|i| self.row(i)).find(|&i| {
                    let pair = (cells[i + LINE1], cells[i + LINE2]);
                    pair == (a, b) || pair == (b, a)
                }) {
                    self.erase(cells, at);
                }
                let mut row = [f64::NAN; ROW_WIDTH];
                row[KEY] = key;
                row[LINE1] = a;
                row[LINE2] = b;
                self.put(cells, &row);
            }
            Edit::Delete(key) => {
                let at = self.lookup(cells, value(key))?;
                self.erase(cells, at);
            }
            Edit::Copy(key, target) => {
                let target = value(target);
                if !exact(target) || target == value(key) {
                    return None;
                }
                let at = self.lookup(cells, value(key))?;
                // Snapshot before any possible eviction of the source.
                let mut entry = [0.; ROW_WIDTH];
                entry.copy_from_slice(&cells[at..at + ROW_WIDTH]);
                entry[KEY] = target;
                self.put(cells, &entry);
            }
            Edit::Put {
                key,
                xloc,
                width,
                extend,
                time,
                price,
                end,
                text,
                yloc,
            } => {
                let (key, start, a) = (value(key), value(time), value(price));
                let location = optional(yloc);
                let label = end.is_none();
                let (end, b) = end.map_or((start, location.unwrap_or(f64::NAN)), |[x, y]| {
                    (value(x), value(y))
                });
                if !exact(key)
                    || optional(width).is_some_and(|n| n.fract() != 0. || !(1.0..=6.).contains(&n))
                    || optional(extend).is_some_and(|x| x.fract() != 0. || !(0.0..=3.).contains(&x))
                    || !valid_price(a, location.is_some())
                    || (!label && !valid_price(b, false))
                {
                    return None;
                }
                let axis = mode(xloc, axis as u8 as f64)?;
                let i = position(start, axis)?;
                let j = if start == end {
                    i
                } else {
                    position(end, axis)?
                };
                self.put(
                    cells,
                    &[
                        key,
                        start,
                        a,
                        end,
                        b,
                        i,
                        j,
                        optional(text).unwrap_or(f64::NAN),
                        axis as u8 as f64,
                    ],
                );
            }
            Edit::Set {
                key,
                xloc,
                x1,
                y1,
                x2,
                y2,
                text,
                width,
                dashed,
                above,
                extend,
                label_yloc,
            } => {
                let at = self.lookup(cells, value(key))?;
                if optional(width).is_some_and(|n| n.fract() != 0. || !(1.0..=6.).contains(&n))
                    || optional(dashed).is_some_and(|x| !x.is_finite())
                    || optional(above).is_some_and(|x| !x.is_finite())
                    || optional(extend).is_some_and(|x| x.fract() != 0. || !(0.0..=3.).contains(&x))
                {
                    return None;
                }
                // Validate every changed coordinate before mutating the row.
                let a = optional(y1).unwrap_or(cells[at + Y1]);
                let b = match label_yloc {
                    Some(port) => optional(port).unwrap_or(cells[at + LABEL_YLOC]),
                    None => optional(y2).unwrap_or(cells[at + Y2]),
                };
                if !valid_price(a, label_yloc.is_some() && b.is_finite())
                    || (label_yloc.is_none() && !valid_price(b, false))
                {
                    return None;
                }
                let axis = mode(xloc, cells[at + AXIS])?;
                let (start, i) = match optional(x1) {
                    Some(t) => (t, position(t, axis)?),
                    None => (cells[at + TIME1], cells[at + INDEX1]),
                };
                let (end, j) = match optional(x2) {
                    Some(t) => (t, position(t, axis)?),
                    None => (cells[at + TIME2], cells[at + INDEX2]),
                };
                cells[at + AXIS] = axis as u8 as f64;
                cells[at + TIME1] = start;
                cells[at + TIME2] = end;
                cells[at + INDEX1] = i;
                cells[at + INDEX2] = j;
                cells[at + Y1] = a;
                cells[at + Y2] = b;
                if let Some(t) = optional(text) {
                    cells[at + TEXT] = t;
                }
            }
        }
        Some(())
    }

    pub(super) fn drawing_read(&self, query: Query, cells: &[f64], regs: &[f64]) -> Option<f64> {
        let value = |r: u32| regs[r as usize];
        Some(match query {
            Query::Count => self.len as f64,
            Query::Key(r) => {
                let offset = value(r);
                let pos = if offset < 0. {
                    self.len as f64 + offset
                } else {
                    offset
                };
                let i = self.index(pos)?;
                cells[self.row(i) + KEY]
            }
            Query::Exists(r) => f64::from(self.lookup(cells, value(r)).is_some() as u8),
            Query::Get(r, prop) => {
                let at = self.lookup(cells, value(r))?;
                let i = match prop {
                    Property::Line1 => LINE1,
                    Property::Line2 => LINE2,
                    Property::X1 => TIME1,
                    Property::Y1 => Y1,
                    Property::X2 => TIME2,
                    Property::Y2 => Y2,
                    Property::Index1 => INDEX1,
                    Property::Index2 => INDEX2,
                    Property::Axis => AXIS,
                    Property::Text => TEXT,
                };
                cells[at + i]
            }
            Query::Price(r, where_at) => {
                let at = self.lookup(cells, value(r))?;
                let x = value(where_at);
                let a = cells[at + INDEX1];
                let b = cells[at + INDEX2];
                if a == b || !exact(x) {
                    return None;
                }
                let y = cells[at + Y1];
                y + (cells[at + Y2] - y) * ((x - a) / (b - a))
            }
        })
    }
}
