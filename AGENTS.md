# Engineering instructions

Keep changes in this checkout. Do not use external skills. Use synthetic inputs. Do not publish, upload, contact a service on a user's behalf or change the project license without explicit authorization. Read [NOTICE](NOTICE) and [SECURITY.md](SECURITY.md). Avoid copying third-party scripts, example data, fonts or screenshots into source.

## Map

- `src/engine.rs` owns the preferred API, checked parameter overrides and admission. `src/model.rs`, `src/calendar` and `src/series` define the host contracts.
- `src/formula/parser.rs` and its submodules compile the DSL and supported Pine source. `optimizer.rs` plans the work. `runtime.rs` and `runtime/` execute it. `src/formula/cache.rs` holds weak plans. Never put live state in that cache.
- `src/formula/{bound,multi,feeds,request,scene,alerts}.rs` separate values, clocks and side effects. Hosts decide what data was available at decision time.
- `src/verification.rs` is the shared replay implementation. CLI transport, function discovery and the stricter package policy live in `src/bin/cli`. Python and WebAssembly bindings belong in `python` and `web`. Keep calculations in Rust.

## Commands

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-features --all-targets -- -D warnings
cargo test --locked --workspace --all-features
RUSTDOCFLAGS="-D warnings -D missing_docs" cargo doc --locked --no-deps --lib -p locus-formula
python3 scripts/verify.py
python3 scripts/check_source.py
python3 scripts/notices.py --check
```

Use `python3 scripts/verify.py --all` with the [adapter prerequisites](docs/verification.md). Regenerate locked dependency notices with `python3 scripts/notices.py` and review the diff. Check newly added files before staging. The versioned source check uses the Git index for its file list. For benchmark changes use [these harnesses](docs/benchmarks.md).

## Adding a calculation

1. Write the definition including units, seed, window, first finite index, missing observations, constant input, zero denominators and signal equality boundaries. Add a scalar reference with synthetic input in `tests/math.rs` before changing production arithmetic.
2. Locate a similar parser operation. Add type and argument checks, a bounded state description, instruction lowering, optimizer dependencies and runtime behavior. Keep batch and streaming semantics aligned. Update the CLI signatures and [language](docs/language.md) where relevant.
3. For syntax, exercise diagnostics and source coordinates, nested control flow, invalid calls and resource excesses. Keep version-specific semantics gated. Verify Pine direct input separately from a DSL mode. State any translation limits.
4. Recompute prefixes from the same origin, check repeated previews and one final close, change one historical bar, then reset. Compare missing positions separately from finite tolerances. A shifted origin can change recursive seeds. Never align a series using an unpublished future close.
5. Preserve output keys, public type signatures, package versions, error codes and existing JSON meanings. Add fields compatibly. Discuss breaking or architectural changes first. Document scope and commands actually run. See [CONTRIBUTING.md](CONTRIBUTING.md).
