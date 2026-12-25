//! Offline numeric review. Publication, image decoding, ownership checks and
//! moderation remain separate decisions of the package registry.
use super::{build_sha256, files, policy, sha256, Failure, Result, VERSION};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

fn reject(reason: impl ToString) -> Failure {
    Failure::new(5, "HUB_PACKAGE", reason)
}

const TEXT: [&str; 5] = [
    "manifest.json",
    "indicator.locus",
    "tests.json",
    "README.md",
    "CHANGELOG.md",
];

struct Package {
    digest: String,
    manifest: Value,
    source: String,
    tests: Tests,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tests {
    fixture: String,
    checks: Vec<Check>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    output: String,
    bar: usize,
    value: f64,
    tolerance: f64,
}

impl Package {
    fn load(directory: &Path) -> Result<Self> {
        if !directory.symlink_metadata().map_err(Failure::io)?.is_dir() {
            return Err(reject(
                "Expected an unpacked directory without a symbolic link",
            ));
        }
        let mut names = BTreeSet::new();
        for item in directory.read_dir().map_err(Failure::io)? {
            let name = item
                .map_err(Failure::io)?
                .file_name()
                .into_string()
                .map_err(|_| reject("Non-Unicode package filename"))?;
            if !TEXT.contains(&name.as_str()) && name != "preview.png" {
                return Err(reject("Unexpected package member"));
            }
            names.insert(name);
        }
        if let Some(name) = TEXT.iter().find(|name| !names.contains(**name)) {
            return Err(reject(format!("Missing {name}")));
        }
        let mut hashes = BTreeMap::new();
        let mut parts = BTreeMap::new();
        for name in &names {
            let raster = name == "preview.png";
            let bytes = files::read(
                &directory.join(name),
                if raster { 512 * 1024 } else { 32 * 1024 },
                true,
            )?;
            hashes.insert(name.as_str(), sha256(&bytes));
            if raster {
                if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                    return Err(reject("Expected PNG signature"));
                }
                continue;
            }
            let text = String::from_utf8(bytes).map_err(|_| reject("Expected UTF-8 input"))?;
            if text.trim().is_empty() || text.contains(['\r', '\u{feff}']) {
                return Err(reject(format!(
                    "Use nonempty LF text without BOM in {name}"
                )));
            }
            parts.insert(name.as_str(), text);
        }
        let pairs = hashes.iter().collect::<Vec<_>>();
        let digest = sha256(&serde_json::to_vec(&pairs).map_err(reject)?);
        let manifest = files::document(&parts["manifest.json"])?;
        check_manifest(&manifest)?;
        if manifest["sourceSha256"] != hashes["indicator.locus"]
            || manifest["previewSha256"] != json!(hashes.get("preview.png"))
        {
            return Err(reject("The declared source or preview checksum is stale"));
        }
        let tests: Tests =
            serde_json::from_value(files::document(&parts["tests.json"])?).map_err(reject)?;
        if tests.fixture != policy::FIXTURE || !(1..=128).contains(&tests.checks.len()) {
            return Err(reject("Provide 1 to 128 wave-v1 expectations"));
        }
        let mut used = BTreeSet::new();
        for check in &tests.checks {
            if check.bar >= 256
                || !(0.0..=0.0001).contains(&check.tolerance)
                || !check.value.is_finite()
                || !used.insert((&check.output, check.bar))
            {
                return Err(reject("Invalid or duplicate output/bar check"));
            }
        }
        Ok(Self {
            manifest,
            digest,
            tests,
            source: parts
                .remove("indicator.locus")
                .ok_or_else(|| reject("Missing source"))?,
        })
    }
}

fn exact_keys(value: &Value, words: &str) -> bool {
    value.as_object().is_some_and(|map| {
        map.len() == words.split_ascii_whitespace().count()
            && words.split_ascii_whitespace().all(|k| map.contains_key(k))
    })
}

fn check_manifest(m: &Value) -> Result<()> {
    let text = |v: &Value, max| {
        v.as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= max)
    };
    let matches = |key: &str, choices: &str| choices.split_ascii_whitespace().any(|s| m[key] == s);
    let version =
        Regex::new(r"^(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}$").map_err(reject)?;
    if !exact_keys(
        m,
        "schema language type id version submissionId minClient name summary usage changes updated
        params outputs capabilities dependencies author contributors rights license origin sourceUrl
        category tags placement sourceSha256 previewSha256",
    ) || m["schema"] != 1
        || m["language"] != 1
        || m["type"] != "indicator"
        || m["dependencies"] != json!([])
        || m["capabilities"] != json!(["series"])
        || !matches("placement", "MAIN SUB_PANE")
        || !["version", "minClient"]
            .iter()
            .all(|k| m[*k].as_str().is_some_and(|v| version.is_match(v)))
    {
        return Err(reject(
            "Expected a complete v1 standalone series manifest with stable versions",
        ));
    }

    let id = m["id"].as_str().unwrap_or_default();
    let author = &m["author"];
    let login = id.split('/').next().unwrap_or_default();
    if !Regex::new("^[a-z][a-z0-9-]{0,38}/[a-z][a-z0-9-]{0,38}$")
        .map_err(reject)?
        .is_match(id)
        || login.ends_with('-')
        || login.contains("--")
        || !exact_keys(author, "github name homepage")
        || author["github"] != login
        || !text(&author["name"], 80)
        || author["homepage"] != format!("https://github.com/{login}")
        || !Regex::new("^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$")
            .map_err(reject)?
            .is_match(m["submissionId"].as_str().unwrap_or_default())
    {
        return Err(reject("Invalid package id, author fields or submission id"));
    }

    for (field, limit) in [
        ("name", 80),
        ("usage", 4000),
        ("summary", 320),
        ("changes", 1000),
    ] {
        let object = &m[field];
        if !exact_keys(object, "en zh")
            || !text(&object["en"], limit)
            || !text(&object["zh"], limit)
        {
            return Err(reject(format!("Invalid bilingual {field}")));
        }
    }
    let updated = m["updated"].as_str().unwrap_or_default();
    let link = Regex::new(r"^https://[a-zA-Z0-9./_~-]+$").map_err(reject)?;
    if updated.len() != 10
        || chrono::NaiveDate::parse_from_str(updated, "%Y-%m-%d").is_err()
        || !matches(
            "category",
            "trend oscillator volume volatility structure mtf orderflow smc chan other",
        )
        || !matches("origin", "original derivative")
        || m["rights"] != true
        || !matches("license", "MIT BSD-3-Clause Apache-2.0")
        || !m["sourceUrl"].as_str().is_some_and(|s| {
            s.is_empty() && m["origin"] == "original" || s.len() <= 512 && link.is_match(s)
        })
    {
        return Err(reject(
            "Invalid manifest date, category or attribution declarations",
        ));
    }
    let tag = Regex::new(r"^[\p{Letter}\p{Number} ._+-]+$").map_err(reject)?;
    for (field, range, limit) in [("contributors", 0..=16, 80), ("tags", 1..=12, 32)] {
        let list = m[field]
            .as_array()
            .ok_or_else(|| reject(format!("Expected an array for {field}")))?;
        let mut seen = BTreeSet::new();
        if !range.contains(&list.len())
            || !list.iter().all(|s| {
                let label = s.as_str().unwrap_or_default();
                text(s, limit)
                    && seen.insert(label)
                    && (field != "tags" || (tag.is_match(label) && label.trim() == label))
            })
        {
            return Err(reject(format!("Invalid {field} entries")));
        }
    }
    Ok(())
}

// JSON number spelling can change across producers. Compare numeric values
// exactly while preserving field sets, strings, array order and nulls.
fn matches_schema(declared: &Value, actual: &Value) -> bool {
    match (declared.as_array(), actual.as_array()) {
        (Some(left), Some(right)) if left.len() == right.len() => {
            left.iter().zip(right).all(|(x, y)| {
                x.as_object().zip(y.as_object()).is_some_and(|(a, b)| {
                    a.len() == b.len()
                        && b.iter().all(|(key, expected)| {
                            a.get(key).is_some_and(|v| {
                                v == expected
                                    || expected.is_number() && v.as_f64() == expected.as_f64()
                            })
                        })
                })
            })
        }
        _ => false,
    }
}

pub(super) fn validate(path: &Path) -> Result<Value> {
    let package = Package::load(path)?;
    let m = &package.manifest;
    let observed = policy::review(&package.source)?;
    for key in ["params", "outputs"] {
        if !matches_schema(&m[key], &observed[key]) {
            return Err(reject(format!("Compiler and manifest disagree on {key}"))
                .evidence(json!({"field":key,"compiled":observed[key]})));
        }
    }
    if observed["metadata"]["header"]["overlay"]
        .as_bool()
        .is_some_and(|v| v != (m["placement"] == "MAIN"))
    {
        return Err(reject("Overlay and placement disagree"));
    }
    let mut passed = true;
    let mut results = vec![];
    for sample in &package.tests.checks {
        let series = &observed["series"][&sample.output];
        if !series.is_array() {
            return Err(reject("Unknown output in tests.json"));
        }
        let actual = series[sample.bar].as_f64();
        let matched = actual.is_some_and(|x| (x - sample.value).abs() <= sample.tolerance);
        passed &= matched;
        results.push(
            json!({"output":sample.output,"bar":sample.bar,"expected":sample.value,
            "tolerance":sample.tolerance,"actual":actual,"passed":matched}),
        );
    }
    let mut report = json!({
        "id":m["id"],"version":m["version"],"packageSchema":1,"testsSchema":1,
        "language":1,"minClient":m["minClient"],"policy":policy::VERSION,"fixture":policy::FIXTURE,
        "sourceSha256":observed["sourceSha256"],"digest":package.digest,
        // The v1 consumer requires the hash of bytes that reached evaluation.
        "engineDigest":package.digest,
        "engineVersion":VERSION,"engineBuildSha256": build_sha256()?,
        "checks":results.len(),"results":results,"passed":passed,
        "usage":observed["usage"],"profiles":observed["profiles"],"firstFinite":observed["firstFinite"],
        "reproduced":observed["reproduced"],"scope":"computation"
    });
    if passed {
        // The registry accepts a closed schema. Keep the full CLI envelope
        // and the executable identity outside that strict projection.
        let usage = &observed["usage"];
        report["engineReport"] = json!({
            "schema":1,"id":m["id"],"version":m["version"],"digest":package.digest,
            "engineDigest":package.digest,"passed":true,"fixture":policy::FIXTURE,
            "prefixes":observed["replay"]["prefixes"],"confirmedBars":observed["replay"]["confirmedBars"],
            "checks":results.len(),"usage":{"operations":usage["operations"],
                "stateBytes":usage["stateBytes"],"warmup":usage["warmup"]}
        });
    }
    report["reviewSha256"] = json!(sha256(&serde_json::to_vec(&report).map_err(reject)?));
    if passed {
        Ok(report)
    } else {
        Err(Failure::new(
            5,
            "HUB_EXPECTATION",
            "At least one numeric expectation failed",
        )
        .evidence(report))
    }
}
