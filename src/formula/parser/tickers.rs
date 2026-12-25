//! Exchange and instrument text work in ordinary series, and in the
//! finite dependency projection used before opening a market feed.
use super::{
    context::Property, strings::Op, BarField, Compiler, Expr, FormulaError, IrOp, Reg, Scalar, Span,
};
use crate::formula::request::{Candles, Modifiers, PriceAdjustment, TradingHours};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SymbolOp {
    Prefix,
    Ticker,
    Standard,
    New,
    Modify,
    Adjust,
    Inherit,
    HeikinAshi,
    LineBreak,
    Renko,
    Kagi,
    PointFigure,
    BoxCount,
    SizeStyle,
    PriceSource,
    RenkoWicks,
}

impl SymbolOp {
    pub(super) fn sized(self, input: &str, size: f64) -> Option<String> {
        if !(size.is_finite() && size > 0.) {
            return None;
        }
        if self == Self::BoxCount {
            let (_, mut profile) = Modifiers::split(input);
            let Candles::PointFigure { reversal, .. } = profile.candles.as_mut()? else {
                return None;
            };
            *reversal = Candles::box_count(size)?;
            return Some(profile.apply(input));
        }
        Some(
            Modifiers {
                candles: Some(match self {
                    Self::PointFigure => Candles::PointFigure {
                        size: super::Literal::number(size),
                        atr: false,
                        hl: false,
                        reversal: 1,
                    },
                    Self::Renko => Candles::Renko {
                        size: super::Literal::number(size),
                        atr: false,
                        wicks: false,
                        ohlc: false,
                    },
                    Self::Kagi => Candles::Kagi {
                        size: super::Literal::number(size),
                        atr: false,
                    },
                    _ => return None,
                }),
                ..Default::default()
            }
            .apply(input),
        )
    }

    pub(super) fn eval(self, input: &str, second: Option<&str>) -> Option<String> {
        use SymbolOp::*;
        if matches!(self, SizeStyle | PriceSource | RenkoWicks) {
            let (_, mut profile) = Modifiers::split(input);
            let text = second?;
            let candles = profile.candles.as_mut()?;
            if self == SizeStyle {
                let (Candles::Renko { size, atr, .. }
                | Candles::Kagi { size, atr }
                | Candles::PointFigure { size, atr, .. }) = candles
                else {
                    return None;
                };
                if text.eq_ignore_ascii_case("ATR") && Candles::valid_atr_period(size.value()) {
                    *atr = true;
                } else if text.eq_ignore_ascii_case("Traditional") {
                    *atr = false;
                } else {
                    return None;
                }
            } else {
                if let Candles::PointFigure { hl, .. } = candles {
                    if self != PriceSource {
                        return None;
                    }
                    if text.eq_ignore_ascii_case("hl") {
                        *hl = true;
                    } else if text.eq_ignore_ascii_case("close") {
                        *hl = false;
                    } else {
                        return None;
                    }
                    return Some(profile.apply(input));
                }
                let Candles::Renko { wicks, ohlc, .. } = candles else {
                    return None;
                };
                if self == RenkoWicks {
                    *wicks = text.parse().ok()?;
                } else if text.eq_ignore_ascii_case("ohlc") {
                    *ohlc = true;
                } else if text.eq_ignore_ascii_case("close") {
                    *ohlc = false;
                } else {
                    return None;
                }
            }
            return Some(profile.apply(input));
        }
        if self == New {
            let code = second?;
            if input.contains(':') || code.is_empty() || code.contains(':') {
                return None;
            }
            return Some(if input.is_empty() {
                code.to_owned()
            } else {
                format!("{input}:{code}")
            });
        }
        if self == Modify {
            return Some(
                Modifiers {
                    hours: Some(TradingHours::parse(second?)?),
                    ..Default::default()
                }
                .apply(input),
            );
        }
        if self == Adjust {
            return Some(
                Modifiers {
                    adjustment: Some(PriceAdjustment::parse(second?)?),
                    ..Default::default()
                }
                .apply(input),
            );
        }
        if matches!(self, HeikinAshi | LineBreak) {
            let kind = if self == HeikinAshi {
                Candles::HeikinAshi
            } else {
                Candles::line_break(second?)?
            };
            return Some(
                Modifiers {
                    candles: Some(kind),
                    ..Default::default()
                }
                .apply(input),
            );
        }
        let (input, profile) = Modifiers::split(input);
        if self == Inherit {
            return Some(profile.apply(second?));
        }
        // Locus also accepts explicit MARKET:EXCHANGE:CODE identifiers.
        // Keep the market in standard IDs to avoid changing the feed when
        // evaluating a nested request from a different market.
        let (prefix, ticker) = match input.rsplit_once(':') {
            Some((venue, code)) => (venue.rsplit(':').next()?, code),
            None => ("", input),
        };
        Some(
            match self {
                Prefix => prefix,
                Ticker => ticker,
                Standard => input,
                New | Modify | Adjust | Inherit | HeikinAshi | LineBreak | Renko | Kagi
                | PriceSource | SizeStyle | RenkoWicks | PointFigure | BoxCount => unreachable!(),
            }
            .to_owned(),
        )
    }
}

fn error(span: Span, message: &str) -> FormulaError {
    FormulaError::new(message, span.line, span.col)
}

pub(super) struct Call<'a> {
    op: SymbolOp,
    pub(super) first: &'a Expr,
    pub(super) second: Option<&'a Expr>,
    pub(super) session: Option<&'a Expr>,
    pub(super) adjustment: Option<&'a Expr>,
    pub(super) brick: [Option<&'a Expr>; 3],
}

pub(super) fn adjustment(field: &str, at: Span) -> Result<&'static str, FormulaError> {
    PriceAdjustment::parse(field)
        .map(PriceAdjustment::name)
        .ok_or_else(|| {
            error(
                at,
                "Expected adjustment.none, adjustment.splits or adjustment.dividends",
            )
        })
}

impl Compiler<'_> {
    pub(super) fn ticker_call<'a>(
        &self,
        member: &str,
        args: &'a [Expr],
        span: Span,
        shadowed: impl Fn(&str) -> bool,
    ) -> Result<Option<Call<'a>>, FormulaError> {
        let Some((Expr::Ident(receiver, _), args)) = args.split_first() else {
            return Ok(None);
        };
        let namespace = if receiver.eq_ignore_ascii_case("syminfo") {
            "SYMINFO"
        } else if receiver.eq_ignore_ascii_case("ticker") {
            "TICKER"
        } else {
            return Ok(None);
        };
        if self.env.contains_key(namespace) || shadowed(namespace) {
            return Ok(None);
        }
        let op = match (namespace, member) {
            ("SYMINFO", ".PREFIX") => SymbolOp::Prefix,
            ("SYMINFO", ".TICKER") => SymbolOp::Ticker,
            ("TICKER", ".RENKO") => SymbolOp::Renko,
            ("TICKER", ".KAGI") => SymbolOp::Kagi,
            ("TICKER", ".POINTFIGURE") => SymbolOp::PointFigure,
            ("TICKER", ".LINEBREAK") => SymbolOp::LineBreak,
            ("TICKER", ".HEIKINASHI") => SymbolOp::HeikinAshi,
            ("TICKER", ".STANDARD") => SymbolOp::Standard,
            ("TICKER", ".NEW") => SymbolOp::New,
            ("TICKER", ".MODIFY") => SymbolOp::Modify,
            ("TICKER", ".INHERIT") => SymbolOp::Inherit,
            _ => return Err(error(span, "Unknown instrument function")),
        };
        let names: &[&str] = match op {
            SymbolOp::Kagi if args.len() == 2 => &["SYMBOL", "REVERSAL"],
            SymbolOp::Kagi => &["SYMBOL", "PARAM", "STYLE"],
            SymbolOp::PointFigure => &["SYMBOL", "SOURCE", "STYLE", "PARAM", "REVERSAL"],
            SymbolOp::Renko => &["SYMBOL", "STYLE", "PARAM", "REQUEST_WICKS", "SOURCE"],
            SymbolOp::LineBreak => &["SYMBOL", "NUMBER_OF_LINES"],
            SymbolOp::New => &["PREFIX", "TICKER", "SESSION", "ADJUSTMENT"],
            SymbolOp::Modify => &["TICKERID", "SESSION", "ADJUSTMENT"],
            SymbolOp::Inherit => &["FROM_TICKERID", "SYMBOL"],
            _ => &["SYMBOL"],
        };
        let mut values = [None; 5];
        let mut named = false;
        for (i, arg) in args.iter().enumerate() {
            let (slot, value) = if let Expr::Named { name, value, .. } = arg {
                named = true;
                let slot = names
                    .iter()
                    .position(|s| name == s)
                    .ok_or_else(|| error(arg.span(), "Unknown instrument argument"))?;
                (slot, value.as_ref())
            } else {
                if named || i >= names.len() {
                    return Err(error(
                        arg.span(),
                        "Unexpected positional instrument argument",
                    ));
                }
                (i, arg)
            };
            if values[slot].replace(value).is_some() {
                return Err(error(arg.span(), "Duplicate instrument argument"));
            }
        }
        let first = values[0].ok_or_else(|| error(span, "Missing symbol or prefix"))?;
        if op == SymbolOp::PointFigure {
            if values.iter().any(Option::is_none) {
                return Err(error(
                    span,
                    "ticker.pointfigure requires symbol, source, style, param and reversal",
                ));
            }
            return Ok(Some(Call {
                op,
                first,
                second: values[3],
                brick: [values[2], values[4], values[1]],
                adjustment: None,
                session: None,
            }));
        }
        if op == SymbolOp::Kagi {
            if values[1].is_none() || (args.len() > 2 && values[2].is_none()) {
                return Err(error(
                    span,
                    "ticker.kagi requires symbol and reversal, or symbol, param and style",
                ));
            }
            return Ok(Some(Call {
                op,
                first,
                second: values[1],
                brick: [values[2], None, None],
                adjustment: None,
                session: None,
            }));
        }
        if op == SymbolOp::Renko {
            if values[1].is_none() || values[2].is_none() {
                return Err(error(span, "ticker.renko requires symbol, style and param"));
            }
            return Ok(Some(Call {
                op,
                first,
                second: values[2],
                brick: [values[1], values[3], values[4]],
                adjustment: None,
                session: None,
            }));
        }
        if op == SymbolOp::LineBreak && values[1].is_none() {
            return Err(error(span, "ticker.linebreak requires number_of_lines"));
        }
        if op == SymbolOp::New && values[1].is_none() {
            return Err(error(span, "ticker.new requires a ticker"));
        }
        if op == SymbolOp::Inherit && values[1].is_none() {
            return Err(error(span, "ticker.inherit requires a destination symbol"));
        }
        Ok(Some(Call {
            op,
            first,
            brick: [None; 3],
            second: if matches!(op, SymbolOp::New | SymbolOp::Inherit | SymbolOp::LineBreak) {
                values[1]
            } else {
                None
            },
            adjustment: values[if op == SymbolOp::Modify { 2 } else { 3 }],
            session: if op == SymbolOp::Modify {
                values[1]
            } else {
                values[2]
            },
        }))
    }

    pub(super) fn instrument(&mut self, call: Call<'_>, span: Span) -> Result<Reg, FormulaError> {
        let input = |c: &mut Self, arg: &Expr| {
            let reg = c.scalar_expr(arg)?;
            c.checked_scalar("Instrument", Some(Scalar::Text), reg, arg.span())
        };
        let mut src = input(self, call.first)?;
        if matches!(
            call.op,
            SymbolOp::Renko | SymbolOp::Kagi | SymbolOp::PointFigure
        ) {
            let [style, option, source] = call.brick;
            let pnf = call.op == SymbolOp::PointFigure;
            let kind = style.map(|s| input(self, s)).transpose()?;
            let name = kind
                .and_then(|k| self.const_value(k))
                .and_then(|v| self.scalars.literal_text(v));
            if name.is_some_and(|s| {
                !s.eq_ignore_ascii_case("Traditional") && !s.eq_ignore_ascii_case("ATR")
            }) {
                return Err(error(
                    style.map_or(span, Expr::span),
                    "Expected Traditional or ATR style",
                ));
            }
            let atr = name.is_some_and(|s| s.eq_ignore_ascii_case("ATR"));
            let size = call.second.expect("price step");
            let r = self.scalar_expr(size)?;
            if !matches!(self.scalars.get(r), Scalar::Int | Scalar::Float)
                || self
                    .const_value(r)
                    .is_some_and(|x| !x.is_finite() || x <= 0.)
            {
                return Err(error(
                    size.span(),
                    "Expected a positive brick size or reversal amount",
                ));
            }
            if atr
                && self
                    .const_value(r)
                    .is_some_and(|v| !Candles::valid_atr_period(v))
            {
                return Err(error(
                    size.span(),
                    "ATR length must be an integer between 1 and 2000",
                ));
            }
            let base = self.text_op(Op::Symbol(call.op), src, Some(r), span)?;
            let Some(kind) = kind else { return Ok(base) };
            let mut id = self.text_op(Op::Symbol(SymbolOp::SizeStyle), base, Some(kind), span)?;
            if pnf {
                let boxes = option.expect("reversal box count");
                let r = self.scalar_expr(boxes)?;
                if !matches!(self.scalars.get(r), Scalar::Int | Scalar::Float)
                    || self
                        .const_value(r)
                        .is_some_and(|x| Candles::box_count(x).is_none())
                {
                    return Err(error(
                        boxes.span(),
                        "ticker.pointfigure expects a positive integer reversal count",
                    ));
                }
                id = self.text_op(Op::Symbol(SymbolOp::BoxCount), id, Some(r), span)?;
            } else if let Some(wick) = option {
                let enabled = self.scalar_expr(wick)?;
                if self.scalars.get(enabled) != Scalar::Bool {
                    return Err(error(wick.span(), "request_wicks expects a Boolean"));
                }
                let on = self.string_literal("true", span)?;
                let off = self.string_literal("false", span)?;
                let flag = match self.const_value(enabled) {
                    Some(value) => {
                        if super::is_truthy(value) {
                            on
                        } else {
                            off
                        }
                    }
                    None => self.emit(
                        IrOp::If {
                            cond: enabled,
                            then_r: on,
                            else_r: off,
                        },
                        span,
                    )?,
                };
                id = self.text_op(Op::Symbol(SymbolOp::RenkoWicks), id, Some(flag), span)?;
            }
            if let Some(source) = source {
                let mode = input(self, source)?;
                if self
                    .const_value(mode)
                    .and_then(|v| self.scalars.literal_text(v))
                    .is_some_and(|s| {
                        !s.eq_ignore_ascii_case("close")
                            && !s.eq_ignore_ascii_case(if pnf { "hl" } else { "ohlc" })
                    })
                {
                    return Err(error(
                        source.span(),
                        if pnf {
                            "ticker.pointfigure source expects close or hl"
                        } else {
                            "ticker.renko source expects Close or OHLC"
                        },
                    ));
                }
                id = self.text_op(Op::Symbol(SymbolOp::PriceSource), id, Some(mode), span)?;
            }
            return Ok(id);
        }
        let second = if call.op == SymbolOp::LineBreak {
            let n = call.second.expect("line count");
            let r = self.scalar_expr(n)?;
            if !matches!(self.scalars.get(r), Scalar::Int | Scalar::Float)
                || self.const_value(r).is_some_and(|x| {
                    x.fract() != 0. || !(1.0..=super::MAX_FORMULA_PERIOD as f64).contains(&x)
                })
            {
                return Err(error(
                    n.span(),
                    "ticker.linebreak expects an integer line count from 1 to 2000",
                ));
            }
            Some(self.text_op(Op::Number, r, None, n.span())?)
        } else {
            call.second.map(|arg| input(self, arg)).transpose()?
        };
        if let IrOp::Bar(BarField::Property(property)) = self.ops[usize::from(src)] {
            match (call.op, property) {
                // Keep the source session when copying or changing its prices.
                // Plain ticker IDs keep the public exchange:code spelling.
                (
                    SymbolOp::Inherit | SymbolOp::Modify,
                    Property::TickerId | Property::MainTickerId,
                ) if call.op == SymbolOp::Inherit
                    || (call.adjustment.is_some() && call.session.is_none()) =>
                {
                    let profile = if property == Property::MainTickerId {
                        Property::MainSession
                    } else {
                        Property::Session
                    };
                    let session = self.emit(IrOp::Bar(BarField::Property(profile)), span)?;
                    src = self.text_op(Op::Symbol(SymbolOp::Modify), src, Some(session), span)?;
                    if call.op == SymbolOp::Inherit {
                        return self.text_op(Op::Symbol(SymbolOp::Inherit), src, second, span);
                    }
                }
                // Keep the special binding of an explicit main-chart ID.
                (SymbolOp::Standard, Property::MainTickerId) => return Ok(src),
                (SymbolOp::Prefix, Property::TickerId) => {
                    return self.emit(IrOp::Bar(BarField::Property(Property::Prefix)), span)
                }
                (SymbolOp::Ticker, Property::TickerId) => {
                    return self.emit(IrOp::Bar(BarField::Property(Property::Ticker)), span)
                }
                _ => {}
            }
        }
        let mut id = if call.op == SymbolOp::Modify {
            src
        } else {
            self.text_op(Op::Symbol(call.op), src, second, span)?
        };
        for (option, op) in [
            (call.session, SymbolOp::Modify),
            (call.adjustment, SymbolOp::Adjust),
        ] {
            if let Some(arg) = option {
                let text = input(self, arg)?;
                id = self.text_op(Op::Symbol(op), id, Some(text), arg.span())?;
            }
        }
        Ok(id)
    }
}
