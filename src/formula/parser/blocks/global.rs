//! Statement control flow at chart scope. Share branch joins, clock
//! guards and loop lowering with function bodies, but only bindings that
//! already existed before the statement escape into the next statement.
use super::{Compiler, Flow, FormulaError, HashMap, Local, Parser, StateSlot, TokenKind};

impl Parser {
    // Keep ordinary expressions, calls and legacy bindings named IF,
    // WHILE or ONCE. The delimiter belongs to the current statement.
    pub(in crate::formula::parser) fn has_delimiter(&self, keyword: &str) -> bool {
        let mut depth = 0;
        let mut ended = false;
        let paren = self.peek_at(1).kind == TokenKind::LParen;
        let mut first_paren = paren;
        for token in &self.tokens[self.pos + 1..] {
            match &token.kind {
                TokenKind::Newline if depth == 0 => ended = true,
                TokenKind::Ident(k) if depth == 0 && k.eq_ignore_ascii_case(keyword) => {
                    return true
                }
                _ if ended => return false,
                TokenKind::LParen | TokenKind::LBracket => depth += 1,
                TokenKind::RParen | TokenKind::RBracket if depth > 0 => {
                    depth -= 1;
                    if depth == 0 {
                        first_paren = false;
                    }
                }
                TokenKind::Comma if (first_paren && depth == 1) || depth == 0 => return false,
                TokenKind::RParen | TokenKind::RBracket => return false,
                TokenKind::Semicolon | TokenKind::Eof => return false,
                _ => {}
            }
        }
        false
    }

    pub(in crate::formula::parser) fn global_control_statement(
        &mut self,
    ) -> Option<Result<Local, FormulaError>> {
        if self.at_word("ONCE") && self.has_delimiter("DO") {
            return Some(self.once_branch(0));
        }
        if !self.at_word("IF")
            && !self.at_word("FOR")
            && !self.at_word("WHILE")
            && !self.at_word("SHARED")
            && !self.at_word("RUNTIME")
        {
            return None;
        }
        let next = &self.peek_at(1).kind;
        if self.at_word("SHARED") || self.at_word("RUNTIME") {
            return matches!(next,TokenKind::Ident(k) if k.eq_ignore_ascii_case("FOR") || k.eq_ignore_ascii_case("WHILE"))
                .then(||self.parse_loop(0));
        }
        if self.at_word("FOR") {
            return matches!(next, TokenKind::Ident(_) | TokenKind::LBracket)
                .then(|| self.parse_loop(0));
        }
        if matches!(next, TokenKind::ColonEq | TokenKind::Colon | TokenKind::Dot) {
            return None;
        }
        let branch = self.at_word("IF");
        if *next == TokenKind::LParen && !self.has_delimiter(if branch { "THEN" } else { "LIMIT" })
        {
            return None;
        }
        Some(if branch {
            self.branch(0)
        } else {
            self.parse_loop(0)
        })
    }
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn lower_global_control(
        &mut self,
        mut control: Local,
        state: &mut Vec<StateSlot>,
    ) -> Result<(), FormulaError> {
        let outer = self.env.clone();
        let mut names = outer.keys().cloned().collect();
        self.check_locals(
            std::slice::from_mut(&mut control),
            &mut names,
            &mut Vec::new(),
            &mut HashMap::new(),
            None,
        )?;
        let span = match &mut control {
            Local::If(branch) => {
                branch.merge.retain(|name| outer.contains_key(name));
                branch.span
            }
            Local::Loop(repeat) => repeat.span,
            _ => unreachable!(),
        };
        // Do not reuse an earlier output column for a local name or
        // cache a loop's first computed drawing coordinate for every pass.
        self.global_control = true;
        let result = self.lower_block(&[control], state, &mut Flow::default());
        self.global_control = false;
        result?;
        self.refresh_chart_bindings(&outer, span)
    }

    pub(in crate::formula::parser) fn refresh_chart_bindings(
        &mut self,
        outer: &HashMap<String, super::Binding>,
        span: super::Span,
    ) -> Result<(), FormulaError> {
        self.output_key_by_var
            .retain(|name, _| self.env.get(name) == outer.get(name));
        for (name, old) in outer {
            if self.env.get(name) != Some(old) {
                self.objects.rebind(name, span)?;
            }
        }
        Ok(())
    }
}
