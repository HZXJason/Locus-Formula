# Measuring execution cost

Use a release toolchain and an otherwise idle machine. Record the exact source and lockfile, CPU, memory, OS, Rust, Python, dependency and Node versions. Preserve raw samples and rerun the whole workload if there is contention. Each command below is independent. Choose a new file for each run.

```sh
python3 scripts/benchmark.py > native.jsonl
python3 -I python/benchmark.py --sizes 1000 10000 100000 1000000 --repeat 9
node web/bench.mjs > wasm.jsonl
```

The Python benchmark requires a release build of this checkout plus NumPy and pandas. For independent memory high-water marks run each size in its own interpreter. Build the [WASM module](wasm.md) before running Node. Test correctness with [the verification suite](verification.md) first.

| Harness | Cost included | Repetition and interpretation |
|---|---|---|
| [Rust](../benches/engine.rs) | Compilation without retained plans, new engine from an existing plan, row allocation and historical execution, preview, replacement and close | One first compile and 31 more. 31 constructions. First replay and seven warm runs. 10,000 timed live cycles after one initial cycle. Nanoseconds, nearest-rank p95 |
| [Python](../python/benchmark.py) | New source, reuse, lists where practical, NumPy and pandas input normalization and returned arrays or frames, frame preparation and grouped live calls | First measurement, medians and interpolated p95 in ms. Each live sample averages a group of calls. Inspect [adapter notes](../python/README.md) |
| [Node and WASM](../web/bench.mjs) | Module startup, cross-boundary transfer and Rust computation. Packed arrays and a separate object path through 100,000 bars | First and seven warm replays, nearest-rank p95. Excludes the chart, worker and rendering. Details in [WASM](wasm.md) |

The Rust harness runs four cases at 1,000, 10,000, 100,000 and 1,000,000 candles. They cover EMA(9), EMA(9/21), a six-column study and a confirmed five-minute EMA driven by minute candles. Each process validates the live state. The clock case explicitly checks the previous confirmed value during previews and the new value at a rollover.

The wrapper measures peak process RSS where supported on macOS and Linux. RSS includes runtime, inputs and retained pages. WASM linear memory is a different measure. Short timings can be quantized by the local clock. A p95 from seven values is the largest warm measurement. Multi-output definitions, smoothing seeds and conversion costs differ between harnesses. Compare numbers only with all these choices aligned.
