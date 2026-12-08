//! The DXGI operations common to plain and generated presentation. Device
//! tests replace only scanout: both paths still record, submit and fence.
use super::*;

#[derive(Clone, PartialEq)]
pub(crate) enum PresentChain {
    Dxgi(IDXGISwapChain3),
    #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    Offscreen(std::sync::Arc<Offscreen>),
}

impl PresentChain {
    pub(crate) fn raw(&self) -> *mut std::ffi::c_void {
        match self {
            Self::Dxgi(s) => s.as_raw(),
            #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
            Self::Offscreen(_) => std::ptr::null_mut(),
        }
    }

    pub(crate) fn back(&self) -> windows::core::Result<ID3D12Resource> {
        match self {
            Self::Dxgi(s) => unsafe { s.GetBuffer(s.GetCurrentBackBufferIndex()) },
            #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
            Self::Offscreen(s) => Ok(s.back.lock().unwrap().clone()),
        }
    }

    pub(crate) fn present(&self) -> windows::core::HRESULT {
        match self {
            Self::Dxgi(s) => crate::slow_frame::time(crate::slow_frame::Field::Present, || unsafe { s.Present(0, present_flags()) }),
            #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
            Self::Offscreen(s) => {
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
            Self::Offscreen(s) => {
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
thread_local! { pub(crate) static PREPARATIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }

impl<'a> PlaneRead<'a> {
    pub(super) fn new(host: &Host, source: &'a crate::resource::HostTexture, view: DXGI_FORMAT, desc: &D3D12_RESOURCE_DESC) -> windows::core::Result<Self> {
        #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
        PREPARATIONS.set(PREPARATIONS.get() + 1);
        let sample = if needs_sample_copy(desc, view, source.casts()) {
            Some(sample_copy(&host.device, desc, view)?)
        } else { None };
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

    pub(super) fn submitted(self) {
        if let Some(sample) = self.sample { retire(sample); }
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
        static OUTPUT: std::cell::RefCell<std::sync::Weak<Offscreen>> = Default::default();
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
            *output.back.lock().unwrap() = Self::buffer(width, height, format);
            output.usable.store(true, Ordering::Relaxed);
            Some(output.presenter(host, width, height, format, crate::hdr::Encoding::initial(format)))
        }

        fn presenter(self: &Arc<Self>, host: &Host, width: u32, height: u32, format: DXGI_FORMAT, encoding: crate::hdr::Encoding) -> Presenter {
            let copy = host.new_list().unwrap();
            copy.close();
            Presenter { encoding, replace_output: false, swap_chain: PresentChain::Offscreen(self.clone()), width, height, format,
                copy, ahead: Vec::new(), hwnd: HWND::default(), meter: Meter::new() }
        }

        /// Read the scanout buffer, not the title texture passed to PresentX.
        pub(crate) fn pixel(&self, host: &Host) -> u32 {
            settle_for_fence();
            let back = self.back.lock().unwrap();
            let list = host.new_list().unwrap();
            unsafe { list.list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE)]) };
            let (read, _) = crate::capture::read_back(&host.device, &list.list, &back).unwrap();
            unsafe { list.list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT)]) };
            list.close();
            host.execute(&[&list]);
            crate::gputest::words(&read, 1)[0]
        }

        pub(crate) fn uninstall(&self, host: &Host) {
            OUTPUT.with_borrow_mut(|out| *out = Default::default());
            settle_for_fence();
            host.presenter.lock().unwrap().take();
        }
    }
}
