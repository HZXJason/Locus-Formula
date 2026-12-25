//! Causal, immutable event data supplied by the chart host.
//!
//! Economic releases, statements and corporate actions are not candles. Each
//! datum carries its own effective date and first observable receipt, including
//! for corrections. A new host snapshot never rewrites an old compiled kernel.

use super::{parser::IrOp, CompiledFormula, FormulaError};
use crate::memory::Reservation;
use crate::model::{SessionKind, SymbolId, Timeframe};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

/// Maximum number of distinct event fields accepted in one chart snapshot.
pub const MAX_FEEDS: usize = 64;
/// Maximum input observations in a single series, counting each revision.
pub const MAX_OBSERVATIONS: usize = 100_000;
/// Maximum number of fixed calendar intervals in one feed book.
pub const MAX_CHART_BARS: usize = 1_000_000;
fn error(message: impl Into<String>) -> FormulaError {
    FormulaError::new(message, 1, 1)
}
fn reserve(bytes: usize) -> Result<Reservation, FormulaError> {
    Reservation::new(bytes).map_err(|_| error("Event feed exceeds the chart memory budget"))
}
fn checked(text: &str) -> bool {
    !text.is_empty()
        && text.trim() == text
        && text.len() <= 256
        && !text.chars().any(char::is_control)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Non-candle observations resolved by a host without invoking an external service here.
pub enum FeedKind {
    /// Cash or stock dividend field for an instrument.
    Dividends,
    /// Corporate split field for an instrument.
    Splits,
    /// Earnings release field for an instrument.
    Earnings,
    /// Financial statement field indexed by reporting period.
    Financial {
        /// Reporting cadence or period code matched exactly against the request.
        period: String,
    },
    /// Economic release identified by country and field.
    Economic,
    /// Named host dataset supplied through a seed request.
    Seed {
        /// Dataset identifier resolved within the host snapshot.
        source: String,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Exact identity of a requested event field before selecting its publication window.
pub struct FeedKey {
    /// Event family and any family-specific qualifiers.
    pub kind: FeedKind,
    /// Country code for economic data. Empty only in an unbound current-symbol request.
    pub symbol: String,
    /// Requested measurement within the event family.
    pub field: String,
    /// An explicit currency requires an exact host match. No guessed exchange rate.
    pub currency: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// A field dependency with its gap and missing-symbol behavior.
pub struct FeedRequest {
    /// Lookup key, possibly referring to the current chart symbol.
    pub key: FeedKey,
    /// Require a fresh publication in the current interval instead of carrying an earlier value.
    pub gaps: bool,
    /// Permit an undeclared field to yield a missing value in a bound feed book.
    pub ignore_invalid_symbol: bool,
}
impl FeedRequest {
    /// Substitute the chart symbol only when the request left its symbol empty.
    pub fn for_symbol(&self, symbol: &SymbolId) -> FeedKey {
        let mut key = self.key.clone();
        if key.symbol.is_empty() {
            key.symbol = symbol.to_string();
        }
        key
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Availability declared by the host. Denied and uncovered fields contain no observations.
pub enum Access {
    /// The host permits access to the supplied data.
    Granted,
    /// The host reports insufficient access rights.
    Denied,
    /// The host has no coverage for this field.
    NoCoverage,
}
#[derive(Debug, Clone, PartialEq, Eq)]
/// Provenance and availability contract for a frozen event series.
pub struct Descriptor {
    /// Resolved field identity, including symbol and optional currency.
    pub key: FeedKey,
    /// Host-provided source identifier for this data snapshot.
    pub provider: String,
    /// Unit used by the numeric observations.
    pub unit: String,
    /// Host-defined snapshot or dataset revision identifier.
    pub version: String,
    /// Access state for the field across this snapshot.
    pub access: Access,
    /// Inclusive interval of supported observation times, not fiscal dates.
    pub coverage_ms: (i64, i64),
}
#[derive(Debug, Clone, Copy, PartialEq)]
/// One finite value and its effective and receipt clocks, both in UTC epoch milliseconds.
pub struct Observation {
    /// Time at which this measurement takes effect.
    pub effective_ms: i64,
    /// First receipt of *this* revision, never the initial publication date of a different version.
    pub available_ms: i64,
    /// Strictly increasing revision number for observations with the same effective time.
    pub revision: u32,
    /// Finite measurement in the units declared by [Descriptor::unit].
    pub value: f64,
}
impl Observation {
    /// Earliest admissible UTC millisecond, the later of effect and receipt.
    pub fn visible_ms(&self) -> i64 {
        self.effective_ms.max(self.available_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Why a point-in-time read returned a value or a gap.
pub enum Status {
    /// A new value became observable inside this publication window.
    Published,
    /// A previously observable value was carried across a window without news.
    Carried,
    /// The cutoff precedes the opening or the first visible observation.
    Pending,
    /// The caller requires a fresh value and only an older one is available.
    Gap,
    /// The field exists but the host denied access.
    Denied,
    /// The field is absent or the cutoff is outside declared coverage.
    NoCoverage,
    /// No calendar interval or tail-clock entry matches this opening.
    UnknownBar,
}
#[derive(Debug, Clone, Copy, PartialEq)]
/// Point-in-time lookup result with explicit availability information.
pub struct Sample {
    /// Publication status or reason the value is missing.
    pub status: Status,
    /// Visible revision, present for published and carried samples.
    pub observation: Option<Observation>,
}
impl Sample {
    /// Extract just the numeric measurement, preserving missing values as `None`.
    pub fn value(self) -> Option<f64> {
        self.observation.map(|v| v.value)
    }
    fn missing(status: Status) -> Self {
        Self {
            status,
            observation: None,
        }
    }
}

#[derive(Debug)]
/// Validated history of one field, ordered by when its revisions first became visible.
pub struct Series {
    descriptor: Descriptor,
    changes: Box<[Observation]>,
    _memory: Reservation,
}
impl Series {
    /// Validate metadata, finite values and revision order, then index by visibility time.
    /// A late restatement of an older period cannot replace a newer effective period.
    pub fn new(descriptor: Descriptor, mut events: Vec<Observation>) -> Result<Self, FormulaError> {
        let key = &descriptor.key;
        if ![
            &descriptor.provider,
            &descriptor.unit,
            &descriptor.version,
            &key.symbol,
            &key.field,
        ]
        .iter()
        .all(|s| checked(s))
            || descriptor.coverage_ms.0 > descriptor.coverage_ms.1
            || key.currency.as_ref().is_some_and(|c| !checked(c))
            || matches!(&key.kind,FeedKind::Seed{source} if !checked(source))
            || matches!(&key.kind,FeedKind::Financial{period} if !checked(period))
        {
            return Err(error("Invalid event metadata, unit, version or coverage"));
        }
        if events.len() > MAX_OBSERVATIONS {
            return Err(error("Too many observations in one event feed"));
        }
        if descriptor.access != Access::Granted && !events.is_empty() {
            return Err(error("Inaccessible feeds cannot include observations"));
        }
        let memory = reserve(4096 + events.len() * std::mem::size_of::<Observation>())?;
        // Validate revisions per effective period before sorting by publication time.
        events.sort_unstable_by_key(|e| (e.effective_ms, e.available_ms, e.revision));
        if events.iter().any(|e| !e.value.is_finite())
            || events.windows(2).any(|w| {
                w[0].effective_ms == w[1].effective_ms
                    && (w[0].revision >= w[1].revision || w[0].available_ms >= w[1].available_ms)
            })
        {
            return Err(error(
                "Non-finite value or inconsistent event revision history",
            ));
        }
        events.sort_unstable_by_key(|e| (e.visible_ms(), e.effective_ms, e.available_ms));
        // A restatement of a superseded period must not displace a newer period.
        let mut newest = i64::MIN;
        events.retain(|e| {
            if e.effective_ms < newest {
                return false;
            }
            newest = e.effective_ms;
            true
        });
        Ok(Self {
            descriptor,
            changes: events.into_boxed_slice(),
            _memory: memory,
        })
    }
    /// Read provenance, unit and coverage without revealing observations.
    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    fn sample(&self, from: i64, at: i64, gaps: bool) -> Sample {
        let d = &self.descriptor;
        if d.access == Access::Denied {
            return Sample::missing(Status::Denied);
        }
        if d.access == Access::NoCoverage || at < d.coverage_ms.0 || at > d.coverage_ms.1 {
            return Sample::missing(Status::NoCoverage);
        }
        let index = self.changes.partition_point(|e| e.visible_ms() <= at);
        if index == 0 {
            return Sample::missing(Status::Pending);
        }
        let event = self.changes[index - 1];
        let fresh = event.visible_ms() >= from;
        if gaps && !fresh {
            return Sample::missing(Status::Gap);
        }
        Sample {
            status: if fresh {
                Status::Published
            } else {
                Status::Carried
            },
            observation: Some(event),
        }
    }
}

/// Chart boundaries are exchange-calendar facts, including shortened sessions.
/// The close of the preceding candle is exclusive for the next publication window.
#[derive(Debug, Clone, Copy)]
pub struct Interval {
    /// Exact chart opening in UTC epoch milliseconds.
    pub open_ms: i64,
    /// Scheduled chart close in UTC epoch milliseconds, inclusive for publication visibility.
    pub close_ms: i64,
}
struct TailClock(Arc<dyn Fn(i64) -> Option<i64> + Send + Sync>);
impl std::fmt::Debug for TailClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TailClock")
    }
}

#[derive(Debug)]
/// An immutable set of host event series and the chart boundaries used to sample them.
pub struct FeedBook {
    tail: Option<TailClock>,
    symbol: SymbolId,
    timeframe: Timeframe,
    session: Option<SessionKind>,
    calendar: Box<[Interval]>,
    previous_close_ms: Option<i64>,
    fields: BTreeMap<FeedKey, Series>,
    _memory: Reservation,
}
impl FeedBook {
    /// Bind distinct fields to one symbol, interval and session with a nonempty,
    /// chronological calendar. Intervals may touch but must never overlap.
    pub fn new(
        symbol: SymbolId,
        timeframe: Timeframe,
        session: Option<SessionKind>,
        calendar: Vec<Interval>,
        fields: Vec<Series>,
    ) -> Result<Self, FormulaError> {
        if calendar.is_empty()
            || calendar.len() > MAX_CHART_BARS
            || calendar.iter().any(|i| i.close_ms <= i.open_ms)
            || calendar.windows(2).any(|w| w[0].close_ms > w[1].open_ms)
        {
            return Err(error(
                "Invalid, overlapping or oversized event chart calendar",
            ));
        }
        if fields.len() > MAX_FEEDS {
            return Err(error("Too many event feed fields"));
        }
        let memory =
            reserve(1024 + fields.len() * 2048 + calendar.len() * std::mem::size_of::<Interval>())?;
        let mut map = BTreeMap::new();
        for series in fields {
            if map.insert(series.descriptor.key.clone(), series).is_some() {
                return Err(error("Duplicate field in host event snapshot"));
            }
        }
        Ok(Self {
            symbol,
            timeframe,
            session,
            calendar: calendar.into_boxed_slice(),
            tail: None,
            previous_close_ms: None,
            fields: map,
            _memory: memory,
        })
    }
    /// Supply the actual previous exchange close for a cropped calendar.
    /// Without this context the first window starts at its opening, inclusive.
    pub fn with_previous_close(mut self, close_ms: i64) -> Result<Self, FormulaError> {
        if close_ms > self.calendar[0].open_ms {
            return Err(error(
                "Previous close must not follow the first chart opening",
            ));
        }
        self.previous_close_ms = Some(close_ms);
        Ok(self)
    }

    /// A host-provided exchange calendar can extend an immutable snapshot
    /// past its last bar. Interior gaps and replay before the snapshot stay unknown.
    pub fn with_tail_clock(
        mut self,
        close: impl Fn(i64) -> Option<i64> + Send + Sync + 'static,
    ) -> Self {
        self.tail = Some(TailClock(Arc::new(close)));
        self
    }

    /// Find the exact field metadata after resolving any implicit chart symbol.
    pub fn descriptor(&self, query: &FeedRequest) -> Option<&Descriptor> {
        self.fields
            .get(&query.for_symbol(&self.symbol))
            .map(Series::descriptor)
    }
    /// Read the value visible at a chart opening and an optional observation cutoff.
    /// Both arguments use UTC epoch milliseconds. A missing cutoff selects the close.
    /// A supplied cutoff is clamped to the close, and reads before the opening are pending.
    pub fn sample(&self, query: &FeedRequest, opening: i64, as_of: Option<i64>) -> Sample {
        self.read(
            &query.for_symbol(&self.symbol),
            query.gaps,
            opening,
            as_of,
            None,
        )
    }
    fn read(
        &self,
        key: &FeedKey,
        gaps: bool,
        opening: i64,
        as_of: Option<i64>,
        prior_open: Option<i64>,
    ) -> Sample {
        let Some(series) = self.fields.get(key) else {
            return Sample::missing(Status::NoCoverage);
        };
        let i = match self.calendar.binary_search_by_key(&opening, |b| b.open_ms) {
            Ok(i) => i,
            Err(i) if i == self.calendar.len() && opening >= self.calendar[i - 1].close_ms => {
                let Some(end) = self
                    .tail
                    .as_ref()
                    .and_then(|clock| (clock.0)(opening))
                    .filter(|&end| end > opening)
                else {
                    return Sample::missing(Status::UnknownBar);
                };
                let at = as_of.unwrap_or(end).min(end);
                if at < opening {
                    return Sample::missing(Status::Pending);
                }
                // The first live bar may follow a weekend. Later bars must
                // advance their own cutoff, never re-use the frozen tail.
                let last = self.calendar[i - 1];
                let prior = match prior_open {
                    Some(t) if t == last.open_ms => Some(last.close_ms),
                    Some(t) if t > last.open_ms && t < opening => {
                        self.tail.as_ref().and_then(|clock| (clock.0)(t))
                    }
                    // A stateless sample has no replay cursor. Use the
                    // exchange boundary only on a recognized cash opening.
                    None if matches!(key.kind, FeedKind::Dividends | FeedKind::Splits) => {
                        crate::calendar::buckets::previous_cash_close(
                            &self.symbol,
                            self.timeframe,
                            self.session,
                            opening,
                            false,
                        )
                        .map(|previous| previous.max(last.close_ms))
                    }
                    _ => None,
                };
                let from = prior
                    .filter(|&t| t <= opening)
                    .map_or(opening, |t| t.saturating_add(1));
                return series.sample(from, at, gaps);
            }
            Err(_) => return Sample::missing(Status::UnknownBar),
        };
        let close = self.calendar[i].close_ms;
        let at = as_of.map_or(close, |t| t.min(close));
        if at < opening {
            return Sample::missing(Status::Pending);
        }
        let previous = i
            .checked_sub(1)
            .map(|j| self.calendar[j].close_ms)
            .or(self.previous_close_ms);
        let from = previous.map_or(opening, |close| close.saturating_add(1));
        series.sample(from, at, gaps)
    }
}

impl CompiledFormula {
    /// Attach only to a chart-local copy; do not put host data into the compile cache.
    pub fn with_event_data(self: Arc<Self>, book: Arc<FeedBook>) -> Arc<Self> {
        if self.feed_requests.is_empty() {
            return self;
        }
        let mut copy = self;
        Arc::make_mut(&mut copy).event_data = Some(book);
        copy
    }

    pub(super) fn check_feeds(
        &self,
        clock: Option<super::parser::context::Clock<'_>>,
    ) -> Result<(), FormulaError> {
        if self.feed_requests.is_empty() {
            return Ok(());
        }
        for op in &self.ops {
            let IrOp::Feed(site) = op else { continue };
            let q = &self.feed_requests[*site as usize];
            let book = self
                .event_data
                .as_ref()
                .ok_or_else(|| error("This formula requires a host event snapshot"))?;
            if !clock.is_some_and(|c| {
                c.current == (&book.symbol, book.timeframe) && c.session == book.session
            }) {
                return Err(error(
                    "Event snapshot does not match chart symbol, timeframe or session",
                ));
            }
            if book.descriptor(q).is_none() && !q.ignore_invalid_symbol {
                return Err(error(format!(
                    "Host has not declared event data for {:?}",
                    q.for_symbol(&book.symbol)
                )));
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub(super) struct Reader {
    data: Arc<FeedBook>,
    key: FeedKey,
    gaps: bool,
}
impl Reader {
    pub(super) fn new(p: &CompiledFormula, site: u8) -> Arc<Self> {
        let data = Arc::clone(
            p.event_data
                .as_ref()
                .expect("validated chart event snapshot"),
        );
        let query = &p.feed_requests[site as usize];
        Arc::new(Self {
            key: query.for_symbol(&data.symbol),
            gaps: query.gaps,
            data,
        })
    }
    pub(super) fn value(
        &self,
        opening: i64,
        phase: super::runtime::Phase,
        prior_open: Option<i64>,
    ) -> f64 {
        // An unconfirmed quote without a receipt timestamp can only use the opening cutoff.
        let at = match phase {
            super::runtime::Phase::Realtime {
                confirmed: false,
                as_of,
                ..
            } => Some(as_of.unwrap_or(opening)),
            _ => phase.cutoff(),
        };
        self.data
            .read(&self.key, self.gaps, opening, at, prior_open)
            .value()
            .unwrap_or(f64::NAN)
    }
}

impl CompiledFormula {
    /// List event fields retained by the compiled program for host binding.
    pub fn feed_requests(&self) -> &[FeedRequest] {
        &self.feed_requests
    }
    pub(super) fn retain_event_feeds(&mut self) {
        if self.feed_requests.is_empty() {
            return;
        }
        let mut live = [false; MAX_FEEDS];
        for op in &self.ops {
            if let IrOp::Feed(i) = op {
                live[*i as usize] = true;
            }
        }
        let mut slots = [0; MAX_FEEDS];
        let mut next = 0;
        let mut original = 0;
        self.feed_requests.retain(|_| {
            let keep = live[original];
            if keep {
                slots[original] = next;
                next += 1;
            }
            original += 1;
            keep
        });
        for op in &mut self.ops {
            if let IrOp::Feed(i) = op {
                *i = slots[*i as usize];
            }
        }
        if self.feed_requests.is_empty() {
            self.event_data = None;
        }
    }
}
