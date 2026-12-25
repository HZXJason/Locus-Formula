//! One source close may produce no event, one line, or several bricks.
//! Keep the generating interval's time for every event. Their order inside
//! that interval is a sequence number, never an invented market timestamp.
use super::{
    line_break::Lines, Bar, Candles, Cursor, FormulaStreamingIndicator as Engine, IndicatorPoint,
    Intrabars, Phase, Target,
};
use crate::formula::parser::MAX_FORMULA_PERIOD;
use crate::smoothing::RangeScale;

impl Target {
    pub(super) fn synthetic_kind(&self) -> Option<Candles> {
        self.candles.filter(|kind| *kind != Candles::HeikinAshi)
    }

    /// Whether one source bar can yield zero or multiple generated candles.
    pub fn has_sparse_clock(&self) -> bool {
        self.synthetic_kind().is_some()
    }

    /// Whether this target continues the exact sparse transformation of its parent.
    pub fn inherits_sparse_clock(&self) -> bool {
        self.parent()
            .is_some_and(|p| p.has_sparse_clock() && p.candles == self.candles)
    }

    pub(super) fn source_seed(&self) -> usize {
        if self.inherits_sparse_clock() {
            return 0;
        }
        match self.candles {
            Some(
                Candles::Renko {
                    size, atr: true, ..
                }
                | Candles::Kagi { size, atr: true }
                | Candles::PointFigure {
                    size, atr: true, ..
                },
            ) => size.value() as usize,
            Some(
                Candles::Renko { .. }
                | Candles::Kagi { .. }
                | Candles::PointFigure { .. }
                | Candles::LineBreak(_),
            ) => 1,
            _ => 0,
        }
    }

    pub(in crate::formula) fn synthetic_budget(&self) -> usize {
        // Two monotone queues for the clock and three snapshots.
        match self.candles {
            Some(Candles::LineBreak(n)) => 8 * usize::from(n) * size_of::<(u64, f64)>(),
            _ => 0,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct Run {
    start: i64,
    origin: f64,
    // Sign is the direction. Zero denotes the end of the runs.
    steps: i32,
    wick: f64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Group {
    raw: Bar,
    size: f64,
    // At most one straight run per source observation (O, H, L, C).
    runs: [Run; 4],
    pub count: usize,
}

impl Group {
    fn single(raw: Bar) -> Self {
        Self {
            raw,
            size: 0.,
            runs: [Run::default(); 4],
            count: 1,
        }
    }

    fn brick(&self, mut i: usize) -> Bar {
        if self.size == 0. {
            return self.raw;
        }
        for run in &self.runs {
            let width = run.steps.unsigned_abs() as usize;
            if i >= width {
                i -= width;
                continue;
            }
            let sign = i64::from(run.steps.signum());
            let n = run.start + sign * i as i64;
            let open = (n as f64).mul_add(self.size, run.origin);
            let close = ((n + sign) as f64).mul_add(self.size, run.origin);
            let wick = if i == 0 { run.wick } else { open };
            return Bar {
                open,
                high: open.max(close).max(wick),
                low: open.min(close).min(wick),
                close,
                volume: self.raw.volume / self.count as f64,
                ..self.raw
            };
        }
        unreachable!("brick index in group")
    }

    pub fn last(self) -> Bar {
        self.brick(self.count - 1)
    }

    pub fn bars(self) -> impl ExactSizeIterator<Item = Bar> {
        (0..self.count).map(move |i| self.brick(i))
    }
}

#[derive(Debug, Clone)]
struct PriceStep {
    value: f64,
    atr: Option<RangeScale>,
}

impl PriceStep {
    fn grid(&self, price: f64) -> Option<f64> {
        let n = price / self.value;
        if !n.is_finite() || n.abs() >= (1u64 << 50) as f64 {
            return None;
        }
        // A decimal multiple may be one or two ulps off its boundary.
        let nearest = n.round();
        Some(if (n - nearest).abs() <= 2. * f64::EPSILON * n.abs() {
            nearest
        } else {
            n
        })
    }

    fn new(size: f64, atr: bool) -> Self {
        Self {
            value: if atr { 0. } else { size },
            atr: atr.then(|| RangeScale::new(size as usize)),
        }
    }

    fn observe(&mut self, raw: Bar) {
        if let Some(atr) = &mut self.atr {
            let next = atr.push(&raw);
            if next.is_finite() && next > 0. {
                self.value = next;
            }
        }
    }
}

// A column stays mutable until the source first confirms a reversal.
// Its close is the prior extreme, its publication time is the reversal
// interval. No later observation can move a published column.
#[derive(Debug, Clone, Copy)]
struct Column {
    start: f64,
    end: f64,
    volume: f64,
}

impl Column {
    fn new(start: f64, end: f64, volume: f64) -> Self {
        Self { start, end, volume }
    }

    fn bar(self, time: i64) -> Bar {
        Bar {
            time,
            open: self.start,
            close: self.end,
            high: self.start.max(self.end),
            low: self.start.min(self.end),
            volume: self.volume,
        }
    }
}

#[derive(Debug, Clone)]
struct Kagi {
    step: PriceStep,
    line: Option<Column>,
}

impl Kagi {
    fn generate(&mut self, raw: Bar) -> Option<Group> {
        let line = self.line.as_mut()?;
        let price = raw.close;
        let rising = line.end > line.start;
        let waiting = line.end == line.start;
        let delta = price - line.end;
        let extends = if rising { delta > 0. } else { delta < 0. };
        // Compare decimal boundary prices with tolerance for subtraction.
        let eps = 2. * f64::EPSILON * line.end.abs().max(price.abs());
        let crosses = delta != 0. && delta.abs() + eps >= self.step.value;
        if !waiting && !extends && crosses {
            let event = line.bar(raw.time);
            *line = Column::new(line.end, price, raw.volume);
            return Some(Group::single(event));
        }
        if (waiting && crosses) || (!waiting && extends) {
            line.end = price;
        }
        line.volume += raw.volume;
        None
    }

    fn commit(&mut self, raw: Bar) -> Option<Group> {
        let closed = self.generate(raw);
        self.step.observe(raw);
        if self.line.is_none() && self.step.value > 0. {
            self.line = Some(Column::new(raw.close, raw.close, 0.));
        }
        closed
    }
}

#[derive(Debug, Clone)]
struct PointFigure {
    step: PriceStep,
    hl: bool,
    reversal: u32,
    // Track the side separately. Even a one-box column has a direction.
    direction: i8,
    line: Option<Column>,
}

impl PointFigure {
    // Return whole boxes from a column edge, with one anchored decimal
    // grid for fixed steps. No allocation or iteration per box.
    fn movement(&self, edge: f64, price: f64) -> Result<(i64, f64, f64), ()> {
        let (start, origin) = if self.step.atr.is_some() {
            (0., edge)
        } else {
            (self.step.grid(edge).ok_or(())?.round(), 0.)
        };
        let n = self.step.grid(price - origin).ok_or(())?;
        let end = if n > start { n.floor() } else { n.ceil() };
        let count = (end - start) as i64;
        if count == 0 {
            return Ok((0, edge, edge));
        }
        let first = (start + count.signum() as f64).mul_add(self.step.value, origin);
        let tip = end.mul_add(self.step.value, origin);
        if !first.is_finite() || !tip.is_finite() || first == edge || tip == edge {
            return Err(());
        }
        Ok((count, first, tip))
    }

    fn generate(&mut self, raw: Bar) -> Result<Option<Group>, ()> {
        let Some(mut line) = self.line else {
            return Ok(None);
        };
        let edge = line.end;
        // High/low construction tests continuation first. Only when
        // it fails may the other extreme reverse the column.
        let (n, first, tip) = if self.hl {
            let up = self.direction > 0 || (self.direction == 0 && raw.close >= edge);
            let (one, two) = if up {
                (raw.high, raw.low)
            } else {
                (raw.low, raw.high)
            };
            let preferred = self.movement(edge, one)?;
            if (up && preferred.0 > 0) || (!up && preferred.0 < 0) {
                preferred
            } else {
                self.movement(edge, two)?
            }
        } else {
            self.movement(edge, raw.close)?
        };
        let side = n.signum() as i8;
        let mut event = None;
        if side != 0
            && self.direction != 0
            && side != self.direction
            && n.unsigned_abs() >= u64::from(self.reversal)
        {
            event = Some(Group::single(line.bar(raw.time)));
            line = Column::new(first, tip, 0.);
            self.direction = side;
        } else if side != 0 && (self.direction == 0 || side == self.direction) {
            if self.direction == 0 {
                line.start = first;
            }
            self.direction = side;
            line.end = tip;
        }
        line.volume += raw.volume;
        self.line = Some(line);
        Ok(event)
    }

    fn commit(&mut self, raw: Bar) -> Result<Option<Group>, ()> {
        let closed = self.generate(raw)?;
        self.step.observe(raw);
        if self.line.is_none() && self.step.value > 0. {
            let seed = self.step.grid(raw.close).ok_or(())?.floor() * self.step.value;
            self.line = Some(Column::new(seed, seed, 0.));
        }
        Ok(closed)
    }
}

#[derive(Debug, Clone)]
struct Renko {
    step: PriceStep,
    wicks: bool,
    ohlc: bool,
    // The prior brick stays fixed even when the next step size changes.
    edge: Option<(f64, f64)>,
    // Opposing price extremes observed since the preceding run.
    low: f64,
    high: f64,
}

impl Renko {
    fn commit(&mut self, raw: Bar) -> Result<Option<Group>, ()> {
        // Only the last confirmed source ATR is known at this opening.
        // Price events never feed the volatility estimator themselves.
        let group = if self.edge.is_some() {
            self.generate(raw)?
        } else {
            None
        };
        self.step.observe(raw);
        if self.edge.is_none() && self.step.value > 0. {
            let seed = self.step.grid(raw.close).ok_or(())?.floor() * self.step.value;
            self.edge = Some((seed, seed));
        }
        Ok(group)
    }

    fn generate(&mut self, raw: Bar) -> Result<Option<Group>, ()> {
        // The raw bar alone cannot reveal the order of its extrema.
        // Visit the nearer one first. On a tie, visit the side opposite
        // the closing move first. Never interpolate future observations.
        let a = raw.high - raw.open;
        let b = raw.open - raw.low;
        let path = if a < b || (a == b && raw.close < raw.open) {
            [raw.open, raw.high, raw.low, raw.close]
        } else {
            [raw.open, raw.low, raw.high, raw.close]
        };
        let mut group = Group {
            raw,
            size: self.step.value,
            runs: [Run::default(); 4],
            count: 0,
        };
        let mut runs = 0;
        for &price in if self.ohlc { &path[..] } else { &path[3..] } {
            let (low, high) = self.edge.expect("seeded grid");
            let edge = if price >= high { high } else { low };
            // Traditional bricks stay on one global grid. An ATR run
            // starts exactly at the old body's edge, with its new size.
            let (origin, start) = if self.step.atr.is_some() {
                (edge, 0i64)
            } else {
                (0., self.step.grid(edge).ok_or(())?.round() as i64)
            };
            let n = self.step.grid(price - origin).ok_or(())?;
            let end = if price > high && n >= start as f64 + 1. {
                n.floor() as i64
            } else if price < low && n <= start as f64 - 1. {
                n.ceil() as i64
            } else {
                self.low = self.low.min(price);
                self.high = self.high.max(price);
                continue;
            };
            let count = end.abs_diff(start);
            if count > (MAX_FORMULA_PERIOD - group.count) as u64 {
                return Err(());
            }
            let direction = (end - start).signum();
            let open = (start as f64).mul_add(self.step.value, origin);
            let wick = if !self.wicks {
                open
            } else if direction > 0 {
                open.min(self.low)
            } else {
                open.max(self.high)
            };
            group.runs[runs] = Run {
                start,
                origin,
                steps: (end - start) as i32,
                wick,
            };
            group.count += count as usize;
            runs += 1;
            let a = (end as f64).mul_add(self.step.value, origin);
            let b = ((end - direction) as f64).mul_add(self.step.value, origin);
            if !a.is_finite() || !b.is_finite() || a == b {
                return Err(());
            }
            self.edge = Some((a.min(b), a.max(b)));
            self.low = f64::INFINITY;
            self.high = f64::NEG_INFINITY;
        }
        Ok((runs > 0).then_some(group))
    }
}

#[derive(Clone, Debug)]
enum Generator {
    Lines(Lines),
    Renko(Renko),
    Kagi(Kagi),
    PointFigure(PointFigure),
}

#[derive(Clone, Debug)]
pub(super) struct Clock {
    kind: Candles,
    generator: Generator,
    // A correction can withdraw the entire group. A replay can also stop
    // several raw intervals after a group, with no new price event.
    pub prior: Option<IndicatorPoint>,
    pub endpoint: Option<IndicatorPoint>,
}

impl Clock {
    pub fn new(kind: Candles) -> Self {
        let generator = match kind {
            Candles::LineBreak(depth) => Generator::Lines(Lines::new(depth)),
            Candles::PointFigure {
                size,
                atr,
                hl,
                reversal,
            } => Generator::PointFigure(PointFigure {
                step: PriceStep::new(size.value(), atr),
                hl,
                reversal,
                direction: 0,
                line: None,
            }),
            Candles::Kagi { size, atr } => Generator::Kagi(Kagi {
                step: PriceStep::new(size.value(), atr),
                line: None,
            }),
            Candles::Renko {
                size,
                atr,
                wicks,
                ohlc,
            } => Generator::Renko(Renko {
                step: PriceStep::new(size.value(), atr),
                wicks,
                ohlc,
                low: f64::INFINITY,
                high: f64::NEG_INFINITY,
                edge: None,
            }),
            Candles::HeikinAshi => unreachable!("dense candle transform"),
        };
        Self {
            kind,
            generator,
            prior: None,
            endpoint: None,
        }
    }

    fn project(&self, raw: Bar) -> Option<Group> {
        match &self.generator {
            Generator::Lines(s) => s.preview(raw).map(Group::single),
            Generator::PointFigure(s) => s.clone().generate(raw).ok().flatten(),
            Generator::Kagi(s) => s.clone().generate(raw),
            Generator::Renko(s) => {
                if s.edge.is_some() {
                    s.to_owned().generate(raw).ok().flatten()
                } else {
                    None
                }
            }
        }
    }

    fn commit(&mut self, raw: Bar) -> Result<Option<Group>, ()> {
        match &mut self.generator {
            Generator::Lines(s) => Ok(s.commit(raw).map(Group::single)),
            Generator::PointFigure(s) => s.commit(raw),
            Generator::Kagi(s) => Ok(s.commit(raw)),
            Generator::Renko(s) => s.commit(raw),
        }
    }
}

impl Cursor {
    pub(super) fn with_kind(kind: Option<Candles>) -> Self {
        Self {
            synthetic: kind.map(|k| Box::new(Clock::new(k))),
            ..Self::default()
        }
    }

    pub(super) fn synthetic_kind(&self) -> Option<Candles> {
        self.synthetic.as_ref().map(|s| s.kind)
    }

    pub(super) fn project(&self, raw: Bar) -> Option<Group> {
        match &self.synthetic {
            Some(state) if !self.ticks.failed => state.project(raw),
            Some(_) => None,
            None => Some(Group::single(raw)),
        }
    }

    pub(super) fn confirm(&mut self, raw: Bar) -> Option<Group> {
        let Some(state) = &mut self.synthetic else {
            return Some(Group::single(raw));
        };
        if self.ticks.failed {
            return None;
        }
        match state.commit(raw) {
            Ok(group) => group,
            Err(()) => {
                // An unrepresentable price or excessive jump invalidates
                // this clock. Never truncate a burst and continue from a
                // fabricated level.
                self.fail();
                None
            }
        }
    }
}

impl Group {
    // A provisional price can cross several thresholds, then retreat.
    // Compute the interior bricks on an isolated checkpoint and publish
    // just the developing edge. A one-event bar needs no fork.
    fn prefix(self, engine: &Engine, phase: Phase) -> Engine {
        let mut trial = engine.clone();
        for bar in self.bars().take(self.count - 1) {
            let event = trial.target_phase(&bar, phase, true);
            trial.commit_at(&bar, event);
        }
        trial
    }

    pub fn preview(self, engine: &Engine, phase: Phase) -> IndicatorPoint {
        let trial;
        let engine = if self.count == 1 {
            engine
        } else {
            trial = self.prefix(engine, phase);
            &trial
        };
        let bar = self.last();
        engine.preview_phase(&bar, engine.target_phase(&bar, phase, false))
    }

    pub fn accept(self, engine: &mut Engine, received: Option<i64>) -> IndicatorPoint {
        let bar = self.last();
        if self.count == 1 {
            return engine.accept_observed(&bar, received);
        }
        self.prefix(engine, engine.live_phase(&bar, false))
            .accept_observed(&bar, received)
    }

    pub fn phase(self, phase: Phase, index: usize) -> Phase {
        match phase {
            Phase::HistoryEnd { .. } if index + 1 < self.count => Phase::History,
            Phase::Realtime {
                confirmed,
                as_of,
                replay,
                ..
            } if index > 0 => Phase::Realtime {
                first_update: true,
                confirmed,
                as_of,
                replay,
            },
            _ => phase,
        }
    }
}

impl Cursor {
    // Revisions replace the full group, including any lower-timeframe
    // rows. Only sealing a group advances the durable clock.
    pub(super) fn evaluate_group(
        &mut self,
        raw: Bar,
        phase: Phase,
        engine: &mut Engine,
        mut batch: Option<&mut Intrabars<'_>>,
        provisional: bool,
    ) -> Option<IndicatorPoint> {
        let group = if provisional {
            self.project(raw)?
        } else {
            self.confirm(raw)?
        };
        let skip = self.skip.min(group.count);
        if !provisional {
            self.skip -= skip;
        }
        if skip == group.count {
            return None;
        }
        let first = batch.as_ref().is_some_and(|b| b.first_intrabar)
            && !matches!(phase, Phase::Realtime { .. });
        let mut fork;
        let target = if provisional && group.count - skip > 1 {
            fork = engine.clone();
            &mut fork
        } else {
            engine
        };
        let mut selected = None;
        for (i, bar) in group.bars().enumerate().skip(skip) {
            let event = group.phase(phase, i);
            let last = i + 1 == group.count;
            if last && !provisional && self.stream && matches!(event, Phase::History) {
                if let Some(state) = &mut self.synthetic {
                    state.endpoint =
                        Some(target.preview_close(&bar, Phase::HistoryEnd { closed_chart: true }));
                }
            }
            let point = if last && provisional {
                target.preview_close(&bar, event)
            } else {
                target.commit_at(&bar, event)
            };
            if let Some(b) = batch.as_deref_mut() {
                b.observe(bar.time, &point, i > skip);
            }
            if (first && i == skip) || (!first && last) {
                selected = Some(point);
            }
        }
        selected
    }
}
