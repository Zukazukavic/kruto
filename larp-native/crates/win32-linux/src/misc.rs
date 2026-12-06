//! The rest: the event log and PDH counters (no Linux meaning: they fail,
//! said once), BSTRs and UUIDs (implemented), the free-threaded marshaler
//! (fails).

use std::ffi::c_void;

use crate::{BOOL, E_NOTIMPL, FALSE, HANDLE, unsupported};

// The registry (larp-gpu's `dlss.rs` reads NGX's folder from it).

/// There is no registry: every value is missing (`ERROR_FILE_NOT_FOUND`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn RegGetValueW(
    _key: HANDLE,
    _subkey: *const u16,
    _value: *const u16,
    _flags: u32,
    kind: *mut u32,
    _data: *mut c_void,
    _bytes: *mut u32,
) -> u32 {
    if !kind.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *kind = 0 };
    }
    crate::ERROR_FILE_NOT_FOUND
}

// The Windows event log (`drvwatch`: the display driver's reset reports).

#[unsafe(no_mangle)]
pub extern "system" fn RegisterEventSourceW(_server: *const u16, _source: *const u16) -> HANDLE {
    unsupported!("RegisterEventSourceW (the Windows event log)");
    std::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub extern "system" fn DeregisterEventSource(_h: HANDLE) -> BOOL {
    unsupported!("DeregisterEventSource (the Windows event log)");
    FALSE
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn ReportEventW(
    _h: HANDLE,
    _kind: u16,
    _category: u16,
    _id: u32,
    _sid: *const c_void,
    _strings: u16,
    _data: u32,
    _texts: *const *const u16,
    _raw: *const c_void,
) -> BOOL {
    unsupported!("ReportEventW (the Windows event log)");
    FALSE
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn EvtSubscribe(
    _session: isize,
    _signal: HANDLE,
    _channel: *const u16,
    _query: *const u16,
    _bookmark: isize,
    _context: *const c_void,
    _callback: *const c_void,
    _flags: u32,
) -> isize {
    unsupported!("EvtSubscribe (the Windows event log)");
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn EvtClose(_h: isize) -> BOOL {
    unsupported!("EvtClose (the Windows event log)");
    FALSE
}

// PDH, the performance counters. `stats` reads the card's engines from
// NVML on Linux instead and does not call these; they stay for any other
// caller.

const PDH_CSTATUS_NO_OBJECT: u32 = 0xC000_0BB8;

#[unsafe(no_mangle)]
pub extern "system" fn PdhOpenQueryW(_source: *const u16, _user: usize, _query: *mut isize) -> u32 {
    unsupported!("PdhOpenQueryW (Windows performance counters)");
    PDH_CSTATUS_NO_OBJECT
}

#[unsafe(no_mangle)]
pub extern "system" fn PdhAddEnglishCounterW(_query: isize, _path: *const u16, _user: usize, _counter: *mut isize) -> u32 {
    unsupported!("PdhAddEnglishCounterW (Windows performance counters)");
    PDH_CSTATUS_NO_OBJECT
}

#[unsafe(no_mangle)]
pub extern "system" fn PdhCollectQueryData(_query: isize) -> u32 {
    unsupported!("PdhCollectQueryData (Windows performance counters)");
    PDH_CSTATUS_NO_OBJECT
}

#[unsafe(no_mangle)]
pub extern "system" fn PdhGetFormattedCounterArrayW(
    _counter: isize,
    _format: u32,
    _size: *mut u32,
    _count: *mut u32,
    _items: *mut c_void,
) -> u32 {
    unsupported!("PdhGetFormattedCounterArrayW (Windows performance counters)");
    PDH_CSTATUS_NO_OBJECT
}

#[unsafe(no_mangle)]
pub extern "system" fn PdhCloseQuery(_query: isize) -> u32 {
    PDH_CSTATUS_NO_OBJECT
}

// BSTRs (`windows-core`'s BSTR): a 4-byte length in bytes, then the
// UTF-16 characters and a NUL.

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SysAllocStringLen(text: *const u16, len: u32) -> *mut u16 {
    let bytes = len as usize * 2;
    // SAFETY: a fresh allocation, filled below.
    unsafe {
        let p = libc::malloc(4 + bytes + 2).cast::<u8>();
        if p.is_null() {
            return std::ptr::null_mut();
        }
        p.cast::<u32>().write_unaligned(bytes as u32);
        let s = p.add(4).cast::<u16>();
        if !text.is_null() {
            std::ptr::copy_nonoverlapping(text, s, len as usize);
        } else {
            std::ptr::write_bytes(s, 0, len as usize);
        }
        s.add(len as usize).write(0);
        s
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SysFreeString(s: *mut u16) {
    if !s.is_null() {
        // SAFETY: a BSTR from `SysAllocStringLen`.
        unsafe { libc::free(s.cast::<u8>().sub(4).cast()) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SysStringLen(s: *const u16) -> u32 {
    if s.is_null() {
        return 0;
    }
    // SAFETY: a BSTR from `SysAllocStringLen`.
    unsafe { s.cast::<u8>().sub(4).cast::<u32>().read_unaligned() / 2 }
}

/// A random (version 4) UUID.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn UuidCreate(out: *mut [u8; 16]) -> i32 {
    let mut b = [0u8; 16];
    // SAFETY: our buffer.
    if unsafe { libc::getrandom(b.as_mut_ptr().cast(), 16, 0) } != 16 {
        return 1717; // RPC_S_UUID_NO_ADDRESS: no randomness to be had
    }
    b[7] = (b[7] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    // SAFETY: the caller's GUID.
    unsafe { *out = b };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CoCreateFreeThreadedMarshaler(_outer: *mut c_void, out: *mut *mut c_void) -> i32 {
    unsupported!("CoCreateFreeThreadedMarshaler (COM marshaling)");
    if !out.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *out = std::ptr::null_mut() };
    }
    E_NOTIMPL
}
