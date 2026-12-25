//! IF and SWITCH share a lazy, typed result path. Each arm can be a
//! single expression, a forwarded tuple, or a local block with RETURN.
use super::super::blocks::Local;
use super::{
    Binding, Compiler, Expr, FormulaError, HashMap, HashSet, Parser, Reg, Span, Switch, TokenKind,
};
use std::{cell::OnceCell, rc::Rc};

#[derive(Debug, Clone)]
pub(super) struct Arm {
    pub(super) values: Vec<Expr>,
    block: Option<Rc<Block>>,
}

#[derive(Debug)]
struct Block {
    span: Span,
    source: Vec<Local>,
    // Check unused helpers too. Preserve the resolution of statement calls
    // at declaration time, even if a later function shadows a command.
    checked: OnceCell<Vec<Local>>,
}

impl Parser {
    pub(in crate::formula::parser) fn starts_if_result(&self) -> bool {
        self.at_word("IF") && self.has_delimiter("THEN")
    }

    pub(in crate::formula::parser) fn parse_if_result(&mut self) -> Result<Expr, FormulaError> {
        let span = self.peek().span;
        let mut arms = Vec::new();
        loop {
            self.count_statement()?;
            self.advance(); // IF or ELSEIF
            self.skip_newlines();
            let test = self.parse_expr()?;
            self.skip_newlines();
            self.word("THEN")?;
            arms.push((test, self.parse_result_arm()?));
            self.skip_separators();
            if !self.at_word("ELSEIF") {
                break;
            }
        }
        let fallback = if self.at_word("ELSE") {
            self.advance();
            let other = self.parse_result_arm()?;
            self.skip_separators();
            Some(other)
        } else {
            None
        };
        self.word("END")?;
        Ok(Expr::Switch(Box::new(Switch {
            selector: None,
            equality: self.comparison_op(super::BinaryOp::Eq),
            arms,
            fallback,
            span,
        })))
    }

    pub(super) fn parse_result_arm(&mut self) -> Result<Arm, FormulaError> {
        self.skip_newlines();
        if self.at_word("BEGIN")
            && !matches!(
                self.peek_at(1).kind,
                TokenKind::LParen | TokenKind::Dot | TokenKind::Semicolon | TokenKind::Eof
            )
        {
            let span = self.advance().span;
            let (source, values) = self.parse_body(false)?;
            Ok(Arm {
                values,
                block: Some(Rc::new(Block {
                    span,
                    source,
                    checked: OnceCell::new(),
                })),
            })
        } else {
            Ok(Arm {
                values: self.parse_returns()?,
                block: None,
            })
        }
    }
}

impl Arm {
    pub(super) fn capture<'a>(
        &'a self,
        c: &mut Compiler<'_>,
        count: usize,
        names: &HashSet<String>,
        captures: &mut HashMap<String, Binding>,
        pending: &mut Vec<(&'a Expr, usize)>,
    ) -> Result<(), FormulaError> {
        let items = if self.values.len() == 1 { count } else { 1 };
        if let Some(block) = &self.block {
            let locals = block.resolve(c, names, captures)?;
            for value in &self.values {
                c.capture(value, &locals, captures, items)?;
            }
        } else {
            pending.extend(self.values.iter().rev().map(|expr| (expr, items)));
        }
        Ok(())
    }

    fn results(&self, c: &mut Compiler<'_>, count: usize) -> Result<Vec<Binding>, FormulaError> {
        if let [expr] = self.values.as_slice() {
            if count > 1 {
                return c.tuple_values(expr, count);
            }
        }
        self.values
            .iter()
            .map(|expr| c.transferable(expr))
            .collect()
    }

    pub(super) fn lower(
        &self,
        c: &mut Compiler<'_>,
        when: Reg,
        count: usize,
    ) -> Result<Vec<Binding>, FormulaError> {
        c.with_clock(when, |c| {
            let Some(block) = &self.block else {
                return self.results(c, count);
            };
            let before = c.env.clone();
            let fixed_base = c.lists.fixed_names.len();
            if block.checked.get().is_none() {
                block.resolve(c, &before.keys().cloned().collect(), &mut HashMap::new())?;
            }
            let body = block.checked.get().expect("checked result block");
            let parent = c
                .shared_calls
                .as_mut()
                .map(|calls| calls.enter(usize::MAX, block.span));
            let control = std::mem::replace(&mut c.global_control, true);
            let result = c.with_block_history(body, None, |c| {
                c.compile_result_locals(body, block.span)?;
                self.results(c, count)
            });
            c.lists.fixed_names.truncate(fixed_base);
            c.global_control = control;
            if let Some(parent) = parent {
                if result.is_ok() {
                    c.close_shared_history(None)?;
                }
                c.shared_calls
                    .as_mut()
                    .expect("shared expression")
                    .leave(parent);
            }
            let values = result?;
            let after = std::mem::replace(&mut c.env, before);
            // Only assignments to existing outer bindings escape. Field
            // writes, drawings and mutations are already guarded effects.
            let mut changed: Vec<_> = after
                .iter()
                .filter_map(|(name, value)| {
                    let old = c.env.get(name)?;
                    (old != value && !block.shadows(name)).then_some((name, value, old.clone()))
                })
                .collect();
            changed.sort_unstable_by_key(|(name, _, _)| *name);
            for (name, value, old) in changed {
                let merged = c.merge_binding(when, value, &old, block.span, name)?;
                if c.call_depth == 0 && !control {
                    c.objects.rebind(name, block.span)?;
                    c.output_key_by_var.remove(name);
                }
                c.env.insert(name.clone(), merged);
            }
            Ok(values)
        })
    }
}

impl Block {
    fn shadows(&self, key: &str) -> bool {
        self.source
            .iter()
            .any(|s| s.declaration().is_some_and(|(name, _)| name == key))
    }

    fn resolve(
        &self,
        c: &mut Compiler<'_>,
        names: &HashSet<String>,
        captures: &mut HashMap<String, Binding>,
    ) -> Result<HashSet<String>, FormulaError> {
        let mut body = self.source.clone();
        let mut locals = names.clone();
        c.check_locals(
            &mut body,
            &mut locals,
            &mut Vec::new(),
            captures,
            Some(names),
        )?;
        // The return expression still runs inside this scope.
        for s in &body {
            if let Some((name, _)) = s.declaration() {
                locals.insert(name.clone());
            }
        }
        let _ = self.checked.set(body);
        Ok(locals)
    }
}
