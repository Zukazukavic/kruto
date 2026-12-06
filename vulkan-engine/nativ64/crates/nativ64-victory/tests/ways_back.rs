//! `tests/lost_writes.rs` with its three switches set back (`NATIV64_VICTORY_FAILED_ASK=refuse`,
//! `NATIV64_VICTORY_DECOMMIT=0`, `NATIV64_VICTORY_REMAP_CREDIT=0`): the old answers. And,
//! without the credit at a change, a view about to change that the kernel cannot be asked about
//! leaves all of its pages written at their other views.
//!
//! A separate test binary: the switches are read once per process.

use std::ffi::c_void;

use nativ64::api_ms_win_core_memory::{VirtualAlloc, VirtualFree};
use nativ64_gpu::xmem::PageObserver;
use nativ64_gpu::xmem::{unmap_pages, XMemAllocatePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc};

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
        // (Before anything reads them; edition 2021: no other thread reads the environment.)
        std::env::set_var("NATIV64_VICTORY_FAILED_ASK", "refuse");
        std::env::set_var("NATIV64_VICTORY_DECOMMIT", "0");
        std::env::set_var("NATIV64_VICTORY_REMAP_CREDIT", "0");
        assert!(nativ64_victory::glue::observe_title_memory());
        assert!(win32_linux::hooks::install(&nativ64_victory::glue::HOOKS));
    });
}

fn ask(at: usize) -> Option<Vec<usize>> {
    let mut found = vec![std::ptr::null_mut::<c_void>(); PAGE / KPAGE + 1];
    let mut count = found.len();
    let mut granularity = 0u32;
    // SAFETY: a buffer of `count` entries.
    let answer = unsafe {
        win32_linux::memory::GetWriteWatch(
            WRITE_WATCH_FLAG_RESET,
            at as *const c_void,
            PAGE,
            found.as_mut_ptr(),
            &mut count,
            &mut granularity,
        )
    };
    (answer == 0).then(|| found[..count].iter().map(|&p| p as usize).collect())
}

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

/// Two views `a`, `b` of one physical page, both asked about once.
fn two_views() -> (usize, usize, usize) {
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
    (a, b, p)
}

#[test]
fn with_the_switches_back_the_old_answers() {
    adapter();
    // A failed question about watched memory is refused.
    let at = xmem(1, true);
    assert_eq!(ask(at), Some(vec![]));
    // SAFETY: replaces a page of the committed reservation above with fresh memory.
    let m = unsafe {
        libc::mmap(
            (at + 8 * KPAGE) as *mut c_void,
            KPAGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert_eq!(m as usize, at + 8 * KPAGE);
    assert_eq!(ask(at), None);
    assert!(nativ64_victory::glue::write_watch_failures_line().contains("NATIV64_VICTORY_FAILED_ASK=refuse"));
    // A decommit leaves the range out of the watch: refused.
    let at = xmem(1, true);
    assert_eq!(ask(at), Some(vec![]));
    // SAFETY: the title's VirtualFree and VirtualAlloc on the committed range above.
    unsafe {
        assert_eq!(VirtualFree(at, PAGE, MEM_DECOMMIT), 1);
        assert_eq!(VirtualAlloc(at, PAGE, MEM_COMMIT, PAGE_READWRITE) as usize, at);
    }
    assert_eq!(ask(at), None);
    // A write between `remapping` and the mapping is not told at the other view.
    let (a, b, _) = two_views();
    let observer = &nativ64_victory::glue::OBSERVER;
    observer.remapping(&[(a, PAGE)]);
    write(a + 5 * KPAGE, 9);
    // SAFETY: replaces the view at `a`.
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
    assert_eq!(ask(b), Some(vec![]));
}

/// A view whose page table cannot be asked about when it is about to change (here a mapping of
/// the same page that the registration does not cover, made behind the observer's back) leaves
/// every 4 KiB of its page written at the other view: what was written through it is not known.
#[test]
fn a_changing_view_the_kernel_cannot_answer_for_is_written_at_the_others() {
    adapter();
    let (a, b, p) = two_views();
    let (fd, _) = nativ64_gpu::xmem::pool_file().expect("the pool");
    // SAFETY: the same pool page mapped again over the view at `a` (page `p` is at byte
    // `(p / 16 - 1) * 64 KiB` of the file).
    let m = unsafe {
        libc::mmap(
            a as *mut c_void,
            PAGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_FIXED,
            fd,
            ((p / 16 - 1) * PAGE) as libc::off_t,
        )
    };
    assert_eq!(m as usize, a);
    write(a + 2 * KPAGE, 4);
    // SAFETY: reads the other view.
    assert_eq!(unsafe { ((b + 2 * KPAGE) as *const u8).read_volatile() }, 4);
    assert!(unmap_pages(a, 1));
    let told = ask(b).expect("watched");
    assert!(told.contains(&(b + 2 * KPAGE)), "the write through the changing view is lost: {told:x?}");
}
