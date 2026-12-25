//! SWITCH lowers to ordered predicates and guarded SSA values. A failed
//! match enables the following predicate. No operand is evaluated twice.
use super::{
    functions::ResultCounts, BinaryOp, Binding, Compiler, Expr, FormulaError, IrOp, Parser, Reg,
    Scalar, Span, TokenKind, UnaryOp,
};

use std::collections::{HashMap, HashSet};
mod arms;
use arms::Arm;

#[derive(Debug, Clone)]
pub(super) struct Switch {
    equality: BinaryOp,
    selector: Option<Expr>,
    arms: Vec<(Expr, Arm)>,
    fallback: Option<Arm>,
    pub(super) span: Span,
}

fn error(at: Span, text: impl Into<String>) -> FormulaError {
    FormulaError::new(text, at.line, at.col)
}

impl Compiler<'_> {
    pub(super) fn result_counts(&self, values: &[Expr]) -> Result<ResultCounts, FormulaError> {
        match values {
            [Expr::Tuple(items, _)] => Ok(ResultCounts::one(items.len())),
            [Expr::Call { name, args, span }] => {
                let key = name.to_ascii_uppercase();
                if let Some(method) = self.security_key(&key, args) {
                    let bound = super::requests::arguments(method, &args[1..], *span)?;
                    return self.result_counts(std::slice::from_ref(bound.expression));
                }
                if key.starts_with('.')
                    && super::ta::namespace(args)
                    && !self.env.contains_key("TA")
                {
                    return Ok(ResultCounts::one(super::ta::result_width(
                        &key,
                        args.len() - 1,
                    )));
                }
                if self.is_request_builtin(&key) {
                    self.check_signature(&key, args.len(), *span)?;
                    let bound = super::requests::arguments(&key, args, *span)?;
                    return self.result_counts(std::slice::from_ref(bound.expression));
                }
                Ok(self.call_result_counts(&key, args, *span))
            }
            [Expr::Switch(choice)] => choice.result_counts(self),
            [Expr::Loop(repeat)] => self.result_counts(repeat.values()),
            _ => Ok(ResultCounts::one(values.len())),
        }
    }
}

impl Switch {
    fn result_counts(&self, compiler: &Compiler<'_>) -> Result<ResultCounts, FormulaError> {
        let mut known: Option<ResultCounts> = None;
        for arm in self.arms.iter().map(|(_, v)| v).chain(self.fallback.iter()) {
            let next = compiler.result_counts(&arm.values)?;
            known = Some(match known {
                Some(previous) => previous.intersect(next).ok_or_else(|| {
                    error(
                        arm.values[0].span(),
                        "SWITCH arms must return the same number of values",
                    )
                })?,
                None => next,
            });
        }
        Ok(known.expect("at least one conditional arm"))
    }

    fn check_arity(&self, compiler: &Compiler<'_>, count: usize) -> Result<(), FormulaError> {
        self.result_counts(compiler)?
            .require("SWITCH", count, self.span)
    }

    pub(super) fn capture<'a>(
        &'a self,
        compiler: &mut Compiler<'_>,
        count: usize,
        names: &HashSet<String>,
        captures: &mut HashMap<String, Binding>,
        pending: &mut Vec<(&'a Expr, usize)>,
    ) -> Result<(), FormulaError> {
        self.check_arity(compiler, count)?;
        if let Some(other) = &self.fallback {
            other.capture(compiler, count, names, captures, pending)?;
        }
        for (test, arm) in self.arms.iter().rev() {
            arm.capture(compiler, count, names, captures, pending)?;
            pending.push((test, 1));
        }
        pending.extend(self.selector.iter().map(|s| (s, 1)));
        Ok(())
    }
}

impl Parser {
    pub(super) fn starts_switch(&self) -> bool {
        if !self.at_word("SWITCH") {
            return false;
        }
        // SWITCH is contextual. Retain variables and calls to older FN SWITCH.
        let followed_by_when = |offset: usize| {
            let mut i = offset;
            while self.peek_at(i).kind == TokenKind::Newline {
                i += 1;
            }
            matches!(&self.peek_at(i).kind,TokenKind::Ident(name) if name.eq_ignore_ascii_case("WHEN"))
        };
        match &self.peek_at(1).kind {
            TokenKind::Ident(name) => !matches!(
                name.to_ascii_uppercase().as_str(),
                "OR" | "AND"
                    | "ANDTHEN"
                    | "ORELSE"
                    | "THEN"
                    | "END"
                    | "ELSE"
                    | "DO"
                    | "TO"
                    | "DOWNTO"
            ),
            TokenKind::Number(..)
            | TokenKind::Str(_)
            | TokenKind::HexColor(_)
            | TokenKind::Bang => true,
            TokenKind::Newline => followed_by_when(1),
            TokenKind::LParen => {
                let mut depth = 0;
                for (i, t) in self.tokens[self.pos + 1..].iter().enumerate() {
                    match t.kind {
                        TokenKind::LParen => depth += 1,
                        TokenKind::RParen => {
                            depth -= 1;
                            if depth == 0 {
                                return followed_by_when(i + 2);
                            }
                        }
                        TokenKind::Eof | TokenKind::Semicolon => break,
                        _ => {}
                    }
                }
                false
            }
            _ => false,
        }
    }

    pub(super) fn parse_switch(&mut self) -> Result<Expr, FormulaError> {
        let span = self.advance().span;
        self.skip_newlines();
        let selector = if self.at_word("WHEN") {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.skip_newlines();
        if let Some(key) = &selector {
            self.comparison_operand(key)?;
        }
        let mut arms = Vec::new();
        while self.at_word("WHEN") {
            self.count_statement()?;
            self.advance();
            self.skip_newlines();
            let test = self.parse_expr()?;
            if selector.is_some() {
                self.comparison_operand(&test)?;
            }
            self.skip_newlines();
            self.word("THEN")?;
            let values = self.parse_result_arm()?;
            arms.push((test, values));
            self.skip_separators();
        }
        if arms.is_empty() {
            return Err(error(span, "SWITCH needs at least one WHEN arm"));
        }
        let fallback = if self.at_word("ELSE") {
            self.advance();
            let values = self.parse_result_arm()?;
            self.skip_separators();
            Some(values)
        } else {
            None
        };
        self.word("END")?;
        Ok(Expr::Switch(Box::new(Switch {
            selector,
            equality: self.comparison_op(BinaryOp::Eq),
            arms,
            fallback,
            span,
        })))
    }
}

impl Compiler<'_> {
    pub(super) fn unmatched(
        &mut self,
        value: &Binding,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        Ok(match value {
            Binding::Series(reg) => {
                let kind = self.scalars.get(*reg);
                let default = if kind == Scalar::Bool { 0. } else { f64::NAN };
                Binding::Series(self.typed_constant(default, kind, span)?)
            }
            Binding::Record { pool, .. } => Binding::Record {
                pool: *pool,
                id: self.emit_const(f64::NAN, span)?,
            },
            Binding::List(_) | Binding::Map(_) | Binding::Matrix(_) => {
                Binding::Series(self.emit_const(f64::NAN, span)?)
            }
            _ => return Err(error(span, "SWITCH fixed ARRAY results require ELSE")),
        })
    }

    pub(super) fn switch_values(
        &mut self,
        choice: &Switch,
        count: usize,
    ) -> Result<Vec<Binding>, FormulaError> {
        choice.check_arity(self, count)?;
        let span = choice.span;
        let selector = choice
            .selector
            .as_ref()
            .map(|s| self.scalar_expr(s))
            .transpose()?;
        let mut remaining = self.list_guard(span)?;
        let mut results = Vec::with_capacity(choice.arms.len());
        for (test, exprs) in &choice.arms {
            let at = test.span();
            let candidate = match remaining {
                Some(when) => self.with_clock(when, |c| c.scalar_expr(test))?,
                None => self.scalar_expr(test)?,
            };
            let hit = if let Some(key) = selector {
                self.binary_expr(choice.equality, key, candidate, at)?
            } else {
                self.test_operand(candidate, at)?
            };
            let miss = self.emit(
                IrOp::Unary {
                    op: UnaryOp::Not,
                    src: hit,
                },
                at,
            )?;
            let active = if let Some(prior) = remaining {
                remaining = Some(self.binary_expr(BinaryOp::And, prior, miss, at)?);
                self.binary_expr(BinaryOp::And, prior, hit, at)?
            } else {
                remaining = Some(miss);
                hit
            };
            results.push((active, exprs.lower(self, active, count)?));
        }
        let mut selected = if let Some(fallback) = &choice.fallback {
            fallback.lower(self, remaining.expect("at least one arm"), count)?
        } else {
            results[0]
                .1
                .iter()
                .map(|v| self.unmatched(v, span))
                .collect::<Result<_, _>>()?
        };
        for (active, values) in results.into_iter().rev() {
            for (yes, no) in values.iter().zip(&mut selected) {
                if let (Binding::Series(a), Binding::Series(b)) = (yes, &*no) {
                    if (self.scalars.get(*a) == Scalar::Bool)
                        != (self.scalars.get(*b) == Scalar::Bool)
                    {
                        return Err(error(span, "SWITCH cannot mix BOOL and non-BOOL results"));
                    }
                }
                *no = self.merge_binding(active, yes, no, span, "SWITCH")?;
            }
        }
        Ok(selected)
    }
}
