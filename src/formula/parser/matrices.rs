//! A matrix is one contiguous typed collection. Shape belongs to the same
//! runtime snapshot as the cells. A single ListRef orders reads, edits, and
//! views that materialize an independent LIST or MATRIX at this statement.
pub(crate) mod numeric;
use super::lists::{Change, Elements, IndexKind, ListRef, MAX_MATRIX_CELLS};
use super::{Binding, Compiler, Expr, FormulaError, IrOp, MathUnaryOp, Reg, Scalar, Span};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Query {
    Rows,
    Columns,
    At(Reg, Reg),
    Measure(numeric::Metric, bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Axis {
    Row,
    Column,
}

/// The bounds are [from_row, to_row, from_column, to_column]. A missing
/// argument uses the corresponding edge of the matrix at execution time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Bounds(pub [Reg; 4]);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Edit {
    Init(Reg, Reg, Reg),
    Set(Reg, Reg, Reg),
    Fill(Reg, Bounds),
    Swap(Axis, Reg, Reg),
    Reverse,
    Reshape(Reg, Reg),
    Cut {
        source: ListRef,
        bounds: Bounds,
        transpose: bool,
    },
    Vector {
        source: ListRef,
        axis: Axis,
        index: Reg,
        remove: bool,
    },
    Insert {
        axis: Axis,
        index: Reg,
        source: Option<ListRef>,
        default: Reg,
    },
    Concat(ListRef),
    Compute(numeric::Computation),
    Transform(ListRef, numeric::Transform, bool),
    Sort(numeric::Sort),
}

fn visit_ref(list: &mut ListRef, visit: &mut impl FnMut(&mut Reg)) {
    visit(&mut list.root);
    visit(&mut list.version);
}
impl Edit {
    pub(crate) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        let optional = |r: &mut Reg, f: &mut dyn FnMut(&mut Reg)| {
            if *r != Reg::MAX {
                f(r)
            }
        };
        match self {
            Self::Init(a, b, v) | Self::Set(a, b, v) => {
                visit(a);
                visit(b);
                visit(v);
            }
            Self::Swap(_, a, b) | Self::Reshape(a, b) => {
                visit(a);
                visit(b);
            }
            Self::Reverse => {}
            Self::Fill(v, bounds) => {
                visit(v);
                for r in &mut bounds.0 {
                    optional(r, &mut visit);
                }
            }
            Self::Cut { source, bounds, .. } => {
                visit_ref(source, &mut visit);
                for r in &mut bounds.0 {
                    optional(r, &mut visit);
                }
            }
            Self::Vector { source, index, .. } => {
                visit_ref(source, &mut visit);
                optional(index, &mut visit);
            }
            Self::Insert {
                source,
                index,
                default,
                ..
            } => {
                if let Some(src) = source {
                    visit_ref(src, &mut visit);
                }
                optional(index, &mut visit);
                visit(default);
            }
            Self::Concat(src) => visit_ref(src, &mut visit),
            Self::Sort(order) => order.inputs(visit),
            Self::Compute(calc) => calc.inputs(visit),
            Self::Transform(src, op, _) => {
                visit_ref(src, &mut visit);
                if let numeric::Transform::Power(exp) = op {
                    visit(exp);
                }
            }
        }
    }
}

fn error(span: Span, message: impl Into<String>) -> FormulaError {
    FormulaError::new(message, span.line, span.col)
}

pub(super) fn accepts(name: &str, n: usize) -> bool {
    match name {
        "ROWS" | "COLUMNS" | "ELEMENTS_COUNT" | "REVERSE" | "TRANSPOSE" => n == 0,
        "ROW" | "COL" | "CONCAT" => n == 1,
        "GET" | "SWAP_ROWS" | "SWAP_COLUMNS" | "RESHAPE" => n == 2,
        "SET" => n == 3,
        "FILL" => (1..=5).contains(&n),
        "SUBMATRIX" => n <= 4,
        "ADD_ROW" | "ADD_COL" => n <= 2,
        "REMOVE_ROW" | "REMOVE_COL" => n <= 1,
        _ => numeric::accepts(name, n),
    }
}

impl Compiler<'_> {
    pub(super) fn matrix_type(&self, args: &[Expr], span: Span) -> Result<Elements, FormulaError> {
        let Some(Expr::Ident(name, at)) = args.first() else {
            return Err(error(
                span,
                "Expected MATRIX(type, rows, columns[, initial][, CAPACITY := limit])",
            ));
        };
        let key = name.to_ascii_uppercase();
        self.scalar_type(&key)
            .map(Elements::Scalar)
            .or_else(|| self.records.pool(&key).map(Elements::Record))
            .ok_or_else(|| error(*at, format!("Unknown MATRIX type '{name}'")))
    }

    fn matrix_index(&mut self, expr: &Expr) -> Result<Reg, FormulaError> {
        let r = self.scalar_expr(expr)?;
        if self.scalars.get(r) != Scalar::Int {
            return Err(error(
                expr.span(),
                "MATRIX dimensions and indices require INT",
            ));
        }
        Ok(r)
    }

    fn matrix_default(&mut self, root: Reg, span: Span) -> Result<Reg, FormulaError> {
        self.emit_const(
            if self.list_kind(root) == Some(Scalar::Bool) {
                0.
            } else {
                f64::NAN
            },
            span,
        )
    }

    pub(super) fn new_matrix(
        &mut self,
        args: &[Expr],
        span: Span,
        existing: Option<Reg>,
        intrabar: bool,
    ) -> Result<Binding, FormulaError> {
        let element = self.matrix_type(args, span)?;
        let (shape, limit) = match &args[1..] {
            [shape @ .., Expr::Named { name, value, .. }]
                if name.eq_ignore_ascii_case("CAPACITY") =>
            {
                (shape, Some(value.as_ref()))
            }
            other => (other, None),
        };
        let (rows, cols, initial) = match shape {
            [] => {
                let zero = self.emit_const(0., span)?;
                (zero, zero, None)
            }
            [a, b, rest @ ..] if rest.len() <= 1 => {
                (self.matrix_index(a)?, self.matrix_index(b)?, rest.first())
            }
            _ => {
                return Err(error(
                    span,
                    "Expected MATRIX(type, rows, columns[, initial][, CAPACITY := limit])",
                ))
            }
        };
        let fixed = |r: Reg| -> Result<Option<usize>, FormulaError> {
            match self.const_value(r) {
                Some(n) if n.fract() == 0. && (0.0..=MAX_MATRIX_CELLS as f64).contains(&n) => {
                    Ok(Some(n as usize))
                }
                None => Ok(None),
                _ => Err(error(
                    span,
                    format!("MATRIX dimensions must be in 0..={MAX_MATRIX_CELLS}"),
                )),
            }
        };
        let (a, b) = (fixed(rows)?, fixed(cols)?);
        let count = a.zip(b).map(|(x, y)| x * y);
        let cap = if let Some(expr) = limit {
            self.matrix_limit(expr)?
        } else {
            match count {
                Some(0) => 64.max(a.unwrap()).max(b.unwrap()),
                Some(n) => n,
                None => {
                    return Err(error(
                        span,
                        "Dynamic MATRIX dimensions require CAPACITY := limit",
                    ))
                }
            }
        };
        if cap > MAX_MATRIX_CELLS || [count, a, b].into_iter().flatten().any(|n| n > cap) {
            return Err(error(
                span,
                format!("MATRIX dimensions exceed capacity (at most {MAX_MATRIX_CELLS} cells)"),
            ));
        }
        let root = match existing {
            None => self.list_storage(element, cap, intrabar, span)?,
            Some(root) if self.storage_capacity(root) == cap => root,
            _ => {
                return Err(error(
                    span,
                    "Persistent MATRIX capacity changes between iterations",
                ))
            }
        };
        // A repeated record initializer is evaluated exactly once.
        let value = match initial {
            Some(expr) => self.list_item(root, expr)?,
            None => self.matrix_default(root, span)?,
        };
        self.write_matrix(root, Edit::Init(rows, cols, value), span)?;
        Ok(Binding::Matrix(root))
    }

    fn matrix_limit(&mut self, expr: &Expr) -> Result<usize, FormulaError> {
        let r = self.matrix_index(expr)?;
        self.const_value(r)
            .filter(|n| n.fract() == 0. && (1.0..=MAX_MATRIX_CELLS as f64).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| {
                error(
                    expr.span(),
                    format!(
                        "MATRIX CAPACITY expects a constant or INPUT from 1 to {MAX_MATRIX_CELLS}"
                    ),
                )
            })
    }

    fn matrix_element(&self, root: Reg) -> Elements {
        match self.list_pool(root) {
            Some(pool) => Elements::Record(pool),
            None => Elements::Scalar(self.list_kind(root).expect("typed matrix")),
        }
    }

    fn write_matrix(&mut self, root: Reg, edit: Edit, span: Span) -> Result<Reg, FormulaError> {
        let guard = self.list_guard(span)?;
        let r = self.edit_list(root, Change::Matrix(edit), guard, span)?;
        Ok(self.tag(r, Scalar::Bool))
    }

    fn read_matrix(
        &mut self,
        root: Reg,
        query: Query,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let r = self.emit(
            IrOp::MatrixRead {
                list: self.list_ref(root),
                query,
            },
            span,
        )?;
        if let Query::Measure(metric, int) = query {
            return Ok(Binding::Series(self.tag(r, metric.kind(int))));
        }
        if !matches!(query, Query::At(..)) {
            return Ok(Binding::Series(self.tag(r, Scalar::Int)));
        }
        if let Some(pool) = self.list_pool(root) {
            return Ok(Binding::Record { pool, id: r });
        }
        let kind = self.list_kind(root).expect("typed matrix");
        if kind == Scalar::Bool {
            return self
                .emit_math_unary(MathUnaryOp::Bool, r, span)
                .map(Binding::Series);
        }
        Ok(Binding::Series(self.tag(r, kind)))
    }

    fn matrix_bounds(&mut self, args: &[Expr]) -> Result<Bounds, FormulaError> {
        let mut bounds = Bounds([Reg::MAX; 4]);
        for (slot, expr) in bounds.0.iter_mut().zip(args) {
            *slot = self.matrix_index(expr)?;
        }
        Ok(bounds)
    }

    fn same_elements(&self, a: Reg, b: Reg, span: Span) -> Result<(), FormulaError> {
        let ok = self.list_pool(a) == self.list_pool(b)
            && (self.list_kind(a) == self.list_kind(b)
                || matches!(
                    (self.list_kind(a), self.list_kind(b)),
                    (Some(Scalar::Float), Some(Scalar::Int) | None)
                ));
        if ok {
            Ok(())
        } else {
            Err(error(span, "MATRIX element types must match"))
        }
    }

    pub(super) fn matrix_list(&mut self, root: Reg, span: Span) -> Result<Reg, FormulaError> {
        self.list_storage(
            self.matrix_element(root),
            self.storage_capacity(root),
            false,
            span,
        )
    }

    // The row variable is scoped to one iteration. A single destination
    // versioned at each visit suffices, even for a matrix of records.
    pub(super) fn matrix_loop_row(
        &mut self,
        root: Reg,
        dest: Reg,
        index: Reg,
        span: Span,
    ) -> Result<(Reg, Binding), FormulaError> {
        let Binding::Series(len) = self.read_matrix(root, Query::Rows, span)? else {
            unreachable!()
        };
        let edit = Edit::Vector {
            source: self.list_ref(root),
            axis: Axis::Row,
            index,
            remove: false,
        };
        self.write_matrix(dest, edit, span)?;
        Ok((len, Binding::List(dest)))
    }

    // Count after evaluating all operands, which may themselves reshape the
    // matrix. A swap checks both indices against the same version of the axis.
    fn check_matrix_axis(
        &mut self,
        root: Reg,
        indices: &[Reg],
        kind: IndexKind,
        span: Span,
    ) -> Result<(), FormulaError> {
        if self.mode != super::LanguageMode::PineV6 {
            return Ok(());
        }
        for &index in indices {
            // An omitted REMOVE_* selects the last row/column at execution
            // time. Check non-emptiness without changing the edit's sentinel.
            let position = if index == Reg::MAX {
                self.emit_const(0., span)?
            } else {
                index
            };
            self.check_collection_index(root, position, kind, span)?;
        }
        Ok(())
    }

    fn matrix_vector(
        &mut self,
        root: Reg,
        axis: Axis,
        index: Reg,
        remove: bool,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        self.check_matrix_axis(root, &[index], IndexKind::MatrixElement(axis), span)?;
        let result = self.matrix_list(root, span)?;
        let edit = Edit::Vector {
            source: self.list_ref(root),
            axis,
            index,
            remove,
        };
        let r = self.write_matrix(result, edit, span)?;
        if remove {
            self.advance_list(root, r);
        }
        Ok(Binding::List(result))
    }

    fn matrix_array(
        &mut self,
        items: &[Reg],
        kind: Scalar,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let src = self.list_storage(Elements::Scalar(kind), items.len(), false, span)?;
        let when = self.list_guard(span)?;
        self.edit_list(src, Change::Clear, when, span)?;
        for &r in items {
            let item = self.checked_scalar("MATRIX item", Some(kind), r, span)?;
            self.edit_list(src, Change::Push(item), when, span)?;
        }
        Ok(src)
    }

    fn matrix_insert(
        &mut self,
        root: Reg,
        axis: Axis,
        args: &[Expr],
        span: Span,
    ) -> Result<Edit, FormulaError> {
        // A single positional argument can be an index or a list to append.
        // Never re-evaluate an operand to discover which overload is used.
        let mut index = Reg::MAX;
        let mut source = None;
        for (i, arg) in args.iter().enumerate() {
            let value = self.binding(arg)?;
            if let Binding::Series(r) = value {
                if i != 0 || self.scalars.get(r) != Scalar::Int {
                    return Err(error(
                        arg.span(),
                        "Expected an INT insertion index or a row/column LIST",
                    ));
                }
                index = r;
                continue;
            }
            if i + 1 != args.len() {
                return Err(error(arg.span(), "The insertion index precedes the values"));
            }
            let src = match value {
                Binding::List(src) => {
                    self.same_elements(root, src, arg.span())?;
                    src
                }
                Binding::Array(items) => {
                    let Some(kind) = self.list_kind(root) else {
                        return Err(error(arg.span(), "Use a typed LIST for record elements"));
                    };
                    self.matrix_array(&items, kind, arg.span())?
                }
                _ => {
                    return Err(error(
                        arg.span(),
                        "Expected a LIST or ARRAY for this row or column",
                    ))
                }
            };
            source = Some(self.list_ref(src));
        }
        if index != Reg::MAX {
            self.check_matrix_axis(root, &[index], IndexKind::MatrixInsert(axis), span)?;
        }
        Ok(Edit::Insert {
            axis,
            index,
            source,
            default: self.matrix_default(root, span)?,
        })
    }

    pub(super) fn matrix_call(
        &mut self,
        root: Reg,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        if !accepts(name, args.len()) {
            return Err(error(
                span,
                format!("Invalid MATRIX method or argument count for '{name}'"),
            ));
        }
        let axis = if matches!(name, "ROW" | "ADD_ROW" | "REMOVE_ROW" | "SWAP_ROWS") {
            Axis::Row
        } else {
            Axis::Column
        };
        let edit = match name {
            "ROWS" => return self.read_matrix(root, Query::Rows, span),
            "COLUMNS" => return self.read_matrix(root, Query::Columns, span),
            "ELEMENTS_COUNT" => return self.read_list(root, None, span).map(Binding::Series),
            "GET" | "SET" => {
                let row = self.matrix_index(&args[0])?;
                let col = self.matrix_index(&args[1])?;
                let value = args
                    .get(2)
                    .map(|arg| self.list_item(root, arg))
                    .transpose()?;
                self.check_matrix_axis(root, &[row], IndexKind::MatrixElement(Axis::Row), span)?;
                self.check_matrix_axis(root, &[col], IndexKind::MatrixElement(Axis::Column), span)?;
                match value {
                    Some(v) => Edit::Set(row, col, v),
                    None => return self.read_matrix(root, Query::At(row, col), span),
                }
            }
            "FILL" => Edit::Fill(
                self.list_item(root, &args[0])?,
                self.matrix_bounds(&args[1..])?,
            ),
            "RESHAPE" => Edit::Reshape(self.matrix_index(&args[0])?, self.matrix_index(&args[1])?),
            "SWAP_ROWS" | "SWAP_COLUMNS" => {
                let a = self.matrix_index(&args[0])?;
                let b = self.matrix_index(&args[1])?;
                self.check_matrix_axis(root, &[a, b], IndexKind::MatrixElement(axis), span)?;
                Edit::Swap(axis, a, b)
            }
            "REVERSE" => Edit::Reverse,
            "TRANSPOSE" | "SUBMATRIX" => {
                let bounds = self.matrix_bounds(args)?;
                let dest = self.list_storage(
                    self.matrix_element(root),
                    self.storage_capacity(root),
                    false,
                    span,
                )?;
                self.write_matrix(
                    dest,
                    Edit::Cut {
                        source: self.list_ref(root),
                        bounds,
                        transpose: name == "TRANSPOSE",
                    },
                    span,
                )?;
                return Ok(Binding::Matrix(dest));
            }
            "ROW" | "COL" | "REMOVE_ROW" | "REMOVE_COL" => {
                let index = match args.first() {
                    Some(x) => self.matrix_index(x)?,
                    None => Reg::MAX,
                };
                return self.matrix_vector(root, axis, index, name.starts_with("REMOVE"), span);
            }
            "ADD_ROW" | "ADD_COL" => self.matrix_insert(root, axis, args, span)?,
            "CONCAT" => {
                let Binding::Matrix(source) = self.binding(&args[0])? else {
                    return Err(error(args[0].span(), "CONCAT expects another MATRIX"));
                };
                self.same_elements(root, source, span)?;
                self.write_matrix(root, Edit::Concat(self.list_ref(source)), span)?;
                return Ok(Binding::Matrix(root));
            }
            _ => return self.matrix_numeric(root, name, args, span),
        };
        self.write_matrix(root, edit, span).map(Binding::Series)
    }
}
