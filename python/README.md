# Locus Formula for Python

Compile an indicator into a reusable Rust program and evaluate it on your own candles. A Python stream accepts history, previews and confirmations in the same instance. The native extension runs in process, with no data service, CLI or desktop application.

## Install from a wheel

Download [the Python bundle](https://github.com/HZXJason/Locus-Formula/releases/download/v0.1.0-alpha.3/Locus-Formula-Python.zip) and unzip it. In a fresh virtual environment, run these commands from the extracted directory to install the matching CPython wheel.

```sh
python -m pip install --no-index --find-links . locus-formula==0.1.0a3
python -c "from locus_formula import FormulaEngine; print(FormulaEngine('Mid:(H+L)/2;').history([(0, 10, 12, 8, 11, 1)]))"
```

The bundle covers macOS arm64 and x86_64 and Linux x86_64 with glibc 2.35 or newer. Check the wheel tags against your interpreter and OS. For other targets use the [source release](https://github.com/HZXJason/Locus-Formula/releases/tag/v0.1.0-alpha.3). NumPy and pandas are optional and installed separately.

## Build from source

In a virtual environment at the repository root, choose the dependency set you need. Source builds require Rust 1.100 or newer. Pip installs maturin in its build environment.

```sh
python -m pip install .
python -m pip install '.[numpy]'
python -m pip install '.[pandas]'
```

The first command supports records and sequences with no additional Python packages. The pandas extra includes NumPy. Install a local wheel by passing its path to `python -m pip install` to skip Rust compilation. Local test coverage includes Apple Silicon macOS with CPython 3.9.6 and 3.12.13. The wheel's ABI tag indicates its intended interpreter range. Other platforms and interpreters require separate verification.

## Preview a candle before closing it

```python
from locus_formula import FormulaEngine, validate

source = 'N := INPUT(2, 1, 50, 1, "Window"); Mean: MA(C, N); Width: H-L;'
assert validate(source)["valid"]
engine = FormulaEngine(source, {"n": 2})
bars = [
    (1735689600000, 10, 11, 9, 10, 100),
    (1735689660000, 10, 13, 10, 12, 120),
]
rows = engine.history(bars, last_closed=False)
assert rows[0]["values"] == [None, 2.0]
assert engine.update((1735689660000, 10, 13, 10, 13, 125))["values"] == [11.5, 3.0]
assert engine.close(bars[-1])["values"] == [11.0, 3.0]
assert engine.close(bars[-1]) is None
```

Supply complete candles in strictly increasing order for history. The six fields are `time, open, high, low, close, volume`. Prices and volume must be finite. The range must contain open and close, and volume must be nonnegative. The adapter rejects missing inputs. A missing output may be expected during warm-up.

| Input to `history` | Result |
|---|---|
| Iterable of dictionaries or six-field sequences | List of rows with `time` and ordered `values`. Gaps are `None` |
| NumPy integer or float64 matrix of shape `(N, 6)` | float64 matrix of shape `(N, number of outputs)`. Gaps are `NaN` |
| pandas DataFrame | Numeric DataFrame on the original index with columns in `engine.output_keys` order. Gaps are `NaN` |

`history(bars)` replaces prior state. An empty history clears it. Use `last_closed=False` to keep the final candle open. Send the full revised candle each time. An update replaces a pending value at the same timestamp. A later candle commits any prior pending candle at its last observed value. Both live methods accept a dictionary, sequence, NumPy row or pandas Series and return a row or `None` for duplicate closes and stale events. Replay corrected history to change a closed bar.

## Reuse compiled instructions

```python
from locus_formula import Program, capabilities

program = Program("Fast: EMA(C, 9); Slow: EMA(C, 21); Signal: CROSS(Fast, Slow);")
a = program.engine(time_unit="s")
b = program.engine()
row = a.close(dict(time=1735689600, open=10, high=11, low=9, close=10, volume=50))
assert row["time"] == 1735689600000
assert b.health["committedBars"] == 0
a.reset()
assert a.health["workUsed"] == 0
print(capabilities()["limits"])
```

`Program(source, inputs)` fixes the input overrides at compile time. Each `program.engine()` has independent state. Serialize calls on a given instance. For concurrent streams, create independent instances. Compilation and numeric execution release the GIL. Input normalization, native snapshot creation and Python object conversion use the interpreter. For large histories, prefer arrays or frames to Python row objects.

## pandas and NumPy

```python
import numpy as np
import pandas as pd
from locus_formula import FormulaEngine

bars = pd.read_csv("examples/bars.csv")
engine = FormulaEngine("Fast: EMA(C, 12); Slow: EMA(C, 26);")
matrix = bars[["time", "open", "high", "low", "close", "volume"]].to_numpy()
outputs = engine.history(matrix)

bars.index = pd.to_datetime(bars.pop("time"), unit="ms", utc=True)
lines = engine.history(bars)
np.testing.assert_array_equal(outputs, lines.to_numpy())
assert list(lines.columns) == ["fast", "slow"]
print(bars.join(lines).tail())
```

Field names ignore case. Extra columns are ignored. An explicit `time` column takes precedence over the index. Without it, use a timezone-aware DatetimeIndex. The returned frame preserves the input index. Localize naive dates to the intended timezone before passing them in. Timestamped frames use the absolute instant even during a daylight-saving clock change.

- Numeric timestamps are opening times in integer UTC milliseconds by default. Pass `time_unit="s"`, `"ms"`, `"us"` or `"ns"` to the constructor for numeric input. The adapter never guesses units. Row dictionaries always return UTC milliseconds.
- Aware pandas timestamps carry their own resolution. Their values must land on whole milliseconds. Fractional numeric units and sub-millisecond times are rejected.
- Store epoch nanoseconds in integer columns. Converting such values to float64 first may lose precision. Floating timestamps beyond the exact integer range are rejected. To send a live row containing a nanosecond column, use an aware DatetimeIndex or a dictionary with an integer time. A heterogeneous pandas row may already have coerced the number to float.
- The array adapter borrows aligned float64 input where possible and takes one native candle snapshot before releasing the GIL. Do not mutate the input concurrently.

## Diagnostics and limits

```python
from locus_formula import FormulaError, Program, validate

source = "First: C;\nBad: C+;"
print(validate(source)["error"])
try:
    Program(source)
except FormulaError as fault:
    assert fault.line == 2
    print(fault.column, str(fault))
```

`validate(source)` returns schema and diagnostics with default parameters. Use the exact keys reported by `params`. A valid formula can still need host data at instantiation. `FormulaError` is a `ValueError` with optional `line`, `column`, `bar_index` and `time` fields. Source coordinates are one-based. The history bar and output cell budgets raise `FormulaError` even when an oversized input is rejected before conversion. The four diagnostic fields are `None` for these admission errors. See [the supported calendar range](../docs/time-series.md). Python conversion errors raise `TypeError` or `ValueError`. Incorrectly ordered or invalid candles fail before replay. After a runtime fault, reset and replay with corrected data.

`engine.outputs` returns numeric descriptors, `engine.recommended_warmup` gives the nominal window, and `engine.health` reports diagnostics, committed bars and estimated instruction credits. Recursive calculations can depend on the entire prefix. The adapter supports single-stream numeric results. Use Rust for independent data bindings, host-supplied clocks and drawing scenes. For untrusted inputs use a worker with external time and memory limits. Engine budgets do not bound the entire Python process.

## Test and measure

```sh
python -I -m unittest discover -s python/tests -v
python -I examples/python_stream.py
python -I examples/python_chart.py
python -I python/benchmark.py --sizes 1000 10000 100000 1000000 --repeat 9
```

The chart example, full suite and benchmark use the pandas extra. The stream example needs only the installed package. Open `examples/live_updates.ipynb` in a Jupyter kernel with the pandas extra to verify historical and live output side by side.

The benchmark reports the first call separately, then the median, interpolated 95th percentile and raw samples in milliseconds. Compilation uses a fresh output identifier for each call to avoid identical-source cache hits. Stream instantiation reuses the compiled program. Array and DataFrame times include conversion and output allocation. Frame-to-matrix timing measures input preparation alone. The simple pair uses EMA seeded by the first observation and is checked against pandas `ewm(adjust=False)`. Live timings average 1,000 calls per sample. Peak RSS is a process high-water mark on macOS and Linux, including Python, dependencies and reference arrays. Use one size per process to isolate peaks. For kernel-only measurements use the separate Rust benchmark.
