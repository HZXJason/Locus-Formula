//! Lower statements using declaration scopes. In Pine `=` creates a binding
//! (possibly shadowing a parent), whereas `:=` must find an existing one.
use super::{arrow, error, Kind, Line, Lower, Node, Result, K};
use std::collections::HashMap;

pub(super) fn returns_void(line: &Line, arrow: usize) -> bool {
    // Pine infers a function's result from the final expression, including
    // the last branch of an if/else or a switch used as that expression.
    let mut tail = line;
    let mut last = &line.nodes[arrow + 2..];
    while last.is_empty() || matches!(last[0].word(), "if" | "else" | "switch" | "for" | "while") {
        let Some(child) = tail.body.last() else {
            return false;
        };
        tail = child;
        last = &child.nodes;
        if let Some(i) = super::arrow(last) {
            last = &last[i + 2..];
        }
    }
    match last {
        [ns, dot, f, args] if dot.is(K::Dot) && args.is(K::LParen) => match ns.word() {
            "table" => {
                matches!(f.word(), "cell" | "clear" | "delete" | "merge_cells")
                    || f.word().starts_with("cell_set_")
                    || f.word().starts_with("set_")
            }
            "line" | "label" | "box" | "linefill" | "polyline" => {
                f.word() == "delete" || f.word().starts_with("set_")
            }
            "array" => matches!(
                f.word(),
                "push" | "clear" | "set" | "unshift" | "insert" | "sort" | "reverse" | "fill"
            ),
            "runtime" => f.word() == "error",
            "log" => matches!(f.word(), "info" | "warning" | "error"),
            _ => false,
        },
        [f, args] => f.word() == "alert" && args.is(K::LParen),
        _ => false,
    }
}

fn assignment(nodes: &[Node]) -> Option<usize> {
    nodes
        .iter()
        .position(|n| matches!(n.kind, K::Eq | K::ColonEq | K::Compound(_)))
}

pub(super) fn array_type(ty: &[Node]) -> Option<&[Node]> {
    match ty {
        [a, l, elem @ .., r]
            if a.word() == "array" && l.is(K::Lt) && r.is(K::Gt) && !elem.is_empty() =>
        {
            Some(elem)
        }
        [elem @ .., empty]
            if !elem.is_empty() && empty.is(K::LBracket) && empty.inner.is_empty() =>
        {
            Some(elem)
        }
        _ => None,
    }
}

pub(super) fn scalar_type(ty: &[Node]) -> Option<&'static str> {
    match ty.last()?.word() {
        "int" => Some("int"),
        "float" => Some("float"),
        "bool" => Some("bool"),
        "string" => Some("string"),
        "color" => Some("color"),
        _ => None,
    }
}

impl Lower {
    // Native INPUT bindings are immutable. Only inputs with a later Pine
    // write need a mutable copy. Preserve the public input key and settings.
    pub(super) fn find_writes(&mut self, lines: &[Line]) {
        for line in lines {
            if let [name, op, ..] = &line.nodes[..] {
                if matches!(op.kind, K::ColonEq | K::Compound(_)) {
                    self.assigned.insert(name.word().to_owned());
                }
            }
            self.find_writes(&line.body);
        }
    }

    pub(super) fn statements(&mut self, mut lines: &[Line], returns: bool) -> Result<()> {
        while let Some((line, rest)) = lines.split_first() {
            let count = rest.iter().take_while(|l| l.word() == "else").count();
            let (arms, next) = rest.split_at(count);
            let tail = returns && next.is_empty();
            let start = self.out.len();
            self.statement(line, arms, tail)?;
            if self.scopes.len() == 1 && !self.inline_inputs.is_empty() {
                self.out
                    .splice(start..start, std::mem::take(&mut self.inline_inputs));
            }
            self.put(arms.last().unwrap_or(line).end(), K::Semicolon);
            lines = next;
        }
        Ok(())
    }

    fn statement(&mut self, line: &Line, arms: &[Line], tail: bool) -> Result<()> {
        let nodes = &line.nodes[..];
        let at = line.at();
        match line.word() {
            "type" | "method" | "enum" if self.lookup(line.word()).is_some() => {}
            "method" if arrow(nodes).is_some() => {}
            "type" | "enum" if self.scopes.len() == 1 && arms.is_empty() => {
                let Some((name, kind)) = super::types::Shape::declaration(line)? else {
                    unreachable!()
                };
                if self.types.insert(name.clone(), kind).is_some() || self.lookup(&name).is_some() {
                    return Err(error(at, format!("Duplicate Pine type '{name}'")));
                }
                return self.emit_type(line, &name, kind);
            }
            "import" | "library" | "strategy" | "indicator" | "export" | "method" | "type"
            | "enum" | "study" | "else" => {
                return Err(error(
                    at,
                    format!("Unsupported or misplaced Pine statement '{}'", line.word()),
                ))
            }
            "if" | "while" | "for" | "switch" => {
                if tail {
                    self.word(at, "RETURN")
                }
                return self.control(nodes, line, arms, tail);
            }
            _ => {}
        }
        if let Some(i) = arrow(nodes) {
            if !arms.is_empty() || self.scopes.len() != 1 {
                return Err(error(at, "Pine functions must be declared at global scope"));
            }
            return self.function(line, i);
        }
        if let Some(i) = assignment(nodes) {
            let (lhs, rest) = nodes.split_at(i);
            let op = &rest[0];
            let rhs = &rest[1..];
            if lhs.is_empty() || rhs.is_empty() {
                return Err(error(op.span, "Incomplete Pine assignment"));
            }
            let control = matches!(rhs[0].word(), "switch" | "if" | "for" | "while");
            if !control {
                Self::plain(line, arms)?
            }
            if let [base, path @ ..] = lhs {
                if !op.is(K::Eq)
                    && !path.is_empty()
                    && path.chunks(2).all(|part| {
                        matches!(part,
                    [dot,field] if dot.is(K::Dot) && !field.word().is_empty())
                    })
                {
                    if !self
                        .lookup(base.word())
                        .is_some_and(|b| b.kind == Kind::Value)
                    {
                        return Err(error(base.span, "Expected a writable Pine record"));
                    }
                    self.expr(lhs)?;
                    self.emit(op);
                    if control {
                        self.control(rhs, line, arms, true)?
                    } else {
                        self.expr(rhs)?;
                    }
                    if tail {
                        self.put(line.end(), K::Semicolon);
                        self.word(at, "RETURN");
                        self.expr(lhs)?;
                    }
                    return Ok(());
                }
            }
            let var = lhs.last().unwrap();
            if var.is(K::LBracket) && lhs.len() == 1 && op.is(K::Eq) {
                return self.unpack(var, rhs, line, arms, tail);
            }
            let new = op.is(K::Eq);
            let mut ty = &lhs[..lhs.len() - 1];
            let scalar = scalar_type(ty);
            let target = if new {
                self.new_name(var)?
            } else {
                if !ty.is_empty() {
                    return Err(error(var.span, "Unsupported Pine assignment target"));
                }
                let b = self.lookup(var.word()).ok_or_else(|| {
                    error(
                        var.span,
                        format!("Pine reassignment before declaration of '{}'", var.word()),
                    )
                })?;
                if b.kind != Kind::Value {
                    return Err(error(var.span, "Cannot reassign this Pine binding"));
                }
                let target = b.target.clone();
                self.literals.remove(&target);
                target
            };
            let mut kind = Kind::Value;
            let mut literal = None;
            if new && matches!(rhs,[f,g] if f.word()=="plot" && g.is(K::LParen)) {
                if !ty.is_empty() {
                    return Err(error(at, "Unsupported Pine plot declaration"));
                }
                self.drawing(&rhs[0], &rhs[1], Some(&target))?;
                kind = Kind::Plot;
            } else {
                if new && super::calls::input_width(rhs) == Some(rhs.len()) {
                    if ty.first().is_some_and(|n| n.word() == "var") {
                        ty = &ty[1..];
                    }
                    if rhs.get(2).is_some_and(|n| n.word() == "enum")
                        && self
                            .resolve_type(ty)?
                            .is_some_and(|(_, k)| k == super::types::Shape::Enum)
                    {
                        ty = &[];
                    }
                    if self.scopes.len() != 1
                        || ty.len() > 1
                        || ty.first().is_some_and(|n| {
                            !matches!(n.word(), "int" | "float" | "bool" | "string" | "color")
                        })
                    {
                        return Err(error(
                            at,
                            "Pine inputs require an ordinary global declaration",
                        ));
                    }
                    ty = &[];
                    kind = Kind::Input;
                }
                if new && rhs[0].word() == "hline" {
                    kind = Kind::Level
                }
                // Both array<T> and T[] are declarations. The initializer
                // supplies the same element type to the native LIST.
                let keep = usize::from(
                    ty.first()
                        .is_some_and(|n| matches!(n.word(), "var" | "varip")),
                );
                let custom = self.resolve_type(&ty[keep..])?;
                if custom.is_some() {
                    ty = &ty[..keep];
                }
                let array = array_type(&ty[keep..])
                    .map(|t| self.array_element(t))
                    .transpose()?;
                if let [ns, dot, m, args] = rhs {
                    if new
                        && ns.word() == "array"
                        && dot.is(K::Dot)
                        && m.word() == "from"
                        && args.is(K::LParen)
                    {
                        if tail
                            || (ty.len() != keep && array.is_none())
                            || ty.first().is_some_and(|n| n.word() == "varip")
                        {
                            return Err(error(var.span, "Unsupported Pine array.from declaration"));
                        }
                        self.array_from(args, var, &target, array.as_deref(), keep == 1)?;
                        self.bind(var, target, kind, None, None);
                        return Ok(());
                    }
                }
                let mut check_list = None;
                if let Some(elem) = array.as_deref() {
                    // Direct constructors must match the declared element. A
                    // library may also return an array or an array-valued field.
                    let ctor = match rhs {
                        [ns, dot, m, lt, t @ .., gt, args]
                            if ns.word() == "array"
                                && dot.is(K::Dot)
                                && m.word() == "new"
                                && lt.is(K::Lt)
                                && gt.is(K::Gt)
                                && !t.is_empty()
                                && args.is(K::LParen) =>
                        {
                            Some(self.array_element(t)?)
                        }
                        [ns, dot, m, args]
                            if ns.word() == "array" && dot.is(K::Dot) && args.is(K::LParen) =>
                        {
                            m.word().strip_prefix("new_").map(str::to_owned)
                        }
                        _ => None,
                    };
                    if let Some(ctor) = ctor {
                        if ctor != elem {
                            return Err(error(
                                var.span,
                                "Expected a matching typed Pine array constructor",
                            ));
                        }
                    } else {
                        check_list = Some(elem);
                    }
                    ty = &ty[..keep]
                }
                if ty.len() > 3
                    || ty.iter().any(|n| {
                        !matches!(
                            n.word(),
                            "int"
                                | "float"
                                | "bool"
                                | "string"
                                | "color"
                                | "line"
                                | "box"
                                | "label"
                                | "table"
                                | "linefill"
                                | "polyline"
                                | "var"
                                | "varip"
                                | "series"
                                | "simple"
                                | "const"
                        )
                    })
                {
                    return Err(error(
                        ty[0].span,
                        "Unsupported Pine type or collection declaration",
                    ));
                }
                for t in ty {
                    self.emit(t)
                }
                // Native persistent variables default to FLOAT when the
                // declaration omits a type. Preserve an integer Pine seed
                // when passing such a binding to a typed library parameter.
                if new
                    && keep == 1
                    && ty.len() == 1
                    && matches!(rhs, [n] if matches!(n.kind, K::Number(_,false)))
                {
                    self.word(rhs[0].span, "int");
                }
                let typed_na = matches!(rhs,[ctor,args] if matches!(ctor.word(),"line"|"box"|"label"|"table"|"linefill"|"polyline") && args.is(K::LParen) && matches!(&args.inner[..],[v] if v.word()=="na"));
                if new && typed_na && !ty.last().is_some_and(|t| t.word() == rhs[0].word()) {
                    self.emit(&rhs[0])
                }
                self.word(var.span, &target);
                self.put(op.span, if new { K::ColonEq } else { op.kind.clone() });
                if new && keep == 0 && custom.is_none() && !control && kind == Kind::Value {
                    literal = match rhs {
                        [one] if matches!(one.kind, K::Number(..) | K::HexColor(_) | K::Str(_)) => {
                            Some(one.kind.clone())
                        }
                        _ => self
                            .input_color(rhs)
                            .map(K::HexColor)
                            .or_else(|| self.literal_text(rhs).map(K::Str)),
                    };
                    if let Some(K::Str(s)) = &literal {
                        self.size += s.len();
                        if self.size > super::MAX_FORMULA_SOURCE_BYTES * 4 {
                            return Err(error(at, "Pine literal expansion too large"));
                        }
                    }
                }
                if let Some((symbol, shape)) = custom {
                    if matches!(rhs,[v] if v.word()=="na") && shape == super::types::Shape::Record {
                        self.word(at, "MISSING");
                        self.put(at, K::LParen);
                        self.word(at, &symbol);
                    } else {
                        self.word(at, &format!("__pine_checked_{symbol}"));
                        self.put(at, K::LParen);
                        if control {
                            self.control(rhs, line, arms, true)?;
                        } else {
                            self.expr(rhs)?;
                        }
                    }
                    self.put(line.end(), K::RParen);
                } else if let Some(element) = check_list {
                    self.checked_list(element, at)?;
                    self.put(at, K::LParen);
                    if control {
                        self.control(rhs, line, arms, true)?;
                    } else {
                        self.expr(rhs)?;
                    }
                    self.put(line.end(), K::RParen);
                } else if kind == Kind::Input {
                    self.input_call(rhs)?;
                } else if control {
                    self.control(rhs, line, arms, true)?;
                } else if typed_na {
                    self.word(rhs[0].span, "na");
                } else if let [call, args] = rhs {
                    if call.word() == "hline" && args.is(K::LParen) {
                        self.drawing(call, args, None)?
                    } else {
                        self.expr(rhs)?
                    }
                } else {
                    self.expr(rhs)?
                }
            }
            if tail {
                self.put(arms.last().unwrap_or(line).end(), K::Semicolon);
                self.word(var.span, "RETURN");
                self.word(var.span, &target);
            }
            if kind == Kind::Input && self.assigned.contains(var.word()) {
                self.next += 1;
                let copy = format!("__pine_mutable_{}", self.next);
                self.put(line.end(), K::Semicolon);
                self.word(var.span, &copy);
                self.put(var.span, K::ColonEq);
                self.word(var.span, &target);
                self.bind(var, copy, Kind::Value, None, scalar);
            } else if new {
                self.bind(var, target, kind, literal, scalar)
            }
            return Ok(());
        }
        Self::plain(line, arms)?;
        if let [call, args] = nodes {
            if matches!(call.word(), "plot" | "hline" | "fill") && args.is(K::LParen) {
                return self.drawing(call, args, None);
            }
        }
        if tail {
            self.word(at, "RETURN")
        } else if self.user_call_statement(nodes)? {
            self.word(at, "CALL")
        } else if nodes.len() == 1 && self.scopes.len() > 1 && self.lookup(line.word()).is_some() {
            // Discarding a read of a local (a common branch tail) must
            // neither publish an output nor discard a side-effecting call.
            self.next += 1;
            self.word(at, &format!("__pine_unused_{}", self.next));
            self.put(at, K::ColonEq);
        } else if !matches!(line.word(), "break" | "continue")
            && !nodes.last().is_some_and(|n| n.is(K::LParen))
        {
            return Err(error(at, "Expected a Pine assignment or function call"));
        }
        self.expr(nodes)
    }

    fn user_call_statement(&self, nodes: &[Node]) -> Result<bool> {
        use super::library::Member;
        match nodes {
            [name, args] if args.is(K::LParen) => Ok(self.functions.contains(name.word())),
            [ns, dot, name, args] if dot.is(K::Dot) && args.is(K::LParen) => {
                if let Some(api) = self.imports.get(ns.word()) {
                    return Ok(matches!(
                        api.exports.get(name.word()),
                        Some(Member::Function | Member::Method)
                    ));
                }
                Ok(self.lookup(ns.word()).is_some() && self.method_target(name)?.is_some())
            }
            _ => Ok(false),
        }
    }

    fn plain(line: &Line, arms: &[Line]) -> Result<()> {
        if let Some(n) = line.body.first().or(arms.first()) {
            return Err(error(n.at(), "Unexpected Pine block or indentation"));
        }
        Ok(())
    }

    fn unpack(
        &mut self,
        lhs: &Node,
        rhs: &[Node],
        line: &Line,
        arms: &[Line],
        tail: bool,
    ) -> Result<()> {
        let mut declared = Vec::new();
        self.emit(lhs);
        for (i, part) in Self::parts(&lhs.inner).enumerate() {
            let [n] = part else {
                return Err(error(lhs.span, "Expected a variable in Pine tuple"));
            };
            if i > 0 {
                self.put(n.span, K::Comma)
            }
            if n.word() == "_" && !tail {
                self.put(n.span, K::Star)
            } else {
                let target = self.new_name(n)?;
                self.word(n.span, &target);
                declared.push((n, target))
            }
        }
        self.put(lhs.end, K::RBracket);
        self.put(lhs.end, K::ColonEq);
        if matches!(rhs[0].word(), "if" | "switch" | "for" | "while") {
            self.control(rhs, line, arms, true)?
        } else {
            self.expr(rhs)?
        }
        if tail {
            self.put(arms.last().unwrap_or(line).end(), K::Semicolon);
            self.word(lhs.span, "RETURN");
            self.put(lhs.span, K::LBracket);
            for (i, (n, target)) in declared.iter().enumerate() {
                if i > 0 {
                    self.put(n.span, K::Comma);
                }
                self.word(n.span, target);
            }
            self.put(lhs.end, K::RBracket);
        }
        for (n, target) in declared {
            self.bind(n, target, Kind::Value, None, None)
        }
        Ok(())
    }

    fn function(&mut self, line: &Line, i: usize) -> Result<()> {
        let at = line.at();
        let method = i == 3 && line.word() == "method";
        let [name, params] = &line.nodes[usize::from(method)..i] else {
            return Err(error(
                at,
                "Expected Pine function name(parameters) => expression",
            ));
        };
        if name.word().is_empty() || !params.is(K::LParen) {
            return Err(error(at, "Invalid Pine function declaration"));
        }
        if method {
            let receiver = Self::parts(&params.inner).next().unwrap_or_default();
            let Some((var, ty)) = receiver.split_last() else {
                return Err(error(at, "Expected a typed Pine method receiver"));
            };
            if var.word().is_empty() {
                return Err(error(var.span, "Expected a typed Pine method receiver"));
            }
            let ty = match ty {
                [q, rest @ ..] if matches!(q.word(), "series" | "simple") => rest,
                _ => ty,
            };
            self.methods.insert(name.word().to_owned());
            self.word(at, "METHOD");
            if let Some((symbol, _)) = self.resolve_type(ty)? {
                self.word(at, &symbol);
            } else if let Some(element) = array_type(ty) {
                self.word(element[0].span, "LIST");
            } else if let [t] = ty {
                self.emit(t);
            } else {
                return Err(error(at, "Expected a typed Pine method receiver"));
            }
            self.put(at, K::Dot);
            self.word(at, &self.symbol(name.word(), true));
        } else {
            self.functions.insert(name.word().to_owned());
            self.word(at, "FN");
            self.word(at, &self.symbol(name.word(), false));
        }
        self.emit(params);
        self.scopes.push(HashMap::new());
        if !params.inner.is_empty() {
            for (j, part) in Self::parts(&params.inner).enumerate() {
                let index = part.iter().position(|n| n.is(K::Eq)).unwrap_or(part.len());
                if index == 0 {
                    return Err(error(params.span, "Expected Pine parameter name"));
                }
                let p = &part[index - 1];
                if j > 0 {
                    self.put(p.span, K::Comma)
                }
                let ty = &part[..index - 1];
                let qualifier = usize::from(
                    ty.first()
                        .is_some_and(|t| matches!(t.word(), "series" | "simple")),
                );
                if let Some((symbol, _)) = self.resolve_type(&ty[qualifier..])? {
                    if !method || j != 0 {
                        self.word(p.span, &symbol);
                    }
                } else if let Some(elem) = array_type(&ty[qualifier..]) {
                    let element = self.array_element(elem)?;
                    let span = elem[0].span;
                    self.word(span, "LIST");
                    self.put(span, K::Lt);
                    self.word(span, &element);
                    self.put(span, K::Gt);
                } else if !method || j != 0 {
                    for t in ty {
                        self.emit(t)
                    }
                }
                self.new_name(p)?;
                let target = format!("__pine_arg_{}", p.word());
                self.word(p.span, &target);
                if index < part.len() {
                    self.put(part[index].span, K::Eq);
                    self.expr(&part[index + 1..])?
                }
                self.bind(p, target, Kind::Value, None, scalar_type(ty))
            }
        }
        self.put(params.end, K::RParen);
        if !self.module.is_empty() {
            self.word(params.end, "MODE");
            self.put(params.end, K::Number(if self.v5 { 5. } else { 6. }, false));
        }
        let inline = &line.nodes[i + 2..];
        let tail_call_void = line.body.last().is_some_and(|last| {
            let mut end=last;
            while let Some(child)=end.body.last() {end=child;}
            matches!(&end.nodes[..],[n,args] if args.is(K::LParen) && self.procedures.contains(n.word()))
        });
        if returns_void(line, i) || tail_call_void {
            if !method {
                self.procedures.insert(name.word().to_owned());
            }
            self.word(at, "BEGIN");
            if inline.is_empty() {
                self.statements(&line.body, false)?;
            } else {
                Self::plain(line, &[])?;
                self.expr(inline)?;
                self.put(line.end(), K::Semicolon);
            }
            self.word(line.end(), "RETURN");
            self.put(line.end(), K::Semicolon);
            self.word(line.end(), "END");
        } else if inline.is_empty() {
            if line.body.is_empty() {
                return Err(error(at, "Missing Pine function body"));
            }
            self.word(at, "BEGIN");
            self.statements(&line.body, true)?;
            self.word(at, "END")
        } else {
            self.put(at, K::ColonEq);
            if matches!(inline[0].word(), "switch" | "if" | "for" | "while") {
                self.control(inline, line, &[], true)?
            } else {
                Self::plain(line, &[])?;
                self.expr(inline)?
            }
        }
        self.scopes.pop();
        Ok(())
    }

    fn branch(&mut self, l: &Line, value: bool) -> Result<()> {
        if l.body.is_empty() {
            return Err(error(l.at(), "Expected an indented Pine block"));
        }
        self.scopes.push(HashMap::new());
        if value {
            self.word(l.at(), "BEGIN")
        }
        self.statements(&l.body, value)?;
        if value {
            self.word(l.at(), "END")
        }
        self.scopes.pop();
        Ok(())
    }

    fn control(&mut self, head: &[Node], line: &Line, arms: &[Line], value: bool) -> Result<()> {
        let at = head[0].span;
        if line.body.is_empty() {
            return Err(error(at, "Expected an indented Pine block"));
        }
        if head[0].word() != "if" && !arms.is_empty() {
            return Err(error(arms[0].at(), "Unexpected Pine else"));
        }
        match head[0].word() {
            "if" => {
                if value {
                    self.word(at, "SWITCH");
                    self.word(at, "WHEN")
                } else {
                    self.word(at, "IF")
                }
                self.expr(&head[1..])?;
                self.word(at, "THEN");
                self.branch(line, value)?;
                let mut closed = false;
                for arm in arms {
                    if closed {
                        return Err(error(arm.at(), "Unexpected Pine else"));
                    }
                    match &arm.nodes[1..] {
                        [] => {
                            self.word(arm.at(), "ELSE");
                            closed = true
                        }
                        [test, rest @ ..] if test.word() == "if" => {
                            self.word(arm.at(), if value { "WHEN" } else { "ELSEIF" });
                            self.expr(rest)?;
                            self.word(arm.at(), "THEN")
                        }
                        _ => return Err(error(arm.at(), "Expected else or else if")),
                    }
                    self.branch(arm, value)?;
                }
            }
            "switch" if !value => {
                // A statement switch can mutate an outer binding. Use an
                // IF chain and evaluate any selector once, before the arms.
                let selector = if head.len() > 1 {
                    self.next += 1;
                    let key = format!("__pine_switch_{}", self.next);
                    self.word(at, &key);
                    self.put(at, K::ColonEq);
                    self.expr(&head[1..])?;
                    self.put(head.last().unwrap().end, K::Semicolon);
                    Some(key)
                } else {
                    None
                };
                let mut closed = false;
                for (j, choice) in line.body.iter().enumerate() {
                    let i = arrow(&choice.nodes)
                        .ok_or_else(|| error(choice.at(), "Expected => in Pine switch"))?;
                    if closed {
                        return Err(error(choice.at(), "Pine default arm must be last"));
                    }
                    if i == 0 && j > 0 {
                        self.word(choice.at(), "ELSE");
                        closed = true;
                    } else {
                        self.word(choice.at(), if j == 0 { "IF" } else { "ELSEIF" });
                        if i == 0 {
                            self.word(choice.at(), "TRUE");
                            closed = true;
                        } else if let Some(key) = &selector {
                            self.word(choice.at(), key);
                            self.put(choice.at(), K::EqEq);
                            self.put(choice.at(), K::LParen);
                            self.expr(&choice.nodes[..i])?;
                            self.put(choice.nodes[i].span, K::RParen);
                        } else {
                            self.expr(&choice.nodes[..i])?;
                        }
                        self.word(choice.at(), "THEN");
                    }
                    let arm = &choice.nodes[i + 2..];
                    if arm.is_empty() {
                        self.branch(choice, false)?;
                    } else {
                        Self::plain(choice, &[])?;
                        let single = Line {
                            indent: choice.indent,
                            nodes: arm.to_vec(),
                            body: Vec::new(),
                        };
                        self.scopes.push(HashMap::new());
                        self.statements(&[single], false)?;
                        self.scopes.pop();
                    }
                }
            }
            "switch" => {
                self.word(at, "SWITCH");
                self.expr(&head[1..])?;
                for choice in &line.body {
                    let i = arrow(&choice.nodes)
                        .ok_or_else(|| error(choice.at(), "Expected => in Pine switch"))?;
                    if i == 0 {
                        self.word(choice.at(), "ELSE")
                    } else {
                        self.word(choice.at(), "WHEN");
                        self.expr(&choice.nodes[..i])?;
                        self.word(choice.at(), "THEN")
                    }
                    let arm = &choice.nodes[i + 2..];
                    if arm.is_empty() {
                        self.branch(choice, true)?
                    } else {
                        Self::plain(choice, &[])?;
                        self.expr(arm)?
                    }
                }
            }
            "for" | "while" => {
                // Runtime FOR rereads its endpoint. v5 evaluates both
                // endpoints once, in order, before any body mutations.
                let mut fixed = None;
                if self.v5 && head[0].word() == "for" && head.get(2).is_some_and(|s| s.is(K::Eq)) {
                    let bounds = &head[3..];
                    let to = bounds
                        .iter()
                        .position(|n| n.word() == "to")
                        .ok_or_else(|| error(at, "Expected to in Pine for loop"))?;
                    let by = bounds
                        .iter()
                        .position(|n| n.word() == "by")
                        .unwrap_or(bounds.len());
                    if to == 0 || by <= to + 1 {
                        return Err(error(at, "Missing Pine for loop bound"));
                    }
                    if value {
                        if !matches!(&bounds[to+1..by],[n] if matches!(n.kind,K::Number(..))) {
                            return Err(error(
                                at,
                                "Dynamic endpoints in Pine v5 loop expressions are not supported",
                            ));
                        }
                    } else {
                        self.next += 1;
                        let first = format!("__pine_first_{}", self.next);
                        let end = format!("__pine_last_{}", self.next);
                        for (name, expr) in [(&first, &bounds[..to]), (&end, &bounds[to + 1..by])] {
                            self.word(at, name);
                            self.put(at, K::ColonEq);
                            self.expr(expr)?;
                            self.put(at, K::Semicolon);
                        }
                        fixed = Some((first, end, by));
                    }
                }
                self.word(at, "RUNTIME");
                self.emit(&head[0]);
                self.scopes.push(HashMap::new());
                if head[0].word() == "while" {
                    self.expr(&head[1..])?
                } else {
                    let [_, index, sep, bounds @ ..] = head else {
                        return Err(error(at, "Incomplete Pine for loop"));
                    };
                    let mut names = Vec::new();
                    if index.is(K::LBracket) {
                        self.emit(index);
                        for part in Self::parts(&index.inner) {
                            let [n] = part else {
                                return Err(error(index.span, "Expected Pine loop variable"));
                            };
                            if !names.is_empty() {
                                self.put(n.span, K::Comma)
                            }
                            let target = self.new_name(n)?;
                            self.word(n.span, &target);
                            names.push((n, target));
                        }
                        self.put(index.end, K::RBracket);
                    } else {
                        let target = self.new_name(index)?;
                        self.word(index.span, &target);
                        names.push((index, target));
                    }
                    match sep.word() {
                        "in" => self.emit(sep),
                        _ if sep.is(K::Eq) => self.put(sep.span, K::ColonEq),
                        _ => return Err(error(sep.span, "Expected = or in after loop variable")),
                    }
                    if let Some((first, end, by)) = fixed {
                        self.word(at, &first);
                        self.word(at, "TO");
                        self.word(at, &end);
                        self.expr(&bounds[by..])?;
                    } else {
                        self.expr(bounds)?
                    }
                    for (n, target) in names {
                        self.bind(n, target, Kind::Index, None, None)
                    }
                }
                self.word(at, "DO");
                self.statements(&line.body, value)?;
                self.scopes.pop();
            }
            _ => unreachable!(),
        }
        self.word(at, "END");
        Ok(())
    }
}
