//! Session geometry for formula clocks. A calendar never certifies publication.
//! Intraday CN bars follow the adapter's traded-minute alignment across recesses.
//! [SHFE and INE trading hours](https://www.shfe.com.cn/services/calenderandholidays/tradinghours/)
use super::{buckets::DAY_MS, trading_day, FuturesHours};
use crate::model::{Market, SymbolId, Timeframe};
use chrono::{Datelike, NaiveDate, TimeZone, Timelike, Weekday};
use chrono_tz::{America::New_York, Asia::Shanghai};
const M: i64 = 60_000;
type Span = (i64, i64);
/// Template for grouping futures candles by exchange trading date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Schedule {
    /// New York wall-clock template selected by contract family.
    Us(FuturesHours),
    /// Shanghai wall-clock template with optional overnight trading.
    Cn {
        /// Use the financial futures daytime sessions instead of the commodity schedule.
        financial: bool,
        /// Use the bond schedule with a 15:15 local close.
        bonds: bool,
        /// Night close in minutes from the evening date’s midnight.
        /// Values above 1440 cross midnight. Zero disables the night session.
        night_end: i64,
    },
}
/// Scheduled boundaries in UTC milliseconds. Prices and actual publication
/// times must be supplied independently.
#[derive(Debug, Clone, Copy)]
pub struct Slot {
    /// Inclusive candle opening.
    pub open: i64,
    /// Exclusive candle end, possibly shortened by a session boundary.
    pub close: i64,
    /// Next opening within the same trading day, or the close when no later
    /// segment is scheduled. A daily candle also uses its close.
    pub next: i64,
    /// Trading-date label encoded at midnight UTC, distinct from the session open.
    pub trading_day: i64,
    /// End of the final scheduled segment of this trading date.
    pub day_close: i64,
}
fn utc_day(d: NaiveDate) -> Option<i64> {
    Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis())
}
impl Schedule {
    /// Infer a schedule for a recognized US or Chinese futures venue. Returns
    /// `None` for other symbols. Unlisted Chinese products have no night session.
    pub fn for_symbol(s: &SymbolId) -> Option<Self> {
        if s.is_us_futures() {
            return Some(Self::Us(FuturesHours::for_symbol(s)));
        }
        if !s.is_cn_futures() {
            return None;
        }
        let product = s
            .code
            .trim_start_matches(|c: char| !c.is_ascii_alphabetic())
            .split(|c: char| !c.is_ascii_alphabetic())
            .next()?;
        let financial = s.exchange == "CFFEX";
        let bonds = financial && matches!(product, "T" | "TS" | "TF" | "TL");
        let night_end = {
            match (s.exchange.as_str(), product) {
                ("SHFE", "AU" | "AG") | ("INE", "SC") => 1590,
                ("SHFE", "CU" | "AL" | "AO" | "ZN" | "PB" | "NI" | "SN" | "SS" | "AD")
                | ("INE", "BC") => 1500,
                ("SHFE", "RB" | "HC" | "BU" | "RU" | "FU" | "SP" | "BR")
                | ("INE", "NR" | "LU")
                | (
                    "DCE",
                    "A" | "B" | "M" | "Y" | "P" | "C" | "CS" | "I" | "J" | "JM" | "L" | "V" | "PP"
                    | "EG" | "EB" | "PG" | "RR" | "BZ",
                )
                | (
                    "CZCE",
                    "CF" | "SR" | "TA" | "OI" | "MA" | "FG" | "RM" | "ZC" | "CY" | "SA" | "PF"
                    | "PX" | "SH" | "PR",
                ) => 1380,
                _ => 0,
            }
        };
        Some(Self::Cn {
            financial,
            bonds,
            night_end,
        })
    }

    /// Resolve a UTC millisecond timestamp to a positive interval of at most one day.
    /// Intraday timestamps must lie in an open segment. Daily resolution uses the
    /// associated trading date and can span recesses. Unsupported times return `None`.
    pub fn slot(self, time: i64, tf: Timeframe) -> Option<Slot> {
        let width = tf.duration_ms();
        if width <= 0 || width > DAY_MS {
            return None;
        }
        let daily = width == DAY_MS;
        let (date, spans, day_open, day_close, night) = match self {
            Self::Us(hours) => {
                let stamp = New_York.timestamp_millis_opt(time).single()?;
                let mut date = stamp.date_naive();
                if stamp.hour() >= 18 {
                    date = date.succ_opt()?;
                }
                if !super::futures_day(date) {
                    return None;
                }
                let mut spans = [(0, 0); 4];
                let mut count = 0;
                for (open, end) in hours
                    .utc_windows(date.pred_opt()?)
                    .filter(|(o, _)| {
                        New_York
                            .timestamp_millis_opt(*o)
                            .single()
                            .is_some_and(|t| t.hour() >= 18)
                    })
                    .chain(hours.utc_windows(date).filter(|(o, _)| {
                        New_York
                            .timestamp_millis_opt(*o)
                            .single()
                            .is_some_and(|t| t.hour() < 18)
                    }))
                {
                    spans[count] = (open, end);
                    count += 1;
                }
                (
                    date,
                    spans,
                    spans[0].0,
                    spans[count.checked_sub(1)?].1,
                    false,
                )
            }
            Self::Cn {
                financial,
                bonds,
                night_end,
            } => {
                let stamp = Shanghai.timestamp_millis_opt(time).single()?;
                let date = stamp.date_naive();
                let hour = stamp.hour();
                let night = !(6..18).contains(&hour);
                let (date, prior) = if night
                    && (!daily
                        || hour >= 18
                        || (hour < 3 && hours_after_midnight(&stamp, night_end)))
                {
                    let prev = if hour < 6 { date.pred_opt()? } else { date };
                    (
                        prev.checked_add_days(chrono::Days::new(
                            if prev.weekday() == Weekday::Fri { 3 } else { 1 },
                        ))?,
                        prev,
                    )
                } else {
                    (
                        date,
                        date.checked_sub_days(chrono::Days::new(
                            if date.weekday() == Weekday::Mon { 3 } else { 1 },
                        ))?,
                    )
                };
                if !trading_day(Market::Cn, date) {
                    return None;
                }
                let d = utc_day(date)? - 480 * M;
                let mut spans = [(0, 0); 4];
                let day: &[Span] = if bonds {
                    &[(570, 690), (780, 915)]
                } else if financial {
                    &[(570, 690), (780, 900)]
                } else {
                    &[(540, 615), (630, 690), (810, 900)]
                };
                let has_night = night_end > 0 && trading_day(Market::Cn, prior);
                if has_night {
                    let base = utc_day(prior)? - 480 * M;
                    spans[0] = (base + 1260 * M, base + night_end * M);
                }
                for (out, &(a, b)) in spans[1..].iter_mut().zip(day) {
                    *out = (d + a * M, d + b * M)
                }
                (
                    date,
                    spans,
                    if has_night { spans[0].0 } else { spans[1].0 },
                    d + day.last()?.1 * M,
                    night,
                )
            }
        };
        let trading_day = utc_day(date)?;
        if daily {
            return Some(Slot {
                open: day_open,
                close: day_close,
                next: day_close,
                trading_day,
                day_close,
            });
        }
        let i = spans.iter().position(|&(a, b)| a <= time && time < b)?;
        let (a, b) = spans[i];
        let (open, close) = if matches!(self, Self::Cn { .. }) && !night && width > 15 * M {
            let elapsed = spans[1..i].iter().map(|(s, e)| e - s).sum::<i64>() + time - a;
            let pos = elapsed / width * width;
            let at = |mut offset: i64, end: bool| {
                for &(l, r) in &spans[1..] {
                    if offset < r - l || end && offset == r - l {
                        return l + offset;
                    }
                    offset -= r - l;
                }
                day_close
            };
            (at(pos, false), at(pos + width, true))
        } else {
            let o = a + (time - a) / width * width;
            (o, (o + width).min(b))
        };
        let next = spans
            .iter()
            .find(|&&(l, r)| r > l && l >= close)
            .filter(|_| spans.iter().any(|&(_, r)| r == close))
            .map_or(close, |&(l, _)| l);
        Some(Slot {
            open,
            close,
            next,
            trading_day,
            day_close,
        })
    }
}
fn hours_after_midnight(stamp: &chrono::DateTime<chrono_tz::Tz>, end: i64) -> bool {
    i64::from(stamp.hour() * 60 + stamp.minute()) + 1440 < end
}
