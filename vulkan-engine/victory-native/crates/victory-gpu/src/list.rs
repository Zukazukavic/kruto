//! Command allocators and command lists.
//!
//! The title's inlined code writes packets into a list only while its put
//! pointer is below a limit, and calls the list's method otherwise. Our
//! lists keep the pointer and every limit at zero, so every command reaches
//! the table as a call.
//!
//! Each list records onto a host command list as its methods are called
//! (decision 0007); draw state lives in `crate::draw`. Methods not
//! written yet log once with their caller, so a run lists what to do next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::offset_of;

use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::queue::Written;
use crate::resource::PAGEABLE_IIDS;

#[cfg(host_d3d12)]
pub(crate) mod thin;

const ALLOCATOR_IIDS: [Iid; 4] = [
    guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// The list interfaces up to `ID3D12GraphicsCommandList6` (the table has
/// all their slots): those whose ids are the same as on PC, the console's
/// own List5 and List6 (the title asks for List6), then the
/// device child's.
const LIST_IIDS: [Iid; 10] = [
    guid(
        0x7116d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    guid(
        0x553103fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    guid(
        0x38c3e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    guid(
        0x6fda83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    guid(
        0x8754318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Allocator {
    object: Object,
    kind: u32,
}

/// The layout the title's inlined code reads.
#[repr(C)]
struct List {
    object: Object,
    kind: u32,
    /// The put pointer, then the plain, draw, API and unbiased API limits:
    /// all zero, so every inline check fails.
    put: [u64; 5],
    reserved: [u32; 64],
    /// State the inline code keeps for building packets; unused by us.
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    /// Newer titles' lists are larger: the title's state flush
    /// (title+0x32786) copies a pipeline's 32 bytes to +0x544..+0x564 and
    /// tests +0x548, so its layout runs past 0x560. Its size is unknown;
    /// this keeps our fields clear of whatever the title writes there.
    newer: [u32; 256],
    /// Ours, after the console layout: memory handed out by
    /// [`allocate_upload`], kept until the list is reset; the host list the
    /// calls record into (decision 0007), and the draw state the title set.
    uploads: std::sync::Mutex<Vec<Upload>>,
    #[cfg(host_d3d12)]
    host: Option<crate::host::HostList>,
    #[cfg(host_d3d12)]
    state: std::sync::Mutex<crate::draw::State>,
    /// The parts of the recording before `host`, in order, each closed: the
    /// list is cut at its waits for memory values ([`cut`]).
    #[cfg(host_d3d12)]
    earlier: Vec<Part>,
    /// The waits recorded before the first work of `host`: the queue stands
    /// at them before it runs `host`.
    #[cfg(host_d3d12)]
    gate: Vec<ValueWait>,
    /// With `VICTORY_THIN=1`, of a list the title has: what it wrote down
    /// ([`thin`]; then there is no `host`).
    #[cfg(host_d3d12)]
    thin: thin::Front,
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    direct: Option<Box<std::sync::Mutex<crate::vulkan::commands::Recording>>>,
}

/// One part of a title list cut at its waits: the waits the queue stands
/// at, then the host list that runs once they are met.
#[cfg(host_d3d12)]
struct Part {
    waits: Vec<ValueWait>,
    host: crate::host::HostList,
}
const _: () = assert!(offset_of!(List, put) == 0x18);
const _: () = assert!(offset_of!(List, pipeline_shadow) + 32 == 0x560);

/// Runs `f` with the host list and draw state of a title list, if there
/// is a host GPU.
#[cfg(host_d3d12)]
fn with_state(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    with_state_on(host_list(this), this, f);
}

/// As [`with_state`], for a call that only changes what the next draw or
/// dispatch binds, which records nothing until then: not counted as a title
/// call ([`crate::host::HostList::title_call`]); an indirect execution held
/// back may still be joined if the binding stays as it was
/// ([`crate::indirect::merge`]).
#[cfg(host_d3d12)]
fn with_binding(this: This, f: impl FnOnce(&mut crate::draw::State)) {
    with_state_on(host_list_held(this), this, |_, s| f(s));
}

/// As [`with_state`], with `list`, the host list of `this` as it was taken.
#[cfg(host_d3d12)]
fn with_state_on(
    list: Option<&crate::host::HostList>,
    this: This,
    f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State),
) {
    let Some(list) = list else { return };
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // SAFETY: the title passes one of our lists.
    let state = unsafe { &(*this.cast::<List>()).state };
    f(list, &mut state.lock().unwrap_or_else(|e| e.into_inner()));
    #[cfg(feature = "diagnostics")]
    crate::copystat::recorded(started);
}

/// Work of ours at a place in a title list (DLSS in place of the title's
/// FidelityFX upscaling, `crate::streamline`): it is given the host list
/// there and says whether it recorded into it; if it did, what the title set
/// is set again before the title's next draw or dispatch.
#[cfg(host_d3d12)]
pub(crate) type External = Box<dyn FnOnce(&crate::host::HostList) -> bool + Send>;

/// Runs `work` at this place of title list `this`: now, or, with
/// `VICTORY_THIN=1`, when the list's calls are translated (in their order).
/// False if the list records nowhere.
#[cfg(host_d3d12)]
pub(crate) fn external(this: This, work: External) -> bool {
    if this.is_null() {
        return false;
    }
    let work = match thin::put_external(this, work) {
        Ok(()) => return true,
        Err(work) => work,
    };
    if host_list(this).is_none() {
        return false;
    }
    run_external(this, work);
    true
}

/// Hardware ray tracing (`VICTORY_NATIVE_RT=1`): called only by the wrappers
/// of the title's builder library (`crate::dxr`), after the builder
/// recorded into list `this`. Seals the producer part at the call (later
/// skinning or copies on the same list must not change what the build
/// reads); the host sends the batch to the sidecar right after that part
/// ([`crate::host::HostList::set_dxr`]). With `VICTORY_THIN=1` the boundary
/// is written into the stream and made when the stream is translated.
/// From foxhound PR #40 (47deda8), there from aleksesipenko/VIctory-RTX
/// 32a6462 (GPL-3.0).
#[cfg(host_d3d12)]
pub(crate) fn queue_dxr(this: This, batch: crate::dxr::Captured) {
    // The direct Vulkan host has no sidecar, and its lists are not written down: asking for
    // either would ask for the reference host and poison the queue (`reference-device-request`
    // under `VICTORY_THIN=1`). The loader does not bind the wrappers that call this there
    // (nativ64-victory `imports.rs`); should one be bound anyway, its batch goes no further.
    #[cfg(feature = "direct-vulkan")]
    if crate::vulkan::active() {
        crate::dxr::unrecorded(batch.count(), "direct Vulkan host");
        crate::vulkan::refused("native-rt-batch");
        return;
    }
    if this.is_null() {
        crate::dxr::unrecorded(batch.count(), "null list");
        return;
    }
    let batch = match thin::put_dxr(this, batch) {
        Ok(()) => return,
        Err(batch) => batch,
    };
    dxr_boundary(this, batch);
}

/// [`queue_dxr`]'s cut: the part so far carries `batch` and is closed, a
/// fresh host list continues with what the title set (as [`cut`] does at
/// a wait for a memory value).
#[cfg(host_d3d12)]
fn dxr_boundary(this: This, batch: crate::dxr::Captured) {
    if this.is_null() {
        crate::dxr::unrecorded(batch.count(), "null list");
        return;
    }
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time (the title's, or the thin translation's) and is not
    // submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = list.host.as_ref() else {
        crate::dxr::unrecorded(batch.count(), "no backing list");
        return;
    };
    let Some(fresh) = fresh_list() else {
        crate::host::fail(format_args!("cannot split native RT producer list"));
    };
    current.set_dxr(batch);
    current.close();
    let done = list.host.replace(fresh).expect("checked above");
    list.earlier.push(Part {
        waits: std::mem::take(&mut list.gate),
        host: done,
    });
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_ref() {
        list.state.lock().unwrap_or_else(|e| e.into_inner()).replay(host);
    }
}

/// [`external`]'s work on the list that records `this`'s calls.
#[cfg(host_d3d12)]
fn run_external(this: This, work: External) {
    with_state(this, |host, state| {
        if work(host) {
            state.wrote();
            state.replay(host);
        }
    });
}

/// The submission of `lists` has run: each gives its descriptor tables'
/// slots back ([`crate::draw::State::tables_done`]). A list cut at waits
/// keeps them: its state goes with its last part.
#[cfg(host_d3d12)]
pub(crate) fn tables_done(lists: &[This]) {
    for &this in lists {
        if this.is_null() {
            continue;
        }
        // SAFETY: the title passes our lists.
        let list = unsafe { &*this.cast::<List>() };
        if list.earlier.is_empty() {
            list.state.lock().unwrap_or_else(|e| e.into_inner()).tables_done();
        }
    }
}

/// The host list behind a title list, if there is a host GPU, for a call
/// that records into it: counted as a title call, which records an
/// indirect execution held back first ([`crate::host::HostList::title_call`]).
#[cfg(host_d3d12)]
pub(crate) fn host_list<'a>(this: This) -> Option<&'a crate::host::HostList> {
    let list = host_list_held(this)?;
    list.title_call();
    Some(list)
}

/// As [`host_list`], not counted as a title call and recording nothing:
/// for an indirect execution, which may join the one held back
/// ([`crate::indirect::merge`]), and for calls that only change the binding
/// ([`with_binding`]).
#[cfg(host_d3d12)]
fn host_list_held<'a>(this: This) -> Option<&'a crate::host::HostList> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our lists.
    unsafe { (*this.cast::<List>()).host.as_ref() }
}

/// The host side of a submitted list, taken from it: a queue that waits
/// for a fence runs it later, and the title may reset the list meanwhile.
/// With it go the upload memory and the dynamic descriptor slots its
/// commands name, kept until it has run.
#[cfg(host_d3d12)]
pub(crate) struct Detached {
    host: crate::host::HostList,
    _uploads: Vec<Upload>,
    _state: crate::draw::State,
}

#[cfg(host_d3d12)]
impl Detached {
    pub(crate) fn host(&self) -> &crate::host::HostList {
        &self.host
    }

    /// Releases this list's dynamic descriptor slots once its GPU submission
    /// has completed, without waiting for the full `bury_lag` allocator delay.
    pub(crate) fn release_tables(&mut self) {
        self._state.tables_done();
    }

    /// It was sent to the card (for `crate::host::slot_stats`).
    pub(crate) fn sent(&mut self) {
        self._state.slots_at(2);
    }
}

/// A host list that has run and waits to be used again, the bytes of
/// upload memory it keeps, and when it was put there ([`idle_trim`]).
#[cfg(host_d3d12)]
struct Idle(crate::host::HostList, u64, u64);

// SAFETY: D3D12 objects are free-threaded, and an idle list is touched by
// nobody until it is taken out again.
#[cfg(host_d3d12)]
unsafe impl Send for Idle {}

/// Host lists that have run, reset and ready to record: the host side of
/// a list a queue held, or of a part of a list cut at a wait, is taken
/// from the title's list at its submission, and the title's list needs
/// another. Each was made new and thrown away after its run: a hundred a
/// frame in gameplay, each two command allocators and two lists, and for
/// four in ten a budget and an argument buffer (run 61: "104 host lists
/// made 21.2 ms" a frame, and the graphics kernel's time to free them).
#[cfg(host_d3d12)]
static IDLE: std::sync::Mutex<(Vec<Idle>, u64)> = std::sync::Mutex::new((Vec::new(), 0));

/// The most host lists kept idle (128 were too few: flights land several at
/// a time, so lists were thrown away and others made in the same frame, with
/// their preludes and buffers, 12 % of the submitting thread in the opening,
/// profile cpu-1), and the most upload memory they may keep
/// between them (a list keeps scratch chunks over a reset only while lists
/// do not share them, `VICTORY_SCRATCH_POOL=0`).
#[cfg(host_d3d12)]
const IDLE_MOST: (usize, u64) = (512, 256 << 20);

// Idle-list trim: memory stack by skornuta (skornuta/victory-memory-stack 57fb136, GPL-3.0),
// patch 13 (and the idle trim of its base).

/// Idle lists destroyed by [`idle_trim`] since the start.
#[cfg(host_d3d12)]
pub(crate) static TRIMMED_LISTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// After how many seconds an idle list nobody took is destroyed, with its
/// command allocators: `VICTORY_LIST_POOL_IDLE_S=<seconds>`, or with
/// `VICTORY_ALLOCATOR_TRIM=1` its time (`crate::host::allocator_trim`);
/// neither: never, as before. The pool is last in, first out, so the
/// oldest entries are the surplus of a spike.
#[cfg(host_d3d12)]
fn idle_trim() -> Option<u64> {
    static S: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        std::env::var("VICTORY_LIST_POOL_IDLE_S")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .filter(|&s| s > 0)
            .or_else(crate::host::allocator_trim)
    })
}

/// How many of the first of `pushed_at` (oldest first) are older than
/// `max_age` at `now`.
#[cfg_attr(not(host_d3d12), allow(dead_code))]
fn stale(pushed_at: impl Iterator<Item = u64>, now: u64, max_age: u64) -> usize {
    pushed_at.take_while(|&t| now.saturating_sub(t) > max_age).count()
}

/// Whether host lists that have run are used again (on by default;
/// `VICTORY_LIST_POOL=0`: each is made new and thrown away, as before).
#[cfg(host_d3d12)]
fn pools() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIST_POOL").is_none_or(|v| v != "0"))
}

/// A host list open for recording: one that has run, as a title's list is
/// after its reset, or a new one.
#[cfg(host_d3d12)]
fn fresh_list() -> Option<crate::host::HostList> {
    let idle = {
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        let taken = idle.0.pop();
        if let Some(Idle(_, bytes, _)) = &taken {
            idle.1 -= bytes;
        }
        taken
    };
    match idle {
        Some(Idle(list, _, _)) => Some(list),
        None => crate::host::host().and_then(|h| h.new_list().ok()),
    }
}

/// The host sides of lists whose submission has run (submissions are
/// waited for; `ran` names the ones it ran, by their place in `lists`):
/// what they held is let go, as before, and the host lists are reset and
/// kept for [`fresh_list`]. Counted as landed by [`landed::OTHER`].
#[cfg(host_d3d12)]
pub(crate) fn recycle(lists: Vec<Detached>, ran: &[usize]) {
    recycle_by(lists, ran, landed::OTHER);
}

/// The places of [`LANDED`]: what landing host lists ([`recycle_by`]) did,
/// in nanoseconds or as counts, since the last frame line.
#[cfg(host_d3d12)]
pub(crate) mod landed {
    /// Batches (a flight's lists, or a waited submission's).
    pub(crate) const BATCHES: usize = 0;
    /// Host lists in them, and those their submission ran.
    pub(crate) const LISTS: usize = 1;
    pub(crate) const RAN: usize = 2;
    /// Nanoseconds letting go of the lists' draw states (the dynamic
    /// descriptor slots they still hold), and of their upload memory, and
    /// how many uploads.
    pub(crate) const STATES: usize = 3;
    pub(crate) const UPLOADS: usize = 4;
    pub(crate) const UPLOAD_COUNT: usize = 5;
    /// The host lists' resets (`HostList::reset_timed`), by part: what the
    /// list kept (texture states, twins, ...), its scratch chunks and
    /// prelude given back, the command allocator's reset, the list's reset.
    pub(crate) const RESET_KEPT: usize = 6;
    pub(crate) const RESET_GIVEN: usize = 7;
    pub(crate) const RESET_ALLOCATOR: usize = 8;
    pub(crate) const RESET_LIST: usize = 9;
    /// Preludes given back by lists not kept (the pool was full).
    pub(crate) const PRELUDES: usize = 10;
    /// Nanoseconds putting lists in the pool (its lock, the idle trim), and
    /// how many went there.
    pub(crate) const POOL: usize = 11;
    pub(crate) const KEPT: usize = 12;
    /// Nanoseconds destroying the host lists not kept (not run, or no room
    /// in the pool), and how many.
    pub(crate) const DESTROYED_NS: usize = 13;
    pub(crate) const DESTROYED: usize = 14;
    /// All of [`super::recycle_by`].
    pub(crate) const ALL: usize = 15;
    /// Nanoseconds taking the landed lists out of the line of flights
    /// (`crate::host`'s `land`: its lock among them), and handing them to
    /// the landing thread ([`super::give_back`]; with the batches it landed
    /// itself for the bound, which are counted above as well).
    pub(crate) const LINE: usize = 16;
    pub(crate) const HANDING: usize = 17;
    pub(crate) const COUNT: usize = 18;

    /// Who landed them: the submitting thread (after a sending), other
    /// threads (the thread that settles flights and looks at what queues
    /// hold, a waited submission's), the landing thread ([`super::give_back`]).
    pub(crate) const SUBMITTING: usize = 0;
    pub(crate) const OTHER: usize = 1;
    pub(crate) const THREAD: usize = 2;
}

/// See [`landed`]; by who landed the lists. Some twenty clock reads a list,
/// summed per batch.
#[cfg(host_d3d12)]
pub(crate) static LANDED: [[std::sync::atomic::AtomicU64; landed::COUNT]; 3] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; landed::COUNT] }; 3];

/// Sums of one batch for [`LANDED`], kept while it is landed.
#[cfg(host_d3d12)]
struct Laps {
    at: std::time::Instant,
    sums: [u64; landed::COUNT],
}

#[cfg(host_d3d12)]
impl Laps {
    fn begin() -> Laps {
        Laps { at: std::time::Instant::now(), sums: [0; landed::COUNT] }
    }

    /// What came since the last lap was place `i`.
    fn lap(&mut self, i: usize) {
        let now = std::time::Instant::now();
        self.sums[i] += (now - self.at).as_nanos() as u64;
        self.at = now;
    }

    fn count(&mut self, i: usize, n: usize) {
        self.sums[i] += n as u64;
    }

    fn add_to(&self, who: usize) {
        for (sum, total) in self.sums.iter().zip(&LANDED[who]) {
            if *sum != 0 {
                total.fetch_add(*sum, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// [`recycle`], counted in [`LANDED`] as landed by `who` ([`landed`]).
#[cfg(host_d3d12)]
pub(crate) fn recycle_by(lists: Vec<Detached>, ran: &[usize], who: usize) {
    use landed::*;
    let began = std::time::Instant::now();
    let mut laps = Laps::begin();
    laps.count(BATCHES, 1);
    laps.count(LISTS, lists.len());
    if !pools() {
        laps.count(DESTROYED, lists.len());
        drop(lists);
        laps.lap(DESTROYED_NS);
        laps.sums[ALL] += began.elapsed().as_nanos() as u64;
        laps.add_to(who);
        return;
    }
    for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
        laps.at = std::time::Instant::now();
        // The descriptor slots and the upload memory its commands named.
        drop(_state);
        laps.lap(STATES);
        laps.count(UPLOAD_COUNT, _uploads.len());
        drop(_uploads);
        laps.lap(UPLOADS);
        if !ran.contains(&i) {
            drop(host);
            laps.lap(DESTROYED_NS);
            laps.count(DESTROYED, 1);
            continue;
        }
        laps.count(RAN, 1);
        if IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.len() >= IDLE_MOST.0 {
            // Its submission has run: its prelude serves another list.
            host.give_prelude();
            laps.lap(PRELUDES);
            drop(host);
            laps.lap(DESTROYED_NS);
            laps.count(DESTROYED, 1);
            continue;
        }
        // As the title's reset does: what the list kept for its commands
        // goes, its allocators stay.
        let parts = host.reset_timed();
        for (place, ns) in [RESET_KEPT, RESET_GIVEN, RESET_ALLOCATOR, RESET_LIST].into_iter().zip(parts) {
            laps.sums[place] += ns;
        }
        laps.at = std::time::Instant::now();
        let bytes = host.scratch_kept();
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        if idle.0.len() < IDLE_MOST.0 && idle.1 + bytes <= IDLE_MOST.1 {
            let now = crate::host::now_ms();
            idle.0.push(Idle(host, bytes, now));
            idle.1 += bytes;
            laps.count(KEPT, 1);
            // With `VICTORY_ALLOCATOR_TRIM=1` (memory stack by skornuta,
            // skornuta/victory-memory-stack 57fb136, GPL-3.0): lists the
            // frames did not need for that long are destroyed, with their
            // allocators. Their submissions have run, as every idle list's.
            if let Some(secs) = idle_trim() {
                let n = stale(idle.0.iter().map(|i| i.2), now, secs * 1000);
                let gone: Vec<Idle> = idle.0.drain(..n).collect();
                idle.1 -= gone.iter().map(|i| i.1).sum::<u64>();
                TRIMMED_LISTS.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                drop(idle);
                drop(gone);
            }
            laps.lap(POOL);
        } else {
            drop(idle);
            laps.lap(POOL);
            drop(host);
            laps.lap(DESTROYED_NS);
            laps.count(DESTROYED, 1);
        }
    }
    laps.sums[ALL] += began.elapsed().as_nanos() as u64;
    laps.add_to(who);
}

/// Whether landed host lists are reset and given back by a thread of
/// their own, the landing thread (`VICTORY_LAND_THREAD`, on; `=0`: by the
/// thread that takes them out of the line, as before).
///
/// On the submitting thread that was 28-35 ms of a 92 ms frame on native
/// vkd3d-proton (RTX 5090, about 200 lists a frame: "after the sending" on
/// the frame line), where players on Windows see 1-4 ms. Much of it is
/// vkd3d-proton's, as far as the test `landing_bench` shows: an allocator's reset
/// gives its scratch buffers back to the device, which keeps 32 spare of
/// a kind and frees the rest (`vkFreeMemory`), and the next recordings
/// allocate new ones. With some 800 host lists alive (the flights of
/// `bury_lag`) and 200 landed a frame that is most of them: with 24
/// indirect dispatches a list, 35-39 us a list in the allocator's reset on
/// the RTX 5090 (8-10 on the Radeon) against 1.5 with the device keeping
/// 1024 (a patched vkd3d-proton), and twice the recording's time.
///
/// What changes, and why it holds:
/// - The lists handed over are those `crate::host`'s `land` takes out of the
///   line: their flights have landed (the card has run them, their fence
///   was reached and seen by the thread that landed them, which handed them
///   over under the line's lock, and from there under the landing thread's)
///   and they are [`bury_lag`](crate::host) flights old. Each was closed
///   before its submission, nothing records into it, and nobody else holds
///   it: a host list belongs to one flight. So its command allocator is
///   reset with no list of it recording and nothing of it on the card, as
///   D3D12 asks, and on one thread at a time (the batch's owner).
/// - The thread that settles flights already landed lists beside the
///   submitting thread (when the relay pokes it), holding no lock of ours:
///   the landing thread holds none either. What the drops take (dynamic
///   descriptor slots, upload arenas, the pool, preludes, scratch chunks,
///   texture states) are locks of their own, taken and let go inside the
///   drop; nothing there is the submitting thread's, and nothing waits for
///   the landing thread while holding them.
/// - A list taken from the pool ([`fresh_list`]) while the landing thread
///   still holds lists that would have been there is made new. So that a
///   landing thread that falls behind cannot grow the lists without end,
///   it holds at most [`land_thread_lists`] lists (queued and in hand); past
///   that the thread handing over lands the oldest batches itself, and the
///   new one if it still does not fit. The lists made meanwhile are at
///   most that many, and [`IDLE_MOST`] lets the surplus go once it is back.
/// - Batches are landed in the order they were handed over (the landing
///   thread takes the oldest first; so does a thread landing for the bound).
/// - With the device lost a reset fails as before (`crate::host::fail`),
///   now on the landing thread. There is no teardown of the host: at the
///   end of the process the thread is left as it is, with what it holds,
///   as the line of flights is. [`Lander::stop`] lands what is queued and
///   joins the thread (the tests' teardown).
#[cfg(host_d3d12)]
pub(crate) fn land_thread() -> bool {
    crate::toggled!("VICTORY_LAND_THREAD")
}

/// The most host lists the landing thread holds ([`land_thread`]):
/// `VICTORY_LAND_THREAD_LISTS`, 256 (about a frame and a quarter of
/// gameplay's lists).
#[cfg(host_d3d12)]
pub(crate) fn land_thread_lists() -> usize {
    static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_LAND_THREAD_LISTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(256).max(1)
    })
}

/// Since the last frame line, of the landing thread ([`land_thread`]):
/// batches handed over, batches the thread handing over landed itself for
/// the bound, and the most lists it held at once.
#[cfg(host_d3d12)]
pub(crate) static LAND_THREAD: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// A flight's landed host lists and those of them it ran, for the landing
/// thread.
#[cfg(host_d3d12)]
struct Batch(Vec<Detached>, Vec<usize>);

// SAFETY: D3D12 objects (free-threaded) and host lists nothing records
// into, held by one thread at a time (as `crate::host`'s line holds them).
#[cfg(host_d3d12)]
unsafe impl Send for Batch {}

#[cfg(host_d3d12)]
static LANDER: Lander<Batch> = Lander::new(land_thread_lists, |Batch(lists, ran), who| recycle_by(lists, &ran, who));

/// Lands the host lists of landed flights, oldest first: hands them to the
/// landing thread ([`land_thread`]), or with it off resets and gives them
/// back here, as before. `who`: the caller ([`landed`]).
#[cfg(host_d3d12)]
pub(crate) fn give_back(batches: Vec<(Vec<Detached>, Vec<usize>)>, who: usize) {
    if batches.is_empty() {
        return;
    }
    let on = land_thread();
    let handing = std::time::Instant::now();
    for (lists, ran) in batches {
        let n = lists.len();
        let given = hand_over(&LANDER, on, Batch(lists, ran), n, who);
        if !on {
            continue;
        }
        LAND_THREAD[0].fetch_add(u64::from(given.handed), std::sync::atomic::Ordering::Relaxed);
        if given.here > 0 {
            LAND_THREAD[1].fetch_add(given.here as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
    if !on {
        return;
    }
    LAND_THREAD[2].fetch_max(LANDER.take_most_held() as u64, std::sync::atomic::Ordering::Relaxed);
    LANDED[who][landed::HANDING].fetch_add(handing.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// A batch to `lander` ([`Lander::give`]); with `on` false landed here, as
/// before there was a landing thread (which is then not made).
#[cfg(host_d3d12)]
fn hand_over<T: Send + 'static>(lander: &'static Lander<T>, on: bool, batch: T, lists: usize, who: usize) -> Given {
    if on {
        return lander.give(batch, lists, who);
    }
    (lander.land)(batch, who);
    Given { handed: false, here: 1 }
}

/// A thread that lands batches of `T` in the order they are given
/// ([`Lander::give`]), holding at most `most()` lists of them at once.
/// `land(batch, who)` lands one, for `who` ([`landed`]): the landing
/// thread's [`landed::THREAD`], or the giver's own when it lands one itself.
#[cfg(host_d3d12)]
pub(crate) struct Lander<T> {
    held: std::sync::Mutex<Held<T>>,
    /// Told when a batch is queued or the thread is to stop.
    moved: std::sync::Condvar,
    /// Told when the thread has landed a batch, and when it is gone.
    done: std::sync::Condvar,
    most: fn() -> usize,
    land: fn(T, usize),
}

#[cfg(host_d3d12)]
struct Held<T> {
    /// Batches not taken yet, oldest first, with their lists.
    queue: std::collections::VecDeque<(T, usize)>,
    /// Lists queued and in the thread's hands.
    lists: usize,
    /// The most `lists` since [`Lander::take_most_held`].
    most_held: usize,
    thread: Landing,
    stop: bool,
}

#[cfg(host_d3d12)]
enum Landing {
    /// Made at the first batch given.
    Unborn,
    #[cfg_attr(not(test), allow(dead_code))]
    Running(Option<std::thread::JoinHandle<()>>),
    /// Stopped, or could not be made: batches are landed by the giver.
    Gone,
}

/// What [`Lander::give`] did: whether the batch went to the thread, and how
/// many batches (the oldest queued, or this one) the giver landed itself.
#[cfg(host_d3d12)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Given {
    pub(crate) handed: bool,
    pub(crate) here: usize,
}

#[cfg(host_d3d12)]
impl<T: Send + 'static> Lander<T> {
    pub(crate) const fn new(most: fn() -> usize, land: fn(T, usize)) -> Lander<T> {
        Lander {
            held: std::sync::Mutex::new(Held {
                queue: std::collections::VecDeque::new(),
                lists: 0,
                most_held: 0,
                thread: Landing::Unborn,
                stop: false,
            }),
            moved: std::sync::Condvar::new(),
            done: std::sync::Condvar::new(),
            most,
            land,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Held<T>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Gives `batch`, of `lists` lists, to the thread (made now if it is
    /// not yet). Past the bound the oldest queued batches are landed here
    /// first, and `batch` too if it still does not fit; with the thread
    /// gone, `batch` is landed here.
    pub(crate) fn give(&'static self, batch: T, lists: usize, who: usize) -> Given {
        let mut held = self.lock();
        if matches!(held.thread, Landing::Unborn) {
            held.thread = match std::thread::Builder::new().name("victory-land-lists".into()).spawn(move || self.run()) {
                Ok(handle) => Landing::Running(Some(handle)),
                Err(e) => {
                    tracing::warn!(error = %e, "no thread to land host lists: they are landed where they are taken (VICTORY_LAND_THREAD)");
                    Landing::Gone
                }
            };
        }
        if held.stop || matches!(held.thread, Landing::Gone) {
            drop(held);
            (self.land)(batch, who);
            return Given { handed: false, here: 1 };
        }
        let most = (self.most)();
        let mut here = 0;
        while held.lists + lists > most {
            let Some((oldest, n)) = held.queue.pop_front() else { break };
            held.lists -= n;
            drop(held);
            (self.land)(oldest, who);
            here += 1;
            held = self.lock();
        }
        if held.lists + lists > most {
            drop(held);
            (self.land)(batch, who);
            return Given { handed: false, here: here + 1 };
        }
        held.queue.push_back((batch, lists));
        held.lists += lists;
        held.most_held = held.most_held.max(held.lists);
        drop(held);
        self.moved.notify_one();
        Given { handed: true, here }
    }

    /// The landing thread: the oldest batch first, until stopped with
    /// nothing queued.
    fn run(&self) {
        let mut held = self.lock();
        loop {
            if let Some((batch, n)) = held.queue.pop_front() {
                drop(held);
                (self.land)(batch, landed::THREAD);
                held = self.lock();
                held.lists -= n;
                self.done.notify_all();
                continue;
            }
            if held.stop {
                held.thread = Landing::Gone;
                drop(held);
                self.done.notify_all();
                return;
            }
            held = self.moved.wait(held).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until the thread holds nothing (at once if there is none).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn drain(&self) {
        let mut held = self.lock();
        while held.lists > 0 && matches!(held.thread, Landing::Running(_)) {
            held = self.done.wait(held).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Stops the thread once it has landed what is queued, and joins it;
    /// later batches are landed by their givers.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn stop(&self) {
        let handle = {
            let mut held = self.lock();
            held.stop = true;
            match &mut held.thread {
                Landing::Running(handle) => handle.take(),
                _ => None,
            }
        };
        self.moved.notify_all();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    /// Whether the landing thread is running.
    #[cfg_attr(not(test), allow(dead_code))]
    fn running(&self) -> bool {
        matches!(self.lock().thread, Landing::Running(_))
    }

    /// The most lists held since the last call.
    pub(crate) fn take_most_held(&self) -> usize {
        let mut held = self.lock();
        let now = held.lists;
        std::mem::replace(&mut held.most_held, now)
    }
}


/// A wait for a memory value recorded into list `this`, with waits cut
/// into lists (`crate::queue::cuts`). On the console the queue runs the
/// list up to the wait, stands there until the value is in memory, and
/// runs on; the list's bottom-of-pipe writes before the wait are done by
/// then, and other queues may be waiting for exactly those. So the
/// recording is cut here: the host list so far is closed and kept as a
/// part of its own ([`Part`]), the title's calls record into a new host
/// list from here on, and the wait stands before that one. A submission
/// then gives the queue the parts in order ([`detach_parts`]).
///
/// A wait before any work (the first call after a reset, or a wait right
/// after another) cuts nothing: it joins the waits before the current
/// host list.
/// shortcut: a bottom-of-pipe write is done when its part has run, not at
/// its place in the part: a queue waiting for it starts later than on the
/// console, never earlier, and nothing can wait for itself that way (a
/// part has no wait after its first work).
#[cfg(host_d3d12)]
fn cut(this: This, wait: ValueWait) {
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = list.host.as_ref() else {
        return;
    };
    if current.untouched() {
        list.gate.push(wait);
        return;
    }
    let Some(fresh) = fresh_list() else {
        // shortcut: without a new host list the wait stands before the part
        // it was recorded in.
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("no host list for the part after a wait: the wait moves to the part's start"));
        list.gate.push(wait);
        return;
    };
    current.close();
    static CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        tracing::info!(parts = list.earlier.len() + 2, "a list is cut at a wait for a memory value");
    }
    if let Some(done) = list.host.replace(fresh) {
        let waits = std::mem::replace(&mut list.gate, vec![wait]);
        list.earlier.push(Part { waits, host: done });
    }
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_ref() {
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay(host);
    }
}

/// Whether list `this` recorded a wait for a memory value (with waits cut
/// into lists).
#[cfg(host_d3d12)]
pub(crate) fn cut_list(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: one of our lists, closed and submitted: nothing records
    // into it.
    let list = unsafe { &*this.cast::<List>() };
    !list.earlier.is_empty() || !list.gate.is_empty()
}

/// What a queue is given for submitted lists that were cut at their waits:
/// the waits it stands at, the host lists it runs once they are met, and
/// the order those run in.
#[cfg(host_d3d12)]
pub(crate) type Parts = Vec<(Vec<ValueWait>, Vec<Detached>, Vec<usize>)>;

/// Takes the host sides of the submitted `lists`, part by part ([`cut`]),
/// and leaves each list a new, closed host list for its next reset, as
/// [`detach`] does. What comes back is in the order the queue runs it: a
/// new entry starts at every part that has waits; host lists without
/// waits join the entry before them. The list's upload memory and draw
/// state (its dynamic descriptor slots) go with its last part, which runs
/// last.
/// shortcut: a list the submission names a second time runs again only if
/// it has one part and that part is in the entry being filled; otherwise
/// the second naming is dropped (logged once).
#[cfg(host_d3d12)]
pub(crate) fn detach_parts(lists: &[This]) -> Parts {
    let mut parts: Parts = vec![(Vec::new(), Vec::new(), Vec::new())];
    // The lists taken: where its one host list is (entry, place), or none
    // for a list of several parts.
    let mut seen: Vec<(This, Option<(usize, usize)>)> = Vec::new();
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some(&(_, at)) = seen.iter().find(|(t, _)| *t == this) {
            match at {
                Some((entry, place)) if entry + 1 == parts.len() => parts[entry].2.push(place),
                _ => {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!("a list named twice by a submission that waits for memory values runs once")
                    });
                }
            }
            continue;
        }
        let Some(fresh) = fresh_list() else {
            continue;
        };
        // A new host list is open; the title's next call on its list is a
        // reset, which finds it so (or wants it closed).
        fresh.leave_open();
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let Some(host) = list.host.replace(fresh) else {
            continue;
        };
        // (Submitted again without a reset: it runs closed, empty.)
        host.close_if_left_open();
        let earlier = std::mem::take(&mut list.earlier);
        let gate = std::mem::take(&mut list.gate);
        let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
        let mut state = std::mem::take(&mut *list.state.lock().unwrap_or_else(|e| e.into_inner()));
        state.slots_at(1);
        let single = earlier.is_empty() && gate.is_empty();
        let mut pieces: Vec<(Vec<ValueWait>, Detached)> = earlier
            .into_iter()
            .map(|part| {
                (
                    part.waits,
                    Detached {
                        host: part.host,
                        _uploads: Vec::new(),
                        _state: Default::default(),
                    },
                )
            })
            .collect();
        pieces.push((
            gate,
            Detached {
                host,
                _uploads: uploads,
                _state: state,
            },
        ));
        let mut last = None;
        for (waits, detached) in pieces {
            if !waits.is_empty() {
                parts.push((waits, Vec::new(), Vec::new()));
            }
            let entry = parts.len() - 1;
            let (_, taken, order) = &mut parts[entry];
            let place = taken.len();
            order.push(place);
            taken.push(detached);
            last = Some((entry, place));
        }
        seen.push((this, if single { last } else { None }));
    }
    // (The first entry is empty if the first list begins with a wait.)
    parts.retain(|(_, taken, _)| !taken.is_empty());
    parts
}

/// Takes the host sides of submitted lists (each once, however often the
/// submission names it) and leaves each list a new, closed host list for
/// its next reset: what was taken, and which of them run in what order.
#[cfg(host_d3d12)]
pub(crate) fn detach(lists: &[This]) -> (Vec<Detached>, Vec<usize>) {
    let mut taken: Vec<(This, Detached)> = Vec::new();
    let mut order = Vec::new();
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some(i) = taken.iter().position(|(t, _)| *t == this) {
            order.push(i);
            continue;
        }
        let Some(fresh) = fresh_list() else {
            continue;
        };
        // A new host list is open; the title's next call on its list is a
        // reset, which finds it so (or wants it closed).
        fresh.leave_open();
        let list = this.cast_mut().cast::<List>();
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let (host, uploads, state) = unsafe {
            let Some(host) = (*list).host.replace(fresh) else {
                continue;
            };
            // (Submitted again without a reset: it runs closed, empty.)
            host.close_if_left_open();
            let uploads =
                std::mem::take(&mut *(*list).uploads.lock().unwrap_or_else(|e| e.into_inner()));
            let mut state =
                std::mem::take(&mut *(*list).state.lock().unwrap_or_else(|e| e.into_inner()));
            state.slots_at(1);
            (host, uploads, state)
        };
        order.push(taken.len());
        taken.push((
            this,
            Detached {
                host,
                _uploads: uploads,
                _state: state,
            },
        ));
    }
    (taken.into_iter().map(|(_, d)| d).collect(), order)
}

pub(crate) extern "win64" fn create_allocator(
    _: This,
    kind: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let allocator = Box::new(Allocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind,
    });
    object::hand_out(ALLOCATOR, allocator, iid, &ALLOCATOR_IIDS, out)
}

/// Lists start open, as in D3D12.
pub(crate) extern "win64" fn create_list(
    _: This,
    _nodes: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // One GPU: the node mask is taken, as on the reference host.
    new_list(kind, allocator, pipeline, iid, out)
}

/// The console's list creation: type, flags, node mask and barrier batch
/// size in a description.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ListDesc {
    kind: u32,
    flags: u32,
    nodes: u32,
    barrier_batch: u32,
}

pub(crate) extern "win64" fn create_list_x(
    _: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "console command list");
    // The title creates lists with flags (first title run on the direct Vulkan host,
    // 2026-12-06). The reference host takes the list's type alone, and so does this host: the
    // flags and node mask are logged above, not refused.
    new_list(desc.kind, allocator, pipeline, iid, out)
}

/// `pipeline` is the list's initial pipeline (null: none), bound until the
/// title sets another, as after a reset.
fn new_list(
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    tracing::debug!(kind, "command list");
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    if crate::vulkan::active() {
        return vulkan::create(kind, pipeline, iid, out);
    }
    #[cfg(host_d3d12)]
    if thin::on() {
        let mut list = boxed(kind, pipeline, true);
        list.thin.begin(kind, pipeline);
        return object::hand_out(LIST, list, iid, &LIST_IIDS, out);
    }
    object::hand_out(LIST, boxed(kind, pipeline, false), iid, &LIST_IIDS, out)
}

/// A list; with `thin` one whose calls are written down (it has no host list).
/// The reference host, asked for at every list as the play branch does (the first ask makes
/// its device). Never asked while the direct Vulkan host owns the process: the ask would poison
/// its queues (`reference-device-request`), and its lists are thin.
#[cfg(host_d3d12)]
fn reference_host() -> Option<&'static crate::host::Host> {
    #[cfg(feature = "direct-vulkan")]
    if crate::vulkan::active() {
        return None;
    }
    crate::host::host()
}

fn boxed(kind: u32, pipeline: This, thin: bool) -> Box<List> {
    #[cfg(not(host_d3d12))]
    let _ = thin;
    let list = Box::new(List {
        object: match (crate::device::newer(), thin) {
            (true, false) => Object::new(&NEWER_LIST_FUNCTIONS),
            (false, false) => Object::new(&LIST_FUNCTIONS),
            #[cfg(host_d3d12)]
            (true, true) => Object::new(&NEWER_THIN_FUNCTIONS),
            #[cfg(host_d3d12)]
            (false, true) => Object::new(&THIN_FUNCTIONS),
            #[cfg(not(host_d3d12))]
            _ => Object::new(&LIST_FUNCTIONS),
        },
        kind,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        #[cfg(host_d3d12)]
        host: reference_host().filter(|_| !thin).and_then(|h| match h.new_list() {
            Ok(list) => Some(list),
            Err(e) => {
                tracing::warn!(error = %e, "no host command list");
                None
            }
        }),
        #[cfg(host_d3d12)]
        state: {
            let mut state = crate::draw::State::default();
            state.set_pipeline(pipeline);
            std::sync::Mutex::new(state)
        },
        #[cfg(host_d3d12)]
        earlier: Vec::new(),
        #[cfg(host_d3d12)]
        gate: Vec::new(),
        #[cfg(host_d3d12)]
        thin: Default::default(),
        #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
        direct: None,
    });
    #[cfg(not(host_d3d12))]
    let _ = pipeline;
    list
}

extern "win64" fn allocator_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ALLOCATOR_IIDS).then_some(this);
    object::answer(ALLOCATOR, iid, found, out)
}
extern "win64" fn allocator_release(this: This) -> u32 {
    object::release_boxed::<Allocator>(this)
}
/// Nothing is recorded, so there is nothing to free.
extern "win64" fn allocator_reset(_: This) -> HRESULT {
    S_OK
}

extern "win64" fn list_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(LIST, iid, object::is(iid, &LIST_IIDS).then_some(this), out)
}
extern "win64" fn list_release(this: This) -> u32 {
    object::release_boxed::<List>(this)
}
extern "win64" fn list_type(this: This) -> u32 {
    // SAFETY: `this` is one of our lists.
    unsafe { (*this.cast::<List>()).kind }
}
extern "win64" fn close(this: This) -> HRESULT {
    let _called = crate::timeline::span("the title's Close");
    #[cfg(host_d3d12)]
    if let Some(host) = host_list(this) {
        host.close();
    }
    S_OK
}
extern "win64" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's list Reset");
    // A wait recorded and never submitted goes with the recording.
    VALUE_WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|&(list, _)| list != this as usize);
    // Every submission of the list has run (submissions are waited for).
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).clear();
    // The parts of a recording that was cut and never submitted go with it
    // (a submission takes the parts it runs).
    #[cfg(host_d3d12)]
    {
        // SAFETY: the title passes one of our lists, and neither records
        // into it nor submits it during its reset.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        list.earlier.clear();
        list.gate.clear();
    }
    // Not counted as a title call (`with_state` would): the host list's
    // reset tells a list left open and unused since its submission by its
    // count of title calls (`HostList::leave_open`), and finds it so with
    // nothing to undo. Nor is an indirect execution held back recorded
    // first, as a title call would: it would go into the recording that
    // goes on; the host reset lets it go. (A list left open holds none:
    // an indirect execution into it marks it recorded into.)
    #[cfg(host_d3d12)]
    with_state_on(host_list_held(this), this, |host, state| {
        host.reset();
        state.reset(pipeline);
    });
    crate::pipeline::bound(pipeline);
    #[cfg(not(host_d3d12))]
    let _ = this;
    S_OK
}

/// A resource barrier as titles pass it: type, flags, then a resource and
/// either a subresource and two states (transition) or a second resource
/// (aliasing). The same layout as the host's.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Barrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

/// The barrier on host resources, or `None` if it names a resource the host
/// GPU does not have (buffers so far).
#[cfg(host_d3d12)]
fn host_barrier(list: &crate::host::HostList, b: &Barrier) -> Option<Barrier> {
    use windows::core::Interface;
    let host = |r: This| crate::resource::host_resource(r).map(|h| h.as_raw().cast_const().cast());
    match b.kind {
        0 => {
            // A split barrier's first half: its second half transitions.
            const BEGIN_ONLY: u32 = 1;
            if b.flags & BEGIN_ONLY != 0 {
                return None;
            }
            // shortcut: whole resources, from the state the list tracked
            // (`HostList::transition`); subresources are not told apart.
            let wanted = crate::host::texture_state(b.last as u32);
            let (texture, before) = list.transition(b.first, wanted)?;
            Some(Barrier {
                kind: 0,
                flags: 0,
                first: texture.as_raw().cast_const().cast(),
                second: 0xffff_ffff | (u64::from(before) << 32),
                last: u64::from(crate::host::legal_state(texture, wanted)),
            })
        }
        1 => Some(Barrier {
            first: if b.first.is_null() {
                b.first
            } else {
                host(b.first)?
            },
            second: if b.second == 0 {
                0
            } else {
                host(b.second as This)? as u64
            },
            ..*b
        }),
        2 => Some(Barrier {
            first: if b.first.is_null() {
                b.first
            } else {
                // A depth texture's unordered access is its colour twin's
                // (the host gives the depth texture none): the barrier is
                // on the texture shaders write.
                match crate::resource::twin_resource(b.first) {
                    Some(twin) => twin.as_raw().cast_const().cast(),
                    None => host(b.first)?,
                }
            },
            ..*b
        }),
        _ => None,
    }
}

/// An unordered access barrier on every resource: earlier shader writes
/// finish before later work reads or writes.
const UAV_BARRIER: Barrier = Barrier {
    kind: 2,
    flags: 0,
    first: std::ptr::null(),
    second: 0,
    last: 0,
};

/// Whether a full wait recorded now in the title list `this` has anything
/// to wait for (`crate::draw::State::wait_needed`).
#[cfg(host_d3d12)]
fn wait_needed(this: This) -> bool {
    let Some(list) = host_list_held(this) else {
        return true;
    };
    // SAFETY: the title passes one of our lists.
    let state = unsafe { &(*this.cast::<List>()).state };
    state.lock().unwrap_or_else(|e| e.into_inner()).wait_needed(list)
}

/// Whether a full wait of the title is left out when the call recorded
/// before it on the same host list was a full wait too, with only bindings
/// since (pipeline, tables, views, constants, fixed function state): no
/// shader ran that a second wait could order (`VICTORY_WAIT_SHARE=1`; off by
/// default). Only in lists whose calls are written down ([`thin`]), where
/// every call between the two is seen ([`thin::binds_only`]).
#[cfg(host_d3d12)]
fn wait_share() -> bool {
    crate::asked_for!("VICTORY_WAIT_SHARE")
}

#[cfg(host_d3d12)]
thread_local! {
    /// While a written-down list is translated ([`thin`]): the host list
    /// whose last recorded call was a full wait, 0 if the last was other
    /// work. `None` otherwise.
    static LAST_WAIT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Whether a full wait on `list` is left out ([`wait_share`]). If it is
/// not, the one about to be recorded is noted. (Diagnostics builds count
/// the waits that could be left out whatever the switch says.)
#[cfg(host_d3d12)]
fn wait_shared(list: &crate::host::HostList) -> bool {
    let follows = wait_follows_wait(list);
    #[cfg(feature = "diagnostics")]
    if follows {
        crate::copystat::add(crate::copystat::C::WaitsLeftOut, 1);
    }
    follows && wait_share()
}

/// Whether the call recorded last on `list` was a full wait, with only
/// bindings since ([`LAST_WAIT`]); if not, the full wait about to be
/// recorded is noted as that call.
#[cfg(host_d3d12)]
fn wait_follows_wait(list: &crate::host::HostList) -> bool {
    use windows::core::Interface;
    let at = list.list.as_raw() as usize;
    match LAST_WAIT.get() {
        Some(last) if last == at => true,
        Some(_) => {
            LAST_WAIT.set(Some(at));
            false
        }
        None => false,
    }
}

/// A copy, clear or resolve is recorded into the title list `this`
/// (`crate::draw::State::wrote`).
#[cfg(host_d3d12)]
fn wrote(this: This) {
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists.
    let state = unsafe { &(*this.cast::<List>()).state };
    state.lock().unwrap_or_else(|e| e.into_inner()).wrote();
}

/// Returns the console's barrier "actions" (none).
extern "win64" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    #[cfg(host_d3d12)]
    if let Some(list) = host_list(this)
        && !barriers.is_null()
    {
        if count > 0 {
            with_state(this, |_, state| state.synced());
        }
        // SAFETY: the title passes `count` barriers.
        let barriers = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        // (Up to 15 of the title's, the most, on the stack.)
        let mut few = [UAV_BARRIER; 16];
        let mut many: Vec<Barrier> = Vec::new();
        let mut n = 0;
        for b in barriers.iter().filter_map(|b| host_barrier(list, b)) {
            if barriers.len() < few.len() {
                few[n] = b;
                n += 1;
            } else {
                many.push(b);
            }
        }
        // Buffers have host copies, not resources the barrier can name:
        // a barrier on one waits for every shader write before it.
        if barriers.iter().any(|b| {
            b.kind != 1 && !b.first.is_null() && crate::resource::buffer_bytes(b.first).is_some()
        }) {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
            // (Left out after nothing that writes, with `VICTORY_QUIET_WAITS=1`,
            // and right after another with `VICTORY_WAIT_SHARE=1`.)
            let alone = n == 0 && many.is_empty();
            if !wait_needed(this) || (alone && wait_shared(list)) {
            } else if barriers.len() < few.len() {
                few[n] = UAV_BARRIER;
                n += 1;
            } else {
                many.push(UAV_BARRIER);
            }
        }
        let host: &[Barrier] = if barriers.len() < few.len() { &few[..n] } else { &many };
        // Breadcrumbs: a transition to indirect arguments (vkd3d-proton
        // orders indirect patch work by them).
        const INDIRECT_ARGUMENT: u64 = 0x200;
        if host.iter().any(|b| b.kind == 0 && b.last & INDIRECT_ARGUMENT != 0) {
            list.crumb_indirect_barrier("the title's transition");
        }
        if !host.is_empty() {
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            const _: () = assert!(size_of::<Barrier>() == size_of::<D3D12_RESOURCE_BARRIER>());
            // SAFETY: the same layout; borrowed resource pointers, never
            // released through this slice.
            let host = unsafe {
                std::slice::from_raw_parts(
                    host.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(),
                    host.len(),
                )
            };
            // SAFETY: an open list and live resources.
            unsafe { list.list.ResourceBarrier(host) };
            #[cfg(feature = "diagnostics")]
            list.mark_between(crate::host::between::TITLE_BARRIER);
        }
    }
    0
}

/// Moves a title texture's host copy to `state` in the list, if needed.
#[cfg(host_d3d12)]
pub(crate) fn ensure_state(list: &crate::host::HostList, resource: This, state: u32) {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
    if let Some((texture, before)) = list.transition(resource, state) {
        let state = crate::host::legal_state(texture, state);
        let barrier = crate::host::transition(texture, State(before as i32), State(state as i32));
        // SAFETY: an open list and a live texture.
        unsafe { list.list.ResourceBarrier(&[barrier]) };
        #[cfg(feature = "diagnostics")]
        list.mark_between(crate::host::between::OUR_BARRIER);
    }
}

#[cfg(host_d3d12)]
const COPY_DEST: u32 = 0x400;
#[cfg(host_d3d12)]
const COPY_SOURCE: u32 = 0x800;

/// `len` bytes at `offset` of a title buffer, if they are inside it.
#[cfg(host_d3d12)]
fn buffer_range(buffer: This, offset: u64, len: u64) -> Option<*mut u8> {
    let (data, size) = crate::resource::buffer_bytes(buffer)?;
    let end = offset.checked_add(len)?;
    if end > size {
        tracing::warn!(offset, len, size, "copy outside its buffer");
        return None;
    }
    // SAFETY: inside the buffer, checked above.
    Some(unsafe { data.add(offset as usize) })
}

/// A copy of title memory that `list` records: on the card at its place in
/// the list ([`crate::host::HostList::place_copy`]), or at submission.
#[cfg(host_d3d12)]
fn buffer_copy(this: This, list: &crate::host::HostList, to: *mut u8, from: *const u8, len: usize) {
    if len == 0 {
        return;
    }
    let placed = list.place_copy(to as usize, from as usize, len);
    let late = !placed && crate::host::place::late_size_copy(to as usize, from as usize, len);
    if placed {
        with_state(this, |_, state| state.copied());
    } else if late {
        list.defer_write(to, Written::From(from as u64), len);
    } else {
        list.defer_copy(to, from, len);
    }
}

/// Buffer to buffer: both are host memory, copied at submission.
extern "win64" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    #[cfg(host_d3d12)]
    if let Some(list) = host_list(this)
        && let Some(to) = buffer_range(dst, dst_offset, len)
        && let Some(from) = buffer_range(src, src_offset, len)
    {
        buffer_copy(this, list, to, from, len as usize);
    }
    #[cfg(not(host_d3d12))]
    let _ = (this, dst, dst_offset, src, src_offset, len);
}

/// Whether one of two resources is a target in a stand-in format and the
/// other is not ([`crate::resource::target_format`]): their texels differ
/// in size, so the host cannot copy between them (logged once).
#[cfg(host_d3d12)]
fn unlike(dst: This, src: This) -> bool {
    let unlike = crate::resource::stands_in(dst) != crate::resource::stands_in(src);
    if unlike {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(?dst, ?src, "copy between a stand-in target and title-format texels skipped")
        });
    }
    unlike
}

/// Copies left out because both sides were one host texture
/// ([`copy_resource`], [`copy_texture_region`]), since the start.
#[cfg(host_d3d12)]
pub(crate) static SELF_COPIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

extern "win64" fn copy_resource(this: This, dst: This, src: This) {
    #[cfg(host_d3d12)]
    wrote(this);
    #[cfg(host_d3d12)]
    {
        let Some(list) = host_list(this) else {
            return;
        };
        if let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        ) {
            if unlike(dst, src) {
                return;
            }
            // Two title textures over the same memory have one host
            // texture between them: the copy would be of that texture onto
            // itself, which the host does not allow, and it would change
            // nothing. It was recorded all the same, with the texture left
            // in the source state as the copy's destination (run 205's
            // debug layer: "CopyResource with its destination in the
            // COPY_SOURCE state", 37 times, a 2560x1440 depth texture).
            // Only the two state changes and the copy are left out: what
            // is noted of the textures stays as it was. After
            // triippywhale 6e502b3b.
            let same = windows::core::Interface::as_raw(to) == windows::core::Interface::as_raw(from);
            // A source the title fills itself is uploaded first (upstream
            // PR #671): a copy read whatever the host texture held.
            if crate::texture::title_written(from) {
                crate::texture::upload(list, src, from);
            }
            // Depth textures shaders also write: what they wrote, first.
            list.twin_use(dst, false, true);
            list.twin_use(src, false, false);
            // A destination made level by level gets its levels' memory
            // ahead of this list (`crate::tiles`).
            crate::texture::card_writes(list, dst, to, None);
            crate::texture::host_written(dst);
            if same {
                SELF_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::info!(
                        ?dst,
                        ?src,
                        "a copy between two title textures that share one host texture is left out: the first one"
                    );
                });
                return;
            }
            ensure_state(list, dst, COPY_DEST);
            ensure_state(list, src, COPY_SOURCE);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("copy resource {src:?} to {dst:?}"));
            // SAFETY: an open list and live textures.
            unsafe { list.list.CopyResource(to, from) };
        } else if let (Some((to, a)), Some((from, b))) = (
            crate::resource::buffer_bytes(dst),
            crate::resource::buffer_bytes(src),
        ) {
            buffer_copy(this, list, to, from, a.min(b) as usize);
        }
    }
    #[cfg(not(host_d3d12))]
    let _ = (this, dst, src);
}

extern "win64" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    copy_resource(this, dst, src);
}

/// A copy location as titles pass it, laid out as the host's: a resource,
/// then a subresource index (type 0) or a placed footprint (type 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CopyLocation {
    resource: This,
    kind: u32,
    footprint: crate::resource::PlacedFootprint,
}

/// Texture to texture on the GPU; buffer to texture through an upload
/// buffer filled at submission. Texture to buffer (read back) is not done
/// yet.
extern "win64" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    #[cfg(host_d3d12)]
    wrote(this);
    #[cfg(host_d3d12)]
    {
        use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_TEXTURE_COPY_LOCATION};
        use windows::core::Interface;
        const FOOTPRINT: u32 = 1;
        // SAFETY: the title passes both locations (null is tolerated).
        let (Some(list), Some(&dst), Some(&src)) =
            (host_list(this), unsafe { dst.as_ref() }, unsafe {
                src.as_ref()
            })
        else {
            return;
        };
        let Some(to) = crate::resource::host_resource(dst.resource) else {
            // Texture to buffer: a read back. The list copies the texels
            // into a host buffer of ours; once it has run they go to the
            // title's buffer (`HostList::defer_read_back`).
            // The title reads two tiny float targets back every frame (5x1
            // and 1x1 RGBA32F, 80 and 16 bytes: run 90), and read a buffer
            // nobody wrote. `VICTORY_READ_BACK=0` leaves them unmade, as
            // before.
            static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let made = read_back(list, dst, x, y, z, src, source_box);
            if n <= 16 || n.is_multiple_of(4096) || made.is_err() {
                static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if made.is_err() && REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 16 {
                    return;
                }
                let source = crate::resource::host_resource(src.resource).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{}x{} f{} mips {}", d.Width, d.Height, d.Format.0, d.MipLevels)
                });
                tracing::info!(
                    copies = n,
                    made = ?made,
                    source = ?source,
                    source_kind = src.kind,
                    destination_kind = dst.kind,
                    destination_offset = dst.footprint.offset,
                    destination_bytes = ?dst.footprint.bytes(),
                    "a texture to buffer copy (a read back)"
                );
            }
            return;
        };
        if unlike(dst.resource, src.resource) {
            return;
        }
        let mut from = src;
        // Both sides are the same subresource of one host texture (set below).
        let mut same = false;
        let _upload; // keeps the source alive while this call records it
        #[cfg(feature = "diagnostics")]
        let mut read = None;
        if src.kind == FOOTPRINT {
            let (Some(host), Some(bytes)) = (crate::host::host(), src.footprint.bytes()) else {
                return;
            };
            let Some(data) = buffer_range(src.resource, src.footprint.offset, bytes) else {
                return;
            };
            let buffer = match list.place_source(data as usize, bytes as usize) {
                // What shaders wrote to it, at this place of the list.
                Some(buffer) => buffer,
                None => {
                    let Some((buffer, staging)) = list.upload(host, bytes) else {
                        return;
                    };
                    // The list owns this mapped D3D12 upload buffer. Wine can
                    // report its address as MEM_FREE, so use the host-upload
                    // path.
                    list.defer_fill_buffer(&buffer, staging, data, bytes as usize);
                    buffer
                }
            };
            from.resource = buffer.as_raw().cast_const().cast();
            from.footprint.offset = 0;
            #[cfg(feature = "diagnostics")]
            {
                // SAFETY: a live buffer.
                read = Some((unsafe { buffer.GetGPUVirtualAddress() }, bytes));
            }
            _upload = buffer;
        } else {
            let Some(texture) = crate::resource::host_resource(src.resource) else {
                return;
            };
            // The same subresource of one host texture on both sides (two
            // title textures over one memory): not a copy the host allows.
            // The states and the copy are left out below; the rest is
            // noted as before.
            same = texture.as_raw() == to.as_raw()
                && src.kind != FOOTPRINT
                && dst.kind != FOOTPRINT
                && src.footprint.offset as u32 == dst.footprint.offset as u32;
            list.twin_use(src.resource, false, false);
            if crate::texture::title_written(texture) {
                crate::texture::upload(list, src.resource, texture);
            }
            if !same {
                ensure_state(list, src.resource, COPY_SOURCE);
            }
            from.resource = texture.as_raw().cast_const().cast();
        }
        // A depth texture shaders also write: what they wrote, first (the
        // source above too).
        list.twin_use(dst.resource, false, true);
        // The first copy into a texture of the title's: what it does not
        // write is zeros, as in a texture that was an allocation of its own
        // (`VICTORY_COPY_OVER_TITLE=title`: what title memory holds, which
        // may be another texture's: specks on the waitress's forehead were
        // left in run n04). (The host
        // copy is cut from a block and held whatever lay there, and no
        // upload is made once a copy wrote it: the atlas the title copies
        // its baked decorations into, a 2048x2048 BC3 texture of which a
        // bake writes 256x256 at most, was drawn over a character's face
        // with other textures' bytes wherever nothing was baked, runs n01 and
        // textures-1.)
        static OVER: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
        let over = *OVER.get_or_init(|| match std::env::var("VICTORY_COPY_OVER_TITLE").as_deref() {
            Ok("0") => 0,
            Ok("title") => 1,
            _ => 2,
        });
        // (Copies translated before, not copies asked for: with
        // `VICTORY_THIN=1` this very one was asked for already.)
        if over != 0 && crate::texture::title_written(to) && !crate::texture::host_copied(dst.resource as usize) {
            // One a list uploaded, or a draw sampled, holds the title's.
            if over == 2 && !list.used(dst.resource as usize) && !crate::texture::is_staged(dst.resource) {
                if let Some(host) = crate::host::host() {
                    ensure_state(list, dst.resource, COPY_DEST);
                    let _ = list.first_use(dst.resource as usize);
                    crate::texture::zeros(list, host, to);
                }
            } else {
                crate::texture::upload_before_copy(list, dst.resource, to);
            }
            // (Done before the title's copy writes over it.)
            if list.used(dst.resource as usize) {
                ensure_state(list, dst.resource, COPY_SOURCE);
            }
        }
        // A destination made level by level gets the level's memory ahead
        // of this list (`crate::tiles`): the title's bake copies each level
        // of its result into a block-compressed texture of that kind, and
        // a copy into a level without memory is dropped.
        crate::texture::card_writes(list, dst.resource, to, Some(dst.footprint.offset as u32));
        crate::texture::host_written(dst.resource);
        if same {
            SELF_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        ensure_state(list, dst.resource, COPY_DEST);
        let mut to_location = dst;
        to_location.resource = to.as_raw().cast_const().cast();
        let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
        #[cfg(feature = "diagnostics")]
        {
            let text = || {
                // SAFETY: a live texture; the box is the title's or null.
                let (d, b) = unsafe { (to.GetDesc(), host_box.map(|b| *b)) };
                format!(
                    "copy to {:?} {}x{} f{} sub/kind {} at {x},{y},{z} from {:?} kind {} footprint {:?} box {b:?}",
                    dst.resource,
                    d.Width,
                    d.Height,
                    d.Format.0,
                    dst.kind,
                    src.resource,
                    src.kind,
                    (src.kind == FOOTPRINT).then_some(src.footprint)
                )
            };
            match read {
                Some(range) => list.note_read(text, range),
                None => list.note_op(text),
            }
        }
        const _: () =
            assert!(size_of::<CopyLocation>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());
        // SAFETY: an open list; both locations in the host's layout, naming
        // live resources; the box is the title's (same layout).
        unsafe {
            list.list.CopyTextureRegion(
                (&raw const to_location).cast(),
                x,
                y,
                z,
                (&raw const from).cast(),
                host_box,
            )
        };
    }
    #[cfg(not(host_d3d12))]
    let _ = (this, dst, x, y, z, src, source_box);
}

/// Records a texture to buffer copy (a read back) of [`copy_texture_region`]
/// into `list`, or says why not.
#[cfg(host_d3d12)]
#[allow(clippy::too_many_arguments)] // the method's own arguments
fn read_back(
    list: &crate::host::HostList,
    dst: CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: CopyLocation,
    source_box: *const [u32; 6],
) -> Result<(), &'static str> {
    use windows::Win32::Graphics::Direct3D12::D3D12_BOX;
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_READ_BACK").is_none_or(|v| v != "0")) {
        return Err("switched off");
    }
    if dst.kind != FOOTPRINT || src.kind == FOOTPRINT {
        return Err("not a texture subresource into a placed footprint");
    }
    if !crate::import3::on_cached!("readback-rows") {
        return read_back_whole(list, dst, [x, y, z], src, source_box);
    }
    let host = crate::host::host().ok_or("no host")?;
    let texture = crate::resource::host_resource(src.resource).ok_or("no host texture")?;
    // The texels copied: the box's, or the whole subresource's, which may be
    // smaller than the footprint it goes into. Only their rows are written
    // in the title's buffer, at the corner asked for: the whole footprint's
    // rows were, from a host buffer that held the box's alone, and a corner
    // other than the footprint's was refused (VIctory-NVIDIA PR #2412).
    // SAFETY: the title gives no box or six coordinates.
    let extent = if let Some(&[left, top, front, right, bottom, back]) = unsafe { source_box.as_ref() } {
        if right <= left || bottom <= top || back <= front {
            return Ok(());
        }
        [right - left, bottom - top, back - front]
    } else {
        let mut layout = windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0;
        let sub = src.footprint.offset as u32;
        // SAFETY: a live texture; room for one footprint.
        let desc = unsafe { texture.GetDesc() };
        // SAFETY: as above.
        unsafe { host.device.GetCopyableFootprints(&desc, sub, 1, 0, Some(&mut layout), None, None, Some(&mut total)) };
        if total == u64::MAX || desc.MipLevels == 0 {
            return Err("a source subresource the host does not lay out");
        }
        let level = sub % u32::from(desc.MipLevels);
        let width = u32::try_from((desc.Width >> level).max(1)).map_err(|_| "a source too wide")?;
        let height = (desc.Height >> level).max(1);
        [layout.Footprint.Width.min(width), layout.Footprint.Height.min(height), layout.Footprint.Depth]
    };
    let (footprint, size, offset, shape) =
        dst.footprint.readback_region([x, y, z], extent).ok_or("texels outside the destination footprint")?;
    // The title's buffer holds every row written at its own pitch.
    let data = buffer_range(dst.resource, offset, shape.guest_bytes() as u64).ok_or("a destination outside its buffer")?;
    let buffer = host.read_back_buffer(size).ok_or("no read-back buffer")?;
    // As a texture source of any copy: what shaders wrote to a depth twin
    // and what the title wrote itself first, then the state.
    list.twin_use(src.resource, false, false);
    if crate::texture::title_written(texture) {
        crate::texture::upload(list, src.resource, texture);
    }
    ensure_state(list, src.resource, COPY_SOURCE);
    let mut from = src;
    from.resource = texture.as_raw().cast_const().cast();
    let mut to = dst;
    to.resource = buffer.as_raw().cast_const().cast();
    to.footprint = footprint;
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    list.note_op(|| {
        format!(
            "read back of {:?} sub {} into buffer {:?}+{:#x}: {} slices of {} rows of {} bytes",
            src.resource, src.footprint.offset as u32, dst.resource, offset, shape.depth, shape.rows, shape.row
        )
    });
    // SAFETY: an open list; both locations in the host's layout (asserted
    // in `copy_texture_region`), naming a live texture and our buffer, which
    // the list keeps until it is reset; the box is the title's.
    unsafe {
        list.list
            .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
    };
    list.defer_read_back(buffer, data, shape);
    Ok(())
}

/// [`read_back`] as before PR #2412 (`VICTORY_IMPORT3_NOT=readback-rows`):
/// every row of the whole destination footprint goes to the title's buffer
/// from ours, which holds the box's texels alone when a box is given, and a
/// destination corner other than the footprint's is refused.
#[cfg(host_d3d12)]
fn read_back_whole(
    list: &crate::host::HostList,
    dst: CopyLocation,
    corner: [u32; 3],
    src: CopyLocation,
    source_box: *const [u32; 6],
) -> Result<(), &'static str> {
    use windows::Win32::Graphics::Direct3D12::D3D12_BOX;
    use windows::core::Interface;
    if corner != [0, 0, 0] {
        return Err("a destination corner other than the footprint's");
    }
    let host = crate::host::host().ok_or("no host")?;
    let (footprint, size, shape) = dst.footprint.readback_whole().ok_or("an unknown format")?;
    // The title's buffer holds every row at its own pitch.
    let data = buffer_range(dst.resource, dst.footprint.offset, shape.guest_bytes() as u64)
        .ok_or("a destination outside its buffer")?;
    let texture = crate::resource::host_resource(src.resource).ok_or("no host texture")?;
    let buffer = host.read_back_buffer(size).ok_or("no read-back buffer")?;
    // As a texture source of any copy: what shaders wrote to a depth twin
    // and what the title wrote itself first, then the state.
    list.twin_use(src.resource, false, false);
    if crate::texture::title_written(texture) {
        crate::texture::upload(list, src.resource, texture);
    }
    ensure_state(list, src.resource, COPY_SOURCE);
    let mut from = src;
    from.resource = texture.as_raw().cast_const().cast();
    let mut to = dst;
    to.resource = buffer.as_raw().cast_const().cast();
    to.footprint = footprint;
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    list.note_op(|| {
        format!(
            "read back of {:?} sub {} into buffer {:?}+{:#x}: {} rows of {} bytes",
            src.resource, src.footprint.offset as u32, dst.resource, dst.footprint.offset, shape.rows, shape.row
        )
    });
    // SAFETY: as in `read_back`: an open list, both locations in the
    // host's layout, a live texture and our buffer; the box is the title's.
    unsafe {
        list.list
            .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
    };
    list.defer_read_back(buffer, data, shape);
    Ok(())
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "win64" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

extern "win64" fn resolve(
    this: This,
    dst: This,
    dst_sub: u32,
    src: This,
    src_sub: u32,
    format: u32,
) {
    #[cfg(host_d3d12)]
    wrote(this);
    #[cfg(host_d3d12)]
    if let Some(list) = host_list(this)
        && let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        )
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOLVE_MODE_AVERAGE, ID3D12GraphicsCommandList1,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        use windows::core::Interface;
        const RESOLVE_DEST: u32 = 0x1000;
        const RESOLVE_SOURCE: u32 = 0x2000;
        if unlike(dst, src) {
            return;
        }
        // Depth textures shaders also write: what they wrote, first.
        list.twin_use(dst, false, true);
        list.twin_use(src, false, false);
        // As for a copy (`crate::tiles`).
        crate::texture::card_writes(list, dst, to, Some(dst_sub));
        ensure_state(list, dst, RESOLVE_DEST);
        ensure_state(list, src, RESOLVE_SOURCE);
        crate::texture::host_written(dst);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("resolve {src:?} to {dst:?} format {format}"));
        // SAFETY: an open list and live textures; the region is inside both.
        unsafe {
            let (a, b) = (to.GetDesc(), from.GetDesc());
            let format = if crate::resource::stands_in(dst) { a.Format } else { DXGI_FORMAT(format as i32) };
            if (a.Width, a.Height) == (b.Width, b.Height) {
                list.list
                    .ResolveSubresource(to, dst_sub, from, src_sub, format);
            } else if let Ok(list1) = list.list.cast::<ID3D12GraphicsCommandList1>() {
                // The console clips a larger source to the destination.
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: a.Width.min(b.Width) as i32,
                    bottom: a.Height.min(b.Height) as i32,
                };
                list1.ResolveSubresourceRegion(
                    to,
                    dst_sub,
                    0,
                    0,
                    from,
                    src_sub,
                    Some(&rect),
                    format,
                    D3D12_RESOLVE_MODE_AVERAGE,
                );
            }
        }
    }
    #[cfg(not(host_d3d12))]
    let _ = (this, dst, dst_sub, src, src_sub, format);
}

#[repr(C)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// A clear the host never did, counted by why: 0 colour clear with no host
/// list, 1 no view recorded at its handle, 2 no host texture, 3 to 5 the same
/// for depth clears. The first of each kind is logged with its handle, then
/// every 4096th: what was to be cleared keeps its old contents.
#[cfg(host_d3d12)]
fn clear_lost(why: usize, handle: u64, resource: This) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LOST: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    const WHY: [&str; 3] = ["no host list", "no view at the handle", "no host texture"];
    let n = LOST[why].fetch_add(1, Relaxed) + 1;
    if n == 1 || n.is_multiple_of(4096) {
        tracing::warn!(
            depth = why >= 3,
            why = WHY[why % 3],
            lost = n,
            handle = format_args!("{handle:#x}"),
            resource = ?resource,
            "a clear the host never did"
        );
    }
}

extern "win64" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    #[cfg(host_d3d12)]
    wrote(this);
    #[cfg(host_d3d12)]
    {
        let Some(list) = host_list(this) else {
            return clear_lost(0, handle, std::ptr::null());
        };
        let Some(record) = crate::descriptor::rtv_record(handle) else {
            return clear_lost(1, handle, std::ptr::null());
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return clear_lost(2, handle, record.resource);
        };
        // SAFETY: the title passes four floats (null is tolerated).
        let Some(color) = (unsafe { color.as_ref() }) else {
            return;
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            // SAFETY: the title passes `count` rectangles, laid out as the host's.
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const RENDER_TARGET: u32 = 0x4;
        let rtv = host.rtv(Some(texture), record.desc().as_ref());
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe {
            if let Some((_, before)) = list.transition(record.resource, RENDER_TARGET) {
                use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
                list.list.ResourceBarrier(&[crate::host::transition(
                    texture,
                    State(before as i32),
                    State(RENDER_TARGET as i32),
                )]);
            }
            list.list.ClearRenderTargetView(rtv, color, rects);
        }
        list.crumb_clear(|| {
            format!(
                "ClearRenderTargetView of title resource {:?} (host {:#x}), {} rectangles",
                record.resource,
                windows::core::Interface::as_raw(texture) as usize,
                rects.map_or(0, <[_]>::len)
            )
        });
    }
    #[cfg(not(host_d3d12))]
    let _ = (this, handle, color, count, rects);
}

/// Whether a depth clear of `flags` is none: it names neither plane once the
/// console's own flags are left out (VIctory-NVIDIA PR #2395). With
/// `fixed` false (`VICTORY_IMPORT3_NOT=depth-clear`) every clear is made, as
/// before: such a one goes to the host with flags of 0.
#[cfg(host_d3d12)]
pub(crate) fn clears_no_plane(flags: u32, fixed: bool) -> bool {
    fixed && flags & 3 == 0
}

/// `ClearDepthStencilView(handle, flags, depth, stencil, count, rects)`;
/// flags: 1 depth, 2 stencil.
extern "win64" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    #[cfg(host_d3d12)]
    {
        use windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAGS;
        // Without the console's own flags: a clear of neither plane is
        // none (the host refuses flags of 0), and nothing is written, made
        // or moved to another state for it (VIctory-NVIDIA PR #2395).
        let flags = flags as i32 & 3;
        if clears_no_plane(flags as u32, crate::import3::on_cached!("depth-clear")) {
            return;
        }
        wrote(this);
        let Some(list) = host_list(this) else {
            return clear_lost(3, handle, std::ptr::null());
        };
        let Some(record) = crate::descriptor::dsv_record(handle) else {
            return clear_lost(4, handle, std::ptr::null());
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return clear_lost(5, handle, record.resource);
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            // SAFETY: the title passes `count` rectangles, laid out as the host's.
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const DEPTH_WRITE: u32 = 0x10;
        // A depth texture shaders also write: what they wrote, first (the
        // clear may be of one slice or of some rectangles).
        list.twin_use(record.resource, false, true);
        ensure_state(list, record.resource, DEPTH_WRITE);
        if crate::resource::depth_and_unordered(record.resource) {
            crate::resource::DEPTH_UNORDERED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let dsv = host.dsv(texture, record.depth_desc().as_ref());
        list.crumb_clear(|| {
            format!(
                "ClearDepthStencilView of title resource {:?} (host {:#x}), flags {flags:#x}, {} rectangles",
                record.resource,
                windows::core::Interface::as_raw(texture) as usize,
                rects.map_or(0, <[_]>::len)
            )
        });
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe {
            list.list
                .ClearDepthStencilView(dsv, D3D12_CLEAR_FLAGS(flags), depth, stencil, rects)
        };
    }
    #[cfg(not(host_d3d12))]
    let _ = (this, handle, flags, depth, stencil, count, rects);
}

/// `CopyMemoryToMemoryX(destination, source, size, flags)`: GPU addresses
/// are title memory, copied at submission like buffer copies (if mapped).
extern "win64" fn copy_memory(this: This, dst: u64, src: u64, len: u64, _flags: u32) {
    #[cfg(host_d3d12)]
    if let Some(list) = host_list(this)
        && dst != 0
        && src != 0
    {
        let len = len as usize;
        if list.place_copy(dst as usize, src as usize, len) {
            with_state(this, |_, state| state.copied());
            return;
        }
        list.defer(move || {
            if crate::texture::committed(src as *const u8, len)
                && crate::texture::committed(dst as *const u8, len)
            {
                // SAFETY: both ranges are committed title memory.
                unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len) };
            }
        });
    }
    #[cfg(not(host_d3d12))]
    let _ = (this, dst, src, len);
}

/// `DriverHintX(feature, value)`: no hints for the host.
extern "win64" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}

/// `DispatchX(x, y, z, flags)`: a dispatch with console flags, of which the
/// host follows one: the counts are threads, not groups (`draw.rs`
/// `THREAD_DIMENSIONS`; the ray-tracing structure builder dispatches this way).
extern "win64" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    count_dispatch();
    #[cfg(host_d3d12)]
    with_state(this, |list, s| s.dispatch(list, x, y, z, flags));
    #[cfg(not(host_d3d12))]
    let _ = (this, x, y, z, flags);
}

/// `BeginQuery`/`EndQuery(heap, type, index)`: queries are answered when
/// resolved.
extern "win64" fn query_mark(_: This, _heap: This, _kind: u32, _index: u32) {}

/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: writes
/// each query's result into the buffer once the list has run. Timestamps
/// (type 2) are the GPU clock then; occlusion counts (0) say a million
/// samples passed and binary occlusion (1) visible, so nothing is culled
/// by a query.
/// shortcut: no query runs on the host GPU; results are plausible values,
/// not measured ones (time spans come out as the submission's length).
extern "win64" fn resolve_queries(
    this: This,
    _heap: This,
    kind: u32,
    _first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    #[cfg(host_d3d12)]
    wrote(this);
    const OCCLUSION: u32 = 0;
    const BINARY: u32 = 1;
    const TIMESTAMP: u32 = 2;
    const PIPELINE_STATISTICS: u32 = 3;
    let Some((data, size)) = crate::resource::buffer_bytes(buffer) else {
        return;
    };
    let (what, bytes) = match kind {
        OCCLUSION => (Written::Value(1 << 20), 8),
        BINARY => (Written::Value(1), 8),
        TIMESTAMP => (Written::GpuTimestamp, 8),
        PIPELINE_STATISTICS => (Written::Value(0), 88),
        _ => (Written::Value(0), 16),
    };
    let Some(end) = offset.checked_add(u64::from(count) * bytes) else {
        return;
    };
    if end > size {
        return;
    }
    for i in 0..u64::from(count) {
        // Wider results are written as 8-byte pieces.
        for piece in 0..bytes / 8 {
            // SAFETY: inside the buffer, checked above.
            let at = unsafe { data.add((offset + i * bytes + piece * 8) as usize) };
            let what = if piece == 0 { what } else { Written::Value(0) };
            defer_write(this, at as u64, what, 8);
        }
    }
}

/// IUnknown 3, object 4, device child 1, allocator 2.
static ALLOCATOR_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ALLOCATOR, 24>());
    f[0] = allocator_query as *const ();
    f[2] = allocator_release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = allocator_reset as *const (); // 0x40
    f[9] = object::ignore as *const (); // 0x48 allocation callback
    Table(f)
};

extern "win64" fn set_pipeline(this: This, pipeline: This) {
    crate::pipeline::bound(pipeline);
    #[cfg(host_d3d12)]
    with_binding(this, |state| state.set_pipeline(pipeline));
    #[cfg(not(host_d3d12))]
    let _ = this;
}

/// Pipeline syncs: waits for earlier work and cache flushes, at the top or
/// bottom of the pipe `(flags, control, address, size)`. The host orders
/// nothing between dispatches by itself: what shaders wrote is waited for
/// here as at the title's barriers (the ray-tracing structure builder has
/// no other wait between its stages).
/// (Arguments may be what earlier shaders wrote from here on:
/// `State::synced`.)
extern "win64" fn sync(this: This, flags: u32, control: u32, address: u64, size: u64) {
    #[cfg(host_d3d12)]
    {
        with_state(this, |_, state| state.synced());
        if let Some(list) = host_list(this) {
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            #[cfg(feature = "diagnostics")]
            {
                // The shapes of the title's calls, each once.
                static SEEN: std::sync::Mutex<Vec<(u32, u32, bool)>> = std::sync::Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                let shape = (flags, control, address == 0);
                if seen.len() < 64 && !seen.contains(&shape) {
                    seen.push(shape);
                    tracing::info!(
                        flags = format_args!("{flags:#x}"),
                        control = format_args!("{control:#x}"),
                        address = format_args!("{address:#x}"),
                        size = format_args!("{size:#x}"),
                        "a pipeline sync"
                    );
                }
                crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
            }
            if wait_needed(this) && !wait_shared(list) {
                // SAFETY: the same layout; no resource named.
                let barrier = unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
                // SAFETY: an open list.
                unsafe { list.list.ResourceBarrier(&[barrier]) };
                #[cfg(feature = "diagnostics")]
                list.mark_between(crate::host::between::TITLE_BARRIER);
            }
        }
    }
    let _ = (this, flags, control, address, size);
}

/// Reset with console flags `(allocator, pipeline, flags)`; the flags only
/// tune the console's command memory.
extern "win64" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

#[cfg(host_d3d12)]
use crate::upload::Upload;

/// The memory of [`allocate_upload`] where no host GPU reads it by address.
#[cfg(not(host_d3d12))]
struct Upload(Vec<u8>);

#[cfg(not(host_d3d12))]
impl Upload {
    fn new(len: usize) -> Option<Upload> {
        Some(Upload(vec![0; len]))
    }
    fn start(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

/// Newer lists' 0x4a0 `(size, alignment) -> pointer`: memory the list
/// owns until it is reset, which the CPU writes and the GPU reads at the
/// same address; null on failure. The title's BVH builder puts
/// its instance descriptions there (and wrote through our old
/// `E_NOTIMPL` as a pointer).
extern "win64" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let at = unsafe { start.add(start.align_offset(align)) };
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
    at
}

/// `OMSetSampleMaskX(mask)`: which samples of a 2x2 quad's pixels draws
/// may write, 16 bits per pixel. With `VICTORY_SAMPLE_MASK=1`, draws with a
/// pixel shader under a mask that leaves pixels out take a pipeline whose
/// pixel shader discards them (`State::pixel_mask`), by each pixel's sample
/// 0 bit: host targets have one sample. Without it the mask is ignored, as
/// before. The first mask that leaves samples out is logged either way
/// (VIctory-NVIDIA PR #1407).
extern "win64" fn sample_mask_x(this: This, mask: u64) {
    #[cfg(host_d3d12)]
    with_binding(this, |s| s.set_sample_mask(mask));
    #[cfg(not(host_d3d12))]
    let _ = this;
    use std::sync::atomic::{AtomicBool, Ordering};
    static SEEN: AtomicBool = AtomicBool::new(false);
    if mask != u64::MAX && !SEEN.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            mask = format_args!("{mask:#018x}"),
            "a sample mask that leaves samples out: with VICTORY_SAMPLE_MASK=1 masked draws discard those pixels, otherwise they draw them all"
        );
    }
}

/// Draw state the host has no use for (root signatures: ours come with
/// the pipeline; depth order and shading rate hints): any arguments,
/// nothing returned.
extern "win64" fn ignored_state(_: This) {}

/// The title's draw state (decision 0007, step 3), kept for its draws or
/// set on the host list at once. Without a host GPU these do nothing.
#[cfg(host_d3d12)]
mod state {
    use super::{This, with_binding, with_state};
    use crate::draw::{IndexView, VertexView};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    /// `count` items at `items`, or none.
    fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
        if items.is_null() || count == 0 {
            return &[];
        }
        // SAFETY: the title passes `count` items.
        unsafe { std::slice::from_raw_parts(items, count as usize) }
    }

    pub(super) extern "win64" fn topology(this: This, topology: u32) {
        with_state(this, |list, s| s.set_topology(list, topology));
    }
    pub(super) extern "win64" fn viewports(
        this: This,
        count: u32,
        viewports: *const D3D12_VIEWPORT,
    ) {
        // (Through the draw state, which keeps them for the host list
        // that continues this one after a cut: `State::replay`.)
        with_state(this, |list, s| s.set_viewports(list, items(viewports, count)));
    }
    pub(super) extern "win64" fn scissors(this: This, count: u32, rects: *const RECT) {
        with_state(this, |list, s| s.set_scissors(list, items(rects, count)));
    }
    pub(super) extern "win64" fn blend_factor(this: This, factor: *const [f32; 4]) {
        with_state(this, |list, s| {
            // SAFETY: the title passes four floats or null.
            s.set_blend_factor(list, unsafe { factor.as_ref() })
        });
    }
    pub(super) extern "win64" fn stencil_ref(this: This, reference: u32) {
        with_state(this, |list, s| s.set_stencil_ref(list, reference));
    }
    pub(super) extern "win64" fn depth_bounds(this: This, min: f32, max: f32) {
        with_state(this, |list, s| s.set_depth_bounds(list, min, max));
    }
    pub(super) extern "win64" fn heaps(this: This, count: u32, heaps: *const This) {
        with_binding(this, |s| s.set_heaps(items(heaps, count)));
    }
    pub(super) extern "win64" fn compute_table(this: This, slot: u32, handle: u64) {
        with_binding(this, |s| s.set_table(true, slot, handle));
    }
    pub(super) extern "win64" fn graphics_table(this: This, slot: u32, handle: u64) {
        with_binding(this, |s| s.set_table(false, slot, handle));
    }
    pub(super) extern "win64" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
        with_binding(this, |s| s.set_constants(true, slot, &[value], offset));
    }
    pub(super) extern "win64" fn graphics_constant(
        this: This,
        slot: u32,
        value: u32,
        offset: u32,
    ) {
        with_binding(this, |s| s.set_constants(false, slot, &[value], offset));
    }
    pub(super) extern "win64" fn compute_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_binding(this, |s| s.set_constants(true, slot, items(values, count), offset));
    }
    pub(super) extern "win64" fn graphics_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_binding(this, |s| s.set_constants(false, slot, items(values, count), offset));
    }
    /// Root constant buffer, shader resource and unordered access views.
    pub(super) extern "win64" fn compute_view(this: This, slot: u32, address: u64) {
        with_binding(this, |s| s.set_view(true, slot, address));
    }
    pub(super) extern "win64" fn graphics_view(this: This, slot: u32, address: u64) {
        with_binding(this, |s| s.set_view(false, slot, address));
    }
    pub(super) extern "win64" fn index_buffer(this: This, view: *const IndexView) {
        // SAFETY: the title passes a view or null.
        with_binding(this, |s| s.set_index_buffer(unsafe { view.as_ref() }));
    }
    pub(super) extern "win64" fn vertex_buffers(
        this: This,
        start: u32,
        count: u32,
        views: *const VertexView,
    ) {
        with_binding(this, |s| {
            if views.is_null() {
                s.clear_vertex_buffers(start, count);
            } else {
                s.set_vertex_buffers(start, items(views, count));
            }
        });
    }
    /// `(count, handles, one range, depth)`: with one range, the handles
    /// follow the first at the render target view size (128 bytes).
    pub(super) extern "win64" fn targets(
        this: This,
        count: u32,
        handles: *const u64,
        one_range: i32,
        depth: *const u64,
    ) {
        // (A range of up to eight on the stack; the title's own handles as
        // they are.)
        let mut range = [0u64; 8];
        let ranged: Vec<u64>;
        let handles: &[u64] = if one_range != 0 && !handles.is_null() {
            // SAFETY: the title passes the first handle.
            let first = unsafe { *handles };
            if count as usize <= range.len() {
                for (i, h) in range[..count as usize].iter_mut().enumerate() {
                    *h = first + 128 * i as u64;
                }
                &range[..count as usize]
            } else {
                ranged = (0..u64::from(count)).map(|i| first + 128 * i).collect();
                &ranged
            }
        } else {
            items(handles, count)
        };
        // SAFETY: the title passes a handle or null.
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        with_state(this, |list, s| s.set_targets(list, handles, depth));
    }
    pub(super) extern "win64" fn draw(
        this: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state(this, |list, s| {
            s.draw(list, vertices, instances, first, first_instance)
        });
    }
    pub(super) extern "win64" fn dispatch(this: This, x: u32, y: u32, z: u32) {
        super::count_dispatch();
        with_state(this, |list, s| s.dispatch(list, x, y, z, 0));
    }
    /// `DispatchMesh(x, y, z)` (the PC method of List6); the title's mesh
    /// programs take `x` groups only.
    pub(super) extern "win64" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
        super::count_draw();
        if y * z != 1 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(x, y, z, "a mesh dispatch with y or z groups"));
        }
        with_state(this, |list, s| s.dispatch_mesh(list, x));
    }
    /// `DispatchMeshX(x, flags, indirect arguments, payload)`.
    /// shortcut: dispatches whose group count is in GPU memory (indirect)
    /// are dropped; make them ExecuteIndirect when the title uses them.
    pub(super) extern "win64" fn dispatch_mesh_x(
        this: This,
        x: u32,
        _flags: u64,
        indirect: u64,
        _payload: u64,
    ) {
        super::count_draw();
        if indirect != 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("indirect mesh dispatches dropped"));
            return;
        }
        with_state(this, |list, s| s.dispatch_mesh(list, x));
    }
    pub(super) extern "win64" fn draw_indexed(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state(this, |list, s| {
            s.draw_indexed(list, indices, instances, first, base, first_instance)
        });
    }
}

/// Without a host GPU every draw state call is ignored.
#[cfg(not(host_d3d12))]
mod state {
    pub(super) use super::dispatch;
    pub(super) use super::draw;
    pub(super) use super::draw as draw_indexed;
    pub(super) use super::draw as dispatch_mesh;
    pub(super) use super::draw as dispatch_mesh_x;
    pub(super) use super::ignored_state as blend_factor;
    pub(super) use super::ignored_state as compute_constant;
    pub(super) use super::ignored_state as compute_constants;
    pub(super) use super::ignored_state as compute_table;
    pub(super) use super::ignored_state as compute_view;
    pub(super) use super::ignored_state as graphics_constant;
    pub(super) use super::ignored_state as graphics_constants;
    pub(super) use super::ignored_state as graphics_table;
    pub(super) use super::ignored_state as graphics_view;
    pub(super) use super::ignored_state as heaps;
    pub(super) use super::ignored_state as index_buffer;
    pub(super) use super::ignored_state as scissors;
    pub(super) use super::ignored_state as stencil_ref;
    pub(super) use super::ignored_state as depth_bounds;
    pub(super) use super::ignored_state as targets;
    pub(super) use super::ignored_state as topology;
    pub(super) use super::ignored_state as vertex_buffers;
    pub(super) use super::ignored_state as viewports;
}

fn count_draw() {
    DRAWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    DRAWS_EVER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Every draw recorded since the start (the warm-up start watches it).
static DRAWS_EVER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Draws recorded since the start, any kind ([`take_counts`] empties its own count).
pub(crate) fn draws_ever() -> u64 {
    DRAWS_EVER.load(std::sync::atomic::Ordering::Relaxed)
}

/// Draws of the kinds the host does not run yet (indirect, mesh), and
/// dispatches, counted per frame for the log.
/// shortcut: dropped until their shaders translate (decision 0007).
#[cfg(not(host_d3d12))]
extern "win64" fn draw(_: This) {
    count_draw();
}

/// `ExecuteIndirect(signature, max count, arguments, offset, count buffer,
/// offset)`. The title's signatures (title+0x2479466, 2026-11-24)
/// hold one argument each: draw (stride 16), indexed draw (20), dispatch
/// (12), mesh dispatch (12), and the console's single-pass dispatch, type
/// 105 (stride 12: the three group counts; its flags live in the
/// signature, the title passes none), run as a plain dispatch. They run
/// through the host's indirect execution (`State::execute_indirect`).
/// shortcut: signatures that change root arguments are dropped (logged
/// once per signature).
extern "win64" fn execute_indirect(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    count_draw();
    let Some((stride, args)) = crate::signature::layout(signature) else {
        return;
    };
    let address = crate::resource::buffer_bytes(arguments).map(|(p, _)| p as u64 + offset);
    let counter = crate::resource::buffer_bytes(count).map(|(p, _)| p as u64 + count_offset);
    let mut ran = false;
    #[cfg(host_d3d12)]
    if let ([[kind, ..]], Some(address)) = (args, address)
        && (count.is_null() || counter.is_some())
    {
        const DISPATCH: u32 = 2;
        const DISPATCH_SINGLE: u32 = 105;
        let kind = if *kind == DISPATCH_SINGLE { DISPATCH } else { *kind };
        with_state_on(host_list_held(this), this, |list, s| {
            // It records (its bindings, or itself) without being a title call.
            list.recorded_aside();
            ran = s.execute_indirect(list, (kind, stride, max), address, counter);
        });
    } else {
        #[cfg(all(host_d3d12, feature = "diagnostics"))]
        crate::pipeline::note_why(format!(
            "indirect signature {args:?}: arguments in a buffer {}, count in a buffer {}",
            address.is_some(),
            count.is_null() || counter.is_some()
        ));
    }
    if ran {
        return;
    }
    INDIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Each title pipeline whose indirect calls drop, named once, with its
    // shaders and why it has no host pipeline if it has none (507KAZ's fork,
    // 4df922c).
    #[cfg(all(host_d3d12, feature = "diagnostics"))]
    {
        static NAMED: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
        let mut pipeline = 0usize;
        with_state(this, |_, s| pipeline = s.pipeline_now());
        let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
        if !named.contains(&pipeline) {
            named.push(pipeline);
            tracing::info!(
                "indirect call dropped (first for this pipeline): {}",
                crate::pipeline::describe(pipeline as This)
            );
        }
    }
    static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(signature as usize)) {
        seen.push(signature as usize);
        tracing::info!(
            stride,
            ?args,
            max,
            address = ?address.map(|a| format!("{a:#x}")),
            counted = !count.is_null(),
            "indirect execution dropped (first time for this signature)"
        );
    }
}

/// Indirect executions dropped since the last call.
pub(crate) fn take_indirect() -> u64 {
    INDIRECT.swap(0, std::sync::atomic::Ordering::Relaxed)
}
static INDIRECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn count_dispatch() {
    DISPATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}
#[cfg(not(host_d3d12))]
extern "win64" fn dispatch(_: This) {
    count_dispatch();
}
static DRAWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DISPATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Draws (any kind, mesh and indirect included) and compute dispatches
/// recorded since the last call.
pub(crate) fn take_counts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (DRAWS.swap(0, Relaxed), DISPATCHES.swap(0, Relaxed))
}

/// A GPU wait for a memory value: the list's commands after it run when
/// the 32 or 64 bits at `address` compare as asked with `reference`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueWait {
    address: u64,
    comparison: u32,
    reference: u64,
    wide: bool,
}

impl ValueWait {
    /// Whether the memory holds what is waited for now.
    /// shortcut: the comparison codes are taken to be the comparison
    /// functions' (1 never .. 8 always, value against reference); one not
    /// known counts as met, and so does memory that is not mapped.
    ///
    /// The value is read through the kernel, which reports memory that is
    /// not there instead of faulting (as the copies of title memory are
    /// read, `crate::host::copy_mapped`). Asking Windows first whether the
    /// memory is committed (`VirtualQuery`) walks the page tables to the
    /// end of the region: the title keeps these values in a 1.1 GB
    /// allocation (0xd00000000), where one question took about 8 ms, and a
    /// queue asks at every submission and every signal, for each queue that
    /// stands at a wait (the title has five queues). That was
    /// 1.0-2.2 s of every cutscene frame on the thread that submits (runs
    /// 36-49: "between its submissions ... kernel"; 47 of 110 looks at
    /// that thread in run 49 found it in this question).
    /// `VICTORY_WAIT_ASK=1` asks first, as before.
    pub(crate) fn met(&self) -> bool {
        #[cfg(all(host_d3d12, feature = "diagnostics"))]
        let started = std::time::Instant::now();
        let met = self.holds();
        #[cfg(all(host_d3d12, feature = "diagnostics"))]
        {
            use crate::copystat::{C, add};
            add(C::WaitChecks, 1);
            add(C::WaitCheckNs, started.elapsed().as_nanos() as u64);
        }
        met
    }

    fn holds(&self) -> bool {
        let bytes = if self.wide { 8 } else { 4 };
        if self.address == 0 {
            return true;
        }
        static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ASK.get_or_init(|| std::env::var_os("VICTORY_WAIT_ASK").is_some_and(|v| v == "1"))
            && !crate::texture::committed(self.address as *const u8, bytes)
        {
            return true;
        }
        // The low `bytes` bytes; the rest stays zero.
        let mut raw = [0u8; 8];
        if !crate::host::read_into(self.address as *const u8, &mut raw[..bytes]) {
            return true;
        }
        self.holds_for(u64::from_le_bytes(raw))
    }

    /// Where the value waited for is: address and bytes.
    #[cfg(host_d3d12)]
    pub(crate) fn place(&self) -> (usize, usize) {
        (self.address as usize, if self.wide { 8 } else { 4 })
    }

    /// Whether the wait is met with `value` at its address (its low half
    /// for a 32-bit wait).
    pub(crate) fn holds_for(&self, value: u64) -> bool {
        let (value, reference) = if self.wide {
            (value, self.reference)
        } else {
            (value & 0xFFFF_FFFF, self.reference & 0xFFFF_FFFF)
        };
        match self.comparison {
            1 => false,
            2 => value < reference,
            3 => value == reference,
            4 => value <= reference,
            5 => value > reference,
            6 => value != reference,
            7 => value >= reference,
            _ => true,
        }
    }
}

/// The waits lists recorded since their last reset, by list.
static VALUE_WAITS: std::sync::Mutex<Vec<(usize, ValueWait)>> = std::sync::Mutex::new(Vec::new());

/// The waits of the submitted `lists` that are not met yet (taken from
/// them): what the console's GPU would stop at. The title orders work
/// between its queues this way (the title: the compute queue's
/// lighting passes wait for a value the graphics queue's depth pass writes
/// at the bottom of the pipe; run at once, they read a cleared depth
/// buffer and nothing was lit).
/// shortcut: a wait holds its whole list (and submission) back, not only
/// the commands after it.
pub(crate) fn unmet_waits(lists: &[This]) -> Vec<ValueWait> {
    let mut waits = VALUE_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let mut unmet = Vec::new();
    waits.retain(|&(list, wait)| {
        if !lists.iter().any(|&l| l as usize == list) {
            return true;
        }
        if !wait.met() {
            unmet.push(wait);
        }
        false
    });
    unmet
}

/// The waits each of the submitted `lists` recorded (taken from them),
/// met or not, at the list's first place in the submission.
#[cfg(host_d3d12)]
pub(crate) fn waits_by_list(lists: &[This]) -> Vec<Vec<ValueWait>> {
    let mut waits = VALUE_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let mut by = vec![Vec::new(); lists.len()];
    waits.retain(|&(list, wait)| {
        match lists.iter().position(|&l| l as usize == list) {
            Some(i) => {
                by[i].push(wait);
                false
            }
            None => true,
        }
    });
    by
}

fn wait_for(this: This, address: u64, comparison: u32, reference: u64, wide: bool) {
    let wait = ValueWait {
        address,
        comparison,
        reference,
        wide,
    };
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 12 {
        tracing::info!(
            address = format_args!("{address:#x}"),
            comparison,
            reference,
            wide,
            met = wait.met(),
            "a list waits for a memory value"
        );
    }
    #[cfg(all(host_d3d12, feature = "diagnostics"))]
    if let Some(host) = host_list(this) {
        crate::capture::op(std::ptr::from_ref(host) as usize, || {
            format!(
                "WAIT VALUE at {address:#x} comparison {comparison} reference {reference:#x} wide {wide} met {}",
                wait.met()
            )
        });
    }
    // The list is cut here, and the wait stands before what follows.
    #[cfg(host_d3d12)]
    if crate::queue::cuts() {
        cut(this, wait);
        return;
    }
    VALUE_WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((this as usize, wait));
}
extern "win64" fn wait_value(this: This, address: u64, comparison: u32, reference: u64) {
    wait_for(this, address, comparison, reference, false);
}
extern "win64" fn wait_value64(this: This, address: u64, comparison: u32, reference: u64) {
    wait_for(this, address, comparison, reference, true);
}

/// One of the title's barrier groups, laid out as the PC's
/// `D3D12_BARRIER_GROUP`: the kind of its barriers (0 global, 1 texture,
/// 2 buffer), how many, and where they are.
#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    barriers: *const u8,
}

/// What the barriers of a call say of unordered access (what shaders write).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum GroupWrites {
    /// A barrier ends an unordered access: what shaders wrote is used next.
    /// Also what is not understood (a kind unknown, no groups given).
    Ended,
    /// Unordered access only begins.
    Begun,
    /// Other accesses and layouts alone.
    Other,
}

impl GroupWrites {
    /// As a word of a written-down list (`thin`), and back.
    fn word(self) -> u64 {
        self as u64
    }
    fn unword(w: u64) -> Self {
        match w {
            1 => GroupWrites::Begun,
            2 => GroupWrites::Other,
            _ => GroupWrites::Ended,
        }
    }
}

/// Each barrier of the groups as `(kind, [sync before, sync after, access
/// before, access after])`: barriers of all kinds begin with those four
/// (16, 64 and 40 bytes a global, texture and buffer barrier). `false` if
/// a group is not one of those kinds, and nothing more is read.
///
/// # Safety
/// `groups` holds `count` groups of the title, live for the call.
unsafe fn group_barriers(groups: *const u8, count: u32, mut each: impl FnMut(u32, [u32; 4])) -> bool {
    const SIZES: [usize; 3] = [16, 64, 40];
    if groups.is_null() {
        return false;
    }
    // SAFETY: the caller's.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    for g in groups {
        let Some(&size) = SIZES.get(g.kind as usize) else { return false };
        if g.count > 0 && g.barriers.is_null() {
            return false;
        }
        for i in 0..g.count as usize {
            // SAFETY: `count` barriers of that size, each beginning with four 32-bit values.
            each(g.kind, unsafe { g.barriers.add(i * size).cast::<[u32; 4]>().read_unaligned() });
        }
    }
    true
}

/// What the groups say of unordered access ([`GroupWrites`]).
///
/// # Safety
/// As [`group_barriers`].
unsafe fn group_writes(groups: *const u8, count: u32) -> GroupWrites {
    const UNORDERED: u32 = 0x10;
    let mut found = GroupWrites::Other;
    // SAFETY: the caller's.
    let known = unsafe {
        group_barriers(groups, count, |_, [_, _, before, after]| {
            if before & UNORDERED != 0 {
                found = GroupWrites::Ended;
            } else if after & UNORDERED != 0 && found == GroupWrites::Other {
                found = GroupWrites::Begun;
            }
        })
    };
    if known { found } else { GroupWrites::Ended }
}

/// Which of the title's barrier groups record a wait for every earlier
/// shader write (`VICTORY_GROUP_WAITS`): `all` of them (unset: as it was),
/// `named` (the groups that name unordered access, before or after), or
/// `ended` (only the groups that end one). With `VICTORY_AB` naming the
/// switch (diagnostics builds): `all` in its phases on, `ended` in the others.
#[cfg(host_d3d12)]
fn group_waits(writes: GroupWrites) -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static BIT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        if let Some(bit) = *BIT.get_or_init(|| crate::ab::bit("VICTORY_GROUP_WAITS")) {
            return crate::ab::on(bit) || writes == GroupWrites::Ended;
        }
    }
    match group_waits_set() {
        0 => true,
        1 => writes != GroupWrites::Other,
        _ => writes == GroupWrites::Ended,
    }
}

/// `VICTORY_GROUP_WAITS`: 0 unset (`all`), 1 `named`, 2 `ended`.
#[cfg(host_d3d12)]
fn group_waits_set() -> u8 {
    static SET: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *SET.get_or_init(|| match std::env::var("VICTORY_GROUP_WAITS").as_deref() {
        Ok("named") => 1,
        Ok("ended") => 2,
        _ => 0,
    })
}

/// What the title's groups say ([`group_writes`]), read at its call: they
/// are its memory for the call alone, so a list that is written down
/// (`thin`) keeps the answer. The groups are read only where what they say
/// is used: in diagnostics builds (counted by what they say), or with
/// `VICTORY_GROUP_WAITS` set. Else every call waits, as before, and nothing
/// of them is looked at.
#[cfg(host_d3d12)]
fn groups_read(count: u32, groups: *const u8) -> GroupWrites {
    let read = cfg!(feature = "diagnostics") || group_waits_set() != 0;
    if !read || count == 0 {
        return GroupWrites::Ended;
    }
    // SAFETY: the title's groups, for this call.
    let writes = unsafe { group_writes(groups, count) };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::C;
        crate::copystat::add(
            match writes {
                GroupWrites::Ended => C::GroupsEndWrites,
                GroupWrites::Begun => C::GroupsBeginWrites,
                GroupWrites::Other => C::GroupsOther,
            },
            1,
        );
        // SAFETY: as above.
        unsafe { group_barriers(groups, count, crate::copystat::group_barrier) };
    }
    writes
}

/// The enhanced barriers `(group count, groups)`: buffer, texture and
/// global barriers with layouts instead of states. Every host use of a
/// title texture (clears, copies) moves its host copy to the state it needs
/// first, so only their ordering matters: one barrier on every shader
/// write (the title's buffer barriers order compute passes).
extern "win64" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    #[cfg(host_d3d12)]
    barrier_groups_as(this, count, groups_read(count, groups));
    #[cfg(not(host_d3d12))]
    let _ = (this, count, groups);
}

/// [`barrier_groups`], with what the groups said of unordered access at
/// the title's call ([`groups_read`]).
#[cfg(host_d3d12)]
fn barrier_groups_as(this: This, count: u32, writes: GroupWrites) {
    // Diagnostics: counted, and left out under `VICTORY_BARRIER_TEST=groups`.
    #[cfg(feature = "diagnostics")]
    if count > 0 {
        crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
        if crate::copystat::barrier_test() & 1 != 0 {
            return;
        }
    }
    if count > 0
        && let Some(list) = host_list(this)
    {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
        with_state(this, |_, state| state.synced());
        // (A batch of clamps opened after this one still waits by itself.)
        if !group_waits(writes) {
            return;
        }
        if wait_needed(this) && !wait_shared(list) {
            // SAFETY: the same layout; no resource named.
            let barrier = unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
            // SAFETY: an open list.
            unsafe { list.list.ResourceBarrier(&[barrier]) };
            #[cfg(feature = "diagnostics")]
            list.mark_between(crate::host::between::TITLE_BARRIER);
        }
    }
}

/// The bottom-of-pipe value writes `(address, value, flush, flags)`, 32 and
/// 64 bits: done when the list has run, as the GPU would. Flag 1 writes the
/// GPU timestamp instead (64-bit form), flag 2 the system timestamp.
extern "win64" fn write32(this: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    defer_write(this, address, Written::Value(u64::from(value)), 4);
    value_written(this, address, u64::from(value));
}
extern "win64" fn write64(this: This, address: u64, value: u64, _flush: u32, flags: u32) {
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    let what = match flags {
        GPU_TIMESTAMP => Written::GpuTimestamp,
        SYSTEM_TIMESTAMP => Written::SystemTimestamp,
        _ => Written::Value(value),
    };
    defer_write(this, address, what, 8);
    if let Written::Value(value) = what {
        value_written(this, address, value);
    }
}

/// The title wrote a value at the bottom of the pipe (not a timestamp, not
/// a query result): listed (diagnostics), and with `VICTORY_CUT_WRITES=1`
/// the host list is cut right behind it, so that the value is stored when
/// the card has run the list up to there, as on the console, and not when
/// the whole list has run. Lists of other queues wait for these values
/// (the title: the compute list that builds the depth pyramid
/// waits for one, and the meshlet culling of the same frame reads that
/// pyramid). Off by default: every such write then ends a host list, and
/// each part is a submission of its own.
fn value_written(this: This, address: u64, value: u64) {
    #[cfg(host_d3d12)]
    {
        if address == 0 || this.is_null() {
            return;
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = value;
        #[cfg(feature = "diagnostics")]
        if let Some(host) = host_list(this) {
            crate::capture::op(std::ptr::from_ref(host) as usize, || {
                format!("WRITE VALUE at {address:#x} value {value:#x}")
            });
        }
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_CUT_WRITES").is_some_and(|v| v == "1"))
            || !crate::queue::cuts()
        {
            return;
        }
        // SAFETY: the title passes one of our lists; a list is recorded by
        // one thread at a time and is not submitted while it records.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let Some(current) = list.host.as_ref() else {
            return;
        };
        let Some(fresh) = fresh_list() else {
            return;
        };
        current.close();
        if let Some(done) = list.host.replace(fresh) {
            // The part so far keeps its waits; nothing stands before the
            // next one but this part itself.
            let waits = std::mem::take(&mut list.gate);
            list.earlier.push(Part { waits, host: done });
        }
        if let Some(host) = list.host.as_ref() {
            list.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replay(host);
        }
    }
    #[cfg(not(host_d3d12))]
    let _ = (this, address, value);
}

fn defer_write(this: This, address: u64, what: Written, bytes: usize) {
    if address == 0 {
        return;
    }
    #[cfg(host_d3d12)]
    if let Some(list) = host_list(this) {
        list.defer_write(address as *mut u8, what, bytes);
        return;
    }
    let _ = this;
    // Without a host GPU nothing runs later: write now.
    what.write(address as *mut u8, bytes);
}

/// The list methods by their slot in older titles' lists (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, list 1, graphics list 96
/// (59 as on PC, then console ones), then versions 1-6 (6 + 1 + 1 + 11 + 3
/// + 13): 140 slots.
const METHODS: [(usize, *const ()); 52] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),      // 0x38
    (8, list_type as *const ()),                  // 0x40
    (9, close as *const ()),                      // 0x48
    (10, reset as *const ()),                     // 0x50
    (12, state::draw as *const ()),               // 0x60 instanced
    (13, state::draw_indexed as *const ()),       // 0x68 indexed
    (14, state::dispatch as *const ()),           // 0x70
    (15, copy_buffer_region as *const ()),        // 0x78
    (16, copy_texture_region as *const ()),       // 0x80
    (17, copy_resource as *const ()),             // 0x88
    (19, resolve as *const ()),                   // 0x98
    (20, state::topology as *const ()),           // 0xa0
    (21, state::viewports as *const ()),          // 0xa8
    (22, state::scissors as *const ()),           // 0xb0
    (23, state::blend_factor as *const ()),       // 0xb8
    (24, state::stencil_ref as *const ()),        // 0xc0
    (25, set_pipeline as *const ()),              // 0xc8
    (26, barrier as *const ()),                   // 0xd0
    (32, state::heaps as *const ()),              // 0x100
    (33, ignored_state as *const ()),             // 0x108 compute root signature
    (34, ignored_state as *const ()),             // 0x110 graphics root signature
    (35, state::compute_table as *const ()),      // 0x118
    (36, state::graphics_table as *const ()),     // 0x120
    (37, state::compute_constant as *const ()),   // 0x128
    (38, state::graphics_constant as *const ()),  // 0x130
    (39, state::compute_constants as *const ()),  // 0x138
    (40, state::graphics_constants as *const ()), // 0x140
    (41, state::compute_view as *const ()),       // 0x148 CBV
    (42, state::graphics_view as *const ()),      // 0x150 CBV
    (43, state::compute_view as *const ()),       // 0x158 SRV
    (44, state::graphics_view as *const ()),      // 0x160 SRV
    (45, state::compute_view as *const ()),       // 0x168 UAV
    (46, state::graphics_view as *const ()),      // 0x170 UAV
    (47, state::index_buffer as *const ()),       // 0x178
    (48, state::vertex_buffers as *const ()),     // 0x180
    (50, state::targets as *const ()),            // 0x190
    (51, clear_dsv as *const ()),                 // 0x198
    (52, clear_rtv as *const ()),                 // 0x1a0
    (59, execute_indirect as *const ()),          // 0x1d8 indirect
    (60, copy_memory as *const ()),               // 0x1e0
    (68, state::depth_bounds as *const ()),       // 0x220 depth bounds
    (69, write32 as *const ()),                   // 0x228
    (70, write64 as *const ()),                   // 0x230
    (71, wait_value as *const ()),                // 0x238, 32 bits
    (72, wait_value64 as *const ()),              // 0x240, 64 bits
    (73, ignored_state as *const ()),             // 0x248 pixel shader depth order
    (83, copy_texture_region_x as *const ()),     // 0x298
    (84, copy_resource_x as *const ()),           // 0x2a0
    (124, ignored_state as *const ()),            // 0x3e0 shading rate
    (127, state::dispatch_mesh as *const ()),     // 0x3f8 mesh dispatch
];
/// The rest of [`METHODS`], kept apart only to stay readable.
const MORE_METHODS: [(usize, *const ()); 9] = [
    (28, query_mark as *const ()),             // 0xe0 BeginQuery
    (29, query_mark as *const ()),             // 0xe8 EndQuery
    (30, resolve_queries as *const ()),        // 0xf0
    (78, dispatch_x as *const ()),             // 0x270
    (98, state::dispatch_mesh_x as *const ()), // 0x310
    (99, driver_hint as *const ()),            // 0x318
    // Pipeline syncs at the top and bottom of the pipe, 0x408 and 0x410.
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, reset_x as *const ()), // 0x448
];

/// Newer titles' lists have two more methods in the console part of the
/// base list, after the clears (0x198/0x1a0 as before) and before
/// ExecuteIndirect, which moved from 0x1d8 to 0x1e8: every slot from 0x1d8
/// on is two later (taken here as starting exactly at 0x1d8). Inferred from
/// The title's call shapes: ExecuteIndirect 0x1e8, bottom-of-pipe
/// writes 0x238/0x240, waits 0x248/0x250, depth bounds 0x230, shading rate
/// 0x3f0/0x400, syncs 0x418/0x420, ResetX 0x458 (asserts on failure).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

/// Methods only newer titles' lists have. 0x490: the enhanced barrier
/// `(group count, groups)`, with 16-byte groups `(type, count, barriers)`
/// and 40-byte buffer barriers (title+0x95e0 builds them). 0x470:
/// `OMSetSampleMaskX(quad sample mask)`, from the title's state flush
/// ([`sample_mask_x`]).
const NEWER_METHODS: [(usize, *const ()); 3] = [
    (142, sample_mask_x as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

const fn list_table(newer: bool) -> [*const (); 160] {
    let mut f = object::d3d12_object(object::missing_table::<LIST, 160>());
    let mut i = 0;
    while i < METHODS.len() + MORE_METHODS.len() {
        let (slot, method) = if i < METHODS.len() {
            METHODS[i]
        } else {
            MORE_METHODS[i - METHODS.len()]
        };
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    let mut i = 0;
    while newer && i < NEWER_METHODS.len() {
        f[NEWER_METHODS[i].0] = NEWER_METHODS[i].1;
        i += 1;
    }
    f
}

/// Every slot up to the limit exists and logs, for the methods newer
/// titles add.
static LIST_FUNCTIONS: Table<160> = Table(list_table(false));
static NEWER_LIST_FUNCTIONS: Table<160> = Table(list_table(true));
/// Of lists whose calls are written down.
#[cfg(host_d3d12)]
static THIN_FUNCTIONS: Table<160> = Table(thin::table(false));
#[cfg(host_d3d12)]
static NEWER_THIN_FUNCTIONS: Table<160> = Table(thin::table(true));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    /// Only the oldest idle lists, those past the age, are stale (memory
    /// stack by skornuta, skornuta/victory-memory-stack 57fb136, GPL-3.0).
    #[cfg(host_d3d12)]
    #[test]
    fn only_the_oldest_idle_lists_are_stale() {
        assert_eq!(stale([10, 20, 900, 950].into_iter(), 1000, 100), 2);
        assert_eq!(stale([950u64].into_iter(), 1000, 100), 0);
        assert_eq!(stale(std::iter::empty(), 1000, 100), 0);
        // A clock that reads earlier than a push does not make it stale.
        assert_eq!(stale([2000u64].into_iter(), 1000, 100), 0);
    }

    /// What `VICTORY_WAIT_SHARE=1` leaves out: a full wait when the call
    /// recorded last on the same host list was one, while a written-down
    /// list is translated. Other work between, another host list, or a
    /// list not written down: not.
    #[test]
    fn a_wait_right_after_a_wait_on_the_same_host_list_is_told() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let (Ok(a), Ok(b)) = (host.new_list(), host.new_list()) else {
            return;
        };
        // Not while a stream is translated: nothing is known of the calls between.
        assert_eq!(LAST_WAIT.get(), None);
        assert!(!wait_follows_wait(&a) && !wait_follows_wait(&a));
        // A stream begins, or other work was recorded.
        LAST_WAIT.set(Some(0));
        assert!(!wait_follows_wait(&a), "the first wait is recorded, and noted");
        assert!(wait_follows_wait(&a) && wait_follows_wait(&a));
        assert!(!wait_follows_wait(&b), "another host list");
        assert!(wait_follows_wait(&b) && !wait_follows_wait(&a));
        LAST_WAIT.set(Some(0));
        assert!(!wait_follows_wait(&a), "after other work");
        // With the switch off nothing is left out.
        assert!(!wait_share() && !wait_shared(&a));
        LAST_WAIT.set(None);
        a.close();
        b.close();
    }

    /// What barrier groups say of unordered access, from the access before
    /// and after of each barrier; groups not understood count as ending one.
    #[test]
    fn barrier_groups_are_read_for_unordered_access() {
        const UNORDERED: u32 = 0x10;
        // Global barriers: sync before, sync after, access before, access after.
        let global = |access: [[u32; 2]; 2]| access.map(|[before, after]| [0u32, 0, before, after]);
        let writes = |kind: u32, barriers: &[[u32; 4]]| {
            let group = Group { kind, count: barriers.len() as u32, barriers: barriers.as_ptr().cast() };
            // SAFETY: one group of that many barriers, alive for the call.
            unsafe { group_writes(std::ptr::from_ref(&group).cast(), 1) }
        };
        assert_eq!(writes(0, &global([[1, 2], [UNORDERED, 2]])), GroupWrites::Ended);
        assert_eq!(writes(0, &global([[1, UNORDERED], [2, 4]])), GroupWrites::Begun);
        assert_eq!(writes(0, &global([[1, 2], [4, 8]])), GroupWrites::Other);
        // A kind unknown, and no groups given.
        assert_eq!(writes(3, &global([[1, 2], [4, 8]])), GroupWrites::Ended);
        // SAFETY: nothing is read.
        assert_eq!(unsafe { group_writes(std::ptr::null(), 2) }, GroupWrites::Ended);
        // Buffer barriers are 40 bytes apart, texture barriers 64: the
        // second of each is read where it lies.
        let buffers: [[u32; 10]; 2] = [[0, 0, 1, 2, 0, 0, 0, 0, 0, 0], [0, 0, UNORDERED, 2, 0, 0, 0, 0, 0, 0]];
        let group = Group { kind: 2, count: 2, barriers: buffers.as_ptr().cast() };
        // SAFETY: as above.
        assert_eq!(unsafe { group_writes(std::ptr::from_ref(&group).cast(), 1) }, GroupWrites::Ended);
        let mut textures = [[0u32; 16]; 2];
        textures[1][3] = UNORDERED;
        let group = Group { kind: 1, count: 2, barriers: textures.as_ptr().cast() };
        // SAFETY: as above.
        assert_eq!(unsafe { group_writes(std::ptr::from_ref(&group).cast(), 1) }, GroupWrites::Begun);
        // What a written-down list keeps of it.
        for w in [GroupWrites::Ended, GroupWrites::Begun, GroupWrites::Other] {
            assert_eq!(GroupWrites::unword(w.word()), w);
        }
    }

    #[test]
    fn every_inline_command_falls_back_to_the_table() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        let hr = create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list);
        assert_eq!(hr, S_OK);
        // What the title's inline draw checks: put < draw limit.
        // SAFETY: the list is 0x560 bytes.
        let (put, draw_limit, api_limit) = unsafe {
            let at = |o: usize| list.cast::<u8>().add(o).cast::<u64>().read();
            (at(0x18), at(0x28), at(0x30))
        };
        assert!(put >= draw_limit && put >= api_limit);
        // The console's ID3D12GraphicsCommandList6, as the title asks.
        let mut same = null;
        assert_eq!(list_query(list, &LIST_IIDS[7], &mut same), S_OK);
        assert_eq!(same, list);
        assert_eq!(slot::<extern "win64" fn(This) -> u32>(list, 0x10)(list), 1);
        assert_eq!(slot::<extern "win64" fn(This) -> u32>(list, 0x40)(list), 0);
        assert_eq!(
            slot::<extern "win64" fn(This) -> HRESULT>(list, 0x48)(list),
            S_OK
        );
        // List-owned upload memory: aligned, writable, gone at reset.
        let p = allocate_upload(list, 40, 0x100);
        assert!(!p.is_null() && (p as usize).is_multiple_of(0x100));
        // SAFETY: 40 bytes were handed out.
        unsafe { p.write_bytes(0xab, 40) };
        assert!(allocate_upload(list, 8, 0x30).is_null(), "not a power of two");
        assert_eq!(reset(list, allocator, null), S_OK);
        // SAFETY: the list is ours.
        assert!(unsafe { &(*list.cast::<List>()).uploads }.lock().unwrap().is_empty());
        let release = |o: This| slot::<extern "win64" fn(This) -> u32>(o, 0x10)(o);
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
    }

    /// `VICTORY_FRESH_OPEN`, through the title's own calls: the new host
    /// list a submission leaves a title's list is found unused by the
    /// title's Reset, which then neither closes it nor resets it; a list
    /// submitted again with no Reset is closed first; one recorded into
    /// after it was left open (a title call, or an indirect execution, which
    /// is not one) is closed and reset by the Reset. With
    /// `VICTORY_FRESH_OPEN=0` every such list is closed at once and reset
    /// by the Reset, as before. (Before the fix the title's Reset counted
    /// itself as a title call: every list looked recorded into.)
    #[cfg(host_d3d12)]
    #[test]
    fn a_title_reset_finds_its_list_left_open_and_undoes_nothing() {
        use std::sync::atomic::Ordering::Relaxed;
        if crate::host::host().is_none() {
            eprintln!("no host device: skipped");
            return;
        }
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
        let mut list = null;
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list), S_OK);
        let open = crate::host::fresh_open();
        // The current host list's closes and resets.
        let native = |list: This| {
            let host = host_list_held(list).expect("a host list");
            [host.native[0].load(Relaxed), host.native[1].load(Relaxed)]
        };
        let found = || crate::host::FRESH_OPEN[1].load(Relaxed);
        // A recording, closed by the title and submitted.
        state::stencil_ref(list, 1);
        assert_eq!(close(list), S_OK);
        let mut taken = vec![detach(&[list]).0];
        assert_eq!(taken[0][0].host.native[0].load(Relaxed), 1, "the title closed its recording");
        // The title's Reset of the list given in its place.
        let (before, was) = (native(list), found());
        assert_eq!(reset(list, allocator, null), S_OK);
        if open {
            assert_eq!(native(list), before, "the Reset neither closed nor reset the list left open");
            assert!(found() > was, "counted among the resets that found it so");
        } else {
            assert_eq!(native(list), [before[0], before[1] + 1], "closed at the submission, reset by the Reset");
        }
        // Its next recording, closed by the title, runs closed.
        state::stencil_ref(list, 2);
        assert_eq!(close(list), S_OK);
        taken.push(detach(&[list]).0);
        assert_eq!(taken[1][0].host.native[0].load(Relaxed), if open { 1 } else { 2 });
        // Submitted again with no Reset between: the list left open is closed first.
        let before = native(list);
        taken.push(detach(&[list]).0);
        assert_eq!(taken[2][0].host.native[0].load(Relaxed), before[0] + u32::from(open), "closed when taken");
        // Recorded into after it was left open, by a title call, then Reset:
        // closed and reset.
        let before = native(list);
        if open {
            // (Without the switch the list is closed by now: nothing to record into.)
            state::stencil_ref(list, 3);
        }
        assert_eq!(reset(list, allocator, null), S_OK);
        assert_eq!(native(list), [before[0] + u32::from(open), before[1] + 1], "a title call");
        // By an indirect execution (`execute_indirect` marks it so), then Reset.
        assert_eq!(close(list), S_OK);
        taken.push(detach(&[list]).0);
        let before = native(list);
        host_list_held(list).expect("a host list").recorded_aside();
        assert_eq!(reset(list, allocator, null), S_OK);
        assert_eq!(native(list), [before[0] + u32::from(open), before[1] + 1], "an indirect execution");
        drop(taken);
        let release = |o: This| slot::<extern "win64" fn(This) -> u32>(o, 0x10)(o);
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
    }

    /// `VICTORY_IMPORT3_NOT=depth-clear`: the clears of the test after this one are
    /// all made, as before PR #2395; with the change on, those of neither
    /// plane are not.
    #[cfg(host_d3d12)]
    #[test]
    fn a_depth_clear_of_neither_plane_is_made_with_the_change_off() {
        for flags in [0, 0x4, 0x8 | 0x4, 1 | 0x4, 2, 3] {
            assert!(!clears_no_plane(flags, false), "{flags:#x}");
            assert_eq!(clears_no_plane(flags, true), flags & 3 == 0, "{flags:#x}");
        }
    }

    /// A depth clear whose flags name neither plane once the console's own
    /// are left out is no clear: the depth texture's host copy is not even
    /// made for it. One that names a plane beside a console flag is done.
    /// (VIctory-NVIDIA PR #2395.)
    #[cfg(host_d3d12)]
    #[test]
    fn a_depth_clear_of_neither_plane_does_nothing() {
        if crate::host::host().is_none() {
            eprintln!("no host device: skipped");
            return;
        }
        let null = std::ptr::null();
        let (mut allocator, mut list, mut texture) = (null, null, null);
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list), S_OK);
        // 4x1 Texture2D, DXGI_FORMAT_D32_FLOAT (40), ALLOW_DEPTH_STENCIL (2),
        // initial state DEPTH_WRITE (0x10).
        let tex_desc: [u32; 14] = [3, 0, 0, 0, 4, 0, 1, 1 | (1 << 16), 40, 1, 0, 0, 2, 0];
        let props = [1u32, 0, 0, 0, 0];
        let iid = {
            use windows::core::Interface;
            let g = windows::Win32::Graphics::Direct3D12::ID3D12Resource::IID;
            guid(g.data1, g.data2, g.data3, g.data4)
        };
        assert_eq!(
            crate::resource::create_committed(null, props.as_ptr().cast(), 0, tex_desc.as_ptr().cast(), 0x10, null.cast(), &iid, &mut texture),
            S_OK
        );
        // (A depth view's record is memory of the title's: 112 bytes.)
        let mut record = [0u64; 16];
        let handle = record.as_mut_ptr() as u64;
        crate::descriptor::create_dsv(null, texture, null.cast(), handle);
        clear_dsv(list, handle, 0, 0.75, 0, 0, null.cast());
        clear_dsv(list, handle, 0x4, 0.9, 0, 0, null.cast());
        assert!(crate::resource::made_copy(texture).is_none(), "a clear of neither plane made the host texture");
        clear_dsv(list, handle, 1 | 0x4, 0.25, 0, 0, null.cast());
        assert!(crate::resource::made_copy(texture).is_some(), "a clear of the depth plane was not done");
        let release = |o: This| slot::<extern "win64" fn(This) -> u32>(o, 0x10)(o);
        for object in [list, allocator, texture] {
            assert_eq!(release(object), 0);
        }
    }

    /// An offset near `u64::MAX` must not overflow and write outside the
    /// query destination buffer.
    #[test]
    fn resolve_queries_rejects_overflowing_offset() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        assert_eq!(
            create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list),
            S_OK
        );
        let buffer = crate::resource::test_buffer(64);
        // Used to overflow `offset + count * 8` (panic in debug, wrap in release).
        resolve_queries(list, null, 0, 0, 2, buffer, u64::MAX - 8);
        let release = |o: This| slot::<extern "win64" fn(This) -> u32>(o, 0x10)(o);
        for object in [buffer, list, allocator] {
            assert_eq!(release(object), 0);
        }
    }
}

/// The landing thread ([`Lander`]) with batches that note who landed them
/// where: no card is needed.
#[cfg(all(test, host_d3d12))]
mod land_thread_tests {
    use super::{Given, Lander, hand_over, landed};
    use std::sync::{Arc, Condvar, Mutex};

    /// What batches of one test went through: who landed each, on which
    /// thread, in order; how many landings began; and a gate the landing
    /// thread waits at while it is shut.
    #[derive(Default)]
    struct Probe {
        landed: Mutex<Vec<(u32, std::thread::ThreadId, usize)>>,
        began: Mutex<usize>,
        began_moved: Condvar,
        shut: Mutex<bool>,
        opened: Condvar,
    }

    impl Probe {
        fn shut(&self, shut: bool) {
            *self.shut.lock().unwrap() = shut;
            self.opened.notify_all();
        }

        /// Waits until `n` landings have begun.
        fn began(&self, n: usize) {
            let mut began = self.began.lock().unwrap();
            while *began < n {
                began = self.began_moved.wait(began).unwrap();
            }
        }

        fn landed(&self) -> Vec<(u32, std::thread::ThreadId, usize)> {
            self.landed.lock().unwrap().clone()
        }
    }

    type Item = (Arc<Probe>, u32);

    /// The landing of one batch: on the landing thread it waits while the
    /// gate is shut; the thread giving never does.
    fn land((probe, id): Item, who: usize) {
        *probe.began.lock().unwrap() += 1;
        probe.began_moved.notify_all();
        if who == landed::THREAD {
            let mut shut = probe.shut.lock().unwrap();
            while *shut {
                shut = probe.opened.wait(shut).unwrap();
            }
        }
        probe.landed.lock().unwrap().push((id, std::thread::current().id(), who));
    }

    fn lander(most: fn() -> usize) -> &'static Lander<Item> {
        Box::leak(Box::new(Lander::new(most, land)))
    }

    /// Batches handed over are landed by the landing thread, in the order
    /// they were given, and none is lost.
    #[test]
    fn batches_land_on_the_landing_thread_in_the_order_given() {
        let lander = lander(|| 1000);
        let probe = Arc::new(Probe::default());
        for id in 0..50 {
            let given = lander.give((probe.clone(), id), 3, landed::SUBMITTING);
            assert_eq!(given, Given { handed: true, here: 0 });
        }
        lander.drain();
        let landed = probe.landed();
        assert_eq!(landed.iter().map(|l| l.0).collect::<Vec<_>>(), (0..50).collect::<Vec<_>>());
        let me = std::thread::current().id();
        assert!(landed.iter().all(|&(_, thread, who)| thread != me && who == landed::THREAD));
        lander.stop();
    }

    /// With the landing thread stuck, it holds no more than the bound: past
    /// it the giver lands the oldest queued batch itself, and the new one
    /// too when the thread's hands alone leave no room.
    #[test]
    fn a_stuck_landing_thread_holds_no_more_than_the_bound() {
        let lander = lander(|| 4);
        let probe = Arc::new(Probe::default());
        probe.shut(true);
        // A (2 lists) goes to the thread, which is held at the gate with it.
        assert_eq!(lander.give((probe.clone(), 0), 2, landed::SUBMITTING), Given { handed: true, here: 0 });
        probe.began(1);
        // B (2) fits: 4 held.
        assert_eq!(lander.give((probe.clone(), 1), 2, landed::SUBMITTING), Given { handed: true, here: 0 });
        // C (1) does not: B, the oldest queued, is landed here, then C goes.
        assert_eq!(lander.give((probe.clone(), 2), 1, landed::SUBMITTING), Given { handed: true, here: 1 });
        // D (3) does not fit even with C landed here: D is landed here too.
        assert_eq!(lander.give((probe.clone(), 3), 3, landed::SUBMITTING), Given { handed: false, here: 2 });
        assert!(lander.take_most_held() <= 4);
        let me = std::thread::current().id();
        let here: Vec<u32> = probe.landed().iter().filter(|l| l.1 == me).map(|l| l.0).collect();
        assert_eq!(here, [1, 2, 3]);
        assert!(probe.landed().iter().filter(|l| l.1 == me).all(|l| l.2 == landed::SUBMITTING));
        probe.shut(false);
        lander.drain();
        let landed = probe.landed();
        let there: Vec<u32> = landed.iter().filter(|l| l.1 != me).map(|l| l.0).collect();
        assert_eq!(there, [0]);
        assert_eq!(landed.len(), 4);
        lander.stop();
    }

    /// With the switch off every batch is landed by the thread giving it,
    /// before the call returns, and no landing thread is made.
    #[test]
    fn with_the_switch_off_batches_land_where_they_are_given() {
        let lander = lander(|| 1000);
        let probe = Arc::new(Probe::default());
        probe.shut(true);
        for id in 0..5 {
            let given = hand_over(lander, false, (probe.clone(), id), 2, landed::OTHER);
            assert_eq!(given, Given { handed: false, here: 1 });
            assert_eq!(probe.landed().len(), id as usize + 1);
        }
        let me = std::thread::current().id();
        assert!(probe.landed().iter().all(|&(_, thread, who)| thread == me && who == landed::OTHER));
        assert!(!lander.running());
        // On: handed over.
        probe.shut(false);
        assert!(hand_over(lander, true, (probe.clone(), 5), 2, landed::OTHER).handed);
        assert!(lander.running());
        lander.drain();
        lander.stop();
    }

    /// Stopping lands what is queued first and joins the thread; later
    /// batches are landed by their givers, and a drain returns at once.
    #[test]
    fn a_stop_lands_what_is_queued_and_joins_the_thread() {
        let lander = lander(|| 1000);
        let probe = Arc::new(Probe::default());
        probe.shut(true);
        for id in 0..10 {
            assert!(lander.give((probe.clone(), id), 1, landed::SUBMITTING).handed);
        }
        probe.began(1);
        // Opened from another thread while the stop waits for the join.
        let opener = {
            let probe = probe.clone();
            std::thread::spawn(move || {
                probe.began(1);
                probe.shut(false);
            })
        };
        lander.stop();
        opener.join().unwrap();
        assert!(!lander.running());
        let landed = probe.landed();
        assert_eq!(landed.iter().map(|l| l.0).collect::<Vec<_>>(), (0..10).collect::<Vec<_>>());
        assert!(landed.iter().all(|l| l.2 == landed::THREAD));
        let given = lander.give((probe.clone(), 10), 1, landed::SUBMITTING);
        assert_eq!(given, Given { handed: false, here: 1 });
        assert_eq!(probe.landed().last().map(|l| (l.0, l.1, l.2)), Some((10, std::thread::current().id(), landed::SUBMITTING)));
        lander.drain();
    }
}

/// What landing host lists costs on this machine's card, part by part
/// ([`recycle_by`]), without the title: batches of host lists as a frame of
/// gameplay sends them (about 200 lists in flights of 13), each with the
/// recorded work of one of the title's lists or less, run on the card,
/// waited for, then landed. Printed with `--nocapture`; nothing is asserted
/// of the times. With few lists (below vkd3d-proton's 32 scratch buffers a
/// kind kept by the device) and with a frame's, to tell a cost per list from
/// one of many allocators alive.
#[cfg(all(test, host_d3d12))]
mod landing_bench {
    use super::{Detached, fresh_list, landed, recycle_by};
    use crate::host::HostList;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::Interface;

    const TOUCH: &str = r#"
#define ROOT "UAV(u0)"
RWByteAddressBuffer memory : register(u0);
[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    memory.Store(id.x * 256u, memory.Load(id.x * 256u) + 1u);
}
"#;

    /// As [`TOUCH`] with 56 root constants ahead of the view: past the
    /// push constants of some drivers, where vkd3d-proton puts root
    /// parameters in a uniform buffer of the allocator's scratch memory.
    const WIDE: &str = r#"
#define ROOT "RootConstants(num32BitConstants=56, b0), UAV(u0)"
cbuffer Wide : register(b0) { uint4 wide[14]; };
RWByteAddressBuffer memory : register(u0);
[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    memory.Store(id.x * 256u, memory.Load(id.x * 256u) + wide[13].w);
}
"#;

    fn pipeline(device: &ID3D12Device, source: &str) -> (ID3D12RootSignature, ID3D12PipelineState) {
        let code = crate::host::compile(source, windows::core::s!("main"), windows::core::s!("cs_5_1")).expect("the bench's shader");
        // SAFETY: the shader's own root signature; plain creation.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).expect("a root signature");
            let pso = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .expect("a pipeline");
            (root, pso)
        }
    }

    fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, bytes: u64) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if kind == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..Default::default()
        };
        let state = if kind == D3D12_HEAP_TYPE_UPLOAD { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COMMON };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain object creation.
        unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut buffer).expect("a buffer");
        }
        buffer.expect("a buffer")
    }

    /// What each list records.
    #[derive(Clone, Copy, Debug)]
    enum Work {
        /// Nothing.
        Empty,
        /// 30 dispatches with a root view and a barrier after each, and 30
        /// copies of 4 KiB (the title's lists: some 27 draws and 30
        /// refreshes each).
        Plain,
        /// Plain and 24 indirect dispatches of up to 4 records with a
        /// count (some 24 indirect executions a list in the title).
        Indirect,
        /// Plain, its dispatches with 56 root constants set before each.
        Wide,
    }

    struct Bench {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        fence: ID3D12Fence,
        sent: u64,
        heap: ID3D12DescriptorHeap,
        touch: (ID3D12RootSignature, ID3D12PipelineState),
        wide: (ID3D12RootSignature, ID3D12PipelineState),
        signature: ID3D12CommandSignature,
        target: ID3D12Resource,
        copies: ID3D12Resource,
        source: ID3D12Resource,
        args: ID3D12Resource,
    }

    impl Bench {
        fn new(device: ID3D12Device) -> Bench {
            // SAFETY: plain object creation; the upload buffers are mapped
            // and written within their sizes.
            unsafe {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                    .expect("a queue");
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 1024,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .expect("a view heap");
                let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, ..Default::default() };
                let mut signature: Option<ID3D12CommandSignature> = None;
                device
                    .CreateCommandSignature(
                        &D3D12_COMMAND_SIGNATURE_DESC { ByteStride: 12, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0 },
                        None::<&ID3D12RootSignature>,
                        &mut signature,
                    )
                    .expect("a command signature");
                // Records of one group each, then at 64 KiB the count, 4.
                let args = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, 65 << 10);
                let mut at = std::ptr::null_mut();
                args.Map(0, None, Some(&mut at)).expect("mapped");
                let words = std::slice::from_raw_parts_mut(at.cast::<u32>(), (65 << 10) / 4);
                words[..(64 << 10) / 4].fill(1);
                words[(64 << 10) / 4] = 4;
                args.Unmap(0, None);
                Bench {
                    touch: pipeline(&device, TOUCH),
                    wide: pipeline(&device, WIDE),
                    target: buffer(&device, D3D12_HEAP_TYPE_DEFAULT, 1 << 20),
                    copies: buffer(&device, D3D12_HEAP_TYPE_DEFAULT, 1 << 20),
                    source: buffer(&device, D3D12_HEAP_TYPE_UPLOAD, 1 << 20),
                    device,
                    queue,
                    fence,
                    sent: 0,
                    heap,
                    signature: signature.expect("a command signature"),
                    args,
                }
            }
        }

        /// Records `work` into `list` (open) and closes it. Every dispatch
        /// touches the first 16 KiB of `target` (64 threads, one group).
        fn record(&self, list: &HostList, work: Work) {
            let l = &list.list;
            // SAFETY: an open list; our own objects, every range inside them.
            unsafe {
                if !matches!(work, Work::Empty) {
                    l.SetDescriptorHeaps(&[Some(self.heap.clone())]);
                    let (root, pso) = if matches!(work, Work::Wide) { &self.wide } else { &self.touch };
                    let view = if matches!(work, Work::Wide) { 1 } else { 0 };
                    let constants = [1u32; 56];
                    for k in 0..30u64 {
                        l.SetComputeRootSignature(root);
                        l.SetPipelineState(pso);
                        if matches!(work, Work::Wide) {
                            l.SetComputeRoot32BitConstants(0, 56, constants.as_ptr().cast(), 0);
                        }
                        l.SetComputeRootUnorderedAccessView(view, self.target.GetGPUVirtualAddress());
                        l.Dispatch(1, 1, 1);
                        l.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                    pResource: std::mem::ManuallyDrop::new(None),
                                }),
                            },
                        }]);
                        l.CopyBufferRegion(&self.copies, k * 4096, &self.source, k * 4096, 4096);
                    }
                    if matches!(work, Work::Indirect) {
                        for k in 0..24u64 {
                            l.SetComputeRootSignature(&self.touch.0);
                            l.SetPipelineState(&self.touch.1);
                            l.SetComputeRootUnorderedAccessView(0, self.target.GetGPUVirtualAddress());
                            l.ExecuteIndirect(&self.signature, 4, &self.args, k * 48, &self.args, 64 << 10);
                        }
                    }
                }
            }
            list.close();
        }

        /// Runs `lists` (closed) as one submission and waits for it.
        fn run(&mut self, lists: &[Detached]) {
            let runs: Vec<Option<ID3D12CommandList>> = lists.iter().map(|d| Some(d.host.list.cast().expect("a command list"))).collect();
            self.sent += 1;
            // SAFETY: closed lists and a fence of our own.
            unsafe {
                self.queue.ExecuteCommandLists(&runs);
                self.queue.Signal(&self.fence, self.sent).expect("a signal");
                let began = std::time::Instant::now();
                while self.fence.GetCompletedValue() < self.sent {
                    assert!(began.elapsed() < std::time::Duration::from_secs(10), "the card ran the bench's lists");
                    assert!(self.device.GetDeviceRemovedReason().is_ok(), "the device is not lost");
                    std::thread::yield_now();
                }
            }
        }
    }

    /// One round: `n` lists taken from the pool, recorded, run in flights
    /// of 13, landed; the landing's sums, and the recording's and the
    /// taking's nanoseconds.
    fn round(bench: &mut Bench, n: usize, work: Work) -> ([u64; landed::COUNT], u64, u64) {
        let took = std::time::Instant::now();
        let hosts: Vec<HostList> = (0..n).map(|_| fresh_list().expect("a host list")).collect();
        let took = took.elapsed().as_nanos() as u64;
        let recording = std::time::Instant::now();
        for host in &hosts {
            bench.record(host, work);
        }
        let recording = recording.elapsed().as_nanos() as u64;
        let mut flights: Vec<Vec<Detached>> = Vec::new();
        let mut hosts = hosts.into_iter().peekable();
        while hosts.peek().is_some() {
            let flight: Vec<Detached> = hosts
                .by_ref()
                .take(13)
                .map(|host| Detached {
                    host,
                    _uploads: (0..2).filter_map(|_| crate::upload::Upload::new(4096)).collect(),
                    _state: crate::draw::State::default(),
                })
                .collect();
            bench.run(&flight);
            flights.push(flight);
        }
        let before: [u64; landed::COUNT] =
            std::array::from_fn(|i| super::LANDED[landed::OTHER][i].load(std::sync::atomic::Ordering::Relaxed));
        for flight in flights {
            let ran: Vec<usize> = (0..flight.len()).collect();
            recycle_by(flight, &ran, landed::OTHER);
        }
        let sums = std::array::from_fn(|i| super::LANDED[landed::OTHER][i].load(std::sync::atomic::Ordering::Relaxed) - before[i]);
        (sums, recording, took)
    }

    #[test]
    fn landing_host_lists_part_by_part() {
        let Some(host) = crate::host::host() else {
            eprintln!("no host device: skipped");
            return;
        };
        let mut bench = Bench::new(host.device.clone());
        let card = std::env::var("VKD3D_FILTER_DEVICE_NAME").unwrap_or_default();
        for work in [Work::Empty, Work::Plain, Work::Indirect, Work::Wide] {
            for n in [24, 200] {
                for r in 0..4 {
                    let (s, recording, took) = round(&mut bench, n, work);
                    let us = |ns: u64| ns as f64 / 1e3 / n as f64;
                    use landed::*;
                    eprintln!(
                        "landing bench [{card}] {work:?} x{n} round {r}: per list us: all {:.1}; states {:.1}, uploads {:.1}, \
                         reset: kept {:.1}, given {:.1}, allocator {:.1}, list {:.1}; pool {:.1}, destroyed {:.1} ({} kept); \
                         recording and closing {:.1}, taken from the pool {:.1}",
                        us(s[ALL]),
                        us(s[STATES]),
                        us(s[UPLOADS]),
                        us(s[RESET_KEPT]),
                        us(s[RESET_GIVEN]),
                        us(s[RESET_ALLOCATOR]),
                        us(s[RESET_LIST]),
                        us(s[POOL]),
                        us(s[DESTROYED_NS]),
                        s[KEPT],
                        us(recording),
                        us(took),
                    );
                    // (Other tests may land lists meanwhile: run it alone for its times.)
                    assert!(s[LISTS] >= n as u64, "the round's lists were landed");
                }
            }
        }
        // SAFETY: a plain query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }
}

#[cfg(all(host_d3d12, feature = "direct-vulkan"))]
pub(crate) mod vulkan;
