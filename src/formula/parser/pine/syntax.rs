//! Parse nested delimiters and indentation before lowering. Expression
//! precedence, type checking and history indexing remain in the DSL parser.
use super::super::{lex, MAX_FORMULA_EXPR_DEPTH, MAX_FORMULA_STATEMENTS};
use super::{error, Result, Span, Token, K};
use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub(super) struct Node {
    pub token: Token,
    pub inner: Vec<Node>,
    pub end: Span,
}
impl std::ops::Deref for Node {
    type Target = Token;
    fn deref(&self) -> &Token {
        &self.token
    }
}
impl Node {
    pub fn word(&self) -> &str {
        match &self.kind {
            K::Ident(s) => s,
            _ => "",
        }
    }
    pub fn is(&self, k: K) -> bool {
        self.kind == k
    }
}

#[derive(Debug)]
pub(super) struct Line {
    pub indent: usize,
    pub nodes: Vec<Node>,
    pub body: Vec<Line>,
}
impl Line {
    pub fn at(&self) -> Span {
        self.nodes[0].span
    }
    // The DSL records the terminator position as the last write. It must
    // follow every history read on the RHS, including continued lines.
    pub fn end(&self) -> Span {
        if let Some(last) = self.body.last() {
            return last.end();
        }
        let mut at = self.nodes.last().unwrap().end;
        at.col += 1;
        at
    }
    pub fn word(&self) -> &str {
        self.nodes[0].word()
    }
}

pub(super) fn arrow(nodes: &[Node]) -> Option<usize> {
    nodes
        .windows(2)
        .position(|p| p[0].is(K::Eq) && p[1].is(K::Gt))
}

fn wrapped(nodes: &[Node], next: &Token, indent: usize, next_indent: usize) -> bool {
    let Some(last) = nodes.last() else {
        return false;
    };
    if last.is(K::Gt) && nodes.iter().rev().nth(1).is_some_and(|t| t.is(K::Eq)) {
        return false;
    }
    // A leading minus can also start a new block expression (for example
    // a negative switch case). Pine continuation indentation is not a full
    // block level outside parentheses.
    if next_indent > indent
        && !(next_indent - indent).is_multiple_of(4)
        && matches!(
            next.kind,
            K::Plus | K::Minus | K::Star | K::Slash | K::Percent | K::Dot
        )
    {
        return true;
    }
    matches!(
        last.kind,
        K::Plus
            | K::Minus
            | K::Star
            | K::Slash
            | K::Percent
            | K::Comma
            | K::Colon
            | K::Question
            | K::Eq
            | K::ColonEq
            | K::EqEq
            | K::BangEq
            | K::Le
            | K::Ge
            | K::Lt
            | K::Gt
            | K::Compound(_)
    ) || matches!(last.word(), "and" | "or" | "not")
        || matches!(next.kind, K::Question | K::Colon)
        || matches!(&next.kind, K::Ident(s) if s=="and"||s=="or")
}

fn group(tokens: &mut std::vec::IntoIter<Token>, token: Token, depth: usize) -> Result<Node> {
    let at = token.span;
    let mut node = Node {
        token,
        inner: Vec::new(),
        end: at,
    };
    let close = match node.kind {
        K::LParen => K::RParen,
        K::LBracket => K::RBracket,
        K::RParen | K::RBracket => return Err(error(at, "Unmatched Pine closing delimiter")),
        K::Semicolon | K::Caret | K::OrOr | K::AndAnd | K::Bang => {
            return Err(error(at, "Unsupported Pine punctuation"))
        }
        _ => return Ok(node),
    };
    if depth >= MAX_FORMULA_EXPR_DEPTH {
        return Err(error(at, "Pine expression nesting limit exceeded"));
    }
    while let Some(t) = tokens.next() {
        if t.kind == close {
            node.end = t.span;
            return Ok(node);
        }
        match t.kind {
            K::Newline => continue,
            K::Eof => break,
            _ => node.inner.push(group(tokens, t, depth + 1)?),
        }
    }
    Err(error(at, "Unclosed Pine expression"))
}

fn finish(out: &mut VecDeque<Line>, nodes: &mut Vec<Node>, indent: usize) -> Result<()> {
    let mut stmt = Vec::new();
    let mut indent = indent;
    for n in std::mem::take(nodes) {
        if n.is(K::Comma) {
            if stmt.is_empty() {
                return Err(error(n.span, "Missing Pine statement"));
            }
            // Commas inside groups have already been parsed. After a function
            // or switch arrow the entire remaining list belongs to its body.
            if let Some(i) = arrow(&stmt) {
                let first = stmt.split_off(i + 2);
                if first.is_empty() {
                    return Err(error(n.span, "Missing Pine statement after =>"));
                }
                out.push_back(Line {
                    indent,
                    nodes: stmt,
                    body: Vec::new(),
                });
                indent += 4;
                stmt = first;
            }
            out.push_back(Line {
                indent,
                nodes: std::mem::take(&mut stmt),
                body: Vec::new(),
            });
        } else {
            stmt.push(n)
        }
    }
    if !stmt.is_empty() {
        out.push_back(Line {
            indent,
            nodes: stmt,
            body: Vec::new(),
        });
    }
    if out.len() > MAX_FORMULA_STATEMENTS {
        return Err(error(
            out.back().unwrap().at(),
            "Pine statement limit exceeded",
        ));
    }
    Ok(())
}

fn block(lines: &mut VecDeque<Line>, indent: usize, depth: usize) -> Result<Vec<Line>> {
    let mut result = Vec::new();
    while lines.front().is_some_and(|l| l.indent == indent) {
        let mut line = lines.pop_front().unwrap();
        if let Some(next) = lines.front().filter(|l| l.indent > indent) {
            if depth >= super::super::blocks::MAX_NESTING {
                return Err(error(next.at(), "Pine block nesting limit exceeded"));
            }
            line.body = block(lines, next.indent, depth + 1)?;
            if let Some(l) = lines.front().filter(|l| l.indent > indent) {
                return Err(error(l.at(), "Inconsistent Pine indentation"));
            }
        }
        result.push(line);
    }
    Ok(result)
}

pub(super) fn parse(source: &str) -> Result<Vec<Line>> {
    let mut tokens = lex(source, true)?.into_iter();
    let indents: Vec<usize> = source
        .split('\n')
        .map(|s| {
            s.chars()
                .take_while(|c| matches!(c, ' ' | '\t' | '\r'))
                .map(|c| if c == '\t' { 4 } else { 1 })
                .sum()
        })
        .collect();
    let mut lines = VecDeque::new();
    let mut nodes = vec![];
    let mut indent = 0;
    let mut newline = true;
    while let Some(token) = tokens.next() {
        match token.kind {
            K::Newline => {
                newline = true;
                continue;
            }
            K::Eof => break,
            _ => {}
        }
        if newline && !wrapped(&nodes, &token, indent, indents[token.span.line - 1]) {
            finish(&mut lines, &mut nodes, indent)?;
            indent = indents[token.span.line - 1];
        }
        newline = false;
        nodes.push(group(&mut tokens, token, 0)?);
    }
    if nodes.last().is_some_and(|n| n.is(K::Comma)) {
        return Err(error(
            nodes.last().unwrap().span,
            "Missing Pine statement after comma",
        ));
    }
    finish(&mut lines, &mut nodes, indent)?;
    let root = lines.front().map_or(0, |l| l.indent);
    let body = block(&mut lines, root, 0)?;
    if let Some(l) = lines.front() {
        return Err(error(l.at(), "Inconsistent Pine indentation"));
    }
    Ok(body)
}
