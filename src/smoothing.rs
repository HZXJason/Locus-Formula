//! Scalar state for the formula interpreter and synthetic bar clocks.
//! No instrument lookup, registry, display settings or plot definitions.
use crate::Bar;

/// A window seed followed by exponential smoothing. A preview never commits.
#[derive(Clone, Debug)]
pub(crate) struct SeededMean {
    size: usize,
    remaining: usize,
    sum: f64,
    last: f64,
    weight: f64,
}
impl SeededMean {
    pub(crate) fn new(n: usize) -> Self {
        let size = n.max(1);
        Self {
            size,
            remaining: size,
            sum: 0.,
            last: f64::NAN,
            weight: 2. / (size as f64 + 1.),
        }
    }
    pub(crate) fn eval_live(&self, x: f64) -> f64 {
        if !x.is_finite() {
            return f64::NAN;
        }
        match self.remaining {
            0 => self.last + self.weight * (x - self.last),
            1 => (self.sum + x) / self.size as f64,
            _ => f64::NAN,
        }
    }
    pub(crate) fn commit_evaluated(&mut self, x: f64, y: f64) {
        if !x.is_finite() {
            return;
        }
        if self.remaining > 1 {
            self.sum += x;
        }
        self.remaining = self.remaining.saturating_sub(1);
        if self.remaining == 0 {
            self.last = y;
        }
    }
}

/// Running range scale for the brick and reversal generators.
#[derive(Clone, Debug)]
pub(crate) struct RangeScale {
    close: Option<f64>,
    length: f64,
    remaining: usize,
    scale: f64,
}
impl RangeScale {
    pub(crate) fn new(n: usize) -> Self {
        let length = n.max(1);
        Self {
            close: None,
            length: length as f64,
            remaining: length,
            scale: 0.,
        }
    }
    pub(crate) fn push(&mut self, b: &Bar) -> f64 {
        if !b.high.is_finite() || !b.low.is_finite() || !b.close.is_finite() {
            return f64::NAN;
        }
        let mut span = (b.high - b.low).abs();
        if let Some(p) = self.close {
            span = span.max((b.high - p).abs()).max((b.low - p).abs());
        }
        if !span.is_finite() {
            return f64::NAN;
        }
        self.close = Some(b.close);
        if self.remaining == 0 {
            self.scale = (self.scale * (self.length - 1.) + span) / self.length;
        } else {
            self.scale += span;
            self.remaining -= 1;
            if self.remaining > 0 {
                return f64::NAN;
            }
            self.scale /= self.length;
        }
        self.scale
    }
}
