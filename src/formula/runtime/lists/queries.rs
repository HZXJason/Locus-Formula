//! Read a ring in logical order. Scans never linearize it, and selection
//! uses bounded scratch without disturbing aliases or the next write.
use super::{address, is_truthy, Ring};
use crate::formula::parser::lists::queries::{Metric, Query};

impl Ring {
    pub(super) fn elements<'a>(
        self,
        cells: &'a [f64],
    ) -> impl DoubleEndedIterator<Item = f64> + ExactSizeIterator + 'a {
        (0..self.len).map(move |i| cells[self.slot(i)])
    }

    pub(super) fn signed_index(&self, i: f64) -> Option<usize> {
        self.index(if i < 0. { self.len as f64 + i } else { i })
    }

    pub(super) fn query(
        &self,
        query: Query,
        rings: &[Self],
        cells: &[f64],
        regs: &[f64],
        text: &mut super::Frame<'_>,
    ) -> Option<f64> {
        let read = |r: u16| regs[usize::from(r)];
        Some(match query {
            Query::Snapshot { .. } => self.len as f64,
            Query::Path {
                records,
                x,
                time,
                price,
                dual,
                when,
            } => {
                if when.is_some_and(|r| !is_truthy(read(r))) {
                    return None;
                }
                let pool = &rings[usize::from(records.root)];
                let mut coords = Vec::with_capacity(self.len * if dual { 3 } else { 2 });
                for id in self.elements(cells) {
                    let value = |field: Option<u16>| {
                        field
                            .and_then(|off| pool.field(id, off))
                            .map_or(f64::NAN, |i| cells[i])
                    };
                    coords.push(value(x));
                    if dual {
                        coords.push(value(time));
                    }
                    coords.push(value(Some(price)));
                }
                text.path(&coords)?
            }
            Query::Join { separator, numeric } => {
                text.join(self.elements(cells), read(separator), numeric)?
            }
            Query::Get(index) => cells[self.slot(self.signed_index(read(index))?)],
            Query::Binary(key, v, bound) => key.binary(*self, read(v), bound, rings, cells, text),
            Query::Every => f64::from(self.elements(cells).all(is_truthy)),
            Query::Some => f64::from(self.elements(cells).any(is_truthy)),
            Query::Find {
                value,
                last,
                includes,
            } => {
                let wanted = read(value);
                // Scalar literal and computed strings/colors are interned
                // together. Record and drawing identities stay pool-local.
                let hit = |x| x == wanted;
                let pos = if last {
                    self.elements(cells).rposition(hit)
                } else {
                    self.elements(cells).position(hit)
                };
                if includes {
                    f64::from(pos.is_some())
                } else {
                    pos.map_or(-1., |i| i as f64)
                }
            }
            Query::Measure(metric, arg) => self.measure(cells, metric, arg.map(read))?,
            Query::Covariance(rhs, biased) => {
                let other = Self::resolve(rings, address(rhs.root, regs)?)?;
                if other.len != self.len {
                    return None;
                }
                moments(
                    self.elements(cells).zip(other.elements(cells)),
                    biased.is_none_or(|r| is_truthy(read(r))),
                )?
                .1
            }
        })
    }

    fn measure(&self, cells: &[f64], metric: Metric, arg: Option<f64>) -> Option<f64> {
        use Metric::*;
        let values = self.elements(cells).filter(|x| x.is_finite());
        let result = match metric {
            Min | Max if arg.is_none() || arg == Some(0.) => {
                if metric == Min {
                    values.reduce(f64::min)?
                } else {
                    values.reduce(f64::max)?
                }
            }
            Range => {
                let (lo, hi) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| {
                    (lo.min(x), hi.max(x))
                });
                hi - lo
            }
            Sum | Avg => {
                let (sum, n) = values.fold((0., 0u32), |(s, n), x| (s + x, n + 1));
                if n == 0 {
                    return None;
                }
                if metric == Sum {
                    sum
                } else {
                    sum / f64::from(n)
                }
            }
            Variance | Stdev => {
                let (_, v) = moments(values.map(|x| (x, x)), arg.is_none_or(is_truthy))?;
                if metric == Stdev {
                    v.sqrt()
                } else {
                    v
                }
            }
            PercentRank => {
                let key = cells[self.slot(self.index(arg?)?)];
                if !key.is_finite() {
                    return None;
                }
                let (le, n) =
                    values.fold((0u32, 0u32), |(le, n), x| (le + u32::from(x <= key), n + 1));
                100. * f64::from(le) / f64::from(n)
            }
            _ => ordered(values, metric, arg)?,
        };
        result.is_finite().then_some(result)
    }
}

// Online centered cross-product, with paired omission of missing samples.
pub(super) fn moments(pairs: impl Iterator<Item = (f64, f64)>, biased: bool) -> Option<(f64, f64)> {
    let (mut a, mut b, mut sum, mut n) = (0., 0., 0., 0.);
    for (x, y) in pairs {
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        n += 1.;
        let dx = x - a;
        a += dx / n;
        b += (y - b) / n;
        sum += dx * (y - b);
    }
    let denom = n - f64::from(!biased);
    (denom > 0. && sum.is_finite()).then_some((a, sum / denom))
}

#[inline(never)]
fn ordered(values: impl Iterator<Item = f64>, metric: Metric, arg: Option<f64>) -> Option<f64> {
    use Metric::*;
    let mut scratch: Vec<_> = values.collect();
    let n = scratch.len();
    if n == 0 {
        return None;
    }
    let data = &mut scratch[..n];
    let select = |a: &mut [f64], k| *a.select_nth_unstable_by(k, f64::total_cmp).1;
    Some(match metric {
        Min | Max => {
            let rank = arg?;
            if rank.fract() != 0. || !(0.0..n as f64).contains(&rank) {
                return None;
            }
            let k = if metric == Min {
                rank as usize
            } else {
                n - 1 - rank as usize
            };
            select(data, k)
        }
        Nearest | Interpolate => {
            let pct = arg?;
            if !(0.0..=100.).contains(&pct) {
                return None;
            }
            if metric == Nearest {
                let k = ((n as f64 * pct / 100.).ceil() as usize).saturating_sub(1);
                select(data, k.min(n - 1))
            } else {
                let pos = (n - 1) as f64 * pct / 100.;
                let k = pos as usize;
                let (left, v, _) = data.select_nth_unstable_by(pos.ceil() as usize, f64::total_cmp);
                if k == left.len() {
                    *v
                } else {
                    let low = left.iter().copied().reduce(f64::max)?;
                    low * (1. - pos.fract()) + *v * pos.fract()
                }
            }
        }
        Median | Mode => middle_or_mode(data, metric == Median),
        _ => unreachable!("scan metric"),
    })
}

pub(super) fn middle_or_mode(data: &mut [f64], median: bool) -> f64 {
    data.sort_unstable_by(f64::total_cmp);
    let n = data.len();
    if median {
        return data[(n - 1) / 2] * 0.5 + data[n / 2] * 0.5;
    }
    let (mut best, mut count, mut i) = (data[0], 1, 0);
    while i < n {
        let start = i;
        i += 1;
        while i < n && data[i] == data[start] {
            i += 1;
        }
        if i - start > count {
            best = data[start];
            count = i - start;
        }
    }
    best
}
