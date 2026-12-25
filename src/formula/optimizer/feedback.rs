//! Delayed edges exist for block-local VAR and LIST. A value read now can
//! depend on a later instruction from the previous bar, even when the
//! assignment itself was not returned. Keep the hot SSA executor acyclic.
use super::{node_history, IrOp, OutputHistory, Reg};
use crate::formula::parser::lists::{Change, Kind};

pub(super) struct StateGraph {
    deps: Vec<Vec<usize>>,
}

impl StateGraph {
    pub(super) fn new(ops: &[IrOp]) -> Option<Self> {
        Self::projection(ops, &std::collections::HashMap::new())
    }

    pub(super) fn projection(
        ops: &[IrOp],
        limits: &std::collections::HashMap<u16, usize>,
    ) -> Option<Self> {
        Self::connections(ops, limits, true)
    }

    // Loop regions stay contiguous during code generation. During target
    // discovery only control, Phi updates and actual data dependencies can
    // make a request result necessary for selecting a subsequent target.
    pub(super) fn selection(ops: &[IrOp]) -> Option<Self> {
        Self::connections(ops, &Default::default(), false)
    }

    fn connections(
        ops: &[IrOp],
        limits: &std::collections::HashMap<u16, usize>,
        whole_loop: bool,
    ) -> Option<Self> {
        use crate::formula::parser::Repeat;
        if !ops.iter().any(|op| {
            matches!(
                op,
                IrOp::Store { .. } | IrOp::List { .. } | IrOp::WindowInput { .. } | IrOp::Repeat(_)
            )
        }) {
            return None;
        }
        let mut deps = vec![Vec::new(); ops.len()];
        let mut last_write = vec![None; ops.len()];
        let mut alias_tail = std::collections::HashMap::new();
        // Nominal types have one pool declaration in the source. Its
        // materialized copies must only retain writes on their own clock.
        let mut record_edits = std::collections::HashMap::new();
        let mut children = std::collections::HashMap::<Reg, Vec<Reg>>::new();
        let mut slices = vec![false; ops.len()];
        for (i, mut op) in ops.iter().copied().enumerate() {
            // Projection must retain or discard an entire loop, including
            // guards, jumps and the staged values after the last live Phi.
            if let IrOp::Repeat(Repeat::Open { len, .. }) = op {
                for j in i + 1..i + usize::from(len) {
                    if whole_loop
                        || matches!(ops[j], IrOp::Repeat(Repeat::Check(_) | Repeat::End { .. }))
                    {
                        deps[i].push(j);
                    }
                    deps[j].push(i);
                }
            }
            if !whole_loop {
                if let IrOp::Repeat(Repeat::Next { target, .. }) = op {
                    deps[usize::from(target)].push(i);
                }
            }
            if let IrOp::Store { previous, src } = op {
                // The destination is an address, not another value input.
                // A store has exactly one consumer: next bar's read.
                deps[previous as usize].push(i);
                deps[i].push(src as usize);
            } else {
                // Even retaining only the first result needs all later
                // evaluations that might supply next bar's committed sample.
                if let Some((Some(owner), _)) = op.window(ops) {
                    deps[usize::from(owner)].push(i);
                }
                // A nested object can outlive its constructor only through
                // a retained root. A type declaration can be shared across
                // clocks, so it must not retain a caller's future edits.
                let links = match op {
                    IrOp::ListWrite {
                        list,
                        change:
                            Change::SetField {
                                target: Some(child),
                                ..
                            },
                        ..
                    } => Some((list.root, child)),
                    IrOp::List {
                        kind: Kind::Archive(a),
                        ..
                    } if a.field.is_some() => a.pool.map(|child| (a.owner, child)),
                    _ => None,
                };
                if let Some((pool, child)) = links {
                    let outgoing = children.entry(pool).or_default();
                    if !outgoing.contains(&child) {
                        outgoing.push(child);
                    }
                }
                if let IrOp::ListWrite {
                    list,
                    change,
                    scope,
                    deferred,
                    ..
                } = op
                {
                    let captured = deferred || limits.get(&scope).is_none_or(|&end| i < end);
                    if captured && matches!(change, Change::SetField { .. } | Change::Allocate(_)) {
                        record_edits.insert((scope, list.root), i);
                    }
                    if matches!(
                        change,
                        Change::Array(crate::formula::parser::lists::edits::Edit::Slice { .. })
                    ) {
                        slices[usize::from(list.root)] = true;
                    }
                    for changed in change.writes(list) {
                        if !captured {
                            continue;
                        }
                        let root = usize::from(changed.root);
                        last_write[root] = Some(i);
                        if slices[root]
                            || matches!(
                                ops[root],
                                IrOp::List {
                                    kind: Kind::View { .. },
                                    ..
                                }
                            )
                        {
                            alias_tail.insert(scope, i);
                        }
                    }
                }
                op.inputs(|r| deps[i].push(*r as usize));
            }
        }
        // Walk the nominal type graph from the actual storage root, using
        // that root's clock for every reachable row (including recursion).
        let mut visited = vec![0; ops.len()];
        let mut pending = Vec::new();
        let mut retain_rows = |edges: &mut Vec<usize>, root: usize, scope: u16, pool: Reg| {
            pending.push(pool);
            while let Some(pool) = pending.pop() {
                if visited[usize::from(pool)] == root + 1 {
                    continue;
                }
                visited[usize::from(pool)] = root + 1;
                edges.extend(record_edits.get(&(scope, pool)).copied());
                if let Some(next) = children.get(&pool) {
                    pending.extend(next);
                }
            }
        };
        // Only persistent slots cross a bar boundary. Keep the original
        // address edge even for a typed list that only ever receives CLEAR.
        for (root, op) in ops.iter().enumerate() {
            let IrOp::List { kind, scope, .. } = *op else {
                continue;
            };
            // A selector may update any reachable storage on its own
            // clock, but cannot reach through an imported snapshot.
            if !matches!(
                kind,
                Kind::Drawing | Kind::Records { .. } | Kind::MapId(..) | Kind::Archive(_)
            ) {
                deps[root].extend(alias_tail.get(&scope).copied());
            }
            match kind {
                Kind::Records { .. } | Kind::MapId(..) => continue,
                Kind::Archive(a) => {
                    // Retain the backing cells whenever their owner survives
                    // projection. The descriptor is allocated after the owner.
                    deps[usize::from(a.owner)].push(root);
                    if let Some(pool) = a.pool.filter(|_| a.field.is_none()) {
                        let IrOp::List {
                            scope: owner_scope, ..
                        } = ops[usize::from(a.owner)]
                        else {
                            unreachable!("archive owner")
                        };
                        retain_rows(&mut deps[root], root, owner_scope, pool);
                    }
                    continue;
                }
                Kind::References(pool)
                | Kind::TickReferences(pool)
                | Kind::Fresh(Some(pool))
                | Kind::ChildRecords { pool, .. } => {
                    // Field writes through aliases may follow the insertion.
                    retain_rows(&mut deps[root], root, scope, pool);
                }
                Kind::Numbers
                | Kind::Intrabar
                | Kind::Drawing
                | Kind::View { .. }
                | Kind::ChildLists { .. }
                | Kind::Fresh(None) => {}
            }
            deps[root].extend(last_write[root]);
        }
        Some(Self { deps })
    }

    pub(super) fn reachable(&self, outputs: &[Reg]) -> Vec<bool> {
        let mut live = vec![false; self.deps.len()];
        let mut todo: Vec<_> = outputs.iter().map(|&r| r as usize).collect();
        while let Some(i) = todo.pop() {
            if !live[i] {
                live[i] = true;
                todo.extend(&self.deps[i]);
            }
        }
        live
    }

    // Kosaraju in dependency order. Use explicit stacks even for a full IR.
    fn groups(&self) -> Vec<Vec<usize>> {
        let mut users = vec![Vec::new(); self.deps.len()];
        for (i, deps) in self.deps.iter().enumerate() {
            for &d in deps {
                users[d].push(i);
            }
        }
        let mut seen = vec![false; users.len()];
        let mut finish = Vec::with_capacity(users.len());
        let mut stack = Vec::new();
        for i in 0..users.len() {
            stack.push((i, false));
            while let Some((u, exiting)) = stack.pop() {
                if exiting {
                    finish.push(u);
                } else if !seen[u] {
                    seen[u] = true;
                    stack.push((u, true));
                    stack.extend(users[u].iter().map(|&v| (v, false)));
                }
            }
        }
        let mut groups = Vec::new();
        let mut todo = Vec::new();
        for root in finish.into_iter().rev() {
            if !seen[root] {
                continue;
            }
            let mut group = Vec::new();
            todo.push(root);
            while let Some(u) = todo.pop() {
                if seen[u] {
                    seen[u] = false;
                    group.push(u);
                    todo.extend(&self.deps[u]);
                }
            }
            // Within a cycle, ordinary same-bar dependencies are still SSA.
            group.sort_unstable();
            groups.push(group);
        }
        groups
    }

    pub(super) fn histories(&self, ops: &[IrOp]) -> Vec<OutputHistory> {
        let empty = OutputHistory {
            window_bars: 1,
            recommended_warmup: 1,
            requires_prefix: false,
        };
        let mut history = vec![empty; ops.len()];
        for group in self.groups() {
            let mut shared = empty;
            for &i in &group {
                let h = match ops[i] {
                    IrOp::Store { src, .. } => history[src as usize],
                    IrOp::Previous { .. } if group.len() == 1 && !self.deps[i].is_empty() => {
                        // A previous value written independently of itself is
                        // delayed by one bar. Include its whole source window.
                        let input = history[self.deps[i][0]];
                        OutputHistory {
                            window_bars: input.window_bars + 1,
                            recommended_warmup: (input.recommended_warmup + 1).max(500),
                            requires_prefix: true,
                        }
                    }
                    op => node_history(op, &history),
                };
                history[i] = h;
                shared.window_bars = shared.window_bars.max(h.window_bars);
                shared.recommended_warmup = shared.recommended_warmup.max(h.recommended_warmup);
                shared.requires_prefix |= h.requires_prefix;
            }
            // Retention edges from a parent field to later writes on its child
            // can close a cycle entirely within one bar. Those edges preserve
            // aliases during projection, but must not give an earlier read
            // the warmup of a later edit. Only delayed state couples histories.
            // A loop's carried values also depend on the final iteration.
            // Propagate the block's actual requirements, with no extra bar.
            let repeats = group.iter().any(|&i| matches!(ops[i], IrOp::Repeat(_)));
            if repeats
                || group.len() > 1
                    && group.iter().any(|&i| match ops[i] {
                        IrOp::List {
                            kind: Kind::Records { .. },
                            ..
                        } => false,
                        IrOp::Previous { .. } | IrOp::List { .. } | IrOp::WindowInput { .. } => {
                            true
                        }
                        _ => false,
                    })
            {
                debug_assert!(repeats || shared.requires_prefix);
                for i in group {
                    history[i] = shared;
                }
            }
        }
        history
    }
}
