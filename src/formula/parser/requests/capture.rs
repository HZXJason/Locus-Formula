//! A target sees caller feedback up to the call, not the end of the chart
//! bar. Project the live SSA values onto the target's own state slots.
//! Values stay in IR: no chart samples or object addresses are copied.
use super::{Binding, Change, IrOp, Kind, Reg};
use crate::formula::parser::lists::Lists;
use std::collections::{HashMap, HashSet};

struct Variable {
    name: String,
    previous: Reg,
    source: Reg,
}

#[derive(PartialEq, Eq)]
struct Capture {
    feedback: Vec<(Reg, Reg)>,
    collections: Vec<(Reg, Reg)>,
}

#[derive(Default)]
pub(in crate::formula::parser) struct Bindings {
    pub(in crate::formula::parser) enabled: bool,
    active: Vec<Variable>,
    frames: Vec<usize>,
    captures: Vec<Capture>,
}

impl Bindings {
    fn base(&self) -> usize {
        self.frames.last().copied().unwrap_or(0)
    }

    fn refresh(&mut self, env: &HashMap<String, Binding>) {
        let start = self.base();
        let mut names = HashSet::new();
        for var in self.active[start..].iter_mut().rev() {
            if names.insert(&var.name) {
                if let Some(Binding::Series(reg) | Binding::Record { id: reg, .. }) =
                    env.get(&var.name)
                {
                    var.source = *reg;
                }
            }
        }
    }

    // Parameters in a helper may forward a caller's VAR under another
    // name. Preserve its binding while the helper's environment is active.
    pub(in crate::formula::parser) fn enter(&mut self, env: &HashMap<String, Binding>) {
        if !self.enabled {
            return;
        }
        self.refresh(env);
        self.frames.push(self.active.len());
    }

    pub(in crate::formula::parser) fn leave(&mut self) {
        if !self.enabled {
            return;
        }
        let base = self.frames.pop().expect("function frame");
        // Parsing may have failed before the local stores were emitted.
        self.active.truncate(base);
    }

    pub(in crate::formula::parser) fn declare(
        &mut self,
        name: &str,
        previous: Reg,
        env: &HashMap<String, Binding>,
    ) {
        if !self.enabled {
            return;
        }
        if env.contains_key(name) {
            self.refresh(env);
        }
        self.active.push(Variable {
            name: name.to_owned(),
            previous,
            source: previous,
        });
    }

    pub(in crate::formula::parser) fn close(&mut self, count: usize) {
        if self.enabled {
            self.active.truncate(self.active.len() - count);
        }
    }

    // Only retain feedback actually reached by the target expression.
    // Unrelated caller assignments must not split an otherwise shared feed.
    pub(super) fn capture(
        &mut self,
        env: &HashMap<String, Binding>,
        ops: &[IrOp],
        roots: &[Reg],
        first: usize,
        lists: &Lists,
    ) -> Option<usize> {
        if self.active.is_empty()
            && lists.versions.is_empty()
            && !ops[..first]
                .iter()
                .any(|op| matches!(op, IrOp::List { .. }))
        {
            return None;
        }
        self.refresh(env);
        let slots: HashMap<_, _> = self.active.iter().map(|v| (v.previous, v.source)).collect();
        let mut seen = vec![false; ops.len()];
        let mut pending = roots.to_vec();
        let mut values = Vec::new();
        let mut collections = Vec::new();
        while let Some(r) = pending.pop() {
            let i = usize::from(r);
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            if let Some(&src) = slots.get(&r) {
                values.push((r, src));
                pending.push(src);
            }
            let mut op = ops[i];
            // A read can refer to an earlier SSA version while a later
            // write, still before this call, supplies next bar's contents.
            if i < first {
                let root = match op {
                    IrOp::List {
                        kind: Kind::Records { .. } | Kind::Archive(_) | Kind::Drawing,
                        ..
                    } => None,
                    IrOp::List { scope, .. } => Some((r, Some(scope))),
                    IrOp::ListWrite {
                        list,
                        change: Change::Allocate(_),
                        ..
                    } => Some((list.root, None)),
                    _ => None,
                };
                if let Some((root, scope)) = root {
                    let latest = lists.version(root, scope);
                    collections.push((root, latest));
                    pending.push(latest);
                }
            }
            op.inputs(|reg| pending.push(*reg));
        }
        if values.is_empty() && collections.is_empty() {
            return None;
        }
        values.sort_unstable();
        collections.sort_unstable();
        collections.dedup();
        let values = Capture {
            feedback: values,
            collections,
        };
        if let Some(index) = self.captures.iter().position(|s| *s == values) {
            return Some(index);
        }
        self.captures.push(values);
        Some(self.captures.len() - 1)
    }

    pub(super) fn reorder(&mut self, remap: &[Reg]) {
        for (previous, src) in self.captures.iter_mut().flat_map(|c| &mut c.feedback) {
            *previous = remap[usize::from(*previous)];
            *src = remap[usize::from(*src)];
        }
    }

    pub(super) fn apply(&self, capture: Option<usize>, ops: &mut Vec<IrOp>) {
        let Some(index) = capture else { return };
        let mut slots: HashMap<_, _> = self.captures[index].feedback.iter().copied().collect();
        for op in ops.iter_mut() {
            let (previous, src) = match op {
                IrOp::Store { previous, src } => (*previous, src),
                IrOp::ListWrite {
                    list,
                    change: Change::Push(src),
                    ..
                } => (list.root, src),
                _ => continue,
            };
            if let Some(at_call) = slots.remove(&previous) {
                *src = at_call;
            }
        }
        // A later assignment can restore the seed, so the chart compiler
        // may have elided the final store altogether.
        for &(previous, src) in &self.captures[index].feedback {
            if previous != src
                && slots.contains_key(&previous)
                && matches!(ops[usize::from(previous)], IrOp::Previous { .. })
            {
                ops.push(IrOp::Store { previous, src });
            }
        }
    }
}
