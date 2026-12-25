//! Admission for estimated formula state and temporary column buffers.
//! This is not a cap on the application's resident memory.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static IN_USE: AtomicUsize = AtomicUsize::new(0);
pub(crate) const BUDGET_BUSY: &str = "Formula working set limit exceeded";
pub(crate) const LIMIT: usize = 240 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct Reservation(usize);

impl Reservation {
    pub(crate) fn new(bytes: usize) -> Result<Self, &'static str> {
        let mut reservation = Self(0);
        reservation.resize(bytes)?;
        Ok(reservation)
    }
    pub(crate) fn resize(&mut self, bytes: usize) -> Result<(), &'static str> {
        if bytes > self.0 {
            let extra = bytes - self.0;
            IN_USE
                .try_update(Relaxed, Relaxed, |n| {
                    n.checked_add(extra).filter(|&n| n <= LIMIT)
                })
                .map_err(|_| "Formula working set limit exceeded")?;
        } else {
            IN_USE.fetch_sub(self.0 - bytes, Relaxed);
        }
        self.0 = bytes;
        Ok(())
    }
    pub(crate) fn bytes(&self) -> usize {
        self.0
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        IN_USE.fetch_sub(self.0, Relaxed);
    }
}
