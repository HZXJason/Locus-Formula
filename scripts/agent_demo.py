"""Replay a deterministic coding-agent repair with the real CLI and no SDK."""

import argparse
import csv
import hashlib
import json
import struct
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CASE = Path("examples/agent")
BARS = CASE / "bars.csv"
CLOCK = ("--input", BARS.as_posix(), "--clock", "utc-1m")


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def build():
    messages = subprocess.check_output(
        [
            "cargo",
            "build",
            "--locked",
            "--features",
            "cli",
            "--bin",
            "locus-formula",
            "--message-format=json-render-diagnostics",
        ],
        cwd=ROOT,
    )
    for line in messages.splitlines():
        artifact = json.loads(line)
        if artifact.get("executable") and artifact["target"]["name"] == "locus-formula":
            return artifact["executable"]
    raise RuntimeError("Cargo did not report the CLI executable")


def reference():
    """Recompute the two outputs from the aligned sample, independently of Rust."""
    closes, history = [], []
    sample = hashlib.sha256()
    with (ROOT / BARS).open(encoding="utf-8", newline="") as stream:
        for i, row in enumerate(csv.DictReader(stream)):
            t = int(row["time"])
            require(t == 1735689600000 + i * 60000, "Unexpected time grid")
            fields = [float(row[k]) for k in ("open", "high", "low", "close", "volume")]
            sample.update(struct.pack("<q5d", t, *fields))
            closes.append(fields[3])
            avg = sum(closes[-4:]) / 4 if i >= 3 else None
            complete = len(closes) // 5
            above = int(avg > closes[complete * 5 - 1]) if complete else None
            history.append({"time": t, "values": [avg, above]})
    require(len(history) == 15, "Expected three complete five-minute intervals")
    return sample.hexdigest(), history


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, help="Use a trusted prebuilt binary")
    parser.add_argument("--out", type=Path, help="Save full reports in a NEW directory")
    options = parser.parse_args()
    cli = options.cli.resolve() if options.cli else build()
    if options.out:
        options.out.mkdir()
    sample_hash, history = reference()
    steps = []

    def call(name, *args, code=0):
        command = [*args, "--json"]
        result = subprocess.run(
            [cli, *command], cwd=ROOT, capture_output=True, timeout=20, check=False
        )
        report = json.loads(result.stdout)
        require(
            result.returncode == code
            and not result.stderr
            and report["schema"] == 1
            and report["success"] is (code == 0),
            (name, result.returncode, report.get("diagnostics")),
        )
        if "sourceSha256" in report:
            digest = hashlib.sha256((ROOT / args[1]).read_bytes()).hexdigest()
            require(report["sourceSha256"] == digest, "Different source")
        if options.out:
            (options.out / (name + ".json")).write_bytes(result.stdout)
        step = {"step": name, "argv": command, "exit": result.returncode}
        for key in (
            "engineVersion",
            "engineBuildSha256",
            "verdict",
            "diagnostics",
            "reason",
            "sourceSha256",
            "sampleSha256",
        ):
            if key in report:
                step[key] = report[key]
        if "differences" in report:
            require(report["sampleSha256"] == sample_hash, "Different sample")
            step["first"] = report["differences"]["first"].get("closeVsHistory")
            step["counts"] = report["differences"]["counts"]
            step["observations"] = report["observations"]["counts"]
        steps.append(step)
        print(json.dumps(step), flush=True)
        return report

    call("version", "version")
    typo, live, fixed = [
        (CASE / (name + ".locus")).as_posix()
        for name in ("typo", "developing", "confirmed")
    ]
    bad = call("typo", "check", typo, code=3)
    issue = bad["diagnostics"][0]
    require(bad["verdict"] == "FAIL" and issue["code"] == "UNKNOWN_FUNCTION", issue)
    require((issue["line"], issue["column"]) == (2, 6), issue)
    reference_ma = call("ma", "functions", "MA")
    require(reference_ma["functions"][0]["signature"] == "MA(x, n)", "Check MA")

    # Constrain each repair to a single reviewed edit. Leave the checkout intact.
    repair = (ROOT / typo).read_bytes().replace(b"MAA(", b"MA(", 1)
    require(repair == (ROOT / live).read_bytes(), "Unexpected first edit")
    call("live-check", "check", live)
    before = call("live-history", "run", live, *CLOCK)
    require(before["rows"] == history, "Unexpected historical values")
    warning = call("live-replay", "verify", live, *CLOCK, code=5)
    require(warning["verdict"] == "WARNING", warning["diagnostics"])
    require(warning["diagnostics"][0]["code"] == "REPLAY_DIFFERENCE", "Verify paths")
    first = warning["differences"]["first"]["closeVsHistory"]
    require(
        (first["bar"], first["output"], first["expected"], first["actual"])
        == (5, "above", 1, 0),
        first,
    )
    require("developing_delivery_difference" in warning["findings"], "Review timing")

    # This task explicitly requires the latest completed five-minute close.
    repair = repair.replace(b', "LIVE"', b"", 1)
    require(repair == (ROOT / fixed).read_bytes(), "Unexpected delivery edit")
    call("fixed-check", "check", fixed)
    after = call("fixed-history", "run", fixed, *CLOCK)
    require(after["rows"] == history, "Unexpected confirmed values")
    for action in ("verify", "check-repaint"):
        report = call("fixed-" + action, action, fixed, *CLOCK)
        require(
            report["verdict"] == "PASS" and not report["differences"]["counts"],
            report["differences"],
        )
        require(report["observations"]["counts"]["previewChanged"] > 0, "No movement")
        require(report["confirmedClockProbes"][0]["completed"] == 3, "Check clock")
    if options.out:
        (options.out / "steps.json").write_text(
            json.dumps(steps, indent=2) + "\n", encoding="utf-8"
        )


if __name__ == "__main__":
    main()
