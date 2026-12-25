//! Exact-coordinate, offline Pine imports. Resolve dependencies before
//! lowering. Emit referenced declarations in dependency and source order.
use super::super::libraries::{self, PinnedSource, MAX_LIBRARIES};
use super::library::{self, Member, Module};
use super::{
    error, mode, syntax, version, FormulaError, Kind, Line, Lower, Node, Result, Span, Token, K,
    MAX_FORMULA_SOURCE_BYTES,
};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::mem::take;

const START: Span = Span { line: 1, col: 1 };
const STRIDE: usize = MAX_FORMULA_SOURCE_BYTES + 1;

/// Keep positions distinct for history, request and write tracking. Translate
/// diagnostics originating inside a module back to the entry's import site.
#[derive(Default, Clone)]
pub(in crate::formula::parser) struct Locations(Vec<(Span, String)>);
impl Locations {
    pub(in crate::formula::parser) fn site(&self, span: Span) -> Span {
        (span.line / STRIDE)
            .checked_sub(1)
            .and_then(|i| self.0.get(i))
            .map_or(span, |(at, _)| *at)
    }

    pub(in crate::formula::parser) fn map_runtime_site(&self, op: &mut super::super::IrOp) {
        use super::super::IrOp;
        if self.0.is_empty() {
            return;
        }
        let (line, column) = match op {
            IrOp::Repeat(super::super::Repeat::Draw { line, column, .. })
            | IrOp::Raise { line, column, .. }
            | IrOp::Discover { line, column, .. }
            | IrOp::RequestCheck { line, column, .. } => (line, column),
            IrOp::EmitEvent { site, .. } => (&mut site.line, &mut site.column),
            _ => return,
        };
        let id = *line as usize / STRIDE;
        if let Some((at, _)) = id.checked_sub(1).and_then(|i| self.0.get(i)) {
            *line = at.line as u32;
            *column = at.col as u32;
        }
    }

    pub(in crate::formula::parser) fn diagnostic(&self, e: FormulaError) -> FormulaError {
        let id = e.line / STRIDE;
        if let Some((at, path)) = id.checked_sub(1).and_then(|i| self.0.get(i)) {
            return error(
                *at,
                format!(
                    "Pine import {path} ({}:{}): {}",
                    e.line % STRIDE,
                    e.column,
                    e.message
                ),
            );
        }
        e
    }
}

pub(super) struct Import {
    pub path: String,
    alias: Node,
    at: Span,
}
impl Import {
    fn parse(line: &Line, source: &str) -> Result<Self> {
        let at = line.at();
        let invalid = || error(at, "Expected Pine import owner/Library/version [as alias]");
        let [_, first, ..] = line.nodes.as_slice() else {
            return Err(invalid());
        };
        let i = line
            .nodes
            .iter()
            .position(|n| n.is(K::Slash))
            .ok_or_else(invalid)?;
        let [_, name, slash, v, tail @ ..] = &line.nodes[i..] else {
            return Err(invalid());
        };
        if !line.body.is_empty()
            || name.word().is_empty()
            || !slash.is(K::Slash)
            || !matches!(v.kind, K::Number(_, false))
            || first.span.line != v.span.line
        {
            return Err(invalid());
        }
        let alias = match tail {
            [] => name,
            [keyword, alias] if keyword.word() == "as" && !alias.word().is_empty() => alias,
            _ => return Err(invalid()),
        };
        let text = source
            .lines()
            .nth(first.span.line - 1)
            .ok_or_else(invalid)?;
        let path = text
            .chars()
            .skip(first.span.col - 1)
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/'))
            .collect::<String>();
        library::coordinate(&path, at)?;
        if alias.word() == "_"
            || (mode::reserved(alias.word())
                && alias.word().chars().all(|c| !c.is_ascii_uppercase())
                && !matches!(alias.word(), "ta" | "chart" | "matrix" | "array"))
        {
            return Err(error(alias.span, "Invalid Pine import alias"));
        }
        Ok(Self {
            path,
            alias: alias.clone(),
            at,
        })
    }
}

pub(super) struct Document {
    pub at: Span,
    pub v5: bool,
    pub header: Line,
    pub imports: Vec<Import>,
    pub body: Vec<Line>,
}
impl Document {
    pub fn parse(source: &str, library: bool) -> Result<Self> {
        let (at, v5) = version(source)?;
        let src = source.strip_prefix('\u{feff}').unwrap_or(source);
        let mut imports = vec![];
        let mut body = vec![];
        let mut aliases = HashSet::new();
        for line in syntax::parse(src)? {
            if line.word() != "import" {
                body.push(line);
                continue;
            }
            if imports.len() >= MAX_LIBRARIES {
                return Err(error(line.at(), "Too many Pine imports (max 16)"));
            }
            let import = Import::parse(&line, src)?;
            if !aliases.insert(import.alias.word().to_owned()) {
                return Err(error(import.alias.span, "Duplicate Pine import alias"));
            }
            imports.push(import);
        }
        let expected = if library { "library" } else { "indicator" };
        if body.is_empty() {
            return Err(error(at, format!("Expected Pine {expected}(...)")));
        }
        // Accept literal settings and helper definitions ahead of indicator(...).
        // They are still emitted once in the body with their original spans.
        let before = body
            .iter()
            .take_while(|l| {
                library::declaration_literal(l).is_some() || super::arrow(&l.nodes).is_some()
            })
            .count();
        let pos = if body.get(before).is_some_and(|l| l.word() == expected) {
            before
        } else {
            0
        };
        let mut header = body.remove(pos);
        if !matches!(&header.nodes[..],[n,group] if n.word()==expected && group.is(K::LParen))
            || !header.body.is_empty()
        {
            let message = match header.word() {
                "strategy" => {
                    "Pine strategy scripts are not supported. Expected an indicator.".into()
                }
                "library" if !library => {
                    "Supply this library through the host resolver and import it from an indicator"
                        .into()
                }
                _ => format!("Expected Pine {expected}(...) after the version annotation"),
            };
            return Err(error(header.at(), message));
        }
        if pos > 0 {
            let values: HashMap<_, _> = body[..pos]
                .iter()
                .filter_map(library::declaration_literal)
                .collect();
            let mut bytes = 0;
            let args = &mut header.nodes[1].inner;
            for part in args.split_mut(|n| n.is(K::Comma)) {
                let value = match part {
                    [value] => value,
                    [_, eq, value] if eq.is(K::Eq) => value,
                    _ => continue,
                };
                if let Some(k) = values.get(value.word()) {
                    if let K::Str(text) = k {
                        bytes += text.len();
                        if bytes > MAX_FORMULA_SOURCE_BYTES {
                            return Err(error(value.span, "Pine header too large"));
                        }
                    }
                    value.token.kind = k.clone();
                }
            }
        }
        Ok(Self {
            at,
            v5,
            header,
            imports,
            body,
        })
    }
}

type Resolver<'a> = dyn FnMut(&str) -> Result<Option<PinnedSource>> + 'a;
#[derive(Default)]
pub(super) struct Graph {
    modules: Vec<(Span, Module)>,
    index: HashMap<String, usize>,
    visiting: HashSet<String>,
    pending: HashMap<String, PinnedSource>,
    pins: Vec<PinnedSource>,
    bytes: usize,
}
impl Graph {
    fn visit(
        &mut self,
        path: &str,
        at: Span,
        lookup: &mut Option<&mut Resolver<'_>>,
    ) -> Result<()> {
        if self.index.contains_key(path) {
            return Ok(());
        }
        if !self.visiting.insert(path.to_string()) {
            return Err(error(at, format!("Circular Pine import '{path}'")));
        }
        let id = self.index.len() + self.visiting.len();
        if id > MAX_LIBRARIES {
            return Err(error(at, "Too many Pine dependencies (max 16)"));
        }
        let source = {
            let pin = match self.pending.remove(path) {
                Some(p) => Some(p),
                None => match lookup {
                    Some(f) => f(path)
                        .map_err(|e| error(at, format!("Pine import {path}: {}", e.message)))?,
                    None => None,
                },
            }
            .ok_or_else(|| {
                error(
                    at,
                    format!("Missing Pine import '{path}'. Supply the exact pinned source through the host resolver."),
                )
            })?;
            if library::pin_path(&pin)? != path {
                return Err(error(at, format!("Mismatched Pine import '{path}'")));
            }
            self.pins.push(pin);
            &self.pins.last().unwrap().source
        };
        self.bytes += source.len();
        if self.bytes > MAX_FORMULA_SOURCE_BYTES {
            return Err(error(at, "Pine import closure exceeds 256 KiB"));
        }
        let module = Module::parse(path, source, id).map_err(|e| in_module(at, path, e))?;
        for dep in &module.doc.imports {
            self.visit(&dep.path, at, lookup)?;
        }
        self.visiting.remove(path);
        self.index.insert(path.to_owned(), self.modules.len());
        self.modules.push((at, module));
        Ok(())
    }

    pub fn emit(&self, entry: &mut Lower, locations: &mut Locations) -> Result<()> {
        let mut bodies = vec![];
        for (at, module) in self.modules.iter().rev() {
            let mut cx = Lower {
                module: module.api.prefix.clone(),
                v5: module.doc.v5,
                used: take(&mut entry.used),
                helpers: take(&mut entry.helpers),
                prefix: take(&mut entry.prefix),
                next: entry.next,
                size: entry.size,
                ..Default::default()
            };
            let mut body = cx
                .module_body(module, self)
                .map_err(|e| in_module(*at, &module.api.path, e))?;
            locations.0.push((*at, module.api.path.clone()));
            for t in &mut body {
                t.span.line += STRIDE * locations.0.len();
            }
            bodies.push(body);
            entry.used = cx.used;
            entry.helpers = cx.helpers;
            entry.prefix = cx.prefix;
            entry.next = cx.next;
            entry.size = cx.size;
        }
        entry.prefix.extend(bodies.into_iter().rev().flatten());
        Ok(())
    }
}
fn in_module(at: Span, path: &str, e: FormulaError) -> FormulaError {
    error(
        at,
        format!(
            "Pine import {path} ({}:{}): {}",
            e.line, e.column, e.message
        ),
    )
}

pub(super) fn resolve(
    source: &str,
    mut lookup: Option<&mut Resolver<'_>>,
) -> Result<(Document, Graph)> {
    let (main, pins) = libraries::split(source)?;
    let entry = Document::parse(main, false)?;
    let mut graph = Graph {
        bytes: main.len(),
        ..Default::default()
    };
    for pin in pins {
        let path = library::pin_path(&pin)?;
        if graph.pending.insert(path, pin).is_some() {
            return Err(error(START, "Duplicate Pine library pin"));
        }
    }
    for import in &entry.imports {
        graph.visit(&import.path, import.at, &mut lookup)?;
    }
    if lookup.is_none() && !graph.pending.is_empty() {
        return Err(error(START, "Unused Pine library pins"));
    }
    Ok((entry, graph))
}

/// Host-only step. Retain verified dependencies on edits, resolve new paths,
/// and prune detached pins. Pure compilation never consults the catalog.
pub fn link<'a>(
    source: &'a str,
    mut lookup: impl FnMut(&str) -> Result<Option<PinnedSource>>,
) -> Result<Cow<'a, str>> {
    if !libraries::has_pins(source) && !source.contains("import") {
        return Ok(Cow::Borrowed(source));
    }
    let (_, graph) = resolve(source, Some(&mut lookup))?;
    let (main, _) = libraries::split(source)?;
    if graph.pins.is_empty() {
        return Ok(Cow::Borrowed(main));
    }
    let linked = libraries::encode(main, graph.pins)?;
    if linked == source {
        Ok(Cow::Borrowed(source))
    } else {
        Ok(Cow::Owned(linked))
    }
}

impl Lower {
    pub(super) fn bind_imports(&mut self, imports: &[Import], graph: &Graph) -> Result<()> {
        for imp in imports {
            let alias = &imp.alias;
            let target = self.new_name(alias)?;
            let api = graph.modules[graph.index[&imp.path]].1.api.clone();
            self.bind(alias, target, Kind::Library, None, None);
            self.imports.insert(alias.word().to_owned(), api);
        }
        Ok(())
    }

    fn module_body(&mut self, module: &Module, graph: &Graph) -> Result<Vec<Token>> {
        self.scopes.push(HashMap::new());
        self.bind_imports(&module.doc.imports, graph)?;
        for (name, (node, value)) in &module.constants {
            let target = self.new_name(node)?;
            self.constants.insert(name.clone(), value.clone());
            self.bind(node, target, Kind::Constant, None, None);
        }
        self.types.extend(
            module
                .types
                .iter()
                .map(|(name, kind, _)| (name.clone(), *kind)),
        );
        for (name, method, line) in &module.declarations {
            if !method && super::blocks::returns_void(line, 2) {
                self.procedures.insert(name.clone());
            }
            if *method {
                &mut self.methods
            } else {
                &mut self.functions
            }
            .insert(name.clone());
        }
        // Pine requires helpers to precede callers. Walk backwards to collect
        // calls to earlier private helpers, then restore declaration order.
        let mut bodies = vec![];
        for (name, method, line) in module.declarations.iter().rev() {
            if self.used.contains(&self.symbol(name, *method)) {
                self.statements(std::slice::from_ref(line), false)?;
                bodies.push(take(&mut self.out));
            }
        }
        for (name, kind, line) in module.types.iter().rev() {
            if self
                .used
                .contains(&super::types::type_name(&self.module, name))
            {
                self.emit_type(line, name, *kind)?;
                self.put(line.end(), K::Semicolon);
                bodies.push(take(&mut self.out));
            }
        }
        self.out = bodies.into_iter().rev().flatten().collect();
        self.fold_literals()?;
        Ok(take(&mut self.out))
    }

    pub(super) fn method_target(&self, member: &Node) -> Result<Option<String>> {
        let name = member.word();
        if self.methods.contains(name) {
            return Ok(Some(self.symbol(name, true)));
        }
        let mut found = None;
        for api in self.imports.values() {
            if api.exports.get(name) == Some(&Member::Method) {
                let key = library::symbol(&api.prefix, name, true);
                if found.as_ref().is_some_and(|other| other != &key) {
                    return Err(error(member.span, format!("Ambiguous Pine method '{name}'. Qualify the call with its library alias")));
                }
                found = Some(key);
            }
        }
        Ok(found)
    }

    pub(super) fn imported_member(
        &mut self,
        ns: &Node,
        member: &Node,
        tail: &[Node],
    ) -> Result<Option<usize>> {
        let Some(api) = self.imports.get(ns.word()) else {
            return Ok(None);
        };
        let name = member.word();
        let Some(kind) = api.exports.get(name) else {
            // TradingView/ta is often explicitly aliased to ta. Its custom
            // exports coexist with the built-in ta namespace.
            if matches!(ns.word(), "ta" | "chart" | "matrix" | "array")
                || self
                    .lookup(ns.word())
                    .is_some_and(|b| b.kind != Kind::Library)
            {
                return Ok(None);
            }
            return Err(error(
                member.span,
                format!("Pine import '{}' does not export '{name}'", api.path),
            ));
        };
        if let Member::Type(shape) = kind {
            let symbol = super::types::type_name(&api.prefix, name);
            return self
                .type_member(&symbol, *shape, member.span, tail)
                .map(Some);
        }
        if let Member::Constant(k) = kind {
            if tail.first().is_some_and(|n| n.is(K::LParen)) {
                return Err(error(
                    member.span,
                    format!("Pine constant '{name}' is not callable"),
                ));
            }
            self.put(member.span, k.clone());
            return Ok(Some(0));
        }
        let args = tail
            .first()
            .filter(|a| a.is(K::LParen))
            .ok_or_else(|| error(member.span, format!("Expected a call to '{name}'")))?;
        let method = *kind == Member::Method;
        let target = library::symbol(&api.prefix, name, method);
        self.used.insert(target.clone());
        if method {
            let receiver = Self::parts(&args.inner).next().unwrap_or_default();
            if receiver.is_empty() || receiver.iter().any(|n| n.is(K::Eq)) {
                return Err(error(
                    args.span,
                    "Pass the method receiver as the first positional argument",
                ));
            }
            self.put(args.span, K::LParen);
            self.expr(receiver)?;
            self.put(args.span, K::RParen);
            self.put(member.span, K::Dot);
            self.word(member.span, &target);
            let mut rest = args.clone();
            rest.inner
                .drain(..(receiver.len() + 1).min(rest.inner.len()));
            self.args(&rest, "user")?;
        } else {
            self.word(member.span, &target);
            self.args(args, "user")?;
        }
        Ok(Some(1))
    }
}
