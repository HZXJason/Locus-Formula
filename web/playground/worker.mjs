const sdk = import("../index.js");

let ready;
let engine;
let program;
self.onmessage = async ({ data }) => {
  try {
    const { default: init, Program, validate } = await sdk;
    // The bundled edition passes bytes to avoid fetch under file://.
    ready ??= init(data.wasm ? { module_or_path: data.wasm } : undefined);
    await ready;
    const start = performance.now();
    if (data.action === "run") {
      const report = validate(data.source);
      if (!report.valid) {
        postMessage({ error: report.error });
        return;
      }
      engine?.dispose();
      program?.dispose();
      program = new Program(data.source, data.inputs);
      engine = program.engine();
      const rows = engine.history(data.bars);
      postMessage({
        rows, outputs: engine.outputs, params: report.params,
        mode: report.mode, elapsed: performance.now() - start,
      });
    } else if (data.action === "verify") {
      const evidence = program.verify(data.bars, data.observedClose);
      postMessage({ evidence, elapsed: performance.now() - start });
    } else {
      const row = data.action === "preview" ? engine.update(data.bar) : engine.close(data.bar);
      if (!row) throw new Error("Unexpected stale bar");
      postMessage({ row, elapsed: performance.now() - start });
    }
  } catch (error) {
    const message = String(error.message ?? error);
    const match = /^Line (\d+):(\d+): /.exec(message);
    postMessage({ error: match ? {
      message: message.slice(match[0].length), line: Number(match[1]), column: Number(match[2]),
    } : { message } });
  }
};
