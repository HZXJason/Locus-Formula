//! Row-major matrices share the fixed list bank and its rollback boundary.
//! A matrix never wraps. Row/column results are ordinary independent rings.
mod algebra;
mod numeric;
use super::Ring;
use crate::formula::parser::{
    matrices::{Axis, Bounds, Edit, Query},
    Reg,
};

fn integer(n: f64, maximum: usize) -> Option<usize> {
    (n >= 0.0 && n <= maximum as f64 && n.fract() == 0.).then_some(n as usize)
}
fn index(n: f64, len: usize) -> Option<usize> {
    integer(n, len.checked_sub(1)?)
}

impl Ring {
    fn dims(&self) -> [usize; 2] {
        self.shape.map(usize::from)
    }
    fn fits(&self, r: usize, c: usize) -> bool {
        let cap = self.capacity;
        r <= cap && c <= cap && r * c <= cap
    }
    fn resize_matrix(&mut self, r: usize, c: usize) {
        debug_assert!(self.fits(r, c));
        self.start = 0;
        self.shape = [r as u16, c as u16];
        self.len = r * c;
    }
    fn cell(&self, r: f64, c: f64) -> Option<usize> {
        let [h, w] = self.dims();
        Some(self.base + index(r, h)? * w + index(c, w)?)
    }
    pub(super) fn matrix_read(&self, query: Query, cells: &[f64], regs: &[f64]) -> f64 {
        match query {
            Query::Rows => f64::from(self.shape[0]),
            Query::Columns => f64::from(self.shape[1]),
            Query::Measure(metric, int) => numeric::measure(*self, cells, metric, int),
            Query::At(r, c) => self
                .cell(regs[r as usize], regs[c as usize])
                .map_or(f64::NAN, |i| cells[i]),
        }
    }
    fn bounds(&self, b: Bounds, regs: &[f64]) -> Option<[usize; 4]> {
        let [h, w] = self.dims();
        let mut out = [0, h, 0, w];
        for (i, r) in b.0.into_iter().enumerate() {
            if r != Reg::MAX {
                out[i] = integer(regs[r as usize], if i < 2 { h } else { w })?;
            }
        }
        (out[0] <= out[1] && out[2] <= out[3]).then_some(out)
    }
    pub(super) fn axis(&self, axis: Axis) -> (usize, usize) {
        let [h, w] = self.dims();
        if axis == Axis::Row {
            (h, w)
        } else {
            (w, h)
        }
    }
    fn insert_axis(
        &mut self,
        axis: Axis,
        at: usize,
        source: Option<Ring>,
        default: f64,
        cells: &mut [f64],
    ) -> Option<()> {
        let (mut n, mut m) = self.axis(axis);
        if let Some(src) = source {
            if self.len == 0 && m == 0 {
                n = 0;
                m = src.len;
            }
            if src.len != m {
                return None;
            }
        }
        if at > n || !self.fits(n + 1, m) {
            return None;
        }
        let base = self.base;
        let item = |i: usize, arr: &[f64]| source.map_or(default, |s| arr[s.slot(i)]);
        if axis == Axis::Row {
            let first = base + at * m;
            cells.copy_within(first..base + n * m, first + m);
            for i in 0..m {
                cells[first + i] = item(i, cells);
            }
            self.resize_matrix(n + 1, m);
        } else {
            // Traverse backwards so the wider rows never clobber unread input.
            for i in (0..m).rev() {
                let old = base + i * n;
                let new = old + i;
                cells.copy_within(old + at..old + n, new + at + 1);
                cells.copy_within(old..old + at, new);
                cells[new + at] = item(i, cells);
            }
            self.resize_matrix(m, n + 1);
        }
        Some(())
    }
    fn remove_axis(&mut self, axis: Axis, at: usize, cells: &mut [f64]) {
        let (n, m) = self.axis(axis);
        let base = self.base;
        if axis == Axis::Row {
            cells.copy_within(base + (at + 1) * m..base + n * m, base + at * m);
            self.resize_matrix(n - 1, m);
        } else {
            for i in 0..m {
                let old = base + i * n;
                let new = old - i;
                cells.copy_within(old..old + at, new);
                cells.copy_within(old + at + 1..old + n, new + at);
            }
            self.resize_matrix(m, n - 1);
        }
    }
}

pub(super) fn apply(
    rings: &mut [Ring],
    cells: &mut [f64],
    regs: &[f64],
    root: Reg,
    edit: Edit,
    text_order: &super::Frame<'_>,
) -> f64 {
    let mut dst = rings[root as usize];
    let ok = perform(&mut dst, rings, cells, regs, edit, text_order).is_some();
    if !ok
        && matches!(
            edit,
            Edit::Init(..)
                | Edit::Cut { .. }
                | Edit::Vector { .. }
                | Edit::Compute(_)
                | Edit::Transform(..)
        )
    {
        // A temporary result must never expose a previous evaluation's data.
        dst.resize_matrix(0, 0);
    }
    rings[root as usize] = dst;
    f64::from(ok)
}

fn perform(
    dst: &mut Ring,
    rings: &mut [Ring],
    cells: &mut [f64],
    regs: &[f64],
    edit: Edit,
    text_order: &super::Frame<'_>,
) -> Option<()> {
    let val = |r: Reg| regs[r as usize];
    let base = dst.base;
    let cap = dst.capacity;
    let [h, w] = dst.dims();
    match edit {
        Edit::Init(r, c, v) => {
            let (r, c) = (integer(val(r), cap)?, integer(val(c), cap)?);
            if !dst.fits(r, c) {
                return None;
            }
            cells[base..base + r * c].fill(val(v));
            dst.resize_matrix(r, c);
        }
        Edit::Set(r, c, v) => cells[dst.cell(val(r), val(c))?] = val(v),
        Edit::Fill(value, bounds) => {
            let [top, bottom, left, right] = dst.bounds(bounds, regs)?;
            for i in top..bottom {
                cells[base + i * w + left..base + i * w + right].fill(val(value));
            }
        }
        Edit::Reshape(r, c) => {
            let (r, c) = (integer(val(r), cap)?, integer(val(c), cap)?);
            if r * c != dst.len {
                return None;
            }
            dst.resize_matrix(r, c);
        }
        Edit::Swap(axis, a, b) => {
            let (n, m) = dst.axis(axis);
            let (a, b) = (index(val(a), n)?, index(val(b), n)?);
            for i in 0..m {
                let at = |j| {
                    base + if axis == Axis::Row {
                        j * w + i
                    } else {
                        i * w + j
                    }
                };
                cells.swap(at(a), at(b));
            }
        }
        Edit::Reverse => cells[base..base + h * w].reverse(),
        Edit::Cut {
            source,
            bounds,
            transpose,
        } => {
            let src = rings[super::address(source.root, regs)?];
            let [top, bottom, left, right] = src.bounds(bounds, regs)?;
            let (r, c) = (bottom - top, right - left);
            let stride = src.dims()[1];
            if !dst.fits(r, c) {
                return None;
            }
            for i in 0..r {
                let from = src.base + (top + i) * stride + left;
                if transpose {
                    for j in 0..c {
                        cells[base + j * r + i] = cells[from + j];
                    }
                } else {
                    cells.copy_within(from..from + c, base + i * c);
                }
            }
            if transpose {
                dst.resize_matrix(c, r);
            } else {
                dst.resize_matrix(r, c);
            }
        }
        Edit::Vector {
            source,
            axis,
            index: position,
            remove,
        } => {
            let src = &mut rings[super::address(source.root, regs)?];
            let (n, m) = src.axis(axis);
            let at = if position == Reg::MAX {
                n.checked_sub(1)?
            } else {
                index(val(position), n)?
            };
            if m > cap {
                return None;
            }
            let first = src.base;
            if axis == Axis::Row {
                cells.copy_within(first + at * m..first + (at + 1) * m, base);
            } else {
                for i in 0..m {
                    cells[base + i] = cells[first + i * n + at];
                }
            }
            dst.start = 0;
            dst.len = m;
            if remove {
                src.remove_axis(axis, at, cells);
            }
        }
        Edit::Insert {
            axis,
            index,
            source,
            default,
        } => {
            let n = dst.axis(axis).0;
            let at = if index == Reg::MAX {
                n
            } else {
                integer(val(index), n)?
            };
            dst.insert_axis(
                axis,
                at,
                match source {
                    Some(src) => Some(Ring::resolve(rings, super::address(src.root, regs)?)?),
                    None => None,
                },
                val(default),
                cells,
            )?;
        }
        Edit::Compute(calc) => return numeric::compute(dst, rings, cells, regs, calc),
        Edit::Transform(source, op, int) => {
            return algebra::transform(
                dst,
                rings[super::address(source.root, regs)?],
                cells,
                regs,
                op,
                int,
            )
        }
        Edit::Sort(order) => return numeric::sort(*dst, rings, cells, regs, order, text_order),
        Edit::Concat(source) => {
            let src = rings[super::address(source.root, regs)?];
            let [r, c] = src.dims();
            if c != w || !dst.fits(h + r, w) {
                return None;
            }
            let from = src.base;
            cells.copy_within(from..from + r * c, base + h * w);
            dst.resize_matrix(h + r, w);
        }
    }
    Some(())
}
