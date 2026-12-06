//! Writes the write watch could lose, with `glue`'s page observer, hooks and nativ64 hooks in
//! place as in a run (no title needed):
//!
//! - A question the kernel cannot answer about watched memory (victory-gpu's descriptor heap
//!   watch, `Tracked::take`, reads a refusal as "no page changed").
//! - A decommit, by the title's `VirtualFree` or by XMem unmapping physical pages: the fresh
//!   mapping was not watched, and the zeros a later commit shows were told to nobody.
//! - A write through a view between the observer's `remapping` and the new mapping.
//!
//! A separate test binary: the observer is one per process.

use std::ffi::c_void;

use nativ64::api_ms_win_core_memory::{VirtualAlloc, VirtualFree};
use nativ64_gpu::xmem::{write_pages, XMemAllocatePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc};
use nativ64_gpu::xmem::PageObserver;

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
const PAGE_READWRITE: u32 = 0x04;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

fn adapter() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        assert!(nativ64_victory::glue::observe_title_memory());
        assert!(win32_linux::hooks::install(&nativ64_victory::glue::HOOKS));
    });
}

/// `GetWriteWatch(RESET)` of `[at, at + len)`: the 4 KiB pages it names, `None` if refused.
fn ask_range(at: usize, len: usize) -> Option<Vec<usize>> {
    let mut found = vec![std::ptr::null_mut::<c_void>(); len / KPAGE + 1];
    let mut count = found.len();
    let mut granularity = 0u32;
    // SAFETY: a buffer of `count` entries.
    let answer = unsafe {
        win32_linux::memory::GetWriteWatch(
            WRITE_WATCH_FLAG_RESET,
            at as *const c_void,
            len,
            found.as_mut_ptr(),
            &mut count,
            &mut granularity,
        )
    };
    (answer == 0).then(|| found[..count].iter().map(|&p| p as usize).collect())
}

fn ask(at: usize) -> Option<Vec<usize>> {
    ask_range(at, PAGE)
}

/// Every 4 KiB of `[at, at + len)`.
fn pages(at: usize, len: usize) -> Vec<usize> {
    (0..len / KPAGE).map(|i| at + i * KPAGE).collect()
}

/// `n` 64 KiB pages of XMem address space, reserved, and committed with `commit` (the observer
/// watches it).
fn xmem(n: usize, commit: bool) -> usize {
    let kind = if commit { MEM_RESERVE | MEM_COMMIT } else { MEM_RESERVE };
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    let at = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), n * PAGE, kind, 3, PAGE_READWRITE) };
    assert!(!at.is_null());
    at as usize
}

fn physical_page() -> usize {
    let mut n = 1usize;
    let mut page = 0usize;
    // SAFETY: XMem's own call.
    assert_eq!(unsafe { XMemAllocatePhysicalPages(0, &mut n, &mut page) }, 1);
    page
}

fn write(at: usize, value: u8) {
    // SAFETY: the tests write only memory they committed or mapped read/write.
    unsafe { (at as *mut u8).write_volatile(value) };
}

fn read(at: usize) -> u8 {
    // SAFETY: as `write`.
    unsafe { (at as *const u8).read_volatile() }
}

/// A question about watched memory whose answer the kernel refuses (here: a mapping in the
/// range that the registration does not cover, made behind the observer's back) is answered,
/// not refused: victory-gpu's descriptor heap watch reads a refusal as "nothing changed". The
/// 64 KiB page holding the hole is told written, every committed 4 KiB of it; the rest is the
/// kernel's answer. Memory the glue never watched is refused, as before.
#[test]
fn a_failed_question_about_watched_memory_is_answered_written() {
    adapter();
    let at = xmem(4, true);
    assert_eq!(ask_range(at, 4 * PAGE), Some(vec![]));
    write(at + 3 * KPAGE, 1);
    assert_eq!(ask_range(at, 4 * PAGE), Some(vec![at + 3 * KPAGE]));
    // A fresh mapping over a 4 KiB page of the third 64 KiB page, which no registration
    // covers; then written, and a page of the first written too.
    let hole = at + 2 * PAGE + 8 * KPAGE;
    // SAFETY: replaces a page of the committed reservation above with fresh read/write memory.
    let m = unsafe {
        libc::mmap(
            hole as *mut c_void,
            KPAGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert_eq!(m as usize, hole);
    write(hole, 7);
    write(at + 5 * KPAGE, 2);
    let mut want = vec![at + 5 * KPAGE];
    want.extend(pages(at + 2 * PAGE, PAGE));
    assert_eq!(ask_range(at, 4 * PAGE), Some(want), "a failed question about watched memory read as refused or unchanged");
    assert_eq!(ask_range(at, 2 * PAGE), Some(vec![]), "the answered part was not reset");
    let line = nativ64_victory::glue::write_watch_failures_line();
    assert!(line.contains("answered as written") && !line.contains("=written): 0 of"), "{line}");
    // Memory the glue does not watch (the title's own VirtualAlloc) is refused, as before.
    // SAFETY: the title's VirtualAlloc with plain arguments.
    let plain = unsafe { VirtualAlloc(0, PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(plain, 0);
    assert_eq!(ask(plain), None, "memory nobody watches");
}

/// A page shown at more places than the glue asks about (what the title shows where it has
/// nothing) is told written at the address asked about, and the rest of the range answered:
/// the question was refused, which victory-gpu's descriptor heap watch reads as "nothing".
#[test]
fn a_page_shown_at_too_many_places_is_written_not_refused() {
    adapter();
    let n = 66;
    let r = xmem(n + 1, false);
    let p = physical_page();
    let q = physical_page();
    for i in 0..n {
        // SAFETY: XMem's own call on the reservation above.
        assert_eq!(unsafe { XMemMapPhysicalPages((r + i * PAGE) as *mut c_void, 1, &p) } as usize, r + i * PAGE);
    }
    let other = r + n * PAGE;
    // SAFETY: as above.
    assert_eq!(unsafe { XMemMapPhysicalPages(other as *mut c_void, 1, &q) } as usize, other);
    ask(other).expect("watched");
    write(other + KPAGE, 1);
    let mut want = pages(r + (n - 1) * PAGE, PAGE);
    want.push(other + KPAGE);
    assert_eq!(ask_range(r + (n - 1) * PAGE, 2 * PAGE), Some(want), "a range with a page shown 66 times");
}

/// The title decommits part of watched XMem memory and commits it again with its own
/// `VirtualAlloc`: the range is watched all along (questions are answered, a write after the
/// commit is told), and its zeros are told written once, at the first question after the
/// commit (before it nothing there can be read).
#[test]
fn a_decommit_and_commit_by_the_title_is_written_and_stays_watched() {
    adapter();
    let at = xmem(1, true);
    for p in pages(at, PAGE) {
        write(p, 0x55);
    }
    assert_eq!(ask(at), Some(pages(at, PAGE)));
    assert_eq!(ask(at), Some(vec![]));
    let (gone, len) = (at + 4 * KPAGE, 4 * KPAGE);
    // SAFETY: the title's VirtualFree of part of the committed range above.
    assert_eq!(unsafe { VirtualFree(gone, len, MEM_DECOMMIT) }, 1);
    assert_eq!(ask(at), Some(vec![]), "a question about a decommitted range is refused");
    // SAFETY: the title's VirtualAlloc committing the decommitted range again.
    assert_eq!(unsafe { VirtualAlloc(gone, len, MEM_COMMIT, PAGE_READWRITE) } as usize, gone);
    assert_eq!(read(gone), 0, "a commit after a decommit reads zeros");
    assert_eq!(read(at), 0x55);
    assert_eq!(ask(at), Some(pages(gone, len)), "the zeros of the commit are not told");
    assert_eq!(ask(at), Some(vec![]), "told once");
    write(gone + KPAGE, 3);
    assert_eq!(ask(at), Some(vec![gone + KPAGE]), "a write after the commit is not told");
}

/// XMem unmaps a view (its unmapping decommits) and the title commits the range again with
/// XMem's `VirtualAlloc`: the zeros are told, every 4 KiB of the page.
#[test]
fn an_xmem_unmapping_then_a_commit_is_written() {
    adapter();
    let at = xmem(1, false);
    let p = physical_page();
    write_pages(&[p], 0, &[5u8; 64]).unwrap();
    // SAFETY: XMem's own call on the reservation above.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, 1, &p) }, at as *mut c_void);
    assert_eq!(read(at), 5);
    ask(at).expect("watched");
    assert_eq!(ask(at), Some(vec![]));
    // SAFETY: XMem's own call: null pages unmap.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, 1, std::ptr::null()) }, at as *mut c_void);
    assert_eq!(ask(at), Some(vec![]), "nothing readable there yet");
    // SAFETY: XMem's VirtualAlloc committing inside the reservation above.
    assert_eq!(unsafe { XMemVirtualAlloc(at as *mut c_void, PAGE, MEM_COMMIT, 3, PAGE_READWRITE) } as usize, at);
    assert_eq!(read(at), 0, "the commit reads zeros");
    assert_eq!(ask(at), Some(pages(at, PAGE)), "the zeros of the commit are not told");
    assert_eq!(ask(at), Some(vec![]), "told once");
}

/// A title thread writes through a view of a page shown at two addresses after the observer
/// heard `remapping` and before the new mapping replaces the view (the change is played here
/// step by step, as `xmem` makes it): the write went into the pool page, which the other view
/// still shows, and it is told there.
#[test]
fn a_write_between_remapping_and_the_mapping_is_told_at_the_other_view() {
    adapter();
    let r = xmem(2, false);
    let (a, b) = (r, r + PAGE);
    let p = physical_page();
    // SAFETY: XMem's own calls on the reservation above.
    unsafe {
        assert_eq!(XMemMapPhysicalPages(a as *mut c_void, 1, &p), a as *mut c_void);
        assert_eq!(XMemMapPhysicalPages(b as *mut c_void, 1, &p), b as *mut c_void);
    }
    ask(a).expect("watched");
    ask(b).expect("watched");
    assert_eq!((ask(a), ask(b)), (Some(vec![]), Some(vec![])));
    let observer = &nativ64_victory::glue::OBSERVER;
    observer.remapping(&[(a, PAGE)]);
    // The title's write, in the window.
    write(a + 5 * KPAGE, 9);
    // The new mapping (fresh zeros), then the end of the change.
    // SAFETY: replaces the view at `a`, a page of the reservation above.
    let m = unsafe {
        libc::mmap(
            a as *mut c_void,
            PAGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert_eq!(m as usize, a);
    observer.remapped(&[(a, PAGE)]);
    observer.zeroed(a, PAGE);
    assert_eq!(read(b + 5 * KPAGE), 9, "the other view shows the write");
    let told = ask(b).expect("watched");
    assert!(told.contains(&(b + 5 * KPAGE)), "the write in the window is lost at the other view: {told:x?}");
}

/// The title writes through a view of a page shown elsewhere too and releases, with its own
/// `VirtualFree`, the XMem reservation that holds the view (XMem hears nothing of it): the
/// write's mark goes with the mapping, and the other view hears of it only because the release
/// tells the glue (all of the page, as at any change of a view). The released view then leaves
/// the books: the other view's questions are its own again.
#[test]
fn a_view_the_title_releases_leaves_the_books() {
    adapter();
    let (a, b) = (xmem(1, false), xmem(1, false));
    let p = physical_page();
    // SAFETY: XMem's own calls on the reservations above.
    unsafe {
        assert_eq!(XMemMapPhysicalPages(a as *mut c_void, 1, &p), a as *mut c_void);
        assert_eq!(XMemMapPhysicalPages(b as *mut c_void, 1, &p), b as *mut c_void);
    }
    ask(a).expect("watched");
    ask(b).expect("watched");
    write(a + 6 * KPAGE, 3);
    // SAFETY: the title's VirtualFree of the whole reservation at `a`.
    assert_eq!(unsafe { VirtualFree(a, 0, 0x8000) }, 1);
    assert_eq!(read(b + 6 * KPAGE), 3);
    assert_eq!(ask(b), Some(pages(b, PAGE)), "the write through the released view is lost");
    write(b + 2 * KPAGE, 1);
    assert_eq!(ask(b), Some(vec![b + 2 * KPAGE]), "the released view still in the books");
}

/// A view in a read-only reservation cannot be touched (the touch is a write fault): its new
/// bytes, and a storage write into it through the pool file, are kept as written instead of
/// going untold (`NATIV64_VICTORY_TOUCH_KEEP=0`: untold, as before).
#[test]
fn a_read_only_view_and_a_storage_write_into_it_are_told() {
    adapter();
    // SAFETY: XMem's VirtualAlloc with plain arguments (PAGE_READONLY).
    let at = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), PAGE, MEM_RESERVE, 3, 0x02) } as usize;
    assert_ne!(at, 0);
    let p = physical_page();
    write_pages(&[p], 0, &[8u8; 64]).unwrap();
    // SAFETY: XMem's own call on the reservation above.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, 1, &p) }, at as *mut c_void);
    assert_eq!(read(at), 8);
    assert_eq!(ask(at), Some(pages(at, PAGE)), "the read-only view's bytes are not told");
    assert_eq!(ask(at), Some(vec![]));
    write_pages(&[p], 3 * KPAGE + 8, &[9u8; 8]).unwrap();
    assert_eq!(read(at + 3 * KPAGE + 8), 9);
    assert_eq!(ask(at), Some(vec![at + 3 * KPAGE]), "the storage write into the read-only view is not told");
}
