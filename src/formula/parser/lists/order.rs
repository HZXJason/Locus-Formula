//! List ordering and binary lookup share matrix sort keys. Only the
//! constant field selector is resolved at compile time. The field's latest
//! version is a dependency of the order even if no list has been edited.
use super::super::{matrices, Qualifier};
use super::{
    edits::Edit,
    error,
    queries::{argument, Query},
    Binding, Change, Compiler, Elements, Expr, FormulaError, IrOp, ListRef, Reg, Scalar, Span,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub field: Option<(ListRef, u16)>,
    pub text: bool,
}

impl Key {
    pub(crate) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        if let Some((source, _)) = &mut self.field {
            visit(&mut source.root);
            visit(&mut source.version);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Search {
    Exact,
    Left,
    Right,
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn text_order(&self) -> Vec<usize> {
        if !self.ops.iter().any(|op| {
            matches!(
                op,
                IrOp::ListWrite {
                    change: Change::Matrix(matrices::Edit::Sort(matrices::numeric::Sort {
                        key: Key { text: true, .. },
                        ..
                    })) | Change::Array(Edit::Sort {
                        key: Key { text: true, .. },
                        ..
                    }),
                    ..
                } | IrOp::ListQuery {
                    query: Query::Binary(Key { text: true, .. }, ..),
                    ..
                }
            )
        }) {
            return Vec::new();
        }
        // Interning order is unrelated to lexicographic order. Rank once and
        // keep the dictionary in the compiler, even for formulas without labels.
        let texts = self.scalars.texts();
        let mut ids: Vec<_> = (0..texts.len()).collect();
        ids.sort_unstable_by_key(|&i| &texts[i]);
        let mut ranks = vec![0; texts.len()];
        for (rank, id) in ids.into_iter().enumerate() {
            ranks[id] = if texts[id].is_empty() {
                usize::MAX
            } else {
                rank
            };
        }
        ranks
    }

    pub(in crate::formula::parser) fn collection_key(
        &mut self,
        root: Reg,
        field: Option<&Expr>,
        span: Span,
    ) -> Result<Key, FormulaError> {
        let (field, kind) = match (self.list_pool(root), field) {
            (None, None) => (None, self.list_kind(root).unwrap_or(Scalar::Float)),
            (Some(pool), Some(value)) => {
                let key = self.scalar_expr(value)?;
                let v = self
                    .const_value(key)
                    .filter(|x| {
                        x.is_finite()
                            && *x >= 0.
                            && x.fract() == 0.
                            && self.scalars.qualifier(key) == Qualifier::Const
                    })
                    .ok_or_else(|| {
                        error(value.span(), "SORT expects a constant field index or name")
                    })? as usize;
                let (offset, kind) = match self.scalars.get(key) {
                    Scalar::Int => self.records.sort_field(pool, Some(v), None, value.span())?,
                    Scalar::Text => self.records.sort_field(
                        pool,
                        None,
                        self.scalars.texts().get(v).map(String::as_str),
                        value.span(),
                    )?,
                    _ => {
                        return Err(error(
                            value.span(),
                            "SORT expects a constant field index or name",
                        ))
                    }
                };

                (Some((self.list_ref(pool), offset)), kind)
            }
            (Some(pool), None) => {
                let (offset, kind) = self.records.sort_field(pool, Some(0), None, span)?;
                (Some((self.list_ref(pool), offset)), kind)
            }
            _ => {
                return Err(error(
                    span,
                    "Only a collection of records accepts a sort field",
                ))
            }
        };
        if !matches!(kind, Scalar::Float | Scalar::Int | Scalar::Text) {
            return Err(error(span, "SORT keys must be INT, FLOAT or STRING"));
        }
        Ok(Key {
            field,
            text: kind == Scalar::Text,
        })
    }

    pub(super) fn list_sort(
        &mut self,
        root: Reg,
        indices: bool,
        args: &[Expr],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let (direction, field) = match args {
            [Expr::Named { name, value, .. }] if name == "SORT_FIELD" => {
                (None, Some(value.as_ref()))
            }
            _ => (
                args.first(),
                args.get(1).map(|a| argument(a, "SORT_FIELD")).transpose()?,
            ),
        };
        let descending = match direction {
            Some(a) => self.list_argument(a, "ORDER", Scalar::Bool)?,
            None => self.emit_const(0., span)?,
        };
        let key = self.collection_key(root, field, span)?;
        let (output, source) = if indices {
            let n = self.storage_capacity(root);
            (
                self.list_storage(Elements::Scalar(Scalar::Int), n, false, span)?,
                Some(self.list_ref(root)),
            )
        } else {
            (root, None)
        };
        let guard = self.list_guard(span)?;
        self.edit_list(
            output,
            Change::Array(Edit::Sort {
                source,
                key,
                descending,
            }),
            guard,
            span,
        )?;
        Ok(Binding::List(output))
    }

    pub(super) fn list_search(
        &mut self,
        root: Reg,
        op: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Query, FormulaError> {
        let value = self.scalar_expr(argument(&args[0], "VAL")?)?;
        let field = args.get(1).map(|a| argument(a, "SORT_FIELD")).transpose()?;
        let key = self.collection_key(root, field, span)?;
        let kind = if key.text {
            Scalar::Text
        } else {
            Scalar::Float
        };
        let value = self.checked_scalar("Search value", Some(kind), value, args[0].span())?;
        let bound = match op {
            "BINARY_SEARCH_LEFTMOST" => Search::Left,
            "BINARY_SEARCH_RIGHTMOST" => Search::Right,
            _ => Search::Exact,
        };
        Ok(Query::Binary(key, value, bound))
    }
}
