# Changelog

## [0.1.0-alpha.3](https://github.com/HZXJason/Locus-Formula/releases/tag/v0.1.0-alpha.3) • Larger studies and period boundaries

- Raise the pre-optimization limit from 32,768 to 131,072 operations. Widen register and collection references so long programs can preserve map and slice history through live revisions. Implicit lower-timeframe buffers keep their previous size limits.
- Add [`max_last_bar_steps`](docs/language.md#last-bar-loops) for eligible runtime loops. The default stays at one million steps.
- End continuous intraday buckets at UTC midnight. Group multi-day bars by eligible dates within each year. Use `1w` to keep calendar-week semantics where you previously used `7d`. Recompute affected histories after upgrading. See the [worked example](docs/time-series.md#period-boundaries).
- Low-level Rust users constructing `IndicatorHeader` literals should initialize `max_last_bar_steps` to `None` for default behavior. The `ObjectColumn` constructor ordinal and optional stride now use `u32`. Recompile clients. Python wheels use version `0.1.0a3`.

## 0.1.0-alpha.2 • First public alpha

- Compile parameterized formulas once and create independent Rust streams for history, repeated previews, final closes and corrections.
- Provide a native Python extension for records, NumPy arrays and pandas frames, with explicit time conversion and optional dependencies.
- Compare closed history, live revisions, shortened prefixes and changed history origins in Rust. Expose reproducible evidence through the JSON CLI and a browser worker.
- Validate a local Hub computation package against a restricted policy and deterministic fixture. Report content, executable and review identities separately.
- Include host examples for independent clocks, delayed peers, scene objects and supplied Pine libraries. Native v5/v6 indicator coverage remains partial.
- Add an offline bilingual Playground, scalar tests, replay examples, benchmarks and cross-platform verification workflows.
- Give observed replay differences priority over missing history. Report calendar limits across adapters and reject out-of-range openings. Preserve schema 1 aliases for capability fields.
- Stop replay on a runtime fault, validate parameter overrides without a redundant default specialization and use structured Python errors for history limits.

Release artifacts and source are available through [GitHub Releases](https://github.com/HZXJason/Locus-Formula/releases/tag/v0.1.0-alpha.2). See [MPL-2.0](LICENSE), [NOTICE](NOTICE) and [third-party notices](THIRD_PARTY_NOTICES.txt).
