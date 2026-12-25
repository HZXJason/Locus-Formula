//! Translate exported and local nominal types into the existing record and
//! enum pools. Only the type name is module-qualified. Keep field names and
//! constructor argument labels case-sensitive in the native compiler.
use super::{error, library::Member, Line, Lower, Node, Result, Span, K};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Shape {
    Record,
    Enum,
}

impl Shape {
    pub fn declaration(line: &Line) -> Result<Option<(String, Self)>> {
        let kind = match line.word() {
            "type" => Self::Record,
            "enum" => Self::Enum,
            _ => return Ok(None),
        };
        let [_, name] = &line.nodes[..] else {
            return Err(error(line.at(), "Expected a Pine type name"));
        };
        if name.word().is_empty() || name.word() == "_" || line.body.is_empty() {
            return Err(error(
                name.span,
                "A Pine type needs a name and an indented body",
            ));
        }
        Ok(Some((name.word().to_owned(), kind)))
    }
}

pub(super) fn type_name(module: &str, name: &str) -> String {
    format!("__pine_{module}type_{name}")
}

impl Lower {
    pub(super) fn resolve_type(&mut self, ty: &[Node]) -> Result<Option<(String, Shape)>> {
        let (symbol, kind) = match ty {
            [n] => {
                let Some(&kind) = self.types.get(n.word()) else {
                    return Ok(None);
                };
                (type_name(&self.module, n.word()), kind)
            }
            [ns, dot, n] if dot.is(K::Dot) && self.imports.contains_key(ns.word()) => {
                let api = &self.imports[ns.word()];
                let Some(Member::Type(kind)) = api.exports.get(n.word()) else {
                    return Err(error(
                        n.span,
                        format!(
                            "Pine import '{}' does not export type '{}'",
                            api.path,
                            n.word()
                        ),
                    ));
                };
                (type_name(&api.prefix, n.word()), *kind)
            }
            _ => return Ok(None),
        };
        self.used.insert(symbol.clone());
        Ok(Some((symbol, kind)))
    }

    pub(super) fn emit_type(&mut self, line: &Line, name: &str, kind: Shape) -> Result<()> {
        let symbol = type_name(&self.module, name);
        let at = line.at();
        self.word(at, if kind == Shape::Enum { "ENUM" } else { "TYPE" });
        self.word(line.nodes[1].span, &symbol);
        self.put(at, K::LParen);
        for (i, field) in line.body.iter().enumerate() {
            if i > 0 {
                self.put(field.at(), K::Comma);
            }
            let nodes = &field.nodes[..];
            let index = nodes
                .iter()
                .position(|n| n.is(K::Eq))
                .unwrap_or(nodes.len());
            let Some((label, mut ty)) = nodes[..index].split_last() else {
                return Err(error(field.at(), "Missing Pine field name"));
            };
            if !field.body.is_empty() || label.word().is_empty() {
                return Err(error(field.at(), "Expected a Pine field declaration"));
            }
            if kind == Shape::Enum {
                if !ty.is_empty()
                    || (index < nodes.len()
                        && !matches!(&nodes[index+1..],[s] if matches!(s.kind,K::Str(_))))
                {
                    return Err(error(
                        label.span,
                        "A Pine enum member allows an optional string title",
                    ));
                }
            } else {
                if ty.first().is_some_and(|t| t.word() == "varip") {
                    self.emit(&ty[0]);
                    ty = &ty[1..];
                }
                if let Some(element) = super::blocks::array_type(ty) {
                    let span = element[0].span;
                    self.word(span, "LIST");
                    self.put(span, K::LParen);
                    self.emit_field_type(element, label.span)?;
                    self.put(span, K::RParen);
                } else {
                    self.emit_field_type(ty, label.span)?;
                }
            }
            self.emit(label);
            if index < nodes.len() {
                if index + 1 == nodes.len() {
                    return Err(error(label.span, "Missing Pine field default"));
                }
                self.emit(&nodes[index]);
                self.expr(&nodes[index + 1..])?;
            }
        }
        self.put(line.end(), K::RParen);
        // A typed local binding may be initialized by any expression. Let a
        // nominal parameter enforce the result type without duplicating it.
        self.put(line.end(), K::Semicolon);
        self.word(at, "FN");
        self.word(at, &format!("__pine_checked_{symbol}"));
        self.put(at, K::LParen);
        self.word(at, &symbol);
        self.word(at, "__pine_checked_value");
        self.put(at, K::RParen);
        self.put(at, K::ColonEq);
        self.word(at, "__pine_checked_value");
        // Keep this helper after its nominal type. General built-in LIST
        // helpers can be emitted in the preamble before any records exist.
        self.put(at, K::Semicolon);
        self.word(at, "FN");
        self.word(at, &format!("__pine_check_list_{symbol}"));
        self.put(at, K::LParen);
        self.word(at, "LIST");
        self.put(at, K::Lt);
        self.word(at, &symbol);
        self.put(at, K::Gt);
        self.word(at, "__pine_checked_items");
        self.put(at, K::RParen);
        self.put(at, K::ColonEq);
        self.word(at, "__pine_checked_items");
        Ok(())
    }

    pub(super) fn array_element(&mut self, ty: &[Node]) -> Result<String> {
        if let Some((symbol, _)) = self.resolve_type(ty)? {
            return Ok(symbol);
        }
        match ty {
            [t] if super::builtins::array_scalar(t.word()) => Ok(t.word().to_owned()),
            _ => Err(error(ty[0].span, "Unsupported Pine array element type")),
        }
    }

    fn emit_field_type(&mut self, ty: &[Node], at: Span) -> Result<()> {
        if let Some((symbol, _)) = self.resolve_type(ty)? {
            self.word(at, &symbol);
        } else if let [t] = ty {
            if !matches!(
                t.word(),
                "bool"
                    | "int"
                    | "float"
                    | "string"
                    | "color"
                    | "label"
                    | "line"
                    | "box"
                    | "table"
                    | "linefill"
                    | "polyline"
            ) {
                return Err(error(
                    t.span,
                    format!("Unknown Pine field type '{}'", t.word()),
                ));
            }
            self.emit(t);
        } else {
            return Err(error(at, "Expected a supported Pine field type"));
        }
        Ok(())
    }

    pub(super) fn type_member(
        &mut self,
        symbol: &str,
        kind: Shape,
        at: Span,
        tail: &[Node],
    ) -> Result<usize> {
        self.used.insert(symbol.to_owned());
        match (kind, tail) {
            (Shape::Enum, [dot, member, ..]) if dot.is(K::Dot) && !member.word().is_empty() => {
                self.word(at, symbol);
                self.emit(dot);
                self.emit(member);
                Ok(2)
            }
            (Shape::Record, [dot, method, args, ..])
                if dot.is(K::Dot) && method.word() == "new" && args.is(K::LParen) =>
            {
                self.word(at, symbol);
                self.args(args, "constructor")?;
                Ok(3)
            }
            _ => Err(error(at, "Expected a Pine type constructor or enum member")),
        }
    }
}
