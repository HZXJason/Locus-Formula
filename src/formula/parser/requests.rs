//! Compile a REQUEST against the caller's lexical environment. Project the
//! transitive SSA dependencies onto the requested clock only after delayed
//! edges and user functions have been lowered. No source rewriting.
mod alternatives;
mod arguments;
pub(super) use arguments::arguments;
mod capture;
mod discovery;
mod feeds;
mod lifting;
mod menus;
mod rates;
mod targets;
use super::{
    lists::queries::Query,
    lists::{Change, Elements, Kind, MAX_LIST_CAPACITY},
    maps::Map,
    Binding, CompiledFormula, Compiler, Expr, FormulaError, IndicatorOutputSchema,
    IndicatorPlotType, IrOp, Reg, Scalar, Span,
};
use crate::formula::{
    optimizer,
    request::{
        active_slots, slot_bit, Check, Delivery, Merge, Plan, SlotMask, Target, MAX_REQUEST_DEPTH,
        MAX_RESULTS, MAX_TARGETS, SLOT_BASE,
    },
};
pub(super) use capture::Bindings;
pub(super) use lifting::LoopSites;
use std::sync::Arc;

#[derive(Default)]
struct Budget {
    contexts: usize,
    operations: usize,
    cells: usize,
    path: Vec<SlotMask>,
}

// Count physical storage after projection. One logical list may have
// separate histories on the chart and any number of descendant clocks.
fn collection_cells(ops: &[IrOp]) -> usize {
    ops.iter()
        .map(|op| match op {
            IrOp::List { capacity, kind, .. } if *kind != Kind::Drawing => *capacity,
            IrOp::ListQuery {
                query: Query::Snapshot { capacity, .. },
                ..
            } => *capacity,
            _ => 0,
        })
        .sum()
}

fn drawing(op: &IrOp) -> bool {
    matches!(
        op,
        IrOp::List {
            kind: Kind::Drawing,
            ..
        } | IrOp::DrawingRead { .. }
            | IrOp::ListWrite {
                change: Change::Draw { .. } | Change::DrawingKeys { .. },
                ..
            }
    )
}

pub(super) struct Expression {
    target: Target,
    // Empty for static choices and top-level discovery. Parent identity is
    // evaluated before chart binding and includes every enclosing clock.
    parents: Vec<Arc<Target>>,
    root: Reg,
    slot: u8,
    caller_scope: u16,
    target_scope: Option<u16>,
    isolation: Option<u8>,
    receiver: Reg,
    capture: Option<usize>,
    merge: Merge,
    delivery: Delivery,
    history_limit: Option<usize>,
    span: Span,
}

fn error(at: Span, message: &str) -> FormulaError {
    FormulaError::new(message, at.line, at.col)
}

impl Compiler<'_> {
    // Scope zero stays the receiving chart. Allocate the enclosing target
    // before lowering the script so discovery, errors, VAR and nested calls
    // all see the same parent clock as ordinary output expressions.
    pub(super) fn begin_indicator_clock(&mut self) {
        if self
            .header
            .as_ref()
            .and_then(|h| h.timeframe.as_deref())
            .is_some_and(|tf| !tf.is_empty())
        {
            self.lists.scope = 1;
            self.lists.next_scope = 1;
        }
    }

    // Projection and request checks must still reference the raw External.
    // Normalize only the value that enters the caller's clock.
    fn received_scalar(&mut self, value: Reg, span: Span) -> Result<Reg, FormulaError> {
        if self.mode == super::LanguageMode::PineV6 && self.scalars.get(value) == Scalar::Bool {
            self.emit_math_unary(super::MathUnaryOp::Bool, value, span)
        } else {
            Ok(value)
        }
    }

    pub(super) fn finish_indicator_clock(
        &mut self,
        objects: &super::ObjectPlan,
    ) -> Result<(), FormulaError> {
        let Some(header) = &self.header else {
            return Ok(());
        };
        let Some(tf) = header.timeframe.as_deref().filter(|tf| !tf.is_empty()) else {
            return Ok(());
        };
        let span = Span { line: 1, col: 1 };
        if !objects.commands.is_empty()
            || !objects.pools.is_empty()
            || !objects.table_edits.is_empty()
            || self.ops.iter().any(drawing)
        {
            return Err(error(
                span,
                "INDICATOR timeframe cannot contain drawing objects",
            ));
        }
        if self.requests.len() + self.output_regs.len() > MAX_RESULTS {
            return Err(error(
                span,
                "INDICATOR timeframe and nested requests exceed the 128 request slots",
            ));
        }
        let target = Target::parse("", tf, false).map_err(|msg| error(span, msg))?;
        let gaps = header.timeframe_gaps.unwrap_or(true);
        let first = SLOT_BASE + self.requests.len() as u8;
        let scope = self.lists.scope;
        self.lists.scope = 0;
        for i in 0..self.output_regs.len() {
            let root = self.output_regs[i];
            let slot = first + i as u8;
            let receiver = self.emit(IrOp::External(slot), span)?;
            let value = self.tag(receiver, self.scalars.get(root));
            self.output_regs[i] = self.received_scalar(value, span)?;
            self.requests.push(Expression {
                target: target.clone(),
                parents: Vec::new(),
                root,
                slot,
                caller_scope: 0,
                target_scope: Some(scope),
                isolation: Some(first),
                receiver,
                capture: None,
                merge: if gaps { Merge::CloseGaps } else { Merge::Close },
                delivery: if gaps {
                    Delivery::Confirmed
                } else {
                    Delivery::Pine
                },
                history_limit: None,
                span,
            });
        }
        Ok(())
    }

    pub(super) fn security_key(&self, member: &str, args: &[Expr]) -> Option<&'static str> {
        if self.env.contains_key("REQUEST")
            || !matches!(args.first(), Some(Expr::Ident(id,_)) if id.eq_ignore_ascii_case("REQUEST"))
        {
            return None;
        }
        match member {
            ".SECURITY" => Some("REQUEST.SECURITY"),
            ".SECURITY_LOWER_TF" => Some("REQUEST.SECURITY_LOWER_TF"),
            _ => None,
        }
    }

    pub(super) fn is_request_builtin(&self, key: &str) -> bool {
        matches!(key, "REQUEST" | "REQUEST_LOWER")
            && !self.functions.contains_key(key)
            && !self.records.contains(key)
            && self.scalar_type(key).is_none()
    }

    fn request_mode(&mut self, expr: &Expr) -> Result<(Merge, bool), FormulaError> {
        let flag = |gaps| (if gaps { Merge::CloseGaps } else { Merge::Close }, false);
        let named = |s: &str| match s.to_ascii_uppercase().as_str() {
            "LIVE" => Some((Merge::Close, true)),
            "LTF_FIRST" => Some((Merge::First, true)),
            "LTF_FIRST_GAPS" => Some((Merge::FirstGaps, false)),
            "AT_OPEN" => Some((Merge::Open, false)),
            "AT_OPEN_GAPS" => Some((Merge::OpenGaps, false)),
            _ => None,
        };
        let mode = match expr {
            Expr::Ident(name, _) if name.eq_ignore_ascii_case("TRUE") => Some(flag(true)),
            Expr::Ident(name, _) if name.eq_ignore_ascii_case("FALSE") => Some(flag(false)),
            Expr::Str(mode, _) => named(mode),
            _ => {
                let r = self.scalar_expr(expr)?;
                self.const_value(r).and_then(|v| match self.scalars.get(r) {
                    Scalar::Bool if v.is_finite() => Some(flag(super::is_truthy(v))),
                    Scalar::Text => self.scalars.literal_text(v).and_then(named),
                    _ => None,
                })
            }
        };
        mode.ok_or_else(|| {
            error(
                expr.span(),
                r#"REQUEST mode expects fixed TRUE, FALSE, "LIVE", "AT_OPEN", "AT_OPEN_GAPS", "LTF_FIRST" or "LTF_FIRST_GAPS""#,
            )
        })
    }

    fn merge_option(&mut self, arg: Option<&Expr>, kind: &str) -> Result<bool, FormulaError> {
        let Some(arg) = arg else {
            return Ok(false);
        };
        let reg = self.scalar_expr(arg)?;
        self.const_value(reg)
            .filter(|v| self.enums.kind(kind) == Some(self.scalars.get(reg)) && v.is_finite())
            .map(super::is_truthy)
            .ok_or_else(|| {
                error(
                    arg.span(),
                    &format!("REQUEST expects a fixed {kind} option"),
                )
            })
    }

    // A series flag defers errors to the selected call on the current
    // bar. It never suppresses transport or subscription failures.
    fn request_flag(
        &mut self,
        expr: Option<&Expr>,
        option: &str,
        series: bool,
    ) -> Result<(bool, Option<Reg>), FormulaError> {
        let Some(expr) = expr else {
            return Ok((false, None));
        };
        let r = self.scalar_expr(expr)?;
        if self.scalars.get(r) == Scalar::Bool {
            if let Some(v) = self.const_value(r).filter(|v| v.is_finite()) {
                return Ok((super::is_truthy(v), None));
            }
            if series {
                return Ok((true, Some(r)));
            }
        }
        let expected = if series {
            "a Boolean"
        } else {
            "a fixed Boolean"
        };
        Err(error(
            expr.span(),
            &format!("REQUEST {option} expects {expected}"),
        ))
    }

    fn request_check(
        &mut self,
        receiver: Reg,
        slot: u8,
        guard: Option<Reg>,
        kind: Check,
        ignore: Option<Reg>,
        span: Span,
    ) -> Result<(), FormulaError> {
        // Retain one receiver even for an ignored result. The enclosing
        // control flow, selector and error policy run on the caller clock.
        let depth = self.branch_path.len();
        self.branch_path.extend(guard.map(|r| (r, true)));
        self.branch_path.extend(ignore.map(|r| (r, false)));
        let when = self.list_guard(span)?;
        self.branch_path.truncate(depth);
        self.emit(
            IrOp::RequestCheck {
                when,
                receiver,
                slot,
                scope: self.lists.scope,
                kind,
                line: span.line as u32,
                column: span.col as u32,
            },
            span,
        )?;
        Ok(())
    }

    pub(super) fn request_values(
        &mut self,
        key: &str,
        args: &[Expr],
        width: usize,
        span: Span,
    ) -> Result<Vec<Binding>, FormulaError> {
        let lower = matches!(key, "REQUEST_LOWER" | "REQUEST.SECURITY_LOWER_TF");
        let dynamic = !key.starts_with("REQUEST.")
            || self
                .header
                .as_ref()
                .and_then(|h| h.dynamic_requests)
                .unwrap_or(self.mode != super::LanguageMode::PineV5);
        let bound = arguments(key, args, span)?;
        let expr = bound.expression;
        if !self.external.is_empty() {
            return Err(error(
                span,
                "REQUEST needs a chart or request context, not a SERIES binding",
            ));
        }
        let (optional, symbol_flag) = self.request_flag(
            bound.ignore_symbol,
            "ignore_invalid_symbol",
            lower && dynamic,
        )?;
        let mut timeframe_flag = None;
        let mut targets = self.request_targets(
            bound.symbol,
            bound.timeframe,
            bound.currency,
            optional,
            dynamic,
            span,
        )?;
        // A count is a static setting on evaluation, independent of the
        // publication mode. Zero keeps the full available history.
        let history_limit = if let Some(count) = bound.count {
            let reg = self.scalar_expr(count)?;
            let n = self
                .const_value(reg)
                .filter(|v| {
                    matches!(self.scalars.get(reg), Scalar::Int | Scalar::Float)
                        && (0.0..=i32::MAX as f64).contains(v)
                        && v.fract() == 0.0
                })
                .ok_or_else(|| {
                    error(
                        count.span(),
                        "REQUEST calc_bars_count expects a fixed non-negative integer",
                    )
                })?;
            (n > 0.0).then_some(n as usize)
        } else {
            None
        };
        let (merge, live) = match bound.option {
            None if bound.gaps.is_some() || bound.lookahead.is_some() => {
                let gaps = self.merge_option(bound.gaps, "BARMERGE.GAPS")?;
                let ahead = self.merge_option(bound.lookahead, "BARMERGE.LOOKAHEAD")?;
                let mode = match (ahead, gaps) {
                    (false, false) => Merge::Close,
                    (false, true) => Merge::CloseGaps,
                    (true, false) => Merge::Lookahead,
                    (true, true) => Merge::LookaheadGaps,
                };
                (mode, !gaps)
            }
            None => (Merge::Close, key == "REQUEST.SECURITY"),
            Some(mode) if !lower => self.request_mode(mode)?,
            Some(ignore) => {
                let (flag, dynamic) =
                    self.request_flag(Some(ignore), "ignore_invalid_timeframe", dynamic)?;
                timeframe_flag = dynamic;
                for choice in &mut targets {
                    choice.target.ignore_higher = flag;
                }
                (Merge::Close, false)
            }
        };
        let delivery = if !live {
            Delivery::Confirmed
        } else if key == "REQUEST.SECURITY" {
            Delivery::Pine
        } else {
            Delivery::Live
        };
        let first = self.ops.len();
        let caller_env = self.env.clone();
        self.enter_record_clock(first);
        let caller_scope = self.lists.scope;
        self.lists.next_scope = self
            .lists
            .next_scope
            .checked_add(1)
            .ok_or_else(|| error(span, "Too many REQUEST scopes"))?;
        self.lists.scope = self.lists.next_scope;
        let commands = self.objects.command_count();
        let columns = targets.len() * width;
        if self.requests.len() + columns > MAX_RESULTS {
            return Err(error(span, "Too many REQUEST results (maximum 128)"));
        }
        // Lower a multi-result call once. In particular, user functions own
        // exactly one set of feedback slots for the entire returned tuple.
        let values = self.with_request_clock(|c| {
            if width == 1 {
                Ok(vec![c.binding(expr)?])
            } else {
                c.tuple_values(expr, width)
            }
        })?;
        if lower
            && values
                .iter()
                .any(|v| !matches!(v, Binding::Series(_) | Binding::Record { .. }))
        {
            return Err(error(
                span,
                "REQUEST_LOWER expects scalar or record results",
            ));
        }
        let (values, records) = self.export_records(values, lower, span)?;
        let limits = if lower {
            self.lower_record_limits(&records, &values, targets.len())
        } else {
            Vec::new()
        };
        // Fixed arrays are already vectors of typed SSA registers.
        // Project their elements together and restore the declared shape
        // only after each column has been merged on the caller clock.
        let mut roots = Vec::with_capacity(width);
        let mut snapshots = Vec::new();
        for value in &values {
            // A matrix has one shaped ring. A map has two synchronized
            // rings, projected and selected with the same target guard.
            let storage = match value {
                Binding::List(list) | Binding::Matrix(list) => [Some(*list), None],
                Binding::Map(map) => [Some(map.keys), Some(map.values)],
                Binding::Array(items) => {
                    roots.extend_from_slice(items);
                    continue;
                }
                other => {
                    let root = other.scalar(expr.span())?;
                    if let IrOp::ListQuery {
                        query:
                            Query::Snapshot {
                                capacity,
                                text,
                                column: Some(_),
                            },
                        ..
                    } = self.ops[usize::from(root)]
                    {
                        // Internal record columns are assembled before user code sees the list.
                        let elem = if text {
                            Elements::Scalar(Scalar::Text)
                        } else {
                            Elements::Numeric
                        };
                        snapshots.push((root, (elem, capacity)));
                    }
                    roots.push(root);
                    continue;
                }
            };
            for list in storage.into_iter().flatten() {
                let kind = self.list_kind(list);
                if self.list_pool(list).is_some() || matches!(kind, Some(Scalar::Handle(_))) {
                    return Err(error(span, "REQUEST collections require scalar elements"));
                }
                let capacity = self.storage_capacity(list);
                let query = Query::Snapshot {
                    capacity,
                    text: kind == Some(Scalar::Text),
                    column: None,
                };
                let export = self.emit(
                    IrOp::ListQuery {
                        list: self.list_ref(list),
                        query,
                    },
                    span,
                )?;
                snapshots.push((
                    export,
                    (kind.map_or(Elements::Numeric, Elements::Scalar), capacity),
                ));
                roots.push(export);
            }
        }
        if targets.iter().any(|t| t.target.currency.is_some()) {
            self.convert_requested_prices(&mut roots, span)?;
        }
        if self.env != caller_env {
            return Err(error(span, "REQUEST cannot assign to caller variables"));
        }
        self.request_loops.record(&self.ops, first, &roots, span)?;
        // Subexpressions can allocate slots, and one fixed array can
        // account for several physical columns in a single tuple member.
        let columns = targets.len() * roots.len();
        if self.requests.len() + columns > MAX_RESULTS {
            return Err(error(span, "Too many REQUEST results (maximum 128)"));
        }
        // Reads can project caller state onto the target clock. Effects
        // may only write to storage created inside this expression. A
        // selector or slice may point back into the caller's own bank.
        if self.objects.command_count() != commands || self.ops[first..].iter().any(drawing) {
            return Err(error(span, "REQUEST cannot create or read drawing objects"));
        }
        for op in &self.ops[first..] {
            if let IrOp::ListWrite { list, change, .. } = *op {
                // TYPE declarations precede their constructors. The
                // allocation site, not the type pool, owns the new row.
                match change {
                    Change::Allocate(_) => continue,
                    Change::SetField { object, .. } if usize::from(object) >= first => continue,
                    _ => {}
                }
                if change
                    .writes(list)
                    .any(|dst| usize::from(dst.root) < first || self.is_view(dst.root))
                {
                    return Err(error(span, "REQUEST can mutate only private collections, not caller storage or aliases"));
                }
            }
        }
        // The receiving storage always belongs to the caller.
        // A failure terminates its private program. It must not poison
        // unrelated expressions sharing the same market and clock.
        let fallible = self.ops[first..]
            .iter()
            .any(|op| matches!(op, IrOp::Raise { .. } | IrOp::RequestCheck { .. }));
        let first_slot = SLOT_BASE + self.requests.len() as u8;
        let target_scope = Some(self.lists.scope);
        self.lists.scope = caller_scope;
        self.leave_record_clock();
        let capture =
            self.request_bindings
                .capture(&self.env, &self.ops, &roots, first, &self.lists);
        let mut results = Vec::with_capacity(roots.len());
        for (column, root) in roots.into_iter().enumerate() {
            let kind = self.scalars.get(root);
            if matches!(kind, Scalar::Handle(_)) {
                return Err(error(span, "REQUEST cannot transport drawing IDs"));
            }
            let allocation = if lower {
                let element = if kind == Scalar::Missing {
                    Scalar::Float
                } else {
                    kind
                };
                Some((
                    Elements::Scalar(element),
                    limits.get(column).copied().unwrap_or(MAX_LIST_CAPACITY),
                ))
            } else {
                snapshots
                    .iter()
                    .find_map(|&(reg, spec)| (reg == root).then_some(spec))
            };
            let mut result = None;
            for (
                candidate,
                targets::Choice {
                    target,
                    guard,
                    parents,
                },
            ) in targets.iter().enumerate()
            {
                let slot = SLOT_BASE + self.requests.len() as u8;
                self.requests.push(Expression {
                    target: target.clone(),
                    parents: parents.clone(),
                    root,
                    slot,
                    caller_scope,
                    target_scope,
                    isolation: fallible.then_some(first_slot + candidate as u8),
                    receiver: self.ops.len() as Reg,
                    capture,
                    merge,
                    delivery,
                    history_limit,
                    span,
                });
                let current = if let Some((element, capacity)) = allocation {
                    let list = self.growing_list(element, capacity, false, span)?;
                    if lower {
                        if let IrOp::ListQuery {
                            query:
                                Query::Snapshot {
                                    capacity: width, ..
                                },
                            ..
                        } = self.ops[usize::from(root)]
                        {
                            self.reserve_identities(capacity, span)?;
                            self.charge_cells(capacity * width, span)?;
                            let IrOp::List {
                                kind,
                                capacity: cells,
                                grow,
                                ..
                            } = &mut self.ops[usize::from(list)]
                            else {
                                unreachable!()
                            };
                            *kind = Kind::ChildLists { width };
                            *cells += capacity * width;
                            *grow = false;
                        }
                    }
                    let IrOp::List { request, .. } = &mut self.ops[list as usize] else {
                        unreachable!("list allocation")
                    };
                    *request = Some(slot);
                    self.request_loops
                        .record(&self.ops, usize::from(list), &[list], span)?;
                    Binding::List(list)
                } else {
                    let reg = self.emit(IrOp::External(slot), span)?;
                    Binding::Series(self.tag(reg, kind))
                };
                if column == 0 {
                    let receiver = match &current {
                        Binding::List(reg) | Binding::Series(reg) => *reg,
                        _ => unreachable!(),
                    };
                    for (kind, flag) in [
                        (Check::Symbol, symbol_flag),
                        (Check::Timeframe, timeframe_flag),
                    ] {
                        if flag.is_some() {
                            self.request_check(receiver, slot, *guard, kind, flag, span)?;
                        }
                    }
                    if fallible {
                        self.request_check(receiver, slot, *guard, Check::Target, None, span)?;
                    }
                }
                result = Some(if let Some(cond) = *guard {
                    let fallback = match result {
                        Some(previous) => previous,
                        None => {
                            let absent = if allocation.is_some() {
                                Scalar::Missing
                            } else {
                                kind
                            };
                            Binding::Series(self.typed_constant(f64::NAN, absent, span)?)
                        }
                    };
                    self.merge_binding(cond, &current, &fallback, span, key)?
                } else {
                    current
                });
            }
            results.push(match result.expect("a request has at least one target") {
                Binding::Series(r) => Binding::Series(self.received_scalar(r, span)?),
                other => other,
            });
        }
        if !values
            .iter()
            .any(|v| matches!(v, Binding::Array(_) | Binding::Matrix(_) | Binding::Map(_)))
        {
            return self.import_records(records, results, lower, span);
        }
        let mut columns = results.into_iter();
        let ring = |value| match value {
            Some(Binding::List(root)) => root,
            _ => unreachable!("snapshot result requires an imported ring"),
        };
        let fields = values
            .into_iter()
            .map(|value| match value {
                Binding::Matrix(_) => Ok(Binding::Matrix(ring(columns.next()))),
                Binding::Map(_) => Ok(Binding::Map(Map {
                    keys: ring(columns.next()),
                    values: ring(columns.next()),
                })),
                Binding::Array(items) => {
                    let regs = columns
                        .by_ref()
                        .take(items.len())
                        .map(|v| v.scalar(span))
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(Binding::Array(regs.into()))
                }
                _ => Ok(columns.next().expect("one result per request root")),
            })
            .collect::<Result<Vec<_>, FormulaError>>()?;
        self.import_records(records, fields, false, span)
    }

    pub(super) fn request_plans(&self, chart: &[IrOp]) -> Result<(Vec<Plan>, usize), FormulaError> {
        let mut budget = Budget {
            cells: collection_cells(chart),
            ..Default::default()
        };
        let plans = self.requests_for(chart, None, &mut budget)?;
        Ok((plans, budget.cells.saturating_sub(self.lists.cells)))
    }

    // Start from the compacted caller. An external slot reachable only in a
    // child must be evaluated there, never pre-sampled on the chart. A slot
    // used by multiple callers gets independent state in each subtree.
    fn requests_for(
        &self,
        caller: &[IrOp],
        parent: Option<&Target>,
        budget: &mut Budget,
    ) -> Result<Vec<Plan>, FormulaError> {
        let mut plans = Vec::new();
        let mut remaining = active_slots(caller);
        for first in &self.requests {
            if remaining & slot_bit(first.slot) == 0 {
                continue;
            }
            let target = first.target.within(parent);
            let group = self.requests.iter().filter(|r| {
                remaining & slot_bit(r.slot) != 0
                    && r.isolation == first.isolation
                    && r.delivery == first.delivery
                    && r.merge.lookahead() == first.merge.lookahead()
                    && r.merge.first_intrabar() == first.merge.first_intrabar()
                    && r.capture == first.capture
                    && r.history_limit == first.history_limit
                    && r.target.within(parent) == target
            });
            let roots: Vec<_> = group.clone().map(|r| r.root).collect();
            let mut output_regs = roots.clone();
            // Caller-side reconstruction is after capture. Its writes to
            // the same nominal pool cannot supply the target's next bar.
            let mut limits = std::collections::HashMap::new();
            for r in group.clone() {
                limits
                    .entry(r.caller_scope)
                    .or_insert(usize::from(r.receiver));
            }
            let scopes: Vec<_> = group.clone().filter_map(|r| r.target_scope).collect();
            let slots: Vec<_> = group.map(|r| (r.slot, r.merge)).collect();
            let mask = slots.iter().fold(0, |m, &(slot, _)| m | slot_bit(slot));
            remaining &= !mask;
            if budget.path.contains(&mask) {
                return Err(error(
                    first.span,
                    "Cyclic REQUEST dependency through mutable state",
                ));
            }
            if budget.path.len() >= MAX_REQUEST_DEPTH {
                return Err(error(first.span, "REQUEST nesting exceeds 16 levels"));
            }
            budget.contexts += 1;
            if budget.contexts > MAX_TARGETS {
                return Err(error(
                    first.span,
                    "Too many independent REQUEST contexts (maximum 128)",
                ));
            }
            let mut ops = self.ops.clone();
            self.request_bindings.apply(first.capture, &mut ops);
            self.select_discovered_children(&mut ops, Some(&target));
            optimizer::compact_projection(&mut ops, &mut output_regs, &limits, &scopes);
            budget.operations += ops.len()
                + target.rate.as_ref().map_or(0, |r| r.len())
                + target.currency.as_ref().map_or(0, |c| c.len())
                + target.period_expr.as_ref().map_or(0, |expr| expr.len())
                + target.symbol_expr.as_ref().map_or(0, |expr| expr.len());
            if budget.operations > super::MAX_FORMULA_OPS {
                return Err(error(
                    first.span,
                    "Combined REQUEST plans exceed the formula instruction budget",
                ));
            }
            budget.cells = budget.cells.saturating_add(collection_cells(&ops));
            super::lists::check_cells(budget.cells, first.span)?;
            for op in &ops {
                match op {
                    IrOp::Feed(_) => {
                        return Err(error(
                            first.span,
                            "Event data must run on the chart clock, outside request.security",
                        ))
                    }
                    IrOp::External(slot) if slot_bit(*slot) == 0 => {
                        return Err(error(first.span, "REQUEST cannot depend on SERIES"));
                    }
                    _ if drawing(op) => {
                        return Err(error(
                            first.span,
                            "REQUEST cannot depend on drawing objects",
                        ));
                    }
                    _ => {}
                }
            }
            budget.path.push(mask);
            let requests = self.requests_for(&ops, Some(&target), budget)?;
            budget.path.pop();
            let color_palette = if super::colors::needed(&ops) {
                super::colors::Palette::compile(self)
            } else {
                None
            };
            let text_plan = (super::strings::needed(&ops) || super::strings::receives(&requests))
                .then(|| super::strings::Plan::request(self, &roots));
            let output_history = optimizer::histories(&ops, &output_regs);
            let recommended_warmup = output_history
                .iter()
                .map(|h| h.recommended_warmup)
                .max()
                .unwrap_or(1);
            let outputs = slots
                .iter()
                .map(|(slot, _)| IndicatorOutputSchema {
                    key: format!("request_{slot}"),
                    label: String::new(),
                    plot_type: IndicatorPlotType::Hidden,
                    default_color: String::new(),
                    line_width: 1.,
                    line_dash: None,
                    paint: None,
                    plot_style: None,
                    color_by: None,
                })
                .collect();
            let site = self.pine_locations.site(first.span);
            plans.push(Plan {
                target,
                delivery: first.delivery,
                history_limit: first.history_limit,
                slots,
                line: site.line,
                column: site.col,
                program: Arc::new(CompiledFormula {
                    catalog_context: None,
                    feed_requests: Vec::new(),
                    event_data: None,
                    alert_conditions: Vec::new(),
                    mode: self.mode,
                    header: None,
                    discovery: None,
                    ops,
                    output_regs,
                    outputs,
                    output_history,
                    recommended_warmup,
                    params: Vec::new(),
                    requests,
                    text_order: self.text_order(),
                    text_plan,
                    color_palette,
                    band_fill: None,
                    extra_band_fills: Vec::new(),
                    reference_lines: Vec::new(),
                    source_hash: String::new(),
                    object_plan: Default::default(),
                }),
            });
        }
        Ok(plans)
    }
}
