//! A copy of the earlier integration's test, against this crate's glue.
//!
//! Write watching of XMem physical pages mapped at two addresses (no title needed).
//!
//! The title maps some physical pages twice: the intro movie's planes are placed textures at
//! one address while Bink decodes into the same pages through the title's heap at another.
//! The shim's write watch is the kernel's (userfaultfd + `PAGEMAP_SCAN`), which marks the
//! page table of the address written through only. Asked about the texture's address, it
//! answered "nothing written" while the bytes had changed, and victory-gpu kept the first
//! planes for good. On Windows such memory is a view, `GetWriteWatch` fails there, and
//! victory-gpu guards every view of the page instead (`watch.rs`, `protect`); nativ64-gpu's
//! own watch never answers "unchanged" for an aliased range either (`xmem::is_aliased`).
//!
//! The test maps one pool page at A and B and another at C, watches all three as the
//! adapter's page observer does, writes through B, and asks about A: the kernel's answer
//! misses the write; `GetWriteWatch` with the adapter's hooks in place but without its page
//! observer (which tells it the views: `tests/aliases.rs`) fails, so the caller does not take
//! "unchanged" for an answer. C, mapped once, is still answered by the kernel.

use std::ffi::c_void;

use nativ64_gpu::xmem::{XMemAllocatePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc};

const PAGE: usize = 64 << 10;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

/// `GetWriteWatch(RESET)` of `[at, at + PAGE)`: its answer and the pages it names.
fn ask(at: usize) -> (u32, Vec<usize>) {
    let mut found = [std::ptr::null_mut::<c_void>(); 16];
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
    let pages = if answer == 0 { found[..count].iter().map(|&p| p as usize).collect() } else { Vec::new() };
    (answer, pages)
}

/// A 64 KiB reservation for XMem pages.
fn reserve() -> usize {
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    let at = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), PAGE, MEM_RESERVE, 3, PAGE_READWRITE) };
    assert!(!at.is_null());
    at as usize
}

#[test]
fn a_write_through_another_mapping_of_a_page_is_not_taken_for_unchanged() {
    let (a, b, c) = (reserve(), reserve(), reserve());
    let mut n = 2usize;
    let mut pages = [0usize; 2];
    // SAFETY: XMem's own calls, on reservations made above.
    unsafe {
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        for (at, page) in [(a, &pages[0]), (b, &pages[0]), (c, &pages[1])] {
            assert_eq!(XMemMapPhysicalPages(at as *mut c_void, 1, page), at as *mut c_void);
        }
    }
    // Watched as `glue`'s observer watches every remapped range.
    for at in [a, b, c] {
        assert!(win32_linux::writewatch::register(at, PAGE), "userfaultfd write protection is needed");
    }
    assert!(nativ64_gpu::xmem::is_aliased(a, a + PAGE) && !nativ64_gpu::xmem::is_aliased(c, c + PAGE));

    // The miss, in the kernel's own terms: a write through B is in A's bytes, and A's page
    // table says nothing was written.
    // SAFETY: B and C are mapped read/write above.
    unsafe { (b as *mut u8).add(100).write_volatile(7) };
    // SAFETY: A is mapped above.
    assert_eq!(unsafe { (a as *const u8).add(100).read_volatile() }, 7);
    let mut kernel = Vec::new();
    win32_linux::writewatch::scan(a, a + PAGE, false, 16, &mut kernel).expect("A is watched");
    assert!(kernel.is_empty(), "the kernel's watch of A saw the write through B: {kernel:x?}");

    // With the adapter's hooks the question about A (or B) fails: not "unchanged".
    assert!(win32_linux::hooks::install(&nativ64_larp::glue::HOOKS));
    let (answer, found) = ask(a);
    assert_ne!(answer, 0, "GetWriteWatch of A answered {found:x?} although B wrote to its page");
    assert_ne!(ask(b).0, 0);

    // A page mapped once is still answered by the kernel, write and all.
    let (answer, found) = ask(c);
    assert_eq!((answer, found.len()), (0, 0));
    // SAFETY: as above.
    unsafe { (c as *mut u8).add(4096 + 8).write_volatile(1) };
    let (answer, found) = ask(c);
    assert_eq!((answer, found), (0, vec![c + 4096]));
    assert_eq!(ask(c), (0, Vec::new()), "RESET took the note");
}
