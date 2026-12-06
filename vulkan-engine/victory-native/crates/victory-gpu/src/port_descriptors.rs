//! Renderer port #2: the title's writes of descriptor records into its
//! shader-visible view heap say which slots they wrote, and the per-sync look
//! at every changed heap page (asking the write watch, reading and comparing
//! the pages) goes (`VICTORY_PORT_DESCRIPTORS=1`, off by default; read in
//! [`on`]).
//!
//! What the title does (title.exe 1.0.2.1): its placed
//! shader-visible view heap is the memory of its frame allocator (image
//! +0x4d9f400), which hands out the draws' and dispatches' descriptor tables
//! and much else (constants, list nodes). The tables are filled one 32-byte
//! record at a time by six stores in two functions (+0x4d9efd0, +0x4eec8e0);
//! the allocator's two table copiers (+0x4d9f200, +0x4d9f540) copy whole
//! tables, with the title's own `memcpy` or four stores of 32 bytes. Views
//! made by our calls (`Create*View`, `CopyDescriptors*`) are mirrored where
//! they are made (`descriptor::mirror`).
//!
//! What is done here: the runtime (nativ64-victory's `patches::descriptors`,
//! through nativ64's image patch hook) points the six stores, and with
//! `VICTORY_PORT_COPIES=1` the two copiers, at code of its own that does the
//! store and sets a byte per slot and per [`CHUNK`] slots in maps of ours
//! ([`MARKS`]); our own mirroring marks too ([`mark`]). `descriptor::sync_heaps`
//! takes the marked slots ([`take`]) in place of the written pages, and reads,
//! compares and makes only those, as before.
//!
//! Correctness, the fallback: every [`check_every`] frames the write watch is
//! asked for the heap as before, and [`check_budget`] of its written pages a
//! frame are looked at whole (`VICTORY_PORT_DESCRIPTORS_CHECK=all
//! VICTORY_PORT_DESCRIPTORS_EVERY=1`: all of them at every sync, as without
//! the port). A slot found with a new view record that no mark told of is made
//! (so it is right from then on) and counted ([`missed`]).
//!
//! Known from Project-507's runs (Windows, POPIN.md there): with the six stores
//! only, the fallback still found 110-250 view records a frame on its 16 pages
//! that no mark told of; with the copiers hooked too, 70-175. Slots of textures
//! picked by index can then show an older view until the fallback comes round:
//! trees, palms and signs that come and go. Looking at every page made them
//! right but cost 15-25 ms a frame. Hence off by default, and the copiers'
//! hooks opt-in, as there.
//!
//! Assumption: a slot whose view record the title overwrote with other data
//! (not a view) and no mark told of keeps showing its old view on the host
//! until the fallback looks at its page; nothing reads such a slot as a
//! descriptor (the title wrote no descriptor there).
//!
//! From Project-507 (507kaz, GPL-3.0-or-later), `crates/victory-gpu/src/port_descriptors.rs`
//! at `4aeb6d0`. Not ported: its hook of the runtime's `memcpy`/`memmove` imports
//! (Windows' victory-hle; here nativ64 provides them), and the last writer of a
//! missed record's block (from Windows guard faults).

use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicU8, AtomicUsize, Ordering::{AcqRel, Acquire, Relaxed, Release}};

/// Whether renderer port #2 is on.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Read once, here: the switch of renderer port #2.
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_DESCRIPTORS").is_ok_and(|v| v.trim() == "1"))
}

/// What the patched stores read ([`MARKS_LEN`] bytes): the heap's first byte,
/// its length (0: none), the map of slots, the map of chunks of [`CHUNK`]
/// slots.
#[repr(C)]
pub struct Marks {
    start: AtomicU64,
    len: AtomicU64,
    slots: AtomicPtr<AtomicU8>,
    chunks: AtomicPtr<AtomicU8>,
}

/// The size of [`Marks`], as the stores' code reads it: start +0, length
/// +8, slots +16, chunks +24.
pub const MARKS_LEN: usize = 32;
const _: () = assert!(size_of::<Marks>() == MARKS_LEN);

pub static MARKS: Marks = Marks {
    start: AtomicU64::new(0),
    len: AtomicU64::new(0),
    slots: AtomicPtr::new(std::ptr::null_mut()),
    chunks: AtomicPtr::new(std::ptr::null_mut()),
};

/// Slots a byte of the map of chunks stands for (4 KiB of records).
pub const CHUNK: usize = 128;

/// Where the stores' cells are, for the runtime's patches.
pub fn marks_address() -> usize {
    std::ptr::from_ref(&MARKS) as usize
}

/// The title's image (base, size) and how many of its stores were patched.
static IMAGE: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// Told by the runtime: `patched` of the title's record stores in the image
/// at `base` (`size` bytes) mark their slots.
pub fn hooked(base: usize, size: usize, patched: usize) {
    IMAGE[0].store(base, Relaxed);
    IMAGE[1].store(size, Relaxed);
    IMAGE[2].store(patched, Relaxed);
}

/// Whether [`take`] stands for the heap's changed pages: the switch is on and
/// the stores were patched.
fn working() -> bool {
    on() && IMAGE[2].load(Relaxed) > 0
}

/// The heap whose slots are marked.
struct Adopted {
    start: u64,
    count: usize,
    slots: &'static [AtomicU8],
    chunks: &'static [AtomicU8],
}

static ADOPTED: std::sync::RwLock<Option<Adopted>> = std::sync::RwLock::new(None);

/// A placed shader-visible view heap of `count` records at `start`: the
/// first such is the one whose slots are marked. Whether it is.
pub(crate) fn adopt(start: u64, count: u32) -> bool {
    working() && adopt_now(start, count)
}

/// [`adopt`] without the switch, for tests of other modules.
#[cfg(test)]
pub(crate) fn adopt_for_test(start: u64, count: u32) -> bool {
    adopt_now(start, count)
}

/// [`mark_range`], for tests of other modules (as a patched store marks).
#[cfg(test)]
pub(crate) fn mark_for_test(at: u64, n: u64) -> u64 {
    mark_range(at, n)
}

/// The marked heap is one for the process: its tests one at a time, here and
/// in other modules.
#[cfg(test)]
pub(crate) static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn adopt_now(start: u64, count: u32) -> bool {
    let mut adopted = ADOPTED.write().unwrap_or_else(|e| e.into_inner());
    if adopted.is_some() {
        tracing::info!(start = format_args!("{start:#x}"), count, "renderer port 2: another placed view heap, looked at by its pages as before");
        return false;
    }
    let count = count as usize;
    let leak = |n: usize| -> &'static [AtomicU8] { Box::leak((0..n).map(|_| AtomicU8::new(0)).collect()) };
    // (Never freed: a store of the title's may be marking while the heap
    // goes; a few MB at most.)
    let slots = leak(count);
    let chunks = leak(count.div_ceil(CHUNK));
    MARKS.slots.store(slots.as_ptr().cast_mut(), Release);
    MARKS.chunks.store(chunks.as_ptr().cast_mut(), Release);
    MARKS.start.store(start, Release);
    // Last: a store that sees a length sees the rest.
    MARKS.len.store(count as u64 * 32, Release);
    *adopted = Some(Adopted { start, count, slots, chunks });
    tracing::info!(
        start = format_args!("{start:#x}"),
        count,
        stores = IMAGE[2].load(Relaxed),
        "renderer port 2: the title's view heap's slots are told by its record stores and our calls, not looked for on its pages (VICTORY_PORT_DESCRIPTORS)"
    );
    true
}

/// The heap at `start` goes: nothing more is marked for it.
pub(crate) fn let_go(start: u64) {
    let mut adopted = ADOPTED.write().unwrap_or_else(|e| e.into_inner());
    if adopted.as_ref().is_some_and(|a| a.start == start) {
        MARKS.len.store(0, Release);
        *adopted = None;
        tracing::info!(start = format_args!("{start:#x}"), "renderer port 2: the marked view heap went");
    }
}

/// Whether the heap at `start` is the one whose slots are marked.
pub(crate) fn adopted(start: u64) -> bool {
    MARKS.len.load(Relaxed) != 0 && ADOPTED.read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|a| a.start == start)
}

/// Marks the slot at `handle` (a record our own calls wrote), if it is in the
/// marked heap.
#[inline]
pub(crate) fn mark(handle: u64) {
    let len = MARKS.len.load(Acquire);
    if len == 0 {
        return;
    }
    let at = handle.wrapping_sub(MARKS.start.load(Relaxed));
    if at >= len {
        return;
    }
    mark_slot((at / 32) as usize);
    MARKED_BY_US.fetch_add(1, Relaxed);
}

/// Whether slot `index`'s mark is set (told, not yet taken).
fn marked(a: &Adopted, index: u32) -> bool {
    a.slots.get(index as usize).is_some_and(|s| s.load(Acquire) != 0)
}

/// The marked slots of the heap at `start`, each mark cleared, as runs of
/// slots `(first, count)`; `None` if it is not the marked heap.
pub(crate) fn take(start: u64) -> Option<Vec<(u32, u32)>> {
    let began = std::time::Instant::now();
    let adopted = ADOPTED.read().unwrap_or_else(|e| e.into_inner());
    let a = adopted.as_ref().filter(|a| a.start == start)?;
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let mut n = 0u64;
    for (c, chunk) in a.chunks.iter().enumerate() {
        if chunk.load(Relaxed) == 0 {
            continue;
        }
        // Cleared before its slots are read: a mark set meanwhile sets it again.
        chunk.swap(0, AcqRel);
        let first = c * CHUNK;
        for (i, slot) in a.slots[first..(first + CHUNK).min(a.count)].iter().enumerate() {
            if slot.load(Relaxed) == 0 || slot.swap(0, AcqRel) == 0 {
                continue;
            }
            let index = (first + i) as u32;
            n += 1;
            match runs.last_mut() {
                Some((at, len)) if *at + *len == index => *len += 1,
                _ => runs.push((index, 1)),
            }
        }
    }
    TAKEN[0].fetch_add(n, Relaxed);
    TAKEN[1].fetch_add(1, Relaxed);
    TAKEN[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    Some(runs)
}

/// Frames between askings of the write watch for the fallback
/// (`VICTORY_PORT_DESCRIPTORS_EVERY=<frames>`, 8 if not given).
fn check_every() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| every_of(std::env::var("VICTORY_PORT_DESCRIPTORS_EVERY").ok().as_deref()))
}

/// Pages the fallback looks at a frame (`VICTORY_PORT_DESCRIPTORS_CHECK=<pages>`,
/// 16 if not given; `all`: every written page at every sync; 0: none).
fn check_budget() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| budget_of(std::env::var("VICTORY_PORT_DESCRIPTORS_CHECK").ok().as_deref()))
}

/// What `VICTORY_PORT_DESCRIPTORS_CHECK` says: 16 pages a frame unless told
/// otherwise; `all` (with `VICTORY_PORT_DESCRIPTORS_EVERY=1`): every page the
/// write watch says was written, at every sync, as the layer looked before the
/// port.
fn budget_of(spec: Option<&str>) -> usize {
    match spec.map(str::trim) {
        None => 16,
        Some("all") => usize::MAX,
        Some(v) => v.parse().unwrap_or(16),
    }
}

/// What `VICTORY_PORT_DESCRIPTORS_EVERY` says (unset: 8).
fn every_of(spec: Option<&str>) -> u64 {
    spec.and_then(|v| v.trim().parse().ok()).unwrap_or(8u64).max(1)
}

/// The fallback's pages: those the watch said were written, not looked at yet;
/// the frame it last asked in, and the frame it last looked in.
struct Fallback {
    pages: std::collections::BTreeSet<usize>,
    asked: u64,
    looked: u64,
    /// The page it goes on from (round the heap).
    next: usize,
}

static FALLBACK: std::sync::Mutex<Fallback> =
    std::sync::Mutex::new(Fallback { pages: std::collections::BTreeSet::new(), asked: 0, looked: 0, next: 0 });

/// Whether the fallback is whole: every written page, at every sync of the
/// heaps, as the layer looked before the port.
fn whole() -> bool {
    check_budget() == usize::MAX && check_every() == 1
}

/// Whether to ask the write watch of the marked heap now (whole: at every
/// sync; else once in [`check_every`] frames).
pub(crate) fn ask_due(frame: u64) -> bool {
    if whole() {
        return true;
    }
    let mut f = FALLBACK.lock().unwrap_or_else(|e| e.into_inner());
    if check_budget() == 0 || f.asked != 0 && frame < f.asked + check_every() {
        return false;
    }
    f.asked = frame.max(1);
    true
}

/// What the watch said was written (byte ranges), for later.
pub(crate) fn asked(ranges: &[(usize, usize)]) {
    let mut f = FALLBACK.lock().unwrap_or_else(|e| e.into_inner());
    for &(from, to) in ranges {
        let mut page = from & !(crate::watch::PAGE - 1);
        while page < to {
            f.pages.insert(page);
            page += crate::watch::PAGE;
        }
    }
}

/// The pages to look at whole now (whole: all those asked of, at every
/// sync; else once a frame, none after).
pub(crate) fn to_check(frame: u64) -> Vec<usize> {
    let mut f = FALLBACK.lock().unwrap_or_else(|e| e.into_inner());
    if whole() {
        let out: Vec<usize> = std::mem::take(&mut f.pages).into_iter().collect();
        CHECKED[0].fetch_add(out.len() as u64, Relaxed);
        return out;
    }
    if f.looked == frame {
        return Vec::new();
    }
    f.looked = frame;
    let mut out = Vec::new();
    while out.len() < check_budget() {
        let from = f.next;
        let Some(&page) = f.pages.range(from..).next().or_else(|| f.pages.iter().next()) else {
            break;
        };
        f.pages.remove(&page);
        f.next = page + crate::watch::PAGE;
        out.push(page);
    }
    CHECKED[0].fetch_add(out.len() as u64, Relaxed);
    out
}

/// The fallback found slot `index` (at `handle`) with a new record: a view
/// record that no mark told of is counted and said.
pub(crate) fn missed(index: u32, handle: u64, view: bool, tabled: bool) {
    if !view {
        CHECKED[2].fetch_add(1, Relaxed);
        return;
    }
    if tabled {
        // A draw read it through a table lately: the draw makes it anyway.
        CHECKED[5].fetch_add(1, Relaxed);
    }
    let adopted = ADOPTED.read().unwrap_or_else(|e| e.into_inner());
    let Some(a) = adopted.as_ref() else { return };
    if marked(a, index) {
        // Told, not taken yet.
        CHECKED[3].fetch_add(1, Relaxed);
        return;
    }
    let n = CHECKED[1].fetch_add(1, Relaxed);
    MISSED_ALL.fetch_add(1, Relaxed);
    if n < 20 || n.is_power_of_two() {
        tracing::warn!(
            slot = index,
            handle = format_args!("{handle:#x}"),
            "renderer port 2: a view record in the title's heap that no store told of (found by the fallback; made now)"
        );
    }
}

/// The title's own `memcpy`, whose calls in the frame allocator's two table
/// copiers go to [`title_copy`] (`VICTORY_PORT_COPIES=1`).
static TITLE_MEMCPY: AtomicUsize = AtomicUsize::new(0);

/// Since the last line: the title's table copies into the marked heap through
/// its own `memcpy`, and the slots they marked.
static TITLE_COPIES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The function the title's patched `memcpy` calls go to, with the title's
/// `memcpy` at `real` behind it.
pub fn title_copy_hook(real: usize) -> usize {
    TITLE_MEMCPY.store(real, Relaxed);
    title_copy as *const () as usize
}

type Copy = unsafe extern "win64" fn(*mut u8, *const u8, usize) -> *mut u8;

/// The title's copy of a descriptor table (or of anything else) by its own
/// `memcpy`: done by it, then every slot of the marked heap the copy wrote a
/// byte of is marked, view record or not (a slot the title made null by a
/// copy must be made again too).
unsafe extern "win64" fn title_copy(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
    // SAFETY: the title's `memcpy`, noted before the title ran.
    let real: Copy = unsafe { std::mem::transmute::<usize, Copy>(TITLE_MEMCPY.load(Relaxed)) };
    // SAFETY: the title's copy, by the function it asked for.
    let out = unsafe { real(to, from, n) };
    let marked = mark_range(to as u64, n as u64);
    if marked > 0 {
        TITLE_COPIES[0].fetch_add(1, Relaxed);
        TITLE_COPIES[1].fetch_add(marked, Relaxed);
    }
    out
}

/// Marks every slot of the marked heap with a byte in `[to, to + n)`: how many.
fn mark_range(to: u64, n: u64) -> u64 {
    let len = MARKS.len.load(Acquire);
    if len == 0 || n == 0 {
        return 0;
    }
    let start = MARKS.start.load(Relaxed);
    let (lo, hi) = (to.max(start), to.saturating_add(n).min(start + len));
    if lo >= hi {
        return 0;
    }
    let (first, last) = ((lo - start) / 32, (hi - 1 - start) / 32);
    for slot in first..=last {
        mark_slot(slot as usize);
    }
    last - first + 1
}

/// Marks slot `slot` of the marked heap (in it: checked by the caller).
#[inline]
fn mark_slot(slot: usize) {
    // SAFETY: the maps are leaked, as long as the length says.
    unsafe {
        (*MARKS.slots.load(Relaxed).add(slot)).store(1, Release);
        (*MARKS.chunks.load(Relaxed).add(slot / CHUNK)).store(1, Release);
    }
}

/// Our own calls' marks since the last line.
static MARKED_BY_US: AtomicU64 = AtomicU64::new(0);
/// Since the last line: slots taken, takings, nanoseconds taking.
static TAKEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Since the last line, of the fallback: pages looked at whole, view records
/// no mark told of, other records changed (not views), view records told and
/// not taken yet, nanoseconds, and of the view records no mark told of those
/// of draws' tables.
pub(crate) static CHECKED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Since the start: view records the fallback found that no mark told of.
static MISSED_ALL: AtomicU64 = AtomicU64::new(0);
/// Since the start: slots taken, of them marked by our calls; pages checked.
static ALL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// With the frame line: what port #2 did per frame over `frames`.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [taken, takings, ns] = [0, 1, 2].map(|i| TAKEN[i].swap(0, Relaxed));
    let ours = MARKED_BY_US.swap(0, Relaxed);
    let [pages, missed, other, pending, check_ns, tabled] = [0, 1, 2, 3, 4, 5].map(|i| CHECKED[i].swap(0, Relaxed));
    let title_copies = [0, 1].map(|i| TITLE_COPIES[i].swap(0, Relaxed));
    ALL[0].fetch_add(taken, Relaxed);
    ALL[1].fetch_add(ours, Relaxed);
    ALL[2].fetch_add(pages, Relaxed);
    if !working() {
        tracing::info!("renderer port 2 (VICTORY_PORT_DESCRIPTORS=1): not working, no store of the title's was patched");
        return;
    }
    tracing::info!(
        "renderer port 2 (VICTORY_PORT_DESCRIPTORS=1) per frame: {:.0} slots told (of them {:.0} marked by our calls, the rest by the title's {} patched stores) in {:.1} takings, {:.3} ms taking; \
         its own memcpy's table copies {:.0}, {:.0} slots they marked; fallback: {:.1} pages looked at whole, {:.2} view records no store told of ({:.2} of them of draws' tables), {:.0} other records changed, {:.1} told and not taken yet, {:.2} ms; \
         since the start: {} slots told ({} by our calls), {} pages looked at, {} view records missed",
        taken as f64 / frames,
        ours as f64 / frames,
        IMAGE[2].load(Relaxed),
        takings as f64 / frames,
        ns as f64 / 1e6 / frames,
        title_copies[0] as f64 / frames,
        title_copies[1] as f64 / frames,
        pages as f64 / frames,
        missed as f64 / frames,
        tabled as f64 / frames,
        other as f64 / frames,
        pending as f64 / frames,
        check_ns as f64 / 1e6 / frames,
        ALL[0].load(Relaxed),
        ALL[1].load(Relaxed),
        ALL[2].load(Relaxed),
        MISSED_ALL.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_layout_is_what_the_stores_read() {
        assert_eq!(size_of::<Marks>(), MARKS_LEN);
        assert_eq!(std::mem::offset_of!(Marks, start), 0);
        assert_eq!(std::mem::offset_of!(Marks, len), 8);
        assert_eq!(std::mem::offset_of!(Marks, slots), 16);
        assert_eq!(std::mem::offset_of!(Marks, chunks), 24);
    }

    /// A copy marks the slots it wrote a byte of in the marked heap, and
    /// nothing outside it.
    #[test]
    fn a_copy_marks_the_slots_it_wrote() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let start = 0x2000_0000u64;
        assert!(adopt_now(start, 1000));
        assert_eq!(mark_range(start + 32 * 10 + 16, 64), 3); // slots 10, 11, 12
        assert_eq!(mark_range(start - 64, 64), 0);
        assert_eq!(mark_range(start - 16, 32), 1); // slot 0
        assert_eq!(mark_range(start + 32 * 999, 4096), 1); // slot 999, the last
        assert_eq!(mark_range(start + 32 * 20, 0), 0);
        assert_eq!(take(start).unwrap(), [(0, 1), (10, 3), (999, 1)]);
        let_go(start);
        assert_eq!(mark_range(start, 32), 0);
    }

    /// The title's `memcpy` through the hook: the copy is made, and the slots
    /// it wrote are marked.
    #[test]
    fn the_hooked_copy_copies_and_marks() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        unsafe extern "win64" fn copy(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
            // SAFETY: the test's buffers.
            unsafe { std::ptr::copy_nonoverlapping(from, to, n) };
            to
        }
        let mut heap = vec![0u8; 32 * 64];
        let start = heap.as_mut_ptr() as u64;
        assert!(adopt_now(start, 64));
        let hook: Copy = unsafe { std::mem::transmute::<usize, Copy>(title_copy_hook(copy as *const () as usize)) };
        let record = [7u8; 40];
        let out = unsafe { hook(heap.as_mut_ptr().add(32 * 3), record.as_ptr(), record.len()) };
        assert_eq!(out, unsafe { heap.as_mut_ptr().add(32 * 3) });
        assert_eq!(&heap[96..136], &record);
        assert_eq!(take(start).unwrap(), [(3, 2)]);
        let_go(start);
    }

    /// Unset, the fallback keeps the port's budget (16 pages, the watch
    /// asked every 8 frames); `all` is every written page.
    #[test]
    fn fallback_keeps_the_ports_budget_unless_told_otherwise() {
        assert_eq!(budget_of(None), 16);
        assert_eq!(budget_of(Some("all")), usize::MAX);
        assert_eq!(budget_of(Some(" 32 ")), 32);
        assert_eq!(budget_of(Some("0")), 0);
        assert_eq!(budget_of(Some("x")), 16);
        assert_eq!(every_of(None), 8);
        assert_eq!(every_of(Some("1")), 1);
        assert_eq!(every_of(Some("0")), 1);
    }

    /// Slots marked as the stores mark them, and by our calls, come out once
    /// each, as runs; outside the heap nothing is marked.
    #[test]
    fn marked_slots_are_taken_once_as_runs() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let start = 0x1000_0000u64;
        assert!(adopt_now(start, 1000));
        assert!(adopted(start) && !adopted(start + 32));
        let store = |slot: usize| {
            let a = ADOPTED.read().unwrap();
            let a = a.as_ref().unwrap();
            a.slots[slot].store(1, Release);
            a.chunks[slot / CHUNK].store(1, Release);
        };
        store(5);
        mark(start + 6 * 32 + 7);
        mark(start + 300 * 32);
        store(999);
        mark(start - 32);
        mark(start + 1000 * 32);
        assert_eq!(take(start).unwrap(), [(5, 2), (300, 1), (999, 1)]);
        assert_eq!(take(start).unwrap(), []);
        assert!(take(start + 32).is_none());
        let_go(start);
        mark(start + 5 * 32);
        assert!(take(start).is_none());
        assert_eq!(MARKS.len.load(Relaxed), 0);
    }
}
