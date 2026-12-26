# CLI reference

The CLI compiles formulas, runs OHLCV rows and compares execution paths on a supplied sample. It runs offline. All commands emit JSON, including help and errors.

## First run

Build once from the repository root. The examples use a POSIX shell and Rust's default target directory. To build without network access after caching dependencies, add `--offline` to the Cargo command.

```sh
cargo build --locked --features cli --bin locus-formula
lf=target/debug/locus-formula
"$lf" version
"$lf" check examples/basic.locus
"$lf" run examples/basic.locus --input examples/bars.csv --params '{"n":2}'
"$lf" verify examples/basic.locus
"$lf" check-repaint examples/basic.locus
```

The input in [basic.locus](../examples/basic.locus) changes the moving average window. With `n=2` the first column is `[null, 11, 13, 13.5]`. The second is the high minus the low of each candle.

## Commands

| Invocation after `locus-formula` | Result |
| --- | --- |
| `check SOURCE [--params JSON]` | Compiled parameters, output metadata, requests, feeds, chart requirements and resource estimates |
| `run SOURCE --input BARS [--params JSON] [--clock utc-1m]` | Closed historical rows, outputs and execution statistics |
| `verify SOURCE [--input BARS] [--params JSON] [--clock utc-1m]` | Numeric replay comparisons, sample coverage and first differences |
| `check-repaint SOURCE [--input BARS] [--params JSON] [--clock utc-1m]` | Verification with an extra control for repeated previews and source hints on compilation errors |
| `functions [NAME]` | [Selected signatures](functions.md) and a standalone example for each entry |
| `capabilities` | Language, host model, limits, fixture and Hub policy versions |
| `version` | SDK version and SHA-256 of the executable file |
| `hub inspect SOURCE` | Preview the [Hub series profile](hub.md), synthetic candles and numeric outputs |
| `hub validate PACKAGE` | Check a local Hub directory and return computation evidence |
| `--help` | Command summary |

Pass `--json` explicitly if desired. Use `--output NEWFILE` to create a report in a trusted directory. Creation is exclusive. If the file already exists, the CLI leaves it alone and emits an IO error on stdout. The file receives formula failures as well as successes. An argument or file error can leave the error on stdout instead. Check the exit status before consuming any file and discard partial writes. `--output -` selects stdout.

Use `-` for the source **or** the bars. Standard input can supply one of them. In automated jobs pass formula text as data on stdin and use a fixed executable path. See [the coding-agent walkthrough](agents.md).

```sh
printf '%s\n' 'Mean: MA(C, 3);' | "$lf" check -
printf '%s\n' '[{"time":0,"open":9,"high":11,"low":8,"close":10,"volume":0}]' |
  "$lf" run examples/basic.locus --input -
"$lf" functions SMA
"$lf" capabilities
```

The function reference is curated. `NOT_IN_REFERENCE` means lookup failed. Compile the formula to check actual language support. A successful `check` establishes compile-time validity. A host may still need to bind dependencies before execution.

## Input and output

Use UTF-8. `--params` takes a JSON object keyed by the compiled `params[].key`. Use a parameter's declared type and constraints. JSON objects with duplicate keys fail, including keys that differ only in their escape spelling.

The first non-whitespace `[` or `{` selects JSON decoding. Supply a nonempty array of named objects. CSV uses a header row, with surrounding whitespace trimmed. Both formats require exactly these six fields.

```csv
time,open,high,low,close,volume
1735689600000,9,11,9,10,100
1735689660000,10,13,10,12,120
```

- `time` is the opening timestamp, an integer in UTC epoch milliseconds in the inclusive range ±8,640,000,000,000,000. Times must increase strictly.
- Prices and volume must be finite. Low and high enclose both open and close. Volume may be zero and cannot be negative.
- `rows[i].time` repeats the timestamp. `rows[i].values[j]` corresponds to `outputs[j]`. Indexes start at zero. A missing numeric result is JSON `null`. This can reflect warmup, a conditional gap or undefined arithmetic. Inspect the formula to tell these cases apart.
- `check.usage.warmup` is the compiler estimate. `recommendedWarmupBars` is the engine's replay recommendation. Neither predicts the first finite value for every output. A recursive indicator can depend on earlier history even after its first finite value.

### Clock selection

A data file defaults to `single-stream`. Explicitly select `--clock utc-1m` to aggregate continuous one-minute bars. They must open on minute boundaries with no gaps. The synthetic verification sample automatically uses this clock.

```sh
printf '%s\n' 'Five: REQUEST("", "5", C);' | "$lf" check-repaint -
```

This model uses a synthetic local chart. It supports same-symbol fixed periods of whole minutes dividing a UTC day. A five-minute confirmed close first appears at bar 4 on an aligned sample. Cross-symbol requests, nested dependency clocks, special sessions, price adjustments, external feeds, observed receipt times and chart display data need a host that supplies them. Use the Rust API for those cases. The CLI does not fetch data.

## Reading a replay report

Without `--input`, verification uses `wave-v1`, a 256-bar deterministic series that includes a zero-volume plateau. All supplied bars are treated as closed for the history baseline. Both verification commands evaluate the same numeric comparisons, with one extra control in `check-repaint`.

| Evidence key | Experiment |
| --- | --- |
| `closeVsHistory` | Close each candle on a fresh stream and compare against batch history. |
| `previewThenCloseVsHistory` and `previewThenCloseVsDirect` | Start a candle at its open with zero volume. Preview its final OHLCV twice and close it. Compare the close against history and against direct closes. |
| `repeatedPreview` | Compare the two identical final previews. |
| `repeatedPreviewClose` | In `check-repaint` only, compare closes against a stream that received the final preview once. |
| `duplicateAccepted` | Attempt another close and a stale preview after confirmation. |
| `prefixVsFull` | Recompute shorter histories and compare every retained row. Up to 32 bars, test every proper nonempty prefix. For longer inputs, see the exact `prefixLengths` tested. |
| `changedBeforeCorrection` | Edit one middle candle and compare results strictly before the edit. The report records both input versions. |
| `resetVsHistory` | Reset and replay the unchanged history after the other experiments. |
| `clockPublication` | For each supported higher period, compare an independent confirmed-close request against UTC bucket boundaries, starting at the first complete bucket opening. |

Two finite results agree when `abs(a - b) <= 1e-10 + 1e-10 * max(abs(a), abs(b))`. Two missing values agree. Missing and finite values differ. `differences.counts` counts mismatches by experiment, generally one per cell. `differences.first` records the first mismatch in each experiment. The `expected` value is the comparison baseline. It can itself be wrong. Verify arithmetic against an independent reference.

Read `observations` separately. Changes between opening and final previews are ordinary intrabar motion. A change on or after a revised candle can be a valid response to corrected data. Neither alone fails verification.

- `status=sample_agrees` requires agreement on the tested paths and at least one finite output value. Check `columns` for `firstFinite`, `missing`, `maxAbs` and `plotOffset`. `untested_output` or `no_complete_bucket` can accompany a passing report.
- `status=differences` identifies a case for review. A live higher-period value may change on reload. A formula using the last-bar phase may change at a prefix boundary. Intrabar state can intentionally count repeated ticks.
- `status=inconclusive` can accompany a missing host binding or an entirely missing sample. Compilation or validation can stop earlier. Inspect `diagnostics` on every failure.
- `hints` are token observations. A lookahead option can be legal with a lagged input. Unsafe future access detected at binding returns `FUTURE_DATA_RISK`. Negative plot offsets may draw a valid number on an earlier candle. `drawn_in_past` flags this placement separately.
- `confirmedClockProbes` checks the delivery time of a simple close in the same clock model. It cannot establish the correctness of every child expression, exchange calendar or vendor timestamp.

For a reproducible reload difference, run the following command. Expect exit 5. At bar zero the confirmed historical value is missing while the developing request sees 107.78.

```sh
printf '%s\n' 'Five: REQUEST("", "5", C, "LIVE");' | "$lf" check-repaint -
```

The evidence covers numeric rows on the reported sample. Other data, untested prefixes, different tick paths, graphics, alerts and provider corrections can behave differently. No result proves universal freedom from repainting.

## Verdict and reproduction

The schema 1 fields `status`, `success` and exit codes keep their original meanings. `verdict` adds an interpretation. For `check` a PASS covers compilation only. A malformed invocation can stop before the experiment starts. For `verify` and `check-repaint`, inspect both the exit code and the report.

| Verdict | How to use it |
|---|---|
| `PASS` | The sampled comparisons agree and the report has no coverage or placement finding. Check arithmetic separately |
| `WARNING` | Review a partially untested result, displaced plot or live request. When replay agrees, coverage or placement warnings keep exit 0 and `success=true`. A delivery-only disagreement still has `status=differences`, exit 5, `success=false` and a warning diagnostic to preserve the strict equality contract |
| `FAIL` | A compilation or execution failure, or an equality that failed during the replay. A script using the last-bar phase can intentionally fail a prefix equality. Inspect the trigger before diagnosing a defect |
| `INCONCLUSIVE` | No finite sample and no observed disagreement, insufficient resources, a blocked future-risk pattern or unavailable evidence |
| `UNSUPPORTED` | A required data binding, grid or output is outside this host profile |

A gap on one path and a number on another count as a difference even with zero finite pairs. For example, a realtime-only plot can yield null on every historical bar. An observed mismatch still takes precedence over the missing-history finding. See [the replay example](verification.md).

The `core` object in `capabilities` reports `sourceBytes`, `bufferBytes` and inclusive `minTimeMs` and `maxTimeMs`. Schema 1 retains `source_bytes` and `buffer_bytes` as aliases for existing callers.

Identify an experiment by `engineVersion`, `sourceSha256` of the exact UTF-8 text, `params` overrides, `fixture`, `clock` and `sampleSha256`. For the latter, hash the concatenation of each signed 64-bit opening time and five IEEE-754 binary64 fields O,H,L,C,V, all little-endian. Use `version` to pin the executable separately. Supply your own recognized files for the `<source>` and `<bars>` tokens in `reproduce.argv`. Pass an argument list to a trusted executable. Never interpolate report contents into shell text. Retain the original bytes and data locally.

`coverage` counts candles and events. `differences.comparedCells` includes missing values. `finitePairs` requires two numbers. First differences name the output and chart confirmation phases. The requested parent may still be developing. `absoluteError` is the magnitude of the difference and `relativeError` divides it by the larger magnitude. Undefined errors are null. `observations.previewToCommit` reports changes when confirmation itself matters.

`warmupSensitivity` starts halfway through the input and compares only overlapping timestamps. Inspect `missingDifferences`, `finiteDifferences`, `first` and `lastDifferentBar` per output. A shifted seed, truncated window, state machine or reset counter can all cause differences. The origin trial uses remaining credits and reports its own inconclusive status if it cannot run. It never changes the same-origin verdict. See [the worked example](verification.md).

## JSON schema 1 and exit status

Stdout contains one JSON object and a newline when no output file is requested. A successful report has `schema: 1`, `success: true`, `engineVersion` and an empty `diagnostics` array. Command-specific fields are at the top level. A failure can still carry measurements. Match on codes, preserve unfamiliar fields and reject unsupported schema versions. Formula coordinates are one-based. Bar and column indexes in replay evidence are zero-based.

```json
{
  "schema": 1,
  "engineVersion": "0.1.0-alpha.3",
  "success": false,
  "diagnostics": [
    {"severity": "error", "code": "UNKNOWN_FUNCTION", "message": "Unknown function 'MAA'", "line": 2, "column": 6}
  ]
}
```

| Exit | Meaning | Selected codes |
| --- | --- | --- |
| 0 | Command succeeded | Empty diagnostics |
| 2 | Usage, input format, lookup or I/O failure | `USAGE`, `ENCODING`, `JSON`, `CSV`, `EMPTY_INPUT`, `IO`, `NOT_IN_REFERENCE` |
| 3 | Compilation or parameter error | `UNKNOWN_FUNCTION`, `UNKNOWN_IDENTIFIER`, `COMPILE_LIMIT`, `COMPILE_ERROR`, `INVALID_INPUT` |
| 4 | Runtime, host, data or resource error | `INVALID_BAR`, `TIME_ORDER`, `CLOCK_GRID`, `HOST_REQUIRED`, `RESOURCE_LIMIT`, `FUTURE_DATA_RISK`, `RUNTIME_ERROR`, `EXECUTION_ERROR` |
| 5 | Verification or Hub check failed | `NO_FINITE_SAMPLE`, `REPLAY_DIFFERENCE`, `EVENT_LOST`, `HUB_PACKAGE`, `HUB_POLICY`, `HUB_EXPECTATION` |

## Bounds and trust

Use `capabilities` to query the build. General commands cap source at 256 KiB, parameter JSON at 32 KiB, bar data at 32 MiB, input at 100,000 candles, verification at 4,096 candles and a result matrix at 1,000,000 cells. A planning check limits the estimated root instruction count across replay paths to 100 million. This estimate omits costs such as compilation, child clocks, clock probes and data-dependent loops. The engine also enforces its own budgets.

The host opens only explicitly supplied data paths and reads its executable to report build identity. It rejects symlinks at input filenames and requires regular files. Parent directories, concurrent mutation and substituted binaries remain trust boundaries. A formula does not get filesystem or network access through these commands. For untrusted jobs, enforce process-level CPU, memory and time limits, isolate credentials and network access, and mount an immutable input snapshot. See [security guidance](../SECURITY.md).
