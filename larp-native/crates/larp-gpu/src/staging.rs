//! Upload memory for bytes the CPU sends to buffers in the card's memory.
//! A user cuts a piece of `n` bytes, writes the bytes into it, and queues a
//! copy out of it; the submission that takes the copy marks the piece taken
//! by its number. Pieces are cut from arenas of [`ARENA`] bytes, and an arena
//! is cut from again once nothing waits in it and the highest submission
//! that took a piece of it has finished. A piece of more than
//! [`ARENA_PIECE_MOST`] bytes is an upload buffer of its own, which the
//! caller retires once its copy is on a queue.
//!
//! Each user keeps its own [`Staging`] behind its own lock (the buffer
//! objects' uploads, `crate::shadow`; the fed heap, `crate::heapfeed`): the
//! arenas are written only under it.
//!
//! The lock protects the arenas; the host's call that makes upload memory is
//! made with no lock held, since the submitting thread waits for the users'
//! locks. So [`Staging::cut`] never makes memory: where no arena has room
//! and none is free, or the piece is a buffer of its own, it says what is
//! wanted ([`Want`]). The user lets its lock go, has it made
//! ([`Want::make`]), takes the lock again and cuts the piece from what was
//! made ([`Staging::cut_with`]). An arena made by a thread that another
//! thread's arena overtook meanwhile is a spare. Idle spares go back
//! after the load ([`Staging::trim`]).
//!
//! What the users keep for it: a piece's bytes are read and its copy queued
//! in one section of the user's lock, the cut included, so that a later
//! copy holds later bytes whichever threads make them.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::d3d12::ID3D12Resource;

use crate::host::host;

/// Bytes of an upload arena.
const ARENA: u64 = 16 << 20;
/// An upload of more than this gets a buffer of its own.
const ARENA_PIECE_MOST: u64 = 4 << 20;
const IDLE_MS: u64 = 5_000;

// Two existing-size arenas across *both* users, not per thread or per pool.
const CAP: u64 = 2 * ARENA;
static LIVE: AtomicU64 = AtomicU64::new(0);
static UPLOADS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static FULL: AtomicU64 = AtomicU64::new(0);
static RECYCLE_WAITS: AtomicU64 = AtomicU64::new(0);

fn decision(mode: &str, gpu_upload: bool, vendor: Option<u32>, heap: Option<u64>, budget: Option<(u64, u64)>) -> (bool, &'static str) {
    match mode {
        "0" => (false, "switch off"),
        "1" | "auto" if !gpu_upload => (false, "GPU_UPLOAD unsupported"),
        "1" => (true, "forced, budget permitting"),
        "auto" if vendor != Some(0x10de) => (false, "auto requires NVIDIA"),
        "auto" if !heap.is_some_and(crate::nvapi::has_expanded_bar) => (false, "no visible heap above 256 MiB"),
        "auto" if !budget.is_some_and(|(b, free)| free >= (4 << 30).max(b.div_ceil(4))) => (false, "insufficient or unknown headroom"),
        "auto" => (true, "visible heap and headroom meet auto thresholds"),
        _ => (false, "unknown mode"),
    }
}

pub(crate) fn startup(host: &crate::host::Host, supported: bool, vendor: Option<u32>) -> bool {
    let value = std::env::var("LARP_UPLOAD_REBAR").unwrap_or_else(|_| "0".into());
    let mode = value.trim();
    #[cfg(larp_linux_d3d12)]
    let query_heap = crate::vk_interop::upload_heap_bytes;
    #[cfg(not(larp_linux_d3d12))]
    let query_heap = crate::nvapi::cpu_visible_vidmem;
    let heap = (mode != "0" && supported).then(|| query_heap(&host.device)).flatten();
    let budget = (mode != "0").then(|| host.local_video_memory()).flatten().map(|m| {
        let b = crate::cardmem::effective_budget(m.Budget);
        (b, b.saturating_sub(m.CurrentUsage))
    });
    let (active, reason) = decision(mode, supported, vendor, heap, budget);
    tracing::info!(mode, active, reason, vendor = ?vendor, heap_bytes = ?heap,
        headroom_bytes = ?budget.map(|(_, free)| free), arena_bytes = ARENA, cap_bytes = CAP, "write-only ReBAR staging");
    active
}

fn count(card: bool, len: u64) {
    UPLOADS[card as usize].fetch_add(1, Relaxed);
    BYTES[card as usize].fetch_add(len, Relaxed);
}

pub(crate) fn line() {
    tracing::info!(arena_uploads = UPLOADS[1].swap(0, Relaxed), arena_bytes = BYTES[1].swap(0, Relaxed),
        fallback_uploads = UPLOADS[0].swap(0, Relaxed), fallback_bytes = BYTES[0].swap(0, Relaxed),
        arena_full_fallbacks = FULL.swap(0, Relaxed), recycle_waits = RECYCLE_WAITS.swap(0, Relaxed),
        "write-only staging since last summary");
}

/// Upload memory cut for one upload: the CPU writes the piece, and the
/// copy of the submission that takes it reads it.
pub(crate) struct Piece {
    pub(crate) buffer: ID3D12Resource,
    /// Where the piece begins in `buffer`.
    pub(crate) offset: u64,
    /// Where the CPU writes it (`buffer`'s mapping at `offset`).
    data: *mut u8,
    len: usize,
    card: bool,
    /// The arena it was cut from; none for a buffer of its own.
    pub(crate) arena: Option<usize>,
}

impl Piece {
    pub(crate) fn write_from(&self, bytes: &[u8]) {
        assert_eq!(self.len, bytes.len());
        // SAFETY: the piece has room for len, disjoint from the source.
        unsafe {
            if self.card { write_wc(self.data, bytes); }
            else { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data, self.len); }
        }
    }
}

/// `dst` is a fresh, 16-byte-aligned cut, disjoint from `src`. libc memcpy
/// may copy backwards or overlap its head and tail. Issue only ascending
/// stores and drain WC buffers before publishing the piece to another thread.
unsafe fn write_wc(dst: *mut u8, src: &[u8]) {
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::{_mm_loadu_si128, _mm_stream_si128};
        debug_assert_eq!(dst as usize % 16, 0);
        for chunk in src.chunks_exact(16) {
            _mm_stream_si128(dst.add(at).cast(), _mm_loadu_si128(chunk.as_ptr().cast()));
            at += 16;
        }
    }
    for &byte in &src[at..] {
        unsafe { dst.add(at).write_volatile(byte) };
        at += 1;
    }
    #[cfg(target_arch = "x86_64")]
    unsafe { std::arch::x86_64::_mm_sfence() };
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
}

/// One arena of upload memory.
struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    /// Bytes cut since it was last (re)started.
    used: u64,
    usage: Usage,
    card: bool,
}

#[derive(Default)]
struct Usage {
    /// Pieces cut and not yet taken by a submission.
    waiting: u32,
    /// The highest submission that took a piece of it: it is used again
    /// once that one has finished and nothing waits in it.
    sent_in: u64,
    idle_since: Option<u64>,
}

impl Usage {
    fn reusable(&self, finished: u64) -> bool {
        self.waiting == 0 && self.sent_in <= finished
    }

    fn expired(&mut self, finished: u64, now: u64) -> bool {
        self.reusable(finished) && now.saturating_sub(*self.idle_since.get_or_insert(now)) >= IDLE_MS
    }
}

/// Keep the old first-free policy with no card arenas. Otherwise prefer a
/// finished card arena unless the budget controller is draining local memory.
fn recycle<'a>(arenas: impl Iterator<Item = (usize, &'a Usage, bool)>, finished: u64, prefer_card: bool, pressure: bool) -> (Option<usize>, bool) {
    let mut system = None;
    let mut deferred = false;
    for (i, usage, card) in arenas {
        if card && pressure { continue; }
        if usage.reusable(finished) {
            if card || !prefer_card { return (Some(i), false); }
            system.get_or_insert(i);
        } else {
            deferred |= card;
        }
    }
    (system, deferred)
}

/// A user's arenas.
pub(crate) struct Staging {
    // Keep indices stable while queued pieces still refer to them.
    arenas: Vec<Option<Arena>>,
    /// The arena pieces are cut from now.
    current: Option<usize>,
    scratch: Vec<u8>,
    /// The name its arenas are given on the host.
    name: &'static str,
    /// Told of every upload buffer made: whether an arena, and its bytes.
    made: fn(bool, u64),
}

// SAFETY: the arenas' mappings are written only by the holder of the
// `Staging` (each user keeps it behind its own lock); D3D12 objects are
// free-threaded.
unsafe impl Send for Staging {}

impl Staging {
    /// No arenas yet. `name`: what its arenas are called on the host;
    /// `made`: told of each upload buffer made (whether an arena, bytes).
    pub(crate) const fn new(name: &'static str, made: fn(bool, u64)) -> Staging {
        Staging { arenas: Vec::new(), current: None, scratch: Vec::new(), name, made }
    }

    /// Upload memory for `len` bytes: from an arena, or a buffer of its own
    /// over [`ARENA_PIECE_MOST`]. Makes nothing: where that takes upload
    /// memory not yet made, what is wanted, which the caller makes with its
    /// lock let go and cuts from with [`Staging::cut_with`].
    pub(crate) fn cut(&mut self, len: u64) -> Result<Piece, Want> {
        self.cut_after(len, crate::host::finished)
    }

    fn cut_after(&mut self, len: u64, finished: impl FnOnce() -> u64) -> Result<Piece, Want> {
        let (name, made) = (self.name, self.made);
        let want = |own| Want { len, own, name, made };
        if len > ARENA_PIECE_MOST {
            return Err(want(true));
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            let finished = finished();
            let (free, deferred) = recycle(self.arenas.iter().enumerate().filter_map(|(i, a)| {
                let a = a.as_ref()?;
                Some((i, &a.usage, a.card))
            }), finished, LIVE.load(Relaxed) != 0, crate::hold::under_pressure());
            if deferred {
                // A rewind had to be deferred. Never block the submitting thread.
                RECYCLE_WAITS.fetch_add(1, Relaxed);
            }
            let Some(i) = free else {
                return Err(want(false));
            };
            let arena = self.arenas[i].as_mut().unwrap();
            if crate::buffer_trace::enabled() {
                crate::buffer_trace::emit(format_args!("op=rewind id={} reason=staging-reuse fence={finished}", crate::buffer_trace::id(&arena.buffer)));
            }
            arena.used = 0;
            self.current = Some(i);
        }
        Ok(self.cut_current(len, piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over [`ARENA_PIECE_MOST`], a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, len: u64, made: Made) -> Result<Piece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            crate::buffer_trace::cut(&made.buffer, "staging", self.name, None, 0, len, made.len);
            count(false, len);
            return Ok(Piece { card: false, len: len as usize, buffer: made.buffer, offset: 0, data: made.data, arena: None });
        }
        if len > ARENA_PIECE_MOST {
            return Err(made);
        }
        let arena = Some(Arena { buffer: made.buffer, data: made.data, used: 0, usage: Usage::default(), card: made.card });
        let i = self.arenas.iter().position(Option::is_none).unwrap_or(self.arenas.len());
        if i == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[i] = arena;
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            self.current = Some(i);
        }
        Ok(self.cut_current(len, piece))
    }

    /// [`Staging::cut_with`] of `made` where there is some and it holds the
    /// piece, else [`Staging::cut`]. What of `made` is not used stays in it,
    /// for the caller to drop with its lock let go.
    pub(crate) fn cut_from(&mut self, len: u64, made: &mut Option<Made>) -> Result<Piece, Want> {
        match made.take().map(|m| self.cut_with(len, m)) {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(m)) => {
                *made = Some(m);
                self.cut(len)
            }
            None => self.cut(len),
        }
    }

    fn has_room(&self, piece: u64) -> bool {
        self.current.is_some_and(|i| {
            let a = self.arenas[i].as_ref().unwrap();
            a.used + piece <= ARENA && !(a.card && crate::hold::under_pressure())
        })
    }

    /// A piece of `piece` bytes (on 16) from the current arena, which has
    /// room for it.
    fn cut_current(&mut self, len: u64, piece: u64) -> Piece {
        let i = self.current.expect("an arena with room is current");
        let a = self.arenas[i].as_mut().unwrap();
        let at = a.used;
        crate::buffer_trace::cut(&a.buffer, "staging", self.name, None, at, len, piece);
        a.used += piece;
        a.usage.waiting += 1;
        a.usage.idle_since = None;
        count(a.card, len);
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Piece { card: a.card, len: len as usize, buffer: a.buffer.clone(), offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) }
    }

    /// A title read may fault partway, retry or zero its destination. Resolve
    /// that in ordinary RAM before writing a WC range once, in offset order.
    pub(crate) fn fill_with(&mut self, piece: &Piece, fill: impl FnOnce(&mut [u8])) {
        if piece.card {
            if self.scratch.len() < piece.len { self.scratch.resize(piece.len, 0); }
            let beside = &mut self.scratch[..piece.len];
            fill(beside);
            piece.write_from(beside);
        } else {
            // SAFETY: the freshly cut piece is filled under this user's lock.
            fill(unsafe { std::slice::from_raw_parts_mut(piece.data, piece.len) });
        }
    }

    /// A piece cut from arena `arena` (a [`Piece`]'s) is taken by
    /// submission `number`: the arena is used again once that one has
    /// finished. Nothing for a buffer of its own.
    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {
        if let Some(i) = arena {
            let arena = self.arenas[i].as_mut().unwrap();
            if crate::buffer_trace::enabled() {
                crate::buffer_trace::emit(format_args!("op=take id={} execution={number} reason=staging-ticket", crate::buffer_trace::id(&arena.buffer)));
            }
            let usage = &mut arena.usage;
            usage.waiting = usage.waiting.saturating_sub(1);
            usage.sent_in = usage.sent_in.max(number);
        }
    }

    /// Takes idle spares, and any fence-safe card arena under pressure
    /// (even the current one). The caller drops the returned buffers
    /// outside its lock.
    pub(crate) fn trim(&mut self, finished: u64, now: u64) -> Vec<ID3D12Resource> {
        self.trim_when(finished, now, crate::hold::under_pressure())
    }

    fn trim_when(&mut self, finished: u64, now: u64, pressure: bool) -> Vec<ID3D12Resource> {
        let mut released = Vec::new();
        for (i, slot) in self.arenas.iter_mut().enumerate() {
            let Some(a) = slot else { continue };
            if a.card && pressure && a.usage.reusable(finished)
                || Some(i) != self.current && a.usage.expired(finished, now) {
                if self.current == Some(i) { self.current = None; }
                released.push(slot.take().unwrap().buffer);
            }
        }
        released
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    name: &'static str,
    made: fn(bool, u64),
}

fn backing<T>(eligible: bool, card: impl FnOnce() -> Option<T>, fallback: impl FnOnce() -> Option<T>) -> Option<(T, bool)> {
    if eligible && let Some(buf) = card() { return Some((buf, true)); }
    fallback().map(|buf| (buf, false))
}

impl Want {
    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        let host = host()?;
        let bytes = if self.own { self.len } else { ARENA };
        let ((buffer, data), card) = backing(!self.own && host.rebar_staging, || {
            crate::cardmem::place_upload(bytes, &LIVE, CAP, || { FULL.fetch_add(1, Relaxed); }, || {
                let mapped = host.write_only_upload_arena(bytes)?;
                // Keep the reservation until the *resource*, not its arena slot, dies.
                crate::host::on_destroy(&mapped.0, move || { LIVE.fetch_sub(bytes, Relaxed); }).then_some(mapped)
            })
        }, || host.upload_buffer(crate::hostmem::Pool::Upload, bytes))?;
        if !self.own {
            let name = self.name;
            crate::host::name(&buffer, || name.into());
        }
        (self.made)(!self.own, bytes);
        Some(Made { buffer, data, card, own: self.own, len: bytes })
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    card: bool,
    buffer: ID3D12Resource,
    data: *mut u8,
    own: bool,
    len: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wc_store_covers_exactly_the_piece_including_short_tails() {
        #[repr(align(16))]
        struct Aligned([u8; 96]);
        let source: Vec<u8> = (0..65).collect();
        for len in 0..=64 {
            let mut mapped = Aligned([0xee; 96]);
            unsafe { write_wc(mapped.0.as_mut_ptr().add(16), &source[1..1 + len]); }
            assert_eq!(&mapped.0[16..16 + len], &source[1..1 + len]);
            assert!(mapped.0[..16].iter().chain(&mapped.0[16 + len..]).all(|&b| b == 0xee));
        }
    }

    #[test]
    fn auto_requires_nvidia_expanded_bar_and_startup_headroom() {
        let nvidia = Some(0x10de);
        let heap = Some(16 << 30);
        let room = Some((16 << 30, 4 << 30));
        let active = |vendor, size, budget| decision("auto", true, vendor, size, budget).0;
        assert!(active(nvidia, heap, room));
        assert!(!active(nvidia, None, room));
        assert!(!active(nvidia, Some(256 << 20), room));
        assert!(!active(Some(0x1002), heap, room));
        assert!(!active(nvidia, heap, None));
        assert!(!active(nvidia, heap, Some((8 << 30, (4 << 30) - 1))));
        assert!(!active(nvidia, heap, Some((32 << 30, (8 << 30) - 1))));
        assert!(!decision("auto", false, nvidia, heap, room).0);
        assert!(decision("1", true, Some(0x1002), None, None).0);
        assert!(!decision("1", false, nvidia, heap, room).0);
        assert!(!decision("0", true, nvidia, heap, room).0);
    }

    #[test]
    fn recycle_prefers_card_only_after_its_last_fence_and_all_tickets() {
        let system = Usage::default();
        let choose = |waiting, finished, pressure| {
            let card = Usage { waiting, sent_in: 22, idle_since: None };
            recycle([(0, &system, false), (1, &card, true)].into_iter(), finished, true, pressure)
        };
        assert_eq!(choose(1, 23, false), (Some(0), true));
        assert_eq!(choose(0, 21, false), (Some(0), true));
        assert_eq!(choose(0, 22, false), (Some(1), false));
        assert_eq!(choose(0, 22, true), (Some(0), false));
    }

    #[test]
    fn only_eligible_allocations_try_card_and_failure_uses_normal_backing() {
        assert_eq!(backing(false, || panic!("ineligible"), || Some(0)), Some((0, false)));
        assert_eq!(backing(true, || None, || Some(0)), Some((0, false)));
        assert_eq!(backing(true, || Some(1), || panic!("unneeded")), Some((1, true)));
        assert_eq!(backing::<u8>(true, || None, || None), None);
    }

    #[test]
    fn a_spare_waits_for_every_piece_and_its_last_submission() {
        let mut usage = Usage { waiting: 1, sent_in: 12, idle_since: None };
        assert!(!usage.expired(12, 0));
        assert!(!usage.expired(12, IDLE_MS));
        usage.waiting = 0;
        usage.sent_in = 14;
        assert!(!usage.expired(13, 2 * IDLE_MS));
        let idle_since = 3 * IDLE_MS;
        assert!(!usage.expired(14, idle_since));
        assert!(!usage.expired(14, idle_since + IDLE_MS - 1));
        assert!(usage.expired(14, idle_since + IDLE_MS));
    }

    #[test]
    #[ignore = "requires D3D12 upload buffers"]
    fn trimming_a_spare_preserves_the_indices_of_queued_uploads() {
        let mut staging = Staging::new("test upload", |_, _| {});
        let make = || Want { len: ARENA_PIECE_MOST, own: false, name: "test upload", made: |_, _| {} }.make().unwrap();
        let first = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        for _ in 1..ARENA / ARENA_PIECE_MOST {
            let piece = staging.cut(ARENA_PIECE_MOST).ok().unwrap();
            staging.taken(piece.arena, 7);
        }
        let active = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(first.arena, Some(0));
        assert_eq!(active.arena, Some(1));

        assert!(staging.trim(7, IDLE_MS).is_empty());
        staging.taken(first.arena, 8);
        assert!(staging.trim(7, IDLE_MS * 2).is_empty());
        assert!(staging.trim(8, IDLE_MS * 3).is_empty());
        let released = staging.trim(8, IDLE_MS * 4);
        assert_eq!(released.as_slice(), &[first.buffer]);
        assert!(staging.arenas[0].is_none());
        staging.taken(active.arena, 9);
        let _ = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(staging.arenas.len(), 2);
        assert_eq!(staging.arenas[1].as_ref().unwrap().usage.sent_in, 9);
    }
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "requires a device and submission lock"]
fn device_outer_unlock_staging_trim() {
    let gpu = crate::gputest::gpu();
    let q = crate::queue::split_tests::PresentQueue::new();
    let mut pool = Staging::new("trim probe", |_, _| {});
    let (buffer, data) = gpu.host.upload_buffer(crate::hostmem::Pool::Upload, 64).unwrap();
    let (probe, rx) = q.probe();
    assert!(crate::host::on_destroy(&buffer, probe));
    pool.arenas.push(Some(Arena { buffer, data, used: 64, card: false, usage: Usage::default() }));
    q.during_turn(|| gpu.host.during_submission(|| {
        assert!(pool.trim(0, 0).is_empty());
        assert_eq!(pool.trim(0, IDLE_MS).len(), 1);
        assert!(pool.arenas[0].is_none());
    }));
    assert_eq!(rx.try_recv().unwrap(), (true, true));
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
mod device_test;
