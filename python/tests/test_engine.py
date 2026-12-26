"""Run against a locally installed wheel, independently of the source tree."""

import csv
import unittest
from pathlib import Path

from locus_formula import FormulaEngine, FormulaError, Program, capabilities, validate

EXAMPLES = Path(__file__).resolve().parents[2] / "examples"
SOURCE = (EXAMPLES / "basic.locus").read_text(encoding="utf8")
with (EXAMPLES / "bars.csv").open(encoding="utf8") as file:
    BARS = [
        {k: int(v) if k == "time" else float(v) for k, v in row.items()}
        for row in csv.DictReader(file)
    ]
EXPECTED = [[None, 2.0], [None, 3.0], [12.0, 4.0], [13.0, 3.0]]


class EngineTest(unittest.TestCase):
    def test_reuse_reset_and_correction(self):
        program = Program(SOURCE, {"n": 2})
        a, b = program.engine(), program.engine()
        rows = a.history(BARS, last_closed=False)
        self.assertEqual(a.health["committedBars"], 3)
        self.assertEqual(b.health["committedBars"], 0)
        a.reset()
        self.assertEqual(a.health["workUsed"], 0)
        self.assertEqual(a.health["committedBars"], 0)
        self.assertEqual([a.close(bar) for bar in BARS], rows)
        corrected = [*BARS[:-1], dict(BARS[-1], close=15)]
        self.assertEqual(a.history(corrected), b.history(corrected))
        self.assertNotEqual(a.history(corrected)[-1], rows[-1])
        with self.assertRaises(TypeError):
            FormulaEngine(program, {"n": 3})

    def test_precise_utc_units(self):
        for unit, stamp in (
            ("s", 1_735_689_600),
            ("ms", 1_735_689_600_000),
            ("us", 1_735_689_600_000_000),
            ("ns", 1_735_689_600_000_000_000),
        ):
            e = FormulaEngine(SOURCE, time_unit=unit)
            bar = dict(BARS[0], time=stamp)
            self.assertEqual(e.update(bar)["time"], BARS[0]["time"])
            self.assertEqual(e.close(bar), e.history([bar])[0])
        for unit, invalid in (
            ("s", 1.2),
            ("ms", 5.5),
            ("us", -1001),
            ("ns", 10**18 + 1),
            ("ns", 1e18),
        ):
            with self.assertRaises(ValueError):
                FormulaEngine(SOURCE, time_unit=unit).close(dict(BARS[0], time=invalid))
        with self.assertRaises(ValueError):
            FormulaEngine(SOURCE, time_unit="auto")

    def test_diagnostic_coordinates_and_limits(self):
        bad = "First: C;\nBad: C+;"
        error = validate(bad)["error"]
        with self.assertRaises(FormulaError) as raised:
            Program(bad)
        self.assertEqual(raised.exception.line, error["line"])
        self.assertEqual(raised.exception.column, error["column"])
        self.assertIsNone(raised.exception.bar_index)
        with self.assertRaises(FormulaError) as raised:
            FormulaEngine(SOURCE).history([BARS[0]] * 2)
        self.assertEqual(raised.exception.time, BARS[0]["time"])
        limits = capabilities()["limits"]
        self.assertGreaterEqual(limits["bars"], 100_000)
        with self.assertRaisesRegex(FormulaError, "History exceeds"):
            FormulaEngine(SOURCE).history(range(limits["bars"] + 1))

    def test_cell_limit_is_a_structured_error_for_sized_and_streamed_input(self):
        src = " ".join(f"V{i}: C + {i};" for i in range(10))
        engine = FormulaEngine(src)
        engine.history(BARS[:1])
        cap = capabilities()["limits"]["cells"] // 10
        with self.assertRaisesRegex(FormulaError, f"History exceeds {cap}") as err:
            engine.history(range(cap + 1))
        self.assertIsInstance(err.exception, ValueError)
        for field in ("line", "column", "time", "bar_index"):
            self.assertIsNone(getattr(err.exception, field))
        # Exercise the iterator guard without materializing the entire budget.
        engine._max_rows = 1
        with self.assertRaisesRegex(FormulaError, "History exceeds 1") as err:
            engine.history(iter(BARS))
        self.assertIsNone(err.exception.bar_index)
        self.assertEqual(engine.health["committedBars"], 1)

    def test_capabilities_and_calendar_bounds(self):
        caps = capabilities()
        self.assertEqual(caps["sourceBytes"], caps["source_bytes"])
        self.assertEqual(caps["bufferBytes"], caps["buffer_bytes"])
        e = FormulaEngine(SOURCE)
        self.assertEqual(caps["limits"]["step"], 131_072)
        lo, hi = caps["minTimeMs"], caps["maxTimeMs"]
        for time in (lo, hi):
            self.assertEqual(e.history([dict(BARS[0], time=time)])[0]["time"], time)
        for time in (lo - 1, hi + 1, 8_640_000_000_000_000):
            with self.assertRaises(FormulaError) as err:
                e.update(dict(BARS[0], time=time))
            self.assertEqual(err.exception.time, time)

    def test_last_bar_allowance(self):
        source = 'INDICATOR("Last", max_last_bar_steps:=32000000); Result:C;'
        self.assertEqual(FormulaEngine(source).close(BARS[0])["values"], [10])
        with self.assertRaises(FormulaError):
            FormulaEngine(source.replace("32000000", "32000001"))

    def test_runtime_fault_and_recovery(self):
        src = 'IF C > 11 THEN runtime.error("range"); END;\nResult: C;'
        e = FormulaEngine(src)
        with self.assertRaisesRegex(FormulaError, "range") as raised:
            e.history(BARS)
        fault = raised.exception
        self.assertEqual((fault.line, fault.column), (1, 24))
        self.assertEqual((fault.bar_index, fault.time), (1, BARS[1]["time"]))
        self.assertEqual(e.health["committedBars"], 0)
        self.assertEqual(e.close(BARS[0])["values"], [10])
        e.reset()
        self.assertEqual(e.history(BARS[:1])[0]["values"], [10])

    def test_parallel_isolated_instances(self):
        from concurrent.futures import ThreadPoolExecutor

        program = Program(SOURCE)

        def run(shift):
            stream = program.engine()
            data = [dict(bar, time=bar["time"] + shift) for bar in BARS]
            for bar in data:
                stream.update(bar)
                stream.update(bar)
                stream.close(bar)
            return stream.health["committedBars"], stream.history(data)[-1]

        with ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(run, range(24)))
        for i, (n, row) in enumerate(results):
            self.assertEqual(n, len(BARS))
            self.assertEqual(row["time"], BARS[-1]["time"] + i)
            self.assertEqual(row["values"], EXPECTED[-1])

    def test_metadata_and_gaps(self):
        schema = validate(SOURCE)
        self.assertTrue(schema["valid"])
        self.assertEqual(schema["params"][0]["key"], "n")
        engine = FormulaEngine(SOURCE)
        self.assertEqual(engine.output_keys, ("average", "spread"))
        self.assertEqual(engine.outputs, schema["outputs"])
        self.assertEqual(engine.recommended_warmup, schema["recommendedWarmup"])
        rows = engine.history(iter(BARS))
        self.assertEqual([row["time"] for row in rows], [bar["time"] for bar in BARS])
        self.assertEqual([row["values"] for row in rows], EXPECTED)

    def test_parameters_and_isolation(self):
        a = FormulaEngine(SOURCE, {"n": 2})
        b = FormulaEngine(SOURCE)
        prices = [tuple(bar.values()) for bar in BARS]
        self.assertEqual(
            [r["values"][0] for r in a.history(prices)], [None, 11, 13, 13.5]
        )
        self.assertEqual([r["values"] for r in b.history(BARS)], EXPECTED)
        for inputs in (
            {"n": 0},
            {"n": 51},
            {"n": 2.5},
            {"n": True},
            {"N": 2},
            {"n": float("nan")},
        ):
            with self.subTest(inputs=inputs), self.assertRaises(ValueError):
                FormulaEngine(SOURCE, inputs)
        with self.assertRaises(TypeError):
            FormulaEngine(SOURCE, [("n", 2)])

    def test_preview_replacement_and_confirmation(self):
        e = FormulaEngine(SOURCE)
        rows = e.history(BARS, last_closed=False)
        changed = dict(BARS[-1], close=15)
        for _ in range(3):
            self.assertAlmostEqual(e.update(changed)["values"][0], 41 / 3)
        self.assertEqual(e.close(BARS[-1]), rows[-1])
        self.assertIsNone(e.close(BARS[-1]))
        self.assertIsNone(e.update(BARS[0]))
        self.assertEqual(e.history(BARS), rows)

    def test_first_update_and_implicit_commit(self):
        e = FormulaEngine(SOURCE)
        self.assertEqual([e.update(b)["values"] for b in BARS], EXPECTED)
        self.assertIsNone(e.close(BARS[-2]))
        self.assertEqual(e.close(BARS[-1])["values"], EXPECTED[-1])
        self.assertEqual(e.history([]), [])
        self.assertEqual(e.close(BARS[0])["values"], EXPECTED[0])

    def test_bad_history_preserves_live_state(self):
        e = FormulaEngine(SOURCE)
        e.history(BARS[:2])
        for wrong in ([BARS[1]] * 2, BARS[::-1], [dict(BARS[0], high=0)]):
            with self.assertRaises(ValueError):
                e.history(wrong)
        self.assertEqual(e.close(BARS[2])["values"], EXPECTED[2])

    def test_invalid_data_and_event_types(self):
        e = FormulaEngine(SOURCE)
        for patch in (
            {"time": 0.2},
            {"time": True},
            {"time": 10**20},
            {"low": 42},
            {"volume": -1},
            {"close": float("nan")},
            {"close": "10"},
        ):
            with self.subTest(patch=patch), self.assertRaises((ValueError, TypeError)):
                e.update(dict(BARS[0], **patch))
        for wrong in ([1, 2], {}, dict(BARS[0], Open=10)):
            with self.assertRaises(ValueError):
                e.close(wrong)
        with self.assertRaises(TypeError):
            e.history(BARS, last_closed=1)
        with self.assertRaises(TypeError):
            e.history(BARS[0])

    def test_syntax_diagnostics_and_unbound_request(self):
        bad = "First: C;\nBad: C+;"
        schema = validate(bad)
        self.assertFalse(schema["valid"])
        self.assertEqual(schema["error"]["line"], 2)
        with self.assertRaisesRegex(ValueError, "Line 2"):
            FormulaEngine(bad)
        with self.assertRaises(ValueError):
            FormulaEngine('Five: REQUEST("","5",C);')


if __name__ == "__main__":
    unittest.main()
