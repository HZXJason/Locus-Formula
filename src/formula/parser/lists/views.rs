//! A field or control-flow join can select a mutable storage site at runtime. Store a
//! typed reference. Neither copying an owner nor reading its field allocates
//! another bank. Concrete sites retain their original clock and capacity.
use super::super::maps::Map;
use super::{
    error, Binding, Compiler, Elements, Expr, FormulaError, IrOp, Kind, Reg, Scalar, Span,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::formula::parser) enum Shape {
    List(Elements, usize),
    Matrix(Elements, usize),
    Map(Scalar, Elements, usize),
}

impl Shape {
    pub(in crate::formula::parser) fn with_capacity(self, capacity: usize) -> Self {
        match self {
            Self::List(e, _) => Self::List(e, capacity),
            Self::Matrix(e, _) => Self::Matrix(e, capacity),
            Self::Map(k, e, _) => Self::Map(k, e, capacity),
        }
    }

    pub(in crate::formula::parser) fn same_kind(self, other: Self) -> bool {
        self.with_capacity(other.capacity()) == other
    }

    pub(in crate::formula::parser) fn capacity(self) -> usize {
        match self {
            Self::List(_, n) | Self::Matrix(_, n) | Self::Map(_, _, n) => n,
        }
    }

    // A view carries an upper bound for expansion and scratch allocations.
    // The selected ring, including its own eviction behavior, stays intact.
    pub(in crate::formula::parser) fn accepts(self, source: Self) -> bool {
        self.capacity() >= source.capacity() && self.same_kind(source)
    }

    pub(in crate::formula::parser) fn has_drawings(self, c: &Compiler<'_>) -> bool {
        let e = match self {
            Self::List(e, _) | Self::Matrix(e, _) | Self::Map(_, e, _) => e,
        };
        match e {
            Elements::Record(pool) => c.records.has_drawing_handles(pool),
            Elements::Scalar(Scalar::Handle(_)) => true,
            _ => false,
        }
    }
}

impl Compiler<'_> {
    // Read element types before capturing the capacity expression. Type
    // names in MISSING(LIST(T, N)) are never local variables or calls.
    pub(in crate::formula::parser) fn collection_header(
        &self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Shape, FormulaError> {
        match name {
            "LIST" if args.len() <= 2 => {
                let (items, _) = self.list_parameters(args, span)?;
                Ok(Shape::List(items, 0))
            }
            "MATRIX" if args.len() == 2 => {
                let items = self.matrix_type(args, span)?;
                Ok(Shape::Matrix(items, 0))
            }
            "MAP" => {
                let (key, items) = self.map_types(args, span)?;
                Ok(Shape::Map(key, items, 0))
            }
            _ => Err(error(
                span,
                "Use LIST(type[, capacity]), MATRIX(type, capacity) or MAP(key, value[, capacity])",
            )),
        }
    }

    pub(in crate::formula::parser) fn collection_shape(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Shape, FormulaError> {
        let shape = self.collection_header(name, args, span)?;
        let capacity = match shape {
            Shape::List(items, _) | Shape::Matrix(items, _) => self.list_capacity(items, args)?,
            Shape::Map(..) => self.map_capacity(args)?,
        };
        Ok(shape.with_capacity(capacity))
    }

    pub(in crate::formula::parser) fn bind_fixed_storage(&mut self, name: &str, binding: Binding) {
        self.lists.fixed_names.push((name.to_owned(), true));
        self.env.insert(name.into(), binding);
    }

    pub(in crate::formula::parser) fn retain_storage(&mut self, binding: &Binding) {
        match *binding {
            Binding::List(root) | Binding::Matrix(root) => {
                self.lists.retained.insert(root);
            }
            Binding::Map(map) => {
                self.lists.retained.extend([map.keys, map.values]);
            }
            _ => {}
        }
    }

    pub(in crate::formula::parser) fn is_view(&self, root: Reg) -> bool {
        self.lists.views.contains_key(&root)
    }

    pub(super) fn can_retain(&self, root: Reg) -> bool {
        self.lists.retained.contains(&root)
            || (!self.is_view(root)
                && self
                    .lists
                    .seed_start
                    .is_some_and(|first| usize::from(root) >= first))
    }

    pub(in crate::formula::parser) fn collection_type(&self, value: &Binding) -> Option<Shape> {
        let describe = |root| {
            self.list_pool(root).map_or_else(
                || {
                    self.list_kind(root)
                        .map_or(Elements::Numeric, Elements::Scalar)
                },
                Elements::Record,
            )
        };
        Some(match *value {
            Binding::List(r) => Shape::List(describe(r), self.storage_capacity(r)),
            Binding::Matrix(r) => Shape::Matrix(describe(r), self.storage_capacity(r)),
            Binding::Map(map) => Shape::Map(
                self.list_kind(map.keys).expect("typed keys"),
                describe(map.values),
                self.storage_capacity(map.values),
            ),
            _ => return None,
        })
    }

    // Both branches have already run through the ordinary clocked compiler.
    // Selecting a reference must never evaluate either expression a second time.
    pub(in crate::formula::parser) fn storage_id(
        &mut self,
        shape: Shape,
        value: &Binding,
        span: Span,
    ) -> Result<(Reg, bool), FormulaError> {
        if let Binding::Series(r) = *value {
            if self.scalars.get(r) == Scalar::Missing {
                return Ok((r, true));
            }
        }
        if !self
            .collection_type(value)
            .is_some_and(|actual| shape.accepts(actual))
        {
            return Err(error(
                span,
                "Collection references require matching types and capacity within the declared bound",
            ));
        }
        match *value {
            Binding::List(r) | Binding::Matrix(r) => {
                if self.lists.read_only.contains(&r) {
                    return Err(error(
                        span,
                        "OBJALL is read-only. Use COPY before storing a mutable reference",
                    ));
                }
                self.note_source(r);
                Ok((r, self.can_retain(r)))
            }
            Binding::Map(map) => {
                self.note_source(map.keys);
                self.note_source(map.values);
                let id = self.map_id(map, span)?;
                Ok((id, self.can_retain(map.keys) && self.can_retain(map.values)))
            }
            _ => unreachable!("validated collection shape"),
        }
    }

    pub(in crate::formula::parser) fn select_collection(
        &mut self,
        cond: Reg,
        yes: &Binding,
        no: &Binding,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let shape = match (self.collection_type(yes), self.collection_type(no)) {
            (Some(a), Some(b)) => a.with_capacity(a.capacity().max(b.capacity())),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => unreachable!("at least one collection"),
        };
        let (then_r, left) = self.storage_id(shape, yes, span)?;
        let (else_r, right) = self.storage_id(shape, no, span)?;
        let id = self.emit(
            IrOp::If {
                cond,
                then_r,
                else_r,
            },
            span,
        )?;
        self.collection_view(shape, id, left && right, span)
    }

    fn storage_view(
        &mut self,
        src: Reg,
        high: bool,
        e: Elements,
        n: usize,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let root = self.emit(
            IrOp::List {
                request: None,
                scope: self.lists.scope,
                grow: false,
                capacity: 0,
                kind: Kind::View { src, high },
            },
            span,
        )?;
        let pool = match e {
            Elements::Scalar(k) => {
                self.lists.scalars.insert(root, k);
                None
            }
            Elements::Record(pool) => Some(pool),
            Elements::Numeric => None,
        };
        self.lists.views.insert(root, (pool, n));
        Ok(root)
    }

    pub(in crate::formula::parser) fn collection_view(
        &mut self,
        shape: Shape,
        selector: Reg,
        retainable: bool,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let view = match shape {
            Shape::List(e, n) => Binding::List(self.storage_view(selector, false, e, n, span)?),
            Shape::Matrix(e, n) => Binding::Matrix(self.storage_view(selector, false, e, n, span)?),
            Shape::Map(key, e, n) => Binding::Map(Map {
                keys: self.storage_view(selector, false, Elements::Scalar(key), n, span)?,
                values: self.storage_view(selector, true, e, n, span)?,
            }),
        };
        if retainable {
            self.retain_storage(&view);
        }
        Ok(view)
    }
}
