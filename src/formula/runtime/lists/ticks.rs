//! Retaining a handle and retaining an object's fields have separate clocks.
//! Committed rows keep their addresses until close. New rows reachable
//! through VARIP handles occupy a bounded suffix remapped on each update.
mod collections;
use super::{history::Group, Bank, Cells, IrOp, Kind, Link, Ring};

#[derive(Debug, Clone)]
struct TickList {
    root: usize,
    pool: Option<usize>,
    ring: Ring,
    cells: Vec<f64>,
    active: bool,
    previous: bool,
    protected: bool,
}

impl TickList {
    fn new(root: usize, pool: Option<usize>, ring: Ring, active: bool) -> Self {
        Self {
            root,
            pool,
            ring,
            active,
            previous: false,
            protected: false,
            cells: vec![0.; ring.capacity],
        }
    }

    fn capture(&mut self, source: Ring, cells: &[f64]) {
        self.cells.resize(source.capacity, 0.);
        self.ring = Ring {
            base: self.ring.base,
            ..source
        };
        let start = source.base;
        let end = start + self.cells.len();
        self.cells.copy_from_slice(&cells[start..end]);
        self.active = true;
    }
}

#[derive(Debug, Clone)]
struct Pool {
    root: usize,
    width: usize,
    fields: u128,
    self_fields: u128,
    // Indices into the pending lists, including one-slot VARIP handles.
    references: Box<[usize]>,
    // Earlier pending pools already hold the parent's restored rows.
    parents: Box<[(usize, usize)]>,
    collections: Box<[collections::Column]>,
    len: usize,
    cells: Vec<f64>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Pending {
    lists: Box<[TickList]>,
    pools: Box<[Pool]>,
    direct: usize,
    moved: Vec<u16>,
    forwarded: Vec<usize>,
    plan: collections::Plan,
}

impl Pending {
    pub(super) fn cells(&self) -> impl Iterator<Item = f64> + '_ {
        self.lists
            .iter()
            .filter(|l| l.active)
            .flat_map(|l| l.cells.iter().copied())
            .chain(self.pools.iter().flat_map(|p| p.cells.iter().copied()))
    }

    pub(super) fn new(
        ops: &[IrOp],
        rings: &[Ring],
        pools: &[usize],
        links: &[Link],
        groups: &[Group],
    ) -> Self {
        let mut lists = Vec::new();
        // Child snapshots and archives have ring IDs but no SSA instruction.
        for (root, (&op, &ring)) in ops.iter().zip(rings).enumerate() {
            let pool = match op {
                IrOp::List {
                    kind: Kind::Intrabar,
                    ..
                } => None,
                IrOp::List {
                    kind: Kind::TickReferences(pool),
                    ..
                } => Some(usize::from(pool)),
                _ => continue,
            };
            lists.push(TickList::new(root, pool, ring, true));
        }
        let direct = lists.len();
        let plan = collections::Plan::new(ops, rings, groups, &mut lists);
        let mut records = Vec::new();
        let mut incoming = std::collections::HashMap::<usize, Vec<(usize, usize)>>::new();
        let mut links = links.iter().peekable();
        for &root in pools.iter().rev() {
            let IrOp::List {
                kind: Kind::Records { width, tick_fields },
                ..
            } = ops[root]
            else {
                unreachable!()
            };
            let references: Vec<_> = lists
                .iter()
                .enumerate()
                .filter_map(|(i, list)| (list.pool == Some(root)).then_some(i))
                .collect();
            let parents = incoming.remove(&root).unwrap_or_default();
            let mut self_fields = 0u128;
            while let Some(link) = links.next_if(|link| link.parent == root && link.child == root) {
                self_fields |= 1 << link.offset;
            }
            let retain =
                !references.is_empty() || !parents.is_empty() || self_fields & tick_fields != 0;
            let active = tick_fields != 0 || retain;
            while let Some(link) = links.next_if(|link| link.parent == root) {
                if active {
                    incoming
                        .entry(link.child)
                        .or_default()
                        .push((records.len(), usize::from(link.offset)));
                }
            }
            if !active {
                continue;
            }
            records.push(Pool {
                root,
                width: usize::from(width),
                fields: tick_fields,
                self_fields,
                references: references.into_boxed_slice(),
                parents: parents.into_boxed_slice(),
                collections: plan.columns(groups, root),
                len: 0,
                cells: Vec::new(),
            });
        }
        Self {
            lists: lists.into_boxed_slice(),
            direct,
            moved: Vec::new(),
            forwarded: Vec::new(),
            plan,
            pools: records.into_boxed_slice(),
        }
    }

    pub(super) fn pools_empty(&self) -> bool {
        self.pools.is_empty()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.lists.is_empty() && self.pools.is_empty()
    }

    pub(super) fn load(&self, rings: &mut [Ring], cells: &mut Cells) {
        for list in self.lists.iter().filter(|l| l.active) {
            if !Ring::ensure(rings, cells, None, [list.root], list.cells.len()) {
                return;
            }
            let target = &mut rings[list.root];
            let start = target.base;
            *target = Ring {
                base: start,
                ..list.ring
            };
            cells[start..start + list.cells.len()].copy_from_slice(&list.cells);
        }
        for pool in &self.pools {
            if !Ring::ensure(rings, cells, None, [pool.root], pool.len) {
                return;
            }
            let ring = &mut rings[pool.root];
            ring.len = pool.len;
            cells[ring.base..ring.base + pool.len].copy_from_slice(&pool.cells[..pool.len]);
        }
    }

    pub(super) fn save(
        &mut self,
        bank: &Bank,
        rings: &[Ring],
        cells: &mut [f64],
        initial: &[f64],
        continuing: bool,
    ) {
        for list in &mut self.lists[..self.direct] {
            list.capture(rings[list.root], cells);
        }
        let moved = &mut self.moved;
        if self.direct < self.lists.len() {
            moved.resize(bank.rings.len(), u16::MAX);
            moved.fill(u16::MAX);
            self.plan.begin(bank, &mut self.lists, continuing);
            // Promote direct selectors first. A chosen list may contain
            // handles whose rows are about to be compacted below.
            collections::Frame {
                plan: &mut self.plan,
                lists: &mut self.lists,
                groups: &bank.history,
                rings,
                cells,
                moved,
            }
            .save_selectors();
        }
        for i in 0..self.pools.len() {
            let (earlier, rest) = self.pools.split_at_mut(i);
            let pool = &mut rest[0];
            let ring = rings[pool.root];
            let base = ring.base;
            let committed = bank.rings[pool.root].len;
            let prior = if continuing {
                &pool.cells[..pool.len]
            } else {
                &bank.cells[bank.rings[pool.root].base..bank.rings[pool.root].base + committed]
            };
            // Scratch is disposable after evaluation. First restore the
            // previous ordinary fields, leaving tick fields and outputs intact.
            for (i, &old) in prior.iter().enumerate() {
                if pool.fields & (1 << (i % pool.width)) == 0 {
                    cells[base + i] = old;
                }
            }
            // One constructor can run many times on this tick. Each new
            // row has its own initial values, even if later edits reused
            // the argument registers before we saved the pending state.
            for i in prior.len()..ring.len {
                if pool.fields & (1 << (i % pool.width)) == 0 {
                    cells[base + i] = initial[base + i];
                }
            }
            pool.cells.resize(ring.len, 0.);
            pool.cells[..committed].copy_from_slice(&cells[base..base + committed]);
            pool.len = committed;
            if !pool.references.is_empty()
                || !pool.parents.is_empty()
                || pool.self_fields & pool.fields != 0
            {
                pool.retain_new(
                    &mut self.lists,
                    earlier,
                    &cells[base..base + ring.len],
                    &mut self.forwarded,
                );
            }
            if !pool.collections.is_empty() {
                collections::Frame {
                    plan: &mut self.plan,
                    lists: &mut self.lists,
                    groups: &bank.history,
                    rings,
                    cells,
                    moved,
                }
                .save(pool, committed);
            }
        }
        for list in &mut self.lists[self.direct..] {
            if list.active {
                list.ring.remap_parent(moved);
            }
        }
    }
}

impl Pool {
    #[inline(never)]
    fn retain_new(
        &mut self,
        lists: &mut [TickList],
        earlier: &mut [Pool],
        rows: &[f64],
        forwarded: &mut Vec<usize>,
    ) {
        let committed = self.len;
        // Only newly constructed rows need relocation. All fields of a
        // record share the same handle.
        forwarded.resize((rows.len() - committed) / self.width, usize::MAX);
        forwarded.fill(usize::MAX);
        let mut forward = |handle: &mut f64, len: &mut usize, cells: &mut [f64]| {
            if !handle.is_finite() {
                return;
            }
            let offset = *handle as usize;
            if offset < committed {
                return;
            }
            let target = &mut forwarded[(offset - committed) / self.width];
            if *target == usize::MAX {
                *target = *len;
                cells[*len..*len + self.width].copy_from_slice(&rows[offset..offset + self.width]);
                *len += self.width;
            }
            *handle = *target as f64;
        };
        for &i in &self.references {
            let list = &mut lists[i];
            if !list.active {
                continue;
            }
            for n in 0..list.ring.len {
                let slot = list.ring.slot(n) - list.ring.base;
                forward(&mut list.cells[slot], &mut self.len, &mut self.cells);
            }
        }
        for &(index, field) in &self.parents {
            let parent = &mut earlier[index];
            for row in parent.cells[..parent.len].chunks_exact_mut(parent.width) {
                forward(&mut row[field], &mut self.len, &mut self.cells);
            }
        }
        if self.self_fields != 0 {
            // Committed rows keep their addresses. Trace their tick fields
            // and follow every retained constructor's restored defaults.
            let mut start = 0;
            while start < self.len {
                let mut mask = self.self_fields;
                while mask != 0 {
                    let index = start + mask.trailing_zeros() as usize;
                    let mut handle = self.cells[index];
                    forward(&mut handle, &mut self.len, &mut self.cells);
                    self.cells[index] = handle;
                    mask &= mask - 1;
                }
                start += self.width;
            }
        }
    }
}
