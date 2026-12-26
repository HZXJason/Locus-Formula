//! Cash-equity dates in exchange local time. Unlisted weekdays still
//! require provider evidence to skip. Future calendar estimates are marked below.
pub mod buckets;
/// Exchange-year boundaries for multi-day candles.
pub mod day_periods;
pub mod futures;
pub(crate) mod offsets;

use crate::model::Market;
use chrono::{Datelike, NaiveDate};

/// Test an exchange-local date against the built-in cash-market schedule.
///
/// Crypto is continuous. Chinese holiday tables cover 2022–2027 (2027 provisional),
/// US tables cover 2024–2027. US dates from 1971 through 2023 and after 2027
/// use recurring rules with selected historical closures. Outside these ranges
/// only weekends are excluded. Check the actual venue calendar before use.
pub fn trading_day(market: Market, date: NaiveDate) -> bool {
    if market == Market::Crypto {
        return true;
    }
    if date.weekday().number_from_monday() > 5 {
        return false;
    }
    let md = date.month() * 100 + date.day();
    !match (market, date.year()) {
        // SSE/SZSE holiday notices. Weekend make-up working days stay closed.
        (Market::Cn, 2022) => {
            matches!(md, 101..=103 | 131..=206 | 403..=405 | 430..=504 | 603..=605 | 910..=912 | 1001..=1007)
        }
        (Market::Cn, 2023) => {
            matches!(md, 102 | 121..=127 | 405 | 429..=503 | 622..=624 | 929..=1006)
        }
        (Market::Cn, 2024) => {
            matches!(md, 101 | 209..=217 | 404..=406 | 501..=505 | 610 | 915..=917 | 1001..=1007)
        }
        (Market::Cn, 2025) => {
            matches!(md, 101 | 128..=204 | 404..=406 | 501..=505 | 531..=602 | 1001..=1008)
        }
        (Market::Cn, 2026) => {
            matches!(md, 101..=103 | 215..=223 | 404..=406 | 501..=505 | 619..=621 | 925..=927 | 1001..=1007)
        }
        // Provisional pending SSE/SZSE notices. State Council 2026 no. 10,
        // https://www.gov.cn/zhengce/content/202611/content_7085101.htm
        // Saturday and Sunday make-up workdays remain exchange holidays.
        (Market::Cn, 2027) => {
            matches!(md, 101..=103 | 205..=213 | 403..=405 | 501..=505 | 609 | 915 | 1001..=1007)
        }
        // NYSE cash calendar, including the 2025 national day of mourning.
        (Market::Us, 2024) => matches!(
            md,
            101 | 115 | 219 | 329 | 527 | 619 | 704 | 902 | 1128 | 1225
        ),
        (Market::Us, 2025) => matches!(
            md,
            101 | 109 | 120 | 217 | 418 | 526 | 619 | 704 | 901 | 1127 | 1225
        ),
        (Market::Us, 2026) => matches!(
            md,
            101 | 119 | 216 | 403 | 525 | 619 | 703 | 907 | 1126 | 1225
        ),
        (Market::Us, 2027) => matches!(
            md,
            101 | 118 | 215 | 326 | 531 | 618 | 705 | 906 | 1125 | 1224
        ),
        // NYSE holiday history and special closings. The Monday observance
        // rules for Washington's Birthday and Memorial Day began in 1971.
        // https://www.ltadvisors.net/Info/research/closings.pdf
        // https://ir.theice.com/press/news-details/2021/NYSE-Group-Announces-2022-2023-and-2024-Holiday-and-Early-Closings-Calendar/default.aspx
        (Market::Us, year @ (1971..=2023 | 2028..)) => {
            let weekday = date.weekday();
            use chrono::Weekday::{Mon, Thu};
            observed(date, 101)
                || (year >= 2022 && observed(date, 619))
                || observed(date, 704)
                || observed(date, 1225)
                || good_friday(date)
                || (weekday == Mon && year >= 1998 && (115..=121).contains(&md))
                || (weekday == Mon && matches!(md, 215..=221 | 525..=531 | 901..=907))
                || (weekday == Thu && (1122..=1128).contains(&md))
                || matches!(
                    (year, md),
                    (1972, 1107 | 1228)
                        | (1973, 125)
                        | (1976, 1102)
                        | (1977, 714)
                        | (1980, 1104)
                        | (1985, 927)
                        | (1994, 427)
                        | (2001, 911..=914)
                        | (2004, 611)
                        | (2007, 102)
                        | (2012, 1029 | 1030)
                        | (2018, 1205)
                )
        }
        _ => false,
    }
}

// A Saturday New Year's Day does not close the preceding fiscal year.
fn observed(date: NaiveDate, holiday: u32) -> bool {
    let md = date.month() * 100 + date.day();
    md == holiday
        || (date.weekday() == chrono::Weekday::Mon && md == holiday + 1)
        || (holiday != 101 && date.weekday() == chrono::Weekday::Fri && md + 1 == holiday)
}

fn good_friday(date: NaiveDate) -> bool {
    if !matches!(date.month(), 3 | 4) || date.weekday() != chrono::Weekday::Fri {
        return false;
    }
    // Gregorian computus (Meeus/Jones/Butcher).
    let year = date.year();
    let (a, b, c) = (year % 19, year / 100, year % 100);
    let g = (b - (b + 8) / 25 + 1) / 3;
    let h = (19 * a + b - b / 4 - g + 15) % 30;
    let l = (32 + 2 * (b % 4) + 2 * (c / 4) - h - c % 4) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let n = h + l - 7 * m + 114;
    NaiveDate::from_ymd_opt(year, (n / 31) as u32, (n % 31 + 1) as u32)
        .and_then(|easter| easter.checked_sub_days(chrono::Days::new(2)))
        == Some(date)
}

/// Check the US futures template for observed New Year’s Day, Christmas
/// or Good Friday. This intentionally narrow set excludes partial closures.
pub fn futures_holiday(date: NaiveDate) -> bool {
    observed(date, 101) || observed(date, 1225) || good_friday(date)
}

/// Return true for a weekday outside the template’s [futures_holiday] dates.
pub fn futures_day(date: NaiveDate) -> bool {
    date.weekday().number_from_monday() <= 5 && !futures_holiday(date)
}

/// US futures session templates expressed in New York wall-clock time.
/// Exceptional sessions and contract-specific notices remain host inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FuturesHours {
    /// Default template, with the evening segment starting at 18:00.
    Globex,
    /// Grain schedule with a morning recess and a 20:00 evening open.
    Grain,
    /// ICE template with an 18:00 Sunday open and 20:00 weekday open.
    IceDollar,
    /// Cotton session with a 21:00 evening open and 14:20 daytime close.
    IceCotton,
    /// Day-only interval given by inclusive start and exclusive end in minutes after midnight.
    IceDay(i64, i64),
}

impl FuturesHours {
    /// Choose a template by venue and contract root. The fallback is [Self::Globex].
    /// The caller must establish that the symbol denotes US futures.
    pub fn for_symbol(symbol: &crate::model::SymbolId) -> Self {
        let venue = symbol.exchange.as_str();
        let code = symbol.code.as_str();
        let root = if let Some(root) = code.strip_suffix("=F") {
            root
        } else {
            // Strip a valid delivery month and 1, 2 or 4 year digits
            // together. Taking leading letters would make ZCK26 into ZCK.
            let prefix = code.trim_end_matches(|c: char| c.is_ascii_digit());
            match (code.len() - prefix.len(), prefix.chars().last()) {
                (1 | 2 | 4, Some(month)) if "FGHJKMNQUVXZ".contains(month) => {
                    &prefix[..prefix.len() - 1]
                }
                _ => code,
            }
        };
        match (venue, root) {
            ("CBOT", "ZC" | "ZW" | "ZS" | "ZM" | "ZL" | "ZO" | "ZR") => Self::Grain,
            ("ICE", "SB") => Self::IceDay(210, 780), // Sugar No. 11
            ("ICE", "KC") => Self::IceDay(255, 810), // Coffee C
            ("ICE", "CC") => Self::IceDay(285, 810), // Cocoa
            ("ICE", "CT") => Self::IceCotton,
            ("ICE", _) => Self::IceDollar,
            _ => Self::Globex,
        }
    }

    /// Current aggregation segment and its exclusive close (UTC milliseconds).
    pub fn window(self, time: i64) -> Option<(i64, i64)> {
        use chrono::TimeZone;
        use chrono_tz::America::New_York;
        let date = New_York.timestamp_millis_opt(time).single()?.date_naive();
        self.utc_windows(date)
            .find(|&(open, end)| open <= time && time < end)
    }

    /// Find the first segment opening strictly after the given UTC millisecond instant.
    /// Return UTC milliseconds, or `None` when the date is invalid or the eight-date scan fails.
    pub fn next_open(self, time: i64) -> Option<i64> {
        use chrono::TimeZone;
        use chrono_tz::America::New_York;
        let mut date = New_York.timestamp_millis_opt(time).single()?.date_naive();
        for _ in 0..8 {
            if let Some((open, _)) = self.utc_windows(date).find(|&(open, _)| open > time) {
                return Some(open);
            }
            date = date.succ_opt()?;
        }
        None
    }

    fn utc_windows(self, date: NaiveDate) -> impl Iterator<Item = (i64, i64)> {
        use chrono::TimeZone;
        use chrono_tz::America::New_York;
        self.windows(date).into_iter().filter_map(move |(a, b)| {
            if a >= b {
                return None;
            }
            let wall = date.and_hms_opt(0, 0, 0)?;
            let at = |m| {
                New_York
                    .from_local_datetime(&wall.checked_add_signed(chrono::Duration::minutes(m))?)
                    .earliest()
                    .map(|dt| dt.timestamp_millis())
            };
            Some((at(a)?, at(b)?))
        })
    }

    // Eastern wall minutes. Midnight, maintenance and grain recesses
    // restart intraday buckets. The evening belongs to tomorrow's trade date.
    /// Return up to three half-open intervals on this New York calendar date,
    /// in minutes after midnight. Ignore `(0, 0)` entries. The evening interval
    /// belongs to the following trade date and can end at minute 1440.
    pub fn windows(self, date: NaiveDate) -> [(i64, i64); 3] {
        let mut periods = [(0, 0); 3];
        if futures_day(date) {
            match self {
                Self::IceDay(start, end) => periods[0] = (start, end),
                Self::IceCotton => periods[0] = (0, 860),
                Self::Grain => {
                    periods[0] = (0, 525);
                    periods[1] = (570, 860);
                }
                _ => periods[0] = (0, 1020),
            }
        }
        if date.succ_opt().is_some_and(futures_day) {
            let open = match self {
                Self::IceDay(..) => return periods,
                Self::IceCotton => 1260,
                Self::Grain => 1200,
                Self::IceDollar if date.weekday() != chrono::Weekday::Sun => 1200,
                _ => 1080,
            };
            periods[2] = (open, 1440);
        }
        periods
    }
}

/// Local regular close. An explicit session supplied by the exchange takes precedence.
/// Returns an hour in New York time, normally 16 or 13 for a modeled short day.
/// Check [trading_day] separately before using the result.
pub fn us_close_hour(date: NaiveDate) -> u32 {
    match (date.year(), date.month() * 100 + date.day()) {
        (2024, 703 | 1129 | 1224)
        | (2025, 703 | 1128 | 1224)
        | (2026, 1127 | 1224)
        | (2027, 1126) => 13,
        (2021..=2023 | 2028.., md)
            if trading_day(Market::Us, date)
                && (matches!(md, 703 | 1224)
                    || date.weekday() == chrono::Weekday::Fri && (1123..=1129).contains(&md)) =>
        {
            13
        }
        _ => 16,
    }
}
