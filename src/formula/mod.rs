//! Formula compiler, streaming runtime and host binding interfaces.
use crate::series::{format_param_f64, IndicatorSpec};
pub mod bound;

pub mod alerts;
mod cache;
pub mod feeds;
pub mod inputs;
pub use inputs::{InputOptions, ParamValue, TypedParams};
pub mod multi;
mod optimizer;
pub mod parser;
pub mod request;
pub mod runtime;
pub mod scene;

pub use optimizer::OutputHistory;
pub use parser::{
    compile_formula, formula_source_hash, CompiledFormula, FormulaError, IndicatorHeader,
    LanguageMode, MAX_AVEDEV_PERIOD, MAX_FORMULA_HISTORY, MAX_FORMULA_HLINES, MAX_FORMULA_OPS,
    MAX_FORMULA_OUTPUTS, MAX_FORMULA_PARAMS, MAX_FORMULA_PERIOD, MAX_FORMULA_SOURCE_BYTES,
};
pub use runtime::{FormulaRuntimeError, FormulaStreamingIndicator};

/// Minimum replay depth for outputs with state that can outlive a finite window.
/// Reaching it does not prove equivalence with a different history origin.
pub const STATEFUL_WARMUP_BARS: usize = 5_000;

impl CompiledFormula {
    /// Whether any output can retain state from the entire prefix.
    pub fn requires_prefix(&self) -> bool {
        self.output_history.iter().any(|h| h.requires_prefix)
    }

    /// Suggested replay length, including an allowance for recursive calculations.
    pub fn recommended_warmup_bars(&self) -> usize {
        // Short static windows cannot express how long it takes to reconstruct
        // a state machine. Use the chart's normal initial depth as a lower bound.
        if self.requires_prefix() {
            self.recommended_warmup.max(STATEFUL_WARMUP_BARS)
        } else {
            self.recommended_warmup
        }
    }

    /// Whether the optimized instructions can emit an event.
    pub fn emits_events(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, parser::IrOp::EmitEvent { .. }))
    }
}

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Static resource counts for the supplied source before optimization.
pub struct FormulaCapacity {
    /// Ordinary output columns, before auxiliary drawing slots.
    pub ordinary: usize,
    /// Limit on ordinary output columns.
    pub max_ordinary: usize,
    /// Total column limit including auxiliary drawing slots.
    pub max_columns: usize,
    /// Limit on declared input parameters.
    pub max_params: usize,
    /// Instructions charged during compilation.
    pub operations: usize,
    /// Instruction limit, including operations later removed by optimization.
    pub max_operations: usize,
    /// Maximum planned payload before optimization, not resident memory.
    pub collection_bytes: usize,
    /// Maximum planned collection payload in bytes per copy.
    pub max_collection_bytes: usize,
}

/// Diagnostics and schema for the host application.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormulaValidationResult {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// External non-candle observations required from the host.
    pub feed_requests: Vec<feeds::FeedRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Named conditions the host can inspect without sending any messages.
    pub alert_conditions: Vec<alerts::AlertConditionSchema>,
    #[serde(default)]
    /// Selected language semantics.
    pub mode: LanguageMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional title, drawing limits and indicator settings.
    pub header: Option<IndicatorHeader>,
    /// Whether compilation succeeded. Host data may still be required.
    pub valid: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Static counts on successful compilation.
    pub capacity: Option<FormulaCapacity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// First diagnostic on failure.
    pub error: Option<FormulaError>,
    /// Declared inputs and their defaults in source order.
    pub params: Vec<crate::series::IndicatorParamSchema>,
    /// Column descriptors including auxiliary drawing slots.
    pub outputs: Vec<crate::series::IndicatorOutputSchema>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// First fill between plotted series, if present.
    pub band_fill: Option<crate::series::IndicatorBandFillSchema>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Additional fill layers in declaration order.
    pub extra_band_fills: Vec<crate::series::IndicatorBandFillSchema>,
    #[serde(default, skip_serializing_if = "parser::ObjectPlan::is_empty")]
    /// Layout of drawing pools and edit commands for the host.
    pub object_plan: parser::ObjectPlan,
    /// Horizontal levels independent of candle values.
    pub reference_lines: Vec<crate::series::IndicatorReferenceLine>,
    #[serde(default)]
    /// Whether reproducing a value may require the original history origin.
    pub requires_prefix: bool,
    #[serde(default)]
    /// Suggested replay depth, including a lower bound for recursive state.
    pub recommended_warmup_bars: usize,
    /// Nominal warm-up estimate in bars.
    pub recommended_warmup: usize,
    /// Short, non-unique identifier of the original text.
    pub formula_hash: String,
}

/// Validates a formula source string and returns extracted metadata or line/col error.
pub fn validate_formula(source: &str) -> FormulaValidationResult {
    match parser::compile_with_usage(source, &HashMap::new(), true, &[]) {
        Ok((compiled, capacity)) => FormulaValidationResult {
            requires_prefix: compiled.requires_prefix(),
            recommended_warmup_bars: compiled.recommended_warmup_bars(),
            feed_requests: compiled.feed_requests,
            alert_conditions: compiled.alert_conditions,
            mode: compiled.mode,
            header: compiled.header,
            valid: true,
            capacity: Some(capacity),
            error: None,
            params: compiled.params,
            outputs: compiled.outputs,
            band_fill: compiled.band_fill,
            extra_band_fills: compiled.extra_band_fills,
            object_plan: compiled.object_plan,
            reference_lines: compiled.reference_lines,
            recommended_warmup: compiled.recommended_warmup,
            formula_hash: compiled.source_hash,
        },
        Err(err) => FormulaValidationResult {
            feed_requests: Vec::new(),
            alert_conditions: Vec::new(),
            mode: LanguageMode::Legacy,
            header: None,
            valid: false,
            capacity: None,
            error: Some(err),
            params: Vec::new(),
            outputs: Vec::new(),
            band_fill: None,
            extra_band_fills: Vec::new(),
            object_plan: Default::default(),
            reference_lines: Vec::new(),
            requires_prefix: false,
            recommended_warmup_bars: 0,
            recommended_warmup: 0,
            formula_hash: formula_source_hash(source),
        },
    }
}

/// Format: `custom~<id>~<formula_hash>` or `custom~<id>~<formula_hash>~<k1>=<v1>~<k2>=<v2>` (sorted keys).
pub fn custom_spec_hash(formula_id: &str, formula_hash: &str, params: &[(String, f64)]) -> String {
    let mut base = format!(
        "custom~{}~{}",
        formula_id.trim().to_ascii_lowercase(),
        formula_hash.trim().to_ascii_lowercase()
    );
    if !params.is_empty() {
        let mut sorted: Vec<(&str, f64)> = params.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        sorted.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in sorted {
            base.push('~');
            base.push_str(&k.to_ascii_lowercase());
            base.push('=');
            base.push_str(&format_param_f64(v));
        }
    }
    base
}

/// Nested and lower-timeframe targets come from the linked program, so the
/// host does not have to interpret aliases, comments or imported code.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestDependencies {
    /// Sorted, deduplicated explicit symbol strings.
    pub symbols: Vec<String>,
    /// Whether resolving the requests needs a historical discovery pass.
    pub dynamic: bool,
    /// Scheduling hint only. The bound program still decides which feeds to open.
    #[serde(
        default,
        rename = "minTimeframeMs",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_timeframe_ms: Option<i64>,
}

impl CompiledFormula {
    /// Such requests inherit one symbol and can share a binding across a
    /// prepend. A selector or nested request may use a different price feed.
    pub fn has_only_static_chart_targets(&self) -> bool {
        !self.needs_bound_targets()
            && !self.needs_request_discovery()
            && self.feed_requests().is_empty()
            && self
                .request_targets()
                .all(|(t, _)| t.parent().is_none() && t.symbol.is_empty())
    }

    /// Summarize linked data dependencies, including nested targets.
    pub fn request_dependencies(&self) -> RequestDependencies {
        let mut symbols: Vec<_> = self
            .request_targets()
            .map(|(target, _)| &target.symbol)
            .filter(|symbol| !symbol.is_empty())
            .cloned()
            .collect();
        symbols.sort_unstable();
        symbols.dedup();
        let min_timeframe_ms = if self.has_only_static_chart_targets() {
            self.request_targets()
                .filter_map(|(target, _)| target.timeframe.map(|tf| tf.duration_ms()))
                .min()
        } else {
            None
        };
        RequestDependencies {
            symbols,
            dynamic: self.needs_request_discovery(),
            min_timeframe_ms,
        }
    }
}

/// IPC values retain their JSON scalar type. The formula schema selects the
/// concrete ParamValue, just as it does for a saved chart instance.
pub type ResearchParams = HashMap<String, serde_json::Value>;

/// Check one JSON override against a compiled schema without accepting numeric clipping.
pub fn validate_research_value(
    program: &CompiledFormula,
    key: &str,
    raw: &serde_json::Value,
) -> Result<ParamValue, FormulaError> {
    let field = program
        .params
        .iter()
        .find(|p| p.key == key)
        .ok_or_else(|| FormulaError::new(format!("Unknown INPUT '{key}'"), 1, 1))?;
    let value = inputs::normalize(field, Some(raw))?;
    if !raw.is_string() && !raw.is_boolean() && !raw.is_number()
        || raw
            .as_f64()
            .is_some_and(|n| !matches!(value, ParamValue::Member(_)) && value.number() != Some(n))
    {
        return Err(FormulaError::new(format!("Invalid INPUT '{key}'"), 1, 1));
    }
    Ok(value)
}

/// Unlike chart editing, a study must never silently clamp an axis or
/// reinterpret a string as a number. SERIES slots are kept in caller order.
pub fn compile_research(
    source: &str,
    raw: &ResearchParams,
    names: &[&str],
) -> Result<CompiledFormula, FormulaError> {
    if raw.len() > MAX_FORMULA_PARAMS {
        return Err(FormulaError::new("Too many INPUT overrides", 1, 1));
    }
    let schema = if names.is_empty() {
        compile_formula(source, &HashMap::new())?
    } else {
        bound::BoundFormula::compile(source, &HashMap::new(), names)?
    };
    if raw.is_empty() {
        return Ok(schema);
    }
    let mut typed = Vec::with_capacity(raw.len());
    let mut numeric = HashMap::new();
    for (key, v) in raw {
        let value = validate_research_value(&schema, key, v)?;
        if let Some(n) = value.number() {
            numeric.insert(key.clone(), n);
        }
        typed.push((key.clone(), value));
    }
    inputs::validate_size(&typed)?;
    let program = parser::compile_for_history(
        source,
        &numeric,
        &typed.into_iter().collect(),
        true,
        names,
        None,
        Default::default(),
    )?
    .0;
    if program.object_plan != schema.object_plan {
        return Err(FormulaError::new(
            "INPUT changes drawing layout. Use fixed bounds",
            1,
            1,
        ));
    }
    Ok(program)
}

/// Instantiates a ready-to-stream `FormulaStreamingIndicator` from formula source + user params.
pub fn instantiate_custom_indicator(
    formula_id: &str,
    source: &str,
    raw_params: &HashMap<String, serde_json::Value>,
) -> Result<(IndicatorSpec, FormulaStreamingIndicator), FormulaError> {
    let (spec, compiled) = prepare_custom_indicator(formula_id, source, raw_params)?;
    let engine = FormulaStreamingIndicator::new(spec.clone(), compiled)?;
    Ok((spec, engine))
}

/// Resolve saved parameters without opening a feed or guessing a chart clock.
/// A host with REQUEST expressions binds its source data before instantiation.
pub fn prepare_custom_indicator(
    formula_id: &str,
    source: &str,
    raw_params: &HashMap<String, serde_json::Value>,
) -> Result<(IndicatorSpec, Arc<CompiledFormula>), FormulaError> {
    prepare_with_validation(formula_id, source, raw_params, |_| Ok(()))
}

// Validate strict SDK overrides against the same schema used to specialize
// the program. Saved host inputs retain their existing normalization rules.
pub(crate) fn prepare_with_validation<E: From<FormulaError>>(
    formula_id: &str,
    source: &str,
    raw_params: &ResearchParams,
    validate: impl FnOnce(&CompiledFormula) -> Result<(), E>,
) -> Result<(IndicatorSpec, Arc<CompiledFormula>), E> {
    let schema = cache::schema(source)?;
    validate(&schema)?;
    let (compiled, canonical_params) = cache::resolve(source, raw_params, schema)?;
    let spec = IndicatorSpec::Custom {
        formula_id: formula_id.to_string(),
        formula_hash: compiled.source_hash.clone(),
        params: canonical_params.legacy,
        typed_params: canonical_params.typed,
        warmup_bars: compiled.recommended_warmup_bars(),
    };
    Ok((spec, compiled))
}
