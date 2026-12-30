//! Holding back slow work while results keep arriving.

use std::time::{Duration, Instant};

/// Long enough that the work takes a small share of the time, even for a
/// folder with a million entries.
const INTERVAL: Duration = Duration::from_millis(500);

/// Decides when work that keeps falling due is done, so that it can't take
/// time away from the scan and the keys. Ask on every update: held back work
/// falls due later even if nothing else changes.
pub(crate) struct Pace {
    pending: bool,
    last_done: Instant,
}

impl Pace {
    pub(crate) fn new() -> Self {
        Self {
            pending: false,
            last_done: Instant::now(),
        }
    }

    /// Whether to do the work now. `changed` tells that there is new work, and
    /// `hurry` that it can't wait.
    pub(crate) fn is_due(&mut self, changed: bool, hurry: bool) -> bool {
        self.pending |= changed;
        let due = self.pending && (hurry || self.last_done.elapsed() >= INTERVAL);
        if due {
            self.done();
        }
        due
    }

    /// Notes that the work was done without asking.
    pub(crate) fn done(&mut self) {
        *self = Self::new();
    }
}
