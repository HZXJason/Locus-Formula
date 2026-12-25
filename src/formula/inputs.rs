//! Canonical values for typed formula inputs. Only the schema chooses the
//! type. A saved v2 reference carries an explicit tag for each supplied
//! value, so a source edit cannot reinterpret an old signal silently.
use super::FormulaError;
use crate::series::{IndicatorParamSchema as Schema, IndicatorParamType as Type};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashSet, fmt::Write};

/// Maximum UTF-8 bytes per text input.
pub const MAX_TEXT: usize = 4096;
/// Maximum encoded input key length in bytes before hexadecimal expansion.
pub const MAX_KEY: usize = 128;
/// Maximum serialized reference length in bytes.
pub const MAX_REFERENCE: usize = 65536;
const MAX_INTEGER: f64 = 9_007_199_254_740_991.;

/// Named, typed parameter values for one instance.
pub type TypedParams = Vec<(String, ParamValue)>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// Optional presentation and joint-window constraints for a parameter.
pub struct InputOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Host grouping label.
    pub group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Controls sharing this identifier may appear on the same row.
    pub inline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Help text supplied by the author.
    pub tooltip: Option<String>,
    /// Whether the author asks the host to confirm this setting.
    pub confirm: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional enabled state of the control.
    pub active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Coupling to a second integer parameter, when present.
    pub window: Option<InputWindow>,
}

/// Two integer inputs contribute to the same bounded rolling window.
/// The catalog's plain max is the safe endpoint with other inputs at default.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputWindow {
    /// Key of the second parameter.
    pub other: String,
    /// Multiplier applied to this value.
    pub weight: usize,
    /// Multiplier applied to the paired value.
    pub other_weight: usize,
    /// Upper bound on the combined lookback.
    pub limit: usize,
    /// Individual maximum before applying the joint constraint.
    pub max: usize,
}

#[derive(Debug, Clone, PartialEq)]
/// Normalized input value. The declared type determines its interpretation.
pub enum ParamValue {
    /// Exactly representable integer.
    Int(i64),
    /// Finite numeric scalar.
    Float(f64),
    /// Logical switch.
    Bool(bool),
    /// Canonical RGB or RGBA color.
    Color(String),
    /// Single-line text value.
    Text(String),
    /// Multiline text value.
    TextArea(String),
    /// Source selector from the declared options.
    Source(String),
    /// Enumeration member name.
    Member(String),
    /// Symbol selector resolved by the host.
    Symbol(String),
    /// Interval expression.
    Timeframe(String),
    /// Session expression.
    Session(String),
    /// UTC epoch milliseconds.
    Time(i64),
    /// Unscaled numeric price.
    Price(f64),
}
impl ParamValue {
    /// Convert to the JSON scalar accepted by the corresponding input.
    pub fn value(&self) -> Value {
        use ParamValue::*;
        match self {
            Int(v) | Time(v) => json!(v),
            Float(v) | Price(v) => json!(v),
            Bool(v) => json!(v),
            Color(v) | Text(v) | TextArea(v) | Source(v) | Member(v) | Symbol(v) | Timeframe(v)
            | Session(v) => json!(v),
        }
    }
    fn tag(&self) -> char {
        use ParamValue::*;
        match self {
            Int(_) => 'i',
            Float(_) => 'f',
            Bool(_) => 'b',
            Color(_) => 'c',
            Text(_) => 's',
            TextArea(_) => 'a',
            Source(_) => 'r',
            Member(_) => 'e',
            Symbol(_) => 'y',
            Timeframe(_) => 't',
            Session(_) => 'h',
            Time(_) => 'u',
            Price(_) => 'p',
        }
    }
    pub(super) fn number(&self) -> Option<f64> {
        match self {
            Self::Int(n) | Self::Time(n) => Some(*n as f64),
            Self::Float(n) | Self::Price(n) => Some(*n),
            Self::Member(name) => Some(super::parser::enum_member_code(name) as f64),
            _ => None,
        }
    }
    fn write(&self, out: &mut String) {
        out.push(self.tag());
        use ParamValue::*;
        match self {
            Int(v) | Time(v) => write!(out, "{:016x}", (*v as f64).to_bits()).unwrap(),
            Float(v) | Price(v) => write!(out, "{:016x}", v.to_bits()).unwrap(),
            Bool(v) => out.push(if *v { '1' } else { '0' }),
            Color(v) | Text(v) | TextArea(v) | Source(v) | Member(v) | Symbol(v) | Timeframe(v)
            | Session(v) => hex(out, v),
        }
    }
}

fn hex(out: &mut String, value: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in value.bytes() {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 15)] as char);
    }
}
// Preserve every byte of keys and text through lowercase-only consumers.
// Sorting raw UTF-8 bytes is equivalent to sorting the hexadecimal keys.
/// Build a deterministic, typed instance key with parameters sorted by key.
pub fn spec_hash(id: &str, hash: &str, values: &[(String, ParamValue)]) -> String {
    let mut out = super::custom_spec_hash(id, hash, &[]);
    out.push_str("~v2");
    let mut entries: Vec<_> = values.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (key, value) in entries {
        out.push('~');
        hex(&mut out, key);
        out.push('=');
        value.write(&mut out);
    }
    out
}
// All colors use straight alpha, exactly one byte per channel. Opaque alpha
// has the same canonical form whether supplied explicitly or implicitly.
/// Normalize supported hex, RGB or RGBA text. Return `None` for invalid colors.
pub fn color(text: &str) -> Option<String> {
    let lower = text.trim().to_ascii_lowercase();
    let mut out = if let Some(s) = lower.strip_prefix('#') {
        if !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        match s.len() {
            3 | 4 => s.chars().flat_map(|c| [c, c]).collect(),
            6 | 8 => s.to_string(),
            _ => return None,
        }
    } else {
        let opacity = lower.starts_with("rgba(");
        let body = lower
            .strip_prefix(if opacity { "rgba(" } else { "rgb(" })?
            .strip_suffix(')')?;
        let mut parts = body.split(',').map(str::trim);
        let mut s = String::new();
        for _ in 0..3 {
            let part = parts.next()?;
            if !part.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            write!(&mut s, "{:02x}", part.parse::<u8>().ok()?).ok()?;
        }
        if opacity {
            let a = parts.next()?;
            if !a.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                return None;
            }
            let a = a.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v))?;
            write!(&mut s, "{:02x}", (a * 255.).round() as u8).ok()?;
        }
        if parts.next().is_some() {
            return None;
        }
        s
    };
    if out.len() == 8 && out.ends_with("ff") {
        out.truncate(6);
    }
    Some(format!("#{out}"))
}

pub(super) fn normalize(p: &Schema, raw: Option<&Value>) -> Result<ParamValue, FormulaError> {
    let error = |msg: &str| FormulaError::new(format!("INPUT '{}': {msg}", p.key), 1, 1);
    let raw = raw.unwrap_or(&p.default_value);
    let tag = raw.get("$locus").and_then(Value::as_str);
    let raw = if tag.is_some() {
        raw.get("value").ok_or_else(|| error("missing value"))?
    } else {
        raw
    };
    let result = match p.param_type {
        Type::Int | Type::Float | Type::Time | Type::Price => {
            let n = raw
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| error("expected a finite number"))?;
            let n = n.clamp(
                p.min.unwrap_or(f64::NEG_INFINITY),
                p.max.unwrap_or(f64::INFINITY),
            );
            let n = if n == 0. { 0. } else { n };
            let int = matches!(p.param_type, Type::Int | Type::Time);
            if int && (n.abs() > MAX_INTEGER || n.fract() != 0.) {
                return Err(error("expected an exact integer"));
            }
            if p.options
                .as_ref()
                .is_some_and(|opts| !opts.iter().any(|o| o.value.parse::<f64>().ok() == Some(n)))
            {
                return Err(error("not in options"));
            }
            match p.param_type {
                Type::Int => ParamValue::Int(n as i64),
                Type::Time => ParamValue::Time(n as i64),
                Type::Price => ParamValue::Price(n),
                _ => ParamValue::Float(n),
            }
        }
        Type::Bool => ParamValue::Bool(
            raw.as_bool()
                .ok_or_else(|| error("expected TRUE or FALSE"))?,
        ),
        Type::Select => {
            let opts = p.options.as_deref().unwrap_or_default();
            let choice = if let Some(i) = raw.as_f64().filter(|n| n.fract() == 0. && *n >= 0.) {
                if i < super::parser::MEMBER_CODE_BASE as f64 {
                    opts.get(i as usize)
                } else {
                    opts.iter()
                        .find(|o| super::parser::enum_member_code(&o.value) as f64 == i)
                }
            } else {
                opts.iter().find(|o| Some(o.value.as_str()) == raw.as_str())
            };
            ParamValue::Member(
                choice
                    .ok_or_else(|| error("unknown ENUM member, choose an available member"))?
                    .value
                    .clone(),
            )
        }
        _ => {
            let s = raw.as_str().ok_or_else(|| error("expected text"))?;
            if s.len() > MAX_TEXT {
                return Err(error("text exceeds 4096 UTF-8 bytes"));
            }
            let trim = matches!(p.param_type, Type::Symbol | Type::Timeframe | Type::Session);
            let s = if trim { s.trim() } else { s };
            if p.options.as_ref().is_some_and(|opts| {
                !opts.iter().any(|o| {
                    if trim {
                        o.value.trim() == s
                    } else {
                        o.value == s
                    }
                })
            }) {
                return Err(error("not in options"));
            }
            match p.param_type {
                Type::String => ParamValue::Text(s.to_owned()),
                Type::Textarea => ParamValue::TextArea(s.to_owned()),
                Type::Color => ParamValue::Color(
                    color(s).ok_or_else(|| error("expected a valid RGB or RGBA color"))?,
                ),
                Type::Symbol => ParamValue::Symbol(s.to_owned()),
                Type::Timeframe => ParamValue::Timeframe(s.to_owned()),
                Type::Session => ParamValue::Session(s.to_owned()),
                Type::Source if !s.trim().is_empty() => {
                    ParamValue::Source(s.trim().to_ascii_lowercase())
                }
                _ => return Err(error("unknown price source")),
            }
        }
    };
    if tag.is_some_and(|t| t != result.tag().to_string()) {
        return Err(error(
            "saved input type changed. Supply a value of the declared type",
        ));
    }
    Ok(result)
}

pub(super) fn validate_size(values: &TypedParams) -> Result<(), FormulaError> {
    // Reserve bytes for the longest valid custom ID and source hash.
    let mut size = 107;
    let mut keys = HashSet::new();
    for (key, value) in values {
        if key.is_empty() || key.len() > MAX_KEY || !keys.insert(key) {
            return Err(FormulaError::new(
                "Duplicate or oversized input key (max 128 UTF-8 bytes)",
                1,
                1,
            ));
        }
        size += key.len() * 2
            + 3
            + match value {
                ParamValue::Bool(_) => 1,
                ParamValue::Float(_)
                | ParamValue::Int(_)
                | ParamValue::Time(_)
                | ParamValue::Price(_) => 16,
                _ => value.value().as_str().unwrap().len() * 2,
            };
        if size > MAX_REFERENCE {
            return Err(FormulaError::new(
                "Typed indicator reference exceeds 64 KiB",
                1,
                1,
            ));
        }
    }
    Ok(())
}
