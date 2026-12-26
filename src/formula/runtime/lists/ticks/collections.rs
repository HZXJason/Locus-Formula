//! A reference held by a tick field or VARIP variable can keep a collection alive before
//! close. Reserve slots without touching any committed owner, including
//! histories. Process each parent before compacting the records it holds.
use super::super::history::{Group, Owner};
use super::{Bank, IrOp, Kind, Pool, Ring, TickList};

#[derive(Debug, Clone, Copy)]
pub(super) struct Column {
    owner: Owner,
    range: usize,
}

#[derive(Debug, Clone)]
struct Range {
    group: usize,
    first: usize,
    free: usize,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Plan {
    ranges: Box<[Range]>,
    // A direct VARIP reference is a private one-slot queue, separate
    // from its confirmed history and from any aliased field.
    selectors: Box<[(usize, Column)]>,
    fresh: Box<[bool]>,
}

impl Plan {
    pub(super) fn new(
        ops: &[IrOp],
        rings: &[Ring],
        groups: &[Group],
        lists: &mut Vec<TickList>,
    ) -> Self {
        let direct = lists.len();
        let mut selectors = Vec::new();
        let mut ranges = Vec::new();
        for (group, g) in groups.iter().enumerate() {
            if !g.owners.iter().any(|o| o.ticks) {
                continue;
            }
            for &owner in g.owners.iter().filter(|o| o.ticks) {
                if let Ok(index) = lists[..direct].binary_search_by_key(&owner.root, |l| l.root) {
                    debug_assert_eq!(lists[index].ring.capacity, 1);
                    selectors.push((
                        index,
                        Column {
                            owner,
                            range: ranges.len(),
                        },
                    ));
                }
            }
            ranges.push(Range {
                group,
                first: lists.len(),
                free: 0,
            });
            for (offset, &ring) in rings[g.start..g.start + g.count].iter().enumerate() {
                lists.push(TickList::new(g.start + offset, g.pool, ring, false));
            }
        }
        // Resolve the backing ID before the selector is rewritten to
        // a new tick-local archive slot.
        selectors.sort_by_key(|(_, col)| !col.owner.indirect());
        let fresh = if ranges.is_empty() {
            Box::default()
        } else {
            ops.iter()
                .map(|op| {
                    matches!(
                        op,
                        IrOp::List {
                            kind: Kind::Fresh(_),
                            ..
                        }
                    )
                })
                .collect()
        };
        Self {
            ranges: ranges.into_boxed_slice(),
            selectors: selectors.into_boxed_slice(),
            fresh,
        }
    }

    pub(super) fn columns(&self, groups: &[Group], root: usize) -> Box<[Column]> {
        let mut cols = Vec::new();
        for (range, r) in self.ranges.iter().enumerate() {
            for &owner in &groups[r.group].owners {
                if owner.root == root && owner.ticks {
                    cols.push(Column { owner, range });
                }
            }
        }
        cols.sort_by_key(|col| !col.owner.indirect());
        cols.into_boxed_slice()
    }

    #[inline(never)]
    pub(super) fn begin(&mut self, bank: &Bank, lists: &mut [TickList], continuing: bool) {
        for range in &mut self.ranges {
            let g = &bank.history[range.group];
            let mut used = vec![false; g.count];
            g.mark(&bank.rings, &bank.cells, &mut used);
            range.free = 0;
            for (list, committed) in lists[range.first..range.first + g.count]
                .iter_mut()
                .zip(used)
            {
                list.previous = continuing && list.active;
                list.protected = list.previous || committed;
                list.active = false;
            }
        }
    }
}

pub(super) struct Frame<'a> {
    pub(super) plan: &'a mut Plan,
    pub(super) lists: &'a mut [TickList],
    pub(super) groups: &'a [Group],
    pub(super) rings: &'a [Ring],
    pub(super) cells: &'a [f64],
    pub(super) moved: &'a mut [u32],
}

impl Frame<'_> {
    pub(super) fn save(&mut self, pool: &mut Pool, committed: usize) {
        for &Column { owner, range } in &pool.collections {
            let tick = pool.fields & (1 << owner.field) != 0;
            // Ordinary fields on committed rows have already been restored.
            let start = if tick { 0 } else { committed };
            for row in pool.cells[start..pool.len].chunks_exact_mut(pool.width) {
                self.save_reference(
                    Column { owner, range },
                    &mut row[usize::from(owner.field)],
                    tick,
                );
            }
        }
    }

    pub(super) fn save_selectors(&mut self) {
        for i in 0..self.plan.selectors.len() {
            let (index, column) = self.plan.selectors[i];
            if self.lists[index].ring.len != 0 {
                let mut value = self.lists[index].cells[0];
                self.save_reference(column, &mut value, true);
                self.lists[index].cells[0] = value;
            }
        }
    }

    fn save_reference(&mut self, Column { owner, range }: Column, slot: &mut f64, tick: bool) {
        let r = &mut self.plan.ranges[range];
        let g = &self.groups[r.group];
        let lists = &mut self.lists[r.first..r.first + g.count];
        let Some(id) = owner.address(*slot, self.rings) else {
            return;
        };
        if (g.start..g.start + g.count).contains(&id) {
            let list = &mut lists[id - g.start];
            if tick {
                list.capture(self.rings[id], self.cells);
            } else if list.previous {
                // A tick-created object's ordinary field keeps its
                // initial reference. Mutations roll back on preview.
                list.active = true;
            }
        } else if self.rings.get(id).is_some_and(|ring| {
            (ring.child_row || self.plan.fresh.get(id) == Some(&true)) && ring.capacity == g.width
        }) {
            if self.moved[id] == u32::MAX {
                while lists[r.free].protected || lists[r.free].active {
                    r.free += 1;
                }
                lists[r.free].capture(self.rings[id], self.cells);
                self.moved[id] = (g.start + r.free) as u32;
                r.free += 1;
            }
            owner.replace(slot, self.moved[id]);
        }
    }
}
