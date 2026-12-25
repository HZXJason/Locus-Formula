// Each size/formula runs in a fresh Node process to separate peak RSS.
// Times are nanoseconds. Run after web/build.sh on the release artifact.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { arch, cpus, platform, release, totalmem } from "node:os";
import assert from "node:assert/strict";
import init, { Program, capabilities } from "./index.js";

const cases = {
  simple: "Fast: EMA(C,9);",
  multi: "Fast: EMA(C,9); Slow: EMA(C,21);",
  complex: "Fast:EMA(C,9);Slow:EMA(C,21);Momentum:RSI(C,14);Range:ATR(14);Upper:MA(C,20)+2*STDEV(C,20);LongCross:CROSS(Fast,Slow);",
};
const sizes = [1_000, 10_000, 100_000, 1_000_000];
if (process.argv.length === 2) {
  for (const n of sizes) {
    for (const key of Object.keys(cases)) {
      const child = spawnSync(process.execPath, [fileURLToPath(import.meta.url), key, String(n)], { stdio: "inherit" });
      if (child.status !== 0) throw new Error("Benchmark failed " + key + " " + n);
    }
  }
  process.exit(0);
}
const [, , key, count] = process.argv;
const n = Number(count);
assert.ok(Object.hasOwn(cases, key) && sizes.includes(n));
const now = process.hrtime.bigint;
const binary = readFileSync(new URL("./pkg/core_bg.wasm", import.meta.url));
const start = now();
const wasm = await init({ module_or_path: binary });
const startup = Number(now() - start);
const environment = {
  engine: capabilities().version, node: process.version, platform: platform(), release: release(),
  cpu: cpus()[0]?.model, arch: arch(), ramBytes: totalmem(), wasmBytes: binary.length,
};

function candle(i) {
  const close = 100 + Math.sin(i * 0.013) + (i % 37) / 71;
  return {
    time: 1_735_689_600_000 + i * 60_000, open: close - 0.1,
    high: close + 1, low: close - 1, close, volume: i % 41,
  };
}
function measure(samples, operation) {
  const t = now();
  const value = operation();
  samples.push(Number(now() - t));
  return value;
}
function stats(times) {
  const sorted = times.slice().sort((a, b) => a - b);
  const n = sorted.length;
  const p = rank => sorted[Math.ceil(n * rank) - 1];
  return { n, median: p(0.5), p95: p(0.95), samples: n < 100 ? times : undefined };
}
const compile = [], build = [], packed = [], objects = [], update = [], replace = [], close = [];
const source = cases[key];
for (let i = 0; i < 32; i++) measure(compile, () => new Program(source)).dispose();
const program = new Program(source);
for (let i = 0; i < 31; i++) measure(build, () => program.engine()).dispose();
const engine = program.engine();
const columns = engine.outputs.length;
const data = new Float64Array(n * 6);
for (let i = 0; i < n; i++) {
  const b = candle(i);
  data.set([b.time, b.open, b.high, b.low, b.close, b.volume], i * 6);
}
let expected;
for (let i = 0; i < 8; i++) {
  const result = measure(packed, () => engine.historyPacked(data));
  assert.equal(result.length, n * columns);
  const last = Array.from(result.slice(-columns));
  expected ??= last;
  assert.deepEqual(last, expected);
}
if (n <= 100_000) {
  const rows = Array.from({ length: n }, (_, i) => candle(i));
  for (let i = 0; i < 8; i++) {
    const result = measure(objects, () => engine.history(rows));
    assert.deepEqual(result.at(-1).values, expected);
  }
}
for (let i = n; i < n + 10001; i++) {
  const bar = candle(i);
  const revised = { ...bar, close: bar.open };
  const before = measure(update, () => engine.update(bar));
  measure(replace, () => engine.update(revised));
  const final = measure(close, () => engine.close(bar));
  assert.deepEqual(before, final);
}
assert.equal(engine.health.committedBars, n + 10001);
const result = {
  environment, unit: "ns", case: key, bars: n, columns, startup,
  firstCompile: compile.shift(), compile: stats(compile), instantiate: stats(build),
  firstPacked: packed.shift(), packed: stats(packed),
  firstObjects: objects.shift(), objects: objects.length ? stats(objects) : undefined,
  update: stats(update.slice(1)), replace: stats(replace.slice(1)), close: stats(close.slice(1)),
  linearBytes: wasm.memory.buffer.byteLength, peakRSSKiB: process.resourceUsage().maxRSS,
};
engine.dispose();
program.dispose();
console.log(JSON.stringify(result));
