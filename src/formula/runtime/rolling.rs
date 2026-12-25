//! Read the requested suffix without cloning, resizing or mutating the ring.
//! In valid-sample mode a missing live value still sees the last N valid closes.
use super::HistoryRing;
use crate::formula::parser::rolling::Kind;
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy)]
pub(super) struct Observation {
    value: f64,
    bar: usize,
    ordinal: usize,
}

/// Pine counts bars for the initial wait and returned offset, but only
/// non-missing observations for eviction. These diverge even on short gaps.
#[derive(Debug)]
pub(super) struct ExtremeWindow {
    limit: usize,
    fixed: bool,
    high: bool,
    seen: usize,
    entries: VecDeque<Observation>,
}

impl Clone for ExtremeWindow {
    fn clone(&self) -> Self {
        let mut copy = Self::new(self.limit, self.fixed, self.high);
        copy.seen = self.seen;
        copy.entries.extend(self.entries.iter().copied());
        copy
    }
}

impl ExtremeWindow {
    pub(super) fn new(limit: usize, fixed: bool, high: bool) -> Self {
        Self {
            limit,
            fixed,
            high,
            seen: 0,
            entries: VecDeque::with_capacity(limit),
        }
    }

    fn wins(&self, newer: f64, older: f64) -> bool {
        if self.high {
            newer >= older
        } else {
            newer <= older
        }
    }

    fn expires(&self) -> bool {
        self.entries
            .front()
            .is_some_and(|item| self.seen - item.ordinal >= self.limit)
    }

    pub(super) fn push(&mut self, value: f64, bar: usize) {
        if !value.is_finite() {
            return;
        }
        if self.expires() {
            self.entries.pop_front();
        }
        // Fixed periods use a monotonic deque. A changing period needs the
        // entire bounded suffix so the next call can request a larger window.
        if self.fixed {
            while self
                .entries
                .back()
                .is_some_and(|item| self.wins(value, item.value))
            {
                self.entries.pop_back();
            }
        }
        self.entries.push_back(Observation {
            value,
            bar,
            ordinal: self.seen,
        });
        self.seen += 1;
    }

    pub(super) fn read(&self, value: f64, length: f64, bar: usize, offset: bool) -> f64 {
        if !(1.0..=self.limit as f64).contains(&length) || length.fract() != 0. {
            return f64::NAN;
        }
        let n = length as usize;
        if bar < n - 1 {
            return f64::NAN;
        }
        let valid = value.is_finite();
        let best = if self.fixed {
            // A preview can expire at most the oldest entry. Do not pop it
            // until the close, since the tick may still turn into a gap.
            self.entries.get(usize::from(valid && self.expires()))
        } else {
            self.entries
                .iter()
                .rev()
                .take(n - usize::from(valid))
                .reduce(|newer, older| {
                    if self.wins(newer.value, older.value) {
                        newer
                    } else {
                        older
                    }
                })
        };
        if valid && best.is_none_or(|old| self.wins(value, old.value)) {
            return if offset { 0. } else { value };
        }
        match best {
            Some(item) if offset => -((bar - item.bar) as f64),
            Some(item) => item.value,
            None => f64::NAN,
        }
    }
}

pub(super) fn read(
    history: &HistoryRing,
    kind: Kind,
    current: f64,
    length: f64,
    biased: bool,
    skip_na: bool,
) -> f64 {
    use Kind::*;
    let limit = history.cap + usize::from(!skip_na);
    if !(1.0..=limit as f64).contains(&length) || length.fract() != 0. {
        return f64::NAN;
    }
    let n = length as usize;
    let newest = (!skip_na || current.is_finite()).then_some(current);
    let values = || {
        newest
            .into_iter()
            .chain(history.buf.iter().rev().copied())
            .take(n)
    };
    if matches!(kind, High | HighBars | Low | LowBars) {
        // Missing observations count as bars. Newer ties win.
        let high = matches!(kind, High | HighBars);
        let mut best = f64::NAN;
        let mut offset = f64::NAN;
        for (i, x) in values().enumerate() {
            if x.is_finite() && (best.is_nan() || if high { x > best } else { x < best }) {
                best = x;
                offset = i as f64;
            }
        }
        return if matches!(kind, HighBars | LowBars) {
            offset
        } else {
            best
        };
    }
    if history.buf.len() + usize::from(newest.is_some()) < n {
        return f64::NAN;
    }
    // Center second moments on the same compensated mean as ta.sma.
    // Recursively updating the mean changes the rank of identical samples
    // when e.g. a seven-bar window rotates by one observation.
    if matches!(kind, Mean | Deviation | Variance) {
        if kind != Mean && !biased && n == 1 {
            return f64::NAN;
        }
        // Even a correctly rounded sum divided by N can miss a constant
        // input by one ULP. Check equality, not a tolerance: real one-ULP
        // moves must still count. The warmup check guarantees a first value.
        let mut sample = values();
        let first = sample.next().unwrap();
        if first.is_finite() && sample.all(|x| x == first) {
            return if kind == Mean { first } else { 0. };
        }
        let center = compensated(values()) / length;
        if kind == Mean {
            return center;
        }
        let ss = compensated(values().map(|x| (x - center) * (x - center)));
        let variance = ss / if biased { length } else { length - 1. };
        return if kind == Deviation {
            variance.sqrt()
        } else {
            variance
        };
    }
    let mut total = 0.;
    for (i, x) in values().enumerate() {
        if !x.is_finite() {
            return f64::NAN;
        }
        total += if kind == Weighted {
            x * (n - i) as f64
        } else {
            x
        };
    }
    match kind {
        Sum => total,
        Weighted => total / (length * (length + 1.) * 0.5),
        MeanDeviation => {
            let center = total / length;
            values().map(|x| (x - center).abs()).sum::<f64>() / length
        }
        _ => unreachable!(),
    }
}

// Neumaier summation, O(1) extra space and no changes to preview state.
fn compensated(values: impl Iterator<Item = f64>) -> f64 {
    let (mut sum, mut error) = (0.0_f64, 0.);
    for x in values {
        let next = sum + x;
        error += if sum.abs() >= x.abs() {
            (sum - next) + x
        } else {
            (x - next) + sum
        };
        sum = next;
    }
    sum + error
}
