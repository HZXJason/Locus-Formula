//! Preview and commit walk the same bounded regions. A write journal
//! covers the outermost runtime loop and all recursive child regions.
use super::super::{commit_op_state, eval_op_immutable, windows, Execution, OpState};
use super::{address, evaluate, is_truthy, Bar, Cells, Change, Clock, Frame, IrOp, Ring};
use crate::formula::parser::Repeat;

mod events;

// Only the chart endpoint may use a larger, explicitly requested allowance.
// Child clocks have their own header and do not inherit the parent's budget.
pub(super) fn loop_steps(program: &super::super::CompiledFormula, event: Execution) -> usize {
    use crate::formula::parser::{BarStatus, DEFAULT_LOOP_STEPS, MAX_LAST_BAR_STEPS};
    match program.header.as_ref().and_then(|h| h.max_last_bar_steps) {
        Some(n) if event.read(BarStatus::Last) != 0. => n.min(MAX_LAST_BAR_STEPS),
        _ => DEFAULT_LOOP_STEPS,
    }
}

// A direct MAP traversal forbids structural changes to the map even from
// helpers, aliases and child loops. Replacing existing values remains valid.
struct MapLock<'a> {
    root: usize,
    len: usize,
    parent: Option<&'a MapLock<'a>>,
}
impl MapLock<'_> {
    fn intact(&self, rings: &[Ring]) -> bool {
        rings[self.root].len == self.len && self.parent.is_none_or(|p| p.intact(rings))
    }
}

// Save the live part of each edited ring once. A growth can relocate a
// neighbouring buffer. Rollback keeps the new storage but restores the old
// logical sequence and descriptor. Unrelated banks and drawing cells stay put.
#[derive(Debug, Default, Clone)]
pub(super) struct Journal {
    // One slot per written local history site, independent of the number
    // of iterations. A stored NA is distinct from no evaluation.
    samples: std::collections::HashMap<usize, windows::Sample>,
    // Write-through values within a single execution. A fresh preview
    // starts from the caller's ordinary or accepted-tick snapshot.
    feedback: std::collections::HashMap<usize, f64>,
    seen: Vec<bool>,
    changes: Vec<(usize, Ring, usize, usize)>,
    data: Vec<f64>,
}

impl Journal {
    fn save(&mut self, index: usize, rings: &[Ring], cells: &[f64], drawing: bool) {
        if index >= rings.len() || self.seen[index] {
            return;
        }
        self.seen[index] = true;
        let ring = rings[index];
        let count = if drawing {
            ring.len * super::ROW_WIDTH
        } else {
            ring.len
        };
        self.changes.push((index, ring, self.data.len(), count));
        if drawing {
            self.data
                .extend_from_slice(&cells[ring.base..ring.base + count]);
        } else {
            self.data.extend(ring.elements(cells));
        }
    }

    fn track(&mut self, op: &IrOp, regs: &[f64], rings: &[Ring], cells: &[f64]) {
        let IrOp::ListWrite {
            list,
            guard,
            change,
            ..
        } = *op
        else {
            return;
        };
        if guard.is_some_and(|r| !is_truthy(regs[r as usize])) {
            return;
        }
        if let Some(root) = address(list.root, regs) {
            let drawing = matches!(change, Change::Draw { .. } | Change::RetainFills { .. });
            self.save(root, rings, cells, drawing);
            if let Some(slice) = rings[root].slice {
                self.save(slice.parent as usize, rings, cells, false);
            }
        }
        // Map edits affect both rings. Removing a matrix row or column
        // writes the extracted list and changes the source matrix.
        let second = match change {
            Change::Map { values, .. } => values,
            Change::Matrix(crate::formula::parser::matrices::Edit::Vector {
                source,
                remove: true,
                ..
            }) => source,
            _ => return,
        };
        if let Some(root) = address(second.root, regs) {
            self.save(root, rings, cells, false);
        }
    }

    fn finish(&mut self, commit: bool, rings: &mut [Ring], cells: &mut [f64]) {
        for (id, old, start, count) in self.changes.drain(..) {
            self.seen[id] = false;
            if !commit {
                let Ring { base, capacity, .. } = rings[id];
                rings[id] = Ring {
                    base,
                    capacity,
                    start: 0,
                    ..old
                };
                cells[base..base + count].copy_from_slice(&self.data[start..start + count]);
            }
        }
        self.data.clear();
    }
}

pub(super) fn walk(
    ops: &[IrOp],
    regs: &mut [f64],
    rings: &mut [Ring],
    (cells, initial, journal): (&mut Cells, Option<&mut Vec<f64>>, &mut Journal),
    clock: Clock<'_>,
    text: &mut Frame<'_>,
    eval: impl FnMut(usize, &IrOp, &[f64], bool) -> f64,
) {
    // Request imports and restored VARIP state can grow before the first op.
    if cells.denied {
        text.fault = Some(clock.failure(crate::memory::BUDGET_BUSY, 1, 1));
        return;
    }
    if let Some((_, issue)) = text
        .request_failures
        .iter()
        .find(|(slot, _)| slot.is_none())
    {
        text.fault = Some(issue.clone());
        return;
    }
    if let Some(issue) = text.allocation_error() {
        text.fault = Some(clock.failure(issue, 1, 1));
        return;
    }
    journal.samples.clear();
    journal.feedback.clear();
    Row {
        ops,
        regs,
        rings,
        cells,
        initial,
        journal,
        clock,
        text,
        eval,
        budget: clock.loop_steps,
        drawings: events::Events::default(),
    }
    .walk();
    // Failed interning must not turn a missing handle into a fallback
    // trade signal or a silently omitted historical request target.
    if let Some(issue) = text.allocation_error() {
        text.fault = Some(clock.failure(issue, 1, 1));
    }
}

struct Row<'a, 't, F> {
    ops: &'a [IrOp],
    regs: &'a mut [f64],
    rings: &'a mut [Ring],
    cells: &'a mut Cells,
    initial: Option<&'a mut Vec<f64>>,
    journal: &'a mut Journal,
    clock: Clock<'a>,
    text: &'a mut Frame<'t>,
    eval: F,
    budget: usize,
    drawings: events::Events,
}

impl<F: FnMut(usize, &IrOp, &[f64], bool) -> f64> Row<'_, '_, F> {
    // The surrounding region has already charged the instruction budget.
    // Pure scalar operations and materialized reads neither advance a window
    // nor participate in the write journal. Keep the original SSA prefix.
    #[inline]
    fn instruction(&mut self, pc: usize, inside: bool) {
        let prefix = &self.regs[..pc];
        self.regs[pc] = match self.ops[pc] {
            IrOp::Const(v) => v.value(),
            IrOp::Unary { .. }
            | IrOp::MathUnary { .. }
            | IrOp::Binary { .. }
            | IrOp::Max { .. }
            | IrOp::Min { .. }
            | IrOp::Nz { .. }
            | IrOp::Select { .. }
            | IrOp::If { .. }
            | IrOp::Between { .. }
            | IrOp::Clamp { .. } => super::super::eval_numeric(&self.ops[pc], prefix),
            IrOp::Field {
                list,
                object,
                offset,
            } => self.rings[list.root as usize]
                .field(prefix[object as usize], offset)
                .map_or(f64::NAN, |i| self.cells[i]),
            IrOp::ListRead { list, index } => address(list.root, prefix)
                .and_then(|r| Ring::resolve(self.rings, r))
                .map_or(f64::NAN, |ring| match index {
                    None => ring.len as f64,
                    Some(i) => ring
                        .index(prefix[i as usize])
                        .map_or(f64::NAN, |j| self.cells[ring.slot(j)]),
                }),
            _ => return self.eval_other(pc, inside),
        };
    }

    fn eval_other(&mut self, pc: usize, inside: bool) {
        let op = &self.ops[pc];
        if let IrOp::Repeat(Repeat::Issue { index, stride, .. }) = *op {
            self.regs[pc] = self.drawings.issue(self.regs[index as usize], stride);
            return;
        }
        if inside && matches!(op, IrOp::Previous { .. }) {
            if let Some(value) = self.journal.feedback.get(&pc) {
                self.regs[pc] = *value;
                return;
            }
        }
        let prefix = &self.regs[..pc];
        if inside && matches!(op, IrOp::ListWrite { .. }) {
            self.journal.track(op, prefix, self.rings, self.cells);
        }
        self.regs[pc] = evaluate(
            op,
            self.rings,
            self.cells,
            self.initial.as_deref_mut(),
            prefix,
            self.clock,
            self.text,
        )
        .unwrap_or_else(|| (self.eval)(pc, op, prefix, inside));
        if inside {
            if let Some(previous) = feedback_target(*op, self.ops) {
                self.journal.feedback.insert(previous, self.regs[pc]);
            }
            let active = match *op {
                IrOp::Hold { when, .. } => is_truthy(self.regs[when as usize]),
                _ => op
                    .window(self.ops)
                    .is_some_and(|(_, when)| when.is_none_or(|r| is_truthy(self.regs[r as usize]))),
            };
            if active {
                self.journal
                    .samples
                    .insert(pc, windows::Sample::capture(*op, self.regs, pc));
            }
        }
        if let Some(initial) = self.initial.as_deref_mut() {
            if let IrOp::ListWrite {
                list,
                change:
                    Change::SetField {
                        object,
                        offset,
                        initial: true,
                        ..
                    },
                ..
            } = *op
            {
                if let Some(i) =
                    self.rings[list.root as usize].field(self.regs[object as usize], offset)
                {
                    initial[i] = self.cells[i];
                }
            }
        }
    }

    fn walk(&mut self) {
        use crate::formula::parser::DEFAULT_LOOP_STEPS;
        let mut ordinary = DEFAULT_LOOP_STEPS;
        let mut pc = 0;
        while pc < self.ops.len() && self.text.fault.is_none() {
            if let IrOp::Repeat(Repeat::Open { len, writes, .. }) = self.ops[pc] {
                let end = pc + len as usize;
                // An outer region and all nested loops share one allowance.
                // Charge every region to the total. History-producing regions
                // also share the same ordinary quota on live and historical bars.
                let capped = self.clock.loop_steps > DEFAULT_LOOP_STEPS
                    && !self.clock.endpoint_loops.get(pc).copied().unwrap_or(false);
                let total = self.budget;
                if capped {
                    self.budget = total.min(ordinary);
                }
                let before = self.budget;
                self.text.in_repeat = true;
                let ok = if writes {
                    self.transaction(pc, end)
                } else {
                    self.region(pc, end, None)
                };
                self.text.in_repeat = false;
                if capped {
                    let spent = before - self.budget;
                    ordinary -= spent;
                    self.budget = total - spent;
                }
                if let Some(id) = self.drawings.finish(ok, self.text) {
                    self.regs[end - 1] = id;
                }
                if !ok {
                    self.journal.samples.retain(|&site, _| site < pc);
                    self.journal.feedback.retain(|&site, _| site < pc);
                    self.regs[pc..end].fill(f64::NAN);
                }
                pc = end;
            } else {
                self.instruction(pc, false);
                pc += 1;
            }
        }
    }

    #[cold]
    fn exhausted(&mut self, start: usize) -> bool {
        if let IrOp::Repeat(Repeat::Open {
            diagnostic: Some((line, column)),
            ..
        }) = self.ops[start]
        {
            self.text.fault = Some(self.clock.failure(
                "RUNTIME loop instruction budget exhausted",
                line,
                column,
            ));
        } else {
            self.text.diagnostics.loop_budget_rollbacks += 1;
        }
        // Keep the normal rollback, including the enclosing transaction.
        false
    }

    fn transaction(&mut self, start: usize, end: usize) -> bool {
        if let IrOp::Repeat(Repeat::Open { when: Some(r), .. }) = self.ops[start] {
            if !is_truthy(self.regs[r as usize]) {
                return self.region(start, end, None);
            }
        }
        self.journal.seen.resize(self.rings.len(), false);
        let ok = self.region(start, end, None);
        self.journal.finish(ok, self.rings, self.cells);
        ok
    }

    fn region(&mut self, start: usize, end: usize, parent: Option<&MapLock<'_>>) -> bool {
        let IrOp::Repeat(Repeat::Open { when, map_keys, .. }) = self.ops[start] else {
            unreachable!()
        };
        let local = map_keys
            .and_then(|r| address(r, self.regs))
            .map(|root| MapLock {
                root,
                len: self.rings[root].len,
                parent,
            });
        let lock = local.as_ref().or(parent);
        self.regs[start..end].fill(f64::NAN);
        let mut body = start + 1;
        while let IrOp::Repeat(Repeat::Phi(seed)) = self.ops[body] {
            self.regs[body] = self.regs[seed as usize];
            body += 1;
        }
        if when.is_some_and(|r| !is_truthy(self.regs[r as usize])) {
            return true;
        }
        let mut n = 0;
        loop {
            let mut pc = body;
            loop {
                if self.budget == 0 {
                    return self.exhausted(start);
                }
                self.budget -= 1;
                match self.ops[pc] {
                    IrOp::Repeat(Repeat::Open { len, .. }) => {
                        let next = pc + len as usize;
                        if !self.region(pc, next, lock) {
                            return false;
                        }
                        pc = next;
                        continue;
                    }
                    IrOp::Repeat(Repeat::Draw {
                        command,
                        when,
                        fields,
                        line,
                        column,
                    }) => {
                        if self.text.path_overflow() {
                            self.text.fault = Some(self.clock.failure(
                                "RUNTIME path snapshots exceed 800000 bytes per bar",
                                line,
                                column,
                            ));
                            return false;
                        }
                        let fields = usize::from(fields);
                        if fields > self.budget {
                            return self.exhausted(start);
                        }
                        self.budget -= fields;
                        if is_truthy(self.regs[when as usize])
                            && self
                                .drawings
                                .record(
                                    command,
                                    &self.ops[pc + 1..pc + 1 + fields],
                                    self.regs,
                                    self.text,
                                )
                                .is_err()
                        {
                            self.text.fault = Some(self.clock.failure(
                                "RUNTIME drawing events exceed 10000 edits or 800000 bytes per bar",
                                line,
                                column,
                            ));
                            return false;
                        }
                        pc += fields;
                    }
                    IrOp::Repeat(Repeat::Check(r)) => {
                        if !is_truthy(self.regs[r as usize]) {
                            return true;
                        }
                    }
                    IrOp::Repeat(Repeat::Yield { when, value }) => {
                        if when.is_none_or(|r| is_truthy(self.regs[r as usize])) {
                            self.regs[pc] = self.regs[value as usize];
                        }
                    }
                    IrOp::Repeat(Repeat::Next { value, .. }) => {
                        self.regs[pc] = self.regs[value as usize]
                    }
                    IrOp::Repeat(Repeat::End { again, limit }) => {
                        n += 1;
                        let stop = (limit != 0 && n >= limit)
                            || again.is_some_and(|r| !is_truthy(self.regs[r as usize]));
                        while let IrOp::Repeat(Repeat::Next { target, .. }) = self.ops[pc - 1] {
                            pc -= 1;
                            self.regs[target as usize] = self.regs[pc];
                        }
                        if stop {
                            return true;
                        }
                        break;
                    }
                    IrOp::Repeat(Repeat::Phi(_)) => unreachable!("Phi outside region header"),
                    _ => {
                        self.instruction(pc, true);
                        if self.text.fault.is_some() {
                            return false;
                        }
                        if matches!(
                            self.ops[pc],
                            IrOp::ListWrite {
                                change: Change::Map { .. },
                                ..
                            }
                        ) && lock.is_some_and(|p| !p.intact(self.rings))
                        {
                            return false;
                        }
                    }
                }
                pc += 1;
            }
        }
    }
}

// A Hold store backs the delayed edge of a named history. It must
// remain invisible to every iteration until the bar closes.
fn feedback_target(op: IrOp, ops: &[IrOp]) -> Option<usize> {
    match op {
        IrOp::Store { previous, src } if !matches!(ops[src as usize], IrOp::Hold { .. }) => {
            Some(previous as usize)
        }
        _ => None,
    }
}

// Advance once per close. A skipped local carries the preceding value
// across the gap. Chart-clock inputs continue even if the loop did not run.
#[derive(Debug, Clone)]
pub(super) struct Samples {
    history: Box<[usize]>,
    stores: Box<[usize]>,
}
impl Samples {
    pub(super) fn plan(ops: &[IrOp]) -> Self {
        let mut end = 0;
        let mut slots = Vec::new();
        let mut stores = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            match *op {
                IrOp::Repeat(Repeat::Open { len, .. }) => end = end.max(i + len as usize),
                IrOp::Hold { .. } | IrOp::Ref { .. } | IrOp::History { .. } if i < end => {
                    slots.push(i)
                }
                _ if i < end && op.window(ops).is_some() => slots.push(i),
                _ if i < end && feedback_target(*op, ops).is_some() => stores.push(i),
                _ => {}
            }
        }
        Self {
            history: slots.into_boxed_slice(),
            stores: stores.into_boxed_slice(),
        }
    }

    pub(super) fn is_store(&self, pc: usize) -> bool {
        self.stores.binary_search(&pc).is_ok()
    }

    // An inactive final pass, an empty loop or a rollback can leave the
    // working registers unset. Materialize just the stores, preserving
    // earlier SSA values that the caller may already have used.
    pub(super) fn publish(
        &self,
        ops: &[IrOp],
        states: &[OpState],
        regs: &mut [f64],
        journal: &Journal,
        bar: &Bar,
        event: Execution,
    ) {
        for &pc in &self.stores {
            let previous = feedback_target(ops[pc], ops).expect("feedback site");
            regs[pc] = journal.feedback.get(&previous).copied().unwrap_or_else(|| {
                eval_op_immutable(
                    &ops[previous],
                    &states[previous],
                    &regs[..previous],
                    bar,
                    event,
                )
            });
        }
    }

    #[allow(clippy::too_many_arguments)] // Keep independently borrowed register banks.
    pub(super) fn commit(
        &self,
        ops: &[IrOp],
        states: &mut [OpState],
        windows: &mut [windows::Window],
        regs: &mut [f64],
        journal: &Journal,
        bar: &Bar,
        event: Execution,
    ) {
        self.publish(ops, states, regs, journal, bar, event);
        for &i in self.history.iter() {
            let src = match ops[i] {
                IrOp::Hold { .. } => {
                    let OpState::Held(value) = &mut states[i] else {
                        unreachable!()
                    };
                    if let Some(sample) = journal.samples.get(&i) {
                        *value = sample.out;
                    }
                    regs[i] = *value;
                    continue;
                }
                IrOp::Ref { src, .. } | IrOp::History { src, .. } => src as usize,
                op => {
                    let OpState::Shared { slot, .. } = states[i] else {
                        unreachable!()
                    };
                    if let Some(sample) = journal.samples.get(&i) {
                        sample.commit(op, &mut windows[slot], bar);
                    }
                    continue;
                }
            };
            if matches!(
                ops[src],
                IrOp::Const(_) | IrOp::Bar(_) | IrOp::External(_) | IrOp::Previous { .. }
            ) {
                regs[src] = eval_op_immutable(&ops[src], &states[src], &regs[..src], bar, event);
            }
            commit_op_state(
                &ops[i],
                &mut states[i],
                &regs[..i],
                regs[i],
                bar,
                event.index,
            );
        }
    }
}
