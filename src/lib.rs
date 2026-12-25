//! Compile trading indicator formulas and evaluate your own time series.
//!
//! ```
//! use locus_formula::{Bar, FormulaEngine};
//! let mut engine = FormulaEngine::new("Delta: C - O;")?;
//! let bar = Bar { time: 1_735_689_600_000, open: 10., high: 13., low: 9., close: 12., volume: 3. };
//! assert_eq!(engine.history(&[bar], true)?[0].values, [Some(2.)]);
//! # Ok::<(), locus_formula::EngineError>(())
//! ```
#![forbid(unsafe_code)]
pub mod calendar;
mod engine;
pub mod formula;
mod memory;
/// Candle, instrument, session and interval types for host data.
pub mod model;
pub mod series;
mod smoothing;
pub mod verification;
use chrono::{TimeZone, Timelike, Utc};
use chrono_tz::{America::New_York, Asia::Shanghai};
pub use engine::{
    capabilities, Capabilities, Engine, Engine as FormulaEngine, EngineError, Inputs, Limits,
    Program, Row,
};
pub use formula::{
    compile_formula, instantiate_custom_indicator, prepare_custom_indicator, validate_formula,
    CompiledFormula, FormulaError, FormulaStreamingIndicator, FormulaValidationResult,
};
pub use model::{AdjustmentMode, Bar, Market, SessionKind, SymbolId, Timeframe};
pub use series::{
    IndicatorPoint, IndicatorSpec, IndicatorValues, StreamingIndicator, StreamingIndicatorSession,
};

/// Classify a UTC millisecond timestamp into its market trading session using real IANA TZ + DST.
pub fn classify_session(market: Market, utc_ms: i64) -> SessionKind {
    let Some(dt_utc) = Utc.timestamp_millis_opt(utc_ms).single() else {
        return SessionKind::Continuous;
    };
    match market {
        Market::Crypto => SessionKind::Continuous,
        Market::Cn => {
            let local = dt_utc.with_timezone(&Shanghai);
            if !calendar::trading_day(market, local.date_naive()) {
                return SessionKind::LunchBreak;
            }
            let mins = local.hour() * 60 + local.minute();
            // A-share regular: 09:30..11:30 (570..690) and 13:00..15:00 (780..900)
            // Call auction pre: 09:15..09:30 (555..570); lunch/off-hours mapped to non-shaded LunchBreak
            if (570..690).contains(&mins) || (780..900).contains(&mins) {
                SessionKind::Regular
            } else if (555..570).contains(&mins) {
                SessionKind::Pre
            } else {
                SessionKind::LunchBreak
            }
        }
        Market::Us => {
            let local = dt_utc.with_timezone(&New_York);
            if !calendar::trading_day(market, local.date_naive()) {
                return SessionKind::LunchBreak;
            }
            let mins = local.hour() * 60 + local.minute();
            // US Equity (New York local, automatic EST/EDT DST handling):
            // Pre: 04:00..09:30 (240..570)
            // Regular: 09:30..16:00 (570..960)
            // Post: 16:00..20:00 (960..1200)
            let close = calendar::us_close_hour(local.date_naive()) * 60;
            if (570..close).contains(&mins) {
                SessionKind::Regular
            } else if (240..570).contains(&mins) {
                SessionKind::Pre
            } else if (close..if close == 780 { 1020 } else { 1200 }).contains(&mins) {
                SessionKind::Post
            } else {
                SessionKind::LunchBreak
            }
        }
    }
}
