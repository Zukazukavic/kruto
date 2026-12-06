//! A model of victory-gpu's host copies over pool pages shown at several addresses, driven
//! through `glue`'s hooks and page observer as in a run (no title, no card): copies of
//! address ranges (some not page-aligned, as the renderer's windows and buffers are), each
//! refreshed by `GetWriteWatch(RESET)` over the whole 64 KiB pages around it into one journal
//! of last writes by 4 KiB address (as `victory-gpu` `watch.rs` keeps it), and copied where the
//! journal is newer than the copy. Between refreshes the title writes through any view,
//! DirectStorage writes pool pages through the file (`write_pages`), and pages are mapped
//! again elsewhere. Nothing runs between a refresh and the comparison after it, so every
//! byte a copy holds must be what title memory holds: a difference is a write the watch did
//! not tell (what `VICTORY_REFRESH_CHECK=1` reports in a run).
//!
//! A separate test binary: the observer is one per process.

use std::collections::HashMap;
use std::ffi::c_void;

use nativ64_gpu::xmem::{write_pages, XMemAllocatePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc};

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

fn adapter() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        assert!(nativ64_gpu::xmem::set_observer(&nativ64_victory::glue::OBSERVER));
        assert!(win32_linux::hooks::install(&nativ64_victory::glue::HOOKS));
    });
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

/// `GetWriteWatch(RESET)` of `[at, at + len)`: the 4 KiB pages it names, `None` if refused.
fn ask(at: usize, len: usize) -> Option<Vec<usize>> {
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
    (answer == 0).then(|| found[..count].iter().map(|&p| p as usize).collect())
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

/// A host copy of `[start, start + len)`.
struct Copy {
    start: usize,
    bytes: Vec<u8>,
    /// The asking each 4 KiB part was last copied at (0: never).
    taken: Vec<u64>,
}

/// The renderer's side: copies and the journal of last writes, by 4 KiB address.
struct Renderer {
    copies: Vec<Copy>,
    journal: HashMap<usize, u64>,
    asked: u64,
}

impl Renderer {
    /// Asks about `[from, to)` (whole 64 KiB pages around it) and notes what it hears.
    fn ask(&mut self, from: usize, to: usize) {
        let (first, last) = (from & !(PAGE - 1), to.next_multiple_of(PAGE));
        let told = ask(first, last - first).unwrap_or_else(|| panic!("refused {first:#x}..{last:#x}"));
        self.asked += 1;
        for p in told {
            self.journal.insert(p, self.asked);
        }
    }

    /// Refresh of copy `i` (asking first unless `known`), then its bytes against title memory:
    /// the first address that differs.
    fn refresh(&mut self, i: usize, known: bool) -> Option<usize> {
        let (start, len) = (self.copies[i].start, self.copies[i].bytes.len());
        if !known {
            self.ask(start, start + len);
        }
        let now = self.asked;
        let c = &mut self.copies[i];
        let first = start / KPAGE;
        for part in first..(start + len).div_ceil(KPAGE) {
            let k = part - first;
            let written = self.journal.get(&(part * KPAGE)).copied().unwrap_or(0);
            if c.taken[k] == 0 || written > c.taken[k] {
                let (a, b) = ((part * KPAGE).max(start), ((part + 1) * KPAGE).min(start + len));
                // SAFETY: mapped title memory, read only.
                unsafe { std::ptr::copy_nonoverlapping(a as *const u8, c.bytes[a - start..].as_mut_ptr(), b - a) };
                // A part held in part stays stale for the rest (as `copy_stale`).
                if a == part * KPAGE && b == (part + 1) * KPAGE {
                    c.taken[k] = now;
                }
            }
        }
        // SAFETY: as above.
        let title = unsafe { std::slice::from_raw_parts(start as *const u8, len) };
        c.bytes.iter().zip(title).position(|(a, b)| a != b).map(|k| start + k)
    }
}

/// What the title has mapped: by reservation and page, the pool page (index into `pool`).
struct Title {
    reservations: Vec<usize>,
    pages: usize,
    pool: Vec<usize>,
    shown: Vec<Vec<usize>>,
}

impl Title {
    fn address(&self, r: usize, p: usize) -> usize {
        self.reservations[r] + p * PAGE
    }

    /// The addresses showing pool page `j`.
    fn views(&self, j: usize) -> Vec<usize> {
        let mut v = Vec::new();
        for (r, shown) in self.shown.iter().enumerate() {
            for (p, &s) in shown.iter().enumerate() {
                if s == j {
                    v.push(self.address(r, p));
                }
            }
        }
        v
    }
}

/// One seeded run of `steps` operations; the first stale copy found, described.
fn run(seed: u64, steps: usize, ops: &[Op]) -> Result<(), String> {
    const RES: usize = 4;
    const PAGES: usize = 6;
    const POOL: usize = 14;
    let mut rng = Rng(seed | 1);
    let pool = physical_pages(POOL);
    let reservations: Vec<usize> = (0..RES).map(|_| reserve(PAGES)).collect();
    let mut title = Title {
        reservations,
        pages: PAGES,
        pool,
        shown: vec![vec![0; PAGES]; RES],
    };
    for r in 0..RES {
        for p in 0..PAGES {
            let j = rng.below(POOL);
            title.shown[r][p] = j;
            map(title.address(r, p), &[title.pool[j]]);
        }
    }
    let mut renderer = Renderer {
        copies: Vec::new(),
        journal: HashMap::new(),
        asked: 0,
    };
    // Copies: each reservation whole, and pieces of it at odd boundaries (windows, buffers).
    for r in 0..RES {
        let base = title.reservations[r];
        let mut add = |start: usize, len: usize| {
            renderer.copies.push(Copy {
                start,
                bytes: vec![0; len],
                taken: vec![0; (start + len).div_ceil(KPAGE) - start / KPAGE],
            })
        };
        add(base, PAGES * PAGE);
        add(base + PAGE + 0x1d00, 2 * PAGE + 0x3300);
        add(base + 3 * PAGE + 0x80, PAGE - 0x100);
    }
    let mut log: Vec<String> = Vec::new();
    for step in 0..steps {
        let op = ops[rng.below(ops.len())];
        match op {
            Op::Write => {
                let (r, p) = (rng.below(RES), rng.below(title.pages));
                let at = title.address(r, p) + rng.below(PAGE);
                // SAFETY: mapped read/write.
                unsafe { (at as *mut u8).write_volatile((at as *const u8).read_volatile().wrapping_add(1)) };
                log.push(format!("{step}: write {at:#x} (pool {})", title.shown[r][p]));
            }
            Op::Storage => {
                let j = rng.below(POOL);
                let offset = rng.below(PAGE - 64);
                let len = 1 + rng.below(64);
                let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8 | 1).collect();
                write_pages(&[title.pool[j]], offset, &bytes).unwrap();
                log.push(format!("{step}: storage pool {j} +{offset:#x} ({len}), views {:x?}", title.views(j)));
            }
            Op::Remap => {
                let (r, p, j) = (rng.below(RES), rng.below(title.pages), rng.below(POOL));
                title.shown[r][p] = j;
                map(title.address(r, p), &[title.pool[j]]);
                log.push(format!("{step}: remap {:#x} to pool {j}", title.address(r, p)));
            }
            Op::Refresh => {
                let i = rng.below(renderer.copies.len());
                let stale = renderer.refresh(i, false);
                log.push(format!("{step}: refresh copy {i} at {:#x}", renderer.copies[i].start));
                if let Some(at) = stale {
                    let tail = log[log.len().saturating_sub(40)..].join("\n");
                    return Err(format!("seed {seed}: copy {i} stale at {at:#x} after step {step}\n{tail}"));
                }
            }
            Op::Ahead => {
                // A submission's asking ahead: a whole reservation once, then its copies from
                // the journal.
                let r = rng.below(RES);
                let base = title.reservations[r];
                renderer.ask(base, base + PAGES * PAGE);
                log.push(format!("{step}: ahead {base:#x}"));
                let inside: Vec<usize> = (0..renderer.copies.len())
                    .filter(|&i| {
                        let c = &renderer.copies[i];
                        c.start >= base && c.start < base + PAGES * PAGE
                    })
                    .collect();
                for i in inside {
                    if let Some(at) = renderer.refresh(i, true) {
                        let tail = log[log.len().saturating_sub(40)..].join("\n");
                        return Err(format!("seed {seed}: copy {i} stale at {at:#x} after step {step} (ahead)\n{tail}"));
                    }
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Write,
    Storage,
    Remap,
    Refresh,
    Ahead,
}

fn many(ops: &[Op]) {
    adapter();
    let seeds: u64 = std::env::var("ALIAS_MODEL_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(40);
    let mut failed = Vec::new();
    for seed in 1..=seeds {
        if let Err(e) = run(seed * 0x9e37_79b9, 400, ops) {
            failed.push(e);
        }
    }
    if !failed.is_empty() {
        panic!("{} of {seeds} seeds found a stale copy; the first:\n{}", failed.len(), failed[0]);
    }
}

/// Writes through views and refreshes only.
#[test]
fn writes_through_views() {
    many(&[Op::Write, Op::Write, Op::Refresh, Op::Ahead]);
}

/// With storage writes through the pool file.
#[test]
fn storage_writes() {
    many(&[Op::Write, Op::Storage, Op::Storage, Op::Refresh, Op::Ahead]);
}

/// With pages mapped again elsewhere.
#[test]
fn remaps() {
    many(&[Op::Write, Op::Remap, Op::Refresh, Op::Ahead]);
}

/// Everything.
#[test]
fn everything() {
    many(&[Op::Write, Op::Storage, Op::Remap, Op::Refresh, Op::Ahead]);
}

mod concurrent {
    //! The same with the title's threads, DirectStorage's worker, a thread mapping pages
    //! elsewhere and several renderer threads all at once (as in a run). Each epoch they run
    //! together for a while; then the title stops, every copy is refreshed once more, and
    //! must hold what title memory holds: every write of the epoch was made before that
    //! last asking.

    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
    use std::sync::{Barrier, Condvar, Mutex};

    /// Page ranges being asked about and noted, as `watch.rs` `ASKING` holds them.
    struct Held(Mutex<Vec<(usize, usize)>>, Condvar);

    impl Held {
        fn hold(&self, a: usize, b: usize) {
            let mut h = self.0.lock().unwrap();
            while h.iter().any(|&(x, y)| x < b && a < y) {
                h = self.1.wait(h).unwrap();
            }
            h.push((a, b));
        }

        fn release(&self, a: usize, b: usize) {
            let mut h = self.0.lock().unwrap();
            let i = h.iter().position(|&r| r == (a, b)).unwrap();
            h.swap_remove(i);
            self.1.notify_all();
        }
    }

    struct Shared {
        journal: Mutex<HashMap<usize, u64>>,
        asked: AtomicU64,
        held: Held,
        copies: Vec<Mutex<Copy>>,
        refused: AtomicU64,
    }

    impl Shared {
        /// Asks about the whole pages around `[from, to)` with them held: the asking's number,
        /// and whether it was answered (refused, the renderer copies the range whole: a view
        /// being mapped is not watched until its change is over).
        fn ask(&self, from: usize, to: usize) -> (u64, bool) {
            let (first, last) = (from & !(PAGE - 1), to.next_multiple_of(PAGE));
            self.held.hold(first, last);
            let told = ask(first, last - first);
            let now = {
                let mut j = self.journal.lock().unwrap();
                let now = self.asked.fetch_add(1, SeqCst) + 1;
                for &p in told.iter().flatten() {
                    j.insert(p, now);
                }
                now
            };
            self.held.release(first, last);
            if told.is_none() {
                self.refused.fetch_add(1, SeqCst);
            }
            (now, told.is_some())
        }

        /// Refresh of copy `i`: the first address that differs from title memory, if `check`.
        fn refresh(&self, i: usize, check: bool) -> Option<usize> {
            let mut c = self.copies[i].lock().unwrap();
            let (start, len) = (c.start, c.bytes.len());
            let (now, answered) = self.ask(start, start + len);
            let written: Vec<u64> = {
                let j = self.journal.lock().unwrap();
                (start / KPAGE..(start + len).div_ceil(KPAGE)).map(|p| j.get(&(p * KPAGE)).copied().unwrap_or(0)).collect()
            };
            let first = start / KPAGE;
            for (k, &w) in written.iter().enumerate() {
                if !answered || c.taken[k] == 0 || w > c.taken[k] {
                    let part = first + k;
                    let (a, b) = ((part * KPAGE).max(start), ((part + 1) * KPAGE).min(start + len));
                    // SAFETY: mapped title memory, read only.
                    unsafe { std::ptr::copy_nonoverlapping(a as *const u8, c.bytes[a - start..].as_mut_ptr(), b - a) };
                    if a == part * KPAGE && b == (part + 1) * KPAGE {
                        c.taken[k] = now;
                    }
                }
            }
            if !check {
                return None;
            }
            // SAFETY: as above.
            let title = unsafe { std::slice::from_raw_parts(start as *const u8, len) };
            c.bytes.iter().zip(title).position(|(a, b)| a != b).map(|k| start + k)
        }
    }

    pub(super) fn run(seed: u64, epochs: usize, remaps: bool) -> Result<(), String> {
        // Reservations 0..WRITTEN the title writes through; the others are mapped again and
        // again by the remapping thread, with pages the written ones show too.
        const WRITTEN: usize = 3;
        const RES: usize = 5;
        const PAGES: usize = 6;
        const POOL: usize = 12;
        let mut rng = Rng(seed | 1);
        let pool = physical_pages(POOL);
        let reservations: Vec<usize> = (0..RES).map(|_| reserve(PAGES)).collect();
        let shown: Vec<Vec<usize>> = (0..RES).map(|_| (0..PAGES).map(|_| rng.below(POOL)).collect()).collect();
        for r in 0..RES {
            for p in 0..PAGES {
                map(reservations[r] + p * PAGE, &[pool[shown[r][p]]]);
            }
        }
        let mut copies = Vec::new();
        for &base in &reservations {
            for (start, len) in [(base, PAGES * PAGE), (base + PAGE + 0x1d00, 2 * PAGE + 0x3300), (base + 3 * PAGE + 0x80, PAGE - 0x100)] {
                copies.push(Mutex::new(Copy {
                    start,
                    bytes: vec![0; len],
                    taken: vec![0; (start + len).div_ceil(KPAGE) - start / KPAGE],
                }));
            }
        }
        let s = Shared {
            journal: Mutex::default(),
            asked: AtomicU64::new(0),
            held: Held(Mutex::default(), Condvar::new()),
            copies,
            refused: AtomicU64::new(0),
        };
        let stop = AtomicBool::new(false);
        let done = AtomicBool::new(false);
        const ASKERS: usize = 3;
        const TITLE: usize = 2;
        let threads = ASKERS + TITLE + 1 + usize::from(remaps);
        let (go, quiet) = (Barrier::new(threads + 1), Barrier::new(threads + 1));
        let failure: Mutex<Option<String>> = Mutex::new(None);
        let epoch_loop = |work: &(dyn Fn(&mut Rng) + Sync), salt: u64| {
            let mut rng = Rng(seed.wrapping_mul(salt) | 1);
            loop {
                go.wait();
                if done.load(SeqCst) {
                    return;
                }
                while !stop.load(SeqCst) {
                    work(&mut rng);
                }
                quiet.wait();
            }
        };
        std::thread::scope(|scope| {
            for t in 0..ASKERS {
                let (s, epoch_loop) = (&s, &epoch_loop);
                scope.spawn(move || epoch_loop(&|rng| {
                    let _ = s.refresh(rng.below(s.copies.len()), false);
                }, 31 + t as u64));
            }
            for t in 0..TITLE {
                let (reservations, epoch_loop) = (&reservations, &epoch_loop);
                scope.spawn(move || epoch_loop(&|rng| {
                    let at = reservations[rng.below(WRITTEN)] + rng.below(PAGES * PAGE);
                    // SAFETY: mapped read/write, and never mapped again while the title runs.
                    unsafe { (at as *mut u8).write_volatile((at as *const u8).read_volatile().wrapping_add(1)) };
                }, 77 + t as u64));
            }
            {
                let (pool, epoch_loop) = (&pool, &epoch_loop);
                scope.spawn(move || epoch_loop(&|rng| {
                    let j = rng.below(POOL);
                    let offset = rng.below(PAGE - 64);
                    let bytes: Vec<u8> = (0..1 + rng.below(64)).map(|_| rng.next() as u8 | 1).collect();
                    write_pages(&[pool[j]], offset, &bytes).unwrap();
                }, 101));
            }
            if remaps {
                let (pool, reservations, epoch_loop) = (&pool, &reservations, &epoch_loop);
                scope.spawn(move || epoch_loop(&|rng| {
                    let at = reservations[WRITTEN + rng.below(RES - WRITTEN)] + rng.below(PAGES) * PAGE;
                    map(at, &[pool[rng.below(POOL)]]);
                }, 131));
            }
            for epoch in 0..epochs {
                stop.store(false, SeqCst);
                go.wait();
                std::thread::sleep(std::time::Duration::from_millis(3));
                stop.store(true, SeqCst);
                quiet.wait();
                for i in 0..s.copies.len() {
                    if let Some(at) = s.refresh(i, true) {
                        let mut f = failure.lock().unwrap();
                        if f.is_none() {
                            let c = s.copies[i].lock().unwrap();
                            *f = Some(format!(
                                "seed {seed} epoch {epoch}: copy {i} ({:#x}+{:#x}) stale at {at:#x}",
                                c.start,
                                c.bytes.len()
                            ));
                        }
                    }
                }
                if failure.lock().unwrap().is_some() {
                    break;
                }
            }
            done.store(true, SeqCst);
            go.wait();
        });
        let refused = s.refused.load(SeqCst);
        match failure.into_inner().unwrap() {
            Some(f) => Err(format!("{f} ({refused} askings refused, {} answered)", s.asked.load(SeqCst) - refused)),
            None => Ok(()),
        }
    }
}

fn many_concurrent(remaps: bool) {
    adapter();
    let seeds: u64 = std::env::var("ALIAS_MODEL_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(10);
    let mut failed = Vec::new();
    for seed in 1..=seeds {
        if let Err(e) = concurrent::run(seed * 0x9e37_79b9, 30, remaps) {
            failed.push(e);
        }
    }
    if !failed.is_empty() {
        panic!("{} of {seeds} seeds found a stale copy; the first: {}", failed.len(), failed[0]);
    }
}

/// Title threads, the storage worker and renderer threads at once.
#[test]
fn concurrent_writes_storage_and_askers() {
    many_concurrent(false);
}

/// And a thread mapping pages again elsewhere.
#[test]
fn concurrent_with_remaps() {
    many_concurrent(true);
}
