//! A RUNTIME loop emits one region, regardless of the number of iterations.
//! The old expansion remains available for independent per-iteration state.
use super::{
    error, BinaryOp, Binding, Compiler, Flow, FormulaError, HashSet, IrOp, Local, Loop,
    MathUnaryOp, Query, Reg, Scalar, Source, Span, StateSlot, MAX_NESTING,
};
use crate::formula::parser::Repeat;

// For record references the pool is a static type, and only the handle
// moves around the back edge. Never copy the row on assignment or return.
fn register(binding: &Binding, span: Span) -> Result<(Reg, Option<Reg>), FormulaError> {
    match *binding {
        Binding::Record { pool, id } => Ok((id, Some(pool))),
        _ => Ok((binding.scalar(span)?, None)),
    }
}

fn binding(id: Reg, pool: Option<Reg>) -> Binding {
    pool.map_or(Binding::Series(id), |pool| Binding::Record { pool, id })
}

fn writes<'a>(body: &'a [Local], names: &mut HashSet<&'a str>) {
    for stmt in body {
        match stmt {
            Local::Assign(name, _) => {
                names.insert(name);
            }
            Local::Compound(u) => {
                names.insert(&u.name);
            }
            Local::Unpack(u) => names.extend(u.names.iter().filter_map(Option::as_deref)),
            Local::If(b) => {
                writes(&b.yes, names);
                writes(&b.no, names);
            }
            Local::Loop(l) => writes(&l.body, names),
            _ => {}
        }
    }
}

// Re-entering an arbitrary stateful instruction would advance its bar clock
// once per iteration. Reject it even when hidden inside a called function.
fn validate(compiler: &Compiler<'_>, start: usize, span: Span) -> Result<(), FormulaError> {
    use crate::formula::parser::{lists::Change, Repeat as Control};
    use IrOp::*;
    let ops = &compiler.ops;
    let mut depth = 0;
    for (i, op) in ops.iter().enumerate().skip(start) {
        if compiler.request_loops.moved(i) {
            continue;
        }
        match *op {
            Repeat(Control::Open { .. }) => {
                depth += 1;
                if depth > MAX_NESTING {
                    return Err(error(span, "RUNTIME loop nesting too deep"));
                }
            }
            Repeat(Control::End { .. }) => depth -= 1,
            WindowInput { owner: None, .. } => {}
            _ if op.window(ops).is_some_and(|(owner, _)| owner.is_none()) => {}
            // Hold records the last active evaluation before the counter
            // increment, failed header check or a skipped nested region.
            Ref { src, .. } | History { src, .. } => {
                if usize::from(src) >= start
                    && !matches!(
                        ops[usize::from(src)],
                        Bar(_)
                            | Const(_)
                            | External(_)
                            | Feed(_)
                            | Hold { .. }
                            | Previous {
                                intrabar: false,
                                ..
                            }
                    )
                {
                    return Err(error(
                        span,
                        "RUNTIME history requires a chart field, outer series or sampled local",
                    ));
                }
            }
            Previous { .. } | Store { .. } => {}
            ListWrite {
                change:
                    Change::Push(_)
                    | Change::Initialize(..)
                    | Change::Set(..)
                    | Change::Remove(_)
                    | Change::Clear
                    | Change::Shift
                    | Change::Pop
                    | Change::Array(_)
                    | Change::Map { .. }
                    | Change::Matrix(_)
                    | Change::Allocate(_)
                    | Change::Draw { .. }
                    | Change::DrawingKeys { .. }
                    | Change::RetainFills { .. }
                    | Change::SetField { .. },
                ..
            } => {}
            // A retained declaration has one identity across iterations.
            // The bank reserves that root once. Only the gated initializer
            // and subsequent edits may change its contents.
            List { request: None, .. } if compiler.lists.retained(i as Reg) => {}
            List {
                kind: crate::formula::parser::lists::Kind::View { .. },
                ..
            }
            | Repeat(_)
            | Const(_)
            | Bar(_)
            | Calendar(_)
            | Discover { .. }
            | RequestCheck { .. }
            | Raise { .. }
            | EmitEvent { .. }
            | Text { .. }
            | External(_)
            | Feed(_)
            | Unary { .. }
            | Binary { .. }
            | MathUnary { .. }
            | Color(_)
            | If { .. }
            | Select { .. }
            | Nz { .. }
            | Max { .. }
            | Min { .. }
            | Between { .. }
            | Clamp { .. }
            | Field { .. }
            | ListQuery { .. }
            | ListRead { .. }
            | ListFind { .. }
            | DrawingRead { .. }
            | MatrixRead { .. }
            | Hold { .. }
            | Sample { .. } => {}
            _ => {
                return Err(error(
                    span,
                    "Use a bounded loop for this local state or allocation",
                ))
            }
        }
    }
    Ok(())
}

impl Compiler<'_> {
    fn control(&mut self, op: Repeat, span: Span) -> Result<Reg, FormulaError> {
        self.emit(IrOp::Repeat(op), span)
    }

    fn phi(&mut self, seed: Reg, span: Span) -> Result<Reg, FormulaError> {
        let r = self.control(Repeat::Phi(seed), span)?;
        Ok(self.tag(r, self.scalars.get(seed)))
    }

    // Attach the location to the existing region. A separate runtime.error
    // would split otherwise shared REQUEST clocks and change their budgets.
    fn loop_diagnostic(&self, at: Span) -> Option<(u32, u32)> {
        let at = self.pine_locations.site(at);
        self.header
            .as_ref()
            .and_then(|h| h.strict_loop_budget)
            .unwrap_or(false)
            .then_some((at.line as u32, at.col as u32))
    }

    // A compiler-generated zip has a fixed input length and no user control
    // flow. Use the same loop, projection and rollback model as RUNTIME FOR.
    pub(in crate::formula::parser) fn for_list_index(
        &mut self,
        len: Reg,
        at: Span,
        body: impl FnOnce(&mut Self, Reg) -> Result<(), FormulaError>,
    ) -> Result<(), FormulaError> {
        let zero = self.emit_const(0., at)?;
        let step = self.emit_const(1., at)?;
        let when = self.list_guard(at)?;
        let open = self.control(
            Repeat::Open {
                diagnostic: self.loop_diagnostic(at),
                when,
                len: 0,
                writes: true,
                map_keys: None,
            },
            at,
        )? as usize;
        let index = self.phi(zero, at)?;
        let valid = self.binary_expr(BinaryOp::Lt, index, len, at)?;
        self.control(Repeat::Check(valid), at)?;
        body(self, index)?;
        let next = self.binary_expr(BinaryOp::Add, index, step, at)?;
        self.control(
            Repeat::Next {
                target: index,
                value: next,
            },
            at,
        )?;
        self.control(
            Repeat::End {
                again: None,
                limit: 0,
            },
            at,
        )?;
        let length = (self.ops.len() - open) as u16;
        let IrOp::Repeat(Repeat::Open { len, .. }) = &mut self.ops[open] else {
            unreachable!()
        };
        *len = length;
        Ok(())
    }

    pub(super) fn runtime_result(
        &mut self,
        next: Vec<Binding>,
        span: Span,
    ) -> Result<Vec<Binding>, FormulaError> {
        let when = self.list_guard(span)?;
        next.into_iter()
            .map(|item| {
                let (value, pool) = register(&item, span)?;
                let id = self.control(Repeat::Yield { when, value }, span)?;
                Ok(binding(self.tag(id, self.scalars.get(value)), pool))
            })
            .collect()
    }

    fn runtime_each(
        &mut self,
        source: Binding,
        row: Option<Reg>,
        i: Reg,
        pair: bool,
        at: Span,
    ) -> Result<(Reg, Binding), FormulaError> {
        if let Binding::Drawing(pool) = source {
            let key = self.drawing_query(pool, Query::Key(i), at)?;
            let valid = self.emit_math_unary(MathUnaryOp::Valid, key, at)?;
            self.control(Repeat::Check(valid), at)?;
            return Ok((i, Binding::Series(key)));
        }
        if let Binding::Matrix(root) = source {
            let (len, value) = self.matrix_loop_row(root, row.expect("matrix row"), i, at)?;
            let valid = self.binary_expr(BinaryOp::Lt, i, len, at)?;
            self.control(Repeat::Check(valid), at)?;
            return Ok((i, value));
        }
        let len = match &source {
            Binding::Array(a) => self.emit_const(a.len() as f64, at)?,
            Binding::List(r) => self.read_list(*r, None, at)?,
            Binding::Map(m) if pair => self.read_list(m.keys, None, at)?,
            Binding::Map(_) => return Err(error(at, "Use FOR [key, value] IN with a MAP")),
            _ => {
                return Err(error(
                    at,
                    "RUNTIME FOR IN expects LIST, ARRAY, MAP, MATRIX or drawing collection",
                ))
            }
        };
        let valid = self.binary_expr(BinaryOp::Lt, i, len, at)?;
        self.control(Repeat::Check(valid), at)?;
        Ok(match source {
            Binding::Array(a) => (i, Binding::Series(self.select_item(&a, i, at)?)),
            Binding::Map(m) => (
                self.read_list(m.keys, Some(i), at)?,
                self.map_item(m, i, at)?,
            ),
            Binding::List(r) => {
                let id = self.read_list(r, Some(i), at)?;
                let value = match self.list_pool(r) {
                    Some(pool) => Binding::Record { pool, id },
                    None => Binding::Series(id),
                };
                (i, value)
            }
            _ => unreachable!(),
        })
    }

    pub(super) fn runtime_loop(
        &mut self,
        repeat: &Loop,
        state: &mut Vec<StateSlot>,
        first_only: bool,
        result_width: usize,
    ) -> Result<Option<Vec<Binding>>, FormulaError> {
        let at = repeat.span;
        if self.shared_calls.is_some() {
            return Err(error(at, "RUNTIME cannot share a SHARED loop clock"));
        }
        let mut flow = Flow {
            slots: Some(Vec::new()),
            carried: &repeat.carried,
            result_width,
            runtime: true,
            ..Flow::default()
        };
        let mut when = self.list_guard(at)?;
        let mut range = None;
        let mut collection = None;
        let mut step = None;
        let (start, limit) = match &repeat.source {
            Source::Range {
                first,
                last,
                by,
                descending,
                limit,
                ..
            } => {
                let start = self.loop_header(first, Scalar::Int, &flow)?;
                let from = self.ops.len();
                let commands = self.objects.command_count();
                let end = self.loop_header(last, Scalar::Int, &flow)?;
                validate(self, from, at)?;
                if self.objects.command_count() != commands
                    || self.ops[from..]
                        .iter()
                        .any(|op| matches!(op, IrOp::ListWrite { .. }))
                {
                    return Err(error(at, "RUNTIME requires a pure range endpoint"));
                }
                let zero = self.emit_const(0., at)?;
                let stride = if let Some(expr) = by {
                    let value = self.loop_header(expr, Scalar::Int, &flow)?;
                    match self.const_value(value) {
                        Some(v) if !v.is_finite() || v <= 0. => {
                            return Err(error(expr.span(), "BY requires a positive integer"))
                        }
                        None => {
                            let pos = self.binary_expr(BinaryOp::Gt, value, zero, at)?;
                            when = Some(self.intersect_gate(when.map(|r| (r, at)), pos, at)?);
                        }
                        _ => {}
                    }
                    value
                } else {
                    self.emit_const(1., at)?
                };
                let up = if *descending {
                    zero
                } else {
                    self.binary_expr(BinaryOp::Le, start, end, at)?
                };
                let neg = self.binary_expr(BinaryOp::Sub, zero, stride, at)?;
                step = Some(self.merge_reg(up, stride, neg, at)?);
                range = Some(up);
                (Some(start), limit.unwrap_or_default())
            }
            Source::Each {
                collection: expr,
                limit,
                ..
            } => {
                collection = Some(self.binding(expr)?);
                step = Some(self.emit_const(1., at)?);
                (Some(self.emit_const(0., at)?), limit.unwrap_or_default())
            }
            Source::While { limit, .. } => (None, *limit),
        };
        let row = if let Some(Binding::Matrix(root)) = collection {
            Some(self.matrix_list(root, at)?)
        } else {
            None
        };
        let map_keys = if let Some(Binding::Map(m)) = collection {
            Some(m.keys)
        } else {
            None
        };
        let mut outer = self.env.clone();
        let commands = self.objects.command_count();
        let open = self.control(
            Repeat::Open {
                diagnostic: self.loop_diagnostic(at),
                when,
                len: 0,
                writes: false,
                map_keys,
            },
            at,
        )? as usize;
        let parent = self.request_loops.open;
        self.request_loops.open.get_or_insert(open);
        let counter = start.map(|seed| self.phi(seed, at)).transpose()?;
        let mut assigned = HashSet::new();
        writes(&repeat.body, &mut assigned);
        let mut carry = Vec::new();
        for name in &repeat.carried {
            if assigned.contains(name.as_str()) {
                let (seed, pool) = register(&outer[name], at)?;
                let phi = self.phi(seed, at)?;
                // Untyped NA carries a missing numeric value. Constrain the
                // loop register, never the shared NA literal or typed handles.
                if pool.is_none() && self.scalars.get(phi) == Scalar::Missing {
                    self.tag(phi, Scalar::Float);
                }
                self.env.insert(name.clone(), binding(phi, pool));
                carry.push((name, phi, pool));
            }
        }
        match &repeat.source {
            Source::Range { index, last, .. } => {
                let i = counter.unwrap();
                let end = self.loop_header(last, Scalar::Int, &flow)?;
                let le = self.binary_expr(BinaryOp::Le, i, end, at)?;
                let ge = self.binary_expr(BinaryOp::Ge, i, end, at)?;
                let valid = self.merge_reg(range.unwrap(), le, ge, at)?;
                self.control(Repeat::Check(valid), at)?;
                self.env.insert(index.clone(), Binding::Series(i));
            }
            Source::Each { index, item, .. } => {
                let (key, value) = self.runtime_each(
                    collection.unwrap(),
                    row,
                    counter.unwrap(),
                    index.is_some(),
                    at,
                )?;
                if let Some(name) = index {
                    self.env.insert(name.clone(), Binding::Series(key));
                }
                self.env.insert(item.clone(), value);
            }
            Source::While { test, .. } => {
                let valid = self.loop_header(test, Scalar::Bool, &flow)?;
                self.control(Repeat::Check(valid), at)?;
            }
        }
        self.lower_arm(&repeat.body, state, &mut flow)?;
        // Emit state stores before the back edge. Unlike an expanded
        // loop the same instructions will read those stores next pass.
        self.store_runtime_state(flow.slots.take().expect("runtime scope"))?;
        let mut copies = Vec::new();
        if let Some(i) = counter {
            let next = self.binary_expr(BinaryOp::Add, i, step.unwrap(), at)?;
            copies.push((i, next));
        }
        for (name, phi, pool) in carry {
            let value = if let Some(pool) = pool {
                self.record_id(&self.env[name], pool, at)?
            } else {
                let next = self.env[name].scalar(at)?;
                let kind = self.scalars.get(phi);
                if kind == Scalar::Float
                    && self.scalars.get(next) == Scalar::Bool
                    && self.mode != crate::formula::parser::LanguageMode::PineV6
                    && !self.declarations.contains_key(name)
                {
                    // Legacy untyped VAR literal seeds are numeric, including
                    // flags. Match an expanded loop's numeric feedback.
                    self.emit_math_unary(MathUnaryOp::Float, next, at)?
                } else {
                    self.checked_scalar(name, Some(kind), next, at)?
                }
            };
            copies.push((phi, value));
            outer.insert(name.clone(), binding(phi, pool));
        }
        for (target, value) in copies {
            self.control(Repeat::Next { target, value }, at)?;
        }
        self.env = outer;
        self.control(
            Repeat::End {
                again: flow.resume.map(|p| p.0),
                limit: if first_only { 1 } else { limit as u32 },
            },
            at,
        )?;
        let len = (self.ops.len() - open) as u16;
        self.request_loops.open = parent;
        let edits =
            self.ops.iter().enumerate().skip(open).any(|(i, op)| {
                !self.request_loops.moved(i) && matches!(op, IrOp::ListWrite { .. })
            });
        self.ops[open] = IrOp::Repeat(Repeat::Open {
            diagnostic: self.loop_diagnostic(at),
            when,
            len,
            writes: edits,
            map_keys,
        });
        if parent.is_none() {
            self.finish_drawing_region(commands, at);
        }
        for i in open..self.ops.len() {
            if self.request_loops.moved(i) {
                continue;
            }
            if let IrOp::ListWrite {
                list,
                change: crate::formula::parser::lists::Change::Allocate(_),
                ..
            } = self.ops[i]
            {
                self.mark_loop_records(list.root);
            }
        }
        validate(self, open, at)?;
        // A skipped loop has no yielded value. Missing booleans read false.
        if let Some(values) = &mut flow.result {
            for value in values {
                if let Binding::Series(r) = value {
                    if self.scalars.get(*r) == Scalar::Bool {
                        *r = self.emit_math_unary(MathUnaryOp::Bool, *r, at)?;
                    }
                }
            }
        }
        Ok(flow.result)
    }
}
