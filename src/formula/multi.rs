//! Causal multi-symbol and multi-timeframe formulas. The source clock advances
//! on confirmed observations. The formula and all its windows advance on the
//! primary clock. A late correction never changes an already emitted decision.
use super::{parser::IrOp, FormulaError, FormulaStreamingIndicator, OutputHistory};
use crate::model::{AdjustmentMode, Bar, SessionKind, SymbolId, Timeframe};
use crate::series::{IndicatorOutputSchema, IndicatorPoint, IndicatorSpec, StreamingIndicator};
use std::{collections::HashMap, sync::Arc};

/// Maximum combined named external and local scalar bindings per formula.
pub const MAX_INPUTS: usize = 16;

/// A resident chart may supply a verified calendar or immutable, confirmed
/// external events. Never accept live ticks, subscriptions or wall clocks.
pub type ChartRequestResolver =
    fn(&SeriesKey, &super::request::Target) -> Result<super::request::Source, String>;

/// Thread-safe callback that binds a request target against one primary history.
/// The returned source must support deterministic, frozen replay.
pub type SnapshotResolver<'a> = dyn Fn(&SeriesKey, &super::request::Target) -> Result<super::request::Source, String>
    + Send
    + Sync
    + 'a;

#[derive(Clone, Copy)]
/// Chart identity and request resolver borrowed while constructing a history runtime.
pub struct HistoryChart<'a> {
    /// Provider, symbol, period, adjustment and session of the primary history.
    pub primary: &'a SeriesKey,
    /// Lookup for each projected request. Live readers are rejected when binding history.
    pub resolve: &'a SnapshotResolver<'a>,
}

impl FormulaStreamingIndicator {
    /// Build an independently stateful kernel with optional frozen chart sources.
    /// Absent a chart, construction follows the ordinary single-stream rules.
    pub fn with_history_chart(
        spec: IndicatorSpec,
        program: Arc<super::CompiledFormula>,
        chart: Option<HistoryChart<'_>>,
    ) -> Result<Self, FormulaError> {
        let Some(HistoryChart { primary, resolve }) = chart else {
            return Self::new(spec, program);
        };
        if !primary.valid() {
            return Err(FormulaError::new("Invalid history chart", 1, 1));
        }
        Self::with_chart_session(
            spec,
            program,
            Some((&primary.symbol, primary.timeframe)),
            primary.session,
            &|target| resolve(primary, target)?.frozen_chart(),
        )
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
/// Full identity of a bar stream. Keys differing in any field are distinct.
pub struct SeriesKey {
    /// Nonblank host identifier for the data provider or synthetic source.
    pub provider: String,
    /// Instrument identifier in the host namespace.
    pub symbol: SymbolId,
    /// Candle period. Use actual calendar close times for availability checks.
    pub timeframe: Timeframe,
    /// Price adjustment basis required for every observation.
    pub adjustment: AdjustmentMode,
    /// Required trading session, or `None` for any tradable session.
    pub session: Option<SessionKind>,
}

#[derive(Clone, Copy, Debug)]
/// Numeric candle component read by a named series binding.
pub enum Field {
    /// First price of the source interval.
    Open,
    /// Highest price in the source interval.
    High,
    /// Lowest price in the source interval.
    Low,
    /// Final price of the confirmed source interval.
    Close,
    /// Reported volume, possibly missing on a validated observation.
    Volume,
}

impl Field {
    fn read(self, b: Bar) -> f64 {
        match self {
            Self::Open => b.open,
            Self::High => b.high,
            Self::Low => b.low,
            Self::Close => b.close,
            Self::Volume => b.volume,
        }
    }
}

#[derive(Debug, Clone)]
/// One scalar `SERIES` binding sampled at each primary decision time.
pub struct Input {
    /// Unique name referenced by the formula. ASCII case is ignored during binding.
    pub name: String,
    /// Exact external stream identity. The primary key cannot be reused here.
    pub key: SeriesKey,
    /// OHLCV component extracted from the latest eligible event.
    pub field: Field,
    /// Age from the end of the source candle, including publication delay.
    /// Zero restricts reuse to exactly simultaneous closes.
    pub max_age_ms: u64,
}

impl Input {
    /// Read a confirmed observation from this binding's history, applying
    /// exactly the same availability and expiry rules used by the runtime.
    pub fn sample(&self, event: ConfirmedBar, now: i64) -> Option<f64> {
        (event.available_ms <= now && now.abs_diff(event.close_ms) <= self.max_age_ms)
            .then(|| self.field.read(event.bar))
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
/// Validation or clock failure during observation, primary execution or replay.
pub enum TimingError {
    #[error("invalid candle or confirmation before the exchange close")]
    /// Invalid candle, nontrading session or impossible observation time.
    InvalidObservation,
    #[error("unexpected provider, symbol, interval, adjustment or session")]
    /// The stream identity, session or adjustment differs from its binding.
    WrongSeries,
    #[error("events must arrive in observation order")]
    /// Receipt order moved behind the last accepted event.
    OutOfOrder,
    #[error("overlapping bars or a primary history revision require replay")]
    /// Overlapping candles or a changed boundary require replay from history.
    RequiresReplay,
    #[error("each distinct external series needs one history, possibly empty")]
    /// A history or local scalar binding is missing, duplicated or inconsistent.
    InvalidHistory,
    #[error("replay cancelled")]
    /// The host cancellation callback interrupted replay. Discard partial rows.
    Cancelled,
}

/// UTC timestamps in milliseconds. The caller must provide the actual close
/// from its exchange calendar, not the nominal duration of a calendar period.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ConfirmedBar {
    bar: Bar,
    session: SessionKind,
    adjustment: AdjustmentMode,
    close_ms: i64,
    available_ms: i64,
    sequence: u32,
}

impl ConfirmedBar {
    /// For unadjusted candles. Use with_basis for provider-supplied observations.
    pub fn new(
        bar: Bar,
        session: SessionKind,
        close_ms: i64,
        available_ms: i64,
    ) -> Result<Self, TimingError> {
        Self::with_basis(bar, session, close_ms, available_ms, AdjustmentMode::None)
    }

    /// Validate one observation with its explicit adjustment basis. The calendar close
    /// must follow the opening and the receipt must be at or after the close, in UTC milliseconds.
    pub fn with_basis(
        bar: Bar,
        session: SessionKind,
        close_ms: i64,
        available_ms: i64,
        adjustment: AdjustmentMode,
    ) -> Result<Self, TimingError> {
        if !bar.valid_observation()
            || session == SessionKind::LunchBreak
            || close_ms <= bar.time
            || close_ms == i64::MAX
            || available_ms < close_ms
        {
            return Err(TimingError::InvalidObservation);
        }
        Ok(Self {
            bar,
            session,
            adjustment,
            close_ms,
            available_ms,
            sequence: 0,
        })
    }

    /// Stable receipt order inside a millisecond. Modeled histories use
    /// zero throughout and retain the external-before-primary tie rule.
    pub fn with_sequence(mut self, sequence: u32) -> Self {
        self.sequence = sequence;
        self
    }
    /// Ordering key of UTC receipt milliseconds and within-millisecond sequence.
    pub fn arrival(&self) -> (i64, u32) {
        (self.available_ms, self.sequence)
    }
    /// Original candle, labeled by its opening in UTC milliseconds.
    pub fn bar(&self) -> Bar {
        self.bar
    }
    /// Actual calendar close in UTC milliseconds, including shortened sessions.
    pub fn close_ms(&self) -> i64 {
        self.close_ms
    }
    /// Earliest UTC millisecond when this confirmed value became observable.
    pub fn available_ms(&self) -> i64 {
        self.available_ms
    }
    /// Trading session associated with this candle.
    pub fn session(&self) -> SessionKind {
        self.session
    }
    /// Adjustment basis of the supplied prices.
    pub fn adjustment(&self) -> AdjustmentMode {
        self.adjustment
    }
}

impl SeriesKey {
    fn check(&self, session: SessionKind) -> Result<(), TimingError> {
        if session == SessionKind::LunchBreak || self.session.is_some_and(|s| s != session) {
            return Err(TimingError::WrongSeries);
        }
        Ok(())
    }

    fn valid(&self) -> bool {
        !self.provider.trim().is_empty()
            && self.timeframe.duration_ms() > 0
            && self.session != Some(SessionKind::LunchBreak)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Effect of an incoming event on the latest external candle.
pub enum Change {
    /// The first or a later nonoverlapping candle became current.
    Advanced,
    /// Updated values for the current opening with identical close and session.
    Revised,
    /// The current candle was repeated without changing its values.
    Duplicate,
    /// A revision to an older source candle cannot replace the latest one.
    Superseded,
}

#[derive(Clone, Copy)]
/// Borrowed history for a single stream, sorted by [ConfirmedBar::arrival].
pub struct History<'a> {
    /// Identity shared by every event in this slice.
    pub key: &'a SeriesKey,
    /// Ordered confirmations and revisions. A bound stream may have no observations.
    pub events: &'a [ConfirmedBar],
}

struct Binding {
    input: Input,
    reg: usize,
    latest: Option<ConfirmedBar>,
}

/// A point is labelled by bar start for charting. Strategies must use
/// decision_ms to establish the earliest possible order-creation time.
#[derive(Debug, Clone)]
pub struct Decision {
    /// Primary receipt in UTC epoch milliseconds when this output became actionable.
    pub decision_ms: i64,
    /// Output labeled by the primary candle opening. Its timestamp can precede receipt.
    pub point: IndicatorPoint,
}

/// One primary-clock runtime with separately timestamped external inputs.
/// External events update bindings. Only primary confirmations advance the formula.
pub struct MultiSeriesFormula {
    primary: SeriesKey,
    inputs: Vec<Binding>,
    engine: FormulaStreamingIndicator,
    local: Vec<(String, usize)>,
    watermark: Option<(i64, u32)>,
    last_primary: Option<ConfirmedBar>,
}

impl MultiSeriesFormula {
    /// Compile with at least one external binding. An active binding must reach an output.
    /// Use [Self::for_history] when an empty list of external inputs is valid.
    pub fn new(
        primary: SeriesKey,
        source: &str,
        params: &HashMap<String, f64>,
        inputs: Vec<Input>,
    ) -> Result<Self, FormulaError> {
        if inputs.is_empty() {
            return Err(FormulaError::new("Expected external series", 1, 1));
        }
        Self::for_history(primary, source, params, inputs)
    }

    /// Replay a strategy with the same clock checks whether the user has
    /// bound external inputs or is running against just the primary chart.
    pub fn for_history(
        primary: SeriesKey,
        source: &str,
        params: &HashMap<String, f64>,
        inputs: Vec<Input>,
    ) -> Result<Self, FormulaError> {
        Self::for_history_with_local(primary, source, params, inputs, &[])
    }

    /// Local operators observe only the primary candle. They do not create
    /// additional clocks or change the availability of external histories.
    pub fn for_history_with_local(
        primary: SeriesKey,
        source: &str,
        params: &HashMap<String, f64>,
        inputs: Vec<Input>,
        local_names: &[&str],
    ) -> Result<Self, FormulaError> {
        Self::for_history_with_resolver(primary, source, params, inputs, local_names, None)
    }

    /// Opt in to the host's chart calendar. SERIES bindings retain their own
    /// publication clocks; REQUEST can derive bars only from the caller.
    pub fn for_history_with_resolver(
        primary: SeriesKey,
        source: &str,
        params: &HashMap<String, f64>,
        inputs: Vec<Input>,
        local_names: &[&str],
        resolve: Option<ChartRequestResolver>,
    ) -> Result<Self, FormulaError> {
        Self::for_history_with_params(
            primary,
            source,
            &params
                .iter()
                .map(|(k, n)| (k.clone(), serde_json::json!(n)))
                .collect(),
            inputs,
            local_names,
            resolve,
        )
    }

    /// Compile a history plan with typed input overrides, named external fields,
    /// optional local scalars and an optional resolver for chart requests.
    pub fn for_history_with_params(
        primary: SeriesKey,
        source: &str,
        params: &super::ResearchParams,
        inputs: Vec<Input>,
        local_names: &[&str],
        resolve: Option<ChartRequestResolver>,
    ) -> Result<Self, FormulaError> {
        if !primary.valid() || inputs.len().saturating_add(local_names.len()) > MAX_INPUTS {
            return Err(FormulaError::new(
                format!("Expected a valid primary key and at most {MAX_INPUTS} inputs"),
                1,
                1,
            ));
        }
        let mut names = Vec::<&str>::new();
        for input in &inputs {
            let name = &input.name;
            if !input.key.valid()
                || input.key == primary
                || name.is_empty()
                || name.len() > 128
                || name.trim() != name
                || names.iter().any(|s| s.eq_ignore_ascii_case(name))
            {
                return Err(FormulaError::new(
                    format!("Invalid or duplicate external binding '{name}'"),
                    1,
                    1,
                ));
            }
            names.push(name);
        }
        for &name in local_names {
            if name.is_empty()
                || name.len() > 128
                || name.trim() != name
                || names.iter().any(|s| s.eq_ignore_ascii_case(name))
            {
                return Err(FormulaError::new(
                    format!("Invalid or duplicate binding '{name}'"),
                    1,
                    1,
                ));
            }
            names.push(name);
        }
        let program = Arc::new(super::compile_research(source, params, &names)?);
        let mut local = Vec::with_capacity(local_names.len());
        for (i, &name) in local_names.iter().enumerate() {
            let reg = program
                .ops
                .iter()
                .position(|op| *op == IrOp::External((inputs.len() + i) as u8))
                .ok_or_else(|| FormulaError::new(format!("Unused binding '{name}'"), 1, 1))?;
            local.push((name.to_owned(), reg));
        }
        // This instance is private, never registered under a chart spec or
        // shared in the single-series cache. Its context includes all keys.
        let spec = IndicatorSpec::Custom {
            formula_id: "multi".to_string(),
            formula_hash: program.source_hash.clone(),
            params: Vec::new(),
            typed_params: Vec::new(),
            warmup_bars: program.recommended_warmup,
        };
        let external = !inputs.is_empty();
        let mut active = Vec::with_capacity(inputs.len());
        for (slot, input) in inputs.into_iter().enumerate() {
            // External registers are interned by slot by the IR optimizer.
            if let Some(reg) = program
                .ops
                .iter()
                .position(|op| *op == IrOp::External(slot as u8))
            {
                active.push(Binding {
                    input,
                    reg,
                    latest: None,
                });
            }
        }
        if external && active.is_empty() {
            return Err(FormulaError::new(
                "No external series reaches an output",
                1,
                1,
            ));
        }
        let chart = resolve.as_ref().map(|resolve| HistoryChart {
            primary: &primary,
            resolve,
        });
        let engine = FormulaStreamingIndicator::with_history_chart(spec, program, chart)?;
        Ok(Self {
            primary,
            inputs: active,
            local,
            engine,
            watermark: None,
            last_primary: None,
        })
    }

    /// Iterate only external bindings retained after compilation, in input order.
    pub fn inputs(&self) -> impl Iterator<Item = &Input> {
        self.inputs.iter().map(|b| &b.input)
    }
    /// Inspect the current compiled formula without moving the observation clock.
    pub fn program(&self) -> &super::CompiledFormula {
        self.engine.program()
    }
    /// Read the complete ordered output schema used by decision points.
    pub fn outputs(&self) -> &[IndicatorOutputSchema] {
        &self.engine.program().outputs
    }
    /// Read per-output history requirements in the order of [Self::outputs].
    pub fn output_history(&self) -> &[OutputHistory] {
        &self.engine.program().output_history
    }

    /// Clear formula state, latest external samples and the receipt watermark.
    pub fn reset(&mut self) {
        self.engine.reset();
        self.watermark = None;
        self.last_primary = None;
        for input in &mut self.inputs {
            input.latest = None;
        }
    }

    fn check_time(&self, now: (i64, u32)) -> Result<(), TimingError> {
        if self.watermark.is_some_and(|last| now < last) {
            return Err(TimingError::OutOfOrder);
        }
        Ok(())
    }

    /// An update at the same timestamp as a primary decision is visible only
    /// if delivered before that decision. Subsequent corrections apply forward.
    pub fn observe(&mut self, key: &SeriesKey, event: ConfirmedBar) -> Result<Change, TimingError> {
        self.check_time(event.arrival())?;
        if event.adjustment != key.adjustment {
            return Err(TimingError::WrongSeries);
        }
        key.check(event.session)?;
        let mut matches = self.inputs.iter_mut().filter(|b| b.input.key == *key);
        let first = matches.next().ok_or(TimingError::WrongSeries)?;
        let change = match first.latest {
            Some(last) if last.bar.time > event.bar.time => Change::Superseded,
            Some(last) if last.bar.time == event.bar.time => {
                if last.close_ms != event.close_ms || last.session != event.session {
                    return Err(TimingError::RequiresReplay);
                }
                if last.bar == event.bar {
                    Change::Duplicate
                } else {
                    Change::Revised
                }
            }
            Some(last) if event.bar.time < last.close_ms => {
                return Err(TimingError::RequiresReplay)
            }
            _ => Change::Advanced,
        };
        if matches!(change, Change::Advanced | Change::Revised) {
            first.latest = Some(event);
            for binding in matches {
                binding.latest = Some(event);
            }
        }
        self.watermark = Some(event.arrival());
        Ok(change)
    }

    fn prepare(
        &mut self,
        key: &SeriesKey,
        bar: Bar,
        session: SessionKind,
        now: i64,
    ) -> Result<(), TimingError> {
        if key != &self.primary {
            return Err(TimingError::WrongSeries);
        }
        key.check(session)?;
        self.check_time((now, u32::MAX))?;
        if !bar.valid_observation() || now < bar.time {
            return Err(TimingError::InvalidObservation);
        }
        if self
            .last_primary
            .is_some_and(|last| bar.time < last.close_ms)
        {
            return Err(TimingError::RequiresReplay);
        }
        for b in &self.inputs {
            let value = b
                .latest
                .and_then(|v| b.input.sample(v, now))
                .unwrap_or(f64::NAN);
            self.engine.set_external(b.reg, value);
        }
        Ok(())
    }

    /// Preview the current primary bar using observations available by `now` in UTC
    /// milliseconds. A plan with local scalar callbacks requires replay instead.
    pub fn preview(
        &mut self,
        key: &SeriesKey,
        bar: Bar,
        session: SessionKind,
        now: i64,
    ) -> Result<IndicatorPoint, TimingError> {
        if !self.local.is_empty() {
            return Err(TimingError::InvalidHistory);
        }
        self.prepare(key, bar, session, now)?;
        Ok(self.engine.update_live(&bar))
    }

    /// Commit a primary confirmation and stamp its output with the actual receipt time.
    /// Deliver eligible external events first. For local scalars use [Self::try_replay_with_local].
    pub fn commit(
        &mut self,
        key: &SeriesKey,
        event: ConfirmedBar,
    ) -> Result<Decision, TimingError> {
        self.commit_local(key, event, &[])
    }

    fn commit_local(
        &mut self,
        key: &SeriesKey,
        event: ConfirmedBar,
        values: &[f64],
    ) -> Result<Decision, TimingError> {
        if values.len() != self.local.len() {
            return Err(TimingError::InvalidHistory);
        }
        if event.adjustment != key.adjustment {
            return Err(TimingError::WrongSeries);
        }
        self.check_time(event.arrival())?;
        self.prepare(key, event.bar, event.session, event.available_ms)?;
        for ((_, reg), &value) in self.local.iter().zip(values) {
            self.engine.set_external(*reg, value);
        }
        self.last_primary = Some(event);
        self.watermark = Some(event.arrival());
        Ok(Decision {
            decision_ms: event.available_ms,
            point: self.engine.commit_bar(&event.bar),
        })
    }

    /// Histories are sorted by availability, then receipt sequence. Apply
    /// exact ties before the primary (modeled data). This stream retains
    /// only a cursor per history. Discard emitted rows on cancellation or error.
    pub fn replay(
        &mut self,
        main: History<'_>,
        feeds: &[History<'_>],
        cancelled: impl Fn() -> bool,
        mut record: impl FnMut(Decision),
    ) -> Result<(), TimingError> {
        self.try_replay(main, feeds, cancelled, |_, decision| {
            record(decision);
            Ok(())
        })
    }

    /// A fallible consumer can stop immediately on an execution or ledger
    /// error. The same reset rule applies to consumer and alignment errors.
    pub fn try_replay<E: From<TimingError>>(
        &mut self,
        main: History<'_>,
        feeds: &[History<'_>],
        cancelled: impl Fn() -> bool,
        record: impl FnMut(&ConfirmedBar, Decision) -> Result<(), E>,
    ) -> Result<(), E> {
        self.try_replay_with_local(main, feeds, cancelled, &[], |_, _| Ok(()), record)
    }

    /// The provider starts from its seed on every replay. Drop it on error.
    pub fn try_replay_with_local<E: From<TimingError>>(
        &mut self,
        main: History<'_>,
        feeds: &[History<'_>],
        cancelled: impl Fn() -> bool,
        names: &[&str],
        mut sample: impl FnMut(&Bar, &mut [f64]) -> Result<(), E>,
        mut record: impl FnMut(&ConfirmedBar, Decision) -> Result<(), E>,
    ) -> Result<(), E> {
        if !self
            .local
            .iter()
            .map(|(n, _)| n.as_str())
            .eq(names.iter().copied())
            || main.key != &self.primary
            || feeds.len() > MAX_INPUTS
            || self
                .inputs()
                .any(|i| !feeds.iter().any(|f| *f.key == i.key))
            || feeds.iter().enumerate().any(|(i, f)| {
                !self.inputs().any(|b| b.key == *f.key) || feeds[..i].iter().any(|a| a.key == f.key)
            })
        {
            return Err(TimingError::InvalidHistory.into());
        }
        self.reset();
        let result = (|| {
            let mut at = [0; MAX_INPUTS];
            let mut scratch = [0.; MAX_INPUTS];
            let values = &mut scratch[..self.local.len()];
            for &event in main.events {
                if cancelled() {
                    return Err(TimingError::Cancelled.into());
                }
                loop {
                    let next = feeds
                        .iter()
                        .enumerate()
                        .filter_map(|(i, f)| f.events.get(at[i]).map(|v| (i, *v)))
                        .min_by_key(|(_, v)| v.arrival());
                    let Some((i, v)) = next.filter(|(_, v)| v.arrival() <= event.arrival()) else {
                        break;
                    };
                    if cancelled() {
                        return Err(TimingError::Cancelled.into());
                    }
                    self.observe(feeds[i].key, v)?;
                    at[i] += 1;
                }
                if !values.is_empty() {
                    sample(&event.bar, values)?;
                }
                record(&event, self.commit_local(main.key, event, values)?)?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.reset();
        }
        result
    }
}
