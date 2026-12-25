//! A history of identities cannot use scalar REF slots when an instance
//! moves at close. Queue its typed references, retaining just the greatest
//! lag requested from each SSA value and clock. The queue write is delayed
//! until all expressions and user mutations have been lowered.
use super::super::{maps::Map, BinaryOp, Expr};
use super::{
    views::Shape, Change, Compiler, Elements, FormulaError, IrOp, Kind, ListRef, Reg, Span,
};
use std::collections::{HashMap, HashSet};

mod bounds;
pub(in crate::formula::parser) use bounds::Lag;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::formula::parser) enum Identity {
    Record(Reg),
    Collection(Shape),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum Part {
    Single,
    // Retain the backing list reachable through a slice descriptor.
    Parent,
    Keys,
    Values,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct Archive {
    pub owner: Reg,
    // None for an identity queue, otherwise a column in a record pool.
    pub field: Option<u16>,
    pub ticks: bool,
    pub part: Part,
    pub width: usize,
    pub pool: Option<Reg>,
}

#[derive(Default)]
pub(super) struct Histories {
    sources: HashSet<Reg>,
    child_values: HashMap<Reg, usize>,
    slices: HashMap<Reg, Reg>,
    pairs: HashMap<(Reg, Reg), Reg>,
    queues: Vec<Queue>,
    dynamic: Vec<(Reg, Span)>,
    bounds: Vec<Option<f64>>,
}

// A shape can reach any of the capacities propagated along its aliases.
// Store only the widths that actually occur. No fixed-width bit mask.
type Widths = std::collections::BTreeSet<usize>;

#[derive(Default)]
struct Moving {
    ids: HashMap<Reg, Widths>,
    fields: HashMap<(Reg, u16), Widths>,
}

impl Moving {
    fn mask(&self, reg: Reg) -> Widths {
        self.ids.get(&reg).cloned().unwrap_or_default()
    }

    fn field_widths(&self, indirect: bool) -> Vec<(Reg, u16, usize, bool)> {
        self.fields
            .iter()
            .flat_map(|(&(owner, offset), widths)| {
                widths
                    .iter()
                    .map(move |&width| (owner, offset, width, indirect))
            })
            .collect()
    }
}

fn union(dst: &mut Widths, widths: Widths) -> bool {
    let old = dst.len();
    dst.extend(widths);
    dst.len() != old
}

impl Histories {
    // Propagate possible concrete widths along reference edges only.
    // A write to a record can change an earlier field read on the next
    // bar. Aliases of the same source must meet in the same archive even
    // when they pass through views with different static upper bounds.
    fn moving(&self, ops: &[IrOp], direct: Option<&Moving>) -> Moving {
        let mut moving = Moving::default();
        if (self.sources.is_empty() && self.child_values.is_empty())
            || (direct.is_some() && self.slices.is_empty())
        {
            return moving;
        }
        let width = |r: Reg| match ops[usize::from(r)] {
            IrOp::List {
                kind: Kind::ChildRecords { width, .. },
                ..
            } => width,
            IrOp::List { capacity, .. } => capacity,
            _ => unreachable!("collection allocation"),
        };
        if direct.is_none() {
            for (&id, &width) in &self.child_values {
                moving.ids.insert(id, Widths::from([width]));
            }
            for &src in &self.sources {
                moving.ids.insert(src, Widths::from([width(src)]));
            }
        }
        let mut queues = HashMap::new();
        loop {
            let mut changed = false;
            if let Some(origins) = direct {
                // Nested slices alias the same concrete parent. Follow
                // alternatives through all selector and field assignments.
                for (&id, &parent) in &self.slices {
                    let mask = &origins.mask(parent) | &moving.mask(parent);
                    if !mask.is_empty() {
                        changed |= union(moving.ids.entry(id).or_default(), mask);
                    }
                }
            }
            for q in &self.queues {
                if q.shape.is_some() {
                    changed |= union(queues.entry(q.root).or_default(), moving.mask(q.source));
                }
            }
            for (reg, op) in ops.iter().enumerate() {
                let mask = match *op {
                    IrOp::List {
                        kind: Kind::View { src, .. },
                        ..
                    } => moving.mask(src),
                    IrOp::List {
                        kind: Kind::MapId(a, b),
                        ..
                    }
                    | IrOp::If {
                        then_r: a,
                        else_r: b,
                        ..
                    } => &moving.mask(a) | &moving.mask(b),
                    IrOp::Field { list, offset, .. } => moving
                        .fields
                        .get(&(list.root, offset))
                        .cloned()
                        .unwrap_or_default(),
                    IrOp::ListRead {
                        list,
                        index: Some(_),
                    } => queues.get(&list.root).cloned().unwrap_or_default(),
                    IrOp::ListWrite {
                        list,
                        change: Change::SetField { offset, src, .. },
                        ..
                    } => {
                        let input = moving.mask(src);
                        if !input.is_empty() {
                            changed |=
                                union(moving.fields.entry((list.root, offset)).or_default(), input);
                        }
                        Widths::new()
                    }
                    _ => Widths::new(),
                };
                if !mask.is_empty() {
                    changed |= union(moving.ids.entry(reg as Reg).or_default(), mask);
                }
            }
            if !changed {
                return moving;
            }
        }
    }
}

struct Queue {
    private: bool,
    source: Reg,
    when: Option<Reg>,
    root: Reg,
    len: Reg,
    depth: usize,
    shape: Option<Shape>,
    span: Span,
}

impl Compiler<'_> {
    pub(super) fn note_slice(&mut self, out: Reg, parent: Reg) {
        self.note_source(parent);
        self.lists.history.slices.insert(out, parent);
    }

    pub(in crate::formula::parser) fn child_collection_value(&mut self, id: Reg, width: usize) {
        self.lists.history.child_values.insert(id, width);
    }

    pub(in crate::formula::parser) fn reserve_identities(
        &mut self,
        count: usize,
        span: Span,
    ) -> Result<(), FormulaError> {
        self.lists.archive_slots += count;
        if self.lists.archive_slots + super::super::MAX_FORMULA_OPS > u16::MAX as usize {
            return Err(super::error(
                span,
                "Too many retained collection identities",
            ));
        }
        Ok(())
    }

    pub(super) fn note_source(&mut self, root: Reg) {
        if (!self.is_view(root) || self.lists.history.slices.contains_key(&root))
            && !self.can_retain(root)
        {
            self.lists.history.sources.insert(root);
        }
    }

    pub(in crate::formula::parser) fn map_id(
        &mut self,
        map: Map,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let pair = (map.keys, map.values);
        if let Some(&id) = self.lists.history.pairs.get(&pair) {
            return Ok(id);
        }
        let id = self.emit(
            IrOp::List {
                request: None,
                scope: self.lists.scope,
                grow: false,
                capacity: 0,
                kind: Kind::MapId(map.keys, map.values),
            },
            span,
        )?;
        self.lists.history.pairs.insert(pair, id);
        Ok(id)
    }

    fn new_queue(
        &mut self,
        source: Reg,
        identity: Identity,
        when: Option<Reg>,
        span: Span,
    ) -> Result<usize, FormulaError> {
        let (kind, shape) = match identity {
            Identity::Record(pool) => (Kind::References(pool), None),
            Identity::Collection(shape) => (Kind::Numbers, Some(shape)),
        };
        let root = self.emit(
            IrOp::List {
                request: None,
                scope: self.lists.scope,
                capacity: 0,
                kind,
                grow: false,
            },
            span,
        )?;
        let len = self.read_list(root, None, span)?;
        let queues = &mut self.lists.history.queues;
        let slot = queues.len();
        queues.push(Queue {
            private: false,
            source,
            when,
            root,
            len,
            depth: 1,
            shape,
            span,
        });
        Ok(slot)
    }

    pub(in crate::formula::parser) fn assigned_later(&self, name: &str, span: Span) -> bool {
        self.final_values
            .last_write
            .get(name)
            .is_some_and(|end| (end.line, end.col) > (span.line, span.col))
    }

    // A VAR reference and its [1] history observe the same closing value.
    // A separate first-use condition distinguishes an uninitialized variable
    // from a deliberate assignment to NA on a preceding bar.
    pub(in crate::formula::parser) fn bind_collection_variable(
        &mut self,
        name: &str,
        initial: super::Binding,
        intrabar: bool,
        alias: bool,
        activation: Option<Reg>,
        span: Span,
    ) -> Result<(), FormulaError> {
        if self.shared_calls.is_some() || (!alias && !self.assigned_later(name, span)) {
            self.bind_fixed_storage(name, initial);
            return Ok(());
        }
        let shape = self
            .collection_type(&initial)
            .expect("persistent collection");
        let (seed, _) = self.storage_id(shape, &initial, span)?;
        let when = self.list_guard(span)?;
        let (current, slot) = self.variable_queue(shape, seed, activation, when, intrabar, span)?;
        let binding = self.collection_view(shape, current, false, span)?;
        self.persist_queue(name, shape, slot, intrabar, span);
        self.lists.fixed_names.push((name.into(), false));
        self.env.insert(name.into(), binding);
        Ok(())
    }

    pub(in crate::formula::parser) fn variable_queue(
        &mut self,
        shape: Shape,
        seed: Reg,
        activation: Option<Reg>,
        when: Option<Reg>,
        intrabar: bool,
        span: Span,
    ) -> Result<(Reg, usize), FormulaError> {
        if intrabar && shape.has_drawings(self) {
            return Err(super::error(
                span,
                "Drawing references and records containing them cannot persist in VARIP",
            ));
        }
        let slot = self.new_queue(seed, Identity::Collection(shape), when, span)?;
        let queue = &mut self.lists.history.queues[slot];
        queue.private = true;
        let (root, len) = (queue.root, queue.len);
        if intrabar {
            self.make_intrabar(root, span)?;
        }
        let one = self.emit_const(1., span)?;
        let tail = self.binary_expr(BinaryOp::Sub, len, one, span)?;
        let previous = self.read_list(root, Some(tail), span)?;
        let op = match (activation, when) {
            (None, None) => IrOp::If {
                cond: len,
                then_r: previous,
                else_r: seed,
            },
            (active, _) => IrOp::If {
                cond: match active {
                    Some(r) => r,
                    None => self.activation(span, intrabar)?,
                },
                then_r: seed,
                else_r: previous,
            },
        };
        Ok((self.emit(op, span)?, slot))
    }

    pub(in crate::formula::parser) fn shared_queue(
        &mut self,
        source: Reg,
        identity: Identity,
        span: Span,
    ) -> Result<(Reg, usize), FormulaError> {
        let slot = self.new_queue(source, identity, None, span)?;
        self.lists.history.queues[slot].private = true;
        let q = &self.lists.history.queues[slot];
        let (root, len) = (q.root, q.len);
        let one = self.emit_const(1., span)?;
        let tail = self.binary_expr(BinaryOp::Sub, len, one, span)?;
        Ok((self.read_list(root, Some(tail), span)?, slot))
    }

    pub(in crate::formula::parser) fn set_queue_source(&mut self, slot: usize, last: Reg) {
        self.lists.history.queues[slot].source = last;
    }

    pub(in crate::formula::parser) fn reference_history(
        &mut self,
        expr: &Expr,
        source: Reg,
        identity: Identity,
        lag: Lag,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        // A zero read can be followed by a nonzero read in another
        // iteration of the same written call. Sample before returning.
        let shared = self.shared_history(expr, source, Some(identity), span)?;
        let depth = lag.depth;
        if depth == 0 {
            let Some(offset) = lag.index else {
                return Ok(source);
            };
            let zero = self.emit_const(0., span)?;
            let current = self.binary_expr(BinaryOp::Eq, offset, zero, span)?;
            let missing = self.emit_const(f64::NAN, span)?;
            return self.emit(
                IrOp::If {
                    cond: current,
                    then_r: source,
                    else_r: missing,
                },
                span,
            );
        }
        let slot = if let Some((previous, slot)) = shared {
            if depth == 1 && lag.index.is_none() {
                return Ok(previous);
            }
            slot.expect("typed history queue")
        } else if let Some(name) = self.late_name(expr) {
            if let Some(slot) = self.named_queue(&name, identity) {
                slot
            } else {
                let when = self.history_clock(expr)?;
                let slot = self.new_queue(source, identity, when, span)?;
                self.lists.history.queues[slot].private = true;
                self.remember_queue(name, identity, slot, span);
                slot
            }
        } else {
            let when = self.history_clock(expr)?;
            let shape = match identity {
                Identity::Collection(s) => Some(s),
                Identity::Record(_) => None,
            };
            let found = self.lists.history.queues.iter().position(|q| {
                q.source == source && q.when == when && q.shape == shape && !q.private
            });
            match found {
                Some(slot) => slot,
                None => self.new_queue(source, identity, when, span)?,
            }
        };
        let q = &mut self.lists.history.queues[slot];
        q.depth = q.depth.max(depth);
        let (root, len) = (q.root, q.len);
        let n = match lag.index {
            Some(r) => r,
            None => self.emit_const(depth as f64, span)?,
        };
        // Ring indices outside [0,len) read NA. This includes negative
        // offsets, prehistory and NA. Offset zero reads the current instance.
        let index = self.binary_expr(BinaryOp::Sub, len, n, span)?;
        let old = self.read_list(root, Some(index), span)?;
        if lag.index.is_none() {
            return Ok(old);
        }
        let zero = self.emit_const(0., span)?;
        let current = self.binary_expr(BinaryOp::Eq, n, zero, span)?;
        self.emit(
            IrOp::If {
                cond: current,
                then_r: source,
                else_r: old,
            },
            span,
        )
    }

    pub(in crate::formula::parser) fn require_stable_history(&mut self, id: Reg, span: Span) {
        self.lists.history.dynamic.push((id, span));
    }

    pub(in crate::formula::parser) fn reserve_archive(
        &mut self,
        (owner, field): (Reg, Option<u16>),
        shape: Shape,
        indirect: bool,
        depth: usize,
        ticks: usize,
        span: Span,
    ) -> Result<(), FormulaError> {
        let (width, element, parts) = match shape {
            Shape::List(e, n) if indirect => (n, e, &[Part::Parent][..]),
            Shape::List(e, n) | Shape::Matrix(e, n) => (n, e, &[Part::Single][..]),
            Shape::Map(_, e, n) => (n, e, &[Part::Keys, Part::Values][..]),
        };
        // At an intrabar replacement the committed, prior tick and newly
        // selected instances can all be distinct. Reserve those identities
        // up front to avoid reusing a still-observable slot.
        let cells = (depth + 2 * ticks) * width;
        for &part in parts {
            // MAP stores two ring IDs packed in a u32, including archive slots.
            self.reserve_identities(depth + 2 * ticks, span)?;
            self.charge_cells(cells, span)?;
            let pool = match element {
                Elements::Record(p) if part != Part::Keys => {
                    self.reserve_tree(p, cells, true, span)?;
                    if ticks > 0 {
                        self.reserve_tree(p, ticks * width, false, span)?;
                    }
                    Some(p)
                }
                _ => None,
            };
            let desc = Archive {
                owner,
                field,
                ticks: ticks > 0,
                width,
                part,
                pool,
            };
            self.emit(
                IrOp::List {
                    request: None,
                    scope: self.lists.scope,
                    grow: false,
                    capacity: cells,
                    kind: Kind::Archive(desc),
                },
                span,
            )?;
        }
        Ok(())
    }

    pub(in crate::formula::parser) fn finish_reference_history(
        &mut self,
    ) -> Result<(), FormulaError> {
        let histories = std::mem::take(&mut self.lists.history);
        let moving = histories.moving(&self.ops, None);
        let parents = histories.moving(&self.ops, Some(&moving));
        for (id, span) in histories.dynamic {
            if !moving.mask(id).is_empty() {
                return Err(super::error(
                    span,
                    "History of fresh collections requires a bounded INT offset, e.g. MIN(N, 20)",
                ));
            }
        }
        for Queue {
            private: _,
            source,
            when,
            root,
            len,
            depth,
            shape,
            span,
        } in histories.queues
        {
            self.charge_cells(depth, span)?;
            if let Some(pool) = self.list_pool(root) {
                self.reserve_tree(pool, depth, true, span)?;
            }
            let IrOp::List { capacity, kind, .. } = &mut self.ops[usize::from(root)] else {
                unreachable!()
            };
            *capacity = depth;
            let ticks = usize::from(*kind == Kind::Intrabar);
            if let Some(shape) = shape {
                for (possible, indirect) in [(&moving, false), (&parents, true)] {
                    for width in possible.mask(source) {
                        self.reserve_archive(
                            (root, None),
                            shape.with_capacity(width),
                            indirect,
                            depth,
                            ticks,
                            span,
                        )?;
                    }
                }
            }
            let list = ListRef {
                root,
                version: root,
            };
            let sample = if let Some(cond) = when {
                // Missing calls carry the last sample on the chart clock.
                let one = self.emit_const(1., span)?;
                let tail = self.binary_expr(BinaryOp::Sub, len, one, span)?;
                let held = self.emit(
                    IrOp::ListRead {
                        list,
                        index: Some(tail),
                    },
                    span,
                )?;
                self.emit(
                    IrOp::If {
                        cond,
                        then_r: source,
                        else_r: held,
                    },
                    span,
                )?
            } else {
                source
            };
            self.emit(
                IrOp::ListWrite {
                    list,
                    change: Change::Push(sample),
                    deferred: true,
                    scope: match self.ops[usize::from(root)] {
                        IrOp::List { scope, .. } => scope,
                        _ => unreachable!("history root"),
                    },
                    guard: None,
                },
                span,
            )?;
        }
        let mut fields = moving.field_widths(false);
        fields.extend(parents.field_widths(true));
        self.reserve_collection_fields(fields)?;
        if !moving.ids.is_empty() {
            for root in histories.sources {
                if self.lists.retained.contains(&root) {
                    continue;
                }
                let pool = self.list_pool(root);
                let IrOp::List { kind, .. } = &mut self.ops[usize::from(root)] else {
                    unreachable!()
                };
                if matches!(kind, Kind::Numbers | Kind::References(_)) {
                    *kind = Kind::Fresh(pool);
                }
            }
        }
        Ok(())
    }
}
