//! Project bar openings from a schedule. Historical caller offsets use
//! observed timestamps in the formula runtime. This module never sees prices.
use super::{
    buckets::{bucket_start, next_bar_time, DAY_MS},
    day_periods::DayCalendar,
    trading_day, us_close_hour,
};
use crate::model::{CustomTimeframeUnit, Market, SessionKind, Timeframe};
use chrono::{Months, NaiveDate, TimeZone, Utc};

const MIN: i64 = 60_000;

fn shift(start: i64, tf: Timeframe, steps: i32) -> Option<i64> {
    if let Some(days) = tf.calendar_days().filter(|n| *n > 1) {
        let date = Utc.timestamp_millis_opt(start).single()?.date_naive();
        return Some(
            DayCalendar::Continuous
                .shift(date, days, steps)?
                .and_hms_opt(0, 0, 0)?
                .and_utc()
                .timestamp_millis(),
        );
    }
    let width = tf.duration_ms();
    if (1..DAY_MS).contains(&width) {
        let per_day = (DAY_MS + width - 1) / width;
        let index = (start.rem_euclid(DAY_MS) / width).checked_add(i64::from(steps))?;
        let day = start
            .div_euclid(DAY_MS)
            .checked_add(index.div_euclid(per_day))?;
        return day
            .checked_mul(DAY_MS)?
            .checked_add(index.rem_euclid(per_day) * width);
    }
    let n = match tf {
        Timeframe::Mo1 => 1,
        Timeframe::Custom(n, CustomTimeframeUnit::Month) => n,
        _ => return start.checked_add(i64::from(steps).checked_mul(tf.duration_ms())?),
    };
    let months = Months::new(steps.unsigned_abs().checked_mul(n)?);
    let date = Utc.timestamp_millis_opt(start).single()?;
    Some(
        if steps < 0 {
            date.checked_sub_months(months)?
        } else {
            date.checked_add_months(months)?
        }
        .timestamp_millis(),
    )
}

fn adjacent(market: Market, mut date: NaiveDate, forward: bool) -> Option<NaiveDate> {
    loop {
        date = if forward {
            date.succ_opt()?
        } else {
            date.pred_opt()?
        };
        if trading_day(market, date) {
            return Some(date);
        }
    }
}

fn grouped_date(market: Market, date: NaiveDate, tf: Timeframe, steps: i32) -> Option<NaiveDate> {
    if let Some(days) = tf.calendar_days().filter(|n| *n > 1) {
        return DayCalendar::Cash(market).shift(date, days, steps);
    }
    let midnight = date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
    let mut anchor = bucket_start(midnight, tf);
    let mut pending = steps.unsigned_abs();
    while pending > 0 {
        anchor = shift(anchor, tf, steps.signum())?;
        let mut first = Utc.timestamp_millis_opt(anchor).single()?.date_naive();
        if !trading_day(market, first) {
            first = adjacent(market, first, true)?;
        }
        if first.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis() < next_bar_time(anchor, tf) {
            pending -= 1;
            if pending == 0 {
                return Some(first);
            }
        }
    }
    None
}

fn count(market: Market, date: NaiveDate, width: i64) -> i64 {
    let minutes = if market == Market::Cn {
        240
    } else {
        i64::from(us_close_hour(date)) * 60 - 570
    };
    (minutes * MIN + width - 1) / width
}

pub(crate) fn project(market: Market, tf: Timeframe, time: i64, back: i32) -> Option<i64> {
    let steps = -back;
    let width = tf.duration_ms();
    if width <= 0 || steps == 0 {
        return None;
    }
    if market == Market::Crypto {
        return shift(bucket_start(time, tf), tf, steps);
    }
    let tz = if market == Market::Cn {
        chrono_tz::Asia::Shanghai
    } else {
        chrono_tz::America::New_York
    };
    let mut date = tz.timestamp_millis_opt(time).single()?.date_naive();
    let open = |date: NaiveDate| {
        Some(
            tz.from_local_datetime(&date.and_hms_opt(9, 30, 0)?)
                .earliest()?
                .timestamp_millis(),
        )
    };
    if width > DAY_MS {
        return open(grouped_date(market, date, tf, steps)?);
    }
    if crate::classify_session(market, time) != SessionKind::Regular {
        return None;
    }
    let mut elapsed = time - open(date)?;
    if market == Market::Cn && elapsed >= 210 * MIN {
        elapsed -= 90 * MIN;
    }
    // Jump by traded days, so 5000 minute bars do not require visiting
    // every minute. Partial final candles each count as one real interval.
    let mut index = elapsed.div_euclid(width) + i64::from(steps);
    while index < 0 {
        date = adjacent(market, date, false)?;
        index += count(market, date, width);
    }
    loop {
        let n = count(market, date, width);
        if index < n {
            break;
        }
        index -= n;
        date = adjacent(market, date, true)?;
    }
    let mut offset = index * width;
    if market == Market::Cn && offset >= 120 * MIN {
        offset += 90 * MIN;
    }
    open(date)?.checked_add(offset)
}
