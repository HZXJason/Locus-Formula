//! Argument labels are rewritten only inside calls. Nested expressions are
//! visited exactly once. Leave price series, TA and request clocks to Locus.
use super::{error, Kind, Lower, Node, Result, K};
use std::collections::HashSet;

const PLOT: &[&str] = &[
    "series",
    "title",
    "color",
    "linewidth",
    "style",
    "trackprice",
    "histbase",
    "offset",
    "join",
    "editable",
    "show_last",
    "display",
    "format",
    "precision",
    "force_overlay",
    "linestyle",
];
const HLINE: &[&str] = &[
    "price",
    "title",
    "color",
    "linestyle",
    "linewidth",
    "editable",
    "display",
];
const FILL: &[&str] = &[
    "upper",
    "lower",
    "color",
    "title",
    "editable",
    "show_last",
    "fillgaps",
    "display",
];
const LEVEL_FILL: &[&str] = &[
    "upper", "lower", "color", "title", "editable", "fillgaps", "display",
];
const GRADIENT: &[&str] = &[
    "upper",
    "lower",
    "top_value",
    "bottom_value",
    "top_color",
    "bottom_color",
    "title",
    "display",
    "fillgaps",
    "editable",
];

pub(super) fn named(arg: &[Node]) -> (Option<&str>, &[Node]) {
    match arg {
        [key, eq, rest @ ..] if !key.word().is_empty() && eq.is(K::Eq) => (Some(key.word()), rest),
        _ => (None, arg),
    }
}

pub(super) fn input_width(nodes: &[Node]) -> Option<usize> {
    match nodes {
        [n, args, ..] if n.word() == "input" && args.is(K::LParen) => Some(2),
        [n, dot, field, args, ..]
            if n.word() == "input"
                && dot.is(K::Dot)
                && !field.word().is_empty()
                && args.is(K::LParen) =>
        {
            Some(4)
        }
        _ => None,
    }
}

fn preset(ns: &str, field: &str) -> Option<String> {
    Some(
        match ns {
            "plot" | "hline" => field
                .strip_prefix("style_")
                .or_else(|| field.strip_prefix("linestyle_"))?,
            "shape" | "location" | "size" | "display" => field,
            _ => return None,
        }
        .to_ascii_uppercase(),
    )
}

impl Lower {
    pub(super) fn input_call(&mut self, nodes: &[Node]) -> Result<()> {
        let (args, name) = nodes.split_last().unwrap();
        if self.in_input || self.scopes.len() != 1 {
            return Err(error(
                name[0].span,
                "Expected a global Pine input with a constant default",
            ));
        }
        for n in name {
            self.emit(n);
        }
        self.in_input = true;
        self.args(
            args,
            if name.len() == 1 {
                "input.auto"
            } else if name[2].word() == "bool" {
                "input.bool"
            } else if matches!(name[2].word(), "string" | "timeframe") {
                "input.choices"
            } else {
                "input"
            },
        )?;
        self.in_input = false;
        Ok(())
    }

    fn reference(&mut self, n: &Node) -> Result<()> {
        if let Some(b) = self.lookup(n.word()) {
            if b.kind == Kind::Constant {
                self.put(n.span, self.constants[n.word()].clone());
                return Ok(());
            }
            if b.kind == Kind::Library {
                return Err(error(
                    n.span,
                    "Expected a member of the imported Pine library",
                ));
            }
            if matches!(b.kind, Kind::Plot | Kind::Level) {
                return Err(error(
                    n.span,
                    "Pine plot and hline IDs can only be used as fill boundaries",
                ));
            }
            self.put(n.span, K::Ident(b.target.clone()))
        } else if matches!(
            n.word(),
            "strategy" | "library" | "import" | "export" | "indicator" | "study"
        ) {
            return Err(error(
                n.span,
                format!("Unsupported Pine construct '{}'", n.word()),
            ));
        } else if matches!(
            n.word().to_ascii_uppercase().as_str(),
            "O" | "H" | "L" | "C" | "V" | "VOL"
        ) {
            // These are price aliases only in Locus. Falling through here
            // would silently turn an out-of-scope variable into a price.
            return Err(error(
                n.span,
                format!("Undeclared Pine identifier '{}'", n.word()),
            ));
        } else {
            self.emit(n)
        }
        Ok(())
    }

    fn method_call(&mut self, dot: &Node, member: &Node, args: &Node) -> Result<()> {
        self.emit(dot);
        if let Some(target) = self.method_target(member)? {
            self.used.insert(target.clone());
            self.word(member.span, &target);
            self.args(args, "user")
        } else {
            self.emit(member);
            self.args(args, "method")
        }
    }

    pub(super) fn expr(&mut self, mut nodes: &[Node]) -> Result<()> {
        while let Some((n, rest)) = nodes.split_first() {
            if self.size > super::MAX_FORMULA_SOURCE_BYTES * 4 {
                return Err(error(n.span, "Pine translation too large"));
            }
            let word = n.word();
            if matches!(n.kind, K::Eq | K::ColonEq | K::Compound(_)) {
                return Err(error(n.span, "Unexpected assignment in Pine expression"));
            }
            // A chained call's receiver (including a history read or another
            // call) is already in the output. Let the DSL dispatch by type.
            if let [member, args, after @ ..] = rest {
                if n.is(K::Dot) && !member.word().is_empty() && args.is(K::LParen) {
                    self.method_call(n, member, args)?;
                    nodes = after;
                    continue;
                }
            }
            if let Some(width) = input_width(nodes) {
                if !self.module.is_empty() {
                    return Err(error(
                        n.span,
                        "Pine libraries cannot declare indicator inputs",
                    ));
                }
                // Hoist inline global calls immediately before this statement.
                // A separate counter keeps input keys independent of generated
                // temporaries for loops, tuple discards and shadowed locals.
                self.input_count += 1;
                let key = format!("__pine_input_{}", self.input_count);
                let start = self.out.len();
                self.word(n.span, &key);
                self.put(n.span, K::ColonEq);
                self.input_call(&nodes[..width])?;
                self.put(nodes[width - 1].end, K::Semicolon);
                self.inline_inputs.extend(self.out.drain(start..));
                self.word(n.span, &key);
                nodes = &nodes[width..];
                continue;
            }
            if let Some(&kind) = self.types.get(word).filter(|_| self.lookup(word).is_none()) {
                let symbol = super::types::type_name(&self.module, word);
                let n = self.type_member(&symbol, kind, n.span, rest)?;
                nodes = &rest[n..];
                continue;
            }
            if let [dot, member, tail @ ..] = rest {
                if !word.is_empty() && dot.is(K::Dot) && !member.word().is_empty() {
                    let field = member.word();
                    if word == "strategy" {
                        return Err(error(n.span, "Pine strategy calls are not supported"));
                    }
                    if let Some(consumed) = self.imported_member(n, member, tail)? {
                        nodes = &tail[consumed..];
                        continue;
                    }
                    if word == "math" && matches!(field, "pi" | "e") && self.lookup(word).is_none()
                    {
                        let value = if field == "pi" {
                            std::f64::consts::PI
                        } else {
                            std::f64::consts::E
                        };
                        self.put(n.span, K::Number(value, true));
                        nodes = tail;
                        continue;
                    }
                    if let [lt, ns, sep, name, gt, args, after @ ..] = tail {
                        if word == "array"
                            && field == "new"
                            && lt.is(K::Lt)
                            && sep.is(K::Dot)
                            && !ns.word().is_empty()
                            && !name.word().is_empty()
                            && gt.is(K::Gt)
                            && args.is(K::LParen)
                        {
                            let elem = self.array_element(&tail[1..4])?;
                            self.array_new(&elem, args)?;
                            nodes = after;
                            continue;
                        }
                    }
                    if let [lt, element, gt, args, after @ ..] = tail {
                        if word == "matrix"
                            && field == "new"
                            && lt.is(K::Lt)
                            && gt.is(K::Gt)
                            && args.is(K::LParen)
                        {
                            self.matrix_new(element, args)?;
                            nodes = after;
                            continue;
                        }
                        if word == "array"
                            && field == "new"
                            && lt.is(K::Lt)
                            && gt.is(K::Gt)
                            && args.is(K::LParen)
                        {
                            let elem = self.array_element(std::slice::from_ref(element))?;
                            self.array_new(&elem, args)?;
                            nodes = after;
                            continue;
                        }
                    }
                    if let [args, after @ ..] = tail {
                        if args.is(K::LParen) {
                            let alias = match (word, field) {
                                ("ta", "barssince") => Some("BARSLAST"),
                                ("ta", "valuewhen") => Some("VALUEWHEN"),
                                ("ta", "cum") => Some("CUM"),
                                ("array", "copy") => Some("COPY"),
                                ("math", "sum") => Some("SUM"),
                                _ => None,
                            };
                            if self.lookup(word).is_some_and(|b| b.kind != Kind::Library)
                                || !super::mode::reserved(word)
                            {
                                self.reference(n)?;
                                self.method_call(dot, member, args)?;
                            } else if let Some(alias) =
                                alias.filter(|_| !args.inner.iter().any(|a| a.is(K::Eq)))
                            {
                                // Positional calls need no adapter or function budget.
                                self.word(n.span, alias);
                                self.args(args, alias)?;
                            } else if self.helper(word, member)? {
                                self.args(args, field)?;
                            } else if word == "array" && field.starts_with("new_") {
                                if !super::builtins::array_scalar(&field[4..]) {
                                    return Err(error(
                                        member.span,
                                        "Unsupported Pine array element type",
                                    ));
                                }
                                self.array_new(&field[4..], args)?;
                            } else if word == "matrix" {
                                let first = Self::parts(&args.inner).next().unwrap_or_default();
                                if first.is_empty() || first.iter().any(|v| v.is(K::Eq)) {
                                    return Err(error(
                                        args.span,
                                        "Pass the matrix as the first argument",
                                    ));
                                }
                                self.expr(first)?;
                                self.emit(dot);
                                self.emit(member);
                                let mut rest = args.clone();
                                rest.inner.drain(..(first.len() + 1).min(rest.inner.len()));
                                self.args(&rest, "method")?;
                            } else if word == "math" && field == "avg" {
                                self.average(args)?;
                            } else if word == "array" && field == "from" {
                                return Err(error(
                                    n.span,
                                    "Assign array.from to a variable before use",
                                ));
                            } else {
                                self.emit(n);
                                self.emit(dot);
                                self.emit(member);
                                self.args(args, word)?;
                            }
                            nodes = after;
                            continue;
                        }
                    }
                    if let Some(value) = preset(word, field) {
                        self.put(n.span, K::Str(value));
                    } else {
                        if super::mode::reserved(word) {
                            self.emit(n)
                        } else {
                            self.reference(n)?
                        }
                        self.emit(dot);
                        self.emit(member);
                    }
                    nodes = tail;
                    continue;
                }
            }
            if let [args, after @ ..] = rest {
                if !word.is_empty()
                    && args.is(K::LParen)
                    && !matches!(word, "and" | "or" | "not" | "to" | "by" | "in")
                {
                    if matches!(word, "plot" | "fill" | "hline") {
                        return Err(error(
                            n.span,
                            "Pine plot, hline and fill must be global statements",
                        ));
                    }
                    let user = self.functions.contains(word);
                    if user {
                        let target = self.symbol(word, false);
                        self.used.insert(target.clone());
                        self.word(n.span, &target)
                    } else if matches!(
                        word,
                        "indicator"
                            | "plotshape"
                            | "plotchar"
                            | "plotarrow"
                            | "plotbar"
                            | "plotcandle"
                            | "barcolor"
                            | "bgcolor"
                            | "alertcondition"
                            | "alert"
                            | "max_bars_back"
                            | "na"
                            | "nz"
                            | "fixnan"
                            | "bool"
                            | "int"
                            | "float"
                            | "string"
                            | "color"
                            | "time"
                            | "time_close"
                            | "timestamp"
                            | "hour"
                            | "minute"
                            | "second"
                            | "year"
                            | "month"
                            | "weekofyear"
                            | "dayofmonth"
                            | "dayofweek"
                            | "timeframe"
                            | "line"
                            | "box"
                            | "label"
                            | "table"
                            | "polyline"
                            | "linefill"
                    ) {
                        self.emit(n)
                    } else {
                        return Err(error(
                            n.span,
                            format!("Unknown or unsupported Pine call '{word}'"),
                        ));
                    }
                    self.args(args, if user { "user" } else { word })?;
                    nodes = after;
                    continue;
                }
            }
            match n.kind {
                K::LParen | K::LBracket => {
                    self.emit(n);
                    self.expr(&n.inner)?;
                    self.put(
                        n.end,
                        if n.is(K::LParen) {
                            K::RParen
                        } else {
                            K::RBracket
                        },
                    );
                }
                K::Ident(_) if !word.is_empty() => self.reference(n)?,
                _ => self.emit(n),
            }
            nodes = rest;
        }
        Ok(())
    }

    fn average(&mut self, args: &Node) -> Result<()> {
        self.put(args.span, K::LParen);
        self.put(args.span, K::LParen);
        let mut count = 0;
        for value in Self::parts(&args.inner) {
            if value.is_empty() {
                return Err(error(args.span, "Expected a math.avg argument"));
            }
            if count > 0 {
                self.put(value[0].span, K::Plus)
            }
            self.put(args.span, K::LParen);
            self.expr(value)?;
            self.put(args.end, K::RParen);
            count += 1;
        }
        self.put(args.end, K::RParen);
        self.put(args.end, K::Slash);
        self.put(args.end, K::Number(count as f64, true));
        self.put(args.end, K::RParen);
        Ok(())
    }

    fn value(&mut self, v: &[Node], key: &str, in_input: bool) -> Result<()> {
        if (in_input
            || matches!(
                key,
                "title" | "text" | "message" | "tooltip" | "group" | "inline"
            ))
            && (v.len() > 1 || v.first().is_some_and(|n| n.is(K::LParen)))
        {
            if let Some(text) = self.literal_text(v) {
                self.put(v[0].span, K::Str(text));
                return Ok(());
            }
        }
        if in_input {
            if let Some(color) = self.input_color(v) {
                self.put(v[0].span, K::HexColor(color));
                return Ok(());
            }
        }
        if let [one] = v {
            if (in_input
                || matches!(
                    key,
                    "title" | "text" | "message" | "tooltip" | "group" | "inline"
                ))
                && self
                    .lookup(one.word())
                    .is_some_and(|b| self.literals.contains_key(&b.target))
            {
                self.literal_uses.insert((one.span.line, one.span.col));
            }
        }
        if key == "display" && v.len() > 3 {
            let mut text = String::new();
            let mut rest = v;
            while let [d, dot, field, tail @ ..] = rest {
                if d.word() != "display" || !dot.is(K::Dot) || field.word().is_empty() {
                    break;
                }
                text.push_str(&field.word().to_ascii_uppercase());
                if tail.is_empty() {
                    self.put(d.span, K::Str(text));
                    return Ok(());
                }
                match tail[0].kind {
                    K::Plus => text.push('+'),
                    K::Minus => text.push('-'),
                    _ => break,
                }
                rest = &tail[1..];
            }
            return Err(error(v[0].span, "Unsupported Pine display combination"));
        }
        self.expr(v)
    }

    pub(super) fn args(&mut self, args: &Node, owner: &str) -> Result<()> {
        self.emit(args);
        let in_input = matches!(
            owner,
            "input" | "input.auto" | "input.bool" | "input.choices"
        );
        if !args.inner.is_empty() {
            let mut seen_named = false;
            for (i, arg) in Self::parts(&args.inner).enumerate() {
                let at = arg
                    .first()
                    .ok_or_else(|| error(args.end, "Empty Pine argument"))?
                    .span;
                let (mut label, v) = named(arg);
                if v.is_empty() {
                    return Err(error(at, "Expected a Pine argument value"));
                }
                if i > 0 {
                    self.put(at, K::Comma)
                }
                if let Some(name) = label {
                    seen_named = true;
                    if matches!(owner, "bb" | "bbw" | "alma" | "cmo" | "mfi") && name == "series" {
                        self.word(at, "seriesArg");
                    } else if owner == "alma" && name == "floor" {
                        self.word(at, "floorArg");
                    } else if owner == "user" {
                        self.word(at, &format!("__pine_arg_{name}"));
                    } else {
                        self.word(at, name)
                    }
                    self.put(at, K::ColonEq);
                } else if seen_named {
                    return Err(error(
                        at,
                        "Place positional arguments before named arguments",
                    ));
                } else if matches!(owner, "input.bool" | "input.choices") && i >= 2 {
                    let position = if owner == "input.choices" { i - 1 } else { i };
                    let key = match position {
                        1 => "options",
                        2 => "tooltip",
                        3 => "inline",
                        4 => "group",
                        5 => "confirm",
                        6 => "display",
                        7 => "active",
                        _ => return Err(error(at, "Name optional Pine input arguments")),
                    };
                    label = Some(key);
                    self.word(at, key);
                    self.put(at, K::ColonEq);
                } else if owner == "input.auto" {
                    // Avoid the legacy numeric INPUT and enum overloads.
                    // Let the typed schema infer the Pine default's type.
                    self.word(
                        at,
                        match i {
                            0 => "defval",
                            1 => "title",
                            _ => return Err(error(at, "Name optional Pine input arguments")),
                        },
                    );
                    self.put(at, K::ColonEq);
                }
                if in_input && label == Some("options") && v.len() == 1 && v[0].is(K::LBracket) {
                    self.word(at, "ARRAY");
                    self.put(at, K::LParen);
                    for (j, item) in Self::parts(&v[0].inner).enumerate() {
                        if item.is_empty() {
                            return Err(error(at, "Expected a Pine input option"));
                        }
                        if j > 0 {
                            self.put(item[0].span, K::Comma);
                        }
                        self.value(item, "options", true)?;
                    }
                    self.put(v[0].end, K::RParen);
                } else {
                    self.value(v, label.unwrap_or(""), in_input)?;
                }
            }
        }
        if owner == "SUM" {
            if Self::parts(&args.inner).count() != 2 {
                return Err(error(args.span, "math.sum requires two arguments"));
            }
            self.put(args.end, K::Comma);
            self.word(args.end, "TRUE")
        }
        self.put(args.end, K::RParen);
        Ok(())
    }

    // A plot ID is a named output in Locus, not a number or variable.
    // Each fill gets its own layer, preventing silent replacement of an
    // earlier fill. Map all positional arguments before passing to the DSL.
    pub(super) fn drawing(&mut self, call: &Node, args: &Node, target: Option<&str>) -> Result<()> {
        let name = call.word();
        let at = call.span;
        if self.scopes.len() != 1 {
            return Err(error(at, "Pine plots and fills require global scope"));
        }
        let mut parts = Vec::new();
        let mut has_names = false;
        for arg in Self::parts(&args.inner) {
            let (label, v) = named(arg);
            if v.is_empty() {
                return Err(error(args.span, "Missing Pine drawing argument"));
            }
            if label.is_none() && has_names {
                return Err(error(
                    v[0].span,
                    "Positional argument after a named argument",
                ));
            }
            has_names |= label.is_some();
            parts.push((label, v, arg[0].span))
        }
        let level = parts
            .first()
            .and_then(|(_, v, _)| self.lookup(v[0].word()))
            .is_some_and(|b| b.kind == Kind::Level);
        let gradient = parts.iter().any(|(k, _, _)| {
            matches!(
                k,
                Some("top_value" | "bottom_value" | "top_color" | "bottom_color")
            )
        }) || (parts.iter().take_while(|(k, _, _)| k.is_none()).count() >= 6
            && !matches!(parts[3].1[0].kind, K::Str(_))
            && !level);
        let keys = match name {
            "plot" => PLOT,
            "hline" => HLINE,
            _ if level => LEVEL_FILL,
            _ if gradient => GRADIENT,
            _ => FILL,
        };
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        for (i, (key, value, pos)) in parts.into_iter().enumerate() {
            let key = match (name, key) {
                ("fill", Some("plot1" | "hline1")) => "upper",
                ("fill", Some("plot2" | "hline2")) => "lower",
                (_, Some(k)) => k,
                (_, None) => *keys
                    .get(i)
                    .ok_or_else(|| error(pos, "Too many Pine drawing arguments"))?,
            };
            if !keys.contains(&key) {
                return Err(error(pos, format!("Unsupported {name} argument '{key}'")));
            }
            if !seen.insert(key) {
                return Err(error(pos, format!("Duplicate {name} argument '{key}'")));
            }
            items.push((key, value, pos));
        }
        if !seen.contains(keys[0]) {
            return Err(error(at, format!("Missing {name} argument '{}'", keys[0])));
        }
        if name == "fill" {
            if !seen.contains("lower") || (!gradient && !seen.contains("color")) {
                return Err(error(at, "Expected two boundaries and a color in fill"));
            }
            self.fills += 1;
            if self.fills > u8::MAX as usize {
                return Err(error(at, "At most 255 Pine fills are supported"));
            }
        }
        let named_plot = name == "plot" && target.is_some();
        if let Some(id) = target {
            self.word(at, id);
            self.put(at, if named_plot { K::Colon } else { K::ColonEq })
        }
        if !named_plot {
            self.emit(call);
            self.put(args.span, K::LParen)
        }
        if name == "plot" {
            // SERIES is the only positional expression in the native PLOT.
            let idx = items.iter().position(|(k, _, _)| *k == "series").unwrap();
            let series = items.remove(idx);
            items.insert(0, series);
        }
        for (i, (key, value, pos)) in items.into_iter().enumerate() {
            if i > 0 {
                self.put(pos, K::Comma)
            }
            if key != "series" {
                self.word(pos, key);
                self.put(pos, if named_plot { K::LParen } else { K::ColonEq })
            }
            if matches!(key, "upper" | "lower") {
                let b = self
                    .lookup(value[0].word())
                    .filter(|b| {
                        value.len() == 1 && b.kind == if level { Kind::Level } else { Kind::Plot }
                    })
                    .ok_or_else(|| error(pos, "fill requires two plot IDs or two hline IDs"))?;
                self.put(pos, K::Ident(b.target.clone()))
            } else {
                self.value(value, key, false)?;
                if named_plot && key != "series" {
                    self.put(pos, K::RParen)
                }
            }
        }
        if name == "fill" {
            self.put(at, K::Comma);
            self.word(at, "layer");
            self.put(at, K::ColonEq);
            self.put(at, K::Number(self.fills as f64, false));
        }
        if !named_plot {
            self.put(args.end, K::RParen)
        }
        Ok(())
    }
}
