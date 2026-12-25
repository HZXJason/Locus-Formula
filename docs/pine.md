# Pine input compatibility

This is a partial, independent implementation for indicators. No TradingView execution or pixel comparison was used to certify it. Pin source, language version, input choices, clock and history before comparing two runs.

| Source or feature | Supported path | Evidence and boundary |
|---|---|---|
| Native v5 | Version directive, `indicator` and a simple `plot(close - open)` | [Direct test](../tests/host.rs) |
| Native v6 | `input.int`, a user function, `ta.ema`, numeric plot | [Runnable script](../examples/formulas/pace.pine), replayed in [math tests](../tests/math.rs) |
| v6 mutable state | `var`, float array, push, shift, size and iteration | [Two-item rolling pair](../tests/host.rs). Collection, type, nesting and iteration limits apply |
| v6 drawing | `label.new` and plot, mutable scene across previews and closes | [Scene example](../examples/scene.rs). Host supplies coordinates, typography, object lifetime and rendering |
| v6 higher timeframe | `request.security(syminfo.tickerid, "5", close)` on a bound minute chart | [Ten-minute trace](../tests/pine_clock.rs). Live evaluation sees the developing parent. Historical publication uses completed parents for this case |
| Versioned library | `import Demo/Prices/1 as p`, exported pure function | [Host pin and link](../examples/library.rs). Missing dependency fails. Supply authorized source. No third-party collection or automatic download |
| Compatibility syntax | `MODE PINE_V6; AvgPrice:ta.vwap(C,BAR_INDEX%31=0);` | [Anchored VWAP](../tests/math.rs) uses Locus grammar with an explicit semantics mode. `MODE PINE_V5` is also a parser mode |
| External series, calendars, visible range | Explicit Rust data or chart binding | [Host guide](integration.md). A single-stream adapter cannot invent these bindings |
| Older scripts and trading strategies | v4 `study` and a v6 `strategy.entry` script are rejected in tests | Port the indicator expressions you own. Order commands, broker emulation and strategy reports have no execution path |

## Porting a script

1. Try the unmodified v5 or v6 indicator with `check`. Capture the exact diagnostic before editing.
2. Inspect request, event, library and display requirements. Supply approved libraries through `pine::pin_library` and `pine::link`. Linked source can contain dependency text. Check its rights before saving or sharing it.
3. If a construct is unsupported, isolate one plot and write the equivalent in Locus syntax. Keep an explicit version mode if relying on its boolean or missing-value behavior. The v6 mode requires a boolean condition. Test defaults and every override.
4. Validate seeds, first finite index, comparisons, higher-timeframe publication and intrabar state on a hand-calculated series. Compare a history, a replay after previews and a reload. Keep differences from developing clocks or tick state visible in your report.
5. Treat additional built-ins, arbitrary imported libraries, nested request settings and full drawing fidelity as unverified until exercised. A pass for one script cannot establish version-wide compatibility.

A simple [clock binding](../examples/multi_timeframe.rs) demonstrates confirmed delivery. Use [the CLI checks](cli.md) for supported clocks and a custom host for anything outside that model.
