//! Streaming execution for compiled formulas. Most window operations are
//! amortized O(1) per instruction. AVEDEV and series periods scan its bounded window.
//!
//! Enforces strict `update_live(&self, bar)` vs `commit_bar(&mut self, bar)` snapshot separation
//! using rolling window monoids and explicit, delayed state updates.

use super::parser::{
    eval_binary, eval_math_unary, is_truthy, BarField, CompiledFormula, IrOp, UnaryOp,
};
use crate::model::Bar;
use crate::series::window::{TwoStackWindow, WelfordMonoid, WindowMonoid};
use crate::series::{IndicatorPoint, IndicatorSpec, StreamingIndicator, MAX_INDICATOR_OUTPUTS};
use crate::smoothing::SeededMean;
use std::collections::VecDeque;
use std::ops::Index;
use std::sync::Arc;

mod bands;
mod batch;
mod commit;
mod display;
mod execution;
pub use display::ChartContextUsage;
mod heikin_ashi;
mod lists;
mod rolling;
mod strings;
mod windows;
use execution::Execution;
pub(super) use execution::Phase;

// ============================================================================
// Custom Formula Streaming Monoids (Zero-Drift O(1) Sliding Windows)
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct FiniteSumMonoid {
    total: usize,
    finite: usize,
    sum: f64,
}

impl FiniteSumMonoid {
    #[inline]
    fn single(x: f64) -> Self {
        if x.is_finite() {
            Self {
                total: 1,
                finite: 1,
                sum: x,
            }
        } else {
            Self {
                total: 1,
                finite: 0,
                sum: 0.0,
            }
        }
    }
}

impl WindowMonoid for FiniteSumMonoid {
    #[inline]
    fn identity() -> Self {
        Self {
            total: 0,
            finite: 0,
            sum: 0.0,
        }
    }

    #[inline]
    fn combine(l: Self, r: Self) -> Self {
        Self {
            total: l.total + r.total,
            finite: l.finite + r.finite,
            sum: l.sum + r.sum,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FiniteWeightedSumMonoid {
    total: usize,
    finite: usize,
    sum: f64,
    wsum: f64,
}

impl FiniteWeightedSumMonoid {
    #[inline]
    fn single(x: f64) -> Self {
        if x.is_finite() {
            Self {
                total: 1,
                finite: 1,
                sum: x,
                wsum: x,
            }
        } else {
            Self {
                total: 1,
                finite: 0,
                sum: 0.0,
                wsum: 0.0,
            }
        }
    }
}

impl WindowMonoid for FiniteWeightedSumMonoid {
    #[inline]
    fn identity() -> Self {
        Self {
            total: 0,
            finite: 0,
            sum: 0.0,
            wsum: 0.0,
        }
    }

    #[inline]
    fn combine(l: Self, r: Self) -> Self {
        Self {
            total: l.total + r.total,
            finite: l.finite + r.finite,
            sum: l.sum + r.sum,
            wsum: l.wsum + r.wsum + (l.total as f64) * r.sum,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ArgMaxMonoid {
    valid: bool,
    val: f64,
    idx: usize,
}

impl ArgMaxMonoid {
    #[inline]
    fn single(val: f64, idx: usize) -> Self {
        if val.is_finite() {
            Self {
                valid: true,
                val,
                idx,
            }
        } else {
            Self::identity()
        }
    }
}

impl WindowMonoid for ArgMaxMonoid {
    #[inline]
    fn identity() -> Self {
        Self {
            valid: false,
            val: f64::NEG_INFINITY,
            idx: 0,
        }
    }

    #[inline]
    fn combine(l: Self, r: Self) -> Self {
        if !l.valid {
            return r;
        }
        if !r.valid {
            return l;
        }
        // Tie-break to newer bar (right) to match TDX HHVBARS
        if r.val >= l.val {
            r
        } else {
            l
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ArgMinMonoid {
    valid: bool,
    val: f64,
    idx: usize,
}

impl ArgMinMonoid {
    #[inline]
    fn single(val: f64, idx: usize) -> Self {
        if val.is_finite() {
            Self {
                valid: true,
                val,
                idx,
            }
        } else {
            Self::identity()
        }
    }
}

impl WindowMonoid for ArgMinMonoid {
    #[inline]
    fn identity() -> Self {
        Self {
            valid: false,
            val: f64::INFINITY,
            idx: 0,
        }
    }

    #[inline]
    fn combine(l: Self, r: Self) -> Self {
        if !l.valid {
            return r;
        }
        if !r.valid {
            return l;
        }
        if r.val <= l.val {
            r
        } else {
            l
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct BoolCountMonoid {
    total: usize,
    true_count: usize,
}

impl BoolCountMonoid {
    #[inline]
    fn single(cond: f64) -> Self {
        Self {
            total: 1,
            true_count: usize::from(is_truthy(cond)),
        }
    }
}

impl WindowMonoid for BoolCountMonoid {
    #[inline]
    fn identity() -> Self {
        Self {
            total: 0,
            true_count: 0,
        }
    }

    #[inline]
    fn combine(l: Self, r: Self) -> Self {
        Self {
            total: l.total + r.total,
            true_count: l.true_count + r.true_count,
        }
    }
}

// ============================================================================
// Per-Op Streaming State Enum
// ============================================================================

#[derive(Debug)]
struct HistoryRing {
    cap: usize,
    buf: VecDeque<f64>,
}

impl HistoryRing {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            buf: VecDeque::with_capacity(cap),
        }
    }
}

impl Clone for HistoryRing {
    fn clone(&self) -> Self {
        let mut ring = Self::new(self.cap);
        ring.buf.extend(self.buf.iter().copied());
        ring
    }
}

#[derive(Debug, Clone)]
enum OpState {
    // The book is immutable and shared. Each replay cursor owns its last
    // committed opening, so repeated previews cannot consume an event.
    Feed(Arc<super::feeds::Reader>, Option<i64>),
    None,
    Held(f64),
    Shared {
        slot: usize,
        when: Option<usize>,
    },
    // The nested window is allocated once at instantiation. Skipped calls
    // neither advance its counter nor mutate the previewed state.
    OnCall {
        when: usize,
        ticks: usize,
        inner: Box<OpState>,
    },
    Previous(f64),
    // Only populated for scalar VARIP slots between accepted updates.
    Intrabar {
        committed: f64,
        current: f64,
    },
    External(f64),
    Color(Arc<super::parser::colors::Palette>),
    Tr {
        prev_close: Option<f64>,
    },
    Obv {
        prev_close: Option<f64>,
        obv: f64,
    },
    RingBuf(HistoryRing),
    PineExtreme(rolling::ExtremeWindow),
    SumWin {
        period: usize,
        win: TwoStackWindow<FiniteSumMonoid>,
        cum: f64,
        has_any: bool,
    },
    EmaSma(SeededMean),
    RecursiveEma {
        alpha: f64,
        prev: f64,
        initialized: bool,
    },
    Rma {
        period: usize,
        count: usize,
        seed_sum: f64,
        prev: f64,
    },
    WeightedWin {
        period: usize,
        win: TwoStackWindow<FiniteWeightedSumMonoid>,
    },
    Dma {
        prev: f64,
        initialized: bool,
    },
    WelfordWin {
        period: usize,
        win: TwoStackWindow<WelfordMonoid>,
    },
    MaxWin {
        period: usize,
        win: TwoStackWindow<ArgMaxMonoid>,
        all_time: ArgMaxMonoid,
    },
    MinWin {
        period: usize,
        win: TwoStackWindow<ArgMinMonoid>,
        all_time: ArgMinMonoid,
    },
    Cross {
        prev_a: f64,
        prev_b: f64,
        has_prev: bool,
    },
    BoolWin {
        period: usize,
        win: TwoStackWindow<BoolCountMonoid>,
        cum_true: usize,
    },
    BarsLast {
        last_true_idx: Option<usize>,
    },
    BarsSince {
        first_true_idx: Option<usize>,
    },
    Atr {
        period: usize,
        prev_close: Option<f64>,
        count: usize,
        seed_sum: f64,
        prev_atr: f64,
    },
    Rsi {
        period: usize,
        prev_x: Option<f64>,
        count: usize,
        gain_sum: f64,
        loss_sum: f64,
        avg_gain: f64,
        avg_loss: f64,
    },
}

fn build_states(program: &CompiledFormula) -> Vec<OpState> {
    let ops = &program.ops;
    ops.iter()
        .map(|op| match *op {
            // Repeated inputs borrow their owner's state after binding.
            _ if matches!(op.window(ops), Some((Some(_), _))) => OpState::None,
            IrOp::External(_) => OpState::External(f64::NAN),
            IrOp::Feed(site) => OpState::Feed(super::feeds::Reader::new(program, site), None),
            IrOp::Color(_) => OpState::Color(
                program
                    .color_palette
                    .clone()
                    .expect("color operation palette"),
            ),
            IrOp::Previous { seed, .. } => OpState::Previous(seed.value()),
            IrOp::Hold { .. } => OpState::Held(f64::NAN),
            IrOp::Tr => OpState::Tr { prev_close: None },
            IrOp::Obv => OpState::Obv {
                prev_close: None,
                obv: 0.0,
            },
            IrOp::Rolling { limit, skip_na, .. } => {
                OpState::RingBuf(HistoryRing::new(limit - usize::from(!skip_na)))
            }
            IrOp::PineExtreme {
                limit, fixed, high, ..
            } => OpState::PineExtreme(rolling::ExtremeWindow::new(limit, fixed, high)),
            IrOp::History { limit, .. } => OpState::RingBuf(HistoryRing::new(limit)),
            IrOp::Ref { lag, .. } | IrOp::Diff { lag, .. } | IrOp::Roc { lag, .. } => {
                OpState::RingBuf(HistoryRing::new(lag))
            }
            IrOp::Ma { period, .. } | IrOp::Sum { period, .. } => OpState::SumWin {
                period,
                win: TwoStackWindow::new(period.saturating_sub(1)),
                cum: 0.0,
                has_any: false,
            },
            IrOp::EmaSma { period, .. } => OpState::EmaSma(SeededMean::new(period)),
            IrOp::Ema { period, .. } => OpState::RecursiveEma {
                alpha: 2.0 / (period as f64 + 1.0),
                prev: f64::NAN,
                initialized: false,
            },
            IrOp::TdxSma { period, weight, .. } => OpState::RecursiveEma {
                alpha: (weight.value() / period as f64).clamp(0.0, 1.0),
                prev: f64::NAN,
                initialized: false,
            },
            IrOp::Rma { period, .. } => OpState::Rma {
                period,
                count: 0,
                seed_sum: 0.0,
                prev: f64::NAN,
            },
            IrOp::Wma { period, .. } | IrOp::Slope { period, .. } | IrOp::LinReg { period, .. } => {
                OpState::WeightedWin {
                    period,
                    win: TwoStackWindow::new(period.saturating_sub(1)),
                }
            }
            IrOp::Dma { .. } => OpState::Dma {
                prev: f64::NAN,
                initialized: false,
            },
            IrOp::Std { period, .. } | IrOp::Var { period, .. } => OpState::WelfordWin {
                period,
                win: TwoStackWindow::new(period.saturating_sub(1)),
            },
            IrOp::Avedev { period, .. } => OpState::RingBuf(HistoryRing::new(period - 1)),
            IrOp::Hhv { period, .. } | IrOp::HhvBars { period, .. } => OpState::MaxWin {
                period,
                win: TwoStackWindow::new(period.saturating_sub(1)),
                all_time: ArgMaxMonoid::identity(),
            },
            IrOp::Llv { period, .. } | IrOp::LlvBars { period, .. } => OpState::MinWin {
                period,
                win: TwoStackWindow::new(period.saturating_sub(1)),
                all_time: ArgMinMonoid::identity(),
            },
            IrOp::CrossUp { .. } | IrOp::CrossDown { .. } => OpState::Cross {
                prev_a: f64::NAN,
                prev_b: f64::NAN,
                has_prev: false,
            },
            IrOp::Count { period, .. }
            | IrOp::Exist { period, .. }
            | IrOp::Every { period, .. } => OpState::BoolWin {
                period,
                win: TwoStackWindow::new(period.saturating_sub(1)),
                cum_true: 0,
            },
            IrOp::BarsLast { .. } => OpState::BarsLast {
                last_true_idx: None,
            },
            IrOp::BarsSince { .. } => OpState::BarsSince {
                first_true_idx: None,
            },
            IrOp::ValueWhen { occurrence: 0, .. } => OpState::Held(f64::NAN),
            IrOp::ValueWhen { occurrence, .. } => {
                OpState::RingBuf(HistoryRing::new(occurrence + 1))
            }
            IrOp::Atr { period, .. } => OpState::Atr {
                period,
                prev_close: None,
                count: 0,
                seed_sum: 0.0,
                prev_atr: f64::NAN,
            },
            IrOp::Rsi { period, .. } => OpState::Rsi {
                period,
                prev_x: None,
                count: 0,
                gain_sum: 0.0,
                loss_sum: 0.0,
                avg_gain: f64::NAN,
                avg_loss: f64::NAN,
            },
            _ => OpState::None,
        })
        .zip(ops)
        .map(|(state, op)| match op.clock(ops) {
            Some(when) => OpState::OnCall {
                when: when as usize,
                ticks: 0,
                inner: Box::new(state),
            },
            None => state,
        })
        .collect()
}

#[inline]
fn bar_value(field: BarField, bar: &Bar, event: Execution) -> f64 {
    match field {
        BarField::Open => bar.open,
        BarField::High => bar.high,
        BarField::Low => bar.low,
        BarField::Close => bar.close,
        BarField::Volume => bar.volume,
        BarField::Hl2 => (bar.high + bar.low) * 0.5,
        BarField::Hlc3 => (bar.high + bar.low + bar.close) / 3.0,
        BarField::Ohlc4 => (bar.open + bar.high + bar.low + bar.close) * 0.25,
        BarField::Hlcc4 => (bar.high + bar.low + 2.0 * bar.close) * 0.25,
        BarField::BarIndex => event.index as f64,
        BarField::State(flag) => event.read(flag),
        BarField::Property(_) => unreachable!("chart properties are bound before execution"),
        BarField::Time => bar.time as f64,
        BarField::Display(_, value) => value.map_or(f64::NAN, |x| x as f64),
        BarField::ObservedTime(close) => {
            event.phase.observed_time(bar.time, || close.read(bar.time)) as f64
        }
        BarField::Session(field) => field.read(bar.time),
        BarField::Boundary(boundary) => boundary.read(bar.time).map_or(f64::NAN, |t| t as f64),
    }
}

#[inline]
fn moving_average(
    win: &TwoStackWindow<FiniteSumMonoid>,
    period: usize,
    elem: FiniteSumMonoid,
) -> f64 {
    let agg = FiniteSumMonoid::combine(win.aggregate(), elem);
    if agg.finite == period {
        agg.sum / period as f64
    } else {
        f64::NAN
    }
}

#[inline]
fn welford_sample(x: f64) -> WelfordMonoid {
    if x.is_finite() {
        WelfordMonoid::single(x)
    } else {
        WelfordMonoid::identity()
    }
}

#[inline]
fn std_dev(
    win: &TwoStackWindow<WelfordMonoid>,
    period: usize,
    sample: bool,
    elem: WelfordMonoid,
) -> f64 {
    let agg = WelfordMonoid::combine(win.aggregate(), elem);
    if agg.count != period {
        return f64::NAN;
    }
    let denom = (period - usize::from(sample)) as f64;
    (agg.m2 / denom).max(0.0).sqrt()
}

#[inline]
fn ema_value(x: f64, alpha: f64, prev: f64, initialized: bool) -> f64 {
    if !x.is_finite() {
        f64::NAN
    } else if !initialized {
        x
    } else {
        prev + alpha * (x - prev)
    }
}

#[inline]
fn cross(up: bool, prev_a: f64, prev_b: f64, a: f64, b: f64, has_prev: bool) -> f64 {
    let valid =
        has_prev && prev_a.is_finite() && prev_b.is_finite() && a.is_finite() && b.is_finite();
    let crossed = if up {
        prev_a <= prev_b && a > b
    } else {
        prev_a >= prev_b && a < b
    };
    if valid && crossed {
        1.0
    } else {
        0.0
    }
}

// Shared by streaming execution and chart-dependent timeframe expressions.
// These operations have no bar, memory, journal or dictionary inputs.
#[inline]
pub(super) fn eval_numeric<R: Index<usize, Output = f64> + ?Sized>(op: &IrOp, regs: &R) -> f64 {
    match *op {
        IrOp::Unary { op, src } => {
            let x = regs[src as usize];
            match op {
                UnaryOp::Neg => -x,
                UnaryOp::Not => {
                    if is_truthy(x) {
                        0.0
                    } else {
                        1.0
                    }
                }
            }
        }
        IrOp::MathUnary { op, src } => eval_math_unary(op, regs[src as usize]),
        IrOp::Binary { op, lhs, rhs } => eval_binary(op, regs[lhs as usize], regs[rhs as usize]),
        IrOp::Max { lhs, rhs } | IrOp::Min { lhs, rhs } => super::parser::finite_extreme(
            regs[lhs as usize],
            regs[rhs as usize],
            matches!(op, IrOp::Max { .. }),
        ),
        IrOp::Nz { src, fallback } => {
            let x = regs[src as usize];
            if x.is_finite() {
                x
            } else {
                regs[fallback as usize]
            }
        }
        IrOp::Select {
            index,
            slot,
            selected,
            fallback,
        } => {
            if regs[index as usize] == slot as f64 {
                regs[selected as usize]
            } else {
                regs[fallback as usize]
            }
        }
        IrOp::If {
            cond,
            then_r,
            else_r,
        } => {
            if is_truthy(regs[cond as usize]) {
                regs[then_r as usize]
            } else {
                regs[else_r as usize]
            }
        }
        IrOp::Between { x, a, b } => {
            let xv = regs[x as usize];
            let av = regs[a as usize];
            let bv = regs[b as usize];
            if !xv.is_finite() || !av.is_finite() || !bv.is_finite() {
                f64::NAN
            } else {
                let lo = av.min(bv);
                let hi = av.max(bv);
                if xv >= lo && xv <= hi {
                    1.0
                } else {
                    0.0
                }
            }
        }
        IrOp::Clamp { x, lo, hi } => {
            let xv = regs[x as usize];
            let lv = regs[lo as usize];
            let hv = regs[hi as usize];
            if xv.is_finite() && lv.is_finite() && hv.is_finite() {
                xv.clamp(lv.min(hv), lv.max(hv))
            } else {
                f64::NAN
            }
        }
        _ => unreachable!("numeric operation"),
    }
}

#[inline]
fn eval_op_immutable<R: Index<usize, Output = f64> + ?Sized>(
    op: &IrOp,
    state: &OpState,
    regs: &R,
    bar: &Bar,
    event: Execution,
) -> f64 {
    let bar_idx = event.index;
    let (state, bar_idx) = match state {
        OpState::OnCall { when, ticks, inner } => {
            if !is_truthy(regs[*when]) {
                return f64::NAN;
            }
            (inner.as_ref(), *ticks)
        }
        _ => (state, bar_idx),
    };
    match *op {
        IrOp::Const(v) => v.value(),
        IrOp::Sample { src, .. } => regs[src as usize],
        IrOp::WindowInput { src, .. } => src.map_or(1., |s| regs[s as usize]),
        IrOp::Hold { when, src } => match state {
            OpState::Held(prior) => {
                if is_truthy(regs[when as usize]) {
                    regs[src as usize]
                } else {
                    *prior
                }
            }
            _ => unreachable!("missing held value"),
        },
        IrOp::Feed(_) => match state {
            OpState::Feed(reader, prior) => reader.value(bar.time, event.phase, *prior),
            _ => unreachable!("unbound event data"),
        },
        IrOp::External(_) => match state {
            OpState::External(value) => *value,
            _ => unreachable!("missing external input"),
        },
        IrOp::Repeat(_)
        | IrOp::EmitEvent { .. }
        | IrOp::Discover { .. }
        | IrOp::RequestCheck { .. }
        | IrOp::Raise { .. }
        | IrOp::Text { .. }
        | IrOp::List { .. }
        | IrOp::Field { .. }
        | IrOp::DrawingRead { .. }
        | IrOp::MatrixRead { .. }
        | IrOp::ListFind { .. }
        | IrOp::ListQuery { .. }
        | IrOp::ListRead { .. }
        | IrOp::ListWrite { .. } => unreachable!("list operations require a mutable list bank"),
        IrOp::Previous { .. } => match state {
            OpState::Previous(previous) => *previous,
            OpState::Intrabar { committed, current } => {
                if event.continuing() {
                    *current
                } else {
                    *committed
                }
            }
            _ => unreachable!("missing feedback state"),
        },
        IrOp::Scan { src, .. } | IrOp::Store { src, .. } => regs[src as usize],
        IrOp::Bar(field) => bar_value(field, bar, event),
        IrOp::Calendar(q) => q.eval(|r| regs[r as usize], |_| None),
        IrOp::Tr => {
            if let OpState::Tr { prev_close } = *state {
                let hl = bar.high - bar.low;
                match prev_close {
                    Some(pc) => hl.max((bar.high - pc).abs()).max((bar.low - pc).abs()),
                    None => hl,
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Obv => {
            if let OpState::Obv { prev_close, obv } = *state {
                match prev_close {
                    None => 0.0,
                    Some(pc) => {
                        if bar.close > pc {
                            obv + bar.volume
                        } else if bar.close < pc {
                            obv - bar.volume
                        } else {
                            obv
                        }
                    }
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Color(op) => match state {
            OpState::Color(palette) => op.eval(palette, |r| regs[r as usize]).unwrap_or(f64::NAN),
            _ => unreachable!("color instruction without palette"),
        },
        IrOp::Unary { .. }
        | IrOp::MathUnary { .. }
        | IrOp::Binary { .. }
        | IrOp::Max { .. }
        | IrOp::Min { .. }
        | IrOp::Nz { .. }
        | IrOp::Select { .. }
        | IrOp::If { .. }
        | IrOp::Between { .. }
        | IrOp::Clamp { .. } => eval_numeric(op, regs),
        IrOp::MarkerVal { cond, price } => {
            if is_truthy(regs[cond as usize]) {
                let p = regs[price as usize];
                if p.is_finite() {
                    p
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::PineExtreme {
            src,
            length,
            offset,
            ..
        } => {
            let OpState::PineExtreme(win) = state else {
                unreachable!("missing extremum window")
            };
            win.read(regs[src as usize], regs[length as usize], bar_idx, offset)
        }
        IrOp::Rolling {
            kind,
            src,
            length,
            biased,
            skip_na,
            ..
        } => {
            let OpState::RingBuf(ring) = state else {
                unreachable!("missing rolling history")
            };
            rolling::read(
                ring,
                kind,
                regs[src as usize],
                regs[length as usize],
                biased.is_none_or(|r| is_truthy(regs[r as usize])),
                skip_na,
            )
        }
        IrOp::History { src, index, .. } => {
            let lag = regs[index as usize];
            let OpState::RingBuf(HistoryRing { buf, .. }) = state else {
                unreachable!("missing history ring")
            };
            if lag == 0.0 {
                regs[src as usize]
            } else if lag >= 1.0 && lag <= buf.len() as f64 && lag.fract() == 0.0 {
                buf[buf.len() - lag as usize]
            } else {
                f64::NAN
            }
        }
        IrOp::Ref { .. } => {
            if let OpState::RingBuf(HistoryRing { cap, buf }) = state {
                if *cap == 0 {
                    f64::NAN
                } else if buf.len() == *cap {
                    buf[0]
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Diff { src, .. } => {
            if let OpState::RingBuf(HistoryRing { cap, buf }) = state {
                let cur = regs[src as usize];
                if buf.len() == *cap && cur.is_finite() && buf[0].is_finite() {
                    cur - buf[0]
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Roc { src, .. } => {
            if let OpState::RingBuf(HistoryRing { cap, buf }) = state {
                let cur = regs[src as usize];
                if buf.len() == *cap
                    && cur.is_finite()
                    && buf[0].is_finite()
                    && buf[0].abs() > 1e-18
                {
                    (cur - buf[0]) / buf[0] * 100.0
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Ma { src, .. } => {
            if let OpState::SumWin { period, win, .. } = state {
                moving_average(win, *period, FiniteSumMonoid::single(regs[src as usize]))
            } else {
                f64::NAN
            }
        }
        IrOp::Sum { src, .. } => {
            if let OpState::SumWin {
                period,
                win,
                cum,
                has_any,
            } = state
            {
                let x = regs[src as usize];
                if *period == 0 {
                    if x.is_finite() {
                        *cum + x
                    } else if *has_any {
                        *cum
                    } else {
                        f64::NAN
                    }
                } else {
                    let agg = FiniteSumMonoid::combine(win.aggregate(), FiniteSumMonoid::single(x));
                    if agg.finite == *period {
                        agg.sum
                    } else {
                        f64::NAN
                    }
                }
            } else {
                f64::NAN
            }
        }
        IrOp::EmaSma { src, .. } => match state {
            OpState::EmaSma(ema) => ema.eval_live(regs[src as usize]),
            _ => unreachable!("EMA_SMA requires a mean-seeded EMA state"),
        },
        IrOp::Ema { src, .. } | IrOp::TdxSma { src, .. } => {
            if let OpState::RecursiveEma {
                alpha,
                prev,
                initialized,
            } = *state
            {
                ema_value(regs[src as usize], alpha, prev, initialized)
            } else {
                f64::NAN
            }
        }
        IrOp::Rma { src, .. } => {
            if let OpState::Rma {
                period,
                count,
                seed_sum,
                prev,
            } = *state
            {
                let x = regs[src as usize];
                if !x.is_finite() {
                    f64::NAN
                } else {
                    let next = count + 1;
                    if next < period {
                        f64::NAN
                    } else if next == period {
                        (seed_sum + x) / period as f64
                    } else {
                        prev + (x - prev) / period as f64
                    }
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Wma { src, .. } => {
            if let OpState::WeightedWin { period, win } = state {
                let x = regs[src as usize];
                let agg = FiniteWeightedSumMonoid::combine(
                    win.aggregate(),
                    FiniteWeightedSumMonoid::single(x),
                );
                if agg.finite == *period {
                    let denom = (*period * (*period + 1)) as f64 * 0.5;
                    agg.wsum / denom
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Slope { src, .. } => {
            if let OpState::WeightedWin { period, win } = state {
                let x = regs[src as usize];
                let agg = FiniteWeightedSumMonoid::combine(
                    win.aggregate(),
                    FiniteWeightedSumMonoid::single(x),
                );
                if agg.finite == *period && *period >= 2 {
                    let n = *period as f64;
                    let s_xx = n * (n * n - 1.0) / 12.0;
                    let s_xy = agg.wsum - 0.5 * (n + 1.0) * agg.sum;
                    s_xy / s_xx
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::LinReg { src, .. } => {
            if let OpState::WeightedWin { period, win } = state {
                let x = regs[src as usize];
                let agg = FiniteWeightedSumMonoid::combine(
                    win.aggregate(),
                    FiniteWeightedSumMonoid::single(x),
                );
                if agg.finite == *period && *period >= 2 {
                    let n = *period as f64;
                    let s_xx = n * (n * n - 1.0) / 12.0;
                    let s_xy = agg.wsum - 0.5 * (n + 1.0) * agg.sum;
                    let slope = s_xy / s_xx;
                    let mean_y = agg.sum / n;
                    mean_y + slope * 0.5 * (n - 1.0)
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Dma { src, alpha } => {
            if let OpState::Dma { prev, initialized } = *state {
                let x = regs[src as usize];
                let a = regs[alpha as usize];
                if !x.is_finite() || !a.is_finite() {
                    f64::NAN
                } else if !initialized {
                    x
                } else {
                    let k = a.clamp(0.0, 1.0);
                    k * x + (1.0 - k) * prev
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Std { src, sample, .. } => {
            if let OpState::WelfordWin { period, win } = state {
                std_dev(win, *period, sample, welford_sample(regs[src as usize]))
            } else {
                f64::NAN
            }
        }
        IrOp::Var { src, .. } => {
            if let OpState::WelfordWin { period, win } = state {
                let x = regs[src as usize];
                let elem = if x.is_finite() {
                    WelfordMonoid::single(x)
                } else {
                    WelfordMonoid::identity()
                };
                let agg = WelfordMonoid::combine(win.aggregate(), elem);
                if agg.count == *period && *period >= 2 {
                    (agg.m2 / (*period - 1) as f64).max(0.0)
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Avedev { src, period } => {
            if let OpState::RingBuf(HistoryRing { cap, buf }) = state {
                let x = regs[src as usize];
                if period == 1 {
                    return if x.is_finite() { 0.0 } else { f64::NAN };
                }
                if buf.len() != *cap || !x.is_finite() {
                    return f64::NAN;
                }
                let mut sum = x;
                for &v in buf {
                    if !v.is_finite() {
                        return f64::NAN;
                    }
                    sum += v;
                }
                let mean = sum / period as f64;
                let mut dev = (x - mean).abs();
                for &v in buf {
                    dev += (v - mean).abs();
                }
                dev / period as f64
            } else {
                f64::NAN
            }
        }
        IrOp::Hhv { src, .. } => {
            if let OpState::MaxWin {
                period,
                win,
                all_time,
            } = state
            {
                let cur = ArgMaxMonoid::single(regs[src as usize], bar_idx);
                let agg = if *period == 0 {
                    ArgMaxMonoid::combine(*all_time, cur)
                } else {
                    ArgMaxMonoid::combine(win.aggregate(), cur)
                };
                if agg.valid {
                    agg.val
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::HhvBars { src, .. } => {
            if let OpState::MaxWin {
                period,
                win,
                all_time,
            } = state
            {
                let cur = ArgMaxMonoid::single(regs[src as usize], bar_idx);
                let agg = if *period == 0 {
                    ArgMaxMonoid::combine(*all_time, cur)
                } else {
                    ArgMaxMonoid::combine(win.aggregate(), cur)
                };
                if agg.valid {
                    bar_idx.saturating_sub(agg.idx) as f64
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Llv { src, .. } => {
            if let OpState::MinWin {
                period,
                win,
                all_time,
            } = state
            {
                let cur = ArgMinMonoid::single(regs[src as usize], bar_idx);
                let agg = if *period == 0 {
                    ArgMinMonoid::combine(*all_time, cur)
                } else {
                    ArgMinMonoid::combine(win.aggregate(), cur)
                };
                if agg.valid {
                    agg.val
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::LlvBars { src, .. } => {
            if let OpState::MinWin {
                period,
                win,
                all_time,
            } = state
            {
                let cur = ArgMinMonoid::single(regs[src as usize], bar_idx);
                let agg = if *period == 0 {
                    ArgMinMonoid::combine(*all_time, cur)
                } else {
                    ArgMinMonoid::combine(win.aggregate(), cur)
                };
                if agg.valid {
                    bar_idx.saturating_sub(agg.idx) as f64
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN
            }
        }
        IrOp::CrossUp { a, b } | IrOp::CrossDown { a, b } => {
            if let OpState::Cross {
                prev_a,
                prev_b,
                has_prev,
            } = *state
            {
                cross(
                    matches!(op, IrOp::CrossUp { .. }),
                    prev_a,
                    prev_b,
                    regs[a as usize],
                    regs[b as usize],
                    has_prev,
                )
            } else {
                0.0
            }
        }
        IrOp::Count { cond, .. } => {
            if let OpState::BoolWin {
                period,
                win,
                cum_true,
            } = state
            {
                let c = regs[cond as usize];
                if *period == 0 {
                    (*cum_true + usize::from(is_truthy(c))) as f64
                } else {
                    let agg = BoolCountMonoid::combine(win.aggregate(), BoolCountMonoid::single(c));
                    agg.true_count as f64
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Exist { cond, .. } => {
            if let OpState::BoolWin { win, .. } = state {
                let c = regs[cond as usize];
                let agg = BoolCountMonoid::combine(win.aggregate(), BoolCountMonoid::single(c));
                if agg.true_count > 0 {
                    1.0
                } else {
                    0.0
                }
            } else {
                0.0
            }
        }
        IrOp::Every { cond, .. } => {
            if let OpState::BoolWin { period, win, .. } = state {
                let c = regs[cond as usize];
                let agg = BoolCountMonoid::combine(win.aggregate(), BoolCountMonoid::single(c));
                if agg.total == *period && agg.true_count == *period {
                    1.0
                } else {
                    0.0
                }
            } else {
                0.0
            }
        }
        IrOp::BarsLast { cond } => {
            if let OpState::BarsLast { last_true_idx } = *state {
                if is_truthy(regs[cond as usize]) {
                    0.0
                } else {
                    last_true_idx
                        .map(|i| bar_idx.saturating_sub(i) as f64)
                        .unwrap_or(f64::NAN)
                }
            } else {
                f64::NAN
            }
        }
        IrOp::BarsSince { cond } => {
            if let OpState::BarsSince { first_true_idx } = *state {
                match first_true_idx {
                    Some(i) => bar_idx.saturating_sub(i) as f64,
                    None => {
                        if is_truthy(regs[cond as usize]) {
                            0.0
                        } else {
                            f64::NAN
                        }
                    }
                }
            } else {
                f64::NAN
            }
        }
        IrOp::ValueWhen {
            cond,
            src,
            occurrence,
        } => {
            let hit = is_truthy(regs[cond as usize]);
            match state {
                OpState::Held(prev) => {
                    if hit {
                        regs[src as usize]
                    } else {
                        *prev
                    }
                }
                OpState::RingBuf(HistoryRing { buf, .. }) => {
                    // The current hit is visible before the ring is committed.
                    let lag = occurrence + usize::from(!hit);
                    if buf.len() >= lag {
                        buf[buf.len() - lag]
                    } else {
                        f64::NAN
                    }
                }
                _ => unreachable!("missing event window"),
            }
        }
        IrOp::Atr { .. } => {
            if let OpState::Atr {
                period,
                prev_close,
                count,
                seed_sum,
                prev_atr,
            } = *state
            {
                let tr = match prev_close {
                    Some(pc) => (bar.high - bar.low)
                        .max((bar.high - pc).abs())
                        .max((bar.low - pc).abs()),
                    None => bar.high - bar.low,
                };
                if !tr.is_finite() {
                    return f64::NAN;
                }
                let next = count + 1;
                if next < period {
                    f64::NAN
                } else if next == period {
                    (seed_sum + tr) / period as f64
                } else {
                    prev_atr + (tr - prev_atr) / period as f64
                }
            } else {
                f64::NAN
            }
        }
        IrOp::Rsi {
            src, exact_zero, ..
        } => {
            if let OpState::Rsi {
                period,
                prev_x,
                count,
                gain_sum,
                loss_sum,
                avg_gain,
                avg_loss,
            } = *state
            {
                let x = regs[src as usize];
                let Some(px) = prev_x else {
                    return f64::NAN;
                };
                if !x.is_finite() || !px.is_finite() {
                    return f64::NAN;
                }
                let delta = x - px;
                let gain = delta.max(0.0);
                let loss = (-delta).max(0.0);
                let next = count + 1;
                let (ag, al) = if next < period {
                    return f64::NAN;
                } else if next == period {
                    (
                        (gain_sum + gain) / period as f64,
                        (loss_sum + loss) / period as f64,
                    )
                } else {
                    let p = period as f64;
                    (
                        (avg_gain * (p - 1.0) + gain) / p,
                        (avg_loss * (p - 1.0) + loss) / p,
                    )
                };
                // Legacy RSI has a fixed tolerance. ta.rsi must keep the
                // same sign and ratio after changing the source units.
                let zero = if exact_zero { 0.0 } else { 1e-18 };
                if al <= zero {
                    if ag <= zero {
                        50.0
                    } else {
                        100.0
                    }
                } else {
                    100.0 - 100.0 / (1.0 + ag / al)
                }
            } else {
                f64::NAN
            }
        }
    }
}

#[inline]
fn commit_op_state<R: Index<usize, Output = f64> + ?Sized>(
    op: &IrOp,
    state: &mut OpState,
    regs: &R,
    out: f64,
    bar: &Bar,
    bar_idx: usize,
) {
    let (state, bar_idx) = match state {
        OpState::OnCall { when, ticks, inner } => {
            if !is_truthy(regs[*when]) {
                return;
            }
            let index = *ticks;
            *ticks += 1;
            (inner.as_mut(), index)
        }
        _ => (state, bar_idx),
    };
    match (op, state) {
        (IrOp::Feed(_), OpState::Feed(_, previous)) => *previous = Some(bar.time),
        (IrOp::Hold { .. }, OpState::Held(previous)) => *previous = out,
        (IrOp::Tr, OpState::Tr { prev_close }) => {
            *prev_close = Some(bar.close);
        }
        (IrOp::Obv, OpState::Obv { prev_close, obv }) => {
            if out.is_finite() {
                *obv = out;
            }
            *prev_close = Some(bar.close);
        }
        (
            IrOp::Ref { src, .. }
            | IrOp::Rolling { src, .. }
            | IrOp::ValueWhen { src, .. }
            | IrOp::History { src, .. }
            | IrOp::Diff { src, .. }
            | IrOp::Roc { src, .. }
            | IrOp::Avedev { src, .. },
            OpState::RingBuf(HistoryRing { cap, buf }),
        ) => {
            if matches!(op, IrOp::ValueWhen { cond, .. } if !is_truthy(regs[*cond as usize])) {
                return;
            }
            let x = regs[*src as usize];
            if *cap > 0 && (x.is_finite() || !matches!(op, IrOp::Rolling { skip_na: true, .. })) {
                if buf.len() == *cap {
                    buf.pop_front();
                }
                buf.push_back(x);
            }
        }
        (
            IrOp::Ma { src, .. } | IrOp::Sum { src, .. },
            OpState::SumWin {
                period,
                win,
                cum,
                has_any,
            },
        ) => {
            let x = regs[*src as usize];
            if *period == 0 {
                if x.is_finite() {
                    *cum += x;
                    *has_any = true;
                }
            } else if *period > 1 {
                win.push(FiniteSumMonoid::single(x));
            }
        }
        (IrOp::EmaSma { src, .. }, OpState::EmaSma(ema)) => {
            ema.commit_evaluated(regs[*src as usize], out);
        }
        (IrOp::PineExtreme { src, .. }, OpState::PineExtreme(win)) => {
            win.push(regs[*src as usize], bar_idx);
        }
        (
            IrOp::Ema { .. } | IrOp::TdxSma { .. },
            OpState::RecursiveEma {
                prev, initialized, ..
            },
        ) => {
            if out.is_finite() {
                *prev = out;
                *initialized = true;
            }
        }
        (
            IrOp::Rma { src, .. },
            OpState::Rma {
                period,
                count,
                seed_sum,
                prev,
            },
        ) => {
            let x = regs[*src as usize];
            if x.is_finite() {
                *count += 1;
                if *count < *period {
                    *seed_sum += x;
                } else {
                    *prev = out;
                }
            }
        }
        (
            IrOp::Wma { src, .. } | IrOp::Slope { src, .. } | IrOp::LinReg { src, .. },
            OpState::WeightedWin { period, win },
        ) => {
            if *period > 1 {
                win.push(FiniteWeightedSumMonoid::single(regs[*src as usize]));
            }
        }
        (IrOp::Dma { .. }, OpState::Dma { prev, initialized }) => {
            if out.is_finite() {
                *prev = out;
                *initialized = true;
            }
        }
        (IrOp::Std { src, .. } | IrOp::Var { src, .. }, OpState::WelfordWin { period, win }) => {
            if *period > 1 {
                let x = regs[*src as usize];
                win.push(welford_sample(x));
            }
        }
        (
            IrOp::Hhv { src, .. } | IrOp::HhvBars { src, .. },
            OpState::MaxWin {
                period,
                win,
                all_time,
            },
        ) => {
            let cur = ArgMaxMonoid::single(regs[*src as usize], bar_idx);
            if *period == 0 {
                *all_time = ArgMaxMonoid::combine(*all_time, cur);
            } else if *period > 1 {
                win.push(cur);
            }
        }
        (
            IrOp::Llv { src, .. } | IrOp::LlvBars { src, .. },
            OpState::MinWin {
                period,
                win,
                all_time,
            },
        ) => {
            let cur = ArgMinMonoid::single(regs[*src as usize], bar_idx);
            if *period == 0 {
                *all_time = ArgMinMonoid::combine(*all_time, cur);
            } else if *period > 1 {
                win.push(cur);
            }
        }
        (
            IrOp::CrossUp { a, b } | IrOp::CrossDown { a, b },
            OpState::Cross {
                prev_a,
                prev_b,
                has_prev,
            },
        ) => {
            *prev_a = regs[*a as usize];
            *prev_b = regs[*b as usize];
            *has_prev = true;
        }
        (
            IrOp::Count { cond, .. } | IrOp::Exist { cond, .. } | IrOp::Every { cond, .. },
            OpState::BoolWin {
                period,
                win,
                cum_true,
            },
        ) => {
            let c = regs[*cond as usize];
            if *period == 0 {
                if is_truthy(c) {
                    *cum_true += 1;
                }
            } else if *period > 1 {
                win.push(BoolCountMonoid::single(c));
            }
        }
        (IrOp::BarsLast { cond }, OpState::BarsLast { last_true_idx }) => {
            if is_truthy(regs[*cond as usize]) {
                *last_true_idx = Some(bar_idx);
            }
        }
        (IrOp::BarsSince { cond }, OpState::BarsSince { first_true_idx }) => {
            if first_true_idx.is_none() && is_truthy(regs[*cond as usize]) {
                *first_true_idx = Some(bar_idx);
            }
        }
        (IrOp::ValueWhen { cond, src, .. }, OpState::Held(prev)) => {
            if is_truthy(regs[*cond as usize]) {
                *prev = regs[*src as usize];
            }
        }
        (
            IrOp::Atr { .. },
            OpState::Atr {
                period,
                prev_close,
                count,
                seed_sum,
                prev_atr,
            },
        ) => {
            let tr = match *prev_close {
                Some(pc) => (bar.high - bar.low)
                    .max((bar.high - pc).abs())
                    .max((bar.low - pc).abs()),
                None => bar.high - bar.low,
            };
            *prev_close = Some(bar.close);
            if tr.is_finite() {
                *count += 1;
                if *count < *period {
                    *seed_sum += tr;
                } else {
                    *prev_atr = out;
                }
            }
        }
        (
            IrOp::Rsi {
                src, consecutive, ..
            },
            OpState::Rsi {
                period,
                prev_x,
                count,
                gain_sum,
                loss_sum,
                avg_gain,
                avg_loss,
            },
        ) => {
            let x = regs[*src as usize];
            if let Some(px) = *prev_x {
                if x.is_finite() && px.is_finite() {
                    let delta = x - px;
                    let gain = delta.max(0.0);
                    let loss = (-delta).max(0.0);
                    *count += 1;
                    if *count < *period {
                        *gain_sum += gain;
                        *loss_sum += loss;
                    } else if *count == *period {
                        *avg_gain = (*gain_sum + gain) / *period as f64;
                        *avg_loss = (*loss_sum + loss) / *period as f64;
                    } else {
                        let p = *period as f64;
                        *avg_gain = (*avg_gain * (p - 1.0) + gain) / p;
                        *avg_loss = (*avg_loss * (p - 1.0) + loss) / p;
                    }
                }
            }
            // Pine smooths finite one-bar changes. A gap breaks adjacency
            // without discarding the accumulated Wilder averages.
            if *consecutive || x.is_finite() {
                *prev_x = Some(x);
            }
        }
        _ => {}
    }
}

// Some targets initialize a native lock on first use. Do that before
// entering the live update path.
fn preview_buffer<T>(value: T) -> Arc<std::sync::Mutex<T>> {
    let buffer = Arc::new(std::sync::Mutex::new(value));
    drop(buffer.lock());
    buffer
}

/// Streaming runtime wrapper for a compiled custom formula, implementing `StreamingIndicator`.
/// A failure belongs to the exact source clock and the event that raised it.
/// The point time may be later when projected onto another chart.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormulaRuntimeError {
    /// Opening time of the failed bar in UTC milliseconds.
    pub time: i64,
    /// Zero-based index of the failed bar.
    pub bar_index: usize,
    /// Source position and failure reason.
    pub error: super::FormulaError,
}

impl std::fmt::Display for FormulaRuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (bar {}, UTC ms {})",
            self.error, self.bar_index, self.time
        )
    }
}

/// Diagnostics count committed bars only. Immutable previews never accumulate warnings.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormulaDiagnostics {
    /// Count of loop evaluations rolled back after exceeding their budget.
    pub loop_budget_rollbacks: u32,
    /// Count of failed record allocations.
    pub record_pool_exhaustions: u32,
    /// Count of writes dropped because a map reached capacity.
    pub map_capacity_drops: u32,
    /// Count of mutations dropped due to collection budgets.
    pub list_budget_drops: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
/// Snapshot of committed progress and accumulated diagnostics.
pub struct FormulaHealth {
    /// Whether a bounded replay may differ from the full prefix.
    pub requires_prefix: bool,
    /// Suggested history depth in candles.
    pub recommended_warmup_bars: usize,
    /// Number of committed candles since the last reset.
    pub committed_bars: usize,
    /// Accumulated warnings including child requests.
    pub diagnostics: FormulaDiagnostics,
}

impl FormulaDiagnostics {
    fn merge(&mut self, delta: Self) {
        self.loop_budget_rollbacks = self
            .loop_budget_rollbacks
            .saturating_add(delta.loop_budget_rollbacks);
        self.record_pool_exhaustions = self
            .record_pool_exhaustions
            .saturating_add(delta.record_pool_exhaustions);
        self.map_capacity_drops = self
            .map_capacity_drops
            .saturating_add(delta.map_capacity_drops);
        self.list_budget_drops = self
            .list_budget_drops
            .saturating_add(delta.list_budget_drops);
    }
}

#[derive(Debug, Clone)]
/// Stateful execution of one compiled program with optional host bindings.
pub struct FormulaStreamingIndicator {
    prefix_dependent: bool,
    diagnostics: FormulaDiagnostics,
    events: super::alerts::Subscription,
    fault: Option<Arc<FormulaRuntimeError>>,
    pub(super) discovery_keys: Option<Vec<Vec<super::request::discovery::Key>>>,
    invalid_requests: super::request::InvalidRequests,
    pub(super) requests: Vec<super::request::Session>,
    _working_set: Arc<crate::memory::Reservation>,
    spec: IndicatorSpec,
    program: Arc<CompiledFormula>,
    output_keys: Vec<String>,
    // Present only for runtime groups. External references remain scoped to
    // each original spec, including when different formulas use the same key.
    source_hashes: Vec<Arc<str>>,
    states: Vec<OpState>,
    windows: Vec<windows::Window>,
    feedback: Vec<(usize, usize)>,
    tick_feedback: Vec<(usize, usize)>,
    last_tick: Option<i64>,
    heikin_ashi: Option<heikin_ashi::HeikinAshi>,
    lists: Option<lists::Bank>,
    bands: Option<bands::Bands>,
    bar_count: usize,
    scratch: Vec<f64>,
    // Cloned/replayed sessions share only temporary storage. Access is
    // serialized for immutable previews, never for historical execution.
    preview_regs: Arc<std::sync::Mutex<Vec<f64>>>,
}

impl CompiledFormula {
    /// A new receipt can change the projected value even if OHLCV is identical.
    pub fn uses_observed_time(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, IrOp::Bar(BarField::ObservedTime(_))))
            || self
                .requests
                .iter()
                .any(|plan| plan.program.uses_observed_time())
    }

    /// Upper bound used by callers that preflight the full working set.
    /// Excludes independently charged child clocks and input history.
    pub fn streaming_budget_bytes(&self) -> usize {
        self.streaming_charge(false)
    }

    /// Each clock initially reserves only the first pages of growable storage.
    /// Later pages are charged to the same process budget on demand.
    pub fn streaming_admission_bytes(&self) -> usize {
        self.streaming_charge(true)
    }

    fn streaming_charge(&self, admission: bool) -> usize {
        let arena = if admission {
            strings::INITIAL_BUDGET
        } else {
            strings::BUDGET
        };
        let mut growth = lists::GrowthPlan::default();
        // Two-stack rolling operators retain both stack capacities. Include
        // checkpoints taken for streaming updates and concurrent chart replay.
        self.ops.iter().map(|op| {
            if matches!(op.window(&self.ops), Some((Some(_), _))) { return 1024; }
            let period = match *op {
                // Reserve cells for the active session and three snapshots.
                // Per-op overhead above also covers the ring descriptors.
                IrOp::List { capacity, kind, grow, .. } => {
                    use super::parser::lists::{Kind, BANK_COPIES};
                    if admission && growth.register(grow, capacity, kind) {
                        return 1024;
                    }
                    // Live records can be reached through tick references
                    // even when none of their fields carry a tick modifier.
                    if let Kind::ChildLists { width } = kind {
                        return 1024 + BANK_COPIES * (capacity * size_of::<f64>()
                            + (capacity / (width + 1)) * size_of::<lists::Ring>());
                    }
                    if let Kind::ChildRecords { width, .. } = kind {
                        return 1024 + BANK_COPIES * (capacity * size_of::<f64>() + (capacity / width) * 160);
                    }
                    if let Kind::Archive(a) = kind {
                        // Each retained instance needs a ring descriptor and, for
                        // record elements, a root in the compaction plan.
                        // Slots of the same shape share a group. Any of them
                        // can supply a tick field's retained snapshot.
                        return 1024 + BANK_COPIES * (capacity * 2 * size_of::<f64>()
                            + (capacity / a.width) * 160);
                    }
                    return 1024 + capacity * lists::banks(kind) * BANK_COPIES * size_of::<f64>();
                }
                IrOp::ListQuery { query: super::parser::lists::queries::Query::Snapshot { capacity, text, column }, .. } => {
                    let per_item = size_of::<f64>() + if text { size_of::<(u32, Arc<str>)>() } else { 0 };
                    // At most one temporary first-occurrence table is in use
                    // while a packet is being attached.
                    let scratch = if column.is_some_and(|col| col.offset.is_none()) {
                        capacity * 2 * size_of::<(usize, usize)>()
                    } else { 0 };
                    return 1024 + capacity * super::parser::lists::BANK_COPIES * per_item + scratch;
                }
                IrOp::ValueWhen { occurrence, .. } if occurrence > 0 =>
                    return 1024 + 8 * size_of::<windows::Window>() + (occurrence + 1) * 4 * size_of::<f64>(),
                IrOp::Rolling { limit, .. } =>
                    return 1024 + 8 * size_of::<windows::Window>() + limit * 4 * size_of::<f64>(),
                IrOp::PineExtreme { limit, .. } =>
                    return 1024 + 8 * size_of::<windows::Window>() + limit * 4 * size_of::<rolling::Observation>(),
                IrOp::History { limit, .. } => return 1024 + limit * 4 * size_of::<f64>(),
                IrOp::Ref{lag,..}|IrOp::Diff{lag,..}|IrOp::Roc{lag,..} => lag,
                IrOp::Ma{period,..}|IrOp::Sum{period,..}|IrOp::Wma{period,..}|IrOp::Slope{period,..}
                |IrOp::LinReg{period,..}|IrOp::Std{period,..}|IrOp::Var{period,..}|IrOp::Avedev{period,..}
                |IrOp::Hhv{period,..}|IrOp::HhvBars{period,..}|IrOp::Llv{period,..}|IrOp::LlvBars{period,..}
                |IrOp::Count{period,..}|IrOp::Exist{period,..}|IrOp::Every{period,..} => period,
                _ => 0,
            };
            let extra = if op.window(&self.ops).is_some() {
                8 * size_of::<windows::Window>()
            } else if op.clock(&self.ops).is_some() { 4 * size_of::<OpState>() } else { 0 };
            1024 + extra + period * 512
        }).sum::<usize>() + growth.initial_bytes() + lists::drawing_budget(&self.ops)
            + self.requests.iter().map(|p| p.target.synthetic_budget()).sum::<usize>()
            + super::parser::strings::dictionary_budget(self, arena)
            // Projected alert programs may still depend on drawing edits even
            // after the chart plan has been removed. Account for retained IR.
            + usize::from(self.ops.iter().any(|op| matches!(op, IrOp::Repeat(super::parser::Repeat::Draw { .. }))))
                * 6 * super::parser::objects::MAX_PATH_BYTES
            + self.object_plan.commands.iter().map(|cmd| match cmd.action {
                // Coordinate staging plus JSON, immutable output and replay copies.
                super::parser::ObjectAction::Path { limit, packed: true, .. } => limit * (3 * size_of::<f64>() + 4 * 80),
                _ => 0,
            }).sum::<usize>()
    }
}

impl FormulaStreamingIndicator {
    /// Instantiate a local program. Unresolved requests fail at binding time.
    pub fn new(
        spec: IndicatorSpec,
        program: Arc<CompiledFormula>,
    ) -> Result<Self, super::FormulaError> {
        Self::with_requests(spec, program, &|_| {
            Err("REQUEST requires a chart or explicit target series".into())
        })
    }

    /// Bind each requested series using an explicit host resolver.
    pub fn with_requests(
        spec: IndicatorSpec,
        program: Arc<CompiledFormula>,
        resolve: &super::request::Resolver<'_>,
    ) -> Result<Self, super::FormulaError> {
        Self::with_chart(spec, program, None, resolve)
    }

    /// Attach a chart symbol and interval with the default regular session.
    pub fn with_chart(
        spec: IndicatorSpec,
        program: Arc<CompiledFormula>,
        chart: Option<(&crate::model::SymbolId, crate::model::Timeframe)>,
        resolve: &super::request::Resolver<'_>,
    ) -> Result<Self, super::FormulaError> {
        Self::with_chart_session(
            spec,
            program,
            chart,
            Some(crate::model::SessionKind::Regular),
            resolve,
        )
    }

    /// A specific phase filters the caller. None includes extended hours when supported.
    pub fn with_chart_session(
        spec: IndicatorSpec,
        program: Arc<CompiledFormula>,
        chart: Option<(&crate::model::SymbolId, crate::model::Timeframe)>,
        session: Option<crate::model::SessionKind>,
        resolve: &super::request::Resolver<'_>,
    ) -> Result<Self, super::FormulaError> {
        Self::with_chart_info(spec, program, chart, session, &|_| None, resolve)
    }

    /// Bind requests with explicit primary identity, session and symbol metadata.
    pub fn with_chart_info(
        spec: IndicatorSpec,
        program: Arc<CompiledFormula>,
        chart: Option<(&crate::model::SymbolId, crate::model::Timeframe)>,
        session: Option<crate::model::SessionKind>,
        lookup: &super::request::SymbolLookup<'_>,
        resolve: &super::request::Resolver<'_>,
    ) -> Result<Self, super::FormulaError> {
        let program = match chart {
            Some((symbol, tf)) => program.chart_targets_with_info(symbol, tf, session, lookup)?,
            None if program.needs_bound_targets() => {
                return Err(super::FormulaError::new(
                    "A chart-dependent REQUEST target requires a chart context",
                    1,
                    1,
                ));
            }
            None => program,
        };
        let clock = chart.map(|main| super::parser::context::Clock {
            lookup,
            main,
            current: main,
            session,
            main_session: session,
            candles: None,
            adjustment: None,
        });
        Self::with_clock(spec, program, clock, resolve)
    }

    pub(super) fn with_clock(
        spec: IndicatorSpec,
        mut program: Arc<CompiledFormula>,
        clock: Option<super::parser::context::Clock<'_>>,
        resolve: &super::request::Resolver<'_>,
    ) -> Result<Self, super::FormulaError> {
        if program.discovery.is_some() {
            return Err(super::FormulaError::new(
                "Dynamic REQUEST targets require historical chart binding",
                1,
                1,
            ));
        }
        CompiledFormula::bind_properties(&mut program, clock)?;
        program.check_feeds(clock)?;
        let bytes = program.streaming_admission_bytes();
        let (requests, invalid_requests) = super::request::Session::bind(&program, clock, resolve)?;
        let memory = crate::memory::Reservation::new(bytes)
            .map_err(|e| super::FormulaError::new(e, 1, 1))?;
        let output_keys = program.output_keys();
        let mut states = build_states(&program);
        let windows = windows::bind(&program.ops, &mut states);
        let scratch = vec![f64::NAN; program.ops.len()];
        let preview_regs = preview_buffer(if program.ops.len() <= 64 {
            Vec::new()
        } else {
            vec![0.; program.ops.len()]
        });
        let bands = bands::Bands::detect(&program.ops);
        let lists = lists::Bank::new(&program);
        let feedback: Vec<_> = program
            .ops
            .iter()
            .enumerate()
            .filter_map(|(i, op)| match *op {
                // Loop operands may have been reused by an inactive final
                // pass. Read the journal's published store in that case.
                IrOp::Store { previous, .. }
                    if lists.as_ref().is_some_and(|bank| bank.runtime_store(i)) =>
                {
                    Some((previous as usize, i))
                }
                IrOp::Scan { previous, src } | IrOp::Store { previous, src } => {
                    Some((previous as usize, src as usize))
                }
                _ => None,
            })
            .collect();
        let tick_feedback = feedback
            .iter()
            .copied()
            .filter(|&(prev, _)| matches!(program.ops[prev], IrOp::Previous { intrabar: true, .. }))
            .collect();
        Ok(Self {
            requests,
            invalid_requests,
            discovery_keys: None,
            _working_set: Arc::new(memory),
            spec,
            prefix_dependent: program.requires_prefix(),
            program,
            output_keys,
            source_hashes: Vec::new(),
            states,
            windows,
            feedback,
            tick_feedback,
            last_tick: None,
            fault: None,
            diagnostics: Default::default(),
            events: Default::default(),
            heikin_ashi: None,
            lists,
            bands,
            bar_count: 0,
            scratch,
            preview_regs,
        })
    }

    /// Access the shared, bound executable plan.
    pub fn program(&self) -> &Arc<CompiledFormula> {
        &self.program
    }

    /// Return committed progress, warm-up advice and warning counts.
    pub fn health(&self) -> FormulaHealth {
        FormulaHealth {
            requires_prefix: self.prefix_dependent,
            recommended_warmup_bars: self.program.recommended_warmup_bars(),
            committed_bars: self.bar_count,
            diagnostics: self.diagnostics(),
        }
    }

    /// Combine local counters with the diagnostics of child requests.
    pub fn diagnostics(&self) -> FormulaDiagnostics {
        let mut total = self.diagnostics;
        for child in &self.requests {
            total.merge(child.diagnostics());
        }
        total
    }

    // A chart owns a separate scene, warmup status and diagnostics per spec.
    // Scalar kernels can still share their execution plan.
    pub(crate) fn independent_chart_state(&self) -> bool {
        self.prefix_dependent
            || self.lists.is_some()
            || !self.program.object_plan.commands.is_empty()
            || self.program.emits_events()
    }
    /// Number of committed primary observations.
    pub fn committed_bars(&self) -> usize {
        self.bar_count
    }

    /// For stateful outputs, a finite lookback alone is insufficient.
    pub fn has_full_window(&self) -> bool {
        self.program
            .output_history
            .iter()
            .all(|h| self.bar_count >= h.window_bars)
            && (!self.prefix_dependent || self.bar_count >= self.program.recommended_warmup_bars())
            && self
                .requests
                .iter()
                .all(super::request::Session::has_full_window)
    }

    pub(super) fn needs_target_ticks(&self) -> bool {
        !self.tick_feedback.is_empty()
            || self.program.ops.iter().any(|op| {
                matches!(
                    op,
                    IrOp::Bar(BarField::State(super::parser::BarStatus::New))
                )
            })
            || self.lists.as_ref().is_some_and(lists::Bank::has_intrabar)
            || self.requests.iter().any(|session| session.has_tick_state)
    }

    pub(super) fn set_external(&mut self, reg: usize, value: f64) {
        debug_assert!(matches!(self.program.ops[reg], IrOp::External(_)));
        self.states[reg] = OpState::External(value);
    }

    pub(crate) fn source_spec_hash(&self, slot: usize) -> Option<&str> {
        self.source_hashes.get(slot).map(AsRef::as_ref)
    }

    pub(super) fn use_heikin_ashi(&mut self) {
        self.heikin_ashi = Some(heikin_ashi::HeikinAshi::default());
    }

    fn needs_rows(&self) -> bool {
        self.heikin_ashi.is_some()
            || !self.requests.is_empty()
            || !self.feedback.is_empty()
            || self.lists.is_some()
            || !self.windows.is_empty()
    }

    pub(crate) fn join_fresh(&self, next: &Self) -> Option<Self> {
        // Keep column execution available for ordinary programs.
        if self.heikin_ashi.is_some()
            || next.heikin_ashi.is_some()
            || !self.program.feed_requests.is_empty()
            || !next.program.feed_requests.is_empty()
            || !self.program.alert_conditions.is_empty()
            || !next.program.alert_conditions.is_empty()
            || !self.requests.is_empty()
            || !next.requests.is_empty()
            || self.bar_count != 0
            || next.bar_count != 0
            // A joined plan has one shared budget and no source header.
            || self.program.header.as_ref().is_some_and(|h| h.max_last_bar_steps.is_some())
            || next.program.header.as_ref().is_some_and(|h| h.max_last_bar_steps.is_some())
            || self.needs_rows() != next.needs_rows()
            || self.program.text_plan.is_some() || next.program.text_plan.is_some()
        {
            return None;
        }
        // String keys in a sort refer to the compiling program's own dictionary.
        let a = &self.program.text_order;
        let b = &next.program.text_order;
        if !a.is_empty() && !b.is_empty() && a != b {
            return None;
        }
        let color_palette = match (&self.program.color_palette, &next.program.color_palette) {
            (Some(a), Some(b)) if a != b => return None,
            (a, b) => a.clone().or_else(|| b.clone()),
        };
        let (ops, output_regs) = super::optimizer::join(&self.program, &next.program)?;
        let mut spec = self.spec.clone();
        let IndicatorSpec::Custom { warmup_bars, .. } = &mut spec;
        *warmup_bars = self
            .program
            .recommended_warmup
            .max(next.program.recommended_warmup);
        // This is an internal execution plan. The original metadata and
        // parameter bindings stay with the individual catalog entries.
        let joined = CompiledFormula {
            catalog_context: None,
            feed_requests: Vec::new(),
            event_data: None,
            alert_conditions: Vec::new(),
            mode: self.program.mode,
            header: None,
            discovery: None,
            requests: Vec::new(),
            text_plan: None,
            color_palette,
            text_order: if a.is_empty() { b } else { a }.clone(),
            ops,
            output_regs,
            params: Vec::new(),
            outputs: self
                .program
                .outputs
                .iter()
                .chain(&next.program.outputs)
                .cloned()
                .collect(),
            band_fill: None,
            extra_band_fills: Vec::new(),
            object_plan: Default::default(),
            reference_lines: Vec::new(),
            recommended_warmup: *warmup_bars,
            output_history: self
                .program
                .output_history
                .iter()
                .chain(&next.program.output_history)
                .copied()
                .collect(),
            source_hash: String::new(),
        };
        // Under memory pressure keep the two existing sessions instead.
        let mut engine = Self::new(spec, Arc::new(joined)).ok()?;
        for member in [self, next] {
            if member.source_hashes.is_empty() {
                let hash: Arc<str> = member.spec.spec_hash().into();
                engine
                    .source_hashes
                    .extend((0..member.output_count()).map(|_| hash.clone()));
            } else {
                engine
                    .source_hashes
                    .extend_from_slice(&member.source_hashes);
            }
        }
        Some(engine)
    }

    pub(super) fn live_phase(&self, bar: &Bar, confirmed: bool) -> Phase {
        Phase::Realtime {
            first_update: self.last_tick != Some(bar.time),
            confirmed,
            as_of: None,
            replay: false,
        }
    }

    pub(super) fn target_phase(&self, bar: &Bar, caller: Phase, confirmed: bool) -> Phase {
        Phase::Realtime {
            first_update: self.last_tick != Some(bar.time),
            confirmed,
            as_of: if confirmed { None } else { caller.cutoff() },
            replay: !caller.accepts_ticks(),
        }
    }

    /// Inspect the recorded execution fault, if any.
    pub fn runtime_error(&self) -> Option<&FormulaRuntimeError> {
        self.fault.as_deref()
    }

    fn failed_point(&self, time: i64, failure: &Arc<FormulaRuntimeError>) -> IndicatorPoint {
        IndicatorPoint {
            time,
            len: self.program.output_regs.len() as u8,
            values: crate::series::IndicatorValues::Failed(failure.clone()),
        }
    }

    /// Admit a realtime tick with an explicit host observation horizon.
    pub fn accept_update_at(&mut self, bar: &Bar, received_ms: i64) -> IndicatorPoint {
        self.accept_sample(bar, Some(received_ms), true)
    }

    /// Confirm at the observed receipt, keeping the data horizon at the bar close.
    pub fn confirm_update_at(&mut self, bar: &Bar, received_ms: i64) -> IndicatorPoint {
        self.commit_at(
            bar,
            Phase::Realtime {
                first_update: self.last_tick != Some(bar.time),
                confirmed: true,
                as_of: Some(received_ms),
                replay: false,
            },
        )
    }

    pub(crate) fn accept_observed(&mut self, bar: &Bar, received: Option<i64>) -> IndicatorPoint {
        self.accept_sample(bar, received, false)
    }

    /// Choose the phase in which to collect local events for this instance.
    pub fn set_event_source(
        &mut self,
        source: super::alerts::EventSource,
    ) -> Result<(), super::FormulaError> {
        if source == super::alerts::EventSource::Live
            && !self
                .program
                .ops
                .iter()
                .any(|op| matches!(op, IrOp::EmitEvent { .. }))
        {
            return Err(super::FormulaError::new(
                "A live event subscription requires ALERT or LOG",
                1,
                1,
            ));
        }
        self.events.configure(source)
    }
    /// Drain buffered events and associated drop counts.
    pub fn take_events(&mut self) -> super::alerts::EventBatch {
        self.events.take()
    }
    pub(crate) fn live_subscription(&self) -> bool {
        self.events.live()
    }
    pub(crate) fn take_live_subscription_from(&mut self, previous: &mut Self) {
        if previous.live_subscription() && self.program.source_hash == previous.program.source_hash
        {
            self.events = std::mem::take(&mut previous.events);
        }
    }
    /// End the subscription, including queued messages and deduplication.
    /// A calculation reset alone preserves both for same-stream reconnects.
    /// Unsubscribe before reusing a kernel for an independent stream.
    pub fn unsubscribe_events(&mut self) {
        self.events = Default::default();
    }

    fn accept_sample(&mut self, bar: &Bar, received: Option<i64>, live: bool) -> IndicatorPoint {
        if let Some(failure) = &self.fault {
            return self.failed_point(bar.time, failure);
        }
        let phase = Phase::Realtime {
            first_update: self.last_tick != Some(bar.time),
            confirmed: false,
            as_of: received,
            replay: false,
        };
        for session in &mut self.requests {
            session.stage_external(bar, phase);
        }
        let mut draft = if live {
            self.events.start(bar.time, self.bar_count, false)
        } else {
            None
        };
        let tick_lists = draft.is_some()
            || self.lists.as_ref().is_some_and(lists::Bank::has_intrabar)
            || (self.program.text_plan.is_some() && !self.tick_feedback.is_empty());
        let point = if self.tick_feedback.is_empty() && !tick_lists {
            self.preview_phase(bar, phase)
        } else {
            // Preview all instructions against the same snapshot, then
            // publish only VARIP stores. Ordinary state waits for close.
            let mut regs = std::mem::take(&mut self.scratch);
            let point = if tick_lists {
                self.accept_lists(bar, &mut regs, phase, draft.as_mut())
            } else {
                self.preview(bar, &mut regs, phase)
            };
            for &(prev, src) in &self.tick_feedback {
                let committed = match self.states[prev] {
                    OpState::Previous(x) | OpState::Intrabar { committed: x, .. } => x,
                    _ => unreachable!("VARIP slot"),
                };
                self.states[prev] = OpState::Intrabar {
                    committed,
                    current: regs[src],
                };
            }
            self.scratch = regs;
            point
        };
        if let crate::series::IndicatorValues::Failed(failure) = &point.values {
            self.fault = Some(failure.clone());
            return point;
        }
        if tick_lists && self.program.text_plan.is_some() {
            self.lists
                .as_mut()
                .unwrap()
                .collect_text(&self.states, &self.windows);
        }
        for session in &mut self.requests {
            session.accept_tick(bar, received);
        }
        self.last_tick = Some(bar.time);
        if let Some(draft) = draft {
            self.events.publish(draft);
        }
        point
    }

    pub(super) fn commit_at(&mut self, closed_bar: &Bar, phase: Phase) -> IndicatorPoint {
        if let Some(failure) = &self.fault {
            return self.failed_point(closed_bar.time, failure);
        }
        if !self.requests.is_empty() {
            let (mut frame, mut write) = self
                .lists
                .as_mut()
                .map(|bank| bank.request_inputs(&self.program))
                .unzip();
            for session in &mut self.requests {
                session.advance(
                    closed_bar,
                    phase,
                    None,
                    |reg, value| self.states[reg] = OpState::External(value),
                    &mut |root, event| write.as_mut().expect("request list store")(root, event),
                    &mut |s| frame.as_mut().expect("request text store").import(s),
                );
            }
        }
        if self.lists.is_none() {
            if let Some((_, issue)) = self
                .requests
                .iter()
                .filter_map(|s| s.fault.as_ref())
                .find(|(slot, _)| slot.is_none())
            {
                self.fault = Some(issue.clone());
                return self.failed_point(closed_bar.time, issue);
            }
        }
        // Transform only after downstream clocks have sampled the
        // original market bar. A nested standard request stays standard.
        let candle = self
            .heikin_ashi
            .as_mut()
            .map(|state| state.commit(closed_bar));
        let point = self.commit_primary(candle.as_ref().unwrap_or(closed_bar), phase);
        for session in &self.requests {
            session.after_close(|reg| self.states[reg] = OpState::External(f64::NAN));
        }
        point
    }

    fn commit_primary(&mut self, closed_bar: &Bar, phase: Phase) -> IndicatorPoint {
        let event = Execution {
            index: self.bar_count,
            phase,
        };
        self.last_tick = None;
        if let Some(plan) = self.bands {
            plan.commit(&mut self.states, &mut self.scratch, closed_bar, event.index);
            self.bar_count += 1;
            return self.pack_point(closed_bar.time, &self.scratch);
        }
        if self.lists.is_some() {
            self.commit_lists(closed_bar, event);
            if let Some(failure) = &self.fault {
                return self.failed_point(closed_bar.time, failure);
            }
        } else {
            for (i, (op, state)) in self.program.ops.iter().zip(&mut self.states).enumerate() {
                self.scratch[i] = windows::step(
                    op,
                    state,
                    &mut self.windows,
                    &self.scratch[..i],
                    closed_bar,
                    event,
                );
            }
        }
        windows::finish(
            &mut self.windows,
            &self.program.ops,
            &self.scratch,
            closed_bar,
        );
        for &(previous, src) in &self.feedback {
            self.states[previous] = OpState::Previous(self.scratch[src]);
        }
        self.bar_count += 1;
        let point = self.pack_point(closed_bar.time, &self.scratch);
        if let Some(bank) = self
            .lists
            .as_mut()
            .filter(|b| self.program.text_plan.is_some() || !b.exports.is_empty())
        {
            let point = bank.attach(&self.program, &self.scratch, point);
            bank.collect_text(&self.states, &self.windows);
            point
        } else {
            point
        }
    }

    #[inline]
    pub(super) fn preview_phase(&self, bar: &Bar, phase: Phase) -> IndicatorPoint {
        if let Some(failure) = &self.fault {
            return self.failed_point(bar.time, failure);
        }
        if self.program.ops.len() <= 64 {
            return self.preview(bar, &mut [0.; 64], phase);
        }
        let mut regs = self.preview_regs.lock().unwrap_or_else(|e| e.into_inner());
        regs.resize(self.program.ops.len(), 0.);
        self.preview(bar, &mut regs, phase)
    }

    fn preview(&self, bar: &Bar, regs: &mut [f64], phase: Phase) -> IndicatorPoint {
        let event = Execution {
            index: self.bar_count,
            phase,
        };
        if let Some(lists) = &self.lists {
            return self.preview_lists(lists, bar, regs, event);
        }
        let requests = super::request::Preview::from_sessions(
            &self.requests,
            &self.program.ops,
            bar,
            phase,
            &mut |_, _| unreachable!("list imports require a list bank"),
            &mut |_| unreachable!("text imports require a list bank"),
        );
        if let Some((_, issue)) = requests
            .as_ref()
            .and_then(|r| r.failures.iter().find(|(slot, _)| slot.is_none()))
        {
            return self.failed_point(bar.time, issue);
        }
        let candle = self.heikin_ashi.map(|state| state.preview(bar));
        let bar = candle.as_ref().unwrap_or(bar);
        for (i, (op, state)) in self.program.ops.iter().zip(&self.states).enumerate() {
            regs[i] = requests
                .as_ref()
                .and_then(|values| values.value(op))
                .unwrap_or_else(|| {
                    windows::preview(op, state, &self.windows, &regs[..i], bar, event)
                });
        }
        self.pack_point(bar.time, regs)
    }

    #[inline]
    fn pack_point<R: Index<usize, Output = f64> + ?Sized>(
        &self,
        time: i64,
        regs: &R,
    ) -> IndicatorPoint {
        use crate::series::IndicatorValues;
        let outputs = &self.program.output_regs;
        let count = outputs.len();
        let values = if count <= MAX_INDICATOR_OUTPUTS {
            let mut data = [f64::NAN; MAX_INDICATOR_OUTPUTS];
            for (v, &r) in data.iter_mut().zip(outputs) {
                *v = regs[r as usize];
            }
            IndicatorValues::Inline(data)
        } else {
            IndicatorValues::Wide(outputs.iter().map(|&r| regs[r as usize]).collect())
        };
        IndicatorPoint {
            time,
            values,
            len: count as u8,
        }
    }
}

impl StreamingIndicator for FormulaStreamingIndicator {
    fn as_formula_mut(&mut self) -> Option<&mut Self> {
        Some(self)
    }
    fn as_formula(&self) -> Option<&Self> {
        Some(self)
    }

    fn spec(&self) -> &IndicatorSpec {
        &self.spec
    }

    fn output_keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn output_count(&self) -> usize {
        self.output_keys.len()
    }

    fn output_key_at(&self, slot: usize) -> &str {
        &self.output_keys[slot]
    }

    fn operand_slot(&self, key: &str) -> Option<usize> {
        self.program
            .outputs
            .iter()
            .position(|o| o.key == key && o.is_operand())
    }

    fn reset(&mut self) {
        for session in &mut self.requests {
            session.reset();
        }
        if let Some(state) = &mut self.heikin_ashi {
            *state = Default::default();
        }
        self.states = build_states(&self.program);
        self.windows = windows::bind(&self.program.ops, &mut self.states);
        if let Some(lists) = &mut self.lists {
            lists.reset();
        }
        self.bar_count = 0;
        self.diagnostics = Default::default();
        self.fault = None;
        self.last_tick = None;
        self.scratch.fill(f64::NAN);
    }

    fn commit_history(
        &mut self,
        bars: &[Bar],
        cancelled: &dyn Fn() -> bool,
        record: &mut dyn FnMut(IndicatorPoint),
    ) -> bool {
        self.commit_columns(bars, cancelled, record)
    }

    fn update_live(&self, live_bar: &Bar) -> IndicatorPoint {
        self.preview_phase(live_bar, self.live_phase(live_bar, false))
    }

    fn commit_bar(&mut self, closed_bar: &Bar) -> IndicatorPoint {
        self.commit_at(closed_bar, Phase::History)
    }

    fn begin_stream(&mut self, opening_ms: i64) {
        for session in &mut self.requests {
            session.prepare_opening(opening_ms);
            session.mark_stream(true);
        }
    }

    fn prepare_snapshot(
        &mut self,
        bars: &[Bar],
        closed: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        self.bar_count != 0
            || bars.is_empty()
            || self
                .requests
                .iter_mut()
                .all(|r| r.prepare_snapshot(bars, closed, cancelled))
    }

    // Let concrete callers specialize the per-point callback through the
    // snapshot boundary and the column loop without changing the bar clock.
    #[inline]
    fn commit_snapshot(
        &mut self,
        history: &[Bar],
        closed_chart: bool,
        cancelled: &dyn Fn() -> bool,
        record: &mut dyn FnMut(IndicatorPoint),
    ) -> bool {
        let Some((last, prefix)) = history.split_last() else {
            return true;
        };
        if !self.prepare_snapshot(history, closed_chart, cancelled)
            || !self.commit_columns(prefix, cancelled, record)
            || cancelled()
        {
            return false;
        }
        record(self.commit_at(last, Phase::HistoryEnd { closed_chart }));
        true
    }

    fn accept_update(&mut self, bar: &Bar) -> IndicatorPoint {
        self.accept_sample(bar, None, true)
    }
    fn accept_snapshot_tail(&mut self, bar: &Bar) -> IndicatorPoint {
        self.accept_observed(bar, None)
    }
    fn confirm_snapshot_tail(&mut self, bar: &Bar) -> IndicatorPoint {
        let listener = std::mem::take(&mut self.events);
        let point = self.confirm_update(bar);
        self.events = listener;
        point
    }

    fn confirm_update(&mut self, bar: &Bar) -> IndicatorPoint {
        self.commit_at(bar, self.live_phase(bar, true))
    }
}
