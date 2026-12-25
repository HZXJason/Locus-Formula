//! A separate, bounded journal of target updates between confirmations.
//! Its key is the number of published closes followed by a zero-based
//! ordinal. Historical clients never need to scan or retain quote traffic.
use super::{
    Bar, ConfirmedBar, Cursor, Data, FormulaStreamingIndicator, IndicatorPoint, Phase, Session,
    Source,
};
use crate::model::{AdjustmentMode, SessionKind};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
/// A complete replacement snapshot for an unconfirmed target candle.
pub struct DevelopingBar {
    /// OHLCV observed so far, labeled by the original candle opening.
    pub bar: Bar,
    /// Session of the target candle, matching the bound stream.
    pub session: SessionKind,
    /// Price basis of this observation, consistent with the confirmed source.
    pub adjustment: AdjustmentMode,
    /// Scheduled close in UTC epoch milliseconds, strictly after the opening.
    pub close_ms: i64,
    /// UTC epoch millisecond when this exact revision was received. Never backdate a later tick.
    pub received_ms: i64,
}

#[derive(Clone, Copy, Debug)]
/// Result of reading one unconfirmed update from the host journal.
pub enum Update {
    /// A timestamped snapshot is available at this index.
    Ready(DevelopingBar),
    /// No snapshot has arrived yet at this position.
    Pending,
    /// Coverage was lost at the supplied UTC millisecond. Earlier observations remain replayable.
    UnavailableSince(i64),
}

pub(super) type Journal = Arc<dyn Fn(usize, usize) -> Update + Send + Sync>;

impl Source {
    /// Attach to the same subscription as follow(). An update can only
    /// precede the next publication, never replace an earlier close.
    pub fn with_developing(
        mut self,
        read: impl Fn(usize, usize) -> Update + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let Data::History { ticks, .. } = &mut self.0 else {
            return Err("Only independent histories need an update journal".into());
        };
        *ticks = Some(Arc::new(read));
        Ok(self)
    }
}

#[derive(Clone, Default, Debug)]
pub(super) struct Ticks {
    next: usize,
    // A pending confirmation becomes immutable once the following
    // target starts. Keep its identity for deduplication and validation.
    pub(super) sealed: Option<ConfirmedBar>,
    active: Option<(DevelopingBar, Option<IndicatorPoint>)>,
    pub(super) failed: bool,
}

impl Ticks {
    pub(super) fn point(&self) -> Option<&IndicatorPoint> {
        self.active.as_ref().and_then(|(_, point)| point.as_ref())
    }

    pub(super) fn close(&mut self, event: ConfirmedBar) -> bool {
        self.next = 0;
        let Some((tick, _)) = self.active.take() else {
            return true;
        };
        tick.bar.time == event.bar().time
            && tick.received_ms <= event.available_ms()
            && tick.close_ms == event.close_ms()
            && tick.session == event.session()
    }
}

impl Cursor {
    pub(super) fn fail(&mut self) {
        self.latest = None;
        self.ticks.active = None;
        self.ticks.failed = true;
    }

    // Drain target updates once, even if several arrive between chart
    // ticks. Re-reading a result on the chart cannot increment VARIP.
    pub(super) fn drain_ticks(
        &mut self,
        data: &Data,
        engine: &mut FormulaStreamingIndicator,
        group: usize,
        now: i64,
    ) -> bool {
        let Data::History {
            ticks: Some(read),
            key,
            ..
        } = data
        else {
            return true;
        };
        loop {
            let tick = match read(group, self.ticks.next) {
                Update::Pending => return true,
                Update::UnavailableSince(time) => return time > now,
                Update::Ready(tick) if tick.received_ms > now => return true,
                Update::Ready(tick) => tick,
            };
            let time = tick.bar.time;
            let prior = self.pending.map(|p| p.0).or(self.ticks.sealed);
            if tick.session == SessionKind::LunchBreak
                || key.session.is_some_and(|s| s != tick.session)
                || tick.adjustment != key.adjustment
                || !tick.bar.valid_observation()
                || tick.close_ms <= time
                || tick.received_ms < time
                || prior.is_some_and(|v| time < v.close_ms() || tick.received_ms < v.available_ms())
                || self.ticks.active.as_ref().is_some_and(|(old, _)| {
                    old.bar.time != time
                        || old.close_ms != tick.close_ms
                        || old.session != tick.session
                        || old.received_ms > tick.received_ms
                })
            {
                return false;
            }
            if let Some((previous, phase)) = self.pending.take() {
                self.seal_publication(previous, phase, engine);
                self.ticks.sealed = Some(previous);
            }
            let point = self
                .project(tick.bar)
                .map(|line| line.accept(engine, Some(tick.received_ms)));
            self.ticks.active = Some((tick, point));
            self.ticks.next += 1;
        }
    }
}

impl Session {
    // A recorded cursor can read confirmed publications through its
    // cutoff. It must never consult a live clock or ingest provisional data.
    pub(super) fn sample_external(&mut self, bar: &Bar, phase: Phase) {
        let Data::History {
            close, live_clock, ..
        } = &self.source.0
        else {
            return;
        };
        let Some(end) = close(bar.time) else { return };
        let Some(now) = phase.cutoff().or_else(|| live_clock.as_ref().map(|f| f())) else {
            return;
        };
        if now < bar.time || (now >= end && phase.cutoff().is_none()) {
            return;
        }
        self.prepare_opening(bar.time);
        self.cursor.first_open.get_or_insert(bar.time);
        self.cursor.read_until(
            &self.source.0,
            &mut self.engine,
            now.min(end),
            phase,
            &mut super::Intrabars {
                first_intrabar: self.first_intrabar,
                start: bar.time,
                outputs: &[],
                last: None,
                count: 0,
                write: &mut |_, _| {},
                intern: &mut |_| unreachable!(),
            },
        );
    }

    pub(super) fn external_point(&self, phase: Phase, start: i64) -> Option<&IndicatorPoint> {
        if self.live && phase.accepts_ticks() {
            if let Some(point) = self
                .cursor
                .ticks
                .point()
                .filter(|p| !self.first_intrabar || p.time >= start)
            {
                return Some(point);
            }
        }
        if let Some(until) = phase.cutoff() {
            // A seek before an already accepted close needs a fresh cursor.
            let last = self
                .cursor
                .pending
                .map(|p| p.0)
                .or(self.cursor.ticks.sealed);
            if last.is_some_and(|v| v.available_ms() > until) {
                return None;
            }
        }
        self.cursor.latest.as_ref()
    }

    // Accepted chart events read a single consistent snapshot. Trial
    // evaluations fork instead. Clear this marker in accept_tick.
    pub(in crate::formula) fn stage_external(&mut self, bar: &Bar, phase: Phase) {
        if self.live && matches!(self.source.0, Data::History { .. }) {
            self.sample_external(bar, phase);
            self.staged_tick = true;
        }
    }
}
