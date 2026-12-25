//! MAP is an ordered pair of typed list roots. Keeping keys out of the
//! value root lets the existing record collector, tick snapshots and shallow
//! copies retain objects without treating keys as addresses.
use super::lists::{Change, Elements, ListRef};
use super::{Binding, Compiler, Expr, FormulaError, IrOp, MathUnaryOp, Reg, Scalar, Span};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Map {
    pub keys: Reg,
    pub values: Reg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Edit {
    Put(Reg, Reg),
    Remove(Reg),
    Extend(ListRef, ListRef),
    Clear,
}

impl Edit {
    pub(crate) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        match self {
            Self::Put(key, value) => {
                visit(key);
                visit(value);
            }
            Self::Remove(key) => visit(key),
            Self::Extend(keys, values) => {
                for list in [keys, values] {
                    visit(&mut list.root);
                    visit(&mut list.version);
                }
            }
            Self::Clear => {}
        }
    }
}

fn error(span: Span, message: impl Into<String>) -> FormulaError {
    FormulaError::new(message, span.line, span.col)
}

// Includes the map receiver. GET, LEN, COPY and statement mutations
// already have a parser path shared with lists.
pub(super) fn arity(name: &str) -> Option<usize> {
    Some(match name {
        "MAP" | "PUT" => 3,
        "GET" | "CONTAINS" | "REMOVE" | "PUTALL" => 2,
        "SIZE" | "LEN" | "KEYS" | "VALUES" | "CLEAR" => 1,
        _ => return None,
    })
}

impl Compiler<'_> {
    pub(super) fn map_types(
        &self,
        args: &[Expr],
        span: Span,
    ) -> Result<(Scalar, Elements), FormulaError> {
        let [Expr::Ident(key, pos), Expr::Ident(value, at), rest @ ..] = args else {
            return Err(error(span, "Expected MAP(keyType, valueType[, capacity])"));
        };
        if rest.len() > 1 {
            return Err(error(span, "Expected MAP(keyType, valueType[, capacity])"));
        }
        let key = self
            .scalar_type(&key.to_ascii_uppercase())
            .filter(|x| !matches!(x, Scalar::Handle(_)))
            .ok_or_else(|| {
                error(
                    *pos,
                    "MAP keys require INT, FLOAT, BOOL, STRING, COLOR or an enum",
                )
            })?;
        let name = value.to_ascii_uppercase();
        let values = self
            .records
            .pool(&name)
            .map(Elements::Record)
            .or_else(|| self.scalar_type(&name).map(Elements::Scalar))
            .ok_or_else(|| error(*at, format!("Unknown MAP value type '{value}'")))?;
        Ok((key, values))
    }

    pub(super) fn map_capacity(&mut self, args: &[Expr]) -> Result<usize, FormulaError> {
        if let [_, Expr::Ident(value, _)] = args {
            return Ok(self
                .records
                .pool(&value.to_ascii_uppercase())
                .map_or(super::lists::MAX_LIST_CAPACITY, |pool| {
                    self.records.list_limit(pool)
                }));
        }
        let reg = self.compile_expr(&args[2])?;
        let limit = super::lists::MAX_LIST_CAPACITY;
        self.const_value(reg)
            .filter(|v| v.fract() == 0. && (1.0..=limit as f64).contains(v))
            .map(|v| v as usize)
            .ok_or_else(|| {
                error(
                    args[2].span(),
                    format!("MAP capacity must be a constant integer or INPUT from 1 to {limit}"),
                )
            })
    }

    pub(super) fn map_storage(
        &mut self,
        args: &[Expr],
        intrabar: bool,
        span: Span,
    ) -> Result<Map, FormulaError> {
        let (kind, element) = self.map_types(args, span)?;
        let n = self.map_capacity(args)?;
        let keys = self.growing_list(Elements::Scalar(kind), n, intrabar, span)?;
        let values = self.growing_list(element, n, intrabar, span)?;
        Ok(Map { keys, values })
    }

    pub(super) fn fresh_map(&mut self, args: &[Expr], span: Span) -> Result<Binding, FormulaError> {
        let map = self.map_storage(args, false, span)?;
        self.map_edit(map, Edit::Clear, span)?;
        Ok(Binding::Map(map))
    }

    pub(super) fn copy_map(&mut self, map: Map, span: Span) -> Result<Binding, FormulaError> {
        let Binding::List(keys) = self.copy_list(map.keys, span)? else {
            unreachable!()
        };
        let Binding::List(values) = self.copy_list(map.values, span)? else {
            unreachable!()
        };
        Ok(Binding::Map(Map { keys, values }))
    }

    fn map_key(&mut self, map: Map, expr: &Expr) -> Result<Reg, FormulaError> {
        let k = self.scalar_expr(expr)?;
        self.checked_scalar("MAP key", self.list_kind(map.keys), k, expr.span())
    }

    fn map_index(&mut self, map: Map, key: Reg, span: Span) -> Result<Reg, FormulaError> {
        self.emit(
            IrOp::ListFind {
                list: self.list_ref(map.keys),
                key,
            },
            span,
        )
    }

    pub(super) fn map_item(
        &mut self,
        map: Map,
        index: Reg,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let id = self.read_list(map.values, Some(index), span)?;
        Ok(match self.list_pool(map.values) {
            Some(pool) => Binding::Record { pool, id },
            None => Binding::Series(id),
        })
    }

    // The receiver has already been evaluated. Evaluate the remaining
    // arguments once, in order, before resolving either list version.
    pub(super) fn map_call(
        &mut self,
        name: &str,
        map: Map,
        args: &[Expr],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        if arity(name) != Some(args.len() + 1) || name == "MAP" {
            return Err(error(
                span,
                format!("Invalid MAP operation or argument count for '{name}'"),
            ));
        }
        let edit = match name {
            "LEN" | "SIZE" => return self.read_list(map.keys, None, span).map(Binding::Series),
            "KEYS" => return self.copy_list(map.keys, span),
            "VALUES" => return self.copy_list(map.values, span),
            "CONTAINS" | "GET" => {
                let key = self.map_key(map, &args[0])?;
                let index = self.map_index(map, key, span)?;
                return if name == "GET" {
                    self.map_item(map, index, span)
                } else {
                    self.emit_math_unary(MathUnaryOp::Valid, index, span)
                        .map(Binding::Series)
                };
            }
            "PUT" => Edit::Put(
                self.map_key(map, &args[0])?,
                self.list_item(map.values, &args[1])?,
            ),
            "REMOVE" => Edit::Remove(self.map_key(map, &args[0])?),
            "CLEAR" => Edit::Clear,
            "PUTALL" => {
                let Binding::Map(source) = self.binding(&args[0])? else {
                    return Err(error(args[0].span(), "PUTALL expects a MAP"));
                };
                if self.list_kind(map.keys) != self.list_kind(source.keys)
                    || self.list_kind(map.values) != self.list_kind(source.values)
                    || self.list_pool(map.values) != self.list_pool(source.values)
                {
                    return Err(error(
                        args[0].span(),
                        "PUTALL requires matching key and value types",
                    ));
                }
                Edit::Extend(self.list_ref(source.keys), self.list_ref(source.values))
            }
            _ => return Err(error(span, "Unknown MAP operation")),
        };
        let reg = self.map_edit(map, edit, span)?;
        if name == "REMOVE" {
            if let Some(pool) = self.list_pool(map.values) {
                return Ok(Binding::Record { pool, id: reg });
            }
            let kind = self.list_kind(map.values).expect("typed map values");
            if kind == Scalar::Bool {
                return self
                    .emit_math_unary(MathUnaryOp::Bool, reg, span)
                    .map(Binding::Series);
            }
            return Ok(Binding::Series(self.tag(reg, kind)));
        }
        Ok(Binding::Series(self.tag(reg, Scalar::Bool)))
    }

    fn map_edit(&mut self, map: Map, edit: Edit, span: Span) -> Result<Reg, FormulaError> {
        let gate = self.list_guard(span)?;
        let op = Change::Map {
            values: self.list_ref(map.values),
            edit,
        };
        let r = self.edit_list(map.keys, op, gate, span)?;
        self.advance_list(map.values, r);
        Ok(r)
    }
}
