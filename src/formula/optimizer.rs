//! Optimization after validation. Every original instruction counts against the
//! source budget, including dead instructions and constant period expressions.
use super::parser::{BarField, IrOp, RaiseReason, Reg};
use std::collections::HashMap;

mod feedback;
use feedback::StateGraph;

/// Extra endpoint work is safe for explicitly last-bar regions and for
/// temporary calculations that cannot change a later candle. Follow the same
/// dependencies as the optimizer, including aliases and delayed feedback.
pub(super) fn endpoint_loops(program: &super::CompiledFormula) -> Box<[bool]> {
    use super::parser::{BarStatus, BinaryOp, Repeat, DEFAULT_LOOP_STEPS};
    let ops = &program.ops;
    if !program
        .header
        .as_ref()
        .and_then(|h| h.max_last_bar_steps)
        .is_some_and(|n| n > DEFAULT_LOOP_STEPS)
        || !ops
            .iter()
            .any(|op| matches!(op, IrOp::Repeat(Repeat::Open { .. })))
    {
        return Box::default();
    }
    // A true bit proves this gate is false on every non-last candle.
    // Nested IF branches lower to selects with a false fallback.
    let mut off = vec![false; ops.len()];
    let mut roots = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        off[i] = match *op {
            IrOp::Const(x) => !super::parser::is_truthy(x.value()),
            IrOp::Bar(BarField::State(BarStatus::Last)) => true,
            IrOp::Binary {
                op: BinaryOp::And | BinaryOp::AndThen,
                lhs,
                rhs,
            } => off[lhs as usize] || off[rhs as usize],
            IrOp::Binary {
                op: BinaryOp::Or | BinaryOp::OrElse,
                lhs,
                rhs,
            } => off[lhs as usize] && off[rhs as usize],
            IrOp::If {
                cond,
                then_r,
                else_r,
            } => off[else_r as usize] && (off[cond as usize] || off[then_r as usize]),
            _ => false,
        };
        // Bar fields are inputs, even when their warm-up needs a full prefix.
        if matches!(op, IrOp::Bar(_)) {
            continue;
        }
        if op.history_cost() != (0, 0, false)
            || matches!(
                op,
                IrOp::ListWrite { .. }
                    | IrOp::Store { .. }
                    | IrOp::Scan { .. }
                    | IrOp::EmitEvent { .. }
                    | IrOp::Raise { .. }
                    | IrOp::RequestCheck { .. }
            )
        {
            roots.push(i as Reg);
        }
    }
    let carried = StateGraph::new(ops).expect("loop graph").reachable(&roots);
    let mut eligible = vec![false; ops.len()];
    let mut ordinary_end = 0;
    let mut pc = 0;
    while pc < ops.len() {
        if let IrOp::Repeat(Repeat::Open { when, len, .. }) = ops[pc] {
            eligible[pc] = when.is_some_and(|r| off[r as usize]);
            if carried[pc] && !eligible[pc] {
                ordinary_end = pc + len as usize;
            }
            pc += len as usize;
        } else {
            pc += 1;
        }
    }
    // A pure loop ahead of a stateful one can still change its outcome by
    // spending the shared ordinary quota. Only the pure suffix is independent.
    for (pc, op) in ops.iter().enumerate().skip(ordinary_end) {
        if matches!(op, IrOp::Repeat(Repeat::Open { .. })) {
            eligible[pc] = true;
        }
    }
    if eligible.contains(&true) {
        eligible.into_boxed_slice()
    } else {
        Box::default()
    }
}

/// Structural history for one output, in bars including the current bar.
/// A finite window may still produce NA (missing input, conditional signals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputHistory {
    /// Structural window size including the current observation.
    pub window_bars: usize,
    /// Estimated warm-up in bars for this output.
    pub recommended_warmup: usize,
    /// Exact reproduction needs the original start or a compatible checkpoint.
    pub requires_prefix: bool,
}

pub(super) fn isolate_selector_inputs(ops: &mut [IrOp], sites: &[Reg]) {
    let Some(graph) = StateGraph::selection(ops) else {
        return;
    };
    for (op, live) in ops.iter_mut().zip(graph.reachable(sites)) {
        if !live {
            match op {
                IrOp::External(_) => *op = IrOp::Const(super::parser::Literal::number(f64::NAN)),
                IrOp::List { request, .. } => *request = None,
                _ => {}
            }
        }
    }
}

impl IrOp {
    /// Visit all incoming edges in operand order. Reuse this exhaustive list for
    /// liveness, renumbering, and history analysis when extending the IR.
    pub(super) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        use IrOp::*;
        match self {
            Repeat(op) => op.inputs(visit),
            Discover {
                symbol,
                period,
                currency,
                when,
                ..
            } => {
                visit(symbol);
                visit(period);
                if let Some(reg) = currency {
                    visit(reg);
                }
                if let Some(reg) = when {
                    visit(reg);
                }
            }
            RequestCheck {
                when,
                receiver: message,
                ..
            }
            | Raise {
                when,
                reason: RaiseReason::Message(message),
                ..
            }
            | EmitEvent { when, message, .. } => {
                if let Some(reg) = when {
                    visit(reg);
                }
                visit(message);
            }
            Raise {
                when,
                reason: RaiseReason::Index { list, index, .. },
                ..
            } => {
                if let Some(reg) = when {
                    visit(reg);
                }
                visit(&mut list.root);
                visit(&mut list.version);
                visit(index);
            }
            Calendar(q) => q.inputs(visit),
            Const(_) | Bar(_) | External(_) | Feed(_) | Tr | Obv | Previous { .. } => {}
            Atr { when, .. } => {
                if let Some(r) = when {
                    visit(r);
                }
            }
            WindowInput { owner, when, src } => {
                for r in [owner, when, src].into_iter().flatten() {
                    visit(r);
                }
            }
            Color(op) => op.inputs().iter_mut().for_each(visit),
            Text { op, src, arg } => {
                visit(src);
                if let Some(r) = arg {
                    visit(r)
                }
                op.extra_inputs(visit);
            }
            Hold { when, src } | Sample { when, src } => {
                visit(when);
                visit(src);
            }
            List { kind, .. } => {
                use super::parser::lists::Kind;
                match kind {
                    Kind::References(pool)
                    | Kind::TickReferences(pool)
                    | Kind::Fresh(Some(pool)) => visit(pool),
                    Kind::ChildRecords { pool, index, .. } => {
                        visit(pool);
                        visit(index);
                    }
                    Kind::Archive(a) => {
                        visit(&mut a.owner);
                        if let Some(pool) = &mut a.pool {
                            visit(pool);
                        }
                    }
                    Kind::View { src, .. } => visit(src),
                    Kind::MapId(keys, values) => {
                        visit(keys);
                        visit(values);
                    }
                    _ => {}
                }
            }
            Field { list, object, .. } => {
                visit(&mut list.root);
                visit(&mut list.version);
                visit(object);
            }
            ListQuery { list, query } => {
                visit(&mut list.root);
                visit(&mut list.version);
                query.inputs(visit);
            }
            DrawingRead { list, query } => {
                visit(&mut list.root);
                visit(&mut list.version);
                query.inputs(visit);
            }
            MatrixRead { list, query } => {
                visit(&mut list.root);
                visit(&mut list.version);
                if let super::parser::matrices::Query::At(row, col) = query {
                    visit(row);
                    visit(col);
                }
            }
            ListFind { list, key } => {
                visit(&mut list.root);
                visit(&mut list.version);
                visit(key);
            }
            ListRead { list, index } => {
                visit(&mut list.root);
                visit(&mut list.version);
                if let Some(i) = index {
                    visit(i);
                }
            }
            ListWrite {
                list,
                guard,
                change,
                ..
            } => {
                use super::parser::lists::Change::*;
                visit(&mut list.root);
                visit(&mut list.version);
                if let Some(cond) = guard {
                    visit(cond);
                }
                match change {
                    Set(i, value) | Initialize(i, value) => {
                        visit(i);
                        visit(value);
                    }
                    SetField {
                        object,
                        src,
                        target,
                        ..
                    } => {
                        visit(object);
                        visit(src);
                        if let Some(pool) = target {
                            visit(pool);
                        }
                    }
                    CopyList(source) | DrawingKeys { source, .. } => {
                        visit(&mut source.root);
                        visit(&mut source.version);
                    }
                    Map { values, edit } => {
                        visit(&mut values.root);
                        visit(&mut values.version);
                        edit.inputs(visit);
                    }
                    Matrix(edit) => edit.inputs(visit),
                    Array(edit) => edit.inputs(visit),
                    RetainFills { sources, .. } => {
                        for source in sources {
                            visit(&mut source.root);
                            visit(&mut source.version);
                        }
                    }
                    Draw { edit, .. } => edit.inputs(visit),
                    Remove(i) | Push(i) => visit(i),
                    Pop | Shift | Clear | Allocate(_) => {}
                }
            }
            Unary { src, .. }
            | MathUnary { src, .. }
            | Ref { src, .. }
            | Diff { src, .. }
            | Roc { src, .. }
            | Ma { src, .. }
            | Sum { src, .. }
            | Ema { src, .. }
            | EmaSma { src, .. }
            | TdxSma { src, .. }
            | Rma { src, .. }
            | Wma { src, .. }
            | Std { src, .. }
            | Var { src, .. }
            | Avedev { src, .. }
            | Hhv { src, .. }
            | Llv { src, .. }
            | HhvBars { src, .. }
            | LlvBars { src, .. }
            | Slope { src, .. }
            | LinReg { src, .. }
            | Rsi { src, .. } => visit(src),
            Count { cond, .. }
            | Exist { cond, .. }
            | Every { cond, .. }
            | BarsLast { cond }
            | BarsSince { cond } => visit(cond),
            Rolling {
                src,
                length,
                biased,
                ..
            } => {
                visit(src);
                visit(length);
                if let Some(r) = biased {
                    visit(r);
                }
            }
            History {
                src: a, index: b, ..
            }
            | PineExtreme {
                src: a, length: b, ..
            }
            | Binary { lhs: a, rhs: b, .. }
            | Scan {
                previous: a,
                src: b,
            }
            | Store {
                previous: a,
                src: b,
            }
            | Max { lhs: a, rhs: b }
            | Min { lhs: a, rhs: b }
            | Nz {
                src: a,
                fallback: b,
            }
            | Dma { src: a, alpha: b }
            | MarkerVal { cond: a, price: b }
            | CrossUp { a, b }
            | CrossDown { a, b }
            | ValueWhen {
                cond: a, src: b, ..
            } => {
                visit(a);
                visit(b);
            }
            If {
                cond: x,
                then_r: a,
                else_r: b,
            }
            | Select {
                index: x,
                selected: a,
                fallback: b,
                ..
            }
            | Between { x, a, b }
            | Clamp { x, lo: a, hi: b } => {
                visit(x);
                visit(a);
                visit(b);
            }
        }
    }

    pub(super) fn window_shape(mut self) -> Self {
        self.inputs(|r| *r = 0);
        self
    }

    // (additional bars, extra pre-roll margin, state depends on earlier prefix)
    fn history_cost(&self) -> (usize, usize, bool) {
        use IrOp::*;
        match *self {
            History { limit, .. } => (limit, 4, false),
            Rolling { limit, skip_na, .. } => (limit - 1, 10, skip_na),
            PineExtreme { limit, .. } => (limit - 1, 10, true),
            Ref { lag, .. } | Diff { lag, .. } | Roc { lag, .. } => (lag, 4, false),
            Ma { period, .. }
            | Wma { period, .. }
            | Std { period, .. }
            | Var { period, .. }
            | Avedev { period, .. }
            | Slope { period, .. }
            | LinReg { period, .. } => (period - 1, 10, false),
            Sum { period, .. }
            | Count { period, .. }
            | Hhv { period, .. }
            | Llv { period, .. }
            | HhvBars { period, .. }
            | LlvBars { period, .. }
            | Every { period, .. }
            | Exist { period, .. } => {
                if period == 0 {
                    (0, 499, true)
                } else {
                    (period - 1, 5, false)
                }
            }
            Ema { period, .. } | TdxSma { period, .. } => (0, period * 4 + 19, true),
            EmaSma { period, .. } | Rma { period, .. } => (period - 1, period * 3 + 20, true),
            Atr { period, .. } | Rsi { period, .. } => (period, period * 3 + 19, true),
            Dma { .. } | BarsLast { .. } | BarsSince { .. } => (0, 199, true),
            ValueWhen { occurrence, .. } => (occurrence, 199, true),
            List {
                kind: super::parser::lists::Kind::Records { .. },
                ..
            } => (0, 0, false),
            Obv | Previous { .. } | List { .. } => (0, 499, true),
            // The last call can be arbitrarily far back in the input.
            Sample { .. } | Hold { .. } | WindowInput { .. } => (0, 0, true),
            Bar(BarField::BarIndex | BarField::State(_)) => (0, 0, true),
            Tr | CrossUp { .. } | CrossDown { .. } => (1, 0, false),
            Repeat(_)
            | Discover { .. }
            | RequestCheck { .. }
            | Raise { .. }
            | EmitEvent { .. }
            | Const(_)
            | External(_)
            | Feed(_)
            | Bar(_)
            | Unary { .. }
            | Scan { .. }
            | Store { .. }
            | Field { .. }
            | DrawingRead { .. }
            | ListRead { .. }
            | ListFind { .. }
            | ListQuery { .. }
            | MatrixRead { .. }
            | ListWrite { .. }
            | MathUnary { .. }
            | Calendar(_)
            | Text { .. }
            | Color(_)
            | Binary { .. }
            | Max { .. }
            | Min { .. }
            | Nz { .. }
            | Select { .. }
            | If { .. }
            | Between { .. }
            | Clamp { .. }
            | MarkerVal { .. } => (0, 0, false),
        }
    }
}

/// Pure nodes can be shared across branches. Stateful operators include
/// their conditional clock as a dependency, so CSE never merges windows
/// with incompatible sampling histories.
pub(super) fn compact(ops: &mut Vec<IrOp>, outputs: &mut [Reg]) {
    compact_projection(ops, outputs, &HashMap::new(), &[0]);
}

pub(super) fn compact_projection(
    ops: &mut Vec<IrOp>,
    outputs: &mut [Reg],
    limits: &HashMap<u16, usize>,
    scopes: &[u16],
) {
    // A diagnostic is observable even if no output reads its register.
    // Keep it on its own clock when a request projects the same source.
    let mut roots = std::borrow::Cow::Borrowed(&*outputs);
    for (i, op) in ops.iter_mut().enumerate() {
        if matches!(op, IrOp::EmitEvent { .. }) {
            if scopes.contains(&0) {
                roots.to_mut().push(i as Reg);
            } else {
                *op = IrOp::Const(super::parser::Literal::number(0.));
            }
        } else if let IrOp::Raise { scope, .. } | IrOp::RequestCheck { scope, .. } = op {
            if scopes.contains(scope) {
                *scope = 0;
                roots.to_mut().push(i as Reg);
            } else {
                *op = IrOp::Const(super::parser::Literal::number(0.));
            }
        }
    }
    let live = if let Some(graph) = StateGraph::projection(ops, limits) {
        graph.reachable(&roots)
    } else {
        let mut live = vec![false; ops.len()];
        for &r in roots.iter() {
            live[r as usize] = true;
        }
        for (i, op) in ops.iter_mut().enumerate().rev() {
            if live[i] {
                op.inputs(|r| live[*r as usize] = true);
            }
        }
        live
    };
    let mut index = HashMap::with_capacity(ops.len());
    let mut remap = vec![0; ops.len()];
    let mut len = 0;
    let mut region_end = 0;
    for (i, needed) in live.into_iter().enumerate() {
        if !needed {
            continue;
        }
        let mut op = ops[i];
        op.inputs(|r| *r = remap[*r as usize]);
        // Each SCAN owns its feedback slot, including two scans with the
        // same seed but different steps or origins in a linked program.
        // List reads and edits carry the current version as an operand.
        // Only their initial allocation must be unique across call sites.
        // A unique input also prevents CSE of otherwise identical windows
        // whose later loop iterations feed them different samples.
        // Control regions use relative lengths and iteration-local values.
        // Neither hoist from nor common expressions inside a retained block.
        if let IrOp::Repeat(super::parser::Repeat::Open { len, .. }) = op {
            region_end = region_end.max(i + len as usize);
        }
        if i >= region_end
            && !matches!(
                op,
                IrOp::Previous { .. }
                    | IrOp::List { .. }
                    | IrOp::WindowInput { .. }
                    | IrOp::Raise { .. }
                    | IrOp::RequestCheck { .. }
                    | IrOp::EmitEvent { .. }
            )
        {
            if let Some(&reg) = index.get(&op) {
                remap[i] = reg;
                continue;
            }
            index.insert(op, len as Reg);
        }
        remap[i] = len as Reg;
        ops[len] = op;
        len += 1;
    }
    ops.truncate(len);
    ops.shrink_to_fit();
    for r in outputs {
        *r = remap[*r as usize];
    }
}

impl super::CompiledFormula {
    /// Identify outputs that can depend on stateful local operators. Other
    /// SERIES slots (such as already-confirmed market feeds) stay independent.
    pub fn depends_on_external_from(&self, first: usize) -> Vec<bool> {
        if let Some(graph) = StateGraph::new(&self.ops) {
            return self
                .output_regs
                .iter()
                .map(|r| {
                    let live = graph.reachable(std::slice::from_ref(r));
                    self.ops.iter().zip(live).any(|(op, needed)| {
                        needed && matches!(op, IrOp::External(i) if *i as usize >= first)
                    })
                })
                .collect();
        }
        let mut depends = Vec::with_capacity(self.ops.len());
        for mut op in self.ops.iter().copied() {
            let mut value = matches!(op,IrOp::External(i) if i as usize>=first);
            op.inputs(|reg| value |= depends[*reg as usize]);
            depends.push(value);
        }
        self.output_regs
            .iter()
            .map(|&r| depends[r as usize])
            .collect()
    }

    /// Narrow a validated program for numerical queries, retaining the source
    /// identity and all parameter declarations. Output keys remain in source
    /// order. No chart decoration is needed by the query engine.
    pub fn into_output_subset(mut self, keep: impl Fn(&str) -> bool) -> Option<Self> {
        self.band_fill = None;
        self.extra_band_fills.clear();
        self.object_plan = Default::default();
        self.reference_lines.clear();
        let mut regs = Vec::with_capacity(self.output_regs.len());
        let mut source = self.output_regs.iter();
        self.outputs.retain_mut(|o| {
            // Projected programs serve numerical queries. They may have
            // dropped the palette selector along with other display columns.
            o.color_by = None;
            let Some(&reg) = source.next() else {
                return false;
            };
            if o.is_operand() && keep(&o.key) {
                regs.push(reg);
                true
            } else {
                false
            }
        });
        if regs.is_empty() {
            return None;
        }
        self.alert_conditions.retain_mut(|condition| {
            if let Some(i) = self.outputs.iter().position(|o| o.key == condition.key) {
                condition.slot = i;
                true
            } else {
                false
            }
        });
        // A numerical query has no event subscriber. Do not bind a feed or
        // remote clock used exclusively to construct a log message.
        let mut removed_events = false;
        for op in &mut self.ops {
            if matches!(op, IrOp::EmitEvent { .. }) {
                *op = IrOp::Const(super::parser::Literal::number(0.));
                removed_events = true;
            }
        }
        if removed_events || regs.len() != self.output_regs.len() {
            compact(&mut self.ops, &mut regs);
            self.retain_event_feeds();
            super::request::retain_active(&mut self.requests, &self.ops);
            self.output_regs = regs;
            self.output_history = histories(&self.ops, &self.output_regs);
            self.recommended_warmup = self
                .output_history
                .iter()
                .map(|h| h.recommended_warmup)
                .max()
                .unwrap_or(0)
                .max(20);
        }
        if !super::parser::colors::needed(&self.ops) {
            self.color_palette = None;
        }
        if !super::parser::strings::needed(&self.ops)
            && !super::parser::strings::receives(&self.requests)
        {
            self.text_plan = None;
        } else if let Some(plan) = &mut self.text_plan {
            plan.slots.clear();
        }
        Some(self)
    }
}

/// Link two already-validated programs for a single clock. Preserve output
/// ordering and keep the per-program limits even for a combined session.
pub(super) fn join(
    left: &super::CompiledFormula,
    right: &super::CompiledFormula,
) -> Option<(Vec<IrOp>, Vec<Reg>)> {
    if left.outputs.len() + right.outputs.len() > super::MAX_FORMULA_OUTPUTS {
        return None;
    }
    let mut list_cells = 0;
    let mut drawing_cells = 0;
    let mut archive_slots = 0;
    for op in left.ops.iter().chain(&right.ops) {
        // One interpreter walk owns one step counter and one failure state.
        // Linking two studies must never spend another study's allowance.
        if matches!(op, IrOp::Repeat(super::parser::Repeat::Open { .. })) {
            return None;
        }
        if let IrOp::List { capacity, kind, .. } = op {
            if matches!(kind, super::parser::lists::Kind::Drawing) {
                drawing_cells += *capacity;
            } else {
                list_cells += *capacity;
                if let super::parser::lists::Kind::Archive(a) = kind {
                    archive_slots += capacity / a.width;
                } else if let super::parser::lists::Kind::ChildLists { width } = kind {
                    archive_slots += capacity / (width + 1);
                } else if let super::parser::lists::Kind::ChildRecords { width, .. } = kind {
                    archive_slots += capacity / width;
                }
            }
        }
    }
    if archive_slots > super::parser::lists::identity::MAX_RETAINED_IDENTITIES
        || list_cells > super::parser::lists::max_list_cells()
        || drawing_cells > super::parser::objects::queries::MAX_DRAWING_CELLS
    {
        return None;
    }
    // The temporary joined plan shares the compilation budget.
    if left.ops.len() + right.ops.len() > super::MAX_FORMULA_OPS {
        return None;
    }
    let offset = left.ops.len() as Reg;
    let mut ops = left.ops.clone();
    ops.extend(right.ops.iter().copied().map(|mut op| {
        op.inputs(|r| *r += offset);
        op
    }));
    let mut outputs = left.output_regs.clone();
    outputs.extend(right.output_regs.iter().map(|r| r + offset));
    let work = |ops: &[IrOp]| {
        ops.iter()
            .filter(|op| !matches!(op, IrOp::Bar(_) | IrOp::Const(_)))
            .count()
    };
    let before = work(&ops);
    compact(&mut ops, &mut outputs);
    (ops.len() <= super::MAX_FORMULA_OPS && work(&ops) < before).then_some((ops, outputs))
}

pub(super) fn histories(ops: &[IrOp], outputs: &[Reg]) -> Vec<OutputHistory> {
    let regs = if let Some(graph) = StateGraph::new(ops) {
        graph.histories(ops)
    } else {
        let mut regs = Vec::with_capacity(ops.len());
        for &op in ops {
            regs.push(node_history(op, &regs));
        }
        regs
    };
    outputs.iter().map(|r| regs[*r as usize]).collect()
}

fn node_history(mut op: IrOp, regs: &[OutputHistory]) -> OutputHistory {
    let mut window = 1;
    let mut warmup = 1;
    let (extra, margin, unbounded) = op.history_cost();
    let mut prefix = unbounded;
    // The owner is a storage address. Reusing its window doesn't add
    // another period of latency to the current evaluation.
    if let IrOp::WindowInput { owner, .. } = &mut op {
        *owner = None;
    }
    op.inputs(|r| {
        let input = regs[*r as usize];
        window = window.max(input.window_bars);
        warmup = warmup.max(input.recommended_warmup);
        prefix |= input.requires_prefix;
    });
    // Finite windows share a safety margin. Recursive filters need their
    // own convergence history after earlier filters have been seeded.
    let recommended = if unbounded {
        warmup + extra + margin
    } else {
        (warmup + extra).max(window + extra + margin)
    };
    OutputHistory {
        window_bars: window + extra,
        recommended_warmup: recommended,
        requires_prefix: prefix,
    }
}
