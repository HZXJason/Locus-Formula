//! In-place edits on logical indices. Only the shorter side moves when
//! inserting or removing an item. All validation precedes the first write.
use super::{address, Ring};
use crate::formula::parser::lists::edits::Edit;

impl Ring {
    pub(super) fn take_at(&mut self, cells: &mut [f64], i: usize) -> f64 {
        debug_assert!(i < self.len);
        let removed = cells[self.slot(i)];
        if i < self.len / 2 {
            for j in (1..=i).rev() {
                cells[self.slot(j)] = cells[self.slot(j - 1)];
            }
            self.shift();
        } else {
            for j in i..self.len - 1 {
                cells[self.slot(j)] = cells[self.slot(j + 1)];
            }
            self.len -= 1;
        }
        removed
    }

    pub(super) fn insert_at(&mut self, cells: &mut [f64], i: usize, v: f64) {
        debug_assert!(i <= self.len && self.len < self.capacity);
        if i < self.len - i {
            self.start = if self.start == 0 {
                self.capacity - 1
            } else {
                self.start - 1
            };
            for j in 0..i {
                cells[self.slot(j)] = cells[self.slot(j + 1)];
            }
        } else {
            for j in (i..self.len).rev() {
                cells[self.slot(j + 1)] = cells[self.slot(j)];
            }
        }
        cells[self.slot(i)] = v;
        self.len += 1;
    }
}

pub(super) fn apply(
    rings: &mut [Ring],
    cells: &mut [f64],
    regs: &[f64],
    root: usize,
    edit: Edit,
    text: &mut super::Frame<'_>,
) -> Option<f64> {
    let read = |r: u16| regs[usize::from(r)];
    if let Edit::Transform {
        source,
        standardize,
        integer,
    } = edit
    {
        use crate::formula::parser::{eval_math_unary, MathUnaryOp};
        // The result owns independent storage. Reset on every clock,
        // including a missing source or an empty standardization sample.
        rings[root].len = 0;
        let src = Ring::resolve(rings, address(source.root, regs)?)?;
        let dest = &mut rings[root];
        debug_assert!(src.len <= dest.capacity);
        let params = if standardize {
            let (mean, var) = super::queries::moments(src.elements(cells).map(|x| (x, x)), true)?;
            Some((mean, var.sqrt()))
        } else {
            None
        };
        for i in 0..src.len {
            let x = cells[src.slot(i)];
            let v = match params {
                None => x.abs(),
                Some((mean, sd)) => (x - mean) / sd,
            };
            cells[dest.slot(i)] = if integer {
                eval_math_unary(MathUnaryOp::Int, v)
            } else if v.is_finite() {
                v
            } else {
                f64::NAN
            };
        }
        dest.len = src.len;
        return None;
    }
    if let Edit::Sort {
        source,
        key,
        descending,
    } = edit
    {
        let src = match source {
            Some(list) => match address(list.root, regs) {
                Some(i) => Some(i),
                None => {
                    rings[root].len = 0;
                    return None;
                }
            },
            None => None,
        };
        super::order::sort(
            rings,
            cells,
            root,
            src,
            (key, super::is_truthy(read(descending))),
            text,
        );
        return None;
    }
    if let Edit::Concat(src) = edit {
        // Freeze the source bounds. Even Q.CONCAT(Q) writes only into the
        // unused portion of the ring, so the original values stay readable.
        let source = Ring::resolve(rings, address(src.root, regs)?)?;
        let dest = &mut rings[root];
        if source.len <= dest.capacity - dest.len {
            for i in 0..source.len {
                cells[dest.slot(dest.len + i)] = cells[source.slot(i)];
            }
            dest.len += source.len;
        } else {
            text.diagnostics.list_budget_drops += 1;
        }
        return None;
    }
    if let Edit::Slice { source, from, to } = edit {
        super::slices::Slice::create(
            rings,
            root,
            address(source.root, regs),
            read(from),
            read(to),
        );
        return None;
    }
    let mut view;
    let ring = if rings[root].slice.is_some() {
        // Shape-changing edits on slices are handled by Slice::edit.
        debug_assert!(matches!(
            edit,
            Edit::Set(..) | Edit::Fill(..) | Edit::Reverse
        ));
        view = Ring::resolve(rings, root)?;
        &mut view
    } else {
        &mut rings[root]
    };
    match edit {
        Edit::Split(src, sep) => {
            ring.start = 0;
            let start = ring.base;
            let dst = &mut cells[start..start + ring.capacity];
            ring.len = text.split(read(src), read(sep), dst).unwrap_or(0) as usize;
        }
        Edit::Set(i, v) => {
            let i = ring.signed_index(read(i))?;
            cells[ring.slot(i)] = read(v);
        }
        Edit::Remove(i) => {
            let i = ring.signed_index(read(i))?;
            return Some(ring.take_at(cells, i));
        }
        Edit::Unshift(v) => {
            if ring.len == ring.capacity {
                text.diagnostics.list_budget_drops += 1;
                ring.len = ring.len.checked_sub(1)?;
            }
            ring.insert_at(cells, 0, read(v));
        }
        Edit::Insert(i, v) => {
            if ring.len == ring.capacity {
                text.diagnostics.list_budget_drops += 1;
                return None;
            }
            let x = read(i);
            let index = if x == ring.len as f64 {
                ring.len
            } else {
                ring.signed_index(x)?
            };
            ring.insert_at(cells, index, read(v));
        }
        Edit::Fill(v, from, to) => {
            let end = ring.len as f64;
            let lo = from.map_or(0., read);
            let hi = to.map_or(end, read);
            if lo.fract() != 0. || hi.fract() != 0. || lo < 0. || hi > end || hi < lo {
                return None;
            }
            for i in lo as usize..hi as usize {
                cells[ring.slot(i)] = read(v);
            }
        }
        Edit::Reverse => {
            for i in 0..ring.len / 2 {
                cells.swap(ring.slot(i), ring.slot(ring.len - i - 1));
            }
        }
        Edit::Slice { .. } | Edit::Concat(_) | Edit::Sort { .. } | Edit::Transform { .. } => {
            unreachable!("multi-list edit")
        }
    }
    None
}
