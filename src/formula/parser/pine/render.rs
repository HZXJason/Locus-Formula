use super::super::BinaryOp;
use super::{error, Result, Token, K, MAX_FORMULA_SOURCE_BYTES};

pub(super) fn format(tokens: &[Token]) -> Result<String> {
    let mut text = String::new();
    let mut prev: Option<&K> = None;
    for t in tokens {
        let k = &t.kind;
        if *k == K::Eof {
            break;
        }
        if !text.is_empty()
            && !text.ends_with('\n')
            && !matches!(prev, Some(&K::LParen | &K::LBracket | &K::Dot))
            && !matches!(
                k,
                K::RParen | K::RBracket | K::Comma | K::Semicolon | K::Dot | K::LBracket
            )
            && !(matches!(k, K::LParen) && matches!(prev, Some(&K::Ident(_))))
        {
            text.push(' ');
        }
        match k {
            K::Ident(s) | K::HexColor(s) => text.push_str(s),
            K::Number(x, true) => text.push_str(&format!("{x:?}")),
            K::Number(x, false) => text.push_str(&x.to_string()),
            K::Str(s) => {
                text.push('"');
                for c in s.chars() {
                    match c {
                        '\n' => text.push_str("\\n"),
                        '\t' => text.push_str("\\t"),
                        '\\' | '"' => {
                            text.push('\\');
                            text.push(c)
                        }
                        _ => text.push(c),
                    }
                }
                text.push('"')
            }
            _ => text.push_str(match k {
                K::Plus => "+",
                K::Minus => "-",
                K::Star => "*",
                K::Slash => "/",
                K::Percent => "%",
                K::LParen => "(",
                K::RParen => ")",
                K::LBracket => "[",
                K::RBracket => "]",
                K::Dot => ".",
                K::Comma => ",",
                K::Semicolon => ";\n",
                K::Colon => ":",
                K::ColonEq => ":=",
                K::Question => "?",
                K::Eq => "=",
                K::EqEq => "==",
                K::BangEq => "!=",
                K::Gt => ">",
                K::Ge => ">=",
                K::Le => "<=",
                K::Lt => "<",
                K::Compound(BinaryOp::Add) => "+=",
                K::Compound(BinaryOp::Sub) => "-=",
                K::Compound(BinaryOp::Mul) => "*=",
                K::Compound(BinaryOp::Div) => "/=",
                K::Compound(BinaryOp::FloorMod) => "%=",
                _ => return Err(error(t.span, "Cannot display this Pine token")),
            }),
        }
        if text.len() > MAX_FORMULA_SOURCE_BYTES {
            return Err(error(t.span, "Translated text is too large to export"));
        }
        prev = Some(k)
    }
    Ok(text)
}
