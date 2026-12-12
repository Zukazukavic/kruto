use std::cell::RefCell;
use std::fs;

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};

use super::*;

const PSO: &str = "0123456789abcdef0123456789abcdef";
const A: WindowsIdentity = WindowsIdentity {
    adapter: [0xA1; 32],
    driver: 10,
    pix: false,
};
const BLOB_A: &[u8] = b"driver blob made by A";
const BLOB_B: &[u8] = b"driver blob made by B";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        // The clock alone is not enough: tests that start on other threads
        // in the same tick got one folder, and the first to end deleted it
        // under the others (a blob read back as compiled). The count makes
        // each name this process's own.
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("larp-pso-test-{}-{nonce}-{seq}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The diagnostic join fixture calls the real lookup on each source while a maker is active.
pub(in crate::pipeline) fn exercise_blob_sources() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    assert!(!store.on_disk(PSO));
    assert!(matches!(read(&store, PSO), Found::Absent));
    store.pending.lock().unwrap().insert(PSO.into(), Arc::from(BLOB_A));
    assert!(matches!(read(&store, PSO), Found::Blob(_)));
    assert!(store.on_disk(PSO));
    store.pending.lock().unwrap().clear();
    let dir = store.entries.as_ref().unwrap();
    write(dir, PSO, BLOB_B, false);
    let (_, passed) = unless_on_disk(true, || pipeline_in::<()>(Some(&store), PSO, "graphics",
        |_| panic!("a warm hit should not reach the driver"), |_| unreachable!()));
    assert!(passed);
    assert!(matches!(read(&store, PSO), Found::Blob(_)));
    fs::write(path_of(dir, PSO), b"short header").unwrap();
    assert!(matches!(read(&store, PSO), Found::Damaged));
}

/// Tests run on many threads, and each `Scratch` has to be its own: two
/// tests that start in the same clock tick must not share (and then delete)
/// one folder.
#[test]
fn scratch_folders_made_at_once_on_many_threads_are_all_different() {
    const THREADS: usize = 16;
    for _ in 0..50 {
        let start = std::sync::Barrier::new(THREADS);
        let paths: Vec<PathBuf> = std::thread::scope(|s| {
            let made: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        let scratch = Scratch::new();
                        let path = scratch.0.clone();
                        std::mem::forget(scratch);
                        path
                    })
                })
                .collect();
            made.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        for path in &unique {
            let _ = fs::remove_dir_all(path);
        }
        assert_eq!(unique.len(), paths.len(), "two scratch folders got one name");
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Call<T> {
    Accepted(T),
    Rejected(T),
    Compiled,
}

#[derive(Default)]
struct Driver(RefCell<Vec<Call<Vec<u8>>>>);

impl Driver {
    fn request(&self, store: &Store, own: &[u8], warmup: bool) -> bool {
        let (result, skipped) = unless_on_disk(warmup, || {
            pipeline_in(
                Some(store),
                PSO,
                "graphics",
                |cached| {
                    let mut calls = self.0.borrow_mut();
                    match cached {
                        Some(cached) if cached == own => {
                            calls.push(Call::Accepted(cached.to_vec()))
                        }
                        Some(cached) => {
                            calls.push(Call::Rejected(cached.to_vec()));
                            return Err(E_INVALIDARG.into());
                        }
                        None => calls.push(Call::Compiled),
                    }
                    Ok(Arc::<[u8]>::from(own))
                },
                |pso| Ok(pso.clone()),
            )
        });
        if skipped {
            assert_eq!(result.unwrap_err().code(), E_ABORT);
        } else {
            assert_eq!(&*result.unwrap(), own);
        }
        skipped
    }

    fn assert_calls(&self, expected: &[Call<&[u8]>]) {
        let calls = self.0.take();
        let actual: Vec<_> = calls
            .iter()
            .map(|call| match call {
                Call::Accepted(blob) => Call::Accepted(blob.as_slice()),
                Call::Rejected(blob) => Call::Rejected(blob.as_slice()),
                Call::Compiled => Call::Compiled,
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

fn disk(root: &Path, identity: WindowsIdentity) -> Store {
    Store::new(root, Scope::NativeWindows(Some(identity)))
}

fn entry(store: &Store) -> PathBuf {
    path_of(store.entries.as_deref().unwrap(), PSO)
}

fn await_persistence(store: &Store, blob: &[u8]) {
    const HANG_GUARD: Duration = Duration::from_secs(120);
    let path = entry(store);
    let began = Instant::now();
    // The writer forgets each pending entry after the write attempt, even on failure.
    while !store.pending.lock().unwrap().is_empty() {
        assert!(began.elapsed() < HANG_GUARD, "writer did not finish: {path:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    let bytes = [header(blob).as_slice(), blob].concat();
    assert_eq!(fs::read(&path).unwrap(), bytes, "wrong entry on disk: {path:?}");
}

#[test]
fn disk_queue_charges_until_write_and_releases_on_every_exit() {
    assert_eq!(queue_limit(None), 16 << 20);
    assert_eq!(queue_limit(Some(6400 << 20)), 64 << 20);
    assert_eq!(queue_limit(Some(u64::MAX)), 256 << 20);
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let dir = store.entries.as_deref().unwrap();
    let budget = Arc::new(ByteBudget { limit: 6, ..Default::default() });
    let used = || *budget.used.lock().unwrap();
    let (tx, rx) = channel();
    let offer = |name, bytes: &[u8], replace, wait, preload| {
        enqueue(&budget, dir, &store.pending, name, Arc::from(bytes), replace, wait, preload,
            |job| tx.send(job).map_err(|e| e.0));
    };
    let now = Duration::ZERO;
    offer(PSO, b"old", false, now, false);
    offer(PSO, b"dup", false, now, false);
    assert_eq!(used(), 3);
    offer(PSO, b"new", true, now, false);
    assert_eq!(used(), 6);
    let Job::Entry(old) = rx.recv().unwrap() else { unreachable!() };
    write(&old.dir, &old.name, &old.blob, old.replace);
    drop(old);
    assert!(matches!(read(&store, PSO), Found::Blob(b) if &*b == b"new"));
    assert_eq!(used(), 3);
    offer("aa12", b"busy", false, now, false);
    offer("aa12", b"oversized", false, now, false);
    assert_eq!(budget.waits.load(Relaxed), 0);
    offer("aa12", b"busy", false, Duration::from_millis(1), false);
    assert_eq!(budget.drops.load(Relaxed), 3);
    assert_eq!(budget.waits.load(Relaxed), 1);
    assert!(!store.on_disk("aa12"));
    // Prepare cannot throw away the only blob when a worker exceeds the limit.
    offer("aa12", b"oversized", false, Duration::from_secs(1), true);
    assert!(matches!(read(&store, "aa12"), Found::Blob(b) if &*b == b"oversized"));
    assert_eq!(budget.spills.load(Relaxed), 1);
    let Job::Entry(new) = rx.recv().unwrap() else { unreachable!() };
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| offer("bb12", b"second", false, Duration::from_secs(5), false));
        let start = Instant::now();
        while budget.waits.load(Relaxed) < 2 {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        // Slow writer: a waiter must leave the pending map available for lookups.
        assert!(store.on_disk(PSO));
        write(&new.dir, &new.name, &new.blob, new.replace);
        drop(new);
        worker.join().unwrap();
    });
    assert!(matches!(read(&store, PSO), Found::Blob(b) if &*b == b"new"));
    let Job::Entry(failed) = rx.try_recv().unwrap() else { unreachable!() };
    fs::write(dir.join("bb"), b"not a directory").unwrap();
    write(&failed.dir, &failed.name, &failed.blob, false);
    drop(failed);
    assert!(!store.on_disk("bb12"));
    assert_eq!(used(), 0);
    drop(rx);
    offer("dd12", b"lost", false, now, false);
    assert!(store.pending.lock().unwrap().is_empty());
    assert_eq!(budget.drops.load(Relaxed), 4);
    offer("dd12", b"saved", false, Duration::from_millis(1), true);
    assert!(matches!(read(&store, "dd12"), Found::Blob(b) if &*b == b"saved"));
    assert!(store.pending.lock().unwrap().is_empty());
    assert_eq!(budget.peak.load(Relaxed), 6);
    assert_eq!(used(), 0);
}

#[test]
fn resident_warmup_materializes_a_graphics_blob_that_default_warmup_skips() {
    use super::super::make::Pending;

    let scratch = Scratch::new();
    let driver = Driver::default();
    let first_run = disk(&scratch.0, A);
    assert!(!driver.request(&first_run, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&first_run, BLOB_A);
    drop(first_run);

    let store = disk(&scratch.0, A);
    let default = Pending::new(Vec::new(), None);
    assert!(driver.request(&store, BLOB_A, default.needs_blob_only(false)));
    driver.assert_calls(&[]);
    assert!(default.release_if_unasked(false));

    let resident = Pending::new(Vec::new(), None);
    assert!(!driver.request(&store, BLOB_A, resident.needs_blob_only(true)));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert!(!resident.release_if_unasked(true));
}

fn a_b_a(identity_b: WindowsIdentity) {
    let scratch = Scratch::new();
    let driver = Driver::default();

    let a = disk(&scratch.0, A);
    assert!(
        !driver.request(&a, BLOB_A, true),
        "A's initial warmup must miss"
    );
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let b = disk(&scratch.0, identity_b);
    assert!(
        !b.on_disk(PSO),
        "A's on-disk blob must not be a warmup hit for B"
    );
    assert!(!driver.request(&b, BLOB_B, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&b, BLOB_B);
    drop(b);

    // Reopen with empty in-memory queues. Both entries must survive on disk.
    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    for (store, blob) in [(&a, BLOB_A), (&b, BLOB_B)] {
        assert!(
            driver.request(store, blob, true),
            "warmup must find this configuration's file"
        );
        driver.assert_calls(&[]);
        assert!(!driver.request(store, blob, false));
        driver.assert_calls(&[Call::Accepted(blob)]);
    }
}

#[test]
fn adapter_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity {
        adapter: [0xB2; 32],
        ..A
    });
}

#[test]
fn driver_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { driver: 20, ..A });
}

#[test]
fn pix_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { pix: true, ..A });
}

#[test]
fn legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let legacy_blobs = [
        ("blobs", b"legacy default blob".as_slice()),
        ("blobs-pix", b"legacy PIX blob".as_slice()),
    ];
    for (folder, blob) in legacy_blobs {
        write(&scratch.0.join(folder), PSO, blob, false);
    }

    let memory = Store::new(&scratch.0, Scope::NativeWindows(None));
    assert!(memory.entries.is_none());
    assert!(!driver.request(&memory, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(driver.request(&memory, BLOB_A, true));
    assert!(!driver.request(&memory, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    drop(memory);

    let next_process = Store::new(&scratch.0, Scope::NativeWindows(None));
    assert!(!next_process.on_disk(PSO));
    assert_eq!(
        fs::read_dir(&scratch.0).unwrap().count(),
        legacy_blobs.len()
    );
    assert!(!driver.request(&next_process, BLOB_B, false));
    driver.assert_calls(&[Call::Compiled]);

    for pix in [false, true] {
        let store = disk(&scratch.0, WindowsIdentity { pix, ..A });
        assert!(!driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, BLOB_A);
    }
    for (folder, blob) in legacy_blobs {
        assert_eq!(
            fs::read(path_of(&scratch.0.join(folder), PSO)).unwrap(),
            [header(blob).as_slice(), blob].concat()
        );
    }
}

#[test]
fn corrupt_or_refused_blob_is_repaired_once_and_other_scope_stays_warm() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let identity_b = WindowsIdentity { driver: 20, ..A };
    for (identity, blob) in [(A, BLOB_A), (identity_b, BLOB_B)] {
        let store = disk(&scratch.0, identity);
        driver.request(&store, blob, false);
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, blob);
    }

    let a = disk(&scratch.0, A);
    let path = entry(&a);
    let mut broken = fs::read(&path).unwrap();
    broken[HEADER] ^= 1;
    fs::write(&path, broken).unwrap();
    assert!(
        a.on_disk(PSO),
        "prewarm stat still sees a file of the expected size"
    );
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Compiled]); // The failed checksum stopped the driver call.
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);

    let incompatible = b"intact blob the test driver will reject";
    write(a.entries.as_deref().unwrap(), PSO, incompatible, true);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Rejected(incompatible), Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    driver.request(&a, BLOB_A, false);
    driver.request(&b, BLOB_B, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A), Call::Accepted(BLOB_B)]);
}

#[test]
fn wine_preserves_existing_blob_paths_and_reads() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let build = "0123456789abcdef";
    for (pix, vkd3d, folder) in [
        (false, None, "blobs"),
        (false, Some(build), "blobs-0123456789abcdef"),
        (true, Some(build), "blobs-pix"),
    ] {
        let legacy = scratch.0.join(folder);
        write(&legacy, PSO, BLOB_A, false);
        let store = Store::new(&scratch.0, Scope::Wine { pix, vkd3d });
        assert_eq!(store.entries.as_deref(), Some(legacy.as_path()));
        assert!(driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[]);
        driver.request(&store, BLOB_A, false);
        driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    }
}

#[test]
fn pipeline_blobs_switch_turns_off_only_on_zero_or_off() {
    assert!(blobs_switch(None));
    assert!(blobs_switch(Some("1")));
    assert!(blobs_switch(Some("")));
    assert!(!blobs_switch(Some("0")));
    assert!(!blobs_switch(Some(" 0 ")));
    assert!(!blobs_switch(Some("OFF")));
}

/// The only user of [`in_play`] among the tests, so no other test writes
/// these counters.
#[test]
fn in_play_splits_creations_from_their_blob_and_compiled() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let driver = Driver::default();
    let (before_from_blob, before_compiled) = in_play_counts();

    // No entry yet: compiled without one, its blob kept for the next.
    in_play(|| true, || driver.request(&store, BLOB_A, false));
    // The kept blob: created from it.
    in_play(|| true, || driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled, Call::Accepted(BLOB_A)]);

    let (from_blob, compiled) = in_play_counts();
    assert_eq!(compiled.n, before_compiled.n + 1);
    assert_eq!(from_blob.n, before_from_blob.n + 1);
    assert!(compiled.total_ms >= before_compiled.total_ms);
    assert!(from_blob.total_ms >= before_from_blob.total_ms);

    // Nobody waited for it: not counted, inside `in_play` or outside.
    in_play(|| false, || driver.request(&store, BLOB_A, false));
    driver.request(&store, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A), Call::Accepted(BLOB_A)]);
    assert_eq!(in_play_counts(), (from_blob, compiled));

    // A title thread started waiting while the creation was under way (a
    // worker in the driver's call): asked after it, so counted.
    let waited = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let (started, making) = std::sync::mpsc::sync_channel(0);
        let (resume, waiting) = std::sync::mpsc::sync_channel(0);
        let (flag, store) = (&waited, &store);
        s.spawn(move || {
            in_play(|| flag.load(Relaxed), || {
                pipeline_in(Some(store), PSO, "graphics", |blob| {
                    assert_eq!(blob, Some(BLOB_A));
                    started.send(()).unwrap();
                    waiting.recv().unwrap();
                    Ok(())
                }, |_| unreachable!()).unwrap();
            });
        });
        making.recv().unwrap();
        waited.store(true, Relaxed);
        resume.send(()).unwrap();
    });
    let (after_from_blob, after_compiled) = in_play_counts();
    assert_eq!(after_from_blob.n, from_blob.n + 1);
    assert_eq!(after_compiled.n, compiled.n);

    // A cached warmup skipped by unless_on_disk created no PSO. Do not
    // attribute the previous call on this thread to this attempt.
    assert!(in_play(|| true, || driver.request(&store, BLOB_A, true)));
    assert_eq!(in_play_counts(), (after_from_blob, after_compiled));
}

#[cfg(larp_linux_d3d12)]
#[test]
fn native_probe_uses_legacy_fnv_only_without_a_manifest() {
    use super::super::manifest::Mode;
    let legacy = native_id(b"hello", Mode::Off, |_| panic!("probed strict identity")).unwrap();
    assert_eq!(legacy, "a430d84680aabd0b");
    for mode in [Mode::On, Mode::Verify] {
        assert!(native_id(b"hello", mode, |_| None).is_none());
        assert_eq!(native_id(b"hello", mode, |_| Some("strict".into())).as_deref(), Some("strict"));
    }
}

#[cfg(larp_linux_d3d12)]
#[test]
fn strict_retention_keeps_recent_and_in_use_scopes_and_leaves_legacy_alone() {
    let scratch = Scratch::new();
    let root = &scratch.0;
    let legacy = root.join("blobs-a430d84680aabd0b");
    fs::create_dir(&legacy).unwrap();
    let acquire = |n: u64| retention::acquire(root, &format!("{n:064x}")).unwrap();
    let (active, lease) = acquire(0);
    let mut paths = Vec::new();
    for n in 1..5 {
        let (path, file) = acquire(n);
        // Force deterministic ordering even on a coarse filesystem clock.
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(n)).unwrap();
        paths.push(path);
        lease.set_modified(std::time::UNIX_EPOCH).unwrap();
    }
    assert!(active.is_dir() && !paths[0].exists());
    assert!(paths[1..].iter().all(|p| p.is_dir()));
    drop(lease);
    let _next = acquire(5);
    assert!(!active.exists() && !paths[1].exists());
    assert!(legacy.is_dir());
}
