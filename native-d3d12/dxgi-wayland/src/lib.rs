//! A small DXGI for a native Linux process that renders with Direct3D 12 through a native
//! build of vkd3d-proton, presenting to a Wayland or external XCB surface. No Wine, no DXVK.
//!
//! It exports `CreateDXGIFactory`, `CreateDXGIFactory1`, `CreateDXGIFactory2`,
//! `DXGIGetDebugInterface1` and `DXGIDeclareAdapterRemovalSupport` with the Windows
//! signatures (`extern "system"`, SysV on Linux, as vkd3d-proton's own exports), so the
//! `windows` crate's bindings resolve against it: statically through the `dxgi` rlib (a Rust
//! host adds the crate and writes `extern crate dxgi;`) or dynamically through `libdxgi.so`.
//!
//! The objects are COM objects with the Windows layouts, made with `windows-core`'s
//! `#[implement]`: `IDXGIFactory`..`IDXGIFactory7`, `IDXGIAdapter`..`IDXGIAdapter4`,
//! `IDXGISwapChain`..`IDXGISwapChain4`. Swap chains are vkd3d-proton's own
//! (`IDXGIVkSwapChain`, reached from the D3D12 command queue) on a `VkSurfaceKHR` this
//! library makes for the window. Adapters come from a Vulkan instance of our own.
//!
//! The window handle: see [`window`]. `DXGI_WAYLAND_LOG=1` logs what is made (and the
//! surface's formats and present modes) on stderr.

// The COM `_Impl` traits take raw pointers in safe methods (windows-rs's signatures).
#![allow(non_snake_case, clippy::missing_safety_doc, clippy::not_unsafe_ptr_arg_deref)]

pub mod adapter;
pub mod factory;
pub mod surface;
pub mod swapchain;
pub mod vkd3d;
pub mod vulkan;
pub mod window;

use core::ffi::c_void;
use std::sync::Mutex;
use windows::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_POINTER, S_OK};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND};
use windows_core::{GUID, HRESULT, IUnknown, Interface};

pub use window::{
    DXGI_XCB_WINDOW_MAGIC, DxgiXcbWindow, DXGI_WAYLAND_CLOSE, DXGI_WAYLAND_RESIZED, DXGI_WAYLAND_WINDOW_MAGIC, DxgiWaylandWindow, dxgi_wayland_create_window,
    dxgi_wayland_destroy_window, dxgi_wayland_window_poll, dxgi_wayland_window_set_title, dxgi_wayland_window_wrap,
};

pub(crate) fn logging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DXGI_WAYLAND_LOG").is_ok_and(|v| !v.is_empty() && v != "0"))
}

pub(crate) fn present_logging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_PRESENT_LOG").is_ok_and(|v| v.trim() == "1"))
}

#[macro_export]
#[doc(hidden)]
macro_rules! log {
    ($($t:tt)*) => {
        if $crate::logging() {
            eprintln!("dxgi-wayland: {}", format!($($t)*));
        }
    };
}

/// `SetPrivateData` and friends, for every object.
#[derive(Default)]
pub(crate) struct PrivateData(Mutex<Vec<(GUID, Datum)>>);

enum Datum {
    Bytes(Vec<u8>),
    Interface(IUnknown),
}

// IUnknown is Send + Sync in windows-core.
impl PrivateData {
    pub fn set(&self, name: *const GUID, size: u32, data: *const c_void) -> windows_core::Result<()> {
        let name = unsafe { name.as_ref() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|(g, _)| g != name);
        if !data.is_null() && size > 0 {
            let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) }.to_vec();
            list.push((*name, Datum::Bytes(bytes)));
        }
        Ok(())
    }

    pub fn set_interface(&self, name: *const GUID, object: Option<&IUnknown>) -> windows_core::Result<()> {
        let name = unsafe { name.as_ref() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|(g, _)| g != name);
        if let Some(o) = object {
            list.push((*name, Datum::Interface(o.clone())));
        }
        Ok(())
    }

    pub fn get(&self, name: *const GUID, size: *mut u32, data: *mut c_void) -> windows_core::Result<()> {
        let name = unsafe { name.as_ref() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let size = unsafe { size.as_mut() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some((_, datum)) = list.iter().find(|(g, _)| g == name) else {
            *size = 0;
            return Err(DXGI_ERROR_NOT_FOUND.into());
        };
        let (ptr, len, iface) = match datum {
            Datum::Bytes(b) => (b.as_ptr(), b.len(), None),
            Datum::Interface(i) => (core::ptr::null(), size_of::<*mut c_void>(), Some(i)),
        };
        if data.is_null() {
            *size = len as u32;
            return Ok(());
        }
        if (*size as usize) < len {
            *size = len as u32;
            return Err(DXGI_ERROR_MORE_DATA.into());
        }
        *size = len as u32;
        unsafe {
            match iface {
                Some(i) => *data.cast::<*mut c_void>() = i.clone().into_raw(),
                None => core::ptr::copy_nonoverlapping(ptr, data.cast::<u8>(), len),
            }
        }
        Ok(())
    }
}

/// `QueryInterface` on `object` into `out`.
pub(crate) unsafe fn query<I: Interface>(object: &I, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
    if out.is_null() {
        return Err(E_POINTER.into());
    }
    unsafe { object.query(riid, out) }.ok()
}

// ---- exports ----

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory2(flags: u32, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() || riid.is_null() {
        return E_POINTER;
    }
    unsafe { *out = core::ptr::null_mut() };
    let factory = factory::Factory::create(flags);
    unsafe { factory.query(riid, out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory1(riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe { CreateDXGIFactory2(0, riid, out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory(riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe { CreateDXGIFactory2(0, riid, out) }
}

/// There is no DXGI debug layer here.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DXGIGetDebugInterface1(_flags: u32, _riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if !out.is_null() {
        unsafe { *out = core::ptr::null_mut() };
    }
    E_NOINTERFACE
}

#[unsafe(no_mangle)]
pub extern "system" fn DXGIDeclareAdapterRemovalSupport() -> HRESULT {
    S_OK
}
