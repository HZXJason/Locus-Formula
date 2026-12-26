import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import init, { FormulaEngine, Program, capabilities, validate } from "./index.js";
import { examples, synthetic, tick } from "./playground/presets.mjs";

const bytes = readFileSync(new URL("./pkg/core_bg.wasm", import.meta.url));
await init({ module_or_path: bytes });
const source = 'N := INPUT(3, 2, 10, "Window"); AVG: MA(C, N); SPREAD: H-L;';
const candles = [10, 12, 14, 13].map((close, i) =>
  ({ time: i * 60_000, open: close, high: close + 1, low: close - 1, close, volume: i }));

test("last-bar step allowance is bounded and accepted by WASM", () => {
  const source = 'INDICATOR("Last", max_last_bar_steps:=32000000); Result:C;';
  assert.equal(validate(source).valid, true);
  assert.equal(validate(source.replace("32000000", "32000001")).valid, false);
  const engine = new FormulaEngine(source);
  try {
    assert.deepEqual(engine.close(candles[0]).values, [10]);
  } finally { engine.dispose(); }
});

test("engine capabilities and one-based diagnostics", () => {
  const caps = capabilities();
  assert.equal(caps.language, "locus-v1");
  assert.equal(caps.limits.step, 131_072);
  assert.equal(caps.sourceBytes, caps.source_bytes);
  assert.equal(caps.bufferBytes, caps.buffer_bytes);
  caps.limits.bars = 0;
  const stream = new FormulaEngine(source);
  try {
    for (const time of [caps.minTimeMs, caps.maxTimeMs]) {
      assert.equal(stream.history([{ ...candles[0], time }])[0].time, time);
    }
    for (const time of [caps.minTimeMs - 1, caps.maxTimeMs + 1, 8_640_000_000_000_000]) {
      assert.throws(() => stream.update({ ...candles[0], time }), /timestamp/);
    }
  } finally { stream.dispose(); }
  const report = validate("X: C;\nY: NO_SUCH_FUNCTION(C);");
  assert.equal(report.valid, false);
  assert.equal(report.error.line, 2);
  assert.equal(report.error.column, 4);
  assert.match(report.error.message, /Unknown function/i);
  assert.equal(validate(source).params[0].key, "n");
  assert.equal(validate("a".repeat(capabilities().source_bytes + 1)).valid, false);
  assert.throws(() => new FormulaEngine("Out: +;"));
  assert.throws(() => new FormulaEngine('X: REQUEST("","5",C);'), /REQUEST/);
  assert.throws(() => new FormulaEngine(source, { n: 1 }), /input/i);
  assert.throws(() => new FormulaEngine(source, { n: NaN }), /input/i);
  assert.throws(() => new FormulaEngine(source, { typo: 3 }), /input/i);
});

test("compiled programs provide independent streams", () => {
  const program = new Program(source, { n: 2 });
  const first = program.engine();
  const second = new FormulaEngine(program);
  assert.throws(() => new FormulaEngine(program, {}), /inputs/);
  program.dispose();
  assert.throws(() => program.engine(), /disposed/);
  try {
    assert.deepEqual(first.outputs.map(o => o.key), ["avg", "spread"]);
    assert.deepEqual(first.history(candles).map(r => r.values),
      [[null, 2], [11, 2], [13, 2], [13.5, 2]]);
    assert.equal(first.health.committedBars, 4);
    assert.equal(second.health.committedBars, 0);
    assert.equal(second.close(candles[3]).values[0], null);
    first.reset();
    assert.equal(first.health.committedBars, 0);
    assert.equal(second.health.committedBars, 1);
    assert.deepEqual(first.history([]), []);
  } finally { first.dispose(); second.dispose(); }
  first.dispose();
  assert.throws(() => first.history([]), /disposed/);
});

test("f64 input preserves times, output shape and missing positions", () => {
  const engine = new FormulaEngine(source);
  const data = new Float64Array(candles.flatMap(b => [b.time, b.open, b.high, b.low, b.close, b.volume]));
  try {
    assert.deepEqual(engine.historyPacked(data), new Float64Array([NaN, 2, NaN, 2, 12, 2, 13, 2]));
    assert.throws(() => engine.historyPacked(new Float64Array(5)), /six/);
    assert.throws(() => engine.historyPacked(new Float32Array(6)), /Float64/);
    const changed = data.slice();
    changed[0] = 0.5;
    assert.throws(() => engine.historyPacked(changed), /timestamp/);
    assert.throws(() => engine.history(new Array(capabilities().limits.bars + 1)), /limit/);
  } finally { engine.dispose(); }
});

test("pending rows revise in place and failed input leaves history intact", () => {
  const engine = new FormulaEngine(source);
  try {
    const rows = engine.history(candles, false);
    assert.equal(engine.health.committedBars, 3);
    assert.equal(engine.update({ ...candles[3], close: 14 }).values[0], 40 / 3);
    assert.throws(() => engine.history([candles[1], candles[1]]), /increasing/);
    assert.throws(() => engine.history([candles[2], candles[1]]), /increasing/);
    assert.throws(() => engine.history(candles, 1), /boolean/);
    assert.throws(() => engine.update({ ...candles[3], volume: -1 }), /Invalid OHLCV/);
    assert.throws(() => engine.update({ ...candles[3], high: Infinity }), /Invalid OHLCV/);
    assert.throws(() => engine.close({ ...candles[3], time: 1.5 }), /timestamp/);
    assert.throws(() => engine.close({ ...candles[3], close: "13" }), /numeric/);
    assert.deepEqual(engine.close(candles[3]), rows[3]);
    assert.equal(engine.close(candles[3]), null);
    assert.equal(engine.update(candles[2]), null);
    assert.deepEqual(engine.history(candles), rows);
  } finally { engine.dispose(); }
});

for (const example of examples) {
  test(example.name[0] + " · history vs revised and committed bars", () => {
    const bars = synthetic();
    const engine = new FormulaEngine(example.source);
    try {
      const history = engine.history(bars);
      assert.equal(history.length, bars.length);
      assert.ok(history.at(-1).values.every(Number.isFinite));
      engine.reset();
      for (let i = 0; i < bars.length; i++) {
        engine.update(tick(bars[i], 1));
        engine.update(tick(bars[i], 2));
        assert.deepEqual(engine.close(bars[i]), history[i]);
      }
      assert.equal(engine.health.committedBars, bars.length);
    } finally { engine.dispose(); }
  });
}

test("shared verifier replays the same sample without advancing the chart stream", () => {
  const program = new Program(examples[0].source, { f: 5 });
  const bars = synthetic(97);
  const live = program.engine();
  try {
    live.history(bars.slice(0, 96));
    live.update(tick(bars[96], 1));
    const last = live.update(tick(bars[96], 2));
    const before = program.verify(bars);
    assert.equal(live.health.committedBars, 96);
    const closed = live.close(bars[96]);
    assert.notDeepEqual(closed, last);
    const report = program.verify(bars, closed);
    const { observedClose, ...simulated } = report;
    assert.deepEqual(simulated, before);
    assert.equal(observedClose.verdict, "PASS");
    assert.deepEqual(observedClose.values, report.lastHistory.values);
    assert.equal(report.verdict, "PASS");
    assert.equal(report.sampleSha256.length, 64);
    assert.equal(report.sourceSha256, createHash("sha256").update(examples[0].source).digest("hex"));
    assert.deepEqual(report.params, { f: 5 });
    assert.equal(report.coverage.previewUpdates, bars.length * 3);
    assert.ok(report.observations.counts.previewChanged > 0);
    assert.equal(report.prefixLengths.length, 16);
    assert.equal(report.warmupSensitivity.status, "SENSITIVE");
    assert.equal(live.health.committedBars, 97);
  } finally { live.dispose(); program.dispose(); }
  assert.throws(() => program.verify(bars), /disposed/);
});

test("coverage, script phase and user observations have distinct evidence", () => {
  for (const [text, expected] of [
    ["Tail: BARSTATE.ISLAST;", "FAIL"],
    ["Slow: MA(C, 500);", "INCONCLUSIVE"],
    ["Slow: MA(C, 500); Price: C;", "WARNING"],
  ]) {
    const program = new Program(text);
    try {
      const result = program.verify(candles);
      assert.equal(result.verdict, expected);
      if (expected === "FAIL") assert.equal(result.differences.first.prefixVsFull.bar, 0);
      if (expected === "INCONCLUSIVE") {
        const { observedClose } = program.verify(candles, result.lastHistory);
        assert.equal(observedClose.verdict, "INCONCLUSIVE");
        assert.deepEqual(observedClose.differences, []);
      }
    } finally { program.dispose(); }
  }
});

test("observed row comparison uses the shared tolerance, missingness and shape", () => {
  const program = new Program(source);
  const time = candles.at(-1).time;
  const observe = values => program.verify(candles, { time, values }).observedClose;
  try {
    assert.equal(observe([13 + 1e-12, 2]).verdict, "PASS");
    assert.deepEqual(observe([null, 3]).differences, ["avg", "spread"]);
    assert.equal(observe([null, 3]).verdict, "WARNING");
    assert.throws(() => observe([13]), /final candle/);
    assert.throws(() => observe([NaN, 2]), /number or null/);
    assert.throws(() => program.verify(candles, { time: 0, values: [13, 2] }), /final candle/);
    assert.throws(() => program.verify([]), /4096/);
    assert.throws(() => program.verify(new Array(4097)), /4096/);
    assert.throws(() => program.verify(candles.toReversed()), /increasing/);
  } finally { program.dispose(); }
});

test("100,000 packed candles match an independent exponential recurrence", () => {
  const engine = new FormulaEngine("FAST: EMA(C, 9); SLOW: EMA(C, 21);");
  const data = new Float64Array(600_000);
  const expected = new Float64Array(200_000);
  let fast, slow;
  for (let i = 0; i < 100_000; i++) {
    const close = 100 + Math.cos(i / 60);
    data.set([i * 60_000, close, close, close, close, i], i * 6);
    fast = i === 0 ? close : (4 * fast + close) / 5;
    slow = i === 0 ? close : (10 * slow + close) / 11;
    expected.set([fast, slow], i * 2);
  }
  try {
    const result = engine.historyPacked(data);
    assert.equal(result.length, expected.length);
    let maxAbsolute = 0;
    for (let i = 0; i < result.length; i++) maxAbsolute = Math.max(maxAbsolute, Math.abs(result[i] - expected[i]));
    console.log("EMA positions " + result.length + ", max absolute error " + maxAbsolute);
    assert.ok(maxAbsolute <= 1e-11);
  } finally { engine.dispose(); }
});

test("a realtime-only plot has observed differences even with empty history", () => {
  const program = new Program('//@version=6\nindicator("Phase")\nplot(barstate.isrealtime ? close : na)');
  try {
    const result = program.verify(candles);
    assert.equal(result.verdict, "FAIL");
    assert.equal(result.status, "differences");
    assert.equal(result.differences.finitePairs.closeVsHistory, 0);
    assert.equal(result.differences.counts.closeVsHistory, candles.length);
    assert.equal(result.differences.first.closeVsHistory.expected, null);
    assert.equal(result.differences.first.closeVsHistory.actual, candles[0].close);
  } finally { program.dispose(); }
});
