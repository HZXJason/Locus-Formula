//! A slice stores a parent identity and logical bounds. Resolve the
//! current start on each access so a parent shift or ring wrap is visible.
use super::{address, edits, Change, Frame, Ring};
use crate::formula::parser::lists::edits::Edit;

#[derive(Clone, Copy, Debug)]
pub(super) struct Slice {
    pub(super) parent: u16,
    from: usize,
    width: usize,
}

impl Ring {
    #[inline]
    pub(super) fn resolve(rings: &[Self], id: usize) -> Option<Self> {
        let ring = rings[id];
        let Some(s) = ring.slice else {
            return Some(ring);
        };
        let mut src = *rings.get(usize::from(s.parent))?;
        if src.slice.is_some() || src.capacity == 0 {
            return None;
        }
        let offset = s.from.min(src.len);
        src.start = (src.start + offset) % src.capacity;
        src.len = s.width.min(src.len - offset);
        Some(src)
    }
}

impl Slice {
    const INVALID: Self = Self {
        parent: u16::MAX,
        from: 0,
        width: 0,
    };

    pub(super) fn create(
        rings: &mut [Ring],
        dest: usize,
        source: Option<usize>,
        from: f64,
        to: f64,
    ) {
        let make = || {
            let id = source?;
            let src = Ring::resolve(rings, id)?;
            let from = src.index(from)?;
            if to.fract() != 0. || to <= from as f64 || to > src.len as f64 {
                return None;
            }
            let (parent, offset) = rings[id]
                .slice
                .map_or((id as u16, 0), |s| (s.parent, s.from));
            Some(Self {
                parent,
                from: offset + from,
                width: to as usize - from,
            })
        };
        rings[dest].slice = Some(make().unwrap_or(Self::INVALID));
    }

    pub(super) fn edit(
        self,
        id: usize,
        change: Change,
        rings: &mut [Ring],
        cells: &mut [f64],
        regs: &[f64],
        text: &mut Frame<'_>,
    ) -> Option<f64> {
        let read = |r: u16| regs[usize::from(r)];
        if let Change::Array(
            op @ (Edit::Slice { .. }
            | Edit::Set(..)
            | Edit::Sort { .. }
            | Edit::Reverse
            | Edit::Fill(..)),
        ) = change
        {
            return edits::apply(rings, cells, regs, id, op, text);
        }
        let view = Ring::resolve(rings, id)?;
        let root = usize::from(self.parent);
        if self.from > rings[root].len {
            return None;
        }
        let mut width = self.width;
        let mut removed = None;
        match change {
            Change::Set(i, v) => {
                cells[view.slot(view.index(read(i))?)] = read(v);
            }
            Change::Push(_) | Change::Array(Edit::Insert(..) | Edit::Unshift(_)) => {
                let (pos, v) = match change {
                    Change::Push(v) => (view.len, v),
                    Change::Array(Edit::Unshift(v)) => (0, v),
                    Change::Array(Edit::Insert(i, v)) => {
                        let x = read(i);
                        (
                            if x == view.len as f64 {
                                view.len
                            } else {
                                view.signed_index(x)?
                            },
                            v,
                        )
                    }
                    _ => unreachable!(),
                };
                let parent = &mut rings[root];
                if parent.len == parent.capacity {
                    return None;
                }
                parent.insert_at(cells, self.from + pos, read(v));
                width = width.saturating_add(1).min(parent.capacity - self.from);
            }
            Change::Shift | Change::Pop | Change::Remove(_) | Change::Array(Edit::Remove(_)) => {
                let pos = match change {
                    Change::Shift => view.index(0.)?,
                    Change::Pop => view.len.checked_sub(1)?,
                    Change::Remove(i) => view.index(read(i))?,
                    Change::Array(Edit::Remove(i)) => view.signed_index(read(i))?,
                    _ => unreachable!(),
                };
                removed = Some(rings[root].take_at(cells, self.from + pos));
                width -= 1;
            }
            Change::Clear => {
                let parent = &mut rings[root];
                for i in self.from + view.len..parent.len {
                    cells[parent.slot(i - view.len)] = cells[parent.slot(i)];
                }
                parent.len -= view.len;
                width = 0;
            }
            Change::Array(Edit::Concat(other)) => {
                let src = Ring::resolve(rings, address(other.root, regs)?)?;
                let parent = &mut rings[root];
                if src.len > parent.capacity - parent.len {
                    return None;
                }
                splice(parent, self.from + view.len, src, cells);
                width = (width + src.len).min(parent.capacity - self.from);
            }
            _ => unreachable!("only LIST edits can target a slice"),
        }
        rings[id].slice = Some(Self { width, ..self });
        removed
    }
}

// Snapshot before moving the suffix. Source and destination may be
// overlapping windows on the same ring.
#[inline(never)]
fn splice(parent: &mut Ring, at: usize, src: Ring, cells: &mut [f64]) {
    let mut values = vec![0.; src.len];
    for (i, x) in src.elements(cells).enumerate() {
        values[i] = x;
    }
    for i in (at..parent.len).rev() {
        cells[parent.slot(i + src.len)] = cells[parent.slot(i)];
    }
    for i in 0..src.len {
        cells[parent.slot(at + i)] = values[i];
    }
    parent.len += src.len;
}
