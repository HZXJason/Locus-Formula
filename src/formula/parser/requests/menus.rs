//! Resolve menu contents for subscription planning. Retain the original
//! list and index in SSA so conditional evaluation and bounds still apply.
use super::super::{lists::edits::Edit, strings, BarField, BarStatus, MathUnaryOp, Repeat};
use super::{
    alternatives::{Leaf, ReadPaths, Selector},
    error, Change, Compiler, FormulaError, IrOp, Kind, Query, Reg, Span, MAX_TARGETS,
};

impl Compiler<'_> {
    pub(super) fn request_menu(
        &mut self,
        op: IrOp,
        at: Span,
        paths: &mut ReadPaths,
        menus: &mut std::collections::HashMap<usize, Vec<Leaf>>,
    ) -> Result<Option<Vec<Leaf>>, FormulaError> {
        let (list, index, signed) = match op {
            IrOp::ListRead {
                list,
                index: Some(i),
            } => (list, i, false),
            IrOp::ListQuery {
                list,
                query: Query::Get(i),
            } => (list, i, true),
            _ => return Ok(None),
        };
        let Some(&write) = self.lists.versions.get(&list.root) else {
            return Ok(None);
        };
        // Never plan against a later assignment when a request consumes
        // a value read earlier in the caller.
        if write > list.version {
            return Ok(None);
        }
        if !matches!(
            self.ops[usize::from(list.root)],
            IrOp::List {
                kind: Kind::Numbers | Kind::Intrabar,
                request: None,
                ..
            }
        ) {
            return Ok(None);
        }
        // All reads of a mutable version share the same value set.
        // Visit its writes once even if many positions are queried.
        let shared = || {
            vec![Leaf {
                reg: write,
                selector: Selector::Any,
            }]
        };
        if menus.contains_key(&usize::from(write)) {
            return Ok(Some(shared()));
        }
        let capacity = self.storage_capacity(list.root);
        let mut slots = Vec::new();
        let mut parts = None;
        if let IrOp::ListWrite {
            change: Change::Array(Edit::Split(src, sep)),
            ..
        } = self.ops[usize::from(write)]
        {
            let fixed = |r| {
                self.const_value(r)
                    .and_then(|v| self.scalars.literal_text(v))
            };
            let (Some(text), Some(delimiter)) = (fixed(src), fixed(sep)) else {
                // Preserve the list read in the selector. The historical
                // scan will split the text in the caller's actual arena.
                return Ok(None);
            };
            parts = Some((text, delimiter));
        } else if !self.seed_menu(list.root, write, &mut slots) {
            let Some(items) = self.edited_menu(list.root, write) else {
                return Ok(None);
            };
            self.request_menus
                .entry(list.root)
                .or_insert_with(|| (write, Vec::new()))
                .1
                .push(at);
            menus.insert(usize::from(write), items);
            return Ok(Some(shared()));
        }
        let count = parts.map_or(slots.len(), |(s, sep)| strings::parts(s, sep).count());
        if count == 0 || count > capacity {
            return Err(error(
                at,
                "REQUEST needs a nonempty menu within its list capacity",
            ));
        }
        let constant = self.const_value(index).map(|i| {
            if signed && i < 0. {
                count as f64 + i
            } else {
                i
            }
        });
        // The checked .GET method emits a separate integer cast per
        // call. Compare the underlying selector, preserving each runtime
        // bounds check and the length used by negative indexes.
        let mut selector = index;
        if signed {
            while let IrOp::MathUnary {
                op: MathUnaryOp::Int,
                src,
            } = self.ops[usize::from(selector)]
            {
                selector = src;
            }
        }
        let selected = if let Some(i) = constant {
            if i < 0. || i >= count as f64 || i.fract() != 0. {
                return Err(error(at, "REQUEST menu index is out of range"));
            }
            i as usize..i as usize + 1
        } else {
            if count > MAX_TARGETS {
                return Err(error(at, "REQUEST has more than 128 target alternatives"));
            }
            0..count
        };
        if let Some((s, sep)) = parts {
            let values: Vec<_> = strings::parts(s, sep)
                .skip(selected.start)
                .take(selected.len())
                .map(str::to_owned)
                .collect();
            for value in values {
                slots.push(self.string_literal(&value, at)?);
            }
        } else if constant.is_some() {
            let value = slots[selected.start];
            slots.clear();
            slots.push(value);
        }
        self.request_menus
            .entry(list.root)
            .or_insert_with(|| (write, Vec::new()))
            .1
            .push(at);
        let mut items = Vec::with_capacity(slots.len());
        for (slot, reg) in selected.zip(slots) {
            items.push(Leaf {
                reg,
                selector: Selector::indexed(selector, slot as u16, signed.then_some(count), paths),
            });
        }
        Ok(Some(items))
    }

    // A LIST initialized from ARRAY lowers to clear + same-guard pushes.
    // A persistent list may instead be filled explicitly on bar zero.
    // Walk only the version chain visible to this read, newest first.
    fn seed_menu(&self, root: Reg, write: Reg, slots: &mut Vec<Reg>) -> bool {
        let IrOp::ListWrite { guard, .. } = self.ops[usize::from(write)] else {
            return false;
        };
        let mut current = write;
        // With views in scope a new list can point at an edit which
        // precedes its allocation. That edit cannot supply this list.
        while current > root {
            let IrOp::ListWrite {
                list,
                guard: active,
                change,
                ..
            } = self.ops[usize::from(current)]
            else {
                return false;
            };
            if list.root != root || list.version >= current || active != guard {
                return false;
            }
            match change {
                Change::Push(reg) => slots.push(reg),
                Change::Clear if list.version <= root => {
                    slots.reverse();
                    return true;
                }
                _ => return false,
            }
            current = list.version;
        }
        slots.reverse();
        matches!(
            guard.map(|r| self.ops[usize::from(r)]),
            Some(IrOp::Bar(BarField::State(BarStatus::First)))
        )
    }

    // A mutable menu may be reordered, emptied or carried across bars.
    // Its write sites bound the possible values, never the slot at which
    // a particular value will appear. Keep all possible pairs here.
    fn edited_menu(&self, root: Reg, mut version: Reg) -> Option<Vec<Leaf>> {
        let mut items = Vec::new();
        while version > root {
            let IrOp::ListWrite { list, change, .. } = self.ops[usize::from(version)] else {
                return None;
            };
            if list.root != root || list.version >= version {
                return None;
            }
            version = list.version;
            let reg = match change {
                Change::Push(value)
                | Change::Set(_, value)
                | Change::Initialize(_, value)
                | Change::Array(
                    Edit::Set(_, value)
                    | Edit::Insert(_, value)
                    | Edit::Unshift(value)
                    | Edit::Fill(value, ..),
                ) => value,
                Change::Clear
                | Change::Remove(_)
                | Change::Pop
                | Change::Shift
                | Change::Array(
                    Edit::Remove(_) | Edit::Reverse | Edit::Sort { source: None, .. },
                ) => continue,
                _ => return None,
            };
            items.push(Leaf {
                reg,
                selector: Selector::Any,
            });
        }
        items.reverse();
        (!items.is_empty()).then_some(items)
    }

    // A later write can affect the next iteration or the next bar of a VAR.
    // Inspect the completed program, before any loop reorders the registers.
    pub(in crate::formula::parser) fn changed_request_menus(
        &self,
    ) -> std::collections::HashSet<(usize, usize)> {
        let mut changed = std::collections::HashSet::new();
        if self.request_menus.is_empty() {
            return changed;
        }
        // Track the identities which reach each view. A conditional alias
        // can carry either list. If a write reaches it both sources need
        // a history scan, even if only one was chosen on the first bar.
        let mut aliases = vec![Vec::<Reg>::new(); self.ops.len()];
        let mut loop_end = 0;
        for (i, mut op) in self.ops.iter().copied().enumerate() {
            let mut menu = Vec::new();
            if self.request_menus.contains_key(&(i as Reg)) {
                menu.push(i as Reg);
            }
            if let IrOp::Repeat(Repeat::Open { len, .. }) = op {
                loop_end = loop_end.max(i + usize::from(len));
            }
            if let IrOp::ListWrite { list, change, .. } = op {
                for destination in change.writes(list) {
                    let root = destination.root;
                    if let Some((write, _)) = self.request_menus.get(&root) {
                        if i <= usize::from(*write)
                            && (i >= loop_end || matches!(change, Change::Array(Edit::Split(..))))
                        {
                            continue;
                        }
                    }
                    for origin in &aliases[usize::from(root)] {
                        let (_, reads) = &self.request_menus[origin];
                        changed.extend(reads.iter().map(|at| (at.line, at.col)));
                    }
                }
                if let Change::Array(Edit::Slice { source, .. }) = change {
                    aliases[usize::from(list.root)] = aliases[usize::from(source.root)].clone();
                }
            }
            // Carry possible identities only through reference-selecting
            // operations. Reading or copying a string does not alias its list.
            if matches!(
                op,
                IrOp::If { .. }
                    | IrOp::Select { .. }
                    | IrOp::List {
                        kind: Kind::View { .. },
                        ..
                    }
                    | IrOp::Field { .. }
                    | IrOp::ListWrite {
                        change: Change::SetField { .. },
                        ..
                    }
            ) {
                op.inputs(|r| menu.extend_from_slice(&aliases[usize::from(*r)]));
                menu.sort_unstable();
                menu.dedup();
            }
            aliases[i] = menu;
        }
        changed
    }
}
