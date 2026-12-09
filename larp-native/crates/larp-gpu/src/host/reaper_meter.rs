//! Observe accepted reaper work through the end of its drop (the same lifetime
//! as the byte budget). One entry is one ReleaseEntry, not one COM reference:
//! its erased payload may itself be a collection. Nothing here decides routing.
use std::collections::VecDeque;
use std::sync::{
    Mutex,
    atomic::{AtomicI64, AtomicU64, Ordering::Relaxed},
};
use std::time::Instant;

pub(super) static METER: Meter = Meter::new();

pub(super) struct Meter {
    // Without timing, a fast receiver can finish before try_send returns.
    // Signed outstanding counts let the two updates commute in that case.
    outstanding: [AtomicI64; 2],
    peak: [AtomicU64; 2],
    // Only touched in detail mode. Timed sends append in channel order; the
    // single worker removes the head after destruction, never under this lock.
    pending: Mutex<VecDeque<Instant>>,
    drops: [AtomicU64; 3], // worker entries, fallback batches, synchronous entries
    ns: [AtomicU64; 3],
}

impl Meter {
    const fn new() -> Self {
        Self {
            outstanding: [const { AtomicI64::new(0) }; 2],
            peak: [const { AtomicU64::new(0) }; 2],
            pending: Mutex::new(VecDeque::new()),
            drops: [const { AtomicU64::new(0) }; 3],
            ns: [const { AtomicU64::new(0) }; 3],
        }
    }

    pub(super) fn send<E>(
        &self,
        n: usize,
        bytes: usize,
        timed: bool,
        send: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        let mut pending = timed.then(|| self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        let at = timed.then(Instant::now);
        send()?;
        if let (Some(q), Some(at)) = (&mut pending, at) {
            q.push_back(at);
        }
        for (i, amount) in [n, bytes].into_iter().enumerate() {
            let prev = self.outstanding[i].fetch_add(amount as i64, Relaxed);
            self.peak[i].fetch_max(prev.max(0) as u64 + amount as u64, Relaxed);
        }
        Ok(())
    }

    pub(super) fn finished(&self, n: usize, bytes: usize, timed: bool) {
        let mut pending = timed.then(|| self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(q) = &mut pending {
            q.pop_front();
        }
        for (gauge, amount) in self.outstanding.iter().zip([n, bytes]) {
            gauge.fetch_sub(amount as i64, Relaxed);
        }
    }

    pub(super) fn worker_drop<T>(&self, work: T, n: usize, timed: bool) {
        let start = timed.then(Instant::now);
        drop(work);
        self.record(0, n, elapsed(start));
    }

    pub(super) fn sync_drop<T>(&self, work: T, n: usize, fallback: bool) {
        let start = crate::slow_frame::enabled().then(Instant::now);
        drop(work);
        let ns = elapsed(start);
        self.record_sync(n, fallback, ns);
    }

    pub(super) fn sync_release<T>(&self, work: T, n: usize, fallback: bool, watermark: Option<u64>) {
        let start = Instant::now();
        drop(work);
        let elapsed = start.elapsed();
        crate::wait_diag::released(elapsed, fallback, watermark);
        self.record_sync(n, fallback, crate::slow_frame::enabled().then_some(elapsed.as_nanos() as u64));
    }

    fn record_sync(&self, n: usize, fallback: bool, ns: Option<u64>) {
        self.record(2, n, ns);
        if fallback {
            self.record(1, 1, ns);
        }
    }

    fn record(&self, i: usize, count: usize, ns: Option<u64>) {
        self.drops[i].fetch_add(count as u64, Relaxed);
        if let Some(ns) = ns {
            self.ns[i].fetch_add(ns, Relaxed);
        }
    }

    fn sample(&self, now: Option<Instant>) -> Sample {
        let oldest_us = now
            .and_then(|now| {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .front()
                    .map(|&t| now.saturating_duration_since(t).as_micros() as u64)
            })
            .unwrap_or(0);
        Sample {
            queued: self
                .outstanding
                .each_ref()
                .map(|n| n.load(Relaxed).max(0) as u64),
            peak: self.peak.each_ref().map(|n| n.load(Relaxed)),
            timed: now.is_some(),
            oldest_us,
            drops: self.drops.each_ref().map(|n| n.load(Relaxed)),
            ns: self.ns.each_ref().map(|n| n.load(Relaxed)),
        }
    }
}

fn elapsed(start: Option<Instant>) -> Option<u64> {
    start.map(|t| t.elapsed().as_nanos() as u64)
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Sample {
    queued: [u64; 2],
    peak: [u64; 2],
    timed: bool,
    oldest_us: u64,
    drops: [u64; 3],
    ns: [u64; 3],
}

impl Sample {
    pub(crate) fn now() -> Self {
        METER.sample(crate::slow_frame::enabled().then(Instant::now))
    }

    // Gauges are instantaneous; peaks are lifetime high-water marks. Durations
    // and drop counts span this presenter’s census or slow-frame interval.
    pub(crate) fn line(self, previous: Self) -> String {
        let [entries, bytes] = self.queued;
        let [peak_entries, peak_bytes] = self.peak;
        let [worker, fallback, sync] = std::array::from_fn(|i| self.drops[i] - previous.drops[i]);
        let [worker_us, fallback_us, sync_us] =
            std::array::from_fn(|i| (self.ns[i] - previous.ns[i]) / 1000);
        format!(
            "reaper_queued_entries={entries} reaper_queued_bytes={bytes} reaper_peak_entries={peak_entries} reaper_peak_bytes={peak_bytes} reaper_timed={} reaper_oldest_us={} reaper_worker_drops={worker} reaper_worker_us={worker_us} reaper_fallbacks={fallback} reaper_fallback_us={fallback_us} sync_drops={sync} sync_drop_us={sync_us}",
            u8::from(self.timed),
            self.oldest_us
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc::sync_channel, time::Duration};

    #[test]
    fn full_channel_is_not_queued_and_oldest_follows_the_fifo() {
        let m = Meter::new();
        let (tx, rx) = sync_channel(2);
        for (n, b) in [(2, 20), (3, 5)] {
            m.send(n, b, true, || tx.try_send((n, b))).unwrap();
        }
        assert!(
            m.send(100, 1000, true, || tx.try_send((100, 1000)))
                .is_err()
        );
        let oldest = m.pending.lock().unwrap()[0];
        let second = m.pending.lock().unwrap()[1];
        let now = second + Duration::from_secs(2);
        let s = m.sample(Some(now));
        assert_eq!(s.queued, [5, 25]);
        assert_eq!(s.peak, s.queued);
        assert_eq!(s.oldest_us, (now - oldest).as_micros() as u64);
        for (left, age) in [([3, 5], 2_000_000), ([0, 0], 0)] {
            let (n, b) = rx.recv().unwrap();
            m.worker_drop((), n, true);
            m.finished(n, b, true);
            let s = m.sample(Some(now));
            assert_eq!(s.queued, left);
            assert_eq!(s.peak, [5, 25]);
            assert_eq!(s.oldest_us, age);
        }
        assert_eq!(m.sample(Some(now)).drops, [5, 0, 0]);
    }

    #[test]
    fn interval_sums_nanoseconds_before_converting_to_microseconds() {
        let m = Meter::new();
        for i in 0..3 {
            m.record(i, 1, Some(900));
        }
        let before = m.sample(None);
        for i in 0..3 {
            for _ in 0..3 {
                m.record(i, 1, Some(600));
            }
        }
        let line = m.sample(None).line(before);
        for field in ["reaper_worker_us", "reaper_fallback_us", "sync_drop_us"] {
            let expected = format!("{field}=1");
            assert!(line.split_whitespace().any(|kv| kv == expected), "{line}");
        }
    }

    #[test]
    fn fallback_is_a_subset_of_caller_drops_and_reports_interval_work() {
        let m = Meter::new();
        m.sync_drop((), 3, true);
        let before = m.sample(None);
        m.sync_drop((), 7, false);
        m.sync_drop((), 2, true);
        let after = m.sample(None);
        assert_eq!(after.drops, [0, 2, 12]);
        let line = after.line(before);
        assert!(line.contains(" reaper_fallbacks=1 "), "{line}");
        assert!(line.contains(" sync_drops=9 "), "{line}");
    }
}
