//! Average absolute deviation over adjacent windows. Each lane computes
//! one output in precisely the scalar summation order (newest, then history
//! from oldest to newest). No reassociation, rolling sum or unsafe loads.
use super::{super::HistoryRing, BLOCK};
use crate::formula::MAX_AVEDEV_PERIOD;

const LANES: usize = 16;
const _: () = assert!(BLOCK.is_multiple_of(LANES));

pub(super) fn evaluate(ring: &mut HistoryRing, input: &[f64], dst: &mut [f64]) {
    let cap = ring.cap;
    let count = dst.len();
    let end = cap + count;
    let period = (cap + 1) as f64;
    // Missing history is padding, never committed to the ring. Extra rows
    // in the final tile are discarded. The fixed buffer fits every period.
    let mut values = [f64::NAN; MAX_AVEDEV_PERIOD + BLOCK];
    let (left, right) = ring.buf.as_slices();
    let first = cap - ring.buf.len();
    values[first..first + left.len()].copy_from_slice(left);
    values[first + left.len()..cap].copy_from_slice(right);
    values[cap..end].copy_from_slice(&input[..count]);
    for (i, tile) in dst.chunks_mut(LANES).enumerate() {
        let at = i * LANES;
        let newest = values[at + cap..].first_chunk::<LANES>().unwrap();
        let mut mean = *newest;
        let history = &values[at..at + cap + LANES - 1];
        for row in history.array_windows::<LANES>() {
            for lane in 0..LANES {
                mean[lane] += row[lane];
            }
        }
        let mut dev = [0.; LANES];
        for lane in 0..LANES {
            mean[lane] /= period;
            dev[lane] = (newest[lane] - mean[lane]).abs();
        }
        for row in history.array_windows::<LANES>() {
            for lane in 0..LANES {
                dev[lane] += (row[lane] - mean[lane]).abs();
            }
        }
        for (dst, x) in tile.iter_mut().zip(dev) {
            *dst = x / period;
        }
    }
    // Preserve the scalar missing-value result even for infinities. Avoid
    // branching inside the two reductions. The count only uses integer math.
    let missing = |x: f64| usize::from(!x.is_finite());
    let mut invalid = values[..cap].iter().copied().map(missing).sum::<usize>();
    for (row, y) in dst.iter_mut().enumerate() {
        invalid += missing(values[cap + row]);
        if invalid != 0 {
            *y = f64::NAN;
        }
        invalid -= missing(values[row]);
    }
    let keep = (ring.buf.len() + count).min(cap);
    ring.buf.clear();
    ring.buf.extend(values[end - keep..end].iter().copied());
}
