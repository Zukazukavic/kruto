//! A copy of the earlier integration's test, against this crate's glue.
//!
//! What the write watch says about XMem memory after changes no page table sees (no title
//! needed), with `glue`'s page observer in place as in a run.
//!
//! victory-gpu refreshes its host copies of title buffers from `GetWriteWatch` (here the
//! shim's userfaultfd + `PAGEMAP_SCAN`). Three changes reached the renderer only as
//! notifications that open guards, and guards are not used for this memory on Linux:
//!
//! - DirectStorage writes into physical pages through the pool file (`write_pages`): no page
//!   table of a view is written, so the view's pages read "not written".
//! - `XMemMapPhysicalPages` over a watched address: the fresh mapping is registered with every
//!   page unwritten, so the other page's bytes read as the old ones.
//! - A commit of pages already committed: the range was registered and write-protected again,
//!   which took the marks of the writes made before it.
//! - A view left showing fresh zeros (`unmap_pages`, the queues' page-mapping copies of
//!   unmapped tiles; a view of a page `XMemFreePhysicalPages` frees): registered again with
//!   every page unwritten and no new view to touch, so a host copy kept the page's old bytes
//!   (run 21: 31,305 of 32,768 stale blocks were "not a view of a pool page").
//!
//! A separate test binary from `writewatch.rs`: the observer is one per process.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use nativ64_gpu::xmem::{
    unmap_pages, write_pages, XMemAllocatePhysicalPages, XMemFreePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc,
};

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

/// `glue`'s observer and hooks, once for the process.
fn adapter() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        assert!(nativ64_gpu::xmem::set_observer(&nativ64_larp::glue::OBSERVER));
        assert!(win32_linux::hooks::install(&nativ64_larp::glue::HOOKS));
    });
}

/// `GetWriteWatch(RESET)` of `[at, at + PAGE)`: the 4 KiB pages it names (panics on failure).
fn ask(at: usize) -> Vec<usize> {
    let mut found = [std::ptr::null_mut::<c_void>(); PAGE / KPAGE];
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
    assert_eq!(answer, 0, "GetWriteWatch of {at:#x} failed");
    found[..count].iter().map(|&p| p as usize).collect()
}

/// A 64 KiB XMem reservation, as the title makes them (the observer watches it).
fn reserve() -> usize {
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    let at = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), PAGE, MEM_RESERVE, 3, PAGE_READWRITE) };
    assert!(!at.is_null());
    at as usize
}

/// Two physical pages (their numbers).
fn physical_pages() -> [usize; 2] {
    let mut n = 2usize;
    let mut pages = [0usize; 2];
    // SAFETY: XMem's own call.
    assert_eq!(unsafe { XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()) }, 1);
    pages
}

/// Ways to touch a page so that the kernel's write watch counts it written without changing
/// its bytes: a locked `or` of 0 written as such, and a populating write fault
/// (`MADV_POPULATE_WRITE`). Rust's `AtomicU64::fetch_or(0)` is not one: LLVM turns an atomic
/// read-modify-write that changes nothing into a fenced load (x86 `lowerIdempotentRMW`), and
/// a load is no write.
#[test]
fn a_locked_or_and_a_populating_fault_mark_a_page_written() {
    adapter();
    let at = reserve();
    let [p, _] = physical_pages();
    // SAFETY: XMem's own call on the reservation above.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, 1, &p) }, at as *mut c_void);
    ask(at);
    assert_eq!(ask(at), Vec::<usize>::new(), "RESET took every note");
    // SAFETY: mapped read/write above; aligned.
    unsafe { (*((at + KPAGE) as *const AtomicU64)).fetch_or(0, Relaxed) };
    let fetch_or = ask(at);
    eprintln!("after AtomicU64::fetch_or(0): {fetch_or:x?}");
    assert!(fetch_or.is_empty(), "fetch_or(0) was a write this time: {fetch_or:x?}");
    // SAFETY: mapped read/write above; aligned.
    unsafe { std::arch::asm!("lock or qword ptr [{p}], 0", p = in(reg) at + 2 * KPAGE, options(nostack)) };
    assert_eq!(ask(at), vec![at + 2 * KPAGE], "lock or [p], 0 is a write to the kernel's watch");
    // SAFETY: plain madvise on the mapping above.
    assert_eq!(unsafe { libc::madvise((at + 3 * KPAGE) as *mut c_void, 2 * KPAGE, libc::MADV_POPULATE_WRITE) }, 0);
    assert_eq!(ask(at), vec![at + 3 * KPAGE, at + 4 * KPAGE], "MADV_POPULATE_WRITE is a write too");
    // On a read-only page it fails, and nothing faults.
    // SAFETY: plain mprotect/madvise of the mapping above.
    unsafe {
        assert_eq!(libc::mprotect((at + 6 * KPAGE) as *mut c_void, KPAGE, libc::PROT_READ), 0);
        assert_eq!(libc::madvise((at + 6 * KPAGE) as *mut c_void, KPAGE, libc::MADV_POPULATE_WRITE), -1);
        assert_eq!(libc::mprotect((at + 6 * KPAGE) as *mut c_void, KPAGE, libc::PROT_READ | libc::PROT_WRITE), 0);
    }
    assert_eq!(ask(at), Vec::<usize>::new());
}

/// (a) A DirectStorage write into a mapped physical page is reported written at the next
/// asking.
#[test]
fn a_page_write_through_the_pool_is_reported_written() {
    adapter();
    let at = reserve();
    let [first, _] = physical_pages();
    // SAFETY: XMem's own call on the reservation above.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, 1, &first) }, at as *mut c_void);
    ask(at);
    assert_eq!(ask(at), Vec::<usize>::new(), "RESET took every note");
    // 20 bytes across the second and third 4 KiB pages, through the pool file.
    write_pages(&[first], 2 * KPAGE - 10, &[9u8; 20]).unwrap();
    // SAFETY: mapped above.
    assert_eq!(unsafe { ((at + 2 * KPAGE - 1) as *const u8).read_volatile() }, 9, "the view shows the write");
    assert_eq!(ask(at), vec![at + KPAGE, at + 2 * KPAGE], "the page write is not reported");
}

/// (b) Another physical page mapped over a watched one is reported written, every 4 KiB of
/// it, at the next asking.
#[test]
fn a_remapped_page_is_reported_written() {
    adapter();
    let at = reserve();
    let [first, second] = physical_pages();
    // SAFETY: XMem's own call on the reservation above.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, 1, &first) }, at as *mut c_void);
    // The other page, written beforehand through the file, mapped over the first.
    write_pages(&[second], 0, &[5u8; 8]).unwrap();
    ask(at);
    assert_eq!(ask(at), Vec::<usize>::new(), "RESET took every note");
    // SAFETY: as above.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, 1, &second) }, at as *mut c_void);
    // SAFETY: mapped above.
    assert_eq!(unsafe { (at as *const u8).read_volatile() }, 5, "the address shows the other page");
    let all: Vec<usize> = (0..PAGE / KPAGE).map(|i| at + i * KPAGE).collect();
    assert_eq!(ask(at), all, "the remapped page is not reported written");
}

/// Committing pages already committed keeps the marks of the writes made before.
#[test]
fn a_second_commit_keeps_what_was_written() {
    adapter();
    let at = reserve();
    let before = nativ64_gpu::xmem::recommitted_bytes();
    // SAFETY: XMem's VirtualAlloc committing inside the reservation above.
    let commit = || unsafe { XMemVirtualAlloc(at as *mut c_void, PAGE, MEM_COMMIT, 3, PAGE_READWRITE) as usize };
    assert_eq!(commit(), at);
    assert_eq!(ask(at), Vec::<usize>::new());
    // SAFETY: committed read/write above.
    unsafe { ((at + 5 * KPAGE) as *mut u8).write_volatile(1) };
    assert_eq!(commit(), at);
    assert_eq!(ask(at), vec![at + 5 * KPAGE], "the second commit took the write's mark");
    assert!(nativ64_gpu::xmem::recommitted_bytes() - before >= PAGE as u64, "the second commit is counted");
}

/// Every 4 KiB of `[at, at + PAGE)`.
fn whole(at: usize) -> Vec<usize> {
    (0..PAGE / KPAGE).map(|i| at + i * KPAGE).collect()
}

/// (c) A view unmapped to zeros (an unmapped tile) is reported written, every 4 KiB of it, at
/// the next asking: its bytes went from the page's to zeros.
#[test]
fn a_view_unmapped_to_zeros_is_reported_written() {
    adapter();
    let at = reserve();
    let [p, _] = physical_pages();
    write_pages(&[p], 0, &[5u8; 64]).unwrap();
    // SAFETY: XMem's own call on the reservation above.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, 1, &p) }, at as *mut c_void);
    ask(at);
    assert_eq!(ask(at), Vec::<usize>::new(), "RESET took every note");
    // SAFETY: mapped above.
    assert_eq!(unsafe { (at as *const u8).read_volatile() }, 5);
    assert!(unmap_pages(at, 1));
    // SAFETY: fresh zero memory, read/write.
    assert_eq!(unsafe { (at as *const u8).read_volatile() }, 0, "the address shows zeros");
    assert_eq!(ask(at), whole(at), "the unmapped view is not reported written");
    assert_eq!(ask(at), Vec::<usize>::new(), "told once");
    // Written after that, through the zeros: the kernel's answer as for any page.
    // SAFETY: as above.
    unsafe { ((at + 3 * KPAGE) as *mut u8).write_volatile(1) };
    assert_eq!(ask(at), vec![at + 3 * KPAGE]);
}

/// (d) A view of a page the title frees is left showing zeros: reported written, every 4 KiB
/// of it, at the next asking.
#[test]
fn a_view_of_a_freed_page_is_reported_written() {
    adapter();
    let at = reserve();
    let [p, _] = physical_pages();
    write_pages(&[p], 0, &[6u8; 64]).unwrap();
    // SAFETY: XMem's own call on the reservation above.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, 1, &p) }, at as *mut c_void);
    ask(at);
    assert_eq!(ask(at), Vec::<usize>::new(), "RESET took every note");
    // SAFETY: XMem's own call; the page is ours.
    assert_eq!(unsafe { XMemFreePhysicalPages(1, &p) }, 1);
    // SAFETY: fresh zero memory, read/write.
    assert_eq!(unsafe { (at as *const u8).read_volatile() }, 0, "the address shows zeros");
    assert_eq!(ask(at), whole(at), "the freed page's view is not reported written");
    assert_eq!(ask(at), Vec::<usize>::new(), "told once");
}
