//! An automatic ID is a typed value, independent of recycling of drawing
//! slots. Each expanded constructor can issue at most one ID per bar. A
//! rollback restores both the pool and all legal references to it.
use super::{
    error, BarField, BinaryOp, Binding, Builder, Compiler, Expr, FormulaError, IrOp, ObjectAction,
    ObjectColumn, ObjectCommand, ObjectStyle, Owners, Reg, Scalar, Span, MAX_COMMANDS,
};

pub(in super::super) fn arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "NEWFILL" => (3, 4),
        "NEWPOLYLINE" => (2, 11),
        "NEWTABLE" => (1, 10),
        "NEWLINE" => (5, 9),
        "NEWBOX" => (5, 18),
        "NEWLABEL" => (3, 15),
        "NEWOBJ" => (2, 16),
        _ => return None,
    })
}

impl Builder {
    pub(in super::super) fn handle_type(&self, key: &str) -> Option<Scalar> {
        let pool = self.pool_index(key)?;
        self.plan.pools[pool]
            .auto_ids
            .then_some(Scalar::handle(pool))
    }

    pub(in super::super) fn handle_name(&self, owners: Owners) -> &str {
        let pool = owners.first();
        if owners.mask().is_some() {
            return self.group_name(pool);
        }
        self.pools
            .iter()
            .find(|(_, id)| **id == pool)
            .expect("declared pool")
            .0
    }

    fn reserve_id(&mut self) -> usize {
        let field = self.plan.columns.len();
        self.plan.columns.push(ObjectColumn::Slot { slot: 0 });
        field
    }
}

impl Compiler<'_> {
    pub(super) fn validate_handle_name(&self, key: &str, span: Span) -> Result<(), FormulaError> {
        if self.declared_scalar_type(key).is_some()
            || self.records.contains(key)
            || self.functions.contains_key(key)
            || super::super::functions::builtin_arity(key).is_some()
            || super::super::functions::forbidden(key)
            || super::queries::arity(key).is_some()
            || super::command_arity(key).is_some()
            || matches!(
                key,
                "LIST"
                    | "COPY"
                    | "LINES"
                    | "BOXES"
                    | "LABELS"
                    | "LINEFILLS"
                    | "POLYLINES"
                    | "TABLES"
                    | "TYPE"
                    | "FN"
                    | "INPUT"
                    | "PARAM"
            )
        {
            return Err(error(
                span,
                "Choose a unique name for this drawing reference type",
            ));
        }
        Ok(())
    }

    pub(super) fn drawing_key_reg(
        &mut self,
        pool: usize,
        expr: &Expr,
    ) -> Result<Reg, FormulaError> {
        if !self.objects.plan.pools[pool].auto_ids {
            return self.compile_expr(expr);
        }
        let r = self.scalar_expr(expr)?;
        self.checked_scalar(
            "Drawing reference",
            Some(Scalar::handle(pool)),
            r,
            expr.span(),
        )
    }

    // Alias identity is the SSA value itself. Never cache by a local name
    // that can be rebound on a later statement or loop expansion.
    pub(super) fn handle_field(&mut self, reg: Reg, span: Span) -> usize {
        if let Some(&field) = self.objects.handle_fields.get(&reg) {
            return field;
        }
        let field = self.event_column(reg, false, span);
        if self.request_loops.open.is_none() {
            self.objects.handle_fields.insert(reg, field);
        }
        field
    }

    pub(super) fn drawing_key_column(
        &mut self,
        pool: usize,
        expr: &Expr,
    ) -> Result<usize, FormulaError> {
        if !self.objects.plan.pools[pool].auto_ids {
            return self.object_key(expr);
        }
        let reg = self.drawing_key_reg(pool, expr)?;
        Ok(self.handle_field(reg, expr.span()))
    }

    pub(in super::super) fn new_drawing(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let Binding::Drawing(pool) = self.binding(&args[0])? else {
            return Err(error(
                args[0].span(),
                format!("{name} expects a drawing collection"),
            ));
        };
        let style = &self.objects.plan.pools[pool];
        if !style.auto_ids {
            return Err(error(
                args[0].span(),
                format!("{name} requires IDS := AUTO on the collection"),
            ));
        }
        match (name, &style.style) {
            ("NEWTABLE", ObjectStyle::Table { .. }) => {
                let key = self.objects.reserve_id();
                let command = self.with_object_names(|c| c.panel_command(pool, key, &args[1..]))?;
                return self.issue_drawing(command, span);
            }
            ("NEWPOLYLINE", ObjectStyle::Polyline { .. }) => {
                let field = self.objects.reserve_id();
                let cmd = self.with_object_names(|c| c.path_command(pool, field, &args[1..]))?;
                return self.issue_drawing(cmd, span);
            }
            ("NEWFILL", ObjectStyle::Linefill { .. }) => {
                let field = self.objects.reserve_id();
                let cmd = self.with_object_names(|c| c.link_command(pool, field, &args[1..]))?;
                return self.issue_drawing(cmd, span);
            }
            ("NEWLINE", ObjectStyle::Line { .. })
            | ("NEWBOX", ObjectStyle::Box { .. })
            | ("NEWLABEL", ObjectStyle::Label { .. })
            | (
                "NEWOBJ",
                ObjectStyle::Line { .. } | ObjectStyle::Box { .. } | ObjectStyle::Label { .. },
            ) => {}
            _ => {
                return Err(error(
                    args[0].span(),
                    format!("Wrong collection type for {name}"),
                ))
            }
        }
        let field = self.objects.reserve_id();
        let cmd = self.with_object_names(|c| {
            c.put_command(pool, field, field, name == "NEWOBJ", &args[1..])
        })?;
        self.issue_drawing(cmd, span)
    }

    pub(in super::super) fn copy_drawing(
        &mut self,
        source: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let Scalar::Handle(owners) = self.scalars.get(source) else {
            unreachable!("typed handle")
        };
        let pool = owners.first();
        if matches!(
            self.objects.plan.pools[pool].style,
            ObjectStyle::Linefill { .. }
        ) {
            return Err(error(span, "Use NEWFILL to link another pair of lines"));
        }
        if matches!(
            self.objects.plan.pools[pool].style,
            ObjectStyle::Table { .. }
        ) {
            return Err(error(span, "Use NEWTABLE to create another table"));
        }
        let key = self.handle_field(source, span);
        let target = self.objects.reserve_id();
        self.issue_drawing(
            ObjectCommand {
                style_code: None,
                yloc_code: None,
                xloc_code: None,
                text_color: None,
                force_overlay: None,
                tooltip: None,
                typography: Default::default(),
                pool,
                owners: owners.mask(),
                when: target,
                action: ObjectAction::Copy { key, target },
                text: None,
                color: None,
                fill: None,
            },
            span,
        )
    }

    fn issue_drawing(&mut self, cmd: ObjectCommand, span: Span) -> Result<Reg, FormulaError> {
        // finish_objects finalizes the shared stride after expansion, or
        // substitutes a per-bar sequence if any constructor repeats.
        let ordinal = self.objects.plan.commands.len() + 1;
        if ordinal > MAX_COMMANDS {
            return Err(error(
                span,
                format!("At most {MAX_COMMANDS} object commands"),
            ));
        }
        let index = self.emit(IrOp::Bar(BarField::BarIndex), span)?;
        let stride = match self.objects.id_stride {
            Some(reg) => reg,
            None => {
                let reg = self.emit_const(f64::from(super::LEGACY_ID_STRIDE), span)?;
                self.objects.id_stride = Some(reg);
                reg
            }
        };
        let base = self.binary_expr(BinaryOp::Mul, index, stride, span)?;
        let seq = self.emit_const(ordinal as f64, span)?;
        let raw = self.binary_expr(BinaryOp::Add, base, seq, span)?;
        self.objects.constructors.push((raw, index, ordinal as u16));
        let field = cmd.when;
        self.objects.event_regs.insert(field, raw);
        let gate = self.list_guard(span)?;
        let accepted = self.edit_owners(cmd, ordinal - 1, gate, span)?;
        let missing = self.emit_const(f64::NAN, span)?;
        let id = self.emit(
            IrOp::If {
                cond: accepted,
                then_r: raw,
                else_r: missing,
            },
            span,
        )?;
        self.tag(id, Scalar::Handle(cmd.sources()));
        // Positive ID doubles as the event guard. Failed creation, a dead
        // copy source, and an inactive branch all publish a missing value.
        self.objects.event_regs.insert(field, id);
        self.objects.plan.commands.push(cmd);
        if self.request_loops.open.is_some() {
            self.objects.repeated_ids = true;
            self.objects.repeated_columns.insert(field);
            self.capture_drawing(ordinal - 1, accepted, span)?;
        } else {
            self.objects.handle_fields.insert(id, field);
            self.objects.issued.insert(field, ordinal as u16);
            self.objects.pending.push((field, id, span));
        }
        self.refresh_drawings(cmd, accepted, span)?;
        Ok(id)
    }
}
