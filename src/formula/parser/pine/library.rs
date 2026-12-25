//! Pine library declarations. A library's chart demonstration is deliberately
//! excluded. Only exported names enter the caller's namespace.
use super::super::libraries::{self, Coordinate, PinnedSource};
use super::imports::Document;
use super::{arrow, error, Line, Lower, Node, Result, Span, K};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

const START: Span = Span { line: 1, col: 1 };
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
/// Metadata extracted from a single user-supplied Pine library.
pub struct LibraryInfo {
    /// Exact owner, name and release path.
    pub path: String,
    /// Pine language version declared in the source.
    pub version: u8,
    /// Hex SHA-256 of the supplied text.
    pub sha256: String,
    /// Exported identifiers visible to an importer.
    pub exports: Vec<String>,
    /// Direct import paths in this module.
    pub imports: Vec<String>,
}

pub(super) fn coordinate(path: &str, at: Span) -> Result<Coordinate> {
    let invalid = || error(at, "Pine import expects owner/Library/positiveVersion");
    let mut parts = path.split('/');
    let owner = parts.next().ok_or_else(invalid)?;
    let name = parts.next().ok_or_else(invalid)?;
    let release = parts.next().ok_or_else(invalid)?;
    if parts.next().is_some()
        || owner.is_empty()
        || owner.len() > 64
        || !owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        || !owner.bytes().any(|b| b.is_ascii_alphanumeric())
        || name.is_empty()
        || name.len() > 64
        || name.as_bytes()[0].is_ascii_digit()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || release.starts_with('0')
        || !release.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let v = release.parse::<u16>().map_err(|_| invalid())?;
    Ok(Coordinate {
        name: format!("{owner}.{name}"),
        version: [v, 0, 0],
    })
}

pub(super) fn pin_path(pin: &PinnedSource) -> Result<String> {
    let invalid = || error(START, "Invalid Pine library pin");
    let (owner, name) = pin.coordinate.name.split_once('.').ok_or_else(invalid)?;
    let path = format!("{owner}/{name}/{}", pin.coordinate.version[0]);
    if coordinate(&path, START)? != pin.coordinate
        || <[u8; 32]>::from(Sha256::digest(pin.source.as_bytes())) != pin.sha256
        || libraries::has_pins(&pin.source)
    {
        return Err(error(START, format!("Invalid Pine library pin for {path}")));
    }
    Ok(path)
}

/// Verify the publisher-supplied coordinate separately from //@version,
/// which describes the language, not the release of the library.
pub fn pin_library(path: &str, source: &str) -> Result<PinnedSource> {
    let coordinate = coordinate(path, START)?;
    let _ = Module::parse(path, source, 0)?;
    Ok(PinnedSource {
        coordinate,
        sha256: Sha256::digest(source.as_bytes()).into(),
        source: source.to_owned(),
    })
}

/// Parse one library and report its public surface without executing a chart.
pub fn inspect_library(path: &str, source: &str) -> Result<LibraryInfo> {
    coordinate(path, START)?;
    let module = Module::parse(path, source, 0)?;
    Ok(LibraryInfo {
        path: path.to_string(),
        version: if module.doc.v5 { 5 } else { 6 },
        sha256: format!("{:x}", Sha256::digest(source.as_bytes())),
        exports: module.api.exports.keys().cloned().collect(),
        imports: module.doc.imports.into_iter().map(|i| i.path).collect(),
    })
}

pub(super) fn symbol(module: &str, name: &str, method: bool) -> String {
    let kind = if method { "method" } else { "fn" };
    format!("__pine_{module}{kind}_{name}")
}

#[derive(Clone, PartialEq)]
pub(super) enum Member {
    Function,
    Method,
    Constant(K),
    Type(super::types::Shape),
}

pub(super) struct Api {
    pub path: String,
    pub prefix: String,
    pub exports: BTreeMap<String, Member>,
}

pub(super) struct Module {
    pub doc: Document,
    pub api: Rc<Api>,
    pub types: Vec<(String, super::types::Shape, Line)>,
    pub declarations: Vec<(String, bool, Line)>,
    pub constants: HashMap<String, (Node, K)>,
}

fn literal(rhs: &[Node]) -> Option<K> {
    match rhs {
        [n] if matches!(n.kind, K::Str(_) | K::Number(..) | K::HexColor(_))
            || matches!(n.word(), "true" | "false") =>
        {
            Some(n.kind.clone())
        }
        [op, n] if op.is(K::Minus) => match n.kind {
            K::Number(v, decimal) => Some(K::Number(-v, decimal)),
            _ => None,
        },
        [math, dot, field] if math.word() == "math" && dot.is(K::Dot) => match field.word() {
            "pi" => Some(K::Number(std::f64::consts::PI, true)),
            "e" => Some(K::Number(std::f64::consts::E, true)),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn declaration_literal(line: &Line) -> Option<(&str, K)> {
    let i = line.nodes.iter().position(|n| n.is(K::Eq))?;
    let (n, ty) = line.nodes[..i].split_last()?;
    if !line.body.is_empty()
        || n.word().is_empty()
        || !ty.iter().all(|t| {
            matches!(
                t.word(),
                "const" | "bool" | "string" | "int" | "float" | "color"
            )
        })
    {
        return None;
    }
    Some((n.word(), literal(&line.nodes[i + 1..])?))
}

impl Module {
    pub fn parse(path: &str, source: &str, id: usize) -> Result<Self> {
        if libraries::has_pins(source) {
            return Err(error(
                START,
                "Install Pine library source without embedded pins",
            ));
        }
        let mut doc = Document::parse(source, true)?;
        let args = &doc.header.nodes[1];
        let first = Lower::parts(&args.inner).next().unwrap_or_default();
        let title = match first {
            [n] => n,
            [key, eq, n] if key.word() == "title" && eq.is(K::Eq) => n,
            _ => return Err(error(args.span, "Expected library(\"Name\")")),
        };
        let name = path.split('/').nth(1).unwrap_or_default();
        if !matches!(&title.kind, K::Str(s) if s == name) {
            return Err(error(
                title.span,
                format!("Expected library(\"{name}\") for {path}"),
            ));
        }
        let mut exports = BTreeMap::new();
        let mut types = vec![];
        let mut declarations = vec![];
        let mut visibility = HashMap::new();
        let mut constants = HashMap::new();
        let mut values = Lower {
            v5: doc.v5,
            scopes: vec![HashMap::new()],
            ..Default::default()
        };
        let mut bytes = 0;
        for mut line in std::mem::take(&mut doc.body) {
            let public = line.word() == "export";
            if public {
                let export = line.nodes.remove(0);
                if line.nodes.is_empty() {
                    return Err(error(export.span, "Incomplete Pine export"));
                }
            }
            if let Some((name, kind)) = super::types::Shape::declaration(&line)? {
                if types.iter().any(|(other, _, _)| other == &name)
                    || (public && exports.insert(name.clone(), Member::Type(kind)).is_some())
                {
                    return Err(error(line.at(), format!("Duplicate Pine type '{name}'")));
                }
                types.push((name, kind, line));
                continue;
            }
            if let Some(i) = arrow(&line.nodes) {
                let method = line.word() == "method";
                let at = line.at();
                let n = &line.nodes[usize::from(method).min(line.nodes.len() - 1)];
                if i != 2 + usize::from(method)
                    || n.word().is_empty()
                    || !line.nodes[i - 1].is(K::LParen)
                    || (line.body.is_empty() && i + 2 == line.nodes.len())
                {
                    return Err(error(at, "Invalid Pine library function declaration"));
                }
                let name = n.word().to_string();
                if visibility
                    .insert((name.clone(), method), public)
                    .is_some_and(|seen| seen != public)
                {
                    return Err(error(
                        n.span,
                        format!("Cannot mix public and private overloads for '{name}'"),
                    ));
                }
                if public {
                    let member = if method {
                        Member::Method
                    } else {
                        Member::Function
                    };
                    if exports
                        .insert(name.clone(), member.clone())
                        .is_some_and(|m| m != member)
                    {
                        return Err(error(at, format!("Conflicting Pine export '{name}'")));
                    }
                }
                declarations.push((name, method, line));
                continue;
            }
            // Pine also infers const for unqualified immutable literals.
            if let Some(i) = line.nodes.iter().position(|n| n.is(K::Eq)) {
                if let Some((n, ty)) = line.nodes[..i].split_last() {
                    if !n.word().is_empty()
                        && ty.iter().all(|t| {
                            matches!(
                                t.word(),
                                "const" | "bool" | "string" | "int" | "float" | "color"
                            )
                        })
                    {
                        let rhs = &line.nodes[i + 1..];
                        let value = literal(rhs)
                            .or_else(|| values.input_color(rhs).map(K::HexColor))
                            .or_else(|| values.literal_text(rhs).map(K::Str));
                        if let Some(value) = value {
                            let name = n.word().to_string();
                            if let K::Str(text) = &value {
                                bytes += text.len();
                                if bytes > super::MAX_FORMULA_SOURCE_BYTES * 4 {
                                    return Err(error(n.span, "Pine constant expansion too large"));
                                }
                            }
                            values.constants.insert(name.clone(), value.clone());
                            values.bind(n, name.clone(), super::Kind::Constant, None, None);
                            if public && !doc.v5 && ty.first().is_some_and(|t| t.word() == "const")
                            {
                                if exports
                                    .insert(name.clone(), Member::Constant(value.clone()))
                                    .is_some()
                                {
                                    return Err(error(
                                        n.span,
                                        format!("Duplicate Pine export '{name}'"),
                                    ));
                                }
                            } else if public {
                                return Err(error(
                                    n.span,
                                    "Pine constant exports require v6 export const",
                                ));
                            }
                            if constants.insert(name.clone(), (n.clone(), value)).is_some() {
                                return Err(error(
                                    n.span,
                                    format!("Duplicate Pine constant '{name}'"),
                                ));
                            }
                            continue;
                        }
                    }
                }
            }
            if public {
                return Err(error(
                    line.at(),
                    "Unsupported Pine export. Expected a function, method, type, enum or literal constant",
                ));
            }
        }
        if exports.is_empty() {
            return Err(error(doc.header.at(), "Pine library has no exports"));
        }
        Ok(Self {
            doc,
            api: Rc::new(Api {
                path: path.to_owned(),
                prefix: format!("lib{id}_"),
                exports,
            }),
            declarations,
            types,
            constants,
        })
    }
}
