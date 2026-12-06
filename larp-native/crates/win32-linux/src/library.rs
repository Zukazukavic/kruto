//! Libraries on dlopen/dlsym. An `HMODULE` is the library's load address
//! (as on Windows, so `address - module` is an offset in it); a table maps
//! it to the dlopen handle `GetProcAddress` needs.
//!
//! Names: a path or name is tried as given, then a `.dll` name as
//! `lib<name>.so`. `d3d12.dll` and `d3d12core.dll` are vkd3d-proton's
//! libraries.

use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::sync::Mutex;

use crate::{BOOL, ERROR_INVALID_HANDLE, ERROR_MOD_NOT_FOUND, ERROR_PROC_NOT_FOUND, FALSE, HANDLE, TRUE, fail, narrow, wide};

static MODULES: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

fn modules<R>(f: impl FnOnce(&mut HashMap<usize, usize>) -> R) -> R {
    let mut g = MODULES.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

#[repr(C)]
struct LinkMap {
    l_addr: usize,
    l_name: *const libc::c_char,
    l_ld: *mut c_void,
    l_next: *mut LinkMap,
    l_prev: *mut LinkMap,
}

const RTLD_DI_LINKMAP: i32 = 2;

/// The module value for dlopen handle `handle`: its load address (the
/// handle itself for the main program, which loads at its own addresses).
fn module_of(handle: *mut c_void) -> usize {
    let mut map: *mut LinkMap = std::ptr::null_mut();
    // SAFETY: a handle from dlopen; the link map is the loader's.
    let base = unsafe {
        if libc::dlinfo(handle, RTLD_DI_LINKMAP, (&raw mut map).cast()) == 0 && !map.is_null() { (*map).l_addr } else { 0 }
    };
    let module = if base == 0 { handle as usize } else { base };
    modules(|m| m.insert(module, handle as usize));
    module
}

/// The names to try for `name`.
fn candidates(name: &str) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    let file = lower.rsplit(['/', '\\']).next().unwrap_or(&lower).to_owned();
    match file.as_str() {
        "d3d12.dll" => return vec!["libvkd3d-proton-d3d12.so".into()],
        "d3d12core.dll" => return vec!["libvkd3d-proton-d3d12core.so".into()],
        _ => {}
    }
    let mut out = vec![name.to_owned()];
    if let Some(stem) = file.strip_suffix(".dll") {
        out.push(format!("lib{stem}.so"));
    }
    out
}

fn open(name: &str, flags: i32) -> HANDLE {
    // A DXC library (the validator's `dxil`) sets signal handlers of its
    // own when it loads (`crate::exception::KeepSignals`).
    let _keep = crate::exception::KeepSignals::new();
    for c in candidates(name) {
        let Ok(c) = CString::new(c) else { continue };
        // SAFETY: a NUL-terminated name.
        let h = unsafe { libc::dlopen(c.as_ptr(), flags) };
        if !h.is_null() {
            crate::exception::tame_dxc();
            return module_of(h) as HANDLE;
        }
    }
    fail(ERROR_MOD_NOT_FOUND, std::ptr::null_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn LoadLibraryExW(name: *const u16, _file: HANDLE, _flags: u32) -> HANDLE {
    // SAFETY: the caller's string.
    match unsafe { wide(name) } {
        Some(n) => open(&n, libc::RTLD_NOW | libc::RTLD_LOCAL),
        None => fail(crate::ERROR_INVALID_PARAMETER, std::ptr::null_mut()),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn LoadLibraryW(name: *const u16) -> HANDLE {
    // SAFETY: as `LoadLibraryExW`.
    unsafe { LoadLibraryExW(name, std::ptr::null_mut(), 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn LoadLibraryExA(name: *const u8, _file: HANDLE, _flags: u32) -> HANDLE {
    // SAFETY: the caller's string.
    match unsafe { narrow(name) } {
        Some(n) => open(&n, libc::RTLD_NOW | libc::RTLD_LOCAL),
        None => fail(crate::ERROR_INVALID_PARAMETER, std::ptr::null_mut()),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn LoadLibraryA(name: *const u8) -> HANDLE {
    // SAFETY: as `LoadLibraryExA`.
    unsafe { LoadLibraryExA(name, std::ptr::null_mut(), 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FreeLibrary(module: HANDLE) -> BOOL {
    let Some(h) = modules(|m| m.get(&(module as usize)).copied()) else {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    };
    // SAFETY: a dlopen handle of ours; the loader counts references.
    unsafe { libc::dlclose(h as *mut c_void) };
    TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetProcAddress(module: HANDLE, name: *const u8) -> Option<unsafe extern "system" fn() -> isize> {
    if (name as usize) < 0x10000 {
        crate::unsupported!("GetProcAddress by ordinal");
        return None;
    }
    let Some(h) = modules(|m| m.get(&(module as usize)).copied()) else {
        return fail(ERROR_INVALID_HANDLE, None);
    };
    // SAFETY: a dlopen handle of ours and the caller's NUL-terminated name.
    let f = unsafe { libc::dlsym(h as *mut c_void, name.cast()) };
    if f.is_null() {
        return fail(ERROR_PROC_NOT_FOUND, None);
    }
    // SAFETY: a function's address, as the caller asked for.
    Some(unsafe { std::mem::transmute::<*mut c_void, unsafe extern "system" fn() -> isize>(f) })
}

fn loaded(name: Option<String>) -> HANDLE {
    match name {
        // SAFETY: the main program, already loaded.
        None => module_of(unsafe { libc::dlopen(std::ptr::null(), libc::RTLD_NOW) }) as HANDLE,
        Some(n) => open(&n, libc::RTLD_NOW | libc::RTLD_NOLOAD),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetModuleHandleW(name: *const u16) -> HANDLE {
    // SAFETY: the caller's string.
    loaded(unsafe { wide(name) })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetModuleHandleA(name: *const u8) -> HANDLE {
    // SAFETY: the caller's string.
    loaded(unsafe { narrow(name) })
}

const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 4;

/// `GetModuleHandleExW`; with `FROM_ADDRESS`, the module holding the
/// address (`dladdr`). References are not counted.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetModuleHandleExW(flags: u32, name: *const u16, out: *mut HANDLE) -> BOOL {
    if out.is_null() {
        return fail(crate::ERROR_INVALID_PARAMETER, FALSE);
    }
    let module = if flags & GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS != 0 {
        // SAFETY: plain data the loader fills in.
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        // SAFETY: an address; the loader only looks it up.
        if unsafe { libc::dladdr(name.cast(), &mut info) } == 0 || info.dli_fbase.is_null() {
            return fail(ERROR_MOD_NOT_FOUND, FALSE);
        }
        // SAFETY: the file the loader named; NOLOAD only finds it.
        let h = unsafe { libc::dlopen(info.dli_fname, libc::RTLD_NOW | libc::RTLD_NOLOAD) };
        let base = info.dli_fbase as usize;
        if !h.is_null() {
            modules(|m| m.insert(base, h as usize));
        }
        base as HANDLE
    } else {
        // SAFETY: the caller's string.
        loaded(unsafe { wide(name) })
    };
    // SAFETY: the caller's out pointer.
    unsafe { *out = module };
    if module.is_null() { FALSE } else { TRUE }
}

/// The file of `module` (a module handle of ours: the base the loader
/// mapped it at; null: the program), as UTF-16 with its NUL, cut to `size`
/// characters as Windows does (then ERROR_INSUFFICIENT_BUFFER). The number
/// of characters written without the NUL; 0 on failure.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetModuleFileNameW(module: HANDLE, out: *mut u16, size: u32) -> u32 {
    if out.is_null() || size == 0 {
        return fail(crate::ERROR_INSUFFICIENT_BUFFER, 0);
    }
    let exe = || std::fs::read_link("/proc/self/exe").ok().map(|p| p.to_string_lossy().into_owned());
    let path = if module.is_null() {
        exe()
    } else {
        // SAFETY: plain data the loader fills in.
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        // SAFETY: an address; the loader only looks it up.
        if unsafe { libc::dladdr(module.cast_const(), &mut info) } == 0 || info.dli_fname.is_null() {
            return fail(ERROR_MOD_NOT_FOUND, 0);
        }
        // SAFETY: the loader's NUL-terminated name.
        let name = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy().into_owned();
        // The program itself is named "" by some loaders.
        if name.is_empty() { exe() } else { Some(name) }
    };
    let Some(path) = path else {
        return fail(ERROR_MOD_NOT_FOUND, 0);
    };
    let wide: Vec<u16> = path.encode_utf16().collect();
    let room = size as usize - 1;
    let n = wide.len().min(room);
    // SAFETY: the caller's `size` characters.
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), out, n);
        *out.add(n) = 0;
    }
    if wide.len() > room {
        return fail(crate::ERROR_INSUFFICIENT_BUFFER, size);
    }
    n as u32
}
