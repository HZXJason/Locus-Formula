//! Shared calls use the written call path as their identity. Calling the
//! same helper through two distinct outer callers must isolate both copies.
use super::super::super::lists::history::Identity;
use super::super::Literal;
use super::{
    persistent::LoopSlot, Binding, Compiler, Expr, Flow, FormulaError, HashMap, IrOp, Local, Reg,
    Span,
};

#[derive(Hash, PartialEq, Eq)]
struct Call {
    parent: usize,
    function: usize,
    line: usize,
    col: usize,
}

struct History {
    frame: usize,
    span: Span,
    previous: Reg,
    last: Reg,
    queue: Option<(Identity, usize)>,
    // None for an expression. Named values close at the end of the
    // containing function or at a particular persistent declaration.
    binding: Option<(String, Option<Span>)>,
}

#[derive(Default)]
pub(in super::super::super) struct SharedCalls {
    current: usize,
    ids: HashMap<Call, usize>,
    frames: Vec<Vec<LoopSlot>>,
    outside: HashMap<String, Binding>,
    history: Vec<History>,
    private: Vec<(usize, String, Option<Span>)>,
    windows: HashMap<(usize, usize, usize), Reg>,
}

impl SharedCalls {
    pub(super) fn new(env: &HashMap<String, Binding>) -> Self {
        // A parameter or series already visible before the loop still
        // follows its outer clock. A shadowing local has its own register.
        Self {
            outside: env.clone(),
            ..Self::default()
        }
    }
    pub(in super::super) fn shadow(&mut self, name: &str, declaration: Option<Span>) {
        self.private.push((self.current, name.into(), declaration));
    }

    pub(in super::super) fn unshadow(&mut self, count: usize) {
        self.private.truncate(self.private.len() - count);
    }

    pub(in super::super::super) fn enter(&mut self, function: usize, span: Span) -> usize {
        let parent = self.current;
        let key = Call {
            parent,
            function,
            line: span.line,
            col: span.col,
        };
        // Frame zero is the loop body itself. Function frames start at one.
        self.current = *self.ids.entry(key).or_insert_with(|| {
            self.frames.push(Vec::new());
            self.frames.len()
        });
        parent
    }

    pub(super) fn take_slots(&mut self) -> Vec<LoopSlot> {
        std::mem::take(&mut self.frames[self.current - 1])
    }
    pub(super) fn put_slots(&mut self, slots: Vec<LoopSlot>) {
        self.frames[self.current - 1] = slots;
    }

    pub(in super::super::super) fn leave(&mut self, parent: usize) {
        self.current = parent;
    }
}

impl Compiler<'_> {
    pub(in super::super) fn lower_shared_call(
        &mut self,
        body: &[Local],
    ) -> Result<(), FormulaError> {
        let calls = self.shared_calls.as_mut().expect("shared loop");
        let id = calls.current - 1;
        let mut flow = Flow {
            slots: Some(std::mem::take(&mut calls.frames[id])),
            ..Default::default()
        };
        // The return expression still needs the current names. The caller
        // restores the outer environment after compiling the return.
        self.lower_scope(body, &mut Vec::new(), &mut flow, false)?;
        self.shared_calls.as_mut().expect("shared loop").frames[id] =
            flow.slots.expect("function state");
        Ok(())
    }

    // Multiple evaluations read the same confirmed sample. Only the
    // last active evaluation supplies a value to the next bar.
    pub(in super::super::super) fn shared_previous(
        &mut self,
        expr: &Expr,
        src: Reg,
        span: Span,
    ) -> Result<Option<Reg>, FormulaError> {
        Ok(self
            .shared_history(expr, src, None, span)?
            .map(|(prev, _)| prev))
    }

    pub(in super::super::super) fn shared_history(
        &mut self,
        expr: &Expr,
        src: Reg,
        identity: Option<Identity>,
        span: Span,
    ) -> Result<Option<(Reg, Option<usize>)>, FormulaError> {
        let Some(calls) = &self.shared_calls else {
            return Ok(None);
        };
        let frame = calls.current;
        let mut binding = None;
        if let Expr::Ident(name, _) = expr {
            let key = name.to_ascii_uppercase();
            let shadow = calls
                .private
                .iter()
                .rev()
                .find(|(id, name, _)| *id == frame && key == *name);
            if let Some((_, _, declaration)) = shadow {
                if declaration.is_some() {
                    binding = Some((key, *declaration));
                }
            } else if !self.env.contains_key(&key)
                || self
                    .call_scope
                    .as_ref()
                    .is_some_and(|s| s.globals.contains(&key))
                || (frame == 0 && calls.outside.get(&key) == self.env.get(&key))
            {
                return Ok(None);
            } else if frame > 0 {
                binding = Some((key, None));
            }
        }
        let found = calls
            .history
            .iter()
            .position(|h| h.frame == frame && h.span == span);
        let (previous, last, queue) = if let Some(i) = found {
            let record = &calls.history[i];
            if identity != record.queue.map(|(kind, _)| kind) {
                return Err(FormulaError::new(
                    "SHARED history requires the same reference type and capacity on each iteration",
                    span.line, span.col,
                ));
            }
            if identity.is_none() {
                self.compatible(record.previous, src, span)?;
            }
            (record.previous, record.last, record.queue)
        } else if let Some(kind) = identity {
            let (previous, slot) = self.shared_queue(src, kind, span)?;
            (previous, previous, Some((kind, slot)))
        } else {
            let previous = self.emit(
                IrOp::Previous {
                    seed: Literal(f64::NAN.to_bits()),
                    intrabar: false,
                },
                span,
            )?;
            self.tag(previous, self.scalars.get(src));
            (previous, previous, None)
        };
        // A branch-local assignment may disappear at the join. Retain its
        // sampled value unless its owner supplies a later binding on exit.
        let last = if matches!(binding, Some((_, Some(_)))) {
            last
        } else {
            self.guarded_update(last, src, span)?
        };
        let slots = &mut self.shared_calls.as_mut().expect("shared loop").history;
        if let Some(i) = found {
            slots[i].last = last;
        } else {
            slots.push(History {
                frame,
                span,
                previous,
                last,
                queue,
                binding,
            });
        }
        Ok(Some((previous, queue.map(|(_, slot)| slot))))
    }

    pub(in super::super::super) fn close_shared_history(
        &mut self,
        declaration: Option<(Span, Option<Reg>)>,
    ) -> Result<(), FormulaError> {
        let Some(mut calls) = self.shared_calls.take() else {
            return Ok(());
        };
        for h in &mut calls.history {
            let Some((name, owner)) = &h.binding else {
                continue;
            };
            if h.frame != calls.current || *owner != declaration.map(|(at, _)| at) {
                continue;
            }
            let Some(value) = self.env.get(name).cloned() else {
                continue;
            };
            let src = match h.queue {
                Some((Identity::Record(pool), _)) => self.record_id(&value, pool, h.span)?,
                Some((Identity::Collection(shape), _)) => self.storage_id(shape, &value, h.span)?.0,
                None => {
                    if let Binding::Series(r) = value {
                        self.compatible(h.previous, r, h.span)?;
                        r
                    } else if let Some(shape) = self.collection_type(&value) {
                        // Only retained collections can use unbounded scalar history.
                        let (r, _) = self.storage_id(shape, &value, h.span)?;
                        self.require_stable_history(r, h.span);
                        r
                    } else {
                        continue;
                    }
                }
            };
            if h.last != src {
                h.last = match declaration {
                    Some((_, Some(when))) => self.merge_reg(when, src, h.last, h.span)?,
                    Some((_, None)) => src,
                    None => self.guarded_update(h.last, src, h.span)?,
                };
            }
        }
        self.shared_calls = Some(calls);
        Ok(())
    }

    pub(in super::super::super) fn shared_window(
        &mut self,
        mut op: IrOp,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        // A RUNTIME site has one instruction regardless of trip count.
        // Only expanded SHARED sites need an alias to the first copy.
        let site = self.shared_calls.as_ref().map(|calls| {
            let key = (calls.current, span.line, span.col);
            (key, calls.windows.get(&key).copied())
        });
        let owner = site.as_ref().and_then(|(_, owner)| *owner);
        let when = self.list_guard(span)?;
        let src = op.sampled_input().copied();
        let input = self.push_op(IrOp::WindowInput { owner, when, src }, span)?;
        if let IrOp::Atr { when, .. } = &mut op {
            *when = Some(input);
        } else {
            *op.sampled_input().expect("window source") = input;
        }
        // The sampling clock and series may change on every iteration.
        // Window size, algorithm and constant parameters define the state.
        if let Some(first) = owner {
            if self.ops[usize::from(first)].window_shape() != op.window_shape() {
                return Err(FormulaError::new(
                    "SHARED window requires the same period and fixed parameters on each iteration",
                    span.line,
                    span.col,
                ));
            }
        }
        let result = self.push_op(op, span)?;
        if let Some((key, None)) = site {
            self.shared_calls
                .as_mut()
                .expect("shared loop")
                .windows
                .insert(key, result);
        }
        Ok(result)
    }

    pub(super) fn finish_shared_calls(&mut self) -> Result<(), FormulaError> {
        let calls = self.shared_calls.take().expect("shared loop");
        for h in calls.history {
            if let Some((_, slot)) = h.queue {
                self.set_queue_source(slot, h.last);
                continue;
            }
            self.emit(
                IrOp::Store {
                    previous: h.previous,
                    src: h.last,
                },
                h.span,
            )?;
        }
        for slots in calls.frames {
            self.store_loop_state(slots)?;
        }
        Ok(())
    }
}
