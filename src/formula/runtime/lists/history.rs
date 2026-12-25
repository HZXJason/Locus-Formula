//! Promote new collections only at a confirmed close. First mark older
//! instances that are still referenced. Then copy each reachable fresh
//! collection once and rewrite all aliases, including both halves of a map.
//! No ring or value storage is allocated during a bar.
use super::{IrOp, Kind, Ring, Roots};
use crate::formula::parser::lists::history::{Archive, Part};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
pub(super) struct Owner {
    pub(super) root: usize,
    part: Part,
    pub(super) field: u16,
    stride: u16,
    pub(super) ticks: bool,
}

impl Owner {
    fn slots(self, refs: Ring) -> impl Iterator<Item = usize> {
        (usize::from(self.field)..refs.len)
            .step_by(usize::from(self.stride))
            .map(move |i| refs.slot(i))
    }

    pub(super) fn indirect(&self) -> bool {
        self.part == Part::Parent
    }

    pub(super) fn address(self, value: f64, rings: &[Ring]) -> Option<usize> {
        if !value.is_finite() {
            return None;
        }
        let pair = value as u32;
        let index = if self.part == Part::Values {
            pair >> 16
        } else {
            pair & 0xffff
        } as usize;
        if self.indirect() {
            return Some(usize::from(rings.get(index)?.slice?.parent));
        }
        Some(index)
    }

    pub(super) fn replace(self, value: &mut f64, new: u16) {
        let id = u32::from(new);
        let prev = *value as u32;
        *value = f64::from(match self.part {
            // Parent IDs in slice headers are remapped after all groups
            // have moved. Never overwrite the owner's descriptor ID.
            Part::Parent => return,
            Part::Single => id,
            Part::Keys => (prev & 0xffff0000) | id,
            Part::Values => (prev & 0xffff) | (id << 16),
        });
    }
}

#[derive(Debug, Clone)]
pub(super) struct Group {
    pub(super) owners: Box<[Owner]>,
    pub(super) start: usize,
    pub(super) count: usize,
    pub(super) width: usize,
    pub(super) pool: Option<usize>,
}

pub(super) fn prepare(ops: &[IrOp], rings: &mut Vec<Ring>, roots: &mut Vec<Roots>) -> Box<[Group]> {
    // Slots are interchangeable within a capacity and nominal element pool.
    // Grouping permits a reference to appear in several different histories.
    let mut groups = BTreeMap::new();
    for (i, op) in ops.iter().enumerate() {
        let IrOp::List {
            capacity,
            kind:
                Kind::Archive(Archive {
                    owner,
                    field,
                    ticks,
                    part,
                    width,
                    pool,
                }),
            ..
        } = *op
        else {
            continue;
        };
        let source = rings[i];
        let (owners, slots) = groups
            .entry((width, pool))
            .or_insert_with(|| (Vec::new(), Vec::new()));
        let root = usize::from(owner);
        let stride = match ops[root] {
            IrOp::List {
                kind: Kind::Records { width, .. },
                ..
            } => width,
            _ => 1,
        };
        owners.push(Owner {
            root,
            part,
            field: field.unwrap_or_default(),
            ticks,
            stride,
        });
        for offset in (0..capacity).step_by(width) {
            slots.push(Ring {
                base: source.base + offset,
                capacity: width,
                ..Ring::default()
            });
        }
    }
    groups
        .into_iter()
        .map(|((width, pool), (owners, slots))| {
            let start = rings.len();
            let count = slots.len();
            rings.extend(slots);
            if let Some(pool) = pool {
                let pool = usize::from(pool);
                let IrOp::List {
                    kind: Kind::Records { width, .. },
                    ..
                } = ops[pool]
                else {
                    unreachable!()
                };
                for list in start..start + count {
                    roots.push(Roots { list, pool, width });
                }
            }
            Group {
                owners: owners.into_boxed_slice(),
                pool: pool.map(usize::from),
                start,
                count,
                width,
            }
        })
        .collect()
}

// All groups on a bar share a relocation table. Only one group at a time
// needs the live-slot bitmap, sized for the widest group at construction.
#[derive(Debug, Clone)]
pub(super) struct Scratch {
    moved: Box<[u16]>,
    used: Box<[bool]>,
}

impl Scratch {
    pub(super) fn new(groups: &[Group]) -> Self {
        let roots = groups.first().map_or(0, |g| g.start);
        let largest = groups.iter().map(|g| g.count).max().unwrap_or(0);
        Self {
            moved: vec![u16::MAX; roots].into_boxed_slice(),
            used: vec![false; largest].into_boxed_slice(),
        }
    }

    // Descriptor and backing storage may have different capacities. Their
    // promotion order must not affect identity, including multiple slices
    // and direct aliases of a single backing array.
    #[inline(never)]
    pub(super) fn save(
        &mut self,
        groups: &[Group],
        ops: &[IrOp],
        rings: &mut [Ring],
        cells: &mut [f64],
    ) {
        self.moved.fill(u16::MAX);
        for group in groups {
            let slots = &mut self.used[..group.count];
            slots.fill(false);
            group.save(ops, rings, cells, &mut self.moved, slots);
        }
        if groups.iter().any(|g| g.owners.iter().any(Owner::indirect)) {
            for ring in rings {
                ring.remap_parent(&self.moved);
            }
        }
    }
}

impl Ring {
    pub(super) fn remap_parent(&mut self, moved: &[u16]) {
        if let Some(s) = &mut self.slice {
            if let Some(&parent) = moved
                .get(usize::from(s.parent))
                .filter(|&&id| id != u16::MAX)
            {
                s.parent = parent;
            }
        }
    }
}

impl Group {
    pub(super) fn mark(&self, rings: &[Ring], cells: &[f64], used: &mut [bool]) {
        let end = self.start + self.count;
        for &owner in &self.owners {
            let refs = rings[owner.root];
            for at in owner.slots(refs) {
                if let Some(index) = owner.address(cells[at], rings) {
                    if (self.start..end).contains(&index) {
                        used[index - self.start] = true;
                    }
                }
            }
        }
    }

    #[inline(never)]
    fn save(
        &self,
        ops: &[IrOp],
        rings: &mut [Ring],
        cells: &mut [f64],
        moved: &mut [u16],
        used: &mut [bool],
    ) {
        self.mark(rings, cells, used);
        let end = self.start + self.count;
        let mut free = 0;
        for &owner in &self.owners {
            let refs = rings[owner.root];
            for at in owner.slots(refs) {
                let Some(index) = owner.address(cells[at], rings) else {
                    continue;
                };
                // Archive slots follow the last list instruction. Concrete
                // roots marked Fresh and per-child rings need promotion.
                // A mixed-capacity view participates in several groups.
                // Only its original width can promote this reference.
                if index >= self.start
                    || !(rings[index].child_row
                        || matches!(
                            ops.get(index),
                            Some(IrOp::List {
                                kind: Kind::Fresh(_),
                                ..
                            })
                        ))
                    || rings[index].capacity != self.width
                {
                    continue;
                }
                if moved[index] == u16::MAX {
                    while used[free] {
                        free += 1;
                    }
                    debug_assert!(free < self.count);
                    let dest = self.start + free;
                    let source = rings[index];
                    rings[dest].copy_from(source, cells);
                    moved[index] = dest as u16;
                    used[free] = true;
                }
                owner.replace(&mut cells[at], moved[index]);
            }
        }
        for (slot, active) in rings[self.start..end].iter_mut().zip(used.iter().copied()) {
            if !active && (slot.len != 0 || slot.slice.is_some()) {
                slot.slice = None;
                let base = slot.base;
                cells[base..base + slot.capacity].fill(f64::NAN);
                slot.len = 0;
                slot.start = 0;
                slot.shape = [0, 0];
            }
        }
    }
}
