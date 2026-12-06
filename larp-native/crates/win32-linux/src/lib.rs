//! Win32 on Linux, for larp's host Direct3D 12 path built against native
//! vkd3d-proton (`--cfg larp_linux_d3d12`). Carried over from the
//! victory-gpu port (`linux-native-opt`), where the cfg was
//! `victory_linux_d3d12` and the settings `VICTORY_*`.
//!
//! `windows-sys` and `windows` declare their functions as plain `extern`
//! blocks off Windows (`windows-link`), so every Win32 function the host
//! path references must be defined by some library at link time. The
//! `D3D12*` entry points come from vkd3d-proton (`build.rs` links it); this
//! crate defines the rest, by name, with Linux implementations.
//!
//! Conventions:
//! - `extern "system"` is the SysV ABI here, as `windows-sys` declares it.
//! - A handle this crate makes is a file descriptor where one exists, with
//!   bit 40 set ([`handles::TAG`]): events are eventfds (native
//!   vkd3d-proton takes the HANDLE of `SetEventOnCompletion` as
//!   `(int)(intptr_t)handle`, which drops the tag), file mappings are
//!   memfds or the file's descriptor duplicated. Objects without one
//!   (threads, snapshots) get numbers from [`handles::PSEUDO_BASE`] up,
//!   tagged too. A handle without the tag is the host's (the title's, from
//!   its handle table; see [`hooks`]). A file handed to
//!   `CreateFileMappingW` is its plain descriptor ([`file_handle`]).
//!   `GetCurrentProcess()` is -1 and `GetCurrentThread()` -2, as on
//!   Windows.
//! - Functions that have no Linux meaning (windows, the event log, PDH
//!   counters) log once and fail with `ERROR_CALL_NOT_IMPLEMENTED`.
#![cfg(target_os = "linux")]
#![allow(non_snake_case, clippy::missing_safety_doc)]

use std::cell::Cell;
use std::ffi::c_void;

pub mod compile;
pub mod dxgi;
pub mod exception;
pub mod handles;
pub mod hooks;
pub mod library;
pub mod memory;
pub mod misc;
pub mod sync;
pub mod system;
pub mod thread;
pub mod window;
pub mod writewatch;

#[cfg(test)]
mod tests;

pub type HANDLE = *mut c_void;
pub type BOOL = i32;
pub const TRUE: BOOL = 1;
pub const FALSE: BOOL = 0;

pub const ERROR_SUCCESS: u32 = 0;
pub const ERROR_INVALID_FUNCTION: u32 = 1;
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
pub const ERROR_ACCESS_DENIED: u32 = 5;
pub const ERROR_INVALID_HANDLE: u32 = 6;
pub const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
pub const ERROR_NOT_SUPPORTED: u32 = 50;
pub const ERROR_INVALID_PARAMETER: u32 = 87;
pub const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
pub const ERROR_CALL_NOT_IMPLEMENTED: u32 = 120;
pub const ERROR_MOD_NOT_FOUND: u32 = 126;
pub const ERROR_PROC_NOT_FOUND: u32 = 127;
pub const ERROR_NOT_LOCKED: u32 = 158;
pub const ERROR_INVALID_ADDRESS: u32 = 487;
pub const ERROR_PARTIAL_COPY: u32 = 299;
pub const ERROR_NO_MORE_FILES: u32 = 18;
pub const ERROR_FILE_INVALID: u32 = 1006;
pub const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
pub const E_FAIL: i32 = 0x8000_4005_u32 as i32;
pub const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
pub const E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
pub const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;

thread_local! {
    static LAST_ERROR: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn set_last_error(code: u32) {
    LAST_ERROR.with(|e| e.set(code));
}

/// The calling thread's last error, as Win32 keeps it.
#[unsafe(no_mangle)]
pub extern "system" fn GetLastError() -> u32 {
    LAST_ERROR.with(|e| e.get())
}

#[unsafe(no_mangle)]
pub extern "system" fn SetLastError(code: u32) {
    set_last_error(code);
}

/// The setting `LARP_<name>`, else `VICTORY_<name>` (the name the shim's
/// settings had in the victory-gpu port, which launchers still set).
pub(crate) fn setting(name: &str) -> Option<String> {
    std::env::var(format!("LARP_{name}")).or_else(|_| std::env::var(format!("VICTORY_{name}"))).ok()
}

/// Fails with `code` and returns `value`.
pub(crate) fn fail<T>(code: u32, value: T) -> T {
    set_last_error(code);
    value
}

/// The Win32 error for the current `errno`.
pub(crate) fn errno_error() -> u32 {
    match std::io::Error::last_os_error().raw_os_error().unwrap_or(0) {
        libc::ENOMEM => ERROR_NOT_ENOUGH_MEMORY,
        libc::EACCES | libc::EPERM => ERROR_ACCESS_DENIED,
        libc::EBADF => ERROR_INVALID_HANDLE,
        libc::ENOENT => ERROR_FILE_NOT_FOUND,
        libc::EFAULT => ERROR_INVALID_ADDRESS,
        libc::EEXIST => ERROR_INVALID_ADDRESS,
        _ => ERROR_INVALID_PARAMETER,
    }
}

/// Says once per call site that `what` has no Linux implementation, and
/// sets `ERROR_CALL_NOT_IMPLEMENTED`; the caller returns its failure value.
macro_rules! unsupported {
    ($what:expr) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!("win32-linux: {} has no Linux implementation; it fails (said once)", $what);
        });
        $crate::set_last_error($crate::ERROR_CALL_NOT_IMPLEMENTED);
    }};
}
pub(crate) use unsupported;

/// A NUL-terminated UTF-16 string as a Rust string (`None` for null).
pub(crate) unsafe fn wide(s: *const u16) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let mut n = 0;
    // SAFETY: the caller's NUL-terminated string.
    unsafe {
        while *s.add(n) != 0 {
            n += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(s, n)))
    }
}

/// A NUL-terminated byte string as a Rust string (`None` for null).
pub(crate) unsafe fn narrow(s: *const u8) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: the caller's NUL-terminated string.
    Some(unsafe { std::ffi::CStr::from_ptr(s.cast()) }.to_string_lossy().into_owned())
}

/// The HANDLE `CreateFileMappingW` takes for a file: its descriptor.
pub fn file_handle(fd: std::os::fd::RawFd) -> HANDLE {
    fd as isize as HANDLE
}

/// 100 ns units since 1601 (a FILETIME's) of a time since the Unix epoch.
pub(crate) fn filetime_of_unix(seconds: u64, nanos: u64) -> u64 {
    const EPOCH_DIFF: u64 = 11_644_473_600;
    (seconds + EPOCH_DIFF) * 10_000_000 + nanos / 100
}

pub(crate) unsafe fn put_filetime(out: *mut windows_sys::Win32::Foundation::FILETIME, value: u64) {
    if !out.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe {
            *out = windows_sys::Win32::Foundation::FILETIME {
                dwLowDateTime: value as u32,
                dwHighDateTime: (value >> 32) as u32,
            }
        };
    }
}
