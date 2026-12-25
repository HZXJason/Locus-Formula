//! Conservative upper bounds for identity queues and moving windows. Work forward through
//! the existing SSA once, so a long arithmetic chain cannot recurse here.
//! None means unknown. A bound applies only when the sample is finite.
use super::super::super::{
    BinaryOp, Compiler, IrOp, MathUnaryOp, Reg, Scalar, MAX_FORMULA_HISTORY,
};

#[derive(Clone, Copy)]
pub(in crate::formula::parser) struct Lag {
    pub(in crate::formula::parser) depth: usize,
    pub(in crate::formula::parser) index: Option<Reg>,
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn integer_bound(&mut self, index: Reg) -> Option<usize> {
        let last = usize::from(index);
        while self.lists.history.bounds.len() <= last {
            let pos = self.lists.history.bounds.len();
            let all = &self.lists.history.bounds;
            let bound = |id: Reg| all[usize::from(id)];
            let both = |a, b| bound(a).zip(bound(b)).map(|(a, b)| f64::max(a, b));
            let n = match self.ops[pos] {
                IrOp::Const(x) => {
                    let n = x.value();
                    // NA can never select an older object.
                    Some(if n.is_finite() { n } else { 0. })
                }
                IrOp::If {
                    then_r: a,
                    else_r: b,
                    ..
                }
                | IrOp::Select {
                    selected: a,
                    fallback: b,
                    ..
                }
                | IrOp::Nz {
                    src: a,
                    fallback: b,
                }
                | IrOp::Clamp { lo: a, hi: b, .. }
                | IrOp::Max { lhs: a, rhs: b } => both(a, b),
                IrOp::Min { lhs, rhs } => match (bound(lhs), bound(rhs)) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                },
                IrOp::MathUnary {
                    op: MathUnaryOp::Int,
                    src,
                } => bound(src).map(f64::trunc),
                IrOp::MathUnary {
                    op: MathUnaryOp::Floor,
                    src,
                } => bound(src).map(f64::floor),
                IrOp::MathUnary {
                    op: MathUnaryOp::Ceil,
                    src,
                } => bound(src).map(f64::ceil),
                IrOp::Binary {
                    op: BinaryOp::Mod | BinaryOp::FloorMod,
                    lhs,
                    rhs,
                } => self.const_value(rhs).filter(|x| x.is_finite()).map(|x| {
                    if self.scalars.get(lhs) == Scalar::Int && self.scalars.get(rhs) == Scalar::Int
                    {
                        (x.abs() - 1.).max(0.)
                    } else {
                        x.abs()
                    }
                }),
                IrOp::Binary {
                    op: BinaryOp::Add,
                    lhs,
                    rhs,
                } => bound(lhs).zip(bound(rhs)).map(|(a, b)| a + b),
                IrOp::Binary {
                    op: BinaryOp::Sub,
                    lhs,
                    rhs,
                } => bound(lhs).zip(self.const_value(rhs)).map(|(a, b)| a - b),
                IrOp::Binary {
                    op: BinaryOp::Mul,
                    lhs,
                    rhs,
                } => {
                    let product = |a, b| {
                        bound(a)
                            .zip(self.const_value(b))
                            .filter(|(_, b)| *b >= 0.)
                            .map(|(a, b)| a * b)
                    };
                    product(lhs, rhs).or_else(|| product(rhs, lhs))
                }
                IrOp::Sample { src, .. }
                | IrOp::Hold { src, .. }
                | IrOp::Ref { src, .. }
                | IrOp::History { src, .. } => bound(src),
                _ => None,
            };
            self.lists.history.bounds.push(n.filter(|x| x.is_finite()));
        }
        let upper = self.lists.history.bounds[last]?;
        (upper <= MAX_FORMULA_HISTORY as f64).then_some(upper.max(0.).floor() as usize)
    }
}
