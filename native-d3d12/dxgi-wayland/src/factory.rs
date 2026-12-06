//! `IDXGIFactory7` and its ancestors.

use crate::adapter::Adapter;
use crate::swapchain::SwapChain;
use crate::window::DxgiWaylandWindow;
use crate::{PrivateData, log, query};
use ash::vk;
use core::ffi::c_void;
use std::sync::Mutex;
use windows::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_POINTER, HANDLE, HMODULE, HWND, LUID};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_core::{BOOL, GUID, HRESULT, IUnknown, IUnknownImpl, Interface, OutRef, Ref, implement};

#[implement(IDXGIFactory7)]
pub struct Factory {
    flags: u32,
    window: Mutex<HWND>,
    private: PrivateData,
}

impl Factory {
    pub fn create(flags: u32) -> IDXGIFactory7 {
        log!("factory (flags {flags:#x})");
        Factory { flags, window: Mutex::new(HWND::default()), private: PrivateData::default() }.into()
    }
}

/// Adapter `index` in the order `preference` asks for (indices into `vulkan::gpus`).
fn ordered(preference: DXGI_GPU_PREFERENCE) -> Vec<usize> {
    let Some(v) = crate::vulkan::get() else { return Vec::new() };
    let mut order: Vec<usize> = (0..v.gpus.len()).collect();
    let rank = |k: vk::PhysicalDeviceType| match (preference, k) {
        (DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, vk::PhysicalDeviceType::DISCRETE_GPU) => 0,
        (DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, vk::PhysicalDeviceType::INTEGRATED_GPU) => 1,
        (DXGI_GPU_PREFERENCE_MINIMUM_POWER, vk::PhysicalDeviceType::INTEGRATED_GPU) => 0,
        (DXGI_GPU_PREFERENCE_MINIMUM_POWER, vk::PhysicalDeviceType::DISCRETE_GPU) => 1,
        (_, vk::PhysicalDeviceType::CPU) => 3,
        _ => 2,
    };
    if preference != DXGI_GPU_PREFERENCE_UNSPECIFIED {
        order.sort_by_key(|&i| rank(v.gpus[i].kind));
    }
    order
}

impl Factory_Impl {
    fn adapter(&self, gpu: usize) -> IDXGIAdapter4 {
        Adapter::create(gpu, self.to_interface())
    }

    fn adapter_at(&self, index: u32) -> windows_core::Result<IDXGIAdapter4> {
        let order = ordered(DXGI_GPU_PREFERENCE_UNSPECIFIED);
        let gpu = *order.get(index as usize).ok_or(windows_core::Error::from(DXGI_ERROR_NOT_FOUND))?;
        Ok(self.adapter(gpu))
    }

    unsafe fn swap_chain(
        &self,
        device: Option<&IUnknown>,
        hwnd: HWND,
        desc: *const DXGI_SWAP_CHAIN_DESC1,
    ) -> windows_core::Result<IDXGISwapChain1> {
        let device = device.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let desc = unsafe { desc.as_ref() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let window = unsafe { DxgiWaylandWindow::from_hwnd(hwnd.0) }.ok_or_else(|| {
            eprintln!("dxgi-wayland: the HWND {:p} is not a DxgiWaylandWindow", hwnd.0);
            windows_core::Error::from(DXGI_ERROR_INVALID_CALL)
        })?;
        SwapChain::create(self.to_interface(), device, hwnd, window, desc)
    }
}

impl IDXGIObject_Impl for Factory_Impl {
    fn SetPrivateData(&self, name: *const GUID, size: u32, data: *const c_void) -> windows_core::Result<()> {
        self.private.set(name, size, data)
    }
    fn SetPrivateDataInterface(&self, name: *const GUID, object: Ref<IUnknown>) -> windows_core::Result<()> {
        self.private.set_interface(name, object.as_ref())
    }
    fn GetPrivateData(&self, name: *const GUID, size: *mut u32, data: *mut c_void) -> windows_core::Result<()> {
        self.private.get(name, size, data)
    }
    fn GetParent(&self, _riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        if !out.is_null() {
            unsafe { *out = core::ptr::null_mut() };
        }
        // A factory has no parent.
        Err(E_NOINTERFACE.into())
    }
}

impl IDXGIFactory_Impl for Factory_Impl {
    fn EnumAdapters(&self, index: u32) -> windows_core::Result<IDXGIAdapter> {
        self.adapter_at(index)?.cast()
    }
    fn MakeWindowAssociation(&self, window: HWND, _flags: DXGI_MWA_FLAGS) -> windows_core::Result<()> {
        // Nothing to watch: there are no Alt+Enter or Print Screen handlers here.
        *self.window.lock().unwrap_or_else(|e| e.into_inner()) = window;
        Ok(())
    }
    fn GetWindowAssociation(&self) -> windows_core::Result<HWND> {
        Ok(*self.window.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn CreateSwapChain(&self, device: Ref<IUnknown>, desc: *const DXGI_SWAP_CHAIN_DESC, out: OutRef<IDXGISwapChain>) -> HRESULT {
        let Some(d) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        let one = DXGI_SWAP_CHAIN_DESC1 {
            Width: d.BufferDesc.Width,
            Height: d.BufferDesc.Height,
            Format: d.BufferDesc.Format,
            Stereo: false.into(),
            SampleDesc: d.SampleDesc,
            BufferUsage: d.BufferUsage,
            BufferCount: d.BufferCount,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: d.SwapEffect,
            AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
            Flags: d.Flags,
        };
        match unsafe { self.swap_chain(device.as_ref(), d.OutputWindow, &one) }.and_then(|s| s.cast::<IDXGISwapChain>()) {
            Ok(s) => out.write(Some(s)).into(),
            Err(e) => {
                let _ = out.write(None);
                e.code()
            }
        }
    }
    fn CreateSoftwareAdapter(&self, _module: HMODULE) -> windows_core::Result<IDXGIAdapter> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
}

impl IDXGIFactory1_Impl for Factory_Impl {
    fn EnumAdapters1(&self, index: u32) -> windows_core::Result<IDXGIAdapter1> {
        self.adapter_at(index)?.cast()
    }
    fn IsCurrent(&self) -> BOOL {
        true.into()
    }
}

impl IDXGIFactory2_Impl for Factory_Impl {
    fn IsWindowedStereoEnabled(&self) -> BOOL {
        false.into()
    }
    fn CreateSwapChainForHwnd(
        &self,
        device: Ref<IUnknown>,
        hwnd: HWND,
        desc: *const DXGI_SWAP_CHAIN_DESC1,
        fullscreen: *const DXGI_SWAP_CHAIN_FULLSCREEN_DESC,
        _restrict: Ref<IDXGIOutput>,
    ) -> windows_core::Result<IDXGISwapChain1> {
        if let Some(f) = unsafe { fullscreen.as_ref() }
            && !f.Windowed.as_bool()
        {
            log!("a full-screen swap chain was asked for: made windowed");
        }
        unsafe { self.swap_chain(device.as_ref(), hwnd, desc) }
    }
    fn CreateSwapChainForCoreWindow(
        &self,
        _device: Ref<IUnknown>,
        _window: Ref<IUnknown>,
        _desc: *const DXGI_SWAP_CHAIN_DESC1,
        _restrict: Ref<IDXGIOutput>,
    ) -> windows_core::Result<IDXGISwapChain1> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn GetSharedResourceAdapterLuid(&self, _resource: HANDLE) -> windows_core::Result<LUID> {
        Err(E_NOTIMPL.into())
    }
    fn RegisterStereoStatusWindow(&self, _window: HWND, _msg: u32) -> windows_core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn RegisterStereoStatusEvent(&self, _event: HANDLE) -> windows_core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn UnregisterStereoStatus(&self, _cookie: u32) {}
    fn RegisterOcclusionStatusWindow(&self, _window: HWND, _msg: u32) -> windows_core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn RegisterOcclusionStatusEvent(&self, _event: HANDLE) -> windows_core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn UnregisterOcclusionStatus(&self, _cookie: u32) {}
    fn CreateSwapChainForComposition(
        &self,
        _device: Ref<IUnknown>,
        _desc: *const DXGI_SWAP_CHAIN_DESC1,
        _restrict: Ref<IDXGIOutput>,
    ) -> windows_core::Result<IDXGISwapChain1> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
}

impl IDXGIFactory3_Impl for Factory_Impl {
    fn GetCreationFlags(&self) -> DXGI_CREATE_FACTORY_FLAGS {
        DXGI_CREATE_FACTORY_FLAGS(self.flags)
    }
}

impl IDXGIFactory4_Impl for Factory_Impl {
    /// Native vkd3d-proton devices answer `GetAdapterLuid` with a zero LUID (the adapter
    /// is not passed down on non-Windows builds), so a zero LUID finds adapter 0: the
    /// device vkd3d-proton picked.
    fn EnumAdapterByLuid(&self, luid: &LUID, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *out = core::ptr::null_mut() };
        let v = crate::vulkan::get().ok_or(windows_core::Error::from(DXGI_ERROR_NOT_FOUND))?;
        let gpu = if luid.LowPart == 0 && luid.HighPart == 0 {
            (!v.gpus.is_empty()).then_some(0)
        } else {
            v.gpus.iter().position(|g| crate::adapter::luid(g) == *luid)
        }
        .ok_or(windows_core::Error::from(DXGI_ERROR_NOT_FOUND))?;
        unsafe { query(&self.adapter(gpu), riid, out) }
    }

    /// A software adapter (llvmpipe) only when it is the device vkd3d-proton would create
    /// (`VKD3D_FILTER_DEVICE_NAME=llvmpipe`): native vkd3d-proton ignores the adapter given
    /// to `D3D12CreateDevice`, so any other answer would put "WARP" work on the card.
    fn EnumWarpAdapter(&self, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *out = core::ptr::null_mut() };
        let v = crate::vulkan::get().ok_or(windows_core::Error::from(DXGI_ERROR_NOT_FOUND))?;
        match v.gpus.first() {
            Some(g) if g.kind == vk::PhysicalDeviceType::CPU => unsafe { query(&self.adapter(0), riid, out) },
            _ => {
                log!("EnumWarpAdapter: not found (the device D3D12CreateDevice makes is not a software one)");
                Err(DXGI_ERROR_NOT_FOUND.into())
            }
        }
    }
}

impl IDXGIFactory5_Impl for Factory_Impl {
    fn CheckFeatureSupport(&self, feature: DXGI_FEATURE, data: *mut c_void, size: u32) -> windows_core::Result<()> {
        if feature != DXGI_FEATURE_PRESENT_ALLOW_TEARING {
            return Err(E_INVALIDARG.into());
        }
        if data.is_null() || size as usize != size_of::<BOOL>() {
            return Err(E_INVALIDARG.into());
        }
        // `Present(0, ...)` runs unthrottled (vkd3d-proton picks IMMEDIATE, else MAILBOX).
        unsafe { *data.cast::<BOOL>() = true.into() };
        Ok(())
    }
}

impl IDXGIFactory6_Impl for Factory_Impl {
    fn EnumAdapterByGpuPreference(
        &self,
        index: u32,
        preference: DXGI_GPU_PREFERENCE,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> windows_core::Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *out = core::ptr::null_mut() };
        let gpu = *ordered(preference).get(index as usize).ok_or(windows_core::Error::from(DXGI_ERROR_NOT_FOUND))?;
        unsafe { query(&self.adapter(gpu), riid, out) }
    }
}

impl IDXGIFactory7_Impl for Factory_Impl {
    fn RegisterAdaptersChangedEvent(&self, _event: HANDLE) -> windows_core::Result<u32> {
        // Adapters never change here; a cookie that is never signalled.
        Ok(1)
    }
    fn UnregisterAdaptersChangedEvent(&self, _cookie: u32) -> windows_core::Result<()> {
        Ok(())
    }
}
