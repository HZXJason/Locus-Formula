// Launch a separate headless Chromium with an empty, short-lived profile.
// Test both the offline artifact and a static host. No driver packages needed.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { examples, synthetic } from "./playground/presets.mjs";

const types = { html: "text/html", css: "text/css", mjs: "text/javascript", js: "text/javascript", wasm: "application/wasm" };
const server = createServer((req, res) => {
  const url = req.url;
  if (!/^\/(playground\/[a-z]+\.(html|css|mjs)|index\.js|pkg\/notices\.mjs|pkg\/core(\.js|_bg\.wasm))$/.test(url)) {
    res.writeHead(404).end();
    return;
  }
  try {
    const contents = readFileSync(new URL("." + url, import.meta.url));
    res.writeHead(200, { "content-type": types[url.split(".").at(-1)] }).end(contents);
  } catch { res.writeHead(404).end(); }
});
const profile = mkdtempSync(join(tmpdir(), "lf-browser-"));
const child = spawn(process.env.BROWSER_BIN || "google-chrome", [
  "--headless", "--no-first-run", "--no-default-browser-check", "--disable-background-networking",
  "--disable-sync", "--disable-gpu", "--user-data-dir=" + profile, "--remote-debugging-pipe", "about:blank",
], { stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"] });

let seq = 0;
const pending = new Map();
const unexpected = [];
function send(method, params = {}, sessionId) {
  return new Promise((resolve, reject) => {
    const id = ++seq;
    const timer = setTimeout(() => { pending.delete(id); reject(new Error("Browser timeout " + method)); }, 12000);
    pending.set(id, msg => {
      clearTimeout(timer);
      if (msg.error) reject(new Error(JSON.stringify(msg.error)));
      else resolve(msg.result);
    });
    child.stdio[3].write(JSON.stringify({ id, method, params, sessionId }) + "\0");
  });
}
let buffer = "";
child.stdio[4].setEncoding("utf8");
child.stdio[4].on("data", chunk => {
  const parts = (buffer + chunk).split("\0");
  buffer = parts.pop();
  for (const part of parts) {
    const msg = JSON.parse(part);
    if (msg.id) {
      pending.get(msg.id)?.(msg);
      pending.delete(msg.id);
    } else if (msg.method === "Runtime.exceptionThrown" || msg.method === "Log.entryAdded" && msg.params.entry.level === "error") {
      const text = JSON.stringify(msg.params).slice(0, 700);
      console.error(text);
      unexpected.push(text);
    } else if (msg.method === "Network.requestWillBeSent") {
      const url = msg.params.request.url;
      if (/^https?:/.test(url) && !url.startsWith("http://127.0.0.1:")) unexpected.push(url);
    }
  }
});

async function check(url, offline) {
  const { targetId } = await send("Target.createTarget", { url: "about:blank" });
  const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
  const page = (method, params) => send(method, params, sessionId);
  for (const topic of ["Runtime", "Log", "Page", "Network"]) await page(topic + ".enable");
  const resize = (width, height) => page("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
  const evaluate = async expression => {
    const result = await page("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
    if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails).slice(0, 600));
    return result.result.value;
  };
  const wait = async expression => {
    for (let i = 0; i < 200; i++) {
      if (await evaluate(expression)) return;
      await delay(40);
    }
    throw new Error("Timed out " + expression + " / " + await evaluate('document.body.innerText.slice(0, 550)'));
  };
  const capture = async name => {
    if (!process.env.SCREENSHOTS) return;
    await delay(150);
    const { data } = await page("Page.captureScreenshot", { format: "png" });
    mkdirSync(process.env.SCREENSHOTS, { recursive: true });
    writeFileSync(join(process.env.SCREENSHOTS, name + ".png"), Buffer.from(data, "base64"));
  };
  await resize(1440, 900);
  await page("Page.navigate", { url });
  await wait('document.querySelector("#status")?.textContent.includes("Success")');
  await evaluate('window.get = id => document.getElementById(id); true');
  const done = () => wait('!get("run").hidden && get("error").hidden');
  const click = async id => { await evaluate('get("' + id + '").click()'); await done(); };
  const position = () => evaluate('get("position").textContent');
  const legend = () => evaluate('get("legend").textContent');
  const source = text => evaluate('get("source").value=' + JSON.stringify(text) + ';get("source").dispatchEvent(new Event("input"));get("run").click()');
  const verify = async expected => {
    await click("verify");
    await wait('get("evidence").open');
    const trace = await evaluate('JSON.parse(get("json").textContent)');
    assert.equal(await evaluate('get("verdict").textContent'), expected);
    assert.equal(trace.verdict, expected);
    return trace;
  };
  const initial = await legend();
  assert.match(initial, /FAST.*SLOW.*CROSS_UP/);
  assert.equal(await position(), "96 / 168");
  assert.equal(await evaluate('Number(get("price").textContent)'), synthetic(96)[95].close);
  assert.ok(await evaluate('get("chart").getContext("2d").getImageData(0,0,400,250).data.some(x => x !== 0)'));
  if (offline) await capture("playground");
  await click("preview");
  const first = await legend();
  assert.equal(await evaluate('get("verify").disabled'), true);
  assert.equal(await evaluate('get("preview").textContent.trim()'), "Update");
  await click("preview");
  assert.notEqual(await legend(), first);
  assert.equal(await position(), "96 / 168");
  assert.match(await evaluate('get("state").textContent'), /Preview #2/);
  if (offline) await capture("preview");
  await click("close");
  const confirmed = await legend();
  assert.equal(await position(), "97 / 168");
  const closed = await verify("PASS");
  assert.equal(closed.initialClosedBars, 96);
  assert.deepEqual(closed.previewsPerManualClose, [2]);
  assert.ok(closed.report.observations.counts.previewChanged > 0);
  assert.equal(closed.report.bars, 97);
  assert.equal(closed.report.observedClose.verdict, "PASS");
  assert.deepEqual(closed.report.lastHistory.values, closed.report.observedClose.values);
  assert.notDeepEqual(closed.lastPreview.values, closed.report.observedClose.values);
  if (offline) {
    await capture("verification");
    await click("details");
    assert.equal(await evaluate('get("json").hidden'), false);
    await capture("evidence");
    // Capture the intended payload without writing to the system clipboard.
    await evaluate('Object.defineProperty(navigator, "clipboard", {value: {writeText: async value => { window.copied = value; }}})');
    await click("copyJSON");
    assert.deepEqual(await evaluate('JSON.parse(window.copied)'), closed);
  }
  await click("dismissEvidence");
  assert.equal(await position(), "97 / 168");
  assert.equal(await legend(), confirmed);
  await click("reset");
  assert.equal(await legend(), initial);
  await click("step");
  assert.equal(await legend(), confirmed);

  if (offline) {
    await click("reset");
    await evaluate('let field = get("inputs").querySelector("input"); field.value = 5; field.dispatchEvent(new Event("change"));');
    await done();
    assert.notEqual(await legend(), initial);
    await click("defaults");
    assert.equal(await legend(), initial);
    await click("showTable");
    assert.equal(await evaluate('document.querySelectorAll("#rows tbody tr").length'), 96);
    await click("showChart");
    await evaluate('get("seek").value = 28;get("seek").dispatchEvent(new Event("change"))');
    await done();
    assert.equal(await position(), "28 / 168");
    await click("reset");
    await click("sdk");
    assert.match(await evaluate('get("sample").textContent'), /import FormulaEngine/);
    await evaluate('document.querySelector("[data-tab=rust]").click()');
    assert.match(await evaluate('get("sample").textContent'), /Engine::with_inputs/);
    await evaluate('document.querySelector("[data-tab=rights]").click()');
    const shown = await evaluate('get("sample").textContent');
    for (const name of ["NOTICE", "LICENSE", "THIRD_PARTY_NOTICES.txt"]) {
      const source = readFileSync(new URL("../" + name, import.meta.url), "utf8");
      assert.ok(source.trim() && shown.includes(source), "Missing or incomplete " + name);
    }
    await click("dismiss");
    await click("theme");
    await click("locale");
    assert.match(await evaluate('get("run").textContent'), /运行/);
    await capture("light-zh");
    await resize(390, 1200);
    await delay(100);
    assert.ok(await evaluate('document.documentElement.scrollWidth <= 390'));
    await capture("mobile");
    await click("preview");
    await click("preview");
    await click("close");
    await verify("PASS");
    assert.equal(await evaluate('get("evidenceTitle").textContent'), "回放验证");
    assert.ok(await evaluate('get("evidence").scrollWidth <= get("evidence").clientWidth'));
    await capture("verification-mobile");
    await click("dismissEvidence");
    await resize(1440, 900);
    await click("locale");
    await click("theme");
    for (let i = 1; i < examples.length; i++) {
      await evaluate('get("examples").selectedIndex=' + i + ';get("examples").dispatchEvent(new Event("change"))');
      await done();
      assert.equal(await evaluate('get("source").value'), examples[i].source);
    }
    await evaluate('get("verify").click();get("cancel").click()');
    assert.match(await evaluate('get("error").textContent'), /Cancelled/);
    // Model a worker that never replies. The page must actually time out and
    // instantiate a replacement without losing the editor source.
    await evaluate('window.RealWorker = Worker; window.Worker = class extends RealWorker { postMessage() {} }; get("run").click()');
    await wait('get("error").textContent.includes("Timed out")');
    await evaluate('window.Worker = RealWorker; true');
    await click("run");
  }
  await source('//@version=6\nindicator("Phase")\nplot(barstate.isrealtime ? close : na)');
  await done();
  const realtime = await verify("FAIL");
  assert.equal(realtime.report.differences.counts.closeVsHistory, realtime.report.bars);
  assert.equal(realtime.report.differences.finitePairs.closeVsHistory, 0);
  assert.match(await evaluate('get("summary").textContent'), /disagree.*index 0/);
  if (offline) await capture("realtime-only");
  await click("dismissEvidence");
  await source("X: MA(C, 500);");
  await done();
  const missing = await verify("INCONCLUSIVE");
  assert.equal(missing.report.columns[0].firstFinite, null);
  assert.equal(missing.report.observedClose, undefined);
  await click("dismissEvidence");
  await source("X: MA(C, 500); Y: C;");
  await done();
  await verify("WARNING");
  await click("dismissEvidence");
  await source("Tail: BARSTATE.ISLAST;");
  await done();
  const phase = await verify("FAIL");
  assert.ok(phase.report.differences.counts.prefixVsFull > 0);
  if (offline) await capture("phase-difference");
  await click("dismissEvidence");
  await source("X: C;\nBROKEN: UnknownDemo(C);");
  await wait('!get("error").hidden');
  assert.match(await evaluate('get("error").textContent'), /\[2:\d+\]/);
  if (offline) await capture("error");
  await source("SAMPLE: C + 3;");
  await done();
  const result = await evaluate('Number(get("legend").querySelector("b").textContent) - Number(get("price").textContent)');
  assert.ok(Math.abs(result - 3) < 1e-9);
  await send("Target.closeTarget", { targetId });
  console.log(offline ? "Offline page passed" : "Static server passed", initial, confirmed);
}

try {
  await once(child, "spawn");
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const { product } = await send("Browser.getVersion");
  console.log(product);
  await check(new URL("dist/index.html", import.meta.url).href, true);
  await check("http://127.0.0.1:" + server.address().port + "/playground/index.html", false);
  assert.deepEqual(unexpected, []);
} finally {
  server.close();
  if (child.pid && child.exitCode == null) {
    const ended = once(child, "exit");
    child.kill();
    await ended;
  }
  rmSync(profile, { recursive: true, force: true, maxRetries: 4 });
}
