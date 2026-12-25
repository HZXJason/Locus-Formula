"""Measure the installed Python wheel on deterministic, synthetic candles.

Run from the checkout after installing the pandas extra. JSON contains raw
samples. Use one size per process for less ambiguous process high-water marks.
"""

from __future__ import annotations

import argparse
import json
import platform
import statistics
import sys
from importlib.metadata import version
from time import perf_counter_ns

import numpy as np
import pandas as pd
from locus_formula import Program, capabilities
from locus_formula._bars import frame_matrix

SOURCES = {
    "ema": "Fast: EMA(C, 12);",
    "pair": "Fast: EMA(C, 12); Slow: EMA(C, 26);",
    "combined": (
        "Mid: MA(C, 20); Upper: Mid + 2 * STDEV(C, 20); "
        "Strength: RSI(C, 14); Trigger: CROSS(C, Upper);"
    ),
}


def peak_bytes():
    try:
        import resource
    except ImportError:
        return None
    rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return rss if sys.platform == "darwin" else rss * 1024


def measure(function, repeat, batch=1):
    samples = []
    for _ in range(repeat + 1):
        start = perf_counter_ns()
        for _ in range(batch):
            function()
        samples.append((perf_counter_ns() - start) / (1_000_000 * batch))
    first = samples.pop(0)
    return {
        "first_ms": first,
        "median_ms": statistics.median(samples),
        "p95_ms": float(np.percentile(samples, 95)),
        "batch": batch,
        "samples_ms": samples,
    }


def bars(n):
    i = np.arange(n)
    price = 100 + np.sin(i / 5)
    return np.column_stack(
        (1_735_689_600_000 + i * 60_000, price, price + 1, price - 1, price, i % 100)
    )


def benchmark(n, repeat):
    data = bars(n)
    frame = pd.DataFrame(
        data, columns=["time", "open", "high", "low", "close", "volume"]
    )
    results = {"frame_to_matrix": measure(lambda: frame_matrix(frame, "ms"), repeat)}
    for name, source in SOURCES.items():
        program = Program(source)
        engine = program.engine()
        results[name + "_numpy"] = measure(lambda: engine.history(data), repeat)
        if name == "pair":
            results["pair_pandas"] = measure(lambda: engine.history(frame), repeat)
            if n <= 10_000:
                rows = data.tolist()
                results["pair_lists"] = measure(lambda: engine.history(rows), repeat)
            reference = np.column_stack(
                [frame.close.ewm(span=span, adjust=False).mean() for span in (12, 26)]
            )
            observed = engine.history(data)
            np.testing.assert_allclose(observed, reference, rtol=1e-12, atol=1e-12)
            np.testing.assert_array_equal(engine.history(frame).to_numpy(), observed)
            max_error = float(np.max(np.abs(observed - reference)))
            engine.history(data[:-1])
            current = data[-1].tolist()
            results["same_bar_update"] = measure(
                lambda: engine.update(current), repeat, 1000
            )
            np.testing.assert_array_equal(engine.close(current)["values"], observed[-1])
            assert engine.close(current) is None

            def advance():
                current[0] += 60_000
                engine.close(current)

            results["next_bar_close"] = measure(advance, repeat, 1000)
    return {
        "bars": n,
        "timings": results,
        "pair_max_abs_error_vs_ewm": max_error,
        "process_peak_rss_bytes": peak_bytes(),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sizes", type=int, nargs="+", default=[1000, 10_000, 100_000])
    parser.add_argument("--repeat", type=int, default=9)
    args = parser.parse_args()
    if args.repeat < 2 or min(args.sizes) < 2:
        parser.error("Use at least two repetitions and two rows")
    unique = iter(
        f"Line{i}: EMA(C, 12); Slow: EMA(C, 26);" for i in range(args.repeat + 1)
    )
    compile_times = measure(lambda: Program(next(unique)), args.repeat)
    program = Program(SOURCES["pair"])
    report = {
        "python": sys.version,
        "platform": platform.platform(),
        "architecture": platform.machine(),
        "packages": {p: version(p) for p in ("locus-formula", "numpy", "pandas")},
        "core": capabilities(),
        "sources": SOURCES,
        "repeat": args.repeat,
        "compile_unique_pair": compile_times,
        "reuse_program": measure(program.engine, args.repeat, 100),
        "runs": [benchmark(n, args.repeat) for n in args.sizes],
    }
    print(json.dumps(report, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
