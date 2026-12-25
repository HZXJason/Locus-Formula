# WebAssembly and browser integration

The browser and Node adapters run the Rust formula compiler and streaming engine in WebAssembly. The demo uses a separate worker, a canvas chart, system fonts and deterministic synthetic candles. The JavaScript source has no third-party package dependencies. The Rust dependencies and the required bindgen version are pinned in the workspace.

## Build from this checkout

Use Rust 1.100 or newer, Node 22 or newer and a POSIX shell. Run these commands from the repository root. Installing tools and uncached crates needs internet access. Running the resulting document does not.

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --locked --version '=0.2.130'
web/build.sh
node --test web/test.mjs
```

Open **web/dist/index.html** directly. This self-contained document includes the WASM binary, worker, UI, project notice and dependency notices. Copying that single file to another local directory works. Use **Docs → Notices** to inspect the rights statements. A [prebuilt offline package](https://github.com/HZXJason/Locus-Formula/releases/download/v0.1.0-alpha.2/Locus-Formula-Playground.zip) includes the notices and Rust library inventory. Keep them with the page when distributing it.

The generated wasm-bindgen declarations reference `Symbol.dispose`. Use TypeScript 5.2 or newer with the disposable library declarations. The public wrappers expose `dispose()`. Call it when a program or stream is no longer needed.

For development, serve the modules from a loopback static server. Run the following command from the repository root, then open [the local Playground](http://127.0.0.1:8080/playground/). Rebuild after editing Rust, the project notices or the bundled page.

```sh
python3 -m http.server 8080 --bind 127.0.0.1 --directory web
```

The static host must serve JavaScript modules with a JavaScript content type and the WASM resource as `application/wasm`. The local document has a restrictive content policy. Its hashed main script imports embedded modules, and a blob worker compiles the bundled WASM bytes. Running the unbundled module entry directly from `file://` may fail browser origin checks.

## Try an update

1. Start with **EMA crossover**. The page compiles and runs 96 five-minute candles. Point at a candle to read the values, or select **Values** to see the whole result.
2. Click **Preview**, then **Update**. Two ticks revise the same next candle. The count of closed bars stays at 96.
3. Click **Close bar**. The sample supplies the final OHLCV for candle 97. The replay position advances once.
4. Click **Verify**. The dialog compares your last preview, the actual close and the final row of a fresh historical run. For the unchanged example, the fast EMA moves from about 144.72109 to 144.64909. The historical value agrees with the close.
5. Choose **View evidence** for the full report. **Copy JSON** puts the report on the clipboard, or selects it for manual copying if access is denied. Review parameter values and diagnostics before sharing.
6. Dismiss the dialog, click **Reset**, then **Next bar**. The result for the example matches step 3. The slider selects a closed prefix. Reset preserves the code and current overrides.
7. Edit a period or change the source and press **Run** (Cmd/Ctrl + Enter). Changing source clears overrides. A compiler error points to a one-based line and column. The SDK button generates Python and Rust examples for the current source.

The chart displays up to six numeric outputs in order. It treats observed 0/1 series as markers and puts outputs far from price on a shared second scale. Candles, price deltas and time labels describe the host sample. The chart uses its own palette and treats plots as unshifted numeric series. The table contains every numeric output. Missing values appear as dashes. Script drawings, styling and precise plot offsets require a host renderer. External data, independent request clocks and library registration need a Rust host. Pine input is a subset.

## Reading evidence

The worker runs the same Rust verification routine as CLI `verify` with a supplied single stream. It compares history against direct closes, closes after three simulated updates per candle, prefixes with a fixed start, a corrected input and a reset. Your manual chart remains open at its original position. Simulated preview changes are observations. The later-start experiment reports warmup and seed sensitivity separately. An EMA can agree for every fixed-start path and still depend on its seed.

The unchanged 97-bar example in the walkthrough tests 16 shorter prefixes. The manual comparison covers only your **latest** close. A changed preview is expected. Inspect the exact numbers in JSON since the table rounds the display. A fresh **Run**, a seek or a reset starts a new history and clears the manual trail.

| Formula | Outcome on the initial 96 bars | Interpretation |
|---|---|---|
| Default EMA crossover | `PASS` | The paths compared agree within tolerance on this sample |
| `Tail: BARSTATE.ISLAST;` | `FAIL` | Each new prefix has a different last bar. This changes the series when reloaded |
| `Slow: MA(C,500); Price: C;` | `WARNING` | Price can be compared. The slow series has no finite result yet |
| `Slow: MA(C,500);` | `INCONCLUSIVE` | No output can be numerically checked |

The Playground JSON contains a summary `verdict` and the unmodified simulated verdict in `report.verdict`. When a manual close exists, `report.observedClose` records the row, differing keys and its own verdict. Missing or divergent evidence in that separate check prevents an overall pass. The final simulated close lives in `report.lastClose`. Source and sample digests identify the run. Retain the original formula text separately.

To reproduce the `playground-5m-v1` sample, use [synthetic and tick](../web/playground/presets.mjs). Generate `synthetic(report.bars)`, load the first `initialClosedBars` candles as history, then iterate `previewsPerManualClose`. A count of k means feeding `tick(bar, 1)` through `tick(bar, k)` before `close(bar)`. Zero is a direct close. For a CLI comparison, supply the generated candle array to `verify --input` with the same source and overrides. The CLI simulates its own updates, without the extra manual trace. The synthetic five-minute grid uses the single-stream model.

## Embed the module

Import `web/index.js` alongside its generated `web/pkg` directory. In the browser, `await init()` loads the WASM resource relative to the module. This Node example reads it from disk instead. Run from the checkout root.

```sh
node --input-type=module <<'JS'
import { readFileSync } from "node:fs";
import init, { Program, capabilities, validate } from "./web/index.js";
await init({ module_or_path: readFileSync("./web/pkg/core_bg.wasm") });
const source = "Fast: EMA(C, 9); Slow: EMA(C, 21);";
const report = validate(source);
if (!report.valid) throw new Error(JSON.stringify(report.error));
const plan = new Program(source);
const stream = plan.engine();
try {
  const bar = {time: 1736928000000, open: 10, high: 12, low: 9, close: 11, volume: 4};
  console.log(capabilities().version, stream.outputs);
  console.log(stream.history([bar]));
  const next = {...bar, time: bar.time + 60000};
  console.log(stream.update(next));
  const final = {...next, close: 12};
  const closed = stream.close(final);
  const evidence = plan.verify([bar, final], closed);
  console.log(evidence.verdict, evidence.observedClose);
  console.log(stream.health);
} finally {
  stream.dispose();
  plan.dispose();
}
JS
```

See [the TypeScript declarations](../web/index.d.ts) for the API. Compile once with `new Program(source, overrides)` to start independent streams. For one stream use `new FormulaEngine(source, overrides)`. Only supply declared keys from `validate(source).params`. A valid parse may still require external data at instantiation. Call `dispose()` on each program and engine when done. Existing streams survive disposal of their program.

- `history(bars, lastClosed = true)` replaces the stream. With `false`, its final candle is provisional. Use strictly increasing integer UTC Unix milliseconds and finite numeric OHLCV. The object API returns rows with `time` and ordered `values` containing numbers or `null`.
- `historyPacked(data, lastClosed = true)` takes row-major `Float64Array` records of time, open, high, low, close and volume. The returned array has one row per input and one value per output without timestamps. Missing values are NaN. This reduces JS object allocation. The binding still copies arrays across the WASM boundary.
- `update(bar)` and `close(bar)` take full candles. Both return a row or `null` for an ignored event. Close a pending candle explicitly before advancing. Use `reset()` to clear the stream while retaining the plan. Corrections to confirmed candles require replay.
- `program.verify(bars, observedClose?)` takes 1 to 4,096 closed candles, subject to the shared result-cell and operation budgets. It returns replay evidence even when the paths disagree. Invalid data, missing host bindings and admission failures can throw. The optional row must match the last time and output width. Check its verdict separately. The Rust comparison requires matching gaps and applies the same absolute and relative tolerances as the [CLI](cli.md).
- `capabilities()` reports the version and default admission budgets. Inspect `stream.health` for committed count, prefix dependence and recoverable runtime diagnostics.

## Isolation, tests and measurement

Direct SDK calls are synchronous. Use a dedicated worker when accepting interactive input. The Playground limits edits to 32,768 UTF-16 units and samples to 168 bars. **Cancel** and the 5-second deadline terminate the worker. Another **Run** creates a fresh instance. A worker does not guarantee a hard memory ceiling. Host untrusted batches with process-level isolation, timeouts and memory controls. No user formula is uploaded, and the example needs no login or analytics.

```sh
BROWSER_BIN=google-chrome node web/browser.mjs
node web/bench.mjs multi 100000
node web/bench.mjs > wasm-bench.jsonl
```

The browser test launches an isolated Chromium profile, checks the standalone document and static server, and exercises replay, all four sample verdicts, parameter changes, locale, cancellation, a simulated silent worker and error recovery. It captures the copy payload in memory without changing the system clipboard. Set `SCREENSHOTS` to a local output folder for captures.

The benchmark starts a separate Node process per workload. It records WASM startup, first and warm program creation, instantiation, replay, same-bar previews and commits in nanoseconds. Each history path has one initial and seven warm iterations, with nearest-rank median and p95. Packed replay includes JS ↔ WASM transfer and Rust row conversion. Object replay also includes JS packing and result objects, measured through 100,000 bars. Peak RSS includes the Node process and all allocations in the case. Linear memory is sampled at the end. These measurements exclude rendering and worker messaging. The Playground status measures the latest worker operation, including validation and engine construction on Run, excluding engine module initialization, message transport and rendering.
