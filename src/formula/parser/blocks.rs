//! Statement bodies disappear at compilation. A loop expands a bounded number
//! of ordinary register assignments. Persistent declarations also carry state
//! between iterations, without changing a caller's bindings.
use super::{
    Binding, Compiler, Expr, FormulaError, IrOp, Literal, Parser, Reg, Scalar, Span, TokenKind,
    MAX_EXPANSIONS, MAX_FORMULA_STATEMENTS, MAX_TUPLE_VALUES,
};
use std::collections::{HashMap, HashSet};

mod global;
mod loops;
use loops::{Flow, Loop};
pub(super) use loops::{LoopExpr, ResultLoop, SharedCalls};

pub(super) const MAX_NESTING: usize = 16;

#[derive(Debug, Clone)]
pub(super) struct Unpack {
    pub(super) names: Vec<Option<String>>,
    pub(super) call: Expr,
}

#[derive(Debug, Clone)]
pub(super) enum Local {
    Assign(String, Expr),
    Typed(Box<super::declarations::Declaration>),
    Compound(super::assignments::Compound),
    Unpack(Unpack),
    Mutation(super::lists::Mutation),
    SetField(super::records::Update),
    Invoke(Expr),
    Procedure(Expr),
    Draw {
        name: String,
        args: Vec<Expr>,
        span: Span,
    },
    Persistent {
        declared: Option<super::Scalar>,
        intrabar: bool,
        list: Option<super::lists::Elements>,
        name: String,
        seed: Expr,
        span: Span,
    },
    If(Box<Branch>),
    Loop(Box<Loop>),
    Tail {
        values: Vec<Expr>,
        count: usize,
    },
    Jump {
        stop: bool,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub(super) struct Branch {
    condition: Condition,
    yes: Vec<Local>,
    no: Vec<Local>,
    // Deterministic register order, including tuples and names defined by both paths.
    merge: Vec<String>,
    span: Span,
}

#[derive(Debug, Clone)]
enum Condition {
    If(Expr),
    Once(Option<Expr>),
}

pub(super) struct StateSlot {
    name: String,
    previous: Reg,
    record: bool,
    span: Span,
}

fn error(span: Span, message: impl Into<String>) -> FormulaError {
    FormulaError::new(message, span.line, span.col)
}

impl Parser {
    pub(super) fn count_statement(&mut self) -> Result<(), FormulaError> {
        if self.statements >= MAX_FORMULA_STATEMENTS {
            return Err(error(
                self.peek().span,
                format!("Too many statements (max {MAX_FORMULA_STATEMENTS})"),
            ));
        }
        self.statements += 1;
        Ok(())
    }

    pub(super) fn at_word(&self, name: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(s) if s.eq_ignore_ascii_case(name))
    }

    pub(super) fn word(&mut self, name: &str) -> Result<(), FormulaError> {
        if !self.at_word(name) {
            return Err(error(self.peek().span, format!("Expected {name}")));
        }
        self.advance();
        Ok(())
    }

    fn consume(&mut self, kind: TokenKind, label: &str) -> Result<(), FormulaError> {
        if self.peek().kind != kind {
            return Err(error(self.peek().span, format!("Expected {label}")));
        }
        self.advance();
        Ok(())
    }

    pub(super) fn local_name(&mut self) -> Result<String, FormulaError> {
        let tok = self.advance();
        if let TokenKind::Ident(s) = tok.kind {
            let name = s.to_ascii_uppercase();
            if !matches!(
                name.as_str(),
                "NOT"
                    | "BEGIN"
                    | "END"
                    | "RETURN"
                    | "FOR"
                    | "TO"
                    | "DO"
                    | "IF"
                    | "ELSE"
                    | "ELSEIF"
                    | "THEN"
            ) {
                return Ok(name);
            }
        }
        Err(error(tok.span, "Expected a variable name"))
    }

    // Both sides of destructuring have an explicit, statically known arity.
    pub(super) fn bracket_list<T>(
        &mut self,
        parse: fn(&mut Self) -> Result<T, FormulaError>,
    ) -> Result<Vec<T>, FormulaError> {
        let span = self.advance().span;
        let mut items = Vec::new();
        loop {
            self.skip_newlines();
            if items.len() >= MAX_TUPLE_VALUES {
                return Err(error(
                    self.peek().span,
                    format!("At most {MAX_TUPLE_VALUES} return values"),
                ));
            }
            items.push(parse(self)?);
            self.skip_newlines();
            if self.peek().kind == TokenKind::RBracket {
                self.advance();
                break;
            }
            self.consume(TokenKind::Comma, "',' or ']'")?;
        }
        if items.len() < 2 {
            return Err(error(span, "Expected at least two values inside brackets"));
        }
        Ok(items)
    }

    pub(super) fn parse_unpack(&mut self) -> Result<Unpack, FormulaError> {
        let span = self.peek().span;
        let mut names = self.bracket_list(|p| {
            if p.peek().kind == TokenKind::Star {
                p.advance();
                Ok(None)
            } else {
                p.local_name().map(Some)
            }
        })?;
        // A single '_' was a legal variable in older formulas. Repeated
        // underscores were never legal, so they can be used as discards.
        let discard = names.iter().flatten().filter(|name| *name == "_").count() > 1;
        let mut seen = HashSet::new();
        for slot in &mut names {
            if discard && slot.as_deref() == Some("_") {
                *slot = None;
            } else if let Some(name) = slot {
                if !seen.insert(name.as_str()) {
                    return Err(error(span, "Expected unique names on the left of ':='"));
                }
            }
        }
        self.consume(TokenKind::ColonEq, "':=' after ']'")?;
        self.skip_newlines();
        let call = self.parse_expr()?;
        if !matches!(
            call,
            Expr::Call { .. } | Expr::Switch(_) | Expr::Loop(_) | Expr::Tuple(..)
        ) {
            return Err(error(
                call.span(),
                "Expected a function returning multiple values",
            ));
        }
        for name in names.iter().flatten() {
            self.note_write(name);
        }
        Ok(Unpack { names, call })
    }

    pub(super) fn parse_returns(&mut self) -> Result<Vec<Expr>, FormulaError> {
        self.skip_newlines();
        if self.peek().kind == TokenKind::LBracket {
            self.bracket_list(Self::parse_expr)
        } else {
            self.parse_expr().map(|e| vec![e])
        }
    }

    pub(super) fn parse_persistent(&mut self) -> Result<Local, FormulaError> {
        let intrabar = self.at_word("VARIP");
        let span = self.advance().span;
        let declared = self.take_type();
        let name = self.local_name()?;
        self.consume(TokenKind::ColonEq, "':=' for a VAR seed")?;
        self.skip_newlines();
        let seed = self.parse_expr()?;
        Ok(Local::Persistent {
            declared,
            intrabar,
            name,
            seed,
            span,
            list: None,
        })
    }

    // Explicit CALL keeps bare top-level expressions available as legacy plots.
    pub(super) fn starts_procedure_call(&self) -> bool {
        self.at_word("CALL")
            && ((matches!(self.peek_at(1).kind, TokenKind::Ident(_))
                && matches!(self.peek_at(2).kind, TokenKind::LParen | TokenKind::Dot))
                || (self.mode != super::LanguageMode::Legacy
                    && self.peek_at(1).kind == TokenKind::LParen))
    }

    pub(super) fn parse_procedure_call(&mut self) -> Result<Expr, FormulaError> {
        self.advance();
        let expr = self.parse_expr()?;
        if !matches!(&expr, Expr::Call { .. }) {
            return Err(error(expr.span(), "CALL expects a function or method call"));
        }
        Ok(expr)
    }

    pub(super) fn parse_body(
        &mut self,
        allow_void: bool,
    ) -> Result<(Vec<Local>, Vec<Expr>), FormulaError> {
        let locals = self.locals(0)?;
        self.word("RETURN")?;
        self.count_statement()?;
        let returns = if allow_void && self.peek().kind == TokenKind::Semicolon {
            Vec::new()
        } else {
            self.parse_returns()?
        };
        self.skip_separators();
        self.word("END")?;
        Ok((locals, returns))
    }

    fn branch(&mut self, depth: usize) -> Result<Local, FormulaError> {
        let span = self.advance().span; // IF or ELSEIF
        if depth >= MAX_NESTING {
            return Err(error(span, "IF / FOR nesting too deep (max 16)"));
        }
        self.skip_newlines();
        let condition = self.parse_expr()?;
        self.skip_newlines();
        self.word("THEN")?;
        let yes = self.locals(depth + 1)?;
        if yes.is_empty() {
            return Err(error(span, "Expected an assignment after THEN"));
        }
        let no = if self.at_word("ELSEIF") {
            self.count_statement()?;
            // The final arm consumes the single END for the entire chain.
            vec![self.branch(depth + 1)?]
        } else {
            let rest = if self.at_word("ELSE") {
                let start = self.advance().span;
                let body = self.locals(depth + 1)?;
                if body.is_empty() {
                    return Err(error(start, "Expected an assignment after ELSE"));
                }
                body
            } else {
                Vec::new()
            };
            self.word("END")?;
            rest
        };
        Ok(Local::If(Box::new(Branch {
            condition: Condition::If(condition),
            yes,
            no,
            merge: Vec::new(),
            span,
        })))
    }

    fn once_branch(&mut self, depth: usize) -> Result<Local, FormulaError> {
        let span = self.advance().span;
        if depth >= MAX_NESTING {
            return Err(error(span, "ONCE nesting too deep (max 16)"));
        }
        self.skip_newlines();
        let test = if self.at_word("DO") {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.skip_newlines();
        self.word("DO")?;
        let yes = self.locals(depth + 1)?;
        if yes.is_empty() {
            return Err(error(span, "Expected a statement after ONCE … DO"));
        }
        self.word("END")?;
        Ok(Local::If(Box::new(Branch {
            condition: Condition::Once(test),
            yes,
            no: Vec::new(),
            merge: Vec::new(),
            span,
        })))
    }

    fn locals(&mut self, depth: usize) -> Result<Vec<Local>, FormulaError> {
        let mut body = Vec::new();
        self.skip_separators();
        while !self.at_word("RETURN")
            && !self.at_word("END")
            && !self.at_word("ELSE")
            && !self.at_word("ELSEIF")
            && self.peek().kind != TokenKind::Eof
        {
            self.count_statement()?;
            let span = self.peek().span;
            let stmt = if let Some(update) = self.compound_statement() {
                Local::Compound(update?)
            } else if self.at_word("IF") {
                self.branch(depth)?
            } else if self.at_word("ONCE") && self.has_delimiter("DO") {
                self.once_branch(depth)?
            } else if self.starts_typed_binding() {
                Local::Typed(self.parse_typed_binding()?)
            } else if (self.at_word("VAR") || self.at_word("VARIP"))
                && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
            {
                self.parse_persistent()?
            } else if self.at_word("FOR")
                || (self.at_word("SHARED") || self.at_word("RUNTIME"))
                    && matches!(&self.peek_at(1).kind, TokenKind::Ident(key)
                    if key.eq_ignore_ascii_case("FOR") || key.eq_ignore_ascii_case("WHILE"))
                || self.at_word("WHILE")
                    && !matches!(self.peek_at(1).kind, TokenKind::ColonEq | TokenKind::Dot)
            {
                self.parse_loop(depth)?
            } else if (self.at_word("BREAK") || self.at_word("CONTINUE"))
                && !matches!(
                    self.peek_at(1).kind,
                    TokenKind::ColonEq | TokenKind::Dot | TokenKind::LParen
                )
            {
                let stop = self.at_word("BREAK");
                self.advance();
                Local::Jump { stop, span }
            } else if self.peek().kind == TokenKind::LBracket {
                Local::Unpack(self.parse_unpack()?)
            } else if self.is_field_update() {
                Local::SetField(self.parse_field_update()?)
            } else if self.starts_procedure_call() {
                Local::Procedure(self.parse_procedure_call()?)
            } else if self.starts_switch() {
                Local::Invoke(self.parse_expr()?)
            } else if self.is_method_statement() {
                Local::Invoke(self.parse_method_statement()?)
            } else if matches!(self.peek().kind, TokenKind::Ident(_))
                && self.peek_at(1).kind == TokenKind::LParen
            {
                let expr = self.parse_expr()?;
                let Expr::Call { name, .. } = &expr else {
                    return Err(error(span, "Expected a statement call"));
                };
                if super::lists::Mutation::arity(&name.to_ascii_uppercase()).is_some() {
                    Local::Mutation(super::lists::Mutation::parse(expr)?)
                } else {
                    Local::Invoke(expr)
                }
            } else {
                let name = self.local_name()?;
                self.consume(TokenKind::ColonEq, "':=' for a local assignment")?;
                self.skip_newlines();
                let value = self.parse_expr()?;
                self.note_write(&name);
                Local::Assign(name, value)
            };
            body.push(stmt);
            if !matches!(self.peek().kind, TokenKind::Semicolon | TokenKind::Newline)
                && !self.at_word("END")
                && !self.at_word("ELSE")
                && !self.at_word("ELSEIF")
            {
                return Err(error(
                    self.peek().span,
                    "Expected ';' or newline after local statement",
                ));
            }
            self.skip_separators();
        }
        Ok(body)
    }
}

impl Compiler<'_> {
    fn error_message<'a>(
        &self,
        name: &str,
        args: &'a [Expr],
        span: Span,
        shadowed: bool,
    ) -> Result<Option<&'a Expr>, FormulaError> {
        if shadowed
            || self.env.contains_key("RUNTIME")
            || !name.eq_ignore_ascii_case(".ERROR")
            || !matches!(args.first(), Some(Expr::Ident(id,_)) if id.eq_ignore_ascii_case("runtime"))
        {
            return Ok(None);
        }
        let [_, arg] = args else {
            return Err(error(span, "runtime.error expects one message"));
        };
        Ok(Some(match arg {
            Expr::Named { name, value, .. } if name == "MESSAGE" => value.as_ref(),
            Expr::Named { .. } => return Err(error(arg.span(), "runtime.error expects message")),
            other => other,
        }))
    }

    pub(super) fn call_procedure(&mut self, expr: &Expr) -> Result<(), FormulaError> {
        let Expr::Call { name, args, span } = expr else {
            return Err(error(expr.span(), "CALL expects a function or method call"));
        };
        let key = name.to_ascii_uppercase();
        if key.starts_with('.') {
            self.method_values(&key, args, 0, *span)?;
        } else {
            self.user_values(&key, args, 0, *span, None)?;
        }
        Ok(())
    }

    pub(super) fn invoke(&mut self, expr: &Expr) -> Result<(), FormulaError> {
        if let Expr::Call { name, args, span } = expr {
            if let Some((kind, values)) = self.event_args(name, args, *span, false)? {
                return self.emit_event(kind, values, *span);
            }
            if name.eq_ignore_ascii_case("MAX_BARS_BACK")
                && !self
                    .functions
                    .get("MAX_BARS_BACK")
                    .is_some_and(|defs| defs.iter().any(|f| f.ordinal < self.visible_functions))
            {
                return self.configure_history(args, *span);
            }
            if let Some(arg) = self.error_message(name, args, *span, false)? {
                let msg = self.scalar_expr(arg)?;
                let message = self.checked_scalar(
                    "runtime.error",
                    Some(super::Scalar::Text),
                    msg,
                    arg.span(),
                )?;
                let when = self.list_guard(*span)?;
                self.emit(
                    super::IrOp::Raise {
                        when,
                        reason: super::RaiseReason::Message(message),
                        line: span.line as u32,
                        column: span.col as u32,
                        scope: self.lists.scope,
                    },
                    *span,
                )?;
                return Ok(());
            }
        }
        self.binding(expr).map(|_| ())
    }

    pub(super) fn check_locals(
        &mut self,
        body: &mut [Local],
        names: &mut HashSet<String>,
        indices: &mut Vec<[Option<String>; 2]>,
        captures: &mut HashMap<String, Binding>,
        enclosing: Option<&HashSet<String>>,
    ) -> Result<(), FormulaError> {
        let mut private = HashSet::new();
        for stmt in body {
            match stmt {
                Local::Procedure(expr) => self.capture(expr, names, captures, 0)?,
                Local::Invoke(expr) => {
                    if let Expr::Call { name, args, span } = expr {
                        if let Some((_, values)) =
                            self.event_args(name, args, *span, names.contains("LOG"))?
                        {
                            for arg in values {
                                self.capture(arg, names, captures, 1)?;
                            }
                            continue;
                        }
                        if let Some(message) =
                            self.error_message(name, args, *span, names.contains("RUNTIME"))?
                        {
                            self.capture(message, names, captures, 1)?;
                            continue;
                        }
                        let key = name.to_ascii_uppercase();
                        // Resolve once, in declaration order. A later helper with a
                        // directive's name must not change this function's meaning.
                        if !key.starts_with('.') && !self.functions.contains_key(&key) {
                            if key == "MAX_BARS_BACK" {
                                if !matches!(args.as_slice(), [Expr::Ident(..), _]) {
                                    return Err(error(
                                        *span,
                                        "MAX_BARS_BACK expects (variable, depth)",
                                    ));
                                }
                                for arg in args {
                                    self.capture(arg, names, captures, 1)?;
                                }
                                continue;
                            }
                            super::objects::check_command(&key, args, *span)?;
                            for arg in args.iter() {
                                if let Some(value) = self.capture_drawing_argument(&key, arg) {
                                    self.capture(value, names, captures, 1)?;
                                }
                            }
                            *stmt = Local::Draw {
                                name: key,
                                args: std::mem::take(args),
                                span: *span,
                            };
                            continue;
                        }
                    }
                    self.capture(expr, names, captures, 1)?;
                }
                Local::Draw { .. } => unreachable!("already resolved drawing statement"),
                Local::SetField(u) => {
                    self.capture(&u.base, names, captures, 1)?;
                    self.capture(&u.value, names, captures, 1)?;
                }
                Local::Mutation(m) => {
                    if let Some(field) = &m.field {
                        self.capture(field, names, captures, 1)?;
                    } else if !names.contains(&m.target) && !captures.contains_key(&m.target) {
                        let Some(binding @ (Binding::List(_) | Binding::Map(_))) =
                            self.env.get(&m.target)
                        else {
                            return Err(error(
                                m.span,
                                format!(
                                    "Expected a local LIST, parameter or global LIST '{}'",
                                    m.target
                                ),
                            ));
                        };
                        captures.insert(m.target.clone(), binding.clone());
                    }
                    for arg in &m.args {
                        self.capture(arg, names, captures, 1)?;
                    }
                }
                Local::Typed(decl) => {
                    let name = &decl.name;
                    if indices.iter().flatten().flatten().any(|s| s == name) {
                        return Err(error(decl.span, "Cannot shadow a FOR index or item"));
                    }
                    if (names.contains(name)
                        && !enclosing.is_some_and(|outer| outer.contains(name)))
                        || !private.insert(name.clone())
                    {
                        return Err(error(decl.span, format!("Duplicate declaration '{name}'")));
                    }
                    self.capture(&decl.value, names, captures, 1)?;
                    names.insert(name.clone());
                }
                Local::Persistent {
                    name,
                    seed,
                    span,
                    list,
                    ..
                } => {
                    if indices.iter().flatten().flatten().any(|s| s == name) {
                        return Err(error(*span, "Cannot shadow a FOR index or item"));
                    }
                    // Bindings from a surrounding lexical scope may be
                    // shadowed. Same-scope declarations must remain unique.
                    if (names.contains(name)
                        && !enclosing.is_some_and(|outer| outer.contains(name)))
                        || !private.insert(name.clone())
                    {
                        return Err(error(*span, format!("Duplicate VAR or parameter '{name}'")));
                    }
                    // Preserve existing user functions named LIST. Only a direct
                    // VAR initializer without a matching FN is a constructor.
                    if let Expr::Call {
                        name: key,
                        args,
                        span,
                    } = seed
                    {
                        if key.eq_ignore_ascii_case("LIST") && !self.functions.contains_key("LIST")
                        {
                            let (element, capacity) = self.list_parameters(args, *span)?;
                            if let Some(capacity) = capacity {
                                self.capture(capacity, names, captures, 1)?;
                            }
                            for arg in args.iter().skip(2) {
                                self.capture(arg, names, captures, 1)?;
                            }
                            *list = Some(element);
                            names.insert(name.clone());
                            continue;
                        }
                    }
                    self.capture(seed, names, captures, 1)?;
                    names.insert(name.clone());
                }
                Local::If(branch) => {
                    if let Condition::If(expr) | Condition::Once(Some(expr)) = &branch.condition {
                        self.capture(expr, names, captures, 1)?;
                    }
                    let mut yes = names.clone();
                    let mut no = names.clone();
                    self.check_locals(&mut branch.yes, &mut yes, indices, captures, Some(names))?;
                    self.check_locals(&mut branch.no, &mut no, indices, captures, Some(names))?;
                    // A branch-private name has no value after the join unless
                    // it was already bound, or every branch defines it.
                    branch.merge = yes.intersection(&no).cloned().collect();
                    branch.merge.sort_unstable();
                    names.extend(branch.merge.iter().cloned());
                }
                Local::Compound(u) => {
                    if indices.iter().flatten().flatten().any(|s| s == &u.name) {
                        return Err(error(u.span, "Cannot assign to a FOR index"));
                    }
                    if !names.contains(&u.name) {
                        return Err(error(
                            u.span,
                            format!(
                                "Compound assignment requires a local binding for '{}'",
                                u.name
                            ),
                        ));
                    }
                    self.capture(&u.rhs, names, captures, 1)?;
                }
                Local::Assign(name, expr) => {
                    if indices.iter().flatten().flatten().any(|s| s == name) {
                        return Err(error(expr.span(), "Cannot assign to a FOR index"));
                    }
                    self.capture(expr, names, captures, 1)?;
                    names.insert(name.clone());
                }
                Local::Unpack(u) => {
                    if indices
                        .iter()
                        .flatten()
                        .flatten()
                        .any(|s| u.names.iter().flatten().any(|n| n == s))
                    {
                        return Err(error(u.call.span(), "Cannot assign to a FOR index"));
                    }
                    self.capture(&u.call, names, captures, u.names.len())?;
                    names.extend(u.names.iter().flatten().cloned());
                }
                Local::Loop(repeat) => self.check_loop(repeat, names, indices, captures)?,
                Local::Tail { values, count } => {
                    let n = if values.len() == 1 { *count } else { 1 };
                    for value in values {
                        self.capture(value, names, captures, n)?;
                    }
                }
                Local::Jump { span, .. } if indices.is_empty() => {
                    return Err(error(*span, "BREAK and CONTINUE require an enclosing loop"));
                }
                Local::Jump { .. } => {}
            }
        }
        if let Some(outer) = enclosing {
            // Even two identically named declarations belong to different
            // arms. Only ordinary assignments participate in the join.
            for name in private {
                if !outer.contains(&name) {
                    names.remove(&name);
                }
            }
        }
        Ok(())
    }

    pub(super) fn tuple_values(
        &mut self,
        expr: &Expr,
        count: usize,
    ) -> Result<Vec<Binding>, FormulaError> {
        match expr {
            Expr::Tuple(items, span) => {
                Self::check_results("Tuple", items.len(), count, *span)?;
                items.iter().map(|item| self.transferable(item)).collect()
            }
            Expr::Switch(choice) => self.switch_values(choice, count),
            Expr::Loop(repeat) => repeat.lower(self, count),
            Expr::Call { name, args, span } => {
                let key = name.to_ascii_uppercase();
                if key.starts_with('.') {
                    self.method_values(&key, args, count, *span)
                } else if self.functions.contains_key(&key) {
                    self.user_values(&key, args, count, *span, None)
                } else {
                    self.check_signature(&key, args.len(), *span)?;
                    if self.is_request_builtin(&key) {
                        return self.request_values(&key, args, count, *span);
                    }
                    Err(error(
                        *span,
                        format!("{key} returns 1 value(s), expected {count}"),
                    ))
                }
            }
            _ => Err(error(
                expr.span(),
                "Expected a function returning multiple values",
            )),
        }
    }

    pub(super) fn unpack(&mut self, u: &Unpack) -> Result<(), FormulaError> {
        let results = self.tuple_values(&u.call, u.names.len())?;
        // Commit all new names together, after evaluating all arguments.
        for (name, value) in u.names.iter().zip(results) {
            if let Some(name) = name {
                self.assign_binding(name.clone(), value, u.call.span())?;
            }
        }
        Ok(())
    }

    fn loop_index(&mut self, expr: &Expr) -> Result<i32, FormulaError> {
        let reg = self.compile_expr(expr)?;
        self.const_value(reg)
            .filter(|v| v.fract() == 0. && v.abs() <= f64::from(i32::MAX))
            .map(|v| v as i32)
            .ok_or_else(|| error(expr.span(), "FOR requires constant integer bounds or INPUT. For dynamic bounds, add LIMIT before DO"))
    }

    // A seed can itself be NA. Keep the "has run" bit separate from the
    // value. The first-execution flag must use the same clock as its slot.
    pub(super) fn activation(&mut self, span: Span, intrabar: bool) -> Result<Reg, FormulaError> {
        let previous = self.emit(
            IrOp::Previous {
                seed: Literal(0_f64.to_bits()),
                intrabar,
            },
            span,
        )?;
        let fresh = self.emit(
            IrOp::Unary {
                op: super::UnaryOp::Not,
                src: previous,
            },
            span,
        )?;
        let when = match self.list_guard(span)? {
            Some(outer) => self.binary_expr(super::BinaryOp::And, outer, fresh, span)?,
            None => fresh,
        };
        let src = self.binary_expr(super::BinaryOp::Or, previous, when, span)?;
        self.emit(IrOp::Store { previous, src }, span)?;
        Ok(when)
    }

    fn scalar_origin(
        &mut self,
        seed: &Expr,
        src: Reg,
        declared: Option<super::Scalar>,
        intrabar: bool,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        if intrabar && matches!(self.scalars.get(src), super::Scalar::Handle(_)) {
            return Err(error(
                span,
                "Drawing references roll back between ticks. Use VAR instead of VARIP",
            ));
        }
        let value = self.const_value(src);
        let previous = self.emit(
            IrOp::Previous {
                seed: Literal(value.unwrap_or(f64::NAN).to_bits()),
                intrabar,
            },
            span,
        )?;
        let kind = self.scalars.get(src);
        // Preserve the old numeric literal recurrence rules. Explicit
        // casts, typed symbols and dynamic seeds retain their kind.
        if declared.is_some()
            || kind.symbol()
            // TRUE/FALSE have numeric payloads but require BOOL typing in
            // strict expressions, including the first pass around a loop.
            || (kind == super::Scalar::Bool && self.mode == super::LanguageMode::PineV6)
            || (value.is_none() && kind != super::Scalar::Missing)
            || matches!(seed, Expr::Call{name,..}
                        if super::Scalar::from_name(&name.to_ascii_uppercase())==Some(kind)
                            && !self.functions.contains_key(&name.to_ascii_uppercase()))
        {
            self.tag(previous, kind);
        }
        Ok(previous)
    }

    fn seed_variable(
        &mut self,
        name: &str,
        seed: &Expr,
        declared: Option<super::Scalar>,
        intrabar: bool,
        span: Span,
        state: &mut Vec<StateSlot>,
    ) -> Result<(), FormulaError> {
        // Literal and input seeds keep the original single-register path.
        // A call, rolling sample or object edit in a seed runs only on the
        // first active evaluation, including when this helper starts late.
        let first_new_root = self.ops.len();
        let guard = if self.default_expression(seed) {
            None
        } else {
            Some(self.activation(span, intrabar)?)
        };
        let outer = self.lists.seed_start;
        self.lists.seed_start = (!intrabar).then_some(first_new_root);
        let initial = match guard {
            Some(when) => self.with_clock(when, |c| c.typed_seed(name, seed, declared)),
            None => self.typed_seed(name, seed, declared),
        };
        self.lists.seed_start = outer;
        let initial = initial?;
        self.persistent_type(name, declared);
        let (previous, binding) = match initial {
            Binding::Series(src) => {
                let previous = self.scalar_origin(seed, src, declared, intrabar, span)?;
                let value = self.const_value(src);
                let current = if value.is_some() {
                    previous
                } else {
                    let cond = match guard {
                        Some(g) => g,
                        None => self.activation(span, intrabar)?,
                    };
                    self.emit(
                        IrOp::If {
                            cond,
                            then_r: src,
                            else_r: previous,
                        },
                        span,
                    )?
                };
                (previous, Binding::Series(current))
            }
            Binding::Record { pool, id } => {
                // The hidden one-item list also keeps the handle reachable
                // when the record pool is compacted after a close.
                let slot = self.record_slot(pool, intrabar, span)?;
                let zero = self.emit_const(0., span)?;
                let old = self.read_list(slot, Some(zero), span)?;
                let cond = match guard {
                    Some(g) => g,
                    None => self.activation(span, intrabar)?,
                };
                let id = self.emit(
                    IrOp::If {
                        cond,
                        then_r: id,
                        else_r: old,
                    },
                    span,
                )?;
                (slot, Binding::Record { pool, id })
            }
            Binding::List(_) | Binding::Matrix(_) | Binding::Map(_) => {
                let (root, other, kind) = match initial {
                    Binding::List(r) => (r, None, "LIST"),
                    Binding::Matrix(r) => (r, None, "MATRIX"),
                    Binding::Map(map) => (map.keys, Some(map.values), "MAP"),
                    _ => unreachable!(),
                };
                let alias = self.is_view(root) || usize::from(root) < first_new_root;
                if alias && self.shared_calls.is_some() {
                    return Err(error(
                        span,
                        format!("VAR seed is an existing {kind}. Use an alias or .COPY()"),
                    ));
                }
                if !alias {
                    self.retain_storage(&initial);
                    if intrabar {
                        self.make_intrabar(root, span)?;
                        if let Some(values) = other {
                            self.make_intrabar(values, span)?;
                        }
                    }
                }
                return self.bind_collection_variable(name, initial, intrabar, alias, guard, span);
            }
            _ => {
                return Err(error(
                    span,
                    "VAR seed expects a scalar, record or mutable LIST",
                ))
            }
        };
        self.request_bindings.declare(name, previous, &self.env);
        state.push(StateSlot {
            name: name.into(),
            previous,
            record: matches!(binding, Binding::Record { .. }),
            span,
        });
        self.env.insert(name.into(), binding);
        Ok(())
    }

    pub(super) fn global_variable(
        &mut self,
        mut var: Local,
        state: &mut Vec<StateSlot>,
    ) -> Result<(), FormulaError> {
        let Local::Persistent {
            name,
            seed,
            span,
            list,
            ..
        } = &mut var
        else {
            unreachable!("only VAR declarations reach this scope")
        };
        self.objects.rebind(name, *span)?;
        if self.env.contains_key(name) {
            return Err(error(*span, format!("Duplicate VAR or binding '{name}'")));
        }
        if let Expr::Call {
            name: key,
            args,
            span,
        } = seed
        {
            if key.eq_ignore_ascii_case("LIST") && !self.functions.contains_key("LIST") {
                *list = Some(self.list_parameters(args, *span)?.0);
            }
        }
        self.lower_block(&[var], state, &mut Flow::default())
    }

    pub(super) fn compile_locals(&mut self, body: &[Local]) -> Result<(), FormulaError> {
        if self.shared_calls.is_some() {
            return self.lower_shared_call(body);
        }
        let mut state = Vec::new();
        self.lower_block(body, &mut state, &mut Flow::default())?;
        self.finish_state(state)
    }

    fn scalar_feedback(
        &mut self,
        name: &str,
        previous: Reg,
        src: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        self.compatible(previous, src, span)?;
        let kind = self.scalars.get(previous);
        if matches!(kind, super::Scalar::Bool | super::Scalar::Int) {
            self.checked_scalar(name, Some(kind), src, span)
        } else {
            Ok(src)
        }
    }

    pub(super) fn finish_state(&mut self, state: Vec<StateSlot>) -> Result<(), FormulaError> {
        self.request_bindings.close(state.len());
        // Every store reads the final SSA binding. The runtime copies the
        // results together after evaluation, according to the slot's clock.
        for slot in state {
            let previous = slot.previous;
            if slot.record {
                let pool = self.list_pool(previous).expect("record state");
                let id = self.record_id(&self.env[&slot.name], pool, slot.span)?;
                let guard = self.list_guard(slot.span)?;
                let store =
                    self.edit_list(previous, super::lists::Change::Push(id), guard, slot.span)?;
                if let IrOp::ListWrite { deferred, .. } = &mut self.ops[usize::from(store)] {
                    *deferred = true;
                }
                continue;
            }
            let Some(Binding::Series(src)) = self.env.get(&slot.name).cloned() else {
                return Err(error(
                    slot.span,
                    format!("VAR '{}' must stay numeric", slot.name),
                ));
            };
            if src != previous {
                let src = self.scalar_feedback(&slot.name, previous, src, slot.span)?;
                let src = self.guarded_update(previous, src, slot.span)?;
                self.emit(IrOp::Store { previous, src }, slot.span)?;
            }
        }
        Ok(())
    }

    // A call inside an untaken statement branch must hold its own feedback
    // slots. Window operators still sample the original bar clock on both
    // paths, as with the IF() expression. No dispatch is needed at runtime.
    pub(super) fn guarded_update(
        &mut self,
        previous: Reg,
        mut src: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        for i in (0..self.branch_path.len()).rev() {
            let (cond, active) = self.branch_path[i];
            let (then_r, else_r) = if active {
                (src, previous)
            } else {
                (previous, src)
            };
            src = self.emit(
                IrOp::If {
                    cond,
                    then_r,
                    else_r,
                },
                span,
            )?;
        }
        Ok(src)
    }

    fn merge_reg(
        &mut self,
        cond: Reg,
        then_r: Reg,
        else_r: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        self.compatible_selection(then_r, else_r, span)?;
        let a_kind = self.scalars.get(then_r);
        let b_kind = self.scalars.get(else_r);
        if a_kind != b_kind {
            // Do not conflate values with identical payloads but different types.
            return self.emit(
                IrOp::If {
                    cond,
                    then_r,
                    else_r,
                },
                span,
            );
        }
        if then_r == else_r {
            return Ok(then_r);
        }
        let q = self.scalars.qualifier_for(IrOp::If {
            cond,
            then_r,
            else_r,
        });
        if matches!(
            (self.const_value(then_r), self.const_value(else_r)),
            (Some(a), Some(b)) if a.to_bits() == b.to_bits()
        ) {
            return self.qualify_value(then_r, q, span);
        }
        if let Some(v) = self.const_value(cond) {
            return self.qualify_value(if super::is_truthy(v) { then_r } else { else_r }, q, span);
        }
        self.emit(
            IrOp::If {
                cond,
                then_r,
                else_r,
            },
            span,
        )
    }

    fn lower_arm(
        &mut self,
        body: &[Local],
        state: &mut Vec<StateSlot>,
        flow: &mut Flow<'_>,
    ) -> Result<(), FormulaError> {
        if body.is_empty() {
            return Ok(());
        }
        self.with_block_history(body, flow.active.map(|p| p.0), |c| {
            c.lower_scope(body, state, flow, true)
        })
    }

    fn lower_scope(
        &mut self,
        mut body: &[Local],
        state: &mut Vec<StateSlot>,
        flow: &mut Flow<'_>,
        restore_names: bool,
    ) -> Result<(), FormulaError> {
        let base = state.len();
        let fixed_base = self.lists.fixed_names.len();
        let scope = flow.scope_depth();
        let mut shadowed = Vec::new();
        while let Some(pos) = body.iter().position(|s| s.declaration().is_some()) {
            // Capture the binding immediately before its declaration. An
            // assignment earlier in this arm can already have changed it.
            self.lower_block(&body[..pos], state, flow)?;
            let (name, span) = body[pos].declaration().expect("declaration");
            if restore_names {
                shadowed.push((name, self.env.get(name).cloned()));
            }
            if flow.in_loop() && matches!(body[pos], Local::Persistent { .. }) {
                self.open_loop_state(&body[pos], flow)?;
            } else {
                self.lower_block(&body[pos..=pos], state, flow)?;
            }
            if restore_names {
                if let Some(calls) = &mut self.shared_calls {
                    calls.shadow(name, Some(span));
                }
            }
            body = &body[pos + 1..];
        }
        self.lower_block(body, state, flow)?;
        if restore_names && self.shared_calls.is_none() {
            self.close_named_history()?;
        }
        if !shadowed.is_empty() || flow.scope_depth() > scope {
            // Store the final version before popping the branch predicate.
            // An inactive branch must retain its last accepted state.
            self.close_loop_scope(flow, scope)?;
            self.finish_state(state.split_off(base))?;
            if let Some(calls) = &mut self.shared_calls {
                calls.unshadow(shadowed.len());
            }
            for (name, outer) in shadowed {
                if let Some(binding) = outer {
                    self.env.insert(name.clone(), binding);
                } else {
                    self.env.remove(name);
                }
            }
        }
        if restore_names {
            self.lists.fixed_names.truncate(fixed_base);
        }
        Ok(())
    }

    fn lower_branch(
        &mut self,
        branch: &Branch,
        state: &mut Vec<StateSlot>,
        flow: &mut Flow<'_>,
    ) -> Result<(), FormulaError> {
        let cond = match &branch.condition {
            Condition::If(expr) => self.condition(expr)?,
            Condition::Once(expr) => self.once_gate(expr.as_ref(), branch.span, flow)?,
        };
        let incoming = self.env.clone();
        if matches!(branch.condition, Condition::Once(_)) {
            self.with_clock(cond, |c| c.lower_arm(&branch.yes, state, flow))?;
        } else {
            self.branch_path.push((cond, true));
            let result = self.lower_arm(&branch.yes, state, flow);
            self.branch_path.pop();
            result?;
        }
        let yes = std::mem::replace(&mut self.env, incoming.clone());
        self.branch_path.push((cond, false));
        let result = self.lower_arm(&branch.no, state, flow);
        self.branch_path.pop();
        result?;
        let no = std::mem::replace(&mut self.env, incoming);
        for name in &branch.merge {
            let value = self.merge_binding(cond, &yes[name], &no[name], branch.span, name)?;
            self.env.insert(name.clone(), value);
        }
        Ok(())
    }

    pub(super) fn merge_binding(
        &mut self,
        cond: Reg,
        yes: &Binding,
        no: &Binding,
        span: Span,
        name: &str,
    ) -> Result<Binding, FormulaError> {
        let value = match (yes, no) {
            (Binding::List(a), Binding::List(b)) if a == b => Binding::List(*a),
            (Binding::Map(a), Binding::Map(b)) if a == b => Binding::Map(*a),
            (Binding::Matrix(a), Binding::Matrix(b)) if a == b => Binding::Matrix(*a),
            (Binding::Drawing(a), Binding::Drawing(b)) if a == b => Binding::Drawing(*a),
            (Binding::List(_) | Binding::Matrix(_) | Binding::Map(_), _)
            | (_, Binding::List(_) | Binding::Matrix(_) | Binding::Map(_)) => {
                self.select_collection(cond, yes, no, span)?
            }
            (Binding::Record { pool, id }, Binding::Series(missing))
            | (Binding::Series(missing), Binding::Record { pool, id })
                if self.scalars.get(*missing) == Scalar::Missing =>
            {
                let (then_r, else_r) = if matches!(yes, Binding::Record { .. }) {
                    (*id, *missing)
                } else {
                    (*missing, *id)
                };
                Binding::Record {
                    pool: *pool,
                    id: self.emit(
                        IrOp::If {
                            cond,
                            then_r,
                            else_r,
                        },
                        span,
                    )?,
                }
            }
            (Binding::Record { pool: a, id: x }, Binding::Record { pool: b, id: y }) if a == b => {
                Binding::Record {
                    pool: *a,
                    id: self.merge_reg(cond, *x, *y, span)?,
                }
            }
            (Binding::Series(a), Binding::Series(b)) => {
                Binding::Series(self.merge_reg(cond, *a, *b, span)?)
            }
            (Binding::Array(a), Binding::Array(b)) if a.len() == b.len() => {
                if a == b {
                    Binding::Array(a.clone())
                } else {
                    let merged = a
                        .iter()
                        .zip(b.iter())
                        .map(|(&x, &y)| self.merge_reg(cond, x, y, span))
                        .collect::<Result<Vec<_>, _>>()?;
                    Binding::Array(merged.into())
                }
            }
            _ => {
                return Err(error(
                    span,
                    format!(
                        "IF branches for '{name}' need like types or arrays of the same length"
                    ),
                ))
            }
        };

        Ok(value)
    }

    fn lower_segment(
        &mut self,
        body: &[Local],
        state: &mut Vec<StateSlot>,
        flow: &mut Flow<'_>,
    ) -> Result<(), FormulaError> {
        for stmt in body {
            match stmt {
                Local::Mutation(m) => self.mutate(m)?,
                Local::Draw { name, args, span } => self.object_command(name, args, *span)?,
                Local::SetField(u) => self.set_field(u)?,
                Local::Compound(u) => self.apply_compound(u)?,
                Local::Invoke(expr) => self.invoke(expr)?,
                Local::Procedure(expr) => self.call_procedure(expr)?,
                Local::Typed(decl) => self.declare_scalar(decl, false)?,
                Local::Persistent {
                    name,
                    seed,
                    span,
                    intrabar,
                    list: Some(element),
                    declared,
                } => {
                    if declared.is_some() {
                        return Err(error(*span, "A scalar variable cannot hold a LIST"));
                    }
                    self.persistent_type(name, None);
                    let lifetime = if *intrabar {
                        super::lists::Lifetime::Tick
                    } else {
                        super::lists::Lifetime::Bar
                    };
                    let binding = self.new_list(*element, seed, lifetime, *span)?;
                    self.bind_collection_variable(name, binding, *intrabar, false, None, *span)?;
                }
                Local::Persistent {
                    name,
                    seed,
                    span,
                    list: None,
                    intrabar,
                    declared,
                } => {
                    self.seed_variable(name, seed, *declared, *intrabar, *span, state)?;
                }
                Local::If(branch) => self.lower_branch(branch, state, flow)?,
                Local::Assign(name, expr) => {
                    let binding = self.transferable(expr)?;
                    if matches!(binding, Binding::Array(_)) && state.iter().any(|s| s.name == *name)
                    {
                        return Err(error(
                            expr.span(),
                            format!("VAR '{name}' must stay numeric"),
                        ));
                    }
                    self.assign_binding(name.clone(), binding, expr.span())?;
                }
                Local::Unpack(u) => self.unpack(u)?,
                Local::Loop(repeat) => {
                    self.lower_loop(repeat, state, flow, false, 0)?;
                }
                Local::Tail { values, .. } => self.loop_tail(values, flow.result_width, flow)?,
                Local::Jump { stop, span } => self.lower_jump(flow, *stop, *span)?,
            }
        }
        Ok(())
    }
}
