//! A named history reads the previous close even when the statement
//! occurs before the variable's last assignment. Only the final source of
//! the delayed write changes. The SSA values seen by earlier aliases stay
//! intact. Ordinary expression histories still sample at their use site.
use super::super::{lists::views::Shape, Literal};
use super::{Compiler, Expr, FormulaError, Identity, IrOp, Parser, Reg, Span};
use std::collections::HashMap;

#[derive(Default)]
pub(in crate::formula::parser) struct FinalValues {
    pub(in crate::formula::parser) last_write: HashMap<String, Span>,
    globals: Vec<Pending>,
}

pub(super) struct Pending {
    name: String,
    target: Target,
    span: Span,
}

#[derive(Clone, Copy)]
enum Target {
    Queue(Identity, usize),
    // Only closing references can double as the history for [1].
    Persistent(Shape, usize, bool),
    Feedback {
        previous: Reg,
        when: Option<Reg>,
        collection: Option<Shape>,
    },
}

impl Parser {
    // A conservative filter only. A write with the same spelling in
    // another scope must never supply a value to this name.
    pub(in crate::formula::parser) fn note_write(&mut self, name: &str) {
        self.last_write
            .insert(name.to_ascii_uppercase(), self.peek().span);
    }
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn late_name(&self, expr: &Expr) -> Option<String> {
        let Expr::Ident(name, at) = expr else {
            return None;
        };
        let key = name.to_ascii_uppercase();
        let end = self.final_values.last_write.get(&key)?;
        ((end.line, end.col) > (at.line, at.col)
            && self.env.contains_key(&key)
            && !self.lists.fixed(&key))
        .then_some(key)
    }

    fn pending_for(&mut self, name: &str) -> &mut Vec<Pending> {
        let mut scope = self.call_scope.as_mut();
        while let Some(frame) = scope {
            if !frame.globals.contains(name) {
                return &mut frame.pending;
            }
            scope = frame.parent.as_deref_mut();
        }
        &mut self.final_values.globals
    }

    pub(in crate::formula::parser) fn named_queue(
        &mut self,
        name: &str,
        identity: Identity,
    ) -> Option<usize> {
        self.pending_for(name).iter().find_map(|p| match p.target {
            Target::Queue(kind, slot) if p.name == name && kind == identity => Some(slot),
            Target::Persistent(shape, slot, false)
                if p.name == name && identity == Identity::Collection(shape) =>
            {
                Some(slot)
            }
            _ => None,
        })
    }

    pub(in crate::formula::parser) fn persist_queue(
        &mut self,
        name: &str,
        shape: Shape,
        slot: usize,
        intrabar: bool,
        span: Span,
    ) {
        self.pending_for(name).push(Pending {
            name: name.into(),
            target: Target::Persistent(shape, slot, intrabar),
            span,
        });
    }

    pub(in crate::formula::parser) fn remember_queue(
        &mut self,
        name: String,
        identity: Identity,
        slot: usize,
        span: Span,
    ) {
        self.pending_for(&name).push(Pending {
            name,
            target: Target::Queue(identity, slot),
            span,
        });
    }

    pub(super) fn previous_sample(
        &mut self,
        expr: &Expr,
        src: Reg,
        span: Span,
        final_value: bool,
    ) -> Result<Option<Reg>, FormulaError> {
        if let Some(previous) = self.shared_previous(expr, src, span)? {
            return Ok(Some(previous));
        }
        if !final_value {
            return Ok(None);
        }
        let Some(name) = self.late_name(expr) else {
            return Ok(None);
        };
        let collection = self.collection_type(&self.env[&name]);
        if let Some(previous) = self.pending_for(&name).iter().find_map(|p| match p.target {
            Target::Feedback {
                previous,
                collection: shape,
                ..
            } if p.name == name && collection == shape => Some(previous),
            _ => None,
        }) {
            return Ok(Some(previous));
        }
        let when = if self.runtime_sample(expr, src) {
            self.list_guard(span)?
        } else {
            self.history_clock(expr)?
        };
        let previous = self.emit(
            IrOp::Previous {
                seed: Literal(f64::NAN.to_bits()),
                intrabar: false,
            },
            span,
        )?;
        self.tag(previous, self.scalars.get(src));
        self.pending_for(&name).push(Pending {
            name,
            target: Target::Feedback {
                previous,
                when,
                collection,
            },
            span,
        });
        Ok(Some(previous))
    }

    pub(in crate::formula::parser) fn close_named_history(&mut self) -> Result<(), FormulaError> {
        let pending = match &mut self.call_scope {
            Some(frame) => std::mem::take(&mut frame.pending),
            None => std::mem::take(&mut self.final_values.globals),
        };
        for p in pending {
            let Some(value) = self.env.get(&p.name).cloned() else {
                continue;
            };
            match p.target {
                Target::Persistent(shape, slot, _) => {
                    if !self
                        .collection_type(&value)
                        .is_some_and(|actual| shape.accepts(actual))
                    {
                        return Err(FormulaError::new(
                            format!("Cannot reassign VAR '{}' beyond its initial collection type and capacity", p.name),
                            p.span.line, p.span.col,
                        ));
                    }
                    let (src, _) = self.storage_id(shape, &value, p.span)?;
                    self.set_queue_source(slot, src);
                }
                Target::Queue(identity, slot) => {
                    let src = match identity {
                        Identity::Record(pool) => self.record_id(&value, pool, p.span)?,
                        Identity::Collection(shape) => self.storage_id(shape, &value, p.span)?.0,
                    };
                    self.set_queue_source(slot, src);
                }
                Target::Feedback {
                    previous,
                    when,
                    collection,
                } => {
                    let mut src = if let Some(shape) = collection {
                        let (id, _) = self.storage_id(shape, &value, p.span)?;
                        self.require_stable_history(id, p.span);
                        id
                    } else {
                        let v = value.scalar(p.span)?;
                        self.compatible(previous, v, p.span)?;
                        v
                    };
                    if self.request_loops.open.is_some() {
                        // The feedback must store the final assignment of
                        // the last active pass, even if a later pass skips.
                        let when = match when {
                            Some(r) => r,
                            None => self.emit_const(1., p.span)?,
                        };
                        src = self.emit(IrOp::Hold { when, src }, p.span)?;
                    } else if let Some(cond) = when {
                        src = self.emit(
                            IrOp::If {
                                cond,
                                then_r: src,
                                else_r: previous,
                            },
                            p.span,
                        )?;
                    }
                    self.emit(IrOp::Store { previous, src }, p.span)?;
                }
            }
        }
        Ok(())
    }
}
