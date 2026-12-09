//! The DXGI operations common to plain and generated presentation. Device
//! tests replace only scanout: both paths still record, submit and fence.
use super::*;

#[derive(Clone, PartialEq)]
pub(crate) enum PresentChain {
    Dxgi(crate::d3d12::Owned<IDXGISwapChain3>),
    #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    Offscreen(std::sync::Arc<Offscreen>, ID3D12Fence),
}

/// Even the failed-create path can own the last XCB pin after the title detaches.
#[cfg(not(windows))]
pub(super) type OutputPin = crate::release_scope::Owner<std::sync::Arc<dyn win32_linux::hooks::AttachedWindow>>;

#[cfg(not(windows))]
pub(super) fn embedded_output(lookup: Option<fn() -> win32_linux::hooks::TitleOutput>)
    -> windows::core::Result<Option<OutputPin>> {
    use win32_linux::hooks::TitleOutput;
    match lookup.map_or(TitleOutput::Legacy, |lookup| lookup()) {
        TitleOutput::Legacy => Ok(None),
        TitleOutput::Unavailable => Err(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.into()),
        TitleOutput::Attached(w) => Ok(Some(w.into())),
    }
}

// Install on the *first* returned interface, before even QI can fail. The
// embedded DXGI drops its private store after the provider chain and surface.
// This also covers raw COM refs held outside PresentChain (e.g. by FG).
#[cfg(not(windows))]
pub(super) fn pin_output(chain: usize, window: &std::sync::Arc<dyn win32_linux::hooks::AttachedWindow>,
    install: impl FnOnce(&windows::core::IUnknown) -> windows::core::Result<()>) {
    let pin = window.clone();
    if let Err(e) = Gone::install(chain, "embedded output", String::new(),
        Some(Box::new(move || crate::release_scope::release(pin))), install) {
        tracing::error!(error = %e, "cannot prove final chain release; retaining embedded output");
        std::mem::forget(window.clone());
    }
}

impl PresentChain {
    /// Arm the chain's own private store, not a notification on the Rust
    /// presenter. DXGI or a generator can hold additional interface refs.
    pub(super) fn teardown(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        let complete = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signal = complete.clone();
        let end = move || signal.store(true, Ordering::Release);
        match self {
            Self::Dxgi(chain) => {
                const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8069501b_b9d9_4b34_97dd_83180bb4234c);
                Gone::install(chain.as_raw() as usize, "retired flip chain", String::new(), Some(Box::new(end)),
                    |marker| unsafe { chain.SetPrivateDataInterface(&KEY, marker) }).ok()?;
            }
            #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
            Self::Offscreen(_, identity) => if !on_destroy(identity, end) { return None; },
        }
        Some(complete)
    }

    pub(crate) fn raw(&self) -> *mut std::ffi::c_void {
        match self {
            Self::Dxgi(s) => s.as_raw(),
            #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
            Self::Offscreen(..) => std::ptr::null_mut(),
        }
    }

    pub(crate) fn back(&self) -> windows::core::Result<ID3D12Resource> {
        match self {
            Self::Dxgi(s) => unsafe { s.GetBuffer(s.GetCurrentBackBufferIndex()) },
            #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
            Self::Offscreen(s, _) => Ok(s.back.lock().unwrap().clone()),
        }
    }

    pub(crate) fn present(&self) -> windows::core::HRESULT {
        match self {
            Self::Dxgi(s) => crate::slow_frame::time(crate::slow_frame::Field::Present, || unsafe { s.Present(0, present_flags()) }),
            #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
            Self::Offscreen(s, _) => {
                if !s.usable.load(Ordering::Relaxed) { return DXGI_ERROR_NOT_CURRENTLY_AVAILABLE; }
                s.shown.fetch_add(1, Ordering::Relaxed);
                windows::core::HRESULT(0)
            }
        }
    }

    pub(super) fn resize(&self, width: u32, height: u32, format: DXGI_FORMAT, previous: crate::hdr::Encoding) -> windows::core::Result<crate::hdr::Encoding> {
        match self {
            Self::Dxgi(s) => {
                unsafe { s.ResizeBuffers(buffers(), width, height, format, swap_chain_flags()) }?;
                crate::hdr::apply_swap_chain(s, format, Some(previous))
            }
            #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
            Self::Offscreen(s, _) => {
                *s.back.lock().unwrap() = Offscreen::buffer(width, height, format);
                Ok(crate::hdr::Encoding::initial(format))
            }
        }
    }
}

/// Outlives individual swap chains. Keep at most one owned fallback window,
/// including when window creation succeeds but the subsequent DXGI call fails.
pub(super) struct Creation<W = FallbackWindow> {
    pub(super) owned: Option<W>,
    closed: bool,
    retry: Option<std::time::Instant>,
    failures: u64,
}

impl<W> Default for Creation<W> {
    fn default() -> Self { Self { owned: None, closed: false, retry: None, failures: 0 } }
}

impl<W> Creation<W> {
    pub(super) fn attempt<T>(&mut self, now: std::time::Instant, make: impl FnOnce(&mut Self) -> windows::core::Result<T>) -> windows::core::Result<T> {
        if self.closed || self.retry.is_some_and(|at| now < at) { return Err(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.into()); }
        let result = make(self);
        if let Err(e) = &result {
            self.retry = Some(now + std::time::Duration::from_millis(100));
            self.failures = self.failures.saturating_add(1);
            if self.failures.is_power_of_two() {
                tracing::warn!(failures = self.failures, error = %e, "swap chain: creation failed; retrying after 100 ms");
            }
        } else {
            self.retry = None;
            self.failures = 0;
        }
        result
    }

    pub(super) fn window(&mut self, title: Option<HWND>, make: impl FnOnce() -> windows::core::Result<W>, handle: impl Fn(&W) -> HWND) -> windows::core::Result<HWND> {
        // Called with no presenter: replacement has released both the plain
        // chain and FG's active or parked clone before we get here.
        if let Some(hwnd) = title {
            // A hook can echo the handle we announced via `presenting`.
            // That is not a replacement and does not transfer ownership.
            #[cfg(not(windows))]
            if self.owned.as_ref().is_some_and(|w| handle(w) != hwnd) { self.owned = None; }
            return Ok(hwnd);
        }
        #[cfg(windows)]
        if self.owned.as_ref().is_some_and(|w| !window_alive(handle(w))) { self.owned = None; }
        if self.owned.is_none() { self.owned = Some(make()?); }
        Ok(handle(self.owned.as_ref().unwrap()))
    }

    #[cfg(not(windows))]
    pub(super) fn shutdown<P>(&mut self, presenter: &mut Option<P>, release: impl FnOnce() -> bool) {
        self.closed = true;
        if self.owned.is_none() { return; }
        if presenter.is_some() && !release() { return; } // no proof of GPU completion
        *presenter = None;
        self.owned = None;
    }
}

#[test]
#[cfg(not(windows))]
fn failed_creations_share_one_owned_window_and_back_off() {
    use std::cell::Cell;
    struct OnDrop<F: Fn()>(F);
    impl<F: Fn()> Drop for OnDrop<F> { fn drop(&mut self) { (self.0)() } }

    let (created, destroyed, live) = (Cell::new(0), Cell::new(0), Cell::new(false));
    let make = || {
        created.set(created.get() + 1);
        Ok(OnDrop(|| {
            assert!(!live.get(), "window destroyed before its chain");
            destroyed.set(destroyed.get() + 1);
        }))
    };
    let mut creation = Creation::default();
    let handle = |_: &_| HWND(1 as _);
    let mut attempts = 0;
    let mut attempt = |state: &mut Creation<_>| {
        attempts += 1;
        let window = state.window(None, make, handle)?;
        if attempts < 3 { Err(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.into()) } else { Ok(window) }
    };
    let start = std::time::Instant::now();
    for ms in 0..200 {
        assert!(creation.attempt(start + std::time::Duration::from_millis(ms), &mut attempt).is_err());
    }
    assert_eq!(creation.attempt(start + std::time::Duration::from_millis(200), &mut attempt).unwrap(), HWND(1 as _));
    assert_eq!((attempts, created.get(), destroyed.get()), (3, 1, 0));
    let same = HWND(1 as _);
    assert_eq!(creation.window(Some(same), make, handle).unwrap(), same);
    assert_eq!(destroyed.get(), 0);
    let title = HWND(2 as _);
    assert_eq!(creation.window(Some(title), make, handle).unwrap(), title);
    assert_eq!((created.get(), destroyed.get()), (1, 1));
    assert_eq!(creation.window(None, make, handle).unwrap(), HWND(1 as _));
    live.set(true);
    let mut chain = Some(OnDrop(|| live.set(false)));
    creation.shutdown(&mut chain, || false);
    assert!(live.get());
    creation.shutdown(&mut chain, || true);
    creation.shutdown(&mut chain, || panic!("already closed"));
    assert!(creation.attempt(start, |_| Ok(())).is_err());
    // A window can outlive a failed DXGI creation without ever getting a chain.
    let mut failed = Creation::default();
    failed.window(None, make, handle).unwrap();
    failed.shutdown(&mut None::<()>, || panic!("no chain to retire"));
    assert_eq!(destroyed.get(), created.get());
}

/// Swap buffers and our plane SRVs describe exactly one 2D subresource.
/// Reject unsupported guest shapes before FG or plain CopyResource sees them.
pub(super) fn display_shape(d: &D3D12_RESOURCE_DESC) -> bool {
    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.MipLevels == 1 && d.DepthOrArraySize == 1
        && d.SampleDesc.Count == 1 && d.SampleDesc.Quality == 0
}

#[test]
fn a_display_plane_must_match_the_single_subresource_swap_buffer() {
    let good = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, MipLevels: 1,
        DepthOrArraySize: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default() };
    assert!(display_shape(&good));
    for bad in [D3D12_RESOURCE_DESC { MipLevels: 2, ..good }, D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..good },
        D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 }, ..good },
        D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..good }] {
        assert!(!display_shape(&bad));
    }
}

pub(super) struct PlaneRead<'a> {
    pub source: &'a crate::resource::HostTexture,
    pub view: DXGI_FORMAT,
    sample: Option<ID3D12Resource>,
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
thread_local! { pub(crate) static ON_SAMPLE: std::cell::Cell<Option<Box<dyn FnOnce(&ID3D12Resource)>>> = const { std::cell::Cell::new(None) }; }

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
thread_local! { pub(crate) static PREPARATIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }

impl<'a> PlaneRead<'a> {
    pub(super) fn new(host: &Host, source: &'a crate::resource::HostTexture, view: DXGI_FORMAT, desc: &D3D12_RESOURCE_DESC) -> windows::core::Result<Self> {
        #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
        PREPARATIONS.set(PREPARATIONS.get() + 1);
        let sample = if needs_sample_copy(desc, view, source.casts()) {
            Some(sample_copy(&host.device, desc, view)?)
        } else { None };
        #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
        if let Some(sample) = &sample && let Some(probe) = ON_SAMPLE.take() { probe(sample); }
        Ok(Self { source, view, sample })
    }

    pub(super) fn access(&self) -> u32 {
        if self.sample.is_some() { crate::barriers::ACCESS_COPY_SOURCE } else { crate::barriers::ACCESS_SHADER_RESOURCE }
    }

    pub(super) fn sampled(&self, list: &ID3D12GraphicsCommandList) -> &ID3D12Resource {
        let Some(sample) = &self.sample else { return &self.source.texture };
        // Same family and shape, source bracketed for copy, not shader read.
        unsafe {
            list.CopyResource(sample, &self.source.texture);
            list.ResourceBarrier(&[transition(sample, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE)]);
        }
        sample
    }

    pub(super) fn submitted(self, done: &mut Completed) {
        if let Some(sample) = self.sample { done.retire_owner(sample); }
    }
}

/// A same-family copy can supply scanout bits even when D3D12 does not
/// allow an SRV of the title texture in that format.
pub(super) fn needs_sample_copy(desc: &D3D12_RESOURCE_DESC, view: DXGI_FORMAT, casts: &[u32]) -> bool {
    desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        || (desc.Format != view
            && desc.Format.0 as u32 != crate::resource::family(view.0 as u32)
            && !casts.contains(&(view.0 as u32)))
}

pub(super) fn sample_copy(device: &ID3D12Device, source: &D3D12_RESOURCE_DESC, view: DXGI_FORMAT) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Format: view, Flags: D3D12_RESOURCE_FLAG_NONE, Alignment: 0,
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN, ..*source
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut sample = None;
    // SAFETY: committed GPU texture in the state for the first copy.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut sample) }?;
    let sample = sample.expect("CreateCommittedResource succeeded");
    crate::hostmem::committed(Pool::FrameGen, &heap, &sample);
    Ok(sample)
}

#[test]
fn deferred_draw_requires_a_legal_scanout_srv() {
    let view = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let mut desc = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R16G16B16A16_UINT, ..Default::default() };
    assert!(needs_sample_copy(&desc, view, &[]));
    assert!(!needs_sample_copy(&desc, view, &[view.0 as u32]));
    for format in [DXGI_FORMAT_R16G16B16A16_TYPELESS, view] {
        desc.Format = format;
        assert!(!needs_sample_copy(&desc, view, &[]));
    }
    desc.Flags = D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
    assert!(needs_sample_copy(&desc, view, &[]));
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
pub(crate) use offscreen::*;

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
mod offscreen {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicBool, AtomicU64}};

    thread_local! {
        pub(super) static AT_CREATION: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
        pub(super) static OUTPUT: std::cell::RefCell<std::sync::Weak<Offscreen>> = Default::default();
    }

    pub(crate) struct Offscreen {
        pub(crate) back: Mutex<ID3D12Resource>,
        pub(crate) shown: AtomicU64,
        pub(crate) usable: AtomicBool,
    }

    impl PartialEq for Offscreen {
        fn eq(&self, other: &Self) -> bool { std::ptr::eq(self, other) }
    }

    impl Offscreen {
        // The fixture is the window: it can span many generations of the
        // simulated swap chain. A distinct COM identity follows each chain
        // and all its FG clones, independently of the fixture's lifetime.
        pub(crate) fn installed_chain(host: &Host) -> PresentChain {
            host.presenter.lock().unwrap().as_ref().unwrap().swap_chain.clone()
        }

        pub(super) fn buffer(width: u32, height: u32, format: DXGI_FORMAT) -> ID3D12Resource {
            crate::dlssfg::texture(&D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: width.into(), Height: height,
                DepthOrArraySize: 1, MipLevels: 1, Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default()
            }, D3D12_RESOURCE_STATE_PRESENT).unwrap()
        }

        pub(crate) fn install(host: &Host, width: u32, height: u32, format: DXGI_FORMAT) -> Arc<Self> {
            Self::install_as(host, width, height, format, crate::hdr::Encoding::initial(format))
        }

        pub(crate) fn install_as(host: &Host, width: u32, height: u32, format: DXGI_FORMAT, encoding: crate::hdr::Encoding) -> Arc<Self> {
            let chain = Arc::new(Self { back: Mutex::new(Self::buffer(width, height, format)), shown: AtomicU64::new(0), usable: AtomicBool::new(true) });
            OUTPUT.with_borrow_mut(|out| *out = Arc::downgrade(&chain));
            let mut slot = host.presenter.lock().unwrap();
            assert!(slot.is_none());
            *slot = Some(chain.presenter(host, width, height, format, encoding));
            chain
        }

        pub(in crate::host) fn replacement(host: &Host, width: u32, height: u32, format: DXGI_FORMAT) -> Option<Presenter> {
            let output = OUTPUT.with_borrow(|out| out.upgrade())?;
            if let Some(check) = AT_CREATION.take() { check(); }
            *output.back.lock().unwrap() = Self::buffer(width, height, format);
            output.usable.store(true, Ordering::Relaxed);
            Some(output.presenter(host, width, height, format, crate::hdr::Encoding::initial(format)))
        }

        fn presenter(self: &Arc<Self>, host: &Host, width: u32, height: u32, format: DXGI_FORMAT, encoding: crate::hdr::Encoding) -> Presenter {
            let copy = host.new_list().unwrap();
            copy.close();
            Presenter { encoding, output: None, replace_output: false, swap_chain: PresentChain::Offscreen(self.clone(), unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap() }), width, height, format,
                copy, ahead: Vec::new(), hwnd: HWND::default(), meter: Meter::new() }
        }

        /// Read the scanout buffer, not the title texture passed to PresentX.
        pub(crate) fn pixel(&self, host: &Host) -> u32 { self.first_row(host, 1)[0] }

        pub(crate) fn first_row(&self, host: &Host, width: usize) -> Vec<u32> {
            settle_for_fence();
            let back = self.back.lock().unwrap();
            let list = host.new_list().unwrap();
            unsafe { list.list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE)]) };
            let (read, _) = crate::capture::read_back(&host.device, &list.list, &back).unwrap();
            unsafe { list.list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT)]) };
            list.close();
            host.execute(&[&list]);
            crate::gputest::words(&read, width)
        }

        pub(crate) fn uninstall(&self, host: &Host) {
            OUTPUT.with_borrow_mut(|out| *out = Default::default());
            settle_for_fence();
            host.presenter.lock().unwrap().take();
        }
    }
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "requires offscreen presentation"]
fn device_outer_unlock_replaced_presenter_lists() {
    replacement_probe(Obstruction::None);
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "requires offscreen presentation"]
fn device_outer_unlock_replacement_retained_lookup() { replacement_probe(Obstruction::Lookup); }

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "requires offscreen presentation"]
fn device_outer_unlock_replacement_retained_same_gate() { replacement_probe(Obstruction::Gate); }

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "requires offscreen presentation"]
fn device_outer_unlock_replacement_other_chain_reference() { replacement_probe(Obstruction::ExtraRef); }

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
enum Obstruction { None, Lookup, Gate, ExtraRef }

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
fn replacement_probe(obstruction: Obstruction) {
    use crate::queue::split_tests::{PresentQueue, Target};
    let gpu = crate::gputest::gpu();
    let q = PresentQueue::new();
    let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
    let screen = Offscreen::install(gpu.host, 1, 1, fmt);
    let lists_gone = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut retain_last = match obstruction {
        Obstruction::Gate => Some(q.retain_guard(true)),
        Obstruction::Lookup => Some(q.retain_guard(false)),
        _ => None,
    };
    let other = matches!(obstruction, Obstruction::ExtraRef).then(|| Offscreen::installed_chain(gpu.host));
    let probes = {
        let mut slot = gpu.host.presenter.lock().unwrap();
        let p = slot.as_mut().unwrap();
        p.ahead.push((gpu.host.new_closed_list().unwrap(), 0));
        p.replace_output = true;
        [&p.copy, &p.ahead[0].0].map(|list| {
            let (probe, rx) = q.probe();
            let count = lists_gone.clone();
            let retain = (list.id() == p.ahead[0].0.id()).then(|| retain_last.take()).flatten();
            assert!(on_destroy(&list.list, move || {
                probe();
                count.fetch_add(1, Ordering::Release);
                if let Some(retain) = retain { retain(); }
            }));
            rx
        })
    };
    // Make the presenter the last owner of scanout as well as both lists.
    // The replacement factory must see the old physical buffer destroyed,
    // not merely "unpublished" from host.presenter.
    let (chain_probe, chain_rx) = q.probe();
    let released = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = released.clone();
    let (at_drop, teardown) = std::sync::mpsc::channel();
    assert!(on_destroy(&screen.back.lock().unwrap(), move || {
        chain_probe();
        let reserved = crate::queue::OUTPUT_ORDER.try_lock().map_or(true, |r| r.is_some());
        let _ = at_drop.send((lists_gone.load(Ordering::Acquire), reserved));
        observed.store(true, Ordering::Release);
    }));
    let next = std::sync::Arc::new(Offscreen { back: Mutex::new(Offscreen::buffer(1, 1, fmt)), shown: 0.into(), usable: true.into() });
    offscreen::OUTPUT.with_borrow_mut(|out| *out = std::sync::Arc::downgrade(&next));
    let (at_create, creation) = std::sync::mpsc::channel();
    offscreen::AT_CREATION.set(Some(Box::new(move || {
        let _ = at_create.send((released.load(Ordering::Acquire), crate::queue::OUTPUT_ORDER.try_lock().is_err()));
    })));
    drop(screen);
    let target = Target::of(fmt);
    let frame = crate::queue::presented();
    q.present(&target);
    if !matches!(obstruction, Obstruction::None) {
        assert_eq!(next.shown.load(Ordering::Acquire), 0);
        assert!(creation.try_recv().is_err() && teardown.try_recv().is_err());
        // Even a separate guest queue with no local lock must respect the
        // outstanding reservation; no title plane or pointer is retained.
        std::thread::spawn(|| PresentQueue::new().planes(&[])).join().unwrap();
        assert_eq!(crate::queue::presented(), frame);
        if let Some(other) = other {
            assert!(!crate::release_scope::locked(), "only the native reference prevents replacement");
            drop(other);
        } else {
            q.release_retained_guard();
        }
        assert!(creation.try_recv().is_err());
        q.present(&target);
    }
    assert_eq!(next.shown.load(Ordering::Acquire), 1);
    next.uninstall(gpu.host);
    assert_eq!(teardown.try_recv().unwrap(), (2, true), "lists must go before scanout, with output reserved");
    assert_eq!(creation.try_recv().unwrap(), (true, true), "old scanout must go before creation, with output reserved");
    assert_eq!(chain_rx.try_recv().unwrap(), (true, true));
    assert_eq!(probes.map(|rx| rx.try_recv().unwrap()), [(true, true); 2]);
}

#[cfg(all(test, not(windows)))]
mod embedded_tests {
    use super::*;
    use std::sync::{Arc, atomic::AtomicBool};
    use win32_linux::hooks::{AttachedWindow, TitleOutput};

    struct Output(AtomicBool);
    // SAFETY: offscreen only; never returns a descriptor for native WSI.
    unsafe impl AttachedWindow for Output {
        fn descriptor(&self) -> usize { unreachable!("offscreen fixture") }
        fn attached(&self) -> bool { self.0.load(Ordering::Acquire) }
        fn presenting(&self, _: u32, _: u32) {}
    }

    #[test]
    fn missing_embedded_window_vetoes_fallback_and_failed_create_drops_lookup_pin() {
        use std::{cell::RefCell, time::{Duration, Instant}};
        thread_local! { static WINDOW: RefCell<Option<Arc<Output>>> = const { RefCell::new(None) }; }
        let output = Arc::new(Output(true.into()));
        let weak = Arc::downgrade(&output);
        let lookup = || WINDOW.with_borrow_mut(|w| w.take().map_or(TitleOutput::Unavailable, |w| TitleOutput::Attached(w)));
        let mut creation = Creation::<()>::default();
        let start = Instant::now();
        let mut create = |_: &mut Creation<()>| -> windows::core::Result<()> {
            let pin = embedded_output(Some(lookup))?.expect("must not create a Wayland fallback");
            assert!(pin.attached() && weak.upgrade().is_some());
            Err(DXGI_ERROR_INVALID_CALL.into()) // factory failed; no private store yet
        };
        assert_eq!(creation.attempt(start, &mut create).unwrap_err().code(), DXGI_ERROR_NOT_CURRENTLY_AVAILABLE);
        WINDOW.with_borrow_mut(|w| *w = Some(output));
        assert_eq!(creation.attempt(start + Duration::from_millis(99), &mut create).unwrap_err().code(), DXGI_ERROR_NOT_CURRENTLY_AVAILABLE);
        let lookup_guard = crate::release_scope::Mutex::<()>::new(());
        let guard = lookup_guard.lock().unwrap();
        assert_eq!(creation.attempt(start + Duration::from_millis(100), create).unwrap_err().code(), DXGI_ERROR_INVALID_CALL);
        assert!(weak.upgrade().is_some(), "failed create released under the lookup lock");
        drop(guard);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn unprovable_native_release_keeps_its_pin() {
        let owner: Arc<dyn AttachedWindow> = Arc::new(Output(false.into()));
        let weak = Arc::downgrade(&owner);
        pin_output(0, &owner, |_| Err(DXGI_ERROR_INVALID_CALL.into()));
        drop(owner);
        assert!(weak.upgrade().is_some(), "cannot revoke a descriptor a native ref may still use");
    }

    #[test]
    fn external_chain_pin_survives_presenter_and_defers_release_past_lookup_lock() {
        let owner: Arc<dyn AttachedWindow> = Arc::new(Output(true.into()));
        let weak = Arc::downgrade(&owner);
        let mut private = None;
        pin_output(0, &owner, |marker| { private = Some(marker.clone()); Ok(()) });
        drop(owner);
        assert!(weak.upgrade().is_some());
        let lookup = crate::release_scope::Mutex::<()>::new(());
        let guard = lookup.lock().unwrap();
        drop(private);
        assert!(weak.upgrade().is_some());
        drop(guard);
        assert!(weak.upgrade().is_none());
    }

    #[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    #[test]
    #[ignore = "offscreen host queue and parked FG display list"]
    fn device_detached_output_waits_for_parked_fg_before_replacement() {
        use crate::queue::split_tests::{PresentQueue, Target};
        let gpu = crate::gputest::gpu();
        let host = gpu.host;
        let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
        let screen = Offscreen::install(host, 1, 1, fmt);
        let output = Arc::new(Output(true.into()));
        {
            let mut slot = host.presenter.lock().unwrap();
            let p = slot.as_mut().unwrap();
            p.hwnd = HWND(1 as _);
            let pin: Arc<dyn AttachedWindow> = output.clone();
            p.output = Some(pin.into());
            p.meter.since -= std::time::Duration::from_secs(2);
            assert!(p.frame_caption().is_none());
        }
        let target = Target::of(fmt);
        let q = PresentQueue::new();
        let gate = wait_test_support::QueueGate::new(host, crate::queues::GRAPHICS, std::time::Duration::from_secs(10));
        q.present(&target); // the ordinary present copy is queued behind the closed fence
        assert_eq!(screen.shown.load(Ordering::Acquire), 1);
        let parked = Offscreen::installed_chain(host);
        let PresentChain::Offscreen(_, identity) = &parked else { unreachable!() };
        let private_key = windows::core::GUID::from_u128(0xa6e12b47_88c2_4c12_9ac7_c80154f39042);
        let pin: Arc<dyn AttachedWindow> = output.clone();
        pin_output(identity.as_raw() as usize, &pin, |marker| unsafe { identity.SetPrivateDataInterface(&private_key, marker) });
        drop(pin);
        let late_ref = identity.clone();
        crate::dlssfg::park_gated_output(host, parked, fmt);
        output.0.store(false, Ordering::Release);
        let weak = Arc::downgrade(&output);
        drop(output);
        let mut done = AfterUnlock::default();
        assert!(host.detach_replaced_output(&mut done).is_none());
        assert!(host.presenter.lock().unwrap().as_ref().unwrap().replace_output);
        assert!(weak.upgrade().is_some() && gate.is_closed());
        drop(gate);
        let finished = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap() };
        assert!(host.finish_own(&finished, 1, std::time::Instant::now() + std::time::Duration::from_secs(3)));
        q.present(&target);
        assert!(host.presenter.lock().unwrap().is_none());
        assert!(weak.upgrade().is_some(), "a native chain reference still owns the hidden window");
        drop(late_ref);
        assert!(weak.upgrade().is_none());
        q.present(&target);
        assert_eq!(screen.shown.load(Ordering::Acquire), 2);
        screen.uninstall(host);
    }
}
