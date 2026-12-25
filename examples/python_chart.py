"""Map historical rows and a live candle into points a Python chart can use."""

from pathlib import Path

import pandas as pd
from locus_formula import FormulaEngine


def main() -> None:
    folder = Path(__file__).resolve().parent
    bars = pd.read_csv(folder / "bars.csv")
    bars.index = pd.to_datetime(bars.pop("time"), unit="ms", utc=True)
    source = (folder / "basic.locus").read_text(encoding="utf8")
    engine = FormulaEngine(source, {"n": 3})

    # The chart uses its existing time index. The final candle is still open.
    series = engine.history(bars, last_closed=False)
    print(series)
    current = bars.iloc[-1].copy()
    current["close"] = 15
    preview = engine.update(current)
    if preview:
        series.loc[current.name] = preview["values"]
        print("Preview", preview)

    # Only one point per timestamp, even after multiple price changes.
    confirmed = engine.close(bars.iloc[-1])
    if confirmed:
        series.loc[current.name] = confirmed["values"]
        print("Closed", confirmed)
    assert engine.close(bars.iloc[-1]) is None
    assert series.iloc[-1].tolist() == [13.0, 3.0]


if __name__ == "__main__":
    main()
