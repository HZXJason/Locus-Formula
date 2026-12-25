//! Formula stream state, parameters and output descriptors.
pub(crate) mod window;
use crate::model::Bar;
use serde::{Deserialize, Serialize};
/// Parameters and identity of a running formula, independent of its current history.
#[derive(Debug, Clone, PartialEq)]
pub enum IndicatorSpec {
    /// A compiled user formula with normalized parameter overrides.
    Custom {
        /// Host-assigned identifier for the formula.
        formula_id: String,
        /// Identifier for the source revision used by the compiler.
        formula_hash: String,
        /// Canonical numeric input pairs used by the original scalar schema.
        params: Vec<(String, f64)>,
        /// Type-preserving input values. Nonempty typed values determine the instance key.
        typed_params: crate::formula::TypedParams,
        /// Recommended amount of prior history, in bars.
        warmup_bars: usize,
    },
}

impl IndicatorSpec {
    /// Stable instance key. Use a content digest separately for provenance.
    pub fn spec_hash(&self) -> String {
        let Self::Custom {
            formula_id,
            formula_hash,
            params,
            typed_params,
            ..
        } = self;
        if typed_params.is_empty() {
            crate::formula::custom_spec_hash(formula_id, formula_hash, params)
        } else {
            crate::formula::inputs::spec_hash(formula_id, formula_hash, typed_params)
        }
    }
}
pub(crate) fn format_param_f64(n: f64) -> String {
    if !n.is_finite() {
        return "0".to_string();
    }
    let rounded = (n * 1e6).round() / 1e6;
    if (rounded - rounded.trunc()).abs() < 1e-9 {
        format!("{}", rounded as i64)
    } else {
        let s = format!("{rounded:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Number of slots stored inline. Wider points allocate separate backing storage.
pub const MAX_INDICATOR_OUTPUTS: usize = 12;

/// Small indicators fit inline. Larger formula output sets and private
/// drawing columns use wide points with the same slice API.
#[derive(Debug, Clone, PartialEq)]
pub enum IndicatorValues {
    /// This clock stopped. Numeric readers must never see stale signals.
    Failed(std::sync::Arc<crate::formula::FormulaRuntimeError>),
    /// Private payload between formula clocks. Never emitted as chart columns.
    #[doc(hidden)]
    WithLists {
        values: Box<IndicatorValues>,
        lists: std::sync::Arc<[crate::formula::request::ListSnapshot]>,
    },
    /// Fixed-width storage padded with NaN for unused slots.
    Inline([f64; MAX_INDICATOR_OUTPUTS]),
    /// Dynamically sized storage for wide output sets.
    Wide(Box<[f64]>),
    /// Numeric slots accompanied by dynamically evaluated strings.
    WithText {
        /// Numeric data in the same slot order as the output schema.
        values: Box<[f64]>,
        /// Pairs of zero-based output slot and its runtime string.
        texts: Box<[(u8, std::sync::Arc<str>)]>,
    },
}

impl std::ops::Deref for IndicatorValues {
    type Target = [f64];
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Failed(_) => &[f64::NAN; u8::MAX as usize],
            Self::WithLists { values, .. } => values,
            Self::Inline(values) => values,
            Self::Wide(values) | Self::WithText { values, .. } => values,
        }
    }
}

impl IndicatorValues {
    /// Map the full backing slice, including any unused inline slots.
    /// Use [IndicatorPoint::as_slice] to limit iteration to the declared point width.
    pub fn map<T>(&self, f: impl FnMut(f64) -> T) -> Vec<T> {
        self.iter().copied().map(f).collect()
    }
}

/// Low-level output for a single candle. A NaN can mark a warm-up gap.
/// Inspect [Self::formula_error] before consuming numeric data.
#[derive(Debug, Clone, PartialEq)]
pub struct IndicatorPoint {
    /// Candle opening time in UTC milliseconds since the Unix epoch.
    pub time: i64,
    /// Numeric data and any side payload, or a runtime fault.
    pub values: IndicatorValues,
    /// Number of active slots. This must fit within the backing data.
    pub len: u8,
}

impl IndicatorPoint {
    /// Return the runtime fault if the formula stopped at this point.
    pub fn formula_error(&self) -> Option<&crate::formula::FormulaRuntimeError> {
        if let IndicatorValues::Failed(error) = &self.values {
            return Some(error);
        }
        None
    }

    /// Runtime strings are carried separately from the numeric wire columns.
    /// Nonnegative STRING values still index the plan's literal dictionary.
    /// The slot is zero-based. Missing or literal text has no runtime entry.
    pub fn text_at(&self, slot: usize) -> Option<&str> {
        let values = match &self.values {
            IndicatorValues::WithLists { values, .. } => values.as_ref(),
            other => other,
        };
        let IndicatorValues::WithText { texts, .. } = values else {
            return None;
        };
        texts
            .iter()
            .find(|(i, _)| usize::from(*i) == slot)
            .map(|(_, text)| text.as_ref())
    }

    /// Create a point with one active value at a UTC millisecond timestamp.
    #[inline]
    pub fn single(time: i64, v0: f64) -> Self {
        let mut values = [f64::NAN; MAX_INDICATOR_OUTPUTS];
        values[0] = v0;
        Self {
            time,
            values: IndicatorValues::Inline(values),
            len: 1,
        }
    }

    /// Create a point with two ordered values at a UTC millisecond timestamp.
    #[inline]
    pub fn pair(time: i64, v0: f64, v1: f64) -> Self {
        let mut values = [f64::NAN; MAX_INDICATOR_OUTPUTS];
        values[0] = v0;
        values[1] = v1;
        Self {
            time,
            values: IndicatorValues::Inline(values),
            len: 2,
        }
    }

    /// Create a point with three ordered values at a UTC millisecond timestamp.
    #[inline]
    pub fn triple(time: i64, v0: f64, v1: f64, v2: f64) -> Self {
        let mut values = [f64::NAN; MAX_INDICATOR_OUTPUTS];
        values[0] = v0;
        values[1] = v1;
        values[2] = v2;
        Self {
            time,
            values: IndicatorValues::Inline(values),
            len: 3,
        }
    }

    /// Create a point with four ordered values at a UTC millisecond timestamp.
    #[inline]
    pub fn quad(time: i64, v0: f64, v1: f64, v2: f64, v3: f64) -> Self {
        let mut values = [f64::NAN; MAX_INDICATOR_OUTPUTS];
        values[0] = v0;
        values[1] = v1;
        values[2] = v2;
        values[3] = v3;
        Self {
            time,
            values: IndicatorValues::Inline(values),
            len: 4,
        }
    }

    /// Borrow active values in slot order. Missing numeric data remains NaN.
    ///
    /// # Panics
    /// Panics if a manually constructed point declares more slots than it stores.
    #[inline]
    pub fn as_slice(&self) -> &[f64] {
        &self.values[..self.len as usize]
    }

    /// Read a zero-based slot. Returns `None` outside the active range and
    /// `Some(f64::NAN)` for an in-range undefined value.
    #[inline]
    pub fn value_at(&self, slot: usize) -> Option<f64> {
        if slot < self.len as usize {
            Some(self.values[slot])
        } else {
            None
        }
    }

    /// Look up the first exact key match in a host-provided list in slot order.
    pub fn value_for(&self, keys: &[&str], key: &str) -> Option<f64> {
        keys.iter()
            .position(|&k| k == key)
            .and_then(|idx| self.value_at(idx))
    }
}

/// Snapshot support for revising a live candle.
pub trait IndicatorCheckpoint {
    /// Snapshot the current computation so another instance can advance independently.
    fn checkpoint(&self) -> Box<dyn StreamingIndicator>;
}

impl<T: StreamingIndicator + Clone + 'static> IndicatorCheckpoint for T {
    fn checkpoint(&self) -> Box<dyn StreamingIndicator> {
        Box::new(self.clone())
    }
}

/// Low-level stateful computation over chronological candles. A preview is read-only,
/// while an admitted update may advance explicit intrabar state. Use
/// [StreamingIndicatorSession] to deduplicate closes and handle pending bars.
pub trait StreamingIndicator: Send + Sync + IndicatorCheckpoint {
    /// Borrow the underlying formula for host binding if this implementation has one.
    fn as_formula_mut(&mut self) -> Option<&mut crate::formula::FormulaStreamingIndicator> {
        None
    }
    /// Borrow the underlying formula for metadata and diagnostics, when available.
    fn as_formula(&self) -> Option<&crate::formula::FormulaStreamingIndicator> {
        None
    }

    /// Return the parameters and identity of this instance.
    fn spec(&self) -> &IndicatorSpec;
    /// Static output names. Dynamic formulas return an empty slice. Enumerate
    /// [Self::output_count] and [Self::output_key_at] to support both cases.
    fn output_keys(&self) -> &'static [&'static str];
    /// Number of available output slots, including auxiliary plot data.
    fn output_count(&self) -> usize {
        self.output_keys().len()
    }
    /// Return a key by zero-based slot. Pass an index below [Self::output_count].
    ///
    /// # Panics
    /// The default implementation panics for an out-of-range slot.
    fn output_key_at(&self, slot: usize) -> &str {
        self.output_keys()[slot]
    }
    /// Resolve a numeric operand by exact output key. Formulas exclude auxiliary
    /// palette and geometry slots from operand lookup.
    fn operand_slot(&self, key: &str) -> Option<usize> {
        (0..self.output_count()).find(|&slot| self.output_key_at(slot) == key)
    }
    /// Clear running state before replaying a different prefix.
    fn reset(&mut self);

    /// Return the stable configuration key used for this instance.
    fn spec_hash(&self) -> String {
        self.spec().spec_hash()
    }

    /// Reset the stream and evaluate all supplied bars as a closed history.
    fn init(&mut self, bars: &[Bar]) -> Vec<IndicatorPoint> {
        self.reset();
        let mut out = Vec::with_capacity(bars.len());
        let _ = self.commit_snapshot(bars, true, &|| false, &mut |point| out.push(point));
        out
    }

    /// Append confirmed history in order. A cancelled operation may have
    /// emitted a prefix. Discard the partial sink before restarting a replay.
    #[must_use]
    fn commit_history(
        &mut self,
        bars: &[Bar],
        cancelled: &dyn Fn() -> bool,
        record: &mut dyn FnMut(IndicatorPoint),
    ) -> bool {
        commit_sequential(self, bars, cancelled, record)
    }

    /// Anchor a forward-only stream before creating any replay forks.
    /// It may only warm up from observations available at that opening.
    fn begin_stream(&mut self, _opening_ms: i64) {}

    /// Announce the entire confirmed prefix before a host splits it into
    /// replay chunks. Used for request limits and target history boundaries.
    fn prepare_snapshot(
        &mut self,
        _bars: &[Bar],
        _closed: bool,
        _cancelled: &dyn Fn() -> bool,
    ) -> bool {
        true
    }

    /// An actual snapshot boundary, independent of internal replay chunking.
    fn commit_snapshot(
        &mut self,
        history: &[Bar],
        _closed_chart: bool,
        cancelled: &dyn Fn() -> bool,
        record: &mut dyn FnMut(IndicatorPoint),
    ) -> bool {
        self.commit_history(history, cancelled, record)
    }

    /// A pure preview. Repeating this call never consumes another tick.
    fn update_live(&self, live_bar: &Bar) -> IndicatorPoint;
    /// Advance committed state by one closed candle. The caller owns ordering.
    fn commit_bar(&mut self, closed_bar: &Bar) -> IndicatorPoint;

    /// Only events admitted by a streaming session advance intrabar state.
    fn accept_update(&mut self, bar: &Bar) -> IndicatorPoint {
        self.update_live(bar)
    }

    /// Confirm an admitted live candle, including any final intrabar transition.
    fn confirm_update(&mut self, bar: &Bar) -> IndicatorPoint {
        self.commit_bar(bar)
    }

    /// Initialize a pending candle reconstructed from a snapshot.
    fn accept_snapshot_tail(&mut self, bar: &Bar) -> IndicatorPoint {
        self.accept_update(bar)
    }
    /// Finalize a reconstructed tail. Formula kernels suppress live events for this seal.
    fn confirm_snapshot_tail(&mut self, bar: &Bar) -> IndicatorPoint {
        self.confirm_update(bar)
    }
}

pub(crate) fn commit_sequential(
    engine: &mut (impl StreamingIndicator + ?Sized),
    bars: &[Bar],
    cancelled: &dyn Fn() -> bool,
    record: &mut dyn FnMut(IndicatorPoint),
) -> bool {
    for chunk in bars.chunks(512) {
        if cancelled() {
            return false;
        }
        for bar in chunk {
            let point = engine.commit_bar(bar);
            let failed = point.formula_error().is_some();
            record(point);
            if failed && cancelled() {
                return false;
            }
        }
    }
    true
}

/// Keeps recent candles available for official revisions. The evicted prefix is
/// committed to a separate kernel, preserving recursive EMA seeds on replay.
pub struct RevisableIndicator {
    prefix: Box<dyn StreamingIndicator>,
    live: StreamingIndicatorSession,
    history: std::collections::VecDeque<Bar>,
    capacity: usize,
    /// Last opening time folded into the immutable prefix, in UTC milliseconds.
    /// `None` means all observed candles are still revisable.
    pub checkpoint_time: Option<i64>,
    tail_closed: bool,
}

impl RevisableIndicator {
    /// Seed a revision window of at least one candle and treat the final input as open.
    /// Supply an initialized kernel and sorted, distinct candle timestamps.
    pub fn new(mut kernel: Box<dyn StreamingIndicator>, bars: &[Bar], capacity: usize) -> Self {
        let capacity = capacity.max(1);
        let (older, recent) = bars.split_at(bars.len().saturating_sub(capacity));
        let _ = kernel.prepare_snapshot(&bars[..bars.len().saturating_sub(1)], false, &|| false);
        for bar in older {
            kernel.commit_bar(bar);
        }
        let mut history = std::collections::VecDeque::with_capacity(recent.len());
        history.extend(recent.iter().copied());
        let mut result = Self {
            live: StreamingIndicatorSession::new(kernel.checkpoint()),
            prefix: kernel,
            history,
            capacity,
            checkpoint_time: older.last().map(|b| b.time),
            tail_closed: false,
        };
        result.replay();
        result
    }

    fn reserve_history_slot(&mut self) {
        let len = self.history.len();
        if len == self.history.capacity() {
            let additional = len.max(1).min(self.capacity - len);
            self.history.reserve_exact(additional);
        }
    }

    fn commit_prefix(&mut self, bar: Bar) {
        self.prefix.commit_bar(&bar);
        self.checkpoint_time = Some(bar.time);
    }

    fn replay(&mut self) -> Option<IndicatorPoint> {
        self.live = StreamingIndicatorSession::new(self.prefix.checkpoint());
        let mut latest = None;
        let _ = self.live.append_snapshot(
            self.history.make_contiguous(),
            self.tail_closed,
            None,
            || false,
            |pt| latest = Some(pt),
        );
        latest
    }

    /// Apply a new candle or correct a retained one, then return the latest point
    /// and whether the tail is closed. Revisions replay from the checkpoint.
    /// Unchanged historical values and timestamps through the checkpoint return `None`.
    pub fn update(&mut self, bar: Bar, closed: bool) -> Option<(IndicatorPoint, bool)> {
        if self.checkpoint_time.is_some_and(|t| bar.time <= t) {
            return None;
        }
        if let Some(last) = self.history.back_mut() {
            if bar.time < last.time {
                let ix = self.history.partition_point(|b| b.time < bar.time);
                if self.history.get(ix).is_some_and(|b| *b == bar) {
                    return None;
                }
                if self.history.get(ix).is_some_and(|b| b.time == bar.time) {
                    self.history[ix] = bar;
                } else {
                    if self.history.len() < self.capacity {
                        self.reserve_history_slot();
                        self.history.insert(ix, bar);
                    } else if ix == 0 {
                        self.commit_prefix(bar);
                    } else {
                        let oldest = self.history.pop_front().unwrap();
                        self.commit_prefix(oldest);
                        self.history.insert(ix - 1, bar);
                    }
                }
                return self.replay().map(|pt| (pt, self.tail_closed));
            }
            if bar.time == last.time && self.tail_closed {
                if *last == bar {
                    return None;
                }
                *last = bar;
                return self.replay().map(|pt| (pt, true));
            }
        }
        if self.history.back().is_some_and(|b| b.time == bar.time) {
            *self.history.back_mut().unwrap() = bar;
        } else {
            if self.history.len() == self.capacity {
                let oldest = self.history.pop_front().unwrap();
                self.commit_prefix(oldest);
            } else {
                self.reserve_history_slot();
            }
            self.history.push_back(bar);
        }
        self.tail_closed = closed;
        let pt = if closed {
            self.live.on_bar_closed(&bar)
        } else {
            self.live.on_bar_updated(&bar)
        };
        pt.map(|v| (v, closed))
    }
}

/// Live-handover wrapper that guards against open-candle double-counting,
/// late/stale ticks, and missed `BarClosed` transitions across WS reconnects.
pub struct StreamingIndicatorSession {
    // An implicit seal must not publish a pre-subscription or reconstructed tick.
    silent_tail: bool,
    enable_events: bool,
    indicator: Box<dyn StreamingIndicator>,
    primary_hash: String,
    last_committed_time: Option<i64>,
    pending_bar: Option<Bar>,
}

impl StreamingIndicatorSession {
    /// Wrap a kernel with empty timestamp and pending-candle tracking.
    pub fn new(indicator: Box<dyn StreamingIndicator>) -> Self {
        Self {
            silent_tail: false,
            enable_events: indicator
                .as_formula()
                .is_some_and(|f| f.program().emits_events()),
            primary_hash: indicator.spec_hash(),
            indicator,
            last_committed_time: None,
            pending_bar: None,
        }
    }

    /// Inspect the formula behind this session, if present.
    pub fn formula(&self) -> Option<&crate::formula::FormulaStreamingIndicator> {
        self.indicator.as_formula()
    }

    /// Return the current runtime failure, if any.
    pub fn formula_error(&self) -> Option<&crate::formula::FormulaRuntimeError> {
        self.indicator.as_formula().and_then(|f| f.runtime_error())
    }

    /// Called only for an actual live chart delivery, never on staged history.
    pub fn subscribe_chart_events(&mut self) -> Result<(), crate::formula::FormulaError> {
        if self.enable_events {
            self.set_event_source(crate::formula::alerts::EventSource::Live)?;
            self.enable_events = false;
        }
        Ok(())
    }

    /// Choose the event context for a formula. A pending candle predating a new
    /// subscription is sealed silently. Non-formula kernels return an error.
    pub fn set_event_source(
        &mut self,
        source: crate::formula::alerts::EventSource,
    ) -> Result<(), crate::formula::FormulaError> {
        let f = self
            .indicator
            .as_formula_mut()
            .ok_or_else(|| crate::formula::FormulaError::new("Expected a formula engine", 1, 1))?;
        let was_live = f.live_subscription();
        f.set_event_source(source)?;
        if self.pending_bar.is_some() && !was_live {
            self.silent_tail = true;
        }
        Ok(())
    }
    /// Drain queued formula events and their counters. Empty for other kernels.
    pub fn take_events(&mut self) -> crate::formula::alerts::EventBatch {
        self.indicator
            .as_formula_mut()
            .map(|f| f.take_events())
            .unwrap_or_default()
    }
    /// End event collection and discard queued deliveries and deduplication state.
    pub fn unsubscribe_events(&mut self) {
        if let Some(f) = self.indicator.as_formula_mut() {
            f.unsubscribe_events();
            self.enable_events = f.program().emits_events();
        }
    }

    /// Only at installation on the same chart generation. Staged calculations
    /// and checkpoints must never own a copy of a live subscription.
    pub fn inherit_chart_events(&mut self, previous: &mut Self) {
        if !self.enable_events || self.spec() != previous.spec() {
            return;
        }
        if let (Some(new), Some(old)) = (
            self.indicator.as_formula_mut(),
            previous.indicator.as_formula_mut(),
        ) {
            new.take_live_subscription_from(old);
            if new.live_subscription() {
                self.enable_events = false;
                previous.enable_events = true;
            }
        }
    }

    fn seal_pending(&mut self, bar: &Bar) {
        if self.silent_tail {
            self.indicator.confirm_snapshot_tail(bar);
        } else {
            self.indicator.confirm_update(bar);
        }
        self.last_committed_time = Some(bar.time);
    }

    /// True for any opening time in UTC milliseconds at or before the last close.
    /// This is a timestamp comparison, including times in historical gaps.
    pub fn is_committed(&self, time: i64) -> bool {
        self.last_committed_time.is_some_and(|last| time <= last)
    }

    /// Return the underlying kernel’s configuration.
    pub fn spec(&self) -> &IndicatorSpec {
        self.indicator.spec()
    }

    /// Return the primary instance key, including for a joined session.
    pub fn spec_hash(&self) -> String {
        self.primary_hash.clone()
    }

    /// Return the source instance key for a zero-based slot, falling back to the
    /// primary instance key if no separate mapping is available.
    pub fn output_spec_hash_at(&self, slot: usize) -> &str {
        self.indicator
            .as_formula()
            .and_then(|formula| formula.source_spec_hash(slot))
            .unwrap_or(&self.primary_hash)
    }

    /// Use the final, chart-specialized root. REQUEST children keep their
    /// own clocks and never inherit a pane's range.
    /// Supply visible bounds in UTC milliseconds before beginning a fresh replay.
    pub fn bind_chart_display(&mut self, visible: Option<(i64, i64)>, bars: &[Bar]) {
        if let Some(formula) = self.indicator.as_formula_mut() {
            formula.bind_chart_display(visible, bars);
        }
    }

    /// Report dependencies on the visible range or final candle of this formula.
    pub fn chart_context(&self) -> Option<crate::formula::runtime::ChartContextUsage> {
        self.indicator.as_formula()?.program().chart_context()
    }

    /// Try combining fresh kernels for identical chart data, clock and seed.
    /// Return false if either formula requires its own chart state or cannot be joined.
    pub fn try_join_chart_series(&mut self, next: &Self) -> bool {
        if [self.formula(), next.formula()]
            .iter()
            .flatten()
            .any(|f| f.independent_chart_state())
        {
            return false;
        }
        self.try_join_same_series(next)
    }

    /// Link adjacent custom kernels before replay. The caller must supply
    /// exactly the same input series, clock and seed to every member.
    pub fn try_join_same_series(&mut self, next: &Self) -> bool {
        if self.last_committed_time.is_some()
            || self.pending_bar.is_some()
            || next.last_committed_time.is_some()
            || next.pending_bar.is_some()
        {
            return false;
        }
        let (Some(left), Some(right)) = (self.indicator.as_formula(), next.indicator.as_formula())
        else {
            return false;
        };
        // A viewport replay must never reset a fused neighbour's live state.
        if left.program().chart_context().is_some() || right.program().chart_context().is_some() {
            return false;
        }
        let Some(joined) = left.join_fresh(right) else {
            return false;
        };
        self.indicator = Box::new(joined);
        true
    }

    /// Return static keys only. For dynamic formulas use [Self::output_key_at].
    pub fn output_keys(&self) -> &'static [&'static str] {
        self.indicator.output_keys()
    }

    /// Return the full output width, including auxiliary slots.
    pub fn output_count(&self) -> usize {
        self.indicator.output_count()
    }

    /// Get a key by zero-based slot below [Self::output_count].
    ///
    /// # Panics
    /// Kernels may panic for an out-of-bounds index.
    pub fn output_key_at(&self, slot: usize) -> &str {
        self.indicator.output_key_at(slot)
    }

    /// Return the zero-based operand slot for an exact key, if available.
    pub fn operand_slot(&self, key: &str) -> Option<usize> {
        self.indicator.operand_slot(key)
    }

    /// Creates a fresh reset clone of the underlying streaming engine (preserves compiled custom formulas without DB lookup).
    pub fn checkpoint_fresh(&self) -> Box<dyn StreamingIndicator> {
        let mut cloned = self.indicator.checkpoint();
        cloned.reset();
        cloned
    }

    /// Initialize a confirmed prefix before a live tail. The returned
    /// close is historical, even if the caller needs it for a live cross.
    pub fn seed_until_open(&mut self, confirmed: &[Bar]) -> Option<IndicatorPoint> {
        self.indicator.reset();
        self.last_committed_time = confirmed.last().map(|b| b.time);
        self.pending_bar = None;
        let mut last = None;
        let _ = self
            .indicator
            .commit_snapshot(confirmed, false, &|| false, &mut |p| last = Some(p));
        last
    }

    /// Cold-start from historical bars.
    /// An open last bar contributes a single opening update and no committed
    /// rolling sample. The preceding bar ends confirmed history.
    pub fn init_from_bars(
        &mut self,
        bars: &[Bar],
        last_bar_is_closed: bool,
    ) -> Vec<IndicatorPoint> {
        let mut points = Vec::with_capacity(bars.len());
        let _ = self.replay_from_bars(
            bars,
            last_bar_is_closed,
            || false,
            |point| points.push(point),
        );
        points
    }

    /// Stream the cold replay to a caller-owned sink, keeping only one point on
    /// the stack and allowing replaced chart requests to stop between chunks.
    /// A false result signals an interrupted replay. Discard any partial sink output.
    #[must_use]
    pub fn replay_from_bars(
        &mut self,
        bars: &[Bar],
        last_bar_is_closed: bool,
        cancelled: impl Fn() -> bool,
        record: impl FnMut(IndicatorPoint),
    ) -> bool {
        self.replay_from_bars_at(bars, last_bar_is_closed, None, cancelled, record)
    }

    /// The observation belongs exclusively to the unconfirmed tail. Historical
    /// rows and a closed snapshot must remain independent of load time.
    /// Receipt time is in UTC milliseconds. A value before the opening is ignored.
    #[must_use]
    pub fn replay_from_bars_at(
        &mut self,
        bars: &[Bar],
        last_bar_is_closed: bool,
        received: Option<i64>,
        cancelled: impl Fn() -> bool,
        mut record: impl FnMut(IndicatorPoint),
    ) -> bool {
        self.indicator.reset();
        self.last_committed_time = None;
        self.pending_bar = None;
        self.silent_tail = false;
        if !self.append_snapshot(bars, last_bar_is_closed, received, cancelled, &mut record) {
            self.indicator.reset();
            return false;
        }
        true
    }

    fn append_snapshot(
        &mut self,
        bars: &[Bar],
        closed: bool,
        received: Option<i64>,
        cancelled: impl Fn() -> bool,
        mut record: impl FnMut(IndicatorPoint),
    ) -> bool {
        let Some((last, prefix)) = bars.split_last() else {
            return true;
        };
        let history = if closed { bars } else { prefix };
        if !self
            .indicator
            .commit_snapshot(history, closed, &cancelled, &mut record)
            || cancelled()
        {
            return false;
        }
        self.last_committed_time = history.last().map(|bar| bar.time);
        if !closed {
            let observation = received.filter(|&at| at >= last.time);
            let point = match (observation, self.indicator.as_formula_mut()) {
                (Some(at), Some(formula)) => formula.accept_observed(last, Some(at)),
                _ => self.indicator.accept_snapshot_tail(last),
            };
            record(point);
            self.silent_tail = true;
            self.pending_bar = Some(*last);
        }
        true
    }

    /// Apply a sample using its original observation, including on journal replay.
    /// A missing timestamp denotes a deterministic snapshot or recovered bar.
    /// If supplied, the receipt time is in UTC milliseconds.
    pub fn observe_at(
        &mut self,
        bar: &Bar,
        closed: bool,
        received: Option<i64>,
    ) -> Option<IndicatorPoint> {
        match (closed, received) {
            (true, Some(at)) => self.on_bar_closed_at(bar, at),
            (false, Some(at)) => self.on_bar_updated_at(bar, at),
            (true, None) => self.on_bar_closed(bar),
            (false, None) => self.on_bar_updated(bar),
        }
    }

    /// Process an intrabar `BarUpdated` event. Returns `None` for stale already-committed timestamps.
    pub fn on_bar_updated(&mut self, bar: &Bar) -> Option<IndicatorPoint> {
        self.update_observed(bar, None)
    }

    /// A receipt timestamp admits intrabar event data without consulting the system clock.
    /// Receipts before the candle opening are rejected. Both times use UTC milliseconds.
    pub fn on_bar_updated_at(&mut self, bar: &Bar, received_ms: i64) -> Option<IndicatorPoint> {
        if received_ms < bar.time {
            return None;
        }
        self.update_observed(bar, Some(received_ms))
    }

    fn update_observed(&mut self, bar: &Bar, received: Option<i64>) -> Option<IndicatorPoint> {
        if let Some(last_ts) = self.last_committed_time {
            if bar.time <= last_ts {
                return None;
            }
        }
        if let Some(pending) = self.pending_bar {
            if bar.time > pending.time {
                // Missed BarClosed for previous candle -> commit it cleanly before rolling forward
                self.seal_pending(&pending);
            } else if bar.time < pending.time {
                return None;
            }
        }
        self.pending_bar = Some(*bar);
        self.silent_tail = false;
        if let Some(at) = received {
            if let Some(kernel) = self.indicator.as_formula_mut() {
                return Some(kernel.accept_update_at(bar, at));
            }
        }
        Some(self.indicator.accept_update(bar))
    }

    /// Process a finalized `BarClosed` event. Returns `None` for duplicate or out-of-order close events (QA M3).
    pub fn on_bar_closed(&mut self, bar: &Bar) -> Option<IndicatorPoint> {
        self.close_observed(bar, None)
    }

    /// Keep the actual receipt separate from the scheduled end of the candle.
    /// Receipts before the candle opening are rejected. Both times use UTC milliseconds.
    pub fn on_bar_closed_at(&mut self, bar: &Bar, received_ms: i64) -> Option<IndicatorPoint> {
        if received_ms < bar.time {
            return None;
        }
        self.close_observed(bar, Some(received_ms))
    }

    fn close_observed(&mut self, bar: &Bar, received: Option<i64>) -> Option<IndicatorPoint> {
        if let Some(last_ts) = self.last_committed_time {
            if bar.time <= last_ts {
                return None;
            }
        }
        if let Some(pending) = self.pending_bar {
            if bar.time < pending.time {
                // Out-of-order delayed close behind an already-active newer candle -> ignore without dropping pending!
                return None;
            }
            self.pending_bar = None;
            if bar.time > pending.time {
                self.seal_pending(&pending);
            }
        }
        let pt = match (received, self.indicator.as_formula_mut()) {
            (Some(at), Some(formula)) => formula.confirm_update_at(bar, at),
            _ => self.indicator.confirm_update(bar),
        };
        self.last_committed_time = Some(bar.time);
        Some(pt)
    }
}

/// Suggested placement for a host rendering formula output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IndicatorPlacement {
    /// Overlay the primary price plot.
    Main,
    /// Use a separate pane with its own scale.
    SubPane,
}

/// Broad rendering role of an output series.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IndicatorPlotType {
    /// Connected values in chronological order.
    Line,
    /// Vertical bars drawn from a baseline.
    Histogram,
    /// Volume-style bars aligned to candle widths.
    VolumeBar,
    /// Structure annotations interpreted by the host.
    Structure,
    /// Isolated points at their numeric values.
    Dot,
    /// Marker above each matching candle.
    MarkerAbove,
    /// Marker below each matching candle.
    MarkerBelow,
    /// Keep the series available without drawing a plot.
    Hidden,
}

/// Geometry for explicitly styled formulas. The broad plot type remains
/// stable for old workspaces, signal pickers and palette selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FormulaPlotKind {
    /// Apply a paint mask to a background or candle.
    Paint,
    /// Draw a horizontal level.
    Hline,
    /// Connect valid values across gaps.
    Line,
    /// Break the line at missing values.
    Linebr,
    /// Connect adjacent levels with horizontal and vertical segments.
    Stepline,
    /// Break a stepped line at missing values.
    Steplinebr,
    /// Mark stepped levels with diamonds.
    SteplineDiamond,
    /// Fill between the series and the plot baseline.
    Area,
    /// Break the filled area at gaps.
    Areabr,
    /// Draw candle-width columns from the baseline.
    Columns,
    /// Draw bars with an explicit line width from the baseline.
    Histogram,
    /// Place circles at plotted values.
    Circles,
    /// Place crosses at plotted values.
    Cross,
}

/// Setting whose per-instance value comes from a compiled object column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FormulaPlotSetting {
    /// Packed display, formatting, geometry and stroke options.
    Options,
    /// Visibility in the plot pane.
    Pane,
    /// Whether the style can be edited in the host.
    Editable,
    /// Reference value for histogram, column or area plots.
    HistBase,
    /// Whether to connect neighboring markers.
    Join,
    /// Stroke or histogram bar width.
    LineWidth,
    /// Signed horizontal shift in bars.
    Offset,
    /// Number of trailing bars to display.
    ShowLast,
    /// Whether to extend the latest value as a guide.
    TrackPrice,
    /// Number of displayed fractional digits.
    Precision,
}

/// Resolved presentation hints for a formula series. Optional fields can inherit
/// host or indicator defaults. Position and formatting affect rendering only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormulaPlotStyle {
    /// Requested geometry or paint operation.
    pub kind: FormulaPlotKind,
    /// Baseline in the plotted series’ units.
    pub hist_base: f64,
    /// Connect successive point markers when supported.
    pub join: bool,
    /// Signed display shift in bars. Positive offsets move marks to later bars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i32>,
    /// Restrict display to this many bars at the end of the series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_last: Option<u32>,
    /// Draw a guide at the latest plotted value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_price: Option<bool>,
    /// Decimal places to show for formatted values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<u8>,
    /// Number formatting convention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<crate::formula::parser::PlotFormat>,
    /// Locations in which the host should expose this plot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<crate::formula::parser::PlotDisplay>,
    /// Whether to expose editable style controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editable: Option<bool>,
    /// Request placement on the primary price pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_overlay: Option<bool>,
    /// Per-instance overrides use the same immutable plan column IDs as shape plots.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub fields: std::collections::BTreeMap<FormulaPlotSetting, usize>,
}

/// Type expected for an input override in the compiled parameter schema.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IndicatorParamType {
    /// Whole number within any declared bounds.
    Int,
    /// Floating-point number within any declared bounds.
    Float,
    /// Choice of input price or data series.
    Source,
    /// Instrument identifier selected by the host.
    Symbol,
    /// True or false.
    Bool,
    /// One member of the declared choices.
    Select,
    /// Color value interpreted by the formula’s color parser.
    Color,
    /// Single-line string.
    String,
    /// Multiline string.
    Textarea,
    /// Trading session expression.
    Session,
    /// Timeframe selector.
    Timeframe,
    /// UTC timestamp in milliseconds since the Unix epoch.
    Time,
    /// Price level in the instrument’s price units.
    Price,
}

/// A selectable parameter value and its presentation label.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndicatorParamOption {
    /// Stable value passed back as an override.
    pub value: String,
    /// Human-readable option name.
    pub label: String,
}

/// Declaration used to build an input form and validate overrides.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndicatorParamSchema {
    /// Case-sensitive input key for the host’s override map.
    pub key: String,
    /// Display label for the input.
    pub label: String,
    /// Expected value type.
    pub param_type: IndicatorParamType,
    /// Value selected when no override is supplied.
    pub default_value: serde_json::Value,
    /// Inclusive lower bound for numeric inputs, if declared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    /// Inclusive upper bound for numeric inputs, if declared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// Suggested adjustment increment for an input control.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    /// Available value and label pairs when choices are constrained.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<IndicatorParamOption>>,
    /// Presence opts the formula into tagged, case-preserving references.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<crate::formula::InputOptions>,
}

/// Role of a bar-aligned output used to color or position chart elements.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IndicatorPaint {
    /// Mask applied behind the candle.
    Background,
    /// Mask applied to the candle itself.
    Candle,
    /// Auxiliary palette selector excluded from numeric operands.
    Palette,
    /// Auxiliary geometry value excluded from numeric operands.
    Geometry,
}

/// Map the value of a companion series to a per-candle color.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndicatorColorBy {
    /// Output key of the numeric, bar-aligned palette index.
    pub key: String,
    /// Ordered palette referenced by the companion series.
    pub colors: Vec<String>,
}

/// Machine identity, label and optional rendering hints for a single output slot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndicatorOutputSchema {
    /// Stable lookup key within this compiled output schema.
    pub key: String,
    /// Human-readable series title.
    pub label: String,
    /// General rendering category.
    pub plot_type: IndicatorPlotType,
    /// Default paint string used without a dynamic color.
    pub default_color: String,
    /// Requested stroke width in host drawing units.
    pub line_width: f32,
    /// Alternating dash and gap lengths in host drawing units.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_dash: Option<Vec<f32>>,
    /// Mask outputs stay numeric so alerts and research can read them too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paint: Option<IndicatorPaint>,
    /// Optional mapping from a companion output to palette entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_by: Option<IndicatorColorBy>,
    /// Detailed styling for explicitly configured plots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plot_style: Option<Box<FormulaPlotStyle>>,
}

impl IndicatorOutputSchema {
    /// Object fields and palette indices are private chart data. Explicit BGCOLOR/BARCOLOR
    /// predicates, like NODRAW series, remain usable as numeric signals.
    pub fn is_operand(&self) -> bool {
        !matches!(
            self.paint,
            Some(IndicatorPaint::Palette | IndicatorPaint::Geometry)
        )
    }
}

/// Fill clipped by two named series. The host supplies the renderer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndicatorBandFillSchema {
    /// Output key for the first boundary.
    pub upper_key: String,
    /// Output key for the second boundary.
    pub lower_key: String,
    /// Static fallback fill color.
    pub color: String,
    /// Optional dynamic color, gradient or visibility rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brush: Option<IndicatorBandBrush>,
}

/// A dynamic brush reads typed columns in the formula's ObjectPlan.
/// The plot pair clips the fill independently of the vertical stops.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndicatorBandBrush {
    /// Title for the fill in host controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Whether the host should expose fill styling controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editable: Option<bool>,
    /// Whether the fill is displayed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
    /// Object column ID that supplies a dynamic fill color.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ink: Option<usize>,
    /// Object column IDs in order of top value, bottom value, top color and bottom color.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gradient: Option<[usize; 4]>,
    /// Maximum number of trailing bars to fill.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_last: Option<usize>,
    /// Allow the fill to bridge missing boundary values.
    pub fill_gaps: bool,
}

/// Horizontal guide at a constant value on the indicator’s vertical scale.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndicatorReferenceLine {
    /// Guide level in output units.
    pub value: f64,
    /// Stroke color of the guide.
    pub color: String,
    /// Draw a dashed stroke when true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dashed: Option<bool>,
}

/// Constant highlighted range on the indicator’s vertical scale.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndicatorReferenceBand {
    /// Lower level in output units.
    pub low: f64,
    /// Upper level in output units.
    pub high: f64,
    /// Color of the highlighted range.
    pub color: String,
}

/// Optional axis preferences for a host plotting numeric output. These fields
/// affect presentation only and never clamp the computed series.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndicatorScaleHint {
    /// Include zero in the visible vertical range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_zero: Option<bool>,
    /// Use zero as the lower edge of the axis.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_bottom_zero: Option<bool>,
    /// Preferred minimum, expandable to show lower observations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soft_min: Option<f64>,
    /// Preferred maximum, expandable to show higher observations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soft_max: Option<f64>,
    /// Use a compact axis layout when supported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_axis: Option<bool>,
    /// Suggested decimal places for tick labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<u8>,
}
