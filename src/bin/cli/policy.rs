//! A submission profile. The SDK and ordinary CLI commands do not depend on
//! these rules. Keep the profile version in every auditable result.
use super::{sha256, Failure, Result};
use locus_formula::{
    formula::{
        parser::{self, TokenKind as K},
        LanguageMode,
    },
    series::IndicatorPlotType as Plot,
    Bar, CompiledFormula, FormulaStreamingIndicator, IndicatorSpec, StreamingIndicator,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

pub(super) const VERSION: &str = "hub-series-v1.0";
pub(super) const MAX_BYTES: usize = 32 * 1024;
pub(super) const FIXTURE: &str = "wave-v1";

// The fixture defines integer-cent prices. Freeze the index on the plateau
// and resume the curve on the next minute. The first open equals its close.
pub(super) fn wave() -> Vec<Bar> {
    let mut previous = None;
    (0_i64..256)
        .map(|minute| {
            let idle = (64..96).contains(&minute);
            let step = if idle { 63 } else { minute };
            let turn = |span: i64| (span - step % (span * 2)).abs();
            let price = 9961 + step * 2 + turn(9) * 15 + turn(31) * 22 + (step * 113) % 79;
            let open = previous.replace(price).unwrap_or(price);
            let top = if idle { 0 } else { 10 + (minute * 13) % 43 };
            let bottom = if idle { 0 } else { 10 + (minute * 19) % 41 };
            let size = match (idle, minute % 23) {
                (true, _) => 0,
                (false, 0) => 4,
                _ => 1,
            };
            Bar {
                time: 1_704_067_200_000 + 60_000 * minute,
                open: open as f64 / 100.0,
                high: (open.max(price) + top) as f64 / 100.0,
                low: (open.min(price) - bottom) as f64 / 100.0,
                close: price as f64 / 100.0,
                volume: (size * (1000 + minute * 131 % 701)) as f64,
            }
        })
        .collect()
}

fn deny(message: impl ToString) -> Failure {
    Failure::new(5, "HUB_POLICY", message)
}

// Use the engine lexer so comments and strings cannot masquerade as tokens.
// These names are part of the versioned submission protocol.
const CALLS: &str = "
    ABS ATR AVEDEV AND BAND BARSLAST BARSSINCE BETWEEN CEIL CLAMP COLOR COLORIF COS
    COUNT CROSS CROSSDOWN CROSSOVER CROSSUNDER CROSSUP CUM CUMSUM DIFF DMA DRAWICON
    DRAWTEXT EMA EMA_SMA EVERY EXIST EXP EXPMA FILL FIXNAN FLOOR FLOORMOD FORCAST
    HHV HHVBARS HIGHEST HIST HISTOGRAM HLINE IF IFF IFN INDICATOR INPUT ISFINITE
    ISNA ISNAN LABEL LINREG LLV LLVBARS LN LOG LOWEST MA MAX MIN MOD MOM NOT NZ OR
    PARAM PLOT POW REF REF_LINE RMA ROC ROUND RSI SIGN SIN SLOPE SMA SQRT STD STDEV
    STDP SUM VALUEWHEN VAR WIDTH WMA WWMA";
const SCALARS: &str = "
    BAR_INDEX BARINDEX BAR_TIME BARPOS O H L C V OPEN HIGH LOW CLOSE VOLUME VOL
    OHLC4 HL2 HLC3 TYP TYPICAL TR OBV PI TRUE FALSE NA NAN DRAWNULL AND OR NOT
    CIRCLEDOT CROSSDOT DASHED DOT DOTLINE HIDDEN HISTOGRAM LINETHICK1 LINETHICK2
    LINETHICK3 LINETHICK4 LINETHICK5 NODRAW POINTDOT STICK VOLSTICK";
const HEADER: &str = "
    FORMAT INHERIT MAX_BARS_BACK OVERLAY PERCENT PRECISION PRICE SHORT_TITLE SHORTTITLE TITLE VOLUME";
const RESERVED: &str = "ELSE ENDIF ENUM FN FOR IF IMPORT METHOD MODE REPEAT SWITCH TYPE WHILE";

fn member(set: &str, key: &str) -> bool {
    set.split_ascii_whitespace().any(|item| item == key)
}

fn syntax(source: &str) -> Result<()> {
    if source.len() > MAX_BYTES || source.trim().is_empty() {
        return Err(deny("Expected 1 to 32768 bytes of source"));
    }
    if source.contains("@locus-libraries") || parser::pine::is_pine(source) {
        return Err(deny("Version 1 accepts standalone Locus series"));
    }
    let tokens = parser::tokenize(source)?;
    if tokens.len() > 2048 {
        return Err(deny("Token limit is 2048"));
    }
    let mut locals = BTreeSet::new();
    let mut header = false;
    let mut nesting = 0usize;
    let mut length = 0;
    let mut operators = 0;
    for (i, token) in tokens.iter().enumerate() {
        let violation = |reason: &str| deny(reason).at(token.span.line, token.span.col);
        let after = |offset| tokens.get(i + offset).map(|t: &parser::Token| &t.kind);
        // A continued expression still belongs to the current budget.
        if token.kind == K::Semicolon
            || token.kind == K::Newline
                && nesting == 0
                && matches!(after(1), Some(K::Ident(_)))
                && matches!(after(2), Some(K::Colon | K::ColonEq))
        {
            (length, operators, header) = (0, 0, false);
            continue;
        }
        if token.kind == K::Newline {
            continue;
        }
        length += 1;
        match &token.kind {
            K::Ident(word) if word.chars().count() <= 64 => {
                let key = word.to_ascii_uppercase();
                operators += usize::from(member("AND OR NOT", &key));
                if matches!(after(1), Some(K::LParen)) {
                    if !member(CALLS, &key) {
                        return Err(violation(&format!("Function {key} is outside Hub v1")));
                    }
                    header |= key == "INDICATOR";
                } else if length == 1 && matches!(after(1), Some(K::Colon | K::ColonEq)) {
                    if member(RESERVED, &key) {
                        return Err(violation("Reserved declaration name"));
                    }
                    locals.insert(key);
                } else if !(locals.contains(&key)
                    || member(SCALARS, &key)
                    || key.starts_with("COLOR")
                    || header && member(HEADER, &key))
                {
                    return Err(violation(&format!("Undeclared or unsupported name {key}")));
                }
            }
            K::LParen | K::LBracket => nesting += 1,
            K::RParen | K::RBracket => {
                nesting = nesting
                    .checked_sub(1)
                    .ok_or_else(|| violation("Unexpected closing delimiter"))?;
                header &= nesting != 0;
            }
            K::Str(text) if text.chars().count() <= 96 && !text.chars().any(char::is_control) => {}
            K::Number(number, _) if number.abs() <= 1e12 => {}
            K::Dot if header => {}
            K::HexColor(_) | K::Eof | K::Comma | K::ColonEq => {}
            K::Eq
            | K::EqEq
            | K::BangEq
            | K::AndAnd
            | K::OrOr
            | K::Bang
            | K::Caret
            | K::Lt
            | K::Gt
            | K::Le
            | K::Ge
            | K::Question
            | K::Colon
            | K::Plus
            | K::Minus
            | K::Star
            | K::Slash
            | K::Percent => operators += 1,
            _ => return Err(violation("Unsupported token or oversized literal")),
        }
        if nesting > 12 || length > 128 || operators > 24 {
            return Err(violation(
                "Use at most 12 levels, 128 tokens and 24 operators per statement",
            ));
        }
    }
    Ok(())
}

type Columns = BTreeMap<String, Vec<Option<f64>>>;

struct Profile {
    code: Arc<CompiledFormula>,
    usage: Value,
}

impl Profile {
    fn compile(source: &str, inputs: &HashMap<String, f64>) -> Result<Self> {
        let (code, cost) = parser::compile_with_usage(source, inputs, true, &[])?;
        if code.mode != LanguageMode::Legacy
            || !code.feed_requests().is_empty()
            || code.needs_request_discovery()
            || !code.has_only_static_chart_targets()
            || code.request_targets().next().is_some()
            || !code.object_plan.is_empty()
            || code.emits_events()
            || !code.alert_conditions.is_empty()
            || code.uses_observed_time()
            || code.chart_context().is_some()
            || code.header.as_ref().is_some_and(|h| {
                h.timeframe.is_some()
                    || h.dynamic_requests.is_some()
                    || h.max_bars_back.is_some_and(|n| n > 2_000)
            })
        {
            return Err(deny(
                "The profile requires local numerical series without external context or objects",
            ));
        }
        let state = code.streaming_budget_bytes();
        let usage = json!({"operations":cost.operations, "stateBytes":state, "warmup":code.recommended_warmup,
            "outputs":code.outputs.len(), "inputs":code.params.len(), "guides":code.reference_lines.len(),
            "collectionBytes":cost.collection_bytes});
        if cost.operations > 512
            || state > 8 * 1024 * 1024
            || code.recommended_warmup > 2000
            || !(1..=16).contains(&code.outputs.len())
            || code.params.len() > 16
            || code.reference_lines.len() > 16
            || cost.collection_bytes > 0
        {
            return Err(deny("The compiled profile exceeds a Hub v1 limit")
                .evidence(json!({"usage":usage})));
        }
        if code
            .outputs
            .iter()
            .all(|o| matches!(o.plot_type, Plot::Hidden))
        {
            return Err(deny("Make at least one output visible"));
        }
        Ok(Self {
            code: Arc::new(code),
            usage,
        })
    }

    fn stream(&self) -> Result<FormulaStreamingIndicator> {
        let spec = IndicatorSpec::Custom {
            formula_id: "review".into(),
            formula_hash: self.code.source_hash.clone(),
            params: vec![],
            typed_params: vec![],
            warmup_bars: self.code.recommended_warmup_bars(),
        };
        Ok(FormulaStreamingIndicator::new(spec, self.code.clone())?)
    }

    fn evaluate(&self, bars: &[Bar]) -> Result<Columns> {
        let mut session = self.stream()?;
        let mut columns = vec![Vec::new(); self.code.outputs.len()];
        for (i, bar) in bars.iter().enumerate() {
            let point = session.commit_bar(bar);
            if let Some(err) = point.formula_error() {
                return Err(deny(err).at(err.error.line, err.error.column));
            }
            if point.as_slice().len() != columns.len() {
                return Err(deny("Output width changed during replay"));
            }
            for (j, (value, series)) in point.as_slice().iter().zip(&mut columns).enumerate() {
                if point.text_at(j).is_some() || value.abs() > 1e12 {
                    return Err(deny(format!(
                        "Expected numeric magnitude <= 1e12 on {} at bar {i}",
                        self.code.outputs[j].key
                    )));
                }
                series.push(value.is_finite().then_some(*value));
            }
        }
        if session.diagnostics() != Default::default() {
            return Err(deny("A runtime resource budget was exhausted"));
        }
        Ok(self.code.output_keys().into_iter().zip(columns).collect())
    }

    // The registry checks every declared slot, including non-operand plots.
    // Its absolute tolerance and required prefixes differ from general verify.
    fn replay_evidence(&self, bars: &[Bar], expected: &Columns) -> Result<Value> {
        let check = |phase: &str, i: usize, point: &locus_formula::IndicatorPoint| -> Result<()> {
            if let Some(err) = point.formula_error() {
                return Err(deny(err).at(err.error.line, err.error.column));
            }
            if point.time != bars[i].time || point.as_slice().len() != self.code.outputs.len() {
                return Err(deny(format!("Unexpected {phase} row at bar {i}")));
            }
            for (slot, output) in self.code.outputs.iter().enumerate() {
                let value = point.as_slice()[slot];
                let target = expected[&output.key][i];
                let matches = match target {
                    Some(x) => (x - value).abs() <= 1e-9,
                    None => value.is_nan(),
                };
                if !matches || point.text_at(slot).is_some() {
                    return Err(
                        deny(format!("{phase} differs at bar {i} on {}", output.key))
                            .evidence(json!({"phase":phase,"bar":i,"time":point.time,
                            "output":output.key,"expected":target,"actual":value})),
                    );
                }
            }
            Ok(())
        };
        let mut prefixes = Vec::new();
        for length in [64, 96, 128, 255] {
            let sample = bars
                .get(..length)
                .ok_or_else(|| deny("Incomplete fixture"))?;
            let mut stream = self.stream()?;
            let rows = stream.init(sample);
            if rows.len() != length || stream.diagnostics() != Default::default() {
                return Err(deny(format!("Incomplete snapshot of {length} bars")));
            }
            for (index, point) in rows.iter().enumerate() {
                check("prefix", index, point)?;
            }
            prefixes.push(rows.len());
        }
        let mut stream = self.stream()?;
        let mut confirmed = 0;
        for (i, bar) in bars.iter().enumerate() {
            // The opening observation need not equal the eventual close.
            let opening = Bar {
                high: bar.open,
                low: bar.open,
                close: bar.open,
                volume: 0.,
                ..*bar
            };
            if let Some(err) = stream.update_live(&opening).formula_error() {
                return Err(deny(err).at(err.error.line, err.error.column));
            }
            check("final preview", i, &stream.update_live(bar))?;
            check("confirmed close", i, &stream.confirm_update(bar))?;
            confirmed += 1;
        }
        if confirmed != 256 || stream.diagnostics() != Default::default() {
            return Err(deny("Incomplete live fixture replay"));
        }
        Ok(json!({"prefixes":prefixes, "confirmedBars":confirmed}))
    }
}

pub(super) fn inspect(source: &str) -> Result<Value> {
    inspect_inner(source, false)
}

pub(super) fn review(source: &str) -> Result<Value> {
    inspect_inner(source, true)
}

fn inspect_inner(source: &str, review: bool) -> Result<Value> {
    syntax(source)?;
    let profile = Profile::compile(source, &HashMap::new())?;
    let code = &profile.code;
    let mut params = vec![];
    let mut minimum = HashMap::new();
    let mut maximum = HashMap::new();
    for p in &code.params {
        if matches!(p.key.as_str(), "__proto__" | "constructor" | "prototype") {
            return Err(deny("Reserved parameter key"));
        }
        let problem = || {
            deny(format!(
                "INPUT '{}' needs numeric min, max, positive step and a bounded numeric default",
                p.key
            ))
        };
        let lo = p.min.ok_or_else(problem)?;
        let hi = p.max.ok_or_else(problem)?;
        let default = p.default_value.as_f64().ok_or_else(problem)?;
        if p.input.is_some()
            || !p.step.is_some_and(|s| s.is_finite() && s > 0.0)
            || !(lo..=hi).contains(&default)
            || lo < -1e6
            || hi > 1e6
        {
            return Err(problem());
        }
        minimum.insert(p.key.clone(), lo);
        maximum.insert(p.key.clone(), hi);
        params.push(json!({"key":p.key,"defaultValue":default}));
    }
    let bars = wave();
    let mut profiles = json!({"default":profile.usage});
    if !params.is_empty() {
        for (name, inputs) in [("min", minimum), ("max", maximum)] {
            let variant = Profile::compile(source, &inputs)
                .and_then(|v| {
                    v.evaluate(&bars)?;
                    Ok(v)
                })
                .map_err(|mut e| {
                    e.diagnostic["profile"] = json!(name);
                    e
                })?;
            profiles[name] = variant.usage;
        }
    }
    let series = profile.evaluate(&bars)?;
    if series != profile.evaluate(&bars)? {
        return Err(deny(
            "Independent default sessions produced different results",
        ));
    }
    let mut visible = false;
    let mut first = BTreeMap::new();
    let mut outputs = vec![];
    let mut checks = vec![];
    for o in &code.outputs {
        if matches!(o.key.as_str(), "__proto__" | "constructor" | "prototype") {
            return Err(deny("Reserved output key"));
        }
        let values = &series[&o.key];
        let first_valid = values.iter().position(Option::is_some);
        first.insert(&o.key, first_valid);
        if let Some(start) = first_valid {
            visible |= !matches!(o.plot_type, Plot::Hidden);
            // Candidate observations for the author to verify independently.
            for i in BTreeSet::from([start, 63, 95, 96, 127, 255]) {
                if let Some(value) = values[i] {
                    checks.push(json!({"output":o.key,"bar":i,"value":value,"tolerance":1e-6}));
                }
            }
        } else if !matches!(
            o.plot_type,
            Plot::Dot | Plot::MarkerAbove | Plot::MarkerBelow
        ) {
            return Err(deny(format!("No finite sample for {} in 256 bars", o.key)));
        }
        outputs.push(
            json!({"key":o.key,"plotType":o.plot_type,"defaultColor":o.default_color,
            "lineWidth":(f64::from(o.line_width)*1000.0).round()/1000.0}),
        );
    }
    if !visible {
        return Err(deny("No finite visible series on the fixture"));
    }
    let mut result = json!({
        "policy":VERSION,"fixture":FIXTURE,"sourceSha256":sha256(source.as_bytes()),
        "params":params, "outputs":outputs, "metadata":{"header":code.header},
        "series":series,"bars":bars,"firstFinite":first,"profiles":profiles,"usage":profile.usage,
        "tests":{"fixture":FIXTURE,"checks":checks}, "reproduced":true
    });
    if review {
        result["replay"] = profile.replay_evidence(&bars, &series)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_replay_rejects_wrong_gaps_and_the_last_live_row() {
        let p = Profile::compile("Lag:REF(C,2);", &HashMap::new())
            .ok()
            .unwrap();
        let data = wave();
        let original = p.evaluate(&data).ok().unwrap();
        let mut expected = original.clone();
        expected.get_mut("lag").unwrap()[0] = Some(0.);
        let err = p.replay_evidence(&data, &expected).unwrap_err();
        assert_eq!(err.report.unwrap()["phase"], "prefix");
        let mut expected = original;
        expected.get_mut("lag").unwrap()[255] = None;
        let err = p.replay_evidence(&data, &expected).unwrap_err();
        assert_eq!(err.report.unwrap()["phase"], "final preview");
    }
}
