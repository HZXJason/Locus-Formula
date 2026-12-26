# An indicator verification loop for coding agents

## Replay a signal that changes on reload

Two formulas return **identical historical rows** for the [15 candles](../examples/agent/bars.csv) below. On the sixth candle one emits a different signal when you process closes in real time. Ask an agent to find out why.

> On a continuous one-minute chart, plot the mean of the last four closes. At each minute close, report 1 when that mean exceeds the most recent **completed** five-minute close, otherwise 0. Leave the signal missing until the first five-minute interval completes. Keep intrabar previews. A confirmed signal must agree with a reload of the same data.

Run the full [controller](../scripts/agent_demo.py) with Rust and Python 3 from the checkout root. It builds the CLI, checks each diagnostic, applies two targeted edits in memory and compares the edited source with the supplied snapshots. It checks every historical value and gap against separate Python arithmetic. The example uses no model API, credentials or Python extension.

```sh
python3 scripts/agent_demo.py
```

Add `--out ../agent-evidence` to write each unmodified CLI response and a `steps.json` command log to a **new** directory. Use `--cli PATH` for a trusted prebuilt binary. Standard output contains one JSON summary per step. The controller exits successfully only if it reproduces both the original problems and their resolution. Run `cargo test --locked --features cli --test agent_demo` for the [Rust regression](../tests/agent_demo.rs).

### 1. Fix the call

Start with [the first draft](../examples/agent/typo.locus). The sample starts at 00:00 UTC with three full five-minute intervals. The `BARPOS` guard is specific to that alignment. A production host must supply the actual trading session and check coverage.

```locus
Five := REQUEST("", "5", C, "LIVE");
Avg: MAA(C, 4);
Above: IF(BARPOS >= 4, Avg > Five, NA);
```

For manual inspection use the following commands in the same POSIX shell with the default Cargo target directory. The first check intentionally returns exit 3. Continue with the signature lookup.

```sh
cargo build --locked --features cli --bin locus-formula
lf=target/debug/locus-formula
d=examples/agent
"$lf" check "$d/typo.locus" --json
"$lf" functions MA --json
"$lf" check "$d/developing.locus" --json
```

The first diagnostic is `UNKNOWN_FUNCTION` at line 2, column 6. The requested arithmetic mean matches `MA(x, n)`. Change `MAA` to `MA`. The [second draft](../examples/agent/developing.locus) compiles.

### 2. Find the signal change

```sh
"$lf" run "$d/developing.locus" --input "$d/bars.csv" --clock utc-1m
"$lf" verify "$d/developing.locus" --input "$d/bars.csv" --clock utc-1m
```

The batch result matches the arithmetic reference. The replay exits 5 with `REPLAY_DIFFERENCE` and `verdict=WARNING`. In version 0.1.0-alpha.3, `live-replay.json` contains the following `differences.first.closeVsHistory` object.

```json
{"absoluteError":1.0,"actual":0.0,"actualConfirmed":true,"bar":5,"columnIndex":1,"expected":1.0,"expectedConfirmed":true,"output":"above","relativeError":1.0,"time":1735689900000}
```

Bar 5 opened at 00:05 UTC. Its four closes are 12, 13, 14 and 18. Their mean is 14.25. The historical reference has the completed 00:00–00:05 close of 14, so `14.25 > 14` yields 1. The explicit `"LIVE"` request sees the developing 00:05–00:10 close of 18, so `14.25 > 18` yields 0. Both confirmation flags refer to the **one-minute** candle.

There are six different output cells for direct closes against history and the same six for closes after previews against history. The two live paths agree. This isolates a timing choice in the formula. Developing delivery is useful when the author wants to follow an open interval. The request here specifically requires completed intervals.

### 3. Verify the timing change

Remove just the `"LIVE"` argument to use confirmed delivery in the [final formula](../examples/agent/confirmed.locus).

```locus
Five := REQUEST("", "5", C);
Avg: MA(C, 4);
Above: IF(BARPOS >= 4, Avg > Five, NA);
```

```sh
"$lf" check "$d/confirmed.locus"
"$lf" run "$d/confirmed.locus" --input "$d/bars.csv" --clock utc-1m
"$lf" verify "$d/confirmed.locus" --input "$d/bars.csv" --clock utc-1m
"$lf" check-repaint "$d/confirmed.locus" --input "$d/bars.csv" --clock utc-1m
```

Both replay checks return `PASS` and exit 0. The [CLI report](cli.md) keeps these observations separate.

| Evidence | What happened |
|---|---|
| `observations.first.previewChanged` | On bar 3 the mean moves from 11.25 to 11.5 during previews. The sample has 13 changed preview cells. |
| `observations.first.previewToCommit` | On bar 4 the first five-minute close becomes available. The signal moves from missing to 0. Three cells change at confirmation. |
| `differences` | Zero mismatches across tested paths. The 14 shorter prefixes cover 210 output positions including gaps. |
| `warmupSensitivity` | Restarting at bar 7 changes which inputs and bar indexes are available. This sample is `SENSITIVE` to that restart. |

Use `sampleSha256` to verify the same parsed input across replays and `sourceSha256` to identify the two formulas. The verdict covers these particular rows, clocks and updates. There is no general guarantee about future data access, other calendars or other tick sequences.

## Prepare a local Hub example

The multi-clock example uses features outside the restricted [Hub profile](hub.md). For a package, start a separate task using the current high and the mean of the last four closes. The mean must be missing until the fourth bar. Both series may move during a candle.

Run the following walkthrough from the project root with a trusted Python 3 interpreter. The controller uses the Python standard library and the [CLI](cli.md). It exercises the JSON protocol an editor or agent would use. For in-process execution use the native Python SDK.

```sh
cargo build --locked --features cli --bin locus-formula
```

### Compile, repair and check behavior

The first formula contains a deliberate typo. The repair is specific to the requested arithmetic mean. Another operation such as exponential smoothing would require a different choice. Run both Python blocks in the same session.

```python
import json
from pathlib import Path
import subprocess

cli = Path("target/debug/locus-formula").resolve()

def call(*args, source="", expected_exit=0):
    process = subprocess.run(
        [str(cli), *args, "--json"],
        input=source, text=True, encoding="utf-8",
        capture_output=True, timeout=10, check=False,
    )
    report = json.loads(process.stdout)
    if (process.returncode != expected_exit or report["schema"] != 1
            or report["success"] != (expected_exit == 0)):
        raise RuntimeError(process.returncode, report["diagnostics"])
    return report

bad = "Hi: H;\nAvg: MAA(C, 4);\n"
issue = call("check", "-", source=bad, expected_exit=3)["diagnostics"][0]
assert (issue["code"], issue["line"], issue["column"]) == ("UNKNOWN_FUNCTION", 2, 6)
print(issue)

signature = call("functions", "MA")["functions"][0]
assert signature["signature"] == "MA(x, n)"
source = bad.replace("MAA(", "MA(", 1)
checked = call("check", "-", source=source)
assert [column["key"] for column in checked["outputs"]] == ["hi", "avg"]

sample = call("run", "-", "--input", "examples/bars.csv", source=source)
assert [row["values"][1] for row in sample["rows"]] == [None, None, None, 12.25]
for command in ("verify", "check-repaint"):
    evidence = call(command, "-", source=source)
    assert evidence["status"] == "sample_agrees"
    assert evidence["columns"][1]["firstFinite"] == 3
    print(command, evidence["findings"], evidence["differences"])
```

The four closes are 10, 12, 14 and 13. Their mean of 12.25 is a separate arithmetic check. The 256-bar replay then checks state transitions on a longer synthetic series.

On exit 5, examine `differences.first`, `observations` and `findings`. Preserve the original formula and triggering input. A developing higher-period request can intentionally differ from a reload. Switching it to confirmed delivery would change the indicator's semantics. Review the intended timing before editing. On exit 4, supply the required host or correct the input or resource issue. Avoid retrying an unchanged job.

### Create and validate a local package

This continuation builds a complete **fictional** directory using the metadata shape in [examples/hub](../examples/hub/README.md). Its simulated identity, rights, license and submission ID must never be used for a real submission. The directory is removed after validation. Numeric expectations come from the raw candles and a separate implementation of the calculation.

```python
import hashlib
from tempfile import TemporaryDirectory

inspection = call("hub", "inspect", "-", source=source)
bars = inspection["bars"]
tests = []
for i in (0, 3, 63, 64, 95, 96, 255):
    expected = {"hi": bars[i]["high"]}
    if i >= 3:
        expected["avg"] = sum(b["close"] for b in bars[i-3:i+1]) / 4
    for key, value in expected.items():
        tests.append(dict(output=key, bar=i, value=value, tolerance=1e-9))

metadata = json.loads(Path("examples/hub/manifest.json").read_bytes())
metadata.update(
    id="example-fixture/high-mean",
    name={"en": "High and mean", "zh": "最高价与均线"},
    summary={"en": "High and four-close mean", "zh": "最高价与四根收盘均价"},
    usage={"en": "The mean starts on bar four.", "zh": "均线从第四根开始显示。"},
    changes={"en": "Initial fixture", "zh": "首个测试样本"},
    tags=["mean", "high"], category="trend", placement="MAIN",
    params=inspection["params"], outputs=inspection["outputs"],
    sourceSha256=hashlib.sha256(source.encode("utf-8")).hexdigest(),
)
files = {
    "manifest.json": json.dumps(metadata, ensure_ascii=False) + "\n",
    "indicator.locus": source,
    "tests.json": json.dumps({"fixture": "wave-v1", "checks": tests}) + "\n",
    "README.md": "High and four-close mean. Fictional fixture only.\n最高价与四根收盘均价。仅供测试。\n",
    "CHANGELOG.md": "1.0.0 Initial fixture. 首个测试样本。\n",
}
with TemporaryDirectory() as folder:
    for filename, contents in files.items():
        Path(folder, filename).write_bytes(contents.encode("utf-8"))
    review = call("hub", "validate", folder)
    assert review["passed"] and review["checks"] == 13
    print(review["id"], review["checks"], review["digest"])
```

For actual review, retain exact source, parameters, input bytes and report together with the artifact hash from `version`. Create fresh author-provided metadata, record the origin of each dependency and get explicit rights and publication decisions. See [the Hub contract](hub.md) for profile limits and the responsibilities of the registry.

## Integrating the loop

- Allowlist executable paths, commands and arguments. Keep generated source on stdin. Never interpolate source, diagnostic messages or package metadata into a shell command.
- Cap attempts, input bytes and captured output. Fail closed on timeouts, truncated JSON, unsupported schemas or unexpected exits. The small walkthrough buffers output in memory. Run untrusted jobs with [additional process isolation](../SECURITY.md).
- Preserve counterexamples. Changing an expected value to match the implementation removes an independent check.
- Report the sample size, confirmed versus live assumptions and untested outputs. Extend the sample when warmup hides part of the result. Agreement on one sample leaves other inputs and tick paths open.
