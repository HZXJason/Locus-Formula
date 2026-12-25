//! Keep the existing case-insensitive grammar and built-in lookup. Only
//! identifiers introduced by a user declaration receive a private symbol.
//! The spelling is reversible and cannot be forged by the source lexer.
use super::{FormulaError, Token, TokenKind as K};
use std::collections::HashSet;

pub(in crate::formula::parser) fn private(name: &str) -> String {
    let mut value = String::with_capacity(2 + 2 * name.len());
    value.push_str("$N");
    const HEX: &[u8] = b"0123456789ABCDEF";
    for b in name.bytes() {
        value.push(HEX[(b >> 4) as usize] as char);
        value.push(HEX[(b & 15) as usize] as char);
    }
    value
}

pub(in crate::formula::parser) fn public_name(key: &str) -> String {
    let Some(value) = key.strip_prefix("$N") else {
        return key.to_owned();
    };
    let (pairs, _) = value.as_bytes().as_chunks::<2>();
    let bytes = pairs
        .iter()
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).ok()?, 16).ok())
        .collect::<Option<Vec<_>>>();
    bytes
        .and_then(|v| String::from_utf8(v).ok())
        .unwrap_or_else(|| key.to_owned())
}

// Output references must survive lowercase-only consumers (including plans
// persisted by earlier desktops). Preserve a readable stem and differentiate
// original case before de-duplicating repeated outputs.
pub(in crate::formula::parser) fn public_key(name: &str, idx: usize) -> String {
    use super::super::{fnv32, sanitize_ascii_key};
    if !name.starts_with("$N") {
        return sanitize_ascii_key(name, idx);
    }
    let raw = public_name(name);
    let base = sanitize_ascii_key(&raw, idx);
    if raw == base && !raw.contains("_c_") {
        return base;
    }
    format!("{}_c_{:08x}", &base[..base.len().min(13)], fnv32(&raw))
}

fn word(tokens: &[Token], i: usize) -> Option<&str> {
    match &tokens.get(i)?.kind {
        K::Ident(s) => Some(s.as_str()),
        _ => None,
    }
}

pub(super) fn keyword(k: &str) -> bool {
    matches!(
        k,
        "IF" | "THEN"
            | "ELSE"
            | "ELSEIF"
            | "END"
            | "FOR"
            | "TO"
            | "DOWNTO"
            | "BY"
            | "IN"
            | "DO"
            | "WHILE"
            | "ONCE"
            | "SWITCH"
            | "WHEN"
            | "DEFAULT"
            | "FN"
            | "METHOD"
            | "BEGIN"
            | "RETURN"
            | "CALL"
            | "VAR"
            | "VARIP"
            | "TYPE"
            | "ENUM"
            | "CONST"
            | "SIMPLE"
            | "SERIES"
            | "AND"
            | "OR"
            | "NOT"
            | "ANDTHEN"
            | "ORELSE"
            | "RUNTIME"
            | "SHARED"
            | "LIMIT"
            | "BREAK"
            | "CONTINUE"
            | "MODE"
            | "INDICATOR"
            | "LIBRARY"
            | "IMPORT"
            | "EXPORT"
            | "TRUE"
            | "FALSE"
            | "NA"
            | "COMPARISONS"
    )
}
pub(super) fn namespace(k: &str) -> bool {
    matches!(
        k,
        "TA" | "MATH"
            | "REQUEST"
            | "SYMINFO"
            | "TIMEFRAME"
            | "TICKER"
            | "BARSTATE"
            | "BARMERGE"
            | "ADJUSTMENT"
            | "CURRENCY"
            | "SESSION"
            | "LINE"
            | "BOX"
            | "LABEL"
            | "POLYLINE"
            | "LINEFILL"
            | "TABLE"
            | "CHART"
            | "XLOC"
            | "YLOC"
            | "EXTEND"
            | "SIZE"
            | "FONT"
            | "TEXT"
            | "POSITION"
            | "COLOR"
            | "STR"
            | "DAYOFWEEK"
            | "ARRAY"
            | "MATRIX"
            | "MAP"
            | "INPUT"
            | "ALERT"
            | "LOG"
            | "FORMAT"
    )
}

#[derive(Default)]
struct Symbols {
    vars: HashSet<String>,
    calls: HashSet<String>,
    types: HashSet<String>,
    methods: HashSet<String>,
    fields: HashSet<String>,
    declarations: HashSet<usize>,
}
impl Symbols {
    fn introduce(&mut self, tokens: &[Token], i: usize, kind: &str) -> Result<(), FormulaError> {
        let Some(id) = word(tokens, i) else {
            return Ok(());
        };
        if id == "_" {
            return Ok(());
        }
        let key = id.to_ascii_uppercase();
        let at = tokens[i].span;
        // Field/member declarations and dotted reads are encoded before
        // parsing control flow. A Pine Pivot.end cannot terminate a block.
        if !matches!(kind, "FIELD" | "MEMBER") && (keyword(&key) || namespace(&key)) {
            return Err(super::error(
                at,
                format!("'{id}' is a keyword or namespace. Choose a different identifier"),
            ));
        }
        self.declarations.insert(i);
        let set = match kind {
            "TYPE" | "ENUM" => &mut self.types,
            "FN" => &mut self.calls,
            "METHOD" => &mut self.methods,
            "FIELD" | "MEMBER" => &mut self.fields,
            _ => &mut self.vars,
        };
        set.insert(id.to_owned());
        Ok(())
    }
    // Argument and field declarations allow type annotations, optional
    // default expressions and nested collection types.
    fn signature(&mut self, tokens: &[Token], open: usize, kind: &str) -> Result<(), FormulaError> {
        if !matches!(tokens.get(open).map(|t| &t.kind), Some(K::LParen)) {
            return Ok(());
        }
        let mut depth = 0;
        let mut last = None;
        let mut default = false;
        for i in open + 1..tokens.len() {
            match tokens[i].kind {
                K::RParen | K::Comma if depth == 0 => {
                    if let Some(pos) = last.take() {
                        let category = match kind {
                            "TYPE" => "FIELD",
                            "ENUM" => "MEMBER",
                            _ => "VAR",
                        };
                        self.introduce(tokens, pos, category)?;
                    }
                    if tokens[i].kind == K::RParen {
                        break;
                    }
                    default = false;
                }
                K::LParen | K::LBracket => depth += 1,
                K::RParen | K::RBracket if depth > 0 => depth -= 1,
                K::ColonEq | K::Eq if depth == 0 => default = true,
                K::Ident(_) if !default && depth == 0 => last = Some(i),
                K::Semicolon | K::Eof => break,
                _ => {}
            }
        }
        Ok(())
    }

    fn collect(&mut self, tokens: &[Token]) -> Result<(), FormulaError> {
        let mut depth = 0usize;
        let mut tuple = None;
        for (i, t) in tokens.iter().enumerate() {
            match t.kind {
                K::LParen => depth += 1,
                K::RParen => depth = depth.saturating_sub(1),
                K::LBracket => tuple = Some(i),
                K::RBracket
                    if tokens.get(i + 1).is_some_and(|t| t.kind == K::ColonEq)
                        || word(tokens, i + 1).is_some_and(|s| s.eq_ignore_ascii_case("IN"))
                            && tuple
                                .and_then(|j: usize| j.checked_sub(1))
                                .and_then(|j| word(tokens, j))
                                .is_some_and(|s| s.eq_ignore_ascii_case("FOR")) =>
                {
                    if let Some(start) = tuple.take() {
                        for pos in start + 1..i {
                            self.introduce(tokens, pos, "VAR")?;
                        }
                    }
                }
                // A named argument starts immediately after '(' or ','.
                // A local assignment in a nested block is still a declaration.
                K::Ident(_)
                    if depth > 0 && tokens.get(i + 1).is_some_and(|t| t.kind == K::ColonEq) =>
                {
                    let prev = tokens[..i].iter().rev().find(|t| t.kind != K::Newline);
                    if !matches!(prev.map(|t| &t.kind), Some(K::LParen | K::Comma | K::Dot)) {
                        self.introduce(tokens, i, "VAR")?;
                    }
                }
                K::Ident(ref id) if depth == 0 => {
                    let next = tokens.get(i + 1).map(|t| &t.kind);
                    let prev = i.checked_sub(1).map(|j| &tokens[j].kind);
                    let key = id.to_ascii_uppercase();
                    if matches!(key.as_str(), "TYPE" | "ENUM" | "FN" | "METHOD")
                        && matches!(next, Some(K::Ident(_)))
                    {
                        let pos = i + if key == "METHOD" { 3 } else { 1 };
                        self.introduce(tokens, pos, &key)?;
                        self.signature(tokens, pos + 1, &key)?;
                    } else if !matches!(prev, Some(K::Dot))
                        && (matches!(next, Some(K::ColonEq))
                            || matches!(next, Some(K::Colon))
                                && matches!(prev, None | Some(K::Semicolon | K::Newline))
                            || matches!(next,Some(K::Ident(w)) if w.eq_ignore_ascii_case("IN")))
                    {
                        self.introduce(tokens, i, "VAR")?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

pub(in crate::formula::parser) fn namespace_member(tokens: &[Token], i: usize) -> bool {
    if i < 2 || tokens[i - 1].kind != K::Dot {
        return false;
    }
    word(tokens, i - 2).is_some_and(|s| {
        namespace(&s.to_ascii_uppercase())
            || (s.eq_ignore_ascii_case("POINT")
                && i >= 4
                && tokens[i - 3].kind == K::Dot
                && word(tokens, i - 4).is_some_and(|n| n.eq_ignore_ascii_case("CHART")))
    })
}

pub(in crate::formula::parser) fn resolve(tokens: &mut [Token]) -> Result<(), FormulaError> {
    let mut names = Symbols::default();
    names.collect(tokens)?;
    let mut rewrite = vec![];
    let mut user_calls = vec![];
    for (i, t) in tokens.iter().enumerate() {
        let id = match &t.kind {
            K::LParen => {
                let prior = i.checked_sub(1).and_then(|i| word(tokens, i));
                user_calls.push(prior.is_some_and(|s| {
                    if i >= 2 && tokens[i - 2].kind == K::Dot {
                        names.methods.contains(s) && !namespace_member(tokens, i - 1)
                    } else {
                        names.calls.contains(s) || names.types.contains(s)
                    }
                }));
                continue;
            }
            K::RParen => {
                user_calls.pop();
                continue;
            }
            K::Ident(id) => id,
            _ => continue,
        };
        let next = tokens.get(i + 1).map(|t| &t.kind);
        let dot = i > 0 && tokens[i - 1].kind == K::Dot;
        let is_call = next == Some(&K::LParen);
        let should = if names.declarations.contains(&i) {
            true
        } else if dot {
            if namespace_member(tokens, i) {
                false
            } else if is_call {
                names.methods.contains(id)
            } else {
                names.fields.contains(id)
            }
        } else if next == Some(&K::ColonEq) && !user_calls.is_empty() {
            user_calls.last() == Some(&true)
                && (names.vars.contains(id) || names.fields.contains(id))
        } else if is_call {
            names.calls.contains(id) || names.types.contains(id)
        } else {
            names.vars.contains(id) || names.types.contains(id) || names.calls.contains(id)
        };
        if should {
            rewrite.push(i);
        }
    }
    for i in rewrite {
        if let K::Ident(id) = &mut tokens[i].kind {
            *id = private(id);
        }
    }
    for i in 0..tokens.len().saturating_sub(1) {
        if tokens[i + 1].kind == K::LParen
            && word(tokens, i).is_some_and(|s| s.eq_ignore_ascii_case("NA"))
        {
            tokens[i].kind = K::Ident("ISNAN".into());
        }
    }
    Ok(())
}
