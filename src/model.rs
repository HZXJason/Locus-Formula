//! Candle data, market identity, timeframes and host-supplied instrument metadata.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// Failures from parsing market identifiers and timeframes.
#[derive(Debug, Error)]
pub enum ModelError {
    /// The symbol is malformed or contains empty components.
    #[error("invalid canonical SymbolId '{0}', expected MARKET:EXCHANGE:CODE")]
    InvalidSymbolId(String),
    /// The market prefix must be `CN`, `US` or `CRYPTO`.
    #[error("unsupported market '{0}'")]
    UnsupportedMarket(String),
    /// The duration or its suffix is missing, invalid or outside the supported range.
    #[error("invalid timeframe '{0}'")]
    InvalidTimeframe(String),
}

/// Market family for selecting a default session clock. Text codes are case-sensitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Market {
    /// Chinese venues. The default cash-market timezone is Asia/Shanghai.
    Cn,
    /// US venues. The default cash-market timezone is America/New_York.
    Us,
    /// Continuous UTC market with no scheduled daily closure.
    Crypto,
}

impl fmt::Display for Market {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Market::Cn => write!(f, "CN"),
            Market::Us => write!(f, "US"),
            Market::Crypto => write!(f, "CRYPTO"),
        }
    }
}

impl FromStr for Market {
    type Err = ModelError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "CN" => Ok(Market::Cn),
            "US" => Ok(Market::Us),
            "CRYPTO" => Ok(Market::Crypto),
            other => Err(ModelError::UnsupportedMarket(other.to_string())),
        }
    }
}

/// Canonical Symbol ID: `{MARKET}:{EXCHANGE}:{CODE}`
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SymbolId {
    /// Market prefix used to select calendar rules.
    pub market: Market,
    /// Uppercase venue code. `CUSTOM` delegates scheduling to the host.
    pub exchange: String,
    /// Instrument code in the namespace of this venue.
    pub code: String,
}

/// Venue codes recognized by [SymbolId::is_cn_futures].
pub const CN_FUTURES_EXCHANGES: [&str; 6] = ["SHFE", "DCE", "CZCE", "CFFEX", "INE", "GFEX"];

impl SymbolId {
    /// True for a Chinese market symbol on a recognized futures venue.
    pub fn is_cn_futures(&self) -> bool {
        self.market == Market::Cn && CN_FUTURES_EXCHANGES.contains(&self.exchange.as_str())
    }

    /// Trim and uppercase both components. Empty components or embedded colons
    /// return [ModelError::InvalidSymbolId]. The host resolves the instrument.
    pub fn new(
        market: Market,
        exchange: impl Into<String>,
        code: impl Into<String>,
    ) -> Result<Self, ModelError> {
        let exchange = exchange.into().trim().to_uppercase();
        let code = code.into().trim().to_uppercase();
        if exchange.is_empty() || code.is_empty() || exchange.contains(':') || code.contains(':') {
            return Err(ModelError::InvalidSymbolId(format!(
                "{market}:{exchange}:{code}"
            )));
        }
        Ok(Self {
            market,
            exchange,
            code,
        })
    }

    /// Return the full market, exchange and instrument code separated by colons.
    pub fn canonical(&self) -> String {
        format!("{}:{}:{}", self.market, self.exchange, self.code)
    }

    /// Use the reserved CUSTOM venue to opt out of built-in session rules.
    pub fn is_custom_venue(&self) -> bool {
        self.exchange == "CUSTOM"
    }
    /// True when the symbol is a US exchange-traded futures symbol, including individual expiries
    /// (e.g. `US:COMEX:GC=F`, `US:CME:ES=F`, `US:NYMEX:CL=F`, `US:CBOT:YM=F`, `US:ICE:SB=F`).
    pub fn is_us_futures(&self) -> bool {
        self.market == Market::Us
            && matches!(
                self.exchange.as_str(),
                "COMEX" | "NYMEX" | "CME" | "CBOT" | "ICE"
            )
    }
}

impl fmt::Display for SymbolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.market, self.exchange, self.code)
    }
}

impl FromStr for SymbolId {
    type Err = ModelError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() != 3 {
            return Err(ModelError::InvalidSymbolId(s.to_string()));
        }
        let market = Market::from_str(parts[0])?;
        Self::new(market, parts[1], parts[2])
    }
}

impl TryFrom<String> for SymbolId {
    type Error = ModelError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        SymbolId::from_str(&value)
    }
}

impl From<SymbolId> for String {
    fn from(value: SymbolId) -> Self {
        value.canonical()
    }
}

/// Granularity of a [Timeframe::Custom] interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CustomTimeframeUnit {
    /// Seconds, written `s`.
    Second,
    /// Minutes, written `m`.
    Minute,
    /// Hours, written `h`.
    Hour,
    /// Calendar days, written `d`.
    Day,
    /// Calendar weeks, written `w`.
    Week,
    /// Calendar months, written with uppercase `M`.
    Month,
}

impl CustomTimeframeUnit {
    /// Canonical, case-sensitive suffix for this unit.
    pub fn suffix(self) -> &'static str {
        match self {
            CustomTimeframeUnit::Second => "s",
            CustomTimeframeUnit::Minute => "m",
            CustomTimeframeUnit::Hour => "h",
            CustomTimeframeUnit::Day => "d",
            CustomTimeframeUnit::Week => "w",
            CustomTimeframeUnit::Month => "M",
        }
    }

    /// Nominal length in milliseconds. A month is approximated by 30 days.
    /// Use [crate::calendar::buckets] when computing actual calendar boundaries.
    pub fn unit_ms(self) -> i64 {
        match self {
            CustomTimeframeUnit::Second => 1_000,
            CustomTimeframeUnit::Minute => 60_000,
            CustomTimeframeUnit::Hour => 3_600_000,
            CustomTimeframeUnit::Day => 86_400_000,
            CustomTimeframeUnit::Week => 604_800_000,
            CustomTimeframeUnit::Month => 2_592_000_000,
        }
    }
}

/// Candle interval. Parsing and serialization use strings such as `5m` or `1M`.
/// Use [Self::from_parts] to validate custom amounts before scheduling bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Timeframe {
    /// One second.
    S1,
    /// One minute.
    M1,
    /// Three minutes.
    M3,
    /// Five minutes.
    M5,
    /// Fifteen minutes.
    M15,
    /// Thirty minutes.
    M30,
    /// One hour.
    H1,
    /// Two hours.
    H2,
    /// Four hours.
    H4,
    /// One day.
    D1,
    /// One week.
    W1,
    /// One calendar month.
    Mo1,
    /// User-defined custom timeframe (e.g. `2m`, `10m`, `45m`, `3h`, `6h`, `12h`, `3d`).
    Custom(u32, CustomTimeframeUnit),
}

impl Timeframe {
    /// Create an interval with an amount from 1 through 999. Other amounts
    /// return `None`. Equivalent standard intervals, such as 60 minutes, are normalized.
    pub fn from_parts(amount: u32, unit: CustomTimeframeUnit) -> Option<Self> {
        if amount == 0 || amount > 999 {
            return None;
        }
        match (amount, unit) {
            (1, CustomTimeframeUnit::Second) => Some(Timeframe::S1),
            (60, CustomTimeframeUnit::Second) => Some(Timeframe::M1),
            (1, CustomTimeframeUnit::Minute) => Some(Timeframe::M1),
            (3, CustomTimeframeUnit::Minute) => Some(Timeframe::M3),
            (5, CustomTimeframeUnit::Minute) => Some(Timeframe::M5),
            (15, CustomTimeframeUnit::Minute) => Some(Timeframe::M15),
            (30, CustomTimeframeUnit::Minute) => Some(Timeframe::M30),
            (60, CustomTimeframeUnit::Minute) => Some(Timeframe::H1),
            (120, CustomTimeframeUnit::Minute) => Some(Timeframe::H2),
            (240, CustomTimeframeUnit::Minute) => Some(Timeframe::H4),
            (1, CustomTimeframeUnit::Hour) => Some(Timeframe::H1),
            (2, CustomTimeframeUnit::Hour) => Some(Timeframe::H2),
            (4, CustomTimeframeUnit::Hour) => Some(Timeframe::H4),
            (24, CustomTimeframeUnit::Hour) => Some(Timeframe::D1),
            (1, CustomTimeframeUnit::Day) => Some(Timeframe::D1),
            (1, CustomTimeframeUnit::Week) => Some(Timeframe::W1),
            (1, CustomTimeframeUnit::Month) => Some(Timeframe::Mo1),
            (n, CustomTimeframeUnit::Minute) if n % 60 == 0 && n <= 24 * 60 => {
                Self::from_parts(n / 60, CustomTimeframeUnit::Hour)
            }
            (n, u) => Some(Timeframe::Custom(n, u)),
        }
    }

    /// Canonical duration and unit. Standard intervals borrow a static string.
    pub fn as_str(&self) -> Cow<'static, str> {
        match *self {
            Timeframe::S1 => Cow::Borrowed("1s"),
            Timeframe::M1 => Cow::Borrowed("1m"),
            Timeframe::M3 => Cow::Borrowed("3m"),
            Timeframe::M5 => Cow::Borrowed("5m"),
            Timeframe::M15 => Cow::Borrowed("15m"),
            Timeframe::M30 => Cow::Borrowed("30m"),
            Timeframe::H1 => Cow::Borrowed("1h"),
            Timeframe::H2 => Cow::Borrowed("2h"),
            Timeframe::H4 => Cow::Borrowed("4h"),
            Timeframe::D1 => Cow::Borrowed("1d"),
            Timeframe::W1 => Cow::Borrowed("1w"),
            Timeframe::Mo1 => Cow::Borrowed("1M"),
            Timeframe::Custom(n, u) => Cow::Owned(format!("{n}{}", u.suffix())),
        }
    }

    /// Nominal milliseconds per bar. Days use 24 hours and months use 30 days.
    /// Use a session or calendar clock for holidays, daylight saving and variable months.
    pub fn duration_ms(&self) -> i64 {
        match *self {
            Timeframe::S1 => 1_000,
            Timeframe::M1 => 60_000,
            Timeframe::M3 => 180_000,
            Timeframe::M5 => 300_000,
            Timeframe::M15 => 900_000,
            Timeframe::M30 => 1_800_000,
            Timeframe::H1 => 3_600_000,
            Timeframe::H2 => 7_200_000,
            Timeframe::H4 => 14_400_000,
            Timeframe::D1 => 86_400_000,
            Timeframe::W1 => 604_800_000,
            Timeframe::Mo1 => 2_592_000_000,
            Timeframe::Custom(n, u) => (n as i64).saturating_mul(u.unit_ms()),
        }
    }

    /// Day-based count for annual grouping. A seven-day interval retains
    /// its day unit independently of a calendar week.
    pub fn calendar_days(&self) -> Option<u32> {
        match *self {
            Self::D1 => Some(1),
            Self::Custom(n, CustomTimeframeUnit::Day) => Some(n),
            _ => None,
        }
    }
}

impl fmt::Display for Timeframe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_str())
    }
}

impl FromStr for Timeframe {
    type Err = ModelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.len() < 2 {
            return Err(ModelError::InvalidTimeframe(s.to_string()));
        }
        let split_pos = trimmed
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(|| ModelError::InvalidTimeframe(s.to_string()))?;
        if split_pos == 0 {
            return Err(ModelError::InvalidTimeframe(s.to_string()));
        }
        let amount: u32 = trimmed[..split_pos]
            .parse()
            .map_err(|_| ModelError::InvalidTimeframe(s.to_string()))?;
        let unit = match &trimmed[split_pos..] {
            "s" | "S" => CustomTimeframeUnit::Second,
            "m" => CustomTimeframeUnit::Minute,
            "h" | "H" => CustomTimeframeUnit::Hour,
            "d" | "D" => CustomTimeframeUnit::Day,
            "w" | "W" => CustomTimeframeUnit::Week,
            "M" | "mo" | "MO" => CustomTimeframeUnit::Month,
            _ => return Err(ModelError::InvalidTimeframe(s.to_string())),
        };
        Timeframe::from_parts(amount, unit)
            .ok_or_else(|| ModelError::InvalidTimeframe(s.to_string()))
    }
}

impl Serialize for Timeframe {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_str())
    }
}

impl<'de> Deserialize<'de> for Timeframe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Timeframe::from_str(&raw).map_err(serde::de::Error::custom)
    }
}

/// Price basis requested from the host. Bars should already be on the selected basis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum AdjustmentMode {
    /// Unadjusted prices.
    None,
    /// Forward adjustment to the latest price basis.
    Qfq,
    /// Backward adjustment to the earlier price basis.
    Hfq,
}

/// Phase of a market schedule. A session label alone cannot confirm a candle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionKind {
    /// Trading in a designated night session.
    Overnight,
    /// Trading or auction phase before the regular open.
    Pre,
    /// Main daytime trading session.
    Regular,
    /// A pause in trading. The default cash clock also uses this for closed hours.
    LunchBreak,
    /// Trading after the regular close.
    Post,
    /// Uninterrupted trading with no daily break.
    Continuous,
}

/// Host-supplied local trading window. Interpret the endpoints in [MarketMeta::timezone].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRule {
    /// Phase assigned to this window.
    pub kind: SessionKind,
    /// Window start in wall-clock minutes from local midnight.
    pub start_minute: u16,
    /// Window end in wall-clock minutes from local midnight.
    pub end_minute: u16,
}

/// Optional contract information supplied by the instrument catalog. An
/// absent field is unknown, including for non-tradable synthetic symbols.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct InstrumentSpec {
    /// Monetary value of one full price point for one contract.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub point_value: Option<f64>,
    /// Minimum tradable quantity in the instrument’s own units.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_contract: Option<f64>,
    /// Instrument category supplied to the formula as symbol metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instrument_type: Option<String>,
    /// Unit or convention of the volume series, such as base or quote volume.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_type: Option<String>,
    /// Underlying product code shared by multiple contract expiries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// A formatting fallback must never become a trading increment.
    pub estimated_price: bool,
}

/// Exchange conventions supplied by the host for symbol-aware expressions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketMeta {
    /// Optional contract details. Unknown fields remain unspecified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument: Option<Box<InstrumentSpec>>,
    /// Market family used for calendar selection.
    pub market: Market,
    /// IANA timezone identifier used to interpret local wall times.
    pub timezone: String,
    /// Number of decimal places for price display.
    pub price_precision: u8,
    /// Size of one tick in price units. Consult [InstrumentSpec::estimated_price]
    /// before treating this as a verified trading increment.
    pub tick_size: f64,
    /// Local session windows provided by the host.
    pub sessions: Vec<SessionRule>,
    /// Whether the host can supply adjusted prices for this instrument.
    pub supports_adjustment: bool,
}

/// An instrument identifier together with descriptive data for the runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolInfo {
    /// Canonical identity used to match requests to series.
    pub id: SymbolId,
    /// Human-readable name for labels and messages.
    pub display_name: String,
    /// Asset being priced when the instrument is an asset pair.
    pub base_asset: Option<String>,
    /// Denomination in which the price is expressed, when known.
    pub quote_asset: Option<String>,
    /// Trading hours, timezone and price conventions.
    pub meta: MarketMeta,
}

/// Canonical OHLCV bar.
/// `time` is ALWAYS UTC epoch milliseconds integer.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Bar {
    /// Candle opening instant in UTC milliseconds since the Unix epoch.
    pub time: i64,
    /// First price in the candle.
    pub open: f64,
    /// Maximum price, at least as high as both open and close.
    pub high: f64,
    /// Minimum price, at most as high as both open and close.
    pub low: f64,
    /// Most recent price, or the final price of a confirmed candle.
    pub close: f64,
    /// Cumulative quantity for this candle in host-defined units. The numeric
    /// engine requires finite, nonnegative volume.
    pub volume: f64,
}

// Unknown volume is one state, not fresh activity on every identical poll.
impl PartialEq for Bar {
    fn eq(&self, other: &Self) -> bool {
        self.time == other.time
            && self.open == other.open
            && self.high == other.high
            && self.low == other.low
            && self.close == other.close
            && (self.volume == other.volume || (self.volume.is_nan() && other.volume.is_nan()))
    }
}

impl Bar {
    // Keep one day at either end for conversion into a local calendar date.
    /// Earliest opening time accepted by the numeric adapters in UTC milliseconds.
    pub const MIN_TIME_MS: i64 =
        chrono::DateTime::<chrono::Utc>::MIN_UTC.timestamp_millis() + 86_400_000;
    /// Latest opening time accepted by the numeric adapters in UTC milliseconds.
    pub const MAX_TIME_MS: i64 =
        chrono::DateTime::<chrono::Utc>::MAX_UTC.timestamp_millis() - 86_400_000;

    /// Whether the opening time fits the supported calendar range.
    pub fn valid_time(&self) -> bool {
        (Self::MIN_TIME_MS..=Self::MAX_TIME_MS).contains(&self.time)
    }

    /// Check finite prices, a consistent range and finite nonnegative volume.
    /// Timestamp range and order are checked separately by [crate::Engine].
    pub fn valid_ohlcv(&self) -> bool {
        self.volume.is_finite() && self.valid_observation()
    }

    /// A canonical observation may have verified prices and an unresolved volume.
    /// Raw adapter and storage inputs still require finite OHLCV.
    pub fn valid_observation(&self) -> bool {
        self.open.is_finite()
            && self.high.is_finite()
            && self.low.is_finite()
            && self.close.is_finite()
            && (self.volume.is_nan() || self.volume.is_finite() && self.volume >= 0.)
            && self.low <= self.open.min(self.close)
            && self.high >= self.open.max(self.close)
    }
}
