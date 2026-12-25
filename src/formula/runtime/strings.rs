//! Text handles are internal to one formula clock. The literal prefix keeps
//! its original IDs. Dynamic IDs can be reused only between complete events,
//! after a reachability pass. A point owns its text, never an arena handle.
use super::{CompiledFormula, OpState};
use crate::formula::parser::strings::{Op, Plan, Value, MAX_BYTES};
use crate::series::{IndicatorPoint, IndicatorValues};
use std::{collections::HashMap, sync::Arc};

const SLOTS: usize = 16384;
const BYTES: usize = 1024 * 1024;
// A preview reads committed IDs and writes into its own bounded dictionary.
const EVENT_IDS: usize = SLOTS;
// One charge covers the live dictionary and up to three checkpoints.
const COPIES: usize = 4;
const PAGE: usize = 64 * 1024;
pub(super) const INITIAL_BUDGET: usize = COPIES * PAGE;
pub(super) const BUDGET: usize = COPIES * (SLOTS * 128 + BYTES);

/// The first page is in the engine's admission charge. Grow the shared
/// high-water reservation only when expanding beyond that page. Reclaiming
/// a text handle does not release the underlying vector or hash capacity.
#[derive(Default, Debug, Clone)]
struct Growth {
    pages: usize,
    lease: Option<Arc<std::sync::Mutex<crate::memory::Reservation>>>,
    denied: Option<&'static str>,
}

impl Growth {
    fn admit(&mut self, slots: usize, bytes: usize) -> bool {
        if self.denied.is_some() {
            return false;
        }
        let required = (slots * 128 + bytes).div_ceil(PAGE).saturating_sub(1);
        if required <= self.pages {
            return true;
        }
        let quantity = required * INITIAL_BUDGET;
        debug_assert!(quantity + INITIAL_BUDGET <= BUDGET);
        let result = if let Some(shared) = &self.lease {
            let mut lease = shared.lock().unwrap_or_else(|e| e.into_inner());
            if lease.bytes() >= quantity {
                Ok(())
            } else {
                lease.resize(quantity)
            }
        } else {
            crate::memory::Reservation::new(quantity)
                .map(|lease| self.lease = Some(Arc::new(std::sync::Mutex::new(lease))))
        };
        match result {
            Ok(()) => {
                self.pages = required;
                true
            }
            Err(reason) => {
                self.denied = Some(reason);
                false
            }
        }
    }
}
// A finite, exact negative integer well outside ordinary prices, timestamps,
// literals and drawing handles. Only STRING-typed instructions dereference it.
const BASE: f64 = -4503599627370496.;
// Geometry is ephemeral. It never enters the persistent string dictionary,
// its byte quota, or the reachable-set scan. Only the output Arc survives.
const PATH_BASE: f64 = BASE - 2. * SLOTS as f64;

fn index(id: f64) -> Option<usize> {
    let slot = BASE - id;
    (slot >= 0. && slot < (SLOTS + EVENT_IDS) as f64 && slot.fract() == 0.).then_some(slot as usize)
}

#[derive(Default, Debug, Clone)]
pub(super) struct Arena {
    growth: Growth,
    paths: Vec<Arc<str>>,
    slots: Vec<Option<Arc<str>>>,
    ids: HashMap<Arc<str>, usize>,
    free: Vec<usize>,
    bytes: usize,
    changed: usize,
    allocated: usize,
}

impl Arena {
    fn get(&self, i: usize) -> Option<&Arc<str>> {
        self.slots.get(i)?.as_ref()
    }

    fn insert(&mut self, text: &str) -> Option<usize> {
        if let Some(&i) = self.ids.get(text) {
            return Some(i);
        }
        if self.bytes + text.len() > BYTES || self.ids.len() >= SLOTS {
            return None;
        }
        let slots = self.slots.len() + usize::from(self.free.is_empty());
        if !self.growth.admit(slots, self.bytes + text.len()) {
            return None;
        }
        let i = self.free.pop().unwrap_or_else(|| {
            self.slots.push(None);
            self.slots.len() - 1
        });
        self.bytes += text.len();
        self.changed += 1;
        self.allocated += text.len();
        let text: Arc<str> = text.into();
        self.slots[i] = Some(text.clone());
        self.ids.insert(text, i);
        Some(i)
    }

    pub(super) fn collect(
        &mut self,
        states: &[OpState],
        windows: &[super::windows::Window],
        cells: impl Iterator<Item = f64>,
    ) {
        if self.changed < 1024
            && self.allocated < BYTES / 4
            && self.ids.len() < SLOTS * 3 / 4
            && self.bytes < BYTES * 3 / 4
        {
            return;
        }
        self.changed = 0;
        self.allocated = 0;
        let mut live = vec![false; self.slots.len()];
        let mut mark = |v| {
            if let Some(i) = index(v).filter(|&i| i < live.len()) {
                live[i] = true;
            }
        };
        for state in states.iter().chain(windows.iter().map(|w| &w.inner)) {
            Self::trace(state, &mut mark);
        }
        // Include drawing rows, record fields and unconfirmed VARIP storage.
        // Numeric cells with matching bits can only delay reclamation.
        cells.for_each(mark);
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if !live[i] {
                if let Some(s) = slot.take() {
                    self.bytes -= s.len();
                    self.ids.remove(&s);
                    self.free.push(i);
                }
            }
        }
    }

    fn trace(state: &OpState, mark: &mut impl FnMut(f64)) {
        match state {
            OpState::OnCall { inner, .. } => Self::trace(inner, mark),
            OpState::Held(x) | OpState::Previous(x) | OpState::External(x) => mark(*x),
            OpState::Intrabar { committed, current } => {
                mark(*committed);
                mark(*current);
            }
            OpState::RingBuf(ring) => ring.buf.iter().copied().for_each(mark),
            _ => {}
        }
    }
}

pub(super) struct Frame<'a> {
    pub(super) diagnostics: super::FormulaDiagnostics,
    pub(super) events: Option<&'a mut crate::formula::alerts::Draft>,
    pub(super) fault: Option<Arc<super::FormulaRuntimeError>>,
    pub(super) in_repeat: bool,
    repeated_paths: usize,
    pub(super) request_failures: Vec<super::super::request::Failure>,
    pub(super) invalid_requests: super::super::request::InvalidRequests,
    pub(super) discovery_keys: Option<&'a mut [Vec<super::super::request::discovery::Key>]>,
    program: &'a CompiledFormula,
    // Immutable previews overlay a small local arena on the committed state.
    // Accepted ticks and closes intern directly into the session.
    base: Option<&'a Arena>,
    writes: Option<&'a mut Arena>,
}

impl<'a> Frame<'a> {
    pub(super) fn new(
        program: &'a CompiledFormula,
        base: Option<&'a Arena>,
        mut writes: Option<&'a mut Arena>,
    ) -> Self {
        if let Some(arena) = writes.as_mut() {
            arena.paths.clear();
        }
        Self {
            diagnostics: Default::default(),
            fault: None,
            in_repeat: false,
            repeated_paths: 0,
            request_failures: Vec::new(),
            invalid_requests: Default::default(),
            discovery_keys: None,
            events: None,
            program,
            base,
            writes,
        }
    }

    pub(super) fn allocation_error(&self) -> Option<&'static str> {
        self.writes.as_deref()?.growth.denied
    }

    pub(super) fn dynamic(&self, id: f64) -> Option<&Arc<str>> {
        if id >= 0. {
            let plan = self.program.text_plan.as_ref()?;
            return plan
                .literals
                .get(id as usize)
                .filter(|_| id >= plan.shared_count as f64);
        }
        if id <= PATH_BASE {
            return self
                .writes
                .as_deref()
                .or(self.base)?
                .paths
                .get((PATH_BASE - id) as usize);
        }
        let i = index(id)?;
        let offset = self.base.map_or(0, |b| b.slots.len());
        if i < offset {
            self.base?.get(i)
        } else {
            self.writes.as_ref()?.get(i - offset)
        }
    }

    pub(super) fn read(&self, id: f64) -> Option<&str> {
        if id < 0. {
            self.dynamic(id).map(AsRef::as_ref)
        } else if id.is_finite() {
            self.program
                .text_plan
                .as_ref()?
                .literals
                .get(id as usize)
                .map(AsRef::as_ref)
        } else {
            None
        }
    }

    fn intern(&mut self, plan: &Plan, s: &str) -> Option<f64> {
        if let Some(&id) = plan.ids.get(s) {
            return Some(id as f64);
        }
        if let Some(&i) = self.base.and_then(|a| a.ids.get(s)) {
            return Some(BASE - i as f64);
        }
        let offset = self.base.map_or(0, |b| b.slots.len());
        let i = self.writes.as_mut()?.insert(s)?;
        Some(BASE - (offset + i) as f64)
    }

    // Child clocks export owned UTF-8 through IndicatorPoint. Resolve
    // with the same literal-prefix and quota rules as local operations.
    pub(super) fn import(&mut self, value: &str) -> f64 {
        let Some(plan) = self.program.text_plan.as_ref() else {
            return f64::NAN;
        };
        self.intern(plan, value).unwrap_or(f64::NAN)
    }

    fn shared(&self, id: f64) -> Option<Arc<str>> {
        if id < 0. {
            self.dynamic(id).cloned()
        } else if id.is_finite() {
            self.program
                .text_plan
                .as_ref()?
                .literals
                .get(id as usize)
                .cloned()
        } else {
            None
        }
    }

    pub(super) fn split(&mut self, value: f64, separator: f64, dst: &mut [f64]) -> Option<usize> {
        let plan = self.program.text_plan.as_ref()?;
        let (s, sep) = (self.shared(value)?, self.shared(separator)?);
        let mut n = 0;
        for part in crate::formula::parser::strings::parts(&s, &sep) {
            *dst.get_mut(n)? = self.intern(plan, part)?;
            n += 1;
        }
        Some(n)
    }

    // Path metadata travels in the existing sparse UTF-8 row channel, so
    // replay, prefix splicing and memory admission follow ordinary events.
    pub(super) fn path(&mut self, coords: &[f64]) -> Option<f64> {
        let data = serde_json::to_string(coords).ok()?;
        if data.len() > crate::formula::parser::objects::MAX_PATH_BYTES {
            return None;
        }
        if self.in_repeat {
            // Include snapshots taken before a later operand rejects an edit.
            self.repeated_paths += data.len() + size_of::<Arc<str>>();
            if self.repeated_paths > crate::formula::parser::objects::MAX_PATH_BYTES {
                return None;
            }
        }
        self.store_geometry(data.into())
    }

    pub(super) fn path_overflow(&self) -> bool {
        self.repeated_paths > crate::formula::parser::objects::MAX_PATH_BYTES
    }

    pub(super) fn store_geometry(&mut self, data: Arc<str>) -> Option<f64> {
        let paths = &mut self.writes.as_mut()?.paths;
        let id = PATH_BASE - paths.len() as f64;
        paths.push(data);
        Some(id)
    }

    pub(super) fn join(
        &mut self,
        values: impl Iterator<Item = f64>,
        separator: f64,
        numeric: bool,
    ) -> Option<f64> {
        let plan = self.program.text_plan.as_ref()?;
        let sep = self.read(separator)?;
        let mut result = String::new();
        for (i, value) in values.enumerate() {
            let formatted;
            let part = if numeric {
                let Value::Text(s) = Op::Number.eval(value, None, &[], |_| None)? else {
                    unreachable!("number produces text")
                };
                formatted = s;
                &formatted
            } else {
                self.read(value)?
            };
            let gap = if i > 0 { sep } else { "" };
            if result.len() + gap.len() + part.len() > MAX_BYTES {
                return None;
            }
            result.push_str(gap);
            result.push_str(part);
        }
        self.intern(plan, &result)
    }

    pub(super) fn eval(&mut self, op: Op, x: f64, y: Option<f64>, registers: &[f64]) -> f64 {
        let plan = self
            .program
            .text_plan
            .as_ref()
            .expect("text instruction plan");
        match op.evaluate(x, y, |id| self.read(id), plan, registers) {
            Some(Value::Numeric(v)) => v,
            Some(Value::Text(s)) => self.intern(plan, &s).unwrap_or(f64::NAN),
            None => f64::NAN,
        }
    }

    pub(super) fn compare(&self, x: f64, y: f64) -> std::cmp::Ordering {
        let count = self.program.text_order.len() as f64;
        if x >= 0. && y >= 0. && x < count && y < count {
            let rank = |v: f64| {
                self.program
                    .text_order
                    .get(v as usize)
                    .copied()
                    .unwrap_or(usize::MAX)
            };
            return rank(x).cmp(&rank(y));
        }
        let key = |v| self.read(v).filter(|s| !s.is_empty());
        key(x)
            .is_none()
            .cmp(&key(y).is_none())
            .then_with(|| key(x).cmp(&key(y)))
    }

    pub(super) fn attach(&self, mut point: IndicatorPoint) -> IndicatorPoint {
        let Some(plan) = &self.program.text_plan else {
            return point;
        };
        let mut texts = Vec::new();
        for &(slot, ref gates) in &plan.slots {
            if let Some(s) = self.dynamic(point.values[slot]) {
                // Never send an unused message for a disabled drawing event.
                let shown = gates.is_empty()
                    || gates
                        .iter()
                        .any(|gate| super::is_truthy(gate.value(&point)));
                let values: &mut [f64] = match &mut point.values {
                    IndicatorValues::Failed(_) => unreachable!("no text on a failed bar"),
                    IndicatorValues::WithLists { .. } => {
                        unreachable!("attach text before collections")
                    }
                    IndicatorValues::Inline(v) => v,
                    IndicatorValues::Wide(v) | IndicatorValues::WithText { values: v, .. } => v,
                };
                values[slot] = if shown { -1. } else { f64::NAN };
                if shown {
                    texts.push((slot as u8, s.clone()));
                }
            }
        }
        if !texts.is_empty() {
            point.values = IndicatorValues::WithText {
                values: point.as_slice().into(),
                texts: texts.into_boxed_slice(),
            };
        }
        point
    }
}
