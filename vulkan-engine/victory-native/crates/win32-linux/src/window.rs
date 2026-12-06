//! user32: the host path's own window (the swap chain's) and the caption
//! it writes the frame rate into. There are no Win32 windows on Linux:
//! enumerating them finds none and making one with user32 fails (said
//! once). The layer takes its window from the host (`title_window` hook)
//! or the DXGI library ([`crate::dxgi::create_window`]) instead, and its
//! caption goes to the `set_window_text` hook or the DXGI library. The
//! keyboard of the host's window is told by the host ([`set_key`],
//! [`set_foreground`]) and read back with `GetAsyncKeyState` and
//! `GetForegroundWindow`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::{BOOL, FALSE, HANDLE, TRUE, unsupported};

pub type WndEnumProc = Option<unsafe extern "system" fn(HANDLE, isize) -> BOOL>;

/// There are no Win32 windows in this process: nothing to enumerate.
#[unsafe(no_mangle)]
pub extern "system" fn EnumWindows(_f: WndEnumProc, _l: isize) -> BOOL {
    TRUE
}

/// [`FOREGROUND`] is this process's window, made by its main thread; any
/// other handle is no window (0, `ERROR_INVALID_WINDOW_HANDLE`).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetWindowThreadProcessId(hwnd: HANDLE, process: *mut u32) -> u32 {
    const ERROR_INVALID_WINDOW_HANDLE: u32 = 1400;
    let ours = hwnd == FOREGROUND;
    if !process.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *process = if ours { std::process::id() } else { 0 } };
    }
    if ours {
        std::process::id()
    } else {
        crate::fail(ERROR_INVALID_WINDOW_HANDLE, 0)
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn IsWindowVisible(_hwnd: HANDLE) -> BOOL {
    FALSE
}

#[unsafe(no_mangle)]
pub extern "system" fn InternalGetWindowText(_hwnd: HANDLE, _out: *mut u16, _max: i32) -> i32 {
    unsupported!("InternalGetWindowText");
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetWindowTextW(hwnd: HANDLE, text: *const u16) -> BOOL {
    // SAFETY: the caller's NUL-terminated text.
    let text = unsafe { crate::wide(text) }.unwrap_or_default();
    let set = match crate::hooks::get().set_window_text {
        Some(f) => f(hwnd as usize, &text),
        None => crate::dxgi::set_title(hwnd as usize, &text),
    };
    if set {
        TRUE
    } else {
        unsupported!("SetWindowTextW (no set_window_text hook, no DXGI library)");
        FALSE
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn RegisterClassExW(_class: *const c_void) -> u16 {
    unsupported!("RegisterClassExW (no Win32 windows on Linux)");
    0
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn CreateWindowExW(
    _ex: u32,
    _class: *const u16,
    _name: *const u16,
    _style: u32,
    _x: i32,
    _y: i32,
    _w: i32,
    _h: i32,
    _parent: HANDLE,
    _menu: HANDLE,
    _instance: HANDLE,
    _param: *const c_void,
) -> HANDLE {
    unsupported!("CreateWindowExW (no Win32 windows on Linux)");
    std::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub extern "system" fn DefWindowProcW(_hwnd: HANDLE, _msg: u32, _w: usize, _l: isize) -> isize {
    0
}

/// -1: an error, so a message loop ends.
#[unsafe(no_mangle)]
pub extern "system" fn GetMessageW(_msg: *mut c_void, _hwnd: HANDLE, _min: u32, _max: u32) -> BOOL {
    unsupported!("GetMessageW");
    -1
}

#[unsafe(no_mangle)]
pub extern "system" fn TranslateMessage(_msg: *const c_void) -> BOOL {
    FALSE
}

#[unsafe(no_mangle)]
pub extern "system" fn DispatchMessageW(_msg: *const c_void) -> isize {
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn LoadCursorW(_instance: HANDLE, _name: *const u16) -> HANDLE {
    unsupported!("LoadCursorW");
    std::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub extern "system" fn AdjustWindowRect(_rect: *mut c_void, _style: u32, _menu: BOOL) -> BOOL {
    unsupported!("AdjustWindowRect");
    FALSE
}

// ---- the keyboard, as the host's window sees it ----
//
// The layer's own keys (F1 settings menu, F3 stats panel, F9 capture) are
// polled with `GetAsyncKeyState` while `GetForegroundWindow` is a window of
// this process. There is no Win32 keyboard here: the host process tells this
// crate the keys of its window ([`set_key`], by virtual key) and whether that
// window has the keyboard ([`set_foreground`]).

/// The window in front while the host's window has the keyboard: not a real
/// window, only a non-null handle that [`GetWindowThreadProcessId`] says is
/// this process's.
pub const FOREGROUND: HANDLE = 0xF0E6_0000_usize as HANDLE;

/// Per virtual key: [`DOWN`] and [`PRESSED`].
static KEYS: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
/// The host's window has the keyboard.
static IN_FRONT: AtomicBool = AtomicBool::new(false);
/// The key is held now.
const DOWN: u8 = 1;
/// The key went down since `GetAsyncKeyState` last asked about it.
const PRESSED: u8 = 2;

/// The host's window got (`true`) or lost the keyboard. On a loss every key
/// is up, and presses not asked about yet are forgotten: the host is told
/// nothing about keys while another window has the keyboard.
pub fn set_foreground(front: bool) {
    IN_FRONT.store(front, Ordering::Relaxed);
    if !front {
        for k in &KEYS {
            k.store(0, Ordering::Relaxed);
        }
    }
}

/// The virtual key `vk` went down or up in the host's window. Repeats of a
/// held key change nothing.
pub fn set_key(vk: u8, down: bool) {
    let k = &KEYS[usize::from(vk)];
    if down {
        if k.fetch_or(DOWN, Ordering::Relaxed) & DOWN == 0 {
            k.fetch_or(PRESSED, Ordering::Relaxed);
        }
    } else {
        k.fetch_and(!DOWN, Ordering::Relaxed);
    }
}

/// The host's window while it has the keyboard ([`FOREGROUND`]), else none.
#[unsafe(no_mangle)]
pub extern "system" fn GetForegroundWindow() -> HANDLE {
    if IN_FRONT.load(Ordering::Relaxed) { FOREGROUND } else { std::ptr::null_mut() }
}

/// As user32: the high bit while the key is down, the low bit when it went
/// down since the last call. Also the high bit, once, for a key pressed and
/// released again since the last call: the layer polls its keys once per
/// presented frame (F3, F9), and a tap shorter than a frame (80 ms at 12 fps)
/// would fall between two polls. Only keys the host reports ([`set_key`]).
#[unsafe(no_mangle)]
pub extern "system" fn GetAsyncKeyState(key: i32) -> i16 {
    let Some(k) = u8::try_from(key).ok().map(|vk| &KEYS[usize::from(vk)]) else {
        return 0;
    };
    let state = k.fetch_and(!PRESSED, Ordering::Relaxed);
    if state & PRESSED != 0 {
        i16::MIN | 1
    } else if state & DOWN != 0 {
        i16::MIN
    } else {
        0
    }
}
