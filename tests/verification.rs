use locus_formula::{
    verification::{
        evaluate, same, sample_sha256, verify_sample, Experiment, MAX_VERIFICATION_BARS,
    },
    Bar, EngineError, Program,
};
use serde_json::json;

fn bars(count: usize) -> Vec<Bar> {
    (0..count)
        .map(|i| {
            let close = 10. + i as f64;
            Bar {
                time: i as i64 * 60_000,
                open: close - 0.25,
                high: close + 0.5,
                low: close - 0.5,
                close,
                volume: 1.,
            }
        })
        .collect()
}

#[test]
fn verify_does_not_touch_the_host_stream_and_reports_all_paths() {
    let p = Program::compile("Mean:MA(C,3); Fast:EMA(C,3); Raw:C;", &Default::default()).unwrap();
    let data = bars(64);
    let mut active = p.engine().unwrap();
    active.close(&data[0]).unwrap();
    active.update(&data[1]).unwrap();
    let report = verify_sample(&p, &data).unwrap();
    assert_eq!(report["verdict"], "PASS");
    assert_eq!(report["differences"]["counts"], json!({}));
    assert_eq!(report["lastHistory"], report["lastClose"]);
    assert_eq!(report["coverage"]["previewUpdates"], 192);
    assert_eq!(report["coverage"]["duplicateAttempts"], 128);
    assert_eq!(
        report["differences"]["comparedCells"]["closeVsHistory"],
        192
    );
    assert_eq!(report["differences"]["finitePairs"]["closeVsHistory"], 190);
    let pre = &report["observations"]["first"]["previewChanged"];
    assert_eq!(pre["expectedConfirmed"], false);
    assert_eq!(pre["actualConfirmed"], false);
    let warm = &report["warmupSensitivity"];
    assert_eq!(warm["status"], "SENSITIVE");
    assert_eq!(warm["startBar"], 32);
    let cols = &warm["columns"];
    assert_eq!(cols[0]["missingDifferences"], 2);
    assert_eq!(cols[0]["finiteDifferences"], 0);
    assert_eq!(cols[0]["observation"], "availability_changed");
    assert_eq!(cols[1]["requiresPrefix"], true);
    assert_eq!(cols[1]["first"]["bar"], 32);
    assert_eq!(cols[1]["first"]["actual"], 42.);
    assert!(cols[1]["lastDifferentBar"].as_u64().unwrap() < 63);
    assert_eq!(cols[2]["observation"], "sample_agrees");
    assert_eq!(active.health().committed_bars, 1);
    assert_eq!(
        active.close(&data[1]).unwrap().unwrap().values[1],
        Some(10.5)
    );
    assert_eq!(verify_sample(&p, &data).unwrap(), report);
}

#[test]
fn changing_the_start_can_trigger_a_separate_runtime_condition() {
    let p = Program::compile(
        "IF BARPOS = 0 AND C > 11 THEN runtime.error(\"start\"); END; Y:C;",
        &Default::default(),
    )
    .unwrap();
    let report = verify_sample(&p, &bars(12)).unwrap();
    assert_eq!(report["verdict"], "PASS");
    assert_eq!(report["warmupSensitivity"]["status"], "INCONCLUSIVE");
    assert!(report["warmupSensitivity"]["reason"]
        .as_str()
        .unwrap()
        .contains("start"));
}

#[test]
fn missing_values_and_unsupported_samples_are_never_unqualified_passes() {
    let p = Program::compile("First:MA(C,50);", &Default::default()).unwrap();
    let report = verify_sample(&p, &bars(4)).unwrap();
    assert_eq!(report["verdict"], "INCONCLUSIVE");
    assert_eq!(report["differences"]["finitePairs"]["closeVsHistory"], 0);
    assert_eq!(report["prefixLengths"], json!([1, 2, 3]));
    let p = Program::compile("First:MA(C,50); Raw:C;", &Default::default()).unwrap();
    assert_eq!(verify_sample(&p, &bars(4)).unwrap()["verdict"], "WARNING");
    assert!(matches!(
        verify_sample(&p, &[]),
        Err(EngineError::EmptySample)
    ));
    assert!(matches!(
        verify_sample(&p, &bars(MAX_VERIFICATION_BARS + 1)),
        Err(EngineError::Budget(_))
    ));
    let mut bad = bars(2);
    bad[0].time = i64::MIN;
    bad[1].time = i64::MAX;
    assert!(matches!(
        evaluate(&p, &bad, Experiment::Verify, true),
        Err(EngineError::ClockGrid)
    ));
    assert!(!same(None, Some(0.)));
    assert!(same(None, None));
    assert!(!same(Some(-f64::MAX), Some(f64::MAX)));
    assert!(same(Some(1e9), Some(1e9 + 0.01)));
}

#[test]
fn sample_identity_and_reported_parameters_are_reproducible() {
    let mut data = bars(6);
    let p = Program::compile(
        "N:=INPUT(3,1,9); A:MA(C,N);",
        &std::collections::HashMap::from([("n".into(), json!(2))]),
    )
    .unwrap();
    let report = verify_sample(&p, &data).unwrap();
    assert_eq!(report["params"]["n"], 2);
    assert_eq!(report["sampleSha256"], sample_sha256(&data));
    data[5].volume = 0.;
    assert_ne!(report["sampleSha256"], sample_sha256(&data));
    assert_eq!(
        verify_sample(&p, &data).unwrap()["sourceSha256"],
        report["sourceSha256"]
    );
}

#[cfg(feature = "cli")]
#[test]
fn cli_and_library_emit_identical_shared_evidence() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = std::fs::read_to_string(root.join("examples/basic.locus")).unwrap();
    let p = Program::compile(&source, &Default::default()).unwrap();
    let data = csv::Reader::from_path(root.join("examples/bars.csv"))
        .unwrap()
        .deserialize::<Bar>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let shared = verify_sample(&p, &data).unwrap();
    let cmd = std::process::Command::new(env!("CARGO_BIN_EXE_locus-formula"))
        .args([
            "verify",
            "examples/basic.locus",
            "--input",
            "examples/bars.csv",
        ])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(cmd.status.success());
    let cli: serde_json::Value = serde_json::from_slice(&cmd.stdout).unwrap();
    for (key, value) in shared.as_object().unwrap() {
        assert_eq!(cli[key], *value, "{key}");
    }
}
