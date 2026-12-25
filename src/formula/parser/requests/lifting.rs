//! Keep the dynamic target selector inside its loop, but move the target
//! expression out as a unit. That expression can itself contain a loop.
//! All registers stay stable during lowering and are renumbered once,
//! before projection separates the caller and its requested programs.
use super::{error, Compiler, FormulaError, IrOp, Reg, Span};
use crate::formula::parser::Repeat;

#[derive(Default)]
pub(in crate::formula::parser) struct LoopSites {
    pub(in crate::formula::parser) open: Option<usize>,
    before: Vec<Option<usize>>,
}

impl LoopSites {
    pub(in crate::formula::parser) fn moved(&self, i: usize) -> bool {
        self.before.get(i).is_some_and(Option::is_some)
    }

    pub(in crate::formula::parser) fn record(
        &mut self,
        ops: &[IrOp],
        first: usize,
        roots: &[Reg],
        at: Span,
    ) -> Result<(), FormulaError> {
        let Some(open) = self.open else { return Ok(()) };
        self.before.resize(ops.len(), None);
        let mut pending = roots.to_vec();
        for (i, mut op) in ops.iter().copied().enumerate().skip(first) {
            // A nested request already belongs before its own loop.
            self.before[i].get_or_insert(open);
            op.inputs(|r| pending.push(*r));
        }
        // A wrapper can receive a pure caller expression (e.g. H + L).
        // Follow the actual dependencies instead of banning parameters.
        while let Some(r) = pending.pop() {
            let i = usize::from(r);
            if i < open || i >= first || self.moved(i) {
                continue;
            }
            use IrOp::*;
            let mut op = ops[i];
            match op {
                Const(_) | Bar(_) | External(_) | Unary { .. } | Binary { .. }
                | MathUnary { .. } | Color(_) | Text { .. } | Calendar(_) | If { .. } | Select { .. }
                | Nz { .. } | Max { .. } | Min { .. } | Between { .. } | Clamp { .. } => {}
                _ => return Err(error(at, "REQUEST expression must be loop-invariant. Use the loop variable in the symbol or timeframe, or apply it after the request")),
            }
            self.before[i] = Some(open);
            op.inputs(|r| pending.push(*r));
        }
        Ok(())
    }
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn lift_requests(&mut self) {
        if self.request_loops.before.is_empty() {
            return;
        }
        // Each relocation points strictly backwards to an enclosing loop.
        // The recursion is bounded by the compiler's request/loop depth.
        fn emit(i: usize, before: &[Vec<usize>], order: &mut Vec<usize>) {
            for &child in &before[i] {
                emit(child, before, order);
            }
            order.push(i);
        }
        let n = self.ops.len();
        let mut before = vec![Vec::new(); n];
        for (i, &at) in self.request_loops.before.iter().enumerate() {
            if let Some(open) = at {
                before[open].push(i);
            }
        }
        let mut order = Vec::with_capacity(n);
        for i in 0..n {
            if !self.request_loops.moved(i) {
                emit(i, &before, &mut order);
            }
        }
        let mut remap = vec![0; n];
        for (pos, &i) in order.iter().enumerate() {
            remap[i] = pos as Reg;
        }
        let translate = |r: &mut Reg| *r = remap[usize::from(*r)];
        self.ops = order
            .iter()
            .map(|&i| {
                let mut op = self.ops[i];
                if let IrOp::Repeat(Repeat::Open { len, .. }) = &mut op {
                    let end = i + usize::from(*len) - 1;
                    *len = remap[end] - remap[i] + 1;
                }
                op.inputs(translate);
                op
            })
            .collect();
        for r in &mut self.output_regs {
            translate(r);
        }
        for site in &mut self.requests {
            translate(&mut site.root);
            translate(&mut site.receiver);
        }
        for (reg, _) in &mut self.discovery_masks {
            translate(reg);
        }
        self.request_bindings.reorder(&remap);
        self.scalars.reorder(&order);
    }
}
