//! How many lines of one kind a diagnostic may write: the first ones at
//! once, then a few in every period, so that a kind whose first lines are
//! used up in the run's first minutes still has some later. (Run 39's audit
//! wrote its 50 lines a class by 12:29:07, two minutes in, before the world
//! and its cutscenes.)

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `first` lines at once, then `per` in each period of `period_ms`.
/// Counted without a lock: lines from threads at the same moment may go a
/// line or two over.
pub(crate) struct LineCap {
    first: u64,
    per: u64,
    period_ms: u64,
    used: AtomicU64,
    /// The period last written in (+1; 0: none) and the lines in it.
    window: AtomicU64,
    in_window: AtomicU64,
}

impl LineCap {
    pub(crate) const fn new(first: u64, per: u64, period_ms: u64) -> Self {
        LineCap {
            first,
            per,
            period_ms,
            used: AtomicU64::new(0),
            window: AtomicU64::new(0),
            in_window: AtomicU64::new(0),
        }
    }

    /// Whether a line may be written at `now_ms` (`crate::host::now_ms`).
    pub(crate) fn take(&self, now_ms: u64) -> bool {
        if self.used.load(Relaxed) < self.first && self.used.fetch_add(1, Relaxed) < self.first {
            return true;
        }
        if self.per == 0 {
            return false;
        }
        let window = now_ms / self.period_ms.max(1) + 1;
        if self.window.swap(window, Relaxed) != window {
            self.in_window.store(0, Relaxed);
        }
        self.in_window.fetch_add(1, Relaxed) < self.per
    }

    /// Lines written since the start, of those asked for at once
    /// (`first`), for a summary line.
    #[allow(dead_code)]
    pub(crate) fn used(&self) -> u64 {
        self.used.load(Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::LineCap;

    #[test]
    fn the_first_lines_then_a_few_each_period() {
        let cap = LineCap::new(3, 2, 60_000);
        let at = |ms| cap.take(ms);
        assert!(at(0) && at(1) && at(2), "the first three at once");
        assert!(at(3) && at(4), "then two in the period");
        assert!(!at(5) && !at(59_999), "and no more in it");
        assert!(at(60_000) && at(60_001), "two in the next");
        assert!(!at(60_002));
        // A period with no line asked for does not carry its lines over.
        assert!(at(300_000) && at(300_001) && !at(300_002));
    }

    #[test]
    fn none_after_the_first_without_a_period_share() {
        let cap = LineCap::new(2, 0, 1000);
        assert!(cap.take(0) && cap.take(0));
        assert!(!cap.take(0) && !cap.take(5000));
    }
}
