//! What the glue tells of a page the renderer's check (`VICTORY_REFRESH_CHECK=1`) finds stale
//! (`glue::stale_facts`): whether it is a view and of how many, when storage wrote it, when a
//! question about another view asked its page table, what was kept and told for it.
//!
//! A separate test binary: the switch is read once, and the observer is one per process.

use std::ffi::c_void;

use nativ64_gpu::xmem::{write_pages, XMemAllocatePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc};

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;

fn ask(at: usize) -> Vec<usize> {
    let mut found = [std::ptr::null_mut::<c_void>(); PAGE / KPAGE];
    let (mut count, mut granularity) = (found.len(), 0u32);
    // SAFETY: a buffer of `count` entries.
    let answer =
        unsafe { win32_linux::memory::GetWriteWatch(1, at as *const c_void, PAGE, found.as_mut_ptr(), &mut count, &mut granularity) };
    assert_eq!(answer, 0);
    found[..count].iter().map(|&p| p as usize).collect()
}

fn reserve() -> usize {
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    let at = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), PAGE, MEM_RESERVE, 3, PAGE_READWRITE) };
    assert!(!at.is_null());
    at as usize
}

#[test]
fn a_stale_page_is_told_with_its_views_and_writes() {
    // SAFETY: before any other thread of this test binary reads the environment.
    unsafe { std::env::set_var("VICTORY_REFRESH_CHECK", "1") };
    assert!(nativ64_gpu::xmem::set_observer(&nativ64_victory::glue::OBSERVER));
    assert!(win32_linux::hooks::install(&nativ64_victory::glue::HOOKS));
    let (a, b, c) = (reserve(), reserve(), reserve());
    let mut n = 2usize;
    let mut pages = [0usize; 2];
    // SAFETY: XMem's own calls on reservations of ours.
    unsafe {
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        for (at, page) in [(a, &pages[0]), (b, &pages[0]), (c, &pages[1])] {
            assert_eq!(XMemMapPhysicalPages(at as *mut c_void, 1, page), at as *mut c_void);
        }
    }
    let _ = (ask(a), ask(b), ask(c));
    // (Facts are by the microsecond: the views' touches are older than what follows.)
    std::thread::sleep(std::time::Duration::from_millis(2));
    // A write through B, heard at A: B's page table asked by A's question, the write kept for
    // A and told.
    // SAFETY: mapped read/write.
    unsafe { ((b + 2 * KPAGE) as *mut u8).write_volatile(1) };
    assert_eq!(ask(a), vec![a + 2 * KPAGE]);
    let at_a = nativ64_victory::glue::stale_facts(a + 0x100);
    let at_b = nativ64_victory::glue::stale_facts(b);
    eprintln!("A: {at_a}\nB: {at_b}");
    assert!(at_a.starts_with("one of 2 views of its pool page"), "{at_a}");
    assert!(at_a.contains("(for all views)"), "{at_a}");
    assert!(at_a.contains("ms ago (parts 0x0004); told"), "the write through B was kept for A: {at_a}");
    assert!(at_a.contains("ms ago (parts 0x0004); kept for it now 0x0000"), "and told: {at_a}");
    assert!(!at_b.contains("another view's question never"), "A's question asked B's page table: {at_b}");
    assert!(at_b.contains("kept for it now 0x0004"), "B has not heard of its own write yet: {at_b}");
    assert!(at_b.contains("storage write never"), "{at_b}");
    // A storage write into C's page.
    write_pages(&[pages[1]], 5 * KPAGE, &[7u8; 16]).unwrap();
    let at_c = nativ64_victory::glue::stale_facts(c);
    eprintln!("C: {at_c}");
    assert!(at_c.starts_with("the only view of its pool page"), "{at_c}");
    assert!(at_c.contains("ms ago (16 bytes)"), "{at_c}");
    assert!(at_c.contains("1 written by storage within 1 s"), "{at_c}");
    // C unmapped (a tile left unmapped): no view now, and the line says when and why.
    assert!(nativ64_gpu::xmem::unmap_pages(c, 1));
    let gone = nativ64_victory::glue::stale_facts(c);
    eprintln!("C unmapped: {gone}");
    assert!(
        gone.starts_with("not a view of a pool page (zeros since its last view; XMem's table: no view either)"),
        "{gone}"
    );
    assert!(gone.contains("ms ago (a remap); zeros "), "{gone}");
    assert!(gone.contains("1 not a view (1 zeros, 0 remapped, 0 freed, 0 a view in XMem's table)"), "{gone}");
    let plain = Box::new([0u8; 16]);
    let elsewhere = nativ64_victory::glue::stale_facts(plain.as_ptr() as usize);
    assert!(elsewhere.starts_with("not a view of a pool page (never a view;"), "{elsewhere}");
    assert!(elsewhere.contains("changed never (-); zeros never"), "{elsewhere}");
}
