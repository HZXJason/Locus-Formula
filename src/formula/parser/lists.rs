//! Bounded persistent lists. A binding identifies the allocation site.
//! Its SSA version advances even under a guard, so an untaken branch passes
//! through the previous contents. A helper taking the list sees the same site.
use super::{Binding, Compiler, Expr, FormulaError, IrOp, MathUnaryOp, Reg, Scalar, Span};
use std::collections::{HashMap, HashSet};
pub(crate) mod edits;
pub(crate) mod history;
pub(crate) mod identity;
pub(crate) mod order;
pub(crate) mod queries;
pub(super) mod views;

pub(crate) const MAX_LIST_CAPACITY: usize = 100_000;
// Matrix factorization has a separate work bound. Ordinary sequence length
// must never determine the size of a square matrix workspace.
pub(crate) const MAX_MATRIX_CELLS: usize = 1024;

// Bound the declared layout independently of other charts. At runtime the
// active bank and three snapshots are charged in pages for growable lists.
// Fixed spans and archives are admitted up front.
pub(crate) const BANK_COPIES: usize = 4;

pub(crate) fn max_list_cells() -> usize {
    static LIMIT: std::sync::LazyLock<usize> =
        std::sync::LazyLock::new(|| crate::memory::LIMIT / BANK_COPIES / size_of::<f64>());
    *LIMIT
}

pub(super) fn check_cells(cells: usize, span: Span) -> Result<(), FormulaError> {
    let limit = max_list_cells();
    if cells > limit {
        return Err(error(span, format!(
            "Planned collections require {} KiB per copy, above this device's chart budget of {} KiB per copy. Reduce retained history or list capacity.",
            cells.saturating_mul(size_of::<f64>()).div_ceil(1024),
            limit * size_of::<f64>() / 1024,
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum IndexKind {
    Element,
    SignedElement,
    SignedInsert,
    MatrixElement(super::matrices::Axis),
    MatrixInsert(super::matrices::Axis),
}

#[derive(Default)]
pub(super) struct Lists {
    pub(super) cells: usize,
    archive_slots: usize,
    pub(super) versions: HashMap<Reg, Reg>,
    history: history::Histories,
    views: HashMap<Reg, (Option<Reg>, usize)>,
    retained: HashSet<Reg>,
    pub(super) read_only: HashSet<Reg>,
    // A nested declaration may shadow a fixed binding with a movable one.
    pub(super) fixed_names: Vec<(String, bool)>,
    pub(super) seed_start: Option<usize>,
    // A request can read an earlier binding, but a write through a
    // returned snapshot never aliases storage in the original program.
    pub(super) scope: u16,
    pub(super) next_scope: u16,
    last_edits: HashMap<u16, Reg>,
    // Text and color are dictionary indices. Their types belong to the
    // allocation site, with no type tag or heap object per runtime entry.
    scalars: HashMap<Reg, Scalar>,
}

impl Lists {
    pub(super) fn retained(&self, root: Reg) -> bool {
        self.retained.contains(&root)
    }

    // A write through a selector can affect another name. Reads and
    // captured feedback must agree on the version after that edit.
    pub(super) fn version(&self, root: Reg, scope: Option<u16>) -> Reg {
        scope
            .filter(|_| !self.views.is_empty())
            .and_then(|s| self.last_edits.get(&s).copied())
            .or_else(|| self.versions.get(&root).copied())
            .unwrap_or(root)
    }

    pub(super) fn fixed(&self, name: &str) -> bool {
        self.fixed_names
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .is_some_and(|(_, fixed)| *fixed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Elements {
    Numeric,
    Scalar(Scalar),
    Record(Reg),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lifetime {
    Temporary,
    Bar,
    Tick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ListRef {
    pub root: Reg,
    pub version: Reg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Numbers,
    Intrabar,
    // A fresh root is reused after each close. Surviving references
    // move into compiler-sized storage before the next evaluation.
    Fresh(Option<Reg>),
    // One ID per child, followed by fixed-width private storage for
    // each row. The operation's capacity includes both regions.
    ChildLists { width: usize },
    // One fresh, typed ring per intrabar. Never let an ordinal from
    // another clock become a record handle on this clock.
    ChildRecords { width: usize, pool: Reg, index: Reg },
    Archive(history::Archive),
    References(Reg),
    TickReferences(Reg),
    View { src: Reg, high: bool },
    MapId(Reg, Reg),
    // Each nominal type has one pool and up to 128 independently clocked fields.
    Records { width: u16, tick_fields: u128 },
    Drawing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Change {
    Allocate(u16),
    Initialize(Reg, Reg),
    CopyList(ListRef),
    DrawingKeys {
        source: ListRef,
        reset: bool,
    },
    RetainFills {
        sources: [ListRef; 2],
        /// A multi-pool endpoint reads the ordered ID list, not drawing rows.
        merged: [bool; 2],
    },
    Matrix(super::matrices::Edit),
    Array(edits::Edit),
    Map {
        values: ListRef,
        edit: super::maps::Edit,
    },
    Draw {
        edit: super::objects::queries::Edit,
        axis: super::objects::queries::Axis,
        auto_ids: bool,
    },
    SetField {
        object: Reg,
        offset: u16,
        src: Reg,
        target: Option<Reg>,
        initial: bool,
    },
    Push(Reg),
    Set(Reg, Reg),
    Remove(Reg),
    Clear,
    Shift,
    Pop,
}

impl Change {
    // A map edit mutates both columns. Removing a matrix vector
    // also changes its source. Projection and isolation must agree.
    pub(crate) fn writes(self, list: ListRef) -> impl Iterator<Item = ListRef> {
        let second = match self {
            Self::Map { values, .. } => Some(values),
            Self::Matrix(super::matrices::Edit::Vector {
                source,
                remove: true,
                ..
            }) => Some(source),
            _ => None,
        };
        std::iter::once(list).chain(second)
    }
}

#[derive(Debug, Clone)]
pub(super) struct Mutation {
    pub target: String,
    pub field: Option<Expr>,
    pub args: Vec<Expr>,
    name: String,
    pub span: Span,
}

fn error(span: Span, message: impl Into<String>) -> FormulaError {
    FormulaError::new(message, span.line, span.col)
}

impl Mutation {
    pub(super) fn arity(name: &str) -> Option<usize> {
        match name {
            "PUSH" | "REMOVE" | "PUTALL" => Some(2),
            "SET" | "PUT" => Some(3),
            "POP" | "SHIFT" | "CLEAR" => Some(1),
            _ => None,
        }
    }

    pub(super) fn parse(expr: Expr) -> Result<Self, FormulaError> {
        let Expr::Call {
            name,
            mut args,
            span,
        } = expr
        else {
            return Err(error(expr.span(), "Expected a list mutation statement"));
        };
        let name = name.to_ascii_uppercase();
        let Some(arity) = Self::arity(&name) else {
            return Err(error(span, format!("Unknown statement '{name}'")));
        };
        if args.len() != arity {
            return Err(error(span, format!("{name} expects {arity} argument(s)")));
        }
        let (target, field) = match args.remove(0) {
            Expr::Ident(id, _) => (id.to_ascii_uppercase(), None),
            member @ Expr::Field { .. } => (String::new(), Some(member)),
            _ => return Err(error(span, format!("{name} expects a LIST name or field"))),
        };
        Ok(Self {
            target,
            field,
            args,
            name,
            span,
        })
    }
}

impl Compiler<'_> {
    pub(super) fn new_list(
        &mut self,
        element: Elements,
        seed: &Expr,
        lifetime: Lifetime,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let Expr::Call { args, .. } = seed else {
            unreachable!()
        };
        let n = self.list_capacity(element, args)?;
        let intrabar = lifetime == Lifetime::Tick;
        let root = self.growing_list(element, n, intrabar, span)?;
        if lifetime != Lifetime::Temporary {
            self.lists.retained.insert(root);
            if let Some(size) = args.get(2) {
                // Emptying the list later must never reset its initialization flag.
                let when = self.activation(span, intrabar)?;
                self.with_clock(when, |c| {
                    c.initialize_list(root, n, size, args.get(3), span)
                })?;
            }
        } else if let Some(size) = args.get(2) {
            self.initialize_list(root, n, size, args.get(3), span)?;
        } else {
            let when = self.list_guard(span)?;
            self.edit_list(root, Change::Clear, when, span)?;
        }
        Ok(Binding::List(root))
    }

    pub(super) fn list_capacity(
        &mut self,
        element: Elements,
        args: &[Expr],
    ) -> Result<usize, FormulaError> {
        if args.len() == 1 && !matches!(element, Elements::Numeric) {
            // A collection of records must also leave space for the fields
            // of reachable objects and the constructors in a runtime loop.
            return Ok(match element {
                Elements::Record(pool) => self.records.list_limit(pool),
                _ => MAX_LIST_CAPACITY,
            });
        }
        let capacity = &args[usize::from(!matches!(element, Elements::Numeric))];
        let reg = self.compile_expr(capacity)?;
        let n = self.const_value(reg)
            .filter(|n| n.fract() == 0.0 && (1.0..=MAX_LIST_CAPACITY as f64).contains(n))
            .ok_or_else(|| {
                error(capacity.span(), format!("LIST capacity must be a constant integer or INPUT from 1 to {MAX_LIST_CAPACITY}"))
            })? as usize;
        Ok(n)
    }

    pub(super) fn growing_list(
        &mut self,
        element: Elements,
        n: usize,
        intrabar: bool,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let root = self.list_storage(element, n, intrabar, span)?;
        if let IrOp::List { grow, .. } = &mut self.ops[root as usize] {
            *grow = true;
        }
        Ok(root)
    }

    pub(super) fn list_storage(
        &mut self,
        element: Elements,
        n: usize,
        intrabar: bool,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let pool = match element {
            Elements::Record(pool) => Some(pool),
            _ => None,
        };
        let root = self.allocate_list(pool, n, span)?;
        if let Elements::Scalar(kind) = element {
            self.lists.scalars.insert(root, kind);
        }
        if intrabar {
            self.make_intrabar(root, span)?;
        }
        Ok(root)
    }

    pub(super) fn initialize_list(
        &mut self,
        root: Reg,
        capacity: usize,
        size: &Expr,
        value: Option<&Expr>,
        span: Span,
    ) -> Result<(), FormulaError> {
        // A record reference is a typed binding, never a numeric array
        // element. Resolve inline seeds in the destination pool, preserving
        // alias identity and evaluating arguments once before any push.
        if let Expr::Call {
            name,
            args,
            span: at,
        } = size
        {
            if self.list_pool(root).is_some() && name.eq_ignore_ascii_case("ARRAY") {
                self.check_signature("ARRAY", args.len(), *at)?;
                if value.is_some() || args.len() > capacity {
                    return Err(error(
                        *at,
                        "LIST expects an ARRAY within capacity and no additional initial value",
                    ));
                }
                let items = args
                    .iter()
                    .map(|x| self.list_item(root, x))
                    .collect::<Result<Vec<_>, _>>()?;
                let when = self.list_guard(span)?;
                self.edit_list(root, Change::Clear, when, span)?;
                for item in items {
                    self.edit_list(root, Change::Push(item), when, span)?;
                }
                return Ok(());
            }
        }
        let seed = self.binding(size)?;
        let when = self.list_guard(span)?;
        if let Binding::Array(items) = seed {
            if value.is_some() || items.len() > capacity {
                return Err(error(
                    size.span(),
                    "LIST expects an ARRAY within capacity and no additional initial value",
                ));
            }
            let Some(&kind) = self.lists.scalars.get(&root) else {
                return Err(error(
                    size.span(),
                    "An ARRAY seed requires a scalar LIST type",
                ));
            };
            self.edit_list(root, Change::Clear, when, span)?;
            for &reg in items.iter() {
                let src = self.checked_scalar("LIST item", Some(kind), reg, size.span())?;
                self.edit_list(root, Change::Push(src), when, span)?;
            }
            return Ok(());
        }
        let len = seed.scalar(size.span())?;
        if self.scalars.get(len) != Scalar::Int
            || self
                .const_value(len)
                .is_some_and(|v| !(0.0..=capacity as f64).contains(&v))
        {
            return Err(error(
                size.span(),
                format!("LIST initial size expects INT from 0 to {capacity}"),
            ));
        }
        // A repeated reference designates one object. Evaluate constructors
        // and user functions once even when the requested length is zero.
        let src = match value {
            Some(expr) => self.list_item(root, expr)?,
            None if self.lists.scalars.get(&root) == Some(&Scalar::Bool) => {
                self.emit_const(0., span)?
            }
            None => self.emit_const(f64::NAN, span)?,
        };
        self.edit_list(root, Change::Initialize(len, src), when, span)?;
        Ok(())
    }

    pub(super) fn list_parameters<'a>(
        &self,
        args: &'a [Expr],
        span: Span,
    ) -> Result<(Elements, Option<&'a Expr>), FormulaError> {
        match args {
            [Expr::Ident(name, _)]
                if self.records.contains(&name.to_ascii_uppercase())
                    || self.scalar_type(&name.to_ascii_uppercase()).is_some() =>
            {
                let key = name.to_ascii_uppercase();
                let element = self
                    .records
                    .pool(&key)
                    .map(Elements::Record)
                    .unwrap_or_else(|| Elements::Scalar(self.scalar_type(&key).unwrap()));
                Ok((element, None))
            }
            [capacity] => Ok((Elements::Numeric, Some(capacity))),
            [Expr::Ident(name, pos), capacity, rest @ ..] if rest.len() <= 2 => {
                // Resolve in declaration scope, preserving earlier nominal types.
                let key = name.to_ascii_uppercase();
                let element = self
                    .records
                    .pool(&key)
                    .map(Elements::Record)
                    .or_else(|| self.scalar_type(&key).map(Elements::Scalar))
                    .ok_or_else(|| error(*pos, format!("Unknown LIST type '{name}'")))?;
                Ok((element, Some(capacity)))
            }
            _ => Err(error(
                span,
                "LIST expects a capacity or a type with an optional capacity",
            )),
        }
    }

    pub(super) fn charge_cells(&mut self, n: usize, span: Span) -> Result<(), FormulaError> {
        self.lists.cells = self.lists.cells.saturating_add(n);
        check_cells(self.lists.cells, span)
    }

    pub(super) fn allocate_list(
        &mut self,
        pool: Option<Reg>,
        n: usize,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        self.charge_cells(n, span)?;
        if let Some(pool) = pool {
            self.reserve_tree(pool, n, true, span)?;
        }
        let kind = pool.map_or(Kind::Numbers, Kind::References);
        self.emit(
            IrOp::List {
                request: None,
                scope: self.lists.scope,
                grow: false,
                capacity: n,
                kind,
            },
            span,
        )
    }

    pub(super) fn make_intrabar(&mut self, root: Reg, span: Span) -> Result<(), FormulaError> {
        if matches!(self.lists.scalars.get(&root), Some(Scalar::Handle(_)))
            || self
                .list_pool(root)
                .is_some_and(|p| self.records.has_drawing_handles(p))
        {
            return Err(error(
                span,
                "Drawing references and records containing them cannot persist in VARIP",
            ));
        }
        let IrOp::List {
            capacity,
            kind,
            grow,
            request,
            scope,
        } = self.ops[root as usize]
        else {
            unreachable!("list root")
        };
        let kind = match kind {
            Kind::Numbers => Kind::Intrabar,
            Kind::Intrabar | Kind::TickReferences(_) => return Ok(()),
            Kind::References(pool) => {
                // The committed handles must remain valid for rollback.
                // A live update can replace every one with a distinct row.
                self.reserve_tree(pool, capacity, false, span)?;
                Kind::TickReferences(pool)
            }
            _ => return Err(error(span, "VARIP requires a mutable LIST")),
        };
        self.ops[root as usize] = IrOp::List {
            capacity,
            kind,
            grow,
            request,
            scope,
        };
        Ok(())
    }

    pub(super) fn record_slot(
        &mut self,
        pool: Reg,
        intrabar: bool,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let root = self.list_storage(Elements::Record(pool), 1, intrabar, span)?;
        self.lists.retained.insert(root);
        Ok(root)
    }

    pub(super) fn list_pool(&self, root: Reg) -> Option<Reg> {
        if let Some(&(pool, _)) = self.lists.views.get(&root) {
            return pool;
        }
        match self.ops[root as usize] {
            IrOp::List {
                kind:
                    Kind::References(pool)
                    | Kind::TickReferences(pool)
                    | Kind::ChildRecords { pool, .. },
                ..
            } => Some(pool),
            _ => None,
        }
    }

    fn mutable_scope(&self, root: Reg) -> Option<u16> {
        match self.ops[root as usize] {
            IrOp::List {
                kind:
                    Kind::Numbers
                    | Kind::Intrabar
                    | Kind::References(_)
                    | Kind::TickReferences(_)
                    | Kind::ChildRecords { .. }
                    | Kind::View { .. },
                scope,
                ..
            } => Some(scope),
            _ => None,
        }
    }

    pub(super) fn list_ref(&self, root: Reg) -> ListRef {
        ListRef {
            root,
            version: self.lists.version(root, self.mutable_scope(root)),
        }
    }

    pub(super) fn list_access(
        &mut self,
        root: Reg,
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        // An expression computing the index may itself call a helper which
        // updates this list. Resolve the version only after its evaluation.
        let index = args.get(1).map(|arg| self.compile_expr(arg)).transpose()?;
        self.read_list(root, index, span)
    }

    // Check only explicit reads. Internal probing of a LIST's reserved
    // slots (e.g. a path snapshot) intentionally uses missing values.
    fn check_list_index(
        &mut self,
        root: Reg,
        index: Reg,
        last: bool,
        span: Span,
    ) -> Result<(), FormulaError> {
        use super::LanguageMode;
        if self.mode == LanguageMode::Legacy {
            return Ok(());
        }
        if self.scalars.get(index) != Scalar::Int {
            return Err(error(span, "GET requires an integer index"));
        }
        let kind = if last || self.mode == LanguageMode::PineV6 {
            IndexKind::SignedElement
        } else {
            IndexKind::Element
        };
        self.check_collection_index(root, index, kind, span)
    }

    pub(super) fn check_collection_index(
        &mut self,
        root: Reg,
        index: Reg,
        kind: IndexKind,
        span: Span,
    ) -> Result<(), FormulaError> {
        let when = self.list_guard(span)?;
        self.emit(
            IrOp::Raise {
                when,
                reason: super::RaiseReason::Index {
                    list: self.list_ref(root),
                    index,
                    kind,
                },
                line: span.line as u32,
                column: span.col as u32,
                scope: self.lists.scope,
            },
            span,
        )?;
        Ok(())
    }

    pub(super) fn storage_capacity(&self, root: Reg) -> usize {
        if let Some(&(_, n)) = self.lists.views.get(&root) {
            return n;
        }
        let IrOp::List { capacity, kind, .. } = self.ops[root as usize] else {
            unreachable!("collection root")
        };
        match kind {
            Kind::ChildLists { width } => capacity / (width + 1),
            Kind::ChildRecords { width, .. } => width,
            _ => capacity,
        }
    }

    pub(super) fn read_list(
        &mut self,
        root: Reg,
        index: Option<Reg>,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let reg = self.emit(
            IrOp::ListRead {
                list: self.list_ref(root),
                index,
            },
            span,
        )?;
        if index.is_some() {
            if let Some(&kind) = self.lists.scalars.get(&root) {
                if kind == Scalar::Bool {
                    return self.emit_math_unary(MathUnaryOp::Bool, reg, span);
                }
                return Ok(self.tag(reg, kind));
            }
        }
        Ok(reg)
    }

    pub(super) fn mutate(&mut self, stmt: &Mutation) -> Result<(), FormulaError> {
        let binding = match &stmt.field {
            Some(expr) => Some(self.binding(expr)?),
            None => self.env.get(&stmt.target).cloned(),
        };
        if let Some(Binding::Map(map)) = binding {
            return self
                .map_call(&stmt.name, map, &stmt.args, stmt.span)
                .map(|_| ());
        }
        if matches!(stmt.name.as_str(), "PUT" | "PUTALL") {
            return Err(error(
                stmt.span,
                format!("{} requires a mutable MAP", stmt.name),
            ));
        }
        let Some(Binding::List(root)) = binding else {
            return Err(error(
                stmt.span,
                format!(
                    "{} requires a mutable LIST, got '{}'",
                    stmt.name, stmt.target
                ),
            ));
        };
        let args = &stmt.args;
        let change = match stmt.name.as_str() {
            "PUSH" => Change::Push(self.list_item(root, &args[0])?),
            "SET" => Change::Set(
                self.compile_expr(&args[0])?,
                self.list_item(root, &args[1])?,
            ),
            "REMOVE" => Change::Remove(self.compile_expr(&args[0])?),
            "CLEAR" => Change::Clear,
            "SHIFT" => Change::Shift,
            "POP" => Change::Pop,
            _ => unreachable!("validated statement"),
        };
        self.check_list_edit(root, change, stmt.span)?;
        let guard = self.list_guard(stmt.span)?;
        self.edit_list(root, change, guard, stmt.span)?;
        Ok(())
    }

    pub(super) fn list_kind(&self, root: Reg) -> Option<Scalar> {
        self.lists.scalars.get(&root).copied()
    }

    fn check_list_edit(
        &mut self,
        root: Reg,
        change: Change,
        span: Span,
    ) -> Result<(), FormulaError> {
        use edits::Edit;
        if self.mode != super::LanguageMode::PineV6 {
            return Ok(());
        }
        // Check only user-facing edits. Internal pop/shift operations can
        // deliberately drain a collection during warmup.
        let (index, kind) = match change {
            Change::Pop | Change::Shift => (self.emit_const(0., span)?, IndexKind::Element),
            Change::Array(Edit::Set(i, _) | Edit::Remove(i)) => (i, IndexKind::SignedElement),
            Change::Array(Edit::Insert(i, _)) => (i, IndexKind::SignedInsert),
            Change::Set(i, _) | Change::Remove(i) => (i, IndexKind::Element),
            _ => return Ok(()),
        };
        if self.scalars.get(index) != Scalar::Int {
            return Err(error(span, "Expected an integer collection index"));
        }
        self.check_collection_index(root, index, kind, span)
    }

    pub(super) fn list_item(&mut self, root: Reg, expr: &Expr) -> Result<Reg, FormulaError> {
        if let Some(pool) = self.list_pool(root) {
            let value = self.binding(expr)?;
            if let Binding::Series(r) = value {
                if self.scalars.get(r) == Scalar::Missing {
                    return Ok(r);
                }
            }
            self.record_id(&value, pool, expr.span())
        } else if let Some(&kind) = self.lists.scalars.get(&root) {
            let value = self.scalar_expr(expr)?;
            self.checked_scalar("LIST item", Some(kind), value, expr.span())
        } else {
            self.compile_expr(expr)
        }
    }

    pub(super) fn list_guard(&mut self, span: Span) -> Result<Option<Reg>, FormulaError> {
        Ok(match self.branch_path.as_slice() {
            [] => None,
            [(cond, true)] => Some(*cond),
            _ => {
                let no = self.emit_const(0., span)?;
                let yes = self.emit_const(1., span)?;
                Some(self.guarded_update(no, yes, span)?)
            }
        })
    }

    pub(super) fn edit_list(
        &mut self,
        root: Reg,
        change: Change,
        guard: Option<Reg>,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        if self.lists.read_only.contains(&root) && !matches!(change, Change::DrawingKeys { .. }) {
            return Err(error(
                span,
                "OBJALL is read-only. Use COPY for a mutable list",
            ));
        }
        let next = self.emit(
            IrOp::ListWrite {
                list: self.list_ref(root),
                guard,
                change,
                scope: self.lists.scope,
                deferred: false,
            },
            span,
        )?;
        self.advance_list(root, next);
        Ok(next)
    }

    pub(super) fn advance_list(&mut self, root: Reg, next: Reg) {
        self.lists.versions.insert(root, next);
        if let Some(scope) = self.mutable_scope(root) {
            self.lists.last_edits.insert(scope, next);
        }
    }

    // A mutable shallow copy is refreshed at each active evaluation. Its
    // cells are separate, but a record list retains the same nominal pool.
    pub(super) fn copy_list(&mut self, source: Reg, span: Span) -> Result<Binding, FormulaError> {
        let root =
            self.allocate_list(self.list_pool(source), self.storage_capacity(source), span)?;
        if let Some(&kind) = self.lists.scalars.get(&source) {
            self.lists.scalars.insert(root, kind);
        }
        let guard = self.list_guard(span)?;
        self.edit_list(root, Change::CopyList(self.list_ref(source)), guard, span)?;
        Ok(Binding::List(root))
    }
}
