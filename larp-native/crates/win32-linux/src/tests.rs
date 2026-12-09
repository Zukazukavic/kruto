//! The shim against Win32's documented behaviour, for what the host path
//! leans on.

use std::ffi::c_void;
use std::ptr::null;

use crate::exception::AddVectoredExceptionHandler;
use crate::handles::{CloseHandle, TAG};
use crate::memory::*;
use crate::sync::*;
use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS;
use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS};

const K64: usize = 64 << 10;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_FREE: u32 = 0x10000;
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const MEM_RESERVE_PLACEHOLDER: u32 = 0x40000;
const MEM_REPLACE_PLACEHOLDER: u32 = 0x4000;
const MEM_PRESERVE_PLACEHOLDER: u32 = 0x2;
const PAGE_NOACCESS: u32 = 1;
const PAGE_READONLY: u32 = 2;
const PAGE_READWRITE: u32 = 4;

fn query(at: usize) -> MEMORY_BASIC_INFORMATION {
    // SAFETY: plain data.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a sized out pointer.
    assert_ne!(unsafe { VirtualQuery(at as *const c_void, &mut m, size_of_val(&m)) }, 0);
    m
}

#[test]
fn events_are_tagged_eventfds_that_wait_and_reset() {
    // SAFETY: plain calls on an event of ours.
    unsafe {
        let e = CreateEventW(null(), 0, 0, null());
        assert!(!e.is_null() && e as usize & TAG != 0);
        assert_eq!(WaitForSingleObject(e, 0), WAIT_TIMEOUT);
        // As vkd3d-proton signals it: a write to the descriptor.
        let one = 1u64;
        assert_eq!(libc::write(crate::handles::fd(e), (&raw const one).cast(), 8), 8);
        assert_eq!(WaitForSingleObject(e, 0), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(e, 0), WAIT_TIMEOUT, "auto-reset");
        assert_eq!(SetEvent(e), 1);
        assert_eq!(WaitForSingleObject(e, 1000), WAIT_OBJECT_0);
        assert_eq!(CloseHandle(e), 1);
        assert_eq!(CloseHandle(e), 0);
        let m = CreateEventW(null(), 1, 1, null());
        assert_eq!(WaitForSingleObject(m, 0), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(m, 0), WAIT_OBJECT_0, "manual reset stays set");
        assert_eq!(ResetEvent(m), 1);
        assert_eq!(WaitForSingleObject(m, 10), WAIT_TIMEOUT);
        CloseHandle(m);
    }
}

#[test]
fn reserved_committed_and_free_memory_read_as_on_windows() {
    // SAFETY: memory of the test's own.
    unsafe {
        let p = VirtualAlloc(null(), 4 * K64, MEM_RESERVE, PAGE_NOACCESS) as usize;
        assert!(p != 0 && p.is_multiple_of(K64));
        assert_eq!(query(p).State, MEM_RESERVE);
        let mut old = 0;
        assert_eq!(VirtualProtect(p as *const c_void, 4096, PAGE_READONLY, &mut old), 0, "reserved pages take no protection");
        assert_eq!(VirtualAlloc(p as *const c_void, K64, MEM_COMMIT, PAGE_READWRITE) as usize, p);
        let m = query(p);
        assert_eq!((m.State, m.Protect, m.AllocationBase as usize, m.RegionSize), (MEM_COMMIT, PAGE_READWRITE, p, K64));
        assert_eq!(query(p + K64).AllocationBase as usize, p);
        assert_eq!(VirtualProtect(p as *const c_void, 4096, PAGE_READONLY, &mut old), 1);
        assert_eq!((old, query(p).Protect), (PAGE_READWRITE, PAGE_READONLY));
        assert_eq!(VirtualFree(p as *mut c_void, 0, MEM_RELEASE), 1);
        assert_eq!(query(p).State, MEM_FREE);
    }
}

/// Pages made `PAGE_NOACCESS` by `VirtualProtect` stay committed, as on Windows: queried so
/// (runs cut where reserved pages begin), and protected back; a decommit, a commit, a release
/// make them what those make.
#[test]
fn inaccessible_committed_pages_stay_committed() {
    const MEM_DECOMMIT: u32 = 0x4000;
    // SAFETY: memory of the test's own.
    unsafe {
        let p = VirtualAlloc(null(), 4 * K64, MEM_RESERVE, PAGE_NOACCESS) as usize;
        assert_eq!(VirtualAlloc(p as *const c_void, 3 * K64, MEM_COMMIT, PAGE_READWRITE) as usize, p);
        (p as *mut u8).add(4096).write(7);
        let mut old = 0;
        assert_eq!(VirtualProtect((p + 4096) as *const c_void, 2 * 4096, PAGE_NOACCESS, &mut old), 1);
        let m = query(p + 4096);
        assert_eq!((m.State, m.Protect, m.RegionSize), (MEM_COMMIT, PAGE_NOACCESS, 2 * 4096));
        assert_eq!((query(p).State, query(p).Protect), (MEM_COMMIT, PAGE_READWRITE));
        assert_eq!(query(p + 3 * 4096).Protect, PAGE_READWRITE);
        // Reserved pages are still reserved, and refuse a protection.
        assert_eq!(query(p + 3 * K64).State, MEM_RESERVE);
        assert_eq!(VirtualProtect((p + 3 * K64) as *const c_void, 4096, PAGE_READWRITE, &mut old), 0);
        // Back: the bytes are there.
        assert_eq!(VirtualProtect((p + 4096) as *const c_void, 4096, PAGE_READWRITE, &mut old), 1);
        assert_eq!(old, PAGE_NOACCESS);
        assert_eq!((p as *const u8).add(4096).read(), 7);
        assert_eq!(query(p + 2 * 4096).Protect, PAGE_NOACCESS, "the other page stays so");
        // A decommit makes it reserved; a commit read-write again.
        assert_eq!(VirtualFree((p + 2 * 4096) as *mut c_void, 4096, MEM_DECOMMIT), 1);
        assert_eq!(query(p + 2 * 4096).State, MEM_RESERVE);
        assert_eq!(VirtualProtect((p + 5 * 4096) as *const c_void, 4096, PAGE_NOACCESS, &mut old), 1);
        assert_eq!(VirtualAlloc((p + 5 * 4096) as *const c_void, 4096, MEM_COMMIT, PAGE_READWRITE) as usize, p + 5 * 4096);
        assert_eq!(query(p + 5 * 4096).Protect, PAGE_READWRITE);
        assert_eq!(VirtualProtect((p + 6 * 4096) as *const c_void, 4096, PAGE_NOACCESS, &mut old), 1);
        assert_eq!(VirtualFree(p as *mut c_void, 0, MEM_RELEASE), 1);
        assert_eq!(query(p + 6 * 4096).State, MEM_FREE);
        // A new reservation there is reserved, not inaccessible.
        let q = VirtualAlloc(p as *const c_void, 4 * K64, MEM_RESERVE, PAGE_NOACCESS) as usize;
        if q == p {
            assert_eq!(query(p + 6 * 4096).State, MEM_RESERVE);
            assert_eq!(VirtualFree(p as *mut c_void, 0, MEM_RELEASE), 1);
        }
    }
}

#[test]
fn write_watching_reports_written_pages_once() {
    // SAFETY: memory of the test's own.
    unsafe {
        let p = VirtualAlloc(null(), 16 * 4096, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize;
        assert_ne!(p, 0);
        let ask = |reset: bool| {
            let mut found = [null::<c_void>().cast_mut(); 16];
            let (mut n, mut g) = (16usize, 0u32);
            assert_eq!(GetWriteWatch(u32::from(reset), p as *const c_void, 16 * 4096, found.as_mut_ptr(), &mut n, &mut g), 0);
            found[..n].iter().map(|&a| (a as usize - p) / 4096).collect::<Vec<_>>()
        };
        assert_eq!(ask(true), Vec::<usize>::new());
        ((p + 3 * 4096 + 5) as *mut u8).write_volatile(1);
        ((p + 9 * 4096) as *mut u8).write_volatile(1);
        assert_eq!(ask(false), [3, 9]);
        assert_eq!(ask(true), [3, 9]);
        assert_eq!(ask(true), Vec::<usize>::new(), "reset");
        // The kernel's writes count too.
        let bytes = [7u8; 8];
        assert_eq!(WriteProcessMemory(-1isize as _, (p + 12 * 4096) as *const c_void, bytes.as_ptr().cast(), 8, std::ptr::null_mut()), 1);
        assert_eq!(ask(true), [12]);
        VirtualFree(p as *mut c_void, 0, MEM_RELEASE);
    }
}

/// An asking over a watched mapping and one that is not is refused, and
/// takes no mark: the watched pages written before it are still written
/// after it (the kernel walks, and protects, the first mapping before it
/// comes to the second).
#[test]
fn a_refused_asking_resets_nothing() {
    const K4: usize = 4096;
    // SAFETY: memory of the test's own.
    unsafe {
        let p = libc::mmap(std::ptr::null_mut(), 4 * K64, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) as usize;
        assert_ne!(p as *mut c_void, libc::MAP_FAILED);
        std::ptr::write_bytes(p as *mut u8, 1, 4 * K64);
        // Watched: the first two 64 KiB; the third is a mapping of its own,
        // not watched.
        assert!(crate::writewatch::register(p, 2 * K64));
        ((p + K4 + 8) as *mut u8).write_volatile(2);
        ((p + K64 + 3 * K4) as *mut u8).write_volatile(2);
        let mut found = Vec::new();
        assert!(crate::writewatch::scan(p, p + 3 * K64, true, usize::MAX, &mut found).is_none());
        assert!(found.is_empty());
        // Past a page that is there already, and stopped early: the same.
        found.push(1);
        assert!(crate::writewatch::scan(p, p + 3 * K64, true, usize::MAX, &mut found).is_none());
        assert_eq!(found, [1]);
        found.clear();
        assert!(crate::writewatch::scan(p, p + 2 * K64, true, usize::MAX, &mut found).is_some());
        assert_eq!(found, [p + K4, p + K64 + 3 * K4], "the refused askings took the marks");
        found.clear();
        assert!(crate::writewatch::scan(p, p + 2 * K64, true, usize::MAX, &mut found).is_some());
        assert!(found.is_empty(), "reset");
        crate::writewatch::unregister(p, 2 * K64);
        libc::munmap(p as *mut c_void, 4 * K64);
    }
}

#[test]
fn placeholders_split_and_take_views_of_a_section() {
    // SAFETY: a placeholder and a section of the test's own.
    unsafe {
        let process = -1isize as *mut c_void;
        let hole = VirtualAlloc2(process, null(), 3 * K64, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, std::ptr::null_mut(), 0) as usize;
        assert_ne!(hole, 0);
        let section = CreateFileMappingW(-1isize as _, null(), PAGE_READWRITE, 0, (3 * K64) as u32, null());
        assert!(!section.is_null());
        // The middle block on its own, then the section's block 1 there.
        assert_eq!(VirtualFree((hole + K64) as *mut c_void, K64, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER), 1);
        let view = MapViewOfFile3(section, process, (hole + K64) as *const c_void, K64 as u64, K64, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0);
        assert_eq!(view.Value as usize, hole + K64);
        (view.Value as *mut u32).write(0xC0FFEE);
        let other = MapViewOfFile(section, 2, 0, K64 as u32, K64);
        assert_eq!((other.Value as *const u32).read(), 0xC0FFEE, "another view sees the same page");
        assert_eq!(UnmapViewOfFile(other), 1);
        assert_eq!(UnmapViewOfFile2(process, view, MEM_PRESERVE_PLACEHOLDER), 1);
        assert_eq!(query(hole + K64).State, MEM_RESERVE);
        let again = MapViewOfFile3(section, process, (hole + K64) as *const c_void, K64 as u64, K64, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0);
        assert_eq!((again.Value as *const u32).read(), 0xC0FFEE);
        assert_eq!(UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: again.Value }), 1);
        CloseHandle(section);
        for b in 0..3 {
            if b != 1 {
                assert_eq!(VirtualFree((hole + b * K64) as *mut c_void, 0, MEM_RELEASE), 1);
            }
        }
    }
}

static mut GUARDED: usize = 0;

unsafe extern "system" fn open_on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the record the dispatcher made.
    let r = unsafe { &*(*info).ExceptionRecord };
    // SAFETY: written before the fault.
    let page = unsafe { GUARDED };
    if r.ExceptionCode == 0xC000_0005_u32 as i32 && r.ExceptionInformation[0] == 1 && r.ExceptionInformation[1] / 4096 == page / 4096 {
        let mut old = 0;
        // SAFETY: the test's page.
        unsafe { VirtualProtect(page as *const c_void, 4096, PAGE_READWRITE, &mut old) };
        return -1;
    }
    0
}

#[test]
fn a_vectored_handler_resumes_a_write_to_a_read_only_page() {
    // SAFETY: a page of the test's own, made read-only; the handler gives
    // the write back.
    unsafe {
        let p = VirtualAlloc(null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize;
        GUARDED = p;
        assert!(!AddVectoredExceptionHandler(1, Some(open_on_write)).is_null());
        let mut old = 0;
        VirtualProtect(p as *const c_void, 4096, PAGE_READONLY, &mut old);
        (p as *mut u32).write_volatile(42);
        assert_eq!((p as *const u32).read(), 42);
        assert_eq!(query(p).Protect, PAGE_READWRITE);
        VirtualFree(p as *mut c_void, 0, MEM_RELEASE);
    }
}

#[test]
fn kernel_reads_of_missing_pages_fail_without_a_fault() {
    // SAFETY: a reservation of the test's own, read through the kernel.
    unsafe {
        let p = VirtualAlloc(null(), K64, MEM_RESERVE, PAGE_NOACCESS);
        let mut out = [0u8; 16];
        let mut n = 99;
        assert_eq!(ReadProcessMemory(-1isize as _, p, out.as_mut_ptr().cast(), 16, &mut n), 0);
        assert_eq!(n, 0);
        VirtualFree(p, 0, MEM_RELEASE);
    }
}

/// The host's hooks for this test process, installed once (`install` takes
/// one table per process): the title's events, and commits and decommits
/// of [`HOOKED`] only.
fn test_hooks() {
    static HOOKS: crate::hooks::Hooks = crate::hooks::Hooks {
        set_foreign_event: Some(|h| {
            SET.store(h, Ordering::Relaxed);
            true
        }),
        virtual_query: None,
        virtual_protect: None,
        get_write_watch: None,
        reset_write_watch: None,
        virtual_commit: Some(|at, size, protect| {
            hooked(at)?;
            COMMITS.fetch_add(1, Ordering::Relaxed);
            ASKED.store(size, Ordering::Relaxed);
            // PAGE_EXECUTE_READWRITE: refused, as a host may refuse.
            if protect == 0x40 { Some(Err(crate::ERROR_NOT_ENOUGH_MEMORY)) } else { Some(Ok(())) }
        }),
        virtual_decommit: Some(|at, size| {
            hooked(at)?;
            DECOMMITS.fetch_add(1, Ordering::Relaxed);
            ASKED.store(size, Ordering::Relaxed);
            // One byte: refused.
            if size == 1 { Some(Err(crate::ERROR_INVALID_ADDRESS)) } else { Some(Ok(())) }
        }),
        add_vectored_exception_handler: None,
        title_window: None,
        title_output: None,
        set_window_text: None,
        presenting: None,
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| assert!(crate::hooks::install(&HOOKS)));
}

use std::sync::atomic::{AtomicUsize, Ordering};
/// The last foreign event set.
static SET: AtomicUsize = AtomicUsize::new(0);
/// The range the commit and decommit hooks take: `[start, end)`.
static HOOKED: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static COMMITS: AtomicUsize = AtomicUsize::new(0);
static DECOMMITS: AtomicUsize = AtomicUsize::new(0);
/// The size the last hooked call was given.
static ASKED: AtomicUsize = AtomicUsize::new(0);

/// `Some` for an address the hooks take.
fn hooked(at: usize) -> Option<()> {
    (HOOKED[0].load(Ordering::Relaxed) <= at && at < HOOKED[1].load(Ordering::Relaxed)).then_some(())
}

#[test]
fn a_title_event_goes_to_the_host() {
    test_hooks();
    // A small integer from the host's own handle table.
    assert_eq!(SetEvent(0x1c as *mut c_void), 1);
    assert_eq!(SET.load(Ordering::Relaxed), 0x1c);
    // Ours still go to the eventfd.
    // SAFETY: an event of ours.
    unsafe {
        let e = CreateEventW(null(), 0, 0, null());
        assert_eq!(SetEvent(e), 1);
        assert_eq!(WaitForSingleObject(e, 0), WAIT_OBJECT_0);
        CloseHandle(e);
    }
    assert_eq!(SET.load(Ordering::Relaxed), 0x1c);
}

/// Commits and decommits of memory the host manages go to its hooks and
/// change no protection here; the host's refusal fails the call with its
/// error; other memory is committed and decommitted as before.
#[test]
fn the_host_commits_and_decommits_its_own_memory() {
    test_hooks();
    // Whether the kernel can read the page at `p` (it fails for an
    // inaccessible one, without a fault).
    let readable = |p: *mut c_void| {
        let (mut out, mut n) = ([0u8; 8], 0usize);
        // SAFETY: our buffer; the kernel checks the source.
        unsafe { ReadProcessMemory(-1isize as _, p, out.as_mut_ptr().cast(), 8, &mut n) != 0 }
    };
    // SAFETY: a reservation of ours: page 0 the host's, page 1 not.
    unsafe {
        let p = VirtualAlloc(null(), 2 * PAGE, MEM_RESERVE, PAGE_NOACCESS);
        assert!(!p.is_null());
        let (host, ours) = (p, p.cast::<u8>().add(PAGE).cast::<c_void>());
        HOOKED[1].store(host as usize + PAGE, Ordering::Relaxed);
        HOOKED[0].store(host as usize, Ordering::Relaxed);
        let (commits, decommits) = (COMMITS.load(Ordering::Relaxed), DECOMMITS.load(Ordering::Relaxed));

        // The host's page: the hook commits it (in the test, nothing), so it
        // stays as it was, inaccessible.
        assert_eq!(VirtualAlloc(host.cast::<u8>().add(16).cast(), 100, MEM_COMMIT, PAGE_READWRITE), host);
        assert_eq!((COMMITS.load(Ordering::Relaxed), ASKED.load(Ordering::Relaxed)), (commits + 1, 100));
        assert!(!readable(host));
        // Refused by the host: the call fails with its error.
        assert!(VirtualAlloc(host, PAGE, MEM_COMMIT, 0x40).is_null());
        assert_eq!(crate::GetLastError(), crate::ERROR_NOT_ENOUGH_MEMORY);
        assert_eq!(COMMITS.load(Ordering::Relaxed), commits + 2);
        // Decommitting it goes to the host too and changes nothing here.
        assert_eq!(libc::mprotect(host, PAGE, libc::PROT_READ | libc::PROT_WRITE), 0);
        assert_eq!(VirtualFree(host, PAGE, MEM_DECOMMIT), 1);
        assert_eq!((DECOMMITS.load(Ordering::Relaxed), ASKED.load(Ordering::Relaxed)), (decommits + 1, PAGE));
        assert!(readable(host));
        assert_eq!(VirtualFree(host, 1, MEM_DECOMMIT), 0);
        assert_eq!(crate::GetLastError(), crate::ERROR_INVALID_ADDRESS);

        // Our page: as before, with no hook asked.
        assert_eq!(VirtualAlloc(ours, PAGE, MEM_COMMIT, PAGE_READWRITE), ours);
        assert!(readable(ours));
        assert_eq!(VirtualFree(ours, PAGE, MEM_DECOMMIT), 1);
        assert!(!readable(ours));
        assert_eq!((COMMITS.load(Ordering::Relaxed), DECOMMITS.load(Ordering::Relaxed)), (commits + 2, decommits + 2));

        HOOKED[0].store(0, Ordering::Relaxed);
        HOOKED[1].store(0, Ordering::Relaxed);
        assert_eq!(VirtualFree(p, 0, MEM_RELEASE), 1);
    }
}

/// `WaitOnAddress`: at once when the value differs, at the timeout when
/// nobody wakes it, and at a `WakeByAddressAll` from another thread.
#[test]
fn waits_on_an_address_end_by_value_timeout_or_wake() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static WORD: AtomicU64 = AtomicU64::new(7);
    let at = WORD.as_ptr() as *const c_void;
    let other = 8u64;
    // SAFETY (all): our word and compare values, 8 bytes each.
    unsafe {
        assert_eq!(WaitOnAddress(at, (&raw const other).cast(), 8, INFINITE), 1);
        let same = 7u64;
        let began = std::time::Instant::now();
        assert_eq!(WaitOnAddress(at, (&raw const same).cast(), 8, 50), 0);
        assert!(began.elapsed() >= std::time::Duration::from_millis(45));
        let waker = std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(30));
            WORD.store(9, Ordering::Release);
            WakeByAddressAll(WORD.as_ptr() as *const c_void);
        });
        let began = std::time::Instant::now();
        while WORD.load(Ordering::Acquire) == 7 {
            WaitOnAddress(at, (&raw const same).cast(), 8, 5000);
        }
        assert!(began.elapsed() < std::time::Duration::from_secs(4));
        waker.join().unwrap();
    }
}

/// The program's file, and an address-bounded reservation inside its bounds.
#[test]
fn the_programs_file_and_bounded_reservations() {
    let mut name = [0u16; 512];
    // SAFETY: room for the answer.
    let n = unsafe { crate::library::GetModuleFileNameW(std::ptr::null_mut(), name.as_mut_ptr(), 512) } as usize;
    let path = String::from_utf16_lossy(&name[..n]);
    assert_eq!(std::path::PathBuf::from(&path), std::env::current_exe().unwrap(), "{path}");
    // MEM_ADDRESS_REQUIREMENTS in [4 GiB, 2^37) and its parameter (type 1).
    let bounds = [1usize << 32, (1usize << 37) - 1, 0];
    let parameter = [1u64, bounds.as_ptr() as u64];
    // SAFETY: a fresh reservation; the parameter points at `bounds`.
    let at = unsafe {
        VirtualAlloc2(std::ptr::null_mut(), null(), 4 * K64, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE, parameter.as_ptr() as *mut c_void, 1)
    } as usize;
    assert!(at >= 1 << 32 && at + 4 * K64 <= 1 << 37, "{at:#x}");
    // SAFETY: our committed memory.
    unsafe {
        (at as *mut u8).write(1);
        assert_eq!(VirtualFree(at as *mut c_void, 0, MEM_RELEASE), 1);
    }
}

static mut VECTOR_PAGE: usize = 0;
static mut SEEN_VECTOR: [u8; 32] = [0; 32];

unsafe extern "system" fn vector_on_write(p: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the record and context the shim passes.
    unsafe {
        let c = &*(*p).ContextRecord;
        let at = (*(*p).ExceptionRecord).ExceptionInformation[1];
        if at & !4095 != VECTOR_PAGE {
            return 0;
        }
        let low: [u8; 16] = std::mem::transmute(c.Anonymous.FltSave.XmmRegisters[0]);
        SEEN_VECTOR[..16].copy_from_slice(&low);
        let mut mask = 0u64;
        if crate::exception::GetXStateFeaturesMask(c, &mut mask) != 0 && mask >> 2 & 1 != 0 {
            let mut len = 0;
            let upper = crate::exception::LocateXStateFeature(c, 2, &mut len) as *const [u8; 16];
            if !upper.is_null() && len >= 256 {
                SEEN_VECTOR[16..].copy_from_slice(&upper.read_unaligned());
            }
        }
        let mut old = 0;
        VirtualProtect(VECTOR_PAGE as *const c_void, 4096, PAGE_READWRITE, &mut old);
    }
    -1
}

/// A handler sees the faulting thread's vector registers: the low half of
/// ymm0 in `FltSave`, the upper half through `LocateXStateFeature` (what
/// victory-gpu's store decoder reads).
#[test]
fn a_handler_sees_the_vector_registers() {
    if !std::arch::is_x86_feature_detected!("avx") {
        return;
    }
    let pattern: [u8; 32] = std::array::from_fn(|i| i as u8 + 1);
    // SAFETY: a page of the test's own, read-only until the handler opens
    // it; the store below faults with ymm0 holding `pattern`.
    unsafe {
        let p = VirtualAlloc(null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize;
        VECTOR_PAGE = p;
        assert!(!AddVectoredExceptionHandler(1, Some(vector_on_write)).is_null());
        let mut old = 0;
        VirtualProtect(p as *const c_void, 4096, PAGE_READONLY, &mut old);
        std::arch::asm!(
            "vmovdqu ymm0, [{src}]",
            "mov byte ptr [{dst}], 1",
            "vzeroupper",
            src = in(reg) pattern.as_ptr(),
            dst = in(reg) p,
            out("ymm0") _,
        );
        assert_eq!((p as *const u8).read(), 1);
        assert_eq!((&raw const SEEN_VECTOR).read(), pattern);
        VirtualFree(p as *mut c_void, 0, MEM_RELEASE);
    }
}

/// The layer's key polls (`host/menu.rs`, `host/panel.rs`, `capture.rs`) see
/// the keys the host reports while its window has the keyboard: a held key,
/// a tap between two polls (once), and nothing after the window lost the
/// keyboard. One test: the table is the process's.
#[test]
fn the_hosts_keys_reach_the_layers_polls() {
    use crate::window::{FOREGROUND, GetAsyncKeyState, GetForegroundWindow, GetWindowThreadProcessId, set_foreground, set_key};
    const VK_F1: i32 = 0x70;
    const VK_F3: i32 = 0x72;
    const VK_UP: i32 = 0x26;
    let ours = || {
        let mut process = 0;
        // SAFETY: room for the answer.
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
        process == std::process::id()
    };
    set_foreground(false);
    assert!(GetForegroundWindow().is_null() && !ours());
    set_foreground(true);
    assert_eq!(GetForegroundWindow(), FOREGROUND);
    assert!(ours(), "the window in front is this process's");

    // Held: down at every poll, "pressed since" only at the first.
    set_key(VK_F1 as u8, true);
    assert_eq!(GetAsyncKeyState(VK_F1), i16::MIN | 1);
    assert_eq!(GetAsyncKeyState(VK_F1), i16::MIN);
    set_key(VK_F1 as u8, true); // a repeat
    assert_eq!(GetAsyncKeyState(VK_F1), i16::MIN);
    set_key(VK_F1 as u8, false);
    assert_eq!(GetAsyncKeyState(VK_F1), 0);

    // A tap between two polls reads down once.
    set_key(VK_F3 as u8, true);
    set_key(VK_F3 as u8, false);
    assert!(GetAsyncKeyState(VK_F3) < 0);
    assert_eq!(GetAsyncKeyState(VK_F3), 0);
    assert_eq!(GetAsyncKeyState(-1), 0);
    assert_eq!(GetAsyncKeyState(0x1_0070), 0);

    // The window loses the keyboard: every key is up, a tap not asked about is gone.
    set_key(VK_UP as u8, true);
    set_key(VK_F3 as u8, true);
    set_key(VK_F3 as u8, false);
    set_foreground(false);
    assert!(GetForegroundWindow().is_null() && !ours());
    assert_eq!((GetAsyncKeyState(VK_UP), GetAsyncKeyState(VK_F3)), (0, 0));
    // SAFETY: a null out pointer is allowed.
    assert_eq!(unsafe { GetWindowThreadProcessId(std::ptr::null_mut(), std::ptr::null_mut()) }, 0);
}

/// `SetThreadPriority` is the thread's nice value. Where the process may
/// not set it (no `CAP_SYS_NICE`, `RLIMIT_NICE` too low) the call fails with
/// access denied and the thread stays as it was; it never says yes without
/// the value in place.
#[test]
fn a_threads_priority_is_its_nice_value_or_the_call_fails() {
    use crate::thread::{GetCurrentThread, SetThreadPriority};
    std::thread::spawn(|| {
        // SAFETY: plain system calls on this thread.
        let nice = || unsafe { libc::getpriority(libc::PRIO_PROCESS, libc::gettid() as u32) };
        // Above normal, below normal, normal: -2, 2, 0.
        for (priority, wanted) in [(1, -2), (-1, 2), (0, 0)] {
            let before = nice();
            // SAFETY: this thread's own priority.
            let set = unsafe { SetThreadPriority(GetCurrentThread(), priority) } != 0;
            if set {
                assert_eq!(nice(), wanted);
            } else {
                assert_eq!(crate::GetLastError(), crate::ERROR_ACCESS_DENIED);
                assert_eq!(nice(), before);
                assert!(wanted < before, "a higher nice value is never refused");
            }
        }
        // SAFETY: as above.
        assert_eq!(unsafe { SetThreadPriority(GetCurrentThread(), 7) }, 0);
    })
    .join()
    .unwrap();
}

#[cfg(feature = "diagnostics")]
#[test]
fn async_scan_counts_continuations_and_restored_marks() {
    const P: usize = 4096;
    const LEN: usize = 256 * P;
    // SAFETY: private mapping; the last page remains unwatched to force a
    // refusal *after* at least one 64-region vector has been consumed.
    unsafe {
        let p = libc::mmap(
            std::ptr::null_mut(),
            LEN + P,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        ) as usize;
        assert_ne!(p as *mut c_void, libc::MAP_FAILED);
        assert!(crate::writewatch::register(p, LEN));
        let expected: Vec<_> = (p..p + LEN).step_by(2 * P).collect();
        for &a in &expected {
            (a as *mut u8).write_volatile(1);
        }
        let sample = |end: usize, found: &mut Vec<usize>| {
            let before = crate::writewatch::scan_counts();
            let result = crate::writewatch::scan(p, end, true, usize::MAX, found);
            let after = crate::writewatch::scan_counts();
            (result, std::array::from_fn::<_, 8, _>(|i| after[i] - before[i]))
        };
        let mut found = Vec::new();
        let (r, [calls, scans, cont, refused, restored, parts, undo, walked]) = sample(p + LEN + P, &mut found);
        assert!(r.is_none() && found.is_empty());
        assert_eq!((calls, scans, refused, restored, parts, undo), (1, cont + 1, 1, 1, 128, 128));
        assert!(cont >= 1 && walked > 0 && walked <= LEN as u64);
        let (r, [calls, scans, cont, refused, restored, parts, undo, walked]) = sample(p + LEN, &mut found);
        assert!(r.is_some());
        assert_eq!(found, expected);
        assert_eq!((calls, scans, refused, restored, parts, undo), (1, cont + 1, 0, 0, 128, 0));
        assert!(cont >= 1);
        assert_eq!(walked, LEN as u64);
        crate::writewatch::unregister(p, LEN);
        libc::munmap(p as *mut c_void, LEN + P);
    }
}
