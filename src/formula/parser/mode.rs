//! Optional source preamble. Program identity continues to use the complete
//! original source. All new language semantics require an explicit MODE.
use super::{
    Compiler, Expr, FormulaError, Parser, PlotFormat, Reg, Scalar, Span, Token, TokenKind,
    MAX_FORMULA_HISTORY,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

mod names;
pub(super) use names::{namespace_member, private, public_key, public_name, resolve};

// A library-private method may also have been renamed before the case-sensitive pass.
pub(super) fn builtin_member(key: &str) -> String {
    let name = public_name(key);
    let original = name
        .split_once("$M")
        .map(|(_, s)| public_name(s))
        .unwrap_or(name);
    // A Pine method on another receiver may share a built-in name. Only
    // unwrap the generated prefix when falling back to built-in dispatch.
    original
        .strip_prefix("__pine_method_")
        .unwrap_or(&original)
        .to_ascii_uppercase()
}

// A same-named user method can make the lexical pass encode a named argument.
// Decode only the label at a built-in call site. User layouts remain case-sensitive.
pub(super) fn builtin_label(key: &str) -> std::borrow::Cow<'_, str> {
    if key.starts_with("$N") {
        let label = public_name(key);
        label
            .strip_prefix("__pine_arg_")
            .unwrap_or(&label)
            .to_ascii_uppercase()
            .into()
    } else {
        // An argument absent from the user method's signature was never
        // encoded by name resolution, but still carries the Pine prefix.
        key.strip_prefix("__PINE_ARG_").unwrap_or(key).into()
    }
}

pub(super) fn reserved(name: &str) -> bool {
    let key = name.to_ascii_uppercase();
    names::keyword(&key) || names::namespace(&key)
}

pub(super) fn method_name(mode: LanguageMode, receiver: &str, member: &str) -> String {
    if mode == LanguageMode::Legacy {
        format!("{receiver}.{member}")
    } else {
        format!("{}.{}", names::private(receiver), names::private(member))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
/// Name resolution and expression semantics selected for compilation.
pub enum LanguageMode {
    #[default]
    /// Default, case-insensitive formula language.
    Legacy,
    #[serde(rename = "PINE_V5")]
    /// Supported Pine version 5 semantics.
    PineV5,
    #[serde(rename = "PINE_V6")]
    /// Supported Pine version 6 semantics.
    PineV6,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Script-level plotting preferences and resource declarations.
pub struct IndicatorHeader {
    /// Full indicator title.
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional compact display name.
    pub short_title: Option<String>,
    /// Whether the author requests placement on the price panel.
    pub overlay: bool,
    /// Value formatting hint.
    pub format: PlotFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Requested number of displayed decimal places.
    pub precision: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Explicit historical lookback hint in bars.
    pub max_bars_back: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional evaluation interval declaration.
    pub timeframe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Gap behavior requested for the declared interval.
    pub timeframe_gaps: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional dynamic request setting.
    pub dynamic_requests: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Whether exceeding the loop budget should fail evaluation.
    pub strict_loop_budget: Option<bool>,
    /// Total steps for eligible final-bar loops, including the ordinary allowance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_last_bar_steps: Option<usize>,
    /// Declared maximum number of line objects.
    pub max_lines_count: usize,
    /// Declared maximum number of box objects.
    pub max_boxes_count: usize,
    /// Declared maximum number of label objects.
    pub max_labels_count: usize,
    /// Declared maximum number of polyline objects.
    pub max_polylines_count: usize,
}

fn error(at: Span, msg: impl Into<String>) -> FormulaError {
    FormulaError::new(msg, at.line, at.col)
}

fn literal(value: &Expr, key: &str, limit: usize) -> Result<String, FormulaError> {
    if let Expr::Str(text, _) = value {
        let s = text.trim();
        if !s.is_empty() && s.chars().count() <= limit && !s.chars().any(char::is_control) {
            return Ok(s.to_owned());
        }
    }
    Err(error(
        value.span(),
        format!("{key} expects 1..{limit} printable characters in quotes"),
    ))
}
fn flag(value: &Expr, key: &str) -> Result<bool, FormulaError> {
    if let Expr::Ident(raw, _) = value {
        if raw.eq_ignore_ascii_case("true") {
            return Ok(true);
        }
        if raw.eq_ignore_ascii_case("false") {
            return Ok(false);
        }
    }
    Err(error(value.span(), format!("{key} expects TRUE or FALSE")))
}

fn number(value: &Expr, key: &str, min: usize, max: usize) -> Result<usize, FormulaError> {
    super::eval_const_number(value)
        .ok()
        .filter(|n| n.fract() == 0. && (min as f64..=max as f64).contains(n))
        .map(|n| n as usize)
        .ok_or_else(|| {
            error(
                value.span(),
                format!("{key} expects a constant integer in {min}..{max}"),
            )
        })
}

impl IndicatorHeader {
    fn parse(args: &[Expr], span: Span) -> Result<Self, FormulaError> {
        const KEYS: [&str; 5] = ["TITLE", "SHORTTITLE", "OVERLAY", "FORMAT", "PRECISION"];
        let mut out = Self {
            title: String::new(),
            short_title: None,
            overlay: false,
            format: PlotFormat::Inherit,
            precision: None,
            max_bars_back: None,
            timeframe: None,
            timeframe_gaps: None,
            dynamic_requests: None,
            strict_loop_budget: None,
            max_last_bar_steps: None,
            max_lines_count: 50,
            max_boxes_count: 50,
            max_labels_count: 50,
            max_polylines_count: 50,
        };
        let mut named = false;
        let mut seen = HashSet::new();
        for (i, a) in args.iter().enumerate() {
            let (key, v) = match a {
                Expr::Named { name, value, .. } => {
                    named = true;
                    (name.as_str(), value.as_ref())
                }
                _ if named => {
                    return Err(error(
                        a.span(),
                        "Place positional INDICATOR arguments first",
                    ))
                }
                _ => (
                    *KEYS.get(i).ok_or_else(|| {
                        error(a.span(), "Use named INDICATOR options after precision")
                    })?,
                    a,
                ),
            };
            let key = if key == "SHORT_TITLE" {
                "SHORTTITLE"
            } else {
                key
            };
            if !seen.insert(key) {
                return Err(error(a.span(), format!("Duplicate INDICATOR option {key}")));
            }
            match key {
                "TITLE" => out.title = literal(v, key, 128)?,
                "SHORTTITLE" => out.short_title = Some(literal(v, key, 64)?),
                "OVERLAY" => out.overlay = flag(v, key)?,
                "FORMAT" => {
                    let text=match v{
                        Expr::Field{base,field,..} if matches!(&**base,Expr::Ident(n,_) if n.eq_ignore_ascii_case("FORMAT"))=>field,
                        Expr::Ident(n,_)|Expr::Str(n,_)=>n,
                        _=>return Err(error(v.span(),"Expected format.price, format.percent, format.volume or format.inherit")),
                    };
                    out.format = PlotFormat::parse(text, v.span())?;
                }
                "PRECISION" => out.precision = Some(number(v, key, 0, 16)? as u8),
                "TIMEFRAME" => {
                    let Expr::Str(tf, _) = v else {
                        return Err(error(
                            v.span(),
                            "INDICATOR timeframe expects a quoted interval",
                        ));
                    };
                    if !tf.is_empty() && super::timeframes::interval(tf).is_none() {
                        return Err(error(v.span(), "Invalid INDICATOR timeframe"));
                    }
                    out.timeframe = Some(tf.clone());
                }
                "TIMEFRAME_GAPS" => out.timeframe_gaps = Some(flag(v, key)?),
                "DYNAMIC_REQUESTS" => out.dynamic_requests = Some(flag(v, key)?),
                "STRICT_LOOP_BUDGET" => out.strict_loop_budget = Some(flag(v, key)?),
                "MAX_LAST_BAR_STEPS" => {
                    out.max_last_bar_steps = Some(number(
                        v,
                        key,
                        super::DEFAULT_LOOP_STEPS,
                        super::MAX_LAST_BAR_STEPS,
                    )?)
                }
                "MAX_BARS_BACK" => {
                    out.max_bars_back = Some(number(v, key, 1, MAX_FORMULA_HISTORY)?)
                }
                "MAX_LINES_COUNT" => out.max_lines_count = number(v, key, 1, 500)?,
                "MAX_LABELS_COUNT" => out.max_labels_count = number(v, key, 1, 500)?,
                "MAX_BOXES_COUNT" => out.max_boxes_count = number(v, key, 1, 500)?,
                "MAX_POLYLINES_COUNT" => out.max_polylines_count = number(v, key, 1, 100)?,
                _ => {
                    return Err(error(
                        a.span(),
                        format!("Unsupported INDICATOR option '{key}'"),
                    ))
                }
            }
        }
        if out.title.is_empty() {
            return Err(error(span, "INDICATOR requires a quoted title"));
        }
        if out.timeframe_gaps.is_some() && out.timeframe.is_none() {
            return Err(error(span, "INDICATOR timeframe_gaps requires timeframe"));
        }
        Ok(out)
    }
}

pub(super) fn preamble(
    tokens: Vec<Token>,
) -> Result<(Parser, Option<IndicatorHeader>), FormulaError> {
    let mut p = Parser::new(tokens);
    let mut header = None;
    p.skip_separators();
    loop {
        if p.at_word("MODE") && matches!(p.peek_at(1).kind, TokenKind::Ident(_)) {
            let at = p.advance().span;
            if p.mode != LanguageMode::Legacy {
                return Err(error(at, "Duplicate MODE directive"));
            }
            p.mode = if p.at_word("PINE_V6") {
                LanguageMode::PineV6
            } else if p.at_word("PINE_V5") {
                LanguageMode::PineV5
            } else {
                return Err(error(p.peek().span, "MODE expects PINE_V5 or PINE_V6"));
            };
            p.advance();
            p.pine_comparisons = true;
        } else if p.at_word("INDICATOR") && p.peek_at(1).kind == TokenKind::LParen {
            let at = p.advance().span;
            if header.is_some() {
                return Err(error(at, "Duplicate INDICATOR header"));
            }
            let open = p.advance().span;
            let args = p.parse_call_args(open)?;
            header = Some(IndicatorHeader::parse(&args, at)?);
        } else {
            break;
        }
        if !matches!(
            p.peek().kind,
            TokenKind::Semicolon | TokenKind::Newline | TokenKind::Eof
        ) {
            return Err(error(
                p.peek().span,
                "Expected a statement separator after MODE or INDICATOR",
            ));
        }
        p.skip_separators();
    }
    p.tokens.drain(..p.pos);
    p.pos = 0;
    if p.mode != LanguageMode::Legacy {
        names::resolve(&mut p.tokens)?;
    }
    (p.tokens, p.implicit) = super::objects::port::prepare(p.tokens, p.mode);
    if let Some(h) = &header {
        p.implicit.limits = [
            Some(h.max_lines_count),
            Some(h.max_boxes_count),
            Some(h.max_labels_count),
            Some(h.max_polylines_count),
            None,
            None,
        ];
    }
    Ok((p, header))
}

impl Compiler<'_> {
    pub(super) fn check_missing_argument(&self, value: Reg, at: Span) -> Result<(), FormulaError> {
        if self.mode == LanguageMode::PineV6 && self.scalars.get(value) == Scalar::Bool {
            return Err(error(
                at,
                "PINE_V6 BOOL has no missing value. Check the numeric source first",
            ));
        }
        Ok(())
    }
    pub(super) fn test_operand(&self, value: Reg, at: Span) -> Result<Reg, FormulaError> {
        if self.mode == LanguageMode::PineV6 && self.scalars.get(value) != Scalar::Bool {
            return Err(error(
                at,
                "PINE_V6 requires BOOL here. Use x != 0, NOT NA(x) or BOOL(x)",
            ));
        }
        self.numeric(value, at)
    }
    pub(super) fn condition(&mut self, expr: &Expr) -> Result<Reg, FormulaError> {
        let r = self.scalar_expr(expr)?;
        self.test_operand(r, expr.span())
    }
}

// Keep compiler symbols out of user-facing errors, including signatures
// and field diagnostics assembled by a nested function call.
pub(super) fn diagnostic(mut error: FormulaError) -> FormulaError {
    if !error.message.contains("$N") {
        return error;
    }
    let mut rest = error.message.as_str();
    let mut clean = String::with_capacity(rest.len());
    while let Some(pos) = rest.find("$N") {
        clean.push_str(&rest[..pos]);
        let len = rest[pos + 2..]
            .bytes()
            .take_while(u8::is_ascii_hexdigit)
            .count();
        let symbol = &rest[pos..pos + 2 + len];
        if len != 0 && len % 2 == 0 {
            clean.push_str(&public_name(symbol));
        } else {
            clean.push_str(symbol);
        }
        rest = &rest[pos + 2 + len..];
    }
    clean.push_str(rest);
    error.message = clean;
    error
}
