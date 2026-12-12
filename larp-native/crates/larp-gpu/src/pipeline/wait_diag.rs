//! Opt-in PSO critical-path accounting. The queue owns an attempt until publication;
//! each pending lookup borrows that same attempt. Its last owner joins the waiters,
//! including budget misses that returned *before* there was a maker result.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Instant;

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PSO_WAIT_DIAG").as_deref() == Ok("1"))
}

// All stamps (including those from different threads) use this origin, in ns.
fn now() -> u64 {
    static ZERO: OnceLock<Instant> = OnceLock::new();
    ZERO.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Bucket {
    ShaderAcquire,
    ShaderInit,
    ShaderWait,
    ContainerParse,
    StoreDecode,
    PlanParams,
    StateName,
    SerializeRoot,
    CreateRoot,
    WarmProbePending,
    WarmProbeDisk,
    WarmProbeAbsent,
    WarmHitOther,
    WarmMissOther,
    BlobPending,
    BlobDisk,
    BlobAbsent,
    BlobDamaged,
    DriverAccepted,
    DriverRefused,
    DriverNoBlob,
    Residual,
    // Wait-path buckets only.
    BeforeMake,
    AfterPublish,
    UntrackedPhase,
}
use Bucket::*;
type Times = BTreeMap<Bucket, u64>;
type Interval = (u64, u64);

const ROOT_KEYS: usize = 4096;
const DETAILED_WAITS: usize = 8;
const LONG_FRAMES: usize = 64;
const DRAW_KEYS_PER_SUMMARY: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Occurrence {
    Seen(u64),
    Unknown,
}

#[derive(Default)]
struct Seen(HashMap<(usize, blake3::Hash), u64>);
impl Seen {
    fn count(&mut self, device: usize, key: blake3::Hash) -> Occurrence {
        let full = self.0.len() >= ROOT_KEYS;
        match self.0.entry((device, key)) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                *e.get_mut() += 1;
                Occurrence::Seen(*e.get())
            }
            std::collections::hash_map::Entry::Vacant(e) if !full => {
                e.insert(1);
                Occurrence::Seen(1)
            }
            _ => Occurrence::Unknown,
        }
    }
}

#[derive(Debug)]
struct Root {
    key: blake3::Hash,
    occurrence: Occurrence,
    serialize: Interval,
    create: Interval,
}

// A successful make normally has only a few dozen scopes. If that changes,
// never silently attribute a truncated child's time to its enclosing phase.
const PHASE_LIMIT: usize = 128;
struct Phase {
    bucket: Bucket,
    interval: Interval,
    parent: Option<usize>,
}
#[derive(Default)]
struct Phases {
    log: Vec<Phase>,
    top: Option<usize>,
    cut: Option<u64>,
}
impl Phases {
    fn begin(&mut self, bucket: Bucket, start: u64) -> Option<usize> {
        let i = self.log.len();
        if i == PHASE_LIMIT {
            self.cut.get_or_insert(start);
            return None;
        }
        self.log.push(Phase {
            bucket,
            interval: (start, start),
            parent: self.top,
        });
        self.top = Some(i);
        Some(i)
    }
    fn end(&mut self, i: Option<usize>, bucket: Bucket, end: u64) {
        if let Some(i) = i {
            debug_assert_eq!(self.top, Some(i));
            let phase = &mut self.log[i];
            phase.bucket = bucket;
            phase.interval.1 = end;
            self.top = phase.parent;
        }
    }
    /// Intersect *first*, then subtract each child's intersection from its parent.
    /// The non-overlapping buckets partition the wait (not the whole make).
    fn critical_path(&self, make: Interval, wait: Interval) -> (Times, u64) {
        let overlap = |(a, b): Interval| b.min(wait.1).saturating_sub(a.max(wait.0));
        let until = self.cut.unwrap_or(make.1);
        let mut path = Times::new();
        let mut add = |b, ns| {
            if ns != 0 {
                *path.entry(b).or_default() += ns;
            }
        };
        add(BeforeMake, overlap((0, make.0)));
        add(AfterPublish, overlap((make.1, u64::MAX)));
        add(UntrackedPhase, overlap((until, make.1)));
        let mut residual = overlap((make.0, until));
        let mut warm_hit_subset = 0;
        // Reverse entry order visits children before their parent.
        let mut children = [0; PHASE_LIMIT];
        for (i, p) in self.log.iter().enumerate().rev() {
            let ns = overlap((p.interval.0, p.interval.1.min(until)));
            if let Some(parent) = p.parent {
                children[parent] += ns;
            } else {
                residual -= ns;
            }
            add(p.bucket, ns - children[i]);
            if p.bucket == WarmHitOther {
                warm_hit_subset += ns;
            }
        }
        add(Residual, residual);
        (path, warm_hit_subset)
    }
}

#[derive(Default)]
struct Work {
    kind: Option<&'static str>,
    buckets: Times,
    charged: u64,
    phases: Phases,
    serialized: Interval,
    // At most two host makes per attempt (warm probe raced by demand).
    roots: Vec<Root>,
}
thread_local! { static WORK: RefCell<Option<Work>> = const { RefCell::new(None) }; }

/// Scopes can nest (quad initialization calls ordinary shader acquisition; both can
/// parse). Subtract everything children already charged before recording the parent.
pub(super) struct Scope {
    start: Option<(u64, u64, Option<usize>)>,
    bucket: Bucket,
}
pub(super) fn scope(bucket: Bucket) -> Scope {
    let start = if enabled() {
        WORK.with_borrow_mut(|w| {
            w.as_mut().map(|w| {
                let at = now();
                (w.charged, at, w.phases.begin(bucket, at))
            })
        })
    } else {
        None
    };
    Scope { start, bucket }
}
impl Scope {
    pub(super) fn finish_as(mut self, bucket: Bucket) {
        self.bucket = bucket;
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        let Some((before, start, phase)) = self.start else {
            return;
        };
        let end = now();
        WORK.with_borrow_mut(|w| {
            let w = w.as_mut().expect("scope inside maker");
            w.phases.end(phase, self.bucket, end);
            let exclusive = end - start - (w.charged - before);
            *w.buckets.entry(self.bucket).or_default() += exclusive;
            w.charged += exclusive;
            match self.bucket {
                SerializeRoot => w.serialized = (start, end),
                CreateRoot => {
                    if let Some(root) = w.roots.last_mut() {
                        root.create = (start, end);
                    }
                }
                _ => {}
            }
        });
    }
}

pub(super) fn pipeline_kind(kind: &'static str) {
    if enabled() {
        WORK.with_borrow_mut(|w| {
            if let Some(w) = w {
                w.kind = Some(kind);
            }
        });
    }
}

pub(super) fn driver<T, E>(cached: bool, create: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    if !enabled() {
        return create();
    }
    let timer = scope(DriverNoBlob);
    let result = create();
    timer.finish_as(if !cached {
        DriverNoBlob
    } else if result.is_ok() {
        DriverAccepted
    } else {
        DriverRefused
    });
    result
}

pub(super) fn root(device: &crate::d3d12::ID3D12Device, bytes: &[u8]) {
    if !enabled() {
        return;
    }
    use windows::core::Interface;
    record_root(device.as_raw() as usize, bytes);
}

fn record_root(device: usize, bytes: &[u8]) {
    // Host devices live for the process. Do not mix identical bytes on different devices.
    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);
    let key = blake3::hash(bytes);
    let occurrence = SEEN.lock().unwrap().count(device, key);
    WORK.with_borrow_mut(|w| {
        if let Some(w) = w {
            w.roots.push(Root {
                key,
                occurrence,
                serialize: w.serialized,
                create: (0, 0),
            });
        }
    });
}

#[derive(Default)]
pub(super) struct Slot(Mutex<Generations>);
type Shared = Arc<Mutex<Attempt>>;
#[derive(Default)]
struct Generations {
    current: Option<Shared>,
    // Pin the latest publication only while a timestamped ask is travelling to QUEUE.
    // This includes asks that started *before* there was any attempt to reference.
    selecting: usize,
    published: Option<Shared>,
}

pub(super) struct Registration<'a> {
    slot: Option<&'a Slot>,
    start: u64,
}
impl Registration<'_> {
    /// Called under QUEUE, after push/promotion, so a warm release followed by a
    /// new demand make selects the demand generation, not the released pipeline.
    pub(super) fn select(mut self) -> Option<Waiter> {
        let mut g = self.slot.take().unwrap().0.lock().unwrap();
        let attempt = g.current.as_ref().or(g.published.as_ref()).cloned();
        let last = g.unregister();
        drop(g);
        drop(last);
        attempt.map(|attempt| Waiter {
            attempt,
            start: self.start,
        })
    }
}
impl Generations {
    fn unregister(&mut self) -> Option<Shared> {
        self.selecting -= 1;
        if self.selecting == 0 {
            self.published.take()
        } else {
            None
        }
    }
}
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take() {
            let last = slot.0.lock().unwrap().unregister();
            drop(last);
        }
    }
}
struct Attempt {
    key: String,
    id: u64,
    enqueue: u64,
    promoted: Option<u64>,
    claim: Option<(&'static str, u64)>,
    make: u64,
    published: u64,
    work: Work,
    waits: Waits,
}

impl Slot {
    pub(super) fn enqueue(&self, key: &str) {
        if enabled() {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            self.0.lock().unwrap().current = Some(Arc::new(Mutex::new(Attempt {
                key: key.into(),
                id: NEXT.fetch_add(1, Relaxed),
                enqueue: now(),
                promoted: None,
                claim: None,
                make: 0,
                published: 0,
                work: Work::default(),
                waits: Waits::default(),
            })));
        }
    }
    fn update(&self, f: impl FnOnce(&mut Attempt)) {
        if enabled()
            && let Some(a) = self.0.lock().unwrap().current.as_ref()
        {
            f(&mut a.lock().unwrap());
        }
    }
    pub(super) fn promote(&self) {
        self.update(|a| a.promoted = Some(now()));
    }
    pub(super) fn claim(&self, owner: &'static str) {
        self.update(|a| a.claim = Some((owner, now())));
    }
    pub(super) fn make(&self) {
        self.update(|a| {
            WORK.replace(Some(Work::default()));
            a.make = now();
        });
    }
    pub(super) fn publish(&self) {
        if !enabled() {
            return;
        }
        // Sample at publication, not after competing waiters release the timeline lock.
        let published = now();
        let current = {
            let mut g = self.0.lock().unwrap();
            let current = g.current.take();
            if g.selecting != 0 {
                g.published.clone_from(&current);
            }
            current
        };
        if let Some(a) = current {
            let mut a = a.lock().unwrap();
            a.published = published;
            a.work = WORK.take().unwrap_or_default(); // empty on the worker-replacement thread
            let residual = a.published - a.make - a.work.charged;
            a.work.buckets.insert(Residual, residual);
        }
    }
    pub(super) fn begin(&self, pending: impl FnOnce() -> bool) -> Option<Registration<'_>> {
        if !enabled() {
            return None;
        }
        let mut g = self.0.lock().unwrap();
        if !pending() {
            return None;
        }
        g.selecting += 1;
        Some(Registration {
            slot: Some(self),
            start: now(),
        })
    }
}

pub(super) struct Waiter {
    start: u64,
    attempt: Arc<Mutex<Attempt>>,
}
#[derive(Debug)]
struct Wait {
    frame: u64,
    start: u64,
    end: u64,
    miss: bool,
}
const LONG_NS: u64 = 50_000_000;
#[derive(Default)]
struct Waits {
    samples: Vec<Wait>,
    lookups: u64,
    short_count: u64,
    short_ns: u64,
    omitted_qualifying: u64,
    long_threads: u64,
    misses: u64,
    long_frames: BTreeSet<u64>,
    untracked_frame_waits: u64,
}
impl Waits {
    fn push(&mut self, w: Wait) {
        self.lookups += 1;
        let duration = w.end - w.start;
        if duration > LONG_NS {
            self.long_threads += 1;
            if self.long_frames.len() < LONG_FRAMES {
                self.long_frames.insert(w.frame);
            } else if !self.long_frames.contains(&w.frame) {
                self.untracked_frame_waits += 1;
            }
        } else {
            self.short_count += 1;
            self.short_ns += duration;
            if !w.miss {
                return;
            }
        }
        self.misses += u64::from(w.miss);
        if self.samples.len() < DETAILED_WAITS {
            self.samples.push(w);
        } else {
            self.omitted_qualifying += 1;
            // A burst of near-zero budget misses must not crowd out the hitch.
            let shortest = self
                .samples
                .iter_mut()
                .min_by_key(|s| s.end - s.start)
                .unwrap();
            if duration > shortest.end - shortest.start {
                *shortest = w;
            }
        }
    }
}
// Completed waits, thread ns and budget misses. Sample at return rather
// than when the last owner publishes an attempt, which may be frames later.
static COMPLETED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn wait_totals() -> Option<[u64; 3]> {
    enabled().then(|| COMPLETED.each_ref().map(|n| n.load(Relaxed)))
}

impl Waiter {
    pub(super) fn end(self, frame: u64, miss: bool) {
        let end = now();
        COMPLETED[0].fetch_add(1, Relaxed);
        COMPLETED[1].fetch_add(end - self.start, Relaxed);
        COMPLETED[2].fetch_add(u64::from(miss), Relaxed);
        self.attempt.lock().unwrap().waits.push(Wait {
            frame,
            start: self.start,
            end,
            miss,
        });
    }
}

#[derive(Default, Debug)]
struct Summary {
    attempts: u64,
    // Distinct (PSO, attempt, frame), and individual blocked threads.
    waits_over_50ms: u64,
    long_thread_waits: u64,
    budget_misses: u64,
    untracked_frame_waits: u64,
    buckets_ns: Times,
    // (count, serialization ns, creation ns)
    root_first: [u64; 3],
    root_repeated: [u64; 3],
    root_unknown: [u64; 3],
    // Indices follow DrawOutcome in both the detail and overflow counters.
    draw_outcomes: BTreeMap<(String, u64), [u64; 3]>,
    draw_overflow: [u64; 3],
}
static TOTAL: LazyLock<Mutex<Summary>> = LazyLock::new(Default::default);
pub(super) enum DrawOutcome {
    PendingOmitted,
    BaseIssued,
    BaseRejected,
}
pub(super) fn draw(key: String, frame: u64, outcome: DrawOutcome) {
    let mut s = TOTAL.lock().unwrap();
    let k = (key, frame);
    let i = outcome as usize;
    if let Some(counts) = s.draw_outcomes.get_mut(&k) {
        counts[i] += 1;
    } else if s.draw_outcomes.len() < DRAW_KEYS_PER_SUMMARY {
        s.draw_outcomes.entry(k).or_default()[i] += 1;
    } else {
        s.draw_overflow[i] += 1;
    }
}
pub(super) fn summary() {
    let s = std::mem::take(&mut *TOTAL.lock().unwrap());
    if s.attempts != 0 || !s.draw_outcomes.is_empty() {
        tracing::info!(attempts = s.attempts, waits_over_50ms = s.waits_over_50ms,
            long_thread_waits = s.long_thread_waits, budget_misses = s.budget_misses,
            buckets_ns = ?s.buckets_ns, root_first_count_serialize_create_ns = ?s.root_first,
            root_repeated_count_serialize_create_ns = ?s.root_repeated,
            root_unknown_count_serialize_create_ns = ?s.root_unknown, untracked_long_frame_waits = s.untracked_frame_waits,
            pending_omitted_base_issued_base_rejected_by_key_frame = ?s.draw_outcomes, draw_key_overflow = ?s.draw_overflow, "PSO wait summary");
    }
}

struct WaitDetail<'a> {
    wait: &'a Wait,
    root_overlap: [u64; 2],
    path: Times,
    warm_hit_subset: u64,
}
impl std::fmt::Debug for WaitDetail<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wait")
            .field("window", &(self.wait.start, self.wait.end))
            .field("budget_miss", &self.wait.miss)
            .field("critical_path", &self.path)
            .field("root_overlap", &self.root_overlap)
            .field("warm_hit_subset", &self.warm_hit_subset)
            .finish()
    }
}

impl Attempt {
    fn qualifies(&self) -> bool {
        self.published != 0 && !self.waits.samples.is_empty()
    }

    fn join(&self, s: &mut Summary) {
        s.long_thread_waits += self.waits.long_threads;
        s.budget_misses += self.waits.misses;
        s.attempts += 1;
        s.waits_over_50ms += self.waits.long_frames.len() as u64;
        s.untracked_frame_waits += self.waits.untracked_frame_waits;
        for (&bucket, &ns) in &self.work.buckets {
            *s.buckets_ns.entry(bucket).or_default() += ns;
        }
        for r in &self.work.roots {
            let total = match r.occurrence {
                Occurrence::Seen(1) => &mut s.root_first,
                Occurrence::Seen(_) => &mut s.root_repeated,
                Occurrence::Unknown => &mut s.root_unknown,
            };
            total[0] += 1;
            total[1] += r.serialize.1 - r.serialize.0;
            total[2] += r.create.1 - r.create.0;
        }
    }
    fn waits_by_frame(&self) -> BTreeMap<u64, Vec<WaitDetail<'_>>> {
        let mut frames = BTreeMap::<_, Vec<_>>::new();
        for w in &self.waits.samples {
            let overlap = |(a, b): Interval| b.min(w.end).saturating_sub(a.max(w.start));
            let root_overlap = self.work.roots.iter().fold([0, 0], |[s, c], r| {
                [s + overlap(r.serialize), c + overlap(r.create)]
            });
            let (path, warm_hit) = self
                .work
                .phases
                .critical_path((self.make, self.published), (w.start, w.end));
            frames.entry(w.frame).or_default().push(WaitDetail {
                wait: w,
                root_overlap,
                path,
                warm_hit_subset: warm_hit,
            });
        }
        frames
    }
}
impl Drop for Attempt {
    fn drop(&mut self) {
        // Joining at last release, not once per returning thread, also handles a
        // worker that finishes after every budgeted waiter has already left.
        if !self.qualifies() {
            return;
        }
        self.join(&mut TOTAL.lock().unwrap());
        let roots: Vec<_> = self
            .work
            .roots
            .iter()
            .map(|r| (r.key, r.occurrence, r.serialize, r.create))
            .collect();
        tracing::info!(pso = %self.key, attempt = self.id, kind = self.work.kind, enqueue_ns = self.enqueue,
            promotion_ns = ?self.promoted, claim_ns = ?self.claim, make_ns = self.make,
            publish_ns = self.published, short_waits = self.waits.short_count, short_wait_total_ns = self.waits.short_ns,
            samples_omitted = self.waits.lookups - self.waits.samples.len() as u64, qualifying_waits_omitted = self.waits.omitted_qualifying, waiters_by_frame_ns = ?self.waits_by_frame(), buckets_ns = ?self.work.buckets,
            roots_key_count_serialize_create_ns = ?roots, "PSO wait");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_waiter_intersects_nested_phases_and_not_earlier_work() {
        let mut p = Phases::default();
        let warm = p.begin(WarmMissOther, 10);
        let probe = p.begin(WarmProbeAbsent, 12);
        p.end(probe, WarmProbeAbsent, 16);
        p.end(warm, WarmMissOther, 17);
        let init = p.begin(ShaderInit, 18);
        let parse = p.begin(ContainerParse, 20);
        p.end(parse, ContainerParse, 25);
        let decode = p.begin(StoreDecode, 28);
        p.end(decode, StoreDecode, 34);
        p.end(init, ShaderInit, 40);
        let driver = p.begin(DriverNoBlob, 42);
        p.end(driver, DriverNoBlob, 60);
        let (actual, _) = p.critical_path((10, 65), (32, 70));
        assert_eq!(
            actual,
            Times::from([
                (StoreDecode, 2),
                (ShaderInit, 6),
                (DriverNoBlob, 18),
                (Residual, 7),
                (AfterPublish, 5)
            ])
        );
        let (budget, _) = p.critical_path((10, 65), (6, 15));
        assert_eq!(
            budget,
            Times::from([(BeforeMake, 4), (WarmMissOther, 2), (WarmProbeAbsent, 3)])
        );
    }

    #[test]
    fn excess_phases_are_unknown_not_charged_to_parent() {
        let mut p = Phases::default();
        let init = p.begin(ShaderInit, 0);
        for n in 1..=PHASE_LIMIT as u64 {
            let i = p.begin(StoreDecode, n * 2);
            p.end(i, StoreDecode, n * 2 + 1);
        }
        let cut = 2 * PHASE_LIMIT as u64;
        p.end(init, ShaderInit, cut + 10);
        let (actual, _) = p.critical_path((0, cut + 12), (cut - 1, cut + 12));
        assert_eq!(actual, Times::from([(ShaderInit, 1), (UntrackedPhase, 12)]));
    }

    #[test]
    fn bounds_keys_waits_and_frame_detail_without_losing_thread_counts() {
        let mut keys = Seen::default();
        let key = blake3::hash(b"root");
        for d in 0..ROOT_KEYS {
            assert_eq!(keys.count(d, key), Occurrence::Seen(1));
        }
        assert_eq!(keys.count(ROOT_KEYS, key), Occurrence::Unknown);
        assert_eq!(keys.count(ROOT_KEYS, key), Occurrence::Unknown);
        assert_eq!(keys.count(0, key), Occurrence::Seen(2));
        assert_eq!(keys.0.len(), ROOT_KEYS);
        let mut waits = Waits::default();
        for frame in 0..1000 {
            waits.push(Wait {
                frame,
                start: 5,
                end: 15,
                miss: false,
            });
            waits.push(Wait {
                frame,
                start: 0,
                end: LONG_NS + 1,
                miss: true,
            });
        }
        assert_eq!((waits.short_count, waits.short_ns), (1000, 10000));
        assert_eq!((waits.long_threads, waits.misses), (1000, 1000));
        assert_eq!(waits.samples.len(), DETAILED_WAITS);
        assert_eq!(waits.omitted_qualifying, 1000 - DETAILED_WAITS as u64);
        assert_eq!(waits.long_frames.len(), LONG_FRAMES);
        assert_eq!(waits.untracked_frame_waits, 1000 - LONG_FRAMES as u64);
    }

    // Run once with each value of the switch in separate release test processes.
    #[test]
    #[ignore = "per-call recorder microbenchmark"]
    fn probe_cost() {
        fn median_ns(mut f: impl FnMut()) -> f64 {
            let mut times = [0.; 7];
            for t in &mut times {
                let begin = Instant::now();
                for _ in 0..100_000 {
                    f();
                }
                *t = begin.elapsed().as_nanos() as f64 / 100_000.;
            }
            times.sort_by(f64::total_cmp);
            times[3]
        }
        let slot = Slot::default();
        slot.enqueue("cost");
        slot.make();
        slot.publish();
        // Stay below the interval cap, as on a normal make; don't benchmark the overflow path.
        let mut samples = [0.; 101];
        for ns in &mut samples {
            slot.enqueue("cost");
            slot.make();
            let at = Instant::now();
            for _ in 0..32 {
                drop(std::hint::black_box(scope(PlanParams)));
            }
            *ns = at.elapsed().as_nanos() as f64 / 32.;
            slot.publish();
        }
        samples.sort_by(f64::total_cmp);
        let scope_ns = samples[50];
        let lifecycle_ns = median_ns(|| {
            slot.enqueue("0123456789abcdef0123456789abcdef");
            let waiter = slot.begin(|| true).and_then(Registration::select);
            slot.claim("worker");
            slot.make();
            slot.publish();
            if let Some(w) = waiter {
                w.end(1, false);
            }
        });
        let root_key_ns = median_ns(|| {
            if enabled() {
                record_root(1, std::hint::black_box(&[11; 256]));
            }
        });
        eprintln!(
            "PSO recorder single-thread median ns/call: on={} timing_scope={scope_ns:.1} attempt_one_short_waiter={lifecycle_ns:.1} repeated_256B_root_key={root_key_ns:.1}",
            enabled()
        );
    }

    #[test]
    fn switch_off_and_two_waiters_on_one_attempt() {
        // Each case must really initialize the process-wide switch once. Don't
        // mutate the test runner's environment while other tests are running.
        for on in [false, true] {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--nocapture",
                "--ignored",
                "--exact",
                "pipeline::wait_diag::tests::join_fixture",
            ]);
            if on {
                cmd.env("LARP_PSO_WAIT_DIAG", "1");
            } else {
                cmd.env_remove("LARP_PSO_WAIT_DIAG");
            }
            cmd.env("LARP_LOG", "larp_gpu::pipeline::wait_diag=info");
            let output = cmd.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(stderr.contains("PSO wait"), on, "{stderr}");
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    #[ignore = "subprocess fixture for the cached switch"]
    fn join_fixture() {
        larp_core::logging::init();
        let slot = Slot::default();
        slot.enqueue("sample");
        let first = slot.begin(|| true).and_then(Registration::select);
        let second = slot.begin(|| true).and_then(Registration::select);
        slot.promote();
        slot.claim("worker");
        slot.make();
        if std::env::var("LARP_PSO_WAIT_DIAG").as_deref() != Ok("1") {
            assert!(
                first.is_none() && second.is_none() && slot.0.lock().unwrap().current.is_none()
            );
            assert!(wait_totals().is_none());
            assert!(scope(PlanParams).start.is_none());
            slot.publish();
            assert_eq!(TOTAL.lock().unwrap().attempts, 0);
            summary();
            return;
        }
        // One budget miss ends before publication. The other waiter spans the
        // maker and the wake. Both must land in the same attempt and frame.
        std::thread::sleep(std::time::Duration::from_millis(51));
        first.unwrap().end(17, true);
        assert!(matches!(wait_totals(), Some([1, ns, 1]) if ns >= LONG_NS));
        let second = second.unwrap();
        // An invalid container stops at the real parse seam; neither translation nor
        // device creation is required to exercise nested shader acquisition timers.
        let shader = OnceLock::new();
        assert!(
            super::super::timed(&shader, || super::super::untranslated(
                &[],
                "fixture",
                "vertex"
            ))
            .is_none()
        );
        let _: Result<(), ()> = driver(true, || Err(()));
        let _: Result<(), ()> = driver(false, || Ok(()));
        let _: Result<(), ()> = driver(true, || Ok(()));
        for device in [1, 1, 2] {
            drop(scope(SerializeRoot));
            record_root(device, b"serialized-root");
            drop(scope(CreateRoot));
        }
        super::super::blobs::exercise_blob_sources();
        slot.publish();
        let (elapsed, decode) = {
            let a = second.attempt.lock().unwrap();
            assert!(a.promoted.is_some() && a.claim.unwrap().1 <= a.make);
            assert_eq!(a.waits.samples[0].frame, 17);
            for k in [
                ShaderInit,
                DriverAccepted,
                DriverRefused,
                DriverNoBlob,
                BlobDisk,
                BlobAbsent,
                BlobDamaged,
                BlobPending,
                WarmProbeAbsent,
                WarmProbeDisk,
                WarmProbePending,
                WarmHitOther,
            ] {
                assert!(a.work.buckets[&k] > 0);
            }
            (a.published - a.make, a.work.buckets[&ContainerParse])
        };
        assert_eq!(TOTAL.lock().unwrap().attempts, 0);
        let shared = second.attempt.clone();
        second.end(17, false);
        assert!(matches!(wait_totals(), Some([2, ns, 1]) if ns >= 2 * LONG_NS));
        {
            let a = shared.lock().unwrap();
            let waits = a.waits_by_frame();
            assert_eq!(waits[&17].len(), 2);
            assert_eq!(waits[&17][0].root_overlap, [0, 0]); // returned before the roots were made
            assert_eq!(
                waits[&17][1].root_overlap,
                [a.work.buckets[&SerializeRoot], a.work.buckets[&CreateRoot]]
            );
        }
        drop(shared);
        let s = TOTAL.lock().unwrap();
        assert_eq!((s.attempts, s.waits_over_50ms, s.budget_misses), (1, 1, 1));
        assert_eq!(s.long_thread_waits, 2);
        assert_eq!((s.root_first[0], s.root_repeated[0]), (2, 1));
        assert_eq!(
            s.root_first[1] + s.root_repeated[1],
            s.buckets_ns[&SerializeRoot]
        );
        assert_eq!(s.buckets_ns[&ContainerParse], decode);
        assert_eq!(s.buckets_ns.values().sum::<u64>(), elapsed);
        drop(s);
        use super::super::QuadFallback;
        let selected = || QuadFallback(Some(("sample-quad".into(), 17)));
        let pending = || draw("sample".into(), 17, DrawOutcome::PendingOmitted);
        let exercise_outcomes = || {
            pending();
            selected().finish(true); // draw command recorded
            selected().finish(false); // setup failed
            drop(selected()); // early return after preparation
            QuadFallback::default().finish(true); // not a fallback
        };
        exercise_outcomes();
        {
            let mut s = TOTAL.lock().unwrap();
            assert_eq!(s.draw_outcomes[&("sample".into(), 17)], [1, 0, 0]);
            assert_eq!(s.draw_outcomes[&("sample-quad".into(), 17)], [0, 1, 2]);
            s.draw_outcomes.clear();
            s.draw_outcomes
                .extend((0..DRAW_KEYS_PER_SUMMARY).map(|i| ((i.to_string(), 17), [0; 3])));
        }
        exercise_outcomes();
        assert_eq!(TOTAL.lock().unwrap().draw_overflow, [1, 1, 2]);
        super::super::make::published_before_registration();
        super::super::make::cold_registration_race();
        let s = TOTAL.lock().unwrap();
        assert_eq!((s.attempts, s.long_thread_waits), (2, 3));
    }
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
impl Waiter {
    pub(super) fn check_graphics_record(&self) {
        let a = self.attempt.lock().unwrap();
        assert_eq!(a.work.kind, Some("graphics"));
        assert_eq!(a.claim.unwrap().0, "worker");
        assert!(
            a.enqueue <= a.claim.unwrap().1 && a.claim.unwrap().1 <= a.make && a.make < a.published
        );
        let buckets = &a.work.buckets;
        for k in [
            ShaderAcquire,
            SerializeRoot,
            CreateRoot,
            PlanParams,
            StateName,
            BlobAbsent,
            DriverNoBlob,
        ] {
            assert!(buckets[&k] > 0, "{k:?}");
        }
        let root = &a.work.roots[0];
        assert!(
            matches!(root.occurrence, Occurrence::Seen(1..)) && root.serialize.1 <= root.create.0
        );
        assert_eq!(buckets[&SerializeRoot], root.serialize.1 - root.serialize.0);
        assert_eq!(buckets[&CreateRoot], root.create.1 - root.create.0);
        assert_eq!(buckets.values().sum::<u64>(), a.published - a.make);
    }
}
