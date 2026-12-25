//! Small executable reference. Keep each snippet independent and test it
//! through the real compiler and numeric adapter before publishing.
use super::{Failure, Result};
use serde_json::{json, Value};

// Signature, short definition, complete example. Multiple signatures are
// allowed for an overloaded name. Examples use an explicit local chart clock.
const ITEMS: &[(&str, &str, &str)] = &[
    ("MA(x, n)", "Arithmetic moving average", "Mean: MA(C, 8);"),
    (
        "SMA(x, n)",
        "Arithmetic moving average",
        "Mean: SMA(HL2, 13);",
    ),
    (
        "SMA(x, n, m)",
        "Recursive average with weight m/n",
        "Smoothed: SMA(C, 7, 2);",
    ),
    (
        "EMA(x, n)",
        "Exponential average seeded by the first finite value",
        "Fast: EMA(C, 9);",
    ),
    ("EXPMA(x, n)", "Alias of EMA", "Fast: EXPMA(HL2, 12);"),
    (
        "EMA_SMA(x, n)",
        "Exponential average seeded by a window mean",
        "Seeded: EMA_SMA(C, 5);",
    ),
    (
        "WMA(x, n)",
        "Linear weights increasing towards the newest observation",
        "Weighted: WMA(C, 6);",
    ),
    (
        "RMA(x, n)",
        "Running moving average with weight 1/n",
        "Wilder: RMA(TR, 7);",
    ),
    ("WWMA(x, n)", "Alias of RMA", "Wilder: WWMA(C, 4);"),
    (
        "DMA(x, alpha)",
        "Recursive average with variable weight",
        "Adaptive: DMA(C, IF(C>O, 0.4, 0.1));",
    ),
    (
        "SUM(x, n)",
        "Window sum, cumulative when n is zero",
        "Activity: SUM(V, 6);",
    ),
    ("CUM(x)", "Cumulative sum", "Total: CUM(V);"),
    ("CUMSUM(x)", "Alias of CUM", "Total: CUMSUM(H-L);"),
    (
        "HHV(x, n)",
        "Highest value in the window",
        "CeilingLine: HHV(H, 11);",
    ),
    (
        "LLV(x, n)",
        "Lowest value in the window",
        "FloorLine: LLV(L, 11);",
    ),
    (
        "HHVBARS(x, n)",
        "Distance in bars to the highest value",
        "Age: HHVBARS(H, 12);",
    ),
    (
        "LLVBARS(x, n)",
        "Distance in bars to the lowest value",
        "Age: LLVBARS(L, 12);",
    ),
    (
        "STD(x, n)",
        "Sample standard deviation (n-1)",
        "Sample: STD(C, 10);",
    ),
    (
        "STDP(x, n)",
        "Population standard deviation (n)",
        "Population: STDP(C, 10);",
    ),
    (
        "STDEV(x, n)",
        "Population standard deviation (n)",
        "Spread: STDEV(C, 10);",
    ),
    (
        "STDEV(x, n, biased)",
        "Skip missing values, use n when biased and n-1 otherwise",
        "Sample: STDEV(H-L, 8, FALSE);",
    ),
    ("VAR(x, n)", "Sample variance", "VarianceLine: VAR(C, 10);"),
    (
        "AVEDEV(x, n)",
        "Mean absolute deviation from the window mean",
        "MadLine: AVEDEV(C, 6);",
    ),
    (
        "SLOPE(x, n)",
        "Least-squares slope over n observations",
        "Tilt: SLOPE(C, 11);",
    ),
    (
        "LINREG(x, n)",
        "Latest fitted value of the regression line",
        "Fit: LINREG(C, 11);",
    ),
    ("TR", "True range, a source field", "Span: TR;"),
    ("ATR(n)", "Average true range", "Span: ATR(12);"),
    (
        "RSI(n)",
        "Relative strength index of the close",
        "Strength: RSI(12);",
    ),
    (
        "RSI(x, n)",
        "Relative strength index of x",
        "Strength: RSI(HL2, 12);",
    ),
    ("OBV", "On-balance volume, a source field", "Balance: OBV;"),
    (
        "REF(x, lag)",
        "Historical observation at a nonnegative lag",
        "Prior: REF(L, 3);",
    ),
    (
        "DIFF(x, lag)",
        "Change over a lag of at least one bar",
        "Delta: DIFF(C, 4);",
    ),
    ("MOM(x, lag)", "Alias of DIFF", "Move: MOM(HL2, 9);"),
    (
        "ROC(x, lag)",
        "Rate of change over a positive lag",
        "Rate: ROC(C, 4);",
    ),
    (
        "CROSS(a, b)",
        "Upward crossover",
        "Break: CROSS(C, MA(C, 7));",
    ),
    (
        "CROSSUP(a, b)",
        "Alias of CROSS",
        "Signal: CROSSUP(EMA(C, 3), EMA(C, 8));",
    ),
    (
        "CROSSDOWN(a, b)",
        "Downward crossover",
        "Signal: CROSSDOWN(C, MA(C, 7));",
    ),
    (
        "CROSSOVER(a, b)",
        "Alias of CROSS",
        "Break: CROSSOVER(C, O);",
    ),
    (
        "CROSSUNDER(a, b)",
        "Alias of CROSSDOWN",
        "Break: CROSSUNDER(C, O);",
    ),
    (
        "COUNT(test, n)",
        "Count true observations",
        "UpCount: COUNT(C>O, 6);",
    ),
    (
        "EXIST(test, n)",
        "Any true observation in the window",
        "AnyUp: EXIST(C>O, 4);",
    ),
    (
        "EVERY(test, n)",
        "All observations satisfy the condition",
        "AllUp: EVERY(C>O, 4);",
    ),
    (
        "BARSLAST(test)",
        "Bars elapsed since the most recent match",
        "Distance: BARSLAST(C>O);",
    ),
    (
        "BARSSINCE(test)",
        "Bars elapsed since the first match",
        "Elapsed: BARSSINCE(C>O);",
    ),
    (
        "VALUEWHEN(test, x, index)",
        "Value at a matching event, newest index zero",
        "Before: VALUEWHEN(C>O, H, 1);",
    ),
    (
        "FIXNAN(x)",
        "Carry the last defined value through gaps",
        "Held: FIXNAN(IF(V>0, C, NA));",
    ),
    (
        "IF(test, yes, no)",
        "Eager conditional selection",
        "SignedVol: IF(C>O, V, -V);",
    ),
    (
        "IFF(test, yes, no)",
        "Alias of IF",
        "SignedVol: IFF(C>O, V, -V);",
    ),
    (
        "IFN(test, no, yes)",
        "Eager selection with reversed alternatives",
        "SignedVol: IFN(C>O, -V, V);",
    ),
    (
        "NZ(x, fallback)",
        "Replace a missing value",
        "Reference: NZ(REF(C, 3), O);",
    ),
    (
        "ISNAN(x)",
        "Missing-value predicate",
        "Gap: ISNAN(REF(C, 3));",
    ),
    (
        "ISFINITE(x)",
        "Finite-value predicate",
        "Ready: ISFINITE(MA(C, 5));",
    ),
    (
        "BETWEEN(x, a, b)",
        "Range membership test",
        "Inside: BETWEEN(C, L, H);",
    ),
    (
        "CLAMP(x, lo, hi)",
        "Clip a value to a range",
        "Limited: CLAMP(C-O, -1, 1);",
    ),
    (
        "MAX(a, b, ...)",
        "Largest finite argument",
        "BodyTop: MAX(C, O);",
    ),
    (
        "MIN(a, b, ...)",
        "Smallest finite argument",
        "BodyBase: MIN(C, O);",
    ),
    ("ABS(x)", "Absolute value", "Body: ABS(C-O);"),
    ("SQRT(x)", "Square root", "Scale: SQRT(V);"),
    ("POW(x, exponent)", "Power", "Square: POW(C-O, 2);"),
    ("LOG(x)", "Natural logarithm", "LogClose: LOG(C);"),
    ("LN(x)", "Natural logarithm", "LogChange: LN(C/O);"),
    ("LOG10(x)", "Base-ten logarithm", "Magnitude: LOG10(1+V);"),
    ("EXP(x)", "Exponential", "Factor: EXP(C/O-1);"),
    ("SIGN(x)", "Sign of a number", "Direction: SIGN(C-O);"),
    ("ROUND(x)", "Round to an integer", "Rounded: ROUND(C);"),
    ("FLOOR(x)", "Round down", "Lower: FLOOR(C);"),
    ("CEIL(x)", "Round up", "Upper: CEIL(C);"),
    ("MOD(x, divisor)", "Remainder", "Cycle: MOD(BARPOS, 4);"),
    (
        "FLOORMOD(x, divisor)",
        "Remainder using a floor quotient",
        "Phase: FLOORMOD(-BARPOS, 4);",
    ),
    ("SIN(x)", "Sine in radians", "Wave: SIN(BARPOS/4);"),
    ("COS(x)", "Cosine in radians", "Wave: COS(BARPOS/4);"),
    ("ATAN(x)", "Inverse tangent in radians", "Angle: ATAN(C-O);"),
    (
        "ASIN(x)",
        "Inverse sine in radians",
        "Angle: ASIN(CLAMP(C-O, -1, 1));",
    ),
    (
        "ACOS(x)",
        "Inverse cosine in radians",
        "Angle: ACOS(CLAMP(C-O, -1, 1));",
    ),
    (
        "TICKINDEX(price, tick)",
        "Round to a tick index",
        "Ticks: TICKINDEX(C, 0.25);",
    ),
    (
        "ROUND_TO_MINTICK(price, tick)",
        "Round to tick price",
        "Quote: ROUND_TO_MINTICK(C, 0.25);",
    ),
    (
        "INPUT(default, min, max, step)",
        "Declare an override",
        "N := INPUT(4, 2, 12, 1); Top: HHV(H, N);",
    ),
    (
        "REQUEST(symbol, timeframe, x)",
        "Read a confirmed value on a host clock",
        r#"Five: REQUEST("", "5", C);"#,
    ),
    (
        "REQUEST(symbol, timeframe, x, mode)",
        "Explicit delivery mode on a host clock",
        r#"LiveFive: REQUEST("", "5", C, "LIVE");"#,
    ),
    (
        "HIGHEST(x, n)",
        "Alias of HHV",
        "RecentHigh: HIGHEST(H, 8);",
    ),
    ("LOWEST(x, n)", "Alias of LLV", "RecentLow: LOWEST(L, 8);"),
    (
        "HIGHESTBARS(x, n)",
        "Alias of HHVBARS",
        "HighAge: HIGHESTBARS(H, 8);",
    ),
    (
        "LOWESTBARS(x, n)",
        "Alias of LLVBARS",
        "LowAge: LOWESTBARS(L, 8);",
    ),
    (
        "FORCAST(x, n)",
        "Alias of LINREG",
        "ForecastLine: FORCAST(HL2, 9);",
    ),
    (
        "VARIANCE(x, n, biased)",
        "Variance over finite observations",
        "Dispersion: VARIANCE(C, 12, FALSE);",
    ),
    ("SGN(x)", "Alias of SIGN", "Bias: SGN(C-O);"),
    ("CEILING(x)", "Alias of CEIL", "Next: CEILING(H);"),
    ("ISNULL(x)", "Alias of ISNAN", "Absent: ISNULL(REF(C, 6));"),
    (
        "VALID(x)",
        "Alias of ISFINITE",
        "Present: VALID(REF(C, 6));",
    ),
    (
        "ta.tr(handle_na)",
        "True range with a missing-previous-close option",
        "MODE PINE_V6; span: ta.tr(TRUE);",
    ),
    (
        "ta.atr(length)",
        "Average true range",
        "MODE PINE_V6; span: ta.atr(7);",
    ),
    (
        "ta.ema(source, length)",
        "Exponential average",
        "MODE PINE_V6; base: ta.ema(HL2, 13);",
    ),
    (
        "ta.rma(source, length)",
        "Running average",
        "MODE PINE_V6; base: ta.rma(HL2, 13);",
    ),
    (
        "ta.sma(source, length)",
        "Simple moving average",
        "MODE PINE_V6; base: ta.sma(HL2, 13);",
    ),
    (
        "ta.wma(source, length)",
        "Linearly weighted moving average",
        "MODE PINE_V6; base: ta.wma(HL2, 13);",
    ),
    (
        "ta.rsi(source, length)",
        "Relative strength index",
        "MODE PINE_V6; power: ta.rsi(C, 13);",
    ),
    (
        "ta.stoch(source, peak, valley, period)",
        "Stochastic oscillator",
        "MODE PINE_V6; oscillator: ta.stoch(C, H, L, 10);",
    ),
    (
        "ta.stdev(source, length, biased)",
        "Standard deviation over finite values",
        "MODE PINE_V6; scale: ta.stdev(C, 12, TRUE);",
    ),
    (
        "ta.variance(source, length, biased)",
        "Variance over finite values",
        "MODE PINE_V6; spread: ta.variance(H-L, 12, TRUE);",
    ),
    (
        "ta.cross(a, b)",
        "Cross in either direction",
        "MODE PINE_V6; turn: ta.cross(C, O);",
    ),
    (
        "ta.crossover(a, b)",
        "Upward crossover",
        "MODE PINE_V6; turn: ta.crossover(C, O);",
    ),
    (
        "ta.crossunder(a, b)",
        "Downward crossover",
        "MODE PINE_V6; turn: ta.crossunder(C, O);",
    ),
    (
        "ta.macd(source, fastlen, slowlen, siglen)",
        "MACD, signal and histogram tuple",
        "MODE PINE_V6; [a,b,d] := ta.macd(HL2, 4, 9, 3); gap: d;",
    ),
    (
        "ta.dmi(dilength, adxsmoothing)",
        "Positive DI, negative DI and ADX",
        "MODE PINE_V6; [up,dn,adx] := ta.dmi(9, 7); balance: up-dn;",
    ),
    (
        "ta.supertrend(factor, atrperiod)",
        "Trend band and direction",
        "MODE PINE_V6; [band,dir] := ta.supertrend(2.5, 8); trend: band;",
    ),
    (
        "ta.vwap(source, anchor)",
        "Reset volume weighting when the anchor is true",
        "MODE PINE_V6; weighted: ta.vwap(C, BAR_INDEX = 0);",
    ),
    (
        "ta.vwap(source, anchor, stdev_mult)",
        "Volume-weighted mean and two bands",
        "MODE PINE_V6; [m,u,d] := ta.vwap(HL2, BAR_INDEX = 0, 2); width: u-d;",
    ),
    (
        "ta.pivothigh(source, leftbars, rightbars)",
        "Confirmed pivot high after the right-side wait",
        "MODE PINE_V6; peak: ta.pivothigh(H, 2, 3);",
    ),
    (
        "ta.pivotlow(source, leftbars, rightbars)",
        "Confirmed pivot low after the right-side wait",
        "MODE PINE_V6; trough: ta.pivotlow(L, 2, 3);",
    ),
    (
        "ta.highest(source, length)",
        "Window maximum",
        "MODE PINE_V6; top: ta.highest(H, 6);",
    ),
    (
        "ta.lowest(source, length)",
        "Window minimum",
        "MODE PINE_V6; bottom: ta.lowest(L, 6);",
    ),
    (
        "ta.highestbars(source, length)",
        "Offset to window maximum",
        "MODE PINE_V6; peak: ta.highestbars(H, 9);",
    ),
    (
        "ta.lowestbars(source, length)",
        "Offset to window minimum",
        "MODE PINE_V6; trough: ta.lowestbars(L, 9);",
    ),
    (
        "ta.linreg(source, length, offset)",
        "Regression at an offset",
        "MODE PINE_V6; linefit: ta.linreg(C, 9, 1);",
    ),
    (
        "ta.change(source, length)",
        "Change from a historical value",
        "MODE PINE_V6; move: ta.change(C, 2);",
    ),
];

pub(super) fn lookup(query: Option<&str>) -> Result<Value> {
    let mut rows = vec![];
    for &(signature, summary, example) in ITEMS {
        let name = signature.split('(').next().unwrap_or(signature);
        if query.is_none_or(|q| {
            q.eq_ignore_ascii_case(name)
                || matches!(name, "ta.macd" | "ta.vwap" | "ta.dmi" | "ta.supertrend")
                    && q.eq_ignore_ascii_case(&name[3..])
        }) {
            rows.push(
                json!({"name":name,"signature":signature,"summary":summary,"example":example}),
            );
        }
    }
    if rows.is_empty() {
        return Err(Failure::new(
            2,
            "NOT_IN_REFERENCE",
            "No entry in the curated reference",
        ));
    }
    Ok(json!({"functions":rows,"scope":"selected Locus signatures","exhaustive":false}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{policy, verify};
    use locus_formula::{Inputs, Program};
    #[test]
    fn reference_snippets_execute() {
        let reference = std::fs::read_to_string("docs/functions.md").unwrap();
        for (signature, summary, source) in ITEMS {
            let entry = format!("| `{signature}` | {summary} | `{source}` |");
            assert!(reference.lines().any(|line| line == entry), "{entry}");
            let p =
                Program::compile(source, &Inputs::new()).unwrap_or_else(|e| panic!("{source} {e}"));
            match verify::execute(
                "run",
                source,
                &Inputs::new(),
                &p,
                Some(policy::wave()),
                true,
            ) {
                Ok(v) => assert!(
                    v["rows"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|row| row["values"][0].is_number()),
                    "{source}"
                ),
                Err(e) => panic!("{source} {}", e.diagnostic),
            }
        }
    }
}
