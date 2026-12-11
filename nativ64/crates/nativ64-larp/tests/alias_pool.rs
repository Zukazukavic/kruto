//! The alias pool (seam spec 4.2), with `glue`'s page observer and hooks in place as in a run
//! (no title needed). The title maps the pool's physical pages under a reservation labelled
//! `(0x2040_2000, 0x23, 0x2404)`; larp leaves those views uncommitted, and nativ64's pool file
//! is sparse, so pages mapped and never touched cost nothing. The glue touches every other new
//! view so that the kernel's write watch counts it written; a touch of the pool's views would
//! give the pool file every page of the pool (4 GiB less one 64 KiB page).
//!
//! One test in this binary: it measures the pool file, which every test of a binary shares.

use std::ffi::c_void;

use nativ64_gpu::xmem::{pool_usage, XMemAllocatePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc};
use nativ64_larp::glue::ALIAS_POOL;

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

/// `n` 64 KiB pages of address space with these labels.
fn reserve(n: usize, (kind, flags, protect): (u32, u64, u32)) -> usize {
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    let at = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), n * PAGE, kind, flags, protect) };
    assert!(!at.is_null());
    at as usize
}

fn physical_pages(n: usize) -> Vec<usize> {
    let mut got = n;
    let mut pages = vec![0usize; n];
    // SAFETY: XMem's own call.
    assert_eq!(unsafe { XMemAllocatePhysicalPages(0, &mut got, pages.as_mut_ptr()) }, 1);
    pages
}

fn map(at: usize, pages: &[usize]) {
    // SAFETY: XMem's own call on a reservation of ours.
    assert_eq!(unsafe { XMemMapPhysicalPages(at as *mut c_void, pages.len(), pages.as_ptr()) }, at as *mut c_void);
}

/// `GetWriteWatch(RESET)` of `[at, at + len)`: the 4 KiB pages it names (panics on failure).
fn ask(at: usize, len: usize) -> Vec<usize> {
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
    assert_eq!(answer, 0, "GetWriteWatch of {at:#x} failed");
    found[..count].iter().map(|&p| p as usize).collect()
}

/// Bytes the pool file really holds.
fn held() -> u64 {
    pool_usage().1
}

#[test]
fn views_in_the_alias_pool_are_not_populated_and_others_are() {
    assert!(nativ64_gpu::xmem::set_observer(&nativ64_larp::glue::OBSERVER));
    assert!(win32_linux::hooks::install(&nativ64_larp::glue::HOOKS));
    const N: usize = 64;
    const POOL_PAGES: usize = 0xFFFF;
    let (outstanding, backing) = pool_usage();
    let pool = reserve(POOL_PAGES, ALIAS_POOL);
    let plain = reserve(N, (MEM_RESERVE, 3, PAGE_READWRITE));
    assert!(nativ64_larp::glue::in_pool(pool, N * PAGE) && !nativ64_larp::glue::in_pool(plain, N * PAGE));
    let for_pool = physical_pages(POOL_PAGES);
    assert_eq!(pool_usage(), (outstanding + (POOL_PAGES * PAGE) as u64, backing),
               "allocating the full alias pool should cost slots, not memfd blocks");
    let for_plain = physical_pages(N);

    // 4 MiB of pool pages mapped under the pool's reservation: the file holds no more.
    let before = held();
    let pool = pool + (POOL_PAGES - N) * PAGE;
    map(pool, &for_pool[POOL_PAGES - N..]);
    let after = held();
    eprintln!("pool file: {before} bytes before the pool's views, {after} after");
    assert_eq!(after, before, "the alias pool's views were populated");
    // Not kept as written either: the renderer never reads pool memory.
    assert_eq!(ask(pool, N * PAGE), Vec::<usize>::new());
    assert_eq!(held(), after, "asking about the pool's views populated them");

    // The same outside the pool: every page is touched, the file holds all of it.
    map(plain, &for_plain);
    let then = held();
    eprintln!("pool file: {then} bytes after as many views outside the pool");
    assert_eq!(then - after, (N * PAGE) as u64, "views outside the pool are not touched");
    assert_eq!(ask(plain, N * PAGE).len(), N * PAGE / KPAGE, "a new view outside the pool is all written");

    // The pool's views are memory all the same, and watched: a write is told, page by page.
    // SAFETY: mapped read/write above.
    unsafe { ((pool + 5 * PAGE + 3 * KPAGE) as *mut u8).write_volatile(1) };
    assert_eq!(ask(pool, N * PAGE), vec![pool + 5 * PAGE + 3 * KPAGE]);
    assert!(held() > then && held() - then <= PAGE as u64, "one write gave the file more than its page");
    eprintln!("{}", nativ64_larp::glue::lines()[0]);
}
