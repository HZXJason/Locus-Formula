#![cfg(feature = "cli")]
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

fn call(args: &[&str], stdin: &str, exit: i32) -> Value {
    let mut proc = Command::new(env!("CARGO_BIN_EXE_locus-formula"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    proc.stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = proc.wait_with_output().unwrap();
    let body: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?} {e} {out:?}"));
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(out.status.code(), Some(exit), "{args:?} {body}");
    assert_eq!(body["schema"], 1);
    assert_eq!(body["success"], exit == 0);
    assert!(body["diagnostics"].is_array());
    body
}

#[test]
fn compile_repair_and_execute() {
    let broken = call(&["check", "-", "--json"], "Hi: H;\nBad: MAA(C, 4);", 3);
    let err = &broken["diagnostics"][0];
    assert_eq!(err["code"], "UNKNOWN_FUNCTION");
    assert_eq!(err["line"], 2);
    assert_eq!(err["column"], 6);
    let reference = call(&["functions", "ma"], "", 0);
    let fixed = reference["functions"][0]["example"].as_str().unwrap();
    assert_eq!(call(&["check", "-"], fixed, 0)["valid"], true);
    let body = call(&["verify", "-"], fixed, 0);
    assert_eq!(body["status"], "sample_agrees");
    assert_eq!(body["columns"][0]["firstFinite"], 7);
    assert_eq!(body["bars"], 256);
    assert!(
        body["observations"]["counts"]["previewChanged"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(
        body["observations"]["counts"]["correctionResponse"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(body["differences"]["counts"], json!({}));
}

#[test]
fn csv_json_stdin_and_parameters_agree() {
    let src = "examples/basic.locus";
    let csv = call(
        &[
            "run",
            src,
            "--input",
            "examples/bars.csv",
            "--params",
            r#"{"n":2}"#,
        ],
        "",
        0,
    );
    let mut records = csv::Reader::from_path("examples/bars.csv").unwrap();
    let bars = records
        .deserialize::<locus_formula::Bar>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let data = serde_json::to_string(&bars).unwrap();
    let via_stdin = call(
        &["run", src, "--input", "-", "--params", r#"{"n":2}"#],
        &data,
        0,
    );
    assert_eq!(csv, via_stdin);
    assert_eq!(csv["rows"][0]["values"], json!([null, 2.0]));
    assert_eq!(csv["rows"][1]["values"][0], 11.0);
    assert_eq!(csv["rows"][3]["values"][0], 13.5);
    assert_eq!(
        call(&["run", "-", "--input", "examples/bars.csv"], "X:V;", 0)["rows"][0]["values"][0],
        100.0
    );
    assert_eq!(
        call(&["check", src, "--params", r#"{"n":0}"#], "", 3)["diagnostics"][0]["code"],
        "INVALID_INPUT"
    );
    assert_eq!(
        call(&["check", src, "--params", r#"{"n":2,"\u006e":3}"#], "", 2)["diagnostics"][0]["code"],
        "JSON"
    );
}

#[test]
fn input_errors_are_machine_readable() {
    let args = ["run", "examples/basic.locus", "--input", "-"];
    for raw in [
        "[]",
        "[[1,2,3,1,2,7]]",
        "[{}]",
        "[{\"time\":0,\"time\":1}]",
        "time,close\n4,10",
    ] {
        call(&args, raw, 2);
    }
    let duplicate = "time,open,high,low,close,volume\n0,1,2,1,2,10\n0,1,2,1,2,14";
    assert_eq!(
        call(&args, duplicate, 4)["diagnostics"][0]["code"],
        "TIME_ORDER"
    );
    assert_eq!(
        call(&args, &duplicate.replace("1,2,14", "1,3,14"), 4)["diagnostics"][0]["code"],
        "INVALID_BAR"
    );
    assert_eq!(
        call(&["run", "-", "--input", "-"], "", 2)["diagnostics"][0]["code"],
        "USAGE"
    );
    let capabilities = call(&["capabilities"], "", 0);
    assert_eq!(capabilities["limits"]["bars"], 100000);
    let core = &capabilities["core"];
    assert_eq!(core["sourceBytes"], capabilities["limits"]["sourceBytes"]);
    assert_eq!(core["source_bytes"], core["sourceBytes"]);
    assert_eq!(core["bufferBytes"], 240 * 1024 * 1024);
    assert_eq!(core["buffer_bytes"], core["bufferBytes"]);
    assert_eq!(core["minTimeMs"], locus_formula::Bar::MIN_TIME_MS);
    assert_eq!(core["maxTimeMs"], locus_formula::Bar::MAX_TIME_MS);
    for time in [-8_640_000_000_000_000_i64, 8_640_000_000_000_000] {
        let csv = format!("time,open,high,low,close,volume\n{time},1,2,1,2,10");
        assert_eq!(
            call(&args, &csv, 4)["diagnostics"][0]["code"],
            "INVALID_BAR"
        );
    }
    assert_eq!(
        call(&["check", "-"], &"x".repeat(262145), 4)["diagnostics"][0]["code"],
        "RESOURCE_LIMIT"
    );
}

#[test]
fn file_output_is_exclusive() {
    let path = std::env::temp_dir().join(format!(
        "formula-cli-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let file = path.to_str().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_locus-formula"))
        .args(["capabilities", "--output", file])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    let content = fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&content).unwrap()["schema"],
        1
    );
    assert_eq!(
        call(&["functions", "--output", file], "", 2)["diagnostics"][0]["code"],
        "IO"
    );
    assert_eq!(fs::read(&path).unwrap(), content);
    fs::remove_file(path).unwrap();
}

#[test]
fn delivery_and_causality_are_different_questions() {
    let cmd = ["check-repaint", "-"];
    let fixed = call(&cmd, r#"Five: REQUEST("","5",C);"#, 0);
    assert_eq!(fixed["confirmedClockProbes"][0]["completed"], 51);
    assert_eq!(fixed["columns"][0]["firstFinite"], 4);
    let developing = call(&cmd, r#"Five: REQUEST("","5",C,"LIVE");"#, 5);
    assert_eq!(developing["liveTargets"], 1);
    assert_eq!(
        developing["findings"],
        json!(["developing_delivery_difference"])
    );
    assert_eq!(
        developing["differences"]["first"]["closeVsHistory"]["bar"],
        0
    );
    let risky = call(
        &cmd,
        r#"A: REQUEST.SECURITY("","5",C,lookahead := barmerge.lookahead_on);"#,
        4,
    );
    assert_eq!(risky["diagnostics"][0]["code"], "FUTURE_DATA_RISK");
    let lagged = call(
        &cmd,
        r#"A: REQUEST.SECURITY("","5",REF(C,1),lookahead := barmerge.lookahead_on);"#,
        0,
    );
    assert_eq!(lagged["hints"][0]["code"], "LOOKAHEAD_OPTION");
    assert_eq!(lagged["status"], "sample_agrees");
    assert_eq!(
        call(&cmd, "A:REF(C,-2);", 3)["hints"][0]["code"],
        "NEGATIVE_HISTORY_LITERAL"
    );
    let shifted = call(&cmd, "A:C, OFFSET(-1); {ignore REF(C,-1)}", 0);
    assert_eq!(shifted["hints"], json!([]));
    assert_eq!(shifted["findings"], json!(["drawn_in_past"]));
    assert_eq!(shifted["verdict"], "WARNING");
    assert_eq!(shifted["status"], "sample_agrees");
}

#[test]
fn captures_prefix_change_and_unsupported_hosts() {
    let cmd = ["check-repaint", "-"];
    let phase = call(&cmd, "Tail: BARSTATE.ISLAST;", 5);
    assert!(phase["differences"]["first"]["prefixVsFull"]["prefixLength"].is_number());
    assert!(phase["findings"]
        .as_array()
        .unwrap()
        .contains(&json!("phase_sensitive_prefix")));
    let external = call(&cmd, r#"Foreign: REQUEST("OTHER","5",C);"#, 4);
    assert_eq!(external["status"], "inconclusive");
    assert_eq!(external["diagnostics"][0]["code"], "HOST_REQUIRED");
    assert_eq!(
        call(&cmd, "TooEarly: MA(C,500);", 5)["diagnostics"][0]["code"],
        "NO_FINITE_SAMPLE"
    );
    assert_eq!(
        call(
            &["run", "-", "--input", "examples/bars.csv"],
            r#"X:REQUEST("","5",C);"#,
            4
        )["diagnostics"][0]["code"],
        "HOST_REQUIRED"
    );
}

#[test]
fn verdict_preserves_exit_contract_and_distinguishes_a_risk_from_observation() {
    let args = ["check-repaint", "-"];
    for (src, status, verdict) in [
        ("Mid:MA(C,4);", 0, "PASS"),
        ("Tail:BARSTATE.ISLAST;", 5, "FAIL"),
        ("X:MA(C,500);", 5, "INCONCLUSIVE"),
        ("A:REQUEST(\"OTHER\",\"5\",C);", 4, "UNSUPPORTED"),
        (
            "A:REQUEST.SECURITY(\"\",\"5\",C,lookahead := barmerge.lookahead_on);",
            4,
            "INCONCLUSIVE",
        ),
        ("A:REQUEST(\"\",\"5\",C,\"LIVE\");", 5, "WARNING"),
    ] {
        let report = call(&args, src, status);
        assert_eq!(report["verdict"], verdict);
        assert_eq!(report["sampleSha256"].as_str().unwrap().len(), 64);
        assert_eq!(report["reproduce"]["argv"][1], "check-repaint");
        if verdict == "WARNING" {
            assert_eq!(report["diagnostics"][0]["severity"], "warning");
            let first = &report["differences"]["first"]["closeVsHistory"];
            assert_eq!(first["output"], "a");
            assert!(first["relativeError"].is_null());
            assert_eq!(first["actualConfirmed"], true);
            assert_eq!(report["liveTargets"], 1);
        }
    }
}

#[test]
fn observed_gap_mismatches_take_priority_over_empty_history() {
    for action in ["verify", "check-repaint"] {
        let args = [action, "-"];
        for (source, expected, severity) in [
            (
                "//@version=6\nindicator(\"Phase\")\nplot(barstate.isrealtime ? close : na)",
                "FAIL",
                "error",
            ),
            (r#"Y:REQUEST("", "1d", C, "LIVE");"#, "WARNING", "warning"),
        ] {
            let result = call(&args, source, 5);
            assert_eq!(result["status"], "differences");
            assert_eq!(result["verdict"], expected);
            assert_eq!(result["diagnostics"][0]["code"], "REPLAY_DIFFERENCE");
            assert_eq!(result["diagnostics"][0]["severity"], severity);
            assert_eq!(result["columns"][0]["missing"], 256);
            let diffs = &result["differences"];
            for test in ["closeVsHistory", "previewThenCloseVsHistory"] {
                assert_eq!(diffs["counts"][test], 256);
                assert_eq!(diffs["finitePairs"][test], 0);
                let first = &diffs["first"][test];
                assert_eq!(first["bar"], 0);
                assert_eq!(first["expected"], Value::Null);
                assert_eq!(first["actual"], 107.78);
            }
        }
        let gaps = call(&args, "EmptySeries:MA(C,500);", 5);
        assert_eq!(gaps["status"], "inconclusive");
        assert_eq!(gaps["verdict"], "INCONCLUSIVE");
        assert_eq!(gaps["diagnostics"][0]["code"], "NO_FINITE_SAMPLE");
    }
}
