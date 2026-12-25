# Embedding a chart or research application

The host owns candle provenance, calendar choice, publication times, parameter UI, rendering, persistence and notification delivery. Feed the engine immutable snapshots. Return values stay local unless the host sends them elsewhere.

```text
    DSL or supported Pine                 parameter schema + overrides
              |                                      |
              +--------------- compiler -------------+
                                   |
                     typed instructions + output plan
                                   |
                  optimizer / immutable program cache
                                   |
                  one kernel per subscription or replay
                        /                       \
        historical rows and live ticks     host clocks / observations
                        \                       /
                         numeric points + events
                                |        |
                       chart adapter    scene tracker
```

A plan can be shared. Runtime state belongs to one subscription. The in-process cache holds weak references and compares full source and normalized inputs. Persist the authorized original source, exact engine version, dependency pins and data settings. Recompile on startup. Internal instruction layout is free to change.

## Choose the smallest sufficient interface

| Need | Entry | Host responsibility |
|---|---|---|
| One chart | [Engine](rust.md), [Python](../python/README.md) or [Web](wasm.md) | Validate inputs, keep history and upsert by time |
| Aligned external values | `formula::bound::BoundFormula` | Declare a fixed name order and provide the matching values for each observation |
| Asynchronous peers | [MultiSeriesFormula](../examples/peer.rs) | Bind symbol, session, adjustment, timeframe, publication and maximum age |
| Secondary clock | [FormulaStreamingIndicator::with_chart_session](../examples/multi_timeframe.rs) | Resolve only authorized targets and provide real bucket boundaries or published data |
| Event data | `formula::feeds` | Load bounded observations, enforce availability and describe missing coverage |
| Persistent drawings | [SceneTracker](../examples/scene.rs) | Keep preview state separate, commit once and map logical geometry to the viewport |
| Local library | [Pinned import](../examples/library.rs) | Resolve exact coordinates and audit rights before linking |
| Events | `formula::alerts` | Review payloads, throttle and deliver separately. Disable side effects during replay |

## A reliable chart loop

1. Run `Program::compile`, inspect `compiled()` and reject dependencies you cannot bind. For a single clock call `engine()`. For richer input take `parts()`, construct a bound kernel, then choose numeric or full point consumption.
2. Store the column keys and labels. Treat missing numeric values as gaps and keep axes, plot offsets and annotations in the chart layer. Do not shift calculation timestamps to match a display offset.
3. Load sorted history, mark whether the last candle is closed, then accept full replacement updates. Prefer explicit closes at boundaries. Save enough original observations to handle corrections.
4. For a new configuration, build a separate stream off the UI thread, replay from the same origin, then switch the view to that generation. Discard late results from the previous generation.
5. Monitor errors, cancellation and workload. Compare synthetic traces against an independent reference before connecting a data service. Use [process isolation](../SECURITY.md) where inputs are untrusted.

For [Hub](hub.md), send source and synthetic assertions through the CLI's restricted admission profile. The normal compiler remains usable for richer applications. A validation report records calculations. The host still decides what to trust, display and distribute.
