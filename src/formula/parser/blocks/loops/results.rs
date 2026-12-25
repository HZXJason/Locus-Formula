//! The return expression is the last statement of an iteration. Its
//! effects and its value share the gate left by BREAK and CONTINUE.
use super::{
    error, Binding, Compiler, Expr, Flow, FormulaError, HashMap, HashSet, Local, Loop, Parser,
    Span, TokenKind,
};
use std::{cell::OnceCell, rc::Rc};

#[derive(Debug)]
pub(in crate::formula::parser) struct LoopExpr {
    source: Loop,
    checked: OnceCell<Loop>,
}

impl Parser {
    pub(in crate::formula::parser) fn starts_loop_result(&self) -> bool {
        let next = &self.peek_at(1).kind;
        (self.at_word("FOR") && matches!(next, TokenKind::Ident(_) | TokenKind::LBracket))
            || (self.at_word("WHILE") && self.has_delimiter("LIMIT"))
            || ((self.at_word("SHARED") || self.at_word("RUNTIME"))
                && matches!(next,TokenKind::Ident(k) if k.eq_ignore_ascii_case("FOR")||k.eq_ignore_ascii_case("WHILE")))
    }

    pub(in crate::formula::parser) fn parse_loop_result(&mut self) -> Result<Expr, FormulaError> {
        let source = self.loop_body(0, true)?;
        Ok(Expr::Loop(Rc::new(LoopExpr {
            source,
            checked: OnceCell::new(),
        })))
    }
}

impl LoopExpr {
    pub(in crate::formula::parser) fn span(&self) -> Span {
        self.source.span
    }
    pub(in crate::formula::parser) fn values(&self) -> &[Expr] {
        let Some(Local::Tail { values, .. }) = self.source.body.last() else {
            unreachable!()
        };
        values
    }

    pub(in crate::formula::parser) fn check(
        &self,
        c: &mut Compiler<'_>,
        expected: usize,
        names: &HashSet<String>,
        captures: &mut HashMap<String, Binding>,
    ) -> Result<(), FormulaError> {
        c.result_counts(self.values())?
            .require("Loop", expected, self.span())?;
        let mut repeat = self.source.clone();
        let Some(Local::Tail { count, .. }) = repeat.body.last_mut() else {
            unreachable!()
        };
        *count = expected;
        c.check_loop(&mut repeat, names, &mut Vec::new(), captures)?;
        let _ = self.checked.set(repeat);
        Ok(())
    }

    pub(in crate::formula::parser) fn lower(
        &self,
        c: &mut Compiler<'_>,
        expected: usize,
    ) -> Result<Vec<Binding>, FormulaError> {
        self.evaluate(c, expected, false)
    }

    fn evaluate(
        &self,
        c: &mut Compiler<'_>,
        expected: usize,
        first_only: bool,
    ) -> Result<Vec<Binding>, FormulaError> {
        if self.checked.get().is_none() {
            self.check(
                c,
                expected,
                &c.env.keys().cloned().collect(),
                &mut HashMap::new(),
            )?;
        }
        let repeat = self.checked.get().expect("checked result loop");
        // The checked syntax may be shared by differently typed calls of
        // one FN. Bind the result width to this expansion's Flow only.
        c.result_counts(self.values())?
            .require("Loop", expected, self.span())?;

        let span = self.span();
        let key = (span.line, span.col);
        let mut flow = Flow::default();
        let parent = if let Some(calls) = &mut c.shared_calls {
            let parent = calls.enter(usize::MAX - 1, span);
            flow.slots = Some(calls.take_slots());
            Some(parent)
        } else {
            if let Some(frame) = c
                .result_loops
                .last_mut()
                .filter(|f| f.call_depth == c.call_depth)
            {
                flow.slots = Some(frame.arms.remove(&key).unwrap_or_default());
            }
            None
        };
        let previous = std::mem::replace(&mut c.global_control, true);
        let outer = (!previous && c.call_depth == 0).then(|| c.env.clone());
        let result = c.lower_loop(repeat, &mut Vec::new(), &mut flow, first_only, expected);
        c.global_control = previous;
        if let Some(parent) = parent {
            if result.is_ok() {
                c.close_shared_history(None)?;
            }
            let calls = c.shared_calls.as_mut().expect("outer loop");
            calls.put_slots(flow.slots.expect("loop slots"));
            calls.leave(parent);
        } else if let Some(slots) = flow.slots {
            c.result_loops
                .last_mut()
                .expect("iteration scope")
                .arms
                .insert(key, slots);
        }
        let values =
            result?.ok_or_else(|| error(span, "A loop expression needs a reachable RETURN"))?;
        if let Some(outer) = outer {
            c.refresh_chart_bindings(&outer, span)?;
        }
        Ok(values)
    }
}

impl Compiler<'_> {
    // A direct VAR/VARIP loop initializer terminates after its first
    // iteration. A function returning a loop still evaluates it normally.
    pub(in crate::formula::parser::blocks) fn typed_seed(
        &mut self,
        name: &str,
        seed: &Expr,
        declared: Option<crate::formula::parser::Scalar>,
    ) -> Result<Binding, FormulaError> {
        let value = if let Expr::Loop(result) = seed {
            result.evaluate(self, 1, true)?.remove(0)
        } else {
            self.binding(seed)?
        };
        if let Some(kind) = declared {
            let reg = value.scalar(seed.span())?;
            self.typed_scalar(name, kind, reg, seed.span())
                .map(Binding::Series)
        } else {
            Ok(value)
        }
    }

    pub(in crate::formula::parser::blocks) fn loop_tail(
        &mut self,
        values: &[Expr],
        count: usize,
        flow: &mut Flow<'_>,
    ) -> Result<(), FormulaError> {
        let span = values[0].span();
        let next = if values.len() == 1 && count > 1 {
            self.tuple_values(&values[0], count)?
        } else {
            values
                .iter()
                .map(|expr| self.transferable(expr))
                .collect::<Result<Vec<_>, _>>()?
        };
        Compiler::check_results("Loop", next.len(), count, span)?;
        if flow.runtime {
            flow.result = Some(self.runtime_result(next, span)?);
            return Ok(());
        }
        flow.result = Some(if let Some(gate) = self.list_guard(span)? {
            let mut held = match flow.result.take() {
                Some(previous) => previous,
                None => next
                    .iter()
                    .map(|b| self.unmatched(b, span))
                    .collect::<Result<Vec<_>, _>>()?,
            };
            for (value, prior) in next.iter().zip(&mut held) {
                *prior = self.merge_binding(gate, value, prior, span, "Loop RETURN")?;
            }
            held
        } else {
            next
        });
        Ok(())
    }
}
