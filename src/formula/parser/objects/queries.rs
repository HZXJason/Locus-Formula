//! A drawing normally needs just the chart event stream. Reading a pool
//! materializes that pool alone, using the same ordered operands. These
//! instructions survive projection to a numeric alert without a chart plan.
use super::super::{
    lists::{Change, Kind},
    BarField, Binding, IrOp,
};
use super::{
    error, BinaryOp, Builder, Compiler, Expr, FormulaError, ObjectAction, ObjectColumn,
    ObjectInput, ObjectStyle, Reg, Scalar, Span,
};

/// Only BarTime requires membership in the observed bar history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum Axis {
    BarIndex = 0,
    Timestamp = 1,
    BarTime = 2,
}

impl Axis {
    pub(crate) fn from_code(x: f64) -> Option<Self> {
        match x {
            0. => Some(Self::BarIndex),
            1. => Some(Self::Timestamp),
            2. => Some(Self::BarTime),
            _ => None,
        }
    }
}

pub(crate) const ROW_WIDTH: usize = 9;
pub(crate) const MAX_DRAWING_CELLS: usize = super::MAX_OBJECTS * ROW_WIDTH;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Property {
    Line1,
    Line2,
    X1,
    Y1,
    X2,
    Y2,
    Index1,
    Index2,
    Axis,
    Text,
}

impl Property {
    fn parse(style: &ObjectStyle, expr: &Expr) -> Result<Self, FormulaError> {
        let (name, span) = match expr {
            Expr::Ident(s, at) | Expr::Str(s, at) => (s.to_ascii_uppercase(), *at),
            _ => return Err(error(expr.span(), "GETOBJ expects a property name")),
        };
        if matches!(style, ObjectStyle::Table { .. }) {
            return Err(error(span, "Tables do not expose coordinate properties"));
        }
        if matches!(style, ObjectStyle::Polyline { .. }) {
            return Err(error(span, "Polylines do not expose coordinate properties"));
        }
        if matches!(style, ObjectStyle::Linefill { .. }) {
            return match name.as_str() {
                "LINE1" => Ok(Self::Line1),
                "LINE2" => Ok(Self::Line2),
                _ => Err(error(span, "Line fills expose LINE1 and LINE2")),
            };
        }
        let area = matches!(style, ObjectStyle::Box { .. });
        let label = matches!(style, ObjectStyle::Label { .. });
        Ok(match name.as_str() {
            "XLOC" => Self::Axis,
            "X" if label => Self::X1,
            "Y" if label => Self::Y1,
            "INDEX" if label => Self::Index1,
            "TEXT" if label || area => Self::Text,
            "LEFT" if area => Self::X1,
            "RIGHT" if area => Self::X2,
            "TOP" if area => Self::Y1,
            "BOTTOM" if area => Self::Y2,
            "X1" if !label => Self::X1,
            "Y1" if !label => Self::Y1,
            "X2" if !label => Self::X2,
            "Y2" if !label => Self::Y2,
            "INDEX1" if !label => Self::Index1,
            "INDEX2" if !label => Self::Index2,
            _ => {
                return Err(error(
                    span,
                    format!("Unknown GETOBJ property '{name}' for this collection"),
                ))
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Query {
    Count,
    Key(Reg),
    Exists(Reg),
    Get(Reg, Property),
    Price(Reg, Reg),
}

impl Query {
    pub(crate) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        match self {
            Self::Count => {}
            Self::Key(r) | Self::Exists(r) | Self::Get(r, _) => visit(r),
            Self::Price(key, index) => {
                visit(key);
                visit(index);
            }
        }
    }

    fn scalar(self) -> Scalar {
        match self {
            Self::Exists(_) => Scalar::Bool,
            Self::Get(_, Property::Text) => Scalar::Text,
            Self::Get(_, Property::Y1 | Property::Y2) | Self::Price(..) => Scalar::Float,
            _ => Scalar::Int,
        }
    }
}

// Compact optional inputs keep the largest drawing edit within the size
// of the ordinary IR. The sentinel is outside the register address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Port(Reg);
impl Port {
    pub(crate) fn get(self) -> Option<Reg> {
        (self.0 != Reg::MAX).then_some(self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Edit {
    Create(Reg),
    Touch(Reg),
    Link(Reg, Reg, Reg),
    Put {
        key: Reg,
        time: Reg,
        width: Port,
        extend: Port,
        xloc: Port,
        price: Reg,
        end: Option<[Reg; 2]>,
        text: Port,
        yloc: Port,
    },
    Set {
        key: Reg,
        xloc: Port,
        x1: Port,
        y1: Port,
        x2: Port,
        y2: Port,
        text: Port,
        width: Port,
        dashed: Port,
        above: Port,
        extend: Port,
        label_yloc: Option<Port>,
    },
    Copy(Reg, Reg),
    Delete(Reg),
    Clear,
}

impl Edit {
    pub(crate) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        match self {
            Self::Clear => {}
            Self::Link(key, a, b) => {
                visit(key);
                visit(a);
                visit(b);
            }
            Self::Create(key) | Self::Touch(key) | Self::Delete(key) => visit(key),
            Self::Copy(key, to) => {
                visit(key);
                visit(to);
            }
            Self::Put {
                key,
                time,
                width,
                extend,
                xloc,
                price,
                end,
                text,
                yloc,
            } => {
                visit(key);
                visit(time);
                visit(price);
                if let Some([x, y]) = end {
                    visit(x);
                    visit(y);
                }
                for port in [text, yloc, xloc, width, extend] {
                    if port.get().is_some() {
                        visit(&mut port.0);
                    }
                }
            }
            Self::Set {
                key,
                xloc,
                x1,
                y1,
                x2,
                y2,
                text,
                width,
                dashed,
                above,
                extend,
                label_yloc,
            } => {
                visit(key);
                for port in [xloc, x1, y1, x2, y2, text, width, dashed, above, extend]
                    .into_iter()
                    .chain(label_yloc)
                {
                    if port.get().is_some() {
                        visit(&mut port.0);
                    }
                }
            }
        }
    }

    pub(crate) fn needs_times(self, ops: &[IrOp]) -> bool {
        let lookup = |r: Reg| match ops[r as usize] {
            IrOp::Bar(BarField::Time) => false,
            IrOp::Const(v) if v.value().is_nan() => false,
            _ => true,
        };
        match self {
            Self::Put { time, end, .. } => lookup(time) || end.is_some_and(|[r, _]| lookup(r)),
            Self::Set { x1, x2, .. } => {
                x1.get().is_some_and(lookup) || x2.get().is_some_and(lookup)
            }
            _ => false,
        }
    }
}

pub(in super::super) fn arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "GETOBJ" | "LINEPRICE" => (2, 3),
        "OBJKEY" => (2, 2),
        "OBJEXISTS" => (1, 2),
        "OBJCOUNT" | "OBJALL" => (1, 1),
        _ => return None,
    })
}

impl Builder {
    pub(in super::super) fn pool_index(&self, key: &str) -> Option<usize> {
        self.pools.get(key).copied()
    }

    pub(in super::super) fn pool_capacity(&self, pool: usize) -> usize {
        self.plan.pools[pool].capacity
    }

    pub(in super::super) fn pool_type(&self, pool: usize) -> &'static str {
        match self.plan.pools[pool].style {
            ObjectStyle::Table { .. } => "TABLES",
            ObjectStyle::Polyline { .. } => "POLYLINES",
            ObjectStyle::Box { .. } => "BOXES",
            ObjectStyle::Label { .. } => "LABELS",
            ObjectStyle::Line { .. } => "LINES",
            ObjectStyle::Linefill { .. } => "LINEFILLS",
        }
    }

    // A native read and its chart must observe the same accepted edits,
    // including an anchor that could not be resolved. Keep numeric signals
    // distinct and let the existing flag packer share these event columns.
    pub(super) fn apply_native_gates(&mut self) {
        if self.accepted.is_empty() {
            return;
        }
        for &(cmd, reg, span) in &self.accepted {
            let field = self.plan.columns.len();
            self.plan.commands[cmd].when = field;
            self.plan.columns.push(ObjectColumn::Slot { slot: 0 });
            self.only_conditions.insert(field);
            self.pending.push((field, reg, span));
        }
        self.only_conditions.retain(|&field| {
            if self.plan.commands.iter().any(|c| c.when == field) {
                return true;
            }
            self.plan.columns[field] = ObjectColumn::Literal(0.);
            false
        });
        self.pending
            .retain(|(field, ..)| !matches!(self.plan.columns[*field], ObjectColumn::Literal(_)));
    }
}

impl Compiler<'_> {
    pub(super) fn event_reg(&mut self, field: usize, span: Span) -> Result<Reg, FormulaError> {
        if let Some(&r) = self.objects.event_regs.get(&field) {
            return Ok(r);
        }
        let r = match self.objects.plan.columns[field] {
            ObjectColumn::Input(ObjectInput::Time) => self.emit(IrOp::Bar(BarField::Time), span)?,
            ObjectColumn::Input(ObjectInput::Missing) => self.emit_const(f64::NAN, span)?,
            ObjectColumn::Literal(value) => self.emit_const(value, span)?,
            ObjectColumn::Slot { slot } => match self.objects.pending.iter().find(|e| e.0 == field)
            {
                Some(&(_, r, _)) => r,
                None => self.output_regs[slot],
            },
            ObjectColumn::Flag { .. } | ObjectColumn::Issued { .. } => {
                unreachable!("flags are packed after all statements")
            }
        };
        self.objects.event_regs.insert(field, r);
        Ok(r)
    }

    fn event_port(&mut self, field: Option<usize>, span: Span) -> Result<Port, FormulaError> {
        Ok(Port(match field {
            Some(field) => self.event_reg(field, span)?,
            None => Reg::MAX,
        }))
    }

    fn track_edit(&mut self, index: usize, root: Reg, span: Span) -> Result<Reg, FormulaError> {
        let cmd = self.objects.plan.commands[index];
        let when = self.event_reg(cmd.when, span)?;
        let r = self.native_edit(root, cmd, Some(when), span)?;
        self.objects.accepted.push((index, r, span));
        Ok(r)
    }

    pub(super) fn native_edit(
        &mut self,
        root: Reg,
        cmd: super::ObjectCommand,
        mut guard: Option<Reg>,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        self.sync_fills(cmd.pool, root, span)?;
        if let ObjectAction::Panel { columns, rows, .. } = cmd.action {
            let ObjectStyle::Table {
                columns: max_cols,
                rows: max_rows,
                ..
            } = self.objects.plan.pools[cmd.pool].style
            else {
                unreachable!("table constructor")
            };
            for (field, limit) in [(columns, max_cols), (rows, max_rows)] {
                let Some(col) = field else {
                    continue;
                };
                if matches!(self.objects.plan.columns[col], ObjectColumn::Literal(_)) {
                    continue;
                }
                let x = self.event_reg(col, span)?;
                let a = self.emit_const(1., span)?;
                let b = self.emit_const(limit as f64, span)?;
                let valid = self.emit(IrOp::Between { x, a, b }, span)?;
                guard = Some(match guard {
                    Some(r) => self.binary_expr(BinaryOp::And, r, valid, span)?,
                    None => valid,
                });
            }
        }
        let text = cmd.typography;
        for field in [
            cmd.style_code,
            cmd.yloc_code,
            // Path geometry is chart-only. A bad dynamic axis must still
            // reject the ID before it can evict a live drawing.
            cmd.xloc_code
                .filter(|_| matches!(cmd.action, ObjectAction::Path { .. })),
            text.size,
            text.align,
            text.family,
            text.format,
            text.valign,
            text.wrap,
        ]
        .into_iter()
        .flatten()
        {
            if matches!(self.objects.plan.columns[field], ObjectColumn::Literal(_)) {
                continue;
            }
            // An invalid dynamic shape rejects the whole write, including
            // simultaneous edits to coordinates and text.
            let code = self.event_reg(field, span)?;
            let valid = self.emit_math_unary(super::super::MathUnaryOp::Valid, code, span)?;
            guard = Some(match guard {
                Some(r) => self.binary_expr(BinaryOp::And, r, valid, span)?,
                None => valid,
            });
        }
        let edit = match cmd.action {
            ObjectAction::Grid { key, .. } => Edit::Touch(self.event_reg(key, span)?),
            // A fill stores only the linked IDs. Its color edit has no
            // coordinate system of its own to validate or update.
            ObjectAction::Set { key, .. }
                if matches!(
                    self.objects.plan.pools[cmd.pool].style,
                    ObjectStyle::Linefill { .. }
                ) =>
            {
                Edit::Touch(self.event_reg(key, span)?)
            }
            ObjectAction::Panel { key, .. } | ObjectAction::Path { key, .. } => {
                Edit::Create(self.event_reg(key, span)?)
            }
            ObjectAction::Link { key, first, second } => {
                let a = self.event_reg(first, span)?;
                let b = self.event_reg(second, span)?;
                let live = self.live_pair(cmd.pool, a, b, span)?;
                guard = Some(match guard {
                    None => live,
                    Some(r) => self.binary_expr(BinaryOp::And, r, live, span)?,
                });
                Edit::Link(self.event_reg(key, span)?, a, b)
            }
            ObjectAction::Clear => Edit::Clear,
            ObjectAction::Copy { key, target } => {
                Edit::Copy(self.event_reg(key, span)?, self.event_reg(target, span)?)
            }
            ObjectAction::Delete { key } => Edit::Delete(self.event_reg(key, span)?),
            ObjectAction::Put {
                key,
                time,
                price,
                end,
                width,
                extend,
            } => {
                let text = if cmd.text.is_some() {
                    self.event_port(cmd.text, span)?
                } else {
                    match &self.objects.plan.pools[cmd.pool].style {
                        ObjectStyle::Label { text, .. }
                        | ObjectStyle::Box {
                            text: Some(text), ..
                        } => Port(self.string_literal(&text.clone(), span)?),
                        ObjectStyle::Box { .. } => Port(self.string_literal("", span)?),
                        _ => Port(Reg::MAX),
                    }
                };
                let yloc = match self.objects.plan.pools[cmd.pool].style {
                    ObjectStyle::Label {
                        yloc: Some(mode), ..
                    } if cmd.yloc_code.is_none() => Port(self.emit_const(f64::from(mode), span)?),
                    _ => self.event_port(cmd.yloc_code, span)?,
                };
                Edit::Put {
                    width: self.event_port(width, span)?,
                    extend: self.event_port(extend, span)?,
                    xloc: self.event_port(cmd.xloc_code, span)?,
                    yloc,
                    key: self.event_reg(key, span)?,
                    time: self.event_reg(time, span)?,
                    price: self.event_reg(price, span)?,
                    end: match end {
                        Some([x, y]) => Some([self.event_reg(x, span)?, self.event_reg(y, span)?]),
                        None => None,
                    },
                    text,
                }
            }
            ObjectAction::Set {
                key,
                x1,
                y1,
                x2,
                y2,
                width,
                dashed,
                above,
                extend,
            } => Edit::Set {
                xloc: self.event_port(cmd.xloc_code, span)?,
                key: self.event_reg(key, span)?,
                x1: self.event_port(x1, span)?,
                y1: self.event_port(y1, span)?,
                x2: self.event_port(x2, span)?,
                y2: self.event_port(y2, span)?,
                text: self.event_port(cmd.text, span)?,
                width: self.event_port(width, span)?,
                dashed: self.event_port(dashed, span)?,
                above: self.event_port(above, span)?,
                extend: self.event_port(extend, span)?,
                label_yloc: if matches!(
                    self.objects.plan.pools[cmd.pool].style,
                    ObjectStyle::Label { .. }
                ) {
                    Some(self.event_port(cmd.yloc_code, span)?)
                } else {
                    None
                },
            },
        };
        let pool = &self.objects.plan.pools[cmd.pool];
        let change = Change::Draw {
            edit,
            axis: if pool.timestamp {
                Axis::Timestamp
            } else if pool.index_base.is_some() {
                Axis::BarIndex
            } else {
                Axis::BarTime
            },
            auto_ids: pool.auto_ids,
        };
        self.edit_list(root, change, guard, span)
    }

    pub(in super::super) fn track_last_edit(&mut self, span: Span) -> Result<(), FormulaError> {
        let i = self.objects.plan.commands.len() - 1;
        let command = self.objects.plan.commands[i];
        let accepted = if self.request_loops.open.is_some() || command.owners.is_some() {
            let gate = self.event_reg(command.when, span)?;
            let when = self.edit_owners(command, i, Some(gate), span)?;
            if self.request_loops.open.is_some() {
                self.capture_drawing(i, when, span)?;
            } else {
                self.objects.accepted.push((i, when, span));
            }
            when
        } else if let Some(&root) = self.objects.tracked.get(&command.pool) {
            self.track_edit(i, root, span)?
        } else {
            return Ok(());
        };
        self.refresh_drawings(command, accepted, span)
    }

    pub(super) fn drawing_root(&mut self, pool: usize, span: Span) -> Result<Reg, FormulaError> {
        self.drawing_root_before(pool, self.objects.plan.commands.len(), span)
    }

    pub(super) fn drawing_root_before(
        &mut self,
        pool: usize,
        before: usize,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        if let Some(&r) = self.objects.tracked.get(&pool) {
            return Ok(r);
        }
        let first = self.ops.len();
        let capacity = self.objects.plan.pools[pool].capacity * ROW_WIDTH;
        let root = self.emit(
            IrOp::List {
                request: None,
                scope: self.lists.scope,
                grow: false,
                capacity,
                kind: Kind::Drawing,
            },
            span,
        )?;
        self.objects.tracked.insert(pool, root);
        for i in 0..before {
            if self.objects.plan.commands[i].pool == pool {
                self.track_edit(i, root, span)?;
            }
        }
        // Lazy tracking must materialize the prefix even when a loop is skipped.
        self.request_loops.record(&self.ops, first, &[], span)?;
        Ok(root)
    }

    pub(in super::super) fn read_drawing(
        &mut self,
        key: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        if matches!(
            (key, args.len()),
            ("GETOBJ" | "LINEPRICE", 2) | ("OBJEXISTS", 1)
        ) {
            let (id, owners) = self.drawing_reference(key, &args[0])?;
            let pool = owners.first();
            let query = match key {
                "GETOBJ" => Query::Get(
                    id,
                    Property::parse(&self.objects.plan.pools[pool].style, &args[1])?,
                ),
                "OBJEXISTS" => Query::Exists(id),
                _ if self.objects.pool_type(pool) == "LINES" => {
                    Query::Price(id, self.compile_expr(&args[1])?)
                }
                _ => return Err(error(span, "LINEPRICE expects a line reference")),
            };
            return self.read_owners(owners, query, span);
        }
        let Binding::Drawing(pool) = self.binding(&args[0])? else {
            return Err(error(
                args[0].span(),
                format!("{key} expects a drawing collection"),
            ));
        };
        let query = match key {
            "OBJCOUNT" => Query::Count,
            "OBJKEY" => Query::Key(self.compile_expr(&args[1])?),
            "OBJEXISTS" => Query::Exists(self.drawing_key_reg(pool, &args[1])?),
            "GETOBJ" => {
                let prop = Property::parse(&self.objects.plan.pools[pool].style, &args[2])?;
                Query::Get(self.drawing_key_reg(pool, &args[1])?, prop)
            }
            "LINEPRICE" => {
                if self.objects.pool_type(pool) != "LINES" {
                    return Err(error(span, "LINEPRICE expects a LINES collection"));
                }
                Query::Price(
                    self.drawing_key_reg(pool, &args[1])?,
                    self.compile_expr(&args[2])?,
                )
            }
            _ => unreachable!("checked drawing query"),
        };
        self.drawing_query(pool, query, span)
    }

    pub(in super::super) fn drawing_query(
        &mut self,
        pool: usize,
        query: Query,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let root = self.drawing_root(pool, span)?;
        self.sync_fills(pool, root, span)?;
        let r = self.emit(
            IrOp::DrawingRead {
                list: self.list_ref(root),
                query,
            },
            span,
        )?;
        let group = &self.objects.plan.pools[pool];
        let kind = match (query, &group.style) {
            (Query::Key(_), _) if group.auto_ids => Scalar::handle(pool),
            (Query::Get(_, prop @ (Property::Line1 | Property::Line2)), style) => {
                let pair = style.line_sources().expect("checked line fill property");
                Scalar::Handle(pair[usize::from(matches!(prop, Property::Line2))])
            }
            _ => query.scalar(),
        };
        Ok(self.tag(r, kind))
    }
}
