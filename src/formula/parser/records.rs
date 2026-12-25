//! Nominal record types. A handle is internal to the typed compiler and
//! cannot flow into arithmetic, plots or untyped storage. Aliases carry the
//! same handle, including handles returned from a function or a typed list.
use super::{
    functions::{builtin_arity, forbidden},
    lists::{Change, Kind},
    Binding, Compiler, Expr, FormulaError, IrOp, Parser, Reg, Scalar, Span, TokenKind, UnaryOp,
};
use std::collections::{HashMap, HashSet};
mod requests;

const MAX_FIELDS: usize = u128::BITS as usize;
const DEFAULT_RECURSIVE_ROWS: usize = 32;

#[derive(Clone, Copy)]
pub(super) struct Point {
    pub index: Reg,
    pub time: Reg,
    pub price: Reg,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub(super) struct Declaration {
    name: String,
    fields: Vec<Field>,
    capacity: Option<usize>,
    span: Span,
}

#[derive(Debug, Clone)]
struct Field {
    name: String,
    // Without a type annotation, preserve legacy numeric (including 0/1) fields.
    kind: Option<Scalar>,
    // Nominal pool of a referenced object. Its numeric address stays private.
    target: Option<Reg>,
    shape: Option<super::lists::views::Shape>,
    parameters: Option<Vec<Expr>>,
    intrabar: bool,
    unresolved: Option<(String, Span)>,
    default: Option<Expr>,
}

#[derive(Debug, Clone)]
pub(super) struct Update {
    pub base: Expr,
    field: String,
    pub value: Expr,
    op: Option<super::BinaryOp>,
    span: Span,
}

fn error(span: Span, message: impl Into<String>) -> FormulaError {
    FormulaError::new(message, span.line, span.col)
}

#[derive(Default)]
pub(super) struct Types {
    names: HashMap<String, Reg>,
    schemas: HashMap<Reg, Declaration>,
    defaults: HashMap<Reg, Vec<Reg>>,
    with_drawings: HashSet<Reg>,
    // Upper bound for rows still reachable after collection. Constructors
    // have separate workspace and do not all need persistent children.
    stored: HashMap<Reg, usize>,
    tick_rows: HashMap<Reg, usize>,
    loop_pools: HashSet<Reg>,
    clocks: Vec<requests::Clock>,
}

impl Types {
    pub(super) fn list_limit(&self, pool: Reg) -> usize {
        let schema = &self.schemas[&pool];
        schema
            .capacity
            .unwrap_or(10_000)
            .min(super::lists::MAX_LIST_CAPACITY)
    }

    pub(super) fn bounded(&self, pool: Reg) -> bool {
        self.schemas
            .get(&pool)
            .is_some_and(|s| s.capacity.is_some())
    }

    pub(super) fn name(&self, pool: Reg) -> &str {
        &self.schemas[&pool].name
    }

    pub(super) fn pool(&self, name: &str) -> Option<Reg> {
        self.names.get(name).copied()
    }

    pub(super) fn contains(&self, name: &str) -> bool {
        self.names.contains_key(name)
    }

    pub(super) fn has_drawing_handles(&self, pool: Reg) -> bool {
        self.with_drawings.contains(&pool)
    }

    pub(super) fn arity(&self, name: &str) -> Option<usize> {
        if name == "COPY" {
            return Some(1);
        }
        self.pool(name).map(|pool| self.schemas[&pool].fields.len())
    }

    // Validate the layout before evaluating arguments. Return offsets in
    // source order so mutations in helper calls retain their original order.
    pub(super) fn arguments<'a>(
        &self,
        pool: Reg,
        args: &'a [Expr],
        span: Span,
    ) -> Result<Vec<(usize, &'a Expr)>, FormulaError> {
        let width = self.schemas[&pool].fields.len();
        if args.len() > width {
            return Err(error(
                span,
                format!("TYPE expects {width} argument(s) at most"),
            ));
        }
        let mut used = [false; MAX_FIELDS];
        let mut named = false;
        let mut fields = Vec::with_capacity(args.len());
        for (index, arg) in args.iter().enumerate() {
            let (slot, value) = match arg {
                Expr::Named { name, value, span } => {
                    named = true;
                    (self.field(pool, name, *span)? as usize, value.as_ref())
                }
                _ if named => {
                    return Err(error(arg.span(), "Positional argument after a named field"))
                }
                _ => (index, arg),
            };
            if used[slot] {
                return Err(error(
                    arg.span(),
                    format!(
                        "Duplicate value for field '{}'",
                        self.schemas[&pool].fields[slot].name
                    ),
                ));
            }
            used[slot] = true;
            fields.push((slot, value));
        }
        Ok(fields)
    }

    pub(super) fn sort_field(
        &self,
        pool: Reg,
        index: Option<usize>,
        name: Option<&str>,
        span: Span,
    ) -> Result<(u16, Scalar), FormulaError> {
        let offset = match name {
            Some(name) => usize::from(self.field(pool, &name.to_ascii_uppercase(), span)?),
            None => index.ok_or_else(|| error(span, "Expected a constant field index or name"))?,
        };
        let field = self.schemas[&pool]
            .fields
            .get(offset)
            .ok_or_else(|| error(span, "Field index outside TYPE declaration"))?;
        if field.target.is_some() || field.shape.is_some() {
            return Err(error(span, "Cannot sort by a reference"));
        }
        Ok((offset as u16, field.kind.unwrap_or(Scalar::Float)))
    }

    fn field(&self, pool: Reg, name: &str, span: Span) -> Result<u16, FormulaError> {
        let decl = &self.schemas[&pool];
        let builtin;
        let name = if decl.name == super::objects::port::POINT {
            builtin = super::mode::public_name(name).to_ascii_uppercase();
            builtin.as_str()
        } else {
            name
        };
        decl.fields
            .iter()
            .position(|f| f.name == name)
            .map(|i| i as u16)
            .ok_or_else(|| {
                error(
                    span,
                    format!("Unknown field '{name}' on TYPE '{}'", decl.name),
                )
            })
    }
}

impl Parser {
    pub(super) fn record_ident(&mut self) -> Result<(String, Span), FormulaError> {
        let tok = self.advance();
        match tok.kind {
            TokenKind::Ident(name) => Ok((name.to_ascii_uppercase(), tok.span)),
            _ => Err(error(tok.span, "Expected a type or field name")),
        }
    }

    pub(super) fn parse_record(&mut self) -> Result<Declaration, FormulaError> {
        self.advance(); // TYPE
        let (name, span) = self.record_ident()?;
        let open = self.advance().span;
        let mut fields = Vec::new();
        loop {
            self.skip_newlines();
            // A bare field named VARIP remains legal. A modifier precedes
            // an explicit type and its field name.
            let intrabar = self.at_word("VARIP")
                && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
                && matches!(
                    self.peek_at(2).kind,
                    TokenKind::Ident(_) | TokenKind::LParen
                );
            if intrabar {
                self.advance();
            }
            let (first, at) = self.record_ident()?;
            let parameters = if self.peek().kind == TokenKind::LParen {
                let open = self.advance().span;
                Some(self.parse_call_args(open)?)
            } else {
                None
            };
            let (unresolved, field) =
                if parameters.is_some() || matches!(self.peek().kind, TokenKind::Ident(_)) {
                    (Some((first, at)), self.record_ident()?.0)
                } else {
                    (None, first)
                };
            if fields.iter().any(|f: &Field| f.name == field) {
                return Err(error(at, format!("Duplicate field '{field}'")));
            }
            if fields.len() >= MAX_FIELDS {
                return Err(error(
                    at,
                    format!("TYPE allows at most {MAX_FIELDS} fields"),
                ));
            }
            let default = if self.peek().kind == TokenKind::Eq {
                self.advance();
                self.skip_newlines();
                Some(self.parse_expr()?)
            } else {
                None
            };
            fields.push(Field {
                name: field,
                kind: None,
                target: None,
                shape: None,
                parameters,
                intrabar,
                unresolved,
                default,
            });
            self.skip_newlines();
            if self.peek().kind != TokenKind::Comma {
                break;
            }
            self.advance();
        }
        self.expect_rparen(open)?;
        let capacity = if self.at_word("CAPACITY") && self.peek_at(1).kind == TokenKind::LParen {
            self.advance();
            let open = self.advance().span;
            let size = self.parse_expr()?;
            self.expect_rparen(open)?;
            let n = super::eval_const_number(&size)?;
            if n.fract() != 0. || !(1.0..=super::lists::max_list_cells() as f64).contains(&n) {
                return Err(error(
                    size.span(),
                    "Record CAPACITY requires a positive constant integer within the collection budget",
                ));
            }
            Some(n as usize)
        } else {
            None
        };
        Ok(Declaration {
            name,
            fields,
            capacity,
            span,
        })
    }

    // Distinguish a.b.method(...) without consuming the receiver.
    pub(super) fn is_method_statement(&self) -> bool {
        if !matches!(self.peek().kind, TokenKind::Ident(_)) {
            return false;
        }
        let mut i = 1;
        while self.peek_at(i).kind == TokenKind::Dot
            && matches!(self.peek_at(i + 1).kind, TokenKind::Ident(_))
        {
            i += 2;
        }
        i > 1 && self.peek_at(i).kind == TokenKind::LParen
    }

    pub(super) fn parse_method_statement(&mut self) -> Result<Expr, FormulaError> {
        let expr = self.parse_expr()?;
        if !matches!(&expr,Expr::Call{name,..} if name.starts_with('.')) {
            return Err(error(expr.span(), "Expected a method call"));
        }
        Ok(expr)
    }

    pub(super) fn is_field_update(&self) -> bool {
        // Look through receiver calls, named arguments and history indices
        // without parsing or evaluating them twice. Only a final .field
        // followed by an assignment is a write.
        if !matches!(self.peek().kind, TokenKind::Ident(_)) {
            return false;
        }
        let mut i = 1;
        let mut field = false;
        loop {
            match self.peek_at(i).kind {
                TokenKind::Dot if matches!(self.peek_at(i + 1).kind, TokenKind::Ident(_)) => {
                    i += 2;
                    field = true;
                }
                TokenKind::LParen | TokenKind::LBracket => {
                    let mut depth = 1;
                    i += 1;
                    while depth > 0 {
                        match self.peek_at(i).kind {
                            TokenKind::LParen | TokenKind::LBracket => depth += 1,
                            TokenKind::RParen | TokenKind::RBracket => depth -= 1,
                            TokenKind::Eof => return false,
                            _ => {}
                        }
                        i += 1;
                    }
                    field = false;
                }
                TokenKind::ColonEq | TokenKind::Compound(_) => return field,
                _ => return false,
            }
        }
    }

    pub(super) fn parse_field_update(&mut self) -> Result<Update, FormulaError> {
        let Expr::Field { base, field, span } = self.parse_primary()? else {
            return Err(error(self.peek().span, "Expected a record field"));
        };
        let op = match self.advance().kind {
            TokenKind::Compound(op) => Some(op),
            TokenKind::ColonEq => None,
            _ => return Err(error(span, "Expected field assignment")),
        };
        self.skip_newlines();
        let value = self.parse_expr()?;
        Ok(Update {
            op,
            base: *base,
            field,
            span,
            value,
        })
    }
}

impl Binding {
    pub(super) fn scalar(&self, span: Span) -> Result<Reg, FormulaError> {
        match *self {
            Self::Series(reg) => Ok(reg),
            Self::Record { .. } => Err(error(span, "Read a numeric field of the record")),
            Self::Drawing(_) => Err(error(
                span,
                "Drawing collection is not a number, use GETOBJ",
            )),
            Self::List(_) => Err(error(span, "Use GET or LEN to read LIST")),
            Self::Map(_) => Err(error(span, "Use GET or LEN to read MAP")),
            Self::Matrix(_) => Err(error(span, "Use .GET(row,column) to read MATRIX")),
            Self::Array(_) => Err(error(span, "Use GET or LEN to read ARRAY")),
        }
    }
}

impl Compiler<'_> {
    pub(super) fn declare_record(&mut self, mut decl: Declaration) -> Result<(), FormulaError> {
        let name = &decl.name;
        if self.records.contains(name)
            || self.objects.handle_type(name).is_some()
            || self.enums.kind(name).is_some()
            || self.functions.contains_key(name)
            || forbidden(name)
            || builtin_arity(name).is_some()
            || matches!(
                name.as_str(),
                "FN" | "TYPE"
                    | "NOT"
                    | "AND"
                    | "OR"
                    | "COPY"
                    | "LIST"
                    | "ARRAY"
                    | "INPUT"
                    | "PARAM"
                    | "LINES"
                    | "BOXES"
                    | "LABELS"
                    | "LINEFILLS"
                    | "POLYLINES"
                    | "TABLES"
            )
        {
            return Err(error(
                decl.span,
                format!("Reserved or duplicate TYPE '{name}'"),
            ));
        }
        // Compile defaults in declaration scope. Market inputs remain SSA
        // reads of the current bar, including at a later first VAR activation.
        let mut defaults = Vec::with_capacity(decl.fields.len());
        let mut missing = None;
        let mut contains_drawing = false;
        let mut recursive = 0u128;
        for (index, field) in decl.fields.iter_mut().enumerate() {
            if let Some((ty, at)) = field.unresolved.take() {
                if let Some(args) = field.parameters.take() {
                    field.shape = Some(self.collection_shape(&ty, &args, at)?);
                } else if let Some(kind) = self.scalar_type(&ty) {
                    field.kind = Some(kind);
                } else if ty == *name {
                    // The pool address is known only after all defaults have
                    // compiled. Check these fields as references in the meantime.
                    recursive |= 1 << index;
                } else {
                    field.target = Some(self.records.pool(&ty).ok_or_else(|| {
                        error(at, format!("Unknown field type '{ty}'. Declare child types before their owners"))
                    })?);
                }
            }
            let drawing = matches!(field.kind, Some(Scalar::Handle(_)))
                || field.shape.is_some_and(|shape| shape.has_drawings(self))
                || field
                    .target
                    .is_some_and(|pool| self.records.has_drawing_handles(pool));
            contains_drawing |= drawing;
            if field.intrabar && drawing {
                return Err(error(
                    decl.span,
                    "Drawing references cannot be VARIP fields",
                ));
            }
            let value = match &field.default {
                None if field.kind == Some(Scalar::Bool) => {
                    self.typed_constant(0., Scalar::Bool, decl.span)?
                }
                None => match missing {
                    Some(reg) => reg,
                    None => {
                        let reg = self.emit_const(f64::NAN, decl.span)?;
                        missing = Some(reg);
                        reg
                    }
                },
                Some(expr) => {
                    // compile_node resolves identifiers only against builtins,
                    // never against the caller's local environment.
                    match expr {
                        Expr::Number(..) | Expr::Str(..) | Expr::Color(..) | Expr::Ident(..) => {}
                        Expr::Field { base, field, span }
                            if self.enums.member(base, field, *span)?.is_some() => {}
                        Expr::Unary {
                            op: UnaryOp::Neg,
                            expr,
                            ..
                        } if matches!(**expr, Expr::Number(..)) => {}
                        _ => {
                            return Err(error(
                                expr.span(),
                                "A field default must be a literal or a built-in variable",
                            ))
                        }
                    }
                    let reg = self.compile_node(expr)?;
                    if field.target.is_some()
                        || field.shape.is_some()
                        || recursive & (1 << index) != 0
                    {
                        if self.scalars.get(reg) != Scalar::Missing {
                            return Err(error(
                                expr.span(),
                                "A record field can only default to NA",
                            ));
                        }
                        reg
                    } else {
                        self.checked_scalar(&field.name, field.kind, reg, expr.span())?
                    }
                }
            };
            defaults.push(value);
        }
        let tick_fields = decl
            .fields
            .iter()
            .enumerate()
            .fold(0u128, |mask, (offset, field)| {
                mask | (u128::from(field.intrabar) << offset)
            });
        if contains_drawing && recursive & tick_fields != 0 {
            return Err(error(
                decl.span,
                "Drawing references cannot be VARIP fields",
            ));
        }
        let kind = Kind::Records {
            width: decl.fields.len() as u16,
            tick_fields,
        };
        let pool = self.emit(
            IrOp::List {
                request: None,
                scope: self.lists.scope,
                capacity: 0,
                kind,
                grow: true,
            },
            decl.span,
        )?;
        if contains_drawing {
            self.records.with_drawings.insert(pool);
        }
        if recursive != 0 {
            decl.capacity.get_or_insert(DEFAULT_RECURSIVE_ROWS);
            for (offset, field) in decl.fields.iter_mut().enumerate() {
                if recursive & (1 << offset) != 0 {
                    field.target = Some(pool);
                }
            }
        }
        let capacity = decl.capacity;
        let span = decl.span;
        self.records.names.insert(name.clone(), pool);
        self.records.schemas.insert(pool, decl);
        self.records.defaults.insert(pool, defaults);
        if let Some(rows) = capacity {
            // One bounded arena for this type, including committed,
            // intrabar and newly allocated rows. Reaching it through a list,
            // a parent or another root must not reserve the graph again.
            self.reserve_records(pool, rows, span)?;
            self.records.stored.insert(pool, rows);
            self.records.tick_rows.insert(pool, rows);
            let fields = self.records.schemas[&pool].fields.len();
            for i in 0..fields {
                if let Some(child) = self.records.schemas[&pool].fields[i]
                    .target
                    .filter(|c| *c != pool)
                {
                    self.reserve_tree(child, rows, true, span)?;
                    self.reserve_tree(child, rows, false, span)?;
                }
            }
        }
        Ok(())
    }

    // Each committed root can reach a whole tree of distinct objects. A
    // VARIP edge can temporarily keep a second child while its original is
    // still needed for rollback. Tick-only subtrees have no further shadow.
    pub(super) fn reserve_tree(
        &mut self,
        pool: Reg,
        rows: usize,
        committed: bool,
        span: Span,
    ) -> Result<(), FormulaError> {
        let mut todo = vec![(pool, committed)];
        while let Some((parent, stored)) = todo.pop() {
            if self.records.schemas[&parent].capacity.is_some() {
                continue;
            }
            self.reserve_records(parent, rows, span)?;
            if stored {
                *self.records.stored.entry(parent).or_default() += rows;
            } else {
                *self.records.tick_rows.entry(parent).or_default() += rows;
            }
            for f in &self.records.schemas[&parent].fields {
                if let Some(child) = f.target {
                    todo.push((child, stored));
                    if stored && f.intrabar {
                        todo.push((child, false));
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn reserve_collection_fields(
        &mut self,
        mut fields: Vec<(Reg, u16, usize, bool)>,
    ) -> Result<(), FormulaError> {
        // Later types can contain earlier types, never the reverse.
        // Reserving a collection of records can increase the retained
        // row count for a child pool we have not visited yet.
        fields.sort_unstable();
        for (owner, offset, width, indirect) in fields.into_iter().rev() {
            let Some(&rows) = self.records.stored.get(&owner) else {
                continue;
            };
            let decl = &self.records.schemas[&owner];
            let field = &decl.fields[usize::from(offset)];
            let shape = field.shape.expect("collection field").with_capacity(width);
            let tick_rows = self
                .records
                .tick_rows
                .get(&owner)
                .copied()
                .unwrap_or_default()
                + if field.intrabar { rows } else { 0 };
            self.reserve_archive(
                (owner, Some(offset)),
                shape,
                indirect,
                rows,
                tick_rows,
                decl.span,
            )?;
        }
        Ok(())
    }

    // Keep reachable rows and per-event construction space separate. When
    // capacity is explicit the caller has opted into a single bounded pool.
    pub(super) fn mark_loop_records(&mut self, pool: Reg) {
        if !self.records.bounded(pool) {
            self.records.loop_pools.insert(pool);
        }
    }

    // Only after retaining all referenced rows and histories do we know
    // the space available to dynamic constructors. Divide it per type,
    // once per formula, independent of the order of declaration.
    pub(super) fn plan_loop_records(&mut self) -> Result<(), FormulaError> {
        let pools = std::mem::take(&mut self.records.loop_pools);
        if pools.is_empty() {
            return Ok(());
        }
        let cells = (super::lists::max_list_cells() - self.lists.cells) / pools.len();
        for pool in pools {
            let schema = &self.records.schemas[&pool];
            let rows = (cells / schema.fields.len()).min(super::lists::MAX_LIST_CAPACITY);
            if rows == 0 {
                return Err(error(schema.span, "No storage left for runtime records. Reduce retained history or specify TYPE CAPACITY."));
            }
            self.reserve_records(pool, rows, schema.span)?;
        }
        Ok(())
    }

    // A single constructor needs just its own row. Child constructors
    // already paid for theirs, including the untaken arms of branches.
    fn reserve_records(&mut self, pool: Reg, rows: usize, span: Span) -> Result<u16, FormulaError> {
        let width = self.records.schemas[&pool].fields.len();
        let count = width.saturating_mul(rows);
        self.charge_cells(count, span)?;
        let IrOp::List { capacity, .. } = &mut self.ops[pool as usize] else {
            unreachable!()
        };
        *capacity += count;
        Ok(width as u16)
    }

    pub(super) fn record_id(
        &self,
        value: &Binding,
        pool: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        if let Binding::Record { pool: actual, id } = *value {
            if actual == pool {
                return Ok(id);
            }
        }
        Err(error(
            span,
            format!("Expected a '{}' record", self.records.schemas[&pool].name),
        ))
    }

    fn record_expr(&mut self, expr: &Expr) -> Result<(Reg, Reg), FormulaError> {
        match self.binding(expr)? {
            Binding::Record { pool, id } => Ok((pool, id)),
            _ => Err(error(expr.span(), "Expected a record")),
        }
    }

    fn field_arg(&mut self, pool: Reg, offset: usize, expr: &Expr) -> Result<Reg, FormulaError> {
        if let Some(shape) = self.records.schemas[&pool].fields[offset].shape {
            let binding = self.binding(expr)?;
            let (id, _) = self.storage_id(shape, &binding, expr.span())?;
            return Ok(id);
        }
        if let Some(target) = self.records.schemas[&pool].fields[offset].target {
            let value = self.binding(expr)?;
            if let Binding::Series(reg) = value {
                if self.scalars.get(reg) == Scalar::Missing {
                    return Ok(reg);
                }
            }
            return self.record_id(&value, target, expr.span());
        }
        let value = self.scalar_expr(expr)?;
        let field = &self.records.schemas[&pool].fields[offset];
        self.checked_scalar(&field.name.clone(), field.kind, value, expr.span())
    }

    fn initial_values(
        &mut self,
        pool: Reg,
        args: &[Expr],
        span: Span,
    ) -> Result<Vec<Reg>, FormulaError> {
        let supplied = self.records.arguments(pool, args, span)?;
        let mut values = self.records.defaults[&pool].clone();
        for (offset, expr) in supplied {
            values[offset] = self.field_arg(pool, offset, expr)?;
        }
        Ok(values)
    }

    fn field_value(
        &mut self,
        pool: Reg,
        object: Reg,
        offset: u16,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let reg = self.emit(
            IrOp::Field {
                list: self.record_ref(pool, object),
                object,
                offset,
            },
            span,
        )?;
        let kind = self.records.schemas[&pool].fields[offset as usize]
            .kind
            .unwrap_or(Scalar::Float);
        Ok(self.tag(reg, kind))
    }

    /// Resolve once, including constructors or a mutating helper. The two
    /// reads must use the same record version before the next argument runs.
    pub(super) fn point_values(
        &mut self,
        expr: &Expr,
        indexed: bool,
    ) -> Result<[Reg; 2], FormulaError> {
        let span = expr.span();
        let (pool, id) = self.record_expr(expr)?;
        self.point_fields(pool, id, indexed, span)
    }

    /// Snapshot both forms before any other argument can mutate this point.
    /// A short record has a missing coordinate on the other axis.
    pub(super) fn variable_point(&mut self, expr: &Expr) -> Result<Point, FormulaError> {
        let span = expr.span();
        let (pool, id) = self.record_expr(expr)?;
        self.variable_point_fields(pool, id, span)
    }

    pub(super) fn variable_point_fields(
        &mut self,
        pool: Reg,
        id: Reg,
        span: Span,
    ) -> Result<Point, FormulaError> {
        let has_time = self.records.field(pool, "TIME", span).is_ok();
        let has_index = self.records.field(pool, "INDEX", span).is_ok();
        let [first, price] = self.point_fields(pool, id, !has_time, span)?;
        let (time, index) = match (has_time, has_index) {
            (true, true) => {
                let offset = self.point_horizontal(pool, true, span)?;
                (first, self.field_value(pool, id, offset, span)?)
            }
            (true, false) => (first, self.emit_const(f64::NAN, span)?),
            _ => (self.emit_const(f64::NAN, span)?, first),
        };
        Ok(Point {
            time,
            index,
            price,
            span,
        })
    }

    fn point_horizontal(&self, pool: Reg, indexed: bool, span: Span) -> Result<u16, FormulaError> {
        let x = if indexed { "INDEX" } else { "TIME" };
        let offset = self.records.field(pool, x, span)?;
        let field = &self.records.schemas[&pool].fields[offset as usize];
        if field.shape.is_some()
            || field.target.is_some()
            || !matches!(field.kind, None | Some(Scalar::Int))
        {
            return Err(error(span, format!("Drawing point {x} expects INT")));
        }
        Ok(offset)
    }

    pub(super) fn point_fields(
        &mut self,
        pool: Reg,
        id: Reg,
        indexed: bool,
        span: Span,
    ) -> Result<[Reg; 2], FormulaError> {
        let horizontal = self.point_horizontal(pool, indexed, span)?;
        let price = self.point_price(pool, span)?;
        Ok([
            self.field_value(pool, id, horizontal, span)?,
            self.field_value(pool, id, price, span)?,
        ])
    }

    fn point_price(&self, pool: Reg, span: Span) -> Result<u16, FormulaError> {
        let price = self.records.field(pool, "PRICE", span)?;
        let fields = &self.records.schemas[&pool].fields;
        if fields[price as usize].shape.is_some()
            || fields[price as usize].target.is_some()
            || !matches!(
                fields[price as usize].kind,
                None | Some(Scalar::Float | Scalar::Int)
            )
        {
            return Err(error(span, "Drawing point PRICE expects a numeric field"));
        }
        Ok(price)
    }

    // Snapshot before a later argument can edit a point. With a series
    // XLOC the axis is not known yet, so retain both coordinates.
    pub(super) fn path_snapshot(
        &mut self,
        list: Reg,
        pool: Reg,
        indexed: bool,
        dual: bool,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let has_index = self.records.field(pool, "INDEX", span).is_ok();
        let has_time = self.records.field(pool, "TIME", span).is_ok();
        let x = if dual && !has_index && has_time {
            None
        } else {
            Some(self.point_horizontal(pool, dual || indexed, span)?)
        };
        let time = if dual && has_time {
            Some(self.point_horizontal(pool, false, span)?)
        } else {
            None
        };
        let price = self.point_price(pool, span)?;
        let when = self.list_guard(span)?;
        let query = super::lists::queries::Query::Path {
            records: self.list_ref(pool),
            x,
            time,
            price,
            dual,
            when,
        };
        let r = self.emit(
            IrOp::ListQuery {
                list: self.list_ref(list),
                query,
            },
            span,
        )?;
        Ok(self.tag(r, Scalar::Text))
    }

    pub(super) fn read_field(
        &mut self,
        base: &Expr,
        name: &str,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        if !matches!(base,Expr::Ident(key,_) if matches!(self.env.get(&key.to_ascii_uppercase()),Some(Binding::Record{..})))
        {
            if let Some((id, ordinal)) = self.enums.member(base, name, span)? {
                return self
                    .typed_constant(f64::from(ordinal), Scalar::Enum(id), span)
                    .map(Binding::Series);
            }
            if let Expr::Ident(key, _) = base {
                let ns = key.to_ascii_uppercase();
                if !self.env.contains_key(&ns) {
                    if let Some(reg) = self.standard_field(&ns, name, span)? {
                        return Ok(Binding::Series(reg));
                    }
                    if ns == "TA" {
                        return self.ta_field(name, span).map(Binding::Series);
                    }
                    if name == "ALL" && self.drawing_member(&ns).is_some() {
                        return self.drawing_array(&ns, span);
                    }
                    if ns == "CURRENCY" {
                        let value = super::context::currency_constant(name, span)?;
                        return self.string_literal(&value, span).map(Binding::Series);
                    }
                    if ns == "ADJUSTMENT" {
                        let value = super::tickers::adjustment(name, span)?;
                        return self.string_literal(value, span).map(Binding::Series);
                    }
                    if ns == "SESSION" {
                        return self.session_member(name, span).map(Binding::Series);
                    }
                    if let Some(field) = super::DisplayField::parse(&ns, name) {
                        return self
                            .emit(IrOp::Bar(super::BarField::Display(field, None)), span)
                            .map(Binding::Series);
                    }
                    if let Some(attr) = super::context::Property::parse(&ns, name, span)? {
                        return self
                            .emit(IrOp::Bar(super::BarField::Property(attr)), span)
                            .map(Binding::Series);
                    }
                }
            }
            if matches!(base, Expr::Ident(key, _) if key.eq_ignore_ascii_case("BARSTATE"))
                && !self.env.contains_key("BARSTATE")
            {
                let flag = super::BarStatus::parse(name, span)?;
                return self
                    .emit(IrOp::Bar(super::BarField::State(flag)), span)
                    .map(Binding::Series);
            }
        }
        let (pool, id) = self.record_expr(base)?;
        let field = self.records.field(pool, name, span)?;
        let reg = self.field_value(pool, id, field, span)?;
        if let Some(shape) = self.records.schemas[&pool].fields[usize::from(field)].shape {
            // A later assignment through an alias can change what this
            // field returns next bar. Resolve its provenance after lowering.
            return self.collection_view(shape, reg, false, span);
        }
        Ok(
            match self.records.schemas[&pool].fields[usize::from(field)].target {
                Some(target) => Binding::Record {
                    pool: target,
                    id: reg,
                },
                None => Binding::Series(reg),
            },
        )
    }

    pub(super) fn set_field(&mut self, update: &Update) -> Result<(), FormulaError> {
        let (pool, object) = self.record_expr(&update.base)?;
        let offset = self.records.field(pool, &update.field, update.span)?;
        let src = if let Some(op) = update.op {
            let field = &self.records.schemas[&pool].fields[offset as usize];
            if field.target.is_some() || field.shape.is_some() {
                return Err(error(
                    update.span,
                    "Cannot use compound assignment on a reference field",
                ));
            }
            let kind = field.kind;
            let lhs = self.field_value(pool, object, offset, update.span)?;
            let value = self.compound_value(lhs, op, &update.value, update.span)?;
            self.checked_scalar(&update.field, kind, value, update.span)?
        } else {
            self.field_arg(pool, offset as usize, &update.value)?
        };
        let guard = self.list_guard(update.span)?;
        self.edit_list(
            pool,
            Change::SetField {
                object,
                offset,
                src,
                target: self.records.schemas[&pool].fields[offset as usize].target,
                initial: false,
            },
            guard,
            update.span,
        )?;
        Ok(())
    }

    fn construct(
        &mut self,
        pool: Reg,
        values: &[Reg],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let schema = &self.records.schemas[&pool];
        let width = if schema.capacity.is_some() {
            schema.fields.len() as u16
        } else {
            self.reserve_records(pool, 1, span)?
        };
        // Inactive branches must not consume dynamic construction space.
        let guard = self.list_guard(span)?;
        debug_assert_eq!(width as usize, values.len());
        let id = self.edit_list(pool, Change::Allocate(width), guard, span)?;
        for (offset, &src) in values.iter().enumerate() {
            // Fresh rows cannot be observed outside the selected path.
            self.edit_list(
                pool,
                Change::SetField {
                    object: id,
                    offset: offset as u16,
                    src,
                    target: self.records.schemas[&pool].fields[offset].target,
                    initial: true,
                },
                None,
                span,
            )?;
        }
        Ok(Binding::Record { pool, id })
    }

    pub(super) fn missing_pool(&self, name: &str, span: Span) -> Result<Reg, FormulaError> {
        self.records
            .pool(&name.to_ascii_uppercase())
            .ok_or_else(|| error(span, format!("Unknown record type '{name}' in MISSING")))
    }

    // A placeholder carries a type and a missing address. No constructor or
    // field initializer runs, including for a bounded self-referencing type.
    fn missing_reference(&mut self, arg: &Expr, span: Span) -> Result<Binding, FormulaError> {
        let id = self.emit_const(f64::NAN, span)?;
        match arg {
            Expr::Ident(name, at) => Ok(Binding::Record {
                pool: self.missing_pool(name, *at)?,
                id,
            }),
            Expr::Call {
                name,
                args,
                span: at,
            } => {
                let shape = self.collection_shape(&name.to_ascii_uppercase(), args, *at)?;
                self.collection_view(shape, id, true, span)
            }
            _ => Err(error(
                arg.span(),
                "MISSING expects a record or collection type",
            )),
        }
    }

    // Resolve only calls that can produce a typed handle. Scalar builtins
    // continue through the ordinary expression compiler.
    pub(super) fn typed_call(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Option<Binding>, FormulaError> {
        if let Some(pool) = self.records.pool(name) {
            let values = self.initial_values(pool, args, span)?;
            return self.construct(pool, &values, span).map(Some);
        }
        if super::objects::handles::arity(name).is_some() {
            return self
                .new_drawing(name, args, span)
                .map(|r| Some(Binding::Series(r)));
        }
        if name == "OBJALL" {
            return self.all_drawings(&args[0], span).map(Some);
        }
        if super::objects::queries::arity(name).is_some() {
            return self
                .read_drawing(name, args, span)
                .map(|r| Some(Binding::Series(r)));
        }
        if name == "MISSING" && self.scalar_type(name).is_none() {
            return self.missing_reference(&args[0], span).map(Some);
        }
        if name == "COPY" {
            return self.copy_value(&args[0], span).map(Some);
        }
        Ok(None)
    }

    pub(super) fn copy_value(&mut self, expr: &Expr, span: Span) -> Result<Binding, FormulaError> {
        let value = self.binding(expr)?;
        self.copy_binding(value, expr.span(), span)
    }

    fn copy_binding(
        &mut self,
        value: Binding,
        source: Span,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let (pool, id) = match value {
            Binding::Record { pool, id } => (pool, id),
            Binding::List(root) => return self.copy_list(root, span),
            Binding::Map(map) => return self.copy_map(map, span),
            Binding::Matrix(root) => {
                let Binding::List(copy) = self.copy_list(root, span)? else {
                    unreachable!()
                };
                return Ok(Binding::Matrix(copy));
            }
            Binding::Series(r) if matches!(self.scalars.get(r), Scalar::Handle(_)) => {
                return self.copy_drawing(r, span).map(Binding::Series);
            }
            // Fixed ARRAY items are immutable SSA values.
            array @ Binding::Array(_) => return Ok(array),
            _ => {
                return Err(error(
                    source,
                    "Expected a record, LIST, ARRAY or drawing reference to copy",
                ))
            }
        };
        let width = self.records.schemas[&pool].fields.len() as u16;
        let values = (0..width)
            .map(|offset| self.field_value(pool, id, offset, span))
            .collect::<Result<Vec<_>, _>>()?;
        self.construct(pool, &values, span)
    }

    pub(super) fn method_values(
        &mut self,
        member: &str,
        args: &[Expr],
        results: usize,
        span: Span,
    ) -> Result<Vec<Binding>, FormulaError> {
        if super::ta::namespace(args) && !self.env.contains_key("TA") {
            return self.ta_values(member, &args[1..], results, span);
        }
        if let Some(key) = self.security_key(member, args) {
            return self.request_values(key, &args[1..], results, span);
        }
        if let Some(input) = self.feed_arguments(member, args, span, false)? {
            Self::check_results(member, 1, results, span)?;
            return self
                .feed_value(input, span)
                .map(|r| vec![Binding::Series(r)]);
        }
        if let Some(ns) = super::strings::namespace(args).filter(|ns| !self.env.contains_key(*ns)) {
            return self.standard_call(ns, member, &args[1..], results, span);
        }
        if let Some(ns) = super::objects::port::namespace(args)
            .filter(|ns| !self.env.contains_key(ns) && !self.objects.is_pool(ns))
        {
            if results != 1 {
                return Err(error(span, "A drawing method has one result"));
            }
            return self
                .namespace_call(&ns, member, &args[1..], span)
                .map(|r| vec![r]);
        }
        if let Some(call) = self.ticker_call(member, args, span, |_| false)? {
            if results != 1 {
                return Err(error(span, "Instrument function returns one value"));
            }
            return self
                .instrument(call, span)
                .map(|r| vec![Binding::Series(r)]);
        }
        if super::timeframes::namespace(args) && !self.env.contains_key("TIMEFRAME") {
            if results != 1 {
                return Err(error(span, "timeframe conversion returns one value"));
            }
            return self
                .timeframe_call(member, &args[1..], span)
                .map(|r| vec![Binding::Series(r)]);
        }
        // A receiver expression may mutate state. Reuse this binding for both
        // user dispatch and built-ins, including the shallow copy operation.
        let receiver = self.binding(&args[0])?;
        let key = format!("{}{member}", self.binding_type(&receiver));
        // A method declared for a particular pool remains more specific.
        // Typed LIST receivers share a dispatch key. A method declared for
        // a different element type must not hide this list's built-in method.
        if self.functions.get(&key).is_some_and(|defs| {
            defs.iter()
                .any(|def| match (&receiver, def.receiver_element()) {
                    (Binding::List(root), Some(element)) => {
                        self.list_kind(*root) == self.scalar_type(element)
                            && self.list_pool(*root) == self.records.pool(element)
                    }
                    _ => true,
                })
        }) {
            return self.user_values(&key, args, results, span, Some(receiver));
        }
        if let Binding::Series(id) = receiver {
            if let Scalar::Handle(owners) = self.scalars.get(id) {
                let fallback = format!("{}{member}", self.objects.group_name(owners.first()));
                if self.functions.contains_key(&fallback) {
                    return self.user_values(&fallback, args, results, span, Some(receiver));
                }
            }
        }
        let builtin;
        let member = if member.starts_with(".$") {
            builtin = format!(".{}", super::mode::builtin_member(&member[1..]));
            builtin.as_str()
        } else {
            member
        };
        let op = &member[1..];
        let tail = &args[1..];
        if op == "COPY" {
            if !tail.is_empty() || results != 1 {
                return Err(error(
                    span,
                    ".COPY() takes no arguments and returns one record, collection or drawing reference",
                ));
            }
            return Ok(vec![self.copy_binding(receiver, args[0].span(), span)?]);
        }
        if results == 1 {
            let value = match receiver {
                Binding::Series(id)
                    if matches!(self.scalars.get(id), Scalar::Handle(_))
                        && super::objects::port::is_handle_method(op) =>
                {
                    self.handle_method(member, id, tail, span)?
                }
                Binding::List(root) if super::lists::queries::accepts(op, tail.len()) => {
                    self.list_query(root, op, tail, span)?
                }
                Binding::List(root) if super::lists::edits::accepts(op, tail.len()) => {
                    self.list_edit(root, op, tail, span)?
                }
                Binding::Matrix(root) => self.matrix_call(root, op, tail, span)?,
                Binding::Map(map) if super::maps::arity(op).is_some() => {
                    self.map_call(op, map, tail, span)?
                }
                _ => return self.user_values(&key, args, results, span, Some(receiver)),
            };
            return Ok(vec![value]);
        }
        self.user_values(&key, args, results, span, Some(receiver))
    }
}
