//! Bind data-dependent request names before opening subscriptions. The
//! discovery kernel runs only the original selector dependencies, including
//! guards, state and loop controls. Its values are never chart outputs.
use super::{CompiledFormula, FormulaError, FormulaStreamingIndicator, SymbolLookup, MAX_TARGETS};
use crate::model::{Bar, SessionKind, SymbolId, Timeframe};
use crate::{IndicatorSpec, StreamingIndicator};
use std::{collections::HashMap, sync::Arc};

#[derive(Debug)]
pub(in crate::formula) struct Selector {
    pub kernel: Arc<CompiledFormula>,
    pub parent: Option<Arc<super::Target>>,
}

#[derive(Debug)]
pub(in crate::formula) struct Recipe {
    pub source: Arc<str>,
    pub overrides: HashMap<String, f64>,
    pub typed_overrides: HashMap<String, crate::formula::ParamValue>,
    pub history_menus: std::collections::HashSet<(usize, usize)>,
    pub selectors: Vec<Selector>,
    pub depth: usize,
    pub ready: Vec<usize>,
    pub resolved: Vec<Option<Vec<Key>>>,
}

#[derive(Debug, Clone)]
pub(in crate::formula) struct Key {
    pub symbol: String,
    pub interval: String,
    pub currency: Option<String>,
    pub first: i64,
    pub parent: Option<Arc<super::Target>>,
}

pub(in crate::formula) fn observe(
    keys: &mut Vec<Key>,
    name: &str,
    interval: &str,
    currency: Option<&str>,
    time: i64,
) -> Result<(), &'static str> {
    if name.len() > 512 || interval.len() > 32 || currency.is_some_and(|c| c.len() > 32) {
        return Err("Dynamic REQUEST name, interval or currency exceeds the input limit");
    }
    if !keys
        .iter()
        .any(|k| k.symbol == name && k.interval == interval && k.currency.as_deref() == currency)
    {
        if keys.len() >= MAX_TARGETS {
            return Err("Dynamic REQUEST exceeds the 128-context limit");
        }
        keys.push(Key {
            symbol: name.to_owned(),
            interval: interval.to_owned(),
            currency: currency.map(str::to_owned),
            first: time,
            parent: None,
        });
    }
    Ok(())
}

fn selector_at(
    mut kernel: &mut FormulaStreamingIndicator,
    depth: usize,
) -> Option<&mut FormulaStreamingIndicator> {
    for _ in 0..depth {
        // A disabled or optional missing parent has no child clock.
        kernel = &mut kernel.requests.first_mut()?.engine;
    }
    Some(kernel)
}

impl CompiledFormula {
    /// Whether historical selector evaluation must determine concrete targets
    /// before this program can be instantiated.
    pub fn needs_request_discovery(&self) -> bool {
        self.discovery.is_some()
    }

    /// The host binds these inputs with the normal market history planner.
    /// Each returned selector has only fully planned inputs.
    pub fn request_discovery_inputs(&self) -> impl Iterator<Item = Arc<Self>> + '_ {
        self.discovery
            .iter()
            .flat_map(|recipe| recipe.selectors.iter())
            .filter(|s| !s.kernel.requests.is_empty())
            .map(|s| s.kernel.clone())
    }

    /// Share a binding only for the complete source and parameter bits.
    /// A saved short hash alone is not an identity for a selector program.
    pub fn same_request_recipe(&self, other: &Self) -> bool {
        let (Some(a), Some(b)) = (&self.discovery, &other.discovery) else {
            return false;
        };
        Arc::ptr_eq(a, b)
            || (a.source == b.source
                && a.typed_overrides == b.typed_overrides
                && a.overrides.len() == b.overrides.len()
                && a.overrides.iter().all(|(key, value)| {
                    b.overrides
                        .get(key)
                        .is_some_and(|v| v.to_bits() == value.to_bits())
                }))
    }

    /// Supply only confirmed history in chart order. A trailing live bar is
    /// not allowed to register a new feed. The original cached plan remains
    /// reusable across different charts and historical windows.
    pub fn discover_requests(
        self: &Arc<Self>,
        symbol: &SymbolId,
        timeframe: Timeframe,
        session: Option<SessionKind>,
        lookup: &SymbolLookup<'_>,
        confirmed: &[Bar],
        closed_chart: bool,
    ) -> Result<Arc<Self>, FormulaError> {
        self.discover_request_stage(
            symbol,
            timeframe,
            session,
            lookup,
            confirmed,
            closed_chart,
            &|_| Err("The selector needs a request source".into()),
            &|| false,
        )
    }

    /// Resolve one dependency layer. Every pass fills at least one empty
    /// entry. A bounded request graph therefore always terminates, including
    /// the case where no historical bar selected a particular call.
    #[allow(clippy::too_many_arguments)] // A staged resolver takes borrowed host callbacks.
    pub fn discover_request_stage(
        self: &Arc<Self>,
        symbol: &SymbolId,
        timeframe: Timeframe,
        session: Option<SessionKind>,
        lookup: &SymbolLookup<'_>,
        confirmed: &[Bar],
        closed_chart: bool,
        resolve: &super::Resolver<'_>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Arc<Self>, FormulaError> {
        let Some(recipe) = &self.discovery else {
            return Ok(self.clone());
        };
        let mut keys = recipe.resolved.clone();
        for &site in &recipe.ready {
            keys[site] = Some(Vec::new());
        }
        for projection in &recipe.selectors {
            let spec = IndicatorSpec::Custom {
                formula_id: "__selector".into(),
                formula_hash: self.source_hash.clone(),
                params: Default::default(),
                typed_params: Vec::new(),
                warmup_bars: projection.kernel.recommended_warmup,
            };
            let mut kernel = FormulaStreamingIndicator::with_chart_info(
                spec,
                projection.kernel.clone(),
                Some((symbol, timeframe)),
                session,
                lookup,
                resolve,
            )?;
            let mut observed = vec![Vec::new(); recipe.resolved.len()];
            if let Some(selector) = selector_at(&mut kernel, recipe.depth) {
                selector.discovery_keys = Some(observed);
                if cancelled()
                    || !kernel.commit_snapshot(confirmed, closed_chart, cancelled, &mut |_| {})
                    || cancelled()
                {
                    return Err(FormulaError::new("REQUEST history scan interrupted", 1, 1));
                }
                let selector = selector_at(&mut kernel, recipe.depth).expect("same bound clocks");
                if let Some(issue) = selector.runtime_error() {
                    return Err(issue.error.clone());
                }
                observed = selector.discovery_keys.take().expect("selector catalog");
            }
            for &site in &recipe.ready {
                let registered = keys[site].as_mut().expect("ready site");
                if registered.len() + observed[site].len() > MAX_TARGETS {
                    return Err(FormulaError::new(
                        "Dynamic REQUEST exceeds the 128-context limit across parent clocks",
                        1,
                        1,
                    ));
                }
                registered.extend(observed[site].drain(..).map(|mut key| {
                    key.parent = projection.parent.clone();
                    key
                }));
            }
        }
        let (program, _) = crate::formula::parser::compile_for_history(
            &recipe.source,
            &recipe.overrides,
            &recipe.typed_overrides,
            true,
            &[],
            Some(&keys),
            recipe.history_menus.clone(),
        )?;
        Ok(Arc::new(program))
    }
}
