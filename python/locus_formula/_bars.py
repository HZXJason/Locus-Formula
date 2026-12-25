"""Normalize host candles, preserving exact millisecond boundaries."""

from __future__ import annotations

import sys
from collections.abc import Mapping
from numbers import Integral, Real
from typing import Any, Literal

FIELDS = ("time", "open", "high", "low", "close", "volume")
Candle = tuple[int, float, float, float, float, float]
TimeUnit = Literal["s", "ms", "us", "ns"]
# Only guard conversion precision here. Rust checks the calendar range
# consistently for records, matrices and frames.
_MAX_FLOAT_INTEGER = 2**53 - 1
_DIVISORS = {"s": 1, "ms": 1, "us": 1000, "ns": 1_000_000}


def check_unit(unit: TimeUnit) -> None:
    if unit not in _DIVISORS:
        raise ValueError("time_unit must be one of 's', 'ms', 'us' or 'ns'")


def _fields(labels: Any) -> dict[str, Any]:
    columns = {}
    for label in labels:
        if isinstance(label, str):
            key = label.lower()
            if key in FIELDS:
                if key in columns:
                    raise ValueError(f"Duplicate candle field {key!r}")
                columns[key] = label
    for key in FIELDS[1:]:
        if key not in columns:
            raise ValueError(f"Missing candle field {key!r}")
    return columns


def _datetime_ms(index: Any) -> Any:
    if index.tz is None:
        raise ValueError("Localize timestamps to a timezone or use integer UTC times")
    if index.hasnans:
        raise ValueError("Missing candle timestamp")
    # Pandas versions differ on round_ok support. Compare the actual instants.
    millis = index.as_unit("ms")
    if not (millis == index).all():
        raise ValueError("Timestamps must be aligned to whole milliseconds")
    return millis.asi8


def _time_dtype(dtype: Any) -> None:
    if dtype.kind not in "iu" and not (dtype.kind == "f" and dtype.itemsize == 8):
        raise TypeError("Use integer or float64 UTC timestamps")


def _numeric_ms(times: Any, unit: TimeUnit) -> Any:
    import numpy as np

    _time_dtype(times.dtype)
    if times.dtype.kind == "f" and (
        not np.isfinite(times).all()
        or (np.abs(times) > _MAX_FLOAT_INTEGER).any()
        or (times != np.trunc(times)).any()
    ):
        raise ValueError("Expected exactly representable integer timestamps")
    if unit == "s":
        # Bounds before multiplication prevent wraparound for signed/unsigned arrays.
        limit = _MAX_FLOAT_INTEGER // 1000
        if ((times > limit) | (times < -limit)).any():
            raise ValueError("Candle time out of range")
        return times.astype(np.int64, copy=False) * 1000
    if unit == "ms":
        return times
    divisor = _DIVISORS[unit]
    if (times % divisor != 0).any():
        raise ValueError("Timestamps must be aligned to whole milliseconds")
    return times // divisor


def frame_matrix(frame: Any, unit: TimeUnit) -> Any:
    import numpy as np
    import pandas as pd

    keys = _fields(frame.columns)
    if "time" in keys:
        column = frame[keys["time"]]
        if pd.api.types.is_datetime64_any_dtype(column):
            times = _datetime_ms(pd.DatetimeIndex(column))
        else:
            _time_dtype(column.dtype)
            if column.isna().any():
                raise ValueError("Missing candle timestamp")
            # Preserve integer nanoseconds through the divisibility check.
            dtype = {"u": np.uint64, "i": np.int64, "f": np.float64}[column.dtype.kind]
            times = _numeric_ms(column.to_numpy(dtype=dtype), unit)
    elif isinstance(frame.index, pd.DatetimeIndex):
        times = _datetime_ms(frame.index)
    else:
        raise ValueError("Provide a time column or a timezone-aware DatetimeIndex")

    data = np.empty((len(frame), len(FIELDS)), dtype=np.float64)
    data[:, 0] = times
    for i, key in enumerate(FIELDS[1:], 1):
        col = frame[keys[key]]
        if col.dtype.kind not in "iuf":
            raise TypeError(f"Expected a numeric {key} column")
        data[:, i] = col.to_numpy(dtype=np.float64, na_value=np.nan)
    return data


def numpy_matrix(data: Any, unit: TimeUnit) -> Any:
    import numpy as np

    if data.ndim != 2 or data.shape[1] != len(FIELDS):
        raise ValueError(
            "Expected an (N, 6) array of time, open, high, low, close, volume"
        )
    if np.ma.isMaskedArray(data):
        raise TypeError("Masked candle arrays are not supported")
    _time_dtype(data.dtype)
    if unit == "ms":
        # Borrow already aligned f64 data, including read-only strided views.
        return np.require(data, dtype=np.float64, requirements=["A", "E"])
    times = _numeric_ms(np.asarray(data)[:, 0], unit)
    matrix = np.array(data, dtype=np.float64, copy=True)
    matrix[:, 0] = times
    return matrix


def _scalar_ms(time: Any, unit: TimeUnit) -> int:
    if isinstance(time, bool) or not isinstance(time, Real):
        raise TypeError("Expected an integer UTC timestamp")
    if isinstance(time, Integral):
        value = int(time)
    else:
        number = float(time)
        if (
            not number.is_integer()
            or abs(number) > _MAX_FLOAT_INTEGER
            or number != time
        ):
            raise ValueError("Expected exactly representable integer timestamp")
        value = int(number)
    millis, remainder = divmod(value, _DIVISORS[unit])
    if remainder:
        raise ValueError("Timestamps must be aligned to whole milliseconds")
    if unit == "s":
        millis *= 1000
    if abs(millis) > _MAX_FLOAT_INTEGER:
        raise ValueError("Candle time out of range")
    return millis


def candle(bar: Any, unit: TimeUnit) -> Candle:
    pd = sys.modules.get("pandas")
    np = sys.modules.get("numpy")
    is_series = pd is not None and isinstance(bar, pd.Series)
    if isinstance(bar, Mapping) or is_series:
        keys = _fields(bar.index if is_series else bar)
        if "time" in keys:
            time = bar[keys["time"]]
        elif is_series and pd is not None and isinstance(bar.name, pd.Timestamp):
            time = bar.name
        else:
            raise ValueError("Missing candle field 'time'")
        values = [bar[keys[key]] for key in FIELDS[1:]]
    else:
        if np is not None and isinstance(bar, np.ndarray):
            if bar.ndim != 1 or np.ma.isMaskedArray(bar):
                raise ValueError("Expected a single unmasked candle")
            _time_dtype(bar.dtype)
        if isinstance(bar, (str, bytes)) or len(bar) != len(FIELDS):
            raise ValueError("Expected six candle fields in time, OHLCV order")
        time, *values = bar

    if pd is not None and isinstance(time, pd.Timestamp):
        millis = int(_datetime_ms(pd.DatetimeIndex([time]))[0])
    else:
        if np is not None and isinstance(time, np.floating):
            _time_dtype(time.dtype)
        millis = _scalar_ms(time, unit)
    if any(isinstance(x, bool) or not isinstance(x, Real) for x in values):
        raise TypeError("Expected numeric OHLCV values")
    o, h, low, c, v = map(float, values)
    return millis, o, h, low, c, v
