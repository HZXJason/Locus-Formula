# Locus Formula

[简体中文](README.zh-CN.md) · [Language](docs/language.md) · [Functions](docs/functions.md) · [Python](python/README.md) · [Rust](docs/rust.md) · [CLI](docs/cli.md) · [Playground](docs/wasm.md)

**Write indicators once. Verify how they behave on historical and live data.**

Locus Formula is an embeddable Rust formula engine with native Python bindings, a JSON CLI and a WebAssembly Playground. Replay the same candles as a batch, as individual closes and as repeated updates to an open candle. See the first difference with its timestamp, output, expected value and actual value.

**[0.1.0-alpha.3](https://github.com/HZXJason/Locus-Formula/releases/tag/v0.1.0-alpha.3)** · [Download Playground](https://github.com/HZXJason/Locus-Formula/releases/download/v0.1.0-alpha.3/Locus-Formula-Playground.zip) · [Python wheels](https://github.com/HZXJason/Locus-Formula/releases/download/v0.1.0-alpha.3/Locus-Formula-Python.zip) · [MPL-2.0](LICENSE)

Bring synthetic or authorized OHLCV. The engine has no data account, order routing or telemetry. Pine indicator support is partial. Review [execution limits](SECURITY.md) before accepting untrusted code.

**New in alpha.3** · Compile up to 131,072 operations and [opt into extra loop steps](docs/language.md#last-bar-loops) on the last candle. If you used `7d` for a calendar week, switch to `1w`. See [clock examples](docs/time-series.md#period-boundaries) and the [changelog](CHANGELOG.md).

## Try the engine

Unzip the [Playground](https://github.com/HZXJason/Locus-Formula/releases/download/v0.1.0-alpha.3/Locus-Formula-Playground.zip) and open `index.html` in a browser. Click **Preview → Update → Close bar → Verify**. The count stays at 96 during both previews. Candle 97 closes once. Compare your actual close with a fresh history, then choose **View evidence** or **Copy JSON**. The file runs offline. You can also [build it from source](docs/wasm.md).

For the CLI, use Rust 1.100 or newer. The first compilation downloads dependencies if needed.

```sh
git clone --branch v0.1.0-alpha.3 --depth 1 https://github.com/HZXJason/Locus-Formula.git
cd Locus-Formula
cargo run --locked --features cli -- verify examples/formulas/crossover.locus
cargo run --locked --features cli -- run examples/basic.locus --input examples/bars.csv
```

The second command returns four rows. The three-bar average starts with two JSON nulls, then 12 and 13. The range column is available immediately.

### Why check live behavior?

On [15 synthetic minute bars](examples/agent/bars.csv) two formulas produce identical history. At minute six, the four-bar mean is 14.25. The last confirmed five-minute close is 14 and the developing close is 18. A greater-than signal changes from 1 on reload to 0 live. Both prices have a use. Pick the one that fits the signal you promised.

```sh
python3 scripts/agent_demo.py
```

[Reproduce the repair](docs/agents.md) from a misspelled function through a live delivery warning to a confirmed signal. The [public verification suite](docs/verification.md) also checks 47,104 output positions against independent scalar calculations across 23 columns and 2,048 candles, including 148 gaps.

## When should I use Locus Formula?

- You want to embed user-defined indicators and reuse compiled plans across independent chart streams.
- A Python research tool and a Rust host need the same definitions of warmup, revision and close.
- A coding agent needs repeatable checks of generated formulas, with a local input sample and structured evidence.

## When should I use something else?

For a set of standard indicators, a library such as [TA-Lib](https://github.com/TA-Lib/ta-lib) may already cover your needs. For Pine in Node.js or a browser, explore [PineTS](https://github.com/LuxAlgo/PineTS). For Pine-style indicators and strategies in Python, see [PyneCore](https://github.com/PyneSys/pynecore). Check the exact syntax, license and delivery semantics you need in each project. This engine handles a [subset of Pine indicators](docs/pine.md) and offers no brokerage or strategy execution.

## Python

Build in a fresh environment with Python and Rust. On Windows use the environment's `Scripts` directory. For macOS or Linux you can also [install a matching wheel](python/README.md) without a Rust build.

```sh
python3 -m venv .venv
.venv/bin/python -m pip install .
.venv/bin/python -I examples/python_stream.py
```

```python
from locus_formula import FormulaEngine

engine = FormulaEngine("Fast: EMA(C, 9); Slow: EMA(C, 21); Crossed: CROSS(Fast, Slow);")
# UTC milliseconds, open, high, low, close, volume
history = engine.history([(1735689600000, 10, 12, 9, 11, 50)])
bar = (1735689660000, 11, 13, 10, 12, 80)
preview = engine.update(bar)
final = engine.close(bar)
assert final == preview and engine.close(bar) is None
print(engine.output_keys, final["values"])
```

For DataFrames use `python -m pip install '.[pandas]'` in the environment. Pass an aware DatetimeIndex or a time column. The returned frame preserves the original index. See the [native API and NumPy layout](python/README.md), [DataFrame demo](examples/python_chart.py) and [live notebook](examples/live_updates.ipynb).

## Rust

To pin the alpha in a Rust application, add this dependency to `Cargo.toml`.

```toml
[dependencies]
locus-formula = { git = "https://github.com/HZXJason/Locus-Formula.git", tag = "v0.1.0-alpha.3" }
```

For a sibling checkout, use `locus-formula = { path = "../Locus-Formula" }`. The default library build has no CLI or Python runtime requirement.

```rust
use locus_formula::{Bar, Program};

fn main() -> Result<(), locus_formula::EngineError> {
    let program = Program::compile("Mid: (H+L)/2; Move: C-O;", &Default::default())?;
    let mut stream = program.engine()?;
    let mut replay = program.engine()?;
    let bar = Bar {
        time: 1_735_689_600_000, open: 10., high: 13., low: 9., close: 12., volume: 50.,
    };
    let history = replay.history(&[bar], true)?;
    stream.update(&Bar { close: 11., ..bar })?;
    let closed = stream.close(&bar)?.unwrap();
    assert_eq!(closed, history[0]);
    assert_eq!(closed.values, [Some(11.), Some(2.)]);
    Ok(())
}
```

Use `FormulaEngine::new(source)?` for a single stream. Call `history(&bars, false)` if the last candle is open. A later timestamp implicitly seals the pending candle. Rebuild from corrected history to revise an earlier close. See [stream semantics](docs/time-series.md).

## CLI for humans and agents

```sh
cargo build --release --locked --features cli
target/release/locus-formula check examples/basic.locus --params '{"n":2}'
target/release/locus-formula check-repaint examples/formulas/crossover.locus
target/release/locus-formula functions EMA
target/release/locus-formula hub validate examples/hub --json
```

Read [diagnostic codes and exit status](docs/cli.md), the [agent repair loop](docs/agents.md) and the [Hub computation contract](docs/hub.md). Verification compares sampled histories, prefix reloads, revisions and closes. A pass describes those inputs only. Developing higher-timeframe data and tick-persistent state can legitimately differ after reload.

## Explore the boundaries

| Need | Starting point |
|---|---|
| Syntax, inputs, missing values and definitions | [Language](docs/language.md) · [tested signatures](docs/functions.md) · [11 recipes](examples/formulas) |
| Add an indicator to your chart | [Integration and architecture](docs/integration.md) · [drawing example](examples/scene.rs) |
| Confirm a five-minute result from minutes | [Time and publication clocks](docs/time-series.md) · [clock](examples/multi_timeframe.rs) · [delayed peer](examples/peer.rs) |
| Import a Pine indicator or provide a library | [Verified subset](docs/pine.md) · [local library](examples/library.rs) |
| Browser or Node | [Build and embed](docs/wasm.md) |
| Reproduce numerical and timing tests | [Benchmarks](docs/benchmarks.md) · [scalar references](tests/math.rs) |
| Understand installation, errors or safety | [Start and FAQ](docs/start.md) · [resource policy](SECURITY.md) |

[Locus Desktop](https://github.com/HZXJason/Locus) is an optional, free, proprietary desktop application built for charting, replay and local market research. The engine runs independently. [Locus Hub](https://github.com/HZXJason/Locus-Hub) hosts community examples with reproducible checks. Share an authorized `.locus` source file together with its timeframe, input values and expected outputs. The Hub command checks computation locally. It does not submit, approve or publish anything.

## Development

See [contributing](CONTRIBUTING.md), [engineering instructions](AGENTS.md) and [starter tasks](docs/starter-tasks.md). Near-term priorities are reproducible cross-platform builds, clearer host data diagnostics and validation with independent chart applications. New syntax requires a numerical example and a live-state regression.

## License

Locus Formula is licensed under the [Mozilla Public License 2.0](LICENSE). See [NOTICE](NOTICE) for the corresponding source and [dependencies](DEPENDENCIES.md) and [third-party notices](THIRD_PARTY_NOTICES.txt) for external components.
