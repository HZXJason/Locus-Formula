//! REQUEST expressions own a separate program and clock per target. The chart
//! only sees results that have been published by the time it closes a bar.
//! No mutable data or provider handles are held by the compiled formula cache.
mod collections;
mod developing;
pub(super) mod discovery;
mod history;
mod line_break;
mod opening;
mod rates;
mod synthetic;
pub(super) use rates::Rate;
use synthetic::Group;

pub(super) use collections::Export;
pub use collections::ListSnapshot;
pub use developing::{DevelopingBar, Update};

use super::{
    multi::{ConfirmedBar, SeriesKey},
    parser::{context::Clock, IrOp},
    runtime::Phase,
    CompiledFormula, FormulaError, FormulaStreamingIndicator,
};
use crate::model::{Bar, SymbolId, Timeframe};
use crate::{IndicatorPoint, IndicatorSpec, StreamingIndicator};
use std::{fmt, sync::Arc};

/// Read instrument metadata while binding an expression to a concrete
/// clock. Compiled programs and hot per-bar execution retain no callbacks.
pub type SymbolLookup<'a> = dyn Fn(&SymbolId) -> Option<Arc<crate::model::SymbolInfo>> + 'a;

// Every result has one slot, irrespective of how many results share a
// target. Keep the recursion guard independent of the number of siblings.
pub(super) type SlotMask = u128;
pub(super) const MAX_RESULTS: usize = SlotMask::BITS as usize;
pub(super) const MAX_TARGETS: usize = MAX_RESULTS;
pub(super) const MAX_REQUEST_DEPTH: usize = 16;
const _: () = assert!(MAX_RESULTS + SLOT_BASE as usize <= u8::MAX as usize);
pub(super) const SLOT_BASE: u8 = super::multi::MAX_INPUTS as u8;

/// An explicit session belongs to the requested dataset. An unspecified
/// session keeps existing chart and provider defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TradingHours {
    /// Use the regular trading session of the requested instrument.
    Regular,
    /// Request extended trading hours where supported by the host and calendar.
    Extended,
}

impl TradingHours {
    pub(super) fn parse(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("regular") {
            Some(Self::Regular)
        } else if name.eq_ignore_ascii_case("extended") {
            Some(Self::Extended)
        } else {
            None
        }
    }
}

/// An omitted adjustment follows the chart. Explicit selections are part
/// of the market data identity, independent of the derived candle type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PriceAdjustment {
    /// Request raw prices without a corporate-action adjustment.
    Unadjusted,
    /// Request a price series adjusted for splits.
    Splits,
    /// Request the host’s dividend-adjusted series.
    Dividends,
}

impl PriceAdjustment {
    pub(super) fn parse(name: &str) -> Option<Self> {
        [Self::Unadjusted, Self::Splits, Self::Dividends]
            .into_iter()
            .find(|mode| name.eq_ignore_ascii_case(mode.name()))
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Unadjusted => "none",
            Self::Splits => "splits",
            Self::Dividends => "dividends",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Candles {
    HeikinAshi,
    LineBreak(u16),
    PointFigure {
        size: super::parser::Literal,
        atr: bool,
        hl: bool,
        reversal: u32,
    },
    Kagi {
        size: super::parser::Literal,
        atr: bool,
    },
    Renko {
        size: super::parser::Literal,
        atr: bool,
        wicks: bool,
        ohlc: bool,
    },
}

impl Candles {
    pub(super) fn box_count(x: f64) -> Option<u32> {
        (x.fract() == 0. && (1.0..=f64::from(u32::MAX)).contains(&x)).then_some(x as u32)
    }

    pub(super) fn valid_atr_period(x: f64) -> bool {
        x.fract() == 0. && (1.0..=super::parser::MAX_FORMULA_PERIOD as f64).contains(&x)
    }

    pub(super) fn line_break(n: &str) -> Option<Self> {
        let count = n.parse::<u16>().ok()?;
        (1..=super::parser::MAX_FORMULA_PERIOD)
            .contains(&usize::from(count))
            .then_some(Self::LineBreak(count))
    }
}

// The encoding is private to the language. Price and session select the
// data feed. The candle transform is local to the expression clock.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Modifiers {
    pub hours: Option<TradingHours>,
    pub adjustment: Option<PriceAdjustment>,
    pub candles: Option<Candles>,
}

impl Modifiers {
    pub(super) fn split(value: &str) -> (&str, Self) {
        let plain = (value, Self::default());
        let Some((marker, rest)) = value.split_once(':') else {
            return plain;
        };
        if !marker.eq_ignore_ascii_case("@LOCUS") {
            return plain;
        }
        let Some((names, symbol)) = rest.split_once(':') else {
            return plain;
        };
        let mut profile = Self::default();
        for name in names.split('+') {
            if name.eq_ignore_ascii_case("ha") {
                profile.candles = Some(Candles::HeikinAshi);
            } else if name.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("lb")) {
                let Some(kind) = Candles::line_break(&name[2..]) else {
                    return plain;
                };
                profile.candles = Some(kind);
            } else if name.get(..2).is_some_and(|s| {
                s.eq_ignore_ascii_case("rk")
                    || s.eq_ignore_ascii_case("kg")
                    || s.eq_ignore_ascii_case("pf")
            }) {
                let mut tag = &name[2..];
                let mut boxes = None;
                if name[..2].eq_ignore_ascii_case("pf") {
                    let Some((count, rest)) = tag.split_once('~') else {
                        return plain;
                    };
                    let Some(count) = count.parse::<u32>().ok().filter(|v| *v > 0) else {
                        return plain;
                    };
                    boxes = Some(count);
                    tag = rest;
                }
                let (bits, flags) = match tag.split_once('_') {
                    Some((bits, flags)) if matches!(flags.as_bytes(), [b'1'..=b'7']) => {
                        (bits, flags.as_bytes()[0] - b'0')
                    }
                    None => (tag, 0),
                    _ => return plain,
                };
                let Some(size) = u64::from_str_radix(bits, 16)
                    .ok()
                    .map(f64::from_bits)
                    .filter(|v| v.is_finite() && *v > 0.)
                else {
                    return plain;
                };
                if flags & 4 != 0 && !Candles::valid_atr_period(size) {
                    return plain;
                }
                let size = super::parser::Literal::number(size);
                let atr = flags & 4 != 0;
                profile.candles = Some(if let Some(reversal) = boxes {
                    if flags & 1 != 0 {
                        return plain;
                    }
                    Candles::PointFigure {
                        size,
                        atr,
                        hl: flags & 2 != 0,
                        reversal,
                    }
                } else if name[..2].eq_ignore_ascii_case("kg") {
                    if flags & 3 != 0 {
                        return plain;
                    }
                    Candles::Kagi { size, atr }
                } else {
                    Candles::Renko {
                        size,
                        atr,
                        wicks: flags & 1 != 0,
                        ohlc: flags & 2 != 0,
                    }
                });
            } else if let Some(adjustment) = PriceAdjustment::parse(name) {
                profile.adjustment = Some(adjustment);
            } else if let Some(hours) = TradingHours::parse(name) {
                profile.hours = Some(hours);
            } else {
                return plain;
            }
        }
        (symbol, profile)
    }

    pub(super) fn apply(self, id: &str) -> String {
        let (base, prior) = Self::split(id);
        let mut line;
        let style = match self.candles.or(prior.candles) {
            Some(Candles::HeikinAshi) => Some("ha"),
            Some(Candles::Renko {
                size,
                atr,
                wicks,
                ohlc,
            }) => {
                let flags = u8::from(wicks) | (u8::from(ohlc) << 1) | (u8::from(atr) << 2);
                line = if flags == 0 {
                    format!("rk{:016x}", size.value().to_bits())
                } else {
                    format!("rk{:016x}_{flags}", size.value().to_bits())
                };
                Some(line.as_str())
            }
            Some(Candles::PointFigure {
                size,
                atr,
                hl,
                reversal,
            }) => {
                let flags = (u8::from(hl) << 1) | (u8::from(atr) << 2);
                line = format!("pf{reversal}~{:016x}", size.value().to_bits());
                if flags != 0 {
                    line.push('_');
                    line.push(char::from(b'0' + flags));
                }
                Some(line.as_str())
            }
            Some(Candles::Kagi { size, atr }) => {
                line = format!(
                    "kg{:016x}{}",
                    size.value().to_bits(),
                    if atr { "_4" } else { "" }
                );
                Some(line.as_str())
            }
            Some(Candles::LineBreak(n)) => {
                line = format!("lb{n}");
                Some(line.as_str())
            }
            None => None,
        };
        let tags = [
            style,
            self.hours.or(prior.hours).map(|hours| match hours {
                TradingHours::Regular => "regular",
                TradingHours::Extended => "extended",
            }),
            self.adjustment
                .or(prior.adjustment)
                .map(PriceAdjustment::name),
        ];
        let mut names = tags.into_iter().flatten();
        let Some(first) = names.next() else {
            return base.to_owned();
        };
        let mut out = String::with_capacity(base.len() + 32);
        out.push_str("@LOCUS:");
        out.push_str(first);
        for name in names {
            out.push('+');
            out.push_str(name);
        }
        out.push(':');
        out.push_str(base);
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
/// One compiled request destination. Resolve inherited identifiers against the
/// calling chart and preserve requested session and adjustment settings.
pub struct Target {
    /// Empty inherits the chart. A named target must be resolved by the host.
    pub symbol: String,
    /// Explicit session selection, or the inherited host convention when absent.
    pub hours: Option<TradingHours>,
    /// Explicit price basis, or the chart basis when absent.
    pub adjustment: Option<PriceAdjustment>,
    inherit_profile: bool,
    candles: Option<Candles>,
    /// Requested period. An empty interval inherits its calling clock.
    pub timeframe: Option<Timeframe>,
    // Explicit root requests remain distinct from empty arguments
    // inherited from an enclosing dataset.
    pub(super) main_symbol: bool,
    pub(super) main_period: bool,
    pub(super) symbol_expr: Option<super::parser::target_text::TargetText>,
    pub(super) period_expr: Option<super::parser::target_text::TargetText>,
    pub(super) currency: Option<super::parser::target_text::TargetText>,
    pub(super) rate: Option<Rate>,
    // Filled only when a conversion needs a second confirmed spot pair.
    second_rate: Option<(Arc<Target>, bool)>,
    // The host resolves exchange-relative symbols and clock boundaries
    // against the caller, even if it is itself a different market.
    parent: Option<Arc<Target>>,
    // An optional lower request can be pruned before any market lookup.
    pub(super) ignore_higher: bool,
    symbol_policy: SymbolPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SymbolPolicy {
    Required,
    Optional,
    Invalid,
    Pending,
}

impl Target {
    pub(super) fn dormant(pending: bool) -> Self {
        let mut target = Self::parse("", "", true).expect("inherited chart");
        target.symbol_policy = if pending {
            SymbolPolicy::Pending
        } else {
            SymbolPolicy::Invalid
        };
        target
    }

    pub(super) fn pending(&self) -> bool {
        self.symbol_policy == SymbolPolicy::Pending
    }

    pub(super) fn parse(
        symbol: &str,
        timeframe: &str,
        optional: bool,
    ) -> Result<Self, &'static str> {
        let (symbol, profile) = Modifiers::split(symbol);
        if symbol.len() > 128 || symbol.chars().any(char::is_control) {
            return Err("Invalid REQUEST symbol");
        }
        let malformed = symbol.chars().any(char::is_whitespace)
            || (!symbol.is_empty()
                && (symbol.split(':').count() > 3 || symbol.split(':').any(str::is_empty)));
        let symbol_policy = match (optional, malformed) {
            (true, true) => SymbolPolicy::Invalid,
            (true, false) => SymbolPolicy::Optional,
            (false, true) => return Err("Invalid REQUEST symbol"),
            (false, false) => SymbolPolicy::Required,
        };
        let tf = match timeframe {
            "" => None,
            key => {
                let normalized = match key {
                    "D" | "W" | "M" | "S" => format!("1{key}"),
                    s if s.bytes().all(|c| c.is_ascii_digit()) => format!("{s}m"),
                    s => s.to_owned(),
                };
                Some(normalized.parse().map_err(|_| {
                    "Invalid REQUEST timeframe. Use minutes such as 60, 5m, 1h, D, W or M"
                })?)
            }
        };
        Ok(Self {
            symbol: symbol.to_ascii_uppercase(),
            hours: profile.hours,
            adjustment: profile.adjustment,
            candles: profile.candles,
            inherit_profile: false,
            timeframe: tf,
            main_symbol: false,
            main_period: false,
            symbol_expr: None,
            period_expr: None,
            currency: None,
            rate: None,
            second_rate: None,
            parent: None,
            ignore_higher: false,
            symbol_policy,
        })
    }

    pub(in crate::formula) fn within(&self, parent: Option<&Target>) -> Self {
        let Some(parent) = parent else {
            return self.clone();
        };
        let inherit = self.symbol_expr.is_none() && self.symbol.is_empty() && !self.main_symbol;
        Self {
            hours: if inherit {
                self.hours.or(parent.hours)
            } else {
                self.hours
            },
            inherit_profile: inherit,
            adjustment: if inherit {
                self.adjustment.or(parent.adjustment)
            } else {
                self.adjustment
            },
            candles: if inherit {
                self.candles.or(parent.candles)
            } else {
                self.candles
            },
            main_symbol: self.main_symbol
                || (self.symbol_expr.is_none() && self.symbol.is_empty() && parent.main_symbol),
            main_period: self.main_period
                || (self.period_expr.is_none() && self.timeframe.is_none() && parent.main_period),
            symbol_expr: self.symbol_expr.clone(),
            period_expr: self.period_expr.clone(),
            currency: self.currency.clone(),
            rate: self.rate.clone(),
            second_rate: self.second_rate.clone(),
            symbol: if inherit {
                parent.symbol.clone()
            } else {
                self.symbol.clone()
            },
            timeframe: if self.main_period || self.period_expr.is_some() {
                None
            } else {
                self.timeframe.or(parent.timeframe)
            },
            parent: Some(Arc::new(parent.clone())),
            ignore_higher: self.ignore_higher,
            symbol_policy: self.symbol_policy,
        }
    }

    /// Validate the observable session before fetching a target. None
    /// permits pre/post and regular US bars, never overnight quotes.
    pub fn history_session(
        &self,
        symbol: &SymbolId,
        tf: Timeframe,
    ) -> Result<Option<crate::model::SessionKind>, String> {
        use crate::model::{Market, SessionKind};
        if symbol.is_custom_venue() {
            return Err(format!(
                "REQUEST needs a verified trading calendar for {symbol}"
            ));
        }
        if self.hours == Some(TradingHours::Extended) {
            if symbol.market != Market::Us
                || symbol.is_us_futures()
                || tf.duration_ms() >= crate::calendar::buckets::DAY_MS
            {
                return Err(format!(
                    "Extended REQUEST needs an intraday US equity clock for {symbol}"
                ));
            }
            return Ok(None);
        }
        Ok(Some(if symbol.market == Market::Crypto {
            SessionKind::Continuous
        } else {
            SessionKind::Regular
        }))
    }

    /// Enclosing request for a nested dependency, if any.
    pub fn parent(&self) -> Option<&Target> {
        self.parent.as_deref()
    }

    /// Whether the caller needs an exchange-rate history for this target.
    pub fn is_currency_rate(&self) -> bool {
        self.rate.is_some()
    }

    fn companion(&self) -> Option<&Target> {
        self.second_rate.as_ref().map(|(target, _)| target.as_ref())
    }

    /// Whether a definitively invalid symbol may be treated as missing.
    /// Permission failures and timeouts still require explicit handling.
    pub fn ignores_invalid_symbol(&self) -> bool {
        self.symbol_policy != SymbolPolicy::Required
    }

    fn skip_for(&self, caller: Timeframe) -> bool {
        matches!(
            self.symbol_policy,
            SymbolPolicy::Invalid | SymbolPolicy::Pending
        ) || self.ignore_higher
            && self
                .timeframe
                .is_some_and(|tf| tf.duration_ms() > caller.duration_ms())
    }

    /// Include ancestors so an ignored outer list never opens feeds for
    /// its expression. Empty intervals inherit their calling clock.
    pub fn enabled_on(&self, chart: Timeframe) -> bool {
        let caller = self.parent().and_then(|p| p.timeframe).unwrap_or(chart);
        !self.skip_for(caller) && self.parent().is_none_or(|p| p.enabled_on(chart))
    }

    /// Resolve a disabled target without a provider or even a symbol lookup.
    /// Binding drops this site before it creates a target evaluator.
    pub fn skipped_source(&self, chart: Timeframe) -> Option<Source> {
        (!self.enabled_on(chart)).then(|| {
            let caller = self.parent().and_then(|p| p.timeframe).unwrap_or(chart);
            Source::chart(caller, |_| None)
        })
    }

    /// Warmup sizing and feed binding must expand relative names identically.
    pub fn symbol_for(&self, primary: &SymbolId) -> Result<SymbolId, String> {
        if self.matches_symbol(primary) {
            return Ok(primary.clone());
        }
        match self.symbol.split_once(':') {
            None => SymbolId::new(primary.market, &primary.exchange, &self.symbol),
            Some((exchange, code)) if !code.contains(':') => {
                SymbolId::new(primary.market, exchange, code)
            }
            _ => self.symbol.parse(),
        }
        .map_err(|e| e.to_string())
    }

    /// Match inherited, code-only, exchange-qualified or canonical forms of the symbol.
    pub fn matches_symbol(&self, symbol: &SymbolId) -> bool {
        self.symbol.is_empty()
            || self.symbol == symbol.code
            || self.symbol == format!("{}:{}", symbol.exchange, symbol.code)
            || self.symbol == symbol.canonical()
    }
}

// Publication time is independent of the expression clock. One confirmed
// target can support both edges of the caller without duplicating state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Merge {
    Close,
    CloseGaps,
    Open,
    OpenGaps,
    ConvertedOpen { gaps: bool },
    CurrentOpen { gaps: bool },
    Rate { inverse: bool },
    First,
    FirstGaps,
    // Resolve against the direct caller only after deriving both periods.
    Lookahead,
    LookaheadGaps,
}

impl Merge {
    pub(super) fn lookahead(self) -> bool {
        matches!(self, Self::Lookahead | Self::LookaheadGaps)
    }
    pub(super) fn first_intrabar(self) -> bool {
        matches!(self, Self::First | Self::FirstGaps)
    }
    fn at_open(self) -> bool {
        matches!(
            self,
            Self::Open
                | Self::OpenGaps
                | Self::ConvertedOpen { .. }
                | Self::CurrentOpen { .. }
                | Self::Rate { .. }
        )
    }
    fn gaps(self) -> bool {
        matches!(
            self,
            Self::CloseGaps
                | Self::OpenGaps
                | Self::ConvertedOpen { gaps: true }
                | Self::CurrentOpen { gaps: true }
                | Self::FirstGaps
                | Self::LookaheadGaps
        )
    }
}

/// Pine gaps_off follows developing values on live charts, but reads only
/// published observations on a frozen historical clock. An explicit Locus
/// LIVE request always requires its subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    Confirmed,
    Pine,
    Live,
}

#[derive(Debug, Clone)]
pub(super) struct Plan {
    pub target: Target,
    pub delivery: Delivery,
    pub history_limit: Option<usize>,
    pub slots: Vec<(u8, Merge)>,
    pub program: Arc<CompiledFormula>,
    pub line: usize,
    pub column: usize,
}

impl Plan {
    fn lookahead(&self) -> bool {
        self.slots.iter().any(|(_, mode)| mode.lookahead())
    }

    fn bind_lookahead(&mut self, caller: Timeframe) -> Result<(), FormulaError> {
        use std::cmp::Ordering::*;
        if !self.lookahead() || self.target.skip_for(caller) {
            return Ok(());
        }
        let target = self.target.timeframe.unwrap_or(caller);
        let relation = target.duration_ms().cmp(&caller.duration_ms());
        let converted = if relation == Greater {
            self.delivery = Delivery::Confirmed;
            match opening::project(Arc::make_mut(&mut self.program), self.line, self.column)? {
                opening::Projection::PriorClose(mask) => mask,
                opening::Projection::CurrentOpen => {
                    for (_, merge) in &mut self.slots {
                        *merge = Merge::CurrentOpen { gaps: merge.gaps() };
                    }
                    return Ok(());
                }
            }
        } else {
            0
        };
        for (i, (_, merge)) in self.slots.iter_mut().enumerate() {
            debug_assert!(merge.lookahead());
            if converted & (1u128 << i) != 0 {
                *merge = Merge::ConvertedOpen { gaps: merge.gaps() };
                continue;
            }
            *merge = match (relation, merge.gaps()) {
                (Less, false) => Merge::First,
                (Less, true) => Merge::FirstGaps,
                (Equal, false) => Merge::Close,
                (Equal, true) => Merge::CloseGaps,
                (Greater, false) => Merge::Open,
                (Greater, true) => Merge::OpenGaps,
            };
        }
        Ok(())
    }

    fn first_intrabar(&self) -> bool {
        self.slots.iter().any(|(_, merge)| merge.first_intrabar())
    }
}

pub(super) fn slot_bit(slot: u8) -> SlotMask {
    slot.checked_sub(SLOT_BASE)
        .and_then(|n| 1u128.checked_shl(u32::from(n)))
        .unwrap_or(0)
}

pub(super) fn active_slots(ops: &[IrOp]) -> SlotMask {
    ops.iter().fold(0, |mask, op| match op {
        IrOp::External(slot)
        | IrOp::List {
            request: Some(slot),
            ..
        } => mask | slot_bit(*slot),
        _ => mask,
    })
}

fn refresh_outputs(child: &mut CompiledFormula) {
    super::optimizer::compact(&mut child.ops, &mut child.output_regs);
    child.output_history = super::optimizer::histories(&child.ops, &child.output_regs);
    child.recommended_warmup = child
        .output_history
        .iter()
        .map(|h| h.recommended_warmup)
        .max()
        .unwrap_or(1);
}

// Narrow each grouped target as well. Dropping one chart column must not
// subscribe to a nested feed needed only by that column.
pub(super) fn retain_active(plans: &mut Vec<Plan>, ops: &[IrOp]) {
    let used = active_slots(ops);
    plans.retain_mut(|p| {
        let keep = |&(slot, _): &(u8, Merge)| used & slot_bit(slot) != 0;
        if !p.slots.iter().any(keep) {
            return false;
        }
        if !p.slots.iter().all(keep) {
            let child = Arc::make_mut(&mut p.program);
            let prune = |index: usize| keep(&p.slots[index]);
            child.output_regs = child
                .output_regs
                .iter()
                .enumerate()
                .filter_map(|(i, &reg)| prune(i).then_some(reg))
                .collect();
            // Hidden text slots refer to output positions, not SSA registers.
            if let Some(plan) = &mut child.text_plan {
                plan.slots.retain_mut(|(slot, _)| {
                    if !prune(*slot) {
                        return false;
                    }
                    *slot = (0..*slot).filter(|&i| prune(i)).count();
                    true
                });
            }
            let mut selected = p.slots.iter().map(keep);
            child.outputs.retain(|_| selected.next().unwrap_or(false));
            p.slots.retain(keep);
            refresh_outputs(child);
            retain_active(&mut child.requests, &child.ops);
            if !super::parser::strings::needed(&child.ops)
                && !super::parser::strings::receives(&child.requests)
            {
                child.text_plan = None;
            }
        }
        true
    });
}

impl CompiledFormula {
    // Instantiate the same dependencies before sizing warmup, opening
    // feeds and building the evaluator. Plain requests share the cached Arc.
    /// Resolve chart-dependent request expressions for the regular session.
    /// Use the resulting targets consistently when sizing history and binding sources.
    pub fn chart_targets(
        self: &Arc<Self>,
        symbol: &SymbolId,
        timeframe: Timeframe,
    ) -> Result<Arc<Self>, FormulaError> {
        self.chart_targets_for_session(symbol, timeframe, Some(crate::model::SessionKind::Regular))
    }

    /// Resolve chart targets with the supplied session, without an instrument lookup.
    pub fn chart_targets_for_session(
        self: &Arc<Self>,
        symbol: &SymbolId,
        timeframe: Timeframe,
        session: Option<crate::model::SessionKind>,
    ) -> Result<Arc<Self>, FormulaError> {
        self.chart_targets_with_info(symbol, timeframe, session, &|_| None)
    }

    /// Resolve targets and check lookahead against the concrete calling clocks.
    /// The host supplies instrument metadata during binding. Cached instructions remain shareable.
    pub fn chart_targets_with_info(
        self: &Arc<Self>,
        symbol: &SymbolId,
        timeframe: Timeframe,
        session: Option<crate::model::SessionKind>,
        lookup: &SymbolLookup<'_>,
    ) -> Result<Arc<Self>, FormulaError> {
        if !self.needs_bound_targets() && !self.plans().any(Plan::lookahead) {
            return Ok(Arc::clone(self));
        }
        fn bind(
            c: &mut Arc<CompiledFormula>,
            clock: Option<Clock<'_>>,
            parent: Option<&Target>,
            parent_clock: Option<Clock<'_>>,
        ) -> Result<(), FormulaError> {
            if c.requests.is_empty() {
                return Ok(());
            }
            let program = Arc::make_mut(c);
            for plan in &mut program.requests {
                plan.target.parent = parent.map(|p| Arc::new(p.clone()));
                if let Some(clock) = clock {
                    plan.bind_rate(clock, parent_clock, &mut program.ops)?;
                }
                let target = &mut plan.target;
                let Some(clock) = clock else {
                    // Keep disabled ancestry in the warmup graph, without
                    // expanding text or demanding a feed for a skipped call.
                    bind(&mut plan.program, None, Some(target), None)?;
                    continue;
                };
                let (main, caller) = (clock.main, clock.current);
                let fail = |msg: String| FormulaError::new(msg, plan.line, plan.column);
                if let Some(expr) = &target.symbol_expr {
                    let name = expr
                        .resolve(clock)
                        .ok_or_else(|| fail("Cannot resolve derived REQUEST symbol".into()))?;
                    let parsed = Target::parse(&name, "", target.ignores_invalid_symbol())
                        .map_err(|msg| fail(msg.into()))?;
                    target.symbol = if target.main_symbol {
                        main.0.canonical()
                    } else {
                        parsed.symbol
                    };
                    target.hours = parsed.hours;
                    target.adjustment = parsed.adjustment;
                    target.candles = parsed.candles;
                    target.symbol_policy = parsed.symbol_policy;
                } else if target.main_symbol {
                    target.symbol = main.0.canonical();
                }
                if let Some(parent) = parent.filter(|_| target.inherit_profile) {
                    target.hours = target.hours.or(parent.hours);
                    target.adjustment = target.adjustment.or(parent.adjustment);
                    target.candles = target.candles.or(parent.candles);
                }
                if let Some(expr) = &target.period_expr {
                    let name = expr
                        .resolve(clock)
                        .ok_or_else(|| fail("Cannot resolve derived REQUEST interval".into()))?;
                    target.timeframe = Target::parse("", &name, false)
                        .map_err(|msg| fail(format!("Derived REQUEST interval {name}: {msg}")))?
                        .timeframe
                        .or_else(|| parent.and_then(|p| p.timeframe));
                } else if target.main_period {
                    target.timeframe = Some(main.1);
                } else if target.timeframe.is_none() {
                    target.timeframe = parent.and_then(|p| p.timeframe);
                }
                if !plan.program.requests.is_empty() {
                    let child = if target.enabled_on(main.1) {
                        Some((
                            target.symbol_for(caller.0).map_err(fail)?,
                            target.timeframe.unwrap_or(caller.1),
                        ))
                    } else {
                        None
                    };
                    bind(
                        &mut plan.program,
                        child.as_ref().map(|(sym, tf)| {
                            // A local same-interval dependency sees the same
                            // selected bars. Other cash feeds default to regular.
                            let session = match target.hours {
                                Some(TradingHours::Extended) => None,
                                None if sym == caller.0
                                    && *tf == caller.1
                                    && target.adjustment == clock.adjustment =>
                                {
                                    clock.session
                                }
                                _ => Some(crate::model::SessionKind::Regular),
                            };
                            Clock {
                                current: (sym, *tf),
                                candles: target.candles,
                                adjustment: target.adjustment,
                                session,
                                ..clock
                            }
                        }),
                        Some(target),
                        Some(clock),
                    )?;
                }
                plan.bind_lookahead(caller.1)?;
            }
            Ok(())
        }
        let mut result = Arc::clone(self);
        let main = (symbol, timeframe);
        bind(
            &mut result,
            Some(Clock {
                lookup,
                main,
                current: main,
                session,
                main_session: session,
                candles: None,
                adjustment: None,
            }),
            None,
            None,
        )?;
        if result
            .request_targets()
            .filter(|(t, _)| t.enabled_on(timeframe))
            .count()
            > MAX_TARGETS
        {
            return Err(FormulaError::new(
                "Cross rates exceed the REQUEST context limit",
                1,
                1,
            ));
        }
        // A shared expression feeding both an offset and a direct
        // result may need two projected copies after interval binding.
        let mut instructions = 0;
        for p in result.plans() {
            instructions += p.program.ops.len()
                + p.target.rate.as_ref().map_or(0, Rate::len)
                + p.target.currency.as_ref().map_or(0, |e| e.len())
                + p.target.period_expr.as_ref().map_or(0, |e| e.len())
                + p.target.symbol_expr.as_ref().map_or(0, |e| e.len());
            if instructions > super::MAX_FORMULA_OPS {
                return Err(FormulaError::new(
                    "Combined REQUEST plans exceed the formula instruction budget",
                    p.line,
                    p.column,
                ));
            }
        }
        Ok(result)
    }

    pub(super) fn needs_bound_targets(&self) -> bool {
        self.plans().any(|p| {
            p.target.main_symbol
                || p.target.rate.is_some()
                || p.target.main_period
                || p.target.period_expr.is_some()
                || p.target.symbol_expr.is_some()
        })
    }

    /// Each local subtree contributes warmup measured in its immediate
    /// caller's bars. Independent feeds have their own warmup.
    pub fn chart_warmup(&self, primary: Timeframe, is_local: impl Fn(&Target) -> bool) -> usize {
        self.warmup_on(primary, &is_local)
    }

    fn warmup_on(&self, primary: Timeframe, is_local: &dyn Fn(&Target) -> bool) -> usize {
        let step = primary.duration_ms().max(1) as usize;
        let source = self
            .requests
            .iter()
            .filter(|p| !p.target.skip_for(primary) && is_local(&p.target))
            .map(|p| {
                let tf = p.target.timeframe.unwrap_or(primary);
                let width = match tf {
                    Timeframe::Mo1 => 31 * 86_400_000,
                    tf => tf.duration_ms() as usize,
                };
                let ratio = width.div_ceil(step);
                p.program
                    .warmup_on(tf, is_local)
                    .saturating_add(p.target.source_seed())
                    .saturating_add(usize::from(ratio > 1))
                    .saturating_mul(ratio)
            })
            .max()
            .unwrap_or(0);
        self.recommended_warmup.saturating_add(source)
    }

    /// Estimate target depth from elapsed chart time, including each
    /// enclosing window. Local descendants warm up from their parent's
    /// history. An independent descendant requests its own history.
    pub fn request_histories(
        &self,
        primary: Timeframe,
        elapsed_ms: u64,
        is_local: impl Fn(&Target) -> bool,
    ) -> Vec<(&Target, usize)> {
        let mut out = Vec::new();
        let mut stack = vec![(self, primary, elapsed_ms)];
        while let Some((caller, interval, span)) = stack.pop() {
            for plan in &caller.requests {
                let target = &plan.target;
                if target.skip_for(interval) {
                    continue;
                }
                let tf = target.timeframe.unwrap_or(interval);
                let step = tf.duration_ms().max(1) as u64;
                // Include the possibly open tail and a partial first bucket.
                let visible = usize::try_from(span.div_ceil(step)).unwrap_or(usize::MAX);
                let warmup = plan
                    .program
                    .warmup_on(tf, &is_local)
                    .saturating_add(target.source_seed());
                let needed = visible.saturating_add(warmup).saturating_add(2);
                if !is_local(target) {
                    // A short chart can still ask for a long independent
                    // seed. Keep the original span for historical charts
                    // whose right edge predates the latest provider bar.
                    out.push((
                        target,
                        needed.max(
                            plan.history_limit
                                .unwrap_or(0)
                                .saturating_add(target.source_seed()),
                        ),
                    ));
                }
                if let Some(peer) = target.companion() {
                    out.push((peer, needed));
                }
                let extra = (plan.program.recommended_warmup as u64).saturating_add(2);
                stack.push((
                    &plan.program,
                    tf,
                    span.saturating_add(extra.saturating_mul(step)),
                ));
            }
        }
        out
    }

    fn plans(&self) -> impl Iterator<Item = &Plan> {
        let mut stack: Vec<_> = self.requests.iter().rev().collect();
        std::iter::from_fn(move || {
            let plan = stack.pop()?;
            stack.extend(plan.program.requests.iter().rev());
            Some(plan)
        })
    }

    /// Whether surviving instructions on any clock reference instrument metadata.
    pub fn uses_symbol_info(&self) -> bool {
        use super::parser::{context::Property, BarField};
        let needs = |c: &Self| {
            c.ops.iter().any(|op| {
                matches!(
                    op,
                    IrOp::Bar(BarField::Property(
                        Property::Currency
                            | Property::BaseCurrency
                            | Property::MinTick
                            | Property::PriceScale
                            | Property::MinMove
                            | Property::MinContract
                            | Property::PointValue
                            | Property::InstrumentType
                            | Property::VolumeType
                            | Property::Root
                            | Property::Description
                    ))
                )
            })
        };
        needs(self) || self.plans().any(|p| needs(&p.program))
    }

    /// Iterate dependencies whose delivery mode can expose a developing value.
    pub fn live_request_targets(&self) -> impl Iterator<Item = &Target> {
        self.plans()
            .filter(|p| p.delivery != Delivery::Confirmed)
            .map(|p| &p.target)
    }

    /// Verify lower-timeframe and first-intrabar constraints against each direct caller.
    /// Disabled targets are skipped before checking their descendants.
    pub fn validate_lower_timeframes(&self, primary: Timeframe) -> Result<(), FormulaError> {
        for plan in &self.requests {
            if plan.target.skip_for(primary) {
                continue;
            }
            let tf = plan.target.timeframe.unwrap_or(primary);
            if plan.first_intrabar() && tf.duration_ms() > primary.duration_ms() {
                return Err(FormulaError::new(
                    "LTF_FIRST needs a timeframe no higher than its caller",
                    plan.line,
                    plan.column,
                ));
            }
            if tf.duration_ms() > primary.duration_ms()
                && plan.slots.iter().enumerate().any(|(i, &(slot, _))| {
                    list_register(self, slot).is_some() && Export::at(&plan.program, i).is_none()
                })
            {
                return Err(FormulaError::new(
                    "REQUEST_LOWER expects a timeframe no higher than the chart",
                    plan.line,
                    plan.column,
                ));
            }
            plan.program.validate_lower_timeframes(tf)?;
        }
        Ok(())
    }

    /// Bound every child evaluation as well as the main formula. The ordinary
    /// per-kernel charge deliberately excludes independently metered children.
    pub fn streaming_tree_bytes(&self) -> usize {
        self.plans()
            .fold(self.streaming_budget_bytes(), |bytes, plan| {
                bytes.saturating_add(plan.program.streaming_budget_bytes())
            })
    }

    /// One entry per active context and mode, including nested dependencies.
    pub fn request_targets(&self) -> impl Iterator<Item = (&Target, usize)> {
        self.plans().flat_map(|p| {
            std::iter::once(&p.target)
                .chain(p.target.companion())
                .map(move |t| (t, p.program.recommended_warmup))
        })
    }
}

/// Endpoints are exclusive. next is the next expected primary opening time
/// and can skip a scheduled break. A missing constituent invalidates a rollup.
#[derive(Debug, Clone, Copy)]
pub struct Bucket {
    /// Opening of the aggregate target interval in UTC epoch milliseconds.
    pub start: i64,
    /// Exclusive end of the aggregate interval in UTC epoch milliseconds.
    pub end: i64,
    /// Exclusive end of this constituent bar in UTC milliseconds. Equality with
    /// `end` confirms the aggregate if all preceding constituents were present.
    pub close: i64,
    /// Expected next constituent opening in UTC milliseconds, accounting for breaks.
    pub next: i64,
}

/// A live feed is indexed after a frozen confirmed history. Each engine and
/// replay cursor reads independently. Losing data must not freeze the last
/// indicator value and make it appear current.
#[derive(Clone, Copy, Debug)]
pub enum Publication {
    /// A confirmed publication is available at this zero-based stream index.
    Ready(ConfirmedBar),
    /// No publication at this index yet. The cursor may retry later.
    Pending,
    /// The reader lost coverage at the supplied UTC millisecond. Stop carrying stale values.
    UnavailableSince(i64),
}

type Updates = Arc<dyn Fn(usize) -> Publication + Send + Sync>;

#[derive(Clone)]
enum Data {
    Local(Arc<dyn Fn(i64) -> Option<Bucket> + Send + Sync>),
    History {
        study_snapshot: bool,
        events: Arc<[ConfirmedBar]>,
        key: SeriesKey,
        updates: Option<Updates>,
        ticks: Option<developing::Journal>,
        live_clock: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
        close: Arc<dyn Fn(i64) -> Option<i64> + Send + Sync>,
    },
}

#[derive(Clone, Copy)]
enum Origin {
    Aggregate,
    Chart(Timeframe),
    UnknownSymbol,
}

#[derive(Clone)]
/// Host-provided chart aggregation rule or independent, timestamped source history.
/// Cloning a source shares its data. Bound formula instances keep their own cursors.
pub struct Source(Data, Origin);

impl Source {
    /// Only the study resolver should opt in, after admitting the series into
    /// the shared, hashed snapshot. Ordinary scan resolvers stay chart-local.
    pub fn into_study_snapshot(mut self) -> Self {
        if let Data::History { study_snapshot, .. } = &mut self.0 {
            *study_snapshot = true;
        }
        self
    }

    pub(super) fn frozen_chart(self) -> Result<Self, String> {
        if matches!(
            (&self.0, self.1),
            (
                Data::Local(_)
                    | Data::History {
                        study_snapshot: true,
                        updates: None,
                        ticks: None,
                        live_clock: None,
                        ..
                    },
                Origin::Chart(_)
            )
        ) {
            Ok(self)
        } else {
            Err("Historical REQUEST requires a chart bucket or a frozen confirmed feed".into())
        }
    }

    /// Build a local aggregate by mapping constituent openings in UTC milliseconds
    /// to target buckets. Return `None` for an opening outside the calendar.
    /// Use [Self::chart] when the caller period is needed for clock validation.
    pub fn aggregate(bucket: impl Fn(i64) -> Option<Bucket> + Send + Sync + 'static) -> Self {
        Self(Data::Local(Arc::new(bucket)), Origin::Aggregate)
    }

    /// Supply the chart interval so equal-timeframe array requests can be
    /// distinguished from invalid attempts to use an aggregated higher bar.
    pub fn chart(
        primary: Timeframe,
        bucket: impl Fn(i64) -> Option<Bucket> + Send + Sync + 'static,
    ) -> Self {
        Self(Data::Local(Arc::new(bucket)), Origin::Chart(primary))
    }

    /// A provider explicitly rejected the instrument. Never synthesize
    /// this result from a timeout, lack of permission or an empty interval.
    pub fn unknown_symbol() -> Self {
        Self(Data::Local(Arc::new(|_| None)), Origin::UnknownSymbol)
    }

    /// A feed of confirmed source candles, including publication delays.
    /// The resolver supplies the exact action selection requested by the
    /// target. Splits and dividends share a forward anchor, not a price column.
    /// Bindings are explicit. The host must never fall back to another interval.
    pub fn history(
        target: &Target,
        primary: &SymbolId,
        primary_tf: Timeframe,
        key: &SeriesKey,
        events: Arc<[ConfirmedBar]>,
        close: impl Fn(i64) -> Option<i64> + Send + Sync + 'static,
    ) -> Result<Self, String> {
        if (target.symbol.is_empty() && *primary != key.symbol)
            || !target.matches_symbol(&key.symbol)
            || target.timeframe.unwrap_or(primary_tf) != key.timeframe
            || key.provider.trim().is_empty()
        {
            return Err("Wrong symbol, timeframe or provider for REQUEST".into());
        }
        if target.adjustment == Some(PriceAdjustment::Unadjusted)
            && key.adjustment != crate::model::AdjustmentMode::None
        {
            return Err("REQUEST needs unadjusted history".into());
        }
        if matches!(
            target.adjustment,
            Some(PriceAdjustment::Splits | PriceAdjustment::Dividends)
        ) && key.symbol.market != crate::model::Market::Crypto
            && key.adjustment != crate::model::AdjustmentMode::Qfq
        {
            return Err("REQUEST needs forward prices from the requested corporate actions".into());
        }
        if target.hours.is_some()
            && key.session != target.history_session(&key.symbol, key.timeframe)?
        {
            return Err("Wrong session for REQUEST".into());
        }
        let mut last = None;
        for &event in events.iter() {
            if !accepts(key, last, event) {
                return Err("REQUEST history needs ordered, non-overlapping candles with matching session and adjustment".into());
            }
            last = Some(event);
        }
        Ok(Self(
            Data::History {
                study_snapshot: false,
                events,
                key: key.clone(),
                updates: None,
                ticks: None,
                live_clock: None,
                close: Arc::new(close),
            },
            Origin::Chart(primary_tf),
        ))
    }

    /// Reuse a validated feed and its subscription under another caller.
    /// The publication cursor remains per evaluator.
    pub fn with_parent_clock(
        mut self,
        tf: Timeframe,
        clock: impl Fn(i64) -> Option<i64> + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let Data::History { close, .. } = &mut self.0 else {
            return Err("Only independent feeds can be retimed".into());
        };
        *close = Arc::new(clock);
        self.1 = Origin::Chart(tf);
        Ok(self)
    }

    /// Live previews can use only events received by this instant. Offline
    /// users omit this clock and pass a recorded cutoff to preview_at.
    pub fn with_live_clock(mut self, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        if let Data::History { live_clock, .. } = &mut self.0 {
            *live_clock = Some(Arc::new(now));
        }
        self
    }

    /// Attach an append-only stream of confirmed events, starting at index 0.
    /// A late replacement is allowed only for the most recent source candle.
    pub fn follow(
        mut self,
        read: impl Fn(usize) -> Publication + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let Data::History { updates, .. } = &mut self.0 else {
            return Err("Only independent histories can attach a live feed".into());
        };
        *updates = Some(Arc::new(read));
        Ok(self)
    }
}

fn accepts(key: &SeriesKey, previous: Option<ConfirmedBar>, event: ConfirmedBar) -> bool {
    if event.adjustment() != key.adjustment || key.session.is_some_and(|s| s != event.session()) {
        return false;
    }
    let Some(prev) = previous else {
        return true;
    };
    event.arrival() >= prev.arrival()
        && (event.bar().time >= prev.close_ms()
            || (event.bar().time == prev.bar().time
                && event.close_ms() == prev.close_ms()
                && event.session() == prev.session()))
}

/// Host callback to bind each active target to a concrete source or report a reason for rejection.
pub type Resolver<'a> = dyn Fn(&Target) -> Result<Source, String> + 'a;

#[derive(Clone, Default, Debug)]
struct Cursor {
    synthetic: Option<Box<synthetic::Clock>>,
    prepared: bool,
    end: Option<(i64, bool)>,
    stream: bool,
    staged: Option<Bar>,
    skip: usize,
    partial: Option<(Bar, i64)>,
    next: usize,
    ticks: developing::Ticks,
    first_open: Option<i64>,
    pending: Option<(ConfirmedBar, Phase)>,
    since_open: bool,
    opening: Option<Box<IndicatorPoint>>,
    latest: Option<IndicatorPoint>,
}

fn list_register(program: &CompiledFormula, id: u8) -> Option<usize> {
    program
        .ops
        .iter()
        .position(|op| matches!(op, IrOp::List {request:Some(slot),..} if *slot == id))
}

/// One write replaces a specific element, including the last candle's
/// revision. Reset also represents the empty array on a bar without data.
#[derive(Clone, Copy)]
pub(super) enum ListEvent {
    Missing,
    Reset([u16; 2]),
    Write(usize, f64),
    Truncate(usize),
    Child(usize, Option<[u16; 2]>),
    ChildWrite(usize, usize, f64),
}

// Only literals share a stable ID. A negative text handle is meaningful
// on its own clock until the point is packed. Re-intern the actual text
// in the receiving event (committed, accepted tick or read-only preview).
fn receive(point: &IndicatorPoint, i: usize, intern: &mut dyn FnMut(&str) -> f64) -> f64 {
    point.text_at(i).map_or(point.as_slice()[i], intern)
}

#[derive(Clone, Copy)]
struct IntrabarColumn {
    root: usize,
    slot: usize,
    collection: bool,
}

struct Intrabars<'a> {
    first_intrabar: bool,
    outputs: &'a [IntrabarColumn],
    start: i64,
    last: Option<(i64, usize)>,
    count: usize,
    write: &'a mut dyn FnMut(usize, ListEvent),
    intern: &'a mut dyn FnMut(&str) -> f64,
}

impl Intrabars<'_> {
    fn reset(&mut self) {
        for &IntrabarColumn { root, .. } in self.outputs {
            (self.write)(root, ListEvent::Reset([0, 0]));
        }
    }
    fn withdraw(&mut self, time: i64) {
        if let Some((_, start)) = self.last.filter(|(t, _)| *t == time) {
            self.count = start;
            self.last = None;
            for column in self.outputs {
                (self.write)(column.root, ListEvent::Truncate(self.count));
            }
        }
    }
    fn observe(&mut self, time: i64, point: &IndicatorPoint, additional: bool) {
        if time < self.start || self.outputs.is_empty() {
            return;
        }
        if self.last.is_none_or(|(t, _)| t != time) {
            self.last = Some((time, self.count));
            self.count += 1;
        } else if additional {
            self.count += 1;
        }
        for &IntrabarColumn {
            root,
            slot,
            collection,
        } in self.outputs
        {
            let row = self.count - 1;
            if collection {
                collections::import_snapshot(
                    Some(point),
                    slot,
                    root,
                    Some(row),
                    self.write,
                    self.intern,
                );
            } else {
                (self.write)(
                    root,
                    ListEvent::Write(row, receive(point, slot, self.intern)),
                );
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Session {
    error_slot: Option<u8>,
    pub(super) fault: Option<Failure>,
    first_intrabar: bool,
    live: bool,
    staged_tick: bool,
    history_limit: Option<usize>,
    needs_snapshot: bool,
    needs_end: bool,
    pub(super) has_tick_state: bool,
    has_open: bool,
    current_open: bool,
    source: Source,
    cross: Option<Box<rates::Cross>>,
    opening_rate: Option<Box<rates::OpeningRate>>,
    engine: FormulaStreamingIndicator,
    cursor: Cursor,
    // Primary register, target output, publication policy.
    outputs: Vec<(usize, usize, Merge)>,
    // Whole list snapshots and scalar intrabars have different clocks.
    snapshots: Vec<(usize, usize, Merge)>,
    // Target tuple columns mapped to ordinary mutable LIST allocation sites.
    lists: Vec<IntrabarColumn>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestSession")
            .field("outputs", &self.outputs)
            .field("cursor", &self.cursor)
            .finish_non_exhaustive()
    }
}

// Script-level errors have a caller check at their slot. A resource
// failure can also occur in a target with no script-level checks.
pub(super) type Failure = (Option<u8>, Arc<super::FormulaRuntimeError>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Check {
    Target,
    Symbol,
    Timeframe,
    Currency,
}

/// Missing feeds are a property of the bound program. An ordinary missing
/// bar or an unavailable fixing does not make a symbol invalid.
#[derive(Default, Debug, Clone, Copy)]
pub(super) struct InvalidRequests {
    symbols: SlotMask,
    periods: SlotMask,
}

impl InvalidRequests {
    fn record(&mut self, plan: &Plan, higher: bool) {
        let bits = if higher {
            &mut self.periods
        } else {
            &mut self.symbols
        };
        for &(slot, _) in &plan.slots {
            *bits |= slot_bit(slot);
        }
    }

    pub(super) fn message(self, slot: u8, kind: Check) -> Option<&'static str> {
        let bit = slot_bit(slot);
        match kind {
            Check::Timeframe if self.periods & bit != 0 => {
                Some("REQUEST_LOWER timeframe exceeds the caller interval")
            }
            Check::Symbol if self.symbols & bit != 0 => Some("Unknown REQUEST_LOWER symbol"),
            Check::Currency if self.symbols & bit != 0 => Some("Unavailable currency pair"),
            _ => None,
        }
    }
}

impl Session {
    pub(super) fn has_full_window(&self) -> bool {
        self.engine.has_full_window()
    }

    pub(super) fn diagnostics(&self) -> super::runtime::FormulaDiagnostics {
        self.engine.diagnostics()
    }

    fn failure(&self, point: Option<&IndicatorPoint>) -> Option<Failure> {
        let crate::IndicatorValues::Failed(error) = &point?.values else {
            return None;
        };
        Some((self.error_slot, error.clone()))
    }

    pub fn bind(
        program: &CompiledFormula,
        clock: Option<super::parser::context::Clock<'_>>,
        resolve: &Resolver<'_>,
    ) -> Result<(Vec<Self>, InvalidRequests), FormulaError> {
        let mut invalid = InvalidRequests::default();
        let mut slots = None;
        let mut sessions = Vec::with_capacity(program.requests.len());
        for plan in &program.requests {
            // A projected rate remains a feed dependency but its cursor
            // is owned by the publishing session, not the shifted child.
            if matches!(plan.target.rate, Some(Rate::AtBoundary)) {
                continue;
            }
            if plan.target.symbol_policy == SymbolPolicy::Invalid {
                // bind_rate replaces each unit conversion with a literal.
                // It requires no feed, but it is a valid pair.
                if plan.target.rate.is_some() {
                    let used = *slots.get_or_insert_with(|| active_slots(&program.ops));
                    if !plan
                        .slots
                        .iter()
                        .any(|(slot, _)| used & slot_bit(*slot) != 0)
                    {
                        continue;
                    }
                }
                invalid.record(plan, false);
                continue;
            }
            if clock.is_some_and(|clock| plan.target.skip_for(clock.current.1)) {
                invalid.record(plan, true);
                continue;
            }
            let mut source = resolve(&plan.target)
                .map_err(|why| FormulaError::new(why, plan.line, plan.column))?;
            match source.1 {
                Origin::UnknownSymbol if plan.target.ignores_invalid_symbol() => {
                    invalid.record(plan, false);
                    continue;
                }
                Origin::UnknownSymbol => {
                    return Err(FormulaError::new(
                        format!("Unknown REQUEST symbol {}", plan.target.symbol),
                        plan.line,
                        plan.column,
                    ))
                }
                Origin::Chart(tf) if plan.target.skip_for(tf) => {
                    invalid.record(plan, true);
                    continue;
                }
                _ => {}
            }
            let cross = if let Some((peer, invert)) = &plan.target.second_rate {
                let other =
                    resolve(peer).map_err(|why| FormulaError::new(why, plan.line, plan.column))?;
                if matches!(other.1, Origin::UnknownSymbol) && peer.ignores_invalid_symbol() {
                    invalid.record(plan, false);
                    continue;
                }
                if !matches!(source.0, Data::History { .. })
                    || !matches!(other.0, Data::History { .. })
                {
                    return Err(FormulaError::new(
                        "A cross rate requires two confirmed daily histories",
                        plan.line,
                        plan.column,
                    ));
                }
                let Merge::Rate { inverse } = plan.slots[0].1 else {
                    unreachable!()
                };
                Some(Box::new(rates::Cross::new(other, [inverse, *invert])))
            } else {
                None
            };
            // The standalone streaming API can also receive the caller
            // interval from its resolver, without an explicit chart symbol.
            let mut resolved;
            let plan = if plan.lookahead() {
                let Origin::Chart(tf) = source.1 else {
                    return Err(FormulaError::new(
                        "barmerge.lookahead_on needs a known chart interval",
                        plan.line,
                        plan.column,
                    ));
                };
                resolved = plan.clone();
                resolved.bind_lookahead(tf)?;
                &resolved
            } else {
                plan
            };
            let current_open = plan
                .slots
                .iter()
                .any(|(_, mode)| matches!(mode, Merge::CurrentOpen { .. }));
            if current_open
                && (!matches!(source.0, Data::Local(_)) || plan.target.candles.is_some())
            {
                return Err(FormulaError::new(
                    "Current opening values need a regular target built from chart bars. Confirmed history alone cannot supply a live open",
                    plan.line, plan.column,
                ));
            }
            let mut live = plan.delivery != Delivery::Confirmed;
            if let Data::History {
                study_snapshot,
                ticks,
                updates,
                live_clock,
                ..
            } = &mut source.0
            {
                if *study_snapshot && plan.delivery == Delivery::Pine {
                    live = false;
                }
                if !live {
                    *ticks = None;
                } else if updates.is_none() || ticks.is_none() || live_clock.is_none() {
                    return Err(FormulaError::new(
                        "External REQUEST LIVE requires a timestamped target subscription",
                        plan.line,
                        plan.column,
                    ));
                }
            }
            let mut snapshots = Vec::new();
            let mut lists = Vec::new();
            for (i, &(slot, merge)) in plan.slots.iter().enumerate() {
                if let Some(reg) = list_register(program, slot) {
                    let collection = matches!(
                        program.ops[reg],
                        IrOp::List {
                            kind: super::parser::lists::Kind::ChildLists { .. },
                            ..
                        }
                    );
                    if !collection && Export::at(&plan.program, i).is_some() {
                        snapshots.push((reg, i, merge));
                    } else {
                        lists.push(IntrabarColumn {
                            root: reg,
                            slot: i,
                            collection,
                        });
                    }
                }
            }
            let first_intrabar = plan.first_intrabar();
            if !lists.is_empty() || first_intrabar {
                let mode = if first_intrabar {
                    "LTF_FIRST"
                } else {
                    "REQUEST_LOWER"
                };
                let Origin::Chart(tf) = source.1 else {
                    return Err(FormulaError::new(
                        format!("{mode} needs a known chart interval"),
                        plan.line,
                        plan.column,
                    ));
                };
                let target_tf = plan.target.timeframe.unwrap_or(tf);
                if target_tf.duration_ms() > tf.duration_ms()
                    || (matches!(source.0, Data::Local(_)) && tf != target_tf)
                {
                    return Err(FormulaError::new(
                        format!("{mode} needs equal or lower timeframe data"),
                        plan.line,
                        plan.column,
                    ));
                }
            }
            let spec = IndicatorSpec::Custom {
                formula_id: "request".into(),
                formula_hash: program.source_hash.clone(),
                params: Vec::new(),
                typed_params: Vec::new(),
                warmup_bars: plan.program.recommended_warmup,
            };
            let child = clock.map(|parent| {
                let current = match &source.0 {
                    Data::History { key, .. } => (&key.symbol, key.timeframe),
                    Data::Local(_) => (
                        parent.current.0,
                        plan.target.timeframe.unwrap_or(parent.current.1),
                    ),
                };
                let session = match &source.0 {
                    Data::History { key, .. } => key.session,
                    Data::Local(_) if current.1 == parent.current.1 => parent.session,
                    // Local downsampling builds cash candles from the regular session.
                    Data::Local(_) => Some(crate::model::SessionKind::Regular),
                };
                Clock {
                    current,
                    candles: plan.target.candles,
                    adjustment: plan.target.adjustment,
                    session,
                    ..parent
                }
            });
            let mut engine = FormulaStreamingIndicator::with_clock(
                spec,
                Arc::clone(&plan.program),
                child,
                resolve,
            )?;
            if plan.target.candles == Some(Candles::HeikinAshi) {
                engine.use_heikin_ashi();
            }
            let outputs: Vec<_> = plan
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, &(slot, merge))| {
                    program
                        .ops
                        .iter()
                        .position(|op| *op == IrOp::External(slot))
                        .map(|reg| (reg, i, merge))
                })
                .collect();
            let depth = match &source.0 {
                // An inherited local request sees its parent's lines directly.
                Data::Local(_) if plan.target.parent().is_some_and(Target::has_sparse_clock) => {
                    None
                }
                _ => plan.target.synthetic_kind(),
            };
            let needs_end = engine.uses_history_end(true);
            let error_slot = plan.slots.first().map(|p| p.0).filter(|first| {
                program
                    .ops
                    .iter()
                    .any(|op| matches!(op, IrOp::RequestCheck { slot, kind: Check::Target, .. } if slot == first))
            });
            sessions.push(Self {
                error_slot,
                fault: None,
                first_intrabar,
                live,
                staged_tick: false,
                needs_end,
                history_limit: plan.history_limit,
                needs_snapshot: needs_end
                    || plan.history_limit.is_some()
                    || engine.requests.iter().any(|r| r.needs_snapshot),
                current_open,
                has_open: outputs.iter().chain(&snapshots).any(|o| o.2.at_open()),
                snapshots,
                has_tick_state: live && engine.needs_target_ticks(),
                source,
                cross,
                opening_rate: rates::OpeningRate::bind(plan, resolve)?,
                engine,
                cursor: Cursor::with_kind(depth),
                outputs,
                lists,
            });
        }
        Ok((sessions, invalid))
    }

    // A replay must keep the last completed target reversible: a fork
    // may end partway through the following target. Retain one candle,
    // never a second history or another persistent engine.
    pub(super) fn mark_stream(&mut self, active: bool) {
        if self.needs_end {
            self.cursor.stream = active;
            if active {
                self.cursor.end = None;
            }
            for child in &mut self.engine.requests {
                child.mark_stream(active);
            }
        }
    }

    pub(super) fn uses_history_end(&self, closed: bool) -> bool {
        self.needs_end
            && (closed || self.cursor.synthetic.is_some() || self.engine.uses_history_end(false))
    }

    pub fn reset(&mut self) {
        self.cursor = Cursor::with_kind(self.cursor.synthetic_kind());
        if let Some(cross) = &mut self.cross {
            cross.reset();
        }
        if let Some(rate) = &mut self.opening_rate {
            rate.reset();
        }
        self.staged_tick = false;
        self.fault = None;
        self.engine.reset();
    }

    // A tick always replaces just the current constituent. Neither a quote
    // nor a read-only trial is appended to the confirmed OHLCV accumulator.
    fn developing(&self, bar: &Bar) -> Option<Group> {
        let Data::Local(bucket) = &self.source.0 else {
            return None;
        };
        let mut current = Cursor {
            partial: self.cursor.partial,
            ..Default::default()
        };
        current
            .rollup(*bar, bucket(bar.time))
            .map(Group::last)
            .or_else(|| current.partial.map(|(sample, _)| sample))
            .and_then(|bar| self.cursor.project(bar))
    }

    fn seal_staged(&mut self, phase: Phase) {
        if let Some(previous) = self.cursor.staged.take() {
            self.cursor.latest = Some(self.engine.commit_at(&previous, phase));
        }
    }

    pub fn accept_tick(&mut self, bar: &Bar, received: Option<i64>) {
        self.staged_tick = false;
        if self.has_tick_state && matches!(self.source.0, Data::Local(_)) {
            self.prepare_opening(bar.time);
            self.seal_staged(Phase::HistoryEnd {
                closed_chart: false,
            });
            if let Some(sample) = self.developing(bar) {
                sample.accept(&mut self.engine, received);
            }
        }
    }

    /// Trials start at the last primary checkpoint, without advancing the
    /// committed child. Partial replay never consults the machine clock.
    pub fn preview_lists(
        &self,
        bar: &Bar,
        phase: Phase,
        mut write: impl FnMut(usize, ListEvent),
        intern: &mut dyn FnMut(&str) -> f64,
    ) -> Option<Failure> {
        if self.lists.is_empty() {
            return None;
        }
        let until = match &self.source.0 {
            Data::Local(_) => None,
            Data::History {
                live_clock, close, ..
            } => {
                let end = close(bar.time);
                phase
                    .cutoff()
                    .or_else(|| {
                        live_clock
                            .as_ref()
                            .map(|now| now())
                            .filter(|&now| end.is_some_and(|t| now < t))
                    })
                    .filter(|&now| now > bar.time)
            }
        };
        if let Some(until) = until {
            let mut trial = self.clone();
            trial.advance(bar, phase, Some(until), |_, _| {}, &mut write, intern);
            return trial.fault;
        } else {
            for &IntrabarColumn { root, .. } in &self.lists {
                write(root, ListEvent::Reset([0, 0]));
            }
        }
        self.fault.clone()
    }

    pub fn advance(
        &mut self,
        bar: &Bar,
        phase: Phase,
        as_of: Option<i64>,
        mut publish: impl FnMut(usize, f64),
        write: &mut dyn FnMut(usize, ListEvent),
        intern: &mut dyn FnMut(&str) -> f64,
    ) {
        if let Some(cross) = &mut self.cross {
            let value = cross.advance(&self.source, bar.time);
            for &(reg, _, _) in &self.outputs {
                publish(reg, value);
            }
            return;
        }
        self.prepare_opening(bar.time);
        let realtime = matches!(phase, Phase::Realtime { .. });
        self.cursor.first_open.get_or_insert(bar.time);
        let local = match &self.source.0 {
            Data::Local(bucket) => self.cursor.rollup(*bar, bucket(bar.time)),
            Data::History { .. } => None,
        };
        let begins = self.current_open
            && self.cursor.skip == 0
            && local
                .map(Group::last)
                .or_else(|| self.cursor.partial.map(|(b, _)| b))
                .is_some_and(|b| b.time == bar.time);
        if begins || local.is_some() || !matches!(phase, Phase::History) {
            let prior_phase = if self.cursor.synthetic.is_some()
                && local.is_none()
                && self.cursor.partial.is_none()
                && matches!(phase, Phase::HistoryEnd { .. })
            {
                phase
            } else if realtime || (local.is_none() && !begins) {
                Phase::HistoryEnd {
                    closed_chart: false,
                }
            } else {
                Phase::History
            };
            self.seal_staged(prior_phase);
        }
        let mut batch = Intrabars {
            first_intrabar: self.first_intrabar,
            outputs: &self.lists,
            start: bar.time,
            last: None,
            count: 0,
            write,
            intern,
        };
        batch.reset();
        // Consume any publications received during a break first. The
        // opening sample must be taken before this bar advances the target.
        let before = self.has_open
            && self.cursor.read_until(
                &self.source.0,
                &mut self.engine,
                bar.time,
                if realtime { phase } else { Phase::History },
                &mut batch,
            );
        if self.current_open && as_of.is_none() {
            if begins {
                self.cursor.opening = Some(Box::new(self.sample_open(bar, phase)));
            }
            self.fault = self.publish_opening(
                self.cursor.opening.as_deref(),
                begins,
                &mut publish,
                batch.intern,
            );
        } else if self.has_open && as_of.is_none() {
            let rate = self.opening_rate.as_mut().map_or(f64::NAN, |r| {
                r.at(bar.time, self.cursor.since_open || before)
            });
            self.emit_open(before, rate, &mut publish, batch.write, batch.intern);
            self.fault = self.failure(self.cursor.latest.as_ref());
        }
        let mut updated = false;
        let mut developing = None;
        match &self.source.0 {
            Data::Local(_) => {
                if let Some(group) = local {
                    let skip = self.cursor.skip.min(group.count);
                    self.cursor.skip -= skip;
                    for (i, sample) in group.bars().enumerate().skip(skip) {
                        let last = i + 1 == group.count;
                        let event = if realtime {
                            self.engine.target_phase(&sample, phase, true)
                        } else {
                            group.phase(self.cursor.historical_phase(sample.time, phase), i)
                        };
                        let point = if self.cursor.stream
                            && last
                            && matches!(event, Phase::History)
                            && self.uses_history_end(false)
                        {
                            self.cursor.staged = Some(sample);
                            self.engine.preview_close(&sample, event)
                        } else {
                            self.engine.commit_at(&sample, event)
                        };
                        batch.observe(sample.time, &point, i > skip);
                        if !self.first_intrabar || realtime || i == skip {
                            self.cursor.latest = Some(point);
                        }
                        updated = true;
                    }
                } else if self.live && phase.accepts_ticks() && self.cursor.skip == 0 {
                    if let Some(sample) = self
                        .cursor
                        .partial
                        .and_then(|(raw, _)| self.cursor.project(raw))
                    {
                        developing = Some(sample.accept(&mut self.engine, None));
                    }
                }
            }
            Data::History { close, .. } => {
                if let Some(now) = close(bar.time)
                    .map(|end| end.min(as_of.unwrap_or(end)))
                    .filter(|t| *t > bar.time)
                {
                    updated = self.cursor.read_until(
                        &self.source.0,
                        &mut self.engine,
                        now,
                        phase,
                        &mut batch,
                    );
                }
            }
        }
        if self.first_intrabar {
            updated = self
                .cursor
                .latest
                .as_ref()
                .is_some_and(|p| p.time >= bar.time);
        }
        self.cursor.since_open = updated;
        // A partial list replay only needs the intrabars. Interning
        // unrelated scalar strings would consume the preview quota.
        if as_of.is_some() {
            self.fault = self.failure(self.cursor.latest.as_ref());
            return;
        }
        let point = developing
            .as_ref()
            .or_else(|| self.external_point(phase, bar.time));
        self.write_snapshots(point, false, updated || before, write, intern);
        for &(reg, i, merge) in &self.outputs {
            if merge.at_open() {
                continue;
            }
            let value = point
                .filter(|_| updated || before || !merge.gaps())
                .map_or(f64::NAN, |point| receive(point, i, intern));
            publish(reg, value);
        }
        if !self.has_open {
            self.fault = self.failure(point);
        }
    }

    fn emit_open(
        &self,
        received: bool,
        conversion: f64,
        publish: &mut impl FnMut(usize, f64),
        write: &mut dyn FnMut(usize, ListEvent),
        intern: &mut dyn FnMut(&str) -> f64,
    ) {
        self.write_snapshots(
            self.cursor.latest.as_ref(),
            true,
            self.cursor.since_open || received,
            write,
            intern,
        );
        for &(reg, i, merge) in &self.outputs {
            if merge.at_open() {
                let value = self
                    .cursor
                    .latest
                    .as_ref()
                    .filter(|_| self.cursor.since_open || received || !merge.gaps())
                    .map_or(f64::NAN, |point| receive(point, i, intern));
                let value = match merge {
                    Merge::Rate { inverse } => rates::factor(value, inverse),
                    Merge::ConvertedOpen { .. } => value * conversion,
                    _ => value,
                };
                publish(reg, value);
            }
        }
    }

    fn preview_open(
        &self,
        time: i64,
        mut publish: impl FnMut(usize, f64),
        write: &mut dyn FnMut(usize, ListEvent),
        intern: &mut dyn FnMut(&str) -> f64,
    ) -> Option<Failure> {
        if let Some(cross) = &self.cross {
            let value = cross.preview(&self.source, time);
            for &(reg, _, _) in &self.outputs {
                publish(reg, value);
            }
            return None;
        }
        // Usually the last chart close and this open coincide. No clone
        // unless a new independent event is already available at the open.
        if !self.cursor.pending_at(&self.source.0, time) {
            let value = self.opening_rate.as_ref().map_or(f64::NAN, |rate| {
                if self.cursor.since_open {
                    rate.as_ref().clone().at(time, true)
                } else {
                    rate.value()
                }
            });
            self.emit_open(false, value, &mut publish, write, intern);
            return self.failure(self.cursor.latest.as_ref());
        }
        let mut fork = self.clone();
        fork.prepare_opening(time);
        let mut batch = Intrabars {
            first_intrabar: false,
            outputs: &[],
            start: time,
            last: None,
            count: 0,
            write: &mut |_, _| {},
            intern,
        };
        let opening = Phase::Realtime {
            first_update: true,
            confirmed: false,
            as_of: None,
            replay: false,
        };
        let received =
            fork.cursor
                .read_until(&fork.source.0, &mut fork.engine, time, opening, &mut batch);
        let rate = fork
            .opening_rate
            .as_mut()
            .map_or(f64::NAN, |r| r.at(time, fork.cursor.since_open || received));
        fork.emit_open(received, rate, &mut publish, write, intern);
        fork.failure(fork.cursor.latest.as_ref())
    }

    pub fn after_close(&self, mut clear: impl FnMut(usize)) {
        for &(reg, _, merge) in &self.outputs {
            if merge.gaps() {
                clear(reg);
            }
        }
    }
}

impl Cursor {
    fn pending_at(&self, data: &Data, time: i64) -> bool {
        let Data::History {
            events, updates, ..
        } = data
        else {
            return false;
        };
        if let Some(event) = events.get(self.next) {
            return event.available_ms() <= time;
        }
        updates
            .as_ref()
            .is_some_and(|read| match read(self.next - events.len()) {
                Publication::Ready(event) => event.available_ms() <= time,
                Publication::UnavailableSince(t) => t <= time,
                Publication::Pending => false,
            })
    }

    // Full snapshots know their final target timestamp, which may
    // precede the final chart bar. An isolated replay fork instead gets
    // the boundary of its current visible prefix.
    fn historical_phase(&self, time: i64, caller: Phase) -> Phase {
        match self.end {
            Some((t, closed_chart)) if t == time => Phase::HistoryEnd { closed_chart },
            None if matches!(caller, Phase::HistoryEnd { .. }) => caller,
            _ => Phase::History,
        }
    }

    // A publication can be replaced while it is the feed's latest bar.
    // Keep its original execution phase through later corrections, even
    // when a live event finally seals a historical candle.
    fn observe(
        &mut self,
        event: ConfirmedBar,
        revisable: bool,
        caller: Phase,
        engine: &mut FormulaStreamingIndicator,
        batch: &mut Intrabars<'_>,
    ) -> bool {
        let bar = event.bar();
        let first_open = *self.first_open.get_or_insert(batch.start);
        let mut phase =
            if matches!(caller, Phase::Realtime { .. }) && event.available_ms() > first_open {
                engine.target_phase(&bar, caller, true)
            } else {
                self.historical_phase(bar.time, caller)
            };
        if let Some((previous, previous_phase)) = self.pending.take() {
            if previous.bar().time == bar.time {
                if let Some(lines) = &mut self.synthetic {
                    batch.withdraw(bar.time);
                    if self.latest.as_ref().is_some_and(|p| p.time == bar.time) {
                        self.latest = lines.prior.take();
                    }
                }
                if !(self.stream && matches!(phase, Phase::HistoryEnd { .. })) {
                    phase = previous_phase;
                }
            } else {
                self.seal_publication(previous, previous_phase, engine);
            }
        }
        let provisional = revisable || self.stream;
        if provisional {
            self.pending = Some((event, phase));
            if let Some(state) = &mut self.synthetic {
                state.prior = self.latest.clone();
            }
        }
        let Some(point) = self.evaluate_group(bar, phase, engine, Some(batch), provisional) else {
            return false;
        };
        // Advance every child even when publishing just one. On history,
        // keep the first within the parent, including any revisions of it.
        // Realtime and partial replay follow the latest visible child.
        if !batch.first_intrabar
            || (bar.time >= batch.start
                && (matches!(caller, Phase::Realtime { .. })
                    || self
                        .latest
                        .as_ref()
                        .is_none_or(|p| p.time < batch.start || p.time == bar.time)))
        {
            self.latest = Some(point);
        }
        true
    }

    fn seal_publication(
        &mut self,
        event: ConfirmedBar,
        phase: Phase,
        engine: &mut FormulaStreamingIndicator,
    ) {
        self.evaluate_group(event.bar(), phase, engine, None, false);
    }

    fn read_until(
        &mut self,
        data: &Data,
        engine: &mut FormulaStreamingIndicator,
        now: i64,
        caller: Phase,
        batch: &mut Intrabars<'_>,
    ) -> bool {
        let Data::History {
            events,
            key,
            updates,
            ..
        } = data
        else {
            return false;
        };
        let mut first_change = None;
        let phase = |cursor: &Cursor| {
            if matches!(caller, Phase::HistoryEnd { .. })
                && cursor.end.is_none()
                && cursor.pending_at(data, now)
            {
                Phase::History
            } else {
                caller
            }
        };
        let cursor = self;
        if cursor.ticks.failed {
            return false;
        }
        while let Some(event) = events.get(cursor.next).filter(|v| v.available_ms() <= now) {
            cursor.next += 1;
            let source = event.bar();
            // A revision replaces the candle without advancing the
            // recursive state twice. Only the final version commits.
            let revisable = events
                .get(cursor.next)
                .map_or(updates.is_some(), |v| v.bar().time == source.time);
            if cursor.observe(*event, revisable, phase(cursor), engine, batch) {
                first_change.get_or_insert(source.time);
            }
        }
        if let Some(read) = updates.as_ref().filter(|_| cursor.next >= events.len()) {
            loop {
                let group = cursor.next - events.len();
                // Read the publication first so a concurrently arriving
                // close cannot overtake the ticks in its own group.
                let publication = read(group);
                if caller.accepts_ticks() && !cursor.drain_ticks(data, engine, group, now) {
                    cursor.fail();
                    batch.reset();
                    break;
                }
                let event = match publication {
                    Publication::Pending => break,
                    Publication::UnavailableSince(t) => {
                        if t <= now {
                            cursor.fail();
                            batch.reset();
                        }
                        break;
                    }
                    Publication::Ready(event) if event.available_ms() > now => break,
                    Publication::Ready(event) => event,
                };
                let candle = event.bar();
                let previous = cursor.pending.map(|(prev, _)| prev).or(cursor.ticks.sealed);
                if !accepts(key, previous, event)
                    || !cursor.ticks.close(event)
                    || cursor
                        .ticks
                        .sealed
                        .is_some_and(|v| v.bar().time == candle.time && v.bar() != candle)
                {
                    cursor.fail();
                    batch.reset();
                    break;
                }
                cursor.next += 1;
                if previous.is_some_and(|p| p.bar() == candle) {
                    continue;
                }
                if cursor.observe(event, true, phase(cursor), engine, batch) {
                    first_change.get_or_insert(candle.time);
                }
            }
        }
        // A correction can retract the only line in this batch. The held
        // value from an earlier batch must not be emitted as a new event.
        let updated = first_change.is_some_and(|time| {
            cursor.synthetic.is_none() || cursor.latest.as_ref().is_some_and(|p| p.time >= time)
        });
        if cursor.stream && !updated && matches!(caller, Phase::HistoryEnd { .. }) {
            // A closed replay endpoint can fall in a market break.
            if let Some((event, stored)) = &mut cursor.pending {
                if matches!(*stored, Phase::History)
                    && cursor
                        .latest
                        .as_ref()
                        .is_some_and(|p| p.time == event.bar().time)
                {
                    *stored = caller;
                    let raw = event.bar();
                    cursor.latest = cursor.evaluate_group(raw, caller, engine, None, true);
                }
            }
        }
        if cursor.stream && matches!(caller, Phase::HistoryEnd { closed_chart: true }) {
            if let Some(endpoint) = cursor
                .synthetic
                .as_ref()
                .and_then(|lines| lines.endpoint.as_ref())
            {
                if cursor
                    .latest
                    .as_ref()
                    .is_some_and(|p| p.time == endpoint.time)
                {
                    cursor.latest = Some(endpoint.clone());
                }
            }
        }
        updated
    }
}

/// Opening samples and developing results override the prior committed
/// registers during a preview. The preview owns no persistent state.
pub(super) struct Preview {
    pub(super) failures: Vec<Failure>,
    mask: SlotMask,
    values: [f64; MAX_RESULTS],
}

impl Preview {
    pub fn from_sessions(
        sessions: &[Session],
        ops: &[IrOp],
        bar: &Bar,
        phase: Phase,
        write: &mut dyn FnMut(usize, ListEvent),
        intern: &mut dyn FnMut(&str) -> f64,
    ) -> Option<Self> {
        if !sessions
            .iter()
            .any(|s| s.live || s.has_open || s.fault.is_some() || !s.snapshots.is_empty())
        {
            return None;
        }
        let mut overlay = Self {
            failures: Vec::new(),
            mask: 0,
            values: [f64::NAN; MAX_RESULTS],
        };
        let mut put = |reg: usize, value: f64| {
            let IrOp::External(slot) = ops[reg] else {
                unreachable!("request register")
            };
            overlay.mask |= slot_bit(slot);
            overlay.values[(slot - SLOT_BASE) as usize] = value;
        };
        for session in sessions {
            // A pure trial immediately following a forward replay can
            // still have a provisional target close. Do not advance it.
            let mut fork;
            let session = if session.cursor.staged.is_some() && (session.live || session.has_open) {
                fork = session.clone();
                fork.seal_staged(Phase::HistoryEnd {
                    closed_chart: false,
                });
                &fork
            } else {
                session
            };
            if session.current_open {
                let starts = session.cursor.skip == 0
                    && session
                        .developing(bar)
                        .is_some_and(|g| g.last().time == bar.time);
                let trial = starts.then(|| session.sample_open(bar, phase));
                let point = trial.as_ref().or(session.cursor.opening.as_deref());
                overlay
                    .failures
                    .extend(session.publish_opening(point, starts, &mut put, intern));
            } else if session.has_open {
                overlay
                    .failures
                    .extend(session.preview_open(bar.time, &mut put, write, intern));
            } else if !session.live && session.lists.is_empty() {
                overlay.failures.extend(session.fault.clone());
            }
            if !session.live {
                session.write_snapshots(
                    session.cursor.latest.as_ref(),
                    false,
                    false,
                    write,
                    intern,
                );
                continue;
            }
            let mut trial;
            let sample;
            let point = match &session.source.0 {
                Data::Local(_) => {
                    sample = session
                        .developing(bar)
                        .map(|current| current.preview(&session.engine, phase));
                    sample.as_ref().or(session.cursor.latest.as_ref())
                }
                Data::History { .. } if session.staged_tick => {
                    session.external_point(phase, bar.time)
                }
                Data::History { .. } => {
                    trial = session.clone();
                    trial.sample_external(bar, phase);
                    trial.external_point(phase, bar.time)
                }
            };
            if !session.has_open {
                overlay.failures.extend(session.failure(point));
            }
            session.write_snapshots(point, false, true, write, intern);
            for &(reg, i, _) in &session.outputs {
                put(reg, point.map_or(f64::NAN, |p| receive(p, i, intern)));
            }
        }
        Some(overlay)
    }

    #[inline]
    pub fn value(&self, op: &IrOp) -> Option<f64> {
        let IrOp::External(slot) = *op else {
            return None;
        };
        let index = slot.checked_sub(SLOT_BASE)?;
        (self.mask & (1u128 << index) != 0).then(|| self.values[index as usize])
    }
}

impl Cursor {
    fn rollup(&mut self, bar: Bar, bucket: Option<Bucket>) -> Option<Group> {
        let prior = self.partial.take();
        let bucket = bucket?;
        if bucket.start > bar.time
            || bar.time >= bucket.close
            || bucket.close > bucket.end
            || !bar.valid_observation()
        {
            return None;
        }
        let candle = if bucket.start == bar.time {
            bar
        } else {
            let (mut aggregate, expected) = prior?;
            if aggregate.time != bucket.start || expected != bar.time {
                return None;
            }
            aggregate.high = aggregate.high.max(bar.high);
            aggregate.low = aggregate.low.min(bar.low);
            aggregate.close = bar.close;
            aggregate.volume += bar.volume;
            aggregate
        };
        if bucket.close == bucket.end {
            return candle
                .valid_observation()
                .then_some(candle)
                .and_then(|bar| self.confirm(bar));
        }
        if bucket.next >= bucket.close && bucket.next < bucket.end {
            self.partial = Some((candle, bucket.next));
        }
        None
    }
}
