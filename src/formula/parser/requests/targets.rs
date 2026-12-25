//! Enumerate fixed alternatives directly or use pairs observed on historical bars. Keep the
//! selector in the caller's SSA program. Each candidate then advances on its
//! own target clock and is selected only after its result has been mapped.
use super::super::{strings::Op, target_text::TargetText, BinaryOp, Qualifier};
use super::alternatives::{ReadPaths, Selector};
use super::{error, Compiler, Expr, FormulaError, IrOp, Reg, Scalar, Span, Target, MAX_TARGETS};

use std::sync::Arc;

pub(super) struct Choice {
    pub target: Target,
    pub guard: Option<Reg>,
    pub parents: Vec<Arc<Target>>,
}

// Preserve which clock supplies the argument until the parent plan is known.
// An empty name still means inherit the immediate caller.
#[derive(PartialEq)]
enum Argument {
    Name(String),
    Pending,
    Current,
    Main,
    Derived(TargetText),
}

impl Argument {
    fn name(&self) -> &str {
        match self {
            Self::Name(value) => value,
            Self::Pending | Self::Current | Self::Main | Self::Derived(_) => "",
        }
    }
}

impl Compiler<'_> {
    pub(super) fn request_targets(
        &mut self,
        symbol: &Expr,
        tf: &Expr,
        currency: Option<&Expr>,
        optional: bool,
        dynamic: bool,
        span: Span,
    ) -> Result<Vec<Choice>, FormulaError> {
        let mut paths = ReadPaths::default();
        let mut symbol_reg = None;
        let mut period_reg = None;
        let mut symbols = self.request_argument(symbol, false, &mut paths, &mut symbol_reg)?;
        let mut periods = self.request_argument(tf, true, &mut paths, &mut period_reg)?;
        let mut parents = Vec::new();
        let mut pending = false;
        let dest = currency
            .map(|arg| self.currencies(arg, &mut paths))
            .transpose()?;
        if !dynamic
            && [symbol_reg, period_reg, dest.as_ref().map(|(reg, _)| *reg)]
                .into_iter()
                .flatten()
                .any(|r| self.scalars.qualifier(r) == Qualifier::Series)
        {
            return Err(error(
                span,
                "A series request target needs INDICATOR(..., dynamic_requests:=true)",
            ));
        }
        let paired = symbols.is_empty()
            || periods.is_empty()
            || dest.as_ref().is_some_and(|(_, choices)| choices.is_empty());
        let mut observed_currencies = Vec::new();
        if paired {
            let mut raw = |reg, expr: &Expr| match (reg, expr) {
                (Some(r), _) => Ok(r),
                (None, Expr::Str(s, at)) => self.string_literal(s, *at),
                _ => unreachable!(),
            };
            let name = raw(symbol_reg, symbol)?;
            let interval = raw(period_reg, tf)?;
            let currency_reg = dest.as_ref().map(|(reg, _)| *reg);
            let keys = self.discover_pairs(name, interval, currency_reg, span)?;
            pending = keys.is_none();
            let keys = keys.unwrap_or_default();
            symbols.clear();
            periods.clear();
            if keys.is_empty() {
                // Type-check the body even before the chart supplies data.
                // No source is opened for an unobserved path.
                symbols.push((Argument::Pending, None, Selector::Any));
                periods.push((Argument::Current, None, Selector::Any));
                observed_currencies.push((None, None, Selector::Any));
            }
            for key in keys {
                parents.push(key.parent);
                symbols.push((Argument::Name(key.symbol), Some(key.guard), Selector::Any));
                periods.push((Argument::Name(key.interval), None, Selector::Any));
                observed_currencies.push((
                    key.currency.map(TargetText::literal),
                    None,
                    Selector::Any,
                ));
            }
        }
        let currencies = if paired {
            observed_currencies
        } else if let Some((_, choices)) = dest {
            if choices.len() == 1 && choices[0].0.is_literal("NONE") {
                vec![(None, None, Selector::Any)]
            } else {
                choices
                    .into_iter()
                    .map(|(c, g, s)| (Some(c), g, s))
                    .collect()
            }
        } else {
            vec![(None, None, Selector::Any)]
        };
        let mut targets: Vec<Choice> = Vec::new();
        for (i, (name, selected, a)) in symbols.iter().enumerate() {
            for (j, (period, enabled, b)) in periods.iter().enumerate() {
                if paired && i != j {
                    continue;
                }
                let Some(pair) = a.intersect(*b) else {
                    continue;
                };
                let parsed = if matches!(name, Argument::Pending) {
                    Ok(Target::dormant(pending))
                } else {
                    Target::parse(name.name(), period.name(), optional)
                };
                let mut target = parsed.map_err(|msg| {
                    error(
                        if msg.contains("symbol") {
                            symbol.span()
                        } else {
                            tf.span()
                        },
                        msg,
                    )
                })?;
                target.main_symbol = matches!(name, Argument::Main);
                target.main_period = matches!(period, Argument::Main);
                if let Argument::Derived(expr) = name {
                    target.main_symbol = expr.main_symbol();
                    target.symbol_expr = Some(expr.clone());
                }
                if let Argument::Derived(expr) = period {
                    target.period_expr = Some(expr.clone());
                }
                let pair_guard = match (*selected, *enabled) {
                    (Some(a), Some(b)) => Some(self.binary_expr(BinaryOp::And, a, b, span)?),
                    (a, b) => a.or(b),
                };
                for (k, (dest, currency_guard, selector)) in currencies.iter().enumerate() {
                    if paired && k != i {
                        continue;
                    }
                    if pair.intersect(*selector).is_none() {
                        continue;
                    }
                    let mut target = target.clone();
                    target.currency = dest.clone();
                    let cond = match (pair_guard, *currency_guard) {
                        (Some(a), Some(b)) => Some(self.binary_expr(BinaryOp::And, a, b, span)?),
                        (a, b) => a.or(b),
                    };
                    let parent = parents.get(i).and_then(Option::as_ref);
                    if let Some(choice) = targets.iter_mut().find(|c| c.target == target) {
                        if let Some(parent) = parent {
                            if !choice.parents.contains(parent) {
                                choice.parents.push(parent.clone());
                            }
                        }
                        let guard = &mut choice.guard;
                        // Equivalent spellings such as "60" and "1h" share
                        // one feed and state, including their list allocation.
                        *guard = match (*guard, cond) {
                            (Some(a), Some(b)) => {
                                Some(self.binary_expr(BinaryOp::Or, a, b, span)?)
                            }
                            _ => None,
                        };
                    } else {
                        if targets.len() == MAX_TARGETS {
                            return Err(error(
                                span,
                                "REQUEST target combinations exceed the 128-context limit",
                            ));
                        }
                        targets.push(Choice {
                            target,
                            guard: cond,
                            parents: parent.cloned().into_iter().collect(),
                        });
                    }
                }
            }
        }
        if targets.is_empty() {
            return Err(error(span, "REQUEST has no valid target pairs"));
        }
        Ok(targets)
    }

    fn request_argument(
        &mut self,
        expr: &Expr,
        period: bool,
        paths: &mut ReadPaths,
        raw: &mut Option<Reg>,
    ) -> Result<Vec<(Argument, Option<Reg>, Selector)>, FormulaError> {
        if let Expr::Str(text, _) = expr {
            return Ok(vec![(Argument::Name(text.clone()), None, Selector::Any)]);
        }
        let at = expr.span();
        let mut reg = self.scalar_expr(expr)?;
        if let Scalar::Enum(id) = self.scalars.get(reg) {
            reg = self.enum_title(id, reg, at)?;
        }
        use super::super::{context::Property, BarField};
        let kind = self.scalars.get(reg);
        let text = kind == Scalar::Text;
        if !text && !(period && matches!(kind, Scalar::Int | Scalar::Float)) {
            return Err(error(
                at,
                if period {
                    "REQUEST period expects a string, enum title or positive whole minutes"
                } else {
                    "REQUEST symbol expects a string or enum title"
                },
            ));
        }
        *raw = Some(reg);
        if self.history_menus.contains(&(at.line, at.col)) {
            return Ok(Vec::new());
        }
        let series = self.scalars.qualifier(reg) == Qualifier::Series;
        let mut choices = Vec::new();
        for leaf in self.request_leaves(reg, at, paths)? {
            let r = leaf.reg;
            let value = match self.ops[usize::from(r)] {
                IrOp::Const(value) => {
                    let v = value.value();
                    if !v.is_finite() { continue; }
                    let key = if text {
                        self.scalars.literal_text(v).map(str::to_owned)
                    } else if v > 0. && v.fract() == 0. {
                        Some(v.to_string())
                    } else { None };
                    Argument::Name(key.ok_or_else(|| error(at, "Invalid REQUEST target or minute count"))?)
                }
                IrOp::Bar(BarField::Property(prop)) => match (period, prop) {
                    (true, Property::Period) | (false, Property::TickerId) => Argument::Current,
                    (true, Property::MainPeriod) | (false, Property::MainTickerId) => Argument::Main,
                    (false,Property::Ticker | Property::Prefix) => Argument::Derived(TargetText::compile(self,r,at)?),
                    _ => return Err(error(at, "Expected a ticker ID or timeframe period in its corresponding REQUEST argument")),
                },
                IrOp::Text {op:Op::Symbol(_) | Op::FromSeconds | Op::Concat | Op::Number | Op::Replace { .. } | Op::Upper | Op::Lower | Op::Trim,..} => {
                    match TargetText::compile(self, r, at) {
                        Ok(key) => Argument::Derived(key),
                        Err(_) if series => return Ok(Vec::new()),
                        Err(err) => return Err(err),
                    }
                }
                _ if series => return Ok(Vec::new()),
                _ => return Err(error(at, "REQUEST needs finite targets. Use fixed settings, conditional choices, or combinations of finite strings")),
            };
            if let Some((_, _, gate)) = choices.iter_mut().find(|(key, _, _)| *key == value) {
                if *gate != leaf.selector {
                    *gate = Selector::Any;
                }
                continue;
            }
            if choices.len() == MAX_TARGETS {
                return Err(error(at, "REQUEST has more than 128 target alternatives"));
            }
            let cond = if r == reg {
                None
            } else {
                // Compare against the original expression. An empty string
                // and the current period name can resolve to the same feed
                // while matching different selector values.
                Some(self.emit(
                    IrOp::Binary {
                        op: BinaryOp::SymbolEq,
                        lhs: reg,
                        rhs: r,
                    },
                    at,
                )?)
            };
            choices.push((value, cond, leaf.selector));
        }
        if choices.is_empty() {
            return Err(error(at, "REQUEST has no valid target"));
        }
        Ok(choices)
    }
}
