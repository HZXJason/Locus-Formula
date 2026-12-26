//! A nominal type is shared by the compiler, but an object address is
//! local to one evaluator. Carry presence and fields across the boundary
//! and construct a new row only for an available object.
use super::{error, Binding, Compiler, FormulaError, Reg, Span};
use crate::formula::parser::{
    lists::identity::MAX_RETAINED_IDENTITIES,
    lists::queries::{Query, RecordColumn},
    lists::views::Shape,
    lists::{max_list_cells, Change, Elements, Kind, MAX_LIST_CAPACITY},
    maps::Map,
    matrices, BinaryOp, IrOp, MathUnaryOp, Scalar,
};

mod collections;
use collections::Link;

pub(in crate::formula::parser) struct Layout {
    kind: Member,
    columns: usize,
}

enum Member {
    // Also returned as a collection element somewhere in this packet.
    Row(Reg),
    Record {
        pool: Reg,
        members: Vec<Option<Layout>>,
    },
    Collection {
        shape: Shape,
        link: Link,
    },
}

impl Layout {
    fn lower_limit(&self, types: &super::Types) -> usize {
        let Member::Record { pool, ref members } = self.kind else {
            return match self.kind {
                Member::Row(pool) => types.list_limit(pool),
                _ => MAX_LIST_CAPACITY,
            };
        };
        members
            .iter()
            .flatten()
            .fold(types.list_limit(pool), |n, child| {
                n.min(child.lower_limit(types))
            })
    }
}

#[derive(Default)]
struct Seen {
    // The reconstruction loop owns one private destination per child.
    child: Option<(Reg, usize)>,
    records: std::collections::HashMap<Reg, Vec<Reg>>,
    collections: Vec<Binding>,
    rows: std::collections::HashMap<Reg, Vec<Reg>>,
}

pub(super) struct Clock {
    first: usize,
    versions: std::collections::HashMap<Reg, Reg>,
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn enter_record_clock(&mut self, first: usize) {
        let versions = self
            .records
            .schemas
            .keys()
            .filter_map(|&pool| self.lists.versions.remove(&pool).map(|v| (pool, v)))
            .collect();
        self.records.clocks.push(Clock { first, versions });
    }

    // A captured record needs its original initializers. Allocations in
    // the target, even of the same TYPE, have a separate write chain.
    pub(super) fn record_ref(
        &self,
        pool: Reg,
        object: Reg,
    ) -> crate::formula::parser::lists::ListRef {
        let mut list = self.list_ref(pool);
        // A field read in the request may still refer to an object
        // captured from the enclosing clock. Follow its original owner.
        let mut object = object;
        while let IrOp::Field { object: parent, .. } = self.ops[object as usize] {
            object = parent;
        }
        for clock in self.records.clocks.iter().rev() {
            if object as usize >= clock.first {
                break;
            }
            list.version = clock.versions.get(&pool).copied().unwrap_or(pool);
        }
        list
    }

    pub(in crate::formula::parser) fn leave_record_clock(&mut self) {
        let clock = self.records.clocks.pop().expect("record clock");
        for pool in self.records.schemas.keys() {
            self.lists.versions.remove(pool);
        }
        self.lists.versions.extend(clock.versions);
    }

    pub(in crate::formula::parser) fn export_records(
        &mut self,
        values: Vec<Binding>,
        lower: bool,
        span: Span,
    ) -> Result<(Vec<Binding>, Vec<Option<Layout>>), FormulaError> {
        if !values.iter().any(|v| {
            matches!(
                v,
                Binding::Record { .. } | Binding::List(_) | Binding::Matrix(_) | Binding::Map(_)
            )
        }) {
            return Ok((values, Vec::new()));
        }
        let mut seen = Seen::default();
        self.index_record_collections(&values, &mut seen);
        let mut fields = Vec::new();
        let layout = values
            .into_iter()
            .map(|v| self.export_member(v, lower, &mut fields, &mut seen, span))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((fields, layout))
    }

    fn export_member(
        &mut self,
        value: Binding,
        lower: bool,
        fields: &mut Vec<Binding>,
        seen: &mut Seen,
        span: Span,
    ) -> Result<Option<Layout>, FormulaError> {
        // Stop at the packet bound while traversing. A small type DAG
        // can otherwise describe an exponentially larger field tree.
        if fields.len() >= crate::formula::request::MAX_RESULTS {
            return Err(error(span, "Too many REQUEST results (maximum 128)"));
        }
        if let Some(shape) = self.collection_type(&value) {
            let start = fields.len();
            let link = self.export_collection(value, shape, lower, fields, seen, span)?;
            return Ok(Some(Layout {
                kind: Member::Collection { shape, link },
                columns: fields.len() - start,
            }));
        }
        let Binding::Record { pool, id } = value else {
            fields.push(value);
            return Ok(None);
        };
        if seen.rows.contains_key(&pool) {
            // Use the same ordinal encoding for a standalone row of a
            // type also present in a collection, in either tuple order.
            let start = fields.len();
            let list = self.list_storage(Elements::Record(pool), 1, false, span)?;
            self.edit_list(list, Change::Clear, None, span)?;
            self.edit_list(list, Change::Push(id), None, span)?;
            self.export_record_list(list, pool, seen, fields, span)?;
            return Ok(Some(Layout {
                kind: Member::Row(pool),
                columns: fields.len() - start,
            }));
        }
        let schema = &self.records.schemas[&pool];
        if self.records.has_drawing_handles(pool) {
            return Err(error(
                span,
                "REQUEST cannot return records with drawing handles",
            ));
        }
        if schema.fields.iter().any(|f| f.target == Some(pool)) {
            return Err(error(span, "REQUEST cannot return recursive records"));
        }
        let start = fields.len();
        let width = schema.fields.len();
        // A repeated record is encoded as its first occurrence in this
        // return tree. Compare addresses only on their owning clock.
        let previous = seen.records.entry(pool).or_default();
        let mut marker = self.emit_math_unary(MathUnaryOp::Valid, id, span)?;
        for (n, &other) in previous.iter().enumerate().rev() {
            let eq = self.emit(
                IrOp::Binary {
                    op: BinaryOp::Eq,
                    lhs: id,
                    rhs: other,
                },
                span,
            )?;
            let ordinal = self.emit_const((n + 2) as f64, span)?;
            marker = self.emit(
                IrOp::If {
                    cond: eq,
                    then_r: ordinal,
                    else_r: marker,
                },
                span,
            )?;
        }
        previous.push(id);
        fields.push(Binding::Series(marker));
        let mut members = Vec::with_capacity(width);
        for offset in 0..width {
            let reg = self.field_value(pool, id, offset as u16, span)?;
            let field = &self.records.schemas[&pool].fields[offset];
            let member = if let Some(child) = field.target {
                Binding::Record {
                    pool: child,
                    id: reg,
                }
            } else if let Some(shape) = field.shape {
                self.collection_view(shape, reg, false, span)?
            } else {
                Binding::Series(reg)
            };
            members.push(self.export_member(member, lower, fields, seen, span)?);
        }
        Ok(Some(Layout {
            kind: Member::Record { pool, members },
            columns: fields.len() - start,
        }))
    }

    fn export_record_list(
        &mut self,
        list: Reg,
        pool: Reg,
        seen: &mut Seen,
        fields: &mut Vec<Binding>,
        span: Span,
    ) -> Result<(), FormulaError> {
        self.export_row_columns(list, pool, None, seen, fields, span)
    }

    fn export_row_columns(
        &mut self,
        list: Reg,
        pool: Reg,
        parent: Option<(Reg, u16)>,
        seen: &mut Seen,
        fields: &mut Vec<Binding>,
        span: Span,
    ) -> Result<(), FormulaError> {
        let schema = &self.records.schemas[&pool];
        if self.records.has_drawing_handles(pool)
            || schema
                .fields
                .iter()
                .any(|f| f.target == Some(pool) || f.shape.is_some())
        {
            return Err(error(
                span,
                "REQUEST record elements cannot contain recursive fields, collections or drawing handles",
            ));
        }
        let rows = seen.rows.entry(pool).or_default();
        let part = rows.len();
        rows.push(list);
        let records = self.record_ref(pool, list);
        let capacity = self.storage_capacity(list);
        let width = schema.fields.len();
        let mut identity = None;
        for index in 0..=width {
            // Bound expansion of repeated subtrees while traversing.
            if fields.len() >= crate::formula::request::MAX_RESULTS {
                return Err(error(span, "Too many REQUEST results (maximum 128)"));
            }
            let offset = index.checked_sub(1).map(|i| i as u16);
            let field = offset.map(|i| &self.records.schemas[&pool].fields[usize::from(i)]);
            if let Some(child) = field.and_then(|f| f.target) {
                let link = Some((identity.expect("parent ordinal"), offset.unwrap()));
                self.export_row_columns(list, child, link, seen, fields, span)?;
                continue;
            }
            let text = field.is_some_and(|f| f.kind == Some(Scalar::Text));
            let query = Query::Snapshot {
                capacity,
                text,
                column: Some(RecordColumn {
                    parent,
                    records,
                    offset,
                    scope: self.lists.scope,
                    part: part as u16,
                }),
            };
            let reg = self.emit(
                IrOp::ListQuery {
                    list: self.list_ref(list),
                    query,
                },
                span,
            )?;
            if index == 0 {
                identity = Some(reg);
            }
            fields.push(Binding::Series(reg));
        }
        Ok(())
    }

    // Keep all physical columns of a record at the same bound. An
    // overflowing column is missing, never a truncated sequence of rows.
    pub(in crate::formula::parser) fn lower_record_limits(
        &self,
        layout: &[Option<Layout>],
        values: &[Binding],
        target_count: usize,
    ) -> Vec<usize> {
        // All records returned in a tuple share a zip so that a field
        // can reference a sibling object from that same child.
        let mut limit = layout
            .iter()
            .flatten()
            .map(|item| item.lower_limit(&self.records))
            .min()
            .unwrap_or(MAX_LIST_CAPACITY);
        let mut parts = 0;
        let mut cells = 0;
        for value in values {
            if let Binding::List(root) = *value {
                parts += 1;
                cells += self.storage_capacity(root);
            } else if let Binding::Series(reg) = *value {
                if let IrOp::ListQuery {
                    query:
                        Query::Snapshot {
                            capacity,
                            column: Some(column),
                            ..
                        },
                    ..
                } = self.ops[reg as usize]
                {
                    parts += 1;
                    cells += capacity;
                    if column.offset.is_none() {
                        // An ordinal column also needs a typed destination.
                        let pool = column.records.root;
                        parts += 1;
                        cells += capacity * (1 + self.records.schemas[&pool].fields.len());
                        limit = limit.min((self.records.list_limit(pool) / capacity.max(1)).max(1));
                    }
                }
            }
        }
        if parts > 0 {
            // Reserve room for each target, an archive and tick retention.
            // The final combined budget still checks other lists and history.
            let copies = target_count + 3;
            // Enlarging the identity space must not silently enlarge every
            // implicit child buffer. Only explicitly sized records opt in.
            const DEFAULT_LOWER_IDENTITIES: usize = 32_767;
            let explicit = layout.iter().flatten().all(|item| match item.kind {
                Member::Record { pool, .. } | Member::Row(pool) => self.records.bounded(pool),
                Member::Collection { .. } => false,
            });
            let identities = if explicit {
                MAX_RETAINED_IDENTITIES
            } else {
                DEFAULT_LOWER_IDENTITIES
            };
            limit = limit
                .min((identities / (copies * parts)).max(1))
                .min((max_list_cells() / copies / cells.max(1)).max(1));
        }
        let mut limits = Vec::new();
        for item in layout {
            if let Some(item) = item {
                limits.extend(std::iter::repeat_n(limit, item.columns));
            } else {
                limits.push(MAX_LIST_CAPACITY);
            }
        }
        limits
    }

    fn begin_record_list(
        &mut self,
        pool: Reg,
        capacity: usize,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let list = self.growing_list(Elements::Record(pool), capacity, false, span)?;
        self.request_loops
            .record(&self.ops, list as usize, &[list], span)?;
        // The previous list can still be a GC root when this event starts.
        // Reserve bounded construction space in addition to retained rows.
        let mut pending = vec![pool];
        while let Some(next) = pending.pop() {
            if !self.records.bounded(next) {
                self.reserve_records(next, capacity, span)?;
                pending.extend(
                    self.records.schemas[&next]
                        .fields
                        .iter()
                        .filter_map(|f| f.target),
                );
            }
        }
        let guard = self.list_guard(span)?;
        self.edit_list(list, Change::Clear, guard, span)?;
        Ok(list)
    }

    // Reconstruct every object for one intrabar in the same loop body,
    // so the ordinal table is shared within a row and reset on each child.
    fn import_intrabar_records(
        &mut self,
        layout: &[Option<Layout>],
        fields: Vec<Binding>,
        span: Span,
    ) -> Result<Vec<Binding>, FormulaError> {
        let mut fields = fields.into_iter();
        let mut output = Vec::with_capacity(layout.len());
        let mut records = Vec::new();
        let mut columns = Vec::new();
        for item in layout {
            let Some(item) = item else {
                output.push(fields.next().expect("intrabar list"));
                continue;
            };
            let pool = match item.kind {
                Member::Record { pool, .. } | Member::Row(pool) => pool,
                Member::Collection { .. } => unreachable!("lower returns records or scalars"),
            };
            let start = columns.len();
            for field in fields.by_ref().take(item.columns) {
                let Binding::List(root) = field else {
                    unreachable!("intrabar field")
                };
                columns.push(root);
            }
            let list = self.begin_record_list(pool, self.storage_capacity(columns[start]), span)?;
            records.push((item, pool, list, output.len()));
            output.push(Binding::List(list));
        }
        let present = columns[0];
        let capacity = self.storage_capacity(present);
        let len = self.read_list(present, None, span)?;
        self.for_list_index(len, span, |c, i| {
            let mut values = columns
                .iter()
                .map(|&r| c.read_list(r, Some(i), span).map(Binding::Series))
                .collect::<Result<Vec<_>, _>>()?
                .into_iter();
            let mut seen = Seen {
                child: Some((i, capacity)),
                ..Seen::default()
            };
            for &(item, pool, list, _) in &records {
                let record = c.import_member(Some(item), &mut values, &mut seen, span)?;
                let id = c.record_id(&record, pool, span)?;
                c.edit_list(list, Change::Push(id), None, span)?;
            }
            Ok(())
        })?;
        for (_, _, list, pos) in records {
            output[pos] = self.available_record_list(present, list, span)?;
        }
        Ok(output)
    }

    // Only the first occurrence in a call allocates a row. The static
    // ranges are disjoint. A raw indexed read outside the range yields
    // NA, so no missing row can accidentally select the first element.
    fn import_record_list(
        &mut self,
        pool: Reg,
        columns: &[Reg],
        shape: Shape,
        previous: &[Reg],
        child: Option<(Reg, usize)>,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let present = columns[0];
        let width = self.storage_capacity(present);
        let list = if let Some((index, rows)) = child {
            let capacity = width * rows;
            self.reserve_identities(rows, span)?;
            self.charge_cells(capacity, span)?;
            self.reserve_tree(pool, capacity, true, span)?;
            let root = self.emit(
                IrOp::List {
                    request: None,
                    scope: self.lists.scope,
                    grow: false,
                    capacity,
                    kind: Kind::ChildRecords { width, pool, index },
                },
                span,
            )?;
            self.edit_list(root, Change::Clear, None, span)?;
            root
        } else {
            self.begin_record_list(pool, width, span)?
        };
        let base = self.emit_const(RecordColumn::start(previous.len()) as f64, span)?;
        let mut earlier = Vec::new();
        for (part, &other) in previous.iter().enumerate() {
            let start = self.emit_const(RecordColumn::start(part) as f64, span)?;
            earlier.push((other, start));
        }
        let len = self.read_list(present, None, span)?;
        self.for_list_index(len, span, |c, i| {
            let key = c.read_list(present, Some(i), span)?;
            let index = c.binary_expr(BinaryOp::Sub, key, base, span)?;
            let valid = c.binary_expr(BinaryOp::Eq, index, i, span)?;
            let row = columns[1..]
                .iter()
                .map(|&r| c.read_list(r, Some(i), span))
                .collect::<Result<Vec<_>, _>>()?;
            c.branch_path.push((valid, true));
            let record = c.construct(pool, &row, span);
            c.branch_path.pop();
            let id = c.record_id(&record?, pool, span)?;
            let mut prior = c.read_list(list, Some(index), span)?;
            for &(other, start) in &earlier {
                let slot = c.binary_expr(BinaryOp::Sub, key, start, span)?;
                let item = c.read_list(other, Some(slot), span)?;
                prior = c.emit(
                    IrOp::Nz {
                        src: prior,
                        fallback: item,
                    },
                    span,
                )?;
            }
            let id = c.emit(
                IrOp::If {
                    cond: valid,
                    then_r: id,
                    else_r: prior,
                },
                span,
            )?;
            c.edit_list(list, Change::Push(id), None, span)?;
            Ok(())
        })?;
        if matches!(shape, Shape::Matrix(..)) {
            let guard = self.list_guard(span)?;
            // The ordinal column retains the target shape, even for 0 x N.
            let source = self.list_ref(present);
            let rows = self.emit(
                IrOp::MatrixRead {
                    list: source,
                    query: matrices::Query::Rows,
                },
                span,
            )?;
            let cols = self.emit(
                IrOp::MatrixRead {
                    list: source,
                    query: matrices::Query::Columns,
                },
                span,
            )?;
            self.edit_list(
                list,
                Change::Matrix(matrices::Edit::Reshape(rows, cols)),
                guard,
                span,
            )?;
        }
        self.available_record_list(present, list, span)
    }

    fn available_record_list(
        &mut self,
        present: Reg,
        list: Reg,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        // A skipped source yields NA, a valid interval without children
        // yields a present, empty list.
        let available = self.emit_math_unary(MathUnaryOp::Valid, present, span)?;
        let missing = self.typed_constant(f64::NAN, Scalar::Missing, span)?;
        self.select_collection(
            available,
            &Binding::List(list),
            &Binding::Series(missing),
            span,
        )
    }

    pub(in crate::formula::parser) fn import_records(
        &mut self,
        layout: Vec<Option<Layout>>,
        fields: Vec<Binding>,
        lower: bool,
        span: Span,
    ) -> Result<Vec<Binding>, FormulaError> {
        if layout.is_empty() {
            return Ok(fields);
        }
        if lower {
            return self.import_intrabar_records(&layout, fields, span);
        }
        let mut fields = fields.into_iter();
        let mut seen = Seen::default();
        layout
            .iter()
            .map(|item| self.import_member(item.as_ref(), &mut fields, &mut seen, span))
            .collect()
    }

    fn import_member(
        &mut self,
        layout: Option<&Layout>,
        fields: &mut std::vec::IntoIter<Binding>,
        seen: &mut Seen,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let (pool, members) = match layout.map(|item| &item.kind) {
            None => return Ok(fields.next().expect("requested result")),
            Some(Member::Collection { shape, link }) => {
                return self.import_collection(*shape, link, fields, seen, span)
            }
            Some(Member::Row(pool)) => {
                let shape = Shape::List(Elements::Record(*pool), 1);
                let Binding::List(items) = self.import_snapshot(shape, fields, seen, span)? else {
                    unreachable!("one record")
                };
                let zero = self.emit_const(0., span)?;
                let id = self.read_list(items, Some(zero), span)?;
                return Ok(Binding::Record { pool: *pool, id });
            }
            Some(Member::Record { pool, members }) => (*pool, members),
        };
        let marker = fields.next().expect("record marker").scalar(span)?;
        let width = self.records.schemas[&pool].fields.len();
        let mut row = Vec::with_capacity(width);
        for (offset, child) in members.iter().enumerate() {
            let value = self.import_member(child.as_ref(), fields, seen, span)?;
            let field = &self.records.schemas[&pool].fields[offset];
            row.push(if let Some(child) = field.target {
                self.record_id(&value, child, span)?
            } else if let Some(shape) = field.shape {
                self.storage_id(shape, &value, span)?.0
            } else {
                value.scalar(span)?
            });
        }

        // 0 or NA = missing, 1 = new, 2 + i = reuse the i-th instance
        // of this type. Recursive types are rejected on export, so the
        // children never change the order of this pool.
        let previous = seen.records.entry(pool).or_default();
        let fresh = if previous.is_empty() {
            marker
        } else {
            let one = self.emit_const(1., span)?;
            self.emit(
                IrOp::Binary {
                    op: BinaryOp::Eq,
                    lhs: marker,
                    rhs: one,
                },
                span,
            )?
        };
        self.branch_path.push((fresh, true));
        let record = self.construct(pool, &row, span);
        self.branch_path.pop();
        let mut id = self.record_id(&record?, pool, span)?;
        for (i, &earlier) in previous.iter().enumerate() {
            id = self.emit(
                IrOp::Select {
                    index: marker,
                    slot: (i + 2) as u16,
                    selected: earlier,
                    fallback: id,
                },
                span,
            )?;
        }
        previous.push(id);
        Ok(Binding::Record { pool, id })
    }
}
