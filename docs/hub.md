# Hub computation contract

This document describes package schema 1, tests schema 1, Locus language 1 and admission policy `hub-series-v1.0`. The [CLI](cli.md) runs a local numerical review. Passing it grants no rights, review status or authorization to publish.

## Try the contract

```sh
cargo build --locked --features cli --bin locus-formula
lf=target/debug/locus-formula
"$lf" hub inspect examples/hub/indicator.locus --json
"$lf" hub validate examples/hub --json
```

[The example](../examples/hub/README.md) is a fictional test package with a three-bar range and a one-bar candle body. Its identity and licensing fields are simulated. The expected report has `passed=true`, 11 checks, `firstFinite.envelope=2` and `firstFinite.body=0`.

Use `hub inspect SOURCE` to obtain `params`, `outputs`, `metadata.header`, the fixture `bars`, computed `series` and resource measurements. Its `tests` field suggests observation points. Derive expected values independently, including boundary cases. See [the coding-agent walkthrough](agents.md) for a complete temporary package built from source and separate arithmetic checks.

## Input directory

`hub validate PACKAGE` takes one unpacked directory. Only the following filenames are accepted. Preserve exact bytes, including a final newline if present. Text files must be nonempty UTF-8 with LF line endings, without BOM, at most 32 KiB each. JSON objects require unique keys. Use regular files. On Unix linked and executable members are rejected.

| File | Contents |
| --- | --- |
| [manifest.json](../examples/hub/manifest.json) | Exact package, author, display, language, output and checksum declarations |
| [indicator.locus](../examples/hub/indicator.locus) | One standalone Locus series formula |
| [tests.json](../examples/hub/tests.json) | Numeric checks on `wave-v1` |
| [README.md](../examples/hub/README.md) | Meaning, usage, timing and limitations |
| [CHANGELOG.md](../examples/hub/CHANGELOG.md) | Version history |
| `preview.png` | Optional, at most 512 KiB. Formula checks its signature bytes and digest. Hub must validate the image itself. |

Use the complete field set in the example manifest. The following rules determine computational compatibility.

- Require `schema=1`, `language=1`, `type="indicator"`, `dependencies=[]` and `capabilities=["series"]`.
- `version` and `minClient` are three-component stable versions. `minClient` is a declared client requirement. The CLI validates its format. The host must separately check the target client version and supported language. The SDK has its own `engineVersion`.
- Preserve the order, keys and values from `hub inspect` for `params` and `outputs`. A parameter declares `key` and `defaultValue`. An output declares `key`, `plotType`, `defaultColor` and `lineWidth` rounded to three decimals. Numeric comparison ignores differences in JSON number spelling. If a display header specifies overlay, `placement` must agree with `MAIN` or `SUB_PANE`.
- Compute `sourceSha256` over the exact source bytes. Set `previewSha256` to the image digest if present and JSON `null` otherwise.
- Include a stable `id` of the form `owner/slug`, submission UUID, owner profile, attribution, rights declaration, category, tags, update date and bilingual names, summaries, usage notes and changes. Formula checks required fields and basic shape. Hub must validate the full registry schema, identity, content and permissions.

Tests schema 1 is implicit. The file has exactly two top-level fields.

```json
{
  "fixture": "wave-v1",
  "checks": [
    {"output": "body", "bar": 0, "value": 0, "tolerance": 0.000001}
  ]
}
```

Provide 1–128 unique output/bar pairs. Use exact compiled keys and integer indexes 0–255. A check passes only when the actual value is finite and `abs(actual - value) <= tolerance`, with finite `value` and absolute `tolerance` in [0, 0.0001]. A missing observation cannot satisfy a numeric check.

## Series policy

The general SDK and ordinary CLI commands remain independent of these submission limits. The [policy module](../src/bin/cli/policy.rs) defines the accepted subset using the engine's lexer and compiler. `hub inspect` is the executable check. For instance, a cross-clock request may be valid for a local application while outside Hub v1.

| Boundary | Limit |
| --- | --- |
| Lexing | 2,048 tokens including line breaks and end of input, 64 characters per identifier, 96 per string |
| Statement | 12 levels of nesting, 128 tokens, 24 operators |
| Inputs | Up to 16 numeric inputs whose compiled min, max and finite positive step are defined. Bounds are within ±1,000,000 and enclose the default. |
| Series | 1–16 outputs including at least one visible series. Up to 16 reference lines. |
| Compilation | 512 operations, 8 MiB estimated streaming state, 2,000 compiler warmup bars and zero collection storage |
| Values | Numeric literal and finite output magnitudes at most 10¹² |

The profile accepts local numeric expressions in the default Locus mode. It excludes Pine input, imported libraries, external data, other clocks, loops, collection storage, events and drawing objects. Static display options and selected numeric plot styles are supported.

`wave-v1` is a deterministic 256-candle synthetic series starting at UTC epoch millisecond 1704067200000 with a 60,000 ms step. Prices use integer cents before conversion. Bars 64–95 have constant prices and zero volume. Movement resumes at bar 96. `hub inspect` returns every input for inspection.

The validator compiles and runs the default profile and, when inputs exist, all minima together and all maxima together. It repeats the default run in another fresh instance and checks exact equality of the numeric series including missing values. This leaves mixed combinations and intermediate values untested. A runtime budget event fails review.

At defaults, every output must produce at least one finite sample except an optional dot or marker series. At least one visible series must have finite data. `firstFinite` measures that observation independently of the compiler's `warmup` estimate. A long warmup can exceed the sample despite fitting the compiler budget.

## Result and identifiers

Each invocation follows the [CLI envelope and exit codes](cli.md). Collect one complete JSON line per package. A successful computation report carries `scope="computation"`, `success=true`, `passed=true`, `reproduced=true`, `id`, `version`, `minClient`, `packageSchema`, `testsSchema`, `language`, `policy`, `fixture` and `engineVersion`. `checks` is a count. Each `results` entry gives output, bar, expected value, actual value, absolute tolerance and pass status. `usage` is the default measurement. `profiles` includes resource counts for every evaluated setting.

For `hub validate` the default series is also checked against fresh closed snapshots of 64, 96, 128 and 255 bars. On a separate stream the opening preview may change. The preview with final OHLCV and the subsequent confirmation must each match the reference for all 256 bars, including gaps, with absolute tolerance `1e-9`. This stricter policy applies only to the restricted submission profile.

On success, `engineReport` contains the closed schema 1 record for the registry. Keep the full CLI line for audit and verify its executable identity and package digest independently. After checking the exit code, schema, `success`, `passed` and `reproduced`, send only the nested record to the registry's report reader, one JSON object per line. It contains the completed `prefixes`, `confirmedBars` and only the three required usage counters. The full CLI envelope contains extra fields that a strict reader rejects. A failed check does not emit an eligible record.

A numeric mismatch returns exit 5 with `HUB_EXPECTATION`, `passed=false` and all measured checks. Package and policy failures can stop before measurement. Reject any missing, incomplete, failed or unsupported report.

All SHA-256 values use lowercase hex.

| Field | Bytes covered |
| --- | --- |
| `sourceSha256` | Exact `indicator.locus` contents |
| `digest` | Compact UTF-8 JSON array of `[filename, sha256]` pairs sorted by ASCII filename, covering every member including the manifest and any image |
| `engineDigest` | Compatibility alias for `digest`. The v1 consumer compares it to the package that reached evaluation. |
| `engineBuildSha256` | Executable file opened at the running CLI's path. This identifies the linked artifact in a trusted installation. |
| `reviewSha256` | Compact UTF-8 computation report before adding `reviewSha256` and the generic `schema`, `success` and `diagnostics` fields. Keep `engineVersion`. The locked Rust build uses `serde_json` object key ordering and float formatting. |

Pin the executable hash independently. For the same bytes, build and environment, repeated local reviews should match. A different executable or JSON serializer can change the review hash. Store the original report bytes and compare a fresh trusted run when in doubt. Digests alone provide no proof of origin.

## Registry responsibilities

Run the trusted binary on an immutable package snapshot in an isolated process with a timeout and memory limit. Enforce the expected engine build, policy, fixture, language and schema versions. Recompute the package digest independently. Ignore reports included by a submitter. Recheck the bytes before release.

Hub owns full metadata and content checks, preview decoding, duplicate detection across packages, owner verification, rights and licensing review, moderation, authorization, signing, distribution and revocation. The CLI has no publication or approval command.
