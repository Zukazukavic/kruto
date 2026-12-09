//! Observe a real split through the queue ABI, without a timer or a window.
use super::*;
use crate::{barriers, gputest, host, list::TestList};
use std::sync::mpsc::{Sender, channel};
use crate::d3d12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

// The observer either reaches a contended gate (so the suffix must be allowed
// to run) or completes in the gap. In the latter case its result is captured
// *before* it releases the submitting thread. No sleeps or timeouts.
fn observe<T: Send + 'static>(
    list: This,
    released: bool,
    op: impl FnOnce(This) -> T + Send + 'static,
) -> T {
    let q = test_queue(0);
    let fence = crate::fence::TestFence::new();
    if released {
        // Force the held-work path. No speculative drain can pass this wait.
        assert_eq!(wait(q, fence.0, 1), S_OK);
        execute(q, 1, &list);
    }
    let (landed, prefix) = channel();
    let (resume, next) = channel::<()>();
    host::AFTER_MIRRORED_LANDING.set(Some(Box::new(move || {
        let _ = landed.send(());
        let _ = next.recv();
    })));
    let addr = q as usize;
    let observer = std::thread::spawn(move || {
        prefix.recv().ok()?;
        ON_GATE_WAIT.set(Some(Box::new(move || drop(resume))));
        let observed = op(addr as This);
        drop(ON_GATE_WAIT.take());
        Some(observed)
    });
    if released {
        release_held(true, Releaser::Present);
    } else {
        execute(q, 1, &list);
    }
    drop(host::AFTER_MIRRORED_LANDING.take());
    let result = observer.join().unwrap();
    host::settle_for_fence();
    release(q);
    result.expect("submission never reached the mirrored split")
}

#[test]
#[ignore = "requires the device and two guest queues"]
fn cut_recording_survives_title_release_and_both_held_queues() {
    let _gpu = gputest::gpu();
    for first in [0, 1] {
        let list = TestList::new();
        let mut pool = None;
        crate::list::with_state(list.0, |_, state| {
            pool = Some(crate::descriptor::stage::replay_pool::Pool::record(state, None));
        });
        let pool = pool.unwrap();
        list.cut();
        list.close();
        assert_eq!(list.parts().len(), 2);
        let qs = [test_queue(0), test_queue(2)];
        let fs = [crate::fence::TestFence::new(), crate::fence::TestFence::new()];
        for (q, f) in qs.into_iter().zip(&fs) {
            assert_eq!(wait(q, f.0, 1), S_OK);
            execute(q, 1, &list.0);
            assert!(lock(&queue(q).held).iter().any(|h| matches!(h, Held::Run(..))));
        }
        list.reset();
        drop(list);
        pool.check(false);
        for i in [first, 1 - first] {
            assert_eq!(crate::fence::signal(fs[i].0, 1), S_OK);
            host::settle_for_fence();
            if i == first { pool.check(false); } else { pool.wait_returned(); }
            release(qs[i]);
        }
    }
    gputest::check("cut lists held behind two guest fences");
}

/// The slot installed on this test queue (either table layout).
fn slot(q: This, old: usize) -> *const () {
    let slot = if crate::device::newer() {
        newer_slot(old)
    } else {
        old
    };
    // SAFETY: the live queue is retained through the observer's join.
    unsafe { *(*q).table().add(slot) }
}

thread_local! {
    static PIXEL: std::cell::Cell<Option<Sender<u32>>> = const { std::cell::Cell::new(None) };
}

/// Windowless output for the presenting thread only. At the host-present
/// boundary, copy the actual selected GPU plane to readback instead of DXGI.
/// The test exercises the guest call, plane selection and submission ordering.
pub(crate) fn headless(host: &host::Host, shown: &crate::resource::HostTexture, done: &mut host::Completed) -> bool {
    let Some(pixel) = PIXEL.take() else {
        return false;
    };
    let copy = host.new_list().unwrap();
    let (read, restore) = barriers::bracket(shown, barriers::ACCESS_COPY_SOURCE);
    barriers::record_textures(&copy.list, &read);
    let (back, _) = crate::capture::read_back(&host.device, &copy.list, &shown.texture).unwrap();
    barriers::record_textures(&copy.list, &restore);
    copy.close();
    host.execute_retiring(&[&copy], done);
    pixel.send(gputest::words(&back, 1)[0]).unwrap();
    true
}

/// A guest resource made by CreateCommittedResource: a render target of
/// one texel, or a buffer.
pub(crate) struct Target(pub(crate) This);
impl Target {
    fn new() -> Self {
        Self::of(DXGI_FORMAT_R8G8B8A8_UNORM)
    }

    pub(crate) fn of(format: DXGI_FORMAT) -> Self {
        Self::sized(format, 1, 1)
    }

    pub(crate) fn sized(format: DXGI_FORMAT, width: u64, height: u32) -> Self {
        Self::committed(D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        }, 4)
    }

    /// A buffer of `bytes`, with its title memory.
    pub(crate) fn buffer(bytes: u64) -> (Self, u64) {
        let buffer = Self::committed(D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        }, 0);
        let (data, size) = crate::resource::buffer_bytes(buffer.0).unwrap();
        assert!(size >= bytes);
        (buffer, data as u64)
    }

    pub(crate) fn committed(desc: D3D12_RESOURCE_DESC, state: u32) -> Self {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut r = std::ptr::null();
        assert_eq!(
            crate::resource::create_committed(
                std::ptr::null(),
                (&raw const heap).cast(),
                0,
                (&raw const desc).cast(),
                state,
                std::ptr::null(),
                &PAGEABLE_IIDS[0],
                &mut r
            ),
            S_OK
        );
        Self(r)
    }

    pub(crate) fn clear(&self, list: &host::HostList, colour: [f32; 4]) {
        let r = crate::resource::host_resource(self.0).unwrap();
        let rtv = host::host().unwrap().rtv(0, Some(r), None);
        // SAFETY: open list, live RTV; the target stays in RENDER_TARGET between clears.
        unsafe { list.list.ClearRenderTargetView(rtv, &colour, None) };
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        // SAFETY: release the one guest resource reference returned by CreateCommittedResource.
        let release: extern "win64" fn(This) -> u32 =
            unsafe { std::mem::transmute(*(*self.0).table().add(2)) };
        release(self.0);
    }
}

pub(crate) fn present_at_split(emit: impl FnOnce(&TestList, u64)) {
    let gpu = gputest::gpu();
    let target = Target::new();
    let init = gpu.host.new_list().unwrap();
    target.clear(&init, [0., 0., 0., 1.]);
    init.close();
    gpu.host.execute(&[&init]);
    let list = TestList::new();
    let mut words = [17u64, 0];
    let s = words.as_mut_ptr() as u64;
    crate::shadow::register(0, s, 8);
    target.clear(crate::list::host_list(list.0).unwrap(), [1., 0., 0., 1.]);
    emit(&list, s);
    list.copy_memory(s + 8, s, 8);
    let suffix = crate::list::host_list(list.0).unwrap();
    target.clear(suffix, [0., 1., 0., 1.]);
    list.close();
    let resource = target.0 as usize;
    let pixel = observe(list.0, false, move |q| {
        let resource = resource as This;
        let plane = Plane {
            token: 0,
            count: 1,
            resources: &resource,
            _source: std::ptr::null(),
            _placement: std::ptr::null(),
            colour_space: 0,
            _rest: [0; 7],
        };
        let (to, from) = channel();
        PIXEL.set(Some(to));
        // SAFETY: the PresentX ABI, with one live plane.
        let show: extern "win64" fn(This, u32, *const Plane, *const u8) -> HRESULT =
            unsafe { std::mem::transmute(slot(q, 30)) };
        assert_eq!(show(q, 1, &plane, std::ptr::null()), S_OK);
        from.try_recv().expect("PresentX did not show the plane")
    });
    crate::shadow::unregister(0, s);
    assert_eq!(words, [256, 256]);
    assert_eq!(
        pixel.to_le_bytes(),
        [0, 255, 0, 255],
        "PresentX saw the prefix instead of the suffix"
    );
    gputest::check("headless guest PresentX during a split");
}

/// Each of `batches` as one guest Execute, in order: on one queue as
/// flights, or with no queue and waited for.
pub(crate) fn execute_batches(batches: &[&[This]], late: bool) {
    let q = if late { test_queue(0) } else { std::ptr::null() };
    for lists in batches {
        execute(q, lists.len() as u32, lists.as_ptr());
    }
    if late {
        host::settle_for_fence();
        release(q);
    }
}

/// Two guest Executes on one queue as flights. The card is held, so the
/// first stays in the air (`pending` says so, of what it lands) until the
/// submitting thread finds inside the second that it must wait for
/// flights, or else until the second has been sent. Whether it waited:
/// the second made its decision with the first still pending.
pub(crate) fn execute_behind_pending(first: &[This], second: &[This], pending: impl Fn() -> bool + 'static) -> bool {
    use std::{cell::Cell, rc::Rc};
    host::settle_for_fence();
    let q = test_queue(0);
    let host = host::host().unwrap();
    let held = Rc::new(Cell::new(Some(host.hold_queue_for_test(crate::queues::for_kind(0)))));
    execute(q, first.len() as u32, first.as_ptr());
    assert!(pending(), "the first Execute landed on a held card");
    let waited = Rc::new(Cell::new(false));
    host::BEFORE_FLIGHTS_WAIT.set(Some(Box::new({
        let (held, waited) = (held.clone(), waited.clone());
        move |_why| {
            assert!(pending(), "the first Execute landed before the second decided");
            waited.set(true);
            if let Some(let_go) = held.take() { let_go(); }
        }
    })));
    execute(q, second.len() as u32, second.as_ptr());
    drop(host::BEFORE_FLIGHTS_WAIT.take());
    if let Some(let_go) = held.take() { let_go(); }
    host::settle_for_fence();
    release(q);
    waited.get()
}

pub(crate) fn repeat_split(emit: impl Fn(&TestList, u64)) {
    let _gpu = gputest::gpu();
    let mut words = [17u64, 0, 0];
    let s = words.as_mut_ptr() as u64;
    crate::shadow::register(0, s, 8);
    let list = TestList::new();
    list.copy_memory(s + 16, s + 8, 8); // Prior occurrence's suffix.
    emit(&list, s);
    list.copy_memory(s + 8, s, 8);
    list.close();
    let q = test_queue(0);
    let twice = [list.0; 2];
    execute(q, 2, twice.as_ptr());
    host::settle_for_fence();
    release(q);
    crate::shadow::unregister(0, s);
    assert_eq!(words, [256, 256, 256]);
    gputest::check("two occurrences of one split recording in a single guest Execute");
}

pub(crate) fn suspend_at_split(emit: impl Fn(&TestList, u64)) {
    let _gpu = gputest::gpu();
    assert!(host::late());
    for (released, lifecycle) in [(false, 21), (true, 21), (false, 22)] {
        let list = TestList::new();
        let mut words = [17u64, 0, 0];
        let s = words.as_mut_ptr() as u64;
        crate::shadow::register(0, s, 8);
        emit(&list, s);
        list.copy_memory(s + 8, s, 8);
        let suffix = crate::list::host_list(list.0).unwrap();
        let done = s + 16;
        suffix.defer_write(done as *mut u8, Written::Value(913), 8);
        list.close();
        let at_return = observe(list.0, released, move |q| {
            // SAFETY: Suspend and Resume share this ABI. The words live through join. The observer
            // either owns the gap or has settled the suffix's bottom write.
            let call: extern "win64" fn(This) -> HRESULT =
                unsafe { std::mem::transmute(slot(q, lifecycle)) };
            assert_eq!(call(q), S_OK);
            // Resume orders with submission, not completion: check only the CPU copy.
            let observed = if lifecycle == 21 { done } else { s + 8 };
            unsafe { (observed as *const u64).read() }
        });
        crate::shadow::unregister(0, s);
        assert_eq!(words, [256, 256, 913]);
        assert_eq!(
            at_return,
            if lifecycle == 21 { 913 } else { 256 },
            "early return (slot={lifecycle}, released={released})"
        );
    }
    gputest::check("guest Suspend during immediate and released splits");
}

/// A guest graphics queue driving the real PresentX slot.
pub(crate) struct PresentQueue(This);
thread_local! { static RETAINED: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) }; }
impl PresentQueue {
    pub(crate) fn new() -> Self { Self(test_queue(0)) }
    pub(crate) fn submit(&self, list: &TestList) { execute(self.0, 1, &list.0); }

    pub(crate) fn during_turn<T>(&self, f: impl FnOnce() -> T) -> T {
        let _turn = queue_turn(Some(queue(self.0)));
        f()
    }

    /// Keep a protected guard on the callback thread until the test releases
    /// it. The owned queue reference outlives even a guard retained in TLS.
    pub(crate) fn retain_guard(&self, same_gate: bool) -> impl FnOnce() + Send + 'static {
        struct QueueRef(usize);
        impl Drop for QueueRef { fn drop(&mut self) { release(self.0 as This); } }
        object::add_ref(self.0);
        let owner = QueueRef(self.0 as usize);
        move || {
            let release: Box<dyn FnOnce()> = if same_gate {
                let guard = queue(owner.0 as This).gate.lock().unwrap();
                let held = (guard, owner); // including on TLS destruction
                // A regression that immediately retries would wait on itself.
                // Let that retry through so the assertions fail, not hang.
                ON_GATE_WAIT.set(Some(Box::new(|| RETAINED.take().unwrap()())));
                Box::new(move || drop(held))
            } else {
                static LOOKUP: crate::release_scope::Mutex<()> = crate::release_scope::Mutex::new(());
                let guard = LOOKUP.lock().unwrap();
                Box::new(move || drop(guard))
            };
            RETAINED.set(Some(release));
        }
    }

    pub(crate) fn release_retained_guard(&self) {
        drop(ON_GATE_WAIT.take());
        RETAINED.take().unwrap()();
    }

    /// Sample only the destroying thread. A relay submission on a different
    /// thread is not evidence that the final Release was inside its lock.
    pub(crate) fn probe(&self) -> (impl FnOnce() + Send + 'static, std::sync::mpsc::Receiver<(bool, bool)>) {
        let (tx, rx) = channel();
        (move || {
            use crate::release_scope::{holds, GATE, SUBMIT};
            let _ = tx.send((!holds(GATE), !holds(SUBMIT)));
        }, rx)
    }

    pub(crate) fn execute(&self, list: This) { execute(self.0, 1, &list); }
    pub(crate) fn present(&self, base: &Target) -> HRESULT {
        self.planes(&[(base, 0)])
    }
    pub(crate) fn planes(&self, planes: &[(&Target, u32)]) -> HRESULT {
        let planes: Vec<_> = planes.iter().map(|(target, colour_space)| Plane {
            token: 0, count: 1, resources: &target.0, _source: std::ptr::null(),
            _placement: std::ptr::null(), colour_space: *colour_space, _rest: [0; 7],
        }).collect();
        let show: extern "win64" fn(This, u32, *const Plane, *const u8) -> HRESULT =
            unsafe { std::mem::transmute(slot(self.0, 30)) };
        show(self.0, planes.len() as u32, planes.as_ptr(), std::ptr::null())
    }
}
impl Drop for PresentQueue {
    fn drop(&mut self) { release(self.0); }
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_present_skips_unsupported_shapes_and_composes_a_typed_overlay() {
    let host = gputest::gpu().host;
    let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
    let screen = host::chain::Offscreen::install(host, 2, 2, fmt);
    let base = Target::sized(fmt, 2, 2);
    let desc = unsafe { crate::resource::host_resource(base.0).unwrap().GetDesc() };
    let mipped = Target::committed(D3D12_RESOURCE_DESC { MipLevels: 2, ..desc }, 4);
    let overlay = Target::of(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_UINT);
    let init = host.new_list().unwrap();
    base.clear(&init, [1., 0., 0., 1.]);
    overlay.clear(&init, [0., 15360., 0., 15360.]); // half-float one
    init.close();
    host.execute(&[&init]);
    let q = PresentQueue::new();
    assert_eq!(q.present(&mipped), S_OK);
    assert_eq!(screen.shown.load(Ordering::Relaxed), 0);
    assert_eq!(q.planes(&[(&base, 0), (&mipped, 0)]), S_OK);
    assert_eq!(screen.pixel(host).to_le_bytes(), [255, 0, 0, 255]);
    assert_eq!(q.planes(&[(&base, 0), (&overlay, 0)]), S_OK);
    assert_eq!(screen.pixel(host).to_le_bytes(), [0, 255, 0, 255]);
    screen.uninstall(host);
    gputest::check("plain present plane shapes and overlay views");
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_present_plane_slots_wait_for_their_drawing_flight() {
    let host = gputest::gpu().host;
    host::settle_for_fence();
    let screen = host::chain::Offscreen::install(host, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
    let q = PresentQueue::new();
    let base = Target::new();
    let blue = Target::of(DXGI_FORMAT_R16G16B16A16_UINT);
    let overlays: Vec<_> = (0..64).map(|_| Target::new()).collect();
    let init = host.new_list().unwrap();
    base.clear(&init, [1., 0., 0., 1.]);
    blue.clear(&init, [0., 0., 15360., 15360.]); // requires a typed sample copy
    for t in &overlays { t.clear(&init, [0., 1., 0., 1.]); }
    init.close();
    host.execute(&[&init]);
    let gate = host::wait_test_support::QueueGate::new(host, crate::queues::GRAPHICS, std::time::Duration::from_secs(12));
    let planes: Vec<_> = std::iter::once((&base, 0)).chain(overlays.iter().map(|t| (t, 0))).collect();
    host::chain::PREPARATIONS.set(0);
    assert_eq!(q.planes(&planes), S_OK);
    assert_eq!(host::chain::PREPARATIONS.get(), 64, "copy-only base went through draw preparation");
    assert_eq!(q.planes(&[(&base, 0), (&blue, 0)]), S_OK);
    let exhausted = host::chain::PREPARATIONS.get();
    let gated = gate.is_closed();
    drop(gate);
    let pending = screen.pixel(host).to_le_bytes();
    assert_eq!(q.planes(&[(&base, 0), (&blue, 0)]), S_OK);
    let collected = screen.pixel(host).to_le_bytes();
    screen.uninstall(host);
    assert!(gated);
    assert_eq!(exhausted, 64, "an exhausted overlay still prepared a sample copy");
    assert_eq!(host::chain::PREPARATIONS.get(), 65);
    assert_eq!(pending, [255, 0, 0, 255], "unretired slot used by another overlay");
    assert_eq!(collected, [0, 0, 255, 255]);
    gputest::check("present plane slots at flight completion");
}

/// Enqueue the same closed recording twice, dropping the title owner before
/// either independent wait is released. Observe actual landed bytes at each fence.
pub(crate) fn replay_piece(list: TestList, first: usize, mut landed: impl FnMut(bool)) {
    let qs = [test_queue(0), test_queue(2)];
    let fs = [crate::fence::TestFence::new(), crate::fence::TestFence::new()];
    for (q, f) in qs.into_iter().zip(&fs) {
        assert_eq!(wait(q, f.0, 1), S_OK);
        execute(q, 1, &list.0);
        assert!(lock(&queue(q).held).iter().any(|h| matches!(h, Held::Run(..))));
    }
    list.reset();
    drop(list);
    for i in [first, 1 - first] {
        assert_eq!(crate::fence::signal(fs[i].0, 1), S_OK);
        host::settle_for_fence();
        landed(i == first);
        release(qs[i]);
    }
}

#[test]
#[ignore = "requires the device and a guest queue"]
fn device_synchronous_drain_releases_part_and_readback_outside_queue_guards() {
    let _gpu = gputest::gpu();
    let q = test_queue(0);
    let list = TestList::new();
    let source = Target::new();
    let back = crate::copyback::first_back_for_test(crate::list::host_list(list.0).unwrap(), source.0);
    drop(source);
    list.close();
    let (parts, order) = crate::list::detach(&[list.0]);
    let part = std::sync::Arc::downgrade(&parts[0]);
    drop(list);
    let guard = releasing(Releaser::Fence);
    lock(&queue(q).held).push(Held::Run(parts, order, [0; 2]));
    WAITING.lock().unwrap().push(q as usize);
    let mut done = host::Completed::default();
    drain_held(false, false, &mut done);
    let under_guard = (part.strong_count(), back.strong_count());
    drop(guard);
    drop(done);
    release(q);
    assert_eq!(under_guard, (1, 1), "owners destroyed inside the synchronous drain");
    assert_eq!((part.strong_count(), back.strong_count()), (0, 0));
}

#[test]
#[ignore = "requires the device and a guest queue"]
fn device_last_queue_cancels_barrier_only_run_after_unlock() {
    let _gpu = gputest::gpu();
    let q = test_queue(0);
    let f = crate::fence::TestFence::new();
    let (notify, returned) = std::sync::mpsc::channel();
    let list = crate::list::barrier_only_twin(move || {
        let free = (RELEASING.try_lock().is_ok(), WAITING.try_lock().is_ok());
        let _ = notify.send(free);
    });
    assert_eq!(wait(q, f.0, 1), S_OK);
    execute(q, 1, &list.0);
    list.reset();
    drop(list);
    assert_eq!(returned.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
    assert_eq!(release(q), 0);
    assert_eq!(returned.recv_timeout(std::time::Duration::from_secs(5)), Ok((true, true)));
}

#[test]
#[ignore = "requires the device and a guest queue"]
fn device_synchronous_burial_and_small_sweep_release_images_after_unlock() {
    use crate::descriptor::stage::replay_pool;
    let gpu = gputest::gpu();
    let host = gpu.host;
    let q = test_queue(0);
    let (notify, returned) = std::sync::mpsc::channel();
    let witness = |name| {
        let depth = crate::list::test_depth_with_twin();
        let (_, twin) = crate::resource::host_side(depth.0).unwrap();
        let image = twin.unwrap().colour.texture.clone();
        let address = q as usize;
        let notify = notify.clone();
        assert!(crate::lifetime::backing::observe(&image, move || {
            // The test owns the queue until both destruction notices arrive.
            let free = (queue(address as This).gate.try_lock().is_ok(), host.submission_unlocked());
            let _ = notify.send((name, free));
        }));
        (depth, image)
    };
    let (depth, image) = witness("stage");
    drop(depth);
    let slot = replay_pool::pending_sweep(image);
    let (depth, image) = witness("burial");
    drop(image);
    // Withdraw the producer after submit has published a retirement stamp.
    replay_pool::AT_SWEEP.set(Some(Box::new(move || drop(depth))));
    let list = TestList::new();
    list.close();
    let mut done = host::Completed::default();
    let turn = queue_turn(Some(queue(q)));
    host.execute_retiring(&list.parts(), &mut done);
    assert_eq!(slot.strong_count(), 1, "small let_go ran under the gate");
    assert_eq!(returned.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
    drop(turn);
    drop(done);
    let mut names = Vec::new();
    for _ in 0..2 {
        let (name, free) = returned.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(free, (true, true), "{name} destroyed under a guard");
        names.push(name);
    }
    names.sort();
    assert_eq!(names, ["burial", "stage"]);
    assert_eq!(slot.strong_count(), 0);
    release(q);
}

#[cfg(feature = "diagnostics")]
#[test]
#[ignore = "requires the device and a guest queue"]
fn device_listed_present_releases_capture_images_after_unlock() {
    // Capture switches are cached on first use. Isolate both their values and
    // the frame counter, rather than changing the full suite's environment.
    const CHILD: &str = "TEST_LISTED_PRESENT";
    if std::env::var_os(CHILD).is_none() {
        let dir = std::env::temp_dir().join(format!("larp-listed-present-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1").env("LARP_CAPTURE", &dir).env("LARP_CAPTURE_FRAMES", "1")
            .env("LARP_DUMP_TARGETS", "1").env("VKD3D_LOG_FILE", dir.join("device.log"))
            .output().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(child.status.success(), "{}{}", String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
        return;
    }

    let gpu = gputest::gpu();
    let host = gpu.host;
    let q = test_queue(0);
    let address = q as usize; // released only after all callbacks have returned
    let (notify, returned) = channel();
    let observe = |name, image: &ID3D12Resource| {
        let notify = notify.clone();
        assert!(crate::lifetime::backing::observe(image, move || {
            let free = (queue(address as This).gate.try_lock().is_ok(), host.submission_unlocked());
            let _ = notify.send((name, free));
        }));
    };
    let target = Target::new();
    crate::capture::note_target(target.0);
    let copy = crate::resource::host_copy(target.0).unwrap();
    observe("target", &copy.texture);
    let weak = std::sync::Arc::downgrade(&copy);
    drop(copy);
    drop(target);
    // The guest's retired reference can land on the reaper. Make the
    // capture vector the sole owner before asking PresentX to drain it.
    let timeout = std::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while weak.strong_count() > 1 && start.elapsed() < timeout { std::thread::yield_now(); }
    assert_eq!(weak.strong_count(), 1);
    for path in ["dump", "headless"] {
        // Bury a twin in the nested synchronous submission. In the first
        // frame there are no planes: only the target dump can submit it.
        let depth = crate::list::test_depth_with_twin();
        let (_, twin) = crate::resource::host_side(depth.0).unwrap();
        observe(path, &twin.unwrap().colour.texture);
        crate::descriptor::stage::replay_pool::AT_SWEEP.set(Some(Box::new(move || drop(depth))));
        if path == "dump" {
            assert_eq!(present(q, 0, std::ptr::null(), std::ptr::null()), S_OK);
        } else {
            let base = Target::new();
            let plane = Plane { token: 0, count: 1, resources: &base.0, _source: std::ptr::null(),
                _placement: std::ptr::null(), colour_space: 0, _rest: [0; 7] };
            let (to, from) = channel();
            PIXEL.set(Some(to));
            assert_eq!(present(q, 1, &plane, std::ptr::null()), S_OK);
            from.try_recv().expect("headless readback did not finish");
        }
        assert!(crate::descriptor::stage::replay_pool::AT_SWEEP.take().is_none(), "{path} never submitted");
    }
    let mut probes: Vec<_> = (0..3).map(|_| returned.recv_timeout(timeout).unwrap()).collect();
    release(q);
    probes.sort();
    assert_eq!(probes, [("dump", (true, true)), ("headless", (true, true)), ("target", (true, true))]);
    gputest::check("listed-frame dump and headless readback");
}

#[test]
#[ignore = "requires the device and a guest queue"]
fn device_release_scope_synchronous_typed_overlay() {
    if !gputest::synchronous() { return; }
    let gpu = gputest::gpu();
    let screen = host::chain::Offscreen::install(gpu.host, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
    let q = PresentQueue::new();
    let (probe, rx) = q.probe();
    host::chain::ON_SAMPLE.set(Some(Box::new(move |r| assert!(host::on_destroy(r, probe)))));
    let base = Target::new();
    let overlay = Target::of(DXGI_FORMAT_R16G16B16A16_UINT);
    assert_eq!(q.planes(&[(&base, 0), (&overlay, 0)]), S_OK);
    assert_eq!(rx.try_recv().unwrap(), (true, true));
    screen.uninstall(gpu.host);
}

#[test]
#[ignore = "requires the device and a guest queue"]
fn device_outer_unlock_drawn_cache_replacement() {
    use crate::overlay::{self, Band, Panel, Row};
    let gpu = gputest::gpu();
    let q = PresentQueue::new();
    let back = Target::sized(DXGI_FORMAT_R8G8B8A8_UNORM, 256, 256);
    let record = |columns| {
        overlay::show(Panel { columns, rows: vec![Row { band: Band::Plain, spans: vec![] }] });
        let list = gpu.host.new_list().unwrap();
        let buffers = q.during_turn(|| overlay::record(gpu.host, &list.list, crate::resource::host_resource(back.0).unwrap(),
            DXGI_FORMAT_R8G8B8A8_UNORM, 256, 256).unwrap());
        list.close();
        buffers
    };
    let first = record(3);
    let (probe, rx) = q.probe();
    assert!(host::on_destroy(&first[0], probe));
    drop(first);
    drop(record(4));
    overlay::hide();
    assert_eq!(rx.try_recv().unwrap(), (true, true));
}

#[test]
#[ignore = "requires the device and a guest queue"]
fn device_outer_unlock_capture_readback_and_recording() {
    let gpu = gputest::gpu();
    let q = PresentQueue::new();
    let target = Target::new();
    let source = crate::resource::host_resource(target.0).unwrap();
    let probes = q.during_turn(|| {
        let copy = gpu.host.new_list().unwrap();
        let (buffer, _) = crate::capture::read_back(&gpu.host.device, &copy.list, source).unwrap();
        let (probe, read) = q.probe();
        assert!(host::on_destroy(&buffer, probe));
        let (probe, list) = q.probe();
        assert!(host::on_destroy(&copy.list, probe));
        let mut probes = vec![read, list];
        #[cfg(feature = "diagnostics")]
        {
            let black = crate::capture::probe(&gpu.host.device, &copy.list, source).unwrap();
            let (probe, rx) = q.probe();
            assert!(host::on_destroy(&black, probe));
            probes.push(rx);
        }
        // Observe the HostList aggregate too, not just the native list.
        struct Scratch<F: FnOnce()>(Option<F>);
        impl<F: FnOnce()> Drop for Scratch<F> { fn drop(&mut self) { self.0.take().unwrap()(); } }
        let (scratch, rx) = q.probe();
        copy.hold(Box::new(Scratch(Some(scratch))));
        probes.push(rx);
        copy.close(); // Abandoned recording: no owner ever reaches a flight.
        probes
    });
    for rx in probes { assert_eq!(rx.try_recv().unwrap(), (true, true)); }
}
