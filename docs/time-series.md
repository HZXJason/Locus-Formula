# Time series, previews and corrections

A bar time is the candle **open** in integer UTC epoch milliseconds. Every observation carries complete OHLCV, including cumulative volume for that candle. Convert the unit explicitly before ingestion. Preserve gaps unless your data policy explicitly constructs synthetic bars. `REF(C,1)` reads the preceding observation even across a gap.

The numeric adapters accept the inclusive range `Bar::MIN_TIME_MS` to `Bar::MAX_TIME_MS`. Look up `minTimeMs` and `maxTimeMs` in the SDK capabilities or the CLI's `core` object. The bounds reserve one day at both ends of the UTC calendar to accommodate local time offsets. An out-of-range opening is rejected before it changes the stream. These limits do not imply exchange calendar coverage for every year. Derived dates and external clocks must also stay within their own ranges.

| Event | State after success | What to display |
|---|---|---|
| `history(rows, true)` | All supplied bars closed, previous state replaced | Replace the data set |
| `history(rows, false)` | Last row open if present | Keep the last point editable |
| `update(t)` | Preview on the latest confirmed state | Insert or replace the point at t |
| Another `update(t)` | Recalculate the same candle | Replace that point again |
| `close(t)` | Evaluate the supplied final bar and commit it once | Replace the preview by the confirmed point |
| Newer time with a pending bar | Seal the pending observation before processing the new one | Retain a host copy of final input and send explicit closes when confirmation changes output |
| Stale event or duplicate close | Valid event ignored, charged against work | Leave points untouched |
| `reset()` or empty history | No bars or pending changes | Clear the series |

Never use an old `close` as a data correction. Replace the affected bar in your source and replay from an identical origin. Rust hosts can use `series::RevisableIndicator` with a bounded retained tail. Edits outside the retained tail need a full reload. The [correction test](../tests/host.rs) compares the tail result with a fresh run.

## Missing values and initial state

A numeric gap is `None` in Rust, `null` in CLI JSON and a missing value in tabular adapters. Preserve the gap separately from zero. A zero signal can mean a comparison was false. A missing signal may have an unavailable operand. Invalid input floats are rejected. Undefined expression results can also create gaps.

`recommended_warmup()` describes the nominal dependency depth. `Program::compiled().requires_prefix()` marks long-lived history dependencies. For those, `recommended_warmup_bars()` allows at least 5,000 bars. Only the same origin and event history guarantee the same inputs to a recursive state machine. A tick counter such as Pine `varip` can depend on observations absent from a closed-bar file.

## Two clocks

In [the example](../examples/multi_timeframe.rs), candle opens are 00:00 through 00:09, closes are 10 through 19. A host groups minutes into half-open buckets. Each minute publishes its own result at close.

| Minute just closed | 00:00 | 00:01 | 00:02 | 00:03 | 00:04 | 00:05 | 00:09 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Local close | 10 | 11 | 12 | 13 | 14 | 15 | 19 |
| `REQUEST("", "5", C)` | — | — | — | — | 14 | 14 | 19 |

At 00:04 the parent is still open during the preview. The confirming minute close makes 14 available. A native Pine v6 `request.security` in [this test](../tests/pine_clock.rs) shows the developing parent in live evaluation. Its historical projection agrees with the confirmed column. Those paths can differ on reload. See [sample-based checks](cli.md) for the CLI's supported clock.

Use the real trading calendar for breaks, holidays, early closes, DST and partial buckets. Fixed UTC division in this synthetic example assumes continuous minutes. A host must also check input completeness. Never make a future close visible because its bar **opened** earlier.

## Period boundaries

A continuous `7h` chart starts bars at 00:00, 07:00, 14:00 and 21:00 UTC. The last bar ends at midnight after three hours. For a bar starting at 21:00, `time_close` and `time("",bars_back:=-1)` both point to midnight. The next close is 07:00.

For day units the built-in clock groups eligible dates from the first eligible date of each year. A continuous market counts every UTC date. A cash market counts trading dates from its calendar. The final group can be shorter. For example, on a continuous chart the `7d` period starting December 30, 2024 ends on January 1, 2025. The `1w` period starting on the same Monday ends on January 6. If you want weekly alignment, explicitly request `1w`. Rebuild stored buckets and replay affected histories when upgrading from alpha.2.

The built-in calendars have limited holiday coverage. Check session boundaries against your input data, especially for exchange exceptions. A custom host supplying peer intervals remains responsible for their timestamps and publication times.

## Separate instruments

Use [the peer example](../examples/peer.rs) to distinguish bar open, bar close and publication. A peer published 125 ms after a decision is unavailable at that decision. Duplicate observations are ignored. A later correction can affect subsequent decisions. A maximum age prevents silent use of a stale peer. Snapshot the publication timeline when comparing historical and live behavior.
