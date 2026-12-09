//! Compare-result dwords are shared by all flights (and index their fetch
//! tickets). Only `card_done`, after the CPU read, releases a plan's ranges.
use std::collections::VecDeque;
use std::sync::{LazyLock, atomic::{AtomicU64, Ordering::Relaxed}};

pub(super) fn enabled() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("LARP_COMPARE_RING").is_some_and(|v| v == "1"));
    *ON
}

static AVOIDED: AtomicU64 = AtomicU64::new(0);
static TAKEN: AtomicU64 = AtomicU64::new(0);

pub(super) fn report() {
    if enabled() {
        tracing::info!(settles_avoided = AVOIDED.swap(0, Relaxed), settles_taken = TAKEN.swap(0, Relaxed), "compare ring");
    }
}

pub(super) struct Ring {
    capacity: u64,
    next_id: u64,
    // Logical (unwrapped) dword positions. Never pass the oldest live
    // position by more than one revolution, including padding at wrap.
    head: u64,
    live: VecDeque<(u64, u64)>, // (plan id, first logical position)
    linear: u64, // hypothetical linear cursor since last pressure settle
}

impl Ring {
    pub(super) fn new(capacity: u32) -> Self {
        Self { capacity: capacity.into(), next_id: 0, head: 0, live: VecDeque::new(), linear: 0 }
    }

    pub(super) fn begin(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub(super) fn alloc(&mut self, plan: u64, count: u32) -> Option<u32> {
        let count = u64::from(count);
        if count == 0 { return Some(0); }
        if count > self.capacity { return None; }
        if self.linear + count <= self.capacity { self.linear += count; }
        let remaining = self.capacity - self.head % self.capacity;
        let start = if count > remaining { self.head + remaining } else { self.head };
        let end = start + count;
        if self.live.front().is_some_and(|&(_, oldest)| end - oldest > self.capacity) { return None; }
        if self.live.back().is_none_or(|&(id, _)| id != plan) {
            self.live.push_back((plan, start));
        }
        self.head = end;
        Some((start % self.capacity) as u32)
    }

    pub(super) fn done(&mut self, plan: u64) {
        if self.live.front().is_some_and(|&(id, _)| id == plan) {
            self.live.pop_front();
        } else {
            self.live.retain(|&(id, _)| id != plan);
        }
        if self.live.is_empty() { self.head = 0; }
    }

    pub(super) fn no_outstanding_plans(&mut self) { self.linear = 0; }

    fn pressure(&mut self) -> (bool, bool) {
        let low = self.live.front().is_some_and(|&(_, oldest)| (self.head - oldest) * 2 > self.capacity);
        let avoided = !low && self.linear * 2 > self.capacity;
        // Count distinct settle decisions, not every subsequent low check.
        if low || avoided { self.linear = 0; }
        (low, avoided)
    }

    pub(super) fn needs_settle(&mut self) -> bool {
        let (low, avoided) = self.pressure();
        if low { TAKEN.fetch_add(1, Relaxed); }
        if avoided { AVOIDED.fetch_add(1, Relaxed); }
        low
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_contiguous_ranges_and_counts_distinct_avoided_settles() {
        let mut r = Ring::new(10);
        assert_eq!(r.alloc(1, 5), Some(0));
        assert_eq!(r.alloc(2, 4), Some(5));
        r.done(1);
        assert_eq!(r.pressure(), (false, true));
        assert_eq!(r.pressure(), (false, false));
        assert_eq!(r.alloc(3, 5), Some(0));
        assert_eq!(r.alloc(3, 1), None);
    }

    #[test]
    fn full_ring_requires_settle_before_reuse() {
        let mut r = Ring::new(8);
        assert_eq!(r.alloc(1, 2), Some(0));
        assert_eq!(r.alloc(1, 6), Some(2));
        assert_eq!(r.alloc(2, 1), None);
        assert!(r.needs_settle());
        r.done(1);
        assert!(!r.needs_settle());
        assert_eq!(r.alloc(2, 8), Some(0));
    }

    #[test]
    fn out_of_order_read_does_not_release_older_or_younger_plans() {
        let mut r = Ring::new(12);
        for id in 1..=4 { assert_eq!(r.alloc(id, 3), Some((id as u32 - 1) * 3)); }
        r.done(2);
        assert_eq!(r.alloc(5, 1), None);
        r.done(1);
        assert_eq!(r.alloc(5, 6), Some(0));
        r.done(4);
        assert_eq!(r.alloc(6, 1), None);
        r.done(3);
        assert_eq!(r.alloc(6, 6), Some(6));
    }
}
