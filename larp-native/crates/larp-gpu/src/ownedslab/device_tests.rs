use super::*;
use crate::{gputest, host, list, queues, regions, shadow};
use std::sync::atomic::Ordering::Relaxed;
use crate::d3d12::*;

thread_local! {
    pub(super) static REFUSE_HEAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static REFUSE_ATTACH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_owned_slab_retirement_follows_the_queue_fence() {
    let gpu = gputest::gpu();
    host::settle_for_fence();
    let on = std::env::var_os("LARP_OWNED_SLAB").is_some_and(|v| v == "1");
    if on {
        // Don't inherit a cursor from another device test in this process.
        slabs().lock().unwrap().now = None;
    }
    let read = gputest::buffer(
        gpu.device(),
        D3D12_HEAP_TYPE_READBACK,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let n = (HEAP / LARGEST + 1) as usize;
    gputest::fill(&read, &vec![u32::MAX; n]);
    let guest = list::TestList::new();
    let record = list::host_list(guest.0).unwrap();
    let memory = vec![0u8; LARGEST as usize];
    let start = memory.as_ptr() as usize;
    let before = COUNTS.get();
    let committed = host::MADE[4].load(Relaxed);
    let mut copies = Vec::new();
    for i in 0..n {
        // Fill a whole heap. On rollover inject a heap-creation failure;
        // the final shadow must still supply a readable committed buffer.
        REFUSE_HEAP.set(on && i + 1 == n);
        assert!(regions::take(start, memory.len()));
        shadow::register(0, start as u64, LARGEST);
        let copy = shadow::find(start as u64, LARGEST).unwrap();
        assert!(copy.owned());
        // SAFETY: disjoint words of a live readback, in-range sources all
        // retained below until this command list's submission lands.
        unsafe {
            record
                .list
                .CopyBufferRegion(&read, 4 * i as u64, &copy.buffer, 0, 4)
        };
        shadow::unregister(0, start as u64);
        assert!(regions::untake(start));
        copies.push(copy);
    }
    assert!(!REFUSE_HEAP.take());
    assert_eq!(
        host::MADE[4].load(Relaxed) - committed,
        if on { 1 } else { n as u64 }
    );
    let made = COUNTS.get();
    if on {
        assert_eq!(made.placements - before.placements, n as u64 - 1);
        assert_eq!(made.failed - before.failed, 1);
        assert_eq!(made.created - before.created, 1);
        assert_eq!(made.live - before.live, HEAP);
    } else {
        assert_eq!(made, before);
        assert!(SLABS.get().is_none());
    }
    // Like a descriptor lease, keep only the resource for one shadow.
    let descriptor = copies.remove(0).buffer.clone();
    guest.close();
    let (parts, order) = list::detach(&[guest.0]);
    let resume = gpu.host.hold_queue_for_test(queues::GRAPHICS);
    gpu.host
        .execute_late(parts, order, queues::GRAPHICS, [0; 2], &mut Default::default());
    host::retire_release(HEAP as usize, (copies, descriptor));
    let waiting = COUNTS.get();
    resume();
    host::settle_for_fence();
    assert_eq!(
        waiting, made,
        "released a place while its queue was blocked"
    );
    assert_eq!(gputest::words(&read, n), vec![0; n]);
    // The optional bounded release worker can run just after settlement.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while on && COUNTS.get().released == before.released && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    let after = COUNTS.get();
    assert_eq!(after.released - before.released, u64::from(on));
    assert_eq!(after.live, before.live);
    assert_eq!(after.slabs(), before.slabs());
    gputest::check("GPU-owned copies on a held queue");
}

#[test]
#[ignore = "needs the card: run under the GPU lock"]
fn device_owned_slab_refused_attachment_unwinds_only_the_reservation() {
    let _gpu = gputest::gpu();
    let on = enabled();
    if on {
        slabs().lock().unwrap().now = None;
    }
    let before = COUNTS.get();
    let committed = host::MADE[4].load(Relaxed);
    REFUSE_ATTACH.set(on);
    for len in [ALIGN, LARGEST + ALIGN] {
        let memory = vec![0u8; len as usize];
        let start = memory.as_ptr() as usize;
        assert!(regions::take(start, memory.len()));
        shadow::register(0, start as u64, len);
        let copy = shadow::find(start as u64, len).expect("must fall back to a committed copy");
        assert!(copy.owned());
        shadow::unregister(0, start as u64);
        assert!(regions::untake(start));
    }
    assert!(!REFUSE_ATTACH.take());
    assert_eq!(host::MADE[4].load(Relaxed) - committed, 2);
    let after = COUNTS.get();
    if on {
        assert_eq!(after.created - before.created, 1);
        assert_eq!(after.failed - before.failed, 1);
        assert_eq!(after.oversize - before.oversize, 1);
        assert_eq!(after.placements, before.placements);
        assert_eq!(after.live, before.live);
        assert_eq!(after.kept() - before.kept(), HEAP);
        let cursor = slabs().lock().unwrap().now.take().unwrap();
        assert_eq!(cursor.next, ALIGN, "failed offset must stay burned");
        drop(cursor);
        assert_eq!(COUNTS.get().released - before.released, 1);
    } else {
        assert_eq!(after, before);
        assert!(SLABS.get().is_none());
    }
    gputest::check("committed fallback after reservation");
}

#[test]
#[ignore = "needs native vkd3d-proton on the card, under the GPU lock"]
fn device_owned_slab_gate_follows_private_store_destruction() {
    let gpu = gputest::gpu();
    if !enabled() {
        assert!(buffer(ALIGN).is_none());
        assert!(SLABS.get().is_none());
        return;
    }
    host::settle_for_fence();
    // Use the real placement path with isolated counters to reach the exact
    // admission boundary regardless of which device tests ran before us.
    let counts = Box::leak(Box::<Counts>::default());
    let slabs = Mutex::new(Slabs { counts, now: None });
    let take_heap = || slabs.lock().unwrap().now.take().unwrap().heap;
    let mut held = Vec::new();
    for _ in 0..SLACK / HEAP - 1 {
        let b = try_buffer(&slabs, ALIGN).unwrap();
        held.push(take_heap()); // A heap reference alone keeps its charge.
        drop(b);
    }
    assert_eq!(counts.get().live, 0);
    let b = try_buffer(&slabs, ALIGN).unwrap();
    let heap = take_heap();
    let witness = std::sync::Arc::new(());
    const WITNESS: GUID = GUID::from_u128(0xa06657b5_cd2c_46dd_8499_ae78a0d4f7be);
    crate::hostmem::keep(&heap, &WITNESS, witness.clone()).unwrap();
    drop(heap);
    // vkd3d-proton's per-resource opt-in to queue-timeline retention (its
    // d3d12_resource_SetName). No process-wide config and no use-after-free:
    // the queued command uses OTHER buffers, kept alive through its fence.
    unsafe { b.SetName(windows::core::w!("FSR3UPSCALER slab accounting test")) }.unwrap();
    let src = gputest::buffer(
        gpu.device(),
        D3D12_HEAP_TYPE_UPLOAD,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    let dst = gputest::buffer(
        gpu.device(),
        D3D12_HEAP_TYPE_READBACK,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let guest = list::TestList::new();
    // SAFETY: in-range words, valid states, both buffers owned through settle.
    unsafe {
        list::host_list(guest.0)
            .unwrap()
            .list
            .CopyBufferRegion(&dst, 0, &src, 0, 4)
    };
    guest.close();
    let (parts, order) = list::detach(&[guest.0]);
    assert_eq!(host::references(&b), 1);
    let resume = gpu.host.hold_queue_for_test(queues::GRAPHICS);
    gpu.host
        .execute_late(parts, order, queues::GRAPHICS, [0; 2], &mut Default::default());
    drop(b); // Last public Release; only vkd3d's internal reference remains.
    let still_held = std::sync::Arc::strong_count(&witness) == 2;
    let waiting = counts.get();
    let refused = try_buffer(&slabs, ALIGN).is_none();
    resume();
    host::settle_for_fence();
    assert!(
        still_held,
        "test did not retain the heap past public Release"
    );
    assert_eq!(
        (waiting.kept(), waiting.live, waiting.released),
        (SLACK, ALIGN, 0)
    );
    assert!(
        refused,
        "admitted a new heap while four heaps were retained"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while counts.get().released == 0 || std::sync::Arc::strong_count(&witness) != 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "runtime did not destroy the heap"
        );
        std::thread::yield_now();
    }
    assert_eq!((counts.get().kept(), counts.get().live), (SLACK - HEAP, 0));
    assert!(
        try_buffer(&slabs, ALIGN).is_some(),
        "destruction must reopen admission"
    );
    gputest::check("internally retained GPU-owned buffer");
}
