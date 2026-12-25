//! SHARED and RUNTIME calls preview each pass against the last committed
//! window. Commit the final active instruction once per bar.
//! Slots are created at instantiation. No window is copied during a tick.
use super::{commit, commit_op_state, eval_op_immutable, is_truthy, Execution, IrOp, OpState};
use crate::model::Bar;

#[derive(Clone, Debug)]
pub(super) struct Window {
    pub(super) inner: OpState,
    ticks: usize,
    pending: Option<usize>,
}

pub(super) fn bind(ops: &[IrOp], states: &mut [OpState]) -> Vec<Window> {
    let mut windows = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let Some((owner, when)) = op.window(ops) else {
            continue;
        };
        let slot = if let Some(owner) = owner {
            let OpState::Shared { slot, .. } = states[usize::from(owner)] else {
                unreachable!("window owner must precede its aliases")
            };
            slot
        } else {
            let slot = windows.len();
            windows.push(Window {
                inner: std::mem::replace(&mut states[i], OpState::None),
                ticks: 0,
                pending: None,
            });
            slot
        };
        states[i] = OpState::Shared {
            slot,
            when: when.map(usize::from),
        };
    }
    windows
}

#[inline]
pub(super) fn preview(
    op: &IrOp,
    state: &OpState,
    windows: &[Window],
    regs: &[f64],
    bar: &Bar,
    event: Execution,
) -> f64 {
    let OpState::Shared { slot, when } = *state else {
        return eval_op_immutable(op, state, regs, bar, event);
    };
    if when.is_some_and(|r| !is_truthy(regs[r])) {
        return f64::NAN;
    }
    let window = &windows[slot];
    eval_op_immutable(
        op,
        &window.inner,
        regs,
        bar,
        Execution {
            index: window.ticks,
            ..event
        },
    )
}

#[inline]
pub(super) fn step(
    op: &IrOp,
    state: &mut OpState,
    windows: &mut [Window],
    regs: &[f64],
    bar: &Bar,
    event: Execution,
) -> f64 {
    let OpState::Shared { slot, when } = *state else {
        return commit::scalar(op, state, regs, bar, event);
    };
    if when.is_some_and(|r| !is_truthy(regs[r])) {
        return f64::NAN;
    }
    let window = &mut windows[slot];
    // regs is the SSA prefix. A missing result is still an active sample,
    // so gate on the execution predicate, never on the numeric payload.
    window.pending = Some(regs.len());
    eval_op_immutable(
        op,
        &window.inner,
        regs,
        bar,
        Execution {
            index: window.ticks,
            ..event
        },
    )
}

pub(super) fn finish(windows: &mut [Window], ops: &[IrOp], regs: &[f64], bar: &Bar) {
    for window in windows {
        if let Some(i) = window.pending.take() {
            commit_op_state(
                &ops[i],
                &mut window.inner,
                &regs[..i],
                regs[i],
                bar,
                window.ticks,
            );
            window.ticks += 1;
        }
    }
}

// A repeated instruction overwrites its operands during the next pass.
// Keep just the last active inputs (at most source, length and bias) and
// its result. Failed outer loops drop these with the mutation journal.
#[derive(Clone, Debug)]
pub(super) struct Sample {
    pub(super) out: f64,
    inputs: [f64; 3],
}

impl Sample {
    pub(super) fn capture(mut op: IrOp, regs: &[f64], pc: usize) -> Self {
        let mut inputs = [0.; 3];
        let mut index = 0;
        op.inputs(|r| {
            inputs[index] = regs[usize::from(*r)];
            index += 1;
        });
        Self {
            out: regs[pc],
            inputs,
        }
    }

    pub(super) fn commit(&self, mut op: IrOp, window: &mut Window, bar: &Bar) {
        // Rebase the instruction onto the saved tuple in SSA operand order.
        let mut index = 0;
        op.inputs(|r| {
            *r = index;
            index += 1;
        });
        commit_op_state(
            &op,
            &mut window.inner,
            &self.inputs,
            self.out,
            bar,
            window.ticks,
        );
        window.ticks += 1;
    }
}
