//! A copy of the earlier integration's test, against this crate's glue.
//!
//! `GetWriteWatch` of physical pages mapped at several addresses, with `glue`'s page observer
//! and hooks in place as in a run (no title needed): a write through any view of a page is
//! reported at every view, once to each, and what was written through a view that goes away
//! is still reported at the others. Pages mapped once are the kernel's answer as before.
//!
//! A separate test binary from `writewatch.rs` (which has no observer, and so refuses such
//! ranges) and `pool_watch.rs`: the observer is one per process.

use std::ffi::c_void;

use nativ64_gpu::xmem::{
    alias_pages, unmap_pages, write_pages, XMemAllocatePhysicalPages, XMemMapPhysicalPages,
    XMemVirtualAlloc,
};

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

fn adapter() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        assert!(nativ64_gpu::xmem::set_observer(
            &nativ64_larp::glue::OBSERVER
        ));
        assert!(win32_linux::hooks::install(&nativ64_larp::glue::HOOKS));
    });
}

/// `GetWriteWatch` of `[at, at + len)` (with `reset`): the 4 KiB pages it names, or `None` if
/// it failed.
fn ask_range(at: usize, len: usize, reset: bool) -> Option<Vec<usize>> {
    let mut found = vec![std::ptr::null_mut::<c_void>(); len / KPAGE + 1];
    let mut count = found.len();
    let mut granularity = 0u32;
    // SAFETY: a buffer of `count` entries.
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

fn ask(at: usize) -> Vec<usize> {
    ask_range(at, PAGE, true).unwrap_or_else(|| panic!("GetWriteWatch of {at:#x} failed"))
}

/// `n` contiguous 64 KiB XMem pages of address space (the observer watches it).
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

fn physical_pages<const N: usize>() -> [usize; N] {
    let mut n = N;
    let mut pages = [0usize; N];
    // SAFETY: XMem's own call.
    assert_eq!(
        unsafe { XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()) },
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

#[test]
fn a_write_through_one_view_is_told_at_every_view_once() {
    adapter();
    let (a, b, c) = (reserve(1), reserve(1), reserve(1));
    let [shared, alone] = physical_pages::<2>();
    map(a, &[shared]);
    map(b, &[shared]);
    map(c, &[alone]);
    // A new view is all written (`glue`'s touch), at every view of its page.
    for at in [a, b, c] {
        assert_eq!(ask(at).len(), PAGE / KPAGE);
        assert_eq!(ask(at), Vec::<usize>::new(), "RESET took every note");
    }
    write(b + 5 * KPAGE + 1, 7);
    // SAFETY: mapped above.
    assert_eq!(
        unsafe { ((a + 5 * KPAGE + 1) as *const u8).read_volatile() },
        7
    );
    assert_eq!(
        ask(a),
        vec![a + 5 * KPAGE],
        "the write through B is not told at A"
    );
    assert_eq!(ask(a), Vec::<usize>::new());
    assert_eq!(
        ask(b),
        vec![b + 5 * KPAGE],
        "the write through B is not told at B"
    );
    assert_eq!(ask(b), Vec::<usize>::new());
    // Without RESET it is told and stays.
    write(a + 9 * KPAGE, 1);
    assert_eq!(ask_range(b, PAGE, false).unwrap(), vec![b + 9 * KPAGE]);
    assert_eq!(ask(b), vec![b + 9 * KPAGE]);
    assert_eq!(ask(a), vec![a + 9 * KPAGE]);
    // Part of a page: only what is asked for is told, the rest stays for later.
    write(b + KPAGE, 1);
    write(b + 12 * KPAGE, 1);
    assert_eq!(ask_range(a, 8 * KPAGE, true).unwrap(), vec![a + KPAGE]);
    assert_eq!(ask(a), vec![a + 12 * KPAGE]);
    // A page mapped once is the kernel's answer.
    write(c + 3 * KPAGE, 1);
    assert_eq!(ask(c), vec![c + 3 * KPAGE]);
    assert_eq!(ask(c), Vec::<usize>::new());
}

/// A range over many pages, some shown elsewhere (in runs, as the title maps them), others
/// not: every write is told once at the address it shows at.
#[test]
fn a_long_range_with_some_pages_shown_elsewhere() {
    adapter();
    const N: usize = 8;
    let (big, other) = (reserve(N), reserve(N / 2));
    let pages = physical_pages::<N>();
    map(big, &pages);
    // The second half of `big` is shown again at `other`.
    map(other, &pages[N / 2..]);
    let _ = ask_range(big, N * PAGE, true).unwrap();
    let _ = ask_range(other, N / 2 * PAGE, true).unwrap();
    write(big + KPAGE, 1);
    write(other + PAGE + 2 * KPAGE, 1);
    write(big + 7 * PAGE, 1);
    assert_eq!(
        ask_range(big, N * PAGE, true).unwrap(),
        vec![big + KPAGE, big + 5 * PAGE + 2 * KPAGE, big + 7 * PAGE]
    );
    assert_eq!(
        ask_range(other, N / 2 * PAGE, true).unwrap(),
        vec![other + PAGE + 2 * KPAGE, other + 3 * PAGE]
    );
    assert_eq!(ask_range(big, N * PAGE, true).unwrap(), Vec::<usize>::new());
    assert_eq!(
        ask_range(other, N / 2 * PAGE, true).unwrap(),
        Vec::<usize>::new()
    );
}

/// What was written through a view is told at the page's other views after that view shows
/// another page, and the address that was the view is told everything (a new view).
#[test]
fn a_view_that_goes_away_leaves_its_writes_to_the_others() {
    adapter();
    let (a, b) = (reserve(1), reserve(1));
    let [shared, next] = physical_pages::<2>();
    map(a, &[shared]);
    map(b, &[shared]);
    let _ = (ask(a), ask(b));
    write(b + 4 * KPAGE, 3);
    map(b, &[next]);
    // All of the page at A: what was written through B's old view, and whatever a title
    // thread may have written through it between the change's `remapping` and its mapping
    // (`NATIV64_VICTORY_REMAP_CREDIT=0`: only the write found, `tests/ways_back.rs`).
    let all_a: Vec<usize> = (0..PAGE / KPAGE).map(|i| a + i * KPAGE).collect();
    assert_eq!(ask(a), all_a, "the write through the old view of B is lost");
    assert_eq!(
        ask(b).len(),
        PAGE / KPAGE,
        "B shows another page: all of it is new"
    );
    // A is alone now: the kernel's answer again.
    write(a, 1);
    assert_eq!(ask(a), vec![a]);
    write(b, 1);
    assert_eq!(ask(b), vec![b]);
    assert_eq!(ask(a), Vec::<usize>::new(), "A heard of B's new page");
}

/// A view of a page shown twice, unmapped (a tile left unmapped): the zeros are told at the
/// address, all of them, and what was written through it before is still told at the other.
#[test]
fn an_unmapped_view_is_all_written_and_leaves_its_writes_to_the_others() {
    adapter();
    let (a, b) = (reserve(1), reserve(1));
    let [shared] = physical_pages::<1>();
    map(a, &[shared]);
    map(b, &[shared]);
    let _ = (ask(a), ask(b));
    write(a + 3 * KPAGE, 2);
    assert!(unmap_pages(a, 1));
    // SAFETY: fresh zero memory, read/write.
    assert_eq!(unsafe { ((a + 3 * KPAGE) as *const u8).read_volatile() }, 0);
    let all: Vec<usize> = (0..PAGE / KPAGE).map(|i| a + i * KPAGE).collect();
    assert_eq!(ask(a), all, "the zeros at A are not told");
    assert_eq!(ask(a), Vec::<usize>::new());
    // (All of B's page: see `a_view_that_goes_away_leaves_its_writes_to_the_others`.)
    let all_b: Vec<usize> = (0..PAGE / KPAGE).map(|i| b + i * KPAGE).collect();
    assert_eq!(ask(b), all_b, "the write through A before its unmap is lost at B");
    // The two are no views of one page any more.
    write(a, 1);
    assert_eq!(ask(b), Vec::<usize>::new(), "B heard of a write to A's zeros");
    assert_eq!(ask(a), vec![a]);
}

/// A mapping call over a view of a page shown twice that fails before it changes anything (a
/// source that is no physical page, an unknown page number) loses no write: what was written
/// through either view before it is told at both, and the two stay views of one page.
#[test]
fn a_mapping_that_fails_loses_no_write() {
    adapter();
    let (a, b, plain) = (reserve(1), reserve(1), reserve(1));
    let [shared] = physical_pages::<1>();
    map(a, &[shared]);
    map(b, &[shared]);
    let _ = (ask(a), ask(b));
    write(b + 4 * KPAGE, 1);
    write(a + 7 * KPAGE, 1);
    assert!(!alias_pages(a, &[plain]), "a source that is no physical page");
    let unknown = shared + (1 << 30);
    // SAFETY: XMem's own call on a reservation of ours.
    assert!(unsafe { XMemMapPhysicalPages(a as *mut c_void, 1, &unknown) }.is_null());
    // SAFETY: still mapped.
    assert_eq!(unsafe { ((a + 4 * KPAGE) as *const u8).read_volatile() }, 1, "A still shows the page");
    assert_eq!(ask(a), vec![a + 4 * KPAGE, a + 7 * KPAGE], "a write before the failed call is lost at A");
    assert_eq!(ask(b), vec![b + 4 * KPAGE, b + 7 * KPAGE], "a write before the failed call is lost at B");
    // Still told at both after it.
    write(b + 9 * KPAGE, 1);
    assert_eq!(ask(a), vec![a + 9 * KPAGE], "a write through B after the failed call is lost at A");
    assert_eq!(ask(b), vec![b + 9 * KPAGE]);
}

/// A storage write into a page shown twice is told at both addresses.
#[test]
fn a_page_write_through_the_pool_is_told_at_every_view() {
    adapter();
    let (a, b) = (reserve(1), reserve(1));
    let [shared] = physical_pages::<1>();
    map(a, &[shared]);
    map(b, &[shared]);
    let _ = (ask(a), ask(b));
    write_pages(&[shared], 6 * KPAGE + 100, &[9u8; 8]).unwrap();
    assert_eq!(ask(a), vec![a + 6 * KPAGE]);
    assert_eq!(ask(b), vec![b + 6 * KPAGE]);
}

/// Several threads ask about views of the same pages while others write through them: every
/// write is told at every view, none twice in a row without a write between.
#[test]
fn threads_asking_about_views_of_the_same_pages_lose_no_write() {
    adapter();
    const VIEWS: usize = 3;
    let at: Vec<usize> = (0..VIEWS).map(|_| reserve(2)).collect();
    let pages = physical_pages::<2>();
    for &v in &at {
        map(v, &pages);
    }
    for &v in &at {
        let _ = ask_range(v, 2 * PAGE, true).unwrap();
    }
    // Each round: a write per view page part, then every view must hear all of them.
    std::thread::scope(|s| {
        for round in 0..200usize {
            let part = round % 32;
            let through = at[round % VIEWS];
            write(through + part * KPAGE, round as u8);
            let askers: Vec<_> = at
                .iter()
                .map(|&v| s.spawn(move || ask_range(v, 2 * PAGE, true).unwrap()))
                .collect();
            for (k, h) in askers.into_iter().enumerate() {
                let told = h.join().unwrap();
                assert_eq!(told, vec![at[k] + part * KPAGE], "round {round}, view {k}");
            }
        }
    });
}

/// What a question about a range shown elsewhere costs (ignored: a measurement), against
/// copying the range whole, which is what a refused question made victory-gpu do: a buffer
/// of 800 pages (50 MiB) shown again at four other addresses, as the world's biggest
/// buffers are (run 19), with one 4 KiB page in a hundred written between questions.
#[test]
#[ignore]
fn question_costs() {
    adapter();
    const N: usize = 800;
    let pages: Vec<usize> = {
        let mut n = N;
        let mut pages = vec![0usize; N];
        // SAFETY: XMem's own call.
        assert_eq!(
            unsafe { XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()) },
            1
        );
        pages
    };
    let at: Vec<usize> = (0..5).map(|_| reserve(N)).collect();
    for &v in &at {
        map(v, &pages);
    }
    let (big, len) = (at[0], N * PAGE);
    for &v in &at {
        let _ = ask_range(v, len, true).unwrap();
    }
    let mut copy = vec![0u8; len];
    let time = |f: &mut dyn FnMut()| {
        let mut best = f64::MAX;
        for _ in 0..9 {
            let t = std::time::Instant::now();
            f();
            best = best.min(t.elapsed().as_secs_f64());
        }
        best * 1e3
    };
    let mut k = 0usize;
    let asked = time(&mut || {
        for i in 0..N * 16 / 100 {
            write(at[1 + (i + k) % 4] + ((i * 6151 + k) % (N * 16)) * KPAGE, 1);
        }
        k += 1;
        let told = ask_range(big, len, true).unwrap();
        assert!(!told.is_empty());
    });
    let nothing = time(&mut || {
        let _ = ask_range(big, len, true).unwrap();
    });
    let aliased = time(&mut || assert!(nativ64_gpu::xmem::is_aliased(big, big + len)));
    // SAFETY: the copy's own buffer and mapped title memory.
    let whole = time(&mut || unsafe {
        std::ptr::copy_nonoverlapping(
            std::hint::black_box(big as *const u8),
            copy.as_mut_ptr(),
            len,
        );
        std::hint::black_box(&mut copy);
    });
    println!(
        "50 MiB shown at 5 addresses: a question with 128 pages written {asked:.3} ms, with none {nothing:.3} ms; \
         is_aliased (the refusal) {aliased:.3} ms; copying it whole {whole:.3} ms"
    );
}

/// What a small question costs while another thread asks about 512 MiB of scattered views and
/// a third maps pages (ignored: a measurement). With `NATIV64_VICTORY_ALIAS_WATCH=0` the
/// small question looks for other views in XMem's tables under the pool's lock, which a
/// mapping holds while the kernel maps, and the kernel's mapping waits for the big question.
#[test]
#[ignore]
fn question_costs_beside_mapping_and_big_questions() {
    use std::sync::atomic::{AtomicBool, Ordering};
    adapter();
    const BIG: usize = 8192;
    let big = reserve(BIG);
    let pages: Vec<usize> = {
        let mut n = BIG;
        let mut pages = vec![0usize; n];
        // SAFETY: XMem's own call.
        assert_eq!(
            unsafe { XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()) },
            1
        );
        pages
    };
    // Every page a mapping of its own (scattered in the pool file), as in the title.
    for i in 0..BIG {
        map(big + i * PAGE, &[pages[i * 4099 % BIG]]);
    }
    let small = reserve(2);
    map(small, &physical_pages::<2>());
    let moving = reserve(16);
    let moved = physical_pages::<32>();
    let _ = ask_range(big, BIG * PAGE, true).unwrap();
    let stop = AtomicBool::new(false);
    let mut lat: Vec<f64> = Vec::new();
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut k = 0;
            while !stop.load(Ordering::Relaxed) {
                for i in 0..16 {
                    write(big + ((k * 977 + i * 131) % (BIG * 16)) * KPAGE, 1);
                }
                let _ = ask_range(big, BIG * PAGE, true).unwrap();
                k += 1;
            }
        });
        s.spawn(|| {
            let mut k = 0;
            while !stop.load(Ordering::Relaxed) {
                map(moving + (k % 16) * PAGE, &[moved[k % 32]]);
                k += 1;
            }
        });
        for i in 0..3000 {
            write(small + (i % 32) * KPAGE, 1);
            let t = std::time::Instant::now();
            let _ = ask_range(small, 2 * PAGE, true).unwrap();
            lat.push(t.elapsed().as_secs_f64() * 1e6);
        }
        stop.store(true, Ordering::Relaxed);
    });
    lat.sort_by(f64::total_cmp);
    let mean = lat.iter().sum::<f64>() / lat.len() as f64;
    println!(
        "a small question beside mappings and 512 MiB questions (NATIV64_VICTORY_ALIAS_WATCH={}): mean {mean:.1} us, median {:.1}, 99th {:.1}, most {:.1}",
        std::env::var("NATIV64_VICTORY_ALIAS_WATCH").unwrap_or_else(|_| "1".into()),
        lat[lat.len() / 2],
        lat[lat.len() * 99 / 100],
        lat[lat.len() - 1]
    );
}
