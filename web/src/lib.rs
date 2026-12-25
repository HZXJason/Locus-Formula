//! Numeric WebAssembly bindings. Plots and external series belong to the host.
//! Use the JavaScript module for typed arrays, ownership and missing values.
#![forbid(unsafe_code)]

use locus_formula::verification::{same, verify_sample, MAX_VERIFICATION_BARS};
use locus_formula::{Bar, Engine, Program};
use wasm_bindgen::prelude::*;

const FIELDS: usize = 6;
/// Query the underlying engine version and default admission ceilings.
#[wasm_bindgen]
pub fn capabilities() -> Result<String, JsError> {
    serde_json::to_string(&locus_formula::capabilities()).map_err(fail)
}

fn fail(error: impl std::fmt::Display) -> JsError {
    JsError::new(&error.to_string())
}

/// Parse and compile with defaults, returning serialized metadata or a source diagnostic.
#[wasm_bindgen]
pub fn validate(source: &str) -> Result<String, JsError> {
    serde_json::to_string(&locus_formula::validate_formula(source)).map_err(fail)
}

fn candle(row: &[f64]) -> Result<Bar, JsError> {
    let [time, open, high, low, close, volume] = *row else {
        return Err(fail("Expected time, open, high, low, close, volume"));
    };
    // Casting a non-integral float to i64 would silently lose precision.
    if time.fract() != 0.0 || !(Bar::MIN_TIME_MS as f64..=Bar::MAX_TIME_MS as f64).contains(&time) {
        return Err(fail(
            "Expected an integer timestamp in UTC milliseconds within the supported calendar range",
        ));
    }
    Ok(Bar {
        time: time as i64,
        open,
        high,
        low,
        close,
        volume,
    })
}

fn candles(data: &[f64]) -> Result<Vec<Bar>, JsError> {
    data.as_chunks::<FIELDS>()
        .0
        .iter()
        .map(|chunk| candle(chunk))
        .collect()
}

/// Test the viewer's last observed close with the verifier's gap and tolerance rules.
#[wasm_bindgen]
pub fn matches_value(expected: Option<f64>, actual: Option<f64>) -> bool {
    same(expected, actual)
}

/// Immutable compiled program shared by independent streams.
#[wasm_bindgen]
pub struct RawProgram(Program);

#[wasm_bindgen]
impl RawProgram {
    /// Compile with a JSON object of parameter overrides.
    #[wasm_bindgen(constructor)]
    pub fn new(source: &str, inputs: &str) -> Result<RawProgram, JsError> {
        let args = serde_json::from_str(inputs).map_err(fail)?;
        Ok(Self(Program::compile(source, &args).map_err(fail)?))
    }

    /// Start an independent stream using the same compiled instructions.
    pub fn engine(&self) -> Result<RawEngine, JsError> {
        self.0.engine().map(RawEngine).map_err(fail)
    }

    /// Run the shared replay checks on an independent sample of closed candles.
    pub fn verify(&self, data: &[f64]) -> Result<String, JsError> {
        if !data.len().is_multiple_of(FIELDS)
            || !(1..=MAX_VERIFICATION_BARS).contains(&(data.len() / FIELDS))
        {
            return Err(fail("Invalid verification sample length"));
        }
        let evidence = verify_sample(&self.0, &candles(data)?).map_err(fail)?;
        serde_json::to_string(&evidence).map_err(fail)
    }
}

/// One formula stream. Free when finished.
#[wasm_bindgen]
pub struct RawEngine(Engine);

#[wasm_bindgen]
impl RawEngine {
    /// Ordered numeric columns, encoded as JSON.
    pub fn outputs(&self) -> Result<String, JsError> {
        serde_json::to_string(self.0.outputs()).map_err(fail)
    }

    /// Clear history and charged work while preserving the compiled plan.
    pub fn reset(&mut self) {
        self.0.reset();
    }

    /// Current stream diagnostics as JSON.
    pub fn health(&self) -> Result<String, JsError> {
        serde_json::to_string(&self.0.health()).map_err(fail)
    }

    /// Replace the stream from row-major time + OHLCV. Output omits timestamps.
    pub fn history(&mut self, data: &[f64], last_closed: bool) -> Result<Vec<f64>, JsError> {
        let count = data.len() / FIELDS;
        let width = self.0.outputs().len();
        let limits = locus_formula::Limits::default();
        if !data.len().is_multiple_of(FIELDS) || count > limits.bars || count * width > limits.cells
        {
            return Err(fail(
                "Invalid packed shape or WebAssembly batch limit exceeded",
            ));
        }
        let bars = candles(data)?;
        let rows = self.0.history(&bars, last_closed).map_err(fail)?;
        let mut values = Vec::with_capacity(count * width);
        for row in rows {
            values.extend(row.values.into_iter().map(|v| v.unwrap_or(f64::NAN)));
        }
        Ok(values)
    }

    /// Preview or confirm exactly one bar. An ignored event returns undefined.
    pub fn push(&mut self, data: &[f64], closed: bool) -> Result<Option<Vec<f64>>, JsError> {
        let bar = candle(data)?;
        let row = if closed {
            self.0.close(&bar)
        } else {
            self.0.update(&bar)
        };
        Ok(row.map_err(fail)?.map(|r| {
            r.values
                .into_iter()
                .map(|v| v.unwrap_or(f64::NAN))
                .collect()
        }))
    }
}
