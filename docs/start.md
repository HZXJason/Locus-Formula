# Start with four candles

Use the [GitHub release](https://github.com/HZXJason/Locus-Formula/releases/tag/v0.1.0-alpha.3) or a checkout of `v0.1.0-alpha.3`. This alpha ships through GitHub. See [NOTICE](../NOTICE) for the corresponding source. The examples use synthetic candles and run locally without an account.

| Goal | Requirements | First step |
|---|---|---|
| Try an indicator | A built copy of the offline page, a modern desktop browser | Open `web/dist/index.html` and follow [the walkthrough](wasm.md) |
| Check a file | Rust and Cargo 1.100 or newer | `cargo run --locked --features cli -- check examples/basic.locus` |
| Run Python | CPython with pip, a matching wheel or a Rust build environment | [Installation and typed API](../python/README.md) |
| Build an application | Rust, a path dependency on the checkout | [Rust API](rust.md) and [integration](integration.md) |
| Automate validation | A CLI binary built with `--features cli` | [Repair a formula and prepare a test package](agents.md) |

Run from the checkout root. Use `cargo fetch --locked` to prime the Cargo cache before going offline. The Python build also needs maturin. Web builds need Node, the WASM target and matching bindgen tools.

```sh
cargo run --locked --features cli -- run examples/basic.locus --input examples/bars.csv
```

| Close | Average with n=3 | Spread |
|---:|---:|---:|
| 10 | — | 2 |
| 12 | — | 3 |
| 14 | 12 | 4 |
| 13 | 13 | 3 |

Check [the CSV](../examples/bars.csv). The first two averages are absent. To change the window without editing the formula, append `--params '{"n":2}'`. Rerun with `verify` to compare multiple ways of processing the same candles.

## FAQ

**Can the engine download prices?** Supply candles or bind data in the Rust host. There is no feed client, execution service or brokerage account.

**Can I use only Python?** A compatible native wheel works without Rust on the target. Building from the source checkout requires Rust. Lists and dictionaries work without NumPy or pandas.

**Why does a valid expression fail at startup?** A compiled formula can require other instruments, a window, event feeds or a drawing host. Inspect `check` before choosing an adapter. Start with `examples/basic.locus` to test installation.

**Why is the last value different after reload?** Compare timestamps, history origin and confirmation state. A script can also use tick-persistent variables or a developing second clock. See [time-series semantics](time-series.md).

**How do I report an unexpected number?** Include the version, parameters, a minimal synthetic row sequence, every preview and close, your expected arithmetic and tolerance. Keep customer data and third-party source out of reports. See [security reporting](../SECURITY.md) for sensitive issues.
