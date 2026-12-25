//! Share immutable instructions between active chart and rule instances.
//! A cache hit must compare the complete source and normalized parameter bits.
//! The short hash used in saved indicator references is not a unique key.
use super::{compile_formula, CompiledFormula, FormulaError};
use crate::series::{IndicatorParamSchema, IndicatorParamType};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Default)]
pub(super) struct Params {
    pub legacy: Vec<(String, f64)>,
    pub typed: super::TypedParams,
}
type Raw = HashMap<String, serde_json::Value>;

struct Entry {
    source: Box<str>,
    values: Params,
    program: Weak<CompiledFormula>,
}

// At most 32 bounded source strings. Never keep any window state or programs
// alive on behalf of the cache. Stale entries disappear on the next insertion.
const LIMIT: usize = 32;
static ACTIVE: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

fn value(p: &IndicatorParamSchema, raw: &Raw) -> f64 {
    if matches!(p.param_type, IndicatorParamType::Select) {
        // Resolve a workspace name or a local study's index once. Pass an
        // existing plan code through for validation against the current source.
        let options = p.options.as_deref().unwrap_or_default();
        let code = |v: &serde_json::Value| {
            if let Some(name) = v.as_str() {
                return options
                    .iter()
                    .find(|o| o.value == name)
                    .map(|o| super::parser::enum_member_code(&o.value) as f64);
            }
            let number = v.as_f64().filter(|n| n.fract() == 0. && *n >= 0.)?;
            if number >= super::parser::MEMBER_CODE_BASE as f64 {
                Some(number)
            } else {
                options
                    .get(number as usize)
                    .map(|o| super::parser::enum_member_code(&o.value) as f64)
            }
        };
        return raw
            .get(&p.key)
            .and_then(code)
            .or_else(|| code(&p.default_value))
            .unwrap_or(0.);
    }
    let x = raw
        .get(&p.key)
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite())
        .unwrap_or_else(|| p.default_value.as_f64().unwrap_or(0.0))
        .clamp(
            p.min.unwrap_or(f64::NEG_INFINITY),
            p.max.unwrap_or(f64::INFINITY),
        );
    if matches!(p.param_type, IndicatorParamType::Int) {
        x.round()
    } else {
        (x * 1e6).round() / 1e6
    }
}

fn canonical(program: &CompiledFormula, raw: &Raw) -> Result<Params, FormulaError> {
    if program.params.iter().any(|p| p.input.is_some()) {
        if raw.iter().any(|(key, value)| {
            value.get("$locus").is_some() && !program.params.iter().any(|p| p.key == *key)
        }) {
            return Err(FormulaError::new(
                "Saved INPUT was removed or renamed. Update the input keys",
                1,
                1,
            ));
        }
        let typed = program
            .params
            .iter()
            .map(|p| super::inputs::normalize(p, raw.get(&p.key)).map(|v| (p.key.clone(), v)))
            .collect::<Result<Vec<_>, _>>()?;
        super::inputs::validate_size(&typed)?;
        Ok(Params {
            typed,
            ..Default::default()
        })
    } else {
        if raw.values().any(|v| v.get("$locus").is_some()) {
            return Err(FormulaError::new(
                "Saved inputs no longer match this formula. Supply the current input schema",
                1,
                1,
            ));
        }
        let legacy = program
            .params
            .iter()
            .map(|p| (p.key.clone(), value(p, raw)))
            .collect();
        Ok(Params {
            legacy,
            ..Default::default()
        })
    }
}

fn lookup(
    entries: &VecDeque<Entry>,
    source: &str,
    values: &Params,
) -> Option<Arc<CompiledFormula>> {
    entries.iter().rev().find_map(|entry| {
        if entry.source.as_ref() != source || entry.values.typed != values.typed {
            return None;
        }
        let bits = |p: &(String, f64)| p.1.to_bits();
        entry
            .values
            .legacy
            .iter()
            .map(bits)
            .eq(values.legacy.iter().map(bits))
            .then(|| entry.program.upgrade())
            .flatten()
    })
}

pub(super) fn schema(source: &str) -> Result<Arc<CompiledFormula>, FormulaError> {
    // The schema, parameter order and catalog layout are independent of
    // effective values. A live instance is a reusable schema for this source.
    let active = ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .rev()
        .filter(|entry| entry.source.as_ref() == source)
        .find_map(|entry| entry.program.upgrade());
    match active {
        Some(program) => Ok(program),
        None => compile_formula(source, &HashMap::new()).map(Arc::new),
    }
}

pub(super) fn resolve(
    source: &str,
    raw: &Raw,
    schema: Arc<CompiledFormula>,
) -> Result<(Arc<CompiledFormula>, Params), FormulaError> {
    let params = canonical(&schema, raw)?;
    let lookup_active = || {
        lookup(
            &ACTIVE.lock().unwrap_or_else(|e| e.into_inner()),
            source,
            &params,
        )
    };
    if let Some(program) = lookup_active() {
        return Ok((program, params));
    }
    let program = if params.legacy.is_empty() && params.typed.is_empty() {
        schema
    } else {
        let numeric = params
            .legacy
            .iter()
            .cloned()
            .chain(
                params
                    .typed
                    .iter()
                    .filter_map(|(k, v)| v.number().map(|x| (k.clone(), x))),
            )
            .collect();
        let typed = params.typed.iter().cloned().collect();
        let (specialized, _) = super::parser::compile_for_history(
            source,
            &numeric,
            &typed,
            true,
            &[],
            None,
            Default::default(),
        )?;
        // The editor and all instances share one layout and one set of
        // literal IDs. Varying strings and colors use the per-point wire.
        if specialized.object_plan != schema.object_plan {
            return Err(FormulaError::new(
                "INPUT changes drawing layout. Add LIMIT or use fixed bounds and a conditional drawing",1,1));
        }
        Arc::new(specialized)
    };
    let mut entries = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    entries.retain(|e| e.program.strong_count() > 0);
    if let Some(existing) = lookup(&entries, source, &params) {
        return Ok((existing, params));
    }
    if entries.len() == LIMIT {
        entries.pop_front();
    }
    entries.push_back(Entry {
        source: source.into(),
        values: params.clone(),
        program: Arc::downgrade(&program),
    });
    Ok((program, params))
}
