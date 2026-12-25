//! Host-resolved, content-pinned libraries. A saved formula carries its
//! small dependency closure. Reopening, replay and recipe specialization do
//! not consult a catalog, a filesystem, or the network.
use super::{
    mode, tokenize, Expr, FormulaError, LanguageMode, Parser, Span, Stmt, Token, TokenKind as K,
    MAX_FORMULA_SOURCE_BYTES,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Maximum library count in a dependency closure.
pub const MAX_LIBRARIES: usize = 16;
const MARKER: &str = "// @locus-libraries-v1 ";
const START: Span = Span { line: 1, col: 1 };
type ResultOf<T> = Result<T, FormulaError>;
fn error(at: Span, text: impl Into<String>) -> FormulaError {
    FormulaError::new(text.into(), at.line, at.col)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Exact host-assigned identity of a source library.
pub struct Coordinate {
    /// Qualified library name.
    pub name: String,
    /// Major, minor and patch components.
    pub version: [u16; 3],
}
impl std::fmt::Display for Coordinate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c] = self.version;
        write!(f, "{}@{a}.{b}.{c}", self.name)
    }
}
impl Coordinate {
    fn parse(path: &str, at: Span) -> ResultOf<Self> {
        let invalid = || {
            error(
                at,
                "IMPORT expects a fixed name@major.minor.patch or owner/name/major",
            )
        };
        let (name, version) = if let Some((name, v)) = path.rsplit_once('@') {
            (name.to_string(), v)
        } else {
            let (location, v) = path.rsplit_once('/').ok_or_else(invalid)?;
            let (owner, name) = location.split_once('/').ok_or_else(invalid)?;
            if owner.is_empty() || name.is_empty() {
                return Err(invalid());
            }
            (format!("{owner}.{name}"), v)
        };
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
        {
            return Err(invalid());
        }
        let mut numbers = [0u16; 3];
        let parts: Vec<_> = version.split('.').collect();
        if !matches!(parts.len(), 1 | 3) {
            return Err(invalid());
        }
        for (i, s) in parts.into_iter().enumerate() {
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            numbers[i] = s.parse().map_err(|_| invalid())?;
        }
        Ok(Self {
            name,
            version: numbers,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Source and digest supplied together by a trusted resolver.
pub struct PinnedSource {
    /// Identity requested by an import.
    pub coordinate: Coordinate,
    /// SHA-256 digest of the exact UTF-8 source bytes.
    pub sha256: [u8; 32],
    /// Source retained for offline compilation and replay.
    pub source: String,
}

fn key(name: &str, mode: LanguageMode) -> String {
    if mode == LanguageMode::Legacy {
        name.to_ascii_uppercase()
    } else {
        name.to_owned()
    }
}
fn ident(t: Option<&Token>) -> Option<&str> {
    match t.map(|x| &x.kind) {
        Some(K::Ident(s)) => Some(s),
        _ => None,
    }
}
fn separator(p: &mut Parser) -> ResultOf<()> {
    if !matches!(p.peek().kind, K::Semicolon | K::Newline | K::Eof) {
        return Err(error(p.peek().span, "Expected a statement separator"));
    }
    p.skip_separators();
    Ok(())
}
struct Unit {
    mode: LanguageMode,
    header: Vec<Token>,
    imports: BTreeMap<String, Coordinate>,
    body: Vec<Token>,
}

impl Unit {
    fn parse(tokens: Vec<Token>, library: bool) -> ResultOf<Self> {
        let mut p = Parser::new(tokens);
        p.skip_separators();
        let mut mode = LanguageMode::Legacy;
        loop {
            if p.at_word("MODE") && matches!(p.peek_at(1).kind, K::Ident(_)) {
                if mode != LanguageMode::Legacy {
                    return Err(error(p.peek().span, "Duplicate MODE"));
                }
                p.advance();
                mode = if p.at_word("PINE_V6") {
                    LanguageMode::PineV6
                } else if p.at_word("PINE_V5") {
                    LanguageMode::PineV5
                } else {
                    return Err(error(p.peek().span, "Expected MODE PINE_V5 or PINE_V6"));
                };
                p.advance();
            } else if !library && p.at_word("INDICATOR") && p.peek_at(1).kind == K::LParen {
                p.advance();
                let at = p.advance().span;
                p.parse_call_args(at)?;
            } else {
                break;
            }
            separator(&mut p)?;
        }
        let header = if library {
            p.word("LIBRARY")?;
            if p.peek().kind != K::LParen {
                return Err(error(p.peek().span, "Expected LIBRARY(\"Title\")"));
            }
            let at = p.advance().span;
            let args = p.parse_call_args(at)?;
            if !matches!(args.first(),Some(Expr::Str(s,_)) if !s.trim().is_empty() && s.chars().count()<=128 && !s.chars().any(char::is_control))
            {
                return Err(error(
                    at,
                    "LIBRARY expects a nonempty title of up to 128 characters",
                ));
            }
            if let Some(value) = args.get(1) {
                let v = match value {
                    Expr::Named { name, value, .. } if name == "OVERLAY" => value.as_ref(),
                    v => v,
                };
                if args.len() != 2
                    || !matches!(v,Expr::Ident(s,_) if s.eq_ignore_ascii_case("true")||s.eq_ignore_ascii_case("false"))
                {
                    return Err(error(v.span(), "Expected LIBRARY overlay flag"));
                }
            }
            separator(&mut p)?;
            Vec::new()
        } else {
            p.tokens[..p.pos].to_vec()
        };
        // Keep the entry's comparison directive with its body. Imported
        // declarations have independent comparison settings.
        let start = p.pos;
        if !library && p.comparison_directive()? {
            separator(&mut p)?;
        }
        let directives = p.tokens[start..p.pos].to_vec();
        let mut imports = BTreeMap::new();
        while p.at_word("IMPORT") && matches!(p.peek_at(1).kind, K::Str(_) | K::Ident(_)) {
            let at = p.advance().span;
            let path = match p.advance().kind {
                K::Str(path) => path,
                K::Ident(owner) if p.peek().kind == K::Slash => {
                    p.advance();
                    let K::Ident(name) = p.advance().kind else {
                        return Err(error(at, "Expected IMPORT owner/name/major"));
                    };
                    if p.advance().kind != K::Slash {
                        return Err(error(at, "Expected IMPORT version"));
                    }
                    let K::Number(v, false) = p.advance().kind else {
                        return Err(error(at, "Expected integer IMPORT version"));
                    };
                    format!("{owner}/{name}/{v}")
                }
                _ => return Err(error(at, "Expected a quoted IMPORT path")),
            };
            let coordinate = Coordinate::parse(&path, at)?;
            p.word("AS")?;
            let K::Ident(alias) = p.advance().kind else {
                return Err(error(at, "Expected IMPORT alias"));
            };
            if mode::reserved(&alias)
                || alias == "_"
                || imports.insert(key(&alias, mode), coordinate).is_some()
            {
                return Err(error(
                    at,
                    format!("Duplicate or reserved IMPORT alias {alias}"),
                ));
            }
            if imports.len() > MAX_LIBRARIES {
                return Err(error(at, "Too many imports (maximum 16)"));
            }
            separator(&mut p)?;
        }
        Ok(Self {
            mode,
            header,
            imports,
            body: directives
                .into_iter()
                .chain(p.tokens.split_off(p.pos))
                .collect(),
        })
    }
}

/// List direct DSL imports without consulting a resolver.
pub fn imports(source: &str) -> ResultOf<Vec<Coordinate>> {
    let u = Unit::parse(tokenize(source)?, false)?;
    Ok(u.imports.into_values().collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Function,
    Type,
    Method,
}
#[derive(Clone)]
struct Name {
    kind: Kind,
    internal: String,
    exported: bool,
    receivers: Vec<String>,
}
type Names = BTreeMap<String, Name>;

fn declarations(unit: &mut Unit, index: usize) -> ResultOf<Names> {
    let mut names = Names::new();
    let mut body = Vec::with_capacity(unit.body.len());
    let mut public = false;
    for (i, t) in unit.body.iter().enumerate() {
        let word = ident(Some(t)).map(str::to_ascii_uppercase);
        if word.as_deref() == Some("EXPORT") {
            if public
                || !matches!(
                    body.last().map(|t: &Token| &t.kind),
                    None | Some(K::Semicolon | K::Newline)
                )
            {
                return Err(error(t.span, "EXPORT must precede a declaration"));
            }
            public = true;
            continue;
        }
        let kind = match word.as_deref() {
            Some("FN") => Some(Kind::Function),
            Some("TYPE" | "ENUM") => Some(Kind::Type),
            Some("METHOD") => Some(Kind::Method),
            _ => None,
        };
        if let Some(kind) = kind {
            let method = kind == Kind::Method;
            let name = ident(unit.body.get(i + if method { 3 } else { 1 }))
                .ok_or_else(|| error(t.span, "Expected a library declaration name"))?;
            let key_name = key(name, unit.mode);
            if mode::reserved(name) || unit.imports.contains_key(&key_name) {
                return Err(error(t.span, format!("Reserved library name {name}")));
            }
            let receiver = if method {
                Some(key(
                    ident(unit.body.get(i + 1))
                        .ok_or_else(|| error(t.span, "Expected METHOD receiver type"))?,
                    unit.mode,
                ))
            } else {
                None
            };
            if let Some(old) = names.get_mut(&key_name) {
                if kind == Kind::Type || old.kind != kind || old.exported != public {
                    return Err(error(t.span, format!("Conflicting library symbol {name}")));
                }
                if let Some(receiver) = receiver {
                    if !old.receivers.contains(&receiver) {
                        old.receivers.push(receiver);
                    }
                }
            } else {
                // The source lexer cannot spell '$'. Names from a different
                // unit, including a private helper with the same spelling,
                // cannot collide even if the user guesses its ordinal.
                let internal = if method && public {
                    name.to_owned()
                } else if method {
                    format!("$L{index}S{}$M{}", names.len(), mode::private(name))
                } else {
                    format!("$L{index}S{}", names.len())
                };
                names.insert(
                    key_name,
                    Name {
                        kind,
                        internal,
                        exported: public,
                        receivers: receiver.into_iter().collect(),
                    },
                );
            }
            public = false;
        } else if public {
            return Err(error(t.span, "EXPORT expects FN, METHOD, TYPE or ENUM"));
        }
        if (matches!(
            word.as_deref(),
            Some(
                "INPUT"
                    | "PARAM"
                    | "PLOT"
                    | "ALERT"
                    | "ALERTCONDITION"
                    | "IMPORT"
                    | "LIBRARY"
                    | "INDICATOR"
                    | "MODE"
            )
        ) || (word.as_deref() == Some("LOG")
            && matches!(unit.body.get(i + 1).map(|t| &t.kind), Some(K::Dot))))
            && !matches!(body.last().map(|t| &t.kind), Some(K::Dot))
        {
            return Err(error(
                t.span,
                "A library may only define functions, methods, records and enums",
            ));
        }
        body.push(t.clone());
    }
    if !names.values().any(|name| name.exported) {
        return Err(error(START, "LIBRARY needs an EXPORT declaration"));
    }
    for name in names.values().filter(|v| v.kind == Kind::Method) {
        if !name.receivers.iter().all(|receiver| {
            names
                .get(receiver)
                .is_some_and(|r| r.kind == Kind::Type && (!name.exported || r.exported))
        }) {
            return Err(error(
                START,
                "A library METHOD needs a local type with matching visibility",
            ));
        }
    }
    unit.body = body;
    Ok(names)
}

// Resolve identifiers on lexer tokens only. Strings, comments, receiver
// fields, argument labels and source spans must not be rewritten as imports.
fn rewrite(
    unit: &Unit,
    local: &Names,
    linked: Option<&BTreeMap<Coordinate, Names>>,
) -> ResultOf<Vec<Token>> {
    let mut result = Vec::with_capacity(unit.body.len());
    let mut i = 0;
    while i < unit.body.len() {
        let mut token = unit.body[i].clone();
        let next = unit.body.get(i + 1).map(|t| &t.kind);
        let member = matches!(result.last().map(|t: &Token| &t.kind), Some(K::Dot));
        if let K::Ident(id) = &mut token.kind {
            let symbol = key(id, unit.mode);
            let argument = next == Some(&K::ColonEq)
                && matches!(result.last().map(|t| &t.kind), Some(K::LParen | K::Comma));
            if let Some(path) = unit.imports.get(&symbol).filter(|_| !member && !argument) {
                if next != Some(&K::Dot) {
                    return Err(error(
                        token.span,
                        format!("IMPORT alias {id} must qualify an export"),
                    ));
                }
                let field = ident(unit.body.get(i + 2))
                    .ok_or_else(|| error(token.span, "Expected IMPORT member name"))?;
                if let Some(linked) = linked {
                    let names = linked
                        .get(path)
                        .ok_or_else(|| error(token.span, format!("Missing library {path}")))?;
                    let name = names
                        .get(&key(field, unit.mode))
                        .filter(|n| n.exported)
                        .ok_or_else(|| {
                            error(token.span, format!("{path} does not export {field}"))
                        })?;
                    *id = if name.receivers.len() > 1 {
                        return Err(error(
                            token.span,
                            format!("Call {field} on its receiver to select the overload"),
                        ));
                    } else if let Some(receiver) = name.receivers.first() {
                        mode::method_name(unit.mode, &names[receiver].internal, &name.internal)
                    } else {
                        name.internal.clone()
                    };
                } else {
                    // Syntax checking at publish time does not resolve peers.
                    *id = format!("$IMPORT{field}");
                }
                i += 2;
            } else if let Some(name) = local.get(&symbol) {
                let replace = match name.kind {
                    Kind::Type => !member && next != Some(&K::ColonEq),
                    Kind::Function => !member && next == Some(&K::LParen),
                    Kind::Method => {
                        member && next == Some(&K::LParen) && !mode::namespace_member(&unit.body, i)
                    }
                };
                if replace {
                    *id = name.internal.clone();
                }
            }
        }
        result.push(token);
        i += 1;
    }
    Ok(result)
}

fn validate_declarations(tokens: &[Token], language: LanguageMode) -> ResultOf<Vec<Stmt>> {
    let mut p = Parser::new(tokens.to_vec());
    p.mode = language;
    p.pine_comparisons = language != LanguageMode::Legacy;
    if p.pine_comparisons {
        mode::resolve(&mut p.tokens)?;
    }
    let declarations = p.parse_program()?;
    if declarations
        .iter()
        .any(|s| !matches!(s, Stmt::Function(_) | Stmt::Record(_) | Stmt::Enum(_)))
    {
        return Err(error(
            START,
            "LIBRARY accepts only FN, METHOD, TYPE and ENUM definitions",
        ));
    }
    Ok(declarations)
}

/// None denotes the original unqualified definition-only library format.
/// Bodies are type-checked in the full environment when the host links.
pub fn module_dependencies(source: &str) -> ResultOf<Option<Vec<Coordinate>>> {
    let tokens = tokenize(source)?;
    let first = tokens
        .iter()
        .find(|t| !matches!(t.kind, K::Newline | K::Semicolon));
    if !ident(first)
        .is_some_and(|s| s.eq_ignore_ascii_case("LIBRARY") || s.eq_ignore_ascii_case("MODE"))
    {
        return Ok(None);
    }
    let mut u = Unit::parse(tokens, true)?;
    let names = declarations(&mut u, 0)?;
    let body = rewrite(&u, &names, None)?;
    let declarations = validate_declarations(&body, u.mode)?;
    if u.imports.is_empty() {
        let params = Default::default();
        let mut compiler = super::Compiler::new(&params, &[]);
        compiler.mode = u.mode;
        compiler.enums.install_barmerge();
        compiler.compile_program(declarations)?;
    }
    Ok(Some(u.imports.into_values().collect()))
}

/// Already frozen entries are verified by the compiler without the local catalog.
pub fn has_pins(source: &str) -> bool {
    source
        .trim_end()
        .rsplit_once('\n')
        .is_some_and(|(_, tail)| tail.starts_with(MARKER))
}

pub(super) fn split(source: &str) -> ResultOf<(&str, Vec<PinnedSource>)> {
    if source.len() > MAX_FORMULA_SOURCE_BYTES {
        return Err(error(START, "Linked source exceeds 256 KiB"));
    }
    let Some((entry, last)) = source.trim_end().rsplit_once('\n') else {
        return Ok((source, vec![]));
    };
    let Some(json) = last.strip_prefix(MARKER) else {
        return Ok((source, vec![]));
    };
    let units: Vec<PinnedSource> =
        serde_json::from_str(json).map_err(|_| error(START, "Malformed Locus library pins"))?;
    if units.is_empty() || units.len() > MAX_LIBRARIES {
        return Err(error(START, "Expected 1 to 16 library pins"));
    }
    Ok((entry, units))
}

/// Persist text and exact coordinates. Digest checks protect against stale
/// or substituted bytes, and do not establish publisher authenticity.
pub fn bundle(entry: &str, sources: Vec<PinnedSource>) -> ResultOf<String> {
    let result = encode(entry, sources)?;
    super::compile_formula(&result, &Default::default())?;
    Ok(result)
}

pub(super) fn encode(entry: &str, mut sources: Vec<PinnedSource>) -> ResultOf<String> {
    if entry.len() > MAX_FORMULA_SOURCE_BYTES
        || sources.len() > MAX_LIBRARIES
        || sources
            .iter()
            .try_fold(entry.len(), |n, s| n.checked_add(s.source.len()))
            .is_none_or(|n| n > MAX_FORMULA_SOURCE_BYTES)
    {
        return Err(error(START, "Linked source exceeds the library budget"));
    }
    if !split(entry)?.1.is_empty() {
        return Err(error(START, "Entry already carries library pins"));
    }
    sources.sort_by(|a, b| a.coordinate.cmp(&b.coordinate));
    let json = serde_json::to_string(&sources)
        .map_err(|_| error(START, "Cannot serialize library pins"))?;
    let result = format!("{entry}\n{MARKER}{json}");
    if result.len() > MAX_FORMULA_SOURCE_BYTES {
        return Err(error(START, "Linked source exceeds 256 KiB"));
    }
    Ok(result)
}

struct Graph {
    mode: LanguageMode,
    pending: BTreeMap<Coordinate, PinnedSource>,
    linked: BTreeMap<Coordinate, Names>,
    path: Vec<Coordinate>,
    output: Vec<Token>,
}
impl Graph {
    fn visit(&mut self, coord: &Coordinate) -> ResultOf<()> {
        if self.linked.contains_key(coord) {
            return Ok(());
        }
        if self.path.contains(coord) {
            let trace = self
                .path
                .iter()
                .chain(std::iter::once(coord))
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" -> ");
            return Err(error(START, format!("Cyclic IMPORT: {trace}")));
        }
        let src = self
            .pending
            .remove(coord)
            .ok_or_else(|| error(START, format!("Missing library {coord}")))?;
        if <[u8; 32]>::from(Sha256::digest(src.source.as_bytes())) != src.sha256 {
            return Err(error(
                START,
                format!("Pinned library digest mismatch for {coord}"),
            ));
        }
        let mut u = Unit::parse(tokenize(&src.source)?, true)?;
        if u.mode != self.mode {
            return Err(error(
                START,
                format!(
                    "Library {coord} requires the same MODE as its importer ({:?} vs {:?})",
                    u.mode, self.mode
                ),
            ));
        }
        self.path.push(coord.clone());
        for dep in u.imports.values() {
            self.visit(dep)?;
        }
        self.path.pop();
        let names = declarations(&mut u, self.linked.len())?;
        let mut body = rewrite(&u, &names, Some(&self.linked))?;
        validate_declarations(&body, u.mode)?;
        body.pop(); // per-file EOF
        self.output.extend(body);
        self.output.push(Token {
            kind: K::Semicolon,
            span: START,
        });
        if self.mode == LanguageMode::Legacy {
            // COMPARISONS changes parsing, including of a function body.
            // Restore the entry default between independent source units.
            self.output.extend(
                [
                    K::Ident("COMPARISONS".into()),
                    K::Ident("LEGACY".into()),
                    K::Semicolon,
                ]
                .map(|kind| Token { kind, span: START }),
            );
        }
        self.linked.insert(coord.clone(), names);
        Ok(())
    }
}

pub(super) fn expand(source: &str) -> ResultOf<Vec<Token>> {
    let (entry, units) = split(source)?;
    let tokens = tokenize(entry)?;
    if units.is_empty() {
        if let Some(pair) = tokens.windows(3).find(|w| {
            matches!(&w[0].kind,K::Ident(id) if id.eq_ignore_ascii_case("IMPORT"))
                && (matches!(w[1].kind, K::Str(_))
                    || matches!(w[1].kind, K::Ident(_)) && w[2].kind == K::Slash)
        }) {
            return Err(error(
                pair[0].span,
                "Missing library pins. Resolve IMPORT through the host catalog first",
            ));
        }
        return Ok(tokens);
    }
    let mut root = Unit::parse(tokens, false)?;
    let mut graph = Graph {
        mode: root.mode,
        pending: BTreeMap::new(),
        linked: BTreeMap::new(),
        path: Vec::new(),
        output: std::mem::take(&mut root.header),
    };
    for src in units {
        if graph.pending.insert(src.coordinate.clone(), src).is_some() {
            return Err(error(START, "Duplicate library pin"));
        }
    }
    for dep in root.imports.values() {
        graph.visit(dep)?;
    }
    if !graph.pending.is_empty() {
        return Err(error(START, "Unused library pins in linked formula"));
    }
    graph
        .output
        .extend(rewrite(&root, &Names::new(), Some(&graph.linked))?);
    Ok(graph.output)
}
