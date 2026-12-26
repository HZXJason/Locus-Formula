# How to verify an indicator

These experiments apply to **0.1.0-alpha.3**. Run them from a full source checkout. The core requires Rust and Cargo. The orchestration script uses Python 3.9+ and its standard library. It builds the Rust CLI from the checkout. It needs no market feed or credentials.

```sh
cargo test --locked
cargo test --locked --features cli
python3 scripts/verify.py
```

The first command exercises the engine, mathematics, clocks and Rust API. The second adds CLI, agent and Hub contracts. The third runs the public Rust and CLI suite, executes examples, creates a separate Rust consumer and runs [the repair case](agents.md). Cache Cargo dependencies before using `CARGO_NET_OFFLINE=true`.

For an end-to-end run, first install [the local Python package with pandas](../python/README.md), [browser build tools](wasm.md) and a compatible Chromium browser. Use a POSIX shell and set `BROWSER_BIN` to that browser executable. Clear general `RUSTFLAGS` if they override target-specific flags. Then run `python3 scripts/verify.py --all` in that Python environment. This adds native Python and array tests, Python examples, the WASM build, Node tests and browser interactions. Performance and package production are separate jobs.

## Four different questions

| Question | Evidence | Limits |
|---|---|---|
| Does an expression match its definition? | A separately written scalar reference over deterministic input, [tests/math.rs](../tests/math.rs) | Applies to the specified formulas, seeds and samples |
| Does a stream agree with its history? | Independent streams and point-by-point comparisons, [tests/verification.rs](../tests/verification.rs), [tests/cli.rs](../tests/cli.rs) | Two paths can share the same numerical mistake |
| Does an existing host retain behavior after extraction? | An additional private migration check on authorized local fixtures | The public commands do not need or reproduce that material. No private cases count toward the numbers below |
| Does this match TradingView? | [Direct input tests](pine.md) establish what this implementation accepts | No independently captured TradingView reference series was used. There is no platform parity claim |

## Numerical reference

```sh
cargo test --locked --test math -- --nocapture
```

The scalar test makes 2,048 candles one minute apart from 2025-01-01 00:00 UTC. For zero-based `i` the close is `72 + cos(0.21*i)*6 + ((17*i)%9)*0.34`. Open is close minus 0.25, high is close plus 0.375 and low is close minus 0.3. Volume is `(13*i)%113`. The reference rescans slices, accumulates volume and computes smoothing from explicit seeds without calling the engine's rolling functions.

| Public experiment | Local result on macOS arm64 with Rust 1.100.0 |
|---|---|
| 23 columns × 2,048 bars | **47,104 cell comparisons**, including 148 expected gaps. All matched, largest observed absolute error about `4.55e-13`. These are output positions within one test |
| Anchored volume weighting | 220 additional rows. Reset every 31 observations and preserve the gap at zero cumulative weight |
| [Recipe directory](../examples/formulas) | 11 scripts, 300 bars each. Reset, preview and close each candle, then require the row to equal the batch result |

A finite scalar reference must have a finite engine result with absolute error at most `1e-9`. An expected gap must be absent. Anchored VWAP uses absolute error below `1e-10`. Error magnitude can vary by processor and math library. The test includes the two SMA forms, arithmetic, weighted and exponential means, RSI, MACD and signal, true range, ATR, bands, both variance divisors, extrema, lag, sum, crossings and volume weighting. The [language guide](language.md) states the seeding conventions.

## Replay an actual discrepancy

```sh
python3 scripts/agent_demo.py
cargo run --locked --features cli -- verify examples/agent/confirmed.locus --input examples/agent/bars.csv --clock utc-1m
```

The [15 candles](../examples/agent/bars.csv) are synthetic. At index 5 the four-minute mean is 14.25. The last completed five-minute close is 14. The developing five-minute close is 18. A comparison against the developing value gives zero live and one after a historical reload. Both formula versions compile after the spelling repair. Selecting confirmed delivery meets the stated requirement that closed signals be reproducible. Keeping live delivery is reasonable if a changing indication is desired.

The core function `verification::verify_sample` accepts a `Program` and a slice of closed bars. It constructs fresh streams so the caller's pending bar is untouched. The CLI and [browser](wasm.md) call this same Rust implementation. The CLI can also supply a synthetic continuous UTC minute clock. With no input file the CLI uses [wave-v1](../src/bin/cli/policy.rs), a deterministic 256-candle fixture with a zero-volume interval.

| Experiment | What is kept fixed | Evidence |
|---|---|---|
| Batch | Order, origin, final OHLCV | Closed reference rows with timestamp and output order |
| Direct closes | Same observations, one at a time | `closeVsHistory` |
| Preview then commit | Open-only preview at zero volume, final OHLCV twice, close once | `repeatedPreview`, `previewThenCloseVsDirect`, `previewThenCloseVsHistory`. Changes from open to final are observations |
| Truncated ends | Same start, shorter prefixes | `prefixVsFull` compares every retained cell at the listed lengths. Every proper nonempty prefix through 32 bars, a selected set thereafter |
| Shifted start | Same end, start at zero-based `floor(n/2)` | `warmupSensitivity` compares the overlap separately. A changed starting state can change the result |
| Data correction and reset | Mutate one candle, check earlier bars, then restore original input | `changedBeforeCorrection` and `resetVsHistory`. A response at or after the edit is expected |
| Repeated tick control | Omit the second identical final preview in a third stream | `check-repaint` adds `repeatedPreviewClose` |
| Higher timeframe | Closed minute buckets and an independent boundary calculation | A separate probe checks a simple confirmed close. It cannot certify every requested expression |

Two absent values agree. For a pair of finite values the replay tolerance is `1e-10 + 1e-10 * max(abs(a),abs(b))`. Absolute and relative differences are reported at the first mismatch of each test. Relative error divides by that same maximum magnitude. Unavailable comparisons use null. `comparedCells` includes gaps and `finitePairs` counts pairs of finite entries. The chart candle can be confirmed while a requested parent is still open.

## When history contains only gaps

```sh
printf '%s\n' '//@version=6' 'indicator("Phase")' 'plot(barstate.isrealtime ? close : na)' | cargo run --quiet --locked --features cli -- verify -
```

On wave-v1 this plot has 256 missing historical values. Both the direct close and the close after previews produce numbers for all 256 candles. The first difference is a missing value versus 107.78 at index 0. Expect `status=differences`, `verdict=FAIL` and exit 5. The script explicitly selects a phase, so the failed equality is explainable. By contrast, `MA(C,500)` alone has no complete window on any of these paths and produces `INCONCLUSIVE`. A difference confined to historical comparisons with a developing request produces `WARNING` and exit 5. Warnings about plot placement or partial coverage with agreement retain exit 0.

## A changed start has its own interpretation

```sh
printf '%s' 'Fast:EMA(C,9); Mean:MA(C,12); Raw:C;' | cargo run --quiet --locked --features cli -- verify -
```

On wave-v1, starting over at index 128 leaves 128 overlapping bars. The moving average loses 11 observations before its first complete window. The EMA starts at a new price and differs beyond tolerance for 77 pairs, last at index 204 in this run. The raw close agrees. The same-origin verdict is `PASS`. Changing the origin can also change counters or cumulative series indefinitely. A short window, missing data or a failed alternate start can leave this secondary check inconclusive.

Read [verdict, diagnostics, and exit status](cli.md) together. A warning can reflect intentional live behavior. A failed equality identifies a concrete observation to investigate. An unbound data dependency, missing sample or blocked future-access pattern provides no positive evidence of leakage. No finite test establishes that an indicator will never repaint.
