//! Session identity follows the selected feed. Opening flags use observed
//! history. Closing flags use only the calendar so a missing last candle
//! never retroactively promotes an earlier one.
use super::super::{
    context::Clock, BarField, BinaryOp, Compiler, FormulaError, IrOp, MathUnaryOp, Reg, Relation,
    Scalar, Span,
};
use super::exchange;
pub(in crate::formula::parser) use crate::calendar::buckets::us_extended_window as extended_window;
use crate::calendar::buckets::{equity_close_time, DAY_MS};
use crate::model::{Market, SessionKind, Timeframe};
use chrono::TimeZone;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::formula::parser) enum Member {
    Regular,
    Extended,
    Market,
    Pre,
    Post,
    First,
    Last,
    FirstRegular,
    LastRegular,
}

impl Member {
    pub fn parse(field: &str, span: Span) -> Result<Self, FormulaError> {
        Ok(match field.to_ascii_uppercase().as_str() {
            "REGULAR" => Self::Regular,
            "EXTENDED" => Self::Extended,
            "ISMARKET" => Self::Market,
            "ISPREMARKET" => Self::Pre,
            "ISPOSTMARKET" => Self::Post,
            "ISFIRSTBAR" => Self::First,
            "ISLASTBAR" => Self::Last,
            "ISFIRSTBAR_REGULAR" => Self::FirstRegular,
            "ISLASTBAR_REGULAR" => Self::LastRegular,
            _ => {
                return Err(FormulaError::new(
                    format!("Unsupported session property {field}"),
                    span.line,
                    span.col,
                ))
            }
        })
    }

    fn opening(self) -> bool {
        matches!(self, Self::First | Self::FirstRegular)
    }
}

pub(in crate::formula::parser) fn extended(clock: Clock<'_>) -> bool {
    clock.current.0.market == Market::Us
        && !clock.current.0.is_us_futures()
        && clock.current.1.duration_ms() < DAY_MS
        && !matches!(
            clock.session,
            Some(SessionKind::Regular | SessionKind::Continuous)
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Field {
    member: Member,
    market: Option<Market>,
    futures: Option<crate::calendar::futures::Schedule>,
    timeframe: Timeframe,
    last: SessionKind,
}

impl Field {
    pub(in crate::formula::parser) fn bind(&mut self, clock: Clock<'_>) {
        let (symbol, tf) = clock.current;
        self.futures = crate::calendar::futures::Schedule::for_symbol(symbol);
        if !symbol.is_custom_venue() {
            self.market = Some(symbol.market);
        }
        self.timeframe = tf;
        if self.member == Member::Last && extended(clock) {
            self.last = clock.session.unwrap_or(SessionKind::Post);
        }
    }

    pub(in crate::formula::parser) fn kind(self) -> Scalar {
        if self.member.opening() {
            Scalar::Int
        } else {
            Scalar::Bool
        }
    }

    pub(in crate::formula) fn read(self, time: i64) -> f64 {
        let Some(market) = self.market else {
            return if self.member.opening() { f64::NAN } else { 0. };
        };
        let tf = self.timeframe;
        if let Some(hours) = self.futures {
            let slot = hours.slot(time, tf);
            return match self.member {
                Member::First | Member::FirstRegular => {
                    slot.map_or(f64::NAN, |s| s.trading_day as f64)
                }
                Member::Last | Member::LastRegular => {
                    f64::from(slot.is_some_and(|s| s.close == s.day_close))
                }
                Member::Market => f64::from(slot.is_some()),
                _ => 0.,
            };
        }
        let daily = tf.duration_ms() >= DAY_MS;
        let phase = if daily || market == Market::Crypto {
            SessionKind::Regular
        } else {
            crate::classify_session(market, time)
        };
        let regular = phase == SessionKind::Regular;
        let flag = match self.member {
            Member::Market => regular,
            Member::Pre => phase == SessionKind::Pre,
            Member::Post => phase == SessionKind::Post,
            Member::First | Member::FirstRegular => {
                if (self.member == Member::FirstRegular && !regular)
                    || phase == SessionKind::LunchBreak
                {
                    return f64::NAN;
                }
                // The date is an internal equality key, never an output timestamp.
                return exchange(market).timestamp_millis_opt(time).single().map_or(
                    f64::NAN,
                    |stamp| {
                        stamp
                            .date_naive()
                            .and_time(chrono::NaiveTime::MIN)
                            .and_utc()
                            .timestamp_millis() as f64
                    },
                );
            }
            Member::Last | Member::LastRegular => {
                if daily {
                    true
                } else if market == Market::Crypto {
                    time.rem_euclid(DAY_MS) + tf.duration_ms() >= DAY_MS
                } else if phase != self.last {
                    false
                } else if regular {
                    equity_close_time(time, tf, market, None)
                        == equity_close_time(time, Timeframe::D1, market, None)
                } else {
                    extended_window(time, phase)
                        .is_some_and(|(_, end)| time.saturating_add(tf.duration_ms()) >= end)
                }
            }
            Member::Regular | Member::Extended => unreachable!("literal name"),
        };
        f64::from(flag)
    }
}

impl Compiler<'_> {
    pub(in crate::formula::parser) fn session_member(
        &mut self,
        name: &str,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let member = Member::parse(name, span)?;
        match member {
            Member::Regular => return self.string_literal("regular", span),
            Member::Extended => return self.string_literal("extended", span),
            _ => {}
        }
        let src = self.emit(
            IrOp::Bar(BarField::Session(Field {
                member,
                market: None,
                futures: None,
                timeframe: Timeframe::M1,
                last: SessionKind::Regular,
            })),
            span,
        )?;
        if !member.opening() {
            return Ok(src);
        }
        // Preserve the previous valid date through a lunch break or a
        // pre-market row. Preview and replay use the ordinary history ring.
        let when = self.emit_math_unary(MathUnaryOp::Valid, src, span)?;
        let key = self.emit(IrOp::Hold { when, src }, span)?;
        let prev = self.emit(IrOp::Ref { src: key, lag: 1 }, span)?;
        let missing = self.emit_const(-1., span)?;
        let previous = self.emit(
            IrOp::Nz {
                src: prev,
                fallback: missing,
            },
            span,
        )?;
        self.binary_expr(BinaryOp::Compare9(Relation::Different), src, previous, span)
    }
}
