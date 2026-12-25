//! Small numeric adapter for chart hosts. The full stream and object API lives in formula.
use crate::{
    formula::prepare_with_validation, series::IndicatorOutputSchema, Bar, CompiledFormula,
    FormulaError, FormulaStreamingIndicator, IndicatorSpec, StreamingIndicatorSession,
};
use serde::Serialize;
use std::collections::HashMap;

/// Case-sensitive INPUT names mapped to JSON scalars.
pub type Inputs = HashMap<String, serde_json::Value>;

/// Compilation, data validation, admission or evaluation failure.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// A diagnostic with one-based source coordinates.
    #[error(transparent)]
    Compile(#[from] FormulaError),
    /// A script failed at a particular bar. Reset or replay before continuing.
    #[error("{0}")]
    Runtime(crate::formula::FormulaRuntimeError),
    /// OHLCV must be finite, consistent and have nonnegative volume.
    #[error("Invalid OHLCV or timestamp at {0} ms")]
    InvalidBar(i64),
    /// Duplicate or out-of-order historical timestamp.
    #[error("History must have strictly increasing UTC millisecond timestamps, found {0}")]
    Order(i64),
    /// A parameter did not match the schema.
    #[error("Unknown input key: {0}")]
    UnknownInput(String),
    /// A drawing-only script requires the low-level scene interface.
    #[error("The numeric adapter requires at least one numeric output")]
    NoSeries,
    /// Invalid parameter type, choice or bounds.
    #[error("Invalid input for {0}. Check the declared type, options and bounds")]
    InvalidInput(String),
    /// A configured workload ceiling was exceeded.
    #[error("Resource limit exceeded: {0}")]
    Budget(&'static str),
    /// A cooperative cancellation stopped replay. The instance is reset.
    #[error("History cancelled")]
    Cancelled,
    /// The kernel stopped before emitting every requested row.
    #[error("Missing rows during history evaluation")]
    Incomplete,
    /// This verification profile requires at least one candle.
    #[error("Supply a nonempty sample for evaluation")]
    EmptySample,
    /// The chosen synthetic clock needs gapless aligned one-minute input.
    #[error("Expected UTC-aligned one-minute bars without gaps")]
    ClockGrid,
    /// The experiment needs a host binding or disallows the selected delivery.
    #[error(transparent)]
    HostRequired(FormulaError),
    /// An ordered candle produced no row during a replay check.
    #[error("An ordered candle produced no event")]
    EventLost,
}

/// One output per series, in the order returned by Engine::outputs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    /// Candle open time, UTC milliseconds.
    pub time: i64,
    /// Undefined results and warm-up gaps have no value.
    pub values: Vec<Option<f64>>,
}

/// Admission controls for the numeric adapter. Operations are estimates based
/// on optimized root instructions. Enforce hard time and RSS limits in a worker.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Limits {
    /// Maximum candles in one history call.
    pub bars: usize,
    /// Maximum allocated numeric output cells in one replay.
    pub cells: usize,
    /// Maximum optimized root instructions per step.
    pub step: usize,
    /// Total root instruction credits between resets, including live revisions.
    pub work: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            bars: 1_000_000,
            cells: 8_000_000,
            step: crate::formula::MAX_FORMULA_OPS,
            work: 500_000_000,
        }
    }
}

/// Runtime identity and admission settings for feature discovery.
#[derive(Clone, Copy, Debug)]
pub struct Capabilities {
    /// Cargo package version.
    pub version: &'static str,
    /// Language profile shared by the adapters.
    pub language: &'static str,
    /// Maximum UTF-8 source length in bytes.
    pub source_bytes: usize,
    /// Process-wide ceiling for accounted kernel buffers.
    pub buffer_bytes: usize,
    /// Default numeric adapter budgets.
    pub limits: Limits,
    /// Pine front-end scope.
    pub pine: &'static str,
}
// Keep the two original schema 1 names readable by existing consumers.
impl Serialize for Capabilities {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut fields = serializer.serialize_struct("Capabilities", 10)?;
        fields.serialize_field("version", self.version)?;
        fields.serialize_field("language", self.language)?;
        fields.serialize_field("sourceBytes", &self.source_bytes)?;
        fields.serialize_field("bufferBytes", &self.buffer_bytes)?;
        fields.serialize_field("source_bytes", &self.source_bytes)?;
        fields.serialize_field("buffer_bytes", &self.buffer_bytes)?;
        fields.serialize_field("minTimeMs", &Bar::MIN_TIME_MS)?;
        fields.serialize_field("maxTimeMs", &Bar::MAX_TIME_MS)?;
        fields.serialize_field("limits", &self.limits)?;
        fields.serialize_field("pine", self.pine)?;
        fields.end()
    }
}

/// Read build capabilities without executing a formula.
pub fn capabilities() -> Capabilities {
    Capabilities {
        version: env!("CARGO_PKG_VERSION"),
        language: "locus-v1",
        source_bytes: crate::formula::MAX_FORMULA_SOURCE_BYTES,
        buffer_bytes: crate::memory::LIMIT,
        limits: Limits::default(),
        pine: "partial v5/v6 indicators, host-pinned imports",
    }
}

/// Shared immutable instructions. Every call to [Program::engine] starts a fresh stream.
#[derive(Clone, Debug)]
pub struct Program {
    pub(crate) provenance: std::sync::Arc<(Box<str>, Inputs)>,
    spec: IndicatorSpec,
    inner: std::sync::Arc<CompiledFormula>,
}
impl Program {
    /// Validate overrides before specializing the program. Does not open data feeds.
    pub fn compile(source: &str, inputs: &Inputs) -> Result<Self, EngineError> {
        if inputs.len() > crate::formula::MAX_FORMULA_PARAMS {
            return Err(EngineError::Budget("inputs"));
        }
        let (spec, inner) = prepare_with_validation("host", source, inputs, |base| {
            let mut keys: Vec<_> = inputs.keys().collect();
            keys.sort();
            for key in keys {
                if !base.params.iter().any(|p| p.key == *key) {
                    return Err(EngineError::UnknownInput(key.clone()));
                }
                crate::formula::validate_research_value(base, key, &inputs[key])
                    .map_err(|_| EngineError::InvalidInput(key.clone()))?;
            }
            Ok(())
        })?;
        Ok(Self {
            spec,
            inner,
            provenance: std::sync::Arc::new((source.into(), inputs.clone())),
        })
    }
    /// Inspect schema, request targets, drawing plan, feeds and instruction counts.
    pub fn compiled(&self) -> &CompiledFormula {
        &self.inner
    }
    /// Return dependencies on visible times and the final bar, including inactive branches.
    pub fn display_dependencies(&self) -> Option<crate::formula::runtime::ChartContextUsage> {
        self.inner.catalog_context
    }
    /// Create an execution plan for a host that supplies clocks, feeds or a scene tracker.
    pub fn parts(&self) -> (IndicatorSpec, std::sync::Arc<CompiledFormula>) {
        (self.spec.clone(), self.inner.clone())
    }
    /// Start an independent numeric stream with default budgets.
    pub fn engine(&self) -> Result<Engine, EngineError> {
        self.with_limits(Limits::default())
    }
    /// Instantiate with caller-provided admission limits.
    pub fn with_limits(&self, limits: Limits) -> Result<Engine, EngineError> {
        if self.inner.instruction_count() > limits.step {
            return Err(EngineError::Budget("instructions per step"));
        }
        if self.inner.chart_context().is_some() {
            return Err(FormulaError::new(
                "Display expressions require a host-bound chart window",
                1,
                1,
            )
            .into());
        }
        let (spec, program) = self.parts();
        let mut engine = Engine::from_kernel(FormulaStreamingIndicator::new(spec, program)?)?;
        engine.limits = limits;
        Ok(engine)
    }
}

/// One instance per chart and formula. The host owns its data, clocks and visuals.
pub struct Engine {
    session: StreamingIndicatorSession,
    outputs: Vec<IndicatorOutputSchema>,
    slots: Vec<usize>,
    warmup: usize,
    limits: Limits,
    step: u64,
    used: u64,
}

impl Engine {
    /// Compile a single-source formula with its declared defaults.
    pub fn new(source: &str) -> Result<Self, EngineError> {
        Self::with_inputs(source, &Inputs::new())
    }

    /// Keys are the case-sensitive keys returned by validate_formula.
    pub fn with_inputs(source: &str, inputs: &Inputs) -> Result<Self, EngineError> {
        Program::compile(source, inputs)?.engine()
    }

    /// Use a kernel already bound to chart metadata or independent REQUEST sources.
    pub fn from_kernel(kernel: FormulaStreamingIndicator) -> Result<Self, EngineError> {
        let p = kernel.program();
        let (slots, outputs): (Vec<_>, Vec<_>) = p
            .outputs
            .iter()
            .cloned()
            .enumerate()
            .filter(|(_, o)| o.is_operand())
            .unzip();
        if slots.is_empty() {
            return Err(EngineError::NoSeries);
        }
        Ok(Self {
            limits: Limits::default(),
            step: p.instruction_count().max(1) as u64,
            used: 0,
            slots,
            outputs,
            warmup: p.recommended_warmup,
            session: StreamingIndicatorSession::new(Box::new(kernel)),
        })
    }
    /// Clear all history, live state and work credits, preserving the compiled plan.
    pub fn reset(&mut self) {
        let _ = self.session.replay_from_bars(&[], true, || false, |_| {});
        self.used = 0;
    }
    /// Runtime counters for committed samples and recoverable faults.
    pub fn health(&self) -> crate::formula::runtime::FormulaHealth {
        self.session
            .formula()
            .expect("numeric session always contains a formula")
            .health()
    }
    /// Estimated root instruction credits charged since the last replay or reset.
    pub fn work_used(&self) -> u64 {
        self.used
    }
    /// Ordered numeric columns, excluding auxiliary drawing commands.
    pub fn outputs(&self) -> &[IndicatorOutputSchema] {
        &self.outputs
    }
    /// Nominal window depth. Recursive formulas may depend on the entire prefix.
    pub fn recommended_warmup(&self) -> usize {
        self.warmup
    }

    /// Replace the entire input history. Pass false if the last bar is still forming.
    pub fn history(&mut self, bars: &[Bar], last_closed: bool) -> Result<Vec<Row>, EngineError> {
        self.history_until(bars, last_closed, || false)
    }

    /// Replay with cooperative cancellation between work chunks. Validate all data
    /// before replacing the previous state. Interrupted execution clears the stream.
    pub fn history_until(
        &mut self,
        bars: &[Bar],
        last_closed: bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<Row>, EngineError> {
        if bars.len() > self.limits.bars {
            return Err(EngineError::Budget("history bars"));
        }
        if bars.len().saturating_mul(self.slots.len()) > self.limits.cells {
            return Err(EngineError::Budget("output cells"));
        }
        let work = self.step.saturating_mul(bars.len() as u64);
        if work > self.limits.work {
            return Err(EngineError::Budget("total instructions"));
        }
        for (i, b) in bars.iter().enumerate() {
            validate_bar(b)?;
            if i > 0 && bars[i - 1].time >= b.time {
                return Err(EngineError::Order(b.time));
            }
        }
        let mut rows = Vec::with_capacity(bars.len());
        let failed = std::cell::Cell::new(false);
        let mut failure = None;
        let slots = &self.slots;
        let complete = self.session.replay_from_bars(
            bars,
            last_closed,
            || failed.get() || cancelled(),
            |p| match convert(slots, p) {
                Ok(r) => rows.push(r),
                Err(e) => {
                    failure = Some(e);
                    failed.set(true);
                }
            },
        );
        if let Some(e) = failure {
            self.reset();
            return Err(e);
        }
        if !complete {
            self.reset();
            return Err(EngineError::Cancelled);
        }
        if rows.len() != bars.len() {
            self.reset();
            return Err(EngineError::Incomplete);
        }
        self.used = work;
        Ok(rows)
    }

    fn charge(&mut self) -> Result<(), EngineError> {
        if self.limits.work.saturating_sub(self.used) < self.step {
            return Err(EngineError::Budget("total instructions"));
        }
        self.used += self.step;
        Ok(())
    }

    /// Pass the complete updated candle. A stale observation returns None.
    pub fn update(&mut self, bar: &Bar) -> Result<Option<Row>, EngineError> {
        validate_bar(bar)?;
        self.charge()?;
        self.session
            .on_bar_updated(bar)
            .map(|p| convert(&self.slots, p))
            .transpose()
    }

    /// Finalize a candle once. Repeated or stale closes return None.
    pub fn close(&mut self, bar: &Bar) -> Result<Option<Row>, EngineError> {
        validate_bar(bar)?;
        self.charge()?;
        self.session
            .on_bar_closed(bar)
            .map(|p| convert(&self.slots, p))
            .transpose()
    }
}

fn validate_bar(bar: &Bar) -> Result<(), EngineError> {
    if !bar.valid_ohlcv() || !bar.valid_time() {
        return Err(EngineError::InvalidBar(bar.time));
    }
    Ok(())
}
fn convert(slots: &[usize], point: crate::IndicatorPoint) -> Result<Row, EngineError> {
    if let Some(e) = point.formula_error() {
        return Err(EngineError::Runtime(e.clone()));
    }
    let data = point.as_slice();
    let values = slots
        .iter()
        .map(|&i| data.get(i).copied().filter(|v| v.is_finite()))
        .collect();
    Ok(Row {
        time: point.time,
        values,
    })
}
