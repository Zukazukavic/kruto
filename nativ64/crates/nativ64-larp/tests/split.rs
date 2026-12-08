//! Split write-watch races for the alias tracker. Each case runs in a fresh
//! process because the signal handlers and the user's watch mode are process-wide.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex};

use nativ64_gpu::xmem::{XMemAllocatePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc};

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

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

fn reserve(n: usize) -> usize {
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    let at = unsafe {
        XMemVirtualAlloc(
            std::ptr::null_mut(),
            n * PAGE,
            MEM_RESERVE,
            3,
            PAGE_READWRITE,
        )
    };
    assert!(!at.is_null());
    at as usize
}

fn physical_pages(n: usize) -> Vec<usize> {
    let mut got = n;
    let mut pages = vec![0usize; n];
    // SAFETY: XMem's own call.
    assert_eq!(
        unsafe { XMemAllocatePhysicalPages(0, &mut got, pages.as_mut_ptr()) },
        1
    );
    pages
}

fn map(at: usize, pages: &[usize]) {
    // SAFETY: XMem's own call on a reservation of ours.
    assert_eq!(
        unsafe { XMemMapPhysicalPages(at as *mut c_void, pages.len(), pages.as_ptr()) },
        at as *mut c_void
    );
}

fn write(at: usize, value: u8) {
    // SAFETY: mapped read/write by the test.
    unsafe { (at as *mut u8).write_volatile(value) };
}

/// A memfd holding `bytes`.
fn file_with(bytes: &[u8]) -> i32 {
    // SAFETY: plain system calls on a descriptor of our own.
    unsafe {
        let fd = libc::memfd_create(c"split-test".as_ptr(), libc::MFD_CLOEXEC);
        assert!(fd >= 0);
        assert_eq!(
            libc::pwrite(fd, bytes.as_ptr().cast(), bytes.len(), 0),
            bytes.len() as isize
        );
        fd
    }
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
    const CHILD: &str = "NATIV64_SPLIT_RACE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(CHILD, "1")
            .env("NATIV64_VICTORY_ALIAS_WATCH", "1")
            .env("NATIV64_VICTORY_ALIAS_SPLIT", "1")
            .env("VICTORY_REFRESH_CHECK", "1")
            .status()
            .unwrap();
        assert!(status.success(), "{name}: {status}");
        return;
    }
    nativ64_larp::glue::install();
    // Pool pages 0..8 in one reservation; 1, 2, 4, 5 again in a second (2 and 4 next to each
    // other there); 2 and 6 once more in a third: shared and lone pages side by side.
    let pool = physical_pages(8);
    let (r1, r2, r3) = (reserve(8), reserve(4), reserve(2));
    map(r1, &pool);
    map(r2, &[pool[1]]);
    map(r2 + PAGE, &[pool[2], pool[4]]);
    map(r2 + 3 * PAGE, &[pool[5]]);
    map(r3, &[pool[2], pool[6]]);
    assert!(nativ64_larp::glue::stale_facts(r2).contains("; on the split watch"));
    let mut l = Layout {
        views: Vec::new(),
        of: vec![Vec::new(); 8],
        ranges: vec![(r1, 8 * PAGE), (r2, 4 * PAGE), (r3, 2 * PAGE)],
    };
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
    let told: Vec<Mutex<std::collections::HashMap<usize, u16>>> =
        (0..2).map(|_| Mutex::new(Default::default())).collect();
    let barrier = Barrier::new(writers + askers + 1);
    let stop = AtomicBool::new(false);
    let misses = AtomicUsize::new(0);
    let failures = AtomicUsize::new(0);
    let frame_no = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for w in 0..writers {
            let (l, written, barrier, stop, frame_no, failures) =
                (&l, &written, &barrier, &stop, &frame_no, &failures);
            s.spawn(move || {
                let mut rng = Rng(seed ^ (w as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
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
                                    eprintln!(
                                        "a kernel write failed: {got}, {}",
                                        std::io::Error::last_os_error()
                                    );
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
            let (l, told, barrier, stop, frame_no, failures) =
                (&l, &told, &barrier, &stop, &frame_no, &failures);
            s.spawn(move || {
                loop {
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
                }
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
            let (t0, t1) = (
                told[(f - 1) % 2].lock().unwrap(),
                told[f % 2].lock().unwrap(),
            );
            for &(k, part) in before.iter() {
                for &v in &l.of[k] {
                    let bit = 1u16 << part;
                    if t0.get(&v).copied().unwrap_or(0) & bit == 0
                        && t1.get(&v).copied().unwrap_or(0) & bit == 0
                    {
                        if misses.fetch_add(1, Ordering::Relaxed) < 8 {
                            eprintln!(
                                "frame {}: pool page {k} part {part} not told at {v:#x}",
                                f - 1
                            );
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
    assert_eq!(
        failures.load(Ordering::Relaxed),
        0,
        "kernel writes failed or questions were refused"
    );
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
