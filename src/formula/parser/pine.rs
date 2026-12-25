//! Pine indicator frontend. Only an explicit Pine version annotation
//! selects it. Emit the same tokens as Locus with Pine source locations,
//! before name resolution, type checking, capture and IR construction.
//! Cache keys, settings and saved formulas continue to use the original text.
use super::{mode, FormulaError, Span, Token, TokenKind as K, MAX_FORMULA_SOURCE_BYTES};
use std::collections::{HashMap, HashSet};
use syntax::{arrow, Line, Node};

mod blocks;
mod builtins;
mod calls;
mod imports;
mod library;
pub use imports::link;
pub(super) use imports::Locations;
pub use library::{inspect_library, pin_library, LibraryInfo};
mod render;
mod syntax;
mod types;

type Result<T> = std::result::Result<T, FormulaError>;
fn error(at: Span, message: impl Into<String>) -> FormulaError {
    FormulaError::new(message, at.line, at.col)
}

fn annotations(source: &str) -> impl Iterator<Item = (Span, &str)> {
    source
        .trim_start_matches('\u{feff}')
        .lines()
        .enumerate()
        // Pine also allows declarations, including helper functions, above
        // the version annotation. A completed native statement ends the
        // preamble, so a later comment cannot change a Locus file's mode.
        .take_while(|(_, line)| !line.split("//").next().unwrap_or_default().contains(';'))
        .filter_map(|(i, line)| {
            let text = line.trim_start();
            let value = text
                .strip_prefix("//")?
                .trim_start()
                .strip_prefix("@version")?;
            if value.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
                return None;
            }
            Some((
                Span {
                    line: i + 1,
                    col: line.len() - text.len() + 1,
                },
                value,
            ))
        })
}

/// Recognize Pine version annotations before selecting the input grammar.
/// Pine imports and host DSL libraries use separate namespaces.
pub fn is_pine(source: &str) -> bool {
    source.contains("@version") && annotations(source).next().is_some()
}

fn version(source: &str) -> Result<(Span, bool)> {
    if source.len() > MAX_FORMULA_SOURCE_BYTES {
        return Err(FormulaError::new(
            "Pine source exceeds the formula size limit",
            1,
            1,
        ));
    }
    let mut versions = annotations(source);
    let (at, version) = versions
        .next()
        .ok_or_else(|| FormulaError::new("Expected //@version=5 or //@version=6", 1, 1))?;
    if let Some((at, _)) = versions.next() {
        return Err(error(at, "Duplicate Pine version annotation"));
    }
    let version = version.trim().strip_prefix('=').map(str::trim);
    match version {
        Some("5") => Ok((at, true)),
        Some("6") => Ok((at, false)),
        _ => Err(error(at, "Only Pine v5 and v6 are supported")),
    }
}

pub(super) fn lower(source: &str, locations: &mut Locations) -> Result<Vec<Token>> {
    let (entry, graph) = imports::resolve(source, None)?;
    let at = entry.at;
    let mode = if entry.v5 { "PINE_V5" } else { "PINE_V6" };
    let header = &entry.header;
    let mut cx = Lower {
        v5: entry.v5,
        ..Default::default()
    };
    cx.scopes.push(HashMap::new());
    cx.bind_imports(&entry.imports, &graph)?;
    cx.find_writes(&entry.body);
    cx.word(at, "MODE");
    cx.word(at, mode);
    cx.put(at, K::Semicolon);
    cx.expr(&header.nodes)?;
    if let Some(t) = cx.inline_inputs.first() {
        return Err(error(t.span, "Pine indicator arguments must be constant"));
    }
    cx.put(header.at(), K::Semicolon);
    let preamble = cx.out.len();
    cx.statements(&entry.body, false)?;
    cx.fold_literals()?;
    graph.emit(&mut cx, locations)?;
    cx.out
        .splice(preamble..preamble, std::mem::take(&mut cx.prefix));
    cx.put(
        Span {
            line: source.lines().count().max(1),
            col: 1,
        },
        K::Eof,
    );
    if cx.size > MAX_FORMULA_SOURCE_BYTES * 4 {
        return Err(error(at, "Pine translation exceeds the formula size limit"));
    }
    Ok(cx.out)
}

/// Render the syntax translation for inspection after `validate_formula`.
/// This step does not resolve built-ins or check types and resource budgets.
/// Execution uses the tokens directly so diagnostics retain Pine locations.
pub fn transpile(source: &str) -> std::result::Result<String, FormulaError> {
    let mut locations = Locations::default();
    render::format(&lower(source, &mut locations)?).map_err(|e| locations.diagnostic(e))
}

#[derive(Default)]
struct Lower {
    out: Vec<Token>,
    v5: bool,
    prefix: Vec<Token>,
    helpers: HashSet<String>,
    scopes: Vec<HashMap<String, Binding>>,
    types: HashMap<String, types::Shape>,
    functions: HashSet<String>,
    methods: HashSet<String>,
    procedures: HashSet<String>,
    assigned: HashSet<String>,
    module: String,
    imports: HashMap<String, std::rc::Rc<library::Api>>,
    used: HashSet<String>,
    constants: HashMap<String, K>,
    literals: HashMap<String, K>,
    literal_uses: HashSet<(usize, usize)>,
    inline_inputs: Vec<Token>,
    input_count: usize,
    in_input: bool,
    fills: usize,
    next: usize,
    size: usize,
}
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Value,
    Library,
    Constant,
    Plot,
    Level,
    Input,
    Index,
}
struct Binding {
    target: String,
    kind: Kind,
    scalar: Option<&'static str>,
}

impl Lower {
    fn symbol(&self, name: &str, method: bool) -> String {
        library::symbol(&self.module, name, method)
    }

    fn put(&mut self, span: Span, kind: K) {
        // Limit repeated literal expansion even for adversarial input.
        if self.size > MAX_FORMULA_SOURCE_BYTES * 4 {
            return;
        }
        self.size += match &kind {
            K::Str(s) | K::Ident(s) | K::HexColor(s) => s.len() + 1,
            _ => 1,
        };
        self.out.push(Token { span, kind })
    }
    fn word(&mut self, at: Span, name: &str) {
        self.put(at, K::Ident(name.to_owned()))
    }
    fn emit(&mut self, n: &Node) {
        self.put(n.span, n.kind.clone())
    }
    fn lookup(&self, name: &str) -> Option<&Binding> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }
    fn new_name(&mut self, n: &Node) -> Result<String> {
        let name = n.word();
        if name.is_empty()
            || matches!(
                name,
                "true"
                    | "false"
                    | "na"
                    | "and"
                    | "or"
                    | "not"
                    | "if"
                    | "else"
                    | "for"
                    | "while"
                    | "var"
                    | "varip"
            )
        {
            return Err(error(n.span, "Expected a Pine variable name"));
        }
        // A namespace and a value can have the same name. The qualified
        // form (e.g. Alert.send(Alert)) still resolves through imports.
        if name != "_"
            && self
                .scopes
                .last()
                .unwrap()
                .get(name)
                .is_some_and(|b| b.kind != Kind::Library)
        {
            return Err(error(
                n.span,
                format!("Duplicate Pine declaration '{name}'. Use := to reassign it"),
            ));
        }
        // Branch-local declarations must never become a common binding at
        // the DSL's IF join, even if both branches happen to use the same name.
        if self.scopes.len() > 1 || name == "_" || name.starts_with("__pine_") {
            self.next += 1;
            return Ok(format!("__pine_{}", self.next));
        }
        if mode::reserved(name) {
            return Ok(format!("__pine_{name}"));
        }
        Ok(name.to_owned())
    }
    fn bind(
        &mut self,
        n: &Node,
        target: String,
        kind: Kind,
        literal: Option<K>,
        scalar: Option<&'static str>,
    ) {
        if n.word() != "_" {
            if let Some(value) = literal {
                self.literals.insert(target.clone(), value);
            }
            self.scopes.last_mut().unwrap().insert(
                n.word().to_owned(),
                Binding {
                    target,
                    kind,
                    scalar,
                },
            );
        }
    }
    // An assignment later in the source can run before this use on the
    // next loop iteration or bar. Fold only after all writes have invalidated
    // their precise lexical target. Source spans survive inline input hoisting.
    fn fold_literals(&mut self) -> Result<()> {
        for t in &mut self.out {
            let K::Ident(name) = &t.kind else { continue };
            if !self.literal_uses.contains(&(t.span.line, t.span.col)) {
                continue;
            }
            if let Some(value) = self.literals.get(name) {
                if let K::Str(s) | K::HexColor(s) = value {
                    self.size += s.len().saturating_sub(name.len());
                    if self.size > MAX_FORMULA_SOURCE_BYTES * 4 {
                        return Err(error(t.span, "Pine translation too large"));
                    }
                }
                t.kind = value.clone();
            }
        }
        Ok(())
    }
    fn parts(nodes: &[Node]) -> impl Iterator<Item = &[Node]> {
        nodes.split(|n| n.is(K::Comma))
    }
}
