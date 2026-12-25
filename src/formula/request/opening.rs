//! Evaluate only what the target can know at its opening. Pure historical
//! expressions can be shifted to the preceding close. An opening price,
//! time or window on those inputs needs a real first constituent instead.
use super::{refresh_outputs, slot_bit, CompiledFormula, FormulaError, IrOp, Rate};
use crate::formula::parser::{BarField, BinaryOp, Reg, MAX_FORMULA_OPS};

pub(super) enum Projection {
    PriorClose(super::SlotMask),
    CurrentOpen,
}

pub(super) fn project(
    child: &mut CompiledFormula,
    line: usize,
    column: usize,
) -> Result<Projection, FormulaError> {
    use IrOp::*;
    let unconfirmed = || {
        FormulaError::new(
            "Higher-timeframe barmerge.lookahead_on needs opening inputs or confirmed history on every data path, e.g. (H[1]+L[1])/2, to avoid future data",
            line, column,
        )
    };
    let too_large = || {
        FormulaError::new(
            "REQUEST opening expression exceeds the formula instruction budget",
            line,
            column,
        )
    };
    let automatic = child
        .requests
        .iter()
        .filter(|p| matches!(p.target.rate, Some(Rate::Conversion)))
        .flat_map(|p| &p.slots)
        .fold(0, |mask, (s, _)| mask | slot_bit(*s));
    let mut current = false;
    let size = child.ops.len();
    let mut required = vec![false; size];
    for &root in &child.output_regs {
        required[usize::from(root)] = true;
    }
    // Check both branches of an IF. A positive lag cuts a dependency
    // path. Current windows are safe only if ALL their inputs are safe.
    for i in (0..size).rev() {
        if !required[i] {
            continue;
        }
        let mut op = child.ops[i];
        match op {
            Ref { lag: 1.., .. } | Const(_) | Bar(BarField::Property(_)) => {}
            External(s) if automatic & slot_bit(s) != 0 => {}
            Bar(
                BarField::Open
                | BarField::Time
                | BarField::BarIndex
                | BarField::Boundary(_)
                | BarField::Session(_),
            ) => current = true,
            Calendar(_)
            | WindowInput { .. }
            | Sample { .. }
            | Hold { .. }
            | Diff { .. }
            | Roc { .. }
            | Rolling { .. }
            | PineExtreme { .. }
            | Ma { .. }
            | Sum { .. }
            | Ema { .. }
            | EmaSma { .. }
            | TdxSma { .. }
            | Rma { .. }
            | Wma { .. }
            | Dma { .. }
            | Std { .. }
            | Var { .. }
            | Avedev { .. }
            | Hhv { .. }
            | Llv { .. }
            | HhvBars { .. }
            | LlvBars { .. }
            | Slope { .. }
            | LinReg { .. }
            | CrossUp { .. }
            | CrossDown { .. }
            | Count { .. }
            | Exist { .. }
            | Every { .. }
            | BarsLast { .. }
            | BarsSince { .. }
            | ValueWhen { .. }
            | Rsi { .. } => {
                current = true;
                op.inputs(|r| required[usize::from(*r)] = true);
            }
            Unary { .. }
            | MathUnary { .. }
            | Binary { .. }
            | Max { .. }
            | Min { .. }
            | Nz { .. }
            | If { .. }
            | Select { .. }
            | Between { .. }
            | Clamp { .. }
            | Color(_)
            | Text { .. } => op.inputs(|r| required[usize::from(*r)] = true),
            _ => return Err(unconfirmed()),
        }
    }

    if current {
        // An effect outside the output graph can still inspect this
        // candle. Do not run such an effect on a provisional opening.
        if child
            .ops
            .iter()
            .any(|op| matches!(op, Raise { .. } | RequestCheck { .. }))
        {
            return Err(unconfirmed());
        }
        return Ok(Projection::CurrentOpen);
    }
    // Pull only compiler-inserted currency multipliers across the
    // projection. An arbitrary user-written external input must still
    // pass the history check below. One fixing serves the whole tuple.
    let mut converted = 0;
    for request in &mut child.requests {
        if !matches!(request.target.rate, Some(Rate::Conversion)) {
            continue;
        }
        let slots = request.slots.iter().fold(0, |m, (s, _)| m | slot_bit(*s));
        for (i, root) in child.output_regs.iter_mut().enumerate() {
            if let Binary {
                op: BinaryOp::Mul,
                lhs,
                rhs,
            } = child.ops[usize::from(*root)]
            {
                if matches!(child.ops[usize::from(rhs)], External(s) if slots & slot_bit(s) != 0) {
                    *root = lhs;
                    converted |= 1u128 << i;
                    request.target.rate = Some(Rate::AtBoundary);
                }
            }
        }
    }
    // A shared node can be needed at both offsets. Keep original registers
    // available for deeper references and feedback, and append at most one
    // shifted copy per node. Compaction drops the unused versions.
    let mut shifted = Vec::<Reg>::with_capacity(size);
    for (i, needed) in required.into_iter().enumerate() {
        let original = i as Reg;
        let mut op = child.ops[i];
        let reg = if !needed {
            original
        } else if let Ref { src, lag: 1 } = op {
            src
        } else {
            if let Ref { lag, .. } = &mut op {
                *lag -= 1;
            } else {
                op.inputs(|r| *r = shifted[usize::from(*r)]);
            }
            if op == child.ops[i] {
                original
            } else {
                let r = Reg::try_from(child.ops.len()).map_err(|_| too_large())?;
                child.ops.push(op);
                r
            }
        };
        shifted.push(reg);
    }
    for root in &mut child.output_regs {
        let next = shifted[usize::from(*root)];
        // A standalone literal has no history edge to publish.
        if next == *root {
            return Err(unconfirmed());
        }
        *root = next;
    }
    refresh_outputs(child);
    if child.ops.len() > MAX_FORMULA_OPS {
        return Err(too_large());
    }
    Ok(Projection::PriorClose(converted))
}

impl super::Session {
    // A single non-mutating evaluation on the first constituent supplies
    // the entire tuple. The real target close alone advances its history.
    pub(super) fn sample_open(
        &self,
        bar: &super::Bar,
        phase: super::Phase,
    ) -> super::IndicatorPoint {
        let opening = super::Bar {
            time: bar.time,
            open: bar.open,
            high: bar.open,
            low: bar.open,
            close: bar.open,
            volume: 0.,
        };
        self.engine.preview_phase(&opening, phase)
    }

    pub(super) fn publish_opening(
        &self,
        point: Option<&super::IndicatorPoint>,
        fresh: bool,
        publish: &mut impl FnMut(usize, f64),
        intern: &mut dyn FnMut(&str) -> f64,
    ) -> Option<super::Failure> {
        for &(reg, i, merge) in &self.outputs {
            let value = point
                .filter(|_| fresh || !merge.gaps())
                .map_or(f64::NAN, |p| super::receive(p, i, intern));
            publish(reg, value);
        }
        self.failure(point)
    }
}
