//! Dataset properties are simple values of one execution clock. Resolve
//! them only after projecting the expression onto its target. Cached SSA
//! and the chart's original literal dictionary remain context-independent.
use super::{BarField, CompiledFormula, FormulaError, IrOp, Literal, Scalar, Span};
use crate::formula::request::Candles;
use crate::model::{CustomTimeframeUnit as Unit, SymbolId, Timeframe};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ChartType {
    Standard,
    HeikinAshi,
    Renko,
    LineBreak,
    Kagi,
    PointFigure,
    Range,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Property {
    IsChart(ChartType),
    Ticker,
    Prefix,
    TickerId,
    MainTickerId,
    Currency,
    BaseCurrency,
    MinTick,
    PriceScale,
    MinMove,
    MinContract,
    PointValue,
    InstrumentType,
    VolumeType,
    Root,
    Description,
    Timezone,
    Session,
    MainSession,
    Period,
    MainPeriod,
    Multiplier,
    PeriodSeconds,
    MainSeconds,
    Seconds,
    Minutes,
    Intraday,
    Daily,
    Weekly,
    Monthly,
    Dwm,
    Ticks,
}

impl Property {
    pub(super) fn parse(
        namespace: &str,
        name: &str,
        at: Span,
    ) -> Result<Option<Self>, FormulaError> {
        use Property::*;
        Ok(Some(
            match (namespace, name.to_ascii_uppercase().as_str()) {
                ("CHART", "IS_STANDARD") => IsChart(ChartType::Standard),
                ("CHART", "IS_HEIKINASHI") => IsChart(ChartType::HeikinAshi),
                ("CHART", "IS_RENKO") => IsChart(ChartType::Renko),
                ("CHART", "IS_LINEBREAK") => IsChart(ChartType::LineBreak),
                ("CHART", "IS_KAGI") => IsChart(ChartType::Kagi),
                ("CHART", "IS_PNF") => IsChart(ChartType::PointFigure),
                ("CHART", "IS_RANGE") => IsChart(ChartType::Range),
                ("SYMINFO", "CURRENCY") => Currency,
                ("SYMINFO", "MINTICK") => MinTick,
                ("SYMINFO", "PRICESCALE") => PriceScale,
                ("SYMINFO", "MINMOVE") => MinMove,
                ("SYMINFO", "MINCONTRACT") => MinContract,
                ("SYMINFO", "POINTVALUE") => PointValue,
                ("SYMINFO", "TYPE") => InstrumentType,
                ("SYMINFO", "VOLUMETYPE") => VolumeType,
                ("SYMINFO", "DESCRIPTION") => Description,
                ("SYMINFO", "ROOT") => Root,
                ("SYMINFO", "BASECURRENCY") => BaseCurrency,
                ("SYMINFO", "SESSION") => Session,
                ("SYMINFO", "TIMEZONE") => Timezone,
                ("SYMINFO", "TICKER") => Ticker,
                ("SYMINFO", "PREFIX") => Prefix,
                ("SYMINFO", "TICKERID") => TickerId,
                ("SYMINFO", "MAIN_TICKERID") => MainTickerId,
                ("TIMEFRAME", "PERIOD") => Period,
                ("TIMEFRAME", "MAIN_PERIOD") => MainPeriod,
                ("TIMEFRAME", "MULTIPLIER") => Multiplier,
                ("TIMEFRAME", "ISSECONDS") => Seconds,
                ("TIMEFRAME", "ISMINUTES") => Minutes,
                ("TIMEFRAME", "ISINTRADAY") => Intraday,
                ("TIMEFRAME", "ISDAILY") => Daily,
                ("TIMEFRAME", "ISWEEKLY") => Weekly,
                ("TIMEFRAME", "ISMONTHLY") => Monthly,
                ("TIMEFRAME", "ISDWM") => Dwm,
                ("TIMEFRAME", "ISTICKS") => Ticks,
                ("SYMINFO" | "TIMEFRAME" | "CHART", _) => {
                    return Err(FormulaError::new(
                        format!("Unsupported chart property {namespace}.{name}"),
                        at.line,
                        at.col,
                    ))
                }
                _ => return Ok(None),
            },
        ))
    }

    // The preflight and the executing program must see the same session.
    pub(in crate::formula) fn target_text(self, clock: Clock<'_>) -> Option<String> {
        use Property::*;
        let caller = clock.current;
        let main = clock.main;
        Some(match self {
            MainSession => {
                return Session.target_text(Clock {
                    current: main,
                    session: clock.main_session,
                    ..clock
                })
            }
            Session | Timezone if caller.0.is_custom_venue() => return None,
            Session if super::sessions::flags::extended(clock) => "extended".into(),
            Session => "regular".into(),
            Timezone => super::sessions::exchange(caller.0.market)
                .name()
                .to_string(),
            Currency | BaseCurrency => return currency(clock, self == BaseCurrency),
            InstrumentType | VolumeType | Description | Root => {
                let info = (clock.lookup)(caller.0).filter(|i| i.id == *caller.0)?;
                let spec = info.meta.instrument.as_ref();
                let text = match self {
                    InstrumentType => spec?.instrument_type.as_deref()?,
                    VolumeType => spec?.volume_type.as_deref()?,
                    Root => spec?.root.as_deref()?,
                    _ => info.display_name.as_str(),
                }
                .trim();
                return (!text.is_empty()).then(|| text.to_owned());
            }
            Ticker => caller.0.code.clone(),
            Prefix => caller.0.exchange.clone(),
            TickerId if clock.candles.is_some() || clock.adjustment.is_some() => {
                crate::formula::request::Modifiers {
                    candles: clock.candles,
                    adjustment: clock.adjustment,
                    ..Default::default()
                }
                .apply(&identifier(caller.0))
            }
            TickerId => identifier(caller.0),
            MainTickerId => identifier(main.0),
            Period => period(caller.1),
            MainPeriod => period(main.1),
            _ => return None,
        })
    }

    pub(super) fn number(self, clock: Clock<'_>) -> f64 {
        use Property::*;
        if matches!(
            self,
            MinTick | MinMove | PriceScale | MinContract | PointValue
        ) {
            let symbol = clock.current.0;
            let Some(info) = (clock.lookup)(symbol).filter(|i| i.id == *symbol) else {
                return f64::NAN;
            };
            let meta = &info.meta;
            let spec = meta.instrument.as_deref();
            let scale = 10f64.powi(i32::from(meta.price_precision));
            let value = match self {
                MinContract => spec.and_then(|s| s.min_contract),
                PointValue => spec.and_then(|s| s.point_value),
                _ if spec.is_some_and(|s| s.estimated_price) => None,
                MinTick => Some(meta.tick_size),
                _ if meta.price_precision > 15 => None,
                PriceScale => Some(scale),
                _ => {
                    let n = meta.tick_size * scale;
                    ((n - n.round()).abs() < 1e-8 && n <= 9_007_199_254_740_991.)
                        .then_some(n.round())
                }
            };
            return value
                .filter(|n| n.is_finite() && *n > 0.)
                .unwrap_or(f64::NAN);
        }
        if let IsChart(kind) = self {
            let active = match clock.candles {
                Some(Candles::HeikinAshi) => ChartType::HeikinAshi,
                Some(Candles::LineBreak(_)) => ChartType::LineBreak,
                Some(Candles::Renko { .. }) => ChartType::Renko,
                Some(Candles::Kagi { .. }) => ChartType::Kagi,
                Some(Candles::PointFigure { .. }) => ChartType::PointFigure,
                None => ChartType::Standard,
            };
            return f64::from(kind == active);
        }
        let (tf, main) = (clock.current.1, clock.main.1);
        let (multiplier, unit) = units(tf);
        if self == PeriodSeconds {
            super::timeframes::duration(tf)
        } else if self == MainSeconds {
            super::timeframes::duration(main)
        } else if self == Multiplier {
            f64::from(multiplier)
        } else {
            f64::from(match self {
                Seconds => unit == Unit::Second,
                Minutes => unit == Unit::Minute,
                Intraday => matches!(unit, Unit::Second | Unit::Minute),
                Daily => unit == Unit::Day,
                Weekly => unit == Unit::Week,
                Monthly => unit == Unit::Month,
                Dwm => matches!(unit, Unit::Day | Unit::Week | Unit::Month),
                Ticks => false, // The clock uses time-based bars only.
                _ => unreachable!("Boolean property"),
            })
        }
    }

    pub(super) fn kind(self) -> Scalar {
        use Property::*;
        match self {
            Ticker | Prefix | TickerId | MainTickerId | Currency | BaseCurrency | Timezone
            | Session | MainSession | Period | MainPeriod | Root | InstrumentType | VolumeType
            | Description => Scalar::Text,
            Multiplier | PeriodSeconds | MainSeconds | PriceScale | MinMove => Scalar::Int,
            MinTick | MinContract | PointValue => Scalar::Float,
            _ => Scalar::Bool,
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::formula) struct Clock<'a> {
    pub lookup: &'a crate::formula::request::SymbolLookup<'a>,
    pub main: (&'a SymbolId, Timeframe),
    pub current: (&'a SymbolId, Timeframe),
    pub session: Option<crate::model::SessionKind>,
    pub main_session: Option<crate::model::SessionKind>,
    pub candles: Option<Candles>,
    pub adjustment: Option<crate::formula::request::PriceAdjustment>,
}

// The catalog's base_asset for a stock is commonly the ticker. Only
// currency pairs have a base currency. Never infer a quote from a suffix.
fn currency(clock: Clock<'_>, base: bool) -> Option<String> {
    use crate::model::Market;
    let symbol = clock.current.0;
    let cash = symbol.market != Market::Crypto
        && !symbol.is_custom_venue()
        && !symbol.is_us_futures()
        && !symbol.is_cn_futures();
    if base && cash {
        return Some(String::new());
    }
    if let Some(info) = (clock.lookup)(symbol).filter(|entry| entry.id == *symbol) {
        let code = if base {
            info.base_asset.as_deref()
        } else {
            info.quote_asset.as_deref()
        };
        if let Some(value) = code.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(value.to_ascii_uppercase());
        }
    }
    if cash {
        return Some(
            if symbol.market == Market::Us {
                "USD"
            } else {
                "CNY"
            }
            .into(),
        );
    }
    // Explicitly delimited spot codes can still be read offline.
    if symbol.market == Market::Crypto && !symbol.is_custom_venue() {
        let mut parts = symbol.code.split(['/', '-', '_']);
        if let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) {
            if [a, b]
                .iter()
                .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric()))
            {
                return Some(if base { a } else { b }.to_owned());
            }
        }
    }
    None
}

pub(super) fn currency_constant(name: &str, span: Span) -> Result<String, FormulaError> {
    let code = name.to_ascii_uppercase();
    match code.as_str() {
        "NONE" | "USD" | "EUR" | "AUD" | "GBP" | "NZD" | "CAD" | "CHF" | "HKD" | "JPY" | "NOK"
        | "SEK" | "SGD" | "TRY" | "ZAR" | "RUB" | "BTC" | "ETH" | "MYR" | "KRW" | "USDT"
        | "INR" | "PLN" | "PKR" | "EGP" | "AED" | "COP" | "MXN" | "CLP" | "BRL" | "ARS" | "PEN"
        | "IDR" | "SAR" | "BDT" | "BHD" | "CNY" | "CZK" | "DKK" | "HUF" | "ILS" | "ISK" | "KES"
        | "KWD" | "LKR" | "MAD" | "NGN" | "PHP" | "QAR" | "RON" | "RSD" | "THB" | "TND" | "TWD"
        | "VES" | "VND" => Ok(code),
        _ => Err(FormulaError::new(
            format!("Unknown currency constant currency.{name}"),
            span.line,
            span.col,
        )),
    }
}

fn units(tf: Timeframe) -> (u32, Unit) {
    use Timeframe::*;
    match tf {
        S1 => (1, Unit::Second),
        M1 | M3 | M5 | M15 | M30 | H1 | H2 | H4 => {
            ((tf.duration_ms() / 60_000) as u32, Unit::Minute)
        }
        D1 => (1, Unit::Day),
        W1 => (1, Unit::Week),
        Mo1 => (1, Unit::Month),
        Custom(n, Unit::Hour) => (n.saturating_mul(60), Unit::Minute),
        Custom(n, u) => (n, u),
    }
}

fn period(tf: Timeframe) -> String {
    let (n, unit) = units(tf);
    let suffix = match unit {
        Unit::Second => "S",
        Unit::Minute | Unit::Hour => "",
        Unit::Day => "D",
        Unit::Week => "W",
        Unit::Month => "M",
    };
    format!("{n}{suffix}")
}

fn identifier(sym: &SymbolId) -> String {
    format!("{}:{}", sym.exchange, sym.code)
}

impl CompiledFormula {
    pub(in crate::formula) fn bind_properties(
        program: &mut Arc<Self>,
        clock: Option<Clock<'_>>,
    ) -> Result<(), FormulaError> {
        if !program.ops.iter().any(|op| {
            matches!(
                op,
                IrOp::Bar(BarField::Property(_) | BarField::Boundary(_) | BarField::Session(_))
                    | IrOp::Calendar(_)
            ) || (clock.is_some() && matches!(op, IrOp::Bar(BarField::ObservedTime(_))))
        }) {
            return Ok(());
        }
        let context = clock.ok_or_else(|| {
            FormulaError::new(
                "syminfo, timeframe and calendar operations require a chart context",
                1,
                1,
            )
        })?;
        let program = Arc::make_mut(program);
        for op in &mut program.ops {
            if let IrOp::Bar(BarField::Session(field)) = op {
                field.bind(context);
                continue;
            }
            if let IrOp::Bar(BarField::Boundary(boundary) | BarField::ObservedTime(boundary)) = op {
                boundary.bind(context);
                continue;
            }
            if let IrOp::Calendar(q) = op {
                q.bind(context);
                continue;
            }
            let IrOp::Bar(BarField::Property(attr)) = *op else {
                continue;
            };
            let value = if attr.kind() == Scalar::Text {
                let Some(text) = attr.target_text(context) else {
                    *op = IrOp::Const(Literal(f64::NAN.to_bits()));
                    continue;
                };
                if text.len() > super::strings::MAX_BYTES {
                    return Err(FormulaError::new("Chart property exceeds text limit", 1, 1));
                }
                let plan = program
                    .text_plan
                    .as_mut()
                    .expect("chart property dictionary");
                let id = *plan.ids.entry(Arc::from(text.as_str())).or_insert_with(|| {
                    let next = plan.literals.len();
                    plan.literals.push(Arc::from(text));
                    next
                });
                id as f64
            } else {
                attr.number(context)
            };
            *op = IrOp::Const(Literal(value.to_bits()));
        }
        Ok(())
    }
}
