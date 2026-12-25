//! Typed parameters. A source selects a real series. The other types are
//! input-qualified, so they cannot become declarations of const-only data.
use super::{
    mode, BarField, Binding, Compiler, Expr, FormulaError, IrOp, Qualifier, Reg, Scalar, Span,
    Stmt, MAX_FORMULA_PARAMS,
};
use crate::formula::{
    inputs::{normalize, validate_size},
    InputOptions, ParamValue as V,
};
use crate::series::{
    IndicatorParamOption as OptionItem, IndicatorParamSchema as Schema, IndicatorParamType as Type,
};
use serde_json::{json, Value};
use std::collections::HashMap;

fn error(at: Span, msg: impl Into<String>) -> FormulaError {
    FormulaError::new(msg, at.line, at.col)
}

pub(super) fn key(name: &str, index: usize) -> String {
    if name.starts_with("$N") {
        mode::public_name(name)
    } else {
        super::sanitize_ascii_key(name, index)
    }
}

pub(super) fn uses_text(stmt: &Stmt) -> bool {
    matches!(stmt,Stmt::TypedInput{kind,..} if matches!(kind.as_str(),"AUTO"|"STRING"|"TEXT_AREA"|"SYMBOL"|"TIMEFRAME"|"SESSION"))
}

fn text(expr: &Expr) -> Result<String, FormulaError> {
    match expr {
        Expr::Str(v, _) => Ok(v.clone()),
        _ => Err(error(expr.span(), "Expected a quoted INPUT string")),
    }
}
fn boolean(expr: &Expr) -> Result<bool, FormulaError> {
    match expr {
        Expr::Ident(s, _) if s.eq_ignore_ascii_case("TRUE") => Ok(true),
        Expr::Ident(s, _) if s.eq_ignore_ascii_case("FALSE") => Ok(false),
        _ => Err(error(expr.span(), "Expected TRUE or FALSE")),
    }
}
fn number(expr: &Expr) -> Result<f64, FormulaError> {
    super::eval_const_number(expr)
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(|| error(expr.span(), "Expected a constant finite number"))
}
fn input_kind(kind: &str, expr: &Expr) -> Result<Type, FormulaError> {
    Ok(match kind {
        "AUTO" => match expr {
            Expr::Str(..) => Type::String,
            Expr::Color(..) => Type::Color,
            Expr::Field { base, .. } if matches!(&**base,Expr::Ident(s,_) if s.eq_ignore_ascii_case("COLOR")) => {
                Type::Color
            }
            Expr::Field { .. } => Type::Select,
            Expr::Ident(..) if boolean(expr).is_ok() => Type::Bool,
            Expr::Ident(..) if super::try_extract_color(expr).is_some() => Type::Color,
            Expr::Ident(..) => Type::Source,
            Expr::Number(_, _, true) => Type::Float,
            _ if number(expr)?.fract() == 0. => Type::Int,
            _ => Type::Float,
        },
        "INT" => Type::Int,
        "FLOAT" => Type::Float,
        "BOOL" => Type::Bool,
        "COLOR" => Type::Color,
        "STRING" => Type::String,
        "TEXT_AREA" => Type::Textarea,
        "SOURCE" => Type::Source,
        "SYMBOL" => Type::Symbol,
        "SESSION" => Type::Session,
        "TIMEFRAME" => Type::Timeframe,
        "TIME" => Type::Time,
        "PRICE" => Type::Price,
        "ENUM" => Type::Select,
        _ => return Err(error(expr.span(), format!("Unknown INPUT.{kind}"))),
    })
}
fn options(expr: &Expr) -> Result<&[Expr], FormulaError> {
    let opts = match expr {
        Expr::Tuple(opts, _) => opts,
        Expr::Call { name, args, .. } if name.eq_ignore_ascii_case("ARRAY") => args,
        _ => {
            return Err(error(
                expr.span(),
                "INPUT options expect [value, ...] or ARRAY(...)",
            ))
        }
    };
    if opts.is_empty() || opts.len() > 128 {
        return Err(error(expr.span(), "Expected 1..128 INPUT options"));
    }
    Ok(opts)
}
fn arguments<'a>(
    args: &'a [Expr],
    kind: &str,
    at: Span,
) -> Result<HashMap<String, &'a Expr>, FormulaError> {
    let mut bound = HashMap::new();
    let mut named = false;
    for (i, arg) in args.iter().enumerate() {
        let (k, value) = if let Expr::Named { name, value, .. } = arg {
            named = true;
            (name.to_ascii_uppercase(), value.as_ref())
        } else if named {
            return Err(error(
                arg.span(),
                "Place positional INPUT values before named options",
            ));
        } else {
            let key = match i {
                0 => "DEFVAL",
                1 => "TITLE",
                2 if matches!(arg, Expr::Tuple(..) | Expr::Call { .. }) => "OPTIONS",
                2 if matches!(kind, "INT" | "FLOAT") => "MINVAL",
                3 if matches!(kind, "INT" | "FLOAT") => "MAXVAL",
                4 if matches!(kind, "INT" | "FLOAT") => "STEP",
                _ => return Err(error(arg.span(), "Use named INPUT options")),
            };
            (key.to_owned(), arg)
        };
        if bound.insert(k.clone(), value).is_some() {
            return Err(error(arg.span(), format!("Duplicate INPUT {k}")));
        }
    }
    if !bound.contains_key("DEFVAL") {
        return Err(error(at, "INPUT requires a default value"));
    }
    Ok(bound)
}

fn price_source(name: &str) -> Option<BarField> {
    Some(match name {
        "open" => BarField::Open,
        "high" => BarField::High,
        "low" => BarField::Low,
        "close" => BarField::Close,
        "volume" => BarField::Volume,
        "hl2" => BarField::Hl2,
        "hlc3" => BarField::Hlc3,
        "ohlc4" => BarField::Ohlc4,
        "hlcc4" => BarField::Hlcc4,
        _ => return None,
    })
}
fn default_value(
    kind: &Type,
    expr: &Expr,
    mode: super::LanguageMode,
) -> Result<Value, FormulaError> {
    Ok(match kind {
        Type::Int | Type::Time => {
            let n = number(expr)?;
            if n.fract() != 0. || n.abs() > 9_007_199_254_740_991. {
                return Err(error(expr.span(), "Expected an exact integer"));
            }
            json!(n as i64)
        }
        Type::Float | Type::Price => json!(number(expr)?),
        Type::Bool => json!(boolean(expr)?),
        Type::Source => {
            let source = match expr {
                Expr::Ident(s, _) => mode::public_name(s),
                Expr::Str(s, _) => s.clone(),
                _ => {
                    return Err(error(
                        expr.span(),
                        "INPUT.SOURCE expects a price source or SERIES binding name",
                    ))
                }
            }
            .to_ascii_lowercase();
            json!(match source.as_str() {
                "o" => "open",
                "h" => "high",
                "l" => "low",
                "c" => "close",
                "v" | "vol" => "volume",
                _ => source.as_str(),
            })
        }
        Type::Color => {
            let raw = match expr {
                Expr::Field { base, field, .. } if matches!(&**base,Expr::Ident(name,_) if name.eq_ignore_ascii_case("COLOR")) => {
                    if mode == super::LanguageMode::Legacy {
                        super::resolve_named_color(&format!("COLOR{field}"))
                    } else {
                        super::strings::constant(mode, field).map(str::to_owned)
                    }
                }
                _ => super::try_extract_color(expr),
            };
            let value = raw
                .as_deref()
                .and_then(crate::formula::inputs::color)
                .ok_or_else(|| error(expr.span(), "Expected a constant INPUT color"))?;
            json!(value)
        }
        Type::Symbol | Type::Timeframe | Type::Session => json!(text(expr)?.trim()),
        _ => json!(text(expr)?),
    })
}

impl Compiler<'_> {
    pub(super) fn check_inputs(&mut self) -> Result<(), FormulaError> {
        if !self.params.iter().any(|p| p.input.is_some()) {
            return Ok(());
        }
        let mut defaults = Vec::new();
        for p in &mut self.params {
            p.input.get_or_insert_with(Default::default);
            defaults.push((p.key.clone(), normalize(p, None)?));
        }
        validate_size(&defaults)
    }

    pub(super) fn typed_input(
        &mut self,
        name: String,
        kind: &str,
        args: &[Expr],
        at: Span,
    ) -> Result<(), FormulaError> {
        if self.params.len() >= MAX_FORMULA_PARAMS {
            return Err(error(
                at,
                format!("Too many INPUT parameters (max {MAX_FORMULA_PARAMS})"),
            ));
        }
        let mut values = arguments(args, kind, at)?;
        let def = values.remove("DEFVAL").unwrap();
        let ty = input_kind(kind, def)?;
        let label = values
            .remove("TITLE")
            .map(text)
            .transpose()?
            .unwrap_or_else(|| mode::public_name(&name));
        let ui = InputOptions {
            group: values.remove("GROUP").map(text).transpose()?,
            inline: values.remove("INLINE").map(text).transpose()?,
            tooltip: values.remove("TOOLTIP").map(text).transpose()?,
            confirm: values
                .remove("CONFIRM")
                .map(boolean)
                .transpose()?
                .unwrap_or(false),
            active: values.remove("ACTIVE").map(boolean).transpose()?,
            window: None,
        };
        let opts = values.remove("OPTIONS").map(options).transpose()?;
        let (min, max, step) = if matches!(ty, Type::Int | Type::Float | Type::Price) {
            (
                values.remove("MINVAL").map(number).transpose()?,
                values.remove("MAXVAL").map(number).transpose()?,
                values.remove("STEP").map(number).transpose()?,
            )
        } else {
            (None, None, None)
        };
        if let Some((key, arg)) = values
            .into_iter()
            .min_by_key(|(_, arg)| (arg.span().line, arg.span().col))
        {
            return Err(error(
                arg.span(),
                format!("Unsupported INPUT.{kind} option '{key}'"),
            ));
        }
        if matches!(ty, Type::Select) {
            let mut items = vec![def.clone(), Expr::Str(label, at)];
            items.extend_from_slice(opts.unwrap_or_default());
            self.enum_input(name, &items, at)?;
            self.params.last_mut().unwrap().input = Some(ui);
            return Ok(());
        }
        self.objects.rebind(&name, at)?;
        let canon = name.to_ascii_uppercase();
        let key = super::unique_key(key(&name, self.params.len() + 1), &mut self.used_param_keys);
        let default = default_value(&ty, def, self.mode)?;
        if min.zip(max).is_some_and(|(a, b)| a > b)
            || step.is_some_and(|v| v <= 0.)
            || matches!(ty, Type::Int)
                && [min, max, step]
                    .into_iter()
                    .flatten()
                    .any(|n| n.fract() != 0.)
            || default
                .as_f64()
                .is_some_and(|n| min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m))
        {
            return Err(error(at, "Invalid INPUT range, default or step"));
        }
        let mut choices = None;
        if let Some(opts) = opts {
            if !matches!(
                ty,
                Type::Int
                    | Type::Float
                    | Type::String
                    | Type::Timeframe
                    | Type::Session
                    | Type::Symbol
            ) || min.is_some()
                || max.is_some()
                || step.is_some()
            {
                return Err(error(
                    at,
                    "INPUT options cannot be combined with this type or range",
                ));
            }
            let mut out: Vec<OptionItem> = vec![];
            for option in opts {
                let value = default_value(&ty, option, self.mode)?;
                let item = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string());
                if out.iter().any(|o| o.value == item) {
                    return Err(error(option.span(), "Duplicate INPUT option"));
                }
                out.push(OptionItem {
                    label: item.clone(),
                    value: item,
                });
            }
            choices = Some(out);
        }
        let schema = Schema {
            key,
            label,
            param_type: ty,
            default_value: default,
            min,
            max,
            step,
            options: choices,
            input: Some(ui),
        };
        let raw = self
            .typed_overrides
            .and_then(|map| map.get(&schema.key))
            .map(V::value)
            .or_else(|| self.param_overrides.get(&schema.key).map(|v| json!(v)));
        let value = normalize(&schema, raw.as_ref()).map_err(|e| error(at, e.message))?;
        let register = self.input_register(&value, at)?;
        if !matches!(value, V::Source(_)) {
            self.scalars.qualify(register, Qualifier::Input);
        }
        self.params.push(schema);
        self.output_key_by_var.remove(&canon);
        self.assign_binding(canon, Binding::Series(register), at)
    }

    fn input_register(&mut self, value: &V, at: Span) -> Result<Reg, FormulaError> {
        match value {
            V::Source(name) => {
                if let Some(field) = price_source(name) {
                    self.emit(IrOp::Bar(field), at)
                } else {
                    let slot = self.external_slot(&Expr::Str(name.clone(), at))?;
                    self.emit(IrOp::External(slot), at)
                }
            }
            V::Bool(v) => self.typed_constant(f64::from(*v), Scalar::Bool, at),
            V::Int(v) | V::Time(v) => self.typed_constant(*v as f64, Scalar::Int, at),
            V::Float(v) | V::Price(v) => self.typed_constant(*v, Scalar::Float, at),
            V::Color(color) => {
                // Route through runtime RGB so changing an input never
                // changes the shared literal palette or equality with it.
                let mut rgba = [255u8; 4];
                let (pairs, _) = color.as_bytes()[1..].as_chunks::<2>();
                for (channel, pair) in rgba.iter_mut().zip(pairs) {
                    *channel = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
                }
                let [r, g, b, a] = rgba;
                let channels = [
                    f64::from(r),
                    f64::from(g),
                    f64::from(b),
                    100. * f64::from(255 - a) / 255.,
                ];
                let mut regs = [0; 4];
                for (reg, x) in regs.iter_mut().zip(channels) {
                    *reg = self.emit_const(x, at)?;
                    self.scalars.qualify(*reg, Qualifier::Input);
                }
                self.emit(IrOp::Color(super::colors::Op::Rgb(regs)), at)
            }
            V::Timeframe(s) if !s.is_empty() && super::timeframes::interval(s).is_none() => {
                Err(error(at, "Invalid INPUT timeframe"))
            }
            V::Session(s) if super::sessions::Hours::parse(s, |_| {}).is_none() => {
                Err(error(at, "Invalid INPUT session"))
            }
            V::Symbol(s) | V::Timeframe(s) | V::Session(s) | V::Text(s) | V::TextArea(s) => {
                self.string_literal(s, at)
            }
            V::Member(_) => unreachable!("ENUM binding uses nominal types"),
        }
    }
}
