//! Time-based session strings are independent of exchange closures. The
//! day mask names the trading date, which can follow an overnight open.
pub(super) mod flags;
use super::boundaries::Edge;
use crate::calendar::buckets::{bucket_start, next_bar_time, DAY_MS};
use crate::model::{Market, Timeframe};
use chrono::{Datelike, FixedOffset, NaiveDate, TimeZone, Timelike};
use chrono_tz::Tz;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Zone {
    Named(Tz),
    Offset(FixedOffset),
}

pub(super) fn exchange(market: Market) -> Tz {
    match market {
        Market::Us => chrono_tz::America::New_York,
        Market::Cn => chrono_tz::Asia::Shanghai,
        Market::Crypto => chrono_tz::Etc::UTC,
    }
}

fn digits(s: &str) -> Option<u16> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

impl Zone {
    pub fn parse(text: &str) -> Option<Self> {
        if let Ok(tz) = text.parse::<Tz>() {
            return Some(Self::Named(tz));
        }
        let offset = text
            .strip_prefix("UTC")
            .or_else(|| text.strip_prefix("GMT"))?;
        let (sign, rest) = if let Some(rest) = offset.strip_prefix('-') {
            (-1, rest)
        } else {
            (1, offset.strip_prefix('+')?)
        };
        if !rest.is_ascii() {
            return None;
        }
        let (hour, min) = match rest.split_once(':') {
            Some((h, m)) if h.len() <= 2 && m.len() == 2 => (digits(h)?, digits(m)?),
            None if rest.len() <= 2 => (digits(rest)?, 0),
            None if rest.len() == 4 => (digits(&rest[..2])?, digits(&rest[2..])?),
            _ => return None,
        };
        if min >= 60 || hour > 14 {
            return None;
        }
        let minutes = sign * i32::from(hour * 60 + min);
        if !(-12 * 60..=14 * 60).contains(&minutes) {
            return None;
        }
        Some(Self::Offset(FixedOffset::east_opt(minutes * 60)?))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Hours {
    start: u16,
    end: u16,
    days: u8,
}

fn hhmm(s: &str) -> Option<u16> {
    if s.len() != 4 || !s.is_ascii() {
        return None;
    }
    let (h, m) = (digits(&s[..2])?, digits(&s[2..])?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl Hours {
    // A dynamic string may come from an input, a target or an expression.
    // Parse it without growing a dictionary or allocating a vector per tick.
    pub fn parse(text: &str, mut visit: impl FnMut(Self)) -> Option<()> {
        let (times, days) = text.split_once(':').unwrap_or((text, "1234567"));
        if days.is_empty() {
            return None;
        }
        let mut mask = 0;
        for day in days.bytes() {
            if !(b'1'..=b'7').contains(&day) {
                return None;
            }
            mask |= 1 << (day - b'1');
        }
        let times = if times == "24x7" { "0000-0000" } else { times };
        for pair in times.split(',') {
            let (a, b) = pair.split_once('-')?;
            visit(Self {
                start: hhmm(a)?,
                end: hhmm(b)?,
                days: mask,
            });
        }
        Some(())
    }

    pub fn at(self, zone: Zone, tf: Timeframe, time: i64, edge: Edge) -> Option<i64> {
        match zone {
            Zone::Named(tz) => self.in_zone(tz, tf, time, edge),
            Zone::Offset(tz) => self.in_zone(tz, tf, time, edge),
        }
    }

    fn includes(self, day: NaiveDate) -> bool {
        self.days & (1 << day.weekday().num_days_from_sunday()) != 0
    }

    fn in_zone<T: TimeZone>(self, tz: T, tf: Timeframe, time: i64, edge: Edge) -> Option<i64> {
        let stamp = tz.timestamp_millis_opt(time).single()?;
        let minute = (stamp.hour() * 60 + stamp.minute()) as u16;
        let overnight = self.start >= self.end && self.start != 0;
        if self.start < self.end {
            if minute < self.start || minute >= self.end {
                return None;
            }
        } else if minute >= self.end && minute < self.start {
            return None;
        }
        let mut day = stamp.date_naive();
        if overnight && minute >= self.start {
            day = day.succ_opt()?;
        }
        if !self.includes(day) {
            return None;
        }
        let mut first = day;
        let mut last = day;
        // Align civil dates before converting the endpoints back to UTC.
        // An elapsed UTC day can have a different length across a DST change.
        if tf.duration_ms() > DAY_MS {
            let midnight = day.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
            let anchor = bucket_start(midnight, tf);
            first = chrono::DateTime::from_timestamp_millis(anchor)?.date_naive();
            last = chrono::DateTime::from_timestamp_millis(next_bar_time(anchor, tf))?
                .date_naive()
                .pred_opt()?;
            while !self.includes(first) {
                first = first.succ_opt()?;
            }
            while !self.includes(last) {
                last = last.pred_opt()?;
            }
        }
        if overnight {
            first = first.pred_opt()?;
        }
        if self.start == 0 && self.end == 0 {
            last = last.succ_opt()?;
        }
        let wall = |d: NaiveDate, minute: u16| {
            d.and_hms_opt(u32::from(minute / 60), u32::from(minute % 60), 0)
        };
        let start = tz
            .from_local_datetime(&wall(first, self.start)?)
            .earliest()?
            .timestamp_millis();
        let end = tz
            .from_local_datetime(&wall(last, self.end)?)
            .latest()?
            .timestamp_millis();
        if time < start || time >= end {
            return None;
        }
        let width = tf.duration_ms();
        let (a, b) = if width < DAY_MS {
            let a = start + (time - start).div_euclid(width) * width;
            (a, (a + width).min(end))
        } else {
            (start, end)
        };
        Some(if edge == Edge::Open { a } else { b })
    }
}
