//! Opening and scheduled closing times are clock metadata. Evaluating one
//! never samples price data, asks for the next observation or reads wall time.
use super::{
    context::Property,
    sessions::{exchange, Hours, Zone},
    BarField, Compiler, Expr, FormulaError, IrOp, Reg, Scalar, Span,
};
use crate::calendar::buckets::{
    bucket_start, equity_bucket, equity_close_time, next_bar_time, DAY_MS,
};
use crate::model::{Market, SessionKind, Timeframe};
use chrono::TimeZone;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Edge {
    Open,
    Close,
    TradingDay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Boundary {
    edge: Edge,
    interval: Option<Timeframe>,
    market: Option<Market>,
    futures: Option<crate::calendar::futures::Schedule>,
    native: bool,
    extended: bool,
}

impl Boundary {
    pub(super) fn new(edge: Edge, interval: Option<Timeframe>) -> Self {
        Self {
            edge,
            interval,
            market: None,
            futures: None,
            native: false,
            extended: false,
        }
    }

    pub(super) fn bind(&mut self, clock: super::context::Clock<'_>) {
        let (symbol, current) = clock.current;
        self.extended = super::sessions::flags::extended(clock);
        self.futures = crate::calendar::futures::Schedule::for_symbol(symbol);
        self.market = (!symbol.is_custom_venue()).then_some(symbol.market);
        self.native = self.interval.is_none() || self.interval == Some(current);
        self.interval.get_or_insert(current);
    }

    pub(in crate::formula) fn read(self, time: i64) -> Option<i64> {
        if self.native && self.edge == Edge::Open {
            return Some(time);
        }
        let tf = self.interval?;
        if let Some(hours) = self.futures {
            let bar = hours.slot(time, tf)?;
            return Some(match self.edge {
                Edge::Open => bar.open,
                Edge::Close => bar.close,
                Edge::TradingDay => bar.trading_day,
            });
        }
        let market = self.market?;
        // A feed may use a sentinel outside the exchange calendar.
        chrono::DateTime::from_timestamp_millis(time)?;
        let (start, end) = if market == Market::Crypto {
            let start = if self.native {
                time
            } else {
                bucket_start(time, tf)
            };
            (start, next_bar_time(start, tf))
        } else {
            let phase = crate::classify_session(market, time);
            if self.extended
                && tf.duration_ms() < DAY_MS
                && matches!(phase, SessionKind::Pre | SessionKind::Post)
            {
                if let Some((origin, limit)) = super::sessions::flags::extended_window(time, phase)
                {
                    let width = tf.duration_ms();
                    let start = if self.native {
                        time
                    } else {
                        origin + (time - origin).div_euclid(width) * width
                    };
                    let end = (start + width).min(limit);
                    return Some(match self.edge {
                        Edge::Open => start,
                        Edge::Close => end,
                        Edge::TradingDay => origin.div_euclid(DAY_MS) * DAY_MS,
                    });
                }
            }
            // Never pretend an extended-hours print belongs to regular trading.
            // Weekly/monthly feeds may label a candle with a non-trading day.
            if !(self.native && tf.duration_ms() >= DAY_MS) && phase != SessionKind::Regular {
                return None;
            }
            let start = if tf.duration_ms() < 60_000 {
                if self.native {
                    time
                } else {
                    bucket_start(time, tf)
                }
            } else if self.native && tf.duration_ms() < DAY_MS {
                time
            } else {
                equity_bucket(time, tf, market)
            };
            let end = equity_close_time(start, tf, market, None);
            (start, end)
        };
        if end == i64::MAX || end <= time || start > time && !self.native {
            return None;
        }
        Some(match self.edge {
            Edge::Open if market != Market::Crypto && tf.duration_ms() > DAY_MS => {
                // The group is keyed by its calendar anchor even when the
                // session opens after a holiday. Do not shift its end too.
                let tz = if market == Market::Cn {
                    chrono_tz::Asia::Shanghai
                } else {
                    chrono_tz::America::New_York
                };
                let mut date = tz.timestamp_millis_opt(start).single()?.date_naive();
                while !crate::calendar::trading_day(market, date) {
                    date = date.succ_opt()?;
                }
                let first = tz
                    .from_local_datetime(&date.and_hms_opt(9, 30, 0)?)
                    .earliest()?
                    .timestamp_millis();
                if first > time {
                    return None;
                }
                first
            }
            Edge::Open => start,
            Edge::Close => end,
            Edge::TradingDay => (end - 1).div_euclid(DAY_MS) * DAY_MS,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Pick<T> {
    Default,
    Fixed(T),
    Dynamic(Reg),
}

const BACK: usize = 5000;
const NAMES: [&str; 5] = [
    "timeframe",
    "session",
    "timezone",
    "bars_back",
    "timeframe_bars_back",
];

fn offset(value: f64) -> Option<i32> {
    if (-500.0..=BACK as f64).contains(&value) && value.fract() == 0. {
        Some(value as i32)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Shift {
    None,
    Caller(Reg),
    Period(Reg),
}

// Keep the time input visible to SSA projection, alongside any per-bar
// selectors. Only dynamic text operands require a runtime dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Query {
    boundary: Boundary,
    time: Reg,
    shift: Shift,
    period: Option<Reg>,
    hours: Pick<Hours>,
    zone: Pick<Zone>,
}

impl Query {
    pub(super) fn bind(&mut self, clock: super::context::Clock<'_>) {
        self.boundary.bind(clock);
    }

    pub(in crate::formula) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        visit(&mut self.time);
        if let Shift::Caller(r) | Shift::Period(r) = &mut self.shift {
            visit(r);
        }
        if let Some(r) = &mut self.period {
            visit(r);
        }
        if let Pick::Dynamic(r) = &mut self.hours {
            visit(r);
        }
        if let Pick::Dynamic(r) = &mut self.zone {
            visit(r);
        }
    }

    pub(super) fn needs_text(self) -> bool {
        self.period.is_some()
            || matches!(self.hours, Pick::Dynamic(_))
            || matches!(self.zone, Pick::Dynamic(_))
    }

    pub(in crate::formula) fn eval<'a>(
        self,
        get: impl Fn(Reg) -> f64,
        read: impl Fn(f64) -> Option<&'a str>,
    ) -> f64 {
        let time = get(self.time);
        if !time.is_finite() {
            return f64::NAN;
        }
        let back = match self.shift {
            Shift::None => 0,
            Shift::Period(r) | Shift::Caller(r) => {
                let Some(n) = offset(get(r)) else {
                    return f64::NAN;
                };
                if matches!(self.shift, Shift::Caller(_)) && n >= 0 {
                    // Already selected from observed history.
                    return time;
                }
                n
            }
        };
        self.timestamp(time as i64, back, |r| read(get(r)))
            .map_or(f64::NAN, |v| v as f64)
    }

    fn timestamp<'a>(
        self,
        time: i64,
        back: i32,
        read: impl Fn(Reg) -> Option<&'a str>,
    ) -> Option<i64> {
        let mut clock = self.boundary;
        if let Some(r) = self.period {
            let text = read(r)?;
            if !text.is_empty() {
                let tf = super::timeframes::interval(text)?;
                clock.native = clock.interval == Some(tf);
                clock.interval = Some(tf);
            }
        }
        let time = if back == 0 {
            time
        } else {
            crate::calendar::offsets::project(clock.market?, clock.interval?, time, back)?
        };
        let mut text = None;
        match self.hours {
            Pick::Default => return clock.read(time),
            Pick::Dynamic(r) => {
                let s = read(r)?;
                if s.is_empty() {
                    return clock.read(time);
                }
                text = Some(s);
            }
            _ => {}
        }
        let zone = match self.zone {
            Pick::Default => Zone::Named(exchange(clock.market?)),
            Pick::Fixed(z) => z,
            Pick::Dynamic(r) => Zone::parse(read(r)?)?,
        };
        let tf = clock.interval?;
        let at = |h: Hours| h.at(zone, tf, time, clock.edge);
        if let Pick::Fixed(hours) = self.hours {
            return at(hours);
        }
        let mut found = None;
        Hours::parse(text?, |hours| {
            if found.is_none() {
                found = at(hours);
            }
        })?;
        found
    }
}

pub(super) struct Arguments<'a> {
    pub values: [Option<&'a Expr>; 5],
    positional: usize,
}

pub(super) fn arguments(args: &[Expr], span: Span) -> Result<Arguments<'_>, FormulaError> {
    let fail = |msg: &str| FormulaError::new(msg, span.line, span.col);
    let mut out = [None; 5];
    let mut positional = 0;
    let mut named = false;
    for (i, arg) in args.iter().enumerate() {
        let (slot, value) = if let Expr::Named { name, value, .. } = arg {
            named = true;
            let idx = NAMES
                .iter()
                .position(|s| name.eq_ignore_ascii_case(s))
                .ok_or_else(|| {
                    fail("Expected timeframe, session, timezone, bars_back or timeframe_bars_back")
                })?;
            (idx, value.as_ref())
        } else if named || i >= out.len() {
            return Err(fail("Expected positional arguments before named arguments"));
        } else {
            positional += 1;
            (i, arg)
        };
        if out[slot].replace(value).is_some() {
            return Err(fail("Duplicate time argument"));
        }
    }
    if out[0].is_none() {
        return Err(fail("Missing timeframe argument"));
    }
    Ok(Arguments {
        values: out,
        positional,
    })
}

impl Compiler<'_> {
    pub(super) fn boundary(
        &mut self,
        edge: Edge,
        arg: Option<&Expr>,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        self.calendar(
            edge,
            Arguments {
                values: [arg, None, None, None, None],
                positional: usize::from(arg.is_some()),
            },
            span,
        )
    }

    fn caller_time(&mut self, now: Reg, bars: Reg, span: Span) -> Result<Reg, FormulaError> {
        let time = match self.const_value(bars) {
            Some(0.) => return Ok(now),
            Some(n) if n > 0. => {
                return self.emit(
                    IrOp::Ref {
                        src: now,
                        lag: n as usize,
                    },
                    span,
                )
            }
            Some(_) => now,
            None => {
                let zero = self.emit_const(0., span)?;
                let index = self.emit(
                    IrOp::Max {
                        lhs: bars,
                        rhs: zero,
                    },
                    span,
                )?;
                self.emit(
                    IrOp::History {
                        src: now,
                        index,
                        limit: BACK,
                    },
                    span,
                )?
            }
        };
        // Negative caller offsets extrapolate *only* the scheduled opening
        // of a time-based bar. No future sample enters a history ring.
        self.emit(
            IrOp::Calendar(Query {
                time,
                boundary: Boundary::new(Edge::Open, None),
                period: None,
                hours: Pick::Default,
                zone: Pick::Default,
                shift: Shift::Caller(bars),
            }),
            span,
        )
    }

    pub(super) fn calendar(
        &mut self,
        edge: Edge,
        args: Arguments<'_>,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let mut query = Query {
            time: self.emit(IrOp::Bar(BarField::Time), span)?,
            boundary: Boundary::new(edge, None),
            shift: Shift::None,
            period: None,
            hours: Pick::Default,
            zone: Pick::Default,
        };
        let now = query.time;
        let mut ranges = Vec::new();
        let mut shifts = [None; 2];
        let mut short = false;
        for (i, expr) in args.values.into_iter().enumerate() {
            let Some(expr) = expr else {
                continue;
            };
            let loc = expr.span();
            let raw = self.scalar_expr(expr)?;
            // The third positional argument in the shorter overload is
            // bars_back. Resolve only after the expression's type is known.
            if i == 2 && i < args.positional && self.scalars.get(raw) == Scalar::Int {
                short = true;
            }
            let i = i + usize::from(short && i < args.positional);
            if i >= 5 || i >= 3 && shifts[i - 3].is_some() {
                return Err(FormulaError::new(
                    "Unexpected or duplicate time offset",
                    loc.line,
                    loc.col,
                ));
            }
            let label = NAMES[i];
            if i >= 3 {
                let r = self.checked_scalar(label, Some(Scalar::Int), raw, loc)?;
                if self.const_value(r).is_some_and(|v| offset(v).is_none()) {
                    return Err(FormulaError::new(
                        format!("{label} expects -500 through 5000"),
                        loc.line,
                        loc.col,
                    ));
                }
                shifts[i - 3] = Some(r);
                continue;
            }
            let r = self.checked_scalar(label, Some(Scalar::Text), raw, loc)?;
            match self.ops[usize::from(r)] {
                IrOp::Bar(BarField::Property(Property::Period)) if i == 0 => {}
                IrOp::Bar(BarField::Property(Property::Timezone)) if i == 2 => {}
                IrOp::Const(v) => {
                    let Some(text) = self.scalars.literal_text(v.value()) else {
                        return self.typed_constant(f64::NAN, Scalar::Int, span);
                    };
                    if i != 2 && text.is_empty() {
                        continue;
                    }
                    let invalid = || {
                        FormulaError::new(format!("Invalid calendar {label}"), loc.line, loc.col)
                    };
                    match i {
                        0 => {
                            query.boundary.interval =
                                Some(super::timeframes::interval(text).ok_or_else(invalid)?)
                        }
                        1 => Hours::parse(text, |h| ranges.push(h)).ok_or_else(invalid)?,
                        _ => query.zone = Pick::Fixed(Zone::parse(text).ok_or_else(invalid)?),
                    }
                }
                _ => match i {
                    0 => query.period = Some(r),
                    1 => query.hours = Pick::Dynamic(r),
                    _ => query.zone = Pick::Dynamic(r),
                },
            }
        }
        if let Some(r) = shifts[0] {
            query.time = self.caller_time(now, r, span)?;
        }
        if let Some(r) = shifts[1].filter(|&r| self.const_value(r) != Some(0.)) {
            query.shift = Shift::Period(r);
        }
        if !ranges.is_empty() {
            let mut combined = None;
            for hours in ranges {
                query.hours = Pick::Fixed(hours);
                let fallback = self.emit(IrOp::Calendar(query), span)?;
                combined = Some(if let Some(src) = combined {
                    self.emit(IrOp::Nz { src, fallback }, span)?
                } else {
                    fallback
                });
            }
            return Ok(combined.unwrap());
        }
        if query.period.is_none()
            && matches!(query.hours, Pick::Default)
            && query.shift == Shift::None
        {
            if query.boundary.interval.is_none() && edge == Edge::Open {
                return Ok(query.time);
            }
            if query.time == now {
                return self.emit(IrOp::Bar(BarField::Boundary(query.boundary)), span);
            }
        }
        self.emit(IrOp::Calendar(query), span)
    }
}
