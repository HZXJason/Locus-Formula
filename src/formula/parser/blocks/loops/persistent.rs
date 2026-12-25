//! One declaration in a bounded loop has one history, including in nested
//! loops. Each expansion consumes the preceding SSA version. Only the final
//! version crosses the bar (or accepted-tick) boundary.
use super::super::super::{
    lists::{views::Shape, Change},
    maps::Map,
};
use super::super::Literal;
use super::{
    error, BinaryOp, Binding, Compiler, Expr, Flow, FormulaError, IrOp, Local, Reg, Span, UnaryOp,
};

#[derive(Clone, Copy)]
struct Feedback {
    previous: Reg,
    current: Reg,
}

#[derive(Clone, Copy)]
enum Storage {
    Scalar(Feedback),
    List(Reg),
    Map(Map),
    Matrix(Reg),
    // An expression or a copy provides an identity only at first activation.
    Alias(Reg),
    // Single-reference holder keeps the record alive during compaction.
    Record(Reg),
}

#[derive(Clone, Copy)]
struct Reference {
    shape: Shape,
    queue: usize,
    current: Reg,
}

#[derive(Clone, Copy)]
pub(super) struct LoopSlot {
    reference: Option<Reference>,
    span: Span,
    initialized: Option<Feedback>,
    storage: Storage,
}

pub(super) struct Bound {
    name: String,
    index: usize,
    // Capture the entry predicate, before a later BREAK or CONTINUE.
    gate: Option<Reg>,
}

impl Flow<'_> {
    pub(in super::super) fn in_loop(&self) -> bool {
        self.slots.is_some()
    }

    pub(in super::super) fn scope_depth(&self) -> usize {
        self.locals.len()
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &String> {
        self.carried.iter().chain(
            self.locals
                .iter()
                .map(|b| &b.name)
                .filter(|name| !self.carried.contains(name)),
        )
    }
}

impl Compiler<'_> {
    // Like a loop VAR, one written ONCE shares a single feedback slot
    // across iterations. Shared function frames already isolate call sites.
    pub(in super::super) fn once_gate(
        &mut self,
        test: Option<&Expr>,
        span: Span,
        flow: &mut Flow<'_>,
    ) -> Result<Reg, FormulaError> {
        let prior = flow.slots.as_ref().and_then(|slots| {
            slots.iter().position(|s| s.span == span).map(|i| {
                let Storage::Scalar(feedback) = slots[i].storage else {
                    unreachable!("ONCE flag")
                };
                (i, feedback)
            })
        });
        let gate = self.list_guard(span)?;
        let (flag, when) = self.first_hit(prior.map(|(_, f)| f), gate, false, test, span)?;
        if let Some(slots) = &mut flow.slots {
            let slot = LoopSlot {
                span,
                initialized: None,
                reference: None,
                storage: Storage::Scalar(flag),
            };
            if let Some((index, _)) = prior {
                slots[index] = slot;
            } else {
                slots.push(slot);
            }
        } else {
            self.emit(
                IrOp::Store {
                    previous: flag.previous,
                    src: flag.current,
                },
                span,
            )?;
        }
        Ok(when)
    }

    fn first_iteration(
        &mut self,
        prior: Option<Feedback>,
        gate: Option<Reg>,
        intrabar: bool,
        span: Span,
    ) -> Result<(Feedback, Reg), FormulaError> {
        self.first_hit(prior, gate, intrabar, None, span)
    }

    fn first_hit(
        &mut self,
        prior: Option<Feedback>,
        gate: Option<Reg>,
        intrabar: bool,
        test: Option<&Expr>,
        span: Span,
    ) -> Result<(Feedback, Reg), FormulaError> {
        let mut flag = if let Some(flag) = prior {
            flag
        } else {
            let previous = self.emit(
                IrOp::Previous {
                    seed: Literal(0f64.to_bits()),
                    intrabar,
                },
                span,
            )?;
            Feedback {
                previous,
                current: previous,
            }
        };
        let fresh = self.emit(
            IrOp::Unary {
                op: UnaryOp::Not,
                src: flag.current,
            },
            span,
        )?;
        let when = match gate {
            Some(open) => self.binary_expr(BinaryOp::And, open, fresh, span)?,
            None => fresh,
        };
        let when = if let Some(expr) = test {
            // After a confirmed hit the condition itself is dormant. Its
            // calls, mutations and rolling state must also stop advancing.
            let value = self.with_clock(when, |c| c.compile_expr(expr))?;
            if self.scalars.get(value) != super::Scalar::Bool {
                return Err(error(expr.span(), "ONCE requires a BOOL condition"));
            }
            self.binary_expr(BinaryOp::And, when, value, span)?
        } else {
            when
        };
        flag.current = self.binary_expr(BinaryOp::Or, flag.current, when, span)?;
        Ok((flag, when))
    }

    pub(in super::super) fn open_loop_state(
        &mut self,
        stmt: &Local,
        flow: &mut Flow<'_>,
    ) -> Result<(), FormulaError> {
        let Local::Persistent {
            name,
            seed,
            span,
            intrabar,
            list,
            declared,
        } = stmt
        else {
            unreachable!()
        };
        let (span, intrabar, declared) = (*span, *intrabar, *declared);
        let gate = match self.list_guard(span)? {
            Some(path) => Some(self.intersect_gate(flow.active, path, span)?),
            None => flow.active.map(|p| p.0),
        };
        let slots = flow.slots.as_mut().expect("loop scope");
        let index = slots
            .iter()
            .position(|s| s.span == span)
            .unwrap_or(slots.len());
        let prior = slots.get(index).copied();
        let old = prior.map(|s| s.storage);
        let mut initialized = prior.and_then(|s| s.initialized);
        let (storage, binding) = if let Some(element) = list {
            let Expr::Call { args, .. } = seed else {
                unreachable!()
            };
            let n = self.list_capacity(*element, args)?;
            let root = match old {
                None => self.growing_list(*element, n, intrabar, span)?,
                Some(Storage::List(root)) if matches!(self.ops[usize::from(root)],IrOp::List{capacity,..} if capacity==n) => {
                    root
                }
                _ => {
                    return Err(error(
                        span,
                        "Persistent LIST capacity changes between iterations",
                    ))
                }
            };
            if let Some(size) = args.get(2) {
                let (flag, when) = self.first_iteration(initialized, gate, intrabar, span)?;
                initialized = Some(flag);
                self.with_clock(when, |c| {
                    c.initialize_list(root, n, size, args.get(3), span)
                })?;
            }
            (Storage::List(root), Binding::List(root))
        } else if matches!(seed, Expr::Call {name,..} if name.eq_ignore_ascii_case("MAP") && !self.functions.contains_key("MAP") && !self.records.contains("MAP"))
        {
            let Expr::Call { args, .. } = seed else {
                unreachable!()
            };
            let map = match old {
                None => self.map_storage(args, intrabar, span)?,
                Some(Storage::Map(map)) => {
                    let n = self.map_capacity(args)?;
                    if !matches!(self.ops[usize::from(map.keys)],IrOp::List{capacity,..} if capacity==n)
                    {
                        return Err(error(
                            span,
                            "Persistent MAP capacity changes between iterations",
                        ));
                    }
                    map
                }
                _ => {
                    return Err(error(
                        span,
                        "Persistent MAP type changes between iterations",
                    ))
                }
            };
            (Storage::Map(map), Binding::Map(map))
        } else if matches!(seed, Expr::Call {name,..} if name.eq_ignore_ascii_case("MATRIX") && !self.functions.contains_key("MATRIX") && !self.records.contains("MATRIX") && self.scalar_type("MATRIX").is_none())
        {
            let Expr::Call { args, .. } = seed else {
                unreachable!()
            };
            let existing = match old {
                None => None,
                Some(Storage::Matrix(root)) => Some(root),
                _ => {
                    return Err(error(
                        span,
                        "Persistent MATRIX type changes between iterations",
                    ))
                }
            };
            let (flag, when) = self.first_iteration(initialized, gate, intrabar, span)?;
            initialized = Some(flag);
            let value = self.with_clock(when, |c| c.new_matrix(args, span, existing, intrabar))?;
            let Binding::Matrix(root) = value else {
                unreachable!()
            };
            (Storage::Matrix(root), value)
        } else if matches!(seed, Expr::Number(..) | Expr::Str(..) | Expr::Color(..)) {
            // Literal seeds are invariant and side-effect free.
            let data = if let Some(Storage::Scalar(data)) = old {
                data
            } else {
                let src = self.typed_seed(name, seed, declared)?.scalar(span)?;
                let previous = self.scalar_origin(seed, src, declared, intrabar, span)?;
                Feedback {
                    previous,
                    current: previous,
                }
            };
            (Storage::Scalar(data), Binding::Series(data.current))
        } else {
            // Even an expression folded to a constant can depend on the
            // unrolled index. Seed from the first iteration actually reached.
            let (flag, when) = self.first_iteration(initialized, gate, intrabar, span)?;
            initialized = Some(flag);
            let value = self.with_clock(when, |c| c.typed_seed(name, seed, declared))?;
            match (value, old) {
                (
                    alias @ (Binding::List(_) | Binding::Map(_) | Binding::Matrix(_)),
                    None | Some(Storage::Alias(_)),
                ) => (Storage::Alias(when), alias),
                (Binding::Series(src), None | Some(Storage::Scalar(_))) => {
                    let data = if let Some(Storage::Scalar(data)) = old {
                        data
                    } else {
                        let previous = self.scalar_origin(seed, src, declared, intrabar, span)?;
                        Feedback {
                            previous,
                            current: previous,
                        }
                    };
                    let id = self.merge_reg(when, src, data.current, span)?;
                    (Storage::Scalar(data), Binding::Series(id))
                }
                (Binding::Record { pool, id }, None | Some(Storage::Record(_))) => {
                    let root = if let Some(Storage::Record(root)) = old {
                        if self.list_pool(root) != Some(pool) {
                            return Err(error(span, "VAR record type changes between iterations"));
                        }
                        root
                    } else {
                        self.record_slot(pool, intrabar, span)?
                    };
                    let zero = self.emit_const(0., span)?;
                    let last = self.read_list(root, Some(zero), span)?;
                    let id = self.merge_reg(when, id, last, span)?;
                    (Storage::Record(root), Binding::Record { pool, id })
                }
                _ => {
                    return Err(error(
                        span,
                        "Loop VAR seed expects a scalar, record or direct LIST or MAP constructor",
                    ))
                }
            }
        };
        let alias = matches!(storage, Storage::Alias(_));
        if !alias {
            self.retain_storage(&binding);
        }
        let mut reference = None;
        let mut binding = binding;
        // Keep the allocation used for the initializer separate from the
        // reference passed between iterations. An inactive iteration carries
        // the previous selection, including a deliberate NA.
        if let Some(shape) = self
            .collection_type(&binding)
            .filter(|_| alias || self.assigned_later(name, span))
        {
            let (seed, _) = self.storage_id(shape, &binding, span)?;
            let activation = match storage {
                Storage::Alias(when) => Some(when),
                _ => None,
            };
            let mut state = if let Some(state) = prior.and_then(|s| s.reference) {
                if state.shape != shape {
                    return Err(error(
                        span,
                        "Loop VAR collection type or capacity changes between iterations",
                    ));
                }
                state
            } else {
                let (current, queue) =
                    self.variable_queue(shape, seed, activation, None, intrabar, span)?;
                Reference {
                    shape,
                    queue,
                    current,
                }
            };
            if let Some(when) = activation.filter(|_| prior.is_some()) {
                state.current = self.merge_reg(when, seed, state.current, span)?;
            }
            binding = self.collection_view(shape, state.current, false, span)?;
            reference = Some(state);
        }
        if declared.is_some() && !matches!(binding, Binding::Series(_)) {
            return Err(error(span, "Expected a scalar variable"));
        }
        self.persistent_type(name, declared);
        let slot = LoopSlot {
            span,
            initialized,
            storage,
            reference,
        };
        if index == slots.len() {
            slots.push(slot)
        } else {
            slots[index] = slot
        }
        if reference.is_some()
            || !matches!(
                storage,
                Storage::List(_) | Storage::Map(_) | Storage::Matrix(_)
            )
        {
            flow.locals.push(Bound {
                name: name.clone(),
                index,
                gate,
            });
        }
        if reference.is_some() {
            self.lists.fixed_names.push((name.clone(), false));
            self.env.insert(name.clone(), binding);
        } else if matches!(
            binding,
            Binding::List(_) | Binding::Map(_) | Binding::Matrix(_)
        ) {
            self.bind_fixed_storage(name, binding);
        } else {
            self.env.insert(name.clone(), binding);
        }
        Ok(())
    }

    pub(in super::super) fn close_loop_scope(
        &mut self,
        flow: &mut Flow<'_>,
        scope: usize,
    ) -> Result<(), FormulaError> {
        let Some(slots) = flow.slots.as_mut() else {
            return Ok(());
        };
        for bound in flow.locals.drain(scope..) {
            let slot = &mut slots[bound.index];
            let span = slot.span;
            let name = &bound.name;
            self.close_shared_history(Some((span, bound.gate)))?;
            if let Some(r) = &mut slot.reference {
                let selected = self.env[name].clone();
                if !self
                    .collection_type(&selected)
                    .is_some_and(|actual| r.shape.accepts(actual))
                {
                    return Err(error(span, format!("Cannot reassign VAR '{name}' beyond its initial collection type and capacity")));
                }
                let (id, _) = self.storage_id(r.shape, &selected, span)?;
                r.current = match bound.gate {
                    Some(gate) => self.merge_reg(gate, id, r.current, span)?,
                    None => id,
                };
                continue;
            }
            match &mut slot.storage {
                Storage::Scalar(data) => {
                    let Some(&Binding::Series(src)) = self.env.get(name) else {
                        return Err(error(span, format!("VAR '{name}' must stay numeric")));
                    };
                    let src = self.scalar_feedback(name, data.previous, src, span)?;
                    data.current = match bound.gate {
                        Some(gate) => self.merge_reg(gate, src, data.current, span)?,
                        None => src,
                    };
                }
                Storage::Record(root) => {
                    let pool = self.list_pool(*root).expect("record state");
                    let id = self.record_id(&self.env[name], pool, span)?;
                    self.edit_list(*root, Change::Push(id), bound.gate, span)?;
                }
                Storage::List(_) | Storage::Map(_) | Storage::Matrix(_) | Storage::Alias(_) => {
                    unreachable!()
                }
            }
        }
        Ok(())
    }

    pub(super) fn store_runtime_state(&mut self, slots: Vec<LoopSlot>) -> Result<(), FormulaError> {
        for slot in &slots {
            if slot.reference.is_some() {
                return Err(error(
                    slot.span,
                    "Use a bounded loop for persistent collection rebinding",
                ));
            }
        }
        self.store_loop_state(slots)
    }

    pub(super) fn store_loop_state(&mut self, slots: Vec<LoopSlot>) -> Result<(), FormulaError> {
        for slot in slots {
            if let Some(r) = slot.reference {
                self.set_queue_source(r.queue, r.current);
            }
            let scalar = match slot.storage {
                Storage::Scalar(value) => Some(value),
                _ => None,
            };
            for data in [slot.initialized, scalar].into_iter().flatten() {
                if data.previous != data.current {
                    self.emit(
                        IrOp::Store {
                            previous: data.previous,
                            src: data.current,
                        },
                        slot.span,
                    )?;
                }
            }
        }
        Ok(())
    }
}
