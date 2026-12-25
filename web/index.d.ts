/// <reference lib="esnext.disposable" />
export { default } from "./pkg/core.js";

/** UTC Unix milliseconds and unscaled OHLCV. */
export interface Bar {
  time: number;
  open: number;
  high: number;
  low: number;
  close: number;
  volume: number;
}
export interface Output {
  key: string;
  label: string;
  plotType: string;
  defaultColor: string;
  lineWidth: number;
}
export interface Row {
  time: number;
  values: Array<number | null>;
}
export interface Comparisons {
  counts: Record<string, number>;
  comparedCells: Record<string, number>;
  finitePairs: Record<string, number>;
  first: Record<string, unknown>;
}
export interface Verification {
  schema: 1;
  engineVersion: string;
  sourceSha256: string;
  sampleSha256: string;
  bars: number;
  params: Inputs;
  verdict: "PASS" | "FAIL" | "WARNING" | "INCONCLUSIVE";
  status: "sample_agrees" | "differences" | "inconclusive";
  columns: Array<{ key: string; firstFinite: number | null; missing: number }>;
  lastHistory: Row;
  lastClose: Row;
  tests: string[];
  prefixLengths: number[];
  tolerance: { absolute: number; relative: number };
  observations: Comparisons;
  differences: Comparisons;
  coverage: Record<string, number>;
  warmupSensitivity: { status: string; [field: string]: unknown };
  scope: string;
  reason: string;
  /** Separate from simulated replay. Present if the caller supplied an observed row. */
  observedClose?: Row & { differences: string[]; verdict: "PASS" | "WARNING" | "INCONCLUSIVE" };
  [field: string]: unknown;
}
export type Inputs = Record<string, number | boolean | string>;
export interface Validation {
  valid: boolean;
  error?: { message: string; line: number; column: number };
  params: Array<{
    key: string;
    label: string;
    paramType: string;
    defaultValue: unknown;
    min?: number;
    max?: number;
    step?: number;
    options?: Array<{value: string; label: string}>;
  }>;
  outputs: Output[];
  recommendedWarmup: number;
  formulaHash: string;
}
export function capabilities(): {
  version: string;
  language: string;
  sourceBytes: number;
  bufferBytes: number;
  minTimeMs: number;
  maxTimeMs: number;
  /** @deprecated Use sourceBytes. */
  source_bytes: number;
  /** @deprecated Use bufferBytes. */
  buffer_bytes: number;
  limits: { bars: number; cells: number; step: number; work: number };
  pine: string;
};
export function validate(source: string): Validation;
export class Program {
  constructor(source: string, inputs?: Inputs);
  engine(): FormulaEngine;
  /** Replay an independent sample. Optionally compare a caller's final closed row. */
  verify(bars: readonly Bar[], observedClose?: Row): Verification;
  dispose(): void;
}
export class FormulaEngine {
  constructor(source: string, inputs?: Inputs);
  constructor(source: Program);
  readonly outputs: Output[];
  readonly health: {
    requiresPrefix: boolean;
    recommendedWarmupBars: number;
    committedBars: number;
    diagnostics: Record<string, number>;
  };
  /** Replace history. If lastClosed is false the last row is provisional. */
  history(bars: readonly Bar[], lastClosed?: boolean): Row[];
  /** In: row-major time + OHLCV. Out: row-major output values only, NaN for missing. */
  historyPacked(data: Float64Array, lastClosed?: boolean): Float64Array;
  update(bar: Bar): Row | null;
  close(bar: Bar): Row | null;
  reset(): void;
  dispose(): void;
}
