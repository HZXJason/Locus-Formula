//! Opt-in chart events. Compiling a script never authorizes delivery.
//! Buffers are local to a live subscriber and are not checkpointed.
use super::{CompiledFormula, FormulaError};
use crate::memory::Reservation;
use crate::model::Bar;
use crate::series::{IndicatorPlotType, IndicatorPoint};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Maximum queued events per live subscription. Older entries are evicted first.
pub const MAX_BUFFERED_EVENTS: usize = 256;
/// Maximum UTF-8 bytes in one formatted message. Truncation preserves character boundaries.
pub const MAX_MESSAGE_BYTES: usize = 4096;
pub(crate) const MAX_SITES: usize = 64;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
/// Compiled condition and message template for a host-selected alert.
pub struct AlertConditionSchema {
    /// Stable condition identifier within the compiled formula.
    pub key: String,
    /// Zero-based position of the predicate in the full output point.
    pub slot: usize,
    /// User-facing title from the condition declaration.
    pub title: String,
    /// Template expanded by [Self::format_message] at the observation time.
    pub message: String,
}

/// The host supplies the observation time. No read of the system clock.
pub struct MessageContext<'a> {
    /// Instrument label inserted for the ticker placeholder.
    pub ticker: &'a str,
    /// Venue label supplied by the host.
    pub exchange: &'a str,
    /// Display name of the chart interval.
    pub interval: &'a str,
    /// Observation time in UTC epoch milliseconds for `timenow`.
    pub observed_ms: i64,
    /// Candle that produced this point. Its opening timestamp supplies `time`.
    pub bar: &'a Bar,
    /// Full indicator point used to resolve visible plot values.
    pub point: &'a IndicatorPoint,
    /// Compiled program that defines the output order and labels of `point`.
    pub program: &'a CompiledFormula,
}
fn stamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map_or_else(
        || "na".to_owned(),
        |t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    )
}
fn number(n: f64) -> String {
    if n.is_finite() {
        n.to_string()
    } else {
        "na".into()
    }
}
fn prefix(text: &str, n: usize) -> &str {
    let mut end = text.len().min(n);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
impl MessageContext<'_> {
    fn fill(&self, token: &str) -> Option<String> {
        let b = self.bar;
        Some(match token {
            "ticker" => prefix(self.ticker, MAX_MESSAGE_BYTES).to_owned(),
            "exchange" => prefix(self.exchange, MAX_MESSAGE_BYTES).to_owned(),
            "interval" => prefix(self.interval, MAX_MESSAGE_BYTES).to_owned(),
            "time" => stamp(b.time),
            "timenow" => stamp(self.observed_ms),
            "open" => number(b.open),
            "high" => number(b.high),
            "low" => number(b.low),
            "close" => number(b.close),
            "volume" => number(b.volume),
            name => {
                let mut plots = self.program.outputs.iter().enumerate().filter(|(_, o)| {
                    o.is_operand() && !matches!(o.plot_type, IndicatorPlotType::Hidden)
                });
                let (slot, _) = if let Some(idx) = name.strip_prefix("plot_") {
                    plots.nth(idx.parse().ok()?)?
                } else {
                    let label = name.strip_prefix("plot(\"")?.strip_suffix("\")")?;
                    plots.find(|(_, o)| o.label == label)?
                };
                number(*self.point.as_slice().get(slot)?)
            }
        })
    }
}
impl AlertConditionSchema {
    /// Test the bound predicate. Missing columns and non-truthy values are inactive.
    pub fn active(&self, point: &IndicatorPoint) -> bool {
        point
            .as_slice()
            .get(self.slot)
            .is_some_and(|v| super::parser::is_truthy(*v))
    }
    /// Single pass; values inserted by the host cannot inject another placeholder.
    pub fn format_message(&self, ctx: &MessageContext<'_>) -> String {
        let mut out = String::new();
        let mut rest = self.message.as_str();
        while let Some((head, tail)) = rest.split_once("{{") {
            let Some((token, more)) = tail.split_once("}}") else {
                break;
            };
            out.push_str(head);
            match ctx.fill(token.trim()) {
                Some(value) => out.push_str(&value),
                None => {
                    out.push_str("{{");
                    out.push_str(token);
                    out.push_str("}}");
                }
            }
            rest = more;
            if out.len() >= MAX_MESSAGE_BYTES {
                break;
            }
        }
        if out.len() < MAX_MESSAGE_BYTES {
            out.push_str(rest);
        }
        out.truncate(prefix(&out, MAX_MESSAGE_BYTES).len());
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
/// Emission rule for a single alert call site within one bar.
pub enum Frequency {
    /// Keep every emission, subject to the queue limit.
    All,
    /// Keep the first emission, including one made during a live preview.
    OncePerBar,
    /// Only emit on confirmation and at most once for this bar.
    OncePerBarClose,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
/// Severity chosen by a formula log statement.
pub enum Level {
    /// Informational message.
    Info,
    /// Nonfatal warning reported by the script.
    Warning,
    /// Error-level log message. Inspect the indicator point separately for execution failures.
    Error,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
/// An opt-in local event carrying a frequency or severity.
pub enum EventKind {
    /// User-defined alert with per-site delivery frequency.
    Alert(Frequency),
    /// Log entry with the declared severity.
    Log(Level),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Host classification of the current stream. Only [Self::Live] enables new events.
pub enum EventSource {
    /// Live observations with an explicit event subscription.
    Live,
    /// Initial historical calculation with delivery suppressed.
    History,
    /// Replay of prior observations with delivery suppressed.
    Replay,
    /// Insertion of older or missing history with delivery suppressed.
    Backfill,
    /// Catch-up following reconnection with delivery suppressed.
    Reconnect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// One local event. The host chooses how to present the message.
pub struct FormulaEvent {
    /// Opening time of the source candle in UTC epoch milliseconds.
    pub time: i64,
    /// Zero-based index of the source candle in this run.
    pub bar_index: usize,
    /// True for a confirmed close and false for a developing observation.
    pub confirmed: bool,
    /// Alert frequency or log severity at the emitting call site.
    pub kind: EventKind,
    /// Bounded UTF-8 text. Treat user-supplied content as plain text.
    pub message: String,
    /// True when the original message exceeded the event byte limit.
    pub truncated: bool,
    /// One-based source line of the emitting call.
    pub line: u32,
    /// One-based source column of the emitting call.
    pub column: u32,
}
#[derive(Debug, Default)]
/// Events drained from a live subscription and its accumulated loss counter.
pub struct EventBatch {
    /// Retained messages in emission order, oldest first.
    pub events: VecDeque<FormulaEvent>,
    /// Number of older messages discarded for lack of buffer space since the last drain.
    pub dropped: u64,
}
impl EventBatch {
    fn push(&mut self, event: FormulaEvent) {
        if self.events.len() == MAX_BUFFERED_EVENTS {
            self.events.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.events.push_back(event);
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Site {
    pub id: u8,
    pub kind: EventKind,
    pub line: u32,
    pub column: u32,
}
pub(crate) struct Draft {
    time: i64,
    index: usize,
    confirmed: bool,
    seen: u64,
    batch: EventBatch,
}
impl Draft {
    pub(crate) fn emit(&mut self, site: Site, message: &str) {
        if let EventKind::Alert(freq) = site.kind {
            if freq == Frequency::OncePerBarClose && !self.confirmed {
                return;
            }
            if freq != Frequency::All {
                let bit = 1_u64 << site.id;
                if self.seen & bit != 0 {
                    return;
                }
                self.seen |= bit;
            }
        }
        let text = prefix(message, MAX_MESSAGE_BYTES);
        self.batch.push(FormulaEvent {
            time: self.time,
            bar_index: self.index,
            confirmed: self.confirmed,
            line: site.line,
            column: site.column,
            kind: site.kind,
            message: text.to_owned(),
            truncated: text.len() != message.len(),
        });
    }
}
#[derive(Debug)]
struct Listener {
    source: EventSource,
    buffer: EventBatch,
    latest: Option<(i64, u64, bool)>,
    _memory: Reservation,
}
#[derive(Debug, Default)]
pub(crate) struct Subscription(Option<Box<Listener>>);
impl Clone for Subscription {
    fn clone(&self) -> Self {
        // A checkpoint is a data snapshot; it never inherits delivery rights or pending events.
        Self::default()
    }
}
impl Subscription {
    pub(crate) fn live(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|l| l.source == EventSource::Live)
    }
    pub(crate) fn configure(&mut self, source: EventSource) -> Result<(), FormulaError> {
        if let Some(listener) = &mut self.0 {
            listener.source = source;
        } else if source == EventSource::Live {
            // Reserve for one bounded draft in flight, in addition to the queue.
            let bytes = 2
                * MAX_BUFFERED_EVENTS
                * (MAX_MESSAGE_BYTES + std::mem::size_of::<FormulaEvent>() + 32)
                + std::mem::size_of::<Listener>();
            let memory = Reservation::new(bytes).map_err(|_| {
                FormulaError::new("Formula event queue exceeds memory budget", 1, 1)
            })?;
            self.0 = Some(Box::new(Listener {
                source,
                buffer: EventBatch::default(),
                latest: None,
                _memory: memory,
            }));
        }
        Ok(())
    }
    pub(crate) fn take(&mut self) -> EventBatch {
        self.0
            .as_mut()
            .map(|q| std::mem::take(&mut q.buffer))
            .unwrap_or_default()
    }
    pub(crate) fn start(&self, time: i64, index: usize, confirmed: bool) -> Option<Draft> {
        let listener = self.0.as_ref()?;
        if listener.source != EventSource::Live {
            return None;
        }
        let seen = match listener.latest {
            Some((prev, _, closed)) if time < prev || (prev == time && closed) => return None,
            Some((prev, mask, _)) if time == prev => mask,
            _ => 0,
        };
        Some(Draft {
            time,
            index,
            confirmed,
            seen,
            batch: EventBatch::default(),
        })
    }
    pub(crate) fn publish(&mut self, draft: Draft) {
        let Some(q) = &mut self.0 else { return };
        q.latest = Some((draft.time, draft.seen, draft.confirmed));
        q.buffer.dropped = q.buffer.dropped.saturating_add(draft.batch.dropped);
        for event in draft.batch.events {
            q.buffer.push(event);
        }
    }
}
