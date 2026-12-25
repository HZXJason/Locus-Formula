//! Admission for the growable tail of one formula clock. Sizes here count
//! f64 slots in one copy, including the second bank for VARIP and records.
use super::Kind;
use crate::formula::parser::lists::BANK_COPIES;
use crate::memory::Reservation;
use std::{
    ops::{Deref, DerefMut},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

pub(super) const INITIAL: usize = 16;
const PAGE: usize = 64 * 1024 / size_of::<f64>();

pub(in crate::formula::runtime) fn banks(kind: Kind) -> usize {
    if matches!(
        kind,
        Kind::Intrabar | Kind::TickReferences(_) | Kind::Records { .. }
    ) {
        2
    } else {
        1
    }
}

#[derive(Default)]
pub(in crate::formula::runtime) struct GrowthPlan {
    initial: usize,
    maximum: usize,
}

impl GrowthPlan {
    // Use the same test for the streaming charge and the physical layout.
    pub(in crate::formula::runtime) fn register(
        &mut self,
        grow: bool,
        capacity: usize,
        kind: Kind,
    ) -> bool {
        if !grow
            || capacity <= 1024
            || !matches!(
                kind,
                Kind::Numbers
                    | Kind::References(_)
                    | Kind::Intrabar
                    | Kind::TickReferences(_)
                    | Kind::Records { .. }
            )
        {
            return false;
        }
        let banks = banks(kind);
        self.initial += INITIAL * banks;
        self.maximum += capacity * banks;
        true
    }

    fn prepaid(&self) -> usize {
        self.initial.next_multiple_of(PAGE).min(self.maximum)
    }

    pub(in crate::formula::runtime) fn initial_bytes(&self) -> usize {
        self.prepaid() * size_of::<f64>() * BANK_COPIES
    }

    pub(super) fn storage(&self, len: usize) -> Cells {
        let prepaid = self.prepaid();
        Cells {
            data: vec![0.; len],
            used: self.initial,
            shared: (prepaid < self.maximum).then(|| {
                Arc::new(Growth {
                    prepaid,
                    maximum: self.maximum,
                    covered: AtomicUsize::new(prepaid),
                    extra: Mutex::new(None),
                })
            }),
            denied: false,
        }
    }
}

// The base reservation covers all fixed storage plus the first page(s).
// Checkpoints and previews share the high-water mark from their creation,
// even if a preview happens to be the first caller to cross a page boundary.
#[derive(Debug)]
struct Growth {
    prepaid: usize,
    maximum: usize,
    covered: AtomicUsize,
    extra: Mutex<Option<Reservation>>,
}

impl Growth {
    fn admit(&self, used: usize) -> bool {
        debug_assert!(used <= self.maximum);
        if used <= self.covered.load(Ordering::Acquire) {
            return true;
        }
        let mut extra = self.extra.lock().unwrap_or_else(|e| e.into_inner());
        if used <= self.covered.load(Ordering::Relaxed) {
            return true;
        }
        let high = used.next_multiple_of(PAGE).min(self.maximum);
        let bytes = (high - self.prepaid) * size_of::<f64>() * BANK_COPIES;
        let result = match extra.as_mut() {
            Some(lease) => lease.resize(bytes),
            None => Reservation::new(bytes).map(|lease| *extra = Some(lease)),
        };
        if result.is_err() {
            return false;
        }
        self.covered.store(high, Ordering::Release);
        true
    }
}

#[derive(Debug, Default, Clone)]
pub(super) struct Cells {
    pub(super) data: Vec<f64>,
    used: usize,
    shared: Option<Arc<Growth>>,
    pub(super) denied: bool,
}

impl Cells {
    pub(super) fn preview(&self) -> Self {
        Self {
            data: Vec::with_capacity(self.data.len()),
            shared: self.shared.clone(),
            ..Default::default()
        }
    }

    pub(super) fn restore(&mut self, live: &Self) {
        self.data
            .reserve_exact(live.data.len().saturating_sub(self.data.len()));
        self.data.clone_from(&live.data);
        self.used = live.used;
        self.denied = false;
    }

    // Called only when a ring changes capacity. A map prepares both sides
    // before changing either, so denial never leaves mismatched spans.
    pub(super) fn admit(&mut self, add: usize, weighted: usize) -> bool {
        let next = self.used + weighted;
        if self.denied || self.shared.as_ref().is_some_and(|s| !s.admit(next)) {
            self.denied = true;
            return false;
        }
        self.used = next;
        // Amortize small expansions across neighbouring rings without
        // doubling the fixed prefix or exceeding already admitted space.
        if self.data.capacity() - self.data.len() < add {
            let spare = self.shared.as_ref().map_or(0, |budget| {
                // A future slot may also need a VARIP or record bank.
                let available = budget.covered.load(Ordering::Relaxed) - next;
                (available / 2).min(PAGE - 1)
            });
            self.data.reserve_exact(add + spare);
        }
        true
    }
}

impl Deref for Cells {
    type Target = [f64];
    fn deref(&self) -> &[f64] {
        &self.data
    }
}

impl DerefMut for Cells {
    fn deref_mut(&mut self) -> &mut [f64] {
        &mut self.data
    }
}
