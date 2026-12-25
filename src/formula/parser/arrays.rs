//! Each array is a fixed collection of series registers. Array names and
//! constant subscripts disappear during compilation. No per-bar heap storage.
use super::{Compiler, Expr, FormulaError, IrOp, Reg, Scalar, Span};
use std::rc::Rc;

pub(super) const MAX_ITEMS: usize = super::MAX_TUPLE_VALUES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Binding {
    Series(Reg),
    Array(Rc<[Reg]>),
    List(Reg),
    Matrix(Reg),
    Map(super::maps::Map),
    Drawing(usize),
    Record { pool: Reg, id: Reg },
}

impl Compiler<'_> {
    pub(super) fn binding_inner(&mut self, expr: &Expr) -> Result<Binding, FormulaError> {
        if let Expr::History { base, lag, span } = expr {
            return self.history_binding(base, lag, *span, false);
        }
        if let Expr::Field { base, field, span } = expr {
            return self.read_field(base, field, *span);
        }
        if let Expr::Loop(repeat) = expr {
            return repeat.lower(self, 1).map(|mut result| result.remove(0));
        }
        if let Expr::Switch(choice) = expr {
            return self
                .switch_values(choice, 1)
                .map(|mut result| result.remove(0));
        }
        if let Expr::Choice {
            test,
            yes,
            no,
            span,
        } = expr
        {
            return self.choice(test, yes, no, *span);
        }
        if let Expr::Ident(name, _) = expr {
            let key = name.to_ascii_uppercase();
            if let Some(value) = self.env.get(&key) {
                return Ok(value.clone());
            }
            if let Some(pool) = self.objects.pool_index(&key) {
                return Ok(Binding::Drawing(pool));
            }
        }
        if let Expr::Call { name, args, span } = expr {
            let key = name.to_ascii_uppercase();
            if let Some(slots) = self.rate_arguments(&key, args, *span, false)? {
                return self.currency_rate(slots, *span);
            }
            if key.starts_with('.') {
                let mut results = self.method_values(&key, args, 1, *span)?;
                return Ok(results.remove(0));
            }
            // A pre-existing FN LIST still wins. A declaration below this
            // helper must not reinterpret its constructor at expansion time.
            if key == "LIST"
                && !self
                    .functions
                    .get(&key)
                    .is_some_and(|defs| defs.iter().any(|f| f.ordinal < self.visible_functions))
            {
                let (element, _) = self.list_parameters(args, *span)?;
                return self.new_list(element, expr, super::lists::Lifetime::Temporary, *span);
            }
            if self.functions.contains_key(&key) {
                let mut results = self.user_values(&key, args, 1, *span, None)?;
                return Ok(results.remove(0));
            }
            if key == "MATRIX" && !self.records.contains(&key) && self.scalar_type(&key).is_none() {
                return self.new_matrix(args, *span, None, false);
            }
            self.check_signature(&key, args.len(), *span)?;
            if self.is_request_builtin(&key) {
                return self
                    .request_values(&key, args, 1, *span)
                    .map(|mut values| values.remove(0));
            }
            match key.as_str() {
                "REF" => return self.history_binding(&args[0], &args[1], *span, true),
                "ARRAY" => return self.fixed_array(args, *span),
                "STRSPLIT" if !self.records.contains(&key) && self.scalar_type(&key).is_none() => {
                    return self.split_list(args, *span)
                }
                "MAP" if !self.records.contains(&key) => return self.fresh_map(args, *span),
                "GET" | "LEN" => return self.collection_access(args, *span),
                op if super::maps::arity(op).is_some()
                    && !self.records.contains(op)
                    && self.scalar_type(op).is_none() =>
                {
                    let Binding::Map(map) = self.binding(&args[0])? else {
                        let message = if super::lists::Mutation::arity(op).is_some() {
                            format!("Use {op} as a standalone statement on LIST or on a MAP")
                        } else {
                            format!("{op} expects a MAP")
                        };
                        return Err(FormulaError::new(message, span.line, span.col));
                    };
                    return self.map_call(op, map, &args[1..], *span);
                }
                _ => {}
            }
            if let Some(value) = self.typed_call(&key, args, *span)? {
                return Ok(value);
            }
        }
        self.compile_node(expr).map(Binding::Series)
    }

    fn fixed_array(&mut self, args: &[Expr], span: Span) -> Result<Binding, FormulaError> {
        let mut regs = Vec::with_capacity(args.len());
        let mut exemplar = None;
        let mut owners: Option<super::objects::Owners> = None;
        for arg in args {
            let reg = self.scalar_expr(arg)?;
            if let Some(first) = exemplar {
                self.compatible_selection(first, reg, arg.span())?;
            } else if self.scalars.get(reg) != Scalar::Missing {
                exemplar = Some(reg);
            }
            if let Scalar::Handle(pool) = self.scalars.get(reg) {
                owners = Some(owners.map_or(pool, |prev| prev.union(pool)));
            }
            regs.push(reg);
        }
        // An input-dependent subscript must have the same set of possible
        // issuers after specialization as a dynamic lookup.
        if let Some(all) = owners.filter(|o| o.mask().is_some()) {
            for r in &mut regs {
                if self.scalars.get(*r) != Scalar::Missing {
                    *r = self.checked_scalar("ARRAY", Some(Scalar::Handle(all)), *r, span)?;
                }
            }
        }
        // Keep numeric arrays backward-compatible. In symbol arrays,
        // an NA slot has the same type as its peers, even after a
        // constant subscript or a join with another array.
        let element = owners
            .map(Scalar::Handle)
            .or_else(|| exemplar.map(|r| self.scalars.get(r)));
        if let Some(kind) = element.filter(|t| t.symbol()) {
            let mut absent = None;
            for reg in &mut regs {
                if self.scalars.get(*reg) == Scalar::Missing {
                    let missing = match absent {
                        Some(r) => r,
                        None => self.typed_constant(f64::NAN, kind, span)?,
                    };
                    absent = Some(missing);
                    *reg = missing;
                }
            }
        }
        Ok(Binding::Array(regs.into()))
    }

    // LIST aliases keep the allocation root. Its current version is always
    // resolved at the point of use, including after a callee edits the list.
    pub(super) fn transferable(&mut self, expr: &Expr) -> Result<Binding, FormulaError> {
        let value = self.binding(expr)?;
        if matches!(value, Binding::Drawing(_)) {
            return Err(FormulaError::new(
                "Pass the drawing collection directly to a function or method",
                expr.span().line,
                expr.span().col,
            ));
        }
        Ok(value)
    }

    // Rebinding a name does not copy mutable storage. Chained mutations
    // may return a reference to the same allocation.
    pub(super) fn assign_binding(
        &mut self,
        name: String,
        value: Binding,
        span: Span,
    ) -> Result<(), FormulaError> {
        let mut value = self.constrain_assignment(&name, value, span)?;
        match self.env.get(&name) {
            Some(old @ (Binding::List(_) | Binding::Matrix(_) | Binding::Map(_)))
                if *old != value =>
            {
                let shape = self.collection_type(old).expect("collection");
                if self.lists.fixed(&name) {
                    return Err(FormulaError::new(
                        format!("Cannot reassign VAR or VARIP collection '{name}'. Use a mutable reference field"),
                        span.line, span.col,
                    ));
                }
                if let Binding::Series(r) = value {
                    if self.scalars.get(r) == Scalar::Missing {
                        // Preserve the collection type for subsequent reads
                        // and the next conditional join with a live object.
                        value = self.collection_view(shape, r, true, span)?;
                    }
                }
                if !self
                    .collection_type(&value)
                    .is_some_and(|other| shape.same_kind(other))
                {
                    return Err(FormulaError::new(
                        format!("Cannot reassign collection '{name}' to a different type"),
                        span.line,
                        span.col,
                    ));
                }
            }
            Some(&Binding::Record { pool, .. }) => {
                if let Binding::Series(id) = value {
                    if self.scalars.get(id) == Scalar::Missing {
                        value = Binding::Record { pool, id };
                    }
                }
                self.record_id(&value, pool, span)?;
            }
            Some(&Binding::Series(old)) => {
                if let kind @ (Scalar::Enum(_) | Scalar::Handle(_)) = self.scalars.get(old) {
                    let reg = value.scalar(span)?;
                    let reg = self.checked_scalar(&name, Some(kind), reg, span)?;
                    value = Binding::Series(reg);
                    if self.scalars.get(reg) == Scalar::Missing {
                        let typed = self.typed_constant(f64::NAN, kind, span)?;
                        self.scalars.qualify(typed, self.scalars.qualifier(reg));
                        value = Binding::Series(typed);
                    }
                }
            }
            _ => {}
        }
        self.env.insert(name, value);
        Ok(())
    }

    fn collection_access(&mut self, args: &[Expr], span: Span) -> Result<Binding, FormulaError> {
        // Do not probe the receiver by compiling it twice. Either argument
        // can invoke a helper with observable writes.
        let items = match self.binding(&args[0])? {
            Binding::Map(map) => {
                return self.map_call(
                    if args.len() == 2 { "GET" } else { "LEN" },
                    map,
                    &args[1..],
                    span,
                )
            }
            Binding::List(root) => {
                if args.len() == 2 && self.mode != super::LanguageMode::Legacy {
                    return self.list_query(root, "GET", &args[1..], span);
                }
                let reg = self.list_access(root, args, span)?;
                if args.len() == 2 {
                    if let Some(pool) = self.list_pool(root) {
                        return Ok(Binding::Record { pool, id: reg });
                    }
                }
                return Ok(Binding::Series(reg));
            }
            Binding::Array(items) => items,
            _ => {
                let message = match &args[0] {
                    Expr::Ident(name, _) => format!("'{name}' is not an ARRAY or LIST"),
                    _ => "Expected an ARRAY name, LIST name or collection expression".to_string(),
                };
                return Err(FormulaError::new(message, span.line, span.col));
            }
        };
        self.fixed_access(&items, args, span).map(Binding::Series)
    }

    fn fixed_access(
        &mut self,
        items: &[Reg],
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        if args.len() == 1 {
            return self.emit_const(items.len() as f64, span);
        }
        let index = self.compile_expr(&args[1])?;
        if let Some(i) = self.const_value(index) {
            let value = if i >= 0. && i < items.len() as f64 && i.fract() == 0. {
                items[i as usize]
            } else {
                let kind = self.scalars.get(items[0]);
                if kind.symbol() {
                    self.typed_constant(f64::NAN, kind, span)?
                } else {
                    self.emit_const(f64::NAN, span)?
                }
            };
            return self.qualify_value(value, self.scalars.qualifier(index), span);
        }
        self.select_item(items, index, span)
    }

    pub(super) fn select_item(
        &mut self,
        items: &[Reg],
        index: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        // The general equality operator has a tolerance, but indices must be
        // exact integers. Do not truncate a fraction or turn NA into slot 0.
        let mut fallback = self.emit_const(f64::NAN, span)?;
        for (slot, &selected) in items.iter().enumerate() {
            fallback = self.emit(
                IrOp::Select {
                    index,
                    slot: slot as u16,
                    selected,
                    fallback,
                },
                span,
            )?;
        }
        Ok(fallback)
    }
}
