//! Optional type annotations for scalar bindings. Old assignments retain
//! their inference rules. Only annotated names carry a write constraint.
use super::{
    blocks::Local, Binding, Compiler, Expr, FormulaError, MathUnaryOp, Parser, Qualifier, Reg,
    Scalar, Span, TokenKind,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct Rule {
    kind: Scalar,
    qualifier: Option<Qualifier>,
}

#[derive(Clone, Debug)]
pub(super) struct Declaration {
    pub(super) name: String,
    pub(super) value: Expr,
    pub(super) span: Span,
    rule: Rule,
}

impl Parser {
    fn scalar_at(&self, i: usize) -> Option<Scalar> {
        let TokenKind::Ident(name) = &self.peek_at(i).kind else {
            return None;
        };
        Scalar::from_name(&name.to_ascii_uppercase()).or_else(|| self.implicit.scalar(name))
    }

    // Only recognize a declaration when followed by a binding. Identifiers
    // named INT, CONST or SERIES and calls such as INT(C) keep working.
    pub(super) fn starts_typed_binding(&self) -> bool {
        let i =
            usize::from(self.at_word("CONST") || self.at_word("SERIES") || self.at_word("SIMPLE"));
        self.scalar_at(i).is_some()
            && matches!(self.peek_at(i + 1).kind, TokenKind::Ident(_))
            && self.peek_at(i + 2).kind == TokenKind::ColonEq
    }

    pub(super) fn take_type(&mut self) -> Option<Scalar> {
        if !matches!(self.peek_at(1).kind, TokenKind::Ident(_)) {
            return None;
        }
        let kind = self.scalar_at(0)?;
        self.advance();
        Some(kind)
    }

    pub(super) fn parse_typed_binding(&mut self) -> Result<Box<Declaration>, FormulaError> {
        let span = self.peek().span;
        let qualifier = if self.at_word("CONST") {
            Some(Qualifier::Const)
        } else if self.at_word("SIMPLE") {
            Some(Qualifier::Simple)
        } else if self.at_word("SERIES") {
            Some(Qualifier::Series)
        } else {
            None
        };
        if qualifier.is_some() {
            self.advance();
        }
        let kind = self.take_type().expect("checked declaration");
        let name = self.local_name()?;
        self.advance(); // :=
        self.skip_newlines();
        let value = self.parse_expr()?;
        self.note_write(&name);
        Ok(Box::new(Declaration {
            name,
            value,
            span,
            rule: Rule { kind, qualifier },
        }))
    }
}

impl Local {
    pub(super) fn declaration(&self) -> Option<(&String, Span)> {
        match self {
            Local::Persistent { name, span, .. } => Some((name, *span)),
            Local::Typed(decl) => Some((&decl.name, decl.span)),
            _ => None,
        }
    }
}

impl Compiler<'_> {
    // Shared with function argument binding. Do not retag the original
    // register when an INT is promoted or an untyped NA becomes a symbol.
    pub(super) fn typed_scalar(
        &mut self,
        name: &str,
        kind: Scalar,
        r: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let actual = self.scalars.get(r);
        let value = match (kind, actual) {
            (Scalar::Float, Scalar::Int | Scalar::Missing) => {
                self.emit_math_unary(MathUnaryOp::Float, r, span)?
            }
            (kind, Scalar::Missing) if kind.symbol() => {
                self.typed_constant(f64::NAN, kind, span)?
            }
            _ => self.checked_scalar(name, Some(kind), r, span)?,
        };
        self.qualify_value(value, self.scalars.qualifier(r), span)
    }

    pub(super) fn declare_scalar(
        &mut self,
        decl: &Declaration,
        global: bool,
    ) -> Result<(), FormulaError> {
        let name = &decl.name;
        let span = decl.span;
        if global {
            self.objects.rebind(name, span)?;
            if self.env.contains_key(name) {
                return Err(FormulaError::new(
                    format!("Duplicate declaration '{name}'"),
                    span.line,
                    span.col,
                ));
            }
        }
        let value = self.scalar_expr(&decl.value)?;
        let reg = self.declared_value(name, decl.rule, value, span, false)?;
        self.declarations.insert(name.clone(), decl.rule);
        self.env.insert(name.clone(), Binding::Series(reg));
        Ok(())
    }

    fn declared_value(
        &mut self,
        name: &str,
        rule: Rule,
        r: Reg,
        span: Span,
        update: bool,
    ) -> Result<Reg, FormulaError> {
        if update && rule.qualifier == Some(Qualifier::Const) {
            return Err(FormulaError::new(
                format!("Cannot reassign CONST '{name}'"),
                span.line,
                span.col,
            ));
        }
        let reg = self.typed_scalar(name, rule.kind, r, span)?;
        let Some(q) = rule.qualifier else {
            return Ok(reg);
        };
        let guarded = update
            && self
                .branch_path
                .iter()
                .any(|&(cond, _)| self.scalars.qualifier(cond) > q);
        if self.scalars.qualifier(reg) > q || guarded {
            return Err(FormulaError::new(
                format!("'{name}' expects {} {}", q.name(), rule.kind.name()),
                span.line,
                span.col,
            ));
        }
        self.qualify_value(reg, q, span)
    }

    pub(super) fn constrain_assignment(
        &mut self,
        name: &str,
        value: Binding,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let Some(&rule) = self.declarations.get(name) else {
            return Ok(value);
        };
        self.declared_value(name, rule, value.scalar(span)?, span, true)
            .map(Binding::Series)
    }

    pub(super) fn persistent_type(&mut self, name: &str, kind: Option<Scalar>) {
        if let Some(kind) = kind {
            self.declarations.insert(
                name.to_owned(),
                Rule {
                    kind,
                    qualifier: Some(Qualifier::Series),
                },
            );
        } else {
            self.declarations.remove(name);
        }
    }
}
