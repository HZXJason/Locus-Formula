//! A formula owns its cell bank. Static layouts (matrices, archives
//! and drawing queries) precede growable lists, maps and record pools. A record
//! handle is a pool-relative offset, so growth cannot invalidate aliases.
use super::{is_truthy, windows, FormulaStreamingIndicator, IndicatorPoint, IrOp};
use crate::formula::parser::lists::{identity, max_list_cells, Change, IndexKind, Kind};
use crate::formula::parser::RaiseReason;
use crate::formula::request::{Export, ListEvent};
use crate::model::Bar;
mod drawings;
mod edits;
mod exports;
mod history;
mod maps;
mod matrices;
mod order;
mod queries;
mod repeat;
mod slices;
mod storage;
mod ticks;
use super::strings::{Arena, Frame};
use crate::formula::parser::objects::queries::{MAX_DRAWING_CELLS, ROW_WIDTH};
pub(super) use drawings::budget as drawing_budget;
use drawings::{Clock, Timeline};
use storage::Cells;
pub(super) use storage::{banks, GrowthPlan};
use ticks::Pending;
#[derive(Debug, Default, Clone)]
struct Session {
    ticks: Pending,
    arena: Option<Box<Arena>>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Ring {
    base: usize,
    // Private rings for child collection fields precede the archive.
    child_base: u32,
    child_row: bool,
    capacity: usize,
    // Zero for fixed spans. For elastic rings capacity is the actual
    // allocation and limit is the declared upper bound.
    limit: usize,
    extra_bank: bool,
    start: usize,
    len: usize,
    shape: [u16; 2],
    slice: Option<slices::Slice>,
    // No request session means a missing reference. A valid session
    // always resets the list, even when no constituent was published.
    missing: bool,
}

impl Ring {
    /// Import directly into the normal list bank, including the isolated
    /// preview bank. Never shift a full list and lose the first intrabar.
    fn import(rings: &mut [Self], cells: &mut Cells, root: usize, event: ListEvent) {
        if cells.denied {
            return;
        }
        match event {
            ListEvent::Missing | ListEvent::Reset(_) => {
                rings[root].missing = matches!(event, ListEvent::Missing);
                rings[root].shape = if let ListEvent::Reset(shape) = event {
                    shape
                } else {
                    [0, 0]
                };
                rings[root].start = 0;
                rings[root].len = 0;
            }
            ListEvent::Child(index, shape) => {
                if index >= rings[root].capacity {
                    Self::import(rings, cells, root, ListEvent::Missing);
                    return;
                }
                let value = if let Some(shape) = shape {
                    let id = rings[root].child_base as usize + index;
                    Self::import(rings, cells, id, ListEvent::Reset(shape));
                    id as f64
                } else {
                    f64::NAN
                };
                Self::import(rings, cells, root, ListEvent::Write(index, value));
            }
            ListEvent::ChildWrite(index, offset, value) => {
                if index < rings[root].capacity {
                    let id = rings[root].child_base as usize + index;
                    Self::import(rings, cells, id, ListEvent::Write(offset, value));
                }
            }
            ListEvent::Truncate(len) => {
                rings[root].len = rings[root].len.min(len);
            }
            ListEvent::Write(index, value) => {
                if !Self::ensure(rings, cells, None, [root], index + 1) {
                    return;
                }
                let ring = &mut rings[root];
                if index >= ring.capacity {
                    ring.missing = true;
                    ring.len = 0;
                    return;
                }
                cells[ring.base + index] = value;
                ring.len = index + 1;
            }
        }
    }

    fn ensure<const N: usize>(
        rings: &mut [Self],
        cells: &mut Cells,
        mut initial: Option<&mut Vec<f64>>,
        roots: [usize; N],
        need: usize,
    ) -> bool {
        let first = rings[roots[0]];
        if first.limit == 0 || need <= first.capacity || first.capacity == first.limit {
            return true;
        }
        // Paired map rings have identical capacities, but may have different
        // storage weights. Reserve the entire operation before moving cells.
        let capacity = first.limit.min(need.next_power_of_two());
        let add = capacity - first.capacity;
        let weight = roots
            .iter()
            .map(|&root| {
                let ring = rings[root];
                debug_assert_eq!((ring.limit, ring.capacity), (first.limit, first.capacity));
                1 + usize::from(ring.extra_bank)
            })
            .sum::<usize>();
        if !cells.admit(add * N, add * weight) {
            return false;
        }
        if let Some(snapshot) = initial.as_deref_mut() {
            snapshot.reserve_exact(add * N);
        }
        for root in roots {
            Self::extend(
                rings,
                &mut cells.data,
                initial.as_deref_mut(),
                root,
                capacity,
            );
        }
        true
    }

    fn extend(
        rings: &mut [Self],
        cells: &mut Vec<f64>,
        initial: Option<&mut Vec<f64>>,
        root: usize,
        capacity: usize,
    ) {
        let old = rings[root];
        let add = capacity - old.capacity;
        let end = old.base + old.capacity;
        let extend = |buf: &mut Vec<f64>| {
            let tail = buf.len();
            buf.resize(tail + add, 0.);
            buf.copy_within(end..tail, end + add);
            buf[old.base..end].rotate_left(old.start);
            buf[end..end + add].fill(0.);
        };
        extend(cells);
        if let Some(snapshot) = initial {
            extend(snapshot);
        }
        for r in rings.iter_mut() {
            if r.limit != 0 && r.base >= end {
                r.base += add;
            }
        }
        rings[root].start = 0;
        rings[root].capacity = capacity;
    }

    fn slot(&self, i: usize) -> usize {
        let pos = self.start + i;
        let offset = if pos >= self.capacity {
            pos - self.capacity
        } else {
            pos
        };
        self.base + offset
    }

    fn index(&self, i: f64) -> Option<usize> {
        (i >= 0. && i < self.len as f64 && i.fract() == 0.).then_some(i as usize)
    }

    // Use the current logical width of a slice or the selected matrix axis.
    // Insertions can append, but the first signed position is still -len.
    fn accepts_index(&self, index: f64, kind: IndexKind) -> bool {
        use IndexKind::*;
        let len = match kind {
            MatrixElement(axis) | MatrixInsert(axis) => self.axis(axis).0,
            _ => self.len,
        } as f64;
        let first = match kind {
            SignedElement | SignedInsert => -len,
            _ => 0.,
        };
        let upper = match kind {
            SignedInsert | MatrixInsert(_) => index <= len,
            _ => index < len,
        };
        index >= first && upper && index.fract() == 0.
    }

    fn shift(&mut self) {
        if self.len > 0 {
            self.len -= 1;
            self.start += 1;
            if self.start == self.capacity {
                self.start = 0;
            }
        }
    }

    // Only typed operations can produce handles. A missing item is NA,
    // never an implicit reference to the first object.
    fn field(&self, handle: f64, offset: u16) -> Option<usize> {
        let position = handle + f64::from(offset);
        (handle >= 0. && position < self.len as f64).then(|| self.base + position as usize)
    }

    fn copy_from(&mut self, source: Ring, cells: &mut [f64]) {
        // An independent copy of a conditional view is sized to its
        // largest possible input. Archives always preserve the exact width.
        debug_assert!(self.capacity >= source.capacity);
        debug_assert_ne!(self.base, source.base);
        self.start = 0;
        self.len = source.len;
        self.shape = source.shape;
        self.slice = source.slice;
        // At most two contiguous runs, even when the source wraps.
        let first = source.len.min(source.capacity - source.start);
        let tail = source.len - first;
        let offset = source.base + source.start;
        cells.copy_within(offset..offset + first, self.base);
        if tail > 0 {
            cells.copy_within(source.base..(source.base + tail), self.base + first);
        }
    }

    fn apply(&mut self, change: Change, cells: &mut [f64], regs: &[f64], clock: Clock<'_>) -> f64 {
        match change {
            Change::Draw {
                edit,
                axis,
                auto_ids,
            } => {
                return if self
                    .drawing_edit(edit, axis, auto_ids, cells, regs, clock)
                    .is_some()
                {
                    1.
                } else {
                    0.
                };
            }
            Change::Allocate(width) => {
                let width = usize::from(width);
                // Recursive types share a bounded pool. Exhaustion yields
                // a missing handle and all subsequent field writes are inert.
                if width > self.capacity - self.len {
                    return f64::NAN;
                }
                let address = self.len;
                self.len += width;
                return address as f64;
            }
            Change::SetField {
                object,
                offset,
                src,
                ..
            } => {
                if let Some(i) = self.field(regs[object as usize], offset) {
                    cells[i] = regs[src as usize];
                }
            }
            Change::CopyList(_)
            | Change::DrawingKeys { .. }
            | Change::RetainFills { .. }
            | Change::Array(_)
            | Change::Matrix(_)
            | Change::Map { .. } => {
                unreachable!("multi-ring operation handled by evaluate")
            }
            Change::Initialize(size, src) => {
                let n = regs[size as usize];
                // A fresh list must never expose slots from an earlier bar,
                // even if the new size is missing or outside capacity.
                self.start = 0;
                self.len = 0;
                if n.fract() == 0. && (0.0..=self.capacity as f64).contains(&n) {
                    self.len = n as usize;
                    let start = self.base;
                    cells[start..start + self.len].fill(regs[src as usize]);
                }
            }
            Change::Push(src) => {
                if self.len == self.capacity {
                    self.shift();
                }
                cells[self.slot(self.len)] = regs[src as usize];
                self.len += 1;
            }
            Change::Set(index, src) => {
                if let Some(i) = self.index(regs[index as usize]) {
                    cells[self.slot(i)] = regs[src as usize];
                }
            }
            Change::Remove(index) => {
                let Some(i) = self.index(regs[index as usize]) else {
                    return f64::NAN;
                };
                return self.take_at(cells, i);
            }
            Change::Clear => self.len = 0,
            Change::Shift if self.len > 0 => return self.take_at(cells, 0),
            Change::Pop if self.len > 0 => return self.take_at(cells, self.len - 1),
            Change::Shift | Change::Pop => {}
        }
        f64::NAN
    }
}

#[derive(Debug, Clone)]
struct Roots {
    list: usize,
    pool: usize,
    width: u16,
}

// Distinct child types precede their parents. Sort by descending
// (parent, child) so all self-links run before edges to an earlier pool.
#[derive(Debug, Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Link {
    parent: usize,
    child: usize,
    offset: u16,
    stride: u16,
    width: u16,
}

impl Link {
    fn plan(ops: &[IrOp]) -> Box<[Self]> {
        let width = |root: usize| match ops[root] {
            IrOp::List {
                kind: Kind::Records { width, .. },
                ..
            } => width,
            _ => unreachable!("nominal record pool"),
        };
        let mut links = Vec::new();
        for op in ops {
            if let IrOp::ListWrite {
                list,
                change:
                    Change::SetField {
                        offset,
                        target: Some(child),
                        ..
                    },
                ..
            } = *op
            {
                let (parent, child) = (list.root as usize, child as usize);
                debug_assert!(parent >= child);
                links.push(Self {
                    parent,
                    offset,
                    child,
                    stride: width(parent),
                    width: width(child),
                });
            }
        }
        links.sort_unstable_by(|a, b| b.cmp(a));
        links.dedup();
        links.into_boxed_slice()
    }
}

#[derive(Debug, Default)]
struct Preview {
    rings: Vec<Ring>,
    cells: Cells,
    initial: Vec<f64>,
    journal: repeat::Journal,
}

#[derive(Debug, Default)]
struct Compact {
    forwarded: Vec<usize>,
    live: Vec<f64>,
}

// Scratch never contains logical checkpoint state.
impl Clone for Compact {
    fn clone(&self) -> Self {
        Self::with_size(self.forwarded.len())
    }
}

impl Compact {
    fn new(rings: &[Ring], pools: &[usize], roots: &[Roots]) -> Self {
        if roots.is_empty() {
            return Self::default();
        }
        Self::with_size(
            pools
                .iter()
                .map(|&p| rings[p].base + rings[p].capacity)
                .max()
                .unwrap_or(0),
        )
    }

    fn with_size(n: usize) -> Self {
        Self {
            forwarded: vec![usize::MAX; n],
            live: vec![0.; n],
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Bank {
    pub(super) endpoint_loops: Box<[bool]>,
    pub(super) exports: Box<[Export]>,
    journal: repeat::Journal,
    compact: Compact,
    preview: std::sync::Arc<std::sync::Mutex<Preview>>,
    session: Session,
    rings: Vec<Ring>,
    cells: Cells,
    pools: Box<[usize]>,
    roots: Box<[Roots]>,
    links: Box<[Link]>,
    history: Box<[history::Group]>,
    history_scratch: history::Scratch,
    timeline: Timeline,
    samples: repeat::Samples,
}

impl Bank {
    pub(super) fn runtime_store(&self, pc: usize) -> bool {
        self.samples.is_store(pc)
    }

    pub(super) fn new(program: &super::CompiledFormula) -> Option<Self> {
        let ops = &program.ops;
        let dynamic = program.text_plan.is_some();
        let last = ops
            .iter()
            .rposition(|op| matches!(op, IrOp::List { .. }))
            .or_else(|| {
                (dynamic || ops.iter().any(|op| matches!(op, IrOp::Repeat(_)))).then_some(0)
            })?;
        let mut rings = vec![Ring::default(); last + 1];
        let mut base = 0;
        let mut growth = GrowthPlan::default();
        let mut child_rings = Vec::new();
        let child_start = rings.len();
        let mut pools = Vec::new();
        let mut roots = Vec::new();
        for (list, (op, ring)) in ops.iter().zip(&mut rings).enumerate() {
            if let IrOp::List {
                capacity,
                kind,
                grow,
                request,
                ..
            } = *op
            {
                ring.missing = request.is_some();
                match kind {
                    Kind::ChildLists { width } => {
                        // Keep child addresses outside the register table.
                        // Reserve their cells before growable lists can move.
                        let rows = capacity / (width + 1);
                        ring.base = base;
                        ring.capacity = rows;
                        ring.child_base = (child_start + child_rings.len()) as u32;
                        child_rings.extend((0..rows).map(|i| Ring {
                            base: base + rows + i * width,
                            capacity: width,
                            child_row: true,
                            ..Ring::default()
                        }));
                        base += capacity;
                        continue;
                    }
                    Kind::ChildRecords { width, pool, .. } => {
                        let pool = pool as usize;
                        let IrOp::List {
                            kind: Kind::Records { width: fields, .. },
                            ..
                        } = ops[pool]
                        else {
                            unreachable!("intrabar record pool")
                        };
                        ring.capacity = capacity / width;
                        ring.child_base = (child_start + child_rings.len()) as u32;
                        for offset in (0..capacity).step_by(width) {
                            roots.push(Roots {
                                list: child_start + child_rings.len(),
                                pool,
                                width: fields,
                            });
                            child_rings.push(Ring {
                                base: base + offset,
                                capacity: width,
                                child_row: true,
                                ..Ring::default()
                            });
                        }
                        base += capacity;
                        continue;
                    }
                    Kind::Records { .. } => pools.push(list),
                    Kind::References(pool)
                    | Kind::TickReferences(pool)
                    | Kind::Fresh(Some(pool)) => {
                        let pool = pool as usize;
                        let IrOp::List {
                            kind: Kind::Records { width, .. },
                            ..
                        } = ops[pool]
                        else {
                            unreachable!()
                        };
                        roots.push(Roots { list, pool, width });
                    }
                    Kind::Intrabar
                    | Kind::Numbers
                    | Kind::Drawing
                    | Kind::Fresh(None)
                    | Kind::Archive(_)
                    | Kind::MapId(..)
                    | Kind::View { .. } => {}
                }
                if growth.register(grow, capacity, kind) {
                    ring.limit = capacity;
                    ring.extra_bank = banks(kind) > 1;
                } else {
                    ring.base = base;
                    ring.capacity = if kind == Kind::Drawing {
                        capacity / ROW_WIDTH
                    } else {
                        capacity
                    };
                    base += capacity;
                }
            }
        }
        for ring in rings.iter_mut().filter(|ring| ring.limit > 0) {
            ring.base = base;
            ring.capacity = storage::INITIAL;
            base += ring.capacity;
        }
        debug_assert!(base <= max_list_cells() + MAX_DRAWING_CELLS);
        rings.append(&mut child_rings);
        let links = Link::plan(ops);
        let history = history::prepare(ops, &mut rings, &mut roots);
        let ticks = Pending::new(ops, &rings, &pools, &links, &history);
        let cells = growth.storage(base);
        Some(Self {
            endpoint_loops: crate::formula::optimizer::endpoint_loops(program),
            exports: (0..program.output_regs.len())
                .filter_map(|i| Export::at(program, i))
                .collect(),
            history_scratch: history::Scratch::new(&history),
            history,
            session: Session {
                ticks,
                arena: dynamic.then(Box::default),
            },
            journal: repeat::Journal::default(),
            preview: super::preview_buffer(Preview {
                rings: Vec::with_capacity(rings.len()),
                cells: cells.preview(),
                ..Default::default()
            }),
            compact: Compact::new(&rings, &pools, &roots),
            rings,
            cells,
            pools: pools.into_boxed_slice(),
            roots: roots.into_boxed_slice(),
            links,
            timeline: Timeline::new(ops),
            samples: repeat::Samples::plan(ops),
        })
    }

    pub(super) fn request_inputs<'a>(
        &'a mut self,
        program: &'a super::CompiledFormula,
    ) -> (Frame<'a>, impl FnMut(usize, ListEvent) + 'a) {
        let frame = Frame::new(program, None, self.session.arena.as_deref_mut());
        let (rings, cells) = (&mut self.rings, &mut self.cells);
        (frame, move |root, event| {
            Ring::import(rings, cells, root, event)
        })
    }

    fn finish(&mut self, ops: &[IrOp]) {
        self.collect_records();
        if !self.history.is_empty() {
            self.history_scratch
                .save(&self.history, ops, &mut self.rings, &mut self.cells);
        }
    }

    // Typed lists (including hidden VAR slots) are the roots of the graph.
    // Keep each reachable row once, even across several lists and fields.
    // Ordinary numeric values, including prior snapshots of fields, stay put.
    fn collect_records(&mut self) {
        if self.pools.iter().all(|&p| self.rings[p].len == 0) {
            return;
        }
        for &pool in &self.pools {
            self.rings[pool].len = 0;
        }
        if self.roots.is_empty() {
            return;
        }
        let n = self
            .pools
            .iter()
            .map(|&p| self.rings[p].base + self.rings[p].capacity)
            .max()
            .unwrap();
        self.compact.forwarded.resize(n, usize::MAX);
        self.compact.forwarded.fill(usize::MAX);
        self.compact.live.resize(n, 0.);
        let forwarded = &mut self.compact.forwarded;
        let live = &mut self.compact.live;
        // Compact into scratch. A handle in the source is never interpreted
        // as a destination address, even when both banks overlap.
        let mut forward =
            |handle: f64, dst: &mut Ring, width: u16, live: &mut [f64], source: &[f64]| {
                if !handle.is_finite() {
                    return handle;
                }
                let old = dst.base + handle as usize;
                if forwarded[old] == usize::MAX {
                    let new = dst.base + dst.len;
                    dst.len += usize::from(width);
                    debug_assert!(dst.len <= dst.capacity);
                    live[new..new + usize::from(width)]
                        .copy_from_slice(&source[old..old + usize::from(width)]);
                    forwarded[old] = new - dst.base;
                }
                forwarded[old] as f64
            };
        for &Roots { list, pool, width } in &self.roots {
            let refs = self.rings[list];
            let dst = &mut self.rings[pool];
            for i in 0..refs.len {
                let slot = refs.slot(i);
                self.cells[slot] = forward(self.cells[slot], dst, width, live, &self.cells);
            }
        }
        for group in self
            .links
            .chunk_by(|a, b| a.parent == b.parent && a.child == b.child)
        {
            let edge = group[0];
            let base = self.rings[edge.parent].base;
            let mut offset = 0;
            // With a self-link the destination doubles as the work queue.
            // Each previously unseen row extends it once. Reading len on
            // every iteration handles cycles without recursion or a stack.
            while offset < self.rings[edge.parent].len {
                for link in group {
                    let slot = base + offset + usize::from(link.offset);
                    let dst = &mut self.rings[edge.child];
                    live[slot] = forward(live[slot], dst, link.width, live, &self.cells);
                }
                offset += usize::from(edge.stride);
            }
        }
        for &pool in &self.pools {
            let ring = self.rings[pool];
            let range = ring.base..(ring.base + ring.len);
            self.cells[range.clone()].copy_from_slice(&live[range]);
        }
    }

    pub(super) fn attach(
        &self,
        program: &super::CompiledFormula,
        regs: &[f64],
        point: IndicatorPoint,
    ) -> IndicatorPoint {
        let text = Frame::new(program, self.session.arena.as_deref(), None);
        exports::attach(&self.exports, &self.rings, &self.cells, regs, &text, point)
    }

    pub(super) fn collect_text(&mut self, states: &[super::OpState], windows: &[windows::Window]) {
        if let Some(arena) = self.session.arena.as_deref_mut() {
            arena.collect(
                states,
                windows,
                self.cells.iter().copied().chain(self.session.ticks.cells()),
            );
        }
    }

    pub(super) fn has_intrabar(&self) -> bool {
        !self.session.ticks.is_empty()
    }

    pub(super) fn reset(&mut self) {
        self.timeline.reset();
        self.cells.denied = false;
        if let Some(arena) = self.session.arena.as_deref_mut() {
            *arena = Arena::default();
        }
        for ring in &mut self.rings {
            ring.start = 0;
            ring.len = 0;
            ring.shape = [0, 0];
            ring.slice = None;
        }
    }
}

// A concrete site's SSA value is its final register index. Views return
// the same index after remapping, linking, or narrowing to an output subset.
// MAP components use the checked 26-bit identity encoding, independently of Reg.
#[inline]
fn address(root: u32, regs: &[f64]) -> Option<usize> {
    let id = regs[root as usize];
    id.is_finite().then_some(id as usize)
}

impl Clock<'_> {
    fn failure(
        &self,
        message: &str,
        line: u32,
        column: u32,
    ) -> std::sync::Arc<super::FormulaRuntimeError> {
        std::sync::Arc::new(super::FormulaRuntimeError {
            time: self.time,
            bar_index: self.index,
            error: crate::formula::FormulaError::new(message, line as usize, column as usize),
        })
    }
}

// The SSA version orders effects. Only the latest version of each ring is
// needed in storage, since numeric reads are materialized in separate registers.
#[inline]
fn evaluate(
    op: &IrOp,
    rings: &mut [Ring],
    cells: &mut Cells,
    initial: Option<&mut Vec<f64>>,
    regs: &[f64],
    clock: Clock<'_>,
    text: &mut Frame<'_>,
) -> Option<f64> {
    match *op {
        IrOp::Discover {
            site,
            symbol,
            period,
            currency,
            minutes,
            when,
            line,
            column,
            ..
        } => {
            if when.is_none_or(|r| is_truthy(regs[r as usize])) {
                if let Some(keys) = text.discovery_keys.take() {
                    let interval = regs[period as usize];
                    let numeric;
                    let period = if minutes && interval.is_finite() {
                        numeric = interval.to_string();
                        Some(numeric.as_str())
                    } else if minutes {
                        None
                    } else {
                        text.read(interval)
                    };
                    // Absent currency means no conversion. An explicit but
                    // missing series value must skip this observation entirely.
                    let dest =
                        currency.map_or(Some(None), |r| text.read(regs[r as usize]).map(Some));
                    if let (Some(name), Some(tf), Some(code)) =
                        (text.read(regs[symbol as usize]), period, dest)
                    {
                        if let Err(message) = super::super::request::discovery::observe(
                            &mut keys[usize::from(site)],
                            name,
                            tf,
                            code,
                            clock.time,
                        ) {
                            text.fault = Some(clock.failure(message, line, column));
                        }
                    }
                    text.discovery_keys = Some(keys);
                }
            }
            Some(f64::NAN)
        }
        IrOp::RequestCheck {
            when,
            slot,
            kind,
            line,
            column,
            ..
        } => {
            if when.is_none_or(|r| is_truthy(regs[r as usize])) {
                if kind == super::super::request::Check::Target {
                    text.fault = text
                        .request_failures
                        .iter()
                        .find(|(id, _)| *id == Some(slot))
                        .map(|(_, failure)| failure.clone());
                } else if let Some(message) = text.invalid_requests.message(slot, kind) {
                    text.fault = Some(clock.failure(message, line, column));
                }
            }
            Some(f64::NAN)
        }
        IrOp::EmitEvent {
            site,
            when,
            message,
        } => {
            if when.is_none_or(|r| is_truthy(regs[r as usize])) {
                if let Some(events) = text.events.take() {
                    if let Some(msg) = text.read(regs[message as usize]) {
                        events.emit(site, msg);
                    }
                    text.events = Some(events);
                }
            }
            Some(f64::NAN)
        }
        IrOp::Raise {
            when,
            reason,
            line,
            column,
            ..
        } => {
            if when.is_none_or(|r| is_truthy(regs[r as usize])) {
                let message = match reason {
                    RaiseReason::Message(message) => {
                        text.read(regs[message as usize]).unwrap_or("runtime.error")
                    }
                    RaiseReason::Index { list, index, kind } => {
                        if address(list.root, regs)
                            .and_then(|r| Ring::resolve(rings, r))
                            .is_some_and(|ring| ring.accepts_index(regs[index as usize], kind))
                        {
                            return Some(f64::NAN);
                        }
                        "Collection index out of bounds"
                    }
                };
                text.fault = Some(clock.failure(message, line, column));
            }
            Some(f64::NAN)
        }
        IrOp::Calendar(q) => Some(q.eval(|r| regs[r as usize], |id| text.read(id))),
        IrOp::Text { op, src, arg } => {
            Some(text.eval(op, regs[src as usize], arg.map(|r| regs[r as usize]), regs))
        }
        IrOp::List {
            kind: Kind::MapId(keys, values),
            ..
        } => Some(identity::encode_map(
            regs[keys as usize],
            regs[values as usize],
        )),
        IrOp::List {
            kind: Kind::View { src, high },
            ..
        } => {
            let id = regs[src as usize];
            Some(identity::decode_map(id, high).map_or(f64::NAN, f64::from))
        }
        IrOp::List {
            kind: Kind::ChildRecords { index, .. },
            ..
        } => {
            let bank = rings[regs.len()];
            let i = regs[index as usize];
            Some(if i >= 0. && i < bank.capacity as f64 {
                f64::from(bank.child_base) + i
            } else {
                f64::NAN
            })
        }
        IrOp::List {
            request: Some(_), ..
        } if rings[regs.len()].missing => Some(f64::NAN),
        IrOp::List { .. } => Some(regs.len() as f64),
        IrOp::DrawingRead { list, query } => Some(
            rings[list.root as usize]
                .drawing_read(query, cells, regs)
                .unwrap_or(f64::NAN),
        ),
        IrOp::MatrixRead { list, query } => Some(
            address(list.root, regs).map_or(f64::NAN, |r| rings[r].matrix_read(query, cells, regs)),
        ),
        IrOp::ListQuery { list, query } => Some(
            address(list.root, regs)
                .and_then(|r| Ring::resolve(rings, r)?.query(query, rings, cells, regs, text))
                .unwrap_or(f64::NAN),
        ),
        IrOp::ListFind { list, key } => Some(
            address(list.root, regs)
                .and_then(|r| rings[r].find_key(cells, regs[key as usize]))
                .map_or(f64::NAN, |i| i as f64),
        ),
        IrOp::ListWrite {
            list,
            guard,
            change,
            ..
        } => {
            if guard.is_none_or(|g| is_truthy(regs[g as usize])) {
                let Some(root) = address(list.root, regs) else {
                    return Some(f64::NAN);
                };
                let owner = rings[root].slice.map_or(root, |s| s.parent as usize);
                if owner < rings.len() && rings[owner].limit > 0 {
                    use crate::formula::parser::lists::edits::Edit;
                    let ring = rings[owner];
                    let need = match change {
                        Change::Allocate(width) => ring.len + usize::from(width),
                        Change::Push(_) | Change::Array(Edit::Insert(..) | Edit::Unshift(_)) => {
                            ring.len + 1
                        }
                        Change::Initialize(size, _) => {
                            (regs[size as usize] as usize).min(ring.limit)
                        }
                        Change::Array(Edit::Concat(other)) => {
                            ring.len
                                + address(other.root, regs)
                                    .and_then(|i| Ring::resolve(rings, i))
                                    .map_or(0, |other| other.len)
                        }
                        _ => 0,
                    };
                    let admitted = if let Change::Map { values, edit } = change {
                        use crate::formula::parser::maps::Edit;
                        let Some(other) = address(values.root, regs) else {
                            return Some(f64::NAN);
                        };
                        let count = ring.len
                            + match edit {
                                Edit::Put(..) => 1,
                                Edit::Extend(keys, _) => {
                                    address(keys.root, regs).map_or(0, |i| rings[i].len)
                                }
                                _ => 0,
                            };
                        Ring::ensure(rings, cells, initial, [owner, other], count)
                    } else {
                        Ring::ensure(rings, cells, initial, [owner], need)
                    };
                    if !admitted {
                        text.fault = Some(clock.failure(crate::memory::BUDGET_BUSY, 1, 1));
                        return Some(f64::NAN);
                    }
                }
                if let Some(slice) = rings[root].slice {
                    return Some(
                        slice
                            .edit(root, change, rings, cells, regs, text)
                            .unwrap_or(f64::NAN),
                    );
                }
                if let Change::Array(edit) = change {
                    return Some(
                        edits::apply(rings, cells, regs, root, edit, text).unwrap_or(f64::NAN),
                    );
                }
                if let Change::Matrix(edit) = change {
                    return Some(matrices::apply(rings, cells, regs, root as u32, edit, text));
                }
                if let Change::Map { values, edit } = change {
                    let Some(v) = address(values.root, regs) else {
                        return Some(f64::NAN);
                    };
                    return Some(maps::apply(
                        rings,
                        cells,
                        regs,
                        [root as u32, v as u32],
                        edit,
                        &mut text.diagnostics.map_capacity_drops,
                    ));
                }
                if let Change::DrawingKeys { source, reset } = change {
                    let drawings = rings[source.root as usize];
                    rings[root].merge_drawing_keys(cells, drawings, reset);
                    return Some(f64::NAN);
                }
                if let Change::RetainFills { sources, merged } = change {
                    let parents = sources.map(|s| rings[s.root as usize]);
                    rings[list.root as usize].retain_fills(cells, parents, merged);
                    return Some(f64::NAN);
                }
                if let Change::CopyList(source) = change {
                    if let Some(src) =
                        address(source.root, regs).and_then(|i| Ring::resolve(rings, i))
                    {
                        rings[root].copy_from(src, cells);
                    } else {
                        rings[root].len = 0;
                        rings[root].shape = [0, 0];
                    }
                    return Some(f64::NAN);
                }
                let ring = &rings[root];
                match change {
                    Change::Allocate(n) if usize::from(n) > ring.capacity - ring.len => {
                        text.diagnostics.record_pool_exhaustions += 1
                    }
                    Change::Push(_) if ring.len == ring.capacity => {
                        text.diagnostics.list_budget_drops += 1
                    }
                    Change::Initialize(n, _) if regs[n as usize] > ring.capacity as f64 => {
                        text.diagnostics.list_budget_drops += 1
                    }
                    _ => (),
                }
                return Some(rings[root].apply(change, cells, regs, clock));
            }
            // A queried drawing publishes a boolean acceptance flag even
            // when it is the only command and does not use a packed mask.
            Some(if matches!(change, Change::Draw { .. }) {
                0.
            } else {
                f64::NAN
            })
        }
        _ => None,
    }
}

impl FormulaStreamingIndicator {
    pub(super) fn accept_lists(
        &mut self,
        bar: &Bar,
        regs: &mut [f64],
        phase: super::Phase,
        events: Option<&mut crate::formula::alerts::Draft>,
    ) -> IndicatorPoint {
        // Publish the accepted tick snapshots separately from the committed cells.
        let mut saved = std::mem::take(&mut self.lists.as_mut().unwrap().session);
        let event = super::Execution {
            index: self.bar_count,
            phase,
        };
        let point = self.sample_lists(
            self.lists.as_ref().unwrap(),
            bar,
            regs,
            event,
            Some(&mut saved),
            events,
        );
        self.lists.as_mut().unwrap().session = saved;
        point
    }

    pub(super) fn preview_lists(
        &self,
        bank: &Bank,
        bar: &Bar,
        regs: &mut [f64],
        event: super::Execution,
    ) -> IndicatorPoint {
        self.sample_lists(bank, bar, regs, event, None, None)
    }

    fn sample_lists(
        &self,
        bank: &Bank,
        bar: &Bar,
        regs: &mut [f64],
        event: super::Execution,
        capture: Option<&mut Session>,
        events: Option<&mut crate::formula::alerts::Draft>,
    ) -> IndicatorPoint {
        let mut storage = bank.preview.lock().unwrap_or_else(|e| e.into_inner());
        let Preview {
            rings,
            cells,
            initial,
            journal,
        } = &mut *storage;
        rings.clone_from(&bank.rings);
        cells.restore(&bank.cells);
        let clock = Clock {
            times: &bank.timeline,
            endpoint_loops: &bank.endpoint_loops,
            loop_steps: repeat::loop_steps(&self.program, event),
            time: bar.time,
            index: self.bar_count,
        };
        if event.continuing() {
            capture
                .as_deref()
                .unwrap_or(&bank.session)
                .ticks
                .load(rings, cells);
        }
        let mut scratch = Arena::default();
        let (mut text, ticks) = match capture {
            Some(s) => (
                Frame::new(&self.program, None, s.arena.as_deref_mut()),
                Some(&mut s.ticks),
            ),
            None => (
                Frame::new(
                    &self.program,
                    bank.session.arena.as_deref(),
                    Some(&mut scratch),
                ),
                None,
            ),
        };
        text.invalid_requests = self.invalid_requests;
        text.events = events;
        let mut requests = super::super::request::Preview::from_sessions(
            &self.requests,
            &self.program.ops,
            bar,
            event.phase,
            &mut |root, event| Ring::import(rings, cells, root, event),
            &mut |s| text.import(s),
        );
        if let Some(overlay) = &mut requests {
            text.request_failures = std::mem::take(&mut overlay.failures);
        }
        for session in &self.requests {
            let issue = session.preview_lists(
                bar,
                event.phase,
                |root, event| Ring::import(rings, cells, root, event),
                &mut |s| text.import(s),
            );
            text.request_failures.extend(issue);
        }
        let candle = self.heikin_ashi.map(|state| state.preview(bar));
        let bar = candle.as_ref().unwrap_or(bar);
        let capture_initial = ticks.as_ref().is_some_and(|t| !t.pools_empty());
        initial.resize(if capture_initial { cells.len() } else { 0 }, 0.);
        repeat::walk(
            &self.program.ops,
            regs,
            rings,
            (cells, capture_initial.then_some(initial), journal),
            clock,
            &mut text,
            |i, op, prefix, _| {
                requests
                    .as_ref()
                    .and_then(|values| values.value(op))
                    .unwrap_or_else(|| {
                        windows::preview(op, &self.states[i], &self.windows, prefix, bar, event)
                    })
            },
        );
        if let Some(failure) = &text.fault {
            return self.failed_point(bar.time, failure);
        }
        if !self.tick_feedback.is_empty() {
            bank.samples
                .publish(&self.program.ops, &self.states, regs, journal, bar, event);
        }
        if let Some(ticks) = ticks {
            ticks.save(bank, rings, cells, initial, event.continuing());
        }
        exports::attach(
            &bank.exports,
            rings,
            cells,
            regs,
            &text,
            self.pack_point(bar.time, regs),
        )
    }

    pub(super) fn commit_lists(&mut self, bar: &Bar, event: super::Execution) {
        let mut draft = if matches!(
            event.phase,
            super::Phase::Realtime {
                confirmed: true,
                replay: false,
                ..
            }
        ) {
            self.events.start(bar.time, self.bar_count, true)
        } else {
            None
        };
        let bank = self.lists.as_mut().expect("list program");
        if event.continuing() {
            bank.session.ticks.load(&mut bank.rings, &mut bank.cells);
        }
        let mut text = Frame::new(&self.program, None, bank.session.arena.as_deref_mut());
        text.discovery_keys = self.discovery_keys.as_deref_mut();
        text.events = draft.as_mut();
        text.invalid_requests = self.invalid_requests;
        text.request_failures
            .extend(self.requests.iter().filter_map(|s| s.fault.clone()));
        let clock = Clock {
            times: &bank.timeline,
            endpoint_loops: &bank.endpoint_loops,
            loop_steps: repeat::loop_steps(&self.program, event),
            time: bar.time,
            index: self.bar_count,
        };
        repeat::walk(
            &self.program.ops,
            &mut self.scratch,
            &mut bank.rings,
            (&mut bank.cells, None, &mut bank.journal),
            clock,
            &mut text,
            |i, op, prefix, inside| {
                if inside {
                    windows::preview(op, &self.states[i], &self.windows, prefix, bar, event)
                } else {
                    windows::step(
                        op,
                        &mut self.states[i],
                        &mut self.windows,
                        prefix,
                        bar,
                        event,
                    )
                }
            },
        );
        if let Some(failure) = text.fault {
            self.fault = Some(failure);
            return;
        }
        self.diagnostics.merge(text.diagnostics);
        bank.samples.commit(
            &self.program.ops,
            &mut self.states,
            &mut self.windows,
            &mut self.scratch,
            &bank.journal,
            bar,
            event,
        );
        bank.timeline.push(bar.time, self.bar_count);
        bank.finish(&self.program.ops);
        if let Some(draft) = draft {
            self.events.publish(draft);
        }
    }
}
