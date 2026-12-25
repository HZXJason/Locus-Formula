//! Bind a call in two passes. First check the names, then evaluate only the
//! supplied expressions in source order. No speculative expansion of overloads.
use super::super::{Qualifier, Scalar};
use super::{
    Binding, Compiler, Expr, FormulaError, Function, Parser, Rc, ResultCounts, Span, TokenKind,
    MAX_FUNCTION_PARAMS,
};

fn error(span: Span, message: impl Into<String>) -> FormulaError {
    FormulaError::new(message, span.line, span.col)
}

#[derive(Debug, Clone)]
pub(super) struct Parameter {
    pub(super) name: String,
    ty: Option<String>,
    list_element: Option<String>,
    pool: Option<super::Reg>,
    qualifier: Option<Qualifier>,
    initializer: Option<Expr>,
    default: Option<Binding>,
    span: Span,
}

impl Parser {
    pub(super) fn parameters(&mut self, open: Span) -> Result<Vec<Parameter>, FormulaError> {
        let mut params: Vec<Parameter> = Vec::new();
        self.skip_newlines();
        if self.peek().kind == TokenKind::RParen {
            self.advance();
            return Ok(params);
        }
        loop {
            self.skip_newlines();
            let (mut first, span) = self.record_ident()?;
            // A single name (including SERIES or a type name) is still a
            // legal, untyped parameter in a legacy formula.
            let qualifier = if matches!(self.peek().kind, TokenKind::Ident(_)) {
                match first.as_str() {
                    "CONST" => Some(Qualifier::Const),
                    "SIMPLE" => Some(Qualifier::Simple),
                    "SERIES" => Some(Qualifier::Series),
                    _ => None,
                }
            } else {
                None
            };
            if qualifier.is_some() {
                first = self.record_ident()?.0;
            }
            // Keep the element type on translated Pine array receivers.
            // A plain LIST remains the existing generic reference parameter.
            let list_element = if first == "LIST" && self.peek().kind == TokenKind::Lt {
                self.advance();
                let element = self.record_ident()?.0;
                if self.peek().kind != TokenKind::Gt {
                    return Err(error(
                        self.peek().span,
                        "Expected '>' after LIST element type",
                    ));
                }
                self.advance();
                Some(element)
            } else {
                None
            };
            let (ty, name) = if matches!(self.peek().kind, TokenKind::Ident(_)) {
                (Some(first), self.record_ident()?.0)
            } else if qualifier.is_some() || list_element.is_some() {
                return Err(error(
                    span,
                    "A qualified parameter requires a type and name",
                ));
            } else {
                (None, first)
            };
            if name == "NOT"
                || params.iter().any(|p| p.name == name)
                || params.len() >= MAX_FUNCTION_PARAMS
            {
                return Err(error(
                    span,
                    format!("Expected up to {MAX_FUNCTION_PARAMS} unique parameters"),
                ));
            }
            let initializer = if self.peek().kind == TokenKind::Eq {
                self.advance();
                self.skip_newlines();
                Some(self.parse_expr()?)
            } else {
                None
            };
            params.push(Parameter {
                name,
                ty,
                list_element,
                pool: None,
                qualifier,
                initializer,
                default: None,
                span,
            });
            self.skip_newlines();
            if self.peek().kind != TokenKind::Comma {
                break;
            }
            self.advance();
        }
        self.expect_rparen(open)?;
        Ok(params)
    }
}

impl Compiler<'_> {
    // These expressions cannot run a stateful helper or advance a clock.
    pub(in super::super) fn default_expression(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Number(..) | Expr::Str(..) | Expr::Color(..) | Expr::Ident(..) => true,
            Expr::Field { base, field, span } => {
                matches!(self.enums.member(base, field, *span), Ok(Some(_)))
                    || matches!(base.as_ref(), Expr::Ident(id,_) if id.eq_ignore_ascii_case("BARSTATE"))
            }
            Expr::Unary { expr, .. } => self.default_expression(expr),
            Expr::Chain { first, rest } => {
                self.default_expression(first)
                    && rest.iter().all(|(_, x, _)| self.default_expression(x))
            }
            Expr::Call { name, args, .. } => {
                let key = name.to_ascii_uppercase();
                self.scalar_type(&key).is_some()
                    && !self.functions.contains_key(&key)
                    && !self.records.contains(&key)
                    && args.iter().all(|x| self.default_expression(x))
            }
            _ => false,
        }
    }

    pub(super) fn prepare_parameters(&mut self, def: &mut Function) -> Result<(), FormulaError> {
        if let Some((ty, member)) = def.name.split_once('.') {
            let Some(receiver) = def.params.first_mut() else {
                return Err(error(def.span, "METHOD needs a receiver parameter"));
            };
            if member == "COPY"
                || receiver.initializer.is_some()
                || receiver.ty.as_deref().is_some_and(|actual| actual != ty)
            {
                return Err(error(
                    receiver.span,
                    "METHOD needs a matching required receiver and a name other than COPY",
                ));
            }
            receiver.ty = Some(ty.to_owned());
        }
        for p in &mut def.params {
            if let Some(element) = &p.list_element {
                if self.scalar_type(element).is_none() && self.records.pool(element).is_none() {
                    return Err(error(
                        p.span,
                        format!("Unknown LIST element type '{element}'"),
                    ));
                }
            }
            if let Some(ty) = &p.ty {
                p.pool = self.records.pool(ty);
                if matches!(self.scalar_type(ty), Some(Scalar::Handle(_)))
                    && matches!(p.qualifier, Some(Qualifier::Const | Qualifier::Simple))
                {
                    return Err(error(p.span, "Drawing references require SERIES"));
                }
                if p.pool.is_some() || self.scalar_type(ty).is_none() {
                    if p.pool.is_none()
                        && !matches!(
                            ty.as_str(),
                            "ARRAY"
                                | "LIST"
                                | "MAP"
                                | "MATRIX"
                                | "LINES"
                                | "BOXES"
                                | "LABELS"
                                | "LINEFILLS"
                                | "POLYLINES"
                                | "TABLES"
                        )
                    {
                        return Err(error(p.span, format!("Unknown parameter type '{ty}'")));
                    }
                    if matches!(p.qualifier, Some(Qualifier::Const | Qualifier::Simple)) {
                        return Err(error(p.span, "Reference parameters require SERIES"));
                    }
                }
            }
            if let Some(expr) = p.initializer.take() {
                // Resolve names in the declaration scope. Shared defaults must
                // not execute stateful calls when omitted or overridden.
                if !self.default_expression(&expr) {
                    return Err(error(
                        expr.span(),
                        "Use a literal, variable or arithmetic expression as the default",
                    ));
                }
                let value = self.binding(&expr)?;
                if p.ty.is_none()
                    && matches!(value, Binding::Series(r) if self.scalars.get(r) == Scalar::Missing)
                {
                    return Err(error(
                        expr.span(),
                        "An NA default requires a parameter type",
                    ));
                }
                self.match_argument(p, &value, expr.span())?;
                p.default = Some(self.convert_argument(p, value, expr.span())?);
            }
        }
        Ok(())
    }

    pub(in super::super) fn binding_type(&self, value: &Binding) -> &str {
        match *value {
            Binding::Record { pool, .. } => self.records.name(pool),
            Binding::Series(r) => self.scalar_name(self.scalars.get(r)),
            Binding::Array(_) => "ARRAY",
            Binding::List(_) => "LIST",
            Binding::Map(_) => "MAP",
            Binding::Matrix(_) => "MATRIX",
            Binding::Drawing(pool) => self.objects.pool_type(pool),
        }
    }

    fn match_argument(
        &self,
        p: &Parameter,
        value: &Binding,
        span: Span,
    ) -> Result<Rank, FormulaError> {
        let Some(ty) = p.ty.as_deref() else {
            return Ok(Rank {
                generic: 1,
                ..Rank::default()
            });
        };
        let actual = self.binding_type(value);
        if let (Some(element), Binding::List(root)) = (&p.list_element, value) {
            let kind = self.list_kind(*root);
            let pool = self.list_pool(*root);
            if self.scalar_type(element) != kind || self.records.pool(element) != pool {
                let got = pool.map_or_else(
                    || kind.map_or("untyped", |s| self.scalar_name(s)),
                    |p| self.records.name(p),
                );
                return Err(error(
                    span,
                    format!("'{}' expects LIST<{element}>, got LIST<{got}>", p.name),
                ));
            }
        }
        let q = match value {
            Binding::Series(r) => self.scalars.qualifier(*r),
            _ => Qualifier::Series,
        };
        let wanted = p.qualifier.unwrap_or(Qualifier::Series);
        if q > wanted {
            return Err(error(
                span,
                format!(
                    "'{}' expects {} {ty}, got {} {actual}",
                    p.name,
                    wanted.name(),
                    q.name()
                ),
            ));
        }
        let compatible = match value {
            Binding::Record { pool, .. } => p.pool == Some(*pool),
            Binding::List(_)
            | Binding::Array(_)
            | Binding::Map(_)
            | Binding::Matrix(_)
            | Binding::Drawing(_) => actual == ty,
            Binding::Series(r) => match self.scalars.get(*r) {
                Scalar::Missing => {
                    p.pool.is_some() || (self.scalar_type(ty).is_some() && ty != "BOOL")
                }
                Scalar::Handle(source) => {
                    p.pool.is_none()
                        && matches!(self.scalar_type(ty),Some(Scalar::Handle(target)) if target.accepts(source))
                }
                kind => {
                    p.pool.is_none()
                        && (self.scalar_name(kind) == ty || (ty == "FLOAT" && kind == Scalar::Int))
                }
            },
        };
        if !compatible {
            return Err(error(
                span,
                format!("'{}' expects {ty}, got {actual}", p.name),
            ));
        }
        Ok(Rank {
            conversions: usize::from(actual != ty),
            promotion: wanted as usize - q as usize,
            ..Rank::default()
        })
    }

    fn convert_argument(
        &mut self,
        p: &Parameter,
        value: Binding,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let (Some(ty), Binding::Series(r)) = (p.ty.as_deref(), &value) else {
            return Ok(value);
        };
        let r = *r;
        if let Some(pool) = p.pool {
            // The only compatible scalar for a record is a missing handle.
            return Ok(Binding::Record { pool, id: r });
        }
        let kind = self.scalar_type(ty).expect("checked scalar parameter");
        let reg = self.typed_scalar(&p.name, kind, r, span)?;
        let q = p.qualifier.unwrap_or_else(|| self.scalars.qualifier(r));
        Ok(Binding::Series(self.qualify_value(reg, q, span)?))
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    generic: usize,
    conversions: usize,
    promotion: usize,
    omitted: usize,
}

pub(super) struct Candidate {
    def: Rc<Function>,
    slots: Vec<usize>,
}

impl Function {
    pub(in super::super) fn receiver_element(&self) -> Option<&str> {
        self.params.first()?.list_element.as_deref()
    }

    fn required_types(&self) -> impl Iterator<Item = (Option<&str>, Option<&str>, Qualifier)> {
        self.params.iter().filter(|p| p.default.is_none()).map(|p| {
            (
                p.ty.as_deref(),
                p.list_element.as_deref(),
                p.qualifier.unwrap_or(Qualifier::Series),
            )
        })
    }

    pub(super) fn duplicate(&self, other: &Self) -> bool {
        self.required_types().eq(other.required_types())
    }

    pub(super) fn layout(&self, args: &[Expr], span: Span) -> Result<Vec<usize>, FormulaError> {
        let required = self.required_types().count();
        if args.len() > self.params.len() || args.len() < required {
            let count = if required == self.params.len() {
                required.to_string()
            } else {
                format!("{required} to {}", self.params.len())
            };
            return Err(error(
                span,
                format!(
                    "{} expects {count} argument(s), got {}",
                    self.name,
                    args.len()
                ),
            ));
        }
        let mut used = [false; MAX_FUNCTION_PARAMS];
        let mut named = false;
        let mut slots = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            let slot = match arg {
                Expr::Named { name, span, .. } => {
                    named = true;
                    self.params
                        .iter()
                        .position(|p| p.name == *name)
                        .ok_or_else(|| {
                            error(
                                *span,
                                format!("Unknown parameter '{name}' for {}", self.name),
                            )
                        })?
                }
                _ if named => {
                    return Err(error(
                        arg.span(),
                        "Positional arguments must precede named arguments",
                    ))
                }
                _ => i,
            };
            if std::mem::replace(&mut used[slot], true) {
                return Err(error(
                    arg.span(),
                    format!("Duplicate argument '{}'", self.params[slot].name),
                ));
            }
            slots.push(slot);
        }
        for (p, &bound) in self.params.iter().zip(&used) {
            if !bound && p.default.is_none() {
                return Err(error(
                    span,
                    format!("Missing required argument '{}'", p.name),
                ));
            }
        }
        Ok(slots)
    }
}

pub(super) fn argument(arg: &Expr) -> &Expr {
    match arg {
        Expr::Named { value, .. } => value,
        other => other,
    }
}

impl Compiler<'_> {
    fn candidates(
        &self,
        key: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Vec<Candidate>, FormulaError> {
        let mut candidates = Vec::new();
        let mut failure = None;
        for def in self
            .functions
            .get(key)
            .into_iter()
            .flatten()
            .filter(|f| f.ordinal < self.visible_functions)
        {
            match def.layout(args, span) {
                Ok(slots) => candidates.push(Candidate {
                    def: Rc::clone(def),
                    slots,
                }),
                Err(e) => failure = Some(e),
            }
        }
        if candidates.is_empty() {
            let kind = if key.contains('.') {
                "METHOD"
            } else {
                "function"
            };
            return Err(failure
                .unwrap_or_else(|| error(span, format!("Unknown or forward {kind} '{key}'"))));
        }
        Ok(candidates)
    }

    fn builtin_method(member: &str, n: usize) -> bool {
        let builtin;
        let member = if member.starts_with('$') {
            builtin = super::super::mode::builtin_member(member);
            builtin.as_str()
        } else {
            member
        };
        (member == "COPY" && n == 1)
            || super::super::objects::port::is_handle_method(member)
            || super::super::maps::arity(member) == Some(n)
            || super::super::lists::queries::accepts(member, n.saturating_sub(1))
            || super::super::lists::edits::accepts(member, n.saturating_sub(1))
            || super::super::matrices::accepts(member, n.saturating_sub(1))
    }

    // At declaration time only the written argument layout is known.
    // Union the results of all matching layouts, including generic receivers.
    pub(in super::super) fn call_result_counts(
        &self,
        key: &str,
        args: &[Expr],
        span: Span,
    ) -> ResultCounts {
        let mut set = ResultCounts::default();
        let mut consider = |f: &Function| {
            if f.ordinal < self.visible_functions && f.layout(args, span).is_ok() {
                set.0 |= f.results.0;
            }
        };
        if let Some(member) = key.strip_prefix('.') {
            for f in self
                .functions
                .values()
                .flatten()
                .filter(|f| f.name.ends_with(key))
            {
                consider(f);
            }
            if Self::builtin_method(member, args.len()) {
                set.0 |= ResultCounts::one(1).0;
            }
        } else if let Some(defs) = self.functions.get(key) {
            for f in defs {
                consider(f);
            }
        }
        // Ordinary built-ins have one result. Invalid calls still get the
        // precise name or argument diagnostic in check_call/check_signature.
        if set.0 == 0 {
            ResultCounts::one(1)
        } else {
            set
        }
    }

    // A standalone Pine call is evaluated for its effects. A library may
    // overload a name with both procedures and value-returning functions.
    // Select the argument types first, then discard the selected result.
    // In legacy mode explicit CALL still requires a void procedure.
    fn drops_pine_result(&self, results: usize) -> bool {
        results == 0 && self.mode != super::super::LanguageMode::Legacy
    }

    pub(super) fn check_call(
        &self,
        key: &str,
        args: &[Expr],
        results: usize,
        span: Span,
    ) -> Result<(), FormulaError> {
        if let Some(member) = key.strip_prefix('.') {
            if results == 1 && Self::builtin_method(member, args.len()) {
                return Ok(());
            }
            // A generic receiver's concrete type is known at expansion only.
            if self.functions.values().flatten().any(|f| {
                f.ordinal < self.visible_functions
                    && f.name.ends_with(key)
                    && (f.results.contains(results) || self.drops_pine_result(results))
                    && f.layout(args, span).is_ok()
            }) {
                return Ok(());
            }
            return Err(error(
                span,
                format!("No earlier METHOD matching '{key}' with these arguments and results"),
            ));
        }
        let candidates = self.candidates(key, args, span)?;
        // A returning and a void overload may share an argument layout.
        // Keep both for type-directed dispatch, never select by return width.
        if self.drops_pine_result(results)
            || (results == 0 && candidates.iter().any(|c| c.def.results.contains(0)))
        {
            return Ok(());
        }
        candidates
            .iter()
            .fold(ResultCounts::default(), |set, c| {
                ResultCounts(set.0 | c.def.results.0)
            })
            .require(key, results, span)
    }

    pub(in super::super) fn user_values(
        &mut self,
        key: &str,
        args: &[Expr],
        results: usize,
        span: Span,
        receiver: Option<Binding>,
    ) -> Result<Vec<Binding>, FormulaError> {
        let candidates = self.candidates(key, args, span)?;
        let mut values = Vec::with_capacity(args.len());
        if let Some(value) = receiver {
            values.push((value, args[0].span()));
        }
        for arg in &args[values.len()..] {
            let expr = argument(arg);
            values.push((self.binding(expr)?, expr.span()));
        }
        self.dispatch(&candidates, &values, results, span)
    }

    fn dispatch(
        &mut self,
        candidates: &[Candidate],
        values: &[(Binding, Span)],
        results: usize,
        span: Span,
    ) -> Result<Vec<Binding>, FormulaError> {
        let mut best: Option<(Rank, &Candidate)> = None;
        let mut ambiguous = false;
        let mut failure = None;
        'candidate: for c in candidates {
            let mut rank = Rank {
                omitted: c.def.params.len() - values.len(),
                ..Rank::default()
            };
            for (&slot, (value, at)) in c.slots.iter().zip(values) {
                match self.match_argument(&c.def.params[slot], value, *at) {
                    Ok(score) => {
                        rank.generic += score.generic;
                        rank.conversions += score.conversions;
                        rank.promotion += score.promotion;
                    }
                    Err(e) => {
                        failure = Some(e);
                        continue 'candidate;
                    }
                }
            }
            match best {
                Some((prev, _)) if rank > prev => continue,
                Some((prev, _)) if rank == prev => ambiguous = true,
                _ => {
                    best = Some((rank, c));
                    ambiguous = false;
                }
            }
        }
        let Some((_, c)) = best else {
            return Err(failure.unwrap_or_else(|| error(span, "No matching overload")));
        };
        if ambiguous {
            return Err(error(
                span,
                format!(
                    "Ambiguous overload for '{}', supply explicit types",
                    c.def.name
                ),
            ));
        }
        let results = if self.drops_pine_result(results) && !c.def.results.contains(0) {
            c.def.results.first()
        } else {
            results
        };
        c.def.results.require(&c.def.name, results, span)?;
        let mut params: Vec<_> = c.def.params.iter().map(|p| p.default.clone()).collect();
        for (&slot, (value, at)) in c.slots.iter().zip(values) {
            params[slot] = Some(self.convert_argument(&c.def.params[slot], value.clone(), *at)?);
        }
        let regs: Vec<_> = params
            .into_iter()
            .map(|v| v.expect("layout checked"))
            .collect();
        self.expand(&c.def, &regs, results, span)
    }

    pub(super) fn step_function(
        &self,
        expr: &Expr,
        arity: usize,
    ) -> Result<Vec<Candidate>, FormulaError> {
        if let Expr::Ident(name, _) = expr {
            let candidates: Vec<_> = self
                .functions
                .get(&name.to_ascii_uppercase())
                .into_iter()
                .flatten()
                .filter(|f| {
                    f.ordinal < self.visible_functions
                        && f.params.len() >= arity
                        && f.params[arity..].iter().all(|p| p.default.is_some())
                })
                .map(|def| Candidate {
                    def: Rc::clone(def),
                    slots: (0..arity).collect(),
                })
                .collect();
            if let Some(first) = candidates.first() {
                if !candidates.iter().any(|c| c.def.results.contains(1)) {
                    first.def.results.require(name, 1, expr.span())?;
                }
                return Ok(candidates);
            }
        }
        Err(error(
            expr.span(),
            format!("Expected a previously defined FN with {arity} parameters"),
        ))
    }

    pub(super) fn apply_function(
        &mut self,
        steps: &[Candidate],
        regs: &[Binding],
        span: Span,
    ) -> Result<super::Reg, FormulaError> {
        let args: Vec<_> = regs.iter().map(|r| (r.clone(), span)).collect();
        let reg = self.dispatch(steps, &args, 1, span)?[0].scalar(span)?;
        self.numeric(reg, span)
    }
}
