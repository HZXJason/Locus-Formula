// Build a single offline document with native ES modules. Known imports are
// replaced explicitly so new dependencies cannot accidentally fetch over HTTP.
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
const read = path => readFileSync(new URL(path, import.meta.url), "utf8");
const moduleURL = js => "data:text/javascript;base64," + Buffer.from(js).toString("base64");
const inject = (value, key, content) => {
  if (!value.includes(key)) throw new Error("Missing asset slot " + key);
  return value.replace(key, () => content);
};
// Escape raw HTML end tags before computing the CSP digest.
const inlineScript = source => source.replace(/<\/script/gi, tag => "<\\/" + tag.slice(2));
const glue = moduleURL(read("pkg/core.js"));
const sdk = moduleURL(inject(read("index.js"), "./pkg/core.js", glue));
const worker = inlineScript(inject(read("playground/worker.mjs"), "../index.js", sdk));
const binary = readFileSync(new URL("pkg/core_bg.wasm", import.meta.url)).toString("base64");
const notices = "export const notices = " +
  JSON.stringify(read("../NOTICE") + "\n" + read("../LICENSE") + "\n" + read("../THIRD_PARTY_NOTICES.txt")) + ";\n";
writeFileSync(new URL("pkg/notices.mjs", import.meta.url), notices);
let app = inject(read("playground/app.mjs"), "../pkg/notices.mjs", moduleURL(notices));
for (const name of ["presets", "chart", "editor", "icons", "evidence"]) {
  app = inject(app, "./" + name + ".mjs", moduleURL(read("playground/" + name + ".mjs")));
}
app = inlineScript(app);
let html = inject(read("playground/index.html"), '<link rel="stylesheet" href="./style.css">',
  "<style>" + read("playground/style.css") + "</style>");
html = inject(html, '<script type="module" src="./app.mjs"></script>', [
  '<script type="text/plain" id="embedded-worker">' + worker + "</script>",
  '<script type="text/plain" id="embedded-wasm">' + binary + "</script>",
  '<script type="module">' + app + "</script>",
].join("\n"));
const digest = createHash("sha256").update(app.replace(/\r\n?/g, "\n")).digest("base64");
html = inject(html, "<title>", [
  '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; img-src data:; script-src \'sha256-' + digest + '\' \'wasm-unsafe-eval\' data:; style-src \'unsafe-inline\'; worker-src blob:; base-uri \'none\'; form-action \'none\'">',
  "<title>",
].join("\n"));
mkdirSync(new URL("dist/", import.meta.url), { recursive: true });
writeFileSync(new URL("dist/index.html", import.meta.url), html);
console.log("Open web/dist/index.html · " + Buffer.byteLength(html) + " bytes");
