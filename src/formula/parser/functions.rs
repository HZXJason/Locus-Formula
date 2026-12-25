//! Functions capture earlier bindings and use private local scopes. Calls
//! are expanded at compile time. The runtime needs no function stack.
use super::{
    blocks::Local, Binding, Compiler, Expr, FormulaError, IrOp, Literal, Parser, Reg, Span, Stmt,
    TokenKind, MAX_EXPANSIONS, MAX_FUNCTION_PARAMS,
};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

mod signatures;
use signatures::{argument, Parameter};

pub(super) const MAX_CALL_DEPTH: usize = 16;

#[derive(Debug, Clone)]
pub(super) struct Function {
    mode: super::LanguageMode,
    pub(super) name: String,
    params: Vec<Parameter>,
    pub(super) ordinal: usize,
    locals: Vec<Local>,
    returns: Vec<Expr>,
    results: ResultCounts,
    captures: HashMap<String, Binding>,
    span: Span,
}

/// Declared overloads may differ in their result count. Keep the possible
/// widths until the call-site arguments have selected one implementation.
/// This bounded set never needs to evaluate an expression or allocate a tuple.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ResultCounts(u128);

impl ResultCounts {
    pub(super) fn one(n: usize) -> Self {
        const { assert!(super::MAX_TUPLE_VALUES <= u128::BITS as usize) };
        debug_assert!((1..=super::MAX_TUPLE_VALUES).contains(&n));
        Self(1u128 << (n - 1))
    }

    fn contains(self, n: usize) -> bool {
        if n == 0 {
            return self.0 == 0;
        }
        self.0 & Self::one(n).0 != 0
    }

    pub(super) fn intersect(self, other: Self) -> Option<Self> {
        let common = self.0 & other.0;
        (common != 0).then_some(Self(common))
    }

    fn first(self) -> usize {
        debug_assert_ne!(self.0, 0);
        self.0.trailing_zeros() as usize + 1
    }

    pub(super) fn require(
        self,
        name: &str,
        expected: usize,
        span: Span,
    ) -> Result<(), FormulaError> {
        if self.contains(expected) {
            return Ok(());
        }
        if self.0 == 0 {
            return Err(FormulaError::new(
                format!("{name} returns no value. Use CALL to invoke it"),
                span.line,
                span.col,
            ));
        }
        if expected == 0 {
            return Err(FormulaError::new(
                format!("CALL expects a function or method with no return value, got {name}"),
                span.line,
                span.col,
            ));
        }
        if self.0.is_power_of_two() {
            return Compiler::check_results(name, self.first(), expected, span);
        }
        let choices: Vec<_> = (1..=super::MAX_TUPLE_VALUES)
            .filter(|&n| self.contains(n))
            .collect();
        Err(FormulaError::new(
            format!("{name} returns one of {choices:?} value counts, expected {expected}"),
            span.line,
            span.col,
        ))
    }
}

impl Parser {
    pub(super) fn parse_function(&mut self) -> Result<Stmt, FormulaError> {
        let method = self.at_word("METHOD");
        self.advance(); // FN or METHOD
        let ident = self.advance();
        let span = ident.span;
        let TokenKind::Ident(name) = ident.kind else {
            unreachable!()
        };
        let name = if method {
            self.advance(); // separator between the type and method name
            let (member, _) = self.record_ident()?;
            format!("{name}.{member}")
        } else {
            name
        };
        let open = self.advance();
        if open.kind != TokenKind::LParen {
            return Err(FormulaError::new(
                "Expected '(' after function name",
                open.span.line,
                open.span.col,
            ));
        }
        let params = self.parameters(open.span)?;
        let outer_mode = self.mode;
        // An imported Pine function may have been authored in a different
        // language version. Keep that version in readable translations too.
        if self.mode != super::LanguageMode::Legacy && self.at_word("MODE") {
            self.advance();
            self.mode = if self.peek().kind == TokenKind::Number(5., false) {
                super::LanguageMode::PineV5
            } else if self.peek().kind == TokenKind::Number(6., false) {
                super::LanguageMode::PineV6
            } else {
                let at = self.peek().span;
                return Err(FormulaError::new(
                    "Expected function MODE 5 or MODE 6",
                    at.line,
                    at.col,
                ));
            };
            self.advance();
        }
        let outer = self.implicit.parameters.len();
        self.implicit
            .parameters
            .extend(params.iter().map(|p| p.name.clone()));
        self.skip_newlines();
        let (locals, returns) = if self.at_word("BEGIN") {
            self.advance();
            self.parse_body(true)?
        } else {
            let assign = self.advance();
            if assign.kind != TokenKind::ColonEq {
                return Err(FormulaError::new(
                    "Use FN name(args) := expression or FN name(args) BEGIN ... RETURN ... END",
                    assign.span.line,
                    assign.span.col,
                ));
            }
            (vec![], self.parse_returns()?)
        };
        self.implicit.parameters.truncate(outer);
        let mode = std::mem::replace(&mut self.mode, outer_mode);
        Ok(Stmt::Function(Function {
            mode,
            name: name.to_ascii_uppercase(),
            ordinal: 0,
            params,
            locals,
            returns,
            results: ResultCounts::one(1),
            captures: HashMap::new(),
            span,
        }))
    }
}

// Names reserved by the expression language, including aliases. A function
// may not shadow a drawing directive or turn a forbidden call into a valid one.
pub(super) fn builtin_arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "ABS" | "SQRT" | "LN" | "LOG" | "LOG10" | "EXP" | "SIGN" | "SGN" | "FLOOR" | "CEIL"
        | "CEILING" | "ROUND" | "SIN" | "COS" | "ATAN" | "ISNAN" | "ISNULL" | "VALID"
        | "ISFINITE" | "CUMSUM" | "CUM" | "BARSLAST" | "BARSSINCE" | "ATR" | "LEN" | "SERIES" => {
            (1, 1)
        }
        "ARRAY" => (1, super::arrays::MAX_ITEMS),
        "MAX" | "MIN" => (2, usize::MAX),
        "TICKINDEX" | "ROUND_TO_MINTICK" | "NZ" | "DIFF" | "MOM" | "ROC" | "RSI" => (1, 2),
        "SMA" | "MA" | "WMA" | "SUM" | "AVEDEV" | "STDEV" => (2, 3),
        "HIGHEST" | "LOWEST" | "HIGHESTBARS" | "LOWESTBARS" => (1, 2),
        "IF" | "IFF" | "IFN" | "BETWEEN" | "CLAMP" | "FOLD" => (3, 3),
        "POW" | "MOD" | "REF" | "EMA" | "EXPMA" | "EMA_SMA" | "RMA" | "WWMA" | "DMA" | "STD"
        | "STDP" | "VAR" | "HHV" | "LLV" | "HHVBARS" | "LLVBARS" | "SLOPE" | "LINREG"
        | "FORCAST" | "CROSS" | "CROSSUP" | "CROSSOVER" | "CROSSDOWN" | "CROSSUNDER" | "COUNT"
        | "EXIST" | "EVERY" | "SCAN" | "GET" => (2, 2),
        "VALUEWHEN" => (2, 3),
        _ => return None,
    })
}

// Pre-existing helper, enum or record declarations keep their meaning.
// Only use these newer scalar built-ins if the call has no local definition.
fn scalar_builtin(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        key if super::strings::part(key).is_some() => (1, 2),
        "TIME" | "TIME_CLOSE" => (1, 5),
        "ASIN" | "ACOS" => (1, 1),
        "TIMESTAMP" => (3, 7),
        "REQUEST" => (3, 8),
        "REQUEST_LOWER" => (3, 7),
        "CURRENCY_RATE" => (2, 3),
        "FLOORMOD" => (2, 2),
        "FIXNAN" | "MISSING" => (1, 1),
        "VARIANCE" | "STRSPLIT" => (2, 3),
        "TOSTRING" => (1, 2),
        "TONUMBER" | "STRLEN" | "STRTRIM" | "STRLOWER" | "STRUPPER" => (1, 1),
        "STRCONTAINS" | "STRSTARTSWITH" | "STRENDSWITH" | "STRPOS" => (2, 2),
        "RGB" => (3, 4),
        "COLORNEW" => (2, 2),
        "COLORR" | "COLORG" | "COLORB" | "COLORT" => (1, 1),
        "GRADIENT" => (5, 5),
        _ => return None,
    })
}

pub(super) fn forbidden(name: &str) -> bool {
    matches!(
        name,
        "ZIG" | "PEAK" | "TROUGH" | "REFX" | "BACKSET" | "FLATZIG"
    )
}

impl Compiler<'_> {
    pub(super) fn define_function(&mut self, def: Function) -> Result<(), FormulaError> {
        let outer_mode = std::mem::replace(&mut self.mode, def.mode);
        let result = self.register_function(def);
        self.mode = outer_mode;
        result
    }

    fn register_function(&mut self, mut def: Function) -> Result<(), FormulaError> {
        def.ordinal = self.functions.values().map(Vec::len).sum();
        self.prepare_parameters(&mut def)?;
        let name = def.name.as_str();
        if forbidden(name)
            || builtin_arity(name).is_some()
            || self
                .functions
                .get(name)
                .is_some_and(|defs| defs.iter().any(|f| f.duplicate(&def)))
            || self.records.contains(name)
            || self.objects.handle_type(name).is_some()
            || self.enums.kind(name).is_some()
            || matches!(
                name,
                "FN" | "ARRAY"
                    | "INPUT"
                    | "PARAM"
                    | "PLOT"
                    | "HIST"
                    | "HISTOGRAM"
                    | "DRAWICON"
                    | "DRAWTEXT"
                    | "FILL"
                    | "BAND"
                    | "HLINE"
                    | "REF_LINE"
                    | "NOT"
                    | "AND"
                    | "OR"
            )
        {
            return Err(FormulaError::new(
                format!("Reserved or duplicate function '{name}'"),
                def.span.line,
                def.span.col,
            ));
        }
        // Check all names (including unused helpers) before registering the
        // function. Only earlier declarations are visible, so no call cycles.
        let mut names = def.params.iter().map(|p| p.name.clone()).collect();
        self.check_locals(
            &mut def.locals,
            &mut names,
            &mut vec![],
            &mut def.captures,
            None,
        )?;
        // A representative compatible width is enough for lexical capture.
        // Actual expansion uses the width required by this invocation.
        def.results = if def.returns.is_empty() {
            // The empty set is reserved for declarations ending in RETURN;.
            // A procedure cannot join a value expression or an implicit tuple.
            ResultCounts::default()
        } else {
            self.result_counts(&def.returns)?
        };
        let count = if def.returns.len() == 1 {
            def.results.first()
        } else {
            1
        };
        for expr in &def.returns {
            self.capture(expr, &names, &mut def.captures, count)?;
        }
        self.functions
            .entry(def.name.clone())
            .or_default()
            .push(Rc::new(def));
        Ok(())
    }

    pub(super) fn check_results(
        name: &str,
        n: usize,
        expected: usize,
        span: Span,
    ) -> Result<(), FormulaError> {
        if n != expected {
            return Err(FormulaError::new(
                format!("{name} returns {n} value(s), expected {expected}"),
                span.line,
                span.col,
            ));
        }
        Ok(())
    }

    pub(super) fn capture(
        &mut self,
        root: &Expr,
        names: &HashSet<String>,
        captures: &mut HashMap<String, Binding>,
        results: usize,
    ) -> Result<(), FormulaError> {
        let mut pending = vec![(root, results)];
        while let Some((expr, expected)) = pending.pop() {
            match expr {
                Expr::Ident(id, _) => {
                    let key = id.to_ascii_uppercase();
                    if !names.contains(&key) && !captures.contains_key(&key) {
                        captures.insert(key, self.binding(expr)?);
                    }
                }
                Expr::Field { base, field, span } => {
                    if let Expr::Ident(ident, _) = base.as_ref() {
                        let key = ident.to_ascii_uppercase();
                        if names.contains(&key) {
                            continue;
                        }
                        if !matches!(self.env.get(&key), Some(Binding::Record { .. })) {
                            if matches!(key.as_str(), "COLOR" | "DAYOFWEEK" | "FORMAT")
                                && !self.env.contains_key(&key)
                            {
                                continue;
                            }
                            if key == "TA" && !self.env.contains_key(&key) {
                                super::ta::check_field(field, *span)?;
                                continue;
                            }
                            if field == "ALL"
                                && self.drawing_member(&key).is_some()
                                && !self.env.contains_key(&key)
                            {
                                continue;
                            }
                            if self.enums.member(base, field, *span)?.is_some() {
                                continue;
                            }
                            if !self.env.contains_key(&key)
                                && (super::DisplayField::parse(&key, field).is_some()
                                    || super::context::Property::parse(&key, field, *span)?
                                        .is_some())
                            {
                                continue;
                            }
                            if key == "CURRENCY" && !self.env.contains_key(&key) {
                                super::context::currency_constant(field, *span)?;
                                continue;
                            }
                            if key == "ADJUSTMENT" && !self.env.contains_key(&key) {
                                super::tickers::adjustment(field, *span)?;
                                continue;
                            }
                            if key == "SESSION" && !self.env.contains_key(&key) {
                                super::sessions::flags::Member::parse(field, *span)?;
                                continue;
                            }
                            if key == "BARSTATE" && !self.env.contains_key(&key) {
                                super::BarStatus::parse(field, *span)?;
                                continue;
                            }
                        }
                    }
                    pending.push((base, 1));
                }
                Expr::Tuple(items, at) => {
                    Self::check_results("Tuple", items.len(), expected, *at)?;
                    pending.extend(items.iter().rev().map(|item| (item, 1)));
                }
                Expr::Unary { expr, .. } => pending.push((expr, 1)),
                Expr::Loop(repeat) => repeat.check(self, expected, names, captures)?,
                Expr::Switch(choice) => {
                    choice.capture(self, expected, names, captures, &mut pending)?;
                }
                Expr::History { base, lag, .. } => {
                    pending.push((lag, 1));
                    pending.push((base, 1));
                }
                Expr::Choice { test, yes, no, .. } => {
                    pending.push((no, 1));
                    pending.push((yes, 1));
                    pending.push((test, 1));
                }
                Expr::Chain { first, rest } => {
                    pending.extend(rest.iter().rev().map(|(_, expr, _)| (expr, 1)));
                    pending.push((first, 1));
                }
                Expr::Call { name, args, span } => {
                    let key = name.to_ascii_uppercase();
                    if let Some(input) =
                        self.feed_arguments(&key, args, *span, names.contains("REQUEST"))?
                    {
                        Self::check_results(&key, 1, expected, *span)?;
                        pending.extend(input.capture().rev().map(|value| (value, 1)));
                        continue;
                    }
                    if let Some(slots) =
                        self.rate_arguments(&key, args, *span, names.contains("REQUEST"))?
                    {
                        Self::check_results(&key, 1, expected, *span)?;
                        pending.extend(slots.into_iter().rev().flatten().map(|value| (value, 1)));
                        continue;
                    }
                    if key.starts_with('.') {
                        if let Some(ns) = super::strings::namespace(args)
                            .filter(|ns| !names.contains(*ns) && !self.env.contains_key(*ns))
                        {
                            if expected != 0 || !matches!(ns, "ARRAY" | "MAP" | "MATRIX") {
                                Self::check_results(&key, 1, expected, *span)?;
                            }
                            pending.extend(args[1..].iter().rev().map(|arg| (argument(arg), 1)));
                            continue;
                        }
                        if let Some(method) = self
                            .security_key(&key, args)
                            .filter(|_| !names.contains("REQUEST"))
                        {
                            let bound = super::requests::arguments(method, &args[1..], *span)?;
                            pending.extend(bound.capture(expected).rev());
                            continue;
                        }
                        if super::ta::namespace(args)
                            && !names.contains("TA")
                            && !self.env.contains_key("TA")
                        {
                            super::ta::arguments(&key, &args[1..], expected, *span)?;
                            pending.extend(args[1..].iter().rev().map(|arg| (argument(arg), 1)));
                            continue;
                        }
                        let namespace = super::objects::port::namespace(args).is_some_and(|ns| {
                            !names.contains(&ns)
                                && !self.env.contains_key(&ns)
                                && !self.objects.is_pool(&ns)
                        });
                        if namespace {
                            Self::check_results(&key, 1, expected, *span)?;
                            pending.extend(args[1..].iter().rev().map(|arg| (argument(arg), 1)));
                            continue;
                        }
                        if let Some(call) =
                            self.ticker_call(&key, args, *span, |ns| names.contains(ns))?
                        {
                            Self::check_results(&key, 1, expected, *span)?;
                            pending
                                .extend(call.brick.into_iter().rev().flatten().map(|arg| (arg, 1)));
                            pending.extend(call.adjustment.map(|arg| (arg, 1)));
                            pending.extend(call.session.map(|arg| (arg, 1)));
                            pending.extend(call.second.map(|arg| (arg, 1)));
                            pending.push((call.first, 1));
                            continue;
                        }
                    }
                    if key.starts_with('.')
                        && super::timeframes::namespace(args)
                        && !names.contains("TIMEFRAME")
                        && !self.env.contains_key("TIMEFRAME")
                    {
                        Self::check_results(&key, 1, expected, *span)?;
                        if let Some(arg) = super::timeframes::signature(&key, &args[1..], *span)? {
                            pending.push((arg, 1));
                        }
                        continue;
                    }
                    if expected == 0 || key.starts_with('.') || self.functions.contains_key(&key) {
                        self.check_call(&key, args, expected, *span)?;
                        pending.extend(args.iter().rev().map(|arg| (argument(arg), 1)));
                        continue;
                    }
                    if key == "MATRIX"
                        && !self.records.contains(&key)
                        && self.scalar_type(&key).is_none()
                    {
                        Self::check_results(&key, 1, expected, *span)?;
                        self.matrix_type(args, *span)?;
                        pending.extend(args.iter().skip(1).rev().map(|e| (argument(e), 1)));
                        continue;
                    }
                    if key == "MAP" && !self.records.contains(&key) {
                        Self::check_results(&key, 1, expected, *span)?;
                        self.map_types(args, *span)?;
                        if let Some(capacity) = args.get(2) {
                            pending.push((capacity, 1));
                        }
                        continue;
                    }
                    if key == "LIST" {
                        Self::check_results(&key, 1, expected, *span)?;
                        let (_, capacity) = self.list_parameters(args, *span)?;
                        pending.extend(args.iter().skip(2).rev().map(|expr| (expr, 1)));
                        if let Some(capacity) = capacity {
                            pending.push((capacity, 1));
                        }
                        continue;
                    }
                    self.check_signature(&key, args.len(), *span)?;
                    if self.is_request_builtin(&key) {
                        let bound = super::requests::arguments(&key, args, *span)?;
                        self.result_counts(std::slice::from_ref(bound.expression))?
                            .require(&key, expected, *span)?;
                        pending.extend(bound.capture(expected).rev());
                        continue;
                    }
                    Self::check_results(&key, 1, expected, *span)?;
                    if let Some(pool) = self.records.pool(&key) {
                        let fields = self.records.arguments(pool, args, *span)?;
                        pending.extend(fields.into_iter().rev().map(|(_, expr)| (expr, 1)));
                    } else if key == "MISSING" && self.scalar_type(&key).is_none() {
                        match &args[0] {
                            Expr::Ident(name, at) => {
                                self.missing_pool(name, *at)?;
                            }
                            Expr::Call {
                                name,
                                args,
                                span: at,
                            } => {
                                let key = name.to_ascii_uppercase();
                                self.collection_header(&key, args, *at)?;
                                let capacity = match key.as_str() {
                                    "LIST" => self.list_parameters(args, *at)?.1,
                                    "MAP" => args.get(2),
                                    _ => args.get(1),
                                };
                                if let Some(capacity) = capacity {
                                    pending.push((capacity, 1));
                                }
                            }
                            other => {
                                return Err(FormulaError::new(
                                    "MISSING expects a record or collection type",
                                    other.span().line,
                                    other.span().col,
                                ))
                            }
                        }
                    } else if super::objects::handles::arity(&key).is_some() {
                        pending.extend(
                            args.iter()
                                .rev()
                                .filter_map(|arg| self.capture_drawing_argument(&key, arg))
                                .map(|arg| (arg, 1)),
                        );
                    } else if key == "OBJALL" {
                        // A drawing type is a token, not a scalar capture.
                        if let Expr::Ident(name, _) = &args[0] {
                            let token = name.to_ascii_uppercase();
                            if !self.env.contains_key(&token)
                                && matches!(
                                    self.scalar_type(&token),
                                    Some(super::Scalar::Handle(_))
                                )
                            {
                                continue;
                            }
                        }
                        pending.push((&args[0], 1));
                    } else if key == "GETOBJ" {
                        // The property is a compile-time selector, never a captured name.
                        if !matches!(args.last(), Some(Expr::Ident(..) | Expr::Str(..))) {
                            return Err(FormulaError::new(
                                "GETOBJ expects a property name",
                                span.line,
                                span.col,
                            ));
                        }
                        pending.extend(args[..args.len() - 1].iter().rev().map(|expr| (expr, 1)));
                    } else if matches!(key.as_str(), "TIME" | "TIME_CLOSE")
                        && self.scalar_type(&key).is_none()
                    {
                        pending.extend(
                            super::boundaries::arguments(args, *span)?
                                .values
                                .into_iter()
                                .rev()
                                .flatten()
                                .map(|arg| (arg, 1)),
                        );
                    } else if key == "SERIES" {
                        self.external_slot(&args[0])?;
                    } else if matches!(key.as_str(), "FOLD" | "SCAN") {
                        let arity = args.len() - 1;
                        self.step_function(&args[arity], arity)?;
                        pending.extend(args[..arity].iter().rev().map(|expr| (expr, 1)));
                    } else {
                        pending.extend(args.iter().rev().map(|expr| (expr, 1)));
                    }
                }
                Expr::Number(..) | Expr::Str(..) | Expr::Color(..) => {}
                Expr::Named { span: s, .. } => {
                    return Err(FormulaError::new(
                        "Named arguments require a user function, method or TYPE constructor",
                        s.line,
                        s.col,
                    ))
                }
            }
        }
        Ok(())
    }

    pub(super) fn check_signature(
        &self,
        key: &str,
        n: usize,
        span: Span,
    ) -> Result<(), FormulaError> {
        if forbidden(key) {
            return Err(FormulaError::new(
                format!("{key} uses future bars and is disabled to keep charts and replay causal"),
                span.line,
                span.col,
            ));
        }
        let Some((min, max)) = builtin_arity(key).or_else(|| {
            self.records
                .arity(key)
                .map(|n| (n, n))
                .or_else(|| super::objects::queries::arity(key))
                .or_else(|| self.scalar_type(key).map(|_| (1, 1)))
                .or_else(|| super::objects::handles::arity(key))
                .or_else(|| (key == "MAP").then_some((2, 3)))
                .or_else(|| super::maps::arity(key).map(|n| (n, n)))
                .or_else(|| scalar_builtin(key))
        }) else {
            let message = match key {
                "LIST" => "LIST returns one collection".to_owned(),
                name if super::lists::Mutation::arity(name).is_some() => {
                    format!("Use {name} as a standalone statement")
                }
                _ => format!("Unknown function '{key}'"),
            };
            return Err(FormulaError::new(message, span.line, span.col));
        };
        if n > max || (n < min && !self.records.contains(key)) {
            let expected = if min == max {
                min.to_string()
            } else if max == usize::MAX {
                format!("at least {min}")
            } else {
                format!("{min} to {max}")
            };
            return Err(FormulaError::new(
                format!("{key} expects {expected} argument(s), got {n}"),
                span.line,
                span.col,
            ));
        }
        Ok(())
    }

    pub(super) fn external_slot(&self, arg: &Expr) -> Result<u8, FormulaError> {
        let span = arg.span();
        let Expr::Str(name, _) = arg else {
            return Err(FormulaError::new(
                "SERIES expects a quoted binding name",
                span.line,
                span.col,
            ));
        };
        self.external
            .iter()
            .position(|s| s.eq_ignore_ascii_case(name))
            .and_then(|index| u8::try_from(index).ok())
            .ok_or_else(|| {
                FormulaError::new(
                    format!("No data binding for SERIES '{name}'"),
                    span.line,
                    span.col,
                )
            })
    }

    pub(super) fn expand(
        &mut self,
        def: &Function,
        regs: &[Binding],
        results: usize,
        span: Span,
    ) -> Result<Vec<Binding>, FormulaError> {
        // Even an identity function may generate no instructions. Bound the
        // expansion count separately to prevent runaway compilation.
        if self.call_depth >= MAX_CALL_DEPTH || self.expansions >= MAX_EXPANSIONS {
            return Err(FormulaError::new(
                "Function expansion limit exceeded",
                span.line,
                span.col,
            ));
        }
        self.expansions += 1;
        self.call_depth += 1;
        let mut local = def.captures.clone();
        local.extend(
            def.params
                .iter()
                .map(|p| p.name.clone())
                .zip(regs.iter().cloned()),
        );
        self.request_bindings.enter(&self.env);
        let outer = std::mem::replace(&mut self.env, local);
        let declarations = std::mem::take(&mut self.declarations);
        for key in def.captures.keys() {
            if let Some(&rule) = declarations.get(key) {
                self.declarations.insert(key.clone(), rule);
            }
        }
        let fixed = std::mem::take(&mut self.lists.fixed_names);
        let visible = std::mem::replace(&mut self.visible_functions, def.ordinal);
        let scope = Some(super::conditions::CallScope::function(
            def.captures.keys().cloned().collect(),
            &self.branch_path,
            self.request_loops.open.is_some(),
        ));
        let outer_scope = std::mem::replace(&mut self.call_scope, scope);
        let parent = self
            .shared_calls
            .as_mut()
            .map(|calls| calls.enter(def.ordinal, span));
        let outer_mode = std::mem::replace(&mut self.mode, def.mode);
        let result = self
            .compile_locals(&def.locals)
            .and_then(|()| {
                if let [expr] = def.returns.as_slice() {
                    if results > 1 {
                        return self.tuple_values(expr, results);
                    }
                }
                def.returns
                    .iter()
                    .map(|expr| self.transferable(expr))
                    .collect()
            })
            .and_then(|values| {
                self.close_named_history()?;
                Ok(values)
            });
        let result = if let Some(parent) = parent {
            let result = result.and_then(|values| {
                self.close_shared_history(None)?;
                Ok(values)
            });
            self.shared_calls
                .as_mut()
                .expect("shared loop")
                .leave(parent);
            result
        } else {
            result
        };
        self.mode = outer_mode;
        self.env = outer;
        self.declarations = declarations;
        self.request_bindings.leave();
        self.lists.fixed_names = fixed;
        self.visible_functions = visible;
        self.call_scope = outer_scope;
        self.call_depth -= 1;
        result
    }

    pub(super) fn scan(&mut self, args: &[Expr], span: Span) -> Result<Reg, FormulaError> {
        let initial = self.compile_expr(&args[0])?;
        let Some(seed) = self.const_value(initial).filter(|v| v.is_finite()) else {
            let s = args[0].span();
            return Err(FormulaError::new(
                "SCAN seed must be a finite constant or INPUT",
                s.line,
                s.col,
            ));
        };
        let step = self.step_function(&args[1], 1)?;
        let previous = self.emit(
            IrOp::Previous {
                seed: Literal(seed.to_bits()),
                intrabar: false,
            },
            span,
        )?;
        let src = self.apply_function(&step, &[Binding::Series(previous)], span)?;
        let src = self.guarded_update(previous, src, span)?;
        self.emit(IrOp::Scan { previous, src }, span)
    }

    pub(super) fn fold(&mut self, args: &[Expr], span: Span) -> Result<Reg, FormulaError> {
        let count = self.compile_expr(&args[0])?;
        let n = self.require_period(count, 1, MAX_EXPANSIONS, "FOLD", span)?;
        if self.const_value(count) != Some(n as f64) {
            return Err(FormulaError::new(
                "FOLD count must be an integer",
                span.line,
                span.col,
            ));
        }
        let mut acc = self.compile_expr(&args[1])?;
        let step = self.step_function(&args[2], 2)?;
        for i in 0..n {
            let idx = self.emit_const(i as f64, span)?;
            acc =
                self.apply_function(&step, &[Binding::Series(acc), Binding::Series(idx)], span)?;
        }
        Ok(acc)
    }
}
