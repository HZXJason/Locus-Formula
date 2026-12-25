//! Nominal enum types live in the compiler. Runtime values are exact member
//! ordinals. Display titles are independent of both identity and input order.
use super::{
    functions::{builtin_arity, forbidden},
    mode, unique_key, Binding, Compiler, Expr, FormulaError, IndicatorParamSchema,
    IndicatorParamType, IrOp, Parser, Qualifier, Reg, Scalar, Span, TokenKind, MAX_FORMULA_PARAMS,
};
use crate::series::IndicatorParamOption;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub(super) struct Declaration {
    name: String,
    members: Vec<IndicatorParamOption>,
    by_name: HashMap<String, u16>,
    span: Span,
}

#[derive(Default)]
pub(super) struct Types {
    names: HashMap<String, u16>,
    declarations: Vec<Declaration>,
}

fn error(at: Span, text: impl Into<String>) -> FormulaError {
    FormulaError::new(text, at.line, at.col)
}

impl Parser {
    pub(super) fn parse_enum(&mut self) -> Result<Declaration, FormulaError> {
        self.advance();
        let (name, span) = self.record_ident()?;
        let open = self.advance().span;
        let mut members = Vec::new();
        let mut by_name = HashMap::new();
        loop {
            self.skip_newlines();
            let tok = self.advance();
            let TokenKind::Ident(raw) = tok.kind else {
                return Err(error(tok.span, "Expected an ENUM member name"));
            };
            let key = raw.to_ascii_uppercase();
            // No enum in a bounded source can exhaust the u16 member space.
            let ordinal = u16::try_from(members.len())
                .map_err(|_| error(tok.span, "Too many ENUM members"))?;
            if by_name.insert(key.clone(), ordinal).is_some() {
                return Err(error(
                    tok.span,
                    format!("Duplicate ENUM member '{name}.{raw}'"),
                ));
            }
            let label = if self.peek().kind == TokenKind::Eq {
                self.advance();
                self.skip_newlines();
                let title = self.advance();
                let TokenKind::Str(text) = title.kind else {
                    return Err(error(title.span, "An ENUM title must be a string literal"));
                };
                text
            } else {
                mode::public_name(&raw)
            };
            members.push(IndicatorParamOption {
                value: mode::public_name(&key),
                label,
            });
            self.skip_newlines();
            if self.peek().kind != TokenKind::Comma {
                break;
            }
            self.advance();
        }
        self.expect_rparen(open)?;
        Ok(Declaration {
            name,
            members,
            by_name,
            span,
        })
    }
}

impl Types {
    // Two distinct nominal types share a namespace. Keep the internal
    // names outside the identifier grammar so older declarations still work.
    pub(super) fn install_barmerge(&mut self) {
        for family in ["GAPS", "LOOKAHEAD"] {
            let name = format!("BARMERGE.{family}");
            let mut members = Vec::with_capacity(2);
            let mut by_name = HashMap::with_capacity(2);
            for suffix in ["OFF", "ON"] {
                let value = format!("{family}_{suffix}");
                by_name.insert(value.clone(), members.len() as u16);
                members.push(IndicatorParamOption {
                    label: value.to_ascii_lowercase(),
                    value,
                });
            }
            self.names
                .insert(name.clone(), self.declarations.len() as u16);
            self.declarations.push(Declaration {
                name,
                members,
                by_name,
                span: Span { line: 1, col: 1 },
            });
        }
    }

    pub(super) fn kind(&self, name: &str) -> Option<Scalar> {
        self.names.get(name).copied().map(Scalar::Enum)
    }

    pub(super) fn member(
        &self,
        base: &Expr,
        field: &str,
        span: Span,
    ) -> Result<Option<(u16, u16)>, FormulaError> {
        let Expr::Ident(name, _) = base else {
            return Ok(None);
        };
        let ns = name.to_ascii_uppercase();
        let id = self.names.get(&ns).or_else(|| match (ns.as_str(), field) {
            ("BARMERGE", "GAPS_ON" | "GAPS_OFF") => self.names.get("BARMERGE.GAPS"),
            ("BARMERGE", "LOOKAHEAD_ON" | "LOOKAHEAD_OFF") => self.names.get("BARMERGE.LOOKAHEAD"),
            _ => None,
        });
        let Some(&id) = id else {
            return Ok(None);
        };
        let ordinal = self.declarations[usize::from(id)]
            .by_name
            .get(field)
            .ok_or_else(|| error(span, format!("Unknown ENUM member '{name}.{field}'")))?;
        Ok(Some((id, *ordinal)))
    }

    fn input_member(&self, expr: &Expr) -> Result<(u16, u16), FormulaError> {
        if let Expr::Field { base, field, span } = expr {
            if let Some(member) = self.member(base, field, *span)? {
                return Ok(member);
            }
        }
        Err(error(
            expr.span(),
            "Expected a declared ENUM member in INPUT",
        ))
    }
}

impl Compiler<'_> {
    pub(super) fn declared_scalar_type(&self, name: &str) -> Option<Scalar> {
        Scalar::from_name(name)
            .or_else(|| self.enums.kind(name))
            .or_else(|| self.objects.handle_type(name))
            .or_else(|| self.drawing_member(name))
    }

    pub(super) fn scalar_type(&self, name: &str) -> Option<Scalar> {
        // Drawing-family names are fallbacks. Existing named pools, records,
        // functions and enums keep their original semantics.
        self.declared_scalar_type(name).or_else(|| {
            if !name.ends_with("_ID")
                || self.records.contains(name)
                || self.functions.contains_key(name)
            {
                None
            } else {
                self.objects.group_type(name)
            }
        })
    }

    pub(super) fn scalar_name(&self, kind: Scalar) -> &str {
        match kind {
            Scalar::Enum(id) => &self.enums.declarations[usize::from(id)].name,
            Scalar::Handle(pool) => self.objects.handle_name(pool),
            other => other.name(),
        }
    }

    pub(super) fn declare_enum(&mut self, decl: Declaration) -> Result<(), FormulaError> {
        let key = &decl.name;
        if self.declared_scalar_type(key).is_some()
            || self.records.contains(key)
            || self.functions.contains_key(key)
            || self.objects.is_pool(key)
            || builtin_arity(key).is_some()
            || forbidden(key)
            || super::objects::queries::arity(key).is_some()
            || super::lists::Mutation::arity(key).is_some()
            || matches!(
                key.as_str(),
                "TYPE"
                    | "METHOD"
                    | "FN"
                    | "ARRAY"
                    | "LIST"
                    | "COPY"
                    | "INPUT"
                    | "PARAM"
                    | "LINES"
                    | "BOXES"
                    | "LABELS"
                    | "LINEFILLS"
                    | "POLYLINES"
                    | "TABLES"
                    | "AND"
                    | "OR"
                    | "NOT"
                    | "ANDTHEN"
                    | "ORELSE"
                    | "TRUE"
                    | "FALSE"
                    | "NA"
                    | "SWITCH"
                    | "PLOT"
                    | "HIST"
                    | "HISTOGRAM"
                    | "DRAWICON"
                    | "DRAWTEXT"
                    | "FILL"
                    | "BAND"
                    | "HLINE"
                    | "REF_LINE"
            )
            || super::objects::command_arity(key).is_some()
        {
            return Err(error(
                decl.span,
                format!("Reserved or duplicate ENUM '{key}'"),
            ));
        }
        let id = self.enums.declarations.len() as u16;
        self.enums.names.insert(key.clone(), id);
        self.enums.declarations.push(decl);
        Ok(())
    }

    pub(super) fn enum_title(
        &mut self,
        id: u16,
        reg: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        // Intern every possible title in declaration order. Parameter
        // specialization must not change a saved chart's text dictionary.
        let titles: Vec<_> = self.enums.declarations[usize::from(id)]
            .members
            .iter()
            .map(|member| self.scalars.intern_text(&member.label))
            .collect();
        if let Some(value) = self.const_value(reg) {
            let title = if value.is_finite() {
                titles.get(value as usize).map_or(f64::NAN, |t| *t as f64)
            } else {
                f64::NAN
            };
            let r = self.typed_constant(title, Scalar::Text, span)?;
            self.scalars.qualify(r, self.scalars.qualifier(reg));
            return Ok(r);
        }
        let mut fallback = self.typed_constant(f64::NAN, Scalar::Text, span)?;
        for (slot, title) in titles.into_iter().enumerate() {
            let selected = self.typed_constant(title as f64, Scalar::Text, span)?;
            fallback = self.emit(
                IrOp::Select {
                    index: reg,
                    slot: slot as u16,
                    selected,
                    fallback,
                },
                span,
            )?;
        }
        Ok(fallback)
    }

    pub(super) fn enum_input(
        &mut self,
        name: String,
        args: &[Expr],
        span: Span,
    ) -> Result<(), FormulaError> {
        self.objects.rebind(&name, span)?;
        if self.params.len() >= MAX_FORMULA_PARAMS {
            return Err(error(
                span,
                format!("Too many INPUT parameters (max {MAX_FORMULA_PARAMS})"),
            ));
        }
        let (id, default) = self.enums.input_member(&args[0])?;
        let decl = &self.enums.declarations[usize::from(id)];
        let label = match args.get(1) {
            Some(Expr::Str(s, _)) => s.clone(),
            Some(arg) => return Err(error(arg.span(), "Expected a quoted ENUM input label")),
            None => mode::public_name(&name),
        };
        let options = if args.len() <= 2 {
            decl.members.clone()
        } else {
            let mut seen = HashSet::new();
            let mut picked = Vec::new();
            for arg in &args[2..] {
                let (owner, index) = self.enums.input_member(arg)?;
                if owner != id {
                    return Err(error(
                        arg.span(),
                        format!("Expected a member of ENUM '{}'", decl.name),
                    ));
                }
                if !seen.insert(index) {
                    return Err(error(arg.span(), "Duplicate ENUM input option"));
                }
                picked.push(decl.members[usize::from(index)].clone());
            }
            picked
        };
        let default_value = &decl.members[usize::from(default)].value;
        let Some(default_index) = options.iter().position(|m| &m.value == default_value) else {
            return Err(error(
                args[0].span(),
                "ENUM input options must include the default member",
            ));
        };
        let canon = name.to_ascii_uppercase();
        let key = unique_key(
            super::inputs::key(&name, self.params.len() + 1),
            &mut self.used_param_keys,
        );
        let mut codes = HashMap::with_capacity(options.len());
        for (index, option) in options.iter().enumerate() {
            if codes
                .insert(super::enum_member_code(&option.value), index)
                .is_some()
            {
                return Err(error(
                    span,
                    "ENUM input member code collision, rename a member",
                ));
            }
        }
        let choice = match self
            .param_overrides
            .get(&key)
            .or_else(|| self.param_overrides.get(&canon))
        {
            None => default_index,
            Some(&v) if v.fract() == 0. && v >= 0. && v < options.len() as f64 => v as usize,
            Some(&v) => *codes
                .get(&(v as u64))
                .filter(|_| v.fract() == 0.)
                .ok_or_else(|| {
                    error(
                        span,
                        format!("Unknown ENUM selection for '{name}', reselect a current member"),
                    )
                })?,
        };
        let ordinal = decl
            .members
            .iter()
            .position(|item| item.value == options[choice].value)
            .expect("validated member") as u16;
        self.params.push(IndicatorParamSchema {
            input: (self.mode != super::LanguageMode::Legacy).then(Default::default),
            key,
            label,
            param_type: IndicatorParamType::Select,
            default_value: serde_json::json!(default_value),
            min: None,
            max: None,
            step: None,
            options: Some(options),
        });
        let reg = self.typed_constant(f64::from(ordinal), Scalar::Enum(id), span)?;
        self.scalars.qualify(reg, Qualifier::Input);
        self.output_key_by_var.remove(&canon);
        self.assign_binding(canon, Binding::Series(reg), span)
    }
}
