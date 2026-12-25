import { notices } from "../pkg/notices.mjs";
import { examples, synthetic, tick } from "./presets.mjs";
import { Chart, format, timeLabel } from "./chart.mjs";
import { editor } from "./editor.mjs";
import { icon } from "./icons.mjs";
import { displayEvidence } from "./evidence.mjs";

const $ = id => document.getElementById(id);
const element = (tag, text) => {
  const node = document.createElement(tag);
  if (text != null) node.textContent = text;
  return node;
};
const setIcon = (node, name) => node.replaceChildren(icon(name));
for (const el of document.querySelectorAll("[data-icon]")) setIcon(el, el.dataset.icon);
if (!/mac/i.test(navigator.platform)) document.querySelector("kbd").textContent = "Ctrl ↵";

const source = $("source");
const edit = editor(source, $("gutter"), $("highlight"), $("location"));
const bars = synthetic();
const start = 96;
const chart = new Chart($("chart"), readout);
const state = {
  zh: false, example: 0, count: start, outputs: [], params: [], rows: [], inputs: {},
  busy: false, dirty: false, problem: null, ticks: 0, pending: null,
  closedTicks: [], lastPreview: null,
};
const t = (en, zh) => state.zh ? zh : en;
const name = () => examples[state.example].name[Number(state.zh)];

function readout(data, series, index) {
  const candle = data[index];
  const before = data[index - 1]?.close ?? candle.open;
  const delta = candle.close - before;
  const sign = delta >= 0 ? "+" : "";
  $("price").textContent = format(candle.close);
  $("change").style.color = delta >= 0 ? "var(--up)" : "var(--down)";
  $("change").textContent = sign + format(delta) + " (" + sign + format(delta / before * 100) + "%)";
  $("ohlc").replaceChildren();
  for (const key of ["open", "high", "low", "close"]) {
    $("ohlc").append(key[0].toUpperCase() + " ", element("b", format(candle[key])), " ");
  }
  $("legend").replaceChildren();
  for (const [i, s] of series.entries()) {
    const item = element("span");
    item.style.setProperty("--color", "var(--" + s.color + ")");
    const swatch = element("i");
    if (s.signal) swatch.className = "signal";
    const v = s.values[index];
    const text = s.signal && v != null ? String(v) : format(v);
    item.append(swatch, state.outputs[i].label || s.key, element("b", text));
    $("legend").append(item);
  }
  if (state.outputs.length > series.length) {
    $("legend").append(t("More in Values", "更多见数值表"));
  }
}

function table(data) {
  const heading = element("tr");
  const columns = ["UTC", "Open", "High", "Low", "Close", "Volume", ...state.outputs.map(o => o.label || o.key)];
  for (const title of columns) heading.append(element("th", title));
  document.querySelector("#rows thead").replaceChildren(heading);
  const body = document.querySelector("#rows tbody");
  body.replaceChildren();
  const display = n => n == null ? "—" : String(n);
  data.forEach((bar, i) => {
    const tr = element("tr");
    if (i === state.count) tr.className = "pending";
    for (const value of [timeLabel(bar.time), bar.open, bar.high, bar.low, bar.close, bar.volume, ...state.rows[i].values]) {
      tr.append(element("td", display(value)));
    }
    body.append(tr);
  });
  $("rows").scrollTop = $("rows").scrollHeight;
}

function draw() {
  const data = bars.slice(0, state.rows.length);
  if (state.pending) data[data.length - 1] = state.pending;
  if (!$("plot").hidden) chart.render(data, state.rows, state.outputs);
  if (!$("rows").hidden) table(data);
}

function progress(count) {
  $("position").textContent = count + " / " + bars.length;
  $("seek").style.setProperty("--progress", ((count - 1) / (bars.length - 1) * 100) + "%");
}

function controls() {
  const { busy, dirty, problem, pending, count } = state;
  const disabled = busy || dirty || Boolean(problem);
  $("run").hidden = busy;
  $("cancel").hidden = !busy;
  $("examples").disabled = busy;
  $("seek").disabled = $("reset").disabled = disabled;
  $("preview").disabled = disabled || count === bars.length;
  $("step").disabled = $("preview").disabled || Boolean(pending);
  $("close").disabled = disabled || !pending;
  $("verify").disabled = disabled || Boolean(pending);
  $("verify").title = pending ? t("Close the bar before verifying.", "请收盘后再验证。") :
    t("Compare history with direct and previewed closes", "比较历史、逐根收盘和预览后收盘");
  $("preview").querySelector("span").textContent = pending ? t("Update", "更新") : t("Preview", "预览");
  $("defaults").disabled = busy || dirty || !Object.keys(state.inputs).length;
  for (const input of $("inputs").querySelectorAll("input,select")) input.disabled = busy || dirty;
  $("seek").value = count;
  progress(count);
  $("state").classList.toggle("live", Boolean(pending));
  $("state").textContent = problem ? t("Paused", "已暂停") : pending ?
    t("Preview #", "预览 #") + state.ticks + " · " + timeLabel(pending.time) :
    t("Confirmed", "已收盘") + " · " + timeLabel(bars[count - 1].time);
  $("empty").hidden = !problem && state.rows.length > 0;
  $("empty").textContent = problem || dirty ? t("Run again to resume.", "重新运行以继续。") : t("Compiling…", "编译中…");
  $("error").hidden = !problem;
  if (problem) {
    const where = problem.line ? "[" + problem.line + ":" + problem.column + "] " : "";
    $("error").textContent = where + problem.message;
  }
  const status = $("status");
  status.replaceChildren();
  if (busy) status.append(t("Computing…", "计算中…"));
  else if (dirty) status.append(t("Edited · Run to refresh results", "已编辑 · 运行以更新结果"));
  else if (problem) status.append(t("Stopped · See the editor", "已停止 · 请查看编辑器"));
  else if (state.rows.length) {
    const mark = element("i");
    setIcon(mark, "check");
    const elapsed = state.elapsed < 0.1 ? "<0.1" : state.elapsed.toFixed(1);
    const countLabel = count + t(" closed", " 根已收盘") + (pending ? t(" + 1 preview", " + 1 根预览") : "");
    status.append(mark, t("Success", "运行成功") + "  ·  " + countLabel + "  ·  " +
      state.outputs.length + t(" outputs", " 列") + "  ·  " + elapsed + " ms");
  }
}

function parameters() {
  const form = $("inputs");
  form.replaceChildren();
  if (!state.params.length) form.append(element("p", t("Use INPUT to add a parameter.", "通过 INPUT 声明参数。")));
  for (const p of state.params) {
    const label = element("label", p.label || p.key);
    const current = Object.hasOwn(state.inputs, p.key) ? state.inputs[p.key] : p.defaultValue;
    const select = p.options?.length > 0;
    const control = element(select ? "select" : "input");
    control.name = p.key;
    if (select) {
      for (const { label, value } of p.options) control.add(new Option(label, value));
    } else if (typeof current === "number") {
      control.type = "number";
      control.required = true;
      if (p.min != null) control.min = p.min;
      if (p.max != null) control.max = p.max;
      control.step = p.paramType === "int" ? 1 : "any";
      if (p.step > 0) control.step = p.step;
    } else if (typeof current === "boolean") {
      control.type = "checkbox";
    }
    if (control.type === "checkbox") control.checked = current;
    else control.value = current;
    control.onchange = () => {
      if (!control.reportValidity()) return;
      const value = control.type === "number" ? control.valueAsNumber :
        control.type === "checkbox" ? control.checked : control.value;
      state.inputs = { ...state.inputs, [p.key]: value };
      run();
    };
    label.append(control);
    form.append(label);
  }
}

// Only one request is outstanding. Terminating the worker also discards the
// provisional stream, a trapped WASM instance and any stale reply.
let worker;
let objectURL;
let watchdog;
function stop() {
  clearTimeout(watchdog);
  worker?.terminate();
  worker = null;
  if (objectURL) URL.revokeObjectURL(objectURL);
  objectURL = null;
  state.busy = false;
}
function fail(problem) {
  stop();
  state.problem = problem;
  state.pending = null;
  state.rows = [];
  controls();
  edit.paint(problem.line);
  edit.jump(problem);
}
function dispatch(request) {
  if (state.busy) return;
  state.busy = true;
  state.problem = null;
  controls();
  const transfer = [];
  try {
    if (!worker) {
      const offline = $("embedded-worker");
      const url = offline ?
        URL.createObjectURL(new Blob([offline.textContent], { type: "text/javascript" })) :
        new URL("./worker.mjs", import.meta.url);
      worker = new Worker(url, { type: offline ? "classic" : "module" });
      if (offline) {
        objectURL = url;
        const encoded = $("embedded-wasm").textContent;
        request.wasm = Uint8Array.from(atob(encoded), c => c.charCodeAt(0));
        transfer.push(request.wasm.buffer);
      }
    }
    const current = worker;
    watchdog = setTimeout(() => fail({ message: t("Timed out after 5 s. Run to restart.", "超过 5 秒。可重新运行。") }), 5000);
    worker.onerror = event => {
      if (worker === current) fail({ message: event.message || t("Worker failed to start.", "工作线程启动失败。") });
    };
    worker.onmessage = ({ data }) => {
      if (worker !== current) return;
      clearTimeout(watchdog);
      state.busy = false;
      if (data.error) { fail(data.error); return; }
      if (request.action === "verify") {
        controls();
        setIcon($("copyJSON").querySelector("i"), "copy");
        displayEvidence(data.evidence, state, t);
        return;
      }
      state.elapsed = data.elapsed;
      if (request.action === "run") {
        state.params = data.params;
        state.outputs = data.outputs;
        state.rows = data.rows;
        state.count = data.rows.length;
        state.pending = null;
        state.ticks = 0;
        state.closedTicks = [];
        state.lastPreview = null;
        parameters();
      } else {
        if (request.action === "close") {
          state.lastPreview = state.pending ? state.rows[state.count] : null;
          state.closedTicks.push(state.ticks);
        }
        state.rows[state.count] = data.row;
        if (request.action === "preview") {
          state.ticks++;
          state.pending = request.bar;
        } else {
          state.count++;
          state.ticks = 0;
          state.pending = null;
        }
      }
      controls();
      draw();
    };
    worker.postMessage(request, transfer);
  } catch (error) {
    fail({ message: error.message });
  }
}
function run(count = state.count) {
  if (state.busy) return;
  if (!state.dirty) {
    const invalid = $("inputs").querySelector(":invalid");
    if (invalid) { invalid.reportValidity(); return; }
  }
  if (state.dirty) state.inputs = {};
  state.dirty = false;
  edit.paint();
  dispatch({ action: "run", source: source.value, inputs: state.inputs, bars: bars.slice(0, count) });
}
function selectExample() {
  state.example = $("examples").selectedIndex;
  state.params = [];
  parameters();
  state.inputs = {};
  source.value = examples[state.example].source;
  source.setSelectionRange(0, 0);
  source.scrollTop = source.scrollLeft = 0;
  caption();
  run(start);
}
function caption() {
  $("selected").textContent = source.value === examples[state.example].source ? name() : t("Custom formula", "自定义公式");
  $("language").textContent = /^\s*\/\/@version=[56]/.test(source.value) ? "Pine subset" : "Locus DSL";
}
source.oninput = () => {
  if (state.busy) stop();
  state.dirty = true;
  state.problem = null;
  state.params = [];
  parameters();
  state.inputs = {};
  caption();
  edit.paint();
  controls();
};
$("run").onclick = () => run();
$("cancel").onclick = () => fail({ message: t("Cancelled. Run to restart.", "已取消。可重新运行。") });
$("error").onclick = () => edit.jump(state.problem);
$("examples").onchange = selectExample;
$("defaults").onclick = () => { state.inputs = {}; run(); };
document.addEventListener("keydown", event => {
  if ((event.metaKey || event.ctrlKey) && event.key === "Enter" && !document.querySelector("dialog[open]")) {
    event.preventDefault();
    run();
  }
});
$("reset").onclick = () => run(start);
$("seek").oninput = () => progress(Number($("seek").value));
$("seek").onchange = () => run(Number($("seek").value));
$("preview").onclick = () => dispatch({ action: "preview", bar: tick(bars[state.count], state.ticks + 1) });
$("step").onclick = $("close").onclick = () => dispatch({ action: "close", bar: bars[state.count] });
$("verify").onclick = () => dispatch({
  action: "verify", bars: bars.slice(0, state.count),
  observedClose: state.closedTicks.length ? state.rows[state.count - 1] : undefined,
});
$("dismissEvidence").onclick = () => $("evidence").close();
$("details").onclick = () => {
  $("json").hidden = !$("json").hidden;
  $("details").setAttribute("aria-expanded", String(!$("json").hidden));
  if (!$("json").hidden) $("json").scrollIntoView({ block: "nearest" });
};
function showChart(show) {
  $("plot").hidden = !show;
  $("rows").hidden = show;
  $("showChart").setAttribute("aria-pressed", String(show));
  $("showTable").setAttribute("aria-pressed", String(!show));
  draw();
}
$("showChart").onclick = () => showChart(true);
$("showTable").onclick = () => showChart(false);

function translate() {
  document.documentElement.lang = t("en", "zh-CN");
  for (const el of document.querySelectorAll("[data-en]")) el.textContent = t(el.dataset.en, el.dataset.zh);
  for (const [id, en, zh] of [
    ["preview", "Revise the next candle without committing it", "更新下一根 K 线，不提交状态"],
    ["step", "Append the next confirmed candle", "推进一根已确认 K 线"],
    ["close", "Settle the preview with the final OHLCV", "按最终 OHLCV 收盘"],
    ["reset", "Return to 96 closed bars", "恢复至 96 根已收盘 K 线"],
    ["copy", "Copy formula", "复制公式"], ["theme", "Switch theme", "切换主题"],
    ["seek", "Replay up to this many closed bars", "回放至指定的已收盘数量"],
    ["examples", "Choose an example", "选择示例"],
  ]) {
    $(id).title = t(en, zh);
    $(id).setAttribute("aria-label", t(en, zh));
  }
  $("examples").replaceChildren(...examples.map(e => new Option(t(...e.name))));
  $("examples").selectedIndex = state.example;
  caption();
  parameters();
  controls();
  draw();
}
$("locale").onclick = () => { state.zh = !state.zh; translate(); };
$("theme").onclick = () => {
  const light = document.documentElement.classList.toggle("light");
  setIcon($("theme").querySelector("i"), light ? "moon" : "sun");
  draw();
};
async function copy(button, text) {
  try {
    await navigator.clipboard.writeText(text);
    setIcon(button.querySelector("i"), "check");
    setTimeout(() => setIcon(button.querySelector("i"), "copy"), 1400);
  } catch {
    const field = button === $("copy") ? source : button === $("copyJSON") ? $("json") : $("sample");
    if (field.hidden) $("details").click();
    field.focus();
    if (field === source) source.select();
    else window.getSelection().selectAllChildren(field);
    button.title = t("Selection ready. Use your copy shortcut.", "已选中。请使用复制快捷键。");
  }
}
$("copy").onclick = () => copy($("copy"), source.value);
$("copyJSON").onclick = () => copy($("copyJSON"), $("json").textContent);
$("copySample").onclick = () => copy($("copySample"), $("sample").textContent);

function showGuide(tab) {
  const args = JSON.stringify(state.inputs);
  const text = JSON.stringify(source.value);
  const rustString = value => JSON.stringify(value).replace(/\\u([\da-f]{4})/g, "\\u{$1}");
  const pages = {
    rights: [
      t("Locus Formula is available under the Mozilla Public License 2.0.",
        "Locus Formula 采用 Mozilla 公共许可证 2.0。"),
      notices,
    ],
    replay: [
      t("Run compiles the editor and rebuilds history. Parameter changes run immediately. Editing the source restores declared defaults on the next run.\n\nNext bar appends one confirmed candle. Preview changes the next candle in place, and Close bar commits the sample’s final prices. Drag the timeline to rebuild a prefix. Reset returns to 96 closed bars.\n\nThis viewer draws the first six numeric series. Binary values use triangle markers. Distant values share a separate scale. Values contains every numeric column. Timing covers the latest worker operation, excluding startup and rendering.",
        "运行会编译公式并重算历史。参数修改后立即生效，编辑公式后重新运行会使用声明的默认值。\n\n下一根追加已确认 K 线。预览可反复修改同一根未收盘 K 线，确认收盘按样本最终价格提交。拖动进度条回放历史前缀，重置恢复到第 96 根。\n\n图表绘制前六个数值序列。二值信号使用三角标记，远离价格的序列共用独立刻度。数值表包含全部数值列。计时针对最近一次工作线程操作，排除启动和渲染。"),
      "",
    ],
    verify: [
      t("Preview, Update and Close bar change one candle. Verify compares the latest manual close with a fresh historical replay. The preview can move freely before the close.\n\nSeparate streams test direct closes, repeated previews, historical prefixes and corrections on the same sample. Checks are numerical. Copy JSON to inspect exact results, differences, inputs and replay settings. Review the report before sharing it.",
        "用预览、更新、确认收盘操作同一根 K 线。验证时，最近一次手动收盘会与重算后的历史值对照。收盘前预览数值可以变化。\n\n独立实例在相同样本上检查逐根收盘、反复预览、历史前缀和修正。仅验证数值。复制 JSON 可查看完整结果、差异、输入和回放配置。对外分享前请先检查内容。"),
      "",
    ],
    language: [
      t("O, H, L, C and V read the current candle. Use := for a local variable and : for an output. MA needs a full window. REF reads earlier values. This example host provides one synthetic stream. External data and drawing objects require a separate host.",
        "O、H、L、C、V 分别为开、高、低、收、量。:= 定义局部变量，: 声明输出。MA 需要完整窗口，REF 读取历史。当前示例只提供一条合成数据流，外部数据和绘图对象需另接宿主。"),
      'N := INPUT(5, 2, 30, "Period");\nAVERAGE: MA(C, N);\nCHANGE: C - REF(C, 1);',
    ],
    python: [
      t("After installing the Python extension, run the current formula and inputs on this one-bar example. Longer windows need more history.", "安装原生扩展后，此示例用一根数据运行当前公式及参数。长窗口需更多历史。"),
      'import json\nfrom locus_formula import FormulaEngine\n\nsource = ' + text +
      '\nengine = FormulaEngine(source, json.loads(' + JSON.stringify(args) + '))' +
      '\nbars = [dict(time=1736928000000, open=10, high=12,\n             low=9, close=11, volume=30)]\nprint(engine.history(bars))',
    ],
    rust: [
      t("Use a local locus-formula path dependency and serde_json. This example reads the current formula and inputs and runs one candle.", "通过本地路径依赖 locus-formula，并引入 serde_json。示例使用当前公式及参数计算一根 K 线。"),
      'use locus_formula::{Bar, Engine, Inputs};\n\nfn main() -> Result<(), Box<dyn std::error::Error>> {\n' +
      '    let source = ' + rustString(source.value) + ';\n    let inputs: Inputs = serde_json::from_str(' + rustString(args) + ')?;\n' +
      '    let mut engine = Engine::with_inputs(source, &inputs)?;\n    let bar = Bar { time: 1_736_928_000_000, open: 10.,\n        high: 12., low: 9., close: 11., volume: 30. };\n' +
      '    println!("{:?}", engine.history(&[bar], true)?);\n    Ok(())\n}',
    ],
  };
  $("heading").textContent = t("Playground guide", "实验室指南");
  for (const button of document.querySelectorAll("[data-tab]")) {
    button.setAttribute("aria-pressed", String(button.dataset.tab === tab));
  }
  const [explain, sample] = pages[tab];
  $("explain").textContent = explain;
  $("sample").hidden = !sample;
  $("copySample").hidden = !sample || tab === "rights";
  $("sample").textContent = sample;
  $("guide").showModal();
}
for (const tab of document.querySelectorAll("[data-tab]")) tab.onclick = () => showGuide(tab.dataset.tab);
$("sdk").onclick = () => showGuide("python");
$("docs").onclick = () => showGuide("replay");
$("hint").onclick = () => showGuide("language");
$("dismiss").onclick = () => $("guide").close();
translate();
selectExample();
