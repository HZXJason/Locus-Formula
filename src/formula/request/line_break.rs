//! Price-driven target clock. A confirmed source close can extend the
//! range, reverse it or produce no observation at all. Only emitted lines
//! participate in history and window operators.
use super::Bar;
use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub(super) struct Lines {
    depth: u16,
    emitted: u64,
    edge: Option<(f64, f64)>,
    highs: VecDeque<(u64, f64)>,
    lows: VecDeque<(u64, f64)>,
}

impl Lines {
    pub(super) fn new(depth: u16) -> Self {
        Self {
            depth,
            emitted: 0,
            edge: None,
            highs: VecDeque::with_capacity(depth.into()),
            lows: VecDeque::with_capacity(depth.into()),
        }
    }

    pub(super) fn preview(&self, raw: Bar) -> Option<Bar> {
        let (low, high) = self.edge?;
        let open = if raw.close > self.highs.front().map_or(high, |s| s.1) {
            high
        } else if raw.close < self.lows.front().map_or(low, |s| s.1) {
            low
        } else {
            return None;
        };
        Some(Bar {
            open,
            high: open.max(raw.close),
            low: open.min(raw.close),
            ..raw
        })
    }

    pub(super) fn commit(&mut self, raw: Bar) -> Option<Bar> {
        if self.edge.is_none() {
            self.edge = Some((raw.close, raw.close));
            return None;
        }
        let line = self.preview(raw)?;
        self.edge = Some((line.low, line.high));
        self.emitted += 1;
        let oldest = self.emitted.saturating_sub(u64::from(self.depth));
        for (queue, price, high) in [
            (&mut self.highs, line.high, true),
            (&mut self.lows, line.low, false),
        ] {
            if queue.front().is_some_and(|s| s.0 <= oldest) {
                queue.pop_front();
            }
            while queue
                .back()
                .is_some_and(|&(_, old)| if high { old <= price } else { old >= price })
            {
                queue.pop_back();
            }
            queue.push_back((self.emitted, price));
        }
        Some(line)
    }
}
