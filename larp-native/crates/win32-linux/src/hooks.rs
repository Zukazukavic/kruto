//! What the embedding process supplies that a shim cannot know: its own
//! view of title memory (protections it keeps in a table, its write
//! tracking), its handle table (the title's events), its exception
//! dispatch, and its window. Installed once with [`install`]; each hook
//! left `None` keeps this crate's own behaviour. A hook answering `None`
//! for an address means "not mine": this crate answers then.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION;

/// A stable DXGI descriptor and its pinned native resources, not just an HWND.
/// Detachment prevents future frames; it must not revoke the descriptor.
///
/// # Safety
/// The returned address must be a readable DXGI descriptor (including
/// its native handles) for the entire lifetime of this owner.
pub unsafe trait AttachedWindow: Send + Sync {
    fn descriptor(&self) -> usize;
    fn attached(&self) -> bool;
    fn presenting(&self, width: u32, height: u32);
}
pub enum TitleOutput {
    Legacy,
    Unavailable,
    Attached(std::sync::Arc<dyn AttachedWindow>),
}

/// The host process's hooks.
#[derive(Clone, Copy, Default)]
pub struct Hooks {
    /// `VirtualQuery` of memory the host manages (title memory).
    pub virtual_query: Option<fn(at: usize) -> Option<MEMORY_BASIC_INFORMATION>>,
    /// `VirtualProtect` of memory the host manages: `Ok(previous
    /// protection)` or `Err(Win32 error)`. A raw `mprotect` would put the
    /// host's own protection table out of step.
    pub virtual_protect: Option<fn(at: usize, size: usize, protect: u32) -> Option<Result<u32, u32>>>,
    /// `GetWriteWatch` of memory the host tracks: Win32's arguments, and
    /// its answer (0 on success).
    pub get_write_watch:
        Option<unsafe fn(flags: u32, base: *const c_void, size: usize, out: *mut *mut c_void, count: *mut usize, granularity: *mut u32) -> Option<u32>>,
    /// `ResetWriteWatch` of memory the host tracks (0 on success).
    pub reset_write_watch: Option<fn(base: usize, size: usize) -> Option<u32>>,
    /// `VirtualAlloc` committing pages of memory the host manages (an
    /// address given, `MEM_COMMIT` without `MEM_RESERVE`): Win32's address,
    /// size and protection as the caller gave them; `Ok(())` when
    /// committed, `Err(Win32 error)` to fail the call. larp-gpu commits and
    /// decommits inside the title's reservations (its pager, the
    /// write-combined heap on demand), which the host's allocation table
    /// must see.
    pub virtual_commit: Option<fn(at: usize, size: usize, protect: u32) -> Option<Result<(), u32>>>,
    /// `VirtualFree` with `MEM_DECOMMIT` of memory the host manages: Win32's
    /// address and size as the caller gave them (size 0: the whole
    /// allocation); `Ok(())` when decommitted, `Err(Win32 error)` to fail.
    pub virtual_decommit: Option<fn(at: usize, size: usize) -> Option<Result<(), u32>>>,
    /// `SetEvent` on a handle this crate did not make: the title's, from
    /// the host's handle table (`fence.rs` sets the events a title fence
    /// waits with). True when set.
    pub set_foreign_event: Option<fn(handle: usize) -> bool>,
    /// `AddVectoredExceptionHandler`: the host dispatches faults itself
    /// (its SEH for the title); this crate then installs no signal
    /// handler. The handler takes `EXCEPTION_POINTERS` with the host's
    /// (SysV) convention.
    pub add_vectored_exception_handler: Option<fn(first: u32, handler: crate::exception::Handler) -> *mut c_void>,
    /// The window the title presents to, as the DXGI layer takes an HWND;
    /// the layer then makes no window of its own.
    pub title_window: Option<fn() -> Option<usize>>,
    /// If supplied, distinguish a missing embedded output from permission to create a fallback.
    pub title_output: Option<fn() -> TitleOutput>,
    /// A window's caption (the layer writes the frame rate into it).
    pub set_window_text: Option<fn(hwnd: usize, text: &str) -> bool>,
    /// The layer presents `width` x `height` buffers to the window `hwnd` from now on (its
    /// swap chain was made or resized): for a host that scales them into its window.
    pub presenting: Option<fn(hwnd: usize, width: u32, height: u32)>,
}

static HOOKS: OnceLock<&'static Hooks> = OnceLock::new();
static NONE: Hooks = Hooks {
    virtual_query: None,
    virtual_protect: None,
    get_write_watch: None,
    reset_write_watch: None,
    virtual_commit: None,
    virtual_decommit: None,
    set_foreign_event: None,
    add_vectored_exception_handler: None,
    title_window: None,
    title_output: None,
    set_window_text: None,
    presenting: None,
};

/// Installs the host's hooks, before the layer's first call; false if some
/// were installed already (those stay).
pub fn install(hooks: &'static Hooks) -> bool {
    HOOKS.set(hooks).is_ok()
}

/// The hooks in force.
pub fn get() -> &'static Hooks {
    HOOKS.get().copied().unwrap_or(&NONE)
}

/// Tells the host the size the layer presents at to `hwnd` (see [`Hooks::presenting`]).
pub fn presenting(hwnd: usize, width: u32, height: u32) {
    if let Some(f) = get().presenting {
        f(hwnd, width, height);
    }
}

/// The host's window for the title, if it gave one.
pub fn title_window() -> Option<usize> {
    get().title_window.and_then(|f| f())
}
