// Summarize the shared verifier's results. The only active replay is the user's
// chart stream. All numerical comparisons run on the other side of the WASM API.
const $ = id => document.getElementById(id);
const el = (tag, text) => {
  const node = document.createElement(tag);
  if (text != null) node.textContent = text;
  return node;
};

function observedTable(report, preview, ticks, t) {
  const host = $("manual");
  const actual = report.observedClose;
  host.replaceChildren();
  if (!actual) {
    host.append(el("p", t("Try Preview, Update and Close bar to compare your own close here.",
      "依次点击预览、更新和确认收盘，即可在此对照手动操作的收盘值。")));
    return;
  }
  const title = t("Your last close", "最近一次手动收盘");
  host.append(el("h2", title + " · " + ticks + t(ticks === 1 ? " preview" : " previews", " 次预览")));
  const scroll = el("div");
  scroll.className = "sample-values";
  const table = el("table");
  const heading = table.createTHead().insertRow();
  for (const name of [
    t("Output", "输出"), t("Last preview", "末次预览"),
    t("Close", "收盘"), t("History", "历史"),
  ]) heading.append(el("th", name));
  const body = table.createTBody();
  const value = x => x == null ? "—" : Number(x.toPrecision(8)).toString();
  report.columns.forEach(({ key }, slot) => {
    const row = body.insertRow();
    row.insertCell().textContent = key;
    row.insertCell().textContent = value(preview?.values[slot]);
    const cell = row.insertCell();
    cell.textContent = value(actual.values[slot]);
    if (actual.differences.includes(key)) cell.className = "changed";
    row.insertCell().textContent = value(report.lastHistory.values[slot]);
  });
  scroll.append(table);
  host.append(scroll);
  const note = actual.verdict === "PASS" ?
    t("The close matches history. Preview values may move as the candle forms.", "收盘值与历史一致。预览值可随盘中行情变化。") :
    actual.verdict === "WARNING" ?
      t("The close differs from history. Check your update sequence and any tick state.", "收盘值与历史不同，请检查更新顺序和盘中状态。") :
      t("The final row has no finite values to compare.", "最后一行没有可供比较的有限数值。");
  host.append(el("p", note));
}

export function displayEvidence(report, state, t) {
  const { counts, first } = report.differences;
  const reviewed = report.observedClose?.verdict;
  const verdict = report.verdict === "PASS" && reviewed && reviewed !== "PASS" ? "WARNING" : report.verdict;
  const hasDifference = Object.keys(counts).length > 0;
  const scope = report.bars + t(" closed bars", " 根已收盘") + " · " +
    report.columns.length + t(" outputs", " 列") + " · v" + report.engineVersion;
  $("verdict").dataset.status = verdict;
  $("verdict").textContent = verdict;
  $("checked").textContent = scope;
  let summary;
  if (hasDifference) {
    const issue = Object.values(first).find(d => Number.isInteger(d.bar));
    summary = t("Replay paths disagree.", "回放结果存在差异。");
    if (issue) {
      summary += t(" A difference appears at index ", " 样本差异位于索引 ") + issue.bar +
        (issue.output ? " · " + issue.output : "");
    }
  } else if (report.verdict === "INCONCLUSIVE") {
    summary = t("This sample has insufficient numeric evidence. Try a longer history.", "样本缺少可比较的数值，请尝试更长的历史。");
  } else if (verdict === "PASS") {
    summary = t("Direct closes and closes after repeated previews match history.",
      "逐根收盘、反复预览后收盘的结果均与历史计算一致。");
  } else {
    summary = t("Review coverage and the evidence before relying on these results.",
      "请先检查本次覆盖情况与验证证据。");
  }
  $("summary").textContent = summary;
  const paths = $("paths");
  paths.replaceChildren();
  const add = (name, result, review = false) => {
    const row = el("div");
    row.className = "row";
    const detail = el("span", result);
    if (review) detail.className = "review";
    row.append(el("span", name), detail);
    paths.append(row);
  };
  for (const [key, name] of [
    ["closeVsHistory", t("Direct close vs history", "逐根收盘与历史")],
    ["previewThenCloseVsHistory", t("Preview → close vs history", "预览后收盘与历史")],
    ["prefixVsFull", t("Same-start prefixes", "相同起点的历史前缀")],
  ]) {
    if (!report.tests.includes(key)) continue;
    const compared = key === "prefixVsFull" ? report.prefixLengths.length : report.bars;
    const count = counts[key] ?? 0;
    const detail = compared ? (count || report.differences.finitePairs[key] ?
      count + t(count === 1 ? " difference" : " differences", " 处差异") : t("No finite pairs", "无有限数值对")) :
      t("No prefix", "无更短前缀");
    const unit = key === "prefixVsFull" ? t(" lengths", " 种长度") : t(" bars", " 根");
    add(name, compared + unit + " · " + detail, count > 0);
  }
  const changed = report.observations.counts.previewChanged ?? 0;
  add(t("Simulated preview changes", "模拟预览变化"), changed + t(changed === 1 ? " cell" : " cells", " 个数值位置"));
  if (report.warmupSensitivity.status === "SENSITIVE") {
    add(t("Later history start", "缩短前置历史"), t("Initial state matters", "初始状态有影响"));
  }
  observedTable(report, state.lastPreview, state.closedTicks.at(-1), t);
  const trace = {
    verdict,
    fixture: "playground-5m-v1",
    initialClosedBars: state.count - state.closedTicks.length,
    previewsPerManualClose: state.closedTicks,
    lastPreview: state.lastPreview,
    report,
  };
  $("json").textContent = JSON.stringify(trace, null, 2);
  $("json").hidden = true;
  $("details").setAttribute("aria-expanded", "false");
  $("evidence").showModal();
  $("evidence").scrollTop = 0;
}
