//! Fence-complete release-only traffic. No completion actions enter the
//! worker. Backlog and in-worker entries share *one* hard byte/entry budget.
use super::{ReleaseEntry, ReaperBatch, REAPER_BYTE_BUDGET, REAPER_METER};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Instant;

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_RELEASE_BATCHES").is_some_and(|v| v == "1"))
}

// FINISHED alone is too early on the synchronous path: the readbacks,
// fence writes and generic retirement callbacks may not have run yet.
#[derive(Default)]
struct Fence {
    settled: u64,
    landing: usize,
    high: u64,
    waiting: Vec<ReleaseEntry>,
}
static FENCE: LazyLock<Mutex<Fence>> = LazyLock::new(Default::default);

impl Fence {
    fn enqueue(&mut self, e: ReleaseEntry) -> Option<ReleaseEntry> {
        if e.0 <= self.settled { Some(e) } else { self.waiting.push(e); None }
    }
    fn begin(&mut self, stamp: u64) { self.landing += 1; self.high = self.high.max(stamp); }
    fn end(&mut self) -> Vec<ReleaseEntry> {
        self.landing -= 1;
        if self.landing != 0 { return Vec::new(); }
        self.settled = self.high;
        let (ready, waiting) = std::mem::take(&mut self.waiting).into_iter().partition(|e| e.0 <= self.settled);
        self.waiting = waiting;
        ready
    }
}

pub(super) fn retire(stamp: u64, bytes: usize, object: impl Send + 'static) {
    let entry = FENCE.lock().unwrap_or_else(|e| e.into_inner()).enqueue((stamp, bytes, Box::new(object)));
    super::RETIREMENTS[usize::from(entry.is_none())].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Some(e) = entry { offer(vec![e]); }
}

fn complete(fence: &Mutex<Fence>, stamp: u64, ordered: impl FnOnce()) -> Vec<ReleaseEntry> {
    fence.lock().unwrap_or_else(|e| e.into_inner()).begin(stamp);
    ordered(); // no lock held; a destructor can itself retire another reference
    fence.lock().unwrap_or_else(|e| e.into_inner()).end()
}
pub(super) fn land(stamp: u64, ordered: impl FnOnce()) -> Vec<ReleaseEntry> {
    let done = complete(&FENCE, stamp, ordered);
    let frontier = FENCE.lock().unwrap_or_else(|e| e.into_inner()).settled;
    SETTLED.fetch_max(frontier, std::sync::atomic::Ordering::Release);
    done
}
static SETTLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(super) fn settled() -> u64 { SETTLED.load(std::sync::atomic::Ordering::Acquire) }
pub(super) fn waiting() -> usize { FENCE.lock().unwrap_or_else(|e| e.into_inner()).waiting.len() }

const CHUNK: usize = 256;
const CHUNK_BYTES: usize = 4 << 20;
const HARD: usize = 64 * CHUNK;

#[derive(Default)]
struct Lane {
    ready: VecDeque<(Instant, ReleaseEntry)>,
    // Both gauges include messages being destroyed by the receiver.
    entries: usize,
    bytes: usize,
    ready_bytes: usize,
    messages: usize,
    hard_inline: u64,
    blocked: bool,
    fallback_active: bool,
}
static LANE: LazyLock<Mutex<Lane>> = LazyLock::new(Default::default);
impl Lane {
    fn reserve(&mut self, at: Instant, e: ReleaseEntry) -> Result<(), ReleaseEntry> {
        if self.entries >= HARD || (self.entries != 0 && self.bytes.saturating_add(e.1) > REAPER_BYTE_BUDGET) {
            self.hard_inline += 1;
            return Err(e);
        }
        self.entries += 1;
        self.bytes += e.1;
        self.ready_bytes += e.1;
        self.ready.push_back((at, e));
        Ok(())
    }

    fn pump(&mut self, flush: bool, mut send: impl FnMut(usize, Vec<ReleaseEntry>) -> Result<(), Vec<ReleaseEntry>>) {
        while !self.blocked && self.messages < 64 && let Some((at, _)) = self.ready.front() {
            // Wake an idle worker immediately. While it is busy coalesce
            // caught-up, one-at-a-time retirements into the next message.
            if !flush && self.messages != 0 && self.ready.len() < CHUNK && self.ready_bytes < CHUNK_BYTES { break; }
            let oldest = *at;
            let mut chunk = Vec::new();
            let mut bytes = 0;
            while let Some((_, e)) = self.ready.front() {
                // An indivisible allocation >4 MiB travels alone, never
                // alongside another entry and never above the hard bound.
                if chunk.len() == CHUNK || (!chunk.is_empty() && bytes + e.1 > CHUNK_BYTES) { break; }
                bytes += e.1;
                chunk.push(self.ready.pop_front().unwrap().1);
            }
            if let Err(chunk) = send(bytes, chunk) {
                for e in chunk.into_iter().rev() { self.ready.push_front((oldest, e)); }
                self.blocked = true;
            } else {
                self.messages += 1;
                self.ready_bytes -= bytes;
            }
        }
    }
    fn finished(&mut self, count: usize, bytes: usize) {
        self.messages -= 1;
        self.entries -= count;
        self.bytes -= bytes;
        self.blocked = false;
    }
}

fn send(bytes: usize, batch: Vec<ReleaseEntry>) -> Result<(), Vec<ReleaseEntry>> {
    let Some(tx) = super::reaper_tx() else { worker_gone(); return Err(batch) };
    let timed = crate::slow_frame::enabled();
    let msg: ReaperBatch = (bytes, batch, timed, true);
    REAPER_METER.send(msg.1.len(), bytes, timed, || tx.try_send(msg)).map_err(|e| match e {
        std::sync::mpsc::TrySendError::Full(m) => m.1,
        std::sync::mpsc::TrySendError::Disconnected(m) => { worker_gone(); m.1 },
    })
}

static NO_WORKER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn worker_gone() {
    if !NO_WORKER.swap(true, std::sync::atomic::Ordering::AcqRel) {
        tracing::warn!("release reaper unavailable; pacing settled releases on the caller");
    }
}

// No thread creation or channel on the failure path. Only one caller drains;
// re-entrant destructors append to it. Do not lose the last partial chunk
// just because there won't be a subsequent submit or retry tick.
fn fallback() {
    if !NO_WORKER.load(std::sync::atomic::Ordering::Acquire) { return; }
    let mut lane = LANE.lock().unwrap_or_else(|e| e.into_inner());
    if lane.fallback_active { return; }
    lane.fallback_active = true;
    while !lane.ready.is_empty() {
        let chunk = lane.fallback_chunk();
        let n = chunk.len();
        let bytes = chunk.iter().map(|e| e.1).sum::<usize>();
        drop(lane);
        let watermark = chunk.iter().map(|e| e.0).max();
        REAPER_METER.sync_release(chunk, n, true, watermark);
        std::thread::sleep(std::time::Duration::from_millis(1));
        lane = LANE.lock().unwrap_or_else(|e| e.into_inner());
        lane.entries -= n;
        lane.bytes -= bytes;
    }
    lane.fallback_active = false;
}

impl Lane {
    fn fallback_chunk(&mut self) -> Vec<ReleaseEntry> {
        let mut bytes = 0usize;
        let mut chunk = Vec::new();
        while let Some((_, e)) = self.ready.front() {
            if chunk.len() == CHUNK || (!chunk.is_empty() && bytes.saturating_add(e.1) > CHUNK_BYTES) { break; }
            bytes += e.1;
            chunk.push(self.ready.pop_front().unwrap().1);
        }
        self.ready_bytes -= bytes;
        chunk
    }
}

pub(super) fn offer(entries: Vec<ReleaseEntry>) {
    let mut entries = entries.into_iter().peekable();
    while entries.peek().is_some() {
        let now = Instant::now();
        let mut lane = LANE.lock().unwrap_or_else(|e| e.into_inner());
        let mut rejected = Vec::new();
        for entry in entries.by_ref().take(CHUNK) {
            if let Err(e) = lane.reserve(now, entry) { rejected.push(e); }
        }
        lane.pump(false, send);
        drop(lane);
        fallback();
        if !rejected.is_empty() {
            let n = rejected.len();
            let watermark = rejected.iter().map(|e| e.0).max();
            REAPER_METER.sync_release(rejected, n, true, watermark);
        }
    }
}
pub(super) fn retry() {
    let mut lane = LANE.lock().unwrap_or_else(|e| e.into_inner());
    lane.blocked = false;
    lane.pump(true, send);
    drop(lane);
    fallback();
}
pub(super) fn finished(n: usize, bytes: usize) {
    let mut lane = LANE.lock().unwrap_or_else(|e| e.into_inner());
    lane.finished(n, bytes);
    lane.pump(false, send);
    drop(lane);
    fallback();
}

// Attribute the actual COM destructor on its executing thread, not the
// enqueue time on the thread that happened to evict the reference.
#[derive(Default, Clone)]
pub(crate) struct Detail {
    cap_ns: BTreeMap<String, u64>,
    backlog_us: u64,
    hard: u64,
}
static CAP_NS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
thread_local! { static THREAD: String = {
    let t = std::thread::current(); format!("{}-{:?}", t.name().unwrap_or("thread"), t.id())
}; }

pub(super) struct TimedRelease<T> { pub object: Option<T>, pub cap: bool, pub site: crate::wait_diag::Site }
impl<T> Drop for TimedRelease<T> {
    fn drop(&mut self) {
        let at = Instant::now();
        drop(self.object.take());
        let elapsed = at.elapsed();
        crate::wait_diag::record(elapsed, self.site);
        if self.cap && crate::slow_frame::enabled() {
            let ns = elapsed.as_nanos() as u64;
            THREAD.with(|thread| {
                let mut times = CAP_NS.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(total) = times.get_mut(thread) { *total += ns; }
                else if times.len() < 128 { times.insert(thread.clone(), ns); }
                else { *times.entry("other".into()).or_default() += ns; }
            });
        }
    }
}
impl Detail {
    pub(crate) fn now() -> Self {
        let cap_ns = CAP_NS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let lane = LANE.lock().unwrap_or_else(|e| e.into_inner());
        Self { cap_ns, backlog_us: lane.ready.front().map_or(0, |(t, _)| t.elapsed().as_micros() as u64), hard: lane.hard_inline }
    }
    pub(crate) fn line(&self, before: &Self) -> String {
        let times: Vec<_> = self.cap_ns.iter().filter_map(|(name, total)| {
            let ns = total - before.cap_ns.get(name).copied().unwrap_or_default();
            (ns != 0).then(|| format!("{name}={}", ns / 1000))
        }).collect();
        format!("cap_drop_us=[{}] release_backlog_oldest_us={} release_hard_inline={}", times.join(","), self.backlog_us, self.hard - before.hard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering::SeqCst}};
    struct Count(Arc<AtomicUsize>);
    impl Drop for Count { fn drop(&mut self) { self.0.fetch_add(1, SeqCst); } }
    fn entry(bytes: usize, count: &Arc<AtomicUsize>) -> ReleaseEntry { (1, bytes, Box::new(Count(count.clone()))) }

    #[test]
    fn release_waits_for_ordered_callbacks_even_if_fence_has_signalled() {
        let count = Arc::new(AtomicUsize::new(0));
        let f = Mutex::new(Fence::default());
        assert!(f.lock().unwrap().enqueue(entry(1, &count)).is_none());
        let done = complete(&f, 1, || {
            // Re-entrant retirement while processing the completion action.
            assert!(f.lock().unwrap().enqueue(entry(1, &count)).is_none());
            // A concurrent/recursive burial cannot publish this stamp early.
            assert!(complete(&f, 2, || {}).is_empty());
            assert_eq!(count.load(SeqCst), 0);
        });
        assert_eq!(done.len(), 2);
        drop(done);
        assert!(f.lock().unwrap().enqueue(entry(1, &count)).is_some());
        assert_eq!(count.load(SeqCst), 3);
    }

    #[test]
    fn unavailable_worker_yields_bounded_chunks_including_the_last_partial_chunk() {
        let count = Arc::new(AtomicUsize::new(0));
        let mut lane = Lane::default();
        for _ in 0..=CHUNK { assert!(lane.reserve(Instant::now(), entry(1, &count)).is_ok()); }
        lane.pump(true, |_, batch| Err(batch));
        assert_eq!(lane.fallback_chunk().len(), CHUNK);
        assert_eq!(lane.fallback_chunk().len(), 1);
        assert_eq!(lane.ready_bytes, 0);
        assert_eq!(count.load(SeqCst), CHUNK + 1);
    }

    #[test]
    fn oversize_allocation_travels_alone_even_at_a_settled_stamp() {
        let count = Arc::new(AtomicUsize::new(0));
        let mut lane = Lane::default();
        assert!(lane.reserve(Instant::now(), entry(REAPER_BYTE_BUDGET + 1, &count)).is_ok());
        let mut sent = vec![];
        lane.pump(false, |_, batch| { sent.push(batch); Ok(()) });
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].len(), 1);
        assert_eq!(count.load(SeqCst), 0);
        assert_eq!(lane.hard_inline, 0);
    }

    #[test]
    fn caught_up_singletons_coalesce_behind_a_busy_worker() {
        let count = Arc::new(AtomicUsize::new(0));
        let mut lane = Lane::default();
        let mut worker = Vec::new();
        for _ in 0..CHUNK {
            assert!(lane.reserve(Instant::now(), entry(1, &count)).is_ok());
            lane.pump(false, |_, batch| { worker.push(batch); Ok(()) });
        }
        assert_eq!(worker.len(), 1);
        assert_eq!(count.load(SeqCst), 0);
        drop(worker.pop());
        lane.finished(1, 1);
        lane.pump(false, |_, batch| { worker.push(batch); Ok(()) });
        assert_eq!(worker[0].len(), CHUNK - 1);
    }

    #[test]
    fn rejection_retains_work_through_retry_and_destruction_under_both_limits() {
        let at = Instant::now();
        for (limit, bytes) in [(HARD, 0), (64, 1 << 20)] {
            let count = Arc::new(AtomicUsize::new(0));
            let mut lane = Lane::default();
            for _ in 0..limit { assert!(lane.reserve(at, entry(bytes, &count)).is_ok()); }
            lane.pump(true, |_, batch| Err(batch));
            assert_eq!(lane.ready.len(), limit);
            assert_eq!(count.load(SeqCst), 0, "full channel dropped inline");
            lane.blocked = false;
            let mut worker = Vec::new();
            lane.pump(true, |b, chunk| {
                assert!(b <= CHUNK_BYTES && chunk.len() <= CHUNK);
                worker.push(chunk);
                Ok(())
            });
            assert!(lane.ready.is_empty());
            assert_eq!(lane.entries, limit, "receiver still holds these");
            assert!(lane.reserve(at, entry(bytes, &count)).is_err());
            assert_eq!(lane.hard_inline, 1);
            assert_eq!(count.load(SeqCst), 1);
            for batch in worker {
                let n = batch.len();
                drop(batch);
                lane.finished(n, bytes * n);
            }
            assert!(lane.reserve(at, entry(bytes, &count)).is_ok());
            assert_eq!(count.load(SeqCst), 1 + limit);
        }
    }
}
