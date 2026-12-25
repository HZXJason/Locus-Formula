//! Hot paths for a committed bar. A preview remains read-only. These kernels
//! also advance the corresponding stateful instructions in column mode.
use super::*;

#[inline]
pub(super) fn ma(win: &mut TwoStackWindow<FiniteSumMonoid>, period: usize, x: f64) -> f64 {
    let elem = FiniteSumMonoid::single(x);
    let value = moving_average(win, period, elem);
    win.push(elem);
    value
}

#[inline]
pub(super) fn ema(alpha: f64, prev: &mut f64, initialized: &mut bool, x: f64) -> f64 {
    let y = ema_value(x, alpha, *prev, *initialized);
    if y.is_finite() {
        *prev = y;
        *initialized = true;
    }
    y
}

#[inline]
pub(super) fn crossing(
    up: bool,
    prev_a: &mut f64,
    prev_b: &mut f64,
    has_prev: &mut bool,
    a: f64,
    b: f64,
) -> f64 {
    let out = cross(up, *prev_a, *prev_b, a, b, *has_prev);
    *prev_a = a;
    *prev_b = b;
    *has_prev = true;
    out
}

/// The general evaluator separates preview from commit. For these common
/// instructions we can avoid looking up the opcode and state a second time.
#[inline]
pub(super) fn scalar(
    op: &IrOp,
    state: &mut OpState,
    regs: &[f64],
    bar: &Bar,
    event: Execution,
) -> f64 {
    match (*op, &mut *state) {
        (IrOp::Const(x), _) => x.value(),
        (IrOp::Bar(field), _) => bar_value(field, bar, event),
        (IrOp::Binary { op, lhs, rhs }, _) => {
            eval_binary(op, regs[lhs as usize], regs[rhs as usize])
        }
        (
            IrOp::Ema { src, .. } | IrOp::TdxSma { src, .. },
            OpState::RecursiveEma {
                alpha,
                prev,
                initialized,
            },
        ) => ema(*alpha, prev, initialized, regs[src as usize]),
        (IrOp::Ma { src, period }, OpState::SumWin { win, .. }) => {
            ma(win, period, regs[src as usize])
        }
        (
            IrOp::Std {
                src,
                period,
                sample,
            },
            OpState::WelfordWin { win, .. },
        ) => {
            let elem = welford_sample(regs[src as usize]);
            let value = std_dev(win, period, sample, elem);
            win.push(elem);
            value
        }
        (
            IrOp::CrossUp { a, b } | IrOp::CrossDown { a, b },
            OpState::Cross {
                prev_a,
                prev_b,
                has_prev,
            },
        ) => crossing(
            matches!(op, IrOp::CrossUp { .. }),
            prev_a,
            prev_b,
            has_prev,
            regs[a as usize],
            regs[b as usize],
        ),
        _ => {
            let out = eval_op_immutable(op, state, regs, bar, event);
            if !matches!(state, OpState::None) {
                commit_op_state(op, state, regs, out, bar, event.index);
            }
            out
        }
    }
}
