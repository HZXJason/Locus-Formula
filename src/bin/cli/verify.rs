//! CLI transport for the same bounded replay experiments used by WebAssembly.
use super::{policy, sha256, Failure, Result};
use locus_formula::{
    verification::{self, Experiment},
    Bar, Inputs, Program,
};
use serde_json::{json, Value};
pub(super) use verification::{hints, MAX_CELLS, MAX_VERIFICATION_BARS, MAX_WORK};

fn reproduction(action: &str, params: &Inputs, supplied: bool, explicit_clock: bool) -> Value {
    let mut args = vec![
        "locus-formula".to_string(),
        action.to_string(),
        "<source>".to_string(),
    ];
    if supplied {
        args.extend(["--input".into(), "<bars>".into()]);
    }
    if explicit_clock {
        args.extend(["--clock".into(), "utc-1m".into()]);
    }
    if !params.is_empty() {
        // Map serialization through Value canonicalizes key order.
        args.extend(["--params".into(), json!(params).to_string()]);
    }
    json!({"argv":args,"source":"Substitute the same UTF-8 formula bytes. Do not expand report fields in a shell.",
        "bars":if supplied {"Supply the same parsed UTC millisecond OHLCV rows."}else{"Built-in wave-v1."}})
}

pub(super) fn execute(
    action: &str,
    source: &str,
    params: &Inputs,
    program: &Program,
    data: Option<Vec<Bar>>,
    explicit_clock: bool,
) -> Result<Value> {
    let mode = match action {
        "verify" => Experiment::Verify,
        "check-repaint" => Experiment::CheckRepaint,
        "run" => Experiment::Run,
        _ => return Err(Failure::usage("Unknown experiment")),
    };
    let supplied = data.is_some();
    let bars = data.unwrap_or_else(policy::wave);
    let clock = explicit_clock || !supplied;
    if mode == Experiment::Run {
        return Ok(verification::evaluate(program, &bars, mode, clock)?);
    }
    let fixture = if supplied { "input" } else { policy::FIXTURE };
    let repro = reproduction(action, params, supplied, explicit_clock);
    let mut evidence=verification::evaluate(program,&bars,mode,clock).map_err(|err|{
        let no_series=matches!(err,locus_formula::EngineError::NoSeries);
        let issue=Failure::from(err);
        let code=issue.diagnostic["code"].as_str().unwrap_or_default();
        let verdict=match code{
            "HOST_REQUIRED"|"CLOCK_GRID"=>"UNSUPPORTED",
            _ if no_series=>"UNSUPPORTED",
            "FUTURE_DATA_RISK"|"RESOURCE_LIMIT"=>"INCONCLUSIVE",
            _=>"FAIL",
        };
        issue.evidence(json!({"status":"inconclusive","verdict":verdict,"analysis":action,
            "fixture":fixture,"sampleSha256":verification::sample_sha256(&bars),
            "sourceSha256":sha256(source.as_bytes()),"bars":bars.len(),"params":params,
            "reproduce":repro,"hints":hints(source),
            "clock":if clock{"utc-1m"}else{"single-stream"},
            "requests":program.compiled().request_dependencies(),"liveTargets":program.compiled().live_request_targets().count(),
            "scope":"Evaluation did not finish. A blocked request is not evidence of an observed leak."}))
    })?;
    evidence["fixture"] = json!(fixture);
    evidence["reproduce"] = repro;
    if evidence["status"] == "differences" {
        let mut issue = Failure::new(
            5,
            "REPLAY_DIFFERENCE",
            "Replay paths disagree. Inspect the first evidence per test",
        );
        if evidence["verdict"] == "WARNING" {
            issue.diagnostic["severity"] = json!("warning");
            issue.diagnostic["message"] = evidence["reason"].clone();
        }
        Err(issue.evidence(evidence))
    } else if evidence["status"] == "inconclusive" {
        Err(Failure::new(
            5,
            "NO_FINITE_SAMPLE",
            "Every numeric sample is missing. Check the warmup and inputs",
        )
        .evidence(evidence))
    } else {
        Ok(evidence)
    }
}
