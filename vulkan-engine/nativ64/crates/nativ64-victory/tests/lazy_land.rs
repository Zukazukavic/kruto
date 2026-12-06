//! What victory-gpu's lazy landing (`VICTORY_LAZY_LAND=1`, VIctory-NVIDIA PR #1184) needs of the
//! runtime, on real memory as in a run (an `XMemAllocDefault` block of its own, `glue::install`,
//! the split watch on unless the environment says otherwise): a copy in the card's memory may
//! keep what shaders wrote and leave the title's pages inaccessible ("ahead") until something
//! touches them. Every way title memory is touched must then see the card's bytes:
//!
//! - a read or write by the title's thread or any host thread faults, and victory-gpu's handler
//!   (through the shim's, in front of nativ64's) lands the page before the access goes on;
//! - the kernel does not fault: a file read into the page (`ReadFile`, the kernel write hook)
//!   and a file write from it (`WriteFile`, the read hook) land it first. Without that the
//!   system call fails with `EFAULT`: shown on the same pages with the raw calls;
//! - the title's own `VirtualProtect` of the page lands it first (the protect hook);
//! - the write watch still names what is written after a landing, and a freed block keeps no
//!   inaccessible page.
//!
//! A separate test binary: the switches are read once a process.

use std::ffi::c_void;
use std::sync::Mutex;

use nativ64_gpu::xmem::{XMemAllocDefault, XMemFreeDefault};

const MIB: usize = 1 << 20;
const PAGE: usize = 4096;
const ALIGNMENT_SHIFT: u64 = 24;
const WRITE_WATCH_FLAG_RESET: u32 = 1;
/// What a lazy copy here covers: 16 pieces of 64 KiB (the least it takes is 1 MiB).
const LEN: usize = MIB;

fn adapter() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY (of `set_var`): before the glue's and the renderer's first calls.
        unsafe {
            std::env::set_var("VICTORY_LAZY_LAND", "1");
            // The title's files are written under it (nativ64's write directory): ours.
            std::env::set_var("XDG_DATA_HOME", env!("CARGO_TARGET_TMPDIR"));
            if std::env::var_os("NATIV64_VICTORY_ALIAS_SPLIT").is_none() {
                std::env::set_var("NATIV64_VICTORY_ALIAS_SPLIT", "1");
            }
        }
        nativ64_victory::glue::install();
    });
}

/// One test at a time: the lazy copies' slots are the process's.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static S: Mutex<()> = Mutex::new(());
    S.lock().unwrap_or_else(|e| e.into_inner())
}

/// What title memory holds at first, and what the card wrote (every page differs).
fn title_byte(i: usize) -> u8 {
    (i * 7 + 3) as u8
}

fn card_byte(i: usize) -> u8 {
    title_byte(i) ^ 0x5a
}

/// An `XMemAllocDefault` block (64 KiB aligned) of `LEN` and 1 MiB, its first `LEN` bytes
/// filled, every page of them held ahead by a lazy copy with the card's bytes.
fn block_ahead() -> usize {
    // SAFETY: XMem's own call.
    let p = unsafe { XMemAllocDefault(LEN + MIB, 16 << ALIGNMENT_SHIFT) } as usize;
    assert_ne!(p, 0);
    assert!(victory_gpu::title_memory_is_private(p, LEN + MIB), "the runtime told the block private");
    for i in 0..LEN {
        // SAFETY: inside the block.
        unsafe { ((p + i) as *mut u8).write(title_byte(i)) };
    }
    let card: Vec<u8> = (0..LEN).map(card_byte).collect();
    assert_eq!(victory_gpu::title_memory_lazy_test(p, &card), LEN, "every page ahead");
    assert_eq!(victory_gpu::title_memory_ahead(p, LEN), LEN / PAGE);
    p
}

/// Page `k` of the block holds the card's bytes, read without faulting it in again.
fn page_is_the_cards(p: usize, k: usize) -> bool {
    let mut got = vec![0u8; PAGE];
    // SAFETY: `got` is ours; the page is accessible (asked after it landed).
    unsafe { std::ptr::copy_nonoverlapping((p + k * PAGE) as *const u8, got.as_mut_ptr(), PAGE) };
    got.iter().enumerate().all(|(i, &b)| b == card_byte(k * PAGE + i))
}

fn ask(at: usize, len: usize) -> Option<Vec<usize>> {
    let mut found = vec![std::ptr::null_mut::<c_void>(); len / PAGE + 2];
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

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// A file of the test's own, made through nativ64's `CreateFileW` (in its write directory,
/// under the target directory) for reading and writing and holding `bytes`, and its host path.
fn file(name: &str, bytes: &[u8]) -> (usize, std::path::PathBuf) {
    let name = format!("lazy-land-{}-{name}", std::process::id());
    let mut n = 0u32;
    // SAFETY: nativ64's own calls with a valid path and a buffer of ours.
    let h = unsafe {
        let h = nativ64::api_ms_win_core_file::CreateFileW(wide(&name).as_ptr(), 0xC000_0000, 1, std::ptr::null(), 2, 0, 0);
        assert_ne!(h, usize::MAX);
        assert_eq!(nativ64::api_ms_win_core_file::WriteFile(h, bytes.as_ptr(), bytes.len() as u32, &mut n, std::ptr::null()), 1);
        assert_eq!(nativ64::api_ms_win_core_file::SetFilePointerEx(h, 0, std::ptr::null_mut(), 0), 1);
        h
    };
    let path = nativ64::paths::map_write_path(&name).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    (h, path)
}

#[test]
fn the_titles_threads_and_ours_fault_the_cards_bytes_in() {
    adapter();
    let _s = serial();
    let p = block_ahead();
    // The title's thread (this one) reads a byte: the whole page lands.
    // SAFETY: inside the block; the fault is the lazy copy's.
    let read = unsafe { ((p + 3 * PAGE + 10) as *const u8).read_volatile() };
    assert_eq!(read, card_byte(3 * PAGE + 10));
    assert!(page_is_the_cards(p, 3));
    // A write lands the page first, then goes in.
    // SAFETY: as above.
    unsafe { ((p + 4 * PAGE + 1) as *mut u8).write_volatile(0xee) };
    // SAFETY: the page is accessible now.
    assert_eq!(unsafe { ((p + 4 * PAGE) as *const u8).read() }, card_byte(4 * PAGE));
    // SAFETY: as above.
    assert_eq!(unsafe { ((p + 4 * PAGE + 1) as *const u8).read() }, 0xee);
    // A host thread (no TEB, as the storage worker's), read and write.
    std::thread::spawn(move || {
        // SAFETY: inside the block, which outlives the thread (joined).
        unsafe {
            assert_eq!(((p + 5 * PAGE + 99) as *const u8).read_volatile(), card_byte(5 * PAGE + 99));
            ((p + 6 * PAGE) as *mut u8).write_volatile(1);
        }
    })
    .join()
    .unwrap();
    assert!(page_is_the_cards(p, 5));
    assert_eq!(victory_gpu::title_memory_ahead(p, LEN), LEN / PAGE - 4);
    // SAFETY: XMem's own call.
    unsafe { XMemFreeDefault(p as *mut c_void, 16 << ALIGNMENT_SHIFT) };
}

#[test]
fn the_kernels_file_reads_and_writes_land_the_pages_first() {
    adapter();
    let _s = serial();
    let p = block_ahead();
    let (h, path) = file("rw", &[0x77; 64]);
    use std::os::fd::AsRawFd;
    let fd = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
    // The control: the kernel does not fault on a page ahead, it fails.
    // SAFETY: 64 bytes inside the block (inaccessible) and an open file.
    let raw = unsafe { libc::pread(fd.as_raw_fd(), (p + 7 * PAGE + 100) as *mut c_void, 64, 0) };
    assert_eq!((raw, std::io::Error::last_os_error().raw_os_error()), (-1, Some(libc::EFAULT)), "a raw read into a page ahead");
    // SAFETY: as above.
    let raw = unsafe { libc::pwrite(fd.as_raw_fd(), (p + 9 * PAGE) as *const c_void, 64, 0) };
    assert_eq!((raw, std::io::Error::last_os_error().raw_os_error()), (-1, Some(libc::EFAULT)), "a raw write from a page ahead");
    assert_eq!(victory_gpu::title_memory_ahead(p, LEN), LEN / PAGE, "neither landed anything");

    // The title's ReadFile into page 7: the page lands first, then takes the file's bytes.
    let mut n = 0u32;
    // SAFETY: nativ64's own call; 64 bytes inside the block.
    assert_eq!(unsafe { nativ64::api_ms_win_core_file::ReadFile(h, (p + 7 * PAGE + 100) as *mut u8, 64, &mut n, std::ptr::null()) }, 1);
    assert_eq!(n, 64);
    let mut page = vec![0u8; PAGE];
    // SAFETY: page 7 is accessible now.
    unsafe { std::ptr::copy_nonoverlapping((p + 7 * PAGE) as *const u8, page.as_mut_ptr(), PAGE) };
    assert!(page[100..164].iter().all(|&b| b == 0x77), "the file's bytes");
    assert!((0..100).chain(164..PAGE).all(|i| page[i] == card_byte(7 * PAGE + i)), "the card's around them");

    // The title's WriteFile from page 9: the file gets the card's bytes.
    // SAFETY: nativ64's own calls; 256 bytes inside the block.
    unsafe {
        assert_eq!(nativ64::api_ms_win_core_file::SetFilePointerEx(h, 0, std::ptr::null_mut(), 0), 1);
        assert_eq!(nativ64::api_ms_win_core_file::WriteFile(h, (p + 9 * PAGE) as *const u8, 256, &mut n, std::ptr::null()), 1);
    }
    assert_eq!(n, 256);
    let written = std::fs::read(&path).unwrap();
    assert!((0..256).all(|i| written[i] == card_byte(9 * PAGE + i)), "the card's bytes went to the file");
    assert!(page_is_the_cards(p, 9));
    assert_eq!(victory_gpu::title_memory_ahead(p, LEN), LEN / PAGE - 2);
    nativ64::handles::close_handle(h);
    std::fs::remove_file(&path).unwrap();
    // SAFETY: XMem's own call.
    unsafe { XMemFreeDefault(p as *mut c_void, 16 << ALIGNMENT_SHIFT) };
}

#[test]
fn the_titles_protection_change_lands_the_page_first() {
    adapter();
    let _s = serial();
    let p = block_ahead();
    let mut old = 0;
    // SAFETY: the title's own call on memory of the block.
    assert_eq!(unsafe { nativ64::api_ms_win_core_memory::VirtualProtect(p + 11 * PAGE + 5, 1, 0x02, &mut old) }, 1);
    // Read-only now, with the card's bytes (not the older ones the title memory held).
    assert!(page_is_the_cards(p, 11));
    assert_eq!(nativ64::api_ms_win_core_memory::query_table(p + 11 * PAGE).unwrap().protect, 0x02);
    // SAFETY: as above.
    assert_eq!(unsafe { nativ64::api_ms_win_core_memory::VirtualProtect(p + 11 * PAGE, 1, 0x04, &mut old) }, 1);
    assert_eq!(victory_gpu::title_memory_ahead(p, LEN), LEN / PAGE - 1);
    // SAFETY: XMem's own call.
    unsafe { XMemFreeDefault(p as *mut c_void, 16 << ALIGNMENT_SHIFT) };
}

#[test]
fn the_write_watch_names_writes_after_a_landing_and_a_free_leaves_nothing_inaccessible() {
    adapter();
    let _s = serial();
    let p = block_ahead();
    // Asked and reset: from here on only what is written now.
    assert!(ask(p, LEN).is_some());
    // A landing on demand writes title memory: named (a refresh then takes the card's bytes,
    // which the copy holds already).
    // SAFETY: inside the block.
    let _ = unsafe { ((p + 13 * PAGE) as *const u8).read_volatile() };
    assert_eq!(ask(p, LEN), Some(vec![p + 13 * PAGE]));
    // The title's later store to the landed page: named, so the watch is still on there after
    // the page went inaccessible and back.
    // SAFETY: as above.
    unsafe { ((p + 13 * PAGE + 8) as *mut u8).write_volatile(2) };
    assert_eq!(ask(p, LEN), Some(vec![p + 13 * PAGE]));
    // A store to a page ahead: landed, then stored, named once.
    // SAFETY: as above.
    unsafe { ((p + 15 * PAGE + 8) as *mut u8).write_volatile(3) };
    assert_eq!(ask(p, LEN), Some(vec![p + 15 * PAGE]));
    assert_eq!(ask(p, LEN), Some(vec![]), "nothing else");

    // Freed with its pages ahead: no inaccessible page is left for the next memory there.
    // SAFETY: XMem's own call.
    unsafe { XMemFreeDefault(p as *mut c_void, 16 << ALIGNMENT_SHIFT) };
    assert_eq!(victory_gpu::title_memory_ahead(p, LEN), 0);
    assert!(!victory_gpu::title_memory_is_private(p, LEN));
    // SAFETY: XMem's own calls.
    let q = unsafe { XMemAllocDefault(LEN + MIB, 16 << ALIGNMENT_SHIFT) } as usize;
    assert_ne!(q, 0);
    for k in 0..LEN / PAGE {
        // SAFETY: inside the new block; no fault (a fault on a page with no lazy copy ends the test).
        unsafe { ((q + k * PAGE) as *mut u8).write_volatile(1) };
    }
    // SAFETY: as above.
    unsafe { XMemFreeDefault(q as *mut c_void, 16 << ALIGNMENT_SHIFT) };
}
