//! Bounded iteration lowers to ordinary SSA. A jump gates later segments,
//! including their calls and mutations, and never crosses a nested loop.
use super::super::{
    eval_const_number, objects::queries::Query, BinaryOp, MathUnaryOp, Scalar, UnaryOp,
};
use super::{
    error, Binding, Compiler, Expr, FormulaError, HashMap, HashSet, IrOp, Local, Parser, Reg, Span,
    StateSlot, TokenKind, MAX_EXPANSIONS, MAX_NESTING,
};

mod native;
mod persistent;
mod results;
pub(in super::super) use results::LoopExpr;
mod shared;
pub(in super::super) use shared::SharedCalls;

#[derive(Debug, Clone)]
pub(in super::super) struct Loop {
    source: Source,
    shared: bool,
    runtime: bool,
    body: Vec<Local>,
    private: Vec<String>,
    carried: Vec<String>,
    pub(super) span: Span,
}

#[derive(Debug, Clone)]
enum Source {
    Range {
        index: String,
        first: Expr,
        last: Expr,
        descending: bool,
        by: Option<Expr>,
        limit: Option<usize>,
    },
    While {
        test: Expr,
        limit: usize,
    },
    Each {
        index: Option<String>,
        item: String,
        collection: Expr,
        limit: Option<usize>,
    },
}

// Expression arms have their own scope but share one declaration's
// feedback across iterations. Keep a separate frame per unshared call.
pub(in super::super) struct ResultLoop {
    call_depth: usize,
    arms: std::collections::BTreeMap<(usize, usize), Vec<persistent::LoopSlot>>,
}

#[derive(Default)]
pub(super) struct Flow<'a> {
    // None means unconditional. A failed header and BREAK close the loop.
    // CONTINUE only closes the current iteration.
    pub(super) active: Option<(Reg, Span)>,
    resume: Option<(Reg, Span)>,
    carried: &'a [String],
    slots: Option<Vec<persistent::LoopSlot>>,
    locals: Vec<persistent::Bound>,
    pub(super) result_width: usize,
    result: Option<Vec<Binding>>,
    runtime: bool,
}

impl Parser {
    fn loop_limit(&mut self) -> Result<usize, FormulaError> {
        self.word("LIMIT")?;
        let expr = self.parse_expr()?;
        eval_const_number(&expr)
            .ok()
            .filter(|&v| v.fract() == 0. && (1.0..=MAX_EXPANSIONS as f64).contains(&v))
            .map(|v| v as usize)
            .ok_or_else(|| {
                error(
                    expr.span(),
                    format!("LIMIT requires a fixed integer from 1 to {MAX_EXPANSIONS}"),
                )
            })
    }

    pub(super) fn parse_loop(&mut self, depth: usize) -> Result<Local, FormulaError> {
        self.loop_body(depth, false).map(Box::new).map(Local::Loop)
    }

    fn loop_body(&mut self, depth: usize, result: bool) -> Result<Loop, FormulaError> {
        let shared = self.at_word("SHARED");
        let runtime = self.at_word("RUNTIME");
        if shared || runtime {
            self.advance();
        }
        let conditional = self.at_word("WHILE");
        let span = self.advance().span;
        if depth >= MAX_NESTING {
            return Err(error(span, "Loop nesting too deep"));
        }
        let source = if conditional {
            Source::While {
                test: self.parse_expr()?,
                limit: if runtime && !self.at_word("LIMIT") {
                    0
                } else {
                    self.loop_limit()?
                },
            }
        } else if self.peek().kind == TokenKind::LBracket {
            self.advance();
            let index = self.local_name()?;
            self.consume(TokenKind::Comma, "',' between index and item")?;
            let item = self.local_name()?;
            self.consume(TokenKind::RBracket, "']' after item")?;
            self.word("IN")?;
            Source::Each {
                index: Some(index),
                item,
                collection: self.parse_expr()?,
                limit: self
                    .at_word("LIMIT")
                    .then(|| self.loop_limit())
                    .transpose()?,
            }
        } else {
            let index = self.local_name()?;
            if self.at_word("IN") {
                self.advance();
                Source::Each {
                    index: None,
                    item: index,
                    collection: self.parse_expr()?,
                    limit: self
                        .at_word("LIMIT")
                        .then(|| self.loop_limit())
                        .transpose()?,
                }
            } else {
                self.consume(TokenKind::ColonEq, "':=' after loop index")?;
                let first = self.parse_expr()?;
                let descending = self.at_word("DOWNTO");
                self.word(if descending { "DOWNTO" } else { "TO" })?;
                let last = self.parse_expr()?;
                let by = if self.at_word("BY") {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                Source::Range {
                    index,
                    first,
                    last,
                    descending,
                    by,
                    limit: self
                        .at_word("LIMIT")
                        .then(|| self.loop_limit())
                        .transpose()?,
                }
            }
        };
        self.word("DO")?;
        let mut body = self.locals(depth + 1)?;
        if result {
            self.word("RETURN")?;
            self.count_statement()?;
            let values = self.parse_returns()?;
            body.push(Local::Tail { values, count: 0 });
            self.skip_separators();
        }
        self.word("END")?;
        if body.is_empty() {
            return Err(error(
                span,
                if conditional {
                    "Empty WHILE body"
                } else {
                    "Empty FOR body"
                },
            ));
        }
        Ok(Loop {
            source,
            shared,
            runtime,
            body,
            private: Vec::new(),
            carried: Vec::new(),
            span,
        })
    }
}

impl Compiler<'_> {
    pub(super) fn check_loop(
        &mut self,
        repeat: &mut Loop,
        names: &HashSet<String>,
        indices: &mut Vec<[Option<String>; 2]>,
        captures: &mut HashMap<String, Binding>,
    ) -> Result<(), FormulaError> {
        let variables = match &repeat.source {
            Source::While { test, .. } => {
                self.capture(test, names, captures, 1)?;
                [None, None]
            }
            Source::Range {
                index,
                first,
                last,
                by,
                ..
            } => {
                self.capture(first, names, captures, 1)?;
                self.capture(last, names, captures, 1)?;
                if let Some(step) = by {
                    self.capture(step, names, captures, 1)?;
                }
                [Some(index), None]
            }
            Source::Each {
                index,
                item,
                collection,
                ..
            } => {
                self.capture(collection, names, captures, 1)?;
                [index.as_ref(), Some(item)]
            }
        };
        let mut inner = names.clone();
        for variable in variables.into_iter().flatten() {
            if !inner.insert(variable.clone()) {
                return Err(error(
                    repeat.span,
                    "FOR index or item shadows an existing local",
                ));
            }
        }
        // WHILE has no index but introduces a scope for BREAK and CONTINUE.
        indices.push(variables.map(|v| v.cloned()));
        self.check_locals(&mut repeat.body, &mut inner, indices, captures, Some(names))?;
        indices.pop();
        repeat.private.extend(inner.difference(names).cloned());
        repeat.carried.extend(names.iter().cloned());
        repeat.carried.sort_unstable();
        Ok(())
    }

    pub(in super::super) fn compile_result_locals(
        &mut self,
        body: &[Local],
        span: Span,
    ) -> Result<(), FormulaError> {
        if self.shared_calls.is_some() {
            return self.compile_locals(body);
        }
        let Some(frame) = self
            .result_loops
            .last_mut()
            .filter(|f| f.call_depth == self.call_depth)
        else {
            return self.compile_locals(body);
        };
        let key = (span.line, span.col);
        let mut flow = Flow {
            slots: Some(frame.arms.remove(&key).unwrap_or_default()),
            ..Default::default()
        };
        self.lower_scope(body, &mut Vec::new(), &mut flow, false)?;
        self.result_loops
            .last_mut()
            .expect("result loop")
            .arms
            .insert(key, flow.slots.expect("result slots"));
        Ok(())
    }

    pub(super) fn lower_loop(
        &mut self,
        repeat: &Loop,
        state: &mut Vec<StateSlot>,
        parent: &mut Flow<'_>,
        first_only: bool,
        result_width: usize,
    ) -> Result<Option<Vec<Binding>>, FormulaError> {
        let span = repeat.span;
        if repeat.runtime {
            return self.runtime_loop(repeat, state, first_only, result_width);
        }
        let iterations = |n: usize| if first_only { n.min(1) } else { n };
        let outermost = !parent.in_loop();
        // Existing loops give each expansion its own call state. An explicit
        // SHARED loop also covers its header, nested calls and child loops.
        let start_shared = repeat.shared && self.shared_calls.is_none();
        if start_shared {
            self.shared_calls = Some(SharedCalls::new(&self.env));
        }
        let result_owner = self.shared_calls.is_none()
            && self
                .result_loops
                .last()
                .is_none_or(|f| f.call_depth != self.call_depth);
        if result_owner {
            self.result_loops.push(ResultLoop {
                call_depth: self.call_depth,
                arms: Default::default(),
            });
        }
        if let Some(calls) = &mut self.shared_calls {
            for name in &repeat.private {
                calls.shadow(name, None);
            }
        }
        let mut flow = Flow {
            slots: Some(parent.slots.take().unwrap_or_default()),
            carried: &repeat.carried,
            result_width,
            ..Flow::default()
        };
        // Preserve captures with the same spelling as iteration-local names.
        let saved: Vec<_> = repeat
            .private
            .iter()
            .map(|name| self.env.get(name).cloned())
            .collect();
        let mut run = |c: &mut Self, flow: &mut Flow<'_>| -> Result<(), FormulaError> {
            c.lower_arm(&repeat.body, state, flow)?;
            for (name, old) in repeat.private.iter().zip(&saved) {
                if let Some(binding) = old {
                    c.env.insert(name.clone(), binding.clone());
                } else {
                    c.env.remove(name);
                }
            }
            flow.active = flow.resume;
            Ok(())
        };
        match &repeat.source {
            Source::While { test, limit } => {
                for _ in 0..iterations(*limit) {
                    // A condition and an identity assignment can both reuse a
                    // register. Bound even nested loops producing no new ops.
                    if self.expansions >= MAX_EXPANSIONS {
                        return Err(error(span, "WHILE expansion limit exceeded"));
                    }
                    self.expansions += 1;
                    let predicate = self.loop_header(test, Scalar::Bool, &flow)?;
                    self.enter_iteration(&mut flow, predicate, span)?;
                    run(self, &mut flow)?;
                }
            }
            Source::Range {
                index,
                first,
                last,
                descending,
                by,
                limit: Some(limit),
            } => {
                // Evaluate start and step once. Direction follows the original
                // bounds, even if the body later moves the endpoint across them.
                let mut counter = self.loop_header(first, Scalar::Int, &flow)?;
                let mut end = self.loop_header(last, Scalar::Int, &flow)?;
                let step = if let Some(expr) = by {
                    let r = self.loop_header(expr, Scalar::Int, &flow)?;
                    if let Some(n) = self.const_value(r) {
                        if !n.is_finite() || n <= 0. {
                            return Err(error(expr.span(), "BY requires a positive integer"));
                        }
                    } else {
                        let zero = self.emit_const(0., span)?;
                        let positive = self.binary_expr(BinaryOp::Gt, r, zero, span)?;
                        flow.resume = Some((positive, span));
                    }
                    r
                } else {
                    self.emit_const(1., span)?
                };
                let up = if *descending {
                    self.emit_const(0., span)?
                } else {
                    self.binary_expr(BinaryOp::Le, counter, end, span)?
                };
                let zero = self.emit_const(0., span)?;
                let negative = self.binary_expr(BinaryOp::Sub, zero, step, span)?;
                let delta = self.merge_reg(up, step, negative, span)?;
                for i in 0..iterations(*limit) {
                    if i > 0 {
                        counter = self.binary_expr(BinaryOp::Add, counter, delta, span)?;
                        end = self.loop_header(last, Scalar::Int, &flow)?;
                    }
                    let open = match self.const_value(up) {
                        Some(v) => self.binary_expr(
                            if v > 0. { BinaryOp::Le } else { BinaryOp::Ge },
                            counter,
                            end,
                            span,
                        )?,
                        None => {
                            let le = self.binary_expr(BinaryOp::Le, counter, end, span)?;
                            let ge = self.binary_expr(BinaryOp::Ge, counter, end, span)?;
                            self.merge_reg(up, le, ge, span)?
                        }
                    };
                    self.enter_iteration(&mut flow, open, span)?;
                    self.env.insert(index.clone(), Binding::Series(counter));
                    run(self, &mut flow)?;
                }
            }
            Source::Range {
                index,
                first,
                last,
                descending,
                by,
                limit: None,
            } => {
                let start = i64::from(self.loop_index(first)?);
                let end = i64::from(self.loop_index(last)?);
                let stride = if let Some(expr) = by {
                    let n = self.loop_index(expr)?;
                    if n <= 0 {
                        return Err(error(expr.span(), "BY requires a positive integer"));
                    }
                    i64::from(n)
                } else {
                    1
                };
                let direction = if *descending { -1 } else { 1 };
                let distance = (end - start) * direction;
                let mut n = distance.div_euclid(stride) + 1;
                if first_only {
                    n = n.min(1);
                }
                if !(1..=MAX_EXPANSIONS as i64).contains(&n) {
                    return Err(error(
                        span,
                        format!("FOR expects 1 to {MAX_EXPANSIONS} iterations"),
                    ));
                }
                for offset in 0..n {
                    let i = start + offset * direction * stride;
                    let reg = self.emit_const(i as f64, span)?;
                    self.env.insert(index.clone(), Binding::Series(reg));
                    run(self, &mut flow)?;
                }
            }
            Source::Each {
                index,
                item,
                collection,
                limit,
            } => {
                let source = self.binding(collection)?;
                let mut row = None;
                let n = match &source {
                    Binding::Array(items) => items.len(),
                    Binding::List(root) => self.storage_capacity(*root),
                    Binding::Drawing(pool) => self.objects.pool_capacity(*pool),
                    Binding::Matrix(root) => {
                        row = Some(self.matrix_list(*root, span)?);
                        self.storage_capacity(*root)
                    }
                    Binding::Map(map) => {
                        if index.is_none() {
                            return Err(error(span, "Use FOR [key, value] IN with a MAP"));
                        }
                        self.storage_capacity(map.keys)
                    }
                    _ => {
                        return Err(error(
                            collection.span(),
                            "FOR IN requires an ARRAY or LIST or drawing collection",
                        ))
                    }
                };
                let n = iterations(limit.map_or(n, |max| n.min(max)));
                if n > MAX_EXPANSIONS {
                    return Err(error(
                        span,
                        "FOR IN capacity exceeds formula operation limit",
                    ));
                }
                for offset in 0..n {
                    // Charge at least one register per expansion, even when
                    // iterating constants with no declared index.
                    let i = self.emit_const(offset as f64, span)?;
                    let mut label = i;
                    let value = match &source {
                        Binding::Map(map) => {
                            let len = self.read_list(map.keys, None, span)?;
                            let present = self.binary_expr(BinaryOp::Lt, i, len, span)?;
                            flow.active =
                                Some((self.intersect_gate(flow.resume, present, span)?, span));
                            label = self.read_list(map.keys, Some(i), span)?;
                            self.map_item(*map, i, span)?
                        }
                        Binding::Matrix(root) => {
                            let (len, values) =
                                self.matrix_loop_row(*root, row.expect("matrix loop"), i, span)?;
                            let present = self.binary_expr(BinaryOp::Lt, i, len, span)?;
                            flow.active =
                                Some((self.intersect_gate(flow.resume, present, span)?, span));
                            values
                        }
                        Binding::Array(items) => Binding::Series(items[offset]),
                        Binding::Drawing(pool) => {
                            // Keys are exact integers. NA at this offset means no object.
                            let key = self.drawing_query(*pool, Query::Key(i), span)?;
                            let present = self.emit_math_unary(MathUnaryOp::Valid, key, span)?;
                            flow.active =
                                Some((self.intersect_gate(flow.resume, present, span)?, span));
                            Binding::Series(key)
                        }
                        Binding::List(root) => {
                            // Re-read size and item from the latest SSA version.
                            // The body can insert, edit, or remove elements.
                            let len = self.read_list(*root, None, span)?;
                            let present = self.binary_expr(BinaryOp::Lt, i, len, span)?;
                            flow.active =
                                Some((self.intersect_gate(flow.resume, present, span)?, span));
                            let id = self.read_list(*root, Some(i), span)?;
                            match self.list_pool(*root) {
                                Some(pool) => Binding::Record { pool, id },
                                None => Binding::Series(id),
                            }
                        }
                        _ => unreachable!("checked collection"),
                    };
                    if let Some(name) = index {
                        self.env.insert(name.clone(), Binding::Series(label));
                    }
                    self.env.insert(item.clone(), value);
                    run(self, &mut flow)?;
                }
            }
        }
        if outermost {
            self.store_loop_state(flow.slots.expect("outer loop"))?;
        } else {
            parent.slots = flow.slots;
        }
        if let Some(calls) = &mut self.shared_calls {
            calls.unshadow(repeat.private.len());
        }
        if result_owner {
            let frame = self.result_loops.pop().expect("result loop");
            for slots in frame.arms.into_values() {
                self.store_loop_state(slots)?;
            }
        }
        if start_shared {
            self.finish_shared_calls()?;
        }
        Ok(flow.result)
    }

    // Re-evaluating a guard can itself call helpers with state or drawings.
    // Stop sampling them once the previous test failed or BREAK was taken.
    fn loop_header(
        &mut self,
        expr: &Expr,
        expected: Scalar,
        flow: &Flow<'_>,
    ) -> Result<Reg, FormulaError> {
        let at = expr.span();
        let outer = self.list_guard(at)?;
        let guard = match outer {
            Some(r) => Some(self.intersect_gate(flow.resume, r, at)?),
            None => flow.resume.map(|p| p.0),
        };
        let r = match guard {
            Some(when) => self.with_clock(when, |c| c.scalar_expr(expr))?,
            None => self.scalar_expr(expr)?,
        };
        if expected == Scalar::Bool && self.mode == crate::formula::LanguageMode::PineV5 {
            return self.test_operand(r, at);
        }
        if self.scalars.get(r) != expected {
            return Err(error(
                at,
                format!("Loop header expects {}", expected.name()),
            ));
        }
        Ok(r)
    }

    fn enter_iteration(
        &mut self,
        flow: &mut Flow<'_>,
        test: Reg,
        span: Span,
    ) -> Result<(), FormulaError> {
        let open = self.intersect_gate(flow.resume, test, span)?;
        flow.resume = Some((open, span));
        flow.active = flow.resume;
        Ok(())
    }

    fn intersect_gate(
        &mut self,
        gate: Option<(Reg, Span)>,
        cond: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        match gate {
            Some((r, _)) if r != cond => self.binary_expr(BinaryOp::And, r, cond, span),
            _ => Ok(cond),
        }
    }

    pub(super) fn lower_jump(
        &mut self,
        flow: &mut Flow<'_>,
        stop: bool,
        span: Span,
    ) -> Result<(), FormulaError> {
        let pass = match self.list_guard(span)? {
            Some(src) => self.emit(
                IrOp::Unary {
                    op: UnaryOp::Not,
                    src,
                },
                span,
            )?,
            None => self.emit_const(0., span)?,
        };
        let active = self.intersect_gate(flow.active, pass, span)?;
        if stop {
            let next = if flow.active.map(|v| v.0) == flow.resume.map(|v| v.0) {
                active
            } else {
                self.intersect_gate(flow.resume, pass, span)?
            };
            flow.resume = Some((next, span));
        }
        flow.active = Some((active, span));
        Ok(())
    }

    pub(super) fn lower_block(
        &mut self,
        body: &[Local],
        state: &mut Vec<StateSlot>,
        flow: &mut Flow<'_>,
    ) -> Result<(), FormulaError> {
        // Preserve work before a jump. Only the following segment sees the
        // changed gate. A nested FOR creates a private Flow of its own.
        for segment in body.split_inclusive(|s| matches!(s, Local::If(_) | Local::Jump { .. })) {
            let Some((active, at)) = flow.active else {
                self.lower_segment(segment, state, flow)?;
                continue;
            };
            let before: Vec<_> = flow.names().map(|name| self.env[name].clone()).collect();
            let when = match self.list_guard(at)? {
                Some(outer) if outer != active => {
                    self.binary_expr(BinaryOp::And, outer, active, at)?
                }
                _ => active,
            };
            self.with_clock(when, |c| c.lower_segment(segment, state, flow))?;
            for (name, old) in flow.names().zip(before) {
                let new = self.env[name].clone();
                let value = self.merge_binding(active, &new, &old, at, name)?;
                self.env.insert(name.clone(), value);
            }
        }
        Ok(())
    }
}
