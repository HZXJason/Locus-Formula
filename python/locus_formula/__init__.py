"""Compile Locus formulas and evaluate historical or live candles locally."""

from __future__ import annotations

import json
import sys
from collections.abc import Iterator, Mapping, Sequence
from typing import TYPE_CHECKING, Any, Optional, TypedDict, overload

from . import _native
from ._bars import Candle, candle, check_unit, frame_matrix, numpy_matrix
from ._bars import TimeUnit as TimeUnit
from ._native import FormulaError as FormulaError

if TYPE_CHECKING:
    import numpy as np
    import pandas as pd


__all__ = [
    "FormulaEngine",
    "FormulaError",
    "Program",
    "Row",
    "TimeUnit",
    "capabilities",
    "validate",
]


class Row(TypedDict):
    """UTC milliseconds and values in output order. None marks a gap."""

    time: int
    values: list[Optional[float]]


def validate(source: str) -> dict[str, Any]:
    """Return diagnostics and the default input/output schema without a feed."""
    return json.loads(_native.validate(source))


def capabilities() -> dict[str, Any]:
    """Return the shared core's version, language profile and default budgets."""
    return json.loads(_native.capabilities())


_LIMITS = capabilities()["limits"]


def _history_limit(rows: int) -> FormulaError:
    err = FormulaError(f"History exceeds {rows} rows")
    err.line = err.column = err.bar_index = err.time = None
    return err


class Program:
    """A compiled formula with fixed parameter values and no stream state."""

    def __init__(self, source: str, inputs: Mapping[str, Any] | None = None) -> None:
        if inputs is not None and not isinstance(inputs, Mapping):
            raise TypeError("inputs must map parameter keys to values")
        params = {} if inputs is None else dict(inputs)
        if any(not isinstance(k, str) for k in params):
            raise TypeError("Input keys must be strings")
        self._program = _native.NativeProgram(
            source, json.dumps(params, allow_nan=False)
        )

    def engine(self, *, time_unit: TimeUnit = "ms") -> FormulaEngine:
        """Create a fresh stream, reusing the compiled instructions."""
        return FormulaEngine(self, time_unit=time_unit)


class FormulaEngine:
    """One formula on one stream. Numeric time_unit affects inputs only."""

    def __init__(
        self,
        source: str | Program,
        inputs: Mapping[str, Any] | None = None,
        *,
        time_unit: TimeUnit = "ms",
    ) -> None:
        check_unit(time_unit)
        if isinstance(source, Program):
            if inputs is not None:
                raise TypeError("Supply input overrides when compiling the Program")
            program = source
        else:
            program = Program(source, inputs)
        self._engine = program._program.engine()
        self._time_unit = time_unit
        self._outputs = self._engine.outputs
        self._keys = tuple(output["key"] for output in self.outputs)
        self._max_rows = min(_LIMITS["bars"], _LIMITS["cells"] // len(self._keys))

    @property
    def outputs(self) -> list[dict[str, Any]]:
        """Numeric descriptors, including output keys and plotting hints."""
        return json.loads(self._outputs)

    @property
    def output_keys(self) -> tuple[str, ...]:
        """Column names in the order used by rows and NumPy matrices."""
        return self._keys

    @property
    def recommended_warmup(self) -> int:
        """Nominal window size. Recursive results can depend on earlier bars."""
        return self._engine.recommended_warmup

    @property
    def health(self) -> dict[str, Any]:
        """Committed bars, runtime diagnostics and estimated work since reset."""
        return {**json.loads(self._engine.health), "workUsed": self._engine.work_used}

    def reset(self) -> None:
        """Clear closed and live data while retaining the compiled formula."""
        self._engine.reset()

    @overload
    def history(self, bars: pd.DataFrame, last_closed: bool = True) -> pd.DataFrame: ...

    @overload
    def history(self, bars: np.ndarray, last_closed: bool = True) -> np.ndarray: ...

    @overload
    def history(
        self, bars: Sequence[Any] | Iterator[Any], last_closed: bool = True
    ) -> list[Row]: ...

    def history(self, bars: Any, last_closed: bool = True) -> Any:
        """Replace history. DataFrames and matrices return matching containers.

        Iterables of dictionaries or six-field sequences return a list of Rows.
        Set last_closed=False to leave the last candle open.
        """
        if not isinstance(last_closed, bool):
            raise TypeError("last_closed must be a bool")
        if hasattr(bars, "__len__") and len(bars) > self._max_rows:
            raise _history_limit(self._max_rows)
        # A frame/array implies that the caller has imported the optional module.
        pandas = sys.modules.get("pandas")
        if pandas is not None and isinstance(bars, pandas.DataFrame):
            data = frame_matrix(bars, self._time_unit)
            values = self._engine.history_array(data, last_closed)
            return pandas.DataFrame(values, index=bars.index, columns=self._keys)
        numpy = sys.modules.get("numpy")
        if numpy is not None and isinstance(bars, numpy.ndarray):
            return self._engine.history_array(
                numpy_matrix(bars, self._time_unit), last_closed
            )
        if isinstance(bars, (Mapping, str, bytes)):
            raise TypeError("history expects a sequence of candles")
        data_rows: list[Candle] = []
        for bar in bars:
            if len(data_rows) >= self._max_rows:
                raise _history_limit(self._max_rows)
            data_rows.append(candle(bar, self._time_unit))
        result = self._engine.history(data_rows, last_closed)
        return [Row(time=t, values=v) for t, v in result]

    def _push(self, bar: Any, closed: bool) -> Row | None:
        point = self._engine.push(candle(bar, self._time_unit), closed)
        if point is None:
            return None
        return Row(time=point[0], values=point[1])

    def update(self, bar: Any) -> Row | None:
        """Preview a complete candle. Stale events return None."""
        return self._push(bar, False)

    def close(self, bar: Any) -> Row | None:
        """Commit a candle. Duplicate or stale closes return None."""
        return self._push(bar, True)
