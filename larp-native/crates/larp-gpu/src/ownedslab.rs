//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! With `LARP_OWNED_SLAB=1`, reserve fresh 64 KiB-aligned ranges in the
//! current 16 MiB heap. Never fill a hole: the next resource sees zeroed
//! memory, not bytes from a retired copy. Above 1 MiB or on any refusal,
//! the caller commits the buffer individually.
//!
//! The current heap stays open until rollover. A copy can keep an older
//! heap alive through a submission or descriptor lease. Only grow when the
//! projected heap bytes fit within twice the live placed bytes plus 64 MiB;
//! this is an admission check, not a cap as live copies subsequently retire.

use std::sync::{Mutex, OnceLock};

use windows::core::GUID;

use crate::d3d12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap, ID3D12Resource,
};

/// The bytes of a heap.
const HEAP: u64 = 16 << 20;
/// The largest copy placed: one heap holds 16 of them at least.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_OWNED_SLAB").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Stats {
    placements: u64,
    oversize: u64,
    failed: u64,
    created: u64,
    released: u64,
    live: u64,
    peak_slabs: u64,
    peak_live: u64,
    peak_pinned: u64,
}

impl Stats {
    fn slabs(self) -> u64 {
        self.created - self.released
    }
    fn kept(self) -> u64 {
        self.slabs() * HEAP
    }
    fn pinned(self) -> u64 {
        self.kept() - self.live
    }
}

// One coherent sample for the growth decision, gauges and high-water marks.
// Never call the host (including Release) under this lock.
#[derive(Default)]
struct Counts(Mutex<Meter>);

#[derive(Default)]
struct Meter {
    stats: Stats,
    dirty: bool,
}

impl Counts {
    fn get(&self) -> Stats {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).stats
    }

    fn update(&self, f: impl FnOnce(&mut Stats)) {
        let mut meter = self.0.lock().unwrap_or_else(|e| e.into_inner());
        meter.dirty = true;
        let s = &mut meter.stats;
        f(s);
        s.peak_slabs = s.peak_slabs.max(s.slabs());
        s.peak_live = s.peak_live.max(s.live);
        s.peak_pinned = s.peak_pinned.max(s.pinned());
    }

    fn report(&self) -> Option<Stats> {
        let mut meter = self.0.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut meter.dirty).then_some(meter.stats)
    }
}

static COUNTS: std::sync::LazyLock<Counts> = std::sync::LazyLock::new(Counts::default);

/// A charge owned exclusively by the heap's private store after creation.
struct Book(&'static Counts);

impl Book {
    fn new(counts: &'static Counts) -> Self {
        counts.update(|s| s.created += 1);
        Self(counts)
    }
}

impl Drop for Book {
    fn drop(&mut self) {
        self.0.update(|s| s.released += 1);
    }
}

/// The resource's private store holds both its range charge and the heap.
/// Drop the range charge before releasing the heap even if this is its last ref.
struct Placed<H> {
    heap: H,
    counts: &'static Counts,
    bytes: u64,
}

impl<H> Drop for Placed<H> {
    fn drop(&mut self) {
        self.counts.update(|s| s.live -= self.bytes);
    }
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes (the offset, and the next free one after it); `None` if it
/// does not fit.
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= HEAP).then_some((at, end))
}

/// Whether one more heap may be made for a copy of `size` bytes, with
/// `live` bytes of copies alive and `kept` bytes of heaps kept.
fn may_grow(live: u64, kept: u64, size: u64) -> bool {
    kept.saturating_add(HEAP)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(SLACK)
}

/// The heap placed in now, and its next free offset.
struct Now<H> {
    heap: H,
    next: u64,
}

/// The heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests).
struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
}

impl<H: Clone> Slabs<H> {
    /// A heap and an offset in it, never placed before, for a buffer of
    /// `size` bytes, made by `make` if the last does not hold it; `None`
    /// for a copy to commit on its own.
    fn place(
        &mut self,
        size: u64,
        make: impl FnOnce(&'static Counts) -> Option<H>,
    ) -> Option<(u64, Placed<H>)> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        if self
            .now
            .as_ref()
            .is_none_or(|n| fit(n.next, bytes).is_none())
        {
            // Drop the cursor before checking the gate. If any resource or
            // runtime still holds this heap its private-store charge remains.
            self.now = None;
            let s = self.counts.get();
            if !may_grow(s.live, s.kept(), bytes) {
                return None;
            }
            self.now = Some(Now {
                heap: make(self.counts)?,
                next: 0,
            });
        }
        let n = self.now.as_mut()?;
        let (at, end) = fit(n.next, bytes)?;
        n.next = end;
        self.counts.update(|s| s.live += bytes);
        Some((
            at,
            Placed {
                heap: n.heap.clone(),
                counts: self.counts,
                bytes,
            },
        ))
    }
}

static SLABS: OnceLock<Mutex<Slabs<ID3D12Heap>>> = OnceLock::new();

fn slabs() -> &'static Mutex<Slabs<ID3D12Heap>> {
    SLABS.get_or_init(|| {
        Mutex::new(Slabs {
            counts: &COUNTS,
            now: None,
        })
    })
}

// Distinct from hostmem's pool tag. Heap and buffer have separate stores.
const CHARGE: GUID = GUID::from_u128(0x952833fa_27f2_4bb5_a71f_6caef23f276b);

/// Only for a miss in the title alias pool. None leaves the original
/// committed-buffer path in charge, including its existing counters.
pub(crate) fn buffer(size: u64) -> Option<ID3D12Resource> {
    if !enabled() {
        return None;
    }
    if size > LARGEST {
        COUNTS.update(|s| s.oversize += 1);
        return None;
    }
    let placed = try_buffer(slabs(), size);
    COUNTS.update(|s| {
        if placed.is_some() {
            s.placements += 1
        } else {
            s.failed += 1
        }
    });
    placed
}

fn try_buffer(slabs: &Mutex<Slabs<ID3D12Heap>>, size: u64) -> Option<ID3D12Resource> {
    let (offset, place) = {
        let mut slabs = slabs.lock().unwrap_or_else(|e| e.into_inner());
        if crate::buffer_trace::enabled() && size > 0 && size <= LARGEST
            && let Some(n) = &slabs.now && fit(n.next, size).is_none() {
            crate::buffer_trace::emit(format_args!("op=rollover id={} reason=ownedslab-full", crate::buffer_trace::id(&n.heap)));
        }
        slabs.place(size, make)?
    };
    // keep() drops its payload on refusal. Even if another thread rolled the
    // cursor over, retain the heap until the unpublished buffer is released.
    let heap = place.heap.clone();
    let buffer = crate::host::host()?.owned_title_buffer(size, Some((&heap, offset)))?;
    #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    if device_tests::REFUSE_ATTACH.take() {
        return None;
    }
    crate::hostmem::keep(&buffer, &CHARGE, place).ok()?;
    Some(buffer)
}

pub(crate) fn line() {
    if !enabled() {
        return;
    }
    let Some(s) = COUNTS.report() else { return };
    // Event totals are their own peaks. Live includes aligned reservations in
    // progress. Pinned counts unused tail space and holes, not measured VRAM
    // residency. The growth gate is admission control, not a VRAM ceiling.
    // Forced process exit need not drain the runtime or balance these totals.
    tracing::info!(
        placements = s.placements,
        oversize = s.oversize,
        failed = s.failed,
        slabs_created = s.created,
        slabs_released = s.released,
        live_slabs = s.slabs(),
        live_bytes = s.live,
        pinned_bytes = s.pinned(),
        peak_live_slabs = s.peak_slabs,
        peak_live_bytes = s.peak_live,
        peak_pinned_bytes = s.peak_pinned,
        "GPU-owned shadow slab allocations since start"
    );
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
mod device_tests;

fn make(counts: &'static Counts) -> Option<ID3D12Heap> {
    #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    if device_tests::REFUSE_HEAP.take() {
        return None;
    }
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: HEAP,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(error = ?made.err(), "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::keep(&heap, &CHARGE, Book::new(counts)).ok()?;
    crate::buffer_trace::heap(&heap, "ownedslab");
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::host::name(&heap, || "host copies of memory the GPU owns".to_owned());
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<Arc<Book>> {
            counts: c,
            now: None,
        };
        let a = slabs.place(1, |c| Some(Arc::new(Book::new(c)))).unwrap();
        let b = slabs.place(ALIGN + 1, |_| unreachable!()).unwrap();
        assert!(Arc::ptr_eq(&a.1.heap, &b.1.heap));
        assert_eq!((a.0, b.0), (0, ALIGN));
        assert_eq!((c.get().live, c.get().kept()), (3 * ALIGN, HEAP));
        assert!(slabs.place(LARGEST + 1, |_| unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.get().live, 0);
        // The heap placed in now is still kept.
        assert_eq!(c.get().kept(), HEAP);
        slabs.now = None;
        assert_eq!(c.get().kept(), 0);
    }

    #[test]
    fn retiring_a_copy_never_rewinds_the_cursor() {
        let c = counts();
        let mut slabs = Slabs {
            counts: c,
            now: None,
        };
        assert!(c.report().is_none());
        let (_, first) = slabs
            .place(ALIGN, |c| Some(Arc::new(Book::new(c))))
            .unwrap();
        let (_, second) = slabs.place(ALIGN, |_| unreachable!()).unwrap();
        let s = c.report().unwrap();
        assert_eq!(
            (s.live, s.pinned(), s.peak_pinned),
            (2 * ALIGN, HEAP - 2 * ALIGN, HEAP)
        );
        assert!(c.report().is_none());
        drop(first);
        let (offset, third) = slabs.place(ALIGN, |_| unreachable!()).unwrap();
        assert_eq!(offset, 2 * ALIGN);
        drop(slabs);
        drop(second);
        assert_eq!((c.get().slabs(), c.get().live), (1, ALIGN));
        drop(third);
        let s = c.get();
        assert_eq!((s.created, s.released, s.live, s.pinned()), (1, 1, 0, 0));
        assert_eq!((s.peak_slabs, s.peak_live), (1, 2 * ALIGN));
    }

    #[test]
    fn growth_at_the_live_bytes_plus_slack_boundary() {
        assert!(may_grow(HEAP / 2 - ALIGN, SLACK, ALIGN));
        assert!(!may_grow(HEAP / 2 - 2 * ALIGN, SLACK, ALIGN));
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<Arc<Book>> {
            counts: c,
            now: None,
        };
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed<Arc<Book>>>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place(ALIGN, |c| Some(Arc::new(Book::new(c)))) {
                Some((_, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.get().live, c.get().kept());
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (placed, committed, c.get().live, c.get().kept())
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }
}
