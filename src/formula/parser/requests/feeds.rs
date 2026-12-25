//! Chart-clock scalar event requests. Resolve field descriptors at compile time.
//! No host code, network access or file access is reachable from the formula.
use super::{error, Compiler, Expr, FormulaError, IrOp, Reg, Span};
use crate::formula::feeds::{FeedKey, FeedKind, FeedRequest, MAX_FEEDS};

type ResultOf<T> = Result<T, FormulaError>;
#[derive(Clone, Copy)]
enum Form {
    Dividends,
    Earnings,
    Splits,
    Financial,
    Economic,
    Seed,
}
use Form::*;
pub(in crate::formula::parser) struct Arguments<'a> {
    form: Form,
    args: Vec<(&'static str, &'a Expr)>,
}
fn member<'a>(e: &'a Expr, ns: &str) -> Option<&'a str> {
    match e {
        Expr::Field { base, field, .. } if matches!(&**base,Expr::Ident(name,_) if name.eq_ignore_ascii_case(ns)) => {
            Some(field)
        }
        _ => None,
    }
}
fn current(e: &Expr) -> bool {
    member(e, "SYMINFO").is_some_and(|s| s.eq_ignore_ascii_case("TICKERID"))
}
impl<'a> Arguments<'a> {
    pub(in crate::formula::parser) fn capture(
        &self,
    ) -> impl DoubleEndedIterator<Item = &'a Expr> + '_ {
        self.args.iter().filter_map(|&(k, e)| {
            if k == "EXPRESSION"
                || (matches!(self.form, Dividends | Earnings | Splits)
                    && k == "FIELD"
                    && matches!(e, Expr::Field { .. }))
                || (k == "CURRENCY" && member(e, "CURRENCY").is_some())
                || (matches!(k, "TICKER" | "SYMBOL") && current(e))
            {
                None
            } else {
                Some(e)
            }
        })
    }
}
fn limits(at: Span, value: String) -> ResultOf<String> {
    if value.trim() != value
        || value.is_empty()
        || value.len() > 256
        || value.chars().any(char::is_control)
    {
        Err(error(
            at,
            "Event field, source and symbol must be nonempty text of at most 256 bytes",
        ))
    } else {
        Ok(value)
    }
}
impl Compiler<'_> {
    pub(in crate::formula::parser) fn feed_arguments<'a>(
        &self,
        method: &str,
        args: &'a [Expr],
        at: Span,
        shadowed: bool,
    ) -> ResultOf<Option<Arguments<'a>>> {
        if shadowed
            || self.env.contains_key("REQUEST")
            || !matches!(
                args.first(),
                Some(Expr::Ident(name,_)) if name.eq_ignore_ascii_case("REQUEST")
            )
        {
            return Ok(None);
        }
        let (form, keys, min): (Form, &'static [&'static str], usize) = match method {
            ".DIVIDENDS" | ".EARNINGS" => (
                if method == ".DIVIDENDS" {
                    Dividends
                } else {
                    Earnings
                },
                &[
                    "TICKER",
                    "FIELD",
                    "GAPS",
                    "LOOKAHEAD",
                    "IGNORE_INVALID_SYMBOL",
                    "CURRENCY",
                ],
                0,
            ),
            ".SPLITS" => (
                Splits,
                &[
                    "TICKER",
                    "FIELD",
                    "GAPS",
                    "LOOKAHEAD",
                    "IGNORE_INVALID_SYMBOL",
                ],
                0,
            ),
            ".FINANCIAL" => (
                Financial,
                &[
                    "SYMBOL",
                    "FINANCIAL_ID",
                    "PERIOD",
                    "GAPS",
                    "IGNORE_INVALID_SYMBOL",
                    "CURRENCY",
                ],
                3,
            ),
            ".ECONOMIC" => (
                Economic,
                &["COUNTRY_CODE", "FIELD", "GAPS", "IGNORE_INVALID_SYMBOL"],
                2,
            ),
            ".SEED" => (
                Seed,
                &["SOURCE", "SYMBOL", "EXPRESSION", "IGNORE_INVALID_SYMBOL"],
                3,
            ),
            _ => return Ok(None),
        };
        let mut used = [false; 6];
        let mut bound = Vec::new();
        let mut named = false;
        for (i, arg) in args[1..].iter().enumerate() {
            let (j, val) = match arg {
                Expr::Named { name, value, span } => {
                    named = true;
                    let j = keys.iter().position(|&k| k == name).ok_or_else(|| {
                        error(*span, &format!("Unknown request{method} argument: {name}"))
                    })?;
                    (j, value.as_ref())
                }
                _ if named || i >= keys.len() => {
                    return Err(error(arg.span(), "Unexpected positional event argument"))
                }
                _ => (i, arg),
            };
            if std::mem::replace(&mut used[j], true) {
                return Err(error(arg.span(), "Repeated event argument"));
            }
            bound.push((keys[j], val));
        }
        if let Some(idx) = used[..min].iter().position(|v| !*v) {
            return Err(error(
                at,
                &format!("Missing request{method} argument {}", keys[idx]),
            ));
        }
        Ok(Some(Arguments { form, args: bound }))
    }

    pub(in crate::formula::parser) fn feed_value(
        &mut self,
        input: Arguments<'_>,
        at: Span,
    ) -> ResultOf<Reg> {
        if self.lists.scope != 0 {
            return Err(error(
                at,
                "Events require the chart clock, outside request.security",
            ));
        }
        let mut symbol = String::new();
        let mut field = match input.form {
            Dividends => "GROSS",
            Earnings => "ACTUAL",
            Splits => "NUMERATOR",
            _ => "",
        }
        .to_owned();
        let mut period = String::new();
        let mut source = String::new();
        let mut currency = None;
        let mut gaps = matches!(input.form, Seed);
        let mut ignore_invalid_symbol = false;
        for (k, e) in input.args {
            let pos = e.span();
            match k {
                "TICKER" | "SYMBOL" if current(e) => {}
                "TICKER" | "SYMBOL" | "COUNTRY_CODE" => {
                    symbol = self.fixed_text(e)?;
                    if !symbol.is_empty() || matches!(input.form, Seed | Economic) {
                        symbol = limits(pos, symbol)?;
                    }
                }
                "FIELD" | "FINANCIAL_ID" => {
                    let ns = match input.form {
                        Dividends => "DIVIDENDS",
                        Earnings => "EARNINGS",
                        Splits => "SPLITS",
                        _ => "",
                    };
                    field = match member(e, ns) {
                        Some(id) => id.to_ascii_uppercase(),
                        None => limits(pos, self.fixed_text(e)?)?,
                    };
                    if !ns.is_empty() {
                        field.make_ascii_uppercase();
                    }
                }
                "SOURCE" => source = limits(pos, self.fixed_text(e)?)?,
                "EXPRESSION" => {
                    field=match e{
                        Expr::Str(v,_)=>limits(pos,v.clone())?,
                        Expr::Ident(id,_)=>match id.to_ascii_uppercase().as_str(){
                            "O"|"OPEN"=>"OPEN","H"|"HIGH"=>"HIGH","L"|"LOW"=>"LOW","C"|"CLOSE"=>"CLOSE","V"|"VOLUME"=>"VOLUME",
                            _=>return Err(error(pos,"request.seed expects a field name or an OHLCV identifier")),
                        }.to_owned(),
                        _=>return Err(error(pos,"Request the seed field first, then apply chart expressions to its result")),
                    };
                }
                "PERIOD" => period = limits(pos, self.fixed_text(e)?)?.to_ascii_uppercase(),
                "CURRENCY" => {
                    let mut code = match member(e, "CURRENCY") {
                        Some(s) => s.to_owned(),
                        None => self.fixed_text(e)?,
                    };
                    code.make_ascii_uppercase();
                    if code != "NONE" && !code.is_empty() {
                        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
                            return Err(error(pos, "Expected a three-letter host currency"));
                        }
                        currency = Some(code);
                    }
                }
                "GAPS" => gaps = self.merge_option(Some(e), "BARMERGE.GAPS")?,
                "LOOKAHEAD" => {
                    if self.merge_option(Some(e), "BARMERGE.LOOKAHEAD")? {
                        return Err(error(pos, "Event data never permits lookahead_on"));
                    }
                }
                "IGNORE_INVALID_SYMBOL" => {
                    ignore_invalid_symbol = self
                        .request_flag(Some(e), "ignore_invalid_symbol", false)?
                        .0
                }
                _ => unreachable!(),
            }
        }
        let kind = match input.form {
            Dividends if matches!(field.as_str(), "GROSS" | "NET") => FeedKind::Dividends,
            Earnings if matches!(field.as_str(), "ACTUAL" | "ESTIMATE" | "STANDARDIZED") => {
                FeedKind::Earnings
            }
            Splits if matches!(field.as_str(), "NUMERATOR" | "DENOMINATOR") => FeedKind::Splits,
            Financial if matches!(period.as_str(), "FY" | "FQ" | "FH" | "TTM") => {
                FeedKind::Financial { period }
            }
            Economic => FeedKind::Economic,
            Seed => FeedKind::Seed { source },
            _ => return Err(error(at, "Unsupported event field or reporting period")),
        };
        let query = FeedRequest {
            key: FeedKey {
                kind,
                symbol,
                field,
                currency,
            },
            gaps,
            ignore_invalid_symbol,
        };
        let slot = match self.feed_requests.iter().position(|v| *v == query) {
            Some(slot) => slot,
            None => {
                let slot = self.feed_requests.len();
                if slot >= MAX_FEEDS {
                    return Err(error(at, "Too many distinct event requests (max 64)"));
                }
                self.feed_requests.push(query);
                slot
            }
        };
        self.emit(IrOp::Feed(slot as u8), at)
    }
}
