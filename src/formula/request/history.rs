//! Locate the confirmed end of each clock and apply any history limit once.
//! Walk candle boundaries without running expressions or opening live feeds.
//! Parent clocks are borrowed, so nesting needs no intermediate bar buffers.
use super::{accepts, Bar, Bucket, ConfirmedBar, Cursor, Data, Publication, Session, Updates};

// A reset can happen after a subscription has appended more confirmed bars.
// Freeze the visible index range, including replacements of the old tail.
struct Feed<'a> {
    frozen: &'a [ConfirmedBar],
    updates: Option<&'a Updates>,
    range: std::ops::Range<usize>,
}

impl Feed<'_> {
    fn read(&self, i: usize) -> Option<ConfirmedBar> {
        if let Some(event) = self.frozen.get(i) {
            return Some(*event);
        }
        match (self.updates?)(i - self.frozen.len()) {
            Publication::Ready(event) => Some(event),
            _ => None,
        }
    }
}

enum History<'a> {
    Opening(i64),
    Chart(&'a [Bar]),
    Published(Feed<'a>),
    Synthetic {
        raw: &'a History<'a>,
        kind: super::Candles,
        skip: usize,
    },
    Local {
        kind: Option<super::Candles>,
        parent: &'a History<'a>,
        bucket: &'a dyn Fn(i64) -> Option<Bucket>,
        skip: usize,
    },
}

impl History<'_> {
    fn visit(&self, cancelled: &dyn Fn() -> bool, emit: &mut dyn FnMut(Bar)) -> bool {
        match self {
            Self::Opening(_) => (),
            Self::Chart(bars) => {
                for chunk in bars.chunks(512) {
                    if cancelled() {
                        return false;
                    }
                    for bar in chunk {
                        emit(*bar);
                    }
                }
            }
            Self::Published(feed) => {
                let mut pending = None;
                for i in feed.range.clone() {
                    if i % 512 == 0 && cancelled() {
                        return false;
                    }
                    let Some(event) = feed.read(i) else { break };
                    let bar = event.bar();
                    if let Some(previous) = pending.replace(bar) {
                        if previous.time != bar.time {
                            emit(previous);
                        }
                    }
                }
                if let Some(last) = pending {
                    emit(last);
                }
            }
            Self::Synthetic { raw, kind, skip } => {
                let mut state = Cursor::with_kind(Some(*kind));
                let mut left = *skip;
                return raw.visit(cancelled, &mut |bar| {
                    if let Some(line) = state.confirm(bar) {
                        for item in line.bars().skip(left) {
                            emit(item);
                        }
                        left = left.saturating_sub(line.count);
                    }
                });
            }
            Self::Local {
                parent,
                bucket,
                skip,
                kind,
            } => {
                let mut cursor = Cursor::with_kind(*kind);
                let mut left = *skip;
                return parent.visit(cancelled, &mut |bar| {
                    if let Some(sample) = cursor.rollup(bar, bucket(bar.time)) {
                        for item in sample.bars().skip(left) {
                            emit(item);
                        }
                        left = left.saturating_sub(sample.count);
                    }
                });
            }
        }
        true
    }

    fn cutoff(
        &self,
        close: &dyn Fn(i64) -> Option<i64>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<i64>, ()> {
        match self {
            Self::Opening(time) => Ok(Some(*time)),
            Self::Chart(bars) => Ok(bars.iter().rev().find_map(|b| close(b.time))),
            Self::Published(feed) => Ok(feed
                .range
                .clone()
                .rev()
                .find_map(|i| close(feed.read(i)?.bar().time))),
            Self::Local { .. } | Self::Synthetic { .. } => {
                let mut last = None;
                self.visit(cancelled, &mut |bar| {
                    last = close(bar.time).or(last);
                })
                .then_some(last)
                .ok_or(())
            }
        }
    }
}

impl Session {
    pub(in crate::formula) fn prepare_snapshot(
        &mut self,
        bars: &[Bar],
        closed: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        self.prepare(&History::Chart(bars), closed, cancelled)
    }

    // A pure stream has no future snapshot boundary. Seed independent
    // history only through the first visible open, then append normally.
    pub(in crate::formula) fn prepare_opening(&mut self, time: i64) {
        if self.needs_snapshot && !self.cursor.prepared {
            self.prepare(&History::Opening(time), false, &|| false);
        }
    }

    fn prepare(
        &mut self,
        parent: &History<'_>,
        mut closed: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        if !self.needs_snapshot || self.cursor.prepared {
            return true;
        }
        let raw;
        let kind = self.cursor.synthetic_kind();
        let history = match &self.source.0 {
            Data::Local(bucket) => {
                if self.history_limit.is_some() || self.needs_end {
                    let mut count = 0usize;
                    let mut last = None;
                    let mut scan = Cursor::with_kind(kind);
                    if !parent.visit(cancelled, &mut |bar| {
                        if let Some(target) = scan.rollup(bar, bucket(bar.time)) {
                            count += target.count;
                            last = Some(target.last().time);
                        }
                    }) {
                        return false;
                    }
                    if let Some(limit) = self.history_limit {
                        self.cursor.skip = count.saturating_sub(limit);
                    }
                    // A closed chart may still end inside the next target
                    // candle. The preceding close is the history boundary
                    // but the developing candle owns islast.
                    closed &= scan.partial.is_none();
                    if self.needs_end {
                        self.cursor.end = last.map(|time| (time, closed));
                    }
                }
                History::Local {
                    kind,
                    parent,
                    bucket: bucket.as_ref(),
                    skip: self.cursor.skip,
                }
            }
            Data::History {
                events,
                updates,
                key,
                close,
                ..
            } => {
                let until = match parent.cutoff(close.as_ref(), cancelled) {
                    Ok(Some(t)) => t,
                    Ok(None) => return true,
                    Err(()) => return false,
                };
                let end = events.partition_point(|event| event.available_ms() <= until);
                let mut feed = Feed {
                    frozen: events,
                    updates: updates.as_ref(),
                    range: 0..end,
                };
                if end == events.len() {
                    let mut previous = events.last().copied();
                    while let Some(next) = feed.read(feed.range.end) {
                        if next.available_ms() > until || !accepts(key, previous, next) {
                            break;
                        }
                        if feed.range.end.is_multiple_of(512) && cancelled() {
                            return false;
                        }
                        previous = Some(next);
                        feed.range.end += 1;
                    }
                }
                if let Some(kind) = kind {
                    // Count synthetic lines after the final revision of each
                    // input. The raw seed is still needed before the limit.
                    raw = History::Published(feed);
                    if self.history_limit.is_some() || (self.needs_end && !self.cursor.stream) {
                        let mut state = Cursor::with_kind(Some(kind));
                        let mut count = 0usize;
                        let mut last = None;
                        if !raw.visit(cancelled, &mut |bar| {
                            if let Some(line) = state.confirm(bar) {
                                count += line.count;
                                last = Some(line.last().time);
                            }
                        }) {
                            return false;
                        }
                        if let Some(limit) = self.history_limit {
                            self.cursor.skip = count.saturating_sub(limit);
                        }
                        if self.needs_end && !self.cursor.stream {
                            self.cursor.end = last.map(|t| (t, closed));
                        }
                    }
                    History::Synthetic {
                        raw: &raw,
                        kind,
                        skip: self.cursor.skip,
                    }
                } else {
                    if let Some(limit) = self.history_limit {
                        // A revision is a replacement, never another bar.
                        let mut first = feed.range.end;
                        let mut count = 0;
                        let mut last = None;
                        while first > 0 {
                            if first.is_multiple_of(512) && cancelled() {
                                return false;
                            }
                            let Some(event) = feed.read(first - 1) else {
                                break;
                            };
                            let time = event.bar().time;
                            if last != Some(time) {
                                if count == limit {
                                    break;
                                }
                                last = Some(time);
                                count += 1;
                            }
                            first -= 1;
                        }
                        feed.range.start = first;
                        self.cursor.next = first;
                    }
                    if self.needs_end && !self.cursor.stream {
                        self.cursor.end = feed
                            .range
                            .clone()
                            .next_back()
                            .and_then(|i| feed.read(i))
                            .map(|last| (last.bar().time, closed));
                    }
                    History::Published(feed)
                }
            }
        };
        if !self
            .engine
            .requests
            .iter_mut()
            .all(|r| r.prepare(&history, closed, cancelled))
        {
            return false;
        }
        self.cursor.prepared = true;
        true
    }
}
