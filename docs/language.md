# Formula language

The default language is a time-series DSL. A program describes a calculation at each candle. Every named output has a corresponding series. For native Pine source see [the compatibility matrix](pine.md).

```locus
N := INPUT(3, 1, 50, 1, "Lookback");
Base := MA(C, N);
Above: C > Base;
Diff: C - Base;
```

With closes 10, 12, 14, the first finite difference is 2. Use `check` to discover the external key `n`. In the default mode identifiers such as `C` and `c` resolve together. A JSON key is matched exactly against the compiled schema. Change parameters by compiling a new plan and replaying the original history.

## Reading and writing expressions

| Construct | Form and meaning |
|---|---|
| Declarations | `name := expression;` creates an intermediate. `name: expression;` emits a series that later expressions can read. Use semicolons to separate statements |
| Fields | `O H L C V` give candle values. `BAR_TIME` gives the UTC millisecond open, `BARPOS` the zero-based index. `HL2`, `HLC3`, `OHLC4` are composite prices |
| Literals | Use decimal numbers, quoted strings, boolean literals and `NA` for a missing value. Keep text out of numerical operators |
| Arithmetic | Parentheses group expressions. Use `+ - * / %`. Comparisons include `= != < <= > >=`. Use `AND`, `OR`, `NOT` to compose conditions |
| Selection | `predicate ? yes : no` or `IF(predicate, yes, no)`. If a rolling calculation must run on every candle, compute it before selecting its result |
| History | `REF(C,2)` or `C[2]` refers to two observations back. A missing observation produces a gap. A negative lag is invalid |
| Parameters | `INPUT(default, minimum, maximum, step, "Label")` declares a numeric input. Typed inputs and choices are described by the compiled schema. Read that schema before applying overrides |
| Reuse | `FN Mid(a,b) := (a+b)/2; Center:Mid(H,L);` defines and calls an expression function. The compiler checks arguments and bounds expansion |
| Guard | `IF C > 9 THEN runtime.error("range"); END; Result:C;` reports a runtime error when the condition is true |
| Dependencies | `SERIES("peer")` names a host value. `REQUEST("", "5", C)` requests the chart symbol on a separate clock. A successful parse does not provide the data |

```locus
Peak: HHV(H,14);
Old: REF(C,2);
First: BARPOS < 2 ? 0 : C-Old;
```

The first two zeroes in `First` are a deliberate display choice. `Old` retains those gaps. To suppress short prefixes for the peak, output `IF(BARPOS+1 >= 14, Peak, NA)`.

## Finite input conventions

| Operation | First result and update |
|---|---|
| `MA(x,n)` and two-argument `SMA` | Mean of the complete window at index n−1 |
| Three-argument `SMA(x,n,m)` | Start with the first value and give the incoming value weight m/n |
| `EMA(x,n)` and `EMA_SMA(x,n)` | Weight 2/(n+1). The first starts at the first input, the second starts at the first full mean |
| `WMA(x,n)` | Oldest to newest weights 1 through n, divided by their sum |
| `HHV` / `LLV` | Extrema over the available prefix up to the requested width |
| `SUM(x,n)` | Full finite window for positive n, cumulative for n=0 |
| `STDEV` / `STD` | Population and sample standard deviations respectively |
| `TR` / `ATR(n)` | Range extended to the prior close. First range is high minus low. ATR seeds with n ranges and smooths with weight 1/n |
| `RSI(x,n)` | Seed with n price changes, smooth gains and losses with weight 1/n. A flat series returns 50 after warmup |
| `CROSS(a,b)` / `CROSSDOWN(a,b)` | Current strict comparison after an opposite or equal prior comparison. The [reference](../tests/math.rs) tests both directions |
| Volume-weighted price | [Cumulative typical price](../examples/formulas/vwap.locus) divides accumulated price times volume by accumulated volume. Specify the anchor separately for a session reset |

These conventions describe the default mode with finite values. Keep the exact seed and missing-value behavior of the selected mode when comparing another implementation. For definitions of the two EMA lines and the undoubled histogram see [MACD](../examples/formulas/macd.locus). See [bands](../examples/formulas/bands.locus) for the population convention.

## Stateful constructs

The compiler handles conditional blocks, bounded loops, user functions, typed records, lists, maps and matrices. Collections have capacity and identity. A reference to a mutable object and its historical numeric field can have different lifetimes. Keep persistent state in its owning stream. Replaying a history starts that state again. A runtime loop cannot arbitrarily advance a stateful bar operation multiple times per candle.

Use [the tested signature list](functions.md) to start an expression and [the parser API](rust.md) to inspect other constructs. [The Pine array example](../tests/host.rs) shows a two-element queue. [Scene objects](../examples/scene.rs) use an additional host tracker. A text label, event or drawing never becomes a substitute numeric signal. See the [resource ceilings](../SECURITY.md) and [time semantics](time-series.md).

## Last-bar loops

Use `max_last_bar_steps` when a calculation only has to run on the last bar. The value is a total step limit including the ordinary allowance. It accepts an integer literal from 1,000,000 through 32,000,000. Omitting it keeps the one-million-step limit.

```text
INDICATOR("Sum", strict_loop_budget:=true, max_last_bar_steps:=4000000);
acc:=0.0;
RUNTIME FOR i:=1 TO 100000 DO acc:=acc+H+L+C+V+O; END;
Score:acc;
```

This stress example can exceed the ordinary budget. Try it with one candle. An eligible final evaluation can use the larger limit. Replay two candles with strict checks and the first candle can fail because it is now an interior bar. A loop feeding carried history, for example after adding `Before:REF(acc,1);`, keeps the ordinary limit. Child clocks have their own budgets. For a study intended to replay over long histories, guard expensive display-only work with a last-bar condition and test both preview and reload.

The [compile-time operation ceiling](../SECURITY.md) is separate from loop steps. A larger limit has no effect on the adapter's input, memory or replay limits.
