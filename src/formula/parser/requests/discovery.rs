//! Project chart-clock selectors in dependency order. Once a group has
//! known pairs the same compiler can plan its consumers, including nested
//! expressions, without substituting a provisional value into a selector.
use super::{
    drawing, error, optimizer, Arc, Budget, CompiledFormula, Compiler, Expression, FormulaError,
    IndicatorOutputSchema, IndicatorPlotType, IrOp, Merge, Plan, Reg, Scalar, Span, Target,
    SLOT_BASE,
};
use crate::formula::{
    parser::{strings, BarField, BarStatus, BinaryOp, Literal, MathUnaryOp},
    request::{
        active_slots,
        discovery::{Recipe, Selector},
        slot_bit, MAX_TARGETS,
    },
};

type Probe = (Reg, IrOp, usize);

pub(super) struct ObservedPair {
    pub symbol: String,
    pub interval: String,
    pub currency: Option<String>,
    pub guard: Reg,
    pub parent: Option<Arc<Target>>,
}

impl Expression {
    fn belongs_to(&self, parent: Option<&Target>) -> bool {
        self.parents.is_empty() || self.parents.iter().any(|p| Some(p.as_ref()) == parent)
    }
}

impl Compiler<'_> {
    /// Apply the caller's masks to this projection alone, before CSE and
    /// dependency analysis. Inactive children neither open a feed nor lend
    /// their first-seen timestamp to a sibling.
    pub(super) fn select_discovered_children(&self, ops: &mut [IrOp], parent: Option<&Target>) {
        if self.discovery_masks.is_empty() {
            return;
        }
        for &(reg, ref clock) in &self.discovery_masks {
            if Some(clock.as_ref()) != parent {
                ops[usize::from(reg)] = IrOp::Const(Literal::number(0.));
            }
        }
        let skip = self
            .requests
            .iter()
            .filter(|r| !r.belongs_to(parent))
            .fold(0, |mask, r| mask | slot_bit(r.slot));
        if skip == 0 {
            return;
        }
        for op in ops {
            match op {
                IrOp::External(slot) if skip & slot_bit(*slot) != 0 => {
                    *op = IrOp::Const(Literal::number(f64::NAN));
                }
                IrOp::List { request, .. }
                    if request.is_some_and(|slot| skip & slot_bit(slot) != 0) =>
                {
                    *request = None;
                }
                _ => {}
            }
        }
    }

    pub(in crate::formula::parser) fn discovery_recipe(
        &mut self,
        source: &str,
    ) -> Result<Option<Arc<Recipe>>, FormulaError> {
        if self.discovery_count == 0 {
            return Ok(None);
        }
        if self
            .discovered
            .is_some_and(|c| c.len() != self.discovery_count)
        {
            return Err(FormulaError::new(
                "Mismatched REQUEST discovery sites",
                1,
                1,
            ));
        }
        let mut clocks = std::collections::BTreeMap::<u16, Vec<Probe>>::new();
        for (i, op) in self.ops.iter_mut().enumerate() {
            if let IrOp::Discover { site, scope, .. } = *op {
                clocks
                    .entry(scope)
                    .or_default()
                    .push((i as Reg, *op, usize::from(site)));
                *op = IrOp::Const(Literal::number(0.));
            }
        }
        let Some((_, IrOp::Discover { line, column, .. }, _)) =
            clocks.values().flatten().next().copied()
        else {
            return Ok(None);
        };
        // A caller may need a child result to choose a different request,
        // or an outer selector may determine a child's clock. Resolve the
        // first ready group without substituting placeholder observations.
        for (scope, sites) in clocks {
            if let Some(recipe) = self.discover_on_clock(scope, sites, source)? {
                return Ok(Some(recipe));
            }
        }
        Err(FormulaError::new(
            "Cyclic dynamic REQUEST selection through a request result",
            line as usize,
            column as usize,
        ))
    }

    fn discover_on_clock(
        &self,
        mut scope: u16,
        mut sites: Vec<Probe>,
        source: &str,
    ) -> Result<Option<Arc<Recipe>>, FormulaError> {
        let mut ancestors: Vec<Vec<&Expression>> = Vec::new();
        while scope != 0 {
            let parents = self
                .requests
                .iter()
                .filter(|r| r.target_scope == Some(scope))
                .collect::<Vec<_>>();
            let call = parents
                .first()
                .ok_or_else(|| FormulaError::new("Missing parent of dynamic REQUEST", 1, 1))?;
            if parents.iter().any(|p| p.target.pending()) {
                return Ok(None);
            }
            scope = call.caller_scope;
            ancestors.push(parents);
        }
        let depth = ancestors.len();
        if depth >= super::MAX_REQUEST_DEPTH {
            return Err(FormulaError::new("REQUEST nesting exceeds 16 levels", 1, 1));
        }
        let mut paths = vec![None::<Arc<Target>>];
        for choices in ancestors.iter().rev() {
            let mut next = Vec::new();
            for parent in paths {
                for call in choices.iter().filter(|c| c.belongs_to(parent.as_deref())) {
                    let target = Some(Arc::new(call.target.within(parent.as_deref())));
                    if !next.contains(&target) {
                        if next.len() == MAX_TARGETS {
                            return Err(error(
                                call.span,
                                "Too many parent clocks for dynamic REQUEST",
                            ));
                        }
                        next.push(target);
                    }
                }
            }
            paths = next;
        }
        let project = |roots: &[Probe]| -> Result<_, FormulaError> {
            let mut selectors = Vec::with_capacity(paths.len());
            for path in &paths {
                let mut ops = self.ops.clone();
                let mut regs = Vec::with_capacity(roots.len());
                for &(reg, op, _) in roots {
                    ops[usize::from(reg)] = op;
                    regs.push(reg);
                }
                let mut limits = std::collections::HashMap::new();
                if let Some(parent) = ancestors.first().map(|group| group[0]) {
                    self.request_bindings.apply(parent.capture, &mut ops);
                    limits.insert(parent.caller_scope, usize::from(parent.receiver));
                }
                self.select_discovered_children(&mut ops, path.as_deref());
                optimizer::compact_projection(&mut ops, &mut regs, &limits, &[]);
                if ops.iter().any(|op| matches!(op, IrOp::Feed(_))) {
                    return Err(FormulaError::new(
                        "Event data cannot select a dynamic REQUEST target",
                        1,
                        1,
                    ));
                }
                if active_slots(&ops) != 0 {
                    optimizer::isolate_selector_inputs(&mut ops, &regs);
                }
                if ops.iter().any(drawing) {
                    return Err(FormulaError::new(
                        "Dynamic REQUEST selection cannot depend on drawing objects",
                        1,
                        1,
                    ));
                }
                let mut budget = Budget {
                    cells: super::collection_cells(&ops),
                    contexts: ancestors.len(),
                    ..Default::default()
                };
                let requests = self.requests_for(&ops, path.as_deref(), &mut budget)?;
                if requests.iter().any(|p| {
                    p.target.pending() || p.program.request_targets().any(|(t, _)| t.pending())
                }) {
                    return Ok(None);
                }

                let mut kernel = self.selector_program(ops, regs, requests, true);
                // Replay the ordinary parent feeds, rollups and history limits. Each
                // private wrapper only drives the child clock, never the chart output.
                let lineage = std::iter::successors(path.as_deref(), |clock| clock.parent());
                for (group, target) in ancestors.iter().zip(lineage) {
                    let call = group[0];
                    let site = self.pine_locations.site(call.span);
                    let parent = Plan {
                        target: target.clone(),
                        delivery: call.delivery,
                        history_limit: call.history_limit,
                        slots: vec![(SLOT_BASE, Merge::Close)],
                        line: site.line,
                        column: site.col,
                        program: Arc::new(kernel),
                    };
                    kernel = self.selector_program(
                        vec![IrOp::External(SLOT_BASE)],
                        vec![0],
                        vec![parent],
                        false,
                    );
                }
                selectors.push(Selector {
                    kernel: Arc::new(kernel),
                    parent: path.clone(),
                });
            }
            Ok(Some(selectors))
        };
        // The common case needs only one projection. Split dependent sites
        // only if the group would read an unresolved receiver. A resolved
        // site with zero historical calls is different from an unresolved one.
        let selectors = if let Some(group) = project(&sites)? {
            group
        } else {
            let mut ready = Vec::new();
            for site in &sites {
                if project(std::slice::from_ref(site))?.is_some() {
                    ready.push(*site);
                }
            }
            if ready.is_empty() {
                return Ok(None);
            }
            sites = ready;
            project(&sites)?
                .ok_or_else(|| FormulaError::new("Unresolved dynamic REQUEST inputs", 1, 1))?
        };
        Ok(Some(Arc::new(Recipe {
            selectors,
            depth,
            ready: sites.into_iter().map(|(_, _, site)| site).collect(),
            resolved: self
                .discovered
                .map_or_else(|| vec![None; self.discovery_count], |v| v.to_vec()),
            source: Arc::from(source),
            overrides: self.param_overrides.clone(),
            typed_overrides: self.typed_overrides.cloned().unwrap_or_default(),
            history_menus: self.history_menus.clone(),
        })))
    }

    fn selector_program(
        &self,
        ops: Vec<IrOp>,
        mut output_regs: Vec<Reg>,
        requests: Vec<Plan>,
        selector: bool,
    ) -> CompiledFormula {
        output_regs.truncate(1);
        let output_history = optimizer::histories(&ops, &output_regs);
        let recommended_warmup = output_history[0].recommended_warmup;
        CompiledFormula {
            catalog_context: None,
            mode: self.mode,
            feed_requests: Vec::new(),
            event_data: None,
            alert_conditions: Vec::new(),
            header: None,
            discovery: None,
            requests,
            ops,
            output_regs,
            output_history,
            recommended_warmup,
            outputs: vec![IndicatorOutputSchema {
                key: "selector".into(),
                label: String::new(),
                plot_type: IndicatorPlotType::Hidden,
                default_color: String::new(),
                line_width: 1.,
                line_dash: None,
                paint: None,
                plot_style: None,
                color_by: None,
            }],
            text_order: if selector {
                self.text_order()
            } else {
                Vec::new()
            },
            text_plan: selector.then(|| strings::Plan::request(self, &[])),
            color_palette: if selector {
                super::super::colors::Palette::compile(self)
            } else {
                None
            },
            params: Vec::new(),
            band_fill: None,
            extra_band_fills: Vec::new(),
            reference_lines: Vec::new(),
            source_hash: String::new(),
            object_plan: Default::default(),
        }
    }

    pub(super) fn discover_pairs(
        &mut self,
        symbol: Reg,
        period: Reg,
        currency: Option<Reg>,
        span: Span,
    ) -> Result<Option<Vec<ObservedPair>>, FormulaError> {
        if self.discovery_count >= super::MAX_RESULTS {
            return Err(error(span, "Too many dynamic REQUEST calls"));
        }
        let site = self.discovery_count;
        self.discovery_count += 1;
        let minutes = self.scalars.get(period) != Scalar::Text;
        let Some(keys) = self
            .discovered
            .and_then(|v| v.get(site))
            .and_then(Option::as_ref)
        else {
            let when = self.list_guard(span)?;
            self.emit(
                IrOp::Discover {
                    scope: self.lists.scope,
                    site: site as u8,
                    symbol,
                    period,
                    currency,
                    minutes,
                    when,
                    line: span.line as u32,
                    column: span.col as u32,
                },
                span,
            )?;
            return Ok(None);
        };
        let mut choices = Vec::with_capacity(keys.len());
        let stamp = self.emit(IrOp::Bar(BarField::Time), span)?;
        let history = self.emit(IrOp::Bar(BarField::State(BarStatus::History)), span)?;
        let mut matched = self.emit_const(0., span)?;
        for key in keys {
            let name = self.string_literal(&key.symbol, span)?;
            let tf = if minutes {
                let value: f64 = key
                    .interval
                    .parse()
                    .map_err(|_| error(span, "Invalid minute count"))?;
                if value <= 0. || value.fract() != 0. {
                    return Err(error(span, "REQUEST expects positive whole minutes"));
                }
                self.emit_const(value, span)?
            } else {
                self.string_literal(&key.interval, span)?
            };
            let mut binary = |op, lhs, rhs| self.emit(IrOp::Binary { op, lhs, rhs }, span);
            let symbol_matches = binary(BinaryOp::SymbolEq, symbol, name)?;
            let period_matches = binary(BinaryOp::SymbolEq, period, tf)?;
            let selected = binary(BinaryOp::And, symbol_matches, period_matches)?;
            let selected = if let (Some(src), Some(value)) = (currency, &key.currency) {
                let code = self.string_literal(value, span)?;
                let matches = self.emit(
                    IrOp::Binary {
                        op: BinaryOp::SymbolEq,
                        lhs: src,
                        rhs: code,
                    },
                    span,
                )?;
                self.binary_expr(BinaryOp::And, selected, matches, span)?
            } else {
                selected
            };
            if let Some(parent) = &key.parent {
                self.discovery_masks.push((selected, parent.clone()));
            }
            // A historical close can register the pair. An earlier replay
            // cursor or live update cannot use a later bar's discovery.
            let first = self.emit_const(key.first as f64, span)?;
            let after = self.binary_expr(BinaryOp::Gt, stamp, first, span)?;
            let at = self.binary_expr(BinaryOp::Eq, stamp, first, span)?;
            let registered = self.binary_expr(BinaryOp::And, history, at, span)?;
            let available = self.binary_expr(BinaryOp::Or, after, registered, span)?;
            let guard = self.binary_expr(BinaryOp::And, selected, available, span)?;
            matched = self.binary_expr(BinaryOp::Or, matched, guard, span)?;
            choices.push(ObservedPair {
                symbol: key.symbol.clone(),
                interval: key.interval.clone(),
                currency: key.currency.clone(),
                guard,
                parent: key.parent.clone(),
            });
        }
        let depth = self.branch_path.len();
        for src in [symbol, period].into_iter().chain(currency) {
            let valid = self.emit(
                IrOp::MathUnary {
                    op: MathUnaryOp::Valid,
                    src,
                },
                span,
            )?;
            self.branch_path.push((valid, true));
        }
        self.branch_path.push((matched, false));
        let when = self.list_guard(span)?;
        self.branch_path.truncate(depth);
        let message = self.string_literal(
            "REQUEST context was not accessed on confirmed chart history",
            span,
        )?;
        self.emit(
            IrOp::Raise {
                when,
                reason: super::super::RaiseReason::Message(message),
                scope: self.lists.scope,
                line: span.line as u32,
                column: span.col as u32,
            },
            span,
        )?;
        Ok(Some(choices))
    }
}
