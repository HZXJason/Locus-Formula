//! Logical ordering for wrapped LISTs and whole MATRIX rows. Permutations
//! use bounded scratch and break ties by the original position.
use super::{Frame, Ring};
use crate::formula::parser::lists::order::{Key, Search};
use std::cmp::Ordering;

impl Key {
    pub(super) fn read(self, item: f64, rings: &[Ring], cells: &[f64]) -> f64 {
        match self.field {
            None => item,
            Some((pool, offset)) => rings[usize::from(pool.root)]
                .field(item, offset)
                .map_or(f64::NAN, |i| cells[i]),
        }
    }

    fn compare(self, x: f64, y: f64, frame: &Frame<'_>) -> Ordering {
        if !x.is_finite() || !y.is_finite() {
            return y.is_finite().cmp(&x.is_finite());
        }
        if self.text {
            frame.compare(x, y)
        } else {
            x.partial_cmp(&y).expect("finite values")
        }
    }

    pub(super) fn permutation(self, ids: &mut [usize], keys: &[f64], desc: bool, text: &Frame<'_>) {
        for (i, slot) in ids.iter_mut().enumerate() {
            *slot = i;
        }
        ids.sort_unstable_by(|&i, &j| {
            let cmp = self.compare(keys[i], keys[j], text);
            (if desc { cmp.reverse() } else { cmp }).then(i.cmp(&j))
        });
    }

    pub(super) fn binary(
        self,
        source: Ring,
        needle: f64,
        how: Search,
        rings: &[Ring],
        cells: &[f64],
        text: &Frame<'_>,
    ) -> f64 {
        if source.len == 0 || !needle.is_finite() {
            return -1.;
        }
        let cmp = |i| self.compare(self.read(cells[source.slot(i)], rings, cells), needle, text);
        let mut lo = 0;
        let mut hi = source.len;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let order = cmp(mid);
            if order.is_lt() || (order.is_eq() && how == Search::Right) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let hit = lo < source.len && cmp(lo).is_eq();
        match how {
            Search::Exact if !hit => -1.,
            Search::Left if !hit => lo as f64 - 1.,
            Search::Right if lo > 0 && cmp(lo - 1).is_eq() => (lo - 1) as f64,
            _ => lo as f64,
        }
    }
}

#[inline(never)]
pub(super) fn sort(
    rings: &mut [Ring],
    cells: &mut [f64],
    dest: usize,
    source: Option<usize>,
    order: (Key, bool),
    text: &Frame<'_>,
) {
    let (key, desc) = order;
    let Some(src) = Ring::resolve(rings, source.unwrap_or(dest)) else {
        if source.is_some() {
            rings[dest].len = 0;
        }
        return;
    };
    let n = src.len;
    let mut ids = vec![0usize; n];
    let mut tmp = vec![0.; n];
    for (i, item) in src.elements(cells).enumerate() {
        tmp[i] = key.read(item, rings, cells);
    }
    key.permutation(&mut ids, &tmp, desc, text);
    let dst = &mut rings[dest];
    if source.is_some() {
        // A new list of INTs. The receiver may be a smaller selected view.
        debug_assert!(dst.capacity >= src.len);
        dst.start = 0;
        dst.len = src.len;
        for (i, &id) in ids.iter().enumerate() {
            cells[dst.base + i] = id as f64;
        }
    } else {
        for (i, v) in src.elements(cells).enumerate() {
            tmp[i] = v;
        }
        for (i, &id) in ids.iter().enumerate() {
            cells[src.slot(i)] = tmp[id];
        }
    }
}
