//! Multi-day periods count eligible dates from the start of each exchange year.
use crate::model::Market;
use chrono::{Datelike, NaiveDate};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
/// Source of dates eligible for a multi-day bar.
pub enum DayCalendar {
    /// All UTC dates.
    Continuous,
    /// Session dates in the cash exchange's local timezone.
    Cash(Market),
    /// Trading dates from the US futures calendar.
    UsFutures,
}

/// First and last participating dates, plus the next opening date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DayPeriod {
    /// First eligible date in the period.
    pub first: NaiveDate,
    /// Last eligible date, inclusive.
    pub last: NaiveDate,
    /// First eligible date after the period.
    pub next: NaiveDate,
}

type Years = HashMap<(DayCalendar, i32), Arc<[NaiveDate]>>;

impl DayCalendar {
    fn dates(self, year: i32) -> Option<Arc<[NaiveDate]>> {
        static YEARS: OnceLock<Mutex<Years>> = OnceLock::new();
        let cache = YEARS.get_or_init(Default::default);
        if let Some(dates) = cache.lock().ok()?.get(&(self, year)).cloned() {
            return Some(dates);
        }
        let mut date = NaiveDate::from_ymd_opt(year, 1, 1)?;
        let end = NaiveDate::from_ymd_opt(year.checked_add(1)?, 1, 1)?;
        let mut dates = Vec::new();
        while date < end {
            let open = match self {
                Self::Continuous => true,
                Self::Cash(market) => super::trading_day(market, date),
                Self::UsFutures => super::futures_day(date),
            };
            if open {
                dates.push(date);
            }
            date = date.succ_opt()?;
        }
        let dates: Arc<[NaiveDate]> = dates.into();
        let mut cache = cache.lock().ok()?;
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert((self, year), dates.clone());
        Some(dates)
    }

    /// Find the period containing the most recent eligible date in this year,
    /// clamping earlier dates to the first available period. Zero days is invalid.
    pub fn period(self, date: NaiveDate, days: u32) -> Option<DayPeriod> {
        if days == 0 {
            return None;
        }
        let dates = self.dates(date.year())?;
        let index = dates.partition_point(|d| *d <= date).saturating_sub(1);
        let first = index / days as usize * days as usize;
        let end = first.saturating_add(days as usize).min(dates.len());
        Some(DayPeriod {
            first: *dates.get(first)?,
            last: *dates.get(end.checked_sub(1)?)?,
            next: if let Some(next) = dates.get(end) {
                *next
            } else {
                *self.dates(date.year().checked_add(1)?)?.first()?
            },
        })
    }

    /// Return the opening date a signed number of periods away.
    /// The final short period counts as one step in either direction.
    pub fn shift(self, date: NaiveDate, days: u32, steps: i32) -> Option<NaiveDate> {
        if days == 0 {
            return None;
        }
        let mut year = date.year();
        let mut dates = self.dates(year)?;
        let mut slot = (dates.partition_point(|d| *d <= date).saturating_sub(1) / days as usize)
            as i64
            + i64::from(steps);
        while slot < 0 {
            year = year.checked_sub(1)?;
            dates = self.dates(year)?;
            slot += (dates.len() as i64 + i64::from(days) - 1) / i64::from(days);
        }
        loop {
            let count = (dates.len() as i64 + i64::from(days) - 1) / i64::from(days);
            if slot < count {
                return dates.get(slot as usize * days as usize).copied();
            }
            slot -= count;
            year = year.checked_add(1)?;
            dates = self.dates(year)?;
        }
    }
}
