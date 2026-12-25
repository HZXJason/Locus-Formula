//! Compound assignment snapshots the target before lowering the RHS.
//! The ordinary binary operation, SSA rebinding and record store do the work.
use super::{
    BinaryOp, Binding, Compiler, Expr, FormulaError, Parser, Reg, Scalar, Span, TokenKind,
};

#[derive(Debug, Clone)]
pub(super) struct Compound {
    pub name: String,
    pub rhs: Expr,
    pub span: Span,
    op: BinaryOp,
}

impl Parser {
    pub(super) fn compound_statement(&mut self) -> Option<Result<Compound, FormulaError>> {
        let TokenKind::Ident(name) = &self.peek().kind else {
            return None;
        };
        let TokenKind::Compound(op) = self.peek_at(1).kind else {
            return None;
        };
        let name = name.to_ascii_uppercase();
        self.advance();
        let span = self.advance().span;
        self.skip_newlines();
        Some(self.parse_expr().map(|rhs| {
            self.note_write(&name);
            Compound {
                name,
                rhs,
                op,
                span,
            }
        }))
    }
}

impl Compiler<'_> {
    pub(super) fn compound_value(
        &mut self,
        lhs: Reg,
        op: BinaryOp,
        rhs: &Expr,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let ty = self.scalars.get(lhs);
        let right = self.scalar_expr(rhs)?;
        let other = self.scalars.get(right);
        let text = ty == Scalar::Text && op == BinaryOp::Add && other == Scalar::Text;
        let numeric = |kind| matches!(kind, Scalar::Int | Scalar::Float | Scalar::Missing);
        if !(text || (numeric(ty) && numeric(other))) {
            return Err(FormulaError::new(
                "Compound assignment expects numbers or STRING += STRING",
                span.line,
                span.col,
            ));
        }
        self.binary_expr(op, lhs, right, span)
    }

    pub(super) fn apply_compound(&mut self, update: &Compound) -> Result<(), FormulaError> {
        let span = update.span;
        let Some(lhs) = self.env.get(&update.name) else {
            return Err(FormulaError::new(
                format!(
                    "Compound assignment requires a declared variable '{}'",
                    update.name
                ),
                span.line,
                span.col,
            ));
        };
        let lhs = lhs.scalar(span)?;
        let value = self.compound_value(lhs, update.op, &update.rhs, span)?;
        self.assign_binding(update.name.clone(), Binding::Series(value), span)
    }
}
