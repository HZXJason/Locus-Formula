//! Source-level comparison semantics are fixed when an expression is
//! parsed. A function keeps its own operations across calls and imports.
//! Internal comparisons (queue bounds, clocks and storage) stay exact.
use super::{BinaryOp, Expr, FormulaError, Parser, TokenKind};
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Relation {
    Equal,
    Different,
    Less,
    AtMost,
    Greater,
    AtLeast,
}

fn units(x: f64) -> i64 {
    x.trunc() as i64 * 1_000_000_000 + x.fract().mul_add(1e9, 0.5).floor() as i64
}

// Used only for choosing an extremum. The original sample is returned to the
// caller. Below 2^23 the integer nanounits fit exactly in a double and
// conversion back cannot merge adjacent keys. Above it keep the original.
pub(super) fn order_key(x: f64) -> f64 {
    if x.abs() < 8_388_608.0 {
        units(x) as f64 / 1e9
    } else {
        x
    }
}

impl Relation {
    pub(super) fn evaluate(self, a: f64, b: f64) -> f64 {
        if !a.is_finite() || !b.is_finite() {
            return 0.;
        }
        let order = if a == b {
            Ordering::Equal
        } else if (a - b).abs() > 1.0e-9 || a.abs().max(b.abs()) >= 8_388_608.0 {
            // At 2^23 the spacing of adjacent binary64 values already
            // exceeds a nanounit. Scaling a large value could lose bits.
            if a < b {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        } else {
            // Compare the two rounded operands, not their distance. Split
            // before scaling to retain the low bits near a large integer.
            units(a).cmp(&units(b))
        };
        let hit = match self {
            Self::Equal => order.is_eq(),
            Self::Different => order.is_ne(),
            Self::Less => order.is_lt(),
            Self::AtMost => order.is_le(),
            Self::Greater => order.is_gt(),
            Self::AtLeast => order.is_ge(),
        };
        f64::from(u8::from(hit))
    }
}

impl Parser {
    pub(super) fn comparison_directive(&mut self) -> Result<bool, FormulaError> {
        // The pair of words is unambiguous. A name, function call or
        // assignment spelled COMPARISONS remains valid legacy syntax.
        if !self.at_word("COMPARISONS") || !matches!(self.peek_at(1).kind, TokenKind::Ident(_)) {
            return Ok(false);
        }
        self.advance();
        if self.mode != super::LanguageMode::Legacy && !self.at_word("PINE_V6") {
            let at = self.peek().span;
            return Err(FormulaError::new(
                "COMPARISONS LEGACY conflicts with MODE PINE_V5 or PINE_V6",
                at.line,
                at.col,
            ));
        }
        self.pine_comparisons = if self.at_word("PINE_V6") {
            true
        } else if self.at_word("LEGACY") {
            false
        } else {
            let at = self.peek().span;
            return Err(FormulaError::new(
                "COMPARISONS expects PINE_V6 or LEGACY",
                at.line,
                at.col,
            ));
        };
        self.advance();
        Ok(true)
    }

    pub(super) fn comparison_operand(&self, expr: &Expr) -> Result<(), FormulaError> {
        if self.pine_comparisons && matches!(expr,Expr::Ident(s,_) if s.eq_ignore_ascii_case("NA"))
        {
            let at = expr.span();
            return Err(FormulaError::new(
                "Use ISNULL(value) to check for NA",
                at.line,
                at.col,
            ));
        }
        Ok(())
    }

    pub(super) fn comparison_op(&self, op: BinaryOp) -> BinaryOp {
        if !self.pine_comparisons {
            return op;
        }
        self.mode.rounded_comparison(op)
    }
}

impl super::LanguageMode {
    pub(super) fn rounded_comparison(self, op: BinaryOp) -> BinaryOp {
        let relation = match op {
            BinaryOp::Eq => Relation::Equal,
            BinaryOp::Ne => Relation::Different,
            BinaryOp::Lt => Relation::Less,
            BinaryOp::Le => Relation::AtMost,
            BinaryOp::Gt => Relation::Greater,
            BinaryOp::Ge => Relation::AtLeast,
            _ => unreachable!("comparison operator"),
        };
        if self == super::LanguageMode::PineV5 {
            BinaryOp::Compare5(relation)
        } else {
            BinaryOp::Compare9(relation)
        }
    }
}
