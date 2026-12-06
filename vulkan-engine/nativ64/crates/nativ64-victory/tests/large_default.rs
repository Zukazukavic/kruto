//! `XMemAllocDefault` blocks of 1 MiB or more are reservations of their own in nativ64's
//! allocation table (VIctory-NVIDIA PR #1038), told to the page observer: the glue watches them
//! for writes, and victory-gpu asks what changed instead of copying them whole. Before, such a
//! block was a host heap mapping nobody watched, and every question about it was refused (a
//! smaller block still is: the control below).
//!
//! Through `glue::install` as in a run, with the split watch on as the owner plays (unless the
//! environment says otherwise: `NATIV64_VICTORY_ALIAS_SPLIT=0 cargo test --test
//! large_default` runs it off). Every kind of write a title buffer gets must be named: the
//! title's own (here, a store), another host thread's, and the kernel's (a file read into it).
//! Pages nobody wrote must not be.
//!
//! A separate test binary: the observer and the switches are one per process.

use std::ffi::c_void;
use std::io::Write as _;
use std::os::fd::AsRawFd;

use nativ64_gpu::xmem::{XMemAllocDefault, XMemFreeDefault};

const MIB: usize = 1 << 20;
const KPAGE: usize = 4096;
const ALIGNMENT_SHIFT: u64 = 24;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

fn adapter() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("NATIV64_VICTORY_ALIAS_SPLIT").is_none() {
            // SAFETY (of `set_var`): before the glue's first call; std's environment lock
            // orders it with other threads' reads.
            unsafe { std::env::set_var("NATIV64_VICTORY_ALIAS_SPLIT", "1") };
        }
        nativ64_victory::glue::install();
    });
}

/// `GetWriteWatch(RESET)` of `[at, at + len)`: the 4 KiB pages it names, `None` if refused.
fn ask(at: usize, len: usize) -> Option<Vec<usize>> {
    let mut found = vec![std::ptr::null_mut::<c_void>(); len / KPAGE + 2];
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

/// The 4 KiB page holding `at`.
fn page(at: usize) -> usize {
    at & !(KPAGE - 1)
}

#[test]
fn large_default_blocks_are_watched_and_every_write_is_named() {
    adapter();
    for (field, align) in [(0u64, 16usize), (16, 64 << 10), (21, 2 * MIB)] {
        let size = 3 * MIB + 17;
        let attributes = field << ALIGNMENT_SHIFT;
        // SAFETY: XMem's own calls.
        let p = unsafe { XMemAllocDefault(size, attributes) } as usize;
        assert_ne!(p, 0, "field {field}");
        assert_eq!(p % align, 0, "field {field}");
        let info = nativ64::api_ms_win_core_memory::query_table(p).expect("in the allocation table");
        let base = info.allocation_base;
        assert!(base >= 1 << 32 && base + size < 1 << 40, "where 64-bit XMem memory lands: {base:#x}");
        assert_eq!(info.state, 0x1000, "committed");
        let len = (p + size).next_multiple_of(KPAGE) - page(p);
        let from = page(p);

        // Asked, not refused: what was written since the allocation (the block's header).
        assert!(ask(from, len).is_some(), "field {field}: a watched block is answered");
        assert_eq!(ask(from, len), Some(vec![]), "field {field}: nothing written since the reset");

        // The title's store, another thread's, and the kernel's (a file read into the block).
        let (mine, theirs, kernel) = (p + 5, p + MIB + 3, p + 2 * MIB + 100);
        // SAFETY: inside the block.
        unsafe { (mine as *mut u8).write_volatile(1) };
        std::thread::spawn(move || {
            // SAFETY: inside the block, which outlives the thread (joined).
            unsafe { (theirs as *mut u8).write_volatile(2) }
        })
        .join()
        .unwrap();
        let mut file = tempfile();
        file.write_all(&[9u8; 64]).unwrap();
        // SAFETY: 64 bytes inside the block.
        let read = unsafe { libc::pread(file.as_raw_fd(), kernel as *mut c_void, 64, 0) };
        assert_eq!(read, 64, "the kernel wrote the block");
        assert_eq!(ask(from, len), Some(vec![page(mine), page(theirs), page(kernel)]), "field {field}: each write, only them");
        assert_eq!(ask(from, len), Some(vec![]), "field {field}: and nothing after the reset");
        // The last byte too.
        // SAFETY: inside the block.
        unsafe { ((p + size - 1) as *mut u8).write_volatile(3) };
        assert_eq!(ask(from, len), Some(vec![page(p + size - 1)]));

        // SAFETY: XMem's own call on the block above.
        unsafe { XMemFreeDefault(p as *mut c_void, attributes) };
        // (The observer told victory-gpu of the release, as for XMem's other blocks.)
        assert!(nativ64::api_ms_win_core_memory::query_table(p).is_none(), "released");
    }
}

/// The control: a block below 1 MiB is on the host heap, which nobody watches; it is refused
/// (so copied whole), as every large block was before.
#[test]
fn small_default_blocks_stay_on_the_heap_and_are_refused() {
    adapter();
    // SAFETY: XMem's own calls.
    let p = unsafe { XMemAllocDefault(MIB - 4096, 0) } as usize;
    assert_ne!(p, 0);
    assert!(nativ64::api_ms_win_core_memory::query_table(p).is_none(), "on the heap");
    // SAFETY: inside the block.
    unsafe { (p as *mut u8).write_volatile(1) };
    assert_eq!(ask(page(p), 16 * KPAGE), None);
    // SAFETY: XMem's own call.
    unsafe { XMemFreeDefault(p as *mut c_void, 0) };
}

/// A file of our own, in memory (a memfd).
fn tempfile() -> std::fs::File {
    use std::os::fd::FromRawFd;
    // SAFETY: a name of our own; the descriptor is new and owned by the file from here.
    unsafe {
        let fd = libc::memfd_create(c"nativ64-large-default".as_ptr(), libc::MFD_CLOEXEC);
        assert!(fd >= 0);
        std::fs::File::from_raw_fd(fd)
    }
}
