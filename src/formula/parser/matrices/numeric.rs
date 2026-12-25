//! Matrix operations read versioned sources and write a distinct allocation.
//! Only SORT changes its input. Type tags and key lookup disappear before execution.
use super::super::lists::order::Key;
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Metric {
    Min,
    Max,
    Avg,
    Median,
    Mode,
    Trace,
    Det,
    Rank,
    Zero,
    Identity,
    Binary,
    Symmetric,
    Antisymmetric,
    Diagonal,
    Antidiagonal,
    Triangular,
    Stochastic,
    Square,
}
impl Metric {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "MIN" => Self::Min,
            "MAX" => Self::Max,
            "AVG" => Self::Avg,
            "MEDIAN" => Self::Median,
            "MODE" => Self::Mode,
            "TRACE" => Self::Trace,
            "DET" => Self::Det,
            "RANK" => Self::Rank,
            "IS_ZERO" => Self::Zero,
            "IS_IDENTITY" => Self::Identity,
            "IS_BINARY" => Self::Binary,
            "IS_SYMMETRIC" => Self::Symmetric,
            "IS_ANTISYMMETRIC" => Self::Antisymmetric,
            "IS_DIAGONAL" => Self::Diagonal,
            "IS_ANTIDIAGONAL" => Self::Antidiagonal,
            "IS_TRIANGULAR" => Self::Triangular,
            "IS_STOCHASTIC" => Self::Stochastic,
            "IS_SQUARE" => Self::Square,
            _ => return None,
        })
    }
    pub(super) fn kind(self, int: bool) -> Scalar {
        match self {
            Self::Rank => Scalar::Int,
            Self::Min
            | Self::Max
            | Self::Avg
            | Self::Median
            | Self::Mode
            | Self::Trace
            | Self::Det => {
                if int {
                    Scalar::Int
                } else {
                    Scalar::Float
                }
            }
            _ => Scalar::Bool,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Transform {
    Inverse,
    PseudoInverse,
    Power(Reg),
    Eigenvalues,
    Eigenvectors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Op {
    Sum,
    Diff,
    Mult,
    Kron,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Operand {
    Scalar(Reg),
    Matrix(ListRef),
    Vector(ListRef),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Computation {
    pub op: Op,
    pub lhs: ListRef,
    pub rhs: Operand,
    pub int: bool,
}
impl Computation {
    pub(super) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        visit_ref(&mut self.lhs, &mut visit);
        match &mut self.rhs {
            Operand::Scalar(reg) => visit(reg),
            Operand::Matrix(list) | Operand::Vector(list) => visit_ref(list, &mut visit),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Sort {
    pub column: Reg,
    pub descending: Reg,
    pub key: Key,
}
impl Sort {
    pub(super) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        visit(&mut self.column);
        visit(&mut self.descending);
        self.key.inputs(visit);
    }
}

pub(super) fn accepts(name: &str, n: usize) -> bool {
    match name {
        "SUM" | "DIFF" | "MULT" | "KRON" => (1..=2).contains(&n),
        "SORT" => n <= 3,
        "INV" | "PINV" | "EIGENVALUES" | "EIGENVECTORS" => n == 0,
        "POW" => n == 1,
        _ => n == 0 && Metric::parse(name).is_some(),
    }
}

fn number(kind: Scalar, span: Span) -> Result<Scalar, FormulaError> {
    match kind {
        Scalar::Float | Scalar::Int => Ok(kind),
        Scalar::Missing => Ok(Scalar::Float),
        _ => Err(error(span, "MATRIX arithmetic requires INT or FLOAT")),
    }
}

impl Compiler<'_> {
    fn matrix_sort(
        &mut self,
        root: Reg,
        args: &[Expr],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let column = match args.first() {
            Some(expr) => self.matrix_index(expr)?,
            None => self.emit_const(0., span)?,
        };
        let descending = match args.get(1) {
            Some(expr) => {
                let r = self.scalar_expr(expr)?;
                self.checked_scalar("Descending", Some(Scalar::Bool), r, expr.span())?
            }
            None => self.emit_const(0., span)?,
        };
        if self.list_pool(root).is_some() && args.get(2).is_none() {
            return Err(error(
                span,
                "SORT on a record MATRIX requires a field index or name",
            ));
        }
        let order = Sort {
            column,
            descending,
            key: self.collection_key(root, args.get(2), span)?,
        };
        self.write_matrix(root, Edit::Sort(order), span)
            .map(Binding::Series)
    }

    fn matrix_number(&self, root: Reg, span: Span) -> Result<Scalar, FormulaError> {
        if self.list_pool(root).is_some() {
            return Err(error(span, "MATRIX arithmetic requires INT or FLOAT"));
        }
        number(self.list_kind(root).unwrap_or(Scalar::Float), span)
    }

    // Only a storage hint. Runtime shape checks are always authoritative.
    fn matrix_extent(&self, root: Reg, axis: usize) -> Option<usize> {
        let mut current = self.list_ref(root);
        let mut dim = axis;
        while current.version != current.root {
            let IrOp::ListWrite { list, change, .. } = self.ops[current.version as usize] else {
                return None;
            };
            if list.root != current.root {
                return None;
            }
            current = list;
            match change {
                Change::Matrix(Edit::Init(a, b, _) | Edit::Reshape(a, b)) => {
                    return self
                        .const_value([a, b][dim])
                        .map(|v| v as usize)
                        .filter(|n| *n <= MAX_MATRIX_CELLS)
                }
                Change::Matrix(Edit::Cut {
                    source,
                    transpose: true,
                    ..
                }) => {
                    current = source;
                    dim = 1 - dim;
                }
                Change::CopyList(source) => current = source,
                Change::Matrix(Edit::Transform(src, op, _)) => {
                    current = src;
                    if op == Transform::PseudoInverse {
                        dim = 1 - dim;
                    }
                }
                Change::Matrix(
                    Edit::Set(..) | Edit::Fill(..) | Edit::Reverse | Edit::Swap(..) | Edit::Sort(_),
                ) => {}
                Change::Matrix(Edit::Compute(calc)) => {
                    current = match (calc.op, calc.rhs) {
                        (Op::Kron, _) => return None,
                        (Op::Mult, Operand::Matrix(b)) if dim == 1 => b,
                        _ => calc.lhs,
                    };
                }
                _ => return None,
            }
        }
        None
    }

    pub(super) fn matrix_numeric(
        &mut self,
        root: Reg,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        if name == "SORT" {
            return self.matrix_sort(root, args, span);
        }
        if name == "IS_SQUARE" {
            return self.read_matrix(root, Query::Measure(Metric::Square, false), span);
        }
        let left = self.matrix_number(root, span)?;
        if let Some(metric) = Metric::parse(name) {
            return self.read_matrix(root, Query::Measure(metric, left == Scalar::Int), span);
        }
        let transform = match name {
            "INV" => Some(Transform::Inverse),
            "PINV" => Some(Transform::PseudoInverse),
            "EIGENVALUES" => Some(Transform::Eigenvalues),
            "EIGENVECTORS" => Some(Transform::Eigenvectors),
            "POW" => Some(Transform::Power(self.matrix_index(&args[0])?)),
            _ => None,
        };
        if let Some(op) = transform {
            let dest = if op == Transform::Eigenvalues {
                // For a square matrix the width never exceeds sqrt(capacity).
                self.list_storage(
                    Elements::Scalar(left),
                    self.storage_capacity(root).isqrt(),
                    false,
                    span,
                )?
            } else {
                self.matrix_list(root, span)?
            };
            self.write_matrix(
                dest,
                Edit::Transform(self.list_ref(root), op, left == Scalar::Int),
                span,
            )?;
            return Ok(if op == Transform::Eigenvalues {
                Binding::List(dest)
            } else {
                Binding::Matrix(dest)
            });
        }
        let op = match name {
            "SUM" => Op::Sum,
            "DIFF" => Op::Diff,
            "MULT" => Op::Mult,
            "KRON" => Op::Kron,
            _ => unreachable!("validated matrix operation"),
        };
        let arg = &args[0];
        let right = self.binding(arg)?;
        let limit = match args.get(1) {
            None => None,
            Some(Expr::Named { name, value, .. }) if name.eq_ignore_ascii_case("CAPACITY") => {
                Some(self.matrix_limit(value)?)
            }
            Some(arg) => return Err(error(arg.span(), "Expected CAPACITY := limit")),
        };
        let mut cap = self.storage_capacity(root);
        let (rhs, kind) = match right {
            Binding::Series(r) if op != Op::Kron => {
                (Operand::Scalar(r), number(self.scalars.get(r), arg.span())?)
            }
            Binding::Matrix(b) => {
                let other = self.storage_capacity(b);
                if op == Op::Kron {
                    cap = (cap * other).min(MAX_MATRIX_CELLS);
                }
                if op == Op::Mult {
                    cap = match (self.matrix_extent(root, 0), self.matrix_extent(b, 1)) {
                        (Some(r), Some(c)) if r * c > 0 => (r * c).min(MAX_MATRIX_CELLS),
                        _ => cap.max(other),
                    };
                }
                (
                    Operand::Matrix(self.list_ref(b)),
                    self.matrix_number(b, arg.span())?,
                )
            }
            Binding::Array(items) if op == Op::Mult => {
                let mut kind = Scalar::Int;
                for &r in items.iter() {
                    if number(self.scalars.get(r), arg.span())? == Scalar::Float {
                        kind = Scalar::Float;
                    }
                }
                let b = self.matrix_array(&items, kind, arg.span())?;
                (Operand::Vector(self.list_ref(b)), kind)
            }
            Binding::List(b) if op == Op::Mult => (
                Operand::Vector(self.list_ref(b)),
                self.matrix_number(b, arg.span())?,
            ),
            _ => return Err(error(arg.span(), format!("Invalid MATRIX.{name} operand"))),
        };
        let int = left == Scalar::Int && kind == Scalar::Int;
        let result = if int { Scalar::Int } else { Scalar::Float };
        let dest =
            self.list_storage(Elements::Scalar(result), limit.unwrap_or(cap), false, span)?;
        let calc = Computation {
            lhs: self.list_ref(root),
            rhs,
            op,
            int,
        };
        self.write_matrix(dest, Edit::Compute(calc), span)?;
        Ok(if matches!(rhs, Operand::Vector(_)) {
            Binding::List(dest)
        } else {
            Binding::Matrix(dest)
        })
    }
}
