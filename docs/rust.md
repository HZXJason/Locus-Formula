# Rust API and error handling

Add the path dependency shown in the [quick start](../README.md#rust). Build searchable API documentation with `cargo doc --locked -p locus-formula --lib --no-deps --open`. The top-level adapter is the preferred interface. Host modules are experimental in this alpha. Pin the exact source snapshot across applications.

```rust
use locus_formula::{Inputs, Limits, Program};

fn main() -> Result<(), locus_formula::EngineError> {
    let inputs = Inputs::from([("n".into(), 8.into())]);
    let p = Program::compile("N := INPUT(3,1,50,1); Center:MA(C,N);", &inputs)?;
    let mut a = p.with_limits(Limits { bars: 20_000, ..Default::default() })?;
    let b = p.engine()?;
    assert_eq!(a.outputs()[0].key, "center");
    assert!(a.history(&[], true)?.is_empty());
    assert_eq!(b.work_used(), 0);
    Ok(())
}
```

| API | Contract |
|---|---|
| `capabilities()` | Build version, language profile and default ceilings |
| `validate_formula` | Parse the default configuration and inspect diagnostics and schema without data |
| `Program::compile` | Check case-sensitive parameter keys, types, choices and bounds, then specialize. Clone to share instructions |
| `compiled()`, `display_dependencies()` | Inspect input schemas, history requirements, operations, data and chart usage before admission |
| `engine()`, `with_limits` | Construct independent streams with default or explicit budgets |
| `FormulaEngine::new`, `with_inputs` | Compile and open a single numeric stream. `Engine` is the same type |
| `outputs()` | Ordered operand descriptors. Match `Row.values` by position, persist column keys |
| `history`, `history_until` | Validate and replace history. A cancellation predicate is checked between chunks |
| `update`, `close` | Supply a complete candle. `Ok(None)` means the valid event was ignored |
| `recommended_warmup()`, `health()`, `work_used()` | Nominal depth, runtime counters and estimated instruction credits |
| `reset()` | Clear state and charged work while preserving the plan |
| `parts()`, `Engine::from_kernel` | Bind clocks and host context before starting a numeric adapter |

## Error reference

Match `EngineError` in code. Treat the human message as diagnostic text.

| Variant | Meaning and recovery |
|---|---|
| `Compile` | Read the one-based source line and column, including binding errors. Fix the input or provide the required host |
| `UnknownInput`, `InvalidInput` | Obtain keys and types from the actual program. Send typed scalars |
| `InvalidBar`, `Order` | Correct the indicated UTC time or candle. History admission rejects bad data before replacing state |
| `NoSeries` | Use a scene host for drawing-only programs |
| `Budget` | Reduce work or split independent streams. Splitting the history of a recursive indicator changes its seed |
| `Cancelled`, `Incomplete` | Replay was interrupted or returned too few points. The engine clears this replay |
| `EmptySample`, `ClockGrid`, `HostRequired` | Supply nonempty verification data, a continuous UTC minute grid if selected, or a compatible host |
| `EventLost` | An ordered verification step produced no row. Inspect the event trace |
| `Runtime` | Inspect the nested diagnostic and zero-based bar index. Failed batch replay resets. After a live error, discard the row and reset or rebuild from verified history |

The [CLI](cli.md) uses its own JSON diagnostic codes. [Python exceptions](../python/README.md) and [WASM errors](wasm.md) preserve adapter-specific detail. See [limits](../SECURITY.md) before embedding.
