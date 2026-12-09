//! Progress counters shared between the threads doing a phase and the one reporting it.

use std::sync::atomic::{AtomicU64, Ordering};

/// How far a phase is: `done` out of `total` units (bytes, features, ...). Cheap to update from
/// many threads.
#[derive(Debug, Default)]
pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
}

impl Progress {
    #[must_use]
    pub fn new(total: u64) -> Self {
        Self {
            done: AtomicU64::new(0),
            total: AtomicU64::new(total),
        }
    }

    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }

    /// Raises `done` to `n` when it is below (for positions reached out of order).
    pub fn reach(&self, n: u64) {
        self.done.fetch_max(n, Ordering::Relaxed);
    }

    pub fn set_total(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }

    /// `(done, total)`.
    pub fn get(&self) -> (u64, u64) {
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }
}
