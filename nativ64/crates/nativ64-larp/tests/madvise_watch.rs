//! Q5 of the seam spec: what `MADV_DONTNEED` and `MADV_FREE` do to the write marks of pages of a
//! range under larp's shim's write watch (userfaultfd asynchronous write protection, with
//! unpopulated pages protected too, read by `PAGEMAP_SCAN`). larp-gpu drops the content of
//! pages whose textures are on the card (`streamed::give_up`: `DiscardVirtualMemory`, else
//! `VirtualAlloc(MEM_RESET)`, which the shim makes `MADV_FREE`); a mark lost there would leave a
//! stale host copy if anything wrote such a page again, a mark set falsely only costs a copy.
//!
//! Only the shim's write watch is used here, on anonymous private memory as nativ64's table
//! makes it. The answers below are what this machine's kernel (Linux 7.3) does; the test fails
//! if a kernel does otherwise. Not covered: `MADV_FREE` pages the kernel reclaims under memory
//! pressure (they read zeros afterwards).

use std::ffi::c_void;

use win32_linux::writewatch::{register, scan};

const KPAGE: usize = 4096;
const PAGES: usize = 8;

/// `PAGES` pages of anonymous private memory, all written once, then watched (every page
/// unwritten).
fn watched() -> usize {
    // SAFETY: a fresh anonymous mapping.
    let at = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            PAGES * KPAGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    } as usize;
    assert_ne!(at as *mut c_void, libc::MAP_FAILED);
    for i in 0..PAGES {
        write(at + i * KPAGE, 1);
    }
    assert!(register(at, PAGES * KPAGE), "userfaultfd write protection is needed");
    at
}

fn write(at: usize, v: u8) {
    // SAFETY: mapped read/write by the test.
    unsafe { (at as *mut u8).write_volatile(v) };
}

fn read(at: usize) -> u8 {
    // SAFETY: as above.
    unsafe { (at as *const u8).read_volatile() }
}

/// The written pages, by index, with `reset`.
fn written(at: usize, reset: bool) -> Vec<usize> {
    let mut out = Vec::new();
    scan(at, at + PAGES * KPAGE, reset, usize::MAX, &mut out).expect("watched");
    out.into_iter().map(|p| (p - at) / KPAGE).collect()
}

/// Page 0 written and not asked about, pages 1 and 2 not written, pages 0 to 3 given up with
/// `advice`; then page 2 written. What the watch says before and after the second write.
fn case(advice: libc::c_int) -> (Vec<usize>, Vec<usize>, [u8; 2]) {
    let at = watched();
    assert_eq!(written(at, true), Vec::<usize>::new(), "registered: nothing written");
    write(at, 2);
    write(at + 5 * KPAGE, 2);
    // SAFETY: our own mapping.
    assert_eq!(unsafe { libc::madvise(at as *mut c_void, 4 * KPAGE, advice) }, 0);
    let after_advice = written(at, false);
    write(at + 2 * KPAGE, 3);
    let after_write = written(at, true);
    (after_advice, after_write, [read(at), read(at + KPAGE)])
}

#[test]
fn dontneed_marks_its_pages_written_free_keeps_the_marks_and_neither_loses_one() {
    // MADV_DONTNEED: the pages' content goes now (zeros), and every page it gave up is told
    // written, the two never written too (a false mark: one copy too many, harmless). Page 0's
    // write before it, page 5's outside it and page 2's after it are told.
    let (advice, write, bytes) = case(libc::MADV_DONTNEED);
    eprintln!("MADV_DONTNEED: written after it {advice:?}, after a write to page 2 {write:?}, pages 0 and 1 read {bytes:?}");
    assert_eq!(advice, [0, 1, 2, 3, 5]);
    assert_eq!(write, [0, 1, 2, 3, 5]);
    assert_eq!(bytes, [0, 0], "MADV_DONTNEED left the old bytes");
    // MADV_FREE: the content may go later, under memory pressure (here it stays). No mark is
    // set by the advice, none is lost: page 0's before it, page 5's outside it, page 2's after it.
    let (advice, write, bytes) = case(libc::MADV_FREE);
    eprintln!("MADV_FREE: written after it {advice:?}, after a write to page 2 {write:?}, pages 0 and 1 read {bytes:?}");
    assert_eq!(advice, [0, 5]);
    assert_eq!(write, [0, 2, 5]);
    assert_eq!(bytes, [2, 1], "MADV_FREE dropped the bytes without memory pressure");
}
