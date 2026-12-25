//! Mutating array methods. Writes participate in the same branch guards
//! as the original statements. Removal yields the actual previous element.
use super::{
    error, queries::argument, Binding, Change, Compiler, Expr, FormulaError, ListRef, Reg, Scalar,
    Span,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Edit {
    Set(Reg, Reg),
    Remove(Reg),
    Insert(Reg, Reg),
    Unshift(Reg),
    Fill(Reg, Option<Reg>, Option<Reg>),
    Reverse,
    Split(Reg, Reg),
    Slice {
        source: ListRef,
        from: Reg,
        to: Reg,
    },
    Concat(ListRef),
    Transform {
        source: ListRef,
        standardize: bool,
        integer: bool,
    },
    Sort {
        source: Option<ListRef>,
        key: super::order::Key,
        descending: Reg,
    },
}

impl Edit {
    pub(crate) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        match self {
            Self::Split(i, v) | Self::Set(i, v) | Self::Insert(i, v) => {
                visit(i);
                visit(v);
            }
            Self::Slice { source, from, to } => {
                visit(&mut source.root);
                visit(&mut source.version);
                visit(from);
                visit(to);
            }
            Self::Remove(i) | Self::Unshift(i) => visit(i),
            Self::Fill(v, a, b) => {
                visit(v);
                for r in [a, b].into_iter().flatten() {
                    visit(r);
                }
            }
            Self::Sort {
                source,
                key,
                descending,
            } => {
                if let Some(src) = source {
                    visit(&mut src.root);
                    visit(&mut src.version);
                }
                visit(descending);
                key.inputs(visit);
            }
            Self::Concat(src) | Self::Transform { source: src, .. } => {
                visit(&mut src.root);
                visit(&mut src.version);
            }
            Self::Reverse => {}
        }
    }
}

pub(in crate::formula::parser) fn accepts(op: &str, n: usize) -> bool {
    match op {
        "SET" | "INSERT" | "SLICE" => n == 2,
        "UNSHIFT" | "PUSH" | "REMOVE" | "CONCAT" => n == 1,
        "POP" | "SHIFT" | "CLEAR" | "REVERSE" | "ABS" | "STANDARDIZE" => n == 0,
        "FILL" => (1..=3).contains(&n),
        "SORT" | "SORT_INDICES" => n <= 2,
        _ => false,
    }
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn split_list(
        &mut self,
        args: &[Expr],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let src = self.list_argument(&args[0], "STRING", Scalar::Text)?;
        let sep = self.list_argument(&args[1], "SEPARATOR", Scalar::Text)?;
        let n = match args.get(2) {
            None => 32,
            Some(arg) => self.list_capacity(
                super::Elements::Numeric,
                std::slice::from_ref(argument(arg, "CAPACITY")?),
            )?,
        };
        let root = self.list_storage(super::Elements::Scalar(Scalar::Text), n, false, span)?;
        let guard = self.list_guard(span)?;
        self.edit_list(root, Change::Array(Edit::Split(src, sep)), guard, span)?;
        Ok(Binding::List(root))
    }

    pub(in crate::formula::parser) fn list_edit(
        &mut self,
        root: Reg,
        op: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        debug_assert!(accepts(op, args.len()));
        let receiver = Binding::List(root);
        let change = match op {
            "SLICE" => {
                let from = self.list_argument(&args[0], "INDEX_FROM", Scalar::Int)?;
                let to = self.list_argument(&args[1], "INDEX_TO", Scalar::Int)?;
                // Only charge for the identity. All reads and writes alias
                // the selected parent, including through a record field.
                let out = self.allocate_list(None, 1, span)?;
                if let Some(kind) = self.list_kind(root) {
                    self.lists.scalars.insert(out, kind);
                }
                self.lists
                    .views
                    .insert(out, (self.list_pool(root), self.storage_capacity(root)));
                self.note_slice(out, root);
                let change = Edit::Slice {
                    source: self.list_ref(root),
                    from,
                    to,
                };
                let guard = self.list_guard(span)?;
                self.edit_list(out, Change::Array(change), guard, span)?;
                if self.lists.read_only.contains(&root) {
                    self.lists.read_only.insert(out);
                }
                return Ok(Binding::List(out));
            }
            "ABS" | "STANDARDIZE" => {
                let kind = self.list_number(root, span)?;
                let out = self.list_storage(
                    super::Elements::Scalar(kind),
                    self.storage_capacity(root),
                    false,
                    span,
                )?;
                let transform = Edit::Transform {
                    source: self.list_ref(root),
                    standardize: op == "STANDARDIZE",
                    integer: kind == Scalar::Int,
                };
                let guard = self.list_guard(span)?;
                self.edit_list(out, Change::Array(transform), guard, span)?;
                return Ok(Binding::List(out));
            }
            "SORT" | "SORT_INDICES" => {
                return self.list_sort(root, op == "SORT_INDICES", args, span)
            }
            "POP" => Change::Pop,
            "SHIFT" => Change::Shift,
            "CLEAR" => Change::Clear,
            "PUSH" => Change::Push(self.list_item(root, argument(&args[0], "VALUE")?)?),
            "UNSHIFT" => Change::Array(Edit::Unshift(
                self.list_item(root, argument(&args[0], "VALUE")?)?,
            )),
            "SET" | "INSERT" => {
                let i = self.list_argument(&args[0], "INDEX", Scalar::Int)?;
                let v = self.list_item(root, argument(&args[1], "VALUE")?)?;
                Change::Array(if op == "SET" {
                    Edit::Set(i, v)
                } else {
                    Edit::Insert(i, v)
                })
            }
            "REMOVE" => Change::Array(Edit::Remove(self.list_argument(
                &args[0],
                "INDEX",
                Scalar::Int,
            )?)),
            "REVERSE" => Change::Array(Edit::Reverse),
            "FILL" => {
                let v = self.list_item(root, argument(&args[0], "VALUE")?)?;
                let (mut from, mut to) = (None, None);
                for (i, arg) in args.iter().skip(1).enumerate() {
                    let label = match arg {
                        Expr::Named { name, .. } => Some(super::super::mode::builtin_label(name)),
                        _ => None,
                    };
                    let (key, slot) = match label.as_deref() {
                        Some("INDEX_TO") => ("INDEX_TO", &mut to),
                        Some("INDEX_FROM") => ("INDEX_FROM", &mut from),
                        _ if i == 0 => ("INDEX_FROM", &mut from),
                        _ => ("INDEX_TO", &mut to),
                    };
                    if slot.is_some() {
                        return Err(error(
                            arg.span(),
                            format!("Duplicate FILL argument '{key}'"),
                        ));
                    }
                    *slot = Some(self.list_argument(arg, key, Scalar::Int)?);
                }
                Change::Array(Edit::Fill(v, from, to))
            }
            "CONCAT" => {
                let arg = argument(&args[0], "ID2")?;
                let other = self.binding(arg)?;
                let shape = self.collection_type(&receiver).expect("LIST");
                if !self
                    .collection_type(&other)
                    .is_some_and(|rhs| shape.same_kind(rhs))
                {
                    return Err(error(
                        arg.span(),
                        "CONCAT expects a LIST with the same element type",
                    ));
                }
                let Binding::List(source) = other else {
                    unreachable!("same LIST type")
                };
                Change::Array(Edit::Concat(self.list_ref(source)))
            }
            _ => unreachable!("checked method"),
        };
        self.check_list_edit(root, change, span)?;
        let guard = self.list_guard(span)?;
        let result = self.edit_list(root, change, guard, span)?;
        if matches!(op, "SHIFT" | "POP" | "REMOVE") {
            self.list_value(root, result, span)
        } else {
            Ok(receiver)
        }
    }
}
