// A small canvas viewer for numeric output. No formula computations live here.
export const timeLabel = time => new Date(time).toISOString().slice(11, 16);
export const format = value => value == null ? "—" : (value !== 0 &&
  (Math.abs(value) < 0.01 || Math.abs(value) > 9999) ? value.toExponential(2) : value.toFixed(2));

function domain(values, top, bottom) {
  let low = Math.min(...values);
  let high = Math.max(...values);
  if (high === low) {
    const d = Math.max(1, Math.abs(low) / 10);
    low = Math.max(low - d, -Number.MAX_VALUE);
    high = Math.min(high + d, Number.MAX_VALUE);
  }
  const scale = Math.max(1, Math.abs(low), Math.abs(high));
  const span = high / scale - low / scale;
  const rawStep = span / Math.max(2, Math.floor((bottom - top) / 58));
  const power = 10 ** Math.floor(Math.log10(rawStep * scale));
  const step = [1, 2, 2.5, 5, 10].find(n => n * power / scale >= rawStep) * power;
  const ticks = [];
  const first = Math.ceil(low / step);
  // Extremely small scales or single-ULP data can collapse rounded ticks.
  for (let j = 0; j < 30 && Number.isFinite(step); j++) {
    const value = (first + j) * step;
    if (value > high) break;
    ticks.push(value);
  }
  return {
    ticks, top, bottom,
    y: v => bottom - (v / scale - low / scale) / span * (bottom - top),
    value: y => (low / scale + (bottom - y) / (bottom - top) * span) * scale,
  };
}

export class Chart {
  #canvas;
  #ctx;
  #data;
  #pointer;
  #onFocus;
  #observer;

  constructor(canvas, onFocus) {
    this.#canvas = canvas;
    this.#ctx = canvas.getContext("2d");
    this.#onFocus = onFocus;
    this.#observer = new ResizeObserver(() => this.draw());
    this.#observer.observe(canvas);
    canvas.addEventListener("pointermove", e => {
      this.#pointer = { x: e.offsetX, y: e.offsetY };
      this.draw();
    });
    canvas.addEventListener("pointerleave", () => {
      this.#pointer = null;
      this.draw();
    });
  }

  render(bars, rows, outputs) {
    this.#pointer = null;
    if (!bars.length) { this.#data = null; return; }
    const lo = Math.min(...bars.map(b => b.low));
    const hi = Math.max(...bars.map(b => b.high));
    const margin = Math.max(hi - lo, Math.abs(hi) * 0.1);
    const series = outputs.slice(0, 6).map(({ key }, i) => {
      const values = rows.map(r => r.values[i]);
      const valid = values.filter(Number.isFinite);
      const signal = valid.length && valid.every(v => v === 0 || v === 1);
      const separate = !signal && valid.some(v => v < lo - margin || v > hi + margin);
      return { key, values, valid, separate, signal, color: ["trace1", "trace2", "trace3", "trace4", "up", "down"][i] };
    });
    const pane = series.filter(s => s.separate).flatMap(s => s.valid);
    const price = [lo, hi, ...series.filter(s => !s.separate && !s.signal).flatMap(s => s.valid)];
    this.#data = { bars, series, price, pane };
    this.draw();
  }

  draw() {
    const { width, height } = this.#canvas.getBoundingClientRect();
    if (!this.#data || width < 100 || height < 80) return;
    const { bars, series, price, pane } = this.#data;
    const ctx = this.#ctx;
    const ratio = window.devicePixelRatio || 1;
    this.#canvas.width = Math.round(width * ratio);
    this.#canvas.height = Math.round(height * ratio);
    ctx.scale(ratio, ratio);
    const styles = getComputedStyle(this.#canvas);
    const color = key => styles.getPropertyValue("--" + key).trim();
    ctx.font = (width < 500 ? "10" : "11") + "px " + color("mono");
    ctx.textBaseline = "middle";
    const bottom = height - 28;
    const right = width - (width < 500 ? 54 : 68);
    const stride = right / Math.max(bars.length + 2, 14);
    const x = i => (i + 0.65) * stride;
    const body = Math.max(1, Math.min(stride * 0.69, 13));
    const base = domain(price, 19, bottom * (pane.length ? 0.59 : 0.8));
    const second = pane.length ? domain(pane, bottom * 0.7, bottom - 6) : null;
    const line = (x1, y1, x2, y2, stroke, thickness = 1) => {
      ctx.lineWidth = thickness;
      ctx.strokeStyle = stroke;
      ctx.beginPath();
      ctx.moveTo(x1, y1);
      ctx.lineTo(x2, y2);
      ctx.stroke();
    };
    const snapped = n => Math.floor(n) + 0.5;
    const label = (str, xpos, ypos, background, ink) => {
      ctx.fillStyle = background;
      const w = ctx.measureText(str).width + 12;
      const left = Math.max(0, Math.min(width - w, xpos - w / 2));
      ctx.beginPath();
      ctx.roundRect(left, ypos - 10, w, 20, 3);
      ctx.fill();
      ctx.fillStyle = ink;
      ctx.fillText(str, left + 6, ypos);
    };
    const axis = color("axis");
    const grid = color("grid");
    for (const d of [base, second].filter(Boolean)) {
      for (const tick of d.ticks) {
        const y = snapped(d.y(tick));
        line(0, y, right, y, grid);
        ctx.fillStyle = axis;
        ctx.fillText(format(tick), right + 10, y);
      }
    }
    const every = [1, 2, 3, 6, 12, 24, 36, 48, 72, 96].find(step => step * stride > 72) ?? 120;
    for (let i = 0; i < bars.length; i += every) {
      if (i) line(snapped(x(i)), 6, snapped(x(i)), bottom, grid);
      ctx.fillStyle = axis;
      ctx.fillText(timeLabel(bars[i].time), Math.max(x(i) - 17, 0), bottom + 16);
    }
    ctx.fillText("UTC", right + 12, bottom + 16);
    line(0, snapped(bottom), right, snapped(bottom), grid);
    if (second) line(0, bottom * 0.65, right, bottom * 0.65, color("line"));
    const peak = Math.max(...bars.map(b => b.volume));
    const candleColor = b => color(b.close >= b.open ? "up" : "down");
    bars.forEach((b, i) => {
      const c = candleColor(b);
      const center = snapped(x(i));
      line(center, base.y(b.high), center, base.y(b.low), c);
      ctx.fillStyle = c;
      const a = base.y(b.open), z = base.y(b.close);
      ctx.fillRect(center - body / 2, Math.min(a, z), body, Math.max(1.4, Math.abs(a - z)));
      if (!second) {
        ctx.globalAlpha = 0.36;
        ctx.fillRect(center - body / 2, bottom, body, -b.volume / peak * bottom * 0.15);
        ctx.globalAlpha = 1;
      }
    });
    ctx.lineJoin = "round";
    for (const s of series) {
      const d = s.separate ? second : base;
      ctx.strokeStyle = ctx.fillStyle = color(s.color);
      ctx.lineWidth = width > 500 ? 2 : 1.5;
      ctx.beginPath();
      let connect = false;
      s.values.forEach((v, i) => {
        if (v == null) { connect = false; return; }
        if (s.signal) {
          if (v === 1) {
            const y = base.y(bars[i].low) + 7;
            ctx.moveTo(x(i), y);
            ctx.lineTo(x(i) - 5, y + 8);
            ctx.lineTo(x(i) + 5, y + 8);
            ctx.closePath();
          }
        } else {
          if (connect) ctx.lineTo(x(i), d.y(v));
          else ctx.moveTo(x(i), d.y(v));
          connect = true;
        }
      });
      if (s.signal) ctx.fill(); else ctx.stroke();
    }
    const last = bars.at(-1);
    const lastY = base.y(last.close);
    const lastColor = candleColor(last);
    ctx.setLineDash([3, 4]);
    line(0, lastY, right, lastY, lastColor);
    ctx.setLineDash([]);
    label(format(last.close), right + 30, lastY, lastColor, color("base"));
    let selected = bars.length - 1;
    if (this.#pointer) {
      const { x: px, y: py } = this.#pointer;
      selected = Math.max(0, Math.min(selected, Math.round(px / stride - 0.65)));
      const target = x(selected);
      ctx.setLineDash([4, 4]);
      line(target, 0, target, bottom, color("cursor"));
      line(0, py, right, py, color("cursor"));
      ctx.setLineDash([]);
      label(timeLabel(bars[selected].time), target, bottom + 14, color("raised"), color("ink"));
      const current = [base, second].find(d => d && py >= d.top && py <= d.bottom);
      if (current) label(format(current.value(py)), right + 30, py, color("raised"), color("ink"));
    }
    this.#onFocus(bars, series, selected);
  }
}
