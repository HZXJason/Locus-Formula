//! Shared by chart aggregation and the formula engine. The schedule is
//! independent of the availability of a price or the receipt of a close.
use super::day_periods::DayCalendar;
use crate::model::{CustomTimeframeUnit, Market, SessionKind, Timeframe};
use chrono::{Datelike, Months, TimeZone, Timelike, Utc};
use chrono_tz::{America::New_York, Asia::Shanghai};

/// Floor UTC milliseconds to a fixed-width interval anchored at the Unix epoch.
/// A nonpositive width returns the input unchanged. Use times whose aligned
/// start fits into an `i64`, including timestamps before the epoch.
pub fn align_bucket(utc_ms: i64, duration_ms: i64) -> i64 {
    if duration_ms <= 0 {
        return utc_ms;
    }
    utc_ms.div_euclid(duration_ms) * duration_ms
}

/// Milliseconds in a nominal 24-hour day, independent of timezone transitions.
pub const DAY_MS: i64 = 86_400_000;

fn months(tf: Timeframe) -> Option<u32> {
    match tf {
        Timeframe::Mo1 => Some(1),
        Timeframe::Custom(n, CustomTimeframeUnit::Month) => Some(n),
        _ => None,
    }
}

/// Intraday candles restart at UTC midnight, including a short final candle.
/// Multi-day candles restart each year. Weeks and months keep their calendar rules.
/// Input and result are UTC milliseconds. Use a valid, positive [Timeframe].
pub fn bucket_start(time: i64, tf: Timeframe) -> i64 {
    let duration = tf.duration_ms();
    if (1..DAY_MS).contains(&duration) {
        return time.saturating_sub(time.rem_euclid(DAY_MS) % duration);
    }
    if let Some(days) = tf.calendar_days().filter(|n| *n > 1) {
        if let Some(date) = Utc
            .timestamp_millis_opt(time)
            .single()
            .and_then(|dt| DayCalendar::Continuous.period(dt.date_naive(), days))
        {
            return date
                .first
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp_millis();
        }
    }
    if let Some(n) = months(tf) {
        if let Some(dt) = Utc.timestamp_millis_opt(time).single() {
            let index = (dt.year() - 1970) * 12 + dt.month0() as i32;
            let month = index.div_euclid(n as i32) * n as i32;
            return Utc
                .with_ymd_and_hms(
                    1970 + month.div_euclid(12),
                    month.rem_euclid(12) as u32 + 1,
                    1,
                    0,
                    0,
                    0,
                )
                .single()
                .unwrap()
                .timestamp_millis();
        }
    }
    let origin = match tf {
        Timeframe::W1 | Timeframe::Custom(_, CustomTimeframeUnit::Week) => 4 * DAY_MS,
        _ => 0,
    };
    align_bucket(time.saturating_sub(origin), tf.duration_ms()).saturating_add(origin)
}

/// Advance a UTC opening by one continuous-market interval, in milliseconds.
/// Intraday intervals stop at UTC midnight. Multi-day intervals stop at
/// the next year boundary if it comes first. Months use calendar arithmetic.
/// Fall back to saturating nominal durations outside the calendar range.
pub fn next_bar_time(start: i64, tf: Timeframe) -> i64 {
    let duration = tf.duration_ms();
    if (1..DAY_MS).contains(&duration) && DAY_MS % duration != 0 {
        return start.saturating_add(duration.min(DAY_MS - start.rem_euclid(DAY_MS)));
    }
    if let Some(days) = tf.calendar_days().filter(|n| *n > 1) {
        if let Some(date) = Utc
            .timestamp_millis_opt(start)
            .single()
            .and_then(|dt| DayCalendar::Continuous.period(dt.date_naive(), days))
        {
            return date
                .next
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp_millis();
        }
    }
    if let Some(n) = months(tf) {
        if let Some(next) = Utc
            .timestamp_millis_opt(start)
            .single()
            .and_then(|dt| dt.checked_add_months(Months::new(n)))
        {
            return next.timestamp_millis();
        }
    }
    start.saturating_add(tf.duration_ms())
}

/// A projected boundary, unlike a tick, opens on the first occurrence of
/// a repeated hour. A skipped wall-clock hour has no boundary.
/// Pass local date and time fields encoded as if UTC milliseconds. The result
/// is the corresponding actual UTC timestamp in milliseconds.
pub fn broker_boundary(wall: i64, zone: chrono_tz::Tz) -> Option<i64> {
    let local = chrono::DateTime::from_timestamp_millis(wall)?.naive_utc();
    Some(
        zone.from_local_datetime(&local)
            .earliest()?
            .timestamp_millis(),
    )
}

/// A missing intraday slot has no candle. A calendar period whose midnight
/// falls in a gap still opens at the first valid instant on that local date.
/// Both values are milliseconds. The input encodes local fields as if UTC.
pub fn broker_bucket_boundary(wall: i64, tf: Timeframe, zone: chrono_tz::Tz) -> Option<i64> {
    broker_boundary(wall, zone).or_else(|| {
        if tf.duration_ms() < DAY_MS || wall.rem_euclid(DAY_MS) != 0 {
            return None;
        }
        let local = chrono::DateTime::from_timestamp_millis(wall)?.naive_utc();
        let end = chrono_tz::GapInfo::new(&local, &zone)?.end?;
        (end.date_naive() == local.date()).then(|| end.timestamp_millis())
    })
}

/// Advance a multi-hour or calendar candle on the server clock. Return both
/// wall time for the next step and UTC for the chart and close checks.
/// The input and both outputs are milliseconds. Search at most two candidate slots.
pub fn next_broker_bar(wall: i64, tf: Timeframe, zone: chrono_tz::Tz) -> Option<(i64, i64)> {
    // Restore the nominal midnight after a previous gap. Monthly anchors
    // always start on day one, including a partial first trading month.
    let mut anchor = wall;
    if tf.duration_ms() >= DAY_MS && wall.rem_euclid(DAY_MS) != 0 {
        let midnight = wall.checked_sub(wall.rem_euclid(DAY_MS))?;
        if broker_boundary(midnight, zone).is_none() {
            anchor = midnight;
        }
    }
    if months(tf).is_some() {
        anchor = chrono::DateTime::from_timestamp_millis(anchor)?
            .with_day(1)?
            .timestamp_millis();
    }
    let mut next = next_bar_time(anchor, tf);
    for _ in 0..2 {
        if let Some(utc) = broker_bucket_boundary(next, tf, zone) {
            return Some((next, utc));
        }
        next = next_bar_time(next, tf);
    }
    None
}

/// Find the scheduled regular-session opening in UTC milliseconds for a
/// Chinese or US cash-equity candle. Intraday alignment uses whole minutes
/// from 09:30 local time, excluding the Chinese lunch recess. Supply in-session
/// timestamps and minute-or-longer intervals. Multi-day groups count trading
/// dates. Callers must still check whether the input falls in a valid session.
pub fn equity_bucket(time: i64, tf: Timeframe, market: Market) -> i64 {
    let tz = if market == Market::Cn {
        Shanghai
    } else {
        New_York
    };
    let Some(local) = tz.timestamp_millis_opt(time).single() else {
        return time;
    };
    let date = local.date_naive();
    let dur = tf.duration_ms();
    let start = if let Some(days) = tf.calendar_days().filter(|n| *n > 1) {
        DayCalendar::Cash(market)
            .period(date, days)
            .and_then(|p| p.first.and_hms_opt(9, 30, 0))
    } else if dur < DAY_MS {
        let minute = (local.hour() * 60 + local.minute()) as i64;
        let mut traded = (minute - 570).max(0);
        if market == Market::Cn && minute >= 780 {
            traded -= 90;
        }
        let mut offset = (traded * 60_000 / dur) * dur / 60_000;
        if market == Market::Cn && offset >= 120 {
            offset += 90;
        }
        let wall = 570 + offset;
        date.and_hms_opt((wall / 60) as u32, (wall % 60) as u32, 0)
    } else {
        let day = date
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();
        let anchor = Utc
            .timestamp_millis_opt(bucket_start(day, tf))
            .single()
            .unwrap()
            .date_naive();
        anchor.and_hms_opt(9, 30, 0)
    };
    start
        .and_then(|naive| tz.from_local_datetime(&naive).earliest())
        .map_or(time, |dt| dt.timestamp_millis())
}

/// US equity pre/post windows in exchange time, including short days.
/// Input and interval endpoints are UTC milliseconds. Unsupported phases
/// return `None`. Check the trading date separately.
pub fn us_extended_window(time: i64, phase: SessionKind) -> Option<(i64, i64)> {
    if !matches!(phase, SessionKind::Pre | SessionKind::Post) {
        return None;
    }
    let tz = New_York;
    let day = tz.timestamp_millis_opt(time).single()?.date_naive();
    let close = super::us_close_hour(day);
    let wall = |h, m| {
        Some(
            tz.from_local_datetime(&day.and_hms_opt(h, m, 0)?)
                .earliest()?
                .timestamp_millis(),
        )
    };
    match phase {
        SessionKind::Pre => Some((wall(4, 0)?, wall(9, 30)?)),
        SessionKind::Post => Some((wall(close, 0)?, wall(close + 4, 0)?)),
        _ => None,
    }
}

/// Reconstruct a cropped cash session boundary only at its opening.
/// A mid-session crop must not publish an overnight action a second time.
/// All timestamps are UTC milliseconds. Custom venues, futures, continuous
/// markets and unrecognized intraday openings return `None`.
pub fn previous_cash_close(
    symbol: &crate::model::SymbolId,
    tf: Timeframe,
    session: Option<SessionKind>,
    opening: i64,
    extended: bool,
) -> Option<i64> {
    use super::{trading_day, us_close_hour};
    if symbol.is_custom_venue() || symbol.is_us_futures() || symbol.is_cn_futures() {
        return None;
    }
    let tz = match symbol.market {
        Market::Cn => Shanghai,
        Market::Us => New_York,
        Market::Crypto => return None,
    };
    let intraday = tf.duration_ms() < DAY_MS;
    let extended = extended && symbol.market == Market::Us && intraday && session.is_none();
    let phase = if extended {
        SessionKind::Pre
    } else {
        session.unwrap_or(SessionKind::Regular)
    };
    if intraday {
        let start = match phase {
            SessionKind::Regular => equity_bucket(opening, Timeframe::D1, symbol.market),
            SessionKind::Pre | SessionKind::Post => us_extended_window(opening, phase)?.0,
            _ => return None,
        };
        if opening != start {
            return None;
        }
    }
    let mut day = tz
        .timestamp_millis_opt(opening)
        .single()?
        .date_naive()
        .pred_opt()?;
    while !trading_day(symbol.market, day) {
        day = day.pred_opt()?;
    }
    let hour = match (symbol.market, phase) {
        (Market::Cn, _) => 15,
        (_, SessionKind::Pre) if !extended => {
            return Some(
                tz.from_local_datetime(&day.and_hms_opt(9, 30, 0)?)
                    .single()?
                    .timestamp_millis(),
            );
        }
        _ if extended || phase == SessionKind::Post => us_close_hour(day) + 4,
        _ => us_close_hour(day),
    };
    Some(
        tz.from_local_datetime(&day.and_hms_opt(hour, 0, 0)?)
            .single()?
            .timestamp_millis(),
    )
}

/// Scheduled end of a cash-market candle, in wall-clock time. A candle spanning
/// the Chinese lunch break counts traded minutes only. Short US sessions may override the close.
/// Pass `start` and any explicit session close in UTC milliseconds. The result
/// is UTC milliseconds or `i64::MAX` for an unrepresentable multi-day close.
pub fn equity_close_time(
    start: i64,
    tf: Timeframe,
    market: Market,
    session_close: Option<i64>,
) -> i64 {
    let open = equity_bucket(start, Timeframe::D1, market);
    let session = session_close.unwrap_or_else(|| {
        let minutes = if market == Market::Cn {
            330
        } else {
            New_York
                .timestamp_millis_opt(open)
                .single()
                .map_or(390, |d| {
                    i64::from(super::us_close_hour(d.date_naive())) * 60 - 570
                })
        };
        open.saturating_add(minutes * 60_000)
    });
    if tf == Timeframe::D1 {
        return session;
    }
    if let Some(days) = tf.calendar_days().filter(|n| *n > 1) {
        let tz = if market == Market::Cn {
            Shanghai
        } else {
            New_York
        };
        return tz
            .timestamp_millis_opt(start)
            .single()
            .and_then(|dt| DayCalendar::Cash(market).period(dt.date_naive(), days))
            .and_then(|p| {
                p.last.and_hms_opt(
                    if market == Market::Cn {
                        15
                    } else {
                        super::us_close_hour(p.last)
                    },
                    0,
                    0,
                )
            })
            .and_then(|wall| tz.from_local_datetime(&wall).earliest())
            .map_or(i64::MAX, |dt| dt.timestamp_millis());
    }
    if tf.duration_ms() > DAY_MS {
        let tz = if market == Market::Cn {
            Shanghai
        } else {
            New_York
        };
        let next = next_equity_period(start, tf, market);
        let Some(next) = tz.timestamp_millis_opt(next).single() else {
            return i64::MAX;
        };
        let Some(mut day) = next.date_naive().pred_opt() else {
            return i64::MAX;
        };
        while !super::trading_day(market, day) {
            let Some(prev) = day.pred_opt() else {
                return i64::MAX;
            };
            day = prev;
        }
        return day
            .and_hms_opt(
                if market == Market::Cn {
                    15
                } else {
                    super::us_close_hour(day)
                },
                0,
                0,
            )
            .and_then(|t| tz.from_local_datetime(&t).earliest())
            .map_or(i64::MAX, |t| t.timestamp_millis());
    }
    let mut end = start.saturating_add(tf.duration_ms());
    let lunch = open + 120 * 60_000;
    if market == Market::Cn && start < lunch && end > lunch {
        end += 90 * 60_000;
    }
    end.min(session)
}

/// Advance a day-or-longer bucket in exchange-local calendar time across DST and month boundaries.
/// Input and output use UTC milliseconds. Returns `i64::MAX` on date conversion
/// failure. This advances a calendar boundary and may land on a holiday.
pub fn next_equity_period(start: i64, tf: Timeframe, market: Market) -> i64 {
    let tz = if market == Market::Cn {
        Shanghai
    } else {
        New_York
    };
    let Some(local) = tz.timestamp_millis_opt(start).single() else {
        return i64::MAX;
    };
    if let Some(days) = tf.calendar_days().filter(|n| *n > 1) {
        return DayCalendar::Cash(market)
            .period(local.date_naive(), days)
            .and_then(|p| {
                tz.from_local_datetime(&p.next.and_time(local.time()))
                    .earliest()
            })
            .map_or(i64::MAX, |dt| dt.timestamp_millis());
    }
    let wall = local.naive_local().and_utc().timestamp_millis();
    Utc.timestamp_millis_opt(next_bar_time(wall, tf))
        .single()
        .and_then(|dt| tz.from_local_datetime(&dt.naive_utc()).earliest())
        .map_or(i64::MAX, |dt| dt.timestamp_millis())
}
