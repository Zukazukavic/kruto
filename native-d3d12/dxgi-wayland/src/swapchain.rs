//! `IDXGISwapChain4` and its ancestors over vkd3d-proton's `IDXGIVkSwapChain`.
//!
//! vkd3d-proton owns the back buffers (D3D12 resources) and blits the presented one into a
//! `VkSwapchainKHR` on its queue thread. On Wayland the window takes the size of the
//! buffers: a window resize is the application calling `ResizeBuffers` (`0` sizes take the
//! window descriptor's `width`/`height`, see [`crate::window`]).

use crate::surface::{SurfaceReport, SurfaceFactory};
use crate::vkd3d::*;
use crate::window::{DxgiWaylandWindow, Window};
use crate::{PrivateData, log, query};
use core::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, HANDLE, HWND};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_core::{BOOL, ComObject, GUID, HRESULT, IUnknown, Interface, OutRef, Ref, implement};

struct Settings {
    background: DXGI_RGBA,
    source: (u32, u32),
    matrix: DXGI_MATRIX_3X2_F,
}

#[implement(IDXGISwapChain4)]
pub struct SwapChain {
    vk: IDXGIVkSwapChain,
    /// Present counts and statistics (vkd3d-proton always has it; kept optional).
    vk1: Option<IDXGIVkSwapChain1>,
    factory: IDXGIFactory7,
    /// The queue (or whatever was passed as the device).
    _device: IUnknown,
    _surface: IDXGIVkSurfaceFactory,
    hwnd: HWND,
    // These descriptor fields, not the opaque HWND, supply implicit resize dimensions.
    drawable_size: (*const AtomicU32, *const AtomicU32),
    pub report: Option<SurfaceReport>,
    settings: Mutex<Settings>,
    private: PrivateData,
}

// The window descriptor outlives the swap chain (the caller's promise).
unsafe impl Send for SwapChain {}
unsafe impl Sync for SwapChain {}

const MAX_BUFFERS: u32 = 16;

impl SwapChain {
    /// Wayland convenience entry point. As for CreateSwapChainForHwnd, the host
    /// keeps the descriptor and native window alive until the chain is released.
    pub fn create(
        factory: IDXGIFactory7,
        device: &IUnknown,
        hwnd: HWND,
        window: &DxgiWaylandWindow,
        desc: &DXGI_SWAP_CHAIN_DESC1,
    ) -> windows_core::Result<IDXGISwapChain1> {
        Self::for_window(factory, device, hwnd, Window::Wayland(window), desc)
    }

    pub(crate) fn for_window(
        factory: IDXGIFactory7,
        device: &IUnknown,
        hwnd: HWND,
        window: Window<'_>,
        desc: &DXGI_SWAP_CHAIN_DESC1,
    ) -> windows_core::Result<IDXGISwapChain1> {
        let vk_factory: IDXGIVkSwapChainFactory = device.cast().map_err(|e| {
            eprintln!("dxgi-wayland: the swap chain's device is not a vkd3d-proton ID3D12CommandQueue ({e})");
            windows_core::Error::from(DXGI_ERROR_INVALID_CALL)
        })?;
        let mut desc = *desc;
        let (width, height) = window.size_fields();
        if desc.Width == 0 {
            desc.Width = width.load(Ordering::Acquire);
        }
        if desc.Height == 0 {
            desc.Height = height.load(Ordering::Acquire);
        }
        if desc.Width == 0 || desc.Height == 0 {
            eprintln!("dxgi-wayland: a swap chain of size 0 and a window of unknown size");
            return Err(DXGI_ERROR_INVALID_CALL.into());
        }
        let flip = desc.SwapEffect == DXGI_SWAP_EFFECT_FLIP_DISCARD || desc.SwapEffect == DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL;
        if !flip || !(2..=MAX_BUFFERS).contains(&desc.BufferCount) || desc.SampleDesc.Count != 1 || desc.Stereo.as_bool() {
            eprintln!(
                "dxgi-wayland: D3D12 swap chains are flip model, 2 to 16 buffers, one sample, not stereo (asked: effect {}, {} buffers, {} samples)",
                desc.SwapEffect.0, desc.BufferCount, desc.SampleDesc.Count
            );
            return Err(DXGI_ERROR_INVALID_CALL.into());
        }
        let surface = ComObject::new(SurfaceFactory::for_window(window));
        let surface_iface: IDXGIVkSurfaceFactory = surface.to_interface();
        let mut raw = core::ptr::null_mut();
        unsafe { vk_factory.CreateSwapChain(surface_iface.as_raw(), &desc, &mut raw) }.ok()?;
        let vk = unsafe { IDXGIVkSwapChain::from_raw(raw) };
        let report = surface.swap_chain_created();
        log!(
            "swap chain {}x{} format {} x{} flags {:#x} on {:p}",
            desc.Width,
            desc.Height,
            desc.Format.0,
            desc.BufferCount,
            desc.Flags,
            hwnd.0
        );
        let chain: IDXGISwapChain4 = SwapChain {
            vk1: vk.cast().ok(),
            vk,
            factory,
            _device: device.clone(),
            _surface: surface_iface,
            hwnd,
            drawable_size: (width, height),
            report,
            settings: Mutex::new(Settings {
                background: DXGI_RGBA::default(),
                source: (desc.Width, desc.Height),
                matrix: DXGI_MATRIX_3X2_F { _11: 1.0, _22: 1.0, ..Default::default() },
            }),
            private: PrivateData::default(),
        }
        .into();
        Ok(chain.into())
    }

    fn desc1(&self) -> DXGI_SWAP_CHAIN_DESC1 {
        let mut d = DXGI_SWAP_CHAIN_DESC1::default();
        let _ = unsafe { self.vk.GetDesc(&mut d) };
        d
    }

    fn resize(&self, count: u32, width: u32, height: u32, format: DXGI_FORMAT, flags: u32) -> windows_core::Result<()> {
        let mut d = self.desc1();
        let (ww, wh) = unsafe { ((&*self.drawable_size.0).load(Ordering::Acquire), (&*self.drawable_size.1).load(Ordering::Acquire)) };
        if count != 0 {
            if !(2..=MAX_BUFFERS).contains(&count) {
                return Err(DXGI_ERROR_INVALID_CALL.into());
            }
            d.BufferCount = count;
        }
        d.Width = if width != 0 { width } else if ww != 0 { ww } else { d.Width };
        d.Height = if height != 0 { height } else if wh != 0 { wh } else { d.Height };
        if format != DXGI_FORMAT_UNKNOWN {
            d.Format = format;
        }
        d.Flags = flags;
        log!("ResizeBuffers: {}x{} format {} x{}", d.Width, d.Height, d.Format.0, d.BufferCount);
        // DXGI_ERROR_INVALID_CALL while a back buffer is still referenced, as on Windows.
        unsafe { self.vk.ChangeProperties(&d, core::ptr::null(), core::ptr::null()) }.ok()
    }
}

impl IDXGIObject_Impl for SwapChain_Impl {
    fn SetPrivateData(&self, name: *const GUID, size: u32, data: *const c_void) -> windows_core::Result<()> {
        self.private.set(name, size, data)
    }
    fn SetPrivateDataInterface(&self, name: *const GUID, object: Ref<IUnknown>) -> windows_core::Result<()> {
        self.private.set_interface(name, object.as_ref())
    }
    fn GetPrivateData(&self, name: *const GUID, size: *mut u32, data: *mut c_void) -> windows_core::Result<()> {
        self.private.get(name, size, data)
    }
    fn GetParent(&self, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        unsafe { query(&self.factory, riid, out) }
    }
}

impl IDXGIDeviceSubObject_Impl for SwapChain_Impl {
    fn GetDevice(&self, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        unsafe { self.vk.GetDevice(riid, out) }.ok()
    }
}

impl IDXGISwapChain_Impl for SwapChain_Impl {
    fn Present(&self, sync: u32, flags: DXGI_PRESENT) -> HRESULT {
        if sync > 4 {
            return DXGI_ERROR_INVALID_CALL;
        }
        unsafe { self.vk.Present(sync, flags.0, core::ptr::null()) }
    }
    fn GetBuffer(&self, buffer: u32, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        unsafe { self.vk.GetImage(buffer, riid, out) }.ok()
    }
    fn SetFullscreenState(&self, fullscreen: BOOL, _target: Ref<IDXGIOutput>) -> windows_core::Result<()> {
        if fullscreen.as_bool() {
            // Windowed only.
            return Err(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.into());
        }
        Ok(())
    }
    fn GetFullscreenState(&self, fullscreen: *mut BOOL, target: OutRef<IDXGIOutput>) -> windows_core::Result<()> {
        if let Some(f) = unsafe { fullscreen.as_mut() } {
            *f = false.into();
        }
        let _ = target.write(None);
        Ok(())
    }
    fn GetDesc(&self) -> windows_core::Result<DXGI_SWAP_CHAIN_DESC> {
        let d = self.desc1();
        Ok(DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: d.Width,
                Height: d.Height,
                RefreshRate: DXGI_RATIONAL { Numerator: 0, Denominator: 1 },
                Format: d.Format,
                ScanlineOrdering: DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
                Scaling: DXGI_MODE_SCALING_UNSPECIFIED,
            },
            SampleDesc: d.SampleDesc,
            BufferUsage: d.BufferUsage,
            BufferCount: d.BufferCount,
            OutputWindow: self.hwnd,
            Windowed: true.into(),
            SwapEffect: d.SwapEffect,
            Flags: d.Flags,
        })
    }
    fn ResizeBuffers(&self, count: u32, width: u32, height: u32, format: DXGI_FORMAT, flags: &DXGI_SWAP_CHAIN_FLAG) -> windows_core::Result<()> {
        self.resize(count, width, height, format, flags.0 as u32)
    }
    fn ResizeTarget(&self, _mode: *const DXGI_MODE_DESC) -> windows_core::Result<()> {
        // A Wayland window is the size of what is presented: nothing to do here.
        Ok(())
    }
    fn GetContainingOutput(&self) -> windows_core::Result<IDXGIOutput> {
        Err(DXGI_ERROR_NOT_FOUND.into())
    }
    /// `SyncQPCTime` is in `CLOCK_MONOTONIC` nanoseconds; the refresh counts are the
    /// present count (Wayland has no vblank counter for us).
    fn GetFrameStatistics(&self, stats: *mut DXGI_FRAME_STATISTICS) -> windows_core::Result<()> {
        let stats = unsafe { stats.as_mut() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let vk1 = self.vk1.as_ref().ok_or(windows_core::Error::from(DXGI_ERROR_UNSUPPORTED))?;
        let mut s = DXGI_VK_FRAME_STATISTICS::default();
        unsafe { vk1.GetFrameStatistics(&mut s) };
        if s.PresentCount == 0 {
            return Err(DXGI_ERROR_FRAME_STATISTICS_DISJOINT.into());
        }
        *stats = DXGI_FRAME_STATISTICS {
            PresentCount: s.PresentCount as u32,
            PresentRefreshCount: s.PresentCount as u32,
            SyncRefreshCount: s.PresentCount as u32,
            SyncQPCTime: s.PresentQPCTime as i64,
            SyncGPUTime: 0,
        };
        Ok(())
    }
    fn GetLastPresentCount(&self) -> windows_core::Result<u32> {
        let vk1 = self.vk1.as_ref().ok_or(windows_core::Error::from(DXGI_ERROR_UNSUPPORTED))?;
        let mut n = 0u64;
        unsafe { vk1.GetLastPresentCount(&mut n) };
        Ok(n as u32)
    }
}

impl IDXGISwapChain1_Impl for SwapChain_Impl {
    fn GetDesc1(&self) -> windows_core::Result<DXGI_SWAP_CHAIN_DESC1> {
        Ok(self.desc1())
    }
    fn GetFullscreenDesc(&self) -> windows_core::Result<DXGI_SWAP_CHAIN_FULLSCREEN_DESC> {
        Ok(DXGI_SWAP_CHAIN_FULLSCREEN_DESC { Windowed: true.into(), ..Default::default() })
    }
    fn GetHwnd(&self) -> windows_core::Result<HWND> {
        Ok(self.hwnd)
    }
    fn GetCoreWindow(&self, _riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        if !out.is_null() {
            unsafe { *out = core::ptr::null_mut() };
        }
        Err(DXGI_ERROR_INVALID_CALL.into())
    }
    fn Present1(&self, sync: u32, flags: DXGI_PRESENT, params: *const DXGI_PRESENT_PARAMETERS) -> HRESULT {
        if sync > 4 {
            return DXGI_ERROR_INVALID_CALL;
        }
        unsafe { self.vk.Present(sync, flags.0, params) }
    }
    fn IsTemporaryMonoSupported(&self) -> BOOL {
        false.into()
    }
    fn GetRestrictToOutput(&self) -> windows_core::Result<IDXGIOutput> {
        Err(DXGI_ERROR_NOT_FOUND.into())
    }
    fn SetBackgroundColor(&self, color: *const DXGI_RGBA) -> windows_core::Result<()> {
        let c = unsafe { color.as_ref() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).background = *c;
        Ok(())
    }
    fn GetBackgroundColor(&self) -> windows_core::Result<DXGI_RGBA> {
        Ok(self.settings.lock().unwrap_or_else(|e| e.into_inner()).background)
    }
    fn SetRotation(&self, rotation: DXGI_MODE_ROTATION) -> windows_core::Result<()> {
        if rotation == DXGI_MODE_ROTATION_IDENTITY { Ok(()) } else { Err(DXGI_ERROR_INVALID_CALL.into()) }
    }
    fn GetRotation(&self) -> windows_core::Result<DXGI_MODE_ROTATION> {
        Ok(DXGI_MODE_ROTATION_IDENTITY)
    }
}

impl IDXGISwapChain2_Impl for SwapChain_Impl {
    /// Recorded only: vkd3d-proton always presents the whole buffer.
    fn SetSourceSize(&self, width: u32, height: u32) -> windows_core::Result<()> {
        let d = self.desc1();
        if width == 0 || height == 0 || width > d.Width || height > d.Height {
            return Err(E_INVALIDARG.into());
        }
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).source = (width, height);
        Ok(())
    }
    fn GetSourceSize(&self, width: *mut u32, height: *mut u32) -> windows_core::Result<()> {
        let (w, h) = self.settings.lock().unwrap_or_else(|e| e.into_inner()).source;
        unsafe {
            if let Some(o) = width.as_mut() {
                *o = w;
            }
            if let Some(o) = height.as_mut() {
                *o = h;
            }
        }
        Ok(())
    }
    fn SetMaximumFrameLatency(&self, latency: u32) -> windows_core::Result<()> {
        unsafe { self.vk.SetFrameLatency(latency) }.ok()
    }
    fn GetMaximumFrameLatency(&self) -> windows_core::Result<u32> {
        Ok(unsafe { self.vk.GetFrameLatency() })
    }
    /// A file descriptor in a `HANDLE` (vkd3d-proton's latency semaphore, `dup`ed): wait by
    /// `poll`/`read`, and `close` it. Null unless the swap chain was made with
    /// `DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`.
    fn GetFrameLatencyWaitableObject(&self) -> HANDLE {
        unsafe { self.vk.GetFrameLatencyEvent() }
    }
    fn SetMatrixTransform(&self, matrix: *const DXGI_MATRIX_3X2_F) -> windows_core::Result<()> {
        let m = unsafe { matrix.as_ref() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).matrix = *m;
        Ok(())
    }
    fn GetMatrixTransform(&self, matrix: *mut DXGI_MATRIX_3X2_F) -> windows_core::Result<()> {
        let m = unsafe { matrix.as_mut() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        *m = self.settings.lock().unwrap_or_else(|e| e.into_inner()).matrix;
        Ok(())
    }
}

impl IDXGISwapChain3_Impl for SwapChain_Impl {
    fn GetCurrentBackBufferIndex(&self) -> u32 {
        unsafe { self.vk.GetImageIndex() }
    }
    fn CheckColorSpaceSupport(&self, color_space: DXGI_COLOR_SPACE_TYPE) -> windows_core::Result<u32> {
        Ok(unsafe { self.vk.CheckColorSpaceSupport(color_space) })
    }
    fn SetColorSpace1(&self, color_space: DXGI_COLOR_SPACE_TYPE) -> windows_core::Result<()> {
        unsafe { self.vk.SetColorSpace(color_space) }.ok()
    }
    fn ResizeBuffers1(
        &self,
        count: u32,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        flags: &DXGI_SWAP_CHAIN_FLAG,
        _node_masks: *const u32,
        _queues: *const Option<IUnknown>,
    ) -> windows_core::Result<()> {
        // One node, and the queue the swap chain was made on.
        self.resize(count, width, height, format, flags.0 as u32)
    }
}

impl IDXGISwapChain4_Impl for SwapChain_Impl {
    fn SetHDRMetaData(&self, kind: DXGI_HDR_METADATA_TYPE, size: u32, data: *const c_void) -> windows_core::Result<()> {
        let mut m = DXGI_VK_HDR_METADATA { Type: kind, HDR10: DXGI_HDR_METADATA_HDR10::default() };
        match kind {
            DXGI_HDR_METADATA_TYPE_NONE => {}
            DXGI_HDR_METADATA_TYPE_HDR10 => {
                if data.is_null() || size as usize != size_of::<DXGI_HDR_METADATA_HDR10>() {
                    return Err(E_INVALIDARG.into());
                }
                m.HDR10 = unsafe { *data.cast::<DXGI_HDR_METADATA_HDR10>() };
            }
            _ => return Err(E_NOTIMPL.into()),
        }
        unsafe { self.vk.SetHDRMetaData(&m) }.ok()
    }
}
