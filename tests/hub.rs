#![cfg(feature = "cli")]
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

const CLI: &str = env!("CARGO_BIN_EXE_locus-formula");

fn validate(root: &str, exit: i32) -> Value {
    let out = Command::new(CLI)
        .args(["hub", "validate", root, "--json"])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(exit), "{v}");
    assert_eq!(v["success"], exit == 0);
    assert!(out.stderr.is_empty());
    v
}

fn inspect(source: &str, ok: bool) -> Value {
    let mut proc = Command::new(CLI)
        .args(["hub", "inspect", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    proc.stdin
        .take()
        .unwrap()
        .write_all(source.as_bytes())
        .unwrap();
    let out = proc.wait_with_output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.success(), ok, "{source} {:?}", v["diagnostics"]);
    assert_eq!(v["success"], ok);
    v
}

struct Fixture(PathBuf);
impl Fixture {
    fn fresh() -> Self {
        let name = format!(
            "formula-hub-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(name);
        fs::create_dir(&root).unwrap();
        for file in fs::read_dir("examples/hub").unwrap() {
            let path = file.unwrap().path();
            fs::copy(&path, root.join(path.file_name().unwrap())).unwrap();
        }
        Fixture(root)
    }
    fn dir(&self) -> &str {
        self.0.to_str().unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn reproducible_and_separate_identities() {
    let report = validate("examples/hub", 0);
    assert_eq!(report, validate("examples/hub", 0));
    assert_eq!(report["engineDigest"], report["digest"]);
    assert_ne!(report["engineBuildSha256"], report["digest"]);
    assert_ne!(report["sourceSha256"], report["digest"]);
    assert_eq!(report["checks"], 11);
    assert_eq!(report["firstFinite"]["envelope"], 2);
    assert_eq!(report["results"][0]["actual"], 0.0);
    assert_eq!(report["profiles"]["max"]["outputs"], 2);
    assert_eq!(report["passed"], true);
    let compact = &report["engineReport"];
    assert_eq!(compact.as_object().unwrap().len(), 11);
    for key in [
        "schema",
        "id",
        "version",
        "digest",
        "engineDigest",
        "passed",
        "fixture",
        "checks",
    ] {
        assert_eq!(compact[key], report[key]);
    }
    assert_eq!(compact["prefixes"], json!([64, 96, 128, 255]));
    assert_eq!(compact["confirmedBars"], 256);
    assert_eq!(compact["usage"].as_object().unwrap().len(), 3);
    for key in ["operations", "stateBytes", "warmup"] {
        assert_eq!(compact["usage"][key], report["usage"][key]);
    }
    for key in [
        "sourceSha256",
        "digest",
        "engineBuildSha256",
        "reviewSha256",
    ] {
        assert_eq!(report[key].as_str().unwrap().len(), 64);
    }
}

#[test]
fn covers_extremes_and_the_volume_plateau() {
    let result = inspect("Period := INPUT(4, 2, 13, 1); Band: MA(C, Period);", true);
    assert_eq!(result["bars"][0]["close"], 107.78);
    assert_eq!(result["bars"][64]["volume"], 0.0);
    assert_eq!(result["bars"][95]["volume"], 0.0);
    assert!(result["bars"][96]["volume"].as_f64().unwrap() > 0.0);
    assert_eq!(result["firstFinite"]["band"], 3);
    assert_eq!(result["reproduced"], true);
    assert!(result["profiles"]["min"]["stateBytes"].is_number());
    assert!(result["profiles"]["max"]["operations"].is_number());
    let bad = inspect("Period := INPUT(3, 0, 7, 1); Band: MA(C, Period);", false);
    assert_eq!(bad["diagnostics"][0]["profile"], "min");
}

#[test]
fn restricted_profile_stays_out_of_general_engine() {
    for source in [
        r#"CrossClock: REQUEST("", "5", C);"#,
        "A:NA;",
        "A:MA(C, 500);",
        "A:C, NODRAW;",
        "A:1e14;",
        "A:REF(C,2100);",
        "A:LIST(2);",
        "Constructor := INPUT(2, 1, 3, 1); A:C * Constructor;",
        "Prototype:C;",
        "A:FINANCIAL(1);",
        "MODE PINE_V6; A:C;",
        "//@version=6\nindicator(\"x\")\nplot(close)",
        "A: C; // @locus-libraries-v1 []",
        &format!("Value: {}C;", "-".repeat(2400)),
        &format!("Value: {}C{};", "(".repeat(13), ")".repeat(13)),
        &(0..17).map(|i| format!("Line{i}:C;")).collect::<String>(),
    ] {
        inspect(source, false);
    }
    assert!(locus_formula::Program::compile(
        r#"CrossClock: REQUEST("", "5", C);"#,
        &Default::default()
    )
    .is_ok());
}

#[test]
fn failed_expectations_return_measurements() {
    let folder = Fixture::fresh();
    let path = folder.0.join("tests.json");
    let mut cases: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    cases["checks"][0]["value"] = json!(44.0);
    fs::write(path, serde_json::to_vec(&cases).unwrap()).unwrap();
    let report = validate(folder.dir(), 5);
    assert_eq!(report["passed"], false);
    assert!(report.get("engineReport").is_none());
    assert_eq!(report["diagnostics"][0]["code"], "HUB_EXPECTATION");
    assert_eq!(report["results"][0]["passed"], false);
    assert_eq!(report["results"][0]["actual"], 0.0);
    assert_eq!(report["results"][0]["expected"], 44.0);
}

#[test]
fn rejects_ambiguous_manifest_stale_content_and_extra_files() {
    let folder = Fixture::fresh();
    let path = folder.0.join("manifest.json");
    let raw = fs::read_to_string(&path).unwrap();
    fs::write(&path, raw.replacen('{', r#"{"\u0073chema":1,"#, 1)).unwrap();
    assert_eq!(validate(folder.dir(), 2)["diagnostics"][0]["code"], "JSON");
    let mut meta: Value = serde_json::from_str(&raw).unwrap();
    meta["tags"][0] = json!("#tag");
    fs::write(&path, serde_json::to_vec(&meta).unwrap()).unwrap();
    validate(folder.dir(), 5);
    meta["tags"][0] = json!("width");
    meta["language"] = json!(2);
    fs::write(&path, serde_json::to_vec(&meta).unwrap()).unwrap();
    validate(folder.dir(), 5);
    meta["language"] = json!(1);
    meta["outputs"][0]["lineWidth"] = json!(3.0);
    fs::write(&path, serde_json::to_vec(&meta).unwrap()).unwrap();
    assert_eq!(validate(folder.dir(), 5)["field"], "outputs");
    fs::write(&path, raw).unwrap();
    fs::write(folder.0.join("indicator.locus"), "A:C;").unwrap();
    validate(folder.dir(), 5);
    fs::write(folder.0.join("unknown"), "").unwrap();
    assert_eq!(
        validate(folder.dir(), 5)["diagnostics"][0]["message"],
        "Unexpected package member"
    );
}

#[cfg(unix)]
#[test]
fn rejects_linked_files_without_following_them() {
    let folder = Fixture::fresh();
    let readme = folder.0.join("README.md");
    let target = folder.0.join("CHANGELOG.md");
    fs::remove_file(&readme).unwrap();
    std::os::unix::fs::symlink(&target, &readme).unwrap();
    validate(folder.dir(), 2);
    fs::remove_file(&readme).unwrap();
    fs::hard_link(&target, &readme).unwrap();
    validate(folder.dir(), 2);
}
