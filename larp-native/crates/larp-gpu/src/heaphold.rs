//! The streamed textures' heaps held a while after D3D12 Memory Allocator
//! lets them go (larp #1181).
//!
//! The allocator gives a heap of its pools back to the driver the moment its
//! last piece goes, when its pool has an empty heap already
//! (`d3d12ma/D3D12MemAlloc.cpp` `BlockVector::Free`), and the driver then
//! unmaps the heap's addresses. A texture destroyed in a heap that stays
//! leaves its memory mapped: a late read of it returns bytes (the next
//! texture's, or its own). A read after the heap went faults, and the device
//! is removed. A run with the released textures held a minute
//! (`crate::hold`) lost the device to a shader read 108 s after a heap of
//! 64 MiB went, with every texture it had held destroyed by then
//! (`session-scratchpad-2026-12-06/crash-0835/fault-QU3v8O.txt`).
//!
//! So every heap a streamed texture is placed in is known here, with a
//! reference of its own ([`placed`]): the allocator's release then leaves
//! the heap alive, its memory mapped. A look now and then
//! ([`sweep`], at the submitting thread's sweep) finds the heaps whose only
//! reference is this one, the ones the allocator let go, and holds them for
//! [`Settings::hold_ms`] before letting them go to `crate::host::retire`:
//! oldest first, when older than the hold time, when the bytes held pass
//! the cap, and enough of them when the card's use plus the reserve passes
//! the target (`crate::cardmem::pressed`). A heap the allocator has is
//! not counted: its reference here costs nothing.
//!
//! `LARP_HOLD_HEAPS_S` (default 600) and `LARP_HOLD_HEAPS_MB` (default 1024,
//! at most a sixteenth of the target unless given) set the time and the
//! cap; either at 0 turns this off. `LARP_HOLD_RELEASED_S=0` does not: the
//! two are apart.
//!
//! `LARP_TRACE_HEAPS=1` traces each heap, so that a fault in one can be
//! matched to one texture ([`trace_placed`]): with the hold off too (a heap
//! is then let go at the first look that finds it alone). Off, it costs a
//! test of a flag per texture placed and released.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::d3d12::{D3D12_RESOURCE_DESC, ID3D12Heap, ID3D12Object, ID3D12Resource};
use windows::core::Interface;

use crate::hold::{Charge, Queue, Why};

/// The hold's time and cap for heaps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    pub(crate) hold_ms: u64,
    pub(crate) cap: u64,
    pub(crate) cap_given: bool,
}

pub(crate) const DEFAULT_S: u64 = 600;
pub(crate) const DEFAULT_MB: u64 = 1024;

impl Settings {
    /// From `LARP_HOLD_HEAPS_S` and `LARP_HOLD_HEAPS_MB` (junk reads as the
    /// default).
    pub(crate) fn from(seconds: Option<&str>, mb: Option<&str>) -> Settings {
        let parse = |v: Option<&str>| v.and_then(|v| v.trim().parse::<u64>().ok());
        let given_mb = parse(mb);
        Settings {
            hold_ms: parse(seconds).unwrap_or(DEFAULT_S).min(1 << 20) * 1000,
            cap: given_mb.unwrap_or(DEFAULT_MB).min(1 << 24) << 20,
            cap_given: given_mb.is_some(),
        }
    }

    pub(crate) fn on(&self) -> bool {
        self.hold_ms > 0 && self.cap > 0
    }

    /// The cap in force with the card's target `target`: the cap given, or
    /// the default no larger than a sixteenth of the target.
    pub(crate) fn cap_for(&self, target: Option<u64>) -> u64 {
        match target {
            Some(target) if !self.cap_given => self.cap.min(target / 16),
            _ => self.cap,
        }
    }
}

fn settings() -> Settings {
    static SETTINGS: std::sync::OnceLock<Settings> = std::sync::OnceLock::new();
    *SETTINGS.get_or_init(|| {
        let s = Settings::from(
            std::env::var("LARP_HOLD_HEAPS_S").ok().as_deref(),
            std::env::var("LARP_HOLD_HEAPS_MB").ok().as_deref(),
        );
        if s.on() {
            tracing::info!(
                seconds = s.hold_ms / 1000,
                mb = s.cap >> 20,
                scaled = !s.cap_given,
                "streamed textures' heaps: held after the allocator lets them go (LARP_HOLD_HEAPS_S, \
                 LARP_HOLD_HEAPS_MB; larp #1181)"
            );
        } else {
            tracing::info!("streamed textures' heaps: not held (LARP_HOLD_HEAPS_S or LARP_HOLD_HEAPS_MB is 0)");
        }
        s
    })
}

/// The heaps known: those the allocator has, by address, each with a
/// reference of ours; and those it let go, held, oldest first.
pub(crate) struct Heaps<T> {
    live: HashMap<usize, (T, u64)>,
    left: Queue<T>,
}

impl<T> Heaps<T> {
    pub(crate) fn new() -> Self {
        Heaps { live: HashMap::new(), left: Queue::new() }
    }

    /// A texture was placed in the heap at `key`, of `bytes`: known from now
    /// on by the reference `make` gives, if it was not. Whether it was new.
    /// (A heap known holds its address: it cannot be another's while here.)
    pub(crate) fn placed(&mut self, key: usize, bytes: u64, make: impl FnOnce() -> T) -> bool {
        if self.live.contains_key(&key) {
            return false;
        }
        self.live.insert(key, (make(), bytes));
        true
    }

    /// Moves the heaps `alone` says only we hold (the allocator let them go)
    /// to the held ones, at `now_ms`; how many.
    pub(crate) fn look(&mut self, now_ms: u64, alone: impl Fn(&T) -> bool) -> usize {
        let mut gone: Vec<usize> = self.live.iter().filter(|(_, (heap, _))| alone(heap)).map(|(&k, _)| k).collect();
        // (By address: the order of a look's heaps is the hash's otherwise.)
        gone.sort_unstable();
        for key in &gone {
            if let Some((heap, bytes)) = self.live.remove(key) {
                self.left.push(now_ms, bytes, false, heap);
            }
        }
        gone.len()
    }

    /// The held heaps that leave at `now_ms` ([`Queue::drain`]).
    pub(crate) fn drain(&mut self, now_ms: u64, hold_ms: u64, cap: u64, relief: u64) -> Vec<(Why, u64, T)> {
        self.left.drain(now_ms, hold_ms, cap, relief)
    }

    /// Heaps the allocator has; held ones and their bytes.
    pub(crate) fn counts(&self) -> [u64; 3] {
        [self.live.len() as u64, self.left.len() as u64, self.left.bytes()]
    }
}

/// A heap's reference, ours.
struct Heap(ID3D12Heap, #[allow(dead_code)] Charge<'static>);

// Charged from first placement until the COM release, including the time
// between D3D12MA abandoning a block and the next refcount census.
static TRACKED: AtomicU64 = AtomicU64::new(0);
static RETIRING: AtomicU64 = AtomicU64::new(0);

pub(crate) fn retiring_bytes() -> u64 { RETIRING.load(Relaxed) }

fn total_bytes(allocator: u64, tracked: u64, abandoned: u64, retiring: u64) -> u64 {
    tracked.max(allocator.saturating_add(abandoned).saturating_add(retiring))
}

/// The allocator and our refs are overlapping owners, not additive. The
/// extra term also covers allocator blocks we have not placed a texture in.
pub(crate) fn resident_bytes(allocator: u64) -> u64 {
    total_bytes(allocator, TRACKED.load(Relaxed), COUNTS[2].load(Relaxed), retiring_bytes())
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Heap {}

unsafe extern "C" {
    fn larp_d3d12ma_references(object: *mut c_void) -> u32;
    fn larp_d3d12ma_monotonic_ns() -> u64;
}

impl Heap {
    /// Whether ours is its only reference.
    fn alone(&self) -> bool {
        // SAFETY: a heap we hold a reference to.
        unsafe { larp_d3d12ma_references(self.0.as_raw()) == 1 }
    }
}

static HEAPS: Mutex<Option<Heaps<Heap>>> = Mutex::new(None);
/// [`Heaps::counts`], read without the lock.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// When the heaps were last looked at.
static LOOKED_MS: AtomicU64 = AtomicU64::new(0);
/// How often they are looked at.
const LOOK_MS: u64 = 250;

// Counts since the start: heaps the allocator let go, then by [`Why`] the
// ones let go here and their bytes.
const LEFT: usize = 0;
const LET_GO: usize = 1;
const LET_GO_BYTES: usize = 4;
static COUNT: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn mirror(heaps: &Heaps<Heap>) {
    for (c, n) in COUNTS.iter().zip(heaps.counts()) {
        c.store(n, Relaxed);
    }
}

/// A streamed texture was placed in `heap` (the allocator's, alive while the
/// texture is), of `bytes`: known from now on, with a reference of ours.
pub(crate) fn placed(heap: *mut c_void, bytes: u64) {
    if heap.is_null() || !(settings().on() || tracing()) {
        return;
    }
    let mut lock = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    let heaps = lock.get_or_insert_with(Heaps::new);
    // SAFETY: a live heap (the caller's texture is placed in it).
    let new = heaps.placed(heap as usize, bytes, || {
        Heap(unsafe { ID3D12Heap::from_raw_borrowed(&heap) }.unwrap().clone(), Charge::new(&TRACKED, bytes))
    });
    if new {
        mirror(heaps);
    }
}

/// The submitting thread's sweep (`crate::host`): every [`LOOK_MS`], the
/// heaps the allocator let go are held from now; those held long enough or
/// past the cap go first under pressure, in whole blocks up to the relief request.
pub(crate) fn sweep(now_ms: u64) {
    let s = settings();
    if !(s.on() || tracing()) {
        return;
    }
    // (Traced with the hold off: let go at once.)
    let hold_ms = if s.on() { s.hold_ms } else { 0 };
    let last = LOOKED_MS.load(Relaxed);
    if now_ms < last + LOOK_MS || LOOKED_MS.compare_exchange(last, now_ms, Relaxed, Relaxed).is_err() {
        return;
    }
    let figures = crate::cardmem::figures();
    let allocator = crate::texheap::bytes().map_or(0, |[blocks, _]| blocks);
    let cap = s.cap_for(figures.map(|f| f.target())).max(1);
    let out = {
        let mut lock = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(heaps) = lock.as_mut() else { return };
        let before = heaps.left.len();
        let left = heaps.look(now_ms, Heap::alone);
        COUNT[LEFT].fetch_add(left as u64, Relaxed);
        if left > 0 && tracing() {
            for heap in heaps.left.newest(heaps.left.len() - before) {
                trace_heap(heap.0.as_raw() as usize, "let go by the allocator: held from now", "");
            }
        }
        // Bytes not in D3D12MA but not yet identified by the census (e.g.
        // an extra COM reference) also consume cap. Already-queued releases
        // are charged as resident, but must not trigger a second eviction.
        let retiring = retiring_bytes();
        let unlocated = TRACKED.load(Relaxed).saturating_sub(allocator.saturating_add(heaps.left.bytes()).saturating_add(retiring));
        let mut relief = crate::cardmem::relief();
        let out = heaps.drain(now_ms, hold_ms, cap.saturating_sub(unlocated), relief.0);
        let bytes = out.iter().map(|(_, b, _)| b).sum();
        RETIRING.fetch_add(bytes, Relaxed);
        relief.credit(bytes);
        mirror(heaps);
        out
    };
    for (why, bytes, heap) in out {
        COUNT[LET_GO + why as usize].fetch_add(1, Relaxed);
        COUNT[LET_GO_BYTES + why as usize].fetch_add(bytes, Relaxed);
        let key = heap.0.as_raw() as usize;
        if tracing() {
            trace_queued(key, why);
        }
        crate::host::retire_eviction(crate::host::started(), bytes, why, Retirement::new(heap, move || {
            RETIRING.fetch_sub(bytes, Relaxed);
            if tracing() {
                trace_heap(key, "retirement released the heap reference", "");
            }
        }));
    }
}

/// The completion runs after COM Release returns, not when retirement is queued.
struct Retirement<T, F: FnOnce()> {
    object: Option<T>,
    released: Option<F>,
}

impl<F: FnOnce() + Send + 'static> crate::host::EvictedOwner for Retirement<Heap, F> {}

impl<T, F: FnOnce()> Retirement<T, F> {
    fn new(object: T, released: F) -> Self {
        Self { object: Some(object), released: Some(released) }
    }
}

impl<T, F: FnOnce()> Drop for Retirement<T, F> {
    fn drop(&mut self) {
        drop(self.object.take());
        self.released.take().unwrap()();
    }
}

/// `LARP_TRACE_HEAPS`: whether heaps are traced (module notes).
pub(crate) fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_TRACE_HEAPS").is_ok_and(|v| !matches!(v.trim(), "" | "0" | "off"));
        if on {
            tracing::info!(
                "streamed textures' heaps traced (LARP_TRACE_HEAPS): each heap's first texture is named \"larp heap \
                 <heap>\" (vkd3d-proton's NAMED-VA line gives the heap's addresses with VKD3D_CONFIG=fault); when a \
                 heap is queued for retirement its textures are listed by offset; times are the monotonic clock \
                 vkd3d-proton's address log uses"
            );
        }
        on
    })
}

/// The monotonic clock vkd3d-proton's address log reads, in seconds.
pub(crate) fn now_s() -> f64 {
    // SAFETY: a plain clock read.
    unsafe { larp_d3d12ma_monotonic_ns() as f64 / 1e9 }
}

/// A texture placed, as traced: where in its heap, what, and what became
/// of it.
struct Placement {
    serial: u64,
    texture: usize,
    offset: u64,
    size: u64,
    /// Width, height, format, levels.
    shape: [u64; 4],
    placed_s: f64,
    /// Its release by the title (whether the hold took it), and its exit
    /// from the hold (why).
    released: Option<(f64, &'static str)>,
    let_go: Option<(f64, &'static str)>,
}

/// The trace: by heap, its textures, newest last (at most [`TRACED_MOST`]);
/// by texture, its heap and serial.
#[derive(Default)]
struct Trace {
    heaps: HashMap<usize, std::collections::VecDeque<Placement>>,
    textures: HashMap<usize, (usize, u64)>,
    serial: u64,
}

/// The textures traced of one heap, newest kept.
const TRACED_MOST: usize = 8192;

static TRACE: Mutex<Option<Trace>> = Mutex::new(None);

/// A texture was placed in `heap` at `offset`, of `size` bytes and
/// description `desc` (`crate::texheap::texture`, with [`tracing`] on): a
/// heap not traced yet is said, and its first texture named so that
/// vkd3d-proton's address log gives the heap's addresses.
pub(crate) fn trace_placed(heap: *mut c_void, texture: &ID3D12Resource, offset: u64, size: u64, desc: &D3D12_RESOURCE_DESC) {
    if heap.is_null() {
        return;
    }
    let at = now_s();
    let heap = heap as usize;
    let new = {
        let mut lock = TRACE.lock().unwrap_or_else(|e| e.into_inner());
        let trace = lock.get_or_insert_with(Trace::default);
        trace.serial += 1;
        let serial = trace.serial;
        let new = !trace.heaps.contains_key(&heap);
        let placements = trace.heaps.entry(heap).or_default();
        if placements.len() >= TRACED_MOST
            && let Some(old) = placements.pop_front()
            && trace.textures.get(&old.texture) == Some(&(heap, old.serial))
        {
            trace.textures.remove(&old.texture);
        }
        let texture = texture.as_raw() as usize;
        placements.push_back(Placement {
            serial,
            texture,
            offset,
            size,
            shape: [desc.Width, u64::from(desc.Height), desc.Format.0 as u64, u64::from(desc.MipLevels)],
            placed_s: at,
            released: None,
            let_go: None,
        });
        trace.textures.insert(texture, (heap, serial));
        new
    };
    if new {
        let name = format!("larp heap {heap:#x}");
        if let Ok(object) = texture.cast::<ID3D12Object>() {
            // SAFETY: a plain call on a live object.
            let _ = unsafe { object.SetName(&windows::core::HSTRING::from(name.as_str())) };
        }
        tracing::info!(
            "heap trace: heap {heap:#x} made at {at:.6} s; its first texture {:#x} at offset {offset:#x} is named \"{name}\"",
            texture.as_raw() as usize
        );
    }
}

/// The title released `texture` (`how`: held or not), or the hold let it go
/// (`how`: why): noted in its heap's trace, if traced.
pub(crate) fn trace_texture(texture: &ID3D12Resource, let_go: bool, how: &'static str) {
    let at = now_s();
    let mut lock = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(trace) = lock.as_mut() else { return };
    let Some(&(heap, serial)) = trace.textures.get(&(texture.as_raw() as usize)) else { return };
    let Some(p) = trace.heaps.get_mut(&heap).and_then(|ps| ps.iter_mut().rev().find(|p| p.serial == serial)) else {
        return;
    };
    if let_go {
        p.let_go = Some((at, how));
    } else {
        p.released = Some((at, how));
    }
}

/// A line for `heap` with `what` and `more`.
fn trace_heap(heap: usize, what: &str, more: &str) {
    tracing::info!("heap trace: heap {heap:#x} {what} at {:.6} s{more}", now_s());
}

/// `heap` is queued for retirement (`why` it left the hold): said, with its
/// textures by offset; its trace ends.
fn trace_queued(heap: usize, why: Why) {
    let why = match why {
        Why::Age => "held the hold time",
        Why::Cap => "past the cap",
        Why::Pressure => "the card past its target",
    };
    let placements = {
        let mut lock = TRACE.lock().unwrap_or_else(|e| e.into_inner());
        let trace = lock.get_or_insert_with(Trace::default);
        let placements = trace.heaps.remove(&heap).unwrap_or_default();
        for p in &placements {
            if trace.textures.get(&p.texture) == Some(&(heap, p.serial)) {
                trace.textures.remove(&p.texture);
            }
        }
        placements
    };
    trace_heap(heap, "queued for retirement", &format!(" ({why}); {} textures traced in it:", placements.len()));
    let mut placements: Vec<Placement> = placements.into();
    placements.sort_by_key(|p| (p.offset, p.serial));
    let when = |e: Option<(f64, &'static str)>| e.map_or_else(|| "-".to_owned(), |(t, how)| format!("{t:.6} s ({how})"));
    for p in placements {
        tracing::info!(
            "heap trace:   heap {heap:#x} [{:#x}, {:#x}) texture {:#x} {}x{} format {} levels {}: placed {:.6} s, released {}, \
             let go {}",
            p.offset,
            p.offset + p.size,
            p.texture,
            p.shape[0],
            p.shape[1],
            p.shape[2],
            p.shape[3],
            p.placed_s,
            when(p.released),
            when(p.let_go),
        );
    }
}

/// The bytes of the heaps held now: back to the system once the card asks
/// (`crate::mips` `Store::trim`, `crate::cardmem` `line`).
pub(crate) fn held_bytes(allocator: u64) -> u64 {
    resident_bytes(allocator) - allocator
}

/// The memory line's part (`crate::shadow` `memory_line`); the counts are since the
/// last call.
pub(crate) fn line() {
    static LAST: Mutex<[u64; 7]> = Mutex::new([0; 7]);
    let s = settings();
    if !s.on() {
        return;
    }
    let counts: [u64; 7] = COUNT.each_ref().map(|c| c.load(Relaxed));
    let since: [u64; 7] = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let since = std::array::from_fn(|i| counts[i] - last[i]);
        *last = counts;
        since
    };
    let [live, held, bytes] = COUNTS.each_ref().map(|c| c.load(Relaxed));
    let mb = |b: u64| b >> 20;
    tracing::info!(
        "  streamed textures' heaps held after the allocator lets them go ({} s, cap {} MB): {} let go by the \
         allocator since the last line; held now {held}, {} MB; retiring {} MB; queued since the last line: {} by age ({} MB), {} by \
         the cap ({} MB), {} as the card passed its target ({} MB); {live} heaps the allocator has",
        s.hold_ms / 1000,
        mb(s.cap_for(crate::cardmem::figures().map(|f| f.target()))),
        since[LEFT],
        mb(bytes),
        mb(retiring_bytes()),
        since[LET_GO + Why::Age as usize],
        mb(since[LET_GO_BYTES + Why::Age as usize]),
        since[LET_GO + Why::Cap as usize],
        mb(since[LET_GO_BYTES + Why::Cap as usize]),
        since[LET_GO + Why::Pressure as usize],
        mb(since[LET_GO_BYTES + Why::Pressure as usize]),
    );
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    const MB: u64 = 1 << 20;

    fn alone(heap: &Rc<u32>) -> bool {
        Rc::strong_count(heap) == 1
    }

    #[test]
    fn allocator_abandonment_and_fence_retirement_do_not_free_budget() {
        let tracked = AtomicU64::new(0);
        let a = Charge::new(&tracked, 64 * MB);
        let b = Charge::new(&tracked, 64 * MB);
        let total = |allocator, held, retiring| total_bytes(allocator, tracked.load(Relaxed), held, retiring);
        assert_eq!(total(128 * MB, 0, 0), 128 * MB);
        assert_eq!(total(64 * MB, 0, 0), 128 * MB, "before census");
        assert_eq!(total(64 * MB, 64 * MB, 0), 128 * MB, "after census");
        let pending = Retirement::new(b, || ());
        assert_eq!(total(64 * MB, 0, 64 * MB), 128 * MB, "fence outstanding");
        drop(pending);
        assert_eq!(total(64 * MB, 0, 0), 64 * MB);
        drop(a);
    }

    #[test]
    fn retirement_notification_follows_the_release() {
        let object = Rc::new(0);
        let weak = Rc::downgrade(&object);
        let reported = std::cell::Cell::new(false);
        let pending = Retirement::new(object, || {
            assert!(weak.upgrade().is_none());
            reported.set(true);
        });
        assert!(!reported.get());
        drop(pending);
        assert!(reported.get());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn trace_stamp_is_bracketed_by_raw_clock_reads() {
        unsafe extern "C" { fn clock_gettime(clock: i32, ts: *mut [std::ffi::c_long; 2]) -> i32; }
        fn raw() -> u64 {
            let mut ts = [0; 2];
            // SAFETY: Linux x86_64 timespec; clock id 4 is CLOCK_MONOTONIC_RAW.
            assert_eq!(unsafe { clock_gettime(4, &mut ts) }, 0);
            ts[0] as u64 * 1_000_000_000 + ts[1] as u64
        }
        let before = raw();
        // SAFETY: a plain clock read in the placement shim.
        let stamp = unsafe { larp_d3d12ma_monotonic_ns() };
        assert!((before..=raw()).contains(&stamp));
    }

    #[test]
    fn the_defaults_are_ten_minutes_and_a_gib_scaled() {
        let s = Settings::from(None, None);
        assert_eq!(s, Settings { hold_ms: 600_000, cap: 1024 * MB, cap_given: false });
        assert_eq!(s.cap_for(Some(24_300 * MB)), 1024 * MB, "an RTX 5090");
        assert_eq!(s.cap_for(Some(7_200 * MB)), 450 * MB, "an 8 GB card");
        assert_eq!(Settings::from(None, Some("2048")).cap_for(Some(7_200 * MB)), 2048 * MB);
        assert!(!Settings::from(Some("0"), None).on());
        assert!(!Settings::from(None, Some("0")).on());
    }

    /// A heap is known once, by its address, however many textures are
    /// placed in it.
    #[test]
    fn a_heap_is_known_once() {
        let mut h = Heaps::new();
        let heap = Rc::new(1);
        assert!(h.placed(0x1000, 64 * MB, || heap.clone()));
        assert!(!h.placed(0x1000, 64 * MB, || unreachable!("known already")));
        assert_eq!(h.counts(), [1, 0, 0]);
        assert_eq!(Rc::strong_count(&heap), 2, "the allocator's and ours");
    }

    /// The fault of 2026-12-07 (`crash-0835/fault-QU3v8O.txt`): a heap of
    /// 64 MiB, let go by the allocator once its last texture went, was read
    /// 108 s later. Held here, it is still alive then, and goes once held
    /// the hold time; a heap the allocator still has is never let go.
    #[test]
    fn a_heap_the_allocator_let_go_lives_the_hold_time() {
        let s = Settings::from(None, None);
        let mut h = Heaps::new();
        let (kept, freed) = (Rc::new(1), Rc::new(2));
        h.placed(0x1000, 64 * MB, || kept.clone());
        h.placed(0x2000, 64 * MB, || freed.clone());
        // The allocator's release of the second heap (its last piece went).
        let freed = {
            let weak = Rc::downgrade(&freed);
            drop(freed);
            weak
        };
        assert_eq!(h.look(19_141_000, alone), 1);
        assert_eq!(h.counts(), [1, 1, 64 * MB]);
        assert!(h.drain(19_249_000, s.hold_ms, s.cap, 0).is_empty(), "the read 108 s later");
        assert!(freed.upgrade().is_some(), "the heap is still alive at the read");
        let out = h.drain(19_741_000, s.hold_ms, s.cap, 0);
        assert_eq!(out.iter().map(|o| (o.0, *o.2)).collect::<Vec<_>>(), [(Why::Age, 2)]);
        drop(out);
        assert!(freed.upgrade().is_none());
        assert_eq!(h.look(20_000_000, alone), 0, "the allocator still has the first");
        assert_eq!(h.counts(), [1, 0, 0]);
    }

    /// Past the cap the oldest go; with the card past its target all of
    /// them. A heap that went may be made again at the same address: known
    /// again.
    #[test]
    fn the_cap_and_the_card_let_go_of_heaps() {
        let mut h = Heaps::new();
        for k in 1..=3u32 {
            h.placed(k as usize, 64 * MB, || Rc::new(k));
        }
        assert_eq!(h.look(1_000, alone), 3);
        let out = h.drain(1_000, 600_000, 128 * MB, 0);
        assert_eq!(out.iter().map(|o| (o.0, *o.2)).collect::<Vec<_>>(), [(Why::Cap, 1)]);
        let out = h.drain(1_000, 600_000, 128 * MB, u64::MAX);
        assert_eq!(out.iter().map(|o| (o.0, *o.2)).collect::<Vec<_>>(), [(Why::Pressure, 2), (Why::Pressure, 3)]);
        assert_eq!(h.counts(), [0, 0, 0]);
        assert!(h.placed(1, 64 * MB, || Rc::new(4)), "a new heap at an old address");
    }

    /// On the card: a texture larger than a heap of the pools gets a heap
    /// of its own, which the allocator lets go when the texture goes. Known
    /// here while the texture lives, that heap is alive after it (its only
    /// reference ours), and the look finds it.
    #[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    #[test]
    #[ignore = "needs the card: run under the GPU lock, --no-default-features (gputest.rs)"]
    fn device_heaphold_keeps_a_heap_the_allocator_let_go() {
        use crate::d3d12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        let gpu = crate::gputest::gpu();
        // 128 MiB: more than a heap of the pools.
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 8192,
            Height: 4096,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let (texture, _) = crate::texheap::texture(gpu.host, &desc, D3D12_RESOURCE_STATE_COMMON).expect("a large texture");
        let before = HEAPS.lock().unwrap().as_ref().map_or([0; 3], Heaps::counts);
        assert!(before[0] >= 1, "its heap is known: {before:?}");
        assert_eq!(HEAPS.lock().unwrap().as_mut().unwrap().look(1, Heap::alone), 0, "the allocator has it");
        drop(texture);
        crate::gputest::check("the large texture's destruction");
        let mut lock = HEAPS.lock().unwrap();
        let heaps = lock.as_mut().unwrap();
        assert_eq!(heaps.look(2, Heap::alone), 1, "the allocator let its heap go");
        assert!(heaps.counts()[2] >= 128 * MB);
        let out = heaps.drain(3, 600_000, u64::MAX, u64::MAX);
        assert_eq!(out.len(), 1);
        drop(out);
        drop(lock);
        crate::gputest::check("the held heap let go");
    }

    /// On the card: a texture traced in a heap keeps its offset, size,
    /// release and exit from the hold until the heap goes back, when the
    /// heap's trace ends.
    #[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    #[test]
    #[ignore = "needs the card: run under the GPU lock, --no-default-features (gputest.rs)"]
    fn device_heaphold_traces_a_texture_to_its_heaps_end() {
        use crate::d3d12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_BC1_UNORM, DXGI_SAMPLE_DESC};

        let gpu = crate::gputest::gpu();
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 512,
            Height: 512,
            DepthOrArraySize: 1,
            MipLevels: 8,
            Format: DXGI_FORMAT_BC1_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let (texture, _) = crate::texheap::texture(gpu.host, &desc, D3D12_RESOURCE_STATE_COMMON).expect("a texture");
        // (A heap of its own number: no other test traces it.)
        let heap = 0x5eed_0000usize as *mut c_void;
        trace_placed(heap, &texture, 0x23_0000, 0x2_0000, &desc);
        trace_texture(&texture, false, "held");
        trace_texture(&texture, true, "held the hold time");
        {
            let lock = TRACE.lock().unwrap();
            let trace = lock.as_ref().unwrap();
            let p = trace.heaps[&(heap as usize)].back().unwrap();
            assert_eq!((p.offset, p.size, p.shape), (0x23_0000, 0x2_0000, [512, 512, DXGI_FORMAT_BC1_UNORM.0 as u64, 8]));
            assert_eq!(p.released.map(|r| r.1), Some("held"));
            assert_eq!(p.let_go.map(|r| r.1), Some("held the hold time"));
            assert!(p.placed_s <= p.released.unwrap().0 && p.released.unwrap().0 <= p.let_go.unwrap().0);
        }
        trace_queued(heap as usize, Why::Age);
        {
            let lock = TRACE.lock().unwrap();
            let trace = lock.as_ref().unwrap();
            assert!(!trace.heaps.contains_key(&(heap as usize)));
            assert!(trace.textures.get(&(texture.as_raw() as usize)).is_none_or(|t| t.0 != heap as usize));
        }
        drop(texture);
        crate::gputest::check("a traced texture");
    }
}
