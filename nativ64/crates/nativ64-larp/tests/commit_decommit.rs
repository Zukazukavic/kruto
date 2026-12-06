//! larp-gpu's own commits and decommits inside the title's reservations (its pager's arena, the
//! write-combined heap on demand) through larp's win32-linux shim, with `glue`'s hooks and page
//! observer in place as in a run (no title needed): nativ64's allocation table follows them
//! (`VirtualQuery` would answer "reserved" for committed arena pages otherwise, seam spec A7),
//! and a page decommitted, committed again and written is reported written (A8, Q4). Memory
//! outside the table is the shim's own, as before.
//!
//! Ignored: the cost of a decommit and commit of 64 KiB, 10,000 times (Q4).

use std::ffi::c_void;
use std::sync::Once;

use nativ64::api_ms_win_core_memory::query_table;
use nativ64_gpu::xmem::XMemVirtualAlloc;
use win32_linux::memory::{GetWriteWatch, VirtualAlloc, VirtualFree, VirtualQuery};
use windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION;

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
const PAGE_READWRITE: u32 = 0x04;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

fn adapter() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        assert!(nativ64_larp::glue::observe_title_memory());
        assert!(win32_linux::hooks::install(&nativ64_larp::glue::HOOKS));
    });
}

/// An XMem reservation of `n` 64 KiB pages, as larp's pager makes its arena
/// (`XMemVirtualAlloc(null, size, MEM_RESERVE, 0x21, PAGE_READWRITE)`): watched by the glue.
fn reserve(n: usize) -> usize {
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    let at = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), n * PAGE, MEM_RESERVE, 0x21, PAGE_READWRITE) };
    assert!(!at.is_null());
    at as usize
}

/// larp-gpu's `VirtualAlloc(at, len, MEM_COMMIT, PAGE_READWRITE)`.
fn commit(at: usize, len: usize) {
    // SAFETY: the shim's VirtualAlloc on a reservation of ours.
    let got = unsafe { VirtualAlloc(at as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) };
    assert_eq!(got as usize, at & !(KPAGE - 1), "commit of {at:#x}+{len:#x}");
}

/// larp-gpu's `VirtualFree(at, len, MEM_DECOMMIT)`.
fn decommit(at: usize, len: usize) {
    // SAFETY: the shim's VirtualFree on a reservation of ours.
    assert_eq!(unsafe { VirtualFree(at as *mut c_void, len, MEM_DECOMMIT) }, 1, "decommit of {at:#x}+{len:#x}");
}

/// The table's state and size of the run at `at`.
fn state(at: usize) -> (u32, usize) {
    let i = query_table(at).expect("in the table");
    (i.state, i.size)
}

/// `VirtualQuery` through the shim: state and protection.
fn shim_query(at: usize) -> (u32, u32) {
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: room for the answer.
    let n = unsafe { VirtualQuery(at as *const c_void, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) };
    assert_ne!(n, 0);
    (m.State, m.Protect)
}

fn write(at: usize) {
    // SAFETY: committed read/write by the test.
    unsafe { (at as *mut u8).write_volatile(1) };
}

/// `GetWriteWatch(RESET)` of `[at, at + PAGE)`: the 4 KiB pages it names (panics on failure).
fn ask(at: usize) -> Vec<usize> {
    let mut found = [std::ptr::null_mut::<c_void>(); PAGE / KPAGE];
    let mut count = found.len();
    let mut granularity = 0u32;
    // SAFETY: a buffer of `count` entries.
    let answer = unsafe {
        GetWriteWatch(WRITE_WATCH_FLAG_RESET, at as *const c_void, PAGE, found.as_mut_ptr(), &mut count, &mut granularity)
    };
    assert_eq!(answer, 0, "GetWriteWatch of {at:#x} failed");
    found[..count].iter().map(|&p| p as usize).collect()
}

fn whole(at: usize) -> Vec<usize> {
    (0..PAGE / KPAGE).map(|i| at + i * KPAGE).collect()
}

#[test]
fn commits_and_decommits_through_the_shim_change_the_table() {
    adapter();
    let at = reserve(2);
    assert_eq!(state(at), (MEM_RESERVE, 2 * PAGE));
    commit(at, PAGE);
    assert_eq!(state(at), (MEM_COMMIT, PAGE));
    assert_eq!(state(at + PAGE).0, MEM_RESERVE);
    assert_eq!(shim_query(at), (MEM_COMMIT, PAGE_READWRITE), "the shim's VirtualQuery answers from the table");
    write(at + 100);
    decommit(at, PAGE);
    assert_eq!(state(at), (MEM_RESERVE, 2 * PAGE));
    assert_eq!(shim_query(at).0, MEM_RESERVE);
    // Part of a page, as Win32 rounds it: the 4 KiB pages it touches.
    commit(at + KPAGE + 10, KPAGE);
    assert_eq!(state(at).0, MEM_RESERVE);
    assert_eq!(state(at + KPAGE), (MEM_COMMIT, 2 * KPAGE));
    // SAFETY: committed above.
    assert_eq!(unsafe { ((at + KPAGE) as *const u8).read_volatile() }, 0, "the decommit left zeros");
    decommit(at + KPAGE, 2 * KPAGE);
    assert_eq!(state(at), (MEM_RESERVE, 2 * PAGE));

    // Memory the table does not hold is the shim's, as before.
    // SAFETY: the shim's own reservation and commit.
    let own = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
    assert!(own != 0 && query_table(own).is_none());
    commit(own, PAGE);
    write(own + 8);
    decommit(own, PAGE);
    assert!(query_table(own).is_none());
}

/// Q4: a page of the arena given back and handed out again is seen written: the decommit hook
/// registers the fresh mapping again and keeps it as written for the first question once
/// committed (its zeros are new bytes to a host copy), and a write after that is the kernel's
/// answer as for any page.
#[test]
fn a_decommitted_page_committed_and_written_again_is_reported_written() {
    adapter();
    let at = reserve(1);
    commit(at, PAGE);
    ask(at);
    assert_eq!(ask(at), Vec::<usize>::new(), "RESET took every note");
    write(at + 3 * KPAGE);
    assert_eq!(ask(at), vec![at + 3 * KPAGE]);

    // Given back and handed out again, then written: the question finds it (all of the page:
    // its zeros are news too).
    decommit(at, PAGE);
    commit(at, PAGE);
    write(at + 7 * KPAGE);
    let told = ask(at);
    assert!(told.contains(&(at + 7 * KPAGE)), "the write after the commit is not reported: {told:x?}");
    assert_eq!(told, whole(at));
    assert_eq!(ask(at), Vec::<usize>::new(), "told once");
    // After that, the kernel's answer.
    write(at + 2 * KPAGE);
    assert_eq!(ask(at), vec![at + 2 * KPAGE]);

    // Asked between the commit and the write: the zeros, then the write.
    decommit(at, PAGE);
    commit(at, PAGE);
    assert_eq!(ask(at), whole(at));
    write(at + 9 * KPAGE);
    assert_eq!(ask(at), vec![at + 9 * KPAGE], "the write after a question about the new zeros is lost");
}

/// Q4's cost: 10,000 cycles of a decommit and a commit of 64 KiB through the shim, and the same
/// with a write and a question each (ignored: a measurement).
#[test]
#[ignore]
fn decommit_and_commit_cost() {
    adapter();
    const CYCLES: u32 = 10_000;
    let at = reserve(1);
    commit(at, PAGE);
    ask(at);
    let t = std::time::Instant::now();
    for _ in 0..CYCLES {
        decommit(at, PAGE);
        commit(at, PAGE);
    }
    let bare = t.elapsed();
    let t = std::time::Instant::now();
    for i in 0..CYCLES as usize {
        decommit(at, PAGE);
        commit(at, PAGE);
        write(at + (i % 16) * KPAGE);
        assert_eq!(ask(at).len(), PAGE / KPAGE);
    }
    let asked = t.elapsed();
    println!(
        "{CYCLES} cycles on 64 KiB: decommit + commit {:.2} us each ({:.1} ms in all); with a write and a \
         question each {:.2} us ({:.1} ms)",
        bare.as_secs_f64() * 1e6 / f64::from(CYCLES),
        bare.as_secs_f64() * 1e3,
        asked.as_secs_f64() * 1e6 / f64::from(CYCLES),
        asked.as_secs_f64() * 1e3,
    );
}
