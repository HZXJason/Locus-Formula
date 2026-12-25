//! Evaluate a bounded time slice in dependency order. Each instruction owns
//! private state and visits bars in the same order as commit_bar. A column
//! can only reference completed columns at the current row or its own history.
use super::{
    bar_value, commit, commit_op_state, eval_binary, eval_op_immutable, FormulaStreamingIndicator,
    IrOp, OpState,
};
use crate::memory::Reservation;
use crate::model::Bar;
use crate::{
    formula::multi::{ConfirmedBar, TimingError},
    series::{commit_sequential, IndicatorPoint, StreamingIndicator},
};
use std::ops::Index;

mod avedev;

const BLOCK: usize = 128;
type Column = [f64; BLOCK];

/// Adapt a row to the ordinary register interpreter for nonspecialized ops.
struct Row<'a>(&'a [Column], usize);
impl Index<usize> for Row<'_> {
    type Output = f64;
    #[inline]
    fn index(&self, reg: usize) -> &f64 {
        &self.0[reg][self.1]
    }
}

impl FormulaStreamingIndicator {
    #[inline]
    fn advance_block(&mut self, chunk: &[Bar], columns: &mut [Column]) {
        for (i, (op, state)) in self.program.ops.iter().zip(&mut self.states).enumerate() {
            let (inputs, remaining) = columns.split_at_mut(i);
            let dst = &mut remaining[0][..chunk.len()];
            eval_column(op, state, inputs, dst, chunk, self.bar_count);
        }
        self.bar_count += chunk.len();
    }

    /// Append an already time-validated prefix. Only materialize its last
    /// point. Return the extra column budget used (excluding stack space).
    /// As with commit_history, discard the engine after cancellation.
    pub fn commit_confirmed_tail(
        &mut self,
        events: &[ConfirmedBar],
        column_limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Option<IndicatorPoint>, usize), TimingError> {
        let Some(last) = events.last() else {
            return Ok((None, 0));
        };
        let n = self.program.ops.len();
        let bytes = n * std::mem::size_of::<Column>();
        let scratch = (events.len() >= BLOCK && !self.needs_rows() && bytes <= column_limit)
            .then(|| Reservation::new(bytes).ok())
            .flatten();
        let Some(_reservation) = scratch else {
            let mut point = None;
            for event in events {
                if cancelled() {
                    return Err(TimingError::Cancelled);
                }
                point = Some(self.commit_bar(&event.bar()));
            }
            return Ok((point, 0));
        };
        let mut columns = vec![[0.0; BLOCK]; n];
        let mut bars = [events[0].bar(); BLOCK];
        let mut final_row = 0;
        for chunk in events.chunks(BLOCK) {
            for (dst, event) in bars.iter_mut().zip(chunk) {
                if cancelled() {
                    return Err(TimingError::Cancelled);
                }
                *dst = event.bar();
            }
            self.advance_block(&bars[..chunk.len()], &mut columns);
            final_row = chunk.len() - 1;
        }
        Ok((
            Some(self.pack_point(last.bar().time, &Row(&columns, final_row))),
            bytes,
        ))
    }

    #[inline]
    pub(super) fn commit_columns(
        &mut self,
        bars: &[Bar],
        cancelled: &dyn Fn() -> bool,
        record: &mut dyn FnMut(IndicatorPoint),
    ) -> bool {
        // A user-defined feedback edge couples consecutive rows across
        // several instructions. Preserve event order for these programs.
        if bars.len() < BLOCK || self.needs_rows() {
            return commit_sequential(self, bars, cancelled, record);
        }
        let n = self.program.ops.len();
        // Even a maximum-length program uses at most 512 KiB for all bars.
        let Ok(_reservation) = Reservation::new(n * std::mem::size_of::<Column>()) else {
            return commit_sequential(self, bars, cancelled, record);
        };
        let mut columns = vec![[0.0; BLOCK]; n];
        for chunk in bars.chunks(BLOCK) {
            if cancelled() {
                return false;
            }
            self.advance_block(chunk, &mut columns);
            for (row, bar) in chunk.iter().enumerate() {
                record(self.pack_point(bar.time, &Row(&columns, row)));
            }
        }
        true
    }
}

fn eval_column(
    op: &IrOp,
    state: &mut OpState,
    inputs: &[Column],
    dst: &mut [f64],
    bars: &[Bar],
    start: usize,
) {
    match (*op, &mut *state) {
        (IrOp::Avedev { src, .. }, OpState::RingBuf(ring)) => {
            avedev::evaluate(ring, &inputs[src as usize], dst);
        }
        (IrOp::Const(x), _) => dst.fill(x.value()),
        (IrOp::Bar(field), _) => {
            for (i, (y, b)) in dst.iter_mut().zip(bars).enumerate() {
                *y = bar_value(field, b, super::Execution::history(start + i));
            }
        }
        (IrOp::Binary { op, lhs, rhs }, _) => {
            let (a, b) = (&inputs[lhs as usize], &inputs[rhs as usize]);
            for ((y, &x), &z) in dst.iter_mut().zip(a).zip(b) {
                *y = eval_binary(op, x, z);
            }
        }
        (
            IrOp::Ema { src, .. } | IrOp::TdxSma { src, .. },
            OpState::RecursiveEma {
                alpha,
                prev,
                initialized,
            },
        ) => {
            for (y, &x) in dst.iter_mut().zip(&inputs[src as usize]) {
                *y = commit::ema(*alpha, prev, initialized, x);
            }
        }
        (IrOp::EmaSma { src, .. }, OpState::EmaSma(ema)) => {
            for (y, &x) in dst.iter_mut().zip(&inputs[src as usize]) {
                *y = ema.eval_live(x);
                ema.commit_evaluated(x, *y);
            }
        }
        (IrOp::Ma { src, period }, OpState::SumWin { win, .. }) => {
            for (y, &x) in dst.iter_mut().zip(&inputs[src as usize]) {
                *y = commit::ma(win, period, x);
            }
        }
        (
            IrOp::Std {
                src,
                period,
                sample,
            },
            OpState::WelfordWin { win, .. },
        ) => {
            for (y, &x) in dst.iter_mut().zip(&inputs[src as usize]) {
                // Keeping the Welford push in this loop avoids a measured
                // regression in the columnar BOLL workload.
                let elem = super::welford_sample(x);
                *y = super::std_dev(win, period, sample, elem);
                win.push(elem);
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
            let up = matches!(op, IrOp::CrossUp { .. });
            for ((y, &x), &z) in dst
                .iter_mut()
                .zip(&inputs[a as usize])
                .zip(&inputs[b as usize])
            {
                *y = commit::crossing(up, prev_a, prev_b, has_prev, x, z);
            }
        }
        _ => {
            for (i, (y, b)) in dst.iter_mut().zip(bars).enumerate() {
                let row = Row(inputs, i);
                *y = eval_op_immutable(op, state, &row, b, super::Execution::history(start + i));
                if !matches!(state, OpState::None) {
                    commit_op_state(op, state, &row, *y, b, start + i);
                }
            }
        }
    }
}
