//! Reproducible replay experiments on a bounded input sample. Evidence about
//! this path cannot certify all inputs or an external data vendor's timing.
use crate::{
    formula::{
        parser::{self, TokenKind as K},
        request::{Bucket, Source},
    },
    Bar, Engine, EngineError, FormulaError, FormulaStreamingIndicator, Inputs, Program, Row,
    SessionKind, SymbolId, Timeframe,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
type Result<T> = std::result::Result<T, EngineError>;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum cells in one result matrix.
pub const MAX_CELLS: usize = 1_000_000;
/// Admission limit on planned root instruction credits.
pub const MAX_WORK: usize = 100_000_000;
/// Maximum closed bars in a verification sample.
pub const MAX_VERIFICATION_BARS: usize = 4096;
const MINUTE: i64 = 60_000;
const EPS: f64 = 1e-10;

/// Replay paths to exercise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Experiment {
    /// Return one batch of closed rows without comparisons.
    Run,
    /// Exercise closed histories, revisions, direct closes, prefixes and resets.
    Verify,
    /// Also isolate repeated previews using a third independent stream.
    CheckRepaint,
}

fn unbound(reason: impl ToString) -> EngineError {
    EngineError::HostRequired(FormulaError::new(reason.to_string(), 1, 1))
}

fn instance(program: &Program, clock: bool) -> Result<Engine> {
    let p = program.compiled();
    if p.chart_context().is_some()
        || p.needs_request_discovery()
        || !p.feed_requests().is_empty()
        || p.uses_observed_time()
    {
        return Err(unbound("Supply chart display, dynamic targets, receipt times or external feeds in the Rust host"));
    }
    if !clock {
        if p.request_targets().next().is_some() {
            return Err(unbound(
                "Use --clock utc-1m only with continuous one-minute chart data",
            ));
        }
        return program.engine();
    }
    let chart: SymbolId = "CRYPTO:DEMO:LOCAL".parse().map_err(unbound)?;
    let (spec, code) = program.parts();
    let kernel = FormulaStreamingIndicator::with_chart_session(
        spec,
        code,
        Some((&chart, Timeframe::M1)),
        Some(SessionKind::Continuous),
        &|target| {
            let width = target.timeframe.unwrap_or(Timeframe::M1).duration_ms();
            if target.parent().is_some()
                || target.symbol_for(&chart)? != chart
                || target.is_currency_rate()
                || target.adjustment.is_some()
                || target.hours.is_some()
                || width % MINUTE != 0
                || !(MINUTE..=86_400_000).contains(&width)
                || 86_400_000 % width != 0
            {
                return Err(
                    "The utc-1m profile needs a local fixed interval dividing one UTC day".into(),
                );
            }
            Ok(Source::chart(Timeframe::M1, move |t| {
                let start = t - t.rem_euclid(width);
                Some(Bucket {
                    start,
                    end: start + width,
                    close: t + MINUTE,
                    next: t + MINUTE,
                })
            }))
        },
    )
    .map_err(EngineError::HostRequired)?;
    Engine::from_kernel(kernel)
}

// Source hints are deliberately separate from observed differences. Only
// claim a negative literal when both the operator and a number are present.
/// Lexical review hints only. These cannot establish future data access.
pub fn hints(source: &str) -> Vec<Value> {
    let Ok(tokens) = parser::tokenize(source) else {
        return vec![json!({"code":"SCAN_INCOMPLETE"})];
    };
    let mut notes = BTreeMap::new();
    let mut depth = 0usize;
    let mut ref_depths = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        let mut note = |reason: &str| {
            notes
                .entry(reason.to_owned())
                .or_insert_with(|| json!({"code":reason,"line":t.span.line,"column":t.span.col}));
        };
        let kind = |pos| tokens.get(pos).map(|v: &parser::Token| &v.kind);
        match &t.kind {
            K::LParen => {
                depth += 1;
                if i > 0 && matches!(kind(i-1),Some(K::Ident(s)) if s.eq_ignore_ascii_case("ref")) {
                    ref_depths.push(depth);
                }
            }
            K::RParen => {
                if ref_depths.last() == Some(&depth) {
                    ref_depths.pop();
                }
                depth = depth.saturating_sub(1);
            }
            K::LBracket | K::Comma
                if (matches!(t.kind, K::LBracket) || ref_depths.last() == Some(&depth))
                    && matches!(kind(i + 1), Some(K::Minus))
                    && matches!(kind(i+2),Some(K::Number(x,_)) if *x>0.0) =>
            {
                note("NEGATIVE_HISTORY_LITERAL")
            }
            K::Ident(s) if s.eq_ignore_ascii_case("lookahead_on") => note("LOOKAHEAD_OPTION"),
            K::Ident(s) if s.eq_ignore_ascii_case("varip") => note("INTRABAR_STATE"),
            K::Ident(s) if s.eq_ignore_ascii_case("barstate") => note("BAR_PHASE"),
            K::Ident(s)
                if s.eq_ignore_ascii_case("last_bar_index")
                    || s.eq_ignore_ascii_case("last_bar_time") =>
            {
                note("CHART_END")
            }
            _ => {}
        }
    }
    notes.into_values().collect()
}

/// Missingness must match. Finite pairs use a combined absolute and relative tolerance.
pub fn same(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => (x - y).abs() <= EPS + EPS * x.abs().max(y.abs()),
        (None, None) => true,
        _ => false,
    }
}

#[derive(Default)]
struct Differences {
    counts: BTreeMap<&'static str, usize>,
    examples: BTreeMap<&'static str, Value>,
    comparisons: BTreeMap<&'static str, usize>,
    finite_pairs: BTreeMap<&'static str, usize>,
}

impl Differences {
    fn record(&mut self, kind: &'static str, evidence: Value) {
        *self.counts.entry(kind).or_default() += 1;
        self.examples.entry(kind).or_insert(evidence);
    }

    fn compare(&mut self, kind: &'static str, bar: usize, expected: &Row, actual: &Row) {
        if expected.time != actual.time || expected.values.len() != actual.values.len() {
            self.record(
                kind,
                json!({"bar":bar,"time":actual.time,"expected":expected,"actual":actual}),
            );
            return;
        }
        *self.comparisons.entry(kind).or_default() += expected.values.len();
        let mut finite = 0;
        for (slot, (&x, &y)) in expected.values.iter().zip(&actual.values).enumerate() {
            finite += usize::from(x.is_some() && y.is_some());
            if !same(x, y) {
                *self.counts.entry(kind).or_default() += 1;
                self.examples
                    .entry(kind)
                    .or_insert_with(|| cell(bar, actual.time, slot, x, y));
            }
        }
        *self.finite_pairs.entry(kind).or_default() += finite;
    }

    fn data(mut self, columns: &[Value]) -> Value {
        for (kind, item) in &mut self.examples {
            if let Some(slot) = item["columnIndex"].as_u64() {
                item["output"] = columns[slot as usize]["key"].clone();
            }
            let (before, after) = match *kind {
                "previewChanged" | "repeatedPreview" => (false, false),
                "previewToCommit" => (false, true),
                _ => (true, true),
            };
            item["expectedConfirmed"] = json!(before);
            item["actualConfirmed"] = json!(after);
        }
        json!({"counts":self.counts,"first":self.examples,"comparedCells":self.comparisons,
               "finitePairs":self.finite_pairs})
    }
}

fn cell(bar: usize, time: i64, slot: usize, expected: Option<f64>, actual: Option<f64>) -> Value {
    let mut item = json!({"bar":bar,"time":time,"columnIndex":slot,"expected":expected,"actual":actual,
        "absoluteError":null,"relativeError":null});
    if let (Some(x), Some(y)) = (expected, actual) {
        let scale = x.abs().max(y.abs());
        item["absoluteError"] = json!((x - y).abs());
        if scale > 0. {
            item["relativeError"] = json!(if (x - y).is_finite() {
                (x - y).abs() / scale
            } else {
                (x / scale - y / scale).abs()
            });
        }
    }
    item
}

/// SHA-256 of little-endian i64 timestamps and five little-endian f64 OHLCV
/// values in row order. CSV and JSON can represent the same parsed sample.
pub fn sample_sha256(bars: &[Bar]) -> String {
    let mut hash = Sha256::new();
    for b in bars {
        hash.update(b.time.to_le_bytes());
        for value in [b.open, b.high, b.low, b.close, b.volume] {
            hash.update(value.to_le_bytes());
        }
    }
    format!("{:x}", hash.finalize())
}

// Report what was observed separately from hypotheses about the cause.
// Flags on a script may explain a difference without establishing causality.
fn classify(
    issues: &Differences,
    program: &Program,
    hints: &[Value],
    probes: &[Value],
    columns: &[Value],
) -> Vec<&'static str> {
    let mut labels = Vec::new();
    let diff = |name: &str| issues.counts.contains_key(name);
    let hint = |name: &str| hints.iter().any(|item| item["code"] == name);
    if diff("changedBeforeCorrection") {
        labels.push("past_changed_on_later_edit");
    }
    if diff("clockPublication") {
        labels.push("confirmed_clock_difference");
    }
    if diff("duplicateAccepted") {
        labels.push("duplicate_accepted");
    }
    if diff("resetVsHistory") {
        labels.push("reset_difference");
    }
    if diff("repeatedPreview") || diff("previewThenCloseVsDirect") || diff("repeatedPreviewClose") {
        labels.push(if hint("INTRABAR_STATE") {
            "tick_sensitive"
        } else {
            "state_review"
        });
    }
    if diff("prefixVsFull") {
        labels.push(if hint("BAR_PHASE") {
            "phase_sensitive_prefix"
        } else {
            "prefix_review"
        });
    }
    if diff("closeVsHistory") || diff("previewThenCloseVsHistory") {
        labels.push(
            if program.compiled().live_request_targets().next().is_some() {
                "developing_delivery_difference"
            } else if hint("BAR_PHASE") {
                "phase_sensitive_reload"
            } else if hint("INTRABAR_STATE") {
                "tick_sensitive_reload"
            } else {
                "reload_review"
            },
        );
    }
    if columns
        .iter()
        .any(|item| item["plotOffset"].as_i64().is_some_and(|offset| offset < 0))
    {
        labels.push("drawn_in_past");
    }
    if columns.iter().any(|item| item["firstFinite"].is_null()) {
        labels.push("untested_output");
    }
    if probes.iter().any(|probe| probe["completed"] == 0) {
        labels.push("no_complete_bucket");
    }
    labels
}

// Compare a separate confirmed-close probe against a clock calculated from
// the actual primary bars. This tests publication timing, not arbitrary child math.
fn confirm_clock(minutes: i64, bars: &[Bar], issues: &mut Differences) -> Result<Value> {
    let width = minutes * MINUTE;
    let duration = if minutes == 1_440 {
        "1d".to_owned()
    } else {
        format!("{minutes}m")
    };
    let code = format!(r#"Probe: REQUEST("", "{duration}", C);"#);
    let probe = Program::compile(&code, &Inputs::new())?;
    let mut stream = instance(&probe, true)?;
    let rows = stream.history(bars, true)?;
    check_health(&stream)?;
    let mut previous = None;
    let mut start = None;
    let mut boundaries = 0;
    let mut checked = 0;
    for (i, (bar, row)) in bars.iter().zip(rows).enumerate() {
        let boundary = (bar.time + MINUTE).rem_euclid(width) == 0;
        if bar.time.rem_euclid(width) == 0 {
            start.get_or_insert(i);
        }
        if start.is_none() {
            continue;
        }
        if boundary {
            previous = Some(bar.close);
            boundaries += 1;
        }
        checked += 1;
        if !same(previous, row.values[0]) {
            let mut item = cell(i, bar.time, 0, previous, row.values[0]);
            item.as_object_mut().unwrap().remove("columnIndex");
            item["output"] = json!("confirmed-close probe");
            item["minutes"] = json!(minutes);
            item["boundary"] = json!(boundary);
            issues.record("clockPublication", item);
        }
    }
    Ok(
        json!({"minutes":minutes,"fromBar":start,"checkedBars":checked,
        "completed":boundaries,"probe":code}),
    )
}

fn row(value: Option<Row>) -> Result<Row> {
    value.ok_or(EngineError::EventLost)
}

fn check_health(engine: &Engine) -> Result<()> {
    if engine.health().diagnostics != Default::default() {
        Err(EngineError::Budget(
            "Runtime reported a rollback or dropped data",
        ))
    } else {
        Ok(())
    }
}

fn checkpoints(n: usize) -> BTreeSet<usize> {
    if n <= 32 {
        return (1..n).collect();
    }
    [
        1,
        2,
        4,
        5,
        6,
        9,
        10,
        11,
        63,
        64,
        65,
        95,
        96,
        97,
        n / 4,
        n / 2,
        3 * n / 4,
        n - 1,
    ]
    .into_iter()
    .filter(|k| *k < n)
    .collect()
}

/// Verify a single closed series using fresh streams. The supplied program and
/// any live stream created from it remain untouched. Inspect the report verdict.
pub fn verify_sample(program: &Program, bars: &[Bar]) -> Result<Value> {
    evaluate(program, bars, Experiment::Verify, false)
}

/// Execute a bounded experiment. Select `utc_minutes` only for complete,
/// continuous, minute-aligned synthetic input. It binds a local chart and
/// integral intraday buckets. This is not an exchange calendar.
/// Differences are evidence in the report. Execution errors return `Err`.
pub fn evaluate(
    program: &Program,
    bars: &[Bar],
    experiment: Experiment,
    utc_minutes: bool,
) -> Result<Value> {
    if bars.is_empty() {
        return Err(EngineError::EmptySample);
    }
    let action = match experiment {
        Experiment::Run => "run",
        Experiment::Verify => "verify",
        Experiment::CheckRepaint => "check-repaint",
    };
    let clock = utc_minutes;
    let (source, params) = program.provenance.as_ref();
    if clock
        && (bars[0].time.rem_euclid(MINUTE) != 0
            || bars
                .windows(2)
                .any(|pair| pair[1].time.checked_sub(pair[0].time) != Some(MINUTE)))
    {
        return Err(EngineError::ClockGrid);
    }
    let verify = experiment != Experiment::Run;
    let n = bars.len();
    let p = program.compiled();
    if (verify && n > MAX_VERIFICATION_BARS) || n.saturating_mul(p.outputs.len()) > MAX_CELLS {
        return Err(EngineError::Budget("Reduce the number of bars or outputs"));
    }
    let lengths = if verify {
        checkpoints(n)
    } else {
        BTreeSet::new()
    };
    // The supplemental origin experiment uses only remaining credits. Skipping
    // it must never invalidate an existing same-origin verification.
    let steps = n.saturating_mul(match experiment {
        Experiment::CheckRepaint => 13,
        Experiment::Verify => 10,
        Experiment::Run => 1,
    }) + lengths.iter().sum::<usize>();
    if steps.saturating_mul(p.instruction_count().max(1)) > MAX_WORK {
        return Err(EngineError::Budget(
            "Reduce the number of bars, outputs or operations",
        ));
    }
    let mut engine = instance(program, clock)?;
    let baseline = engine.history(bars, true)?;
    check_health(&engine)?;
    let usage = json!({"stateBytes":p.streaming_tree_bytes(),"historyWork":engine.work_used(),"health":engine.health()});
    let model = if clock { "utc-1m" } else { "single-stream" };
    if !verify {
        return Ok(json!({"clock":model,"outputs":engine.outputs(),"rows":baseline,"usage":usage}));
    }
    let mut issues = Differences::default();
    let mut observations = Differences::default();
    let mut direct = instance(program, clock)?;
    // Isolate a repeated tick from the effect of supplying previews at all.
    let mut once = (experiment == Experiment::CheckRepaint)
        .then(|| instance(program, clock))
        .transpose()?;
    let mut last_close = None;
    engine.reset();
    for (i, (input, expected)) in bars.iter().zip(&baseline).enumerate() {
        let closed = row(direct.close(input)?)?;
        issues.compare("closeVsHistory", i, expected, &closed);
        let opening = Bar {
            high: input.open,
            low: input.open,
            close: input.open,
            volume: 0.0,
            ..*input
        };
        let a = row(engine.update(&opening)?)?;
        let b = row(engine.update(input)?)?;
        let repeated = row(engine.update(input)?)?;
        observations.compare("previewChanged", i, &a, &b);
        issues.compare("repeatedPreview", i, &b, &repeated);
        let confirmed = row(engine.close(input)?)?;
        if let Some(single) = &mut once {
            row(single.update(&opening)?)?;
            row(single.update(input)?)?;
            let control = row(single.close(input)?)?;
            issues.compare("repeatedPreviewClose", i, &control, &confirmed);
        }
        issues.compare("previewThenCloseVsHistory", i, expected, &confirmed);
        issues.compare("previewThenCloseVsDirect", i, &closed, &confirmed);
        observations.compare("previewToCommit", i, &b, &confirmed);
        last_close = Some(confirmed);
        let stale_close = engine.close(input)?.is_some();
        let stale_update = engine.update(input)?.is_some();
        if stale_close || stale_update {
            issues.record(
                "duplicateAccepted",
                json!({"bar":i,"time":input.time,"close":stale_close,"update":stale_update}),
            );
        }
    }
    check_health(&engine)?;
    check_health(&direct)?;
    drop(direct);
    if let Some(single) = once {
        check_health(&single)?;
    }
    for length in &lengths {
        let prefix = engine.history(&bars[..*length], true)?;
        check_health(&engine)?;
        for (i, actual) in prefix.iter().enumerate() {
            let first = !issues.examples.contains_key("prefixVsFull");
            issues.compare("prefixVsFull", i, &baseline[i], actual);
            if first {
                if let Some(item) = issues.examples.get_mut("prefixVsFull") {
                    item["prefixLength"] = json!(length);
                }
            }
        }
    }
    // Mutate a single historical candle within its original range. Downstream
    // changes are valid for revised input. Values before it deserve inspection.
    let pivot = n / 2;
    let mut edited = bars.to_vec();
    let original = edited[pivot];
    let c = &mut edited[pivot];
    c.close = if c.close != c.open { c.open } else { c.low };
    c.volume = if c.volume > 0.0 { c.volume / 2.0 } else { 1.0 };
    let corrected = engine.history(&edited, true)?;
    check_health(&engine)?;
    for (i, (before, after)) in baseline.iter().zip(corrected).enumerate() {
        if i < pivot {
            issues.compare("changedBeforeCorrection", i, before, &after);
        } else {
            observations.compare("correctionResponse", i, before, &after);
        }
    }
    engine.reset();
    let replay = engine.history(bars, true)?;
    check_health(&engine)?;
    for (i, (expected, actual)) in baseline.iter().zip(replay).enumerate() {
        issues.compare("resetVsHistory", i, expected, &actual);
    }
    let mut probes = vec![];
    for duration in p
        .request_targets()
        .filter_map(|(t, _)| t.timeframe)
        .map(|tf| tf.duration_ms() / MINUTE)
        .filter(|m| *m > 1)
        .collect::<BTreeSet<_>>()
    {
        probes.push(confirm_clock(duration, bars, &mut issues)?);
    }
    let mut any = false;
    let mut columns = vec![];
    for (slot, output) in engine.outputs().iter().enumerate() {
        let mut finite = 0;
        let mut first = None;
        let mut peak: f64 = 0.0;
        for (i, r) in baseline.iter().enumerate() {
            if let Some(x) = r.values[slot] {
                first.get_or_insert(i);
                finite += 1;
                peak = peak.max(x.abs());
            }
        }
        any |= finite > 0;
        columns.push(json!({"key":output.key,"firstFinite":first,"missing":n-finite,
            "maxAbs":first.map(|_|peak),"plotOffset":output.plot_style.as_ref().and_then(|style|style.offset)}));
    }
    let flags = hints(source);
    let findings = classify(&issues, program, &flags, &probes, &columns);
    let mut tests = vec![
        "closeVsHistory",
        "previewThenCloseVsHistory",
        "previewThenCloseVsDirect",
        "repeatedPreview",
        "duplicateAccepted",
        "prefixVsFull",
        "changedBeforeCorrection",
        "resetVsHistory",
    ];
    if experiment == Experiment::CheckRepaint {
        tests.push("repeatedPreviewClose");
    }
    let live = p.live_request_targets().count();
    // A missing historical value and a finite replay value are a measured
    // difference even when no pair of finite numbers can be compared.
    let (status, verdict, reason) = if !issues.counts.is_empty() {
        let only_delivery = live > 0
            && issues
                .counts
                .keys()
                .all(|&k| matches!(k, "closeVsHistory" | "previewThenCloseVsHistory"));
        if only_delivery {
            ("differences", "WARNING", "Confirmed chart bars differ from reload while a requested series is developing. Review the delivery choice. The sample does not establish a leak or an engine fault.")
        } else {
            ("differences", "FAIL", "At least one tested equality failed. Check the first difference and script state before assigning a cause.")
        }
    } else if !any {
        (
            "inconclusive",
            "INCONCLUSIVE",
            "No output has a finite historical sample.",
        )
    } else if !findings.is_empty() {
        ("sample_agrees", "WARNING", "Observed paths agree within tolerance. See findings for coverage or presentation limits.")
    } else {
        (
            "sample_agrees",
            "PASS",
            "Numeric paths agree on this sample within tolerance.",
        )
    };
    let remaining = MAX_WORK.saturating_sub(steps.saturating_mul(p.instruction_count().max(1)));
    let warmup = shifted_origin(program, &mut engine, bars, &baseline, remaining);
    let mut evidence = json!({
        "schema":1,"engineVersion":env!("CARGO_PKG_VERSION"),"verdict":verdict,"reason":reason,
        "status":status, "analysis":action,"fixture":"input","clock":model,"bars":n,"params":params,
        "sourceSha256":format!("{:x}", Sha256::digest(source.as_bytes())),"usage":usage,"columns":columns,
        "sampleSha256":sample_sha256(bars),"firstTime":bars[0].time,"lastTime":bars[n-1].time,
        "lastHistory":baseline.last(),"lastClose":last_close,"tests":tests,
        "prefixLengths":lengths,"warmupSensitivity":warmup,"correction":{"bar":pivot,"before":original,"after":edited[pivot]},
        "liveTargets":live, "confirmedClockProbes":probes,
        "hints":flags, "findings":findings, "observations":observations.data(&columns), "differences":issues.data(&columns),
        "tolerance":{"absolute":EPS,"relative":EPS},
        "scope":"Numeric rows in these replay paths only. Inspect live delivery, tick state and plot placement separately."
    });
    evidence["phaseScope"]=json!("Confirmed flags refer to the primary bar. A requested series can still be developing at its close.");
    evidence["coverage"] = json!({"historyBars":n,"directCloses":n,"previewUpdates":3*n,"previewCloses":n,
        "duplicateAttempts":2*n,"prefixBars":lengths.iter().sum::<usize>(),"resetBars":n,
        "controlCloses":if experiment==Experiment::CheckRepaint{n}else{0}});
    Ok(evidence)
}

// Moving the start changes the available state. Differences here are descriptive
// and cannot alone disprove prefix consistency, even on finite overlapping rows.
fn shifted_origin(
    program: &Program,
    engine: &mut Engine,
    bars: &[Bar],
    baseline: &[Row],
    remaining: usize,
) -> Value {
    let start = bars.len() / 2;
    let tail = &bars[start..];
    if start == 0 {
        return json!({"status":"INCONCLUSIVE","reason":"Two distinct starts require at least two bars."});
    }
    if tail
        .len()
        .saturating_mul(program.compiled().instruction_count().max(1))
        > remaining
    {
        return json!({"status":"INCONCLUSIVE","reason":"Insufficient remaining instruction credits."});
    }
    let shifted = match engine.history(tail, true) {
        Ok(rows) if check_health(engine).is_ok() => rows,
        Ok(_) => {
            return json!({"status":"INCONCLUSIVE","startBar":start,"reason":"Runtime health changed at the new origin."})
        }
        Err(e) => return json!({"status":"INCONCLUSIVE","startBar":start,"reason":e.to_string()}),
    };
    let p = program.compiled();
    let mut cols = vec![];
    let mut differences = 0;
    let mut common = 0;
    let histories = p
        .outputs
        .iter()
        .zip(&p.output_history)
        .filter(|(o, _)| o.is_operand())
        .map(|(_, h)| h);
    for (slot, (out, h)) in engine.outputs().iter().zip(histories).enumerate() {
        let mut first = None;
        let mut last = None;
        let (mut gaps, mut pairs, mut changed) = (0, 0, 0);
        for (j, (x, y)) in baseline[start..].iter().zip(&shifted).enumerate() {
            let (a, b) = (x.values[slot], y.values[slot]);
            let finite = a.is_some() && b.is_some();
            pairs += usize::from(finite);
            if !same(a, b) {
                differences += 1;
                if finite {
                    changed += 1;
                } else {
                    gaps += 1;
                }
                first.get_or_insert_with(|| cell(start + j, x.time, slot, a, b));
                last = Some(start + j);
            }
        }
        common += pairs;
        let hint = if pairs == 0 {
            "no_common_finite_value"
        } else if changed > 0 && h.requires_prefix {
            "prefix_state_or_seed_sensitive"
        } else if changed > 0 {
            "origin_sensitive"
        } else if gaps > 0 {
            "availability_changed"
        } else {
            "sample_agrees"
        };
        cols.push(json!({"output":out.key,"requiresPrefix":h.requires_prefix,"nominalWarmup":h.recommended_warmup,
            "missingDifferences":gaps,"finitePairs":pairs,"finiteDifferences":changed,
            "first":first,"lastDifferentBar":last,"observation":hint}));
    }
    json!({"status":if common==0{"INCONCLUSIVE"}else if differences>0{"SENSITIVE"}else{"SAMPLE_AGREES"},
        "startBar":start,"startTime":tail[0].time,"overlapBars":tail.len(),"columns":cols,
        "scope":"Different start, same end. Availability, seeds, recursive state and bar indexes can change. This experiment does not affect the same-origin verdict or establish future access."})
}
