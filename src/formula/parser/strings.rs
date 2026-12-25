//! Checked text operations. Folded and streaming expressions share conversions.
//! String values never become public numeric outputs.
use super::{Compiler, Expr, FormulaError, IrOp, Reg, Scalar, Span};
use std::{collections::HashMap, sync::Arc};

pub(crate) const MAX_BYTES: usize = 40960;
pub(super) const MAX_FOLDED_BYTES: usize = 256 * 1024;
const REGEX_LIMIT: usize = 256 * 1024;
const DFA_LIMIT: usize = 64 * 1024;

mod methods;
pub(super) use methods::{constant, namespace, part};

// Both runtime lists and finite request planning keep empty fields for
// literal separators. A blank separator emits one Unicode scalar per item.
pub(in crate::formula) fn parts<'a>(text: &'a str, sep: &'a str) -> impl Iterator<Item = &'a str> {
    text.split(sep)
        .filter(move |part| !sep.is_empty() || !part.is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Op {
    InSeconds,
    FromSeconds,
    Symbol(super::tickers::SymbolOp),
    Number,
    Boolean,
    Concat,
    Length,
    Parse,
    Trim,
    Lower,
    Upper,
    Contains,
    Starts,
    Ends,
    Position,
    Replace {
        replacement: Reg,
        occurrence: Option<Reg>,
    },
    Price {
        step: Reg,
        scale: Reg,
    },
    Match(u8),
    Take,
    Drop,
    Repeat,
    Clock(methods::Part),
    Date(u16),
    DynamicDate(Reg),
    Timestamp([Reg; 5]),
    DrawingStyle(super::objects::styles::Style),
}

#[derive(Debug, Clone)]
pub(crate) struct Plan {
    patterns: Vec<Arc<regex::Regex>>,
    // Only the source literal prefix is shared across target clocks.
    pub shared_count: usize,
    pub literals: Vec<Arc<str>>,
    pub ids: HashMap<Arc<str>, usize>,
    pub slots: Vec<(usize, Vec<super::ObjectColumn>)>,
}

impl Plan {
    pub(super) fn compile(compiler: &Compiler<'_>, objects: &super::ObjectPlan) -> Option<Self> {
        if compiler.static_texts.is_none() && !needed(&compiler.ops) {
            return None;
        }
        let slots = compiler
            .output_regs
            .iter()
            .enumerate()
            .filter_map(|(i, &r)| {
                if compiler.scalars.get(r)!=Scalar::Text { return None; }
                let mut gates=Vec::new();
                let uses=|field:usize| matches!(objects.columns[field],super::ObjectColumn::Slot{slot} if slot==i);
                for command in &objects.commands {
                    if command.text.is_some_and(uses) || command.tooltip.is_some_and(uses) ||
                       matches!(command.action,super::ObjectAction::Path{points,packed:true,..} if uses(points)) ||
                       matches!(command.action,super::ObjectAction::Grid{edit,..} | super::ObjectAction::Panel{edit:Some(edit),..} if objects.table_edits[edit].fields.iter().any(|&(_,col)|uses(col))) {
                        gates.push(objects.columns[command.when]);
                    }
                }
                Some((i,gates))
            })
            .collect();
        Some(Self::with_slots(compiler, slots))
    }

    pub(super) fn request(compiler: &Compiler<'_>, roots: &[Reg]) -> Self {
        let slots = roots
            .iter()
            .enumerate()
            .filter(|(_, &r)| compiler.scalars.get(r) == Scalar::Text)
            .map(|(i, _)| (i, Vec::new()))
            .collect();
        Self::with_slots(compiler, slots)
    }

    fn with_slots(compiler: &Compiler<'_>, slots: Vec<(usize, Vec<super::ObjectColumn>)>) -> Self {
        let literals: Vec<Arc<str>> = compiler
            .scalars
            .texts()
            .into_iter()
            .map(Arc::from)
            .collect();
        let ids = literals
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, s)| (s, i))
            .collect();
        Self {
            patterns: compiler.patterns.clone(),
            shared_count: compiler.static_texts.unwrap_or(literals.len()),
            literals,
            ids,
            slots,
        }
    }
}

// A program can consume or forward a dynamic request result without
// containing a text instruction of its own (e.g. comparison or history).
pub(in crate::formula) fn receives(requests: &[crate::formula::request::Plan]) -> bool {
    requests.iter().any(|p| {
        p.program.text_plan.as_ref().is_some_and(|t| {
            !t.slots.is_empty()
                || p.program.output_regs.iter().any(|&r| {
                    matches!(
                        p.program.ops[usize::from(r)],
                        IrOp::ListQuery {
                            query: super::lists::queries::Query::Snapshot { text: true, .. },
                            ..
                        }
                    )
                })
        })
    })
}

pub(crate) fn needed(ops: &[IrOp]) -> bool {
    uses_dictionary(ops)
        || ops.iter().any(|op| {
            matches!(
                op,
                IrOp::Repeat(super::Repeat::Draw { .. })
                    | IrOp::ListQuery {
                        query: super::lists::queries::Query::Path { .. },
                        ..
                    }
            )
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    None,
    Read,
    Intern,
}

fn access(op: &IrOp) -> Access {
    use super::lists::{edits::Edit, queries::Query, Change};
    match op {
        IrOp::Bar(super::BarField::Property(prop)) if prop.kind() == Scalar::Text => Access::Read,
        IrOp::Calendar(q) if q.needs_text() => Access::Read,
        IrOp::Text { op, .. } if op.kind() == Scalar::Text => Access::Intern,
        IrOp::Text { .. }
        | IrOp::ListQuery {
            query: Query::Snapshot { text: true, .. },
            ..
        } => Access::Read,
        IrOp::ListQuery {
            query: Query::Join { .. },
            ..
        }
        | IrOp::ListWrite {
            change: Change::Array(Edit::Split(..)),
            ..
        } => Access::Intern,
        _ => Access::None,
    }
}

fn uses_dictionary(ops: &[IrOp]) -> bool {
    ops.iter().any(|op| {
        matches!(
            op,
            IrOp::Raise { .. }
                | IrOp::EmitEvent { .. }
                | IrOp::RequestCheck { .. }
                | IrOp::Discover { .. }
        ) || access(op) != Access::None
    })
}

// The mutable arena is needed only by instructions that can intern new
// event values. Calendar selectors, property bindings and text snapshots
// may require the literal dictionary without ever allocating an arena slot.
pub(in crate::formula) fn dictionary_budget(
    program: &super::CompiledFormula,
    arena: usize,
) -> usize {
    let Some(plan) = &program.text_plan else {
        return 0;
    };
    let mut mutable = receives(&program.requests);
    let mut properties = Vec::new();
    for op in &program.ops {
        mutable |= access(op) == Access::Intern;
        if let IrOp::Bar(super::BarField::Property(prop)) = op {
            if prop.kind() == Scalar::Text && !properties.contains(prop) {
                properties.push(*prop);
            }
        }
    }
    // Properties already bound to this clock are included in literals.
    // Before binding, reserve the maximum permitted length once per property.
    let fixed = plan.literals.iter().map(|s| 128 + s.len()).sum::<usize>()
        + properties.len() * (128 + MAX_BYTES);
    fixed + plan.patterns.len() * (REGEX_LIMIT + DFA_LIMIT) + if mutable { arena } else { 0 }
}

pub(crate) enum Value {
    Text(String),
    Numeric(f64),
}

mod formatting;

fn decimal(value: f64, pattern: &str) -> Option<String> {
    if pattern.is_empty() || pattern.len() > 64 {
        return None;
    }
    let (number, suffix) = match pattern {
        "percent" => return decimal(value, "0.00").map(|s| s + "%"),
        "volume" => {
            let (scale, suffix) = [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "K"), (0., "")]
                .into_iter()
                .find(|(limit, _)| value.abs() >= *limit)?;
            return decimal(value / scale.max(1.), "#.###").map(|s| s + suffix);
        }
        _ => match pattern.strip_suffix('%') {
            Some(_) => (value * 100., "%"),
            None => (value, ""),
        },
    };
    let pattern = pattern.strip_suffix('%').unwrap_or(pattern);
    let (whole, frac) = pattern.split_once('.').unwrap_or((pattern, ""));
    if !whole.bytes().any(|c| matches!(c, b'0' | b'#'))
        || !whole.bytes().all(|c| matches!(c, b'0' | b'#' | b','))
        || !frac.bytes().all(|c| matches!(c, b'0' | b'#'))
        || frac.len() > 16
        || !number.is_finite()
    {
        return None;
    }
    let group = whole.contains(',');
    let min_int = whole
        .bytes()
        .filter(|&c| c != b',')
        .skip_while(|&c| c == b'#')
        .count();
    let min_frac = frac.rfind('0').map_or(0, |i| i + 1);
    let fmt = format!("{:.*}", frac.len(), number.abs());
    let (integer, tail) = fmt.split_once('.').unwrap_or((&fmt, ""));
    let precision = tail.trim_end_matches('0').len().max(min_frac);
    let mut out = String::with_capacity(fmt.len() + 4);
    if number < 0. && fmt.bytes().any(|c| matches!(c, b'1'..=b'9')) {
        out.push('-');
    }
    let digits = integer.len().max(min_int);
    for (i, c) in std::iter::repeat_n('0', digits - integer.len())
        .chain(integer.chars())
        .enumerate()
    {
        if group && i != 0 && (digits - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if precision > 0 {
        out.push('.');
        out.push_str(&tail[..precision]);
    }
    out.push_str(suffix);
    Some(out)
}

fn parse(value: &str) -> f64 {
    let bytes = value.strip_prefix(['+', '-']).unwrap_or(value);
    if !bytes.is_empty() && bytes.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        if let Ok(v) = value.parse::<f64>() {
            if v.is_finite() {
                return v;
            }
        }
    }
    f64::NAN
}

impl Op {
    pub(super) fn kind(self) -> Scalar {
        match self {
            Self::Length
            | Self::Clock(_)
            | Self::Timestamp(_)
            | Self::Position
            | Self::DrawingStyle(_)
            | Self::InSeconds => Scalar::Int,
            Self::Parse => Scalar::Float,
            Self::Contains | Self::Starts | Self::Ends => Scalar::Bool,
            _ => Scalar::Text,
        }
    }

    // Keep auxiliary inputs in the dataflow graph. Projections, constant
    // folding and request target remapping must all visit the same registers.
    pub(in crate::formula) fn extra_inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        match self {
            Self::DynamicDate(pattern) => visit(pattern),
            Self::Timestamp(parts) => parts.iter_mut().for_each(visit),
            Self::Replace {
                replacement,
                occurrence,
            } => {
                visit(replacement);
                if let Some(r) = occurrence {
                    visit(r);
                }
            }
            Self::Price { step, scale } => {
                visit(step);
                visit(scale);
            }
            _ => {}
        }
    }

    pub(crate) fn eval<'a>(
        self,
        x: f64,
        y: Option<f64>,
        registers: &[f64],
        read: impl Fn(f64) -> Option<&'a str>,
    ) -> Option<Value> {
        self.run(x, y, |r| registers[usize::from(r)], read, &[])
    }

    pub(in crate::formula) fn evaluate<'a>(
        self,
        x: f64,
        y: Option<f64>,
        read: impl Fn(f64) -> Option<&'a str>,
        plan: &Plan,
        registers: &[f64],
    ) -> Option<Value> {
        self.run(x, y, |r| registers[usize::from(r)], read, &plan.patterns)
    }

    fn run<'a>(
        self,
        x: f64,
        y: Option<f64>,
        reg: impl Fn(Reg) -> f64,
        read: impl Fn(f64) -> Option<&'a str>,
        patterns: &[Arc<regex::Regex>],
    ) -> Option<Value> {
        use Value::{Numeric, Text};
        let a = || read(x);
        let b = || y.and_then(&read);
        let v = match self {
            Self::InSeconds => Numeric(match a()? {
                "" => y?,
                text => f64::from(super::timeframes::seconds(text)?),
            }),
            Self::Symbol(
                op @ (super::tickers::SymbolOp::Renko
                | super::tickers::SymbolOp::Kagi
                | super::tickers::SymbolOp::PointFigure
                | super::tickers::SymbolOp::BoxCount),
            ) => Text(op.sized(a()?, y?)?),
            Self::Symbol(op) => Text(op.eval(a()?, b())?),
            Self::FromSeconds => Text(super::timeframes::from_seconds(x)?),
            Self::Number | Self::Price { .. } if !x.is_finite() => Text("NaN".to_owned()),
            Self::Price { step, scale } => Text(match b()? {
                "mintick" => formatting::price(x, reg(step), reg(scale))?,
                pattern => decimal(x, pattern)?,
            }),
            Self::Replace {
                replacement,
                occurrence,
            } => Text(formatting::replace(
                a()?,
                b()?,
                read(reg(replacement))?,
                occurrence.map(reg),
            )?),
            Self::Number => Text(decimal(x, if y.is_some() { b()? } else { "#.########" })?),
            Self::Boolean => Text(super::is_truthy(x).to_string()),
            Self::Concat => {
                let (a, b) = (a()?, b()?);
                if a.len() + b.len() > MAX_BYTES {
                    return None;
                }
                Text(a.to_owned() + b)
            }
            Self::Parse => Numeric(parse(a()?)),
            Self::DrawingStyle(style) => Numeric(style.code(a()?).map_or(f64::NAN, f64::from)),
            Self::Length => Numeric(a()?.chars().count() as f64),
            Self::Trim => Text(a()?.trim().into()),
            Self::Lower => Text(a()?.to_lowercase()),
            Self::Upper => Text(a()?.to_uppercase()),
            Self::Match(index) => {
                let text = a()?;
                if text.len() > MAX_BYTES {
                    return None;
                }
                Text(
                    patterns
                        .get(usize::from(index))?
                        .find(text)
                        .map_or("", |m| m.as_str())
                        .to_owned(),
                )
            }
            Self::Clock(component) => Numeric(methods::clock(x, b()?, component)?),
            Self::DynamicDate(pattern) => {
                let fmt = methods::date_pattern(read(reg(pattern))?)?;
                Text(methods::format_date(x, b()?, &fmt)?)
            }
            Self::Timestamp(parts) => Numeric(methods::timestamp(x, parts.map(reg), b()?)?),
            Self::Date(pattern) => Text(methods::format_date(x, b()?, read(f64::from(pattern))?)?),
            Self::Take | Self::Drop | Self::Repeat => {
                let n = y?;
                if n < 0.
                    || n.fract() != 0.
                    || (matches!(self, Self::Repeat) && n > MAX_BYTES as f64)
                {
                    return None;
                }
                let n = n as usize;
                let s = a()?;
                Text(match self {
                    Self::Take => s.chars().take(n.min(s.len())).collect(),
                    Self::Drop => s.chars().skip(n.min(s.len())).collect(),
                    _ if s.len() * n <= MAX_BYTES => s.repeat(n),
                    _ => return None,
                })
            }
            Self::Contains => Numeric(f64::from(a()?.contains(b()?))),
            Self::Starts => Numeric(f64::from(a()?.starts_with(b()?))),
            Self::Ends => Numeric(f64::from(a()?.ends_with(b()?))),
            Self::Position => {
                let a = a()?;
                Numeric(
                    a.find(b()?)
                        .map_or(f64::NAN, |i| a[..i].chars().count() as f64),
                )
            }
        };
        if matches!(&v,Text(s) if s.len()>MAX_BYTES) {
            return None;
        }
        Some(v)
    }
}

impl Compiler<'_> {
    pub(super) fn text_call(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let src = self.scalar_expr(&args[0])?;
        let arg = args
            .get(1)
            .map(|expr| {
                let r = self.scalar_expr(expr)?;
                self.checked_scalar(name, Some(Scalar::Text), r, expr.span())
            })
            .transpose()?;
        let kind = self.scalars.get(src);
        let op = match name {
            "TOSTRING" => match kind {
                Scalar::Text if arg.is_none() => return Ok(src),
                Scalar::Enum(id) if arg.is_none() => return self.enum_title(id, src, span),
                Scalar::Bool if arg.is_none() => Op::Boolean,
                Scalar::Int | Scalar::Float | Scalar::Missing => {
                    // A fixed decimal pattern requires no chart. A selectable
                    // pattern can contain format.mintick on just one branch.
                    let tick = arg.is_some_and(|r| match self.const_value(r) {
                        Some(v) => self.scalars.literal_text(v) == Some("mintick"),
                        None => self.scalars.has_text("mintick"),
                    });
                    if tick {
                        use super::{context::Property, BarField};
                        let step =
                            self.emit(IrOp::Bar(BarField::Property(Property::MinMove)), span)?;
                        let scale =
                            self.emit(IrOp::Bar(BarField::Property(Property::PriceScale)), span)?;
                        Op::Price { step, scale }
                    } else {
                        Op::Number
                    }
                }
                _ => {
                    return Err(FormulaError::new(
                        "TOSTRING expects a scalar, formatting requires INT or FLOAT",
                        span.line,
                        span.col,
                    ))
                }
            },
            _ => {
                self.checked_scalar(name, Some(Scalar::Text), src, args[0].span())?;
                match name {
                    "STRLEN" => Op::Length,
                    "TONUMBER" => Op::Parse,
                    "STRTRIM" => Op::Trim,
                    "STRLOWER" => Op::Lower,
                    "STRUPPER" => Op::Upper,
                    "STRCONTAINS" => Op::Contains,
                    "STRSTARTSWITH" => Op::Starts,
                    "STRENDSWITH" => Op::Ends,
                    "STRPOS" => Op::Position,
                    _ => unreachable!("text operation"),
                }
            }
        };
        self.text_op(op, src, arg, span)
    }

    pub(super) fn text_op(
        &mut self,
        op: Op,
        src: Reg,
        arg: Option<Reg>,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let ir = IrOp::Text { op, src, arg };
        let q = self.scalars.qualifier_for(ir);
        if let Some(x) = self.const_value(src) {
            let y = arg.and_then(|r| self.const_value(r));
            let mut fixed = true;
            let mut missing = false;
            let mut probe = op;
            probe.extra_inputs(|&mut r| match self.const_value(r) {
                Some(v) => missing |= !v.is_finite(),
                None => fixed = false,
            });
            if fixed && y.is_some() == arg.is_some() {
                let r = match op.run(
                    x,
                    y,
                    |r| self.const_value(r).unwrap(),
                    |v| self.scalars.literal_text(v),
                    &self.patterns,
                ) {
                    Some(Value::Text(s)) => {
                        if self.scalars.text_bytes + s.len() > MAX_FOLDED_BYTES {
                            return Err(FormulaError::new(
                                "Folded strings exceed 256 KiB",
                                span.line,
                                span.col,
                            ));
                        }
                        self.string_literal(&s, span)?
                    }
                    Some(Value::Numeric(v)) => self.typed_constant(v, op.kind(), span)?,
                    None if missing || !x.is_finite() || y.is_some_and(|v| !v.is_finite()) => {
                        self.typed_constant(f64::NAN, op.kind(), span)?
                    }
                    None if matches!(op, Op::Symbol(super::tickers::SymbolOp::Modify)) => {
                        return Err(FormulaError::new(
                            "Expected session.regular or session.extended",
                            span.line,
                            span.col,
                        ))
                    }
                    None if matches!(op, Op::Symbol(super::tickers::SymbolOp::Adjust)) => {
                        return Err(FormulaError::new(
                            "Expected adjustment.none, adjustment.splits or adjustment.dividends",
                            span.line,
                            span.col,
                        ))
                    }
                    None if matches!(op, Op::Symbol(_)) => {
                        return Err(FormulaError::new(
                            "Expected an exchange prefix and a non-empty ticker without colons",
                            span.line,
                            span.col,
                        ))
                    }
                    None => {
                        return Err(FormulaError::new(
                            "Invalid string format or text exceeds 40960 UTF-8 bytes",
                            span.line,
                            span.col,
                        ))
                    }
                };
                self.scalars.qualify(r, q);
                return Ok(r);
            }
        }
        self.emit(ir, span)
    }
}
