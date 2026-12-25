"""Optional table adapters. Exercise with the pandas extra installed."""

import unittest

from locus_formula import FormulaEngine, FormulaError, capabilities
from test_engine import BARS, EXPECTED, SOURCE

try:
    import numpy as np
except ImportError:
    np = None
try:
    import pandas as pd
except ImportError:
    pd = None


@unittest.skipIf(np is None, "install the numpy extra")
class ArrayTest(unittest.TestCase):
    def setUp(self):
        self.e = FormulaEngine(SOURCE)
        self.bars = np.array([list(b.values()) for b in BARS])
        self.expected = np.array(EXPECTED, dtype=np.float64)

    def test_calendar_range_is_checked_for_arrays(self):
        for time in (capabilities()["maxTimeMs"] + 1, capabilities()["minTimeMs"] - 1):
            data = self.bars[:1].copy()
            data[0, 0] = time
            with self.assertRaises(FormulaError) as err:
                self.e.history(data)
            self.assertEqual(err.exception.time, time)

    def test_numeric_and_strided(self):
        view = np.empty((len(BARS), 12))[:, ::2]
        view[:] = self.bars
        view.flags.writeable = False
        for data in (view, self.bars.astype("int64"), np.asfortranarray(self.bars)):
            result = self.e.history(data)
            self.assertEqual(result.dtype, np.float64)
            self.assertEqual(result.shape, (4, 2))
            np.testing.assert_equal(result, self.expected)
        self.assertEqual(self.e.history(self.bars[:0]).shape, (0, 2))

    def test_units_and_precision(self):
        for unit, multiplier in (
            ("s", 0.001),
            ("ms", 1),
            ("us", 1000),
            ("ns", 1_000_000),
        ):
            data = self.bars.astype("int64")
            data[:, 0] = data[:, 0] * multiplier
            snapshot = data.copy()
            stream = FormulaEngine(SOURCE, time_unit=unit)
            np.testing.assert_equal(stream.history(data, False), self.expected)
            np.testing.assert_equal(snapshot, data)
            self.assertEqual(stream.close(data[-1])["time"], BARS[-1]["time"])
        for defect in (data.astype("float64"), data + 1):
            with self.assertRaises(ValueError):
                stream.history(defect)
        for dtype in ("uint64", "int64"):
            data = self.bars.astype(dtype)
            data[0, 0] = np.iinfo(dtype).max
            with self.assertRaises(ValueError):
                FormulaEngine(SOURCE, time_unit="s").history(data)

    def test_live_numpy_rows(self):
        self.e.history(self.bars, last_closed=False)
        self.assertEqual(self.e.update(self.bars[-1])["values"], EXPECTED[-1])
        self.assertEqual(self.e.close(self.bars[-1])["time"], BARS[-1]["time"])
        self.assertIsNone(self.e.close(self.bars[-1]))

    def test_reject_shape_precision_and_invalid_bars(self):
        for invalid in (
            self.bars[0],
            self.bars[:, 1:],
            self.bars.astype("float32"),
            self.bars.astype("object"),
            np.ma.array(self.bars),
        ):
            with self.assertRaises((ValueError, TypeError)):
                self.e.history(invalid)
        for col, value in ((0, 0.25), (0, np.nan), (0, -1e20), (3, 20), (5, np.inf)):
            bad = self.bars.copy()
            bad[0, col] = value
            with self.assertRaises(ValueError):
                self.e.history(bad)


@unittest.skipIf(pd is None, "install the pandas extra")
class FrameTest(unittest.TestCase):
    def setUp(self):
        self.e = FormulaEngine(SOURCE)
        self.frame = pd.DataFrame(BARS)
        self.indexed = self.frame.drop(columns="time")
        times = pd.to_datetime(self.frame.time, unit="ms", utc=True)
        self.indexed.index = pd.DatetimeIndex(times).tz_convert("Asia/Taipei")

    def test_shuffled_columns_and_custom_index(self):
        frame = self.frame.rename(columns=str.upper).iloc[:, ::-1].copy()
        frame["Other"] = "ignore"
        frame.index = [3, 4, 8, 9]
        frame["VOLUME"] = frame["VOLUME"].astype("Int64")
        original = frame.copy()
        result = self.e.history(frame, last_closed=False)
        pd.testing.assert_frame_equal(frame, original)
        pd.testing.assert_frame_equal(
            result,
            pd.DataFrame(
                EXPECTED, columns=["average", "spread"], index=frame.index, dtype=float
            ),
        )
        self.assertEqual(self.e.close(frame.iloc[-1])["values"], EXPECTED[-1])

    def test_timezone_and_resolution(self):
        for unit in ("s", "ms", "us", "ns"):
            frame = self.indexed.copy()
            frame.index = frame.index.as_unit(unit)
            result = self.e.history(frame, last_closed=False)
            self.assertTrue(result.index.equals(frame.index))
            self.assertTrue(np.isnan(result.average.iloc[0]))
            self.assertEqual(self.e.close(frame.iloc[-1])["time"], BARS[-1]["time"])
            timestamps = frame.reset_index()
            self.e.history(timestamps, last_closed=False)
            self.assertEqual(
                self.e.close(timestamps.iloc[-1])["time"], BARS[-1]["time"]
            )

    def test_stream_and_two_ema_columns_against_pandas(self):
        price = 100 + np.sin(np.arange(100_000) / 5)
        data = pd.DataFrame(
            {
                "time": 1735689600000 + np.arange(len(price)) * 60000,
                "open": price,
                "high": price + 1,
                "low": price - 1,
                "close": price,
                "volume": 10,
            }
        )
        engine = FormulaEngine("Fast: EMA(C, 12); Slow: EMA(C, 26);")
        result = engine.history(data)
        for key, span in (("fast", 12), ("slow", 26)):
            reference = data.close.ewm(span=span, adjust=False).mean()
            np.testing.assert_allclose(result[key], reference, rtol=1e-12, atol=1e-12)
        matrix = data.to_numpy()
        np.testing.assert_equal(result.to_numpy(), engine.history(matrix))
        engine.history(matrix[:-1])
        np.testing.assert_equal(
            engine.close(matrix[-1])["values"], result.iloc[-1].to_numpy()
        )

    def test_dst_fold_and_exact_ns(self):
        frame = self.indexed.copy()
        frame.index = pd.date_range(
            "2025-11-02T05:30:00", periods=4, freq="30min", tz="UTC"
        ).tz_convert("America/New_York")
        # 01:30 EDT and 01:30 EST are different instants.
        self.assertEqual(frame.index[0].hour, frame.index[2].hour)
        self.assertTrue(self.e.history(frame).index.equals(frame.index))
        data = self.frame.copy()
        data["time"] = (data.time * 1_000_000).astype("Int64")
        stream = FormulaEngine(SOURCE, time_unit="ns")
        result = stream.history(data)
        pd.testing.assert_frame_equal(result, self.e.history(self.frame))
        data.loc[0, "time"] += 1
        with self.assertRaisesRegex(ValueError, "milliseconds"):
            stream.history(data)
        data.loc[0, "time"] = pd.NA
        with self.assertRaises(ValueError):
            stream.history(data)
        self.assertTrue(self.e.history(frame.iloc[:0]).empty)

    def test_invalid_time_and_missing_values(self):
        for index in (
            self.indexed.index.tz_localize(None),
            self.indexed.index + pd.Timedelta(microseconds=1),
            self.indexed.index.where([True, True, True, False]),
        ):
            with self.assertRaises(ValueError):
                self.e.history(self.indexed.set_axis(index, axis=0))
        invalid = self.frame.copy()
        invalid.loc[0, "close"] = np.nan
        for frame in (
            invalid,
            self.frame.drop(columns="time"),
            self.frame.drop(columns="open"),
            self.frame.assign(LOW=0),
            self.frame.iloc[::-1],
        ):
            with self.assertRaises(ValueError):
                self.e.history(frame)


if __name__ == "__main__":
    unittest.main()
