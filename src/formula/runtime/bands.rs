//! Lower a complete channel expression to a fixed sequence of kernels.
//! Match dependencies in the compact IR, independent of names, plotting
//! order, price field, factor, periods and sample/population convention.
//! A different graph stays on the general path. All registers remain valid.
use super::{bar_value, commit, eval_binary, std_dev, welford_sample, BarField, IrOp, OpState};
use crate::formula::parser::{BinaryOp, Reg};
use crate::model::Bar;

#[derive(Debug, Clone, Copy)]
pub(super) struct Bands {
    input: (Reg, BarField),
    average: (Reg, usize),
    deviation: (Reg, usize, bool),
    factor: (Reg, f64),
    width: Reg,
    upper: Option<Reg>,
    lower: Option<Reg>,
}

impl Bands {
    pub fn detect(ops: &[IrOp]) -> Option<Self> {
        // Bar, MA, standard deviation, multiplier, width, and either or
        // both boundaries. Anything else must execute through the interpreter.
        if !(6..=7).contains(&ops.len()) {
            return None;
        }
        let mut input = None;
        let mut average = None;
        let mut deviation = None;
        let mut factor = None;
        let mut width = None;
        let mut upper = None;
        let mut lower = None;
        for (index, &op) in ops.iter().enumerate() {
            let out = index as Reg;
            match op {
                IrOp::Bar(field)
                    if input.is_none()
                        && !matches!(field, BarField::State(_) | BarField::ObservedTime(_)) =>
                {
                    input = Some((out, field))
                }
                IrOp::Const(n) if factor.is_none() => factor = Some((out, n.value())),
                IrOp::Ma { src, period } if average.is_none() && src == input?.0 => {
                    average = Some((out, period))
                }
                IrOp::Std {
                    src,
                    period,
                    sample,
                } if deviation.is_none() && src == input?.0 => {
                    deviation = Some((out, period, sample))
                }
                IrOp::Binary { op, lhs, rhs } => {
                    let pair = |x, y| (lhs == x && rhs == y) || (lhs == y && rhs == x);
                    match op {
                        BinaryOp::Mul if width.is_none() && pair(deviation?.0, factor?.0) => {
                            width = Some(out)
                        }
                        BinaryOp::Add if upper.is_none() && pair(average?.0, width?) => {
                            upper = Some(out)
                        }
                        BinaryOp::Sub if lower.is_none() && lhs == average?.0 && rhs == width? => {
                            lower = Some(out)
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        Some(Self {
            input: input?,
            average: average?,
            deviation: deviation?,
            factor: factor?,
            width: width?,
            upper,
            lower,
        })
    }

    pub fn commit(self, states: &mut [OpState], regs: &mut [f64], bar: &Bar, index: usize) {
        let (field, source) = self.input;
        let (avg, n) = self.average;
        let (sd, k, sample) = self.deviation;
        let (scale, factor) = self.factor;
        let x = bar_value(source, bar, super::Execution::history(index));
        let OpState::SumWin { win, .. } = &mut states[avg as usize] else {
            unreachable!("validated moving average")
        };
        let center = commit::ma(win, n, x);
        let OpState::WelfordWin { win, .. } = &mut states[sd as usize] else {
            unreachable!("validated deviation")
        };
        let elem = welford_sample(x);
        let deviation = std_dev(win, k, sample, elem);
        win.push(elem);
        let width = eval_binary(BinaryOp::Mul, factor, deviation);
        regs[field as usize] = x;
        regs[avg as usize] = center;
        regs[sd as usize] = deviation;
        regs[scale as usize] = factor;
        regs[self.width as usize] = width;
        if let Some(r) = self.upper {
            regs[r as usize] = eval_binary(BinaryOp::Add, center, width);
        }
        if let Some(r) = self.lower {
            regs[r as usize] = eval_binary(BinaryOp::Sub, center, width);
        }
    }
}
