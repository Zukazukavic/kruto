use super::*;
use crate::host::wait_test_support::QueueGate;
use crate::queue::split_tests::Target;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::core::IUnknown;

impl FrameOutput for Presenting<()> {
    fn raw_swap_chain(&self) -> *mut c_void {
        std::ptr::null_mut()
    }

    fn show(&mut self, _: &Host, _: Shown, _: &mut AfterUnlock) -> bool { true }
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_present_holds_base_and_overlay_sources_until_its_private_fence() {
    check_source_retirement(false);
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_failed_private_signal_keeps_sources_and_allocator_pending() {
    check_source_retirement(true);
}

fn check_source_retirement(fail_signal: bool) {
    let gpu = crate::gputest::gpu();
    let host = gpu.host;
    crate::host::settle_for_fence();
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let size = [1, 1];
    let presenting = Mutex::new(Presenters {
        active: Presenting::new(host, (), (size, format)),
        parked: None,
    });
    let targets = [(); 3].map(|_| Target::of(format));
    let sources = targets
        .each_ref()
        .map(|t| crate::resource::host_copy(t.0).unwrap());
    // One sentinel reference per actual D3D12 resource, so even the unfixed
    // path is safe to execute. No sentinel owns a title object or HostTexture.
    let observers = sources
        .each_ref()
        .map(|s| s.texture.cast::<IUnknown>().unwrap());
    let destroyed = sources.each_ref().map(|s| {
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(crate::lifetime::backing::observe(&s.texture, move || { let _ = tx.send(()); }));
        rx
    });
    *held(&SUBMITTED) = Some(inputs(
        input_copies(&sources[0].texture, &sources[1].texture).unwrap(),
        size,
    ));
    // No NGX in the fixture: present still copies the base and both planes
    // and shows the kept frame. Only the DXGI output is replaced.
    let gate = QueueGate::new(host, crate::queues::GRAPHICS, Duration::from_secs(25));
    crate::host::wait_test_support::FAIL_OWN_SIGNAL.set(fail_signal);
    let handled = present_frame(
        host,
        held(&presenting),
        &sources[0],
        &[(&sources[1], format, Default::default()), (&sources[2], format, Default::default())],
        size,
        false,
        (Generator::Dlss, 1),
        &mut TakenInputs::default(),
        &mut AfterUnlock::default(),
    );
    drop(targets);
    // Resource::drop retires the producer's Arc<HostTexture> on the release
    // worker even with no guest flight. Keep a test Arc until it is the only
    // one: then dropping it releases Image::texture here, not on a racing worker.
    let until = Instant::now() + Duration::from_secs(5);
    while sources.iter().any(|s| Arc::strong_count(s) != 1) {
        assert!(Instant::now() < until, "producer did not retire while graphics was gated");
        std::thread::yield_now();
    }
    let with_images = counts(&observers);
    drop(sources);
    let mut presenting = held(&presenting);
    let p = presenting.active.as_mut().unwrap();
    let copied = p.sent;
    let before = p.collect_finished(&mut AfterUnlock::default());
    let pending = counts(&observers);
    let gated = gate.is_closed();
    let pending_allocator = p.lists[0].sent > before;
    drop(gate);
    // No rescue list: the recovery signal was enqueued by the failed submission.
    let (fence, value) = match &p.recovery {
        Some((_, fence, value)) => (fence, *value),
        None => (&p.fence, copied),
    };
    unsafe { fence.SetEventOnCompletion(value, Default::default()) }.unwrap();
    let after = p.collect_finished(&mut AfterUnlock::default());
    assert!(handled);
    assert_eq!(p.recovery.is_some(), fail_signal);
    assert!(gated);

    assert_eq!(with_images, [3; 3], "image, observer and private-fence hold on each source");
    assert_eq!(
        pending, [2; 3],
        "observer plus the generator's private-fence hold on each source"
    );
    assert_eq!(
        counts(&observers),
        [1; 3],
        "only the observers after private-fence collection"
    );
    assert!(pending_allocator && copied == 1 && before < copied && after == p.sent);
    drop(presenting);
    drop(observers);
    for rx in destroyed {
        rx.recv_timeout(Duration::from_secs(5)).expect("source not destroyed after observer release");
    }
    crate::gputest::check("frame generator source retirement");
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_disable_parks_pending_presenter_and_defers_resize() {
    let gpu = crate::gputest::gpu();
    let host = gpu.host;
    let gate = QueueGate::new(host, crate::queues::GRAPHICS, Duration::from_secs(25));
    let mut p = Presenting::new(host, (), ([1, 1], DXGI_FORMAT_R8G8B8A8_UNORM)).unwrap();
    assert!(p.run(host, &mut AfterUnlock::default(), |_| {}));
    let (fence, value) = (p.fence.clone(), p.sent);
    // Keep the empty list safe even if the unfixed disable drops its owner.
    let _recording = (p.lists[0].allocator.clone(), p.lists[0].list.clone());
    let owner = Arc::new(());
    let witness = Arc::downgrade(&owner);
    p.retire(Box::new(owner));
    let mut states = Presenters {
        active: Some(p),
        parked: None,
    };
    let active_resize = states.before_resize(host, &mut AfterUnlock::default());
    states.disable(host, &mut AfterUnlock::default());
    let parked_resize = states.before_resize(host, &mut AfterUnlock::default());
    let parked = states.active.is_none() && states.parked.is_some() && witness.strong_count() == 1;
    let gated = gate.is_closed();
    drop(gate);
    unsafe { fence.SetEventOnCompletion(value, Default::default()) }.unwrap();
    assert!(
        gated && parked,
        "disable released a presenter whose private fence was still pending"
    );
    assert!(
        !active_resize && !parked_resize,
        "resize proceeded ahead of the display fence"
    );
    let mut done = AfterUnlock::default();
    assert!(states.before_resize(host, &mut done));
    assert!(states.parked.is_none() && witness.strong_count() == 1);
    drop(done);
    assert_eq!(witness.strong_count(), 0);
    crate::gputest::check("disable and resize across a stalled generator list");
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_shutdown_releases_a_parked_output_after_its_last_list() {
    let gpu = crate::gputest::gpu();
    let host = gpu.host;
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let screen = crate::host::chain::Offscreen::install(host, 1, 1, format);
    let mut p = Presenting::new(host, crate::host::chain::Offscreen::installed_chain(host), ([1, 1], format)).unwrap();
    assert!(p.run(host, &mut AfterUnlock::default(), |_| {}));
    // Model an executed list with no successful completion marker. Merely
    // polling before_resize cannot reap this presenter, even on an idle GPU.
    p.sent += 1;
    p.unfenced = true;
    let (fence, value) = (p.fence.clone(), p.sent);
    held(&PRESENTING).parked = Some(p);
    assert!(!before_output_replacement(host, &mut AfterUnlock::default()));
    assert!(finish_output(host, Instant::now() + Duration::from_secs(1)));
    assert!(unsafe { fence.GetCompletedValue() } >= value);
    assert!(held(&PRESENTING).parked.is_none());
    screen.uninstall(host);
    crate::gputest::check("parked output teardown");
}

fn counts<const N: usize>(observers: &[IUnknown; N]) -> [u32; N] {
    observers.each_ref().map(|o| unsafe {
        // Balance a temporary AddRef and read the remaining public references.
        (o.vtable().Release)(o.clone().into_raw())
    })
}

fn inputs(copies: Arc<InputCopies>, size: [u32; 2]) -> Inputs {
    Inputs {
        copies,
        render: size,
        vectors_size: size,
        vectors_scale: [1.0; 2],
        jitter: [0.0; 2],
        reset: true,
        planes: [1.0, 100.0],
        fov: 1.0,
        depth_inverted: false,
        vectors_jittered: false,
        vectors_at_output: false,
        camera: Some(Camera {
            matrix: std::array::from_fn(|i| std::array::from_fn(|j| f32::from(i == j))),
            near: 1.0,
            far: 100.0,
            fov_degrees: 1.0_f32.to_degrees(),
            aspect: 1.0,
        }),
    }
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_mvfg_history_replacement_retires_the_pair_used_by_each_list() {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32G32_FLOAT,
    };

    let gpu = crate::gputest::gpu();
    let host = gpu.host;
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let size = [1, 1];
    let targets = [
        format,
        DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_FLOAT,
    ]
    .map(Target::of);
    let [base, depth, vectors_a, vectors_b] = targets
        .each_ref()
        .map(|t| crate::resource::host_copy(t.0).unwrap());
    let presenting = Mutex::new(Presenters {
        active: Presenting::new(host, (), (size, format)),
        parked: None,
    });
    let present = |vectors| {
        *held(&SUBMITTED) = Some(inputs(input_copies(&depth.texture, vectors).unwrap(), size));
        present_frame(
            host,
            held(&presenting),
            &base,
            &[],
            size,
            false,
            (Generator::Mvfg, 1),
            &mut TakenInputs::default(),
            &mut AfterUnlock::default(),
        )
    };
    let gate_a = QueueGate::new(host, crate::queues::GRAPHICS, Duration::from_secs(25));
    let a = present(&vectors_a.texture);
    let (feature, fence, first) = {
        let states = held(&presenting);
        let p = states.active.as_ref().unwrap();
        (
            p.feature.clone().expect("MVFG made its context"),
            p.fence.clone(),
            p.sent,
        )
    };
    let Of::Mvfg(context) = &feature.of else {
        unreachable!()
    };
    let old = context
        .history_for_test()
        .map(|r| r.cast::<IUnknown>().unwrap());
    let gate_b = QueueGate::new(host, crate::queues::GRAPHICS, Duration::from_secs(25));
    let b = present(&vectors_b.texture);
    let mut states = held(&presenting);
    let p = states.active.as_mut().unwrap();
    let same_feature = Arc::ptr_eq(&feature, p.feature.as_ref().unwrap());
    let replaced = context
        .history_for_test()
        .iter()
        .zip(&old)
        .all(|(r, o)| r.cast::<IUnknown>().unwrap() != *o);
    let pending = counts(&old);
    let gated = gate_a.is_closed();
    drop(gate_a);
    unsafe { fence.SetEventOnCompletion(first, Default::default()) }.unwrap();
    let collected = p.collect_finished(&mut AfterUnlock::default());
    let after_first = counts(&old);
    drop(gate_b);
    unsafe { fence.SetEventOnCompletion(p.sent, Default::default()) }.unwrap();
    assert!(
        a && b && gated && same_feature && replaced && first == collected && collected < p.sent
    );
    assert_eq!(
        pending, [2; 2],
        "observer plus the first list's exact history pair"
    );
    assert_eq!(
        after_first, [1; 2],
        "old history collected without waiting for the replacement list"
    );
    crate::gputest::check("MVFG history replacement");
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_guest_presents_progress_across_a_missed_final_signal_and_resize() {
    guest_progress(DXGI_FORMAT_R16G16B16A16_FLOAT, [0., 1., 0., 1.]);
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_deferred_present_samples_the_presentation_format_not_a_typed_uint_srv() {
    // Normal scanout copies these bits into a half-float backbuffer. A
    // filtered float shader may not read the typed UINT resource as FLOAT.
    guest_progress(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_UINT,
        [0., 0x3c00 as f32, 0., 0x3c00 as f32]);
}

fn guest_progress(source_format: DXGI_FORMAT, green: [f32; 4]) {
    use crate::{capture, gputest, host, queue::split_tests::PresentQueue};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT};

    let gpu = gputest::gpu();
    let host = gpu.host;
    host::settle_for_fence();
    let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
    let screen = host::chain::Offscreen::install(host, 1, 1, fmt);
    let q = PresentQueue::new();
    let small = Target::of(fmt);
    let large = Target::sized(source_format, 2, 2);
    let depth = Target::of(DXGI_FORMAT_R32_FLOAT);
    let vectors = Target::of(DXGI_FORMAT_R16G16_FLOAT);
    let init = host.new_list().unwrap();
    small.clear(&init, [1., 0., 0., 1.]);
    large.clear(&init, green);
    init.close();
    host.execute(&[&init]);
    let _ = OFFERED[Generator::Mvfg.index()].set(Ok(1));
    ask_generator(Some(3));
    assert_eq!(ask(1), 1);
    assert_eq!(q.present(&small), 0); // enables FG; first present has no inputs
    host::settle_for_fence();
    // Give the title, not the pacer, the next Kept display. Nothing else
    // changes about the generator, its lists, or its queue signals.
    held(&PRESENTING).active.as_mut().unwrap().interval = Duration::from_secs(120);
    *held(&SUBMITTED) = Some(inputs(input_copies(crate::resource::host_resource(depth.0).unwrap(),
        crate::resource::host_resource(vectors.0).unwrap()).unwrap(), [1, 1]));
    let gate = QueueGate::new(host, crate::queues::GRAPHICS, Duration::from_secs(12));
    assert_eq!(q.present(&small), 0); // copy + Generated(0); Kept still waiting
    // Two mismatches while the generator is still active. The second has a
    // warm pipeline; it must not repeat the former two-second fence wait.
    let displayed = screen.shown.load(Relaxed);
    let first = q.present(&large);
    let started = Instant::now();
    let second = q.present(&large);
    let active_elapsed = started.elapsed();
    let active_visible = first == 0 && second == 0 && screen.shown.load(Relaxed) == displayed + 2;
    // Resize discarded the scheduled picture; generate another frame so
    // disable, not a subsequent generator present, owns the last display.
    *held(&SUBMITTED) = Some(inputs(input_copies(crate::resource::host_resource(depth.0).unwrap(),
        crate::resource::host_resource(vectors.0).unwrap()).unwrap(), [1, 1]));
    assert_eq!(q.present(&small), 0);
    let live = Arc::downgrade(held(&PRESENTING).active.as_ref().unwrap().pictures.as_ref().unwrap());
    crate::host::wait_test_support::FAIL_OWN_SIGNAL.set(true);
    ask(0);
    let off = q.present(&small); // catch_up's final Kept misses its private signal
    let (private, missed, recovery) = {
        let states = held(&PRESENTING);
        let parked = states.parked.as_ref().expect("pending final display");
        (parked.fence.clone(), parked.sent, parked.recovery.as_ref().map(|r| r.0))
    };
    let start = screen.shown.load(Relaxed);
    let mut visible = true;
    let mut bounded = true;
    for (i, (count, target)) in [(1, &small), (0, &large), (1, &large), (0, &large)].into_iter().enumerate() {
        ask(count);
        visible &= q.present(target) == 0 && screen.shown.load(Relaxed) == start + i as u64 + 1;
        let states = held(&PRESENTING);
        bounded &= states.active.is_none() && states.parked.is_some() && generated_each() == 0;
    }
    // Lose output while the failed private stamp is still pending. The
    // guest doesn't retry errors: ordinary presents must drive recovery.
    screen.usable.store(false, Relaxed);
    let n = screen.shown.load(Relaxed);
    let unavailable = [q.present(&large), q.present(&large)];
    let dropped = screen.shown.load(Relaxed) == n;
    let gated = gate.is_closed();
    let pinned = live.strong_count() > 0;
    let back = screen.back.lock().unwrap().clone();
    let desc = unsafe { back.GetDesc() };
    drop(gate);
    host::settle_for_fence();
    // Read the old live chain, not the source. The half-float 2x2 green
    // frame must have been drawn into the 1x1 UNORM buffer, not bit-copied.
    let list = host.new_list().unwrap();
    unsafe { list.list.ResourceBarrier(&[host::transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE)]) };
    let (read, _) = capture::read_back(&host.device, &list.list, &back).unwrap();
    unsafe { list.list.ResourceBarrier(&[host::transition(&back, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT)]) };
    list.close();
    host.execute(&[&list]);
    let pixel = gputest::words(&read, 1)[0].to_le_bytes();
    drop(back);
    let resized = q.present(&large); // polls recovery; may now really resize
    let new = unsafe { screen.back.lock().unwrap().GetDesc() };
    let released = live.strong_count() == 0;
    let recovered = screen.shown.load(Relaxed) == n + 1;
    ask_generator(None);
    screen.uninstall(host);
    assert!(active_visible && active_elapsed < Duration::from_secs(2), "active mismatch: visible={active_visible} elapsed={active_elapsed:?}");
    assert_eq!(off, 0);
    assert_eq!(unavailable, [0; 2], "desktop HRESULT escaped PresentX");
    assert!(dropped && recovered, "host did not restore output after marker completion");
    assert_eq!(recovery, Some(missed));
    assert!(unsafe { private.GetCompletedValue() } < missed, "a rescue list masked the missed private signal");
    assert!(gated && pinned && bounded && visible, "gated={gated} pinned={pinned} bounded={bounded} visible={visible}");
    assert_eq!((desc.Width, desc.Height, desc.Format), (1, 1, fmt));
    assert_eq!(pixel, [0, 255, 0, 255]);
    assert_eq!(resized, 0);
    assert_eq!((new.Width, new.Height, new.Format), (2, 2, DXGI_FORMAT_R16G16B16A16_FLOAT));
    assert!(released, "parked resources survived graphics marker completion");
    gputest::check("guest PresentX during generator recovery");
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_deferred_pq_base_on_old_sdr_output() { deferred_colour(crate::hdr::Encoding::Sdr, false); }

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_deferred_sdr_base_on_old_pq_output() { deferred_colour(crate::hdr::Encoding::Pq, false); }

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_deferred_pq_base_on_old_scrgb_output() { deferred_colour(crate::hdr::Encoding::ScRgb, false); }

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_deferred_unknown_plane_is_shown_unconverted() { deferred_colour(crate::hdr::Encoding::Sdr, true); }

fn half_value(bits: u16) -> f64 {
    // All reference pixels in these readbacks are positive normal half floats.
    (1. + f64::from(bits & 1023) / 1024.) * 2f64.powi(i32::from(bits >> 10) - 15)
}

fn deferred_colour(encoding: crate::hdr::Encoding, unknown: bool) {
    use windows::Win32::Graphics::Dxgi::Common::*;
    use crate::{host, gputest, queue::split_tests::PresentQueue};
    let host = gputest::gpu().host;
    host::settle_for_fence();
    let old = match encoding {
        crate::hdr::Encoding::Pq => DXGI_FORMAT_R10G10B10A2_UNORM,
        crate::hdr::Encoding::ScRgb => DXGI_FORMAT_R16G16B16A16_FLOAT,
        crate::hdr::Encoding::Sdr => DXGI_FORMAT_R8G8B8A8_UNORM,
    };
    let to_pq = encoding == crate::hdr::Encoding::Pq;
    let screen = host::chain::Offscreen::install_as(host, 1, 1, old, encoding);
    let small = Target::of(old);
    // Use 10-bit in BOTH cases: the encoding comes from the plane, not its format.
    // The oversized transparent overlay requests a resize even when the base
    // alone could be copied to the old buffer. That copy must not bypass conversion.
    let base = Target::of(DXGI_FORMAT_R10G10B10A2_UNORM);
    let ui = Target::sized(DXGI_FORMAT_R8G8B8A8_UNORM, 2, 2);
    let q = PresentQueue::new();
    let pq = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0 as u32;
    let depth = Target::of(DXGI_FORMAT_R32_FLOAT);
    let vectors = Target::of(DXGI_FORMAT_R16G16_FLOAT);
    // Rec.709 gamma-2.2 RGB (0.8,0.4,0.2) expressed as linear Rec.2020.
    let pq_codes = [0.42913134, 0.16511210, 0.04772110].map(|linear| {
        let y = (linear * f64::from(crate::hdr::paper_white()) / 10000.).powf(2610./16384.);
        (1023. * ((3424./4096. + 2413./128.*y) / (1. + 2392./128.*y)).powf(2523./32.)).round() as u32
    });
    let colour = if to_pq { [0.8, 0.4, 0.2] } else { pq_codes.map(|n| n as f32 / 1023.) };
    let init = host.new_list().unwrap();
    small.clear(&init, [0., 0., 0., 1.]);
    ui.clear(&init, [0.; 4]);
    base.clear(&init, [colour[0], colour[1], colour[2], 1.]);
    init.close();
    host.execute(&[&init]);
    let _ = OFFERED[Generator::Mvfg.index()].set(Ok(1));
    ask_generator(Some(3));
    ask(1);
    assert_eq!(q.planes(&[(&small, if to_pq { pq } else { 0 })]), 0);
    *held(&SUBMITTED) = Some(inputs(input_copies(crate::resource::host_resource(depth.0).unwrap(),
        crate::resource::host_resource(vectors.0).unwrap()).unwrap(), [1, 1]));
    let gate = QueueGate::new(host, crate::queues::GRAPHICS, Duration::from_secs(12));
    assert_eq!(q.planes(&[(&small, if to_pq { pq } else { 0 })]), 0);
    ask(0);
    let tag = if unknown { DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709.0 as u32 } else if to_pq { 0 } else { pq };
    assert_eq!(q.planes(&[(&base, tag), (&ui, 0)]), 0);
    let pending = gate.is_closed() && held(&PRESENTING).parked.is_some();
    let old_desc = unsafe { screen.back.lock().unwrap().GetDesc() };
    drop(gate);
    let word = screen.pixel(host);
    ask_generator(None);
    // An ordinary present collects any drained parked owner before fixture teardown.
    assert_eq!(q.present(&small), 0);
    screen.uninstall(host);
    assert!(pending);
    assert_eq!((old_desc.Width, old_desc.Height, old_desc.Format), (1, 1, old));
    if encoding == crate::hdr::Encoding::ScRgb {
        let expected = [0.8f64, 0.4].map(|n| n.powf(2.2) * f64::from(crate::hdr::paper_white()) / 80.);
        let actual = [half_value(word as u16), half_value((word >> 16) as u16)];
        assert!(actual.into_iter().zip(expected).all(|(a,b)| (a-b).abs() < 0.01), "scRGB {actual:?}, expected {expected:?}");
        gputest::check("PQ base on linear output");
        return;
    }
    let (observed, expected) = if to_pq {
        ([word & 1023, (word >> 10) & 1023, (word >> 20) & 1023], pq_codes)
    } else {
        let rgb = if unknown { pq_codes.map(|n| (n * 255 + 511) / 1023) } else { [204, 102, 51] };
        ([word & 255, (word >> 8) & 255, (word >> 16) & 255], rgb)
    };
    assert!(observed.iter().zip(expected).all(|(a,b)| a.abs_diff(b) <= 2), "observed={observed:?}, expected={expected:?}");
    gputest::check("deferred scanout colour conversion");
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_ordinary_sdr_base_on_matching_scrgb_chain() {
    use crate::{host, gputest, queue::split_tests::PresentQueue};
    let host = gputest::gpu().host;
    let fmt = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let screen = host::chain::Offscreen::install(host, 1, 1, fmt);
    let src = Target::of(fmt);
    let init = host.new_list().unwrap();
    src.clear(&init, [1., 0.5, 0., 1.]);
    init.close(); host.execute(&[&init]);
    assert_eq!(PresentQueue::new().present(&src), 0);
    let word = screen.pixel(host);
    screen.uninstall(host);
    let scale = f64::from(crate::hdr::paper_white()) / 80.;
    assert!((half_value(word as u16) - scale).abs() < 0.003);
    assert!((half_value((word >> 16) as u16) - 0.5f64.powf(2.2) * scale).abs() < 0.003);
    gputest::check("SDR base to scRGB");
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_ordinary_pq_base_on_matching_sdr_chain() {
    use windows::Win32::Graphics::Dxgi::Common::*;
    use crate::{host, gputest, queue::split_tests::PresentQueue};
    let host = gputest::gpu().host;
    let fmt = DXGI_FORMAT_R10G10B10A2_UNORM;
    let screen = host::chain::Offscreen::install(host, 1, 1, fmt);
    let src = Target::of(fmt);
    let init = host.new_list().unwrap();
    // Neutral PQ code 520 is approximately 100 nits, not half intensity in SDR.
    src.clear(&init, [520./1023., 520./1023., 520./1023., 1.]);
    init.close(); host.execute(&[&init]);
    assert_eq!(PresentQueue::new().planes(&[(&src, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0 as u32)]), 0);
    let word = screen.pixel(host);
    screen.uninstall(host);
    let expected = (1023. * (100. / f64::from(crate::hdr::paper_white())).min(1.).powf(1./2.2)).round() as u32;
    assert!((word & 1023).abs_diff(expected) <= 3, "SDR pixel {}, expected {expected}", word & 1023);
    gputest::check("ordinary PQ base to SDR");
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_half_transparent_sdr_white_over_black_on_scrgb() {
    use crate::{host, gputest, queue::split_tests::PresentQueue};
    let host = gputest::gpu().host;
    let fmt = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let screen = host::chain::Offscreen::install(host, 1, 1, fmt);
    let base = Target::of(fmt);
    let ui = Target::of(fmt);
    let list = host.new_list().unwrap();
    base.clear(&list, [0., 0., 0., 1.]);
    ui.clear(&list, [0.5; 4]); // premultiplied white, half coverage
    list.close(); host.execute(&[&list]);
    let linear = windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709.0 as u32;
    assert_eq!(PresentQueue::new().planes(&[(&base, linear), (&ui, 0)]), 0);
    let word = screen.pixel(host);
    screen.uninstall(host);
    let observed = half_value(word as u16);
    let expected = 0.5 * f64::from(crate::hdr::paper_white()) / 80.;
    assert!((observed - expected).abs() < 0.003, "{observed} vs {expected}");
    gputest::check("premultiplied overlay in linear light");
}

#[test]
#[ignore = "requires the D3D12 device and guest queue"]
fn device_release_scope_superseded_input_pair() {
    let _gpu = crate::gputest::gpu();
    let q = crate::queue::split_tests::PresentQueue::new();
    let small = Target::of(DXGI_FORMAT_R8G8B8A8_UNORM);
    let large = Target::sized(DXGI_FORMAT_R8G8B8A8_UNORM, 2, 2);
    // A previous frame can still hold COM references to cached copies of
    // this same shape. Test the final-owner case with a fresh allocation.
    held(&COPIES).take();
    let publish = |target: &Target| {
        let texture = crate::resource::host_resource(target.0).unwrap();
        let pair = input_copies(texture, texture).unwrap();
        let list = crate::list::TestList::new();
        held(&PENDING).push((list.0 as usize, inputs(pair.clone(), [1, 1])));
        PENDING_ANY.store(true, Relaxed);
        list.close();
        (list, pair)
    };
    let (list, pair) = publish(&small);
    let probes = [&pair.depth, &pair.vectors].map(|r| {
        let (probe, rx) = q.probe();
        assert!(crate::host::on_destroy(r, probe));
        rx
    });
    q.submit(&list);
    let weak = Arc::downgrade(&pair);
    drop((list, pair));
    let (next, _) = publish(&large); // replaces COPIES; only SUBMITTED holds the old pair
    assert_eq!(weak.strong_count(), 1, "SUBMITTED must own the pair alone");
    q.submit(&next);
    let free = probes.map(|rx| rx.try_recv().unwrap());
    forget_inputs(&mut AfterUnlock::default());
    assert_eq!(free, [(true, true); 2]);
}

#[test]
#[ignore = "requires the D3D12 device and guest queue"]
fn device_release_scope_previous_generator_sources() {
    use crate::{host, queue::split_tests::PresentQueue};
    let gpu = crate::gputest::gpu();
    let host = gpu.host;
    let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
    let screen = host::chain::Offscreen::install(host, 1, 1, fmt);
    let q = PresentQueue::new();
    let next = Target::of(fmt);
    let _ = OFFERED[Generator::Mvfg.index()].set(Ok(1));
    ask_generator(Some(3));
    ask(1);
    assert_eq!(q.present(&next), 0);
    host::settle_for_fence();
    let base = Target::of(fmt);
    let overlay = Target::of(fmt);
    let probes = [&base, &overlay].map(|t| {
        let image = crate::resource::host_copy(t.0).unwrap();
        let (probe, rx) = q.probe();
        assert!(crate::lifetime::backing::observe(&image.texture, probe));
        (Arc::downgrade(&image), rx)
    });
    let depth = Target::of(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_FLOAT);
    let vectors = Target::of(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16_FLOAT);
    *held(&SUBMITTED) = Some(inputs(input_copies(crate::resource::host_resource(depth.0).unwrap(),
        crate::resource::host_resource(vectors.0).unwrap()).unwrap(), [1, 1]));
    held(&PRESENTING).active.as_mut().unwrap().interval = Duration::from_secs(120);
    let gate = QueueGate::new(host, crate::queues::GRAPHICS, Duration::from_secs(25));
    assert_eq!(q.planes(&[(&base, 0), (&overlay, 0)]), 0);
    drop((base, overlay));
    drop(gate);
    let (fence, value) = { let states = held(&PRESENTING); let p = states.active.as_ref().unwrap(); (p.fence.clone(), p.sent) };
    unsafe { fence.SetEventOnCompletion(value, Default::default()) }.unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    for (weak, rx) in &probes {
        while weak.strong_count() != 0 { assert!(Instant::now() < until); std::thread::yield_now(); }
        assert!(rx.try_recv().is_err(), "source gone before second present");
    }
    assert_eq!(q.present(&next), 0);
    let free = probes.map(|(_, rx)| rx.try_recv().unwrap());
    ask(0);
    q.present(&next);
    host::settle_for_fence();
    q.present(&next);
    ask_generator(None);
    screen.uninstall(host);
    assert_eq!(free, [(true, true); 2]);
}

#[test]
#[ignore = "requires the D3D12 device and guest queue"]
fn device_present_discards_unusable_generator_inputs_after_unlock() {
    if crate::gputest::synchronous() { unused_release_probe(); }
}

#[test]
#[ignore = "requires late guest presentation"]
fn device_present_discards_unusable_generator_inputs_after_unlock_late() {
    assert!(crate::host::late());
    unused_release_probe();
}

fn unused_release_probe() {
    let gpu = crate::gputest::gpu();
    let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
    let screen = crate::host::chain::Offscreen::install(gpu.host, 1, 1, fmt);
    let q = crate::queue::split_tests::PresentQueue::new();
    let base = Target::of(fmt);
    let _ = OFFERED[Generator::Mvfg.index()].set(Ok(1));
    ask_generator(Some(3));
    ask(1);
    assert_eq!(q.present(&base), 0);
    let src = crate::resource::host_resource(base.0).unwrap();
    let pair = input_copies(src, src).unwrap();
    let (probe, rx) = q.probe();
    assert!(crate::host::on_destroy(&pair.depth, probe));
    let mut invalid = inputs(pair, [1, 1]);
    invalid.camera = None;
    *held(&SUBMITTED) = Some(invalid);
    held(&COPIES).take();
    assert_eq!(q.present(&base), 0);
    ask(0);
    q.present(&base);
    ask_generator(None);
    screen.uninstall(gpu.host);
    assert_eq!(rx.try_recv().unwrap(), (true, true));
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_outer_unlock_completed_mvfg_history() {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32G32_FLOAT,
    };

    let gpu = crate::gputest::gpu();
    let host = gpu.host;
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let size = [1, 1];
    let targets = [
        format,
        DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_FLOAT,
    ]
    .map(Target::of);
    let [base, depth, vectors_a, vectors_b] = targets
        .each_ref()
        .map(|t| crate::resource::host_copy(t.0).unwrap());
    let presenting = Mutex::new(Presenters {
        active: Presenting::new(host, (), (size, format)),
        parked: None,
    });
    let present = |vectors| {
        *held(&SUBMITTED) = Some(inputs(input_copies(&depth.texture, vectors).unwrap(), size));
        present_frame(
            host,
            held(&presenting),
            &base,
            &[],
            size,
            false,
            (Generator::Mvfg, 1),
            &mut TakenInputs::default(),
            &mut AfterUnlock::default(),
        )
    };
    let q = crate::queue::split_tests::PresentQueue::new();
    assert!(present(&vectors_a.texture));
    let probes = {
        let mut states = held(&presenting);
        let p = states.active.as_mut().unwrap();
        unsafe { p.fence.SetEventOnCompletion(p.sent, Default::default()) }.unwrap();
        p.collect_finished(&mut AfterUnlock::default());
        let Of::Mvfg(ctx) = &p.feature.as_ref().unwrap().of else { unreachable!() };
        ctx.history_for_test().map(|r| {
            let (probe, rx) = q.probe();
            assert!(crate::host::on_destroy(&r, probe));
            rx
        })
    };
    assert!(q.during_turn(|| present(&vectors_b.texture)));
    let states = held(&presenting);
    let p = states.active.as_ref().unwrap();
    unsafe { p.fence.SetEventOnCompletion(p.sent, Default::default()) }.unwrap();
    assert_eq!(probes.map(|rx| rx.try_recv().unwrap()), [(true, true); 2]);
}

#[test]
#[ignore = "requires the device and guest queue"]
fn device_outer_unlock_partial_fg_picture_allocation() {
    let gpu = crate::gputest::gpu();
    let q = crate::queue::split_tests::PresentQueue::new();
    let size = [1, 1];
    let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
    let mut p = Presenting::new(gpu.host, (), (size, fmt)).unwrap();
    let mut probes = Vec::new();
    q.during_turn(|| {
        let result = p.pictures_for_with(size, fmt, 2, &[], |desc, state| {
            if probes.len() == 2 { return None; } // kept and the first generated image succeeded
            let image = texture(desc, state).unwrap();
            let (probe, rx) = q.probe();
            assert!(crate::host::on_destroy(&image, probe));
            probes.push(rx);
            Some(image)
        });
        assert!(result.is_none() && p.pictures.is_none());
    });
    assert_eq!(probes.len(), 2);
    for rx in probes { assert_eq!(rx.try_recv().unwrap(), (true, true)); }
}
