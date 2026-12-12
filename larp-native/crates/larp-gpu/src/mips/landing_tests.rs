use super::*;

thread_local! {
    pub(super) static PANIC_DURING_TRIM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static PANIC_ON_MISSING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static AFTER_DETILE: std::cell::Cell<Option<fn(&Detiled)>> = const { std::cell::Cell::new(None) };
}

fn test_handle() -> (u64, u64) {
    // 16x16 RGBA8, one slice, two levels.
    let desc = [3, 0, 0, 0, 16, 0, 16, 2 << 16 | 1, 28, 1, 0, 0, 0, 0];
    let size = crate::resource::placed_layout(&desc).unwrap().size;
    let handle = hand_out(&Range {
        kind: Kind::InPlace,
        texinfo: 0,
        class: 0,
        desc,
        first: 0,
        size,
        cpu_read: true,
        shifted: false,
        content: None,
    });
    (handle, size)
}

// Two buffers for one change. The change to level 1 behind it has no reads.
fn pending() -> (u64, Destination, Destination) {
    let (handle, size) = test_handle();
    let buffer = || destination(read_into(handle, 0, size) as usize, size as usize);
    let (a, b) = (buffer(), buffer());
    issued(handle);
    set_levels(handle, 1);
    issued(handle);
    (handle, a, b)
}

fn inject(d: &Detiled) {
    assert!(d.upload.is_some(), "test must have an unpublished upload");
    panic!("injected detile panic");
}

fn panic_landing(buffer: Destination, hook: fn(&Detiled)) {
    AFTER_DETILE.set(Some(hook));
    let err = std::panic::catch_unwind(|| landed(buffer, true)).unwrap_err();
    assert_eq!(err.downcast_ref::<&str>(), Some(&"injected detile panic"));
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_mip_detile_unwind_retires_only_its_buffer_and_advances() {
    let _gpu = crate::gputest::gpu();
    let (handle, a, b) = pending();
    panic_landing(a, inject);
    with_mips(|m| {
        let r = record(m, handle).unwrap();
        assert_eq!(
            r.changes[0].open, 1,
            "the other buffer is still outstanding"
        );
        assert!(r.changes[0].done.is_empty());
        assert!(r.cpu_image.is_none());
    });
    // Even if detiling unwinds through (and poisons) the mip lock,
    // cleanup must take the lock again and complete both issued changes.
    panic_landing(b, |d| with_mips(|_| inject(d)));
    with_mips(|m| {
        let r = record(m, handle).unwrap();
        assert!(r.changes.is_empty());
        assert_eq!(r.shown.as_ref().unwrap().0, 1);
    });
    assert!(!take().iter().any(|op| matches!(op, Op::Upload { .. })));
    release(handle);
    crate::gputest::check("discarded mip uploads");
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_mip_success_retires_only_its_buffer() {
    let _gpu = crate::gputest::gpu();
    let (handle, a, b) = pending();
    landed(a, true);
    with_mips(|m| {
        let r = record(m, handle).unwrap();
        assert_eq!(r.changes[0].open, 1);
        assert!(r.changes[0].done.contains(&(0, 0)));
        assert!(r.cpu_image.is_some());
    });
    landed(b, true);
    with_mips(|m| assert!(record(m, handle).unwrap().changes.is_empty()));
    assert_eq!(
        take()
            .iter()
            .filter(|op| matches!(op, Op::Upload { .. }))
            .count(),
        2
    );
    release(handle);
    crate::gputest::check("landed mip uploads");
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_mip_cleanup_panic_after_pop_visits_ready_successor() {
    let _gpu = crate::gputest::gpu();
    let (handle, a, b) = pending();
    panic_landing(a, inject);
    PANIC_ON_MISSING.set(true);
    panic_landing(b, inject);
    assert!(!PANIC_ON_MISSING.get(), "must reach complete after the pop");
    with_mips(|m| {
        let r = record(m, handle).unwrap();
        assert!(r.changes.is_empty(), "ready successor was stranded");
        assert_eq!(r.shown.as_ref().unwrap().0, 1);
    });
    // The failed first change was not shown or used as a copy source.
    assert!(matches!(take().as_slice(), [Op::Shows { handle: h, .. }] if *h == handle));
    release(handle);
    crate::gputest::check("advance after a missing-piece warning panicked");
}

// Unsupported description: exercise the real record/queue without a device.
fn unhosted_handle() -> u64 {
    hand_out(&Range {
        kind: Kind::InPlace,
        texinfo: 0,
        class: 0,
        desc: [0; 14],
        first: 0,
        size: 1,
        cpu_read: true,
        shifted: false,
        content: None,
    })
}

#[test]
fn serial_exhaustion_leaves_the_change_queue_untouched() {
    let handle = unhosted_handle();
    let mut exhausted = u64::MAX; // Do not change the process-wide allocator.
    with_mips(|m| {
        let r = record_in(&mut m.slots, handle).unwrap();
        assert!(open_change(&mut m.store, &mut exhausted, r, 1, (1, 1)).is_none());
        assert_eq!((r.target, r.changes.len(), exhausted), (0, 1, u64::MAX));
    });
    release(handle);
}

#[test]
fn stale_landing_does_not_retire_a_replacement_change() {
    let handle = unhosted_handle();
    let other = unhosted_handle();
    let stale = with_mips(|m| {
        let old = &mut record(m, handle).unwrap().changes[0];
        old.open += 1;
        let guard = Landing(Some((handle, old.id)));
        // Put a fresh record in exactly the old slot, preserving *all* handle
        // bits, as after a full generation wrap. No 65,535-release loop.
        let indices = [handle, other].map(|h| parts(h).unwrap().0 as usize);
        let [a, b] = m.slots.get_disjoint_mut(indices).unwrap();
        std::mem::swap(&mut a.record, &mut b.record);
        guard
    });
    release(other); // The old record, with its buffer still outstanding.
    let buffer = destination(read_into(handle, 0, 1) as usize, 1);
    issued(handle);
    set_levels(handle, 0);
    issued(handle);
    drop(stale);
    let open = with_mips(|m| {
        record(m, handle)
            .unwrap()
            .changes
            .iter()
            .map(|c| c.open)
            .collect::<Vec<_>>()
    });
    landed(buffer, true);
    release(handle);
    assert_eq!(open, [1, 0], "stale cleanup changed the replacement queue");
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_mip_shrink_copies_the_published_texture_after_trim_panics() {
    let _gpu = crate::gputest::gpu();
    let desc = [3, 0, 0, 0, 16, 0, 16, 3 << 16 | 1, 28, 1, 0, 0, 0, 0];
    let size = crate::resource::placed_layout(&desc).unwrap().size;
    let handle = hand_out(&Range {
        kind: Kind::InPlace,
        texinfo: 0,
        class: 0,
        desc,
        first: 1,
        size,
        cpu_read: false,
        shifted: false,
        content: Some(Content { path: 1, index: 1 }),
    });
    let read = || destination(read_into(handle, 0, size) as usize, size as usize);
    let a = read();
    issued(handle);
    landed(a, true);
    // Materialize the old named texture so releasing its last user calls trim.
    let first = take();
    let Some(Op::Shows { hosted, .. }) = first.last() else {
        panic!("no initial texture")
    };
    hosted.texture(crate::texevents::Maker::Drain).unwrap();

    set_levels(handle, 0);
    let b = read();
    issued(handle);
    set_levels(handle, 2);
    issued(handle); // Ready shrink, queued behind the grow.
    PANIC_DURING_TRIM.set(true);
    let err = std::panic::catch_unwind(|| landed(b, true)).unwrap_err();
    assert_eq!(err.downcast_ref::<&str>(), Some(&"injected trim panic"));
    let ops = take();
    let [
        Op::Upload { .. },
        Op::Copy { .. },
        Op::Shows { hosted: grow, .. },
        Op::Copy { from, into, .. },
        Op::Shows { hosted: shrink, .. },
    ] = ops.as_slice()
    else {
        panic!("expected a grow followed by a shrink");
    };
    assert!(
        Arc::ptr_eq(from, grow),
        "shrink copied the stale pre-grow texture"
    );
    assert!(Arc::ptr_eq(into, shrink));
    with_mips(|m| {
        let r = record(m, handle).unwrap();
        assert!(Arc::ptr_eq(&r.shown.as_ref().unwrap().2, shrink));
        assert!(r.changes.is_empty());
    });
    // One drain, two exchanges. The grow must become visible first even
    // though the final descriptors are rebuilt only for the shrink.
    for op in &ops {
        if let Op::Shows { handle: h, hosted, last_io } = op {
            hosted.set_sent(1);
            crate::texevents::handle_sent(*h, hosted, *last_io);
            sent(*h);
            assert!(crate::texevents::shows_texture(*h, hosted));
        }
    }
    assert!(crate::texevents::shows_texture(handle, shrink));
    release(handle);
    crate::gputest::check("shrink after a trim panic");
}

thread_local! {
    /// Interleave work at the speculative allocator, or inject an allocation failure.
    pub(super) static AT_CREATE: std::cell::Cell<Option<Box<dyn FnOnce() -> bool>>> = const { std::cell::Cell::new(None) };
}

fn target(handle: u64) -> Arc<Hosted> {
    with_mips(|m| {
        record(m, handle)
            .unwrap()
            .changes
            .back()
            .unwrap()
            .hosted
            .clone()
            .unwrap()
    })
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_offsubmit_no_read_at_issue() {
    let _gpu = crate::gputest::gpu();
    for early in [false, true] {
        let (handle, _) = test_handle();
        issued_with(handle, false);
        set_levels(handle, 1);
        let hosted = target(handle);
        issued_with(handle, early);
        let made = hosted.made().is_some();
        release(handle);
        drop(take());
        assert_eq!(made, early);
    }
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_offsubmit_upgrade_at_completion() {
    let _gpu = crate::gputest::gpu();
    for early in [false, true] {
        let (handle, size) = test_handle();
        issued_with(handle, false);
        set_levels(handle, 1);
        issued_with(handle, false);
        set_levels(handle, 0);
        let hosted = target(handle);
        let buf = destination(read_into(handle, 0, size) as usize, size as usize);
        issued_with(handle, early);
        assert!(hosted.made().is_none());
        landed_with(buf, true, early);
        let made = hosted.made().is_some();
        release(handle);
        drop(take());
        assert_eq!(made, early);
    }
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_offsubmit_failed_creation_allows_drain_retry() {
    let _gpu = crate::gputest::gpu();
    let (handle, _) = test_handle();
    let hosted = target(handle);
    let [off, submit, failed, visible] = creation::test_counts();
    AT_CREATE.set(Some(Box::new(|| false)));
    issued_with(handle, true);
    let attempted = AT_CREATE.take().is_none();
    assert!(hosted.made().is_none());
    let retried = hosted.texture(crate::texevents::Maker::Drain).is_some();
    release(handle);
    drop(take());
    assert!(attempted && retried);
    assert_eq!(
        creation::test_counts(),
        [off, submit + 1, failed + 1, visible]
    );
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_offsubmit_cancel_during_creation() {
    let _gpu = crate::gputest::gpu();
    let (handle, a, b) = pending();
    // Cancel a sibling while the successful completion is in the allocator.
    // Only the success's share of open remains, and the shrink must wait.
    AT_CREATE.set(Some(Box::new(move || {
        landed_with(b, false, true);
        with_mips(|m| assert_eq!(record(m, handle).unwrap().changes[0].open, 1));
        true
    })));
    landed_with(a, true, true);
    let attempted = AT_CREATE.take().is_none();
    let advanced = with_mips(|m| record(m, handle).unwrap().changes.is_empty());
    release(handle);
    let uploads = take()
        .iter()
        .filter(|op| matches!(op, Op::Upload { .. }))
        .count();
    assert!(attempted && advanced && uploads == 1);
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_offsubmit_stale_issue_after_slot_reuse() {
    let _gpu = crate::gputest::gpu();
    let (handle, _) = test_handle();
    let (other, _) = test_handle();
    let fresh = target(other);
    // Simulate a full generation wrap during allocation, as in the stale
    // Landing test. Even the handle bits are the same; only change IDs differ.
    AT_CREATE.set(Some(Box::new(move || {
        with_mips(|m| {
            let indices = [handle, other].map(|h| parts(h).unwrap().0 as usize);
            let [a, b] = m.slots.get_disjoint_mut(indices).unwrap();
            std::mem::swap(&mut a.record, &mut b.record);
        });
        release(other);
        true
    })));
    issued_with(handle, true);
    let attempted = AT_CREATE.take().is_none();
    if !attempted {
        release(other);
    }
    let untouched = with_mips(|m| {
        record(m, handle)
            .unwrap()
            .changes
            .front()
            .is_some_and(|c| !c.issued && c.open == 0)
    });
    release(handle);
    let ops = take();
    assert!(attempted && untouched && fresh.made().is_none() && ops.is_empty());
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_offsubmit_cancel_before_issue_is_not_a_no_read_change() {
    let _gpu = crate::gputest::gpu();
    let (handle, size) = test_handle();
    let hosted = target(handle);
    let buffer = destination(read_into(handle, 0, size) as usize, size as usize);
    landed_with(buffer, false, true);
    issued_with(handle, true);
    assert!(hosted.made().is_none());
    assert!(!reads_pending(handle));
    assert!(!take().iter().any(|op| matches!(op, Op::Upload { .. })));
    release(handle);
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_offsubmit_issue_unwind_advances_successor() {
    let _gpu = crate::gputest::gpu();
    let (handle, _) = test_handle();
    AT_CREATE.set(Some(Box::new(move || {
        set_levels(handle, 1);
        issued_with(handle, false);
        panic!("issue allocation panicked");
    })));
    let panic = std::panic::catch_unwind(|| issued_with(handle, true)).unwrap_err();
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"issue allocation panicked")
    );
    with_mips(|m| {
        let r = record(m, handle).unwrap();
        assert!(r.changes.is_empty());
        assert_eq!(r.shown.as_ref().unwrap().0, 1);
    });
    drop(take());
    release(handle);
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_offsubmit_switch_and_visibility_counters() {
    let _gpu = crate::gputest::gpu();
    let early = std::env::var("LARP_MIP_OFFSUBMIT").as_deref() != Ok("0");
    let (handle, size) = test_handle();
    let read = || destination(read_into(handle, 0, size) as usize, size as usize);
    let a = read();
    issued(handle);
    landed(a, true);
    set_levels(handle, 1);
    issued(handle);
    let [off, submit, failed, visible] = creation::test_counts();
    set_levels(handle, 0);
    let b = read();
    issued(handle);
    landed(b, true);
    let ops = take();
    let Some(Op::Shows {
        hosted,
        last_io: Some(io),
        ..
    }) = ops.last()
    else {
        panic!("no timestamp on the upgrade")
    };
    assert_eq!(hosted.made().is_some(), early);
    hosted.texture(crate::texevents::Maker::Drain).unwrap();
    // Registry side of a successful drain: re-notifying or releasing a
    // superseded entry must not produce another visibility sample.
    for _ in 0..2 {
        crate::texevents::handle_sent(handle, hosted, Some(*io));
    }
    assert_eq!(
        creation::test_counts(),
        [
            off + u64::from(early),
            submit + u64::from(!early),
            failed,
            visible + 1
        ]
    );
    release(handle);
    crate::gputest::check("mip creation and promotion");
}
