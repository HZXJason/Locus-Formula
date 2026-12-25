"""Run with a locally installed wheel. Only the standard library is required."""

from locus_formula import Program

program = Program("Fast: EMA(C, 9); Slow: EMA(C, 21); Signal: CROSS(Fast, Slow);")
replay, stream = program.engine(), program.engine()
bars = [
    dict(
        time=1_735_689_600_000 + 60_000 * i,
        open=10,
        high=14,
        low=8,
        close=price,
        volume=50,
    )
    for i, price in enumerate([10, 9, 8, 11, 14])
]

rows = replay.history(bars)
print(replay.output_keys)
for bar, expected in zip(bars, rows):
    # A preview can move. Replace it until the candle is confirmed.
    preview = stream.update(dict(bar, close=12))
    closed = stream.close(bar)
    assert closed == expected
    assert stream.close(bar) is None
    print(bar["time"], "Preview", preview["values"], "Close", closed["values"])

stream.reset()
assert stream.health["committedBars"] == 0
