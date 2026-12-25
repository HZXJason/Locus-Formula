//! Alias groups are local to one returned tuple or one intrabar row.
//! Only ordinals cross clocks. Compare storage identities on the producer
//! and restore links to the corresponding caller-owned snapshots.
use super::{
    BinaryOp, Binding, Compiler, Elements, FormulaError, IrOp, Map, Reg, Seen, Shape, Span,
};

pub(super) enum Link {
    // The same SSA binding needs only one physical snapshot.
    Reuse(usize),
    // A view may alias an earlier import. An empty set needs no tag.
    Candidates(Vec<usize>),
}

fn root(value: &Binding) -> Reg {
    match *value {
        Binding::List(r) | Binding::Matrix(r) => r,
        // MAP keys and values always change owners together.
        Binding::Map(map) => map.values,
        _ => unreachable!("collection"),
    }
}

fn elements(shape: Shape) -> Elements {
    match shape {
        Shape::List(e, _) | Shape::Matrix(e, _) | Shape::Map(_, e, _) => e,
    }
}

impl Compiler<'_> {
    // A record may occur before or after a list containing it. Inspect
    // each schema once before choosing the scalar or row representation.
    pub(super) fn index_record_collections(&self, values: &[Binding], seen: &mut Seen) {
        let mut visited = std::collections::HashSet::new();
        let mut pending = Vec::new();
        let mut visit = |shape: Shape| {
            if let Elements::Record(pool) = elements(shape) {
                seen.rows.entry(pool).or_default();
            }
        };
        for value in values {
            if let Binding::Record { pool, .. } = value {
                pending.push(*pool);
            } else if let Some(shape) = self.collection_type(value) {
                visit(shape);
            }
        }
        while let Some(pool) = pending.pop() {
            if !visited.insert(pool) {
                continue;
            }
            for field in &self.records.schemas[&pool].fields {
                pending.extend(field.target);
                if let Some(shape) = field.shape {
                    visit(shape);
                }
            }
        }
        // A standalone leaf can alias a child several levels inside a
        // collection. Select the same ordinal encoding regardless of order.
        let mut rows: Vec<_> = seen.rows.keys().copied().collect();
        while let Some(pool) = rows.pop() {
            for child in self.records.schemas[&pool]
                .fields
                .iter()
                .filter_map(|f| f.target)
            {
                if let std::collections::hash_map::Entry::Vacant(slot) = seen.rows.entry(child) {
                    slot.insert(Vec::new());
                    rows.push(child);
                }
            }
        }
    }

    pub(super) fn export_collection(
        &mut self,
        value: Binding,
        shape: Shape,
        lower: bool,
        fields: &mut Vec<Binding>,
        seen: &mut Seen,
        span: Span,
    ) -> Result<Link, FormulaError> {
        if let Some(i) = seen.collections.iter().position(|v| *v == value) {
            return Ok(Link::Reuse(i));
        }
        let list = root(&value);
        let mut candidates = Vec::new();
        for (i, prior) in seen.collections.iter().enumerate() {
            if (self.is_view(list) || self.is_view(root(prior)))
                && self
                    .collection_type(prior)
                    .is_some_and(|s| shape.same_kind(s))
            {
                candidates.push(i);
            }
        }
        if !candidates.is_empty() {
            let mut tag = self.emit_const(0., span)?;
            for &i in candidates.iter().rev() {
                let cond = self.emit(
                    IrOp::Binary {
                        op: BinaryOp::Eq,
                        lhs: list,
                        rhs: root(&seen.collections[i]),
                    },
                    span,
                )?;
                let ordinal = self.emit_const((i + 1) as f64, span)?;
                tag = self.emit(
                    IrOp::If {
                        cond,
                        then_r: ordinal,
                        else_r: tag,
                    },
                    span,
                )?;
            }
            fields.push(Binding::Series(tag));
        }
        if let Some(pool) = self.list_pool(list) {
            if let Binding::Map(m) = value {
                fields.push(Binding::List(m.keys));
            }
            self.export_record_list(list, pool, seen, fields, span)?;
        } else if lower {
            // One outer list per physical column. Reassemble each map
            // from the two storage IDs allocated for this child.
            if let Binding::Map(m) = value {
                fields.push(Binding::List(m.keys));
            }
            fields.push(Binding::List(list));
        } else {
            fields.push(value.clone());
        }
        seen.collections.push(value);
        Ok(Link::Candidates(candidates))
    }

    pub(super) fn import_collection(
        &mut self,
        shape: Shape,
        link: &Link,
        fields: &mut std::vec::IntoIter<Binding>,
        seen: &mut Seen,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let candidates = match link {
            Link::Reuse(i) => return Ok(seen.collections[*i].clone()),
            Link::Candidates(indices) => indices,
        };
        let marker = if candidates.is_empty() {
            None
        } else {
            Some(fields.next().expect("collection marker").scalar(span)?)
        };
        let mut value = self.import_snapshot(shape, fields, seen, span)?;
        if let Some(marker) = marker {
            let mut id = self.storage_id(shape, &value, span)?.0;
            for &i in candidates {
                let prior = &seen.collections[i];
                let prior_shape = self.collection_type(prior).expect("prior collection");
                let earlier = self.storage_id(prior_shape, prior, span)?.0;
                let ordinal = self.emit_const((i + 1) as f64, span)?;
                let cond = self.emit(
                    IrOp::Binary {
                        op: BinaryOp::Eq,
                        lhs: marker,
                        rhs: ordinal,
                    },
                    span,
                )?;
                // Ordinary reference joins keep history and VARIP tracking
                // attached to both possible owners, including map halves.
                id = self.emit(
                    IrOp::If {
                        cond,
                        then_r: earlier,
                        else_r: id,
                    },
                    span,
                )?;
            }
            value = self.collection_view(shape, id, false, span)?;
        }
        seen.collections.push(value.clone());
        Ok(value)
    }

    // Lower clocks carry projected columns as per-row ring IDs. Only
    // reconstructed caller handles may be scanned as typed GC roots.
    fn wire_column(
        &mut self,
        value: Binding,
        e: Elements,
        size: usize,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let Binding::Series(id) = value else {
            return Ok(root(&value));
        };
        if matches!(e, Elements::Scalar(_)) {
            self.child_collection_value(id, size);
        }
        Ok(root(&self.collection_view(
            Shape::List(e, size),
            id,
            false,
            span,
        )?))
    }

    pub(super) fn import_snapshot(
        &mut self,
        shape: Shape,
        fields: &mut std::vec::IntoIter<Binding>,
        seen: &mut Seen,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let first = fields.next().expect("collection snapshot");
        let Elements::Record(pool) = elements(shape) else {
            let Binding::Series(id) = first else {
                return Ok(first);
            };
            // A lower request has already materialized a private ring for
            // this row. Carry its width into the reference history.
            let id = if matches!(shape, Shape::Map(..)) {
                let values = fields.next().expect("intrabar map values").scalar(span)?;
                self.map_id(Map { keys: id, values }, span)?
            } else {
                id
            };
            self.child_collection_value(id, shape.capacity());
            return self.collection_view(shape, id, false, span);
        };
        let width = self.records.schemas[&pool].fields.len();
        let size = shape.capacity();
        let (keys, leading) = if let Shape::Map(key, ..) = shape {
            (
                Some(self.wire_column(first, Elements::Scalar(key), size, span)?),
                fields.next().expect("map values"),
            )
        } else {
            (None, first)
        };
        let mut columns = Vec::with_capacity(width + 1);
        columns.push(self.wire_column(leading, Elements::Numeric, size, span)?);
        for i in 0..width {
            // Reconstruct children before constructing parents. A child
            // column stays aligned even when the enclosing row is missing.
            let reg = if let Some(child) = self.records.schemas[&pool].fields[i].target {
                let shape = Shape::List(Elements::Record(child), size);
                root(&self.import_snapshot(shape, fields, seen, span)?)
            } else {
                self.wire_column(
                    fields.next().expect("record field"),
                    Elements::Numeric,
                    size,
                    span,
                )?
            };
            columns.push(reg);
        }
        let previous = seen.rows.entry(pool).or_default();
        let Binding::List(list) =
            self.import_record_list(pool, &columns, shape, previous, seen.child, span)?
        else {
            unreachable!("record list")
        };
        previous.push(list);
        Ok(match shape {
            Shape::Map(..) => Binding::Map(Map {
                keys: keys.expect("map keys"),
                values: list,
            }),
            Shape::Matrix(..) => Binding::Matrix(list),
            Shape::List(..) => Binding::List(list),
        })
    }
}
