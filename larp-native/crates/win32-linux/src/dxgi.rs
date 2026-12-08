//! The DXGI seam. Native vkd3d-proton has no DXGI; the host path asks DXGI
//! for a factory (`CreateDXGIFactory2`) to find adapters by LUID, the
//! software adapter (diagnostics), video memory budgets, and to make the
//! swap chain. Here the factory comes from a provider:
//!
//! - one the host process registers with [`set_factory_provider`], or
//! - `CreateDXGIFactory2` of the DXGI library (`native-d3d12/dxgi-wayland`
//!   built as `libdxgi.so`): the file `LARP_DXGI_LIBRARY` names, else
//!   `libdxgi.so` on the library path; dlopen'd at the first call, SysV
//!   ABI as vkd3d-proton's own exports.
//!
//! The same library makes the window when the host gave none
//! ([`create_window`], `dxgi_wayland_create_window`) and sets its caption
//! (`dxgi_wayland_window_set_title`). A host that links the `dxgi` crate
//! statically gives its window with the `title_window` hook and builds
//! larp-gpu without its `linux-dxgi-forward` feature, so that the
//! `CreateDXGIFactory*` exports here do not clash with the crate's.
//!
//! Without a provider every factory request fails with
//! `DXGI_ERROR_UNSUPPORTED` (said once); the host path then runs without
//! an adapter object (no video-memory budget queries) and without a swap
//! chain (no presentation), and its own device, made by
//! `D3D12CreateDevice(None)`, is unaffected.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::core::GUID;

/// `CreateDXGIFactory2(flags, riid, factory out) -> HRESULT`.
pub type CreateFactory = unsafe extern "system" fn(u32, *const GUID, *mut *mut c_void) -> i32;

pub const DXGI_ERROR_UNSUPPORTED: i32 = 0x887A_0004_u32 as i32;

static PROVIDER: AtomicUsize = AtomicUsize::new(0);

/// Makes `f` the source of DXGI factories for the host path.
pub fn set_factory_provider(f: CreateFactory) {
    PROVIDER.store(f as usize, Ordering::Release);
}

/// The DXGI library's handle, loaded once; `None` without one.
fn library() -> Option<usize> {
    static LIBRARY: OnceLock<Option<usize>> = OnceLock::new();
    *LIBRARY.get_or_init(|| {
        let named = crate::setting("DXGI_LIBRARY");
        let path = named.clone().unwrap_or_else(|| "libdxgi.so".into());
        let c = std::ffi::CString::new(path.clone()).ok()?;
        // SAFETY: a NUL-terminated path or name.
        let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if h.is_null() {
            if named.is_some() {
                tracing::warn!(path, "win32-linux: LARP_DXGI_LIBRARY does not load");
            }
            return None;
        }
        tracing::info!(path, "win32-linux: DXGI comes from this library");
        Some(h as usize)
    })
}

/// `name` in the DXGI library.
fn symbol(name: &std::ffi::CStr) -> Option<usize> {
    let h = library()?;
    // SAFETY: a loaded library and a NUL-terminated name.
    let f = unsafe { libc::dlsym(h as *mut c_void, name.as_ptr()) };
    (!f.is_null()).then_some(f as usize)
}

fn provider() -> Option<CreateFactory> {
    let p = PROVIDER.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: stored from a `CreateFactory` above.
        return Some(unsafe { std::mem::transmute::<usize, CreateFactory>(p) });
    }
    let f = symbol(c"CreateDXGIFactory2")?;
    // SAFETY: the library's export of that signature.
    Some(unsafe { std::mem::transmute::<usize, CreateFactory>(f) })
}

/// A fallback window allocated by the loaded provider. Its swap chains must
/// be released before this owner is dropped.
pub struct OwnedWindow {
    hwnd: usize,
    destroy: unsafe extern "C" fn(*mut c_void),
}

impl OwnedWindow {
    /// Take ownership of a native provider window.
    ///
    /// # Safety
    /// `hwnd` must be uniquely owned, with `destroy` its matching destructor,
    /// callable on any thread until the last owner releases the window.
    pub unsafe fn from_raw(hwnd: usize, destroy: unsafe extern "C" fn(*mut c_void)) -> Self {
        Self { hwnd, destroy }
    }

    pub fn hwnd(&self) -> usize { self.hwnd }
}

impl Drop for OwnedWindow {
    fn drop(&mut self) {
        // SAFETY: this is the unique owner; the provider stays loaded.
        unsafe { (self.destroy)(self.hwnd as *mut c_void) };
    }
}

#[test]
fn dropping_the_window_calls_its_provider_once_with_the_original_handle() {
    unsafe extern "C" fn destroy(hwnd: *mut c_void) {
        unsafe { *hwnd.cast::<u32>() += 1 };
    }
    let mut calls = 0u32;
    let hwnd = (&raw mut calls) as usize;
    drop(OwnedWindow { hwnd, destroy });
    assert_eq!(calls, 1);
}

pub fn create_window(width: u32, height: u32, title: &str) -> Option<OwnedWindow> {
    let make = symbol(c"dxgi_wayland_create_window")?;
    let destroy = symbol(c"dxgi_wayland_destroy_window")?;
    let title = std::ffi::CString::new(title).ok()?;
    // SAFETY: matching exports of the same provider; resolve both before allocating.
    let make: unsafe extern "C" fn(u32, u32, *const libc::c_char) -> *mut c_void = unsafe { std::mem::transmute(make) };
    let destroy = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void)>(destroy) };
    let hwnd = unsafe { make(width, height, title.as_ptr()) };
    (!hwnd.is_null()).then(|| unsafe { OwnedWindow::from_raw(hwnd as usize, destroy) })
}

/// Sets a DXGI-library window's caption; false without the library.
pub fn set_title(hwnd: usize, title: &str) -> bool {
    let Some(f) = symbol(c"dxgi_wayland_window_set_title") else { return false };
    let Ok(title) = std::ffi::CString::new(title) else { return false };
    // SAFETY: the library's export: (HWND, NUL-terminated title).
    let f: unsafe extern "C" fn(*mut c_void, *const libc::c_char) = unsafe { std::mem::transmute(f) };
    // SAFETY: as above, a window the library made.
    unsafe { f(hwnd as *mut c_void, title.as_ptr()) };
    true
}

#[cfg(feature = "dxgi-forward")]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory2(flags: u32, riid: *const GUID, out: *mut *mut c_void) -> i32 {
    match provider() {
        // SAFETY: the provider's own contract, the caller's arguments.
        Some(f) => unsafe { f(flags, riid, out) },
        None => {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    "win32-linux: no DXGI provider (none registered; no DXGI library: LARP_DXGI_LIBRARY, libdxgi.so): CreateDXGIFactory2 fails \
                     with DXGI_ERROR_UNSUPPORTED; no adapter queries, no swap chain (said once)"
                )
            });
            if !out.is_null() {
                // SAFETY: the caller's out pointer.
                unsafe { *out = std::ptr::null_mut() };
            }
            DXGI_ERROR_UNSUPPORTED
        }
    }
}

#[cfg(feature = "dxgi-forward")]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory1(riid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: as `CreateDXGIFactory2`.
    unsafe { CreateDXGIFactory2(0, riid, out) }
}

#[cfg(feature = "dxgi-forward")]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory(riid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: as `CreateDXGIFactory2`.
    unsafe { CreateDXGIFactory2(0, riid, out) }
}
