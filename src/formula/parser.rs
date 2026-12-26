//! Lexer, Parser & Flat-IR Compiler for Locus Custom Formula DSL (TDX-inspired).
//!
//! Produces 1-based `(line, column)` diagnostics
//! and a bounded, SSA-like flat instruction list (`Vec<IrOp>`).

mod arrays;
mod assignments;
mod boundaries;
pub(crate) mod colors;
mod comparisons;
mod conditions;
pub(in crate::formula) mod context;
mod declarations;
mod enums;
mod events;
mod inputs;
pub mod libraries;
mod mode;
pub mod pine;
mod records;
mod scalars;
mod sessions;
pub(crate) mod strings;
pub(in crate::formula) mod target_text;
mod tickers;
pub(in crate::formula) mod timeframes;
use comparisons::Relation;
pub use mode::{IndicatorHeader, LanguageMode};
pub(crate) mod rolling;
mod switch;
mod ta;
use scalars::{Qualifier, Scalar};
mod blocks;
pub(crate) mod lists;
pub(crate) mod maps;
pub(crate) mod matrices;
mod repeat;
mod requests;
pub(crate) use repeat::Repeat;
pub(crate) mod objects;
mod paint;
pub use objects::{
    BarPlot, BarPlotKind, DrawingRegion, Extension, MarkerKind, MarkerLocation, MarkerPlot,
    MarkerShape, MarkerSize, ObjectAction, ObjectColumn, ObjectCommand, ObjectInput, ObjectPlan,
    ObjectPool, ObjectStyle, PlotDisplay, PlotFormat, PlotOptions, TableAction, TableEdit,
    TableField, Typography,
};
mod functions;

use crate::series::{
    IndicatorBandFillSchema, IndicatorOutputSchema, IndicatorPaint, IndicatorParamSchema,
    IndicatorParamType, IndicatorPlotType, IndicatorReferenceLine,
};
use arrays::Binding;
use functions::Function;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

/// Maximum UTF-8 bytes accepted for one formula.
pub const MAX_FORMULA_SOURCE_BYTES: usize = 256 * 1024;
/// Upper bound on statements in the parsed program.
pub const MAX_FORMULA_STATEMENTS: usize = 4096;
/// Pre-optimization instruction ceiling.
pub const MAX_FORMULA_OPS: usize = 131_072;
pub(crate) const DEFAULT_LOOP_STEPS: usize = 1_000_000;
pub(crate) const MAX_LAST_BAR_STEPS: usize = 32_000_000;
// Compile-time expansion and call arity are independent of editor inputs
// and of the number of registers an optimized program actually retains.
const MAX_EXPANSIONS: usize = 4096;
const MAX_FUNCTION_PARAMS: usize = 128;
// Local tuples consume SSA registers, not chart output columns or request slots.
const MAX_TUPLE_VALUES: usize = 128;
/// Upper bound on declared parameters.
pub const MAX_FORMULA_PARAMS: usize = 256;
// Numeric, text and geometry columns share IndicatorPoint's u8 length.
/// Maximum number of ordinary output slots.
pub const MAX_FORMULA_OUTPUTS: usize = u8::MAX as usize;
/// Maximum number of horizontal reference lines.
pub const MAX_FORMULA_HLINES: usize = MAX_FORMULA_OUTPUTS;
/// Recursion limit for nested expressions.
pub const MAX_FORMULA_EXPR_DEPTH: usize = 48;
/// Maximum ordinary rolling-window length in bars.
pub const MAX_FORMULA_PERIOD: usize = 2_000;
/// History references do not scan a whole rolling window on each bar.
pub const MAX_FORMULA_HISTORY: usize = 10_000;
/// Maximum period for mean absolute deviation.
pub const MAX_AVEDEV_PERIOD: usize = 500;

const DEFAULT_OUTPUT_COLORS: &[&str] = &[
    "#38bdf8", "#f59e0b", "#ec4899", "#a78bfa", "#26a69a", "#fb7185", "#4ade80", "#facc15",
    "#22d3ee", "#fb923c", "#c084fc", "#60a5fa",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Source diagnostic for parsing, typing, admission or host binding.
pub struct FormulaError {
    /// Human-readable cause.
    pub message: String,
    /// One-based source line. Global errors use the first line.
    pub line: usize,
    /// One-based source column.
    pub column: usize,
}

impl FormulaError {
    /// Create a diagnostic with coordinates clamped to one or greater.
    pub fn new(message: impl Into<String>, line: usize, column: usize) -> Self {
        Self {
            message: message.into(),
            line: line.max(1),
            column: column.max(1),
        }
    }
}

impl fmt::Display for FormulaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Line {}:{}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for FormulaError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct Span {
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub enum TokenKind {
    Number(f64, bool),
    Ident(String),
    Str(String),
    HexColor(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Dot,
    Semicolon,
    Colon,
    Question,
    ColonEq,
    Compound(BinaryOp),
    Eq,
    EqEq,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Newline,
    Eof,
}

#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

#[doc(hidden)]
pub fn tokenize(source: &str) -> Result<Vec<Token>, FormulaError> {
    lex(source, false)
}

fn lex(source: &str, pine: bool) -> Result<Vec<Token>, FormulaError> {
    if source.len() > MAX_FORMULA_SOURCE_BYTES {
        return Err(FormulaError::new(
            format!("Formula source exceeds {MAX_FORMULA_SOURCE_BYTES} bytes limit"),
            1,
            1,
        ));
    }

    let chars: Vec<char> = source.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let mut out = Vec::with_capacity(source.len() / 4 + 8);

    while i < n {
        let ch = chars[i];
        let span = Span { line, col };

        // Whitespace (non-newline)
        if ch == ' ' || ch == '\t' || ch == '\r' {
            i += 1;
            col += 1;
            continue;
        }

        // Newline
        if ch == '\n' {
            out.push(Token {
                kind: TokenKind::Newline,
                span,
            });
            i += 1;
            line += 1;
            col = 1;
            continue;
        }

        // Line comment: // ...
        if ch == '/' && i + 1 < n && chars[i + 1] == '/' {
            i += 2;
            col += 2;
            while i < n && chars[i] != '\n' {
                i += 1;
                col += 1;
            }
            continue;
        }

        // Block comment: /* ... */
        if !pine && ch == '/' && i + 1 < n && chars[i + 1] == '*' {
            i += 2;
            col += 2;
            let mut closed = false;
            while i + 1 < n {
                if chars[i] == '*' && chars[i + 1] == '/' {
                    i += 2;
                    col += 2;
                    closed = true;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                    col = 1;
                } else {
                    col += 1;
                }
                i += 1;
            }
            if !closed {
                return Err(FormulaError::new(
                    "Unterminated /* ... */ comment",
                    span.line,
                    span.col,
                ));
            }
            continue;
        }

        // TDX block comment: { ... }
        if !pine && ch == '{' {
            i += 1;
            col += 1;
            let mut closed = false;
            while i < n {
                if chars[i] == '}' {
                    i += 1;
                    col += 1;
                    closed = true;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                    col = 1;
                } else {
                    col += 1;
                }
                i += 1;
            }
            if !closed {
                return Err(FormulaError::new(
                    "Unterminated { ... } comment",
                    span.line,
                    span.col,
                ));
            }
            continue;
        }

        // Hex color `#RRGGBB[AA]` / `#RGB` OR `#` line comment
        if ch == '#' {
            let mut j = i + 1;
            while j < n && chars[j].is_ascii_hexdigit() {
                j += 1;
            }
            let hex_len = j - (i + 1);
            let next_ok = j >= n || !is_ident_continue(chars[j]);
            if matches!(hex_len, 3 | 6 | 8) && next_ok {
                let hex: String = chars[i..j].iter().collect();
                out.push(Token {
                    kind: TokenKind::HexColor(hex),
                    span,
                });
                col += j - i;
                i = j;
                continue;
            }
            if pine {
                return Err(FormulaError::new("Invalid Pine color literal", line, col));
            }
            // Otherwise treat # as line comment
            while i < n && chars[i] != '\n' {
                i += 1;
                col += 1;
            }
            continue;
        }

        // String literal ("..." or '...')
        if ch == '"' || ch == '\'' {
            let quote = ch;
            i += 1;
            col += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < n {
                let c = chars[i];
                if c == '\n' {
                    // An indented continuation inside a Pine string is one
                    // space. Preserve the original coordinates after it.
                    if pine && matches!(chars.get(i + 1), Some(' ' | '\t')) {
                        if s.ends_with('\r') {
                            s.pop();
                        }
                        s.push(' ');
                        line += 1;
                        i += 1;
                        col = 1;
                        while matches!(chars.get(i), Some(' ' | '\t')) {
                            i += 1;
                            col += 1;
                        }
                        continue;
                    }
                    return Err(FormulaError::new(
                        "Unterminated string literal",
                        span.line,
                        span.col,
                    ));
                }
                if c == '\\' && i + 1 < n {
                    let esc = chars[i + 1];
                    match esc {
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        '\\' => s.push('\\'),
                        '"' => s.push('"'),
                        '\'' => s.push('\''),
                        other => s.push(other),
                    }
                    i += 2;
                    col += 2;
                    continue;
                }
                if c == quote {
                    i += 1;
                    col += 1;
                    closed = true;
                    break;
                }
                s.push(c);
                i += 1;
                col += 1;
            }
            if !closed {
                return Err(FormulaError::new(
                    "Unterminated string literal",
                    span.line,
                    span.col,
                ));
            }
            out.push(Token {
                kind: TokenKind::Str(s),
                span,
            });
            continue;
        }

        // Number literal
        if ch.is_ascii_digit() || (ch == '.' && i + 1 < n && chars[i + 1].is_ascii_digit()) {
            let start = i;
            let mut has_dot = ch == '.';
            i += 1;
            col += 1;
            while i < n {
                let c = chars[i];
                if c.is_ascii_digit() {
                    i += 1;
                    col += 1;
                } else if c == '.' && !has_dot {
                    has_dot = true;
                    i += 1;
                    col += 1;
                } else if (c == 'e' || c == 'E')
                    && i + 1 < n
                    && (chars[i + 1].is_ascii_digit()
                        || ((chars[i + 1] == '+' || chars[i + 1] == '-')
                            && i + 2 < n
                            && chars[i + 2].is_ascii_digit()))
                {
                    i += 1;
                    col += 1;
                    if chars[i] == '+' || chars[i] == '-' {
                        i += 1;
                        col += 1;
                    }
                    while i < n && chars[i].is_ascii_digit() {
                        i += 1;
                        col += 1;
                    }
                    break;
                } else {
                    break;
                }
            }
            let raw: String = chars[start..i].iter().collect();
            let val = raw.parse::<f64>().map_err(|_| {
                FormulaError::new(
                    format!("Invalid number literal '{raw}'"),
                    span.line,
                    span.col,
                )
            })?;
            if !val.is_finite() {
                return Err(FormulaError::new(
                    format!("Number literal '{raw}' overflows f64"),
                    span.line,
                    span.col,
                ));
            }
            out.push(Token {
                kind: TokenKind::Number(val, has_dot || raw.contains(['e', 'E'])),
                span,
            });
            continue;
        }

        // Identifier (supports ASCII + Unicode letters, plus `COLOR#RRGGBB` shorthand)
        if is_ident_start(ch) {
            let start = i;
            i += 1;
            col += 1;
            while i < n && is_ident_continue(chars[i]) {
                i += 1;
                col += 1;
            }
            let mut ident: String = chars[start..i].iter().collect();
            if ident.eq_ignore_ascii_case("COLOR") && i < n && chars[i] == '#' {
                let mut j = i + 1;
                while j < n && chars[j].is_ascii_hexdigit() {
                    j += 1;
                }
                let hex_len = j - (i + 1);
                if hex_len == 6 || hex_len == 3 {
                    let hex: String = chars[i..j].iter().collect();
                    ident.push_str(&hex);
                    col += j - i;
                    i = j;
                }
            }
            out.push(Token {
                kind: TokenKind::Ident(ident),
                span,
            });
            continue;
        }

        // Multi-char & single-char punctuation/operators
        let two = if i + 1 < n {
            Some((ch, chars[i + 1]))
        } else {
            None
        };
        match two {
            Some((sign @ ('+' | '-' | '*' | '/' | '%'), '=')) => {
                let op = match sign {
                    '+' => BinaryOp::Add,
                    '-' => BinaryOp::Sub,
                    '*' => BinaryOp::Mul,
                    '/' => BinaryOp::Div,
                    '%' => BinaryOp::FloorMod,
                    _ => unreachable!(),
                };
                out.push(Token {
                    kind: TokenKind::Compound(op),
                    span,
                });
                i += 2;
                col += 2;
                continue;
            }
            Some((':', '=')) => {
                out.push(Token {
                    kind: TokenKind::ColonEq,
                    span,
                });
                i += 2;
                col += 2;
                continue;
            }
            Some(('=', '=')) => {
                out.push(Token {
                    kind: TokenKind::EqEq,
                    span,
                });
                i += 2;
                col += 2;
                continue;
            }
            Some(('!', '=')) | Some(('<', '>')) => {
                out.push(Token {
                    kind: TokenKind::BangEq,
                    span,
                });
                i += 2;
                col += 2;
                continue;
            }
            Some(('<', '=')) => {
                out.push(Token {
                    kind: TokenKind::Le,
                    span,
                });
                i += 2;
                col += 2;
                continue;
            }
            Some(('>', '=')) => {
                out.push(Token {
                    kind: TokenKind::Ge,
                    span,
                });
                i += 2;
                col += 2;
                continue;
            }
            Some(('&', '&')) => {
                out.push(Token {
                    kind: TokenKind::AndAnd,
                    span,
                });
                i += 2;
                col += 2;
                continue;
            }
            Some(('|', '|')) => {
                out.push(Token {
                    kind: TokenKind::OrOr,
                    span,
                });
                i += 2;
                col += 2;
                continue;
            }
            _ => {}
        }

        let kind = match ch {
            '+' => TokenKind::Plus,
            '-' => TokenKind::Minus,
            '*' => TokenKind::Star,
            '/' => TokenKind::Slash,
            '%' => TokenKind::Percent,
            '^' => TokenKind::Caret,
            '[' | '【' => TokenKind::LBracket,
            ']' | '】' => TokenKind::RBracket,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            ',' => TokenKind::Comma,
            '.' => TokenKind::Dot,
            ';' => TokenKind::Semicolon,
            ':' => TokenKind::Colon,
            '?' | '？' => TokenKind::Question,
            '=' => TokenKind::Eq,
            '<' => TokenKind::Lt,
            '>' => TokenKind::Gt,
            '!' => TokenKind::Bang,
            // Helpful Chinese punctuation tolerance
            '；' => TokenKind::Semicolon,
            '，' => TokenKind::Comma,
            '：' => TokenKind::Colon,
            '（' => TokenKind::LParen,
            '）' => TokenKind::RParen,
            other => {
                return Err(FormulaError::new(
                    format!("Unexpected character '{other}'"),
                    span.line,
                    span.col,
                ));
            }
        };
        out.push(Token { kind, span });
        i += 1;
        col += 1;
    }

    out.push(Token {
        kind: TokenKind::Eof,
        span: Span { line, col },
    });
    Ok(out)
}

// ============================================================================
// AST
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    // Internal ratios of validated TA weights/ranges are scale independent.
    Ratio,
    Mod,
    FloorMod,
    Pow,
    Eq,
    Ne,
    ExactEq,
    SymbolEq,
    SymbolNe,
    Compare9(Relation),
    Compare5(Relation),
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    AndThen,
    OrElse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone)]
enum Expr {
    Number(f64, Span, bool),
    Str(String, Span),
    Color(String, Span),
    Named {
        name: String,
        value: Box<Expr>,
        span: Span,
    },
    Tuple(Vec<Expr>, Span),
    Switch(Box<switch::Switch>),
    Loop(Rc<blocks::LoopExpr>),
    Choice {
        test: Box<Expr>,
        yes: Box<Expr>,
        no: Box<Expr>,
        span: Span,
    },
    History {
        base: Box<Expr>,
        lag: Box<Expr>,
        span: Span,
    },
    Ident(String, Span),
    Field {
        base: Box<Expr>,
        field: String,
        span: Span,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
        span: Span,
    },
    // Iterating left-associative chains keeps compilation and destruction
    // bounded in stack space, even for generated arithmetic expressions.
    Chain {
        first: Box<Expr>,
        rest: Vec<(BinaryOp, Expr, Span)>,
    },
    Call {
        name: String,
        args: Vec<Expr>,
        span: Span,
    },
}

impl Expr {
    fn binary(mut self, op: BinaryOp, right: Expr, span: Span) -> Self {
        if let Self::Chain { rest, .. } = &mut self {
            rest.push((op, right, span));
            self
        } else {
            Self::Chain {
                first: Box::new(self),
                rest: vec![(op, right, span)],
            }
        }
    }

    fn span(&self) -> Span {
        match self {
            Expr::Number(_, s, _)
            | Expr::Str(_, s)
            | Expr::Color(_, s)
            | Expr::Tuple(_, s)
            | Expr::Named { span: s, .. }
            | Expr::Choice { span: s, .. }
            | Expr::History { span: s, .. }
            | Expr::Ident(_, s)
            | Expr::Field { span: s, .. }
            | Expr::Unary { span: s, .. }
            | Expr::Call { span: s, .. } => *s,
            Expr::Switch(choice) => choice.span,
            Expr::Loop(repeat) => repeat.span(),
            Expr::Chain { rest, .. } => rest.last().expect("nonempty chain").2,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct PlotStyleMods {
    level: bool,
    paint: Option<IndicatorPaint>,
    ink_mask: bool,
    color_if: Option<Box<Expr>>,
    color: Option<String>,
    line_width: Option<f32>,
    line_dash: Option<Vec<f32>>,
    plot_type: Option<IndicatorPlotType>,
    series: Vec<(String, Expr)>,
    label: Option<String>,
}

#[derive(Debug, Clone)]
enum Stmt {
    Function(Function),
    Record(records::Declaration),
    Enum(enums::Declaration),
    Mutation(lists::Mutation),
    Persistent(Box<blocks::Local>),
    Typed(Box<declarations::Declaration>),
    Control(Box<blocks::Local>),
    EnumInput {
        name: String,
        args: Vec<Expr>,
        span: Span,
    },
    TypedInput {
        name: String,
        kind: String,
        args: Vec<Expr>,
        span: Span,
    },
    SetField(records::Update),
    Compound(assignments::Compound),
    Invoke(Expr),
    Procedure(Expr),
    Object {
        name: String,
        args: Vec<Expr>,
        span: Span,
    },
    SeriesPlot {
        name: String,
        args: Vec<Expr>,
        span: Span,
    },
    Unpack(blocks::Unpack),
    Input {
        name: String,
        default_val: f64,
        min: f64,
        max: f64,
        step: f64,
        label: Option<String>,
        span: Span,
    },
    Assign {
        name: String,
        expr: Expr,
    },
    Output {
        name: Option<String>,
        expr: Expr,
        mods: PlotStyleMods,
        span: Span,
    },
    DrawMarker {
        cond: Expr,
        price: Expr,
        label: String,
        color: Option<String>,
        above: bool,
        span: Span,
    },
    Fill {
        args: Vec<Expr>,
        span: Span,
    },
    HLine {
        value: f64,
        color: String,
        dashed: bool,
        span: Span,
    },
}

// ============================================================================
// Parser
// ============================================================================

struct Parser {
    mode: LanguageMode,
    implicit: objects::port::Implicit,
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
    statements: usize,
    pine_comparisons: bool,
    last_write: HashMap<String, Span>,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            mode: LanguageMode::Legacy,
            implicit: Default::default(),
            tokens,
            pos: 0,
            depth: 0,
            statements: 0,
            pine_comparisons: false,
            last_write: HashMap::new(),
        }
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn peek_at(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn skip_newlines(&mut self) {
        while matches!(self.peek().kind, TokenKind::Newline) {
            self.pos += 1;
        }
    }

    fn skip_separators(&mut self) {
        while matches!(self.peek().kind, TokenKind::Newline | TokenKind::Semicolon) {
            self.pos += 1;
        }
    }

    fn expect_rparen(&mut self, open_span: Span) -> Result<(), FormulaError> {
        self.skip_newlines();
        if matches!(self.peek().kind, TokenKind::RParen) {
            self.pos += 1;
            Ok(())
        } else {
            let tok = self.peek();
            Err(FormulaError::new(
                format!("Expected ')' to match '(' at line {}", open_span.line),
                tok.span.line,
                tok.span.col,
            ))
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, FormulaError> {
        let mut stmts = Vec::new();
        self.skip_separators();
        while !matches!(self.peek().kind, TokenKind::Eof) {
            self.count_statement()?;
            if !self.comparison_directive()? {
                stmts.push(self.parse_stmt(&stmts)?);
            }
            // Statement terminator must be `;`, newline, or EOF
            if !matches!(
                self.peek().kind,
                TokenKind::Semicolon | TokenKind::Newline | TokenKind::Eof
            ) {
                let tok = self.peek();
                return Err(FormulaError::new(
                    "Expected ';' or newline after statement",
                    tok.span.line,
                    tok.span.col,
                ));
            }
            self.skip_separators();
        }
        Ok(stmts)
    }

    fn parse_stmt(&mut self, previous: &[Stmt]) -> Result<Stmt, FormulaError> {
        let span = self.peek().span;
        if let Some(update) = self.compound_statement() {
            return update.map(Stmt::Compound);
        }
        if self.starts_procedure_call() {
            return self.parse_procedure_call().map(Stmt::Procedure);
        }
        if let Some(control) = self.global_control_statement() {
            return control.map(Box::new).map(Stmt::Control);
        }
        if self.peek().kind == TokenKind::LBracket {
            return self.parse_unpack().map(Stmt::Unpack);
        }

        if self.starts_typed_binding() {
            return self.parse_typed_binding().map(Stmt::Typed);
        }
        if (self.at_word("VAR") || self.at_word("VARIP"))
            && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
            && matches!(
                self.peek_at(2).kind,
                TokenKind::ColonEq | TokenKind::Ident(_)
            )
        {
            return self.parse_persistent().map(Box::new).map(Stmt::Persistent);
        }
        if self.at_word("ENUM")
            && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
            && self.peek_at(2).kind == TokenKind::LParen
        {
            return self.parse_enum().map(Stmt::Enum);
        }
        if self.at_word("TYPE")
            && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
            && self.peek_at(2).kind == TokenKind::LParen
        {
            return self.parse_record().map(Stmt::Record);
        }
        if self.starts_switch() {
            return self.parse_expr().map(Stmt::Invoke);
        }
        if self.is_field_update() {
            return self.parse_field_update().map(Stmt::SetField);
        }
        if self.at_word("METHOD")
            && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
            && self.peek_at(2).kind == TokenKind::Dot
        {
            return self.parse_function();
        }
        if self.is_method_statement() {
            return self.parse_method_statement().map(Stmt::Invoke);
        }
        // Check `IDENT := ...` or `IDENT : ...`
        if let TokenKind::Ident(ident) = &self.peek().kind {
            if ident.eq_ignore_ascii_case("FN")
                && matches!(&self.peek_at(1).kind, TokenKind::Ident(s)
                    if !s.eq_ignore_ascii_case("AND") && !s.eq_ignore_ascii_case("OR"))
            {
                return self.parse_function();
            }
            let name = ident.clone();
            match self.peek_at(1).kind {
                TokenKind::ColonEq => {
                    self.pos += 2;
                    self.skip_newlines();
                    // Check `NAME := INPUT(...)` / `PARAM(...)`
                    if let TokenKind::Ident(fn_name) = &self.peek().kind {
                        if fn_name.eq_ignore_ascii_case("INPUT")
                            && self.peek_at(1).kind == TokenKind::Dot
                        {
                            self.pos += 2;
                            let (kind, at) = self.record_ident()?;
                            if self.peek().kind != TokenKind::LParen {
                                return Err(FormulaError::new(
                                    "Expected input.<type>(...)",
                                    at.line,
                                    at.col,
                                ));
                            }
                            let open = self.advance().span;
                            let args = self.parse_call_args(open)?;
                            return Ok(Stmt::TypedInput {
                                name,
                                kind: kind.to_ascii_uppercase(),
                                args,
                                span,
                            });
                        }
                        if (fn_name.eq_ignore_ascii_case("INPUT")
                            || fn_name.eq_ignore_ascii_case("PARAM"))
                            && matches!(self.peek_at(1).kind, TokenKind::LParen)
                        {
                            return self.parse_input_decl(name, span);
                        }
                    }
                    let expr = self.parse_expr()?;
                    self.note_write(&name);
                    return Ok(Stmt::Assign { name, expr });
                }
                TokenKind::Colon => {
                    self.pos += 2;
                    self.skip_newlines();
                    let expr = self.parse_expr()?;
                    let mods = self.parse_trailing_mods()?;
                    self.note_write(&name);
                    return Ok(Stmt::Output {
                        name: Some(name),
                        expr,
                        mods,
                        span,
                    });
                }
                _ => {}
            }

            // Directive statements: PLOT(...), HIST(...), DRAWICON(...), DRAWTEXT(...), FILL(...), BAND(...), HLINE(...)
            if matches!(self.peek_at(1).kind, TokenKind::LParen) {
                let upper = name.to_ascii_uppercase();
                match upper.as_str() {
                    // Older scripts could define either name as a function.
                    "MAX_BARS_BACK" | "ALERT" | "ALERTCONDITION"
                        if !previous
                            .iter()
                            .any(|stmt| matches!(stmt, Stmt::Function(f) if f.name == upper)) =>
                    {
                        return self.parse_expr().map(Stmt::Invoke);
                    }
                    "BARCOLOR" | "BGCOLOR"
                        if !previous
                            .iter()
                            .any(|stmt| matches!(stmt, Stmt::Function(f) if f.name == upper)) =>
                    {
                        return self.parse_paint(&upper, span);
                    }
                    command
                        if lists::Mutation::arity(command).is_some()
                            && !previous.iter().any(
                                |stmt| matches!(stmt, Stmt::Function(f) if f.name == upper),
                            ) =>
                    {
                        return lists::Mutation::parse(self.parse_expr()?).map(Stmt::Mutation);
                    }
                    command
                        if objects::command_arity(command).is_some()
                            && !previous.iter().any(
                                |stmt| matches!(stmt, Stmt::Function(f) if f.name == upper),
                            ) =>
                    {
                        self.advance();
                        let open = self.advance().span;
                        let args = self.parse_call_args(open)?;
                        return Ok(Stmt::Object {
                            name: upper,
                            args,
                            span,
                        });
                    }
                    "PLOTCANDLE" | "PLOTBAR" | "PLOTSHAPE" | "PLOTCHAR" | "PLOTARROW"
                    | "LABEL_LAYOUT"
                        if !previous
                            .iter()
                            .any(|stmt| matches!(stmt, Stmt::Function(f) if f.name == upper)) =>
                    {
                        self.advance();
                        let open = self.advance().span;
                        let args = self.parse_call_args(open)?;
                        return Ok(Stmt::SeriesPlot {
                            name: upper,
                            args,
                            span,
                        });
                    }
                    "PLOT" => return self.parse_plot_directive(false, span),
                    "HIST" | "HISTOGRAM" => return self.parse_plot_directive(true, span),
                    "DRAWICON" | "DRAWTEXT" => {
                        return self.parse_draw_marker_directive(upper == "DRAWICON", span);
                    }
                    "FILL" | "BAND" => return self.parse_fill_directive(span),
                    "HLINE" | "REF_LINE" => return self.parse_hline_directive(span),
                    _ => {}
                }
            }
        }

        // Bare expression output (TDX style: `MA(C, 20), COLORRED;`)
        let expr = self.parse_expr()?;
        let mods = self.parse_trailing_mods()?;
        Ok(Stmt::Output {
            name: None,
            expr,
            mods,
            span,
        })
    }

    fn parse_input_decl(&mut self, name: String, span: Span) -> Result<Stmt, FormulaError> {
        // Consume INPUT/PARAM and '('
        self.pos += 1;
        let open_span = self.advance().span;
        let args = self.parse_call_args(open_span)?;
        if args.iter().any(|a| matches!(a, Expr::Named { .. }))
            || matches!(
                args.first(),
                Some(Expr::Str(..) | Expr::Color(..) | Expr::Ident(..))
            )
            || matches!(args.get(1), Some(Expr::Str(..)))
                && !matches!(args.first(), Some(Expr::Field { .. }))
        {
            return Ok(Stmt::TypedInput {
                name,
                kind: "AUTO".into(),
                args,
                span,
            });
        }
        if matches!(args.first(), Some(Expr::Field { .. })) {
            return Ok(Stmt::EnumInput { name, args, span });
        }
        if args.is_empty() || args.len() > 5 {
            return Err(FormulaError::new(
                "INPUT expects 1 to 5 arguments: INPUT(default [, min, max, step, \"label\"])",
                span.line,
                span.col,
            ));
        }
        let default_val = eval_const_number(&args[0])?;
        let min = if args.len() >= 2 {
            eval_const_number(&args[1])?
        } else if default_val >= 1.0 && (default_val - default_val.round()).abs() < 1e-9 {
            1.0
        } else {
            -1_000_000.0
        };
        let max = if args.len() >= 3 {
            eval_const_number(&args[2])?
        } else if default_val >= 1.0 && (default_val - default_val.round()).abs() < 1e-9 {
            MAX_FORMULA_PERIOD as f64
        } else {
            1_000_000.0
        };
        if min > max {
            return Err(FormulaError::new(
                format!("INPUT min ({min}) cannot exceed max ({max})"),
                span.line,
                span.col,
            ));
        }
        let mut step = if args.len() >= 4 {
            match &args[3] {
                Expr::Str(_, _) => {
                    if (default_val - default_val.round()).abs() < 1e-9 {
                        1.0
                    } else {
                        0.1
                    }
                }
                other => eval_const_number(other)?,
            }
        } else if (default_val - default_val.round()).abs() < 1e-9 {
            1.0
        } else {
            0.1
        };
        if !step.is_finite() || step <= 0.0 {
            step = 1.0;
        }
        let label = if args.len() == 5 {
            match &args[4] {
                Expr::Str(s, _) => Some(s.clone()),
                other => {
                    return Err(FormulaError::new(
                        "INPUT 5th argument (label) must be a string",
                        other.span().line,
                        other.span().col,
                    ))
                }
            }
        } else if args.len() == 4 {
            if let Expr::Str(s, _) = &args[3] {
                Some(s.clone())
            } else {
                None
            }
        } else {
            None
        };

        let clamped_def = default_val.clamp(min, max);
        Ok(Stmt::Input {
            name,
            default_val: clamped_def,
            min,
            max,
            step,
            label,
            span,
        })
    }

    fn parse_plot_directive(&mut self, is_hist: bool, span: Span) -> Result<Stmt, FormulaError> {
        self.pos += 1; // ident
        let open_span = self.advance().span; // '('
        let args = self.parse_call_args(open_span)?;
        if args.is_empty() {
            return Err(FormulaError::new(
                "PLOT/HIST requires at least 1 expression argument",
                span.line,
                span.col,
            ));
        }
        let expr = match &args[0] {
            Expr::Named { name, value, .. } if name == "SERIES" => (**value).clone(),
            first => first.clone(),
        };
        let mut mods = PlotStyleMods::default();
        if is_hist {
            mods.plot_type = Some(IndicatorPlotType::Histogram);
        }
        for arg in &args[1..] {
            apply_modifier_expr(arg, &mut mods)?;
        }
        // Also allow trailing comma modifiers after `PLOT(...)`
        let trailing = self.parse_trailing_mods()?;
        merge_mods(&mut mods, trailing)?;
        let name = mods.label.clone();
        Ok(Stmt::Output {
            name,
            expr,
            mods,
            span,
        })
    }

    fn parse_draw_marker_directive(
        &mut self,
        is_icon: bool,
        span: Span,
    ) -> Result<Stmt, FormulaError> {
        self.pos += 1; // ident
        let open_span = self.advance().span; // '('
        let args = self.parse_call_args(open_span)?;
        if args.len() < 3 || args.len() > 5 {
            return Err(FormulaError::new(
                "DRAWICON/DRAWTEXT expects 3 to 5 arguments: (cond, price, \"label\" [, color, \"ABOVE\"|\"BELOW\"])",
                span.line,
                span.col,
            ));
        }
        let cond = args[0].clone();
        let price = args[1].clone();
        let mut auto_above: Option<bool> = None;
        let mut auto_color: Option<String> = None;

        let label = match &args[2] {
            Expr::Str(s, _) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    if is_icon {
                        "▲".to_string()
                    } else {
                        "SIG".to_string()
                    }
                } else {
                    trimmed.chars().take(16).collect()
                }
            }
            Expr::Number(n, ..) if is_icon => {
                let code = n.round() as i64;
                match code {
                    1 | 11 | 23 => {
                        auto_above = Some(false);
                        auto_color = Some("#26a69a".to_string());
                        "买".to_string()
                    }
                    2 | 12 | 24 => {
                        auto_above = Some(true);
                        auto_color = Some("#ef5350".to_string());
                        "卖".to_string()
                    }
                    _ => format!("#{code}"),
                }
            }
            other => {
                return Err(FormulaError::new(
                    "DRAWICON/DRAWTEXT 3rd argument must be a label string (or icon number)",
                    other.span().line,
                    other.span().col,
                ));
            }
        };

        let mut color = auto_color;
        let mut explicit_above: Option<bool> = auto_above;
        for arg in &args[3..] {
            if let Some(c) = try_extract_color(arg) {
                color = Some(c);
            } else if let Some(pos_above) = try_extract_marker_position(arg) {
                explicit_above = Some(pos_above);
            } else {
                return Err(FormulaError::new(
                    "Expected color (e.g. COLORGREEN / \"#26a69a\") or position (\"ABOVE\" / \"BELOW\")",
                    arg.span().line,
                    arg.span().col,
                ));
            }
        }

        // Also allow trailing comma color modifier after `DRAWTEXT(...), COLORRED;`
        let trailing = self.parse_trailing_mods()?;
        if let Some(c) = trailing.color {
            color = Some(c);
        }

        let above = explicit_above.unwrap_or_else(|| infer_marker_above(&price, &label));
        if color.is_none() {
            color = Some(if above { "#ef5350" } else { "#26a69a" }.to_string());
        }

        Ok(Stmt::DrawMarker {
            cond,
            price,
            label,
            color,
            above,
            span,
        })
    }

    fn parse_fill_directive(&mut self, span: Span) -> Result<Stmt, FormulaError> {
        self.pos += 1;
        let open_span = self.advance().span;
        let args = self.parse_call_args(open_span)?;
        Ok(Stmt::Fill { args, span })
    }

    fn parse_hline_directive(&mut self, span: Span) -> Result<Stmt, FormulaError> {
        self.pos += 1;
        let open_span = self.advance().span;
        let args = self.parse_call_args(open_span)?;
        if PlotStyleMods::styled_level(&args) {
            return PlotStyleMods::level_output(None, &args, span);
        }
        if args.is_empty() || args.len() > 3 {
            return Err(FormulaError::new(
                "HLINE expects 1 to 3 arguments: HLINE(value [, color, dashed])",
                span.line,
                span.col,
            ));
        }
        let value = eval_const_number(&args[0])?;
        let mut color = "rgba(148, 163, 184, 0.4)".to_string();
        let mut dashed = true;
        for arg in &args[1..] {
            if let Some(c) = try_extract_color(arg) {
                color = c;
            } else if let Expr::Ident(id, _) = arg {
                if id.eq_ignore_ascii_case("SOLID") || id.eq_ignore_ascii_case("FALSE") {
                    dashed = false;
                } else if id.eq_ignore_ascii_case("DASHED")
                    || id.eq_ignore_ascii_case("DOTLINE")
                    || id.eq_ignore_ascii_case("TRUE")
                {
                    dashed = true;
                } else {
                    return Err(FormulaError::new(
                        format!("Unknown HLINE modifier '{id}'"),
                        arg.span().line,
                        arg.span().col,
                    ));
                }
            } else if let Expr::Number(n, ..) = arg {
                dashed = *n != 0.0;
            } else {
                return Err(FormulaError::new(
                    "Invalid HLINE modifier argument",
                    arg.span().line,
                    arg.span().col,
                ));
            }
        }
        Ok(Stmt::HLine {
            value,
            color,
            dashed,
            span,
        })
    }

    fn parse_trailing_mods(&mut self) -> Result<PlotStyleMods, FormulaError> {
        let mut mods = PlotStyleMods::default();
        while matches!(self.peek().kind, TokenKind::Comma) {
            self.pos += 1;
            self.skip_newlines();
            let expr = self.parse_expr()?;
            apply_modifier_expr(&expr, &mut mods)?;
        }
        Ok(mods)
    }

    fn parse_call_args(&mut self, open_span: Span) -> Result<Vec<Expr>, FormulaError> {
        let mut args = Vec::new();
        self.skip_newlines();
        if matches!(self.peek().kind, TokenKind::RParen) {
            self.pos += 1;
            return Ok(args);
        }
        loop {
            self.skip_newlines();
            if matches!(self.peek().kind, TokenKind::Ident(_))
                && self.peek_at(1).kind == TokenKind::ColonEq
            {
                let (name, span) = self.record_ident()?;
                self.advance();
                self.skip_newlines();
                let value = Box::new(self.parse_expr()?);
                args.push(Expr::Named { name, value, span });
            } else {
                args.push(self.parse_expr()?);
            }
            self.skip_newlines();
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
                continue;
            }
            self.expect_rparen(open_span)?;
            break;
        }
        Ok(args)
    }

    fn parse_expr(&mut self) -> Result<Expr, FormulaError> {
        self.nested(Self::parse_choice)
    }

    fn nested(
        &mut self,
        parse: fn(&mut Self) -> Result<Expr, FormulaError>,
    ) -> Result<Expr, FormulaError> {
        if self.depth >= MAX_FORMULA_EXPR_DEPTH {
            let s = self.peek().span;
            return Err(FormulaError::new(
                format!("Expression nesting exceeds maximum depth ({MAX_FORMULA_EXPR_DEPTH})"),
                s.line,
                s.col,
            ));
        }
        self.depth += 1;
        let res = parse(self);
        self.depth -= 1;
        res
    }

    fn parse_or(&mut self) -> Result<Expr, FormulaError> {
        let mut left = self.parse_and()?;
        loop {
            let op = match &self.peek().kind {
                TokenKind::OrOr => BinaryOp::Or,
                TokenKind::Ident(s) if s.eq_ignore_ascii_case("OR") => BinaryOp::Or,
                TokenKind::Ident(s) if s.eq_ignore_ascii_case("ORELSE") => BinaryOp::OrElse,
                _ => break,
            };
            let span = self.advance().span;
            self.skip_newlines();
            let right = self.parse_and()?;
            let op = if self.mode == LanguageMode::PineV6 {
                BinaryOp::OrElse
            } else {
                op
            };
            left = left.binary(op, right, span);
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, FormulaError> {
        let mut left = self.parse_equality()?;
        loop {
            let op = match &self.peek().kind {
                TokenKind::AndAnd => BinaryOp::And,
                TokenKind::Ident(s) if s.eq_ignore_ascii_case("AND") => BinaryOp::And,
                TokenKind::Ident(s) if s.eq_ignore_ascii_case("ANDTHEN") => BinaryOp::AndThen,
                _ => break,
            };
            let span = self.advance().span;
            self.skip_newlines();
            let right = self.parse_equality()?;
            let op = if self.mode == LanguageMode::PineV6 {
                BinaryOp::AndThen
            } else {
                op
            };
            left = left.binary(op, right, span);
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> Result<Expr, FormulaError> {
        let mut left = self.parse_comparison()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Eq | TokenKind::EqEq => BinaryOp::Eq,
                TokenKind::BangEq => BinaryOp::Ne,
                _ => break,
            };
            let span = self.advance().span;
            self.skip_newlines();
            let right = self.parse_comparison()?;
            self.comparison_operand(&left)?;
            self.comparison_operand(&right)?;
            left = left.binary(self.comparison_op(op), right, span);
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> Result<Expr, FormulaError> {
        let mut left = self.parse_additive()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::Le => BinaryOp::Le,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::Ge => BinaryOp::Ge,
                _ => break,
            };
            let span = self.advance().span;
            self.skip_newlines();
            let right = self.parse_additive()?;
            self.comparison_operand(&left)?;
            self.comparison_operand(&right)?;
            left = left.binary(self.comparison_op(op), right, span);
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> Result<Expr, FormulaError> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            let span = self.advance().span;
            self.skip_newlines();
            let right = self.parse_multiplicative()?;
            left = left.binary(op, right, span);
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, FormulaError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Mod,
                _ => break,
            };
            let span = self.advance().span;
            self.skip_newlines();
            let right = self.parse_unary()?;
            left = left.binary(op, right, span);
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, FormulaError> {
        match &self.peek().kind {
            TokenKind::Plus => {
                self.pos += 1;
                self.nested(Self::parse_unary)
            }
            TokenKind::Minus => {
                let span = self.advance().span;
                let expr = self.nested(Self::parse_unary)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(expr),
                    span,
                })
            }
            TokenKind::Bang => {
                let span = self.advance().span;
                let expr = self.nested(Self::parse_unary)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(expr),
                    span,
                })
            }
            TokenKind::Ident(s) if s.eq_ignore_ascii_case("NOT") => {
                let span = self.advance().span;
                let expr = self.nested(Self::parse_unary)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(expr),
                    span,
                })
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Result<Expr, FormulaError> {
        let base = self.parse_primary()?;
        if matches!(self.peek().kind, TokenKind::Caret) {
            let span = self.advance().span;
            self.skip_newlines();
            let exp = self.nested(Self::parse_unary)?;
            Ok(base.binary(BinaryOp::Pow, exp, span))
        } else {
            Ok(base)
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, FormulaError> {
        let mut base = self.parse_atom()?;
        let mut depth = self.depth;
        while matches!(self.peek().kind, TokenKind::Dot | TokenKind::LBracket) {
            let suffix = self.advance();
            let dot = suffix.span;
            depth += 1;
            if depth > MAX_FORMULA_EXPR_DEPTH {
                return Err(FormulaError::new(
                    "Member nesting exceeds maximum depth",
                    dot.line,
                    dot.col,
                ));
            }
            if suffix.kind == TokenKind::LBracket {
                self.skip_newlines();
                let lag = self.parse_expr()?;
                self.skip_newlines();
                if self.peek().kind != TokenKind::RBracket {
                    return Err(FormulaError::new(
                        "Expected ']' after history offset",
                        dot.line,
                        dot.col,
                    ));
                }
                self.advance();
                base = Expr::History {
                    base: Box::new(base),
                    lag: Box::new(lag),
                    span: dot,
                };
                continue;
            }
            let (field, span) = self.record_ident()?;
            if self.peek().kind != TokenKind::LParen {
                base = match self.implicit.preset(&base, &field) {
                    Some(text) => Expr::Str(text, base.span()),
                    None => Expr::Field {
                        base: Box::new(base),
                        field,
                        span,
                    },
                };
                continue;
            }
            let open = self.advance().span;
            let mut args = self.parse_call_args(open)?;
            self.implicit.observe(&base, &field, &args, span)?;
            args.insert(0, base);
            // Leading dots are not valid user identifiers. Keep the receiver
            // first so it is evaluated exactly once before the other operands.
            base = Expr::Call {
                name: format!(".{field}"),
                args,
                span,
            };
        }
        Ok(base)
    }

    fn parse_atom(&mut self) -> Result<Expr, FormulaError> {
        if self.starts_loop_result() {
            return self.parse_loop_result();
        }
        if self.starts_if_result() {
            return self.parse_if_result();
        }
        if self.starts_switch() {
            return self.parse_switch();
        }
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::LBracket => Ok(Expr::Tuple(self.bracket_list(Self::parse_expr)?, tok.span)),
            TokenKind::Number(v, decimal) => {
                self.pos += 1;
                Ok(Expr::Number(v, tok.span, decimal))
            }
            TokenKind::Str(s) => {
                self.pos += 1;
                Ok(Expr::Str(s, tok.span))
            }
            TokenKind::HexColor(c) => {
                self.pos += 1;
                Ok(Expr::Color(c, tok.span))
            }
            TokenKind::Ident(name) => {
                self.pos += 1;
                if matches!(self.peek().kind, TokenKind::LParen) {
                    let open_span = self.advance().span;
                    let args = self.parse_call_args(open_span)?;
                    Ok(Expr::Call {
                        name,
                        args,
                        span: tok.span,
                    })
                } else {
                    Ok(Expr::Ident(name, tok.span))
                }
            }
            TokenKind::LParen => {
                let open_span = self.advance().span;
                self.skip_newlines();
                let expr = self.parse_expr()?;
                self.expect_rparen(open_span)?;
                Ok(expr)
            }
            _ => Err(FormulaError::new(
                "Unexpected token in expression",
                tok.span.line,
                tok.span.col,
            )),
        }
    }
}

fn eval_const_number(expr: &Expr) -> Result<f64, FormulaError> {
    match expr {
        Expr::Number(v, ..) => Ok(*v),
        Expr::Unary {
            op: UnaryOp::Neg,
            expr,
            ..
        } => Ok(-eval_const_number(expr)?),
        Expr::Chain { first, rest } => {
            let mut l = eval_const_number(first)?;
            for (op, right, span) in rest {
                let r = eval_const_number(right)?;
                l = match op {
                    BinaryOp::Add => l + r,
                    BinaryOp::Sub => l - r,
                    BinaryOp::Mul => l * r,
                    BinaryOp::Div => {
                        if r == 0.0 {
                            return Err(FormulaError::new(
                                "Division by zero in constant",
                                span.line,
                                span.col,
                            ));
                        }
                        l / r
                    }
                    BinaryOp::Pow => l.powf(r),
                    _ => {
                        return Err(FormulaError::new(
                            "Expected numeric constant expression",
                            span.line,
                            span.col,
                        ))
                    }
                };
                if !l.is_finite() {
                    return Err(FormulaError::new(
                        "Non-finite constant value",
                        span.line,
                        span.col,
                    ));
                }
            }
            Ok(l)
        }
        other => Err(FormulaError::new(
            "Expected a constant number",
            other.span().line,
            other.span().col,
        )),
    }
}

fn resolve_named_color(raw: &str) -> Option<String> {
    let upper = raw.trim().to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("COLOR") {
        let rest = rest.trim_start_matches('_');
        if let Some(hex) = rest.strip_prefix('#') {
            if (hex.len() == 6 || hex.len() == 3) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(format!("#{}", hex.to_ascii_lowercase()));
            }
        }
        if rest.len() == 6 && rest.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(format!("#{}", rest.to_ascii_lowercase()));
        }
        let hex = match rest {
            "RED" => "#ef5350",
            "GREEN" => "#26a69a",
            "BLUE" => "#38bdf8",
            "YELLOW" => "#facc15",
            "CYAN" => "#22d3ee",
            "MAGENTA" | "LIGREEN" => "#ec4899",
            "WHITE" => "#f8fafc",
            "GRAY" | "GREY" => "#94a3b8",
            "ORANGE" => "#fb923c",
            "PURPLE" => "#a78bfa",
            "PINK" => "#f472b6",
            "GOLD" => "#f59e0b",
            "LIME" => "#4ade80",
            "LIRED" => "#fb7185",
            "LIBLUE" => "#60a5fa",
            _ => return None,
        };
        return Some(hex.to_string());
    }
    None
}

fn try_extract_color(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Color(c, _) => Some(c.to_ascii_lowercase()),
        Expr::Ident(id, _) => resolve_named_color(id),
        Expr::Str(s, _) => {
            let trimmed = s.trim();
            if trimmed.starts_with('#')
                && (trimmed.len() == 4 || trimmed.len() == 7 || trimmed.len() == 9)
                && trimmed[1..].chars().all(|c| c.is_ascii_hexdigit())
            {
                Some(trimmed.to_ascii_lowercase())
            } else if trimmed.starts_with("rgb(") || trimmed.starts_with("rgba(") {
                Some(trimmed.to_string())
            } else {
                resolve_named_color(trimmed)
            }
        }
        Expr::Call { name, args, .. } if name.eq_ignore_ascii_case("COLOR") && args.len() == 1 => {
            try_extract_color(&args[0])
        }
        _ => None,
    }
}

fn try_extract_marker_position(expr: &Expr) -> Option<bool> {
    let raw = match expr {
        Expr::Str(s, _) | Expr::Ident(s, _) => s.trim(),
        _ => return None,
    };
    if raw.eq_ignore_ascii_case("ABOVE")
        || raw.eq_ignore_ascii_case("TOP")
        || raw.eq_ignore_ascii_case("SHORT")
        || raw.eq_ignore_ascii_case("SELL")
        || raw.eq_ignore_ascii_case("DOWN")
    {
        return Some(true);
    }
    if raw.eq_ignore_ascii_case("BELOW")
        || raw.eq_ignore_ascii_case("BOTTOM")
        || raw.eq_ignore_ascii_case("LONG")
        || raw.eq_ignore_ascii_case("BUY")
        || raw.eq_ignore_ascii_case("UP")
    {
        return Some(false);
    }
    None
}

fn infer_marker_above(price: &Expr, label: &str) -> bool {
    if let Expr::Ident(id, _) = price {
        if id.eq_ignore_ascii_case("L") || id.eq_ignore_ascii_case("LOW") {
            return false;
        }
        if id.eq_ignore_ascii_case("H") || id.eq_ignore_ascii_case("HIGH") {
            return true;
        }
    }
    let up = label.to_ascii_uppercase();
    if label.contains('卖')
        || label.contains('空')
        || label.contains('顶')
        || up == "S"
        || up.contains("SELL")
        || up.contains("SHORT")
    {
        return true;
    }
    if label.contains('买')
        || label.contains('多')
        || label.contains('底')
        || up == "B"
        || up.contains("BUY")
        || up.contains("LONG")
    {
        return false;
    }
    false
}

fn hex_to_translucent_rgba(hex: &str, alpha: f32) -> String {
    let h = hex.trim_start_matches('#');
    let parse2 = |s: &str| u8::from_str_radix(s, 16).ok();
    let rgb = if h.len() == 6 {
        parse2(&h[0..2])
            .zip(parse2(&h[2..4]))
            .zip(parse2(&h[4..6]))
            .map(|((r, g), b)| (r, g, b))
    } else if h.len() == 3 {
        let mut it = h.chars();
        let d = |c: char| u8::from_str_radix(&format!("{c}{c}"), 16).ok();
        it.next()
            .and_then(d)
            .zip(it.next().and_then(d))
            .zip(it.next().and_then(d))
            .map(|((r, g), b)| (r, g, b))
    } else {
        None
    };
    match rgb {
        Some((r, g, b)) => format!("rgba({r}, {g}, {b}, {alpha:.2})"),
        None => "rgba(56, 189, 248, 0.08)".to_string(),
    }
}

fn apply_modifier_expr(expr: &Expr, mods: &mut PlotStyleMods) -> Result<(), FormulaError> {
    if let Some(c) = try_extract_color(expr) {
        mods.color = Some(c);
        return Ok(());
    }
    match expr {
        Expr::Str(s, _) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                mods.label = Some(trimmed.chars().take(24).collect());
            }
            Ok(())
        }
        Expr::Ident(id, span) => {
            let upper = id.to_ascii_uppercase();
            match upper.as_str() {
                "LINETHICK1" => mods.line_width = Some(1.0),
                "LINETHICK2" => mods.line_width = Some(1.6),
                "LINETHICK3" => mods.line_width = Some(2.2),
                "LINETHICK4" => mods.line_width = Some(2.8),
                "LINETHICK5" => mods.line_width = Some(3.5),
                "DOTLINE" => mods.line_dash = Some(vec![2.0, 3.0]),
                "DASHED" => mods.line_dash = Some(vec![5.0, 3.0]),
                "COLORSTICK" | "HISTOGRAM" | "STICK" => {
                    mods.plot_type = Some(IndicatorPlotType::Histogram)
                }
                "VOLSTICK" => mods.plot_type = Some(IndicatorPlotType::VolumeBar),
                "CIRCLEDOT" | "CROSSDOT" | "POINTDOT" | "DOT" => {
                    mods.plot_type = Some(IndicatorPlotType::Dot)
                }
                "NODRAW" | "HIDDEN" => mods.plot_type = Some(IndicatorPlotType::Hidden),
                _ => {
                    return Err(FormulaError::new(
                        format!("Unknown style modifier '{id}'"),
                        span.line,
                        span.col,
                    ));
                }
            }
            Ok(())
        }
        Expr::Named { name, value, .. } => mods.series_option(name, value),
        Expr::Call { name, args, span } => {
            if args.len() == 1 && PlotStyleMods::is_series_option(name) {
                return mods.series_option(name, &args[0]);
            }
            if name.eq_ignore_ascii_case("COLORIF") || name.eq_ignore_ascii_case("COLORBY") {
                if mods.color_if.is_some() {
                    return Err(FormulaError::new(
                        "Duplicate COLORIF style",
                        span.line,
                        span.col,
                    ));
                }
                mods.color_if = Some(Box::new(expr.clone()));
                Ok(())
            } else if name.eq_ignore_ascii_case("WIDTH") && args.len() == 1 {
                let w = eval_const_number(&args[0])?;
                mods.line_width = Some((w as f32).clamp(0.5, 6.0));
                Ok(())
            } else if name.eq_ignore_ascii_case("LABEL") && args.len() == 1 {
                if let Expr::Str(s, _) = &args[0] {
                    mods.label = Some(s.trim().chars().take(24).collect());
                    Ok(())
                } else {
                    Err(FormulaError::new(
                        "LABEL(...) expects a string",
                        span.line,
                        span.col,
                    ))
                }
            } else {
                Err(FormulaError::new(
                    format!("Unknown style modifier '{name}(...)'"),
                    span.line,
                    span.col,
                ))
            }
        }
        other => Err(FormulaError::new(
            "Invalid plot style modifier",
            other.span().line,
            other.span().col,
        )),
    }
}

fn merge_mods(base: &mut PlotStyleMods, extra: PlotStyleMods) -> Result<(), FormulaError> {
    for (name, value) in extra.series {
        base.series_option(&name, &value)?;
    }
    if let Some(rule) = extra.color_if {
        if base.color_if.is_some() {
            let span = rule.span();
            return Err(FormulaError::new(
                "Duplicate COLORIF style",
                span.line,
                span.col,
            ));
        }
        base.color_if = Some(rule);
    }
    if extra.color.is_some() {
        base.color = extra.color;
    }
    if extra.line_width.is_some() {
        base.line_width = extra.line_width;
    }
    if extra.line_dash.is_some() {
        base.line_dash = extra.line_dash;
    }
    if extra.plot_type.is_some() {
        base.plot_type = extra.plot_type;
    }
    if extra.label.is_some() {
        base.label = extra.label;
    }
    Ok(())
}

// ============================================================================
// Flat SSA IR & Compiler
// ============================================================================

pub(crate) type Reg = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BarField {
    Open,
    High,
    Low,
    Close,
    Volume,
    Hl2,
    Hlc3,
    Ohlc4,
    Hlcc4,
    BarIndex,
    Time,
    State(BarStatus),
    Property(context::Property),
    Boundary(boundaries::Boundary),
    ObservedTime(boundaries::Boundary),
    Display(DisplayField, Option<i64>),
    Session(sessions::flags::Field),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DisplayField {
    LeftTime,
    RightTime,
    LastTime,
    LastIndex,
}

impl DisplayField {
    fn parse(namespace: &str, field: &str) -> Option<Self> {
        match (namespace, field.to_ascii_uppercase().as_str()) {
            ("CHART", "LEFT_VISIBLE_BAR_TIME") => Some(Self::LeftTime),
            ("CHART", "RIGHT_VISIBLE_BAR_TIME") => Some(Self::RightTime),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BarStatus {
    First,
    Last,
    History,
    Realtime,
    New,
    Confirmed,
    LastConfirmedHistory,
}

impl BarStatus {
    fn parse(name: &str, span: Span) -> Result<Self, FormulaError> {
        Ok(match name.to_ascii_uppercase().as_str() {
            "ISFIRST" => Self::First,
            "ISLAST" => Self::Last,
            "ISHISTORY" => Self::History,
            "ISREALTIME" => Self::Realtime,
            "ISNEW" => Self::New,
            "ISCONFIRMED" => Self::Confirmed,
            "ISLASTCONFIRMEDHISTORY" => Self::LastConfirmedHistory,
            _ => {
                return Err(FormulaError::new(
                    format!("Unknown barstate field '{name}'"),
                    span.line,
                    span.col,
                ))
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MathUnaryOp {
    Float,
    Int,
    PositiveInt,
    Bool,
    NullableBool,
    Abs,
    Sqrt,
    Ln,
    Log10,
    Exp,
    Sign,
    Floor,
    Ceil,
    Round,
    PineOrderKey,
    TickIndex,
    Sin,
    Cos,
    Asin,
    Acos,
    Atan,
    IsNan,
    Valid,
}

/// Compare immediate values bitwise when interning. In particular +0 and -0
/// remain distinct, and NA can be a reflexive key without changing arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Literal(u64);

impl Literal {
    pub(crate) fn number(value: f64) -> Self {
        Self(value.to_bits())
    }

    pub(crate) fn value(self) -> f64 {
        f64::from_bits(self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RaiseReason {
    Message(Reg),
    // Keep the SSA version visible to the optimizer while checking the
    // current extent in one step, on the same clock as the access.
    Index {
        list: lists::ListRef,
        index: Reg,
        kind: lists::IndexKind,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum IrOp {
    Feed(u8),
    EmitEvent {
        site: super::alerts::Site,
        when: Option<Reg>,
        message: Reg,
    },
    Repeat(Repeat),
    // This effect is retained only in the history projection. It has
    // no provider access and never runs on a live tick.
    Discover {
        scope: u16,
        site: u8,
        symbol: Reg,
        period: Reg,
        currency: Option<Reg>,
        minutes: bool,
        when: Option<Reg>,
        line: u32,
        column: u32,
    },
    RequestCheck {
        kind: super::request::Check,
        line: u32,
        column: u32,
        when: Option<Reg>,
        receiver: Reg,
        slot: u8,
        scope: u16,
    },
    Raise {
        when: Option<Reg>,
        reason: RaiseReason,
        line: u32,
        column: u32,
        scope: u16,
    },
    Calendar(boundaries::Query),
    Const(Literal),
    Bar(BarField),
    External(u8),
    Tr,
    Obv,
    Unary {
        op: UnaryOp,
        src: Reg,
    },
    Text {
        op: strings::Op,
        src: Reg,
        arg: Option<Reg>,
    },
    Color(colors::Op),
    MathUnary {
        op: MathUnaryOp,
        src: Reg,
    },
    Binary {
        op: BinaryOp,
        lhs: Reg,
        rhs: Reg,
    },
    Max {
        lhs: Reg,
        rhs: Reg,
    },
    Min {
        lhs: Reg,
        rhs: Reg,
    },
    Nz {
        src: Reg,
        fallback: Reg,
    },
    If {
        cond: Reg,
        then_r: Reg,
        else_r: Reg,
    },
    Select {
        index: Reg,
        slot: u16,
        selected: Reg,
        fallback: Reg,
    },
    Between {
        x: Reg,
        a: Reg,
        b: Reg,
    },
    Clamp {
        x: Reg,
        lo: Reg,
        hi: Reg,
    },
    MarkerVal {
        cond: Reg,
        price: Reg,
    },

    // Stateful streaming operators (each gets its own state slot in runtime)
    // SCAN reads its previous value, computes the body in ordinary SSA,
    // then copies the result back only after committing the entire bar.
    Previous {
        seed: Literal,
        intrabar: bool,
    },
    Scan {
        previous: Reg,
        src: Reg,
    },
    // A VAR read can be used before its final assignment, including by
    // other VARs. The store is a delayed edge, never a same-bar operand.
    Store {
        previous: Reg,
        src: Reg,
    },
    List {
        capacity: usize,
        kind: lists::Kind,
        grow: bool,
        request: Option<u8>,
        scope: u16,
    },
    Field {
        list: lists::ListRef,
        object: Reg,
        offset: u16,
    },
    ListRead {
        list: lists::ListRef,
        index: Option<Reg>,
    },
    ListFind {
        list: lists::ListRef,
        key: Reg,
    },
    ListQuery {
        list: lists::ListRef,
        query: lists::queries::Query,
    },
    MatrixRead {
        list: lists::ListRef,
        query: matrices::Query,
    },
    DrawingRead {
        list: lists::ListRef,
        query: objects::queries::Query,
    },
    ListWrite {
        list: lists::ListRef,
        guard: Option<Reg>,
        change: lists::Change,
        scope: u16,
        // A compiler-generated history/VAR store closes an already visible
        // slot. A user mutation after a request belongs only to the caller.
        deferred: bool,
    },
    Sample {
        when: Reg,
        src: Reg,
    },
    // Link repeated calls to their first operator. Each evaluation has its
    // own args and guard, but only one sample may enter a given bar.
    WindowInput {
        owner: Option<Reg>,
        when: Option<Reg>,
        src: Option<Reg>,
    },
    Hold {
        when: Reg,
        src: Reg,
    },
    History {
        src: Reg,
        index: Reg,
        limit: usize,
    },
    Ref {
        src: Reg,
        lag: usize,
    },
    Diff {
        src: Reg,
        lag: usize,
    },
    Roc {
        src: Reg,
        lag: usize,
    },
    Rolling {
        kind: rolling::Kind,
        src: Reg,
        length: Reg,
        limit: usize,
        biased: Option<Reg>,
        skip_na: bool,
    },
    PineExtreme {
        src: Reg,
        length: Reg,
        limit: usize,
        fixed: bool,
        high: bool,
        offset: bool,
    },
    Ma {
        src: Reg,
        period: usize,
    },
    Sum {
        src: Reg,
        period: usize,
    }, // period == 0 => cumulative
    Ema {
        src: Reg,
        period: usize,
    },
    EmaSma {
        src: Reg,
        period: usize,
    },
    TdxSma {
        src: Reg,
        period: usize,
        weight: Literal,
    },
    Rma {
        src: Reg,
        period: usize,
    },
    Wma {
        src: Reg,
        period: usize,
    },
    Dma {
        src: Reg,
        alpha: Reg,
    },
    Std {
        src: Reg,
        period: usize,
        sample: bool,
    },
    Var {
        src: Reg,
        period: usize,
    },
    Avedev {
        src: Reg,
        period: usize,
    },
    Hhv {
        src: Reg,
        period: usize,
    }, // period == 0 => all-time
    Llv {
        src: Reg,
        period: usize,
    }, // period == 0 => all-time
    HhvBars {
        src: Reg,
        period: usize,
    }, // period == 0 => all-time
    LlvBars {
        src: Reg,
        period: usize,
    }, // period == 0 => all-time
    Slope {
        src: Reg,
        period: usize,
    },
    LinReg {
        src: Reg,
        period: usize,
    },
    CrossUp {
        a: Reg,
        b: Reg,
    },
    CrossDown {
        a: Reg,
        b: Reg,
    },
    Count {
        cond: Reg,
        period: usize,
    }, // period == 0 => cumulative
    Exist {
        cond: Reg,
        period: usize,
    },
    Every {
        cond: Reg,
        period: usize,
    },
    BarsLast {
        cond: Reg,
    },
    BarsSince {
        cond: Reg,
    },
    ValueWhen {
        cond: Reg,
        src: Reg,
        occurrence: usize,
    },
    Atr {
        period: usize,
        when: Option<Reg>,
    },
    Rsi {
        src: Reg,
        period: usize,
        exact_zero: bool,
        consecutive: bool,
    },
}

#[derive(Debug, Clone)]
/// Immutable instruction plan and descriptors. Instantiate a separate runtime per stream.
pub struct CompiledFormula {
    /// The catalog must include branches disabled by an input's default.
    pub(crate) catalog_context: Option<super::runtime::ChartContextUsage>,
    pub(super) feed_requests: Vec<super::feeds::FeedRequest>,
    pub(super) event_data: Option<std::sync::Arc<super::feeds::FeedBook>>,
    /// Declared, named alert conditions.
    pub alert_conditions: Vec<super::alerts::AlertConditionSchema>,
    /// Selected expression semantics.
    pub mode: LanguageMode,
    /// Optional script-level settings.
    pub header: Option<IndicatorHeader>,
    pub(super) discovery: Option<std::sync::Arc<super::request::discovery::Recipe>>,
    pub(super) requests: Vec<super::request::Plan>,
    pub(crate) ops: Vec<IrOp>,
    pub(crate) text_order: Vec<usize>,
    pub(crate) text_plan: Option<strings::Plan>,
    pub(crate) color_palette: Option<std::sync::Arc<colors::Palette>>,
    pub(crate) output_regs: Vec<Reg>,
    /// Schema for the accepted parameters.
    pub params: Vec<IndicatorParamSchema>,
    /// Output descriptors in point order.
    pub outputs: Vec<IndicatorOutputSchema>,
    /// Primary fill between output columns.
    pub band_fill: Option<IndicatorBandFillSchema>,
    /// Further fill layers.
    pub extra_band_fills: Vec<IndicatorBandFillSchema>,
    /// Fixed horizontal reference levels.
    pub reference_lines: Vec<IndicatorReferenceLine>,
    /// Nominal replay estimate in bars.
    pub recommended_warmup: usize,
    /// Per-output structural history requirements.
    pub output_history: Vec<super::OutputHistory>,
    /// Short source identifier. Compare full source or a separate digest for identity.
    pub source_hash: String,
    /// Drawing layout consumed by a scene tracker.
    pub object_plan: ObjectPlan,
}

impl CompiledFormula {
    /// Return the number of instructions retained in this plan.
    pub fn instruction_count(&self) -> usize {
        self.ops.len()
    }

    /// Collect output keys in column order, including auxiliary columns.
    pub fn output_keys(&self) -> Vec<String> {
        self.outputs.iter().map(|o| o.key.clone()).collect()
    }
}

/// Deterministic 32-bit FNV-1a hex hash (8 lowercase hex chars).
pub fn formula_source_hash(source: &str) -> String {
    format!("{:08x}", fnv32(source))
}

// Keep saved plan references stable across option reordering and title edits.
// Leave 0..=u16::MAX available for positional overrides in local studies.
// The compiler rejects duplicate codes within an INPUT. See customSelectCode.
pub(super) const MEMBER_CODE_BASE: u64 = 1 << 16;

pub(super) fn enum_member_code(name: &str) -> u64 {
    MEMBER_CODE_BASE + u64::from(fnv32(name))
}

fn fnv32(source: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in source.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn sanitize_ascii_key(raw: &str, fallback_idx: usize) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '_' || ch == '-') && !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        format!("out_{fallback_idx}")
    } else {
        trimmed.chars().take(24).collect()
    }
}

fn unique_key(base: String, used: &mut HashMap<String, usize>) -> String {
    let count = used.entry(base.clone()).or_insert(0);
    *count += 1;
    if *count == 1 {
        base
    } else {
        format!("{base}_{}", *count)
    }
}

struct Compiler<'a> {
    pine_locations: pine::Locations,
    mode: LanguageMode,
    header: Option<IndicatorHeader>,
    param_overrides: &'a HashMap<String, f64>,
    typed_overrides: Option<&'a HashMap<String, super::ParamValue>>,
    static_texts: Option<usize>,
    patterns: Vec<std::sync::Arc<regex::Regex>>,
    external: &'a [&'a str],
    requests: Vec<requests::Expression>,
    discovered: Option<&'a [Option<Vec<super::request::discovery::Key>>]>,
    discovery_count: usize,
    discovery_masks: Vec<(Reg, std::sync::Arc<super::request::Target>)>,
    request_loops: requests::LoopSites,
    request_bindings: requests::Bindings,
    request_menus: HashMap<Reg, (Reg, Vec<Span>)>,
    history_menus: std::collections::HashSet<(usize, usize)>,
    ops: Vec<IrOp>,
    const_regs: HashMap<Reg, f64>,
    env: HashMap<String, Binding>,
    declarations: HashMap<String, declarations::Rule>,
    functions: HashMap<String, Vec<Rc<Function>>>,
    call_depth: usize,
    global_control: bool,
    result_loops: Vec<blocks::ResultLoop>,
    visible_functions: usize,
    expansions: usize,
    // Active statement branches guard writes to stateful helpers.
    branch_path: Vec<(Reg, bool)>,
    when: Option<Reg>,
    call_scope: Option<conditions::CallScope>,
    final_values: conditions::FinalValues,
    history_limits: conditions::Limits,
    shared_calls: Option<blocks::SharedCalls>,
    lists: lists::Lists,
    records: records::Types,
    enums: enums::Types,
    scalars: scalars::Scalars,
    expr_depth: usize,
    /// Maps canonical uppercase var name -> registered output key (if plotted)
    output_key_by_var: HashMap<String, String>,
    params: Vec<IndicatorParamSchema>,
    outputs: Vec<IndicatorOutputSchema>,
    output_regs: Vec<Reg>,
    used_output_keys: HashMap<String, usize>,
    conditions: Vec<(super::alerts::AlertConditionSchema, Reg)>,
    event_count: usize,
    feed_requests: Vec<super::feeds::FeedRequest>,
    palettes: Vec<paint::Palette>,
    objects: objects::Builder,
    used_param_keys: HashMap<String, usize>,
    band_fill: Option<IndicatorBandFillSchema>,
    extra_band_fills: std::collections::BTreeMap<u8, IndicatorBandFillSchema>,
    reference_lines: Vec<IndicatorReferenceLine>,
}

impl<'a> Compiler<'a> {
    fn new(param_overrides: &'a HashMap<String, f64>, external: &'a [&'a str]) -> Self {
        Self {
            pine_locations: Default::default(),
            mode: LanguageMode::Legacy,
            header: None,
            param_overrides,
            typed_overrides: None,
            static_texts: None,
            patterns: Vec::new(),
            external,
            requests: Vec::new(),
            discovered: None,
            discovery_count: 0,
            discovery_masks: Vec::new(),
            request_loops: requests::LoopSites::default(),
            request_bindings: requests::Bindings::default(),
            request_menus: HashMap::new(),
            history_menus: Default::default(),
            ops: Vec::with_capacity(64),
            const_regs: HashMap::new(),
            env: HashMap::new(),
            declarations: HashMap::new(),
            functions: HashMap::new(),
            call_depth: 0,
            global_control: false,
            result_loops: Vec::new(),
            visible_functions: usize::MAX,
            expansions: 0,
            branch_path: Vec::new(),
            when: None,
            call_scope: None,
            final_values: conditions::FinalValues::default(),
            history_limits: conditions::Limits::default(),
            shared_calls: None,
            lists: lists::Lists::default(),
            records: records::Types::default(),
            enums: Default::default(),
            scalars: scalars::Scalars::default(),
            expr_depth: 0,
            output_key_by_var: HashMap::new(),
            params: Vec::new(),
            outputs: Vec::new(),
            output_regs: Vec::new(),
            used_output_keys: HashMap::new(),
            conditions: Vec::new(),
            event_count: 0,
            feed_requests: Vec::new(),
            palettes: Vec::new(),
            objects: Default::default(),
            used_param_keys: HashMap::new(),
            band_fill: None,
            extra_band_fills: Default::default(),
            reference_lines: Vec::new(),
        }
    }

    fn emit(&mut self, mut op: IrOp, span: Span) -> Result<Reg, FormulaError> {
        self.pine_locations.map_runtime_site(&mut op);
        if (self.shared_calls.is_some() || self.request_loops.open.is_some())
            && (op.sampled_input().is_some() || matches!(op, IrOp::Atr { .. }))
        {
            return self.shared_window(op, span);
        }
        if let Some(when) = self.when {
            if let Some(src) = op.sampled_input() {
                *src = self.push_op(IrOp::Sample { when, src: *src }, span)?;
            }
        }
        self.push_op(op, span)
    }

    fn push_op(&mut self, op: IrOp, span: Span) -> Result<Reg, FormulaError> {
        if self.ops.len() >= MAX_FORMULA_OPS {
            return Err(FormulaError::new(
                format!("Formula complexity exceeds maximum ({MAX_FORMULA_OPS} operations)"),
                span.line,
                span.col,
            ));
        }
        let reg = self.ops.len() as Reg;
        if let IrOp::Const(v) = op {
            self.const_regs.insert(reg, v.value());
        }
        self.scalars.register(op);
        self.ops.push(op);
        Ok(reg)
    }

    fn emit_const(&mut self, v: f64, span: Span) -> Result<Reg, FormulaError> {
        self.emit(IrOp::Const(Literal(v.to_bits())), span)
    }

    fn const_value(&self, reg: Reg) -> Option<f64> {
        self.const_regs
            .get(&reg)
            .copied()
            .filter(|_| self.scalars.qualifier(reg) != Qualifier::Series)
    }

    fn require_period(
        &self,
        reg: Reg,
        min: usize,
        max: usize,
        fn_name: &str,
        span: Span,
    ) -> Result<usize, FormulaError> {
        let Some(v) = self.const_value(reg) else {
            return Err(FormulaError::new(
                format!("{fn_name} period must be a constant number or INPUT parameter"),
                span.line,
                span.col,
            ));
        };
        if !v.is_finite() {
            return Err(FormulaError::new(
                format!("{fn_name} period must be finite"),
                span.line,
                span.col,
            ));
        }
        let rounded = v.round();
        if rounded < min as f64 || rounded > max as f64 {
            return Err(FormulaError::new(
                format!("{fn_name} period must be between {min} and {max} (got {v})"),
                span.line,
                span.col,
            ));
        }
        Ok(rounded as usize)
    }

    fn compile_program(&mut self, stmts: Vec<Stmt>) -> Result<(), FormulaError> {
        let mut state = Vec::new();
        for stmt in stmts {
            self.compile_stmt(stmt, &mut state)?;
        }
        self.materialize_levels(&mut state)?;
        self.close_named_history()?;
        self.finish_state(state)
    }

    fn compile_stmt(
        &mut self,
        stmt: Stmt,
        state: &mut Vec<blocks::StateSlot>,
    ) -> Result<(), FormulaError> {
        match stmt {
            Stmt::Function(def) => self.define_function(def),
            Stmt::Record(decl) => self.declare_record(decl),
            Stmt::Enum(decl) => self.declare_enum(decl),
            Stmt::Mutation(change) => self.mutate(&change),
            Stmt::Persistent(var) => self.global_variable(*var, state),
            Stmt::Typed(decl) => self.declare_scalar(&decl, true),
            Stmt::Control(control) => self.lower_global_control(*control, state),
            Stmt::EnumInput { name, args, span } => self.enum_input(name, &args, span),
            Stmt::TypedInput {
                name,
                kind,
                args,
                span,
            } => self.typed_input(name, &kind, &args, span),
            Stmt::SetField(update) => self.set_field(&update),
            Stmt::Compound(update) => {
                self.objects.rebind(&update.name, update.span)?;
                self.output_key_by_var.remove(&update.name);
                self.apply_compound(&update)
            }
            Stmt::Invoke(Expr::Call { name, args, span })
                if name.eq_ignore_ascii_case("ALERTCONDITION") =>
            {
                self.alert_condition(&args, span)
            }
            Stmt::Invoke(expr) => self.invoke(&expr),
            Stmt::Procedure(expr) => self.call_procedure(&expr),
            Stmt::Object { name, args, span } => self.object_command(&name, &args, span),
            Stmt::SeriesPlot { name, args, span } => match name.as_str() {
                "LABEL_LAYOUT" => self.label_layout(&args, span),
                "PLOTBAR" | "PLOTCANDLE" => self.bar_plot(name == "PLOTCANDLE", &args, span),
                _ => self.marker_plot(&name, &args, span),
            },
            Stmt::Unpack(call) => {
                self.unpack(&call)?;
                for name in call.names.iter().flatten() {
                    self.objects.rebind(name, call.call.span())?;
                    self.output_key_by_var.remove(name);
                }
                Ok(())
            }
            Stmt::Input {
                name,
                default_val,
                min,
                max,
                step,
                label,
                span,
            } => {
                self.objects.rebind(&name, span)?;
                if self.params.len() >= MAX_FORMULA_PARAMS {
                    return Err(FormulaError::new(
                        format!("Too many INPUT parameters (max {MAX_FORMULA_PARAMS})"),
                        span.line,
                        span.col,
                    ));
                }
                let canon = name.to_ascii_uppercase();
                let key = unique_key(
                    inputs::key(&name, self.params.len() + 1),
                    &mut self.used_param_keys,
                );
                let is_int = (default_val - default_val.round()).abs() < 1e-9
                    && (step - step.round()).abs() < 1e-9
                    && (min - min.round()).abs() < 1e-9
                    && (max - max.round()).abs() < 1e-9;

                let effective = self
                    .param_overrides
                    .get(&key)
                    .or_else(|| self.param_overrides.get(&canon))
                    .copied()
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(min, max))
                    .map(|v| if is_int { v.round() } else { v })
                    .unwrap_or(default_val);

                let kind = if is_int { Scalar::Int } else { Scalar::Float };
                let reg = self.typed_constant(effective, kind, span)?;
                self.scalars.qualify(reg, Qualifier::Input);
                self.output_key_by_var.remove(&canon);
                self.assign_binding(canon, Binding::Series(reg), span)?;

                self.params.push(IndicatorParamSchema {
                    input: (self.mode != LanguageMode::Legacy).then(Default::default),
                    key,
                    label: label.unwrap_or_else(|| mode::public_name(&name)),
                    param_type: if is_int {
                        IndicatorParamType::Int
                    } else {
                        IndicatorParamType::Float
                    },
                    default_value: if is_int {
                        serde_json::json!(default_val.round() as i64)
                    } else {
                        serde_json::json!(default_val)
                    },
                    min: Some(min),
                    max: Some(max),
                    step: Some(step),
                    options: None,
                });
                Ok(())
            }
            Stmt::Assign { name, expr } => {
                self.objects.rebind(&name, expr.span())?;
                if let Expr::Call {
                    name: f,
                    args,
                    span,
                } = &expr
                {
                    let kind = f.to_ascii_uppercase();
                    if kind == "HLINE"
                        && !self.functions.contains_key(&kind)
                        && !self.records.contains(&kind)
                    {
                        let output = PlotStyleMods::level_output(Some(name), args, *span)?;
                        return self.compile_stmt(output, state);
                    }
                    if matches!(
                        kind.as_str(),
                        "LINES" | "BOXES" | "LABELS" | "LINEFILLS" | "POLYLINES" | "TABLES"
                    ) && !self.functions.contains_key(&kind)
                    {
                        return self.declare_objects(name, &kind, args, *span);
                    }
                }
                let value = self.transferable(&expr)?;
                self.output_key_by_var.remove(&name.to_ascii_uppercase());
                self.assign_binding(name.to_ascii_uppercase(), value, expr.span())
            }
            Stmt::Output {
                name,
                expr,
                mut mods,
                span,
            } => {
                let mut reg = self.compile_expr(&expr)?;
                if mods.level
                    && (self.scalars.qualifier(reg) > Qualifier::Input
                        || !matches!(
                            self.scalars.get(reg),
                            Scalar::Int | Scalar::Float | Scalar::Missing
                        ))
                {
                    return Err(FormulaError::new(
                        "HLINE price expects a constant or numeric INPUT",
                        span.line,
                        span.col,
                    ));
                }
                let plot_style = self.resolve_series_style(&mut mods)?;
                if let Some(ref var_name) = name {
                    self.objects.rebind(var_name, span)?;
                    self.assign_binding(var_name.to_ascii_uppercase(), Binding::Series(reg), span)?;
                }
                let idx = self.outputs.len();
                if idx >= MAX_FORMULA_OUTPUTS {
                    return Err(FormulaError::new(
                        format!("Too many plotted outputs (max {MAX_FORMULA_OUTPUTS})"),
                        span.line,
                        span.col,
                    ));
                }
                let display_label = mods
                    .label
                    .or_else(|| name.as_deref().map(mode::public_name))
                    .unwrap_or_else(|| format!("OUT{}", idx + 1));
                let raw_key = name
                    .as_deref()
                    .map(|s| mode::public_key(s, idx + 1))
                    .unwrap_or_else(|| format!("out_{}", idx + 1));
                let key = self.output_key(raw_key);
                let plot_type = mods.plot_type.unwrap_or(IndicatorPlotType::Line);
                let color = if let Some(rule) = mods.color_if {
                    let (color, selector) = self.compile_palette(
                        idx,
                        &plot_type,
                        &rule,
                        mods.color.is_some(),
                        mods.paint.is_some(),
                        mods.level,
                    )?;
                    if mods.ink_mask {
                        let zero = self.emit_const(0., span)?;
                        reg = self.emit(
                            IrOp::Binary {
                                op: BinaryOp::Ne,
                                lhs: selector,
                                rhs: zero,
                            },
                            span,
                        )?;
                    }
                    color
                } else {
                    mods.color.unwrap_or_else(|| {
                        DEFAULT_OUTPUT_COLORS[idx % DEFAULT_OUTPUT_COLORS.len()].to_string()
                    })
                };
                let line_width = mods.line_width.unwrap_or(match plot_type {
                    IndicatorPlotType::Histogram | IndicatorPlotType::VolumeBar => 1.0,
                    _ => 1.5,
                });
                if let Some(ref var_name) = name {
                    self.output_key_by_var
                        .insert(var_name.to_ascii_uppercase(), key.clone());
                }
                self.outputs.push(IndicatorOutputSchema {
                    key,
                    label: display_label,
                    plot_type,
                    default_color: color,
                    line_width,
                    line_dash: mods.line_dash,
                    paint: mods.paint,
                    plot_style,
                    color_by: None,
                });
                self.output_regs.push(reg);
                Ok(())
            }
            Stmt::DrawMarker {
                cond,
                price,
                label,
                color,
                above,
                span,
            } => {
                let idx = self.outputs.len();
                if idx >= MAX_FORMULA_OUTPUTS {
                    return Err(FormulaError::new(
                        format!("Too many outputs/markers (max {MAX_FORMULA_OUTPUTS})"),
                        span.line,
                        span.col,
                    ));
                }
                let cond_r = self.compile_expr(&cond)?;
                let price_r = self.compile_expr(&price)?;
                let reg = self.emit(
                    IrOp::MarkerVal {
                        cond: cond_r,
                        price: price_r,
                    },
                    span,
                )?;
                let key = self.output_key(format!("sig_{}", idx + 1));
                self.outputs.push(IndicatorOutputSchema {
                    key,
                    label,
                    plot_type: if above {
                        IndicatorPlotType::MarkerAbove
                    } else {
                        IndicatorPlotType::MarkerBelow
                    },
                    default_color: color
                        .unwrap_or_else(|| if above { "#ef5350" } else { "#26a69a" }.to_string()),
                    line_width: 1.5,
                    line_dash: None,
                    paint: None,
                    plot_style: None,
                    color_by: None,
                });
                self.output_regs.push(reg);
                Ok(())
            }
            Stmt::Fill { args, span } => self.compile_band(&args, span),
            Stmt::HLine {
                value,
                color,
                dashed,
                span,
            } => {
                if self.reference_lines.len() >= MAX_FORMULA_HLINES {
                    return Err(FormulaError::new(
                        format!("Too many HLINE guides (max {MAX_FORMULA_HLINES})"),
                        span.line,
                        span.col,
                    ));
                }
                self.reference_lines.push(IndicatorReferenceLine {
                    value,
                    color,
                    dashed: Some(dashed),
                });
                Ok(())
            }
        }
    }

    fn ensure_output_key_for_var(
        &mut self,
        var_name: &str,
        span: Span,
    ) -> Result<String, FormulaError> {
        let canon = var_name.to_ascii_uppercase();
        if let Some(existing) = self.output_key_by_var.get(&canon) {
            return Ok(existing.clone());
        }
        let Some(&Binding::Series(reg)) = self.env.get(&canon) else {
            return Err(FormulaError::new(
                format!("Undefined variable '{var_name}' in FILL/BAND"),
                span.line,
                span.col,
            ));
        };
        self.numeric(reg, span)?;
        let idx = self.outputs.len();
        if idx >= MAX_FORMULA_OUTPUTS {
            return Err(FormulaError::new(
                format!("Too many outputs (max {MAX_FORMULA_OUTPUTS})"),
                span.line,
                span.col,
            ));
        }
        let key = self.output_key(mode::public_key(var_name, idx + 1));
        self.output_key_by_var.insert(canon, key.clone());
        self.outputs.push(IndicatorOutputSchema {
            key: key.clone(),
            label: mode::public_name(var_name),
            plot_type: IndicatorPlotType::Hidden,
            default_color: "#94a3b8".to_string(),
            line_width: 1.0,
            line_dash: None,
            paint: None,
            plot_style: None,
            color_by: None,
        });
        self.output_regs.push(reg);
        Ok(key)
    }

    fn output_key(&mut self, base: String) -> String {
        if self.mode == LanguageMode::Legacy {
            return unique_key(base, &mut self.used_output_keys);
        }
        // Reserve generated suffixes too. For "a, a, a_2", all three
        // outputs need independently addressable reference keys.
        let mut key = base.clone();
        let mut n = 1;
        while self.used_output_keys.contains_key(&key) {
            n += 1;
            key = format!("{base}_{n}");
        }
        self.used_output_keys.insert(key.clone(), n);
        key
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<Reg, FormulaError> {
        let reg = self.scalar_expr(expr)?;
        self.numeric(reg, expr.span())
    }

    fn binding(&mut self, expr: &Expr) -> Result<Binding, FormulaError> {
        // A chain of individually shallow helper bodies can expand into a
        // much deeper expression than any one parsed statement.
        if self.expr_depth >= MAX_FORMULA_EXPR_DEPTH * 2 {
            let span = expr.span();
            return Err(FormulaError::new(
                "Expanded expression is too deep",
                span.line,
                span.col,
            ));
        }
        self.expr_depth += 1;
        let result = self.binding_inner(expr);
        self.expr_depth -= 1;
        result
    }

    fn compile_node(&mut self, expr: &Expr) -> Result<Reg, FormulaError> {
        match expr {
            Expr::Number(v, span, true) => self.typed_constant(*v, Scalar::Float, *span),
            Expr::Number(v, span, false) => self.emit_const(*v, *span),
            Expr::Str(text, span) => self.string_literal(text, *span),
            Expr::Color(color, span) => self.color_literal(color, *span),
            Expr::Tuple(values, span) => Err(FormulaError::new(
                format!(
                    "Tuple returns {} value(s), expected 1. Use destructuring",
                    values.len()
                ),
                span.line,
                span.col,
            )),
            Expr::History { .. } => unreachable!("binding_inner handles history"),
            Expr::Switch(_) | Expr::Loop(_) | Expr::Choice { .. } => {
                unreachable!("binding_inner handles control flow")
            }
            Expr::Named { span, .. } => Err(FormulaError::new(
                "Named arguments require a user function, method or TYPE constructor",
                span.line,
                span.col,
            )),
            Expr::Ident(name, span) => {
                let canon = name.to_ascii_uppercase();
                if self.objects.is_pool(&canon) {
                    return Err(FormulaError::new(
                        format!("Drawing collection '{name}' is not a number"),
                        span.line,
                        span.col,
                    ));
                }
                // A local declaration may share a name with a built-in.
                // binding_inner has already looked in the active environment.
                let canon = if canon.starts_with("$N") {
                    mode::public_name(&canon).to_ascii_uppercase()
                } else {
                    canon
                };
                match canon.as_str() {
                    "BAR_TIME" | "TIME" => self.emit(IrOp::Bar(BarField::Time), *span),
                    "LAST_BAR_INDEX" => self.emit(
                        IrOp::Bar(BarField::Display(DisplayField::LastIndex, None)),
                        *span,
                    ),
                    "LAST_BAR_TIME" => self.emit(
                        IrOp::Bar(BarField::Display(DisplayField::LastTime, None)),
                        *span,
                    ),
                    "TIMENOW" => self.emit(
                        IrOp::Bar(BarField::ObservedTime(boundaries::Boundary::new(
                            boundaries::Edge::Close,
                            None,
                        ))),
                        *span,
                    ),
                    "TIME_CLOSE" => self.boundary(boundaries::Edge::Close, None, *span),
                    "TIME_TRADINGDAY" => self.boundary(boundaries::Edge::TradingDay, None, *span),
                    key if strings::part(key).is_some() => self.clock_part(key, &[], *span),
                    "O" | "OPEN" => self.emit(IrOp::Bar(BarField::Open), *span),
                    "H" | "HIGH" => self.emit(IrOp::Bar(BarField::High), *span),
                    "L" | "LOW" => self.emit(IrOp::Bar(BarField::Low), *span),
                    "C" | "CLOSE" => self.emit(IrOp::Bar(BarField::Close), *span),
                    "V" | "VOL" | "VOLUME" => self.emit(IrOp::Bar(BarField::Volume), *span),
                    "HL2" => self.emit(IrOp::Bar(BarField::Hl2), *span),
                    "HLC3" | "TYPICAL" | "TYP" => self.emit(IrOp::Bar(BarField::Hlc3), *span),
                    "OHLC4" => self.emit(IrOp::Bar(BarField::Ohlc4), *span),
                    "HLCC4" => self.emit(IrOp::Bar(BarField::Hlcc4), *span),
                    "BARPOS" | "BAR_INDEX" | "BARINDEX" => {
                        self.emit(IrOp::Bar(BarField::BarIndex), *span)
                    }
                    "TR" => self.emit(IrOp::Tr, *span),
                    "OBV" => self.emit(IrOp::Obv, *span),
                    "NA" | "NAN" | "DRAWNULL" => self.emit_const(f64::NAN, *span),
                    "TRUE" => self.typed_constant(1.0, Scalar::Bool, *span),
                    "FALSE" => self.typed_constant(0.0, Scalar::Bool, *span),
                    "PI" => self.emit_const(std::f64::consts::PI, *span),
                    _ => match resolve_named_color(&canon) {
                        Some(color) => self.color_literal(&color, *span),
                        None => Err(FormulaError::new(
                            format!("Undefined variable '{name}'"),
                            span.line,
                            span.col,
                        )),
                    },
                }
            }
            Expr::Unary { op, expr, span } => {
                let src = self.compile_expr(expr)?;
                if *op == UnaryOp::Not {
                    self.test_operand(src, *span)?;
                }
                if let Some(c) = self.const_value(src) {
                    let folded = match op {
                        UnaryOp::Neg => -c,
                        UnaryOp::Not => {
                            if c.is_finite() && c != 0.0 {
                                0.0
                            } else {
                                1.0
                            }
                        }
                    };
                    return self.folded(folded, IrOp::Unary { op: *op, src }, *span);
                }
                self.emit(IrOp::Unary { op: *op, src }, *span)
            }
            Expr::Chain { first, rest } => {
                let mut lhs = self.scalar_expr(first)?;
                for (op, right, span) in rest {
                    let rhs = match op {
                        BinaryOp::AndThen | BinaryOp::OrElse => {
                            self.test_operand(lhs, *span)?;
                            self.chosen(lhs, *op == BinaryOp::AndThen, right, *span)?
                                .scalar(right.span())?
                        }
                        _ => self.scalar_expr(right)?,
                    };
                    if matches!(op, BinaryOp::AndThen | BinaryOp::OrElse) {
                        self.test_operand(rhs, right.span())?;
                    }
                    lhs = self.binary_expr(*op, lhs, rhs, *span)?;
                }
                Ok(lhs)
            }
            Expr::Field { base, field, span } => self.read_field(base, field, *span)?.scalar(*span),
            Expr::Call { name, args, span } => self.compile_call(name, args, *span),
        }
    }

    fn compile_call(&mut self, name: &str, args: &[Expr], span: Span) -> Result<Reg, FormulaError> {
        let upper = name.to_ascii_uppercase();
        // binding_inner has already checked the signature and resolved
        // user calls, constructors and typed collection access.
        match upper.as_str() {
            "SERIES" => {
                let slot = self.external_slot(&args[0])?;
                self.emit(IrOp::External(slot), span)
            }
            key @ ("TIME" | "TIME_CLOSE") => {
                let inputs = boundaries::arguments(args, span)?;
                let edge = if key == "TIME" {
                    boundaries::Edge::Open
                } else {
                    boundaries::Edge::Close
                };
                self.calendar(edge, inputs, span)
            }
            "FOLD" => self.fold(args, span),
            "SCAN" => self.scan(args, span),
            key if strings::part(key).is_some() => self.clock_part(key, args, span),
            "TIMESTAMP" => self.calendar_timestamp(args, span),
            key if self.scalar_type(key).is_some() => {
                self.cast(self.scalar_type(key).unwrap(), &args[0], span)
            }
            key @ ("TOSTRING" | "TONUMBER" | "STRLEN" | "STRTRIM" | "STRUPPER" | "STRLOWER"
            | "STRCONTAINS" | "STRSTARTSWITH" | "STRENDSWITH" | "STRPOS") => {
                self.text_call(key, args, span)
            }
            key @ ("RGB" | "COLORNEW" | "COLORR" | "COLORG" | "COLORB" | "COLORT" | "GRADIENT") => {
                self.color_call(key, args, span)
            }
            // ---- 1-arg math ----
            "ABS" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Abs, s, span)
            }
            "SQRT" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Sqrt, s, span)
            }
            "LN" | "LOG" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Ln, s, span)
            }
            "LOG10" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Log10, s, span)
            }
            "EXP" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Exp, s, span)
            }
            "SIGN" | "SGN" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Sign, s, span)
            }
            "FLOOR" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Floor, s, span)
            }
            "CEIL" | "CEILING" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Ceil, s, span)
            }
            "TICKINDEX" | "ROUND_TO_MINTICK" => {
                let price = self.compile_expr(&args[0])?;
                let tick = if let Some(arg) = args.get(1) {
                    self.compile_expr(arg)?
                } else {
                    self.emit(
                        IrOp::Bar(BarField::Property(context::Property::MinTick)),
                        span,
                    )?
                };
                let zero = self.emit_const(0., span)?;
                let valid = self.emit(
                    IrOp::Binary {
                        op: BinaryOp::Gt,
                        lhs: tick,
                        rhs: zero,
                    },
                    span,
                )?;
                let ratio = self.emit(
                    IrOp::Binary {
                        op: BinaryOp::Ratio,
                        lhs: price,
                        rhs: tick,
                    },
                    span,
                )?;
                let index = self.emit_math_unary(MathUnaryOp::TickIndex, ratio, span)?;
                let result = if upper == "TICKINDEX" {
                    index
                } else {
                    self.emit(
                        IrOp::Binary {
                            op: BinaryOp::Mul,
                            lhs: index,
                            rhs: tick,
                        },
                        span,
                    )?
                };
                let missing = self.emit_const(f64::NAN, span)?;
                self.emit(
                    IrOp::If {
                        cond: valid,
                        then_r: result,
                        else_r: missing,
                    },
                    span,
                )
            }
            "ROUND" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Round, s, span)
            }
            "SIN" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Sin, s, span)
            }
            "COS" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Cos, s, span)
            }
            "ASIN" | "ACOS" => {
                let s = self.compile_expr(&args[0])?;
                let op = if upper == "ASIN" {
                    MathUnaryOp::Asin
                } else {
                    MathUnaryOp::Acos
                };
                self.emit_math_unary(op, s, span)
            }
            "ATAN" => {
                let s = self.compile_expr(&args[0])?;
                self.emit_math_unary(MathUnaryOp::Atan, s, span)
            }
            "ISNAN" | "ISNULL" | "VALID" | "ISFINITE" => {
                let src = match self.binding(&args[0])? {
                    Binding::Record { id, .. } => id,
                    Binding::List(root) | Binding::Matrix(root) => root,
                    Binding::Map(map) => map.keys,
                    value => value.scalar(args[0].span())?,
                };
                let op = if matches!(upper.as_str(), "ISNAN" | "ISNULL") {
                    self.check_missing_argument(src, span)?;
                    MathUnaryOp::IsNan
                } else {
                    MathUnaryOp::Valid
                };
                self.emit_math_unary(op, src, span)
            }

            // ---- Variadic MAX / MIN ----
            "MAX" => {
                let mut acc = self.compile_expr(&args[0])?;
                for arg in &args[1..] {
                    let r = self.compile_expr(arg)?;
                    if let (Some(a), Some(b)) = (self.const_value(acc), self.const_value(r)) {
                        acc = self.folded(
                            finite_extreme(a, b, true),
                            IrOp::Max { lhs: acc, rhs: r },
                            span,
                        )?;
                    } else {
                        acc = self.emit(IrOp::Max { lhs: acc, rhs: r }, span)?;
                    }
                }
                Ok(acc)
            }
            "MIN" => {
                let mut acc = self.compile_expr(&args[0])?;
                for arg in &args[1..] {
                    let r = self.compile_expr(arg)?;
                    if let (Some(a), Some(b)) = (self.const_value(acc), self.const_value(r)) {
                        acc = self.folded(
                            finite_extreme(a, b, false),
                            IrOp::Min { lhs: acc, rhs: r },
                            span,
                        )?;
                    } else {
                        acc = self.emit(IrOp::Min { lhs: acc, rhs: r }, span)?;
                    }
                }
                Ok(acc)
            }
            "POW" => {
                let lhs = self.compile_expr(&args[0])?;
                let rhs = self.compile_expr(&args[1])?;
                self.binary_expr(BinaryOp::Pow, lhs, rhs, span)
            }
            "FLOORMOD" => {
                let lhs = self.compile_expr(&args[0])?;
                let rhs = self.compile_expr(&args[1])?;
                self.binary_expr(BinaryOp::FloorMod, lhs, rhs, span)
            }
            "MOD" => {
                let lhs = self.compile_expr(&args[0])?;
                let rhs = self.compile_expr(&args[1])?;
                if let (Some(a), Some(b)) = (self.const_value(lhs), self.const_value(rhs)) {
                    return self.folded(
                        eval_binary(BinaryOp::Mod, a, b),
                        IrOp::Binary {
                            op: BinaryOp::Mod,
                            lhs,
                            rhs,
                        },
                        span,
                    );
                }
                self.emit(
                    IrOp::Binary {
                        op: BinaryOp::Mod,
                        lhs,
                        rhs,
                    },
                    span,
                )
            }
            "NZ" => {
                let src = self.scalar_expr(&args[0])?;
                self.check_missing_argument(src, span)?;
                let fallback = if args.len() == 2 {
                    self.scalar_expr(&args[1])?
                } else if self.mode == LanguageMode::PineV5 && self.scalars.get(src) == Scalar::Bool
                {
                    self.typed_constant(0., Scalar::Bool, span)?
                } else {
                    self.emit_const(0.0, span)?
                };
                self.compatible_selection(src, fallback, span)?;
                self.emit(IrOp::Nz { src, fallback }, span)
            }
            "IF" | "IFF" | "IFN" => {
                let cond = self.condition(&args[0])?;
                // Evaluating a helper can edit a LIST parameter. IFN reverses
                // selection, while its eager arguments still run left to right.
                let first = self.scalar_expr(&args[1])?;
                let second = self.scalar_expr(&args[2])?;
                self.compatible_selection(first, second, span)?;
                let (then_r, else_r) = if upper == "IFN" {
                    (second, first)
                } else {
                    (first, second)
                };
                let select = IrOp::If {
                    cond,
                    then_r,
                    else_r,
                };
                // Both arms have already been lowered. Preserve the strongest
                // qualifier even when all three operands are known at bind time.
                if let (Some(test), Some(yes), Some(no)) = (
                    self.const_value(cond),
                    self.const_value(then_r),
                    self.const_value(else_r),
                ) {
                    return self.folded(if is_truthy(test) { yes } else { no }, select, span);
                }
                self.emit(select, span)
            }
            "BETWEEN" => {
                let x = self.compile_expr(&args[0])?;
                let a = self.compile_expr(&args[1])?;
                let b = self.compile_expr(&args[2])?;
                self.emit(IrOp::Between { x, a, b }, span)
            }
            "CLAMP" => {
                let x = self.compile_expr(&args[0])?;
                let lo = self.compile_expr(&args[1])?;
                let hi = self.compile_expr(&args[2])?;
                self.emit(IrOp::Clamp { x, lo, hi }, span)
            }

            // ---- Lag & Change ----
            "REF" => unreachable!("binding_inner handles history"),
            "DIFF" | "MOM" => {
                let src = self.compile_expr(&args[0])?;
                let lag = if args.len() == 2 {
                    let n_reg = self.compile_expr(&args[1])?;
                    self.require_period(n_reg, 1, MAX_FORMULA_PERIOD, "DIFF", span)?
                } else {
                    1
                };
                self.emit(IrOp::Diff { src, lag }, span)
            }
            "ROC" => {
                let src = self.compile_expr(&args[0])?;
                let lag = if args.len() == 2 {
                    let n_reg = self.compile_expr(&args[1])?;
                    self.require_period(n_reg, 1, MAX_FORMULA_PERIOD, "ROC", span)?
                } else {
                    1
                };
                self.emit(IrOp::Roc { src, lag }, span)
            }

            // ---- Moving Averages ----
            "MA" | "WMA" | "SUM" | "STD" | "STDP" | "STDEV" | "VAR" | "VARIANCE" | "AVEDEV"
            | "HHV" | "HIGHEST" | "LLV" | "LOWEST" | "HHVBARS" | "HIGHESTBARS" | "LLVBARS"
            | "LOWESTBARS" => self.rolling_call(&upper, args, span),
            "SMA" => {
                if args.len() == 2 {
                    self.rolling_call(&upper, args, span)
                } else if args.len() == 3 {
                    // TDX 3-arg recursive SMA(X, N, M): Y = (M * X + (N - M) * Y') / N
                    let src = self.compile_expr(&args[0])?;
                    let n_reg = self.compile_expr(&args[1])?;
                    let m_reg = self.compile_expr(&args[2])?;
                    let period = self.require_period(n_reg, 1, MAX_FORMULA_PERIOD, "SMA", span)?;
                    let Some(weight) = self.const_value(m_reg) else {
                        return Err(FormulaError::new(
                            "SMA 3rd argument (weight M) must be a constant or INPUT parameter",
                            span.line,
                            span.col,
                        ));
                    };
                    if !weight.is_finite() || weight <= 0.0 || weight > period as f64 {
                        return Err(FormulaError::new(
                            format!(
                                "SMA weight M must satisfy 0 < M <= N (got M={weight}, N={period})"
                            ),
                            span.line,
                            span.col,
                        ));
                    }
                    self.emit(
                        IrOp::TdxSma {
                            src,
                            period,
                            weight: Literal(weight.to_bits()),
                        },
                        span,
                    )
                } else {
                    Err(FormulaError::new(
                        "SMA expects 2 arguments SMA(x, n) or 3 TDX arguments SMA(x, n, m)",
                        span.line,
                        span.col,
                    ))
                }
            }
            "EMA" | "EXPMA" | "EMA_SMA" => {
                let src = self.compile_expr(&args[0])?;
                let n_reg = self.compile_expr(&args[1])?;
                let period = self.require_period(n_reg, 1, MAX_FORMULA_PERIOD, &upper, span)?;
                if upper == "EMA_SMA" {
                    self.emit(IrOp::EmaSma { src, period }, span)
                } else {
                    self.emit(IrOp::Ema { src, period }, span)
                }
            }
            "RMA" | "WWMA" => {
                let src = self.compile_expr(&args[0])?;
                let n_reg = self.compile_expr(&args[1])?;
                let period = self.require_period(n_reg, 1, MAX_FORMULA_PERIOD, "RMA", span)?;
                self.emit(IrOp::Rma { src, period }, span)
            }
            "DMA" => {
                let src = self.compile_expr(&args[0])?;
                let alpha = self.compile_expr(&args[1])?;
                self.emit(IrOp::Dma { src, alpha }, span)
            }

            // ---- Rolling Stats & Extrema ----
            "CUMSUM" | "CUM" => {
                let src = self.compile_expr(&args[0])?;
                self.emit(IrOp::Sum { src, period: 0 }, span)
            }
            "SLOPE" => {
                let src = self.compile_expr(&args[0])?;
                let n_reg = self.compile_expr(&args[1])?;
                let period = self.require_period(n_reg, 2, MAX_FORMULA_PERIOD, "SLOPE", span)?;
                self.emit(IrOp::Slope { src, period }, span)
            }
            "LINREG" | "FORCAST" => {
                let src = self.compile_expr(&args[0])?;
                let n_reg = self.compile_expr(&args[1])?;
                let period = self.require_period(n_reg, 2, MAX_FORMULA_PERIOD, &upper, span)?;
                self.emit(IrOp::LinReg { src, period }, span)
            }

            // ---- Signal & Condition ----
            "CROSS" | "CROSSUP" | "CROSSOVER" => {
                let a = self.compile_expr(&args[0])?;
                let b = self.compile_expr(&args[1])?;
                self.emit(IrOp::CrossUp { a, b }, span)
            }
            "CROSSDOWN" | "CROSSUNDER" => {
                let a = self.compile_expr(&args[0])?;
                let b = self.compile_expr(&args[1])?;
                self.emit(IrOp::CrossDown { a, b }, span)
            }
            "COUNT" => {
                let cond = self.compile_expr(&args[0])?;
                let n_reg = self.compile_expr(&args[1])?;
                let period = self.require_period(n_reg, 0, MAX_FORMULA_PERIOD, "COUNT", span)?;
                self.emit(IrOp::Count { cond, period }, span)
            }
            "EXIST" => {
                let cond = self.compile_expr(&args[0])?;
                let n_reg = self.compile_expr(&args[1])?;
                let period = self.require_period(n_reg, 1, MAX_FORMULA_PERIOD, "EXIST", span)?;
                self.emit(IrOp::Exist { cond, period }, span)
            }
            "EVERY" => {
                let cond = self.compile_expr(&args[0])?;
                let n_reg = self.compile_expr(&args[1])?;
                let period = self.require_period(n_reg, 1, MAX_FORMULA_PERIOD, "EVERY", span)?;
                self.emit(IrOp::Every { cond, period }, span)
            }
            "BARSLAST" => {
                let cond = self.compile_expr(&args[0])?;
                self.emit(IrOp::BarsLast { cond }, span)
            }
            "BARSSINCE" => {
                let cond = self.compile_expr(&args[0])?;
                self.emit(IrOp::BarsSince { cond }, span)
            }
            "VALUEWHEN" | "FIXNAN" => self.event_value(&upper, args, span),

            // ---- Built-in TA Shortcuts ----
            "ATR" => {
                let n_reg = self.compile_expr(&args[0])?;
                let period = self.require_period(n_reg, 1, MAX_FORMULA_PERIOD, "ATR", span)?;
                self.emit(
                    IrOp::Atr {
                        period,
                        when: self.when,
                    },
                    span,
                )
            }
            "RSI" => {
                let (src, n_reg) = if args.len() == 1 {
                    let close = self.emit(IrOp::Bar(BarField::Close), span)?;
                    (close, self.compile_expr(&args[0])?)
                } else if args.len() == 2 {
                    (self.compile_expr(&args[0])?, self.compile_expr(&args[1])?)
                } else {
                    return Err(FormulaError::new(
                        "RSI expects 1 or 2 arguments: RSI(period) or RSI(source, period)",
                        span.line,
                        span.col,
                    ));
                };
                let period = self.require_period(n_reg, 1, MAX_FORMULA_PERIOD, "RSI", span)?;
                self.emit(
                    IrOp::Rsi {
                        src,
                        period,
                        exact_zero: false,
                        consecutive: false,
                    },
                    span,
                )
            }

            _ => Err(FormulaError::new(
                format!("Unknown function '{name}'"),
                span.line,
                span.col,
            )),
        }
    }

    fn emit_math_unary(
        &mut self,
        op: MathUnaryOp,
        src: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let op = if self.mode == LanguageMode::PineV5 && op == MathUnaryOp::Bool {
            MathUnaryOp::NullableBool
        } else {
            op
        };
        if let Some(c) = self.const_value(src) {
            return self.folded(eval_math_unary(op, c), IrOp::MathUnary { op, src }, span);
        }
        self.emit(IrOp::MathUnary { op, src }, span)
    }
}

#[inline]
pub(crate) fn is_truthy(v: f64) -> bool {
    v.is_finite() && v != 0.0
}

// Use the same half-tick rule for numerical prices, bin indices and labels.
// Quotient rounding can put a decimal midpoint one ULP below the half.
fn tick_index(raw: f64) -> f64 {
    if !raw.is_finite() || raw.abs() > scalars::MAX_EXACT_INT {
        return f64::NAN;
    }
    let lo = raw.floor();
    let half = lo + 0.5;
    if raw == lo || half - raw > f64::EPSILON * raw.abs() {
        lo
    } else {
        lo + 1.
    }
}

#[inline]
pub(crate) fn eval_math_unary(op: MathUnaryOp, x: f64) -> f64 {
    match op {
        MathUnaryOp::Float => x,
        MathUnaryOp::NullableBool if !x.is_finite() => f64::NAN,
        MathUnaryOp::Bool | MathUnaryOp::NullableBool => {
            if is_truthy(x) {
                1.0
            } else {
                0.0
            }
        }
        MathUnaryOp::Int => {
            if x.abs() <= scalars::MAX_EXACT_INT {
                x.trunc()
            } else {
                f64::NAN
            }
        }
        MathUnaryOp::PositiveInt => {
            if (1.0..=scalars::MAX_EXACT_INT).contains(&x) && x.fract() == 0.0 {
                x
            } else {
                f64::NAN
            }
        }
        MathUnaryOp::IsNan => {
            if x.is_nan() {
                1.0
            } else {
                0.0
            }
        }
        MathUnaryOp::Valid => {
            if x.is_finite() {
                1.0
            } else {
                0.0
            }
        }
        _ if !x.is_finite() => f64::NAN,
        MathUnaryOp::Abs => x.abs(),
        MathUnaryOp::Sqrt => {
            if x >= 0.0 {
                x.sqrt()
            } else {
                f64::NAN
            }
        }
        MathUnaryOp::Ln => {
            if x > 0.0 {
                x.ln()
            } else {
                f64::NAN
            }
        }
        MathUnaryOp::Log10 => {
            if x > 0.0 {
                x.log10()
            } else {
                f64::NAN
            }
        }
        MathUnaryOp::Exp => {
            let v = x.exp();
            if v.is_finite() {
                v
            } else {
                f64::NAN
            }
        }
        MathUnaryOp::Sign => {
            if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        MathUnaryOp::Floor => x.floor(),
        MathUnaryOp::Ceil => x.ceil(),
        MathUnaryOp::Round => x.round(),
        MathUnaryOp::PineOrderKey => comparisons::order_key(x),
        MathUnaryOp::TickIndex => tick_index(x),
        MathUnaryOp::Sin => x.sin(),
        MathUnaryOp::Cos => x.cos(),
        MathUnaryOp::Asin => x.asin(),
        MathUnaryOp::Acos => x.acos(),
        MathUnaryOp::Atan => x.atan(),
    }
}

#[inline]
pub(super) fn finite_extreme(a: f64, b: f64, high: bool) -> f64 {
    if !a.is_finite() || !b.is_finite() {
        f64::NAN
    } else if high {
        a.max(b)
    } else {
        a.min(b)
    }
}

pub(crate) fn eval_binary(op: BinaryOp, a: f64, b: f64) -> f64 {
    match op {
        BinaryOp::And | BinaryOp::AndThen => {
            if is_truthy(a) && is_truthy(b) {
                1.0
            } else {
                0.0
            }
        }
        BinaryOp::Or | BinaryOp::OrElse => {
            if is_truthy(a) || is_truthy(b) {
                1.0
            } else {
                0.0
            }
        }
        BinaryOp::Compare5(_) if !a.is_finite() || !b.is_finite() => f64::NAN,
        BinaryOp::Compare5(relation) | BinaryOp::Compare9(relation) => relation.evaluate(a, b),
        // Symbol registers are exact dictionary IDs. Missing values
        // satisfy neither comparison. Legacy numeric comparisons keep NA.
        BinaryOp::SymbolEq | BinaryOp::ExactEq => {
            f64::from((a.is_finite() && b.is_finite() && a == b) as u8)
        }
        BinaryOp::SymbolNe => f64::from((a.is_finite() && b.is_finite() && a != b) as u8),
        _ if !a.is_finite() || !b.is_finite() => f64::NAN,
        BinaryOp::Add => a + b,
        BinaryOp::Sub => a - b,
        BinaryOp::Mul => a * b,
        BinaryOp::Div | BinaryOp::Ratio => {
            if b == 0.0 || (op == BinaryOp::Div && b.abs() < 1e-18) {
                f64::NAN
            } else {
                let r = a / b;
                if r.is_finite() {
                    r
                } else {
                    f64::NAN
                }
            }
        }
        // Preserve the legacy truncating % and MOD. A floor remainder
        // follows the divisor's sign without overflowing the quotient.
        BinaryOp::FloorMod => {
            let r = a % b;
            if r == 0.0 {
                0.0
            } else if r.is_sign_negative() != b.is_sign_negative() {
                r + b
            } else {
                r
            }
        }
        BinaryOp::Mod => {
            if b.abs() < 1e-18 {
                f64::NAN
            } else {
                a % b
            }
        }
        BinaryOp::Pow => {
            let r = a.powf(b);
            if r.is_finite() {
                r
            } else {
                f64::NAN
            }
        }
        BinaryOp::Eq => {
            if (a - b).abs() <= 1e-12 {
                1.0
            } else {
                0.0
            }
        }
        BinaryOp::Ne => {
            if (a - b).abs() > 1e-12 {
                1.0
            } else {
                0.0
            }
        }
        BinaryOp::Lt => {
            if a < b {
                1.0
            } else {
                0.0
            }
        }
        BinaryOp::Le => {
            if a <= b {
                1.0
            } else {
                0.0
            }
        }
        BinaryOp::Gt => {
            if a > b {
                1.0
            } else {
                0.0
            }
        }
        BinaryOp::Ge => {
            if a >= b {
                1.0
            } else {
                0.0
            }
        }
    }
}

/// A published helper library can define types and functions. Use the real
/// parser and the same reserved-name, binding and complexity checks.
pub fn validate_library(source: &str) -> Result<(), FormulaError> {
    if libraries::module_dependencies(source)?.is_some() {
        return Ok(());
    }
    validate_library_for_link(source).map(|_| ())
}

/// Return any directives needed after the library's final newline. Existing
/// libraries must link byte-for-byte as before to preserve stored identities.
pub fn validate_library_for_link(source: &str) -> Result<&'static str, FormulaError> {
    let mut parser = Parser::new(tokenize(source)?);
    let stmts = parser.parse_program()?;
    if stmts.is_empty()
        || stmts
            .iter()
            .any(|s| !matches!(s, Stmt::Function(_) | Stmt::Record(_) | Stmt::Enum(_)))
    {
        return Err(FormulaError::new(
            "A library accepts only FN, METHOD, TYPE and ENUM definitions",
            1,
            1,
        ));
    }
    let params = HashMap::new();
    let mut compiler = Compiler::new(&params, &[]);
    compiler.enums.install_barmerge();
    compiler.compile_program(stmts)?;
    Ok(if parser.pine_comparisons {
        "COMPARISONS LEGACY;\n"
    } else {
        ""
    })
}

/// Compile a custom formula source into an immutable flat-IR program (`CompiledFormula`).
pub fn compile_formula(
    source: &str,
    param_overrides: &HashMap<String, f64>,
) -> Result<CompiledFormula, FormulaError> {
    compile_ir(source, param_overrides, true)
}

pub(super) fn compile_ir(
    source: &str,
    param_overrides: &HashMap<String, f64>,
    optimize: bool,
) -> Result<CompiledFormula, FormulaError> {
    compile_bound(source, param_overrides, optimize, &[])
}

pub(super) fn compile_bound(
    source: &str,
    param_overrides: &HashMap<String, f64>,
    optimize: bool,
    external: &[&str],
) -> Result<CompiledFormula, FormulaError> {
    compile_with_usage(source, param_overrides, optimize, external).map(|(program, _)| program)
}

// The editor needs the exact output count before private drawing columns
// are appended, including hidden fill boundaries and palette indices.
#[doc(hidden)]
pub fn compile_with_usage(
    source: &str,
    param_overrides: &HashMap<String, f64>,
    optimize: bool,
    external: &[&str],
) -> Result<(CompiledFormula, super::FormulaCapacity), FormulaError> {
    compile_for_history(
        source,
        param_overrides,
        &HashMap::new(),
        optimize,
        external,
        None,
        Default::default(),
    )
}

pub(super) fn compile_for_history(
    source: &str,
    param_overrides: &HashMap<String, f64>,
    typed_overrides: &HashMap<String, super::ParamValue>,
    optimize: bool,
    external: &[&str],
    discovered: Option<&[Option<Vec<super::request::discovery::Key>>]>,
    history_menus: std::collections::HashSet<(usize, usize)>,
) -> Result<(CompiledFormula, super::FormulaCapacity), FormulaError> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err(FormulaError::new("Formula source cannot be empty", 1, 1));
    }
    let build = |history_menus, locations: &mut pine::Locations| -> Result<_, FormulaError> {
        let tokens = if pine::is_pine(source) {
            pine::lower(source, locations)?
        } else {
            libraries::expand(source)?
        };
        let captures = tokens.iter().any(|token| {
            matches!(&token.kind, TokenKind::Ident(name)
            if name.eq_ignore_ascii_case("REQUEST") || name.eq_ignore_ascii_case("REQUEST_LOWER"))
        });
        let barmerge = tokens.iter().any(|token| {
            matches!(&token.kind, TokenKind::Ident(name)
            if name.eq_ignore_ascii_case("BARMERGE"))
        });
        let (mut parser, header) = mode::preamble(tokens)?;
        let stmts = parser.parse_program()?;

        let mut compiler = Compiler::new(param_overrides, external);
        compiler.pine_locations = locations.clone();
        compiler.typed_overrides = Some(typed_overrides);
        if stmts.iter().any(inputs::uses_text) {
            for token in &parser.tokens {
                if let TokenKind::Str(text) = &token.kind {
                    compiler.scalars.intern_text(text);
                }
            }
            compiler.static_texts = Some(compiler.scalars.text_count());
        }
        compiler.mode = parser.mode;
        compiler.header = header;
        compiler.begin_indicator_clock();
        compiler.discovered = discovered;
        compiler.history_menus = history_menus;
        if barmerge {
            compiler.enums.install_barmerge();
        }
        compiler.request_bindings.enabled = captures;
        compiler.final_values.last_write = parser.last_write;
        parser.implicit.install(&mut compiler)?;
        compiler.compile_program(stmts)?;
        compiler.check_inputs()?;
        compiler.finish_conditions()?;
        compiler.append_palettes()?;
        let ordinary = compiler.outputs.len();
        let object_plan = compiler.finish_objects()?;
        compiler.finish_reference_history()?;
        compiler.plan_loop_records()?;
        compiler.finish_indicator_clock(&object_plan)?;
        Ok((compiler, ordinary, object_plan))
    };
    let compile = |menus| {
        let mut locations = pine::Locations::default();
        build(menus, &mut locations).map_err(|e| locations.diagnostic(mode::diagnostic(e)))
    };
    let (mut compiler, mut ordinary, mut object_plan) = compile(history_menus)?;
    // A write after a menu read is visible to a later iteration or bar.
    // Only such reads need a second lowering into historical selectors.
    let changed = compiler.changed_request_menus();
    if !changed.is_empty() {
        if discovered.is_some() || !compiler.history_menus.is_empty() {
            return Err(FormulaError::new(
                "Unstable request menu dependencies",
                1,
                1,
            ));
        }
        drop(compiler);
        drop(object_plan);
        (compiler, ordinary, object_plan) = compile(changed)?;
        if !compiler.changed_request_menus().is_empty() {
            return Err(FormulaError::new(
                "Cannot resolve a changing request menu on this clock",
                1,
                1,
            ));
        }
    }
    compiler.lift_requests();
    if compiler.outputs.is_empty() && compiler.event_count == 0 {
        return Err(FormulaError::new(
            "Formula must define at least one output (use `NAME : expr;`, `PLOT(...)`, or `DRAWICON(...)`)",
            1,
            1,
        ));
    }

    let mut capacity = super::FormulaCapacity {
        ordinary,
        max_ordinary: MAX_FORMULA_OUTPUTS,
        max_columns: objects::MAX_CHART_COLUMNS,
        max_params: MAX_FORMULA_PARAMS,
        operations: compiler.ops.len(),
        max_operations: MAX_FORMULA_OPS,
        collection_bytes: compiler.lists.cells * size_of::<f64>(),
        max_collection_bytes: lists::max_list_cells() * size_of::<f64>(),
    };
    let discovery = compiler
        .discovery_recipe(source)
        .map_err(|e| compiler.pine_locations.diagnostic(e))?;
    let text_plan = strings::Plan::compile(&compiler, &object_plan);
    let catalog_context = super::runtime::ChartContextUsage::from_ops(&compiler.ops);
    let requests = if compiler.requests.is_empty() {
        if optimize {
            super::optimizer::compact(&mut compiler.ops, &mut compiler.output_regs);
        }
        Vec::new()
    } else {
        let mut chart = compiler.ops.clone();
        super::optimizer::compact(&mut chart, &mut compiler.output_regs);
        let (plans, extra_cells) = compiler
            .request_plans(&chart)
            .map_err(|e| compiler.pine_locations.diagnostic(e))?;
        capacity.collection_bytes += extra_cells * size_of::<f64>();
        compiler.ops = chart;
        plans
    };
    let output_history = super::optimizer::histories(&compiler.ops, &compiler.output_regs);
    let recommended_warmup = output_history
        .iter()
        .map(|h| h.recommended_warmup)
        .max()
        .unwrap_or(0)
        .max(20);
    let text_plan = text_plan.filter(|plan| {
        compiler.static_texts.is_some() && !plan.slots.is_empty()
            || strings::needed(&compiler.ops)
            || strings::receives(&requests)
    });
    let mut compiled = CompiledFormula {
        catalog_context,
        mode: compiler.mode,
        header: compiler.header.clone(),
        discovery,
        requests,
        text_order: compiler.text_order(),
        color_palette: colors::Palette::compile(&compiler),
        feed_requests: compiler.feed_requests,
        event_data: None,
        alert_conditions: compiler
            .conditions
            .into_iter()
            .map(|(cond, _)| cond)
            .collect(),
        text_plan,
        ops: compiler.ops,
        output_regs: compiler.output_regs,
        params: compiler.params,
        outputs: compiler.outputs,
        band_fill: compiler.band_fill,
        extra_band_fills: compiler.extra_band_fills.into_values().collect(),
        reference_lines: compiler.reference_lines,
        recommended_warmup,
        output_history,
        object_plan,
        source_hash: formula_source_hash(source),
    };
    compiled.retain_event_feeds();
    Ok((compiled, capacity))
}
