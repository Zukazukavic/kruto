//! The handle table: what each handle this crate made stands for, and
//! `CloseHandle`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{BOOL, ERROR_INVALID_HANDLE, FALSE, HANDLE, TRUE, fail};

/// `GetCurrentProcess()`.
pub const CURRENT_PROCESS: isize = -1;
/// `GetCurrentThread()`.
pub const CURRENT_THREAD: isize = -2;
/// Handles of objects without a descriptor start here (above any
/// descriptor number the kernel hands out).
pub const PSEUDO_BASE: usize = 0x4000_0000;
/// Set in every handle this crate makes; the low 32 bits are the
/// descriptor (or the pseudo number).
pub const TAG: usize = 1 << 40;

/// The descriptor of a handle of ours.
pub fn fd(h: HANDLE) -> i32 {
    (h as usize & 0xFFFF_FFFF) as i32
}

/// Whether `h` is one this crate made (or a pseudo handle).
pub fn is_ours(h: HANDLE) -> bool {
    let v = h as isize;
    v == CURRENT_PROCESS || v == CURRENT_THREAD || (v > 0 && h as usize & TAG != 0)
}

#[derive(Debug, Clone)]
pub enum Object {
    /// An eventfd; `manual` for a manual-reset event.
    Event { manual: bool },
    /// A memfd or a duplicated file descriptor; `size` bytes. A section
    /// made `SEC_RESERVE` has its pages committed by `VirtualAlloc` on a
    /// view: `committed` holds those (offset ranges), which later views
    /// map accessible; the rest of such a view is `PROT_NONE`.
    Mapping { size: u64, reserve: bool, committed: Vec<(u64, u64)> },
    /// A thread of this process.
    Thread { tid: i32 },
    /// A thread snapshot: the threads, and the next to give.
    Snapshot { threads: Vec<u32>, next: usize },
}

impl Object {
    fn has_fd(&self) -> bool {
        matches!(self, Object::Event { .. } | Object::Mapping { .. })
    }
}

static TABLE: Mutex<Option<HashMap<usize, Object>>> = Mutex::new(None);
static NEXT: AtomicUsize = AtomicUsize::new(PSEUDO_BASE);

fn table<R>(f: impl FnOnce(&mut HashMap<usize, Object>) -> R) -> R {
    let mut g = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

/// Registers descriptor `fd` as `object`; its handle is the descriptor
/// with [`TAG`].
pub fn insert_fd(fd: i32, object: Object) -> HANDLE {
    let h = fd as usize | TAG;
    table(|t| t.insert(h, object));
    h as HANDLE
}

/// Registers an object without a descriptor.
pub fn insert(object: Object) -> HANDLE {
    let h = NEXT.fetch_add(4, Ordering::Relaxed) | TAG;
    table(|t| t.insert(h, object));
    h as HANDLE
}

/// What `h` stands for, if this crate made it.
pub fn get(h: HANDLE) -> Option<Object> {
    table(|t| t.get(&(h as usize)).cloned())
}

/// Runs `f` on the object of `h`.
pub fn with<R>(h: HANDLE, f: impl FnOnce(&mut Object) -> R) -> Option<R> {
    table(|t| t.get_mut(&(h as usize)).map(f))
}

/// The thread id a handle names (`GetCurrentThread()` too).
pub fn thread_id(h: HANDLE) -> Option<i32> {
    if h as isize == CURRENT_THREAD {
        // SAFETY: a plain system call.
        return Some(unsafe { libc::gettid() });
    }
    match get(h) {
        Some(Object::Thread { tid }) => Some(tid),
        _ => None,
    }
}

/// Whether `h` names this process.
pub fn is_current_process(h: HANDLE) -> bool {
    h as isize == CURRENT_PROCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn CloseHandle(h: HANDLE) -> BOOL {
    let v = h as isize;
    if v == CURRENT_PROCESS || v == CURRENT_THREAD {
        return TRUE;
    }
    let Some(object) = table(|t| t.remove(&(h as usize))) else {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    };
    if object.has_fd() {
        // SAFETY: a descriptor this crate opened for the handle.
        unsafe { libc::close(fd(h)) };
    }
    TRUE
}
