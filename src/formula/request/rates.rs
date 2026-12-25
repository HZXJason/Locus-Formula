//! Resolve daily currency conversions once, before opening any feeds.
//! Never treat a stablecoin as fiat or infer an instrument from a suffix.
use super::{
    accepts, Clock, ConfirmedBar, Data, FormulaError, IrOp, Merge, Plan, Publication, Source,
    SymbolId, SymbolPolicy,
};
use crate::formula::parser::{context::Property, target_text::TargetText, Literal};
use crate::model::Market;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(in crate::formula) enum Rate {
    Pair { from: TargetText, to: TargetText },
    Conversion,
    AtBoundary,
}

impl Rate {
    pub fn len(&self) -> usize {
        match self {
            Self::Pair { from, to } => from.len() + to.len(),
            Self::Conversion | Self::AtBoundary => 1,
        }
    }
}

fn code(value: Option<String>) -> Option<String> {
    let value = value?.to_ascii_uppercase();
    (!value.is_empty()
        && value.len() <= 32
        && value != "NONE"
        && value.bytes().all(|c| c.is_ascii_alphanumeric()))
    .then_some(value)
}

fn pair(clock: Clock<'_>, venue: &SymbolId, base: &str, quote: &str) -> Option<SymbolId> {
    if venue.market != Market::Crypto
        || venue.is_custom_venue()
        || ["-SWAP", "-FUTURES", "-USDM", "-COINM"]
            .iter()
            .any(|suffix| venue.exchange.ends_with(suffix))
    {
        return None;
    }
    for separator in ["", "-", "/", "_"] {
        let id = SymbolId::new(
            venue.market,
            &venue.exchange,
            format!("{base}{separator}{quote}"),
        )
        .ok()?;
        if let Some(entry) = (clock.lookup)(&id) {
            if entry.id == id
                && entry
                    .base_asset
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(base))
                && entry
                    .quote_asset
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(quote))
            {
                return Some(id);
            }
        } else if !separator.is_empty() && &id == venue {
            // The chart itself can identify an explicitly delimited pair.
            return Some(id);
        }
    }
    None
}

fn leg(clock: Clock<'_>, venue: &SymbolId, from: &str, to: &str) -> Option<(SymbolId, bool)> {
    pair(clock, venue, from, to)
        .map(|id| (id, false))
        .or_else(|| pair(clock, venue, to, from).map(|id| (id, true)))
}

impl Plan {
    fn set_pair(&mut self, id: SymbolId, inverse: bool) {
        self.target.symbol = id.canonical();
        for (_, mode) in &mut self.slots {
            *mode = Merge::Rate { inverse };
        }
    }

    pub(super) fn bind_rate(
        &mut self,
        clock: Clock<'_>,
        parent_clock: Option<Clock<'_>>,
        caller: &mut [IrOp],
    ) -> Result<(), FormulaError> {
        let Some(rate) = self.target.rate.as_ref() else {
            return Ok(());
        };
        self.target.second_rate = None;
        let (from, to) = match rate {
            Rate::Pair { from, to } => (code(from.resolve(clock)), code(to.resolve(clock))),
            Rate::Conversion | Rate::AtBoundary => {
                // Destination belongs to the expression's caller. The
                // requested instrument supplies the source currency.
                let name = self
                    .target
                    .parent()
                    .and_then(|t| t.currency.as_ref())
                    .and_then(|expr| expr.resolve(parent_clock?));
                if name
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("NONE"))
                {
                    (Some("NONE".into()), Some("NONE".into()))
                } else {
                    (code(Property::Currency.target_text(clock)), code(name))
                }
            }
        };
        if let (Some(a), Some(b)) = (&from, &to) {
            if a == b {
                // A unit rate is available even on the very first candle.
                self.target.symbol_policy = SymbolPolicy::Invalid;
                for op in caller {
                    if let IrOp::External(slot) = op {
                        if self.slots.iter().any(|(s, _)| s == slot) {
                            *op = IrOp::Const(Literal::number(1.));
                        }
                    }
                }
                return Ok(());
            }
            let current = clock.current.0;
            let main = clock.main.0;
            let venues = std::iter::once(current).chain((main != current).then_some(main));
            for venue in venues.clone() {
                if let Some((id, inverse)) = leg(clock, venue, a, b) {
                    self.set_pair(id, inverse);
                    return Ok(());
                }
            }
            for venue in venues {
                for via in ["USD", "USDT", "USDC", "BTC", "ETH"] {
                    if via == a || via == b {
                        continue;
                    }
                    let Some((id, inverse)) = leg(clock, venue, a, via) else {
                        continue;
                    };
                    let Some((other, invert)) = leg(clock, venue, via, b) else {
                        continue;
                    };
                    self.set_pair(id, inverse);
                    let mut peer = self.target.clone();
                    peer.symbol = other.canonical();
                    self.target.second_rate = Some((Arc::new(peer), invert));
                    return Ok(());
                }
            }
        }
        if self.target.ignores_invalid_symbol() {
            self.target.symbol_policy = SymbolPolicy::Invalid;
            return Ok(());
        }
        Err(FormulaError::new(
            format!(
                "No verified spot pair for CURRENCY_RATE({},{})",
                from.as_deref().unwrap_or("?"),
                to.as_deref().unwrap_or("?")
            ),
            self.line,
            self.column,
        ))
    }
}

pub(super) fn factor(value: f64, inverse: bool) -> f64 {
    let v = if inverse { value.recip() } else { value };
    if v.is_finite() && v > 0. {
        v
    } else {
        f64::NAN
    }
}

/// A conversion keeps only the current join position. The two immutable
/// histories and their live journals can also serve ordinary price requests.
#[derive(Clone)]
pub(super) struct Cross {
    other: Source,
    inverse: [bool; 2],
    cursor: Fixing,
}

impl Cross {
    pub(super) fn new(other: Source, inverse: [bool; 2]) -> Self {
        Self {
            other,
            inverse,
            cursor: Fixing::default(),
        }
    }

    pub(super) fn reset(&mut self) {
        self.cursor = Fixing::default();
    }

    pub(super) fn advance(&mut self, source: &Source, now: i64) -> f64 {
        self.cursor
            .poll([&source.0, &self.other.0], self.inverse, now)
    }

    pub(super) fn preview(&self, source: &Source, now: i64) -> f64 {
        self.cursor
            .clone()
            .poll([&source.0, &self.other.0], self.inverse, now)
    }
}

#[derive(Clone, Default)]
struct Fixing {
    next: [usize; 2],
    checked: [usize; 2],
    last: [Option<ConfirmedBar>; 2],
    value: Option<f64>,
    failed: bool,
}

impl Fixing {
    fn peek(&self, data: &Data, i: usize, now: i64) -> Result<Option<ConfirmedBar>, ()> {
        let Data::History {
            events,
            key,
            updates,
            ..
        } = data
        else {
            return Err(());
        };
        let index = self.next[i];
        let event = if let Some(event) = events.get(index) {
            *event
        } else if let Some(read) = updates {
            match read(index - events.len()) {
                Publication::Ready(event) => event,
                Publication::UnavailableSince(t) if t <= now => return Err(()),
                _ => return Ok(None),
            }
        } else {
            return Ok(None);
        };
        if event.available_ms() > now {
            return Ok(None);
        }
        accepts(key, self.last[i], event)
            .then_some(Some(event))
            .ok_or(())
    }

    // A disconnected feed may have several unpaired days queued. Detect
    // loss at its publication time without discarding those earlier days.
    fn connected(&mut self, data: &Data, i: usize, now: i64) -> bool {
        let Data::History {
            events,
            updates: Some(read),
            ..
        } = data
        else {
            return true;
        };
        if events
            .last()
            .is_some_and(|event| event.available_ms() > now)
        {
            return true;
        }
        let checked = &mut self.checked[i];
        *checked = (*checked).max(self.next[i].saturating_sub(events.len()));
        loop {
            match read(*checked) {
                Publication::Ready(e) if e.available_ms() <= now => *checked += 1,
                Publication::UnavailableSince(t) if t <= now => return false,
                _ => return true,
            }
        }
    }

    fn poll(&mut self, sources: [&Data; 2], inverse: [bool; 2], now: i64) -> f64 {
        if self.failed {
            return f64::NAN;
        }
        loop {
            // Merge by *trading day* after the availability check. Keep an
            // unmatched later day queued until the slower leg catches up.
            let (i, event) = match (self.peek(sources[0], 0, now), self.peek(sources[1], 1, now)) {
                (Err(()), _) | (_, Err(())) => {
                    self.failed = true;
                    return f64::NAN;
                }
                (Ok(Some(a)), Ok(Some(b))) => {
                    if a.bar().time <= b.bar().time {
                        (0, a)
                    } else {
                        (1, b)
                    }
                }
                (Ok(Some(a)), _) if self.last[1].is_some_and(|b| b.bar().time >= a.bar().time) => {
                    (0, a)
                }
                (_, Ok(Some(b))) if self.last[0].is_some_and(|a| a.bar().time >= b.bar().time) => {
                    (1, b)
                }
                (Ok(Some(_)), _) => {
                    self.failed = !self.connected(sources[0], 0, now);
                    break;
                }
                (_, Ok(Some(_))) => {
                    self.failed = !self.connected(sources[1], 1, now);
                    break;
                }
                _ => break,
            };
            self.next[i] += 1;
            self.last[i] = Some(event);
            if let [Some(a), Some(b)] = self.last {
                if a.bar().time == b.bar().time
                    && a.close_ms() == b.close_ms()
                    && a.session() == b.session()
                {
                    let rate =
                        factor(a.bar().close, inverse[0]) * factor(b.bar().close, inverse[1]);
                    self.value = Some(factor(rate, false));
                }
            }
        }
        if self.failed {
            f64::NAN
        } else {
            self.value.unwrap_or(f64::NAN)
        }
    }
}

/// A shifted higher-timeframe result is calculated at the previous close,
/// but its conversion belongs to the next opening. Keep the fixing frozen
/// between publications, including when a rate revision arrives mid-bar.
#[derive(Clone)]
pub(super) struct OpeningRate {
    first: Source,
    other: Option<Source>,
    inverse: [bool; 2],
    cursor: Fixing,
}

impl OpeningRate {
    pub(super) fn bind(
        plan: &Plan,
        resolve: &super::Resolver<'_>,
    ) -> Result<Option<Box<Self>>, FormulaError> {
        let Some(rate) = plan
            .program
            .requests
            .iter()
            .find(|p| matches!(p.target.rate, Some(Rate::AtBoundary)))
        else {
            return Ok(None);
        };
        let history = |t: &super::Target| {
            let s = resolve(t).map_err(|why| FormulaError::new(why, rate.line, rate.column))?;
            if !matches!(s.0, Data::History { .. }) {
                return Err(FormulaError::new(
                    "Opening currency conversion requires confirmed daily history",
                    rate.line,
                    rate.column,
                ));
            }
            Ok(s)
        };
        let Merge::Rate { inverse } = rate.slots[0].1 else {
            unreachable!()
        };
        let first = history(&rate.target)?;
        let mut flags = [inverse, false];
        let other = if let Some((peer, inv)) = &rate.target.second_rate {
            flags[1] = *inv;
            Some(history(peer)?)
        } else {
            None
        };
        Ok(Some(Box::new(Self {
            first,
            other,
            inverse: flags,
            cursor: Fixing::default(),
        })))
    }

    pub(super) fn reset(&mut self) {
        self.cursor = Fixing::default();
    }

    pub(super) fn at(&mut self, time: i64, refresh: bool) -> f64 {
        if !refresh {
            return self.value();
        }
        if let Some(other) = &self.other {
            self.cursor
                .poll([&self.first.0, &other.0], self.inverse, time);
        } else if !self.cursor.failed {
            loop {
                match self.cursor.peek(&self.first.0, 0, time) {
                    Ok(Some(e)) => {
                        self.cursor.next[0] += 1;
                        self.cursor.last[0] = Some(e);
                        self.cursor.value = Some(factor(e.bar().close, self.inverse[0]));
                    }
                    Ok(None) => break,
                    Err(()) => {
                        self.cursor.failed = true;
                        break;
                    }
                }
            }
        }
        self.value()
    }

    pub(super) fn value(&self) -> f64 {
        if self.cursor.failed {
            f64::NAN
        } else {
            self.cursor.value.unwrap_or(f64::NAN)
        }
    }
}
