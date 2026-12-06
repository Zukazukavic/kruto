//! The split write watch (`NATIV64_VICTORY_ALIAS_SPLIT=1`, `crate::split` in the glue) on a
//! real memfd pool with real views, through `glue::install` as in a run (the shim's fault
//! handlers, then the split watch's SIGBUS handler in front), no title and no card: a write
//! through any view of a page shown at several addresses is told at every view, once to each;
//! a write racing a question is never lost; a page that gains its second view keeps what was
//! written before; an announced kernel write into a protected view succeeds and is told; a
//! page opened by a write is protected again by a question; a question never takes the mark of
//! a neighbouring page of the shim's watch.
//!
//! A separate test binary: the switch is read once a process, and set here before the glue's
//! first call (unless the environment sets it: the benchmark's children). The existing alias
//! tests run with the switch on as `NATIV64_VICTORY_ALIAS_SPLIT=1 cargo test --test aliases
//! --test alias_model ...`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex};

use nativ64_gpu::xmem::{
    write_pages, XMemAllocatePhysicalPages, XMemFreePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc,
};

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

fn split_on() -> bool {
    std::env::var_os("NATIV64_VICTORY_ALIAS_SPLIT").is_some_and(|v| v == "1")
}

/// The glue as in a run, with the split switch on unless the environment says otherwise.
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

/// Held by each test: some check the process's counts (faults, moves), which the others' writes
/// would change.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static S: Mutex<()> = Mutex::new(());
    S.lock().unwrap_or_else(|e| e.into_inner())
}

/// A count of the glue's write-watch line: the number just before `label`.
fn stat(label: &str) -> u64 {
    let line = nativ64_victory::glue::write_watch_line();
    let at = line.find(label).unwrap_or_else(|| panic!("no {label:?} in {line}"));
    let digits: String = line[..at].chars().rev().take_while(|c| c.is_ascii_digit()).collect();
    digits.chars().rev().collect::<String>().parse().unwrap_or_else(|_| panic!("no count before {label:?} in {line}"))
}

/// `GetWriteWatch` of `[at, at + len)` with room for `room` answers: the 4 KiB pages it names,
/// `None` if refused.
fn ask_room(at: usize, len: usize, reset: bool, room: usize) -> Option<Vec<usize>> {
    let mut found = vec![std::ptr::null_mut::<c_void>(); room.max(1)];
    let mut count = room;
    let mut granularity = 0u32;
    // SAFETY: a buffer of at least `count` entries.
    let answer = unsafe {
        win32_linux::memory::GetWriteWatch(
            if reset { WRITE_WATCH_FLAG_RESET } else { 0 },
            at as *const c_void,
            len,
            found.as_mut_ptr(),
            &mut count,
            &mut granularity,
        )
    };
    (answer == 0).then(|| found[..count].iter().map(|&p| p as usize).collect())
}

fn ask_range(at: usize, len: usize, reset: bool) -> Option<Vec<usize>> {
    ask_room(at, len, reset, len / KPAGE + 1)
}

fn ask(at: usize) -> Vec<usize> {
    ask_range(at, PAGE, true).unwrap_or_else(|| panic!("GetWriteWatch of {at:#x} failed"))
}

fn reserve(n: usize) -> usize {
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    let at = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), n * PAGE, MEM_RESERVE, 3, PAGE_READWRITE) };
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

fn write(at: usize, value: u8) {
    // SAFETY: mapped read/write by the test.
    unsafe { (at as *mut u8).write_volatile(value) };
}

fn read(at: usize) -> u8 {
    // SAFETY: mapped by the test.
    unsafe { (at as *const u8).read_volatile() }
}

fn parts(at: usize, k: &[usize]) -> Vec<usize> {
    k.iter().map(|&k| at + k * KPAGE).collect()
}

/// A memfd holding `bytes`.
fn file_with(bytes: &[u8]) -> i32 {
    // SAFETY: plain system calls on a descriptor of our own.
    unsafe {
        let fd = libc::memfd_create(c"split-test".as_ptr(), libc::MFD_CLOEXEC);
        assert!(fd >= 0);
        assert_eq!(libc::pwrite(fd, bytes.as_ptr().cast(), bytes.len(), 0), bytes.len() as isize);
        fd
    }
}

#[test]
fn a_write_through_b_is_told_at_a_and_again_at_b() {
    let _serial = serial();
    adapter();
    assert!(nativ64_victory::glue::write_watch_line().contains("NATIV64_VICTORY_ALIAS_SPLIT=1"));
    let (a, b, c) = (reserve(1), reserve(1), reserve(1));
    let p = physical_pages(2);
    map(a, &[p[0]]);
    map(b, &[p[0]]);
    map(c, &[p[1]]);
    // A new view is all written, at every view of its page.
    for at in [a, b, c] {
        assert_eq!(ask(at).len(), PAGE / KPAGE);
        assert_eq!(ask(at), Vec::<usize>::new(), "RESET took every mark");
    }
    let faults = stat(" write faults taken");
    write(b + 5 * KPAGE + 1, 7);
    assert_eq!(read(a + 5 * KPAGE + 1), 7);
    assert!(stat(" write faults taken") > faults, "the write through B did not fault");
    assert_eq!(ask(a), parts(a, &[5]), "the write through B is not told at A");
    assert_eq!(ask(a), Vec::<usize>::new());
    assert_eq!(ask(b), parts(b, &[5]), "the write through B is not told at B");
    assert_eq!(ask(b), Vec::<usize>::new());
    // Without RESET it is told and stays.
    write(a + 9 * KPAGE, 1);
    assert_eq!(ask_range(b, PAGE, false).unwrap(), parts(b, &[9]));
    assert_eq!(ask_range(b, PAGE, false).unwrap(), parts(b, &[9]));
    assert_eq!(ask(b), parts(b, &[9]));
    assert_eq!(ask(a), parts(a, &[9]));
    // Part of a page: only what is asked for is told, the rest stays for later.
    write(b + KPAGE, 1);
    write(b + 12 * KPAGE, 1);
    assert_eq!(ask_range(a, 8 * KPAGE, true).unwrap(), parts(a, &[1]));
    assert_eq!(ask(a), parts(a, &[12]));
    assert_eq!(ask(b), parts(b, &[1, 12]));
    // A page mapped once is the kernel's answer.
    write(c + 3 * KPAGE, 1);
    assert_eq!(ask(c), parts(c, &[3]));
    assert_eq!(ask(c), Vec::<usize>::new());
    // A storage write through the pool file is told at both views, without a fault.
    let faults = stat(" write faults taken");
    write_pages(&[p[0]], 6 * KPAGE + 100, &[9u8; 8]).unwrap();
    assert_eq!(ask(a), parts(a, &[6]));
    assert_eq!(ask(b), parts(b, &[6]));
    assert_eq!(stat(" write faults taken"), faults);
}

/// A page shown once that gains a second view moves to the split watch: what was written
/// through it before is told at both views after.
#[test]
fn a_page_gaining_a_second_view_keeps_the_marks_made_before() {
    let _serial = serial();
    adapter();
    let a = reserve(1);
    let p = physical_pages(1);
    map(a, &p);
    let _ = ask(a);
    write(a + 3 * KPAGE, 1);
    write(a + 7 * KPAGE, 1);
    let moved = stat(" pages of 64 KiB moved to it");
    let b = reserve(1);
    map(b, &p);
    assert!(stat(" pages of 64 KiB moved to it") >= moved + 2, "both views move");
    let told = ask(a);
    assert!(
        told.contains(&(a + 3 * KPAGE)) && told.contains(&(a + 7 * KPAGE)),
        "the writes through A before it gained a second view are lost: {told:x?}"
    );
    let told = ask(b);
    assert!(told.contains(&(b + 3 * KPAGE)) && told.contains(&(b + 7 * KPAGE)), "not told at B: {told:x?}");
    // And A is on the split watch now.
    write(a + 2 * KPAGE, 1);
    assert_eq!(ask(b), parts(b, &[2]));
    assert_eq!(ask(a), parts(a, &[2]));
}

/// A kernel write (`pread`) into a protected view fails with EFAULT unless announced; announced
/// (`nativ64::kernel_write`, the glue's hook) it succeeds and is told at every view.
#[test]
fn an_announced_kernel_write_into_a_protected_view_succeeds_and_is_told() {
    let _serial = serial();
    adapter();
    let (a, b) = (reserve(1), reserve(1));
    let p = physical_pages(1);
    map(a, &p);
    map(b, &p);
    let _ = (ask(a), ask(b));
    let fd = file_with(&[0x5a; 3 * KPAGE]);
    let dst = b + 2 * KPAGE + 100;
    // SAFETY (pread, syscall): into mapped memory of ours.
    let unannounced = unsafe { libc::pread(fd, dst as *mut c_void, 8000, 0) };
    let errno = std::io::Error::last_os_error().raw_os_error();
    assert_eq!((unannounced, errno), (-1, Some(libc::EFAULT)), "the hazard is not there to test");
    let got = nativ64::kernel_write::around(dst, 8000, || unsafe { libc::pread(fd, dst as *mut c_void, 8000, 0) });
    assert_eq!(got, 8000, "the announced read into a protected view failed: {}", std::io::Error::last_os_error());
    assert_eq!(read(a + 2 * KPAGE + 100), 0x5a);
    assert_eq!(ask(a), parts(a, &[2, 3]));
    assert_eq!(ask(b), parts(b, &[2, 3]));
    // A raw getrandom (glibc's goes through the vDSO in user mode) likewise.
    let r = b + 9 * KPAGE;
    // SAFETY: as above.
    assert_eq!(unsafe { libc::syscall(libc::SYS_getrandom, r as *mut c_void, 16usize, 0u32) }, -1);
    let n = nativ64::kernel_write::around(r, 16, || unsafe { libc::syscall(libc::SYS_getrandom, r as *mut c_void, 16usize, 0u32) });
    assert_eq!(n, 16);
    assert_eq!(ask(a), parts(a, &[9]));
    // The pages it opened are protected again by a question: a later write through B faults.
    write(b + 2 * KPAGE, 1);
    assert_eq!(ask(a), parts(a, &[2]));
    // SAFETY: our descriptor.
    unsafe { libc::close(fd) };
}

/// A page a write opened is protected again, at every view, by a question told of it: the next
/// write through it faults and is told again.
#[test]
fn a_page_opened_by_a_write_is_protected_again_by_a_question() {
    let _serial = serial();
    adapter();
    let (a, b) = (reserve(1), reserve(1));
    let p = physical_pages(1);
    map(a, &p);
    map(b, &p);
    let _ = (ask(a), ask(b));
    for round in 0..3 {
        let faults = stat(" write faults taken");
        write(b + 4 * KPAGE, round);
        write(b + 4 * KPAGE + 8, round);
        assert_eq!(stat(" write faults taken"), faults + 1, "round {round}: one fault for the page");
        assert_eq!(ask(a), parts(a, &[4]), "round {round}: the write through B is not told at A");
        assert_eq!(ask(b), parts(b, &[4]), "round {round}");
    }
}

/// A question about a page of the split watch protects again only parts of it: the mark of the
/// page of the shim's watch next to it stays (a span reaching it would take it: probe3).
#[test]
fn a_question_keeps_the_mark_of_a_neighbour_on_the_kernels_watch() {
    let _serial = serial();
    adapter();
    let r = reserve(3);
    let p = physical_pages(3);
    // r: [alone, shared, alone]; x: the shared page again.
    map(r, &p);
    let x = reserve(1);
    map(x, &[p[1]]);
    let _ = (ask_range(r, 3 * PAGE, true).unwrap(), ask(x));
    write(r + 15 * KPAGE, 1);
    write(r + PAGE, 1);
    write(r + PAGE + 15 * KPAGE, 1);
    write(r + 2 * PAGE, 1);
    assert_eq!(ask(x), parts(x, &[0, 15]));
    assert_eq!(
        ask_range(r, 3 * PAGE, true).unwrap(),
        vec![r + 15 * KPAGE, r + PAGE, r + PAGE + 15 * KPAGE, r + 2 * PAGE],
        "a neighbour's mark went with a question about the shared page"
    );
}

/// An answer with room for fewer pages than were written tells the first ones, in address
/// order, and leaves the rest (of either watch) for the next question.
#[test]
fn a_question_with_little_room_leaves_the_rest_for_the_next() {
    let _serial = serial();
    adapter();
    let r = reserve(2);
    let p = physical_pages(2);
    map(r, &p);
    let x = reserve(1);
    map(x, &[p[1]]);
    let _ = (ask_range(r, 2 * PAGE, true).unwrap(), ask(x));
    for k in [1, 3] {
        write(r + k * KPAGE, 1);
    }
    for k in [2, 5] {
        write(r + PAGE + k * KPAGE, 1);
    }
    assert_eq!(ask_room(r, 2 * PAGE, true, 1).unwrap(), parts(r, &[1]));
    assert_eq!(ask_room(r, 2 * PAGE, true, 2).unwrap(), vec![r + 3 * KPAGE, r + PAGE + 2 * KPAGE]);
    assert_eq!(ask_range(r, 2 * PAGE, true).unwrap(), parts(r + PAGE, &[5]));
    assert_eq!(ask_range(r, 2 * PAGE, true).unwrap(), Vec::<usize>::new());
    assert_eq!(ask(x), parts(x, &[2, 5]));
}

/// Views that show other pages, and pool pages freed under their views, leave the split
/// watch: writes there do not fault into it, and the views left are told as before.
#[test]
fn views_that_go_away_leave_the_split_watch() {
    let _serial = serial();
    adapter();
    let (a, b, c) = (reserve(1), reserve(1), reserve(1));
    let p = physical_pages(3);
    map(a, &[p[0]]);
    map(b, &[p[0]]);
    map(c, &[p[0]]);
    let _ = (ask(a), ask(b), ask(c));
    write(c + KPAGE, 1);
    map(c, &[p[1]]);
    assert_eq!(ask(a), parts(a, &[1]));
    assert_eq!(ask(b), parts(b, &[1]));
    assert_eq!(ask(c).len(), PAGE / KPAGE, "C shows another page");
    write(c + 2 * KPAGE, 1);
    assert_eq!(ask(c), parts(c, &[2]));
    assert_eq!((ask(a), ask(b)), (vec![], vec![]), "A or B heard of C's new page");
    // B shows the page alone now (it stays on the split watch): its writes are told.
    map(a, &[p[2]]);
    let _ = ask(a);
    write(b + 3 * KPAGE, 1);
    assert_eq!(ask(b), parts(b, &[3]));
    // The pool page freed under B: B is fresh memory, not watched by the split watch.
    let stray = stat(" stray)");
    // SAFETY: XMem's own call on a page of ours.
    assert_eq!(unsafe { XMemFreePhysicalPages(1, &p[0]) }, 1);
    write(b + 4 * KPAGE, 1);
    assert_eq!(read(b + 4 * KPAGE), 1);
    assert_eq!(stat(" stray)"), stray, "a write into a freed view faulted into the split watch");
}

/// `NATIV64_VICTORY_ALIAS_SPLIT_CHECK` of this process: 0 none, 1 a walk at every question,
/// 2 (the default) walks kept until a change.
fn check_mode() -> u8 {
    match std::env::var("NATIV64_VICTORY_ALIAS_SPLIT_CHECK").as_deref() {
        Ok("0") => 0,
        Ok("1") => 1,
        _ => 2,
    }
}

/// `[r, r + 3 pages)` showing three pool pages, the first `shared` of them shown again
/// elsewhere (on the split watch), asked once (every mark taken) and once more: with kept
/// checks the second question walks nothing.
fn three_pages(shared: usize) -> (usize, Vec<usize>) {
    let r = reserve(3);
    let p = physical_pages(3);
    map(r, &p);
    let x = reserve(shared);
    map(x, &p[..shared]);
    let _ = ask_range(r, 3 * PAGE, true).unwrap();
    let saved = stat(" saved by kept checks");
    assert_eq!(ask_range(r, 3 * PAGE, true).unwrap(), Vec::<usize>::new());
    if check_mode() == 2 {
        assert_eq!(stat(" saved by kept checks"), saved + 1, "the second question walked again");
    }
    (r, p)
}

/// Every 4 KiB page of `n` 64 KiB pages from `at`.
fn all(at: usize, n: usize) -> Vec<usize> {
    (0..n * PAGE / KPAGE).map(|i| at + i * KPAGE).collect()
}

/// A question over pages of both watches with memory on neither in it cannot be answered (the
/// shim's own check, kept by the split watch's walk): memory the glue registered, so it is
/// asked again by halves, and the 64 KiB page on neither watch is told written, every 4 KiB,
/// not "nothing written" (`crate::armed`; `NATIV64_VICTORY_FAILED_ASK=refuse`: refused).
/// Answered as before once it is watched. (The
/// hole is made with the shim's own call, which the glue does not see: before the range is
/// first asked, as a registration that failed would be.)
#[test]
fn a_range_with_unwatched_memory_is_answered_written() {
    let _serial = serial();
    adapter();
    if check_mode() == 0 {
        return;
    }
    let r = reserve(3);
    let p = physical_pages(3);
    map(r, &p);
    let x = reserve(1);
    map(x, &[p[0]]);
    let _ = ask_range(r, 2 * PAGE, true).unwrap();
    win32_linux::writewatch::unregister(r + 2 * PAGE, PAGE);
    write(r + KPAGE, 1);
    let mut want = parts(r, &[1]);
    want.extend(all(r + 2 * PAGE, 1));
    assert_eq!(ask_range(r, 3 * PAGE, true), Some(want), "memory nobody watches was answered for");
    assert_eq!(ask_range(r, 3 * PAGE, true), Some(all(r + 2 * PAGE, 1)), "and again");
    assert_eq!(ask_range(r, 2 * PAGE, true).unwrap(), Vec::<usize>::new(), "the watched part was not reset");
    assert!(win32_linux::writewatch::register(r + 2 * PAGE, PAGE));
    assert_eq!(ask_range(r, 3 * PAGE, true).unwrap(), Vec::<usize>::new());
}

/// A kernel32 decommit of a page of an asked range (nativ64's table puts fresh, unregistered
/// pages there, and its map hook tells the glue): its decommit hook registers them again, the
/// next question is answered and says nothing of the decommitted page (it cannot be read), and
/// a write after a commit there is told.
#[test]
fn a_decommit_in_an_asked_range_stays_watched() {
    let _serial = serial();
    adapter();
    if check_mode() == 0 {
        return;
    }
    let (r, _) = three_pages(1);
    assert_eq!(nativ64::api_ms_win_core_memory::free(r + 2 * PAGE, PAGE, 0x4000), Ok(()));
    let told = ask_range(r, 3 * PAGE, true).expect("the decommitted page left the watch");
    assert!(told.iter().all(|&p| p < r + 2 * PAGE), "the decommitted page was told: {told:x?}");
    assert_eq!(
        nativ64::api_ms_win_core_memory::alloc(r + 2 * PAGE, PAGE, 0x1000, PAGE_READWRITE, None),
        Ok(r + 2 * PAGE)
    );
    let _ = ask_range(r, 3 * PAGE, true);
    write(r + 2 * PAGE + 3 * KPAGE, 1);
    assert_eq!(ask_range(r, 3 * PAGE, true), Some(parts(r + 2 * PAGE, &[3])), "the write after the commit");
}

/// A kernel32 allocation in a gap of an asked range (the renderer joins ranges closer than
/// 8 MiB into one question): never registered, so the next question is refused.
#[test]
fn an_allocation_in_a_gap_of_an_asked_range_is_refused() {
    let _serial = serial();
    adapter();
    if check_mode() == 0 {
        return;
    }
    let p = physical_pages(2);
    let x = reserve(1);
    let a = reserve(2);
    map(a, &p);
    map(x, &p[..1]);
    let gap = a + 2 * PAGE;
    assert!(nativ64::api_ms_win_core_memory::query_table(gap).is_none(), "no gap after the reservation");
    let _ = ask_range(a, 4 * PAGE, true).unwrap();
    assert_eq!(ask_range(a, 4 * PAGE, true).unwrap(), Vec::<usize>::new());
    assert_eq!(nativ64::api_ms_win_core_memory::alloc(gap, 2 * PAGE, 0x3000, PAGE_READWRITE, None), Ok(gap));
    assert_eq!(ask_range(a, 4 * PAGE, true), None, "the allocation in the gap was answered for");
    assert_eq!(nativ64::api_ms_win_core_memory::free(gap, 0, 0x8000), Ok(()));
    assert_eq!(ask_range(a, 4 * PAGE, true).map(|t| t.is_empty()), Some(true));
}

/// A page of the shim's watch in an asked range shows another pool page, and its new mapping
/// is not registered (made here with the shim's call, as a registration that failed): the
/// glue's registration after the remap tells the kept checks, and the question is answered with
/// that page all written (the glue registered it: `crate::armed`).
#[test]
fn an_async_view_remapped_and_left_unwatched_is_answered_written() {
    let _serial = serial();
    adapter();
    if check_mode() == 0 {
        return;
    }
    let (r, _) = three_pages(1);
    map(r + 2 * PAGE, &physical_pages(1));
    win32_linux::writewatch::unregister(r + 2 * PAGE, PAGE);
    assert_eq!(ask_range(r, 3 * PAGE, true), Some(all(r + 2 * PAGE, 1)), "the unregistered new view was answered for");
}

/// Likewise for a page of the split watch (it leaves it, `forget`), with another page of it
/// left in the range.
#[test]
fn a_split_view_remapped_and_left_unwatched_is_answered_written() {
    let _serial = serial();
    adapter();
    if check_mode() == 0 {
        return;
    }
    let (r, _) = three_pages(2);
    assert!(nativ64_victory_split_page(r) && nativ64_victory_split_page(r + PAGE));
    map(r + PAGE, &physical_pages(1));
    win32_linux::writewatch::unregister(r + PAGE, PAGE);
    assert_eq!(ask_range(r, 3 * PAGE, true), Some(all(r + PAGE, 1)), "the unregistered new view was answered for");
}

/// Whether the 64 KiB page at `at` is on the split watch: its stale-block facts say so.
fn nativ64_victory_split_page(at: usize) -> bool {
    nativ64_victory::glue::stale_facts(at).contains("; on the split watch")
}

/// The test's 64 KiB view pages: address and pool page (index).
struct Layout {
    views: Vec<(usize, usize)>,
    /// Each pool page's view addresses.
    of: Vec<Vec<usize>>,
    /// The questions: ranges.
    ranges: Vec<(usize, usize)>,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Writers (user-mode writes through any view, and announced kernel writes) race askers for
/// `frames` frames; a write of frame `f` must be told at every view of its page by the
/// questions of frame `f` or `f + 1` (the model's overlapped mode: every write of a frame is
/// over before the next frame's questions begin).
fn race(frames: usize, writers: usize, askers: usize, seed: u64) {
    let _serial = serial();
    adapter();
    // Pool pages 0..8 in one reservation; 1, 2, 4, 5 again in a second (2 and 4 next to each
    // other there); 2 and 6 once more in a third: shared and lone pages side by side.
    let pool = physical_pages(8);
    let (r1, r2, r3) = (reserve(8), reserve(4), reserve(2));
    map(r1, &pool);
    map(r2, &[pool[1]]);
    map(r2 + PAGE, &[pool[2], pool[4]]);
    map(r2 + 3 * PAGE, &[pool[5]]);
    map(r3, &[pool[2], pool[6]]);
    let mut l = Layout { views: Vec::new(), of: vec![Vec::new(); 8], ranges: vec![(r1, 8 * PAGE), (r2, 4 * PAGE), (r3, 2 * PAGE)] };
    for k in 0..8 {
        l.views.push((r1 + k * PAGE, k));
    }
    for (i, k) in [1, 2, 4, 5].into_iter().enumerate() {
        l.views.push((r2 + i * PAGE, k));
    }
    l.views.push((r3, 2));
    l.views.push((r3 + PAGE, 6));
    for &(at, k) in &l.views {
        l.of[k].push(at);
    }
    // Asked in parts too (not 64 KiB aligned at the ends), one asker per range set.
    l.ranges.push((r1 + PAGE + 3 * KPAGE, 2 * PAGE));
    for &(at, len) in &l.ranges[..3] {
        let _ = ask_range(at, len, true).unwrap();
    }
    let fd = file_with(&[0x33; 4 * KPAGE]);
    // Per frame: the writes (pool page, part) and, per view page, the parts told.
    let written: Vec<Mutex<Vec<(usize, usize)>>> = (0..2).map(|_| Mutex::new(Vec::new())).collect();
    let told: Vec<Mutex<std::collections::HashMap<usize, u16>>> = (0..2).map(|_| Mutex::new(Default::default())).collect();
    let barrier = Barrier::new(writers + askers + 1);
    let stop = AtomicBool::new(false);
    let misses = AtomicUsize::new(0);
    let failures = AtomicUsize::new(0);
    let frame_no = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for w in 0..writers {
            let (l, written, barrier, stop, frame_no, failures) = (&l, &written, &barrier, &stop, &frame_no, &failures);
            s.spawn(move || {
                let mut rng = Rng(seed ^ (w as u64 + 1) * 0x9e37_79b9_7f4a_7c15);
                loop {
                    barrier.wait();
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let f = frame_no.load(Ordering::Relaxed);
                    let mut mine = Vec::new();
                    for _ in 0..6 {
                        let (at, k) = l.views[rng.below(l.views.len())];
                        let part = rng.below(16);
                        if w == 0 && rng.below(4) == 0 {
                            // An announced kernel write of one to three parts.
                            let n = 1 + rng.below(3).min(15 - part);
                            let dst = at + part * KPAGE + 8;
                            let len = n * KPAGE - 16;
                            let got = nativ64::kernel_write::around(dst, len, || unsafe {
                                libc::pread(fd, dst as *mut c_void, len, 0)
                            });
                            if got != len as isize {
                                // (Counted, not a panic: the others would wait at the barrier.)
                                if failures.fetch_add(1, Ordering::Relaxed) < 8 {
                                    eprintln!("a kernel write failed: {got}, {}", std::io::Error::last_os_error());
                                }
                            }
                            mine.extend((part..part + n).map(|q| (k, q)));
                        } else {
                            write(at + part * KPAGE + (w * 8) % KPAGE, f as u8);
                            mine.push((k, part));
                        }
                        for _ in 0..rng.below(64) {
                            std::hint::spin_loop();
                        }
                    }
                    written[f % 2].lock().unwrap().extend(mine);
                    barrier.wait();
                }
            });
        }
        for a in 0..askers {
            let (l, told, barrier, stop, frame_no, failures) = (&l, &told, &barrier, &stop, &frame_no, &failures);
            s.spawn(move || loop {
                barrier.wait();
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let f = frame_no.load(Ordering::Relaxed);
                let mut mine: Vec<usize> = Vec::new();
                for (i, &(at, len)) in l.ranges.iter().enumerate() {
                    if i % askers == a {
                        match ask_range(at, len, true) {
                            Some(t) => mine.extend(t),
                            None => {
                                failures.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                }
                let mut t = told[f % 2].lock().unwrap();
                for p in mine {
                    *t.entry(p & !(PAGE - 1)).or_default() |= 1 << (p % PAGE / KPAGE);
                }
                drop(t);
                barrier.wait();
            });
        }
        for f in 0..frames {
            frame_no.store(f, Ordering::Relaxed);
            written[f % 2].lock().unwrap().clear();
            told[f % 2].lock().unwrap().clear();
            barrier.wait();
            barrier.wait();
            if f == 0 {
                continue;
            }
            // Frame f - 1's writes, told by f - 1 or f?
            let before = written[(f - 1) % 2].lock().unwrap();
            let (t0, t1) = (told[(f - 1) % 2].lock().unwrap(), told[f % 2].lock().unwrap());
            for &(k, part) in before.iter() {
                for &v in &l.of[k] {
                    let bit = 1u16 << part;
                    if t0.get(&v).copied().unwrap_or(0) & bit == 0 && t1.get(&v).copied().unwrap_or(0) & bit == 0 {
                        if misses.fetch_add(1, Ordering::Relaxed) < 8 {
                            eprintln!("frame {}: pool page {k} part {part} not told at {v:#x}", f - 1);
                        }
                    }
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        barrier.wait();
    });
    // SAFETY: our descriptor.
    unsafe { libc::close(fd) };
    assert_eq!(failures.load(Ordering::Relaxed), 0, "kernel writes failed or questions were refused");
    assert_eq!(misses.load(Ordering::Relaxed), 0, "writes were lost");
}

#[test]
fn writes_racing_questions_are_never_lost() {
    race(20000, 4, 2, 0x5eed);
}

#[test]
fn writes_racing_one_asker_are_never_lost() {
    race(10000, 3, 1, 0xfeed);
}

/// What a frame of questions costs through the real glue, for both paths (ignored: a
/// measurement). Runs [`question_costs_child`] four times: the switch off; on with a check walk
/// at every question (`NATIV64_VICTORY_ALIAS_SPLIT_CHECK=1`); on without one (`=0`); on with
/// kept checks (`=2`, its default), and prints their lines. The layout's
/// size: `SPLIT_BENCH_PAGES` pool pages (12000; the C model's is 113000).
#[test]
#[ignore]
fn question_costs_per_frame() {
    let exe = std::env::current_exe().unwrap();
    for (split, check) in [("0", "1"), ("1", "1"), ("1", "0"), ("1", "2")] {
        let out = std::process::Command::new(&exe)
            .args(["--exact", "question_costs_child", "--ignored", "--nocapture", "--test-threads=1"])
            .env("NATIV64_VICTORY_ALIAS_SPLIT", split)
            .env("NATIV64_VICTORY_ALIAS_SPLIT_CHECK", check)
            .env("VICTORY_LOG", "warn")
            .env("SPLIT_BENCH_PAGES", std::env::var("SPLIT_BENCH_PAGES").unwrap_or_else(|_| "12000".into()))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        // (The harness's "test ... " may stand before the first line.)
        for line in text.lines().filter_map(|l| l.find("BENCH").map(|i| &l[i..])) {
            println!("{line}");
        }
        assert!(out.status.success(), "child failed: {}\n{}", text, String::from_utf8_lossy(&out.stderr));
    }
}

/// One path's measurement (run by [`question_costs_per_frame`]): a layout like the C model's
/// (`scratchpad/ww-bench/bench.c`, scaled down): pool pages mapped once in runs of 32 to 512
/// with holes, half of them in clusters of 1 to 5 shown again elsewhere (a few at up to 8
/// addresses), questions of ~138 pages of 64 KiB over all of it (~30 runs of other views a
/// question), 2% of the view pages written a frame between frames by 4 threads.
#[test]
#[ignore]
fn question_costs_child() {
    adapter();
    let pages: usize = std::env::var("SPLIT_BENCH_PAGES").ok().and_then(|v| v.parse().ok()).unwrap_or(12000);
    let frames = 14;
    let mut rng = Rng(12345);
    let pool = physical_pages(pages);
    // Shared clusters: (first pool page, pages, extra views).
    let mut clusters = Vec::new();
    let mut p = 0;
    while p < pages {
        let c = (1 + rng.below(5)).min(pages - p);
        if rng.below(2) == 0 {
            let e = if rng.below(1000) < 8 { 2 + rng.below(6) } else { 1 };
            clusters.push((p, c, e));
        }
        p += c;
    }
    let mut instances: Vec<usize> = clusters.iter().enumerate().flat_map(|(i, &(_, _, e))| std::iter::repeat_n(i, e)).collect();
    for i in (1..instances.len()).rev() {
        instances.swap(i, rng.below(i + 1));
    }
    // The primary area: runs with holes.
    let primary = reserve(pages + pages / 10 + 64);
    let mut at = primary;
    let mut p = 0;
    let t0 = std::time::Instant::now();
    while p < pages {
        let run = (32 + rng.below(481)).min(pages - p);
        map(at, &pool[p..p + run]);
        at += run * PAGE;
        p += run;
        at += rng.below(21).min(pages / 10 / 20) * PAGE;
    }
    let primary_end = at;
    let second_len: usize = instances.iter().map(|&i| clusters[i].1 + 1).sum();
    let second = reserve(second_len);
    let mut at2 = second;
    for &i in &instances {
        let (first, c, _) = clusters[i];
        map(at2, &pool[first..first + c]);
        at2 += c * PAGE;
        if rng.below(20) == 0 {
            at2 += PAGE;
        }
    }
    let views = (primary_end - primary + at2 - second) / PAGE;
    let set_up = t0.elapsed().as_secs_f64();
    // Every view populated (the title's are), as the touch of the path without the switch does.
    for (a, e) in [(primary, primary_end), (second, at2)] {
        // SAFETY: plain madvise of our reservations (holes fail and are skipped).
        let mut x = a;
        while x < e {
            unsafe { libc::madvise(x as *mut c_void, PAGE, libc::MADV_POPULATE_READ) };
            x += PAGE;
        }
    }
    // The view pages, to write through.
    let mut targets = Vec::new();
    for (a, e) in [(primary, primary_end), (second, at2)] {
        let mut x = a;
        while x < e {
            if nativ64_gpu::xmem::is_pool_backed(x) {
                targets.push(x);
            }
            x += PAGE;
        }
    }
    // Questions of ~138 pages over both areas.
    let span = 138 * PAGE;
    let mut ranges = Vec::new();
    for (a, e) in [(primary, primary_end), (second, at2)] {
        let mut x = a;
        while x < e {
            ranges.push((x, span.min(e - x)));
            x += span;
        }
    }
    for &(a, len) in &ranges {
        ask_range(a, len, true).expect("refused");
    }
    let line0 = nativ64_victory::glue::write_watch_line();
    let mut ms = Vec::new();
    let mut write_ms = Vec::new();
    let mut told = 0usize;
    for f in 0..frames {
        let per = targets.len() / 50 / 4;
        let t = std::time::Instant::now();
        std::thread::scope(|s| {
            for w in 0..4 {
                let targets = &targets;
                s.spawn(move || {
                    let mut rng = Rng(777 + (f * 4 + w) as u64);
                    for _ in 0..per {
                        let at = targets[rng.below(targets.len())];
                        write(at + rng.below(16) * KPAGE + w * 8, f as u8);
                    }
                });
            }
        });
        write_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let t = std::time::Instant::now();
        for &(a, len) in &ranges {
            told += ask_range(a, len, true).expect("refused").len();
        }
        ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    let line1 = nativ64_victory::glue::write_watch_line();
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let (m, w) = (median(&mut ms), median(&mut write_ms));
    println!(
        "BENCH split={} check={} pool_pages={pages} view_pages={views} questions_per_frame={} set_up_s={set_up:.1} \
         ms_per_frame={m:.2} us_per_question={:.1} ms_per_1270_questions={:.1} writers_ms={w:.2} pages_told_per_frame={}",
        u8::from(split_on()),
        check_mode(),
        ranges.len(),
        m * 1e3 / ranges.len() as f64,
        m * 1270.0 / ranges.len() as f64,
        told / frames,
    );
    println!("BENCH line before: {line0}");
    println!("BENCH line after:  {line1}");
}
