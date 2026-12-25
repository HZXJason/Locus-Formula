#![cfg(feature = "cli")]
//! A formula can match a historical reference and still emit the wrong live signal.
use serde_json::{json, Value};
use std::process::Command;

fn invoke(operation: &str, script: &str, exit: i32) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_locus-formula"));
    cmd.arg(operation)
        .arg(format!("examples/agent/{script}.locus"));
    if operation != "check" {
        cmd.args(["--input", "examples/agent/bars.csv", "--clock", "utc-1m"]);
    }
    let out = cmd.arg("--json").output().unwrap();
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(exit), "{data}");
    assert_eq!(data["success"], exit == 0);
    assert_eq!(data["schema"], 1);
    assert!(out.stderr.is_empty());
    data
}

#[test]
fn aligned_history_hides_a_developing_delivery_difference() {
    let bad = invoke("check", "typo", 3);
    assert_eq!(bad["verdict"], "FAIL");
    let issue = &bad["diagnostics"][0];
    assert_eq!(issue["code"], "UNKNOWN_FUNCTION");
    assert_eq!(issue["line"], 2);
    assert_eq!(issue["column"], 6);

    let live = invoke("run", "developing", 0);
    let fixed = invoke("run", "confirmed", 0);
    assert_eq!(live["rows"], fixed["rows"]);
    assert_eq!(fixed["rows"][5]["values"], json!([14.25, 1.0]));

    let warning = invoke("verify", "developing", 5);
    assert_eq!(warning["verdict"], "WARNING");
    assert_eq!(warning["diagnostics"][0]["code"], "REPLAY_DIFFERENCE");
    assert_eq!(warning["diagnostics"][0]["severity"], "warning");
    assert_eq!(warning["differences"]["counts"]["closeVsHistory"], 6);
    let first = &warning["differences"]["first"]["closeVsHistory"];
    assert_eq!(first["bar"], 5);
    assert_eq!(first["time"], 1_735_689_900_000_i64);
    assert_eq!(first["output"], "above");
    assert_eq!(first["expected"], 1.0);
    assert_eq!(first["actual"], 0.0);
    assert_eq!(first["absoluteError"], 1.0);
    assert_eq!(first["relativeError"], 1.0);
    assert_eq!(first["expectedConfirmed"], true);
    assert_eq!(first["actualConfirmed"], true);

    let pass = invoke("check-repaint", "confirmed", 0);
    assert_eq!(pass["verdict"], "PASS");
    assert_eq!(pass["sampleSha256"], warning["sampleSha256"]);
    assert_ne!(pass["sourceSha256"], warning["sourceSha256"]);
    assert_eq!(pass["coverage"]["previewUpdates"], 45);
    assert_eq!(pass["coverage"]["controlCloses"], 15);
    assert_eq!(pass["differences"]["counts"], json!({}));
    assert_eq!(pass["differences"]["comparedCells"]["prefixVsFull"], 210);
    assert_eq!(pass["warmupSensitivity"]["status"], "SENSITIVE");
    let events = &pass["observations"];
    assert_eq!(events["counts"]["previewChanged"], 13);
    assert_eq!(events["counts"]["previewToCommit"], 3);
    let boundary = &events["first"]["previewToCommit"];
    assert_eq!(boundary["bar"], 4);
    assert_eq!(boundary["expected"], Value::Null);
    assert_eq!(boundary["actual"], 0.0);
    assert_eq!(boundary["expectedConfirmed"], false);
    assert_eq!(boundary["actualConfirmed"], true);
}
