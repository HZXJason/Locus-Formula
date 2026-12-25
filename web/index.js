import init, { RawProgram, capabilities as describe, validate as check, matches_value } from "./pkg/core.js";
export default init;

export function capabilities() { return JSON.parse(describe()); }

export function validate(source) {
  if (typeof source !== "string") throw new TypeError("Expected formula source text");
  return JSON.parse(check(source));
}

const fields = ["time", "open", "high", "low", "close", "volume"];
function pack(buffer, offset, bar) {
  for (let i = 0; i < fields.length; i++) {
    const value = bar?.[fields[i]];
    if (typeof value !== "number") throw new TypeError("Expected numeric " + fields[i]);
    buffer[offset + i] = value;
  }
}
function packedBars(bars) {
  const data = new Float64Array(bars.length * 6);
  for (let i = 0; i < bars.length; i++) pack(data, 6 * i, bars[i]);
  return data;
}
function unpack(time, data, offset, width) {
  const values = new Array(width);
  for (let i = 0; i < width; i++) {
    const value = data[offset + i];
    values[i] = Number.isNaN(value) ? null : value;
  }
  return { time, values };
}

const instantiate = Symbol("instantiate");
export class Program {
  #inner;

  constructor(source, inputs = {}) {
    if (typeof source !== "string") throw new TypeError("Expected formula source text");
    if (!inputs || typeof inputs !== "object" || Array.isArray(inputs)) {
      throw new TypeError("Expected a parameter object");
    }
    const args = Object.entries(inputs);
    for (const [key, value] of args) {
      if (!Number.isFinite(value) && !["string", "boolean"].includes(typeof value)) {
        throw new TypeError("Invalid input for " + key);
      }
    }
    this.#inner = new RawProgram(source, JSON.stringify(Object.fromEntries(args)));
  }

  [instantiate]() {
    if (!this.#inner) throw new Error("Program is disposed");
    return this.#inner.engine();
  }

  engine() { return new FormulaEngine(this); }

  verify(bars, observedClose) {
    if (!this.#inner) throw new Error("Program is disposed");
    if (!Array.isArray(bars) || !bars.length || bars.length > 4096) {
      throw new RangeError("Expected 1 to 4096 closed bars");
    }
    const report = JSON.parse(this.#inner.verify(packedBars(bars)));
    if (observedClose !== undefined) {
      const expected = report.lastHistory;
      const actual = observedClose?.values;
      if (observedClose?.time !== expected.time || !Array.isArray(actual) ||
          actual.length !== expected.values.length) {
        throw new TypeError("Expected one numeric row at the final candle time");
      }
      const differences = [];
      for (const [i, value] of actual.entries()) {
        if (value !== null && !Number.isFinite(value)) throw new TypeError("Expected a number or null");
        if (!matches_value(expected.values[i], value)) differences.push(report.columns[i].key);
      }
      // A caller's own event path can differ from the simulated path. Preserve
      // the verifier's verdict and describe the host observation separately.
      report.observedClose = {
        time: expected.time, values: [...actual], differences,
        verdict: differences.length ? "WARNING" : actual.some(Number.isFinite) ? "PASS" : "INCONCLUSIVE",
      };
    }
    return report;
  }

  dispose() {
    this.#inner?.free();
    this.#inner = undefined;
  }
}

// Initialize after WASM is ready. Never cache an object returned to a caller.
let engineLimits;
export class FormulaEngine {
  #inner;
  #outputs;
  #limits = (engineLimits ??= Object.freeze(capabilities().limits));
  #candle = new Float64Array(6);

  constructor(source, inputs) {
    const reuse = source instanceof Program;
    if (reuse && inputs !== undefined) throw new TypeError("Set inputs when compiling the Program");
    const program = reuse ? source : new Program(source, inputs);
    try { this.#inner = program[instantiate](); }
    finally { if (!reuse) program.dispose(); }
    this.#outputs = JSON.parse(this.#inner.outputs());
  }

  #alive() {
    if (!this.#inner) throw new Error("FormulaEngine is disposed");
    return this.#inner;
  }

  get outputs() {
    this.#alive();
    return structuredClone(this.#outputs);
  }

  #check(count, lastClosed) {
    this.#alive();
    if (typeof lastClosed !== "boolean") throw new TypeError("Expected a boolean");
    if (count > this.#limits.bars || count * this.#outputs.length > this.#limits.cells) {
      throw new RangeError("WebAssembly batch limit exceeded");
    }
  }

  historyPacked(data, lastClosed = true) {
    if (!(data instanceof Float64Array) || data.length % 6) {
      throw new TypeError("Expected Float64Array with six numbers per candle");
    }
    this.#check(data.length / 6, lastClosed);
    return this.#inner.history(data, lastClosed);
  }

  history(bars, lastClosed = true) {
    if (!Array.isArray(bars)) throw new TypeError("Expected an array of bars");
    this.#check(bars.length, lastClosed);
    const data = packedBars(bars);
    const values = this.#inner.history(data, lastClosed);
    const width = this.#outputs.length;
    return bars.map((_, i) => unpack(data[i * 6], values, i * width, width));
  }

  #push(bar, closed) {
    const engine = this.#alive();
    pack(this.#candle, 0, bar);
    const data = engine.push(this.#candle, closed);
    return data ? unpack(this.#candle[0], data, 0, data.length) : null;
  }

  update(bar) { return this.#push(bar, false); }
  close(bar) { return this.#push(bar, true); }
  reset() { this.#alive().reset(); }
  get health() { return JSON.parse(this.#alive().health()); }
  dispose() {
    this.#inner?.free();
    this.#inner = undefined;
  }
}
