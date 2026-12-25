// All samples operate on the same deterministic, invented market.
export const examples = [
  {
    name: ["EMA crossover", "EMA 金叉"],
    source: `// Tune the lookback windows
F := INPUT(9, 2, 60, "Fast period");
S := INPUT(21, 2, 90, "Slow period");

// Follow the closing price
FAST: EMA(C, F);
SLOW: EMA(C, S);

// Mark each upward cross
CROSS_UP: CROSS(FAST, SLOW);`,
  },
  {
    name: ["Volatility bands", "波动率通道"],
    source: `// Rolling population deviation
N := INPUT(16, 2, 50, "Period");
K := INPUT(2, 0.5, 5, 0.25, "Width");

MID: MA(C, N);
WIDTH := K * STDEV(C, N, TRUE);
UPPER: MID + WIDTH;
LOWER: MID - WIDTH;`,
  },
  {
    name: ["Relative strength", "相对强弱"],
    source: `// Oscillator on a separate scale
N := INPUT(14, 2, 60, "Period");
STRENGTH: RSI(C, N);
GUIDE: 50;`,
  },
  {
    name: ["Price channel", "价格通道"],
    source: `// Recent high and low
N := INPUT(12, 2, 60, "Window");
TOP: HHV(H, N);
BOTTOM: LLV(L, N);
CENTER: (TOP + BOTTOM) / 2;`,
  },
  {
    name: ["Volume spikes", "成交量异常"],
    source: `// Compare volume with its mean
N := INPUT(10, 2, 50, "Window");
K := INPUT(1.4, 1, 3, 0.1, "Ratio");

RELATIVE: V / MA(V, N);
SPIKE: RELATIVE > K;`,
  },
  {
    name: ["Pine moving average", "Pine 移动平均线"],
    source: `//@version=6
indicator("Example", overlay=true)
period = input.int(12, "Period", minval=2, maxval=50)
plot(ta.sma(close, period), "Mean")`,
  },
];

export function synthetic(count = 168) {
  let seed = 913;
  function random() {
    seed = Math.imul(seed, 1664525) + 1013904223 >>> 0;
    return seed / 4294967296;
  }
  const round = value => Math.round(value * 100) / 100;
  let last = 132.5;
  return Array.from({ length: count }, (_, i) => {
    const burst = i % 17 === 0 || i % 29 === 6;
    const open = round(last + (random() - 0.5) * 0.44);
    const movement = 0.082 + 0.42 * Math.sin(i / 6 + 1.2) + 0.26 * Math.cos(i / 13);
    const close = round(open + movement + (random() - 0.5) * (burst ? 3 : 1.9));
    last = close;
    return {
      time: Date.UTC(2025, 0, 15, 8) + i * 300_000,
      open, close,
      high: round(Math.max(open, close) + random() * 0.95 + 0.06),
      low: round(Math.min(open, close) - random() * 0.75 - 0.06),
      volume: Math.round((900 + 500 * random() + 600 * Math.abs(close - open)) * (burst ? 2.4 : 1)),
    };
  });
}

// Several ticks of one candle. Only the close event settles its final OHLCV.
export function tick(bar, sequence) {
  const prices = [bar.low, bar.high, bar.open, bar.close];
  const close = prices[(sequence - 1) % prices.length];
  return { ...bar, close, high: sequence === 1 ? bar.open : bar.high,
    volume: Math.floor(bar.volume * sequence / (sequence + 2)) };
}
