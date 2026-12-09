use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

#[derive(Debug, PartialEq)]
enum Step {
    Slept { spins: u32, duration: Duration },
    Copied,
}

thread_local! {
    static SPINS: Cell<u32> = const { Cell::new(0) };
    static STEPS: RefCell<Option<Sender<(Step, Sender<()>)>>> = const { RefCell::new(None) };
}

// Only the instrumented reader pauses. Dropping the reply lets it continue.
fn pause_at(step: Step) {
    STEPS.with_borrow(|steps| {
        if let Some(steps) = steps {
            let (resume, wait) = channel();
            if steps.send((step, resume)).is_ok() {
                let _ = wait.recv();
            }
        }
    });
}

pub(super) fn spin_loop() {
    std::hint::spin_loop();
    SPINS.set(SPINS.get().saturating_add(1));
}

pub(super) fn sleep(duration: Duration) {
    std::thread::sleep(duration);
    pause_at(Step::Slept {
        spins: SPINS.replace(0),
        duration,
    });
}

pub(super) fn read_words<const N: usize>(handle: u64) -> [u32; N] {
    let words = super::read_words(handle);
    pause_at(Step::Copied);
    words
}

#[test]
fn contended_reader_retries_until_the_record_is_published() {
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let handle = record as u64;
    let first = [1; 8];
    let last = [2; 8];

    std::thread::scope(|scope| {
        let (steps, events) = channel();
        let next = || {
            events
                .recv_timeout(Duration::from_secs(10))
                .expect("reader did not reach checkpoint")
        };
        let writer = super::writing(handle);
        // SAFETY: this aligned slot outlives the reader; it has not started yet.
        unsafe { (*record)[0] = first[0] };
        let reader = scope.spawn(move || {
            STEPS.set(Some(steps));
            super::read_record::<8>(handle)
        });

        let (step, resume) = next();
        assert_eq!(
            step,
            Step::Slept {
                spins: super::READ_SPINS,
                duration: Duration::from_millis(1)
            }
        );
        // SAFETY: the reader is paused after sleeping. Finish the partial record.
        unsafe { record.write(first) };
        drop(writer);
        drop(resume);

        // Other tests may briefly write a different slot in the same stripe.
        let resume = loop {
            let (step, resume) = next();
            if step == Step::Copied {
                break resume;
            }
        };
        let writer = super::writing(handle);
        // SAFETY: the reader copied the first record and is paused before validation.
        unsafe { record.write(last) };
        drop(writer);
        drop(events);
        drop(resume);
        assert_eq!(reader.join().unwrap(), last);
    });
}

#[test]
fn descriptor_copy_retries_a_changed_source_including_its_carried_words() {
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut src = Slot([1; 8]);
    let mut dst = Slot([0; 8]);
    let (a, b) = (&raw mut src.0 as u64, &raw mut dst.0 as u64);
    std::thread::scope(|scope| {
        let (steps, events) = channel();
        let copier = scope.spawn(move || {
            STEPS.set(Some(steps));
            super::copy_simple(std::ptr::null(), 1, b, a, super::VIEWS_KIND);
        });
        // The global stripe can be busy with an unrelated parallel test.
        let resume = loop {
            let (step, resume) = events.recv_timeout(Duration::from_secs(5)).unwrap();
            if step == Step::Copied { break resume; }
        };
        { let _w = super::writing(a); src.0 = [2,3,4,5,6,7,8,9]; }
        drop(events);
        drop(resume);
        copier.join().unwrap();
    });
    assert_eq!(dst.0, src.0);
}

#[test]
fn overlapping_views_and_disjoint_ranges_preserve_whole_slots() {
    let mut slots = [[1u32;8], [2;8], [3;8], [4;8]];
    let a = slots.as_mut_ptr() as u64;
    super::copy_simple(std::ptr::null(), 3, a+32, a, super::VIEWS_KIND);
    assert_eq!(slots, [[1;8],[1;8],[2;8],[3;8]]);
    let mut gathered = [[0u32;8];3];
    let b = gathered.as_mut_ptr() as u64;
    super::copy(std::ptr::null(), 2, [b, b+64].as_ptr(), [2,1].as_ptr(),
        2, [a+96,a+32].as_ptr(), [1,2].as_ptr(), super::VIEWS_KIND);
    assert_eq!(gathered, [[3;8],[1;8],[2;8]]);
}
