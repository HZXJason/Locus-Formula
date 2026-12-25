//! Keys and values grow together before editing. Keep the two spans
//! contiguous and in the same insertion order.
use super::Ring;
use crate::formula::parser::{maps::Edit, Reg};

impl Ring {
    pub(super) fn find_key(&self, cells: &[f64], key: f64) -> Option<usize> {
        debug_assert_eq!(self.start, 0);
        if !key.is_finite() {
            return None;
        }
        let base = self.base;
        cells[base..base + self.len].iter().position(|v| *v == key)
    }

    fn remove_pair_slot(&mut self, cells: &mut [f64], index: usize) {
        let at = self.base + index;
        cells.copy_within(at + 1..(self.base + self.len), at);
        self.len -= 1;
    }
}

fn put(keys: &mut Ring, values: &mut Ring, cells: &mut [f64], key: f64, value: f64) -> bool {
    if !key.is_finite() {
        return false;
    }
    let i = if let Some(i) = keys.find_key(cells, key) {
        i
    } else {
        if keys.len == keys.capacity {
            return false;
        }
        let i = keys.len;
        cells[keys.base + i] = key;
        keys.len += 1;
        values.len += 1;
        i
    };
    cells[values.base + i] = value;
    true
}

pub(super) fn apply(
    rings: &mut [Ring],
    cells: &mut [f64],
    regs: &[f64],
    roots: [Reg; 2],
    edit: Edit,
    drops: &mut u32,
) -> f64 {
    let [k, v] = roots.map(usize::from);
    let (mut keys, mut values) = (rings[k], rings[v]);
    debug_assert_eq!(keys.len, values.len);
    debug_assert_eq!(keys.capacity, values.capacity);
    let result = match edit {
        Edit::Clear => {
            keys.len = 0;
            values.len = 0;
            1.
        }
        Edit::Put(key, item) => f64::from(put(
            &mut keys,
            &mut values,
            cells,
            regs[usize::from(key)],
            regs[usize::from(item)],
        )),
        Edit::Remove(key) => {
            let Some(i) = keys.find_key(cells, regs[usize::from(key)]) else {
                return f64::NAN;
            };
            let previous = cells[values.base + i];
            keys.remove_pair_slot(cells, i);
            values.remove_pair_slot(cells, i);
            previous
        }
        Edit::Extend(src_keys, src_values) => {
            let (Some(from), Some(v)) = (
                super::address(src_keys.root, regs),
                super::address(src_values.root, regs),
            ) else {
                return 0.;
            };
            if k == from {
                return 1.;
            }
            let src_keys = rings[from];
            let src_values = rings[v];
            // A full map may still accept updates. Check the number of
            // distinct new keys first so a failed merge changes nothing.
            if src_keys.len > keys.capacity - keys.len {
                let mut left = keys.capacity - keys.len;
                for i in 0..src_keys.len {
                    if keys.find_key(cells, cells[src_keys.base + i]).is_none() {
                        if left == 0 {
                            *drops += 1;
                            return 0.;
                        }
                        left -= 1;
                    }
                }
            }
            for i in 0..src_keys.len {
                let key = cells[src_keys.base + i];
                let value = cells[src_values.base + i];
                let ok = put(&mut keys, &mut values, cells, key, value);
                debug_assert!(ok);
            }
            1.
        }
    };
    if let Edit::Put(key, _) = edit {
        if result == 0. && regs[usize::from(key)].is_finite() {
            *drops += 1;
        }
    }
    rings[k] = keys;
    rings[v] = values;
    result
}
