//! Compile-time scalar types. Text and color literals use per-program
//! dictionaries. Their internal indices can flow through a register, field or
//! conditional, but cannot be plotted as numbers or used in arithmetic.
use super::{
    BarField, BinaryOp, Compiler, Expr, FormulaError, IrOp, MathUnaryOp, Reg, Span, UnaryOp,
};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scalar {
    Int,
    Float,
    Bool,
    Text,
    Color,
    Enum(u16),
    // Keep the possible owners, never a numeric key.
    Handle(super::objects::Owners),
    Missing,
}

impl Scalar {
    pub(super) fn handle(pool: usize) -> Self {
        Self::Handle(super::objects::Owners::one(pool))
    }

    fn includes(self, actual: Self) -> bool {
        matches!((self, actual), (Self::Handle(a), Self::Handle(b)) if a.accepts(b))
    }

    pub(super) fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "INT" => Self::Int,
            "FLOAT" => Self::Float,
            "BOOL" => Self::Bool,
            "STRING" => Self::Text,
            "COLOR" => Self::Color,
            _ => return None,
        })
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Int => "INT",
            Self::Float => "FLOAT",
            Self::Bool => "BOOL",
            Self::Text => "STRING",
            Self::Color => "COLOR",
            Self::Enum(_) => "ENUM",
            Self::Handle(_) => "DRAWING ID",
            Self::Missing => "NA",
        }
    }

    pub(super) fn symbol(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Color | Self::Enum(_) | Self::Handle(_)
        )
    }

    fn literal(x: f64) -> Self {
        if x.is_nan() {
            Self::Missing
        } else if x.fract() == 0. && x.abs() <= MAX_EXACT_INT {
            Self::Int
        } else {
            Self::Float
        }
    }

    fn binary(self, op: BinaryOp, rhs: Self) -> Self {
        use BinaryOp::*;
        match op {
            Eq | Ne | ExactEq | SymbolEq | SymbolNe | Compare9(_) | Compare5(_) | Lt | Le | Gt
            | Ge | And | Or | AndThen | OrElse => Self::Bool,
            Add | Sub | Mul | Mod | FloorMod if self == Self::Int && rhs == Self::Int => Self::Int,
            _ => Self::Float,
        }
    }

    fn common(self, rhs: Self) -> Self {
        if self == rhs || rhs == Self::Missing {
            self
        } else if self == Self::Missing {
            rhs
        } else if let (Self::Handle(a), Self::Handle(b)) = (self, rhs) {
            Self::Handle(a.union(b))
        } else {
            Self::Float
        }
    }
}

pub(super) const MAX_EXACT_INT: f64 = 9_007_199_254_740_991.;

// A constant-folded INPUT still depends on a setting. Keep its qualifier
// separate from both the scalar type and the optimized register value.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Qualifier {
    Const,
    Input,
    Simple,
    Series,
}

impl Qualifier {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Const => "CONST",
            Self::Input => "INPUT",
            Self::Simple => "SIMPLE",
            Self::Series => "SERIES",
        }
    }
}

#[derive(Default)]
pub(super) struct Scalars {
    kinds: Vec<Scalar>,
    qualifiers: Vec<Qualifier>,
    strings: HashMap<String, usize>,
    pub(super) text_bytes: usize,
    pub(super) colors: Vec<String>,
}

impl Scalars {
    pub(super) fn has_text(&self, value: &str) -> bool {
        self.strings.contains_key(value)
    }
    pub(super) fn text_count(&self) -> usize {
        self.strings.len()
    }
    pub(super) fn intern_text(&mut self, text: &str) -> usize {
        let next = self.strings.len();
        *self.strings.entry(text.to_owned()).or_insert_with(|| {
            self.text_bytes += text.len();
            next
        })
    }
    pub(super) fn literal_text(&self, id: f64) -> Option<&str> {
        self.strings
            .iter()
            .find_map(|(value, &index)| (index as f64 == id).then_some(value.as_str()))
    }

    pub(super) fn texts(&self) -> Vec<String> {
        let mut values = vec![String::new(); self.strings.len()];
        for (text, &index) in &self.strings {
            values[index] = text.clone();
        }
        values
    }

    pub(super) fn palette(&self) -> Vec<String> {
        std::iter::once("#00000000".to_owned())
            .chain(self.colors.iter().cloned())
            .collect()
    }

    pub(super) fn get(&self, r: Reg) -> Scalar {
        self.kinds[r as usize]
    }

    pub(super) fn reorder(&mut self, order: &[usize]) {
        self.kinds = order.iter().map(|&i| self.kinds[i]).collect();
        self.qualifiers = order.iter().map(|&i| self.qualifiers[i]).collect();
    }

    // Types disappear after validation. Attach them before any register CSE,
    // since the same bit pattern can have several different meanings.
    pub(super) fn register(&mut self, op: IrOp) {
        self.qualifiers.push(self.qualifier_for(op));
        self.kinds.push(self.infer(op));
    }

    pub(super) fn qualifier(&self, reg: Reg) -> Qualifier {
        if matches!(self.get(reg), Scalar::Handle(_)) {
            return Qualifier::Series;
        }
        self.qualifiers[reg as usize]
    }

    pub(super) fn qualify(&mut self, reg: Reg, q: Qualifier) {
        debug_assert_eq!(reg as usize + 1, self.qualifiers.len());
        self.qualifiers[reg as usize] = q;
    }

    pub(super) fn qualifier_for(&self, op: IrOp) -> Qualifier {
        use IrOp::*;
        match op {
            Const(_) => Qualifier::Const,
            Bar(super::BarField::Property(_)) => Qualifier::Simple,
            Color(op) => op.qualifier(self),
            Text { mut op, src, arg } => {
                let mut q = self
                    .qualifier(src)
                    .max(arg.map_or(Qualifier::Const, |r| self.qualifier(r)));
                op.extra_inputs(|r| q = q.max(self.qualifier(*r)));
                q
            }
            Unary { src, .. } | MathUnary { src, .. } => self.qualifier(src),
            Binary { lhs, rhs, .. }
            | Max { lhs, rhs }
            | Min { lhs, rhs }
            | Nz {
                src: lhs,
                fallback: rhs,
            } => self.qualifier(lhs).max(self.qualifier(rhs)),
            If {
                cond: x,
                then_r: a,
                else_r: b,
            }
            | Between { x, a, b }
            | Clamp { x, lo: a, hi: b }
            | Select {
                index: x,
                selected: a,
                fallback: b,
                ..
            } => self
                .qualifier(x)
                .max(self.qualifier(a))
                .max(self.qualifier(b)),
            _ => Qualifier::Series,
        }
    }

    pub(super) fn infer(&self, op: IrOp) -> Scalar {
        use IrOp::*;
        use Scalar::*;
        match op {
            Const(x) => Scalar::literal(x.value()),
            Bar(BarField::Property(prop)) => prop.kind(),
            Bar(BarField::Session(field)) => field.kind(),
            IrOp::Text { op, .. } => op.kind(),
            IrOp::Color(op) => op.kind(),
            Calendar(_)
            | Bar(
                BarField::Display(..)
                | BarField::Time
                | BarField::BarIndex
                | BarField::Boundary(_)
                | BarField::ObservedTime(_),
            )
            | ListRead { index: None, .. }
            | ListFind { .. }
            | Count { .. }
            | BarsSince { .. }
            | BarsLast { .. }
            | Rolling {
                kind: super::rolling::Kind::HighBars | super::rolling::Kind::LowBars,
                ..
            }
            | PineExtreme { offset: true, .. }
            | HhvBars { .. }
            | LlvBars { .. } => Int,
            Unary {
                op: UnaryOp::Not, ..
            }
            | Bar(BarField::State(_))
            | CrossUp { .. }
            | CrossDown { .. }
            | Exist { .. }
            | Every { .. }
            | Between { .. }
            | MathUnary {
                op:
                    MathUnaryOp::IsNan
                    | MathUnaryOp::Valid
                    | MathUnaryOp::Bool
                    | MathUnaryOp::NullableBool,
                ..
            } => Bool,
            MathUnary {
                op:
                    MathUnaryOp::Int
                    | MathUnaryOp::PositiveInt
                    | MathUnaryOp::Floor
                    | MathUnaryOp::Round
                    | MathUnaryOp::TickIndex
                    | MathUnaryOp::Ceil
                    | MathUnaryOp::Sign,
                ..
            } => Int,
            MathUnary {
                op: MathUnaryOp::Abs,
                src,
            }
            | Unary {
                op: UnaryOp::Neg,
                src,
            } if self.get(src) == Int => Int,
            Binary { op, lhs, rhs } => self.get(lhs).binary(op, self.get(rhs)),
            History { src, .. }
            | Ref { src, .. }
            | ValueWhen { src, .. }
            | Sample { src, .. }
            | Hold { src, .. } => self.get(src),
            If {
                then_r: a,
                else_r: b,
                ..
            }
            | Nz {
                src: a,
                fallback: b,
            }
            | Select {
                selected: a,
                fallback: b,
                ..
            }
            | Min { lhs: a, rhs: b }
            | Max { lhs: a, rhs: b } => self.get(a).common(self.get(b)),
            _ => Float,
        }
    }
}

impl Compiler<'_> {
    /// Only tag a newly emitted register. Re-tagging a reference to an
    /// existing binding would silently change all its other consumers.
    pub(super) fn tag(&mut self, reg: Reg, kind: Scalar) -> Reg {
        debug_assert_eq!(reg as usize + 1, self.ops.len());
        self.scalars.kinds[reg as usize] = kind;
        reg
    }

    pub(super) fn typed_constant(
        &mut self,
        value: f64,
        kind: Scalar,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let reg = self.emit_const(value, span)?;
        Ok(self.tag(reg, kind))
    }

    pub(super) fn folded(&mut self, value: f64, op: IrOp, span: Span) -> Result<Reg, FormulaError> {
        let r = self.typed_constant(value, self.scalars.infer(op), span)?;
        self.scalars.qualify(r, self.scalars.qualifier_for(op));
        Ok(r)
    }

    // Never change the metadata of an argument in its caller's scope.
    pub(super) fn qualify_value(
        &mut self,
        src: Reg,
        q: Qualifier,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        if self.scalars.qualifier(src) >= q {
            return Ok(src);
        }
        let r = match self.const_value(src) {
            Some(v) => self.typed_constant(v, self.scalars.get(src), span)?,
            None => {
                let r = self.emit(
                    IrOp::MathUnary {
                        op: MathUnaryOp::Float,
                        src,
                    },
                    span,
                )?;
                self.tag(r, self.scalars.get(src))
            }
        };
        self.scalars.qualify(r, q);
        Ok(r)
    }

    pub(super) fn string_literal(&mut self, text: &str, span: Span) -> Result<Reg, FormulaError> {
        let index = self.scalars.intern_text(text);
        self.typed_constant(index as f64, Scalar::Text, span)
    }

    pub(super) fn color_literal(&mut self, color: &str, span: Span) -> Result<Reg, FormulaError> {
        let mut color = color.to_ascii_lowercase();
        if color.len() == 4 {
            color = std::iter::once('#')
                .chain(color[1..].chars().flat_map(|c| [c, c]))
                .collect();
        }
        if color.len() == 9 && color.ends_with("ff") {
            color.truncate(7);
        }
        let palette = &mut self.scalars.colors;
        let index = palette.iter().position(|s| *s == color).unwrap_or_else(|| {
            palette.push(color);
            palette.len() - 1
        });
        // Index zero is reserved for a transparent (missing) value.
        self.typed_constant((index + 1) as f64, Scalar::Color, span)
    }

    pub(super) fn checked_scalar(
        &mut self,
        name: &str,
        kind: Option<Scalar>,
        value: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let Some(kind) = kind else {
            return self.numeric(value, span);
        };
        let actual = self.scalars.get(value);
        if actual != kind && kind.includes(actual) {
            // Keep the declared owner set across assignments and feedback.
            let copy = self.emit(
                IrOp::Nz {
                    src: value,
                    fallback: value,
                },
                span,
            )?;
            return Ok(self.tag(copy, kind));
        }
        let compatible = actual == kind
            || (kind == Scalar::Bool
                && self.mode == super::LanguageMode::PineV5
                && matches!(actual, Scalar::Int | Scalar::Float | Scalar::Missing))
            || (kind == Scalar::Float && actual == Scalar::Int)
            || (actual == Scalar::Missing && kind != Scalar::Bool);
        if !compatible {
            return Err(FormulaError::new(
                format!(
                    "'{name}' expects {}, got {}",
                    self.scalar_name(kind),
                    self.scalar_name(actual)
                ),
                span.line,
                span.col,
            ));
        }
        match kind {
            // Missing history in v6 boolean fields reads false. Enforce the
            // exact integer range even for dynamically computed operations.
            Scalar::Bool => self.emit_math_unary(MathUnaryOp::Bool, value, span),
            Scalar::Int => self.emit_math_unary(MathUnaryOp::Int, value, span),
            _ => Ok(value),
        }
    }

    pub(super) fn cast(
        &mut self,
        target: Scalar,
        expr: &Expr,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let reg = self.scalar_expr(expr)?;
        let actual = self.scalars.get(reg);
        if let (Scalar::Text, Scalar::Enum(id)) = (target, actual) {
            return self.enum_title(id, reg, span);
        }
        if target.symbol() {
            return match actual {
                Scalar::Missing => self.typed_constant(f64::NAN, target, span),
                kind if kind == target => Ok(reg),
                kind if target.includes(kind) => {
                    self.checked_scalar("Drawing reference", Some(target), reg, span)
                }
                _ => Err(FormulaError::new(
                    format!(
                        "{} expects NA or a {} value",
                        self.scalar_name(target),
                        self.scalar_name(target)
                    ),
                    span.line,
                    span.col,
                )),
            };
        }
        self.numeric(reg, expr.span())?;
        let op = match target {
            Scalar::Int => MathUnaryOp::Int,
            Scalar::Bool => MathUnaryOp::Bool,
            Scalar::Float => MathUnaryOp::Float,
            _ => unreachable!("numeric type"),
        };
        self.emit_math_unary(op, reg, span)
    }

    pub(super) fn scalar_expr(&mut self, expr: &Expr) -> Result<Reg, FormulaError> {
        self.binding(expr)?.scalar(expr.span())
    }

    pub(super) fn numeric(&self, reg: Reg, span: Span) -> Result<Reg, FormulaError> {
        let kind = self.scalars.get(reg);
        if kind.symbol() {
            return Err(FormulaError::new(
                format!(
                    "Expected a numeric expression, got {}",
                    self.scalar_name(kind)
                ),
                span.line,
                span.col,
            ));
        }
        Ok(reg)
    }

    pub(super) fn compatible_selection(
        &self,
        a: Reg,
        b: Reg,
        span: Span,
    ) -> Result<(), FormulaError> {
        if let (Scalar::Handle(x), Scalar::Handle(y)) = (self.scalars.get(a), self.scalars.get(b)) {
            if self.objects.pool_type(x.first()) == self.objects.pool_type(y.first()) {
                return Ok(());
            }
        }
        self.compatible(a, b, span)
    }

    pub(super) fn compatible(&self, a: Reg, b: Reg, span: Span) -> Result<(), FormulaError> {
        let (x, y) = (self.scalars.get(a), self.scalars.get(b));
        if self.mode == super::LanguageMode::PineV6 && (x == Scalar::Bool) != (y == Scalar::Bool) {
            return Err(FormulaError::new(
                "PINE_V6 cannot mix BOOL and non-BOOL values. Use BOOL(value) explicitly",
                span.line,
                span.col,
            ));
        }
        if x != y && (x.symbol() || y.symbol()) && x != Scalar::Missing && y != Scalar::Missing {
            return Err(FormulaError::new(
                format!(
                    "Incompatible {} and {} values",
                    self.scalar_name(x),
                    self.scalar_name(y)
                ),
                span.line,
                span.col,
            ));
        }
        Ok(())
    }

    pub(super) fn binary_expr(
        &mut self,
        op: BinaryOp,
        lhs: Reg,
        rhs: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        if op == BinaryOp::Add
            && self.scalars.get(lhs) == Scalar::Text
            && self.scalars.get(rhs) == Scalar::Text
        {
            return self.text_op(super::strings::Op::Concat, lhs, Some(rhs), span);
        }
        use super::Relation;
        let op = if matches!(
            op,
            BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Compare9(Relation::Equal | Relation::Different)
                | BinaryOp::Compare5(Relation::Equal | Relation::Different)
        ) {
            self.compatible_selection(lhs, rhs, span)?;
            if self.scalars.get(lhs).symbol() || self.scalars.get(rhs).symbol() {
                if matches!(
                    op,
                    BinaryOp::Eq
                        | BinaryOp::Compare9(Relation::Equal)
                        | BinaryOp::Compare5(Relation::Equal)
                ) {
                    BinaryOp::SymbolEq
                } else {
                    BinaryOp::SymbolNe
                }
            } else {
                op
            }
        } else {
            self.numeric(lhs, span)?;
            self.numeric(rhs, span)?;
            op
        };
        if let (Some(a), Some(b)) = (self.const_value(lhs), self.const_value(rhs)) {
            let v = super::eval_binary(op, a, b);
            return self.folded(v, IrOp::Binary { op, lhs, rhs }, span);
        }
        self.emit(IrOp::Binary { op, lhs, rhs }, span)
    }
}
