//! What nativ64 tells larp-gpu, and what larp's win32-linux shim under it asks nativ64. A copy
//! of the earlier integration's `glue.rs` with `victory_gpu` read as `larp_gpu` and larp-hle's calls in
//! place of victory-hle's (seam spec section 3), less what the larp base does not need (GPU page
//! protections, write-combined and lazy-landing notes, kernel reads, the pool as a section, the
//! shim's key table: larp-gpu polls no key, the glue calls it instead).
//!
//! - Shim hooks ([`HOOKS`]): `VirtualQuery`/`VirtualProtect` of memory in nativ64's allocation
//!   table go to that table, and so do larp-gpu's own commits and decommits inside the title's
//!   reservations (`VirtualAlloc(MEM_COMMIT)`, `VirtualFree(MEM_DECOMMIT)`: its pager's arena, the
//!   write-combined heap on demand), so that the table and the write watch follow them; `SetEvent`
//!   of a title handle goes to nativ64's handle table; the title's window is the content surface
//!   of nativ64's main window, wrapped as a dxgi-wayland `HWND`, and the size larp-gpu presents
//!   at is passed on for the fit; captions are left alone. Write watching stays the shim's
//!   (userfaultfd), on ranges registered here; a range whose physical pages are also mapped
//!   elsewhere is answered for all their views ([`crate::aliases`]).
//! - Page observer ([`Observer`]): every `XMemVirtualAlloc` becomes `regions::reserved` with its
//!   labels as the title gave them (in the order of the calls: a reservation that is not the
//!   alias pool's cuts the pool's ranges there); the write-combined heap's reservation is made
//!   without its commit when `wcdemand` asks for it (`commit_on_demand`, `reserved_on_demand`).
//!   XMem's mapping changes hold one `title_memory_remapping` guard per range from `remapping`
//!   to `remapped`, which tells `title_memory_remapped`; new views of physical pages become
//!   `title_memory_view` on section 1 (one pool file); storage writes through the pool become
//!   `kernel_write_begins` and `kernel_wrote`. XMem reservations and every remapped range are
//!   (re)registered for write watching (a commit in a watched range is not); new views and
//!   storage writes into mapped pages are then touched so the kernel's watch counts them written
//!   (`touch`), and addresses left showing zeros are kept as written by `crate::aliases`.
//!   **Except in the alias pool** (a reservation labelled `(0x2040_2000, 0x23, 0x2404)`, seam
//!   spec 4.2): its views and zeros are neither touched nor kept as written. A touch is a write
//!   fault per page and would give the sparse pool file every page of the pool; the renderer
//!   never reads pool memory. A decommit of watched memory (nativ64's decommit hook: the
//!   title's `VirtualFree`, larp-gpu's through the shim, XMem's unmapping) is registered again
//!   and kept as written once committed again. The title's release of a whole allocation forgets
//!   its registration and its views, and tells larp-gpu `title_memory_remapped` (larp-gpu has no
//!   other word for it; on Windows it does not see the release at all).
//! - Kernel writes (`nativ64::kernel_write`: `ReadFile`, `fread`, storage reads into title
//!   memory): `kernel_write_begins` before, `kernel_wrote` after.
//! - Storage ([`set_storage_hooks`]): a read's address destination is placed by
//!   `mips::destination` at its enqueue (a mip buffer of larp-gpu's is written with nothing
//!   announced, a handle refused) and `mips::landed` hears its end (failed for a read into a
//!   mip buffer that never runs: cancelled, dropped by its queue's close); the pool's page names for
//!   `regions` (`mapped_pages`); the BCPack decoder (`larp_formats::bcpack`).
//! - Threads: larp-gpu's frame threads get a TEB and title TLS first ([`frame_thread`]), in case
//!   title code is reached there.
//! - Keys ([`on_key`], nativ64-gpu's key observer): F10 opens and closes the settings menu
//!   (`hle::settings`, with its Cheats page), which the arrows, Enter, Escape, Tab, Page Up and
//!   Page Down then drive ([`MENU_KEYS`], [`menu_held`]); while it is open nativ64's gamepad takes
//!   nothing from the keyboard and mouse (`gameinput::set_keyboard_taken`), as larp-hle gives
//!   the title no keys then. The host pad (js0) is not read for the menu and still reaches the
//!   title. F9 shows or hides larp-gpu's performance
//!   panel; with `diagnostics`, F7 asks
//!   for a capture and F8, while the pass recorder is on, starts or stops its recording. Each on
//!   a key's press (a held key's repeated downs, as on a focus gain, do nothing). As
//!   larp-hle's input (`LH/modules/gameinput.rs:252-296`); the title still gets these keys
//!   through nativ64's key map, which binds none of them by default.
//! - Input hold: while larp-gpu makes the title's pipelines (`pipeline::holding_input`) the
//!   title's gamepad readings are a pad at rest (`gameinput::set_input_held`), as larp-hle's
//!   `held_at_menu`.
//! - Exit ([`save_at_exit`]): larp-gpu's pipeline cache is saved when the process exits through
//!   libc's `exit`.
//! - Faults: as the earlier integration's: nativ64-run installs its own handlers first; [`install`]
//!   then registers a vectored handler that declines everything, which makes the shim install
//!   its SIGSEGV and SIGBUS handlers on top. A fault reaches larp-gpu's vectored handlers first
//!   (its mapping gap, write guards, the write-combined heap's commits); whatever they decline
//!   goes to nativ64's, which dispatches guest faults to the title's SEH and reports the rest.
//!
//! The write-watch switches are the victory base's names, read by the modules this crate
//! shares with it: `NATIV64_VICTORY_DECOMMIT`, `_TOUCH_VIEWS`, `_KEEP_MARKS`, `_TOUCH_KEEP`,
//! `_ALIAS_WATCH`, `_ALIAS_SPLIT`, `_FAILED_ASK`.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use nativ64::image_patch::Patcher;
use nativ64::windowing::RawSurface;
use nativ64_gpu::xcrdapi::{DestinationHooks, Kept, Place};
use nativ64_gpu::xmem::PageObserver;
use win32_linux::hooks::Hooks;
use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS;
use windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION;

pub static HOOKS: Hooks = Hooks {
    virtual_query: Some(virtual_query),
    virtual_protect: Some(virtual_protect),
    get_write_watch: Some(get_write_watch),
    reset_write_watch: Some(reset_write_watch),
    virtual_commit: Some(virtual_commit),
    virtual_decommit: Some(virtual_decommit),
    set_foreign_event: Some(set_foreign_event),
    add_vectored_exception_handler: None,
    title_window: Some(title_window),
    title_output: Some(title_output),
    set_window_text: Some(set_window_text),
    presenting: Some(presenting),
};

/// DirectStorage's BCPack decoder (`nativ64_gpu::xcrdapi::set_bc_decoder`): the renderer
/// tree's `larp_formats::bcpack` with its built-in tables. `NATIV64_LARP_BCPACK=0`: not
/// registered (every BCPack request refused).
fn unpack_bc(bc: u8, source: &[u8], out: &mut [u8]) -> bool {
    use larp_formats::bcpack::{decode, Tables};
    static TABLES: OnceLock<Option<Tables>> = OnceLock::new();
    let tables = TABLES.get_or_init(|| match Tables::builtin() {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!("nativ64-larp: no BCPack tables, packed textures are not loaded: {}", e.0);
            None
        }
    });
    match tables {
        Some(t) => decode(bc, source, out, t).is_ok(),
        None => false,
    }
}

/// Everything in the module text, once. `lib.rs`'s `install` calls it; tests too.
pub fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if !win32_linux::hooks::install(&HOOKS) {
            tracing::warn!("nativ64-larp: the shim had hooks already");
        }
        if !observe_title_memory() {
            tracing::warn!("nativ64-larp: xmem had a page observer already");
        }
        nativ64::kernel_write::set_hook(Some(kernel_write));
        if std::env::var_os("NATIV64_LARP_BCPACK").is_none_or(|v| v != "0") {
            nativ64_gpu::xcrdapi::set_bc_decoder(unpack_bc);
        }
        if !set_storage_hooks() {
            tracing::warn!("nativ64-larp: storage had destination hooks already");
        }
        larp_gpu::regions::mapped_pages_from(mapped_pages);
        larp_gpu::on_frame_thread(frame_thread);
        larp_gpu::on_report(report);
        if !nativ64_gpu::wsi::set_key_observer(on_key) {
            tracing::warn!("nativ64-larp: the window backend had a key observer already");
        }
        if !nativ64::gameinput::set_input_held(larp_gpu::pipeline::holding_input) {
            tracing::warn!("nativ64-larp: the gamepad had an input hold already");
        }
        if !larp_gpu::pipeline::on_input_hold_started(nativ64::gameinput::discard_mouse_input) {
            tracing::warn!("nativ64-larp: the renderer had an input hold observer already");
        }
        if !nativ64::gameinput::set_keyboard_taken(crate::hle::settings::is_open) {
            tracing::warn!("nativ64-larp: the keyboard was taken by another menu already");
        }
        // SAFETY: registers a plain C function, as victory-gpu does for its exit reports.
        if unsafe { libc::atexit(save_at_exit) } != 0 {
            tracing::warn!("nativ64-larp: the pipeline cache will not be saved at exit");
        }
        // SAFETY: registers a handler of the right type; the shim installs its signal
        // handlers now, over nativ64's, and chains to them.
        let h = unsafe {
            win32_linux::exception::AddVectoredExceptionHandler(0, Some(decline as win32_linux::exception::Handler))
        };
        if h.is_null() {
            tracing::warn!("nativ64-larp: the shim's fault handlers are not in place");
        }
        // The split watch's SIGBUS handler in front of the shim's, and nativ64's map hook for its
        // kept checks (only with its switch).
        crate::split::arm();
        crate::split::hook_mappings();
    });
}

/// The glue's write-watch line: public for tests.
pub fn write_watch_line() -> String {
    crate::aliases::line()
}

/// The glue's lines of failed write-watch questions and of changes of mappings: public for
/// tests.
pub fn write_watch_failures_line() -> String {
    format!("{}; {}", crate::armed::line(), crate::aliases::changes_line())
}

/// What the glue knows of the 64 KiB page at `address` (`crate::aliases::stale_facts`; its
/// times only with `VICTORY_REFRESH_CHECK=1`): for a diagnostics line. Public for tests.
pub fn stale_facts(address: usize) -> String {
    crate::aliases::stale_facts(address)
}

/// `EXCEPTION_CONTINUE_SEARCH` for everything: only there to put the shim's signal handlers in
/// place (see the module text).
unsafe extern "system" fn decline(_: *mut EXCEPTION_POINTERS) -> i32 {
    0
}

// ---- build ----

/// The build every offset of this base names (larp's tables and the heartbeat below): the
/// title's PE `TimeDateStamp` and `SizeOfImage` of 1.0.2.1, as the earlier integration's
/// `ultrawide::BUILD`.
pub const BUILD: (u32, u32) = (0x6AF7_83D4, 0x0B06_D000);

/// The build of the image `patcher` holds: (PE `TimeDateStamp`, `SizeOfImage`) from its mapped
/// headers.
pub fn build_of(patcher: &Patcher) -> Option<(u32, u32)> {
    let u32_at = |rva: u32| patcher.bytes(rva, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let pe = u32_at(0x3c)?;
    (patcher.bytes(pe, 4)? == b"PE\0\0").then_some(())?;
    Some((u32_at(pe + 8)?, u32_at(pe + 0x50)?))
}

/// Whether the image `patcher` holds is [`BUILD`]; why not otherwise.
pub fn check_build(patcher: &Patcher) -> Result<(), String> {
    match build_of(patcher) {
        Some(BUILD) => Ok(()),
        Some((stamp, image)) => Err(format!(
            "the title's build (stamp {stamp:#x}, image {image:#x}) is not 1.0.2.1 (stamp {:#x}, image {:#x})",
            BUILD.0, BUILD.1
        )),
        None => Err("the image has no PE headers to tell its build".into()),
    }
}

// ---- the title's hang detector ----

/// The heartbeat: an 8-byte time the title stores as it advances, aligned, in its writable
/// data (`LA/run.rs:42-44`, the earlier integration's `watchdog::HEARTBEAT`).
pub const HEARTBEAT: u32 = 0x071B_6338;

/// For the provider: larp-gpu feeds the title's hang detector while its pipeline waits hold a
/// title thread (`pipeline::feed_watchdog_at`), when the image is [`BUILD`] and the heartbeat
/// lies in its writable data. True when told; a line says why not otherwise.
pub fn feed_watchdog(patcher: &Patcher) -> bool {
    let say = |why: &str| eprintln!("nativ64-larp: the title's hang detector is not fed during pipeline waits: {why}");
    if let Err(why) = check_build(patcher) {
        say(&why);
        return false;
    }
    if HEARTBEAT as usize + 8 > patcher.size() || patcher.protection(HEARTBEAT) & libc::PROT_WRITE == 0 {
        say("the heartbeat is not in the image's writable data");
        return false;
    }
    larp_gpu::pipeline::feed_watchdog_at(patcher.base() as usize + HEARTBEAT as usize);
    true
}

// ---- threads ----

/// What larp-gpu's frame threads call first (`on_frame_thread`): the thread gets a TEB and the
/// title's TLS, as a title thread has, through nativ64's thread hooks; attach only (the
/// thread's guard is kept until the process ends). Nothing found so far runs title code on
/// those threads (seam spec 2.3, Q2): this is for the case one does. Without thread hooks (no
/// image loaded, tests) nothing.
pub fn frame_thread() {
    if let Some(hooks) = nativ64::process::thread_hooks() {
        let _guard = (hooks.attach)();
    }
}

// ---- the title's end ----

/// At the process's exit (`atexit`): larp-gpu's pipeline cache is saved, as larp-hle does at the
/// title's end (`LH/modules/lifecycle.rs:358-363`): the blobs still queued are written (it waits
/// up to 2 s) and the list of the title's creations gets what it lacks. Reached by the title's
/// CRT `exit` (nativ64 runs the title's handlers, then `libc::exit`) and by `nativ64-run`
/// returning from `main`. Not by `TerminateProcess`, `_exit`, a fault's end or a kill: those
/// keep what larp-gpu wrote as it went (blobs as made, the list every 20 s at most).
extern "C" fn save_at_exit() {
    crate::imports::report_upscaler();
    // A panic must not cross into libc.
    if std::panic::catch_unwind(larp_gpu::pipeline::save_pipeline_cache).is_err() {
        eprintln!("nativ64-larp: saving the pipeline cache at exit failed");
    }
}

// ---- keys ----

/// What a key of the title's window does in larp-gpu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    /// F9: the performance panel shown or hidden (`overlay::perf::toggle`).
    PerfPanel,
    /// F7: the next frame captured with its targets (`capture::key`).
    #[cfg(feature = "diagnostics")]
    Capture,
    /// F8: the pass recorder's continuous recording started or stopped (`passrec::key`).
    #[cfg(feature = "diagnostics")]
    PassRecorder,
}

/// The keys [`on_key`] acts on, as evdev codes, in the order of [`HELD`].
pub const KEYS: [(u32, KeyAction); KEY_COUNT] = [
    (67, KeyAction::PerfPanel),
    #[cfg(feature = "diagnostics")]
    (65, KeyAction::Capture),
    #[cfg(feature = "diagnostics")]
    (66, KeyAction::PassRecorder),
];
const KEY_COUNT: usize = if cfg!(feature = "diagnostics") { 3 } else { 1 };

/// Which of [`KEYS`] are down now.
static HELD: [std::sync::atomic::AtomicBool; KEY_COUNT] = [const { std::sync::atomic::AtomicBool::new(false) }; KEY_COUNT];

/// The action of `event`, if it presses one of [`KEYS`]: a down of a key that was up. F8 only
/// while `recorder_on` (larp takes it only then). A focus loss lets every key go. `held` is
/// kept from event to event.
pub fn key_pressed(
    event: nativ64_gpu::wsi::KeyEvent,
    held: &[std::sync::atomic::AtomicBool; KEY_COUNT],
    recorder_on: bool,
) -> Option<KeyAction> {
    use nativ64_gpu::wsi::KeyEvent;
    use std::sync::atomic::Ordering::Relaxed;
    match event {
        KeyEvent::Held(code) => {
            if let Some(i) = KEYS.iter().position(|&(c, _)| c == code) {
                held[i].store(true, Relaxed);
            }
            None
        }
        KeyEvent::Focus(_) => {
            held.iter().for_each(|h| h.store(false, Relaxed));
            None
        }
        KeyEvent::Key { code, down } => {
            let i = KEYS.iter().position(|&(c, _)| c == code)?;
            let action = KEYS[i].1;
            #[cfg(feature = "diagnostics")]
            if action == KeyAction::PassRecorder && !recorder_on {
                return None;
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = recorder_on;
            (!held[i].swap(down, Relaxed) && down).then_some(action)
        }
    }
}

/// The settings menu's keys as evdev codes, and the menu's action of each (larp-hle's
/// keyboard, `LH/modules/gameinput.rs` `menu_input`, less F7: that is the capture key here).
pub const MENU_KEYS: [(u32, u32); 11] = {
    use crate::hle::settings as m;
    [
        (68, m::TOGGLE),     // F10
        (103, m::UP),        // Up
        (108, m::DOWN),      // Down
        (105, m::LEFT),      // Left
        (106, m::RIGHT),     // Right
        (28, m::CONFIRM),    // Enter
        (96, m::CONFIRM),    // keypad Enter
        (1, m::BACK),        // Escape
        (15, m::NEXT_PAGE),  // Tab
        (104, m::PREV_PAGE), // Page Up
        (109, m::NEXT_PAGE), // Page Down
    ]
};

#[derive(Default)]
struct MenuKeyboard {
    down: u32,
    /// Keys already down when focus entered. None can start a menu action until released.
    wait_release: u32,
    unfocused: bool,
}

impl MenuKeyboard {
    fn held(&mut self, event: nativ64_gpu::wsi::KeyEvent) -> Option<u32> {
        use nativ64_gpu::wsi::KeyEvent;
        match event {
            KeyEvent::Focus(front) => {
                self.down = 0;
                self.wait_release = 0;
                self.unfocused = !front;
                return Some(0);
            }
            KeyEvent::Held(code) => {
                let i = MENU_KEYS.iter().position(|&(c, _)| c == code)?;
                self.wait_release |= 1 << i;
                return None;
            }
            KeyEvent::Key { code, down } => {
                let i = MENU_KEYS.iter().position(|&(c, _)| c == code)?;
                let bit = 1 << i;
                if !down {
                    self.down &= !bit;
                    self.wait_release &= !bit;
                } else if !self.unfocused && self.wait_release & bit == 0 {
                    self.down |= bit;
                }
            }
        }
        Some(MENU_KEYS.iter().enumerate().filter(|&(i, _)| self.down & (1 << i) != 0)
            .fold(0, |all, (_, &(_, a))| all | a))
    }
}

/// The keyboard observer sends menu keys to F10 and handles larp-gpu's panel keys.
pub fn on_key(event: nativ64_gpu::wsi::KeyEvent) {
    static MENU: std::sync::LazyLock<std::sync::Mutex<MenuKeyboard>> = std::sync::LazyLock::new(Default::default);
    let held = MENU.lock().unwrap_or_else(|e| e.into_inner()).held(event);
    if let Some(held) = held {
        crate::hle::settings::input(held, held != 0);
    }
    if event == nativ64_gpu::wsi::KeyEvent::Focus(true) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::info!(
                "nativ64-larp: the title's window has the keyboard: F10 settings menu (its last page Cheats with NATIV64_CHEATS=1), F9 performance panel{}",
                if cfg!(feature = "diagnostics") { ", F7 capture, F8 pass recorder (when on)" } else { "" }
            );
        });
    }
    #[cfg(feature = "diagnostics")]
    let recorder_on = larp_gpu::passrec::on();
    #[cfg(not(feature = "diagnostics"))]
    let recorder_on = false;
    match key_pressed(event, &HELD, recorder_on) {
        Some(KeyAction::PerfPanel) => larp_gpu::overlay::perf::toggle(),
        #[cfg(feature = "diagnostics")]
        Some(KeyAction::Capture) => larp_gpu::capture::key(),
        #[cfg(feature = "diagnostics")]
        Some(KeyAction::PassRecorder) => larp_gpu::passrec::key(),
        None => {}
    }
}

// ---- storage ----

/// [`enqueue`] and [`ended`] as the storage queues' destination hooks; false if they had hooks
/// already. [`install`] calls it.
pub fn set_storage_hooks() -> bool {
    nativ64_gpu::xcrdapi::set_destination_hooks(DestinationHooks { enqueue, ended })
}

/// Where storage writes what `destination` names, as the queues take it: title memory between
/// the kernel-write calls, a mip buffer of larp-gpu's with nothing announced (the buffer is held
/// with the request, `Kept`), or nothing.
pub fn place(destination: larp_gpu::mips::Destination) -> (Place, Option<Kept>) {
    use larp_gpu::mips::Destination;
    match destination {
        Destination::Title => (Place::Title, None),
        d @ Destination::Buffer(_) => (Place::Own, Some(Box::new(d))),
        Destination::Refused => (Place::Refused, None),
    }
}

/// At `EnqueueRequest`, for a read into `[at, at + len)`: [`place`] of larp-gpu's answer
/// (`mips::destination`).
pub fn enqueue(at: usize, len: usize) -> (Place, Option<Kept>) {
    place(larp_gpu::mips::destination(at, len))
}

/// After the read ran (`ok`: whole), on its queue's thread before the queue's next command:
/// larp-gpu hears that a buffer's bytes landed (`mips::landed`). A read into a buffer (`Own`)
/// that never runs (cancelled, dropped by its queue's close or last release, enqueued on a
/// closed queue) comes here once with `ok` false, on the thread that dropped it, so the buffer
/// is marked failed (no upload) and the change stops waiting for it. Nothing for a read into
/// title memory or one refused (no token).
pub fn ended(kept: Option<Kept>, ok: bool) {
    let Some(kept) = kept else { return };
    match kept.downcast::<larp_gpu::mips::Destination>() {
        Ok(d) => larp_gpu::mips::landed(*d, ok),
        Err(_) => tracing::warn!("nativ64-larp: a storage read ended with a token that is no destination"),
    }
}

/// `regions`'s question (`mapped_pages_from`): each 64 KiB page of `[from, to)` that shows a
/// physical page, with that page named `[0, slot]` (one pool file: one section). False while
/// XMem's pool is locked.
fn mapped_pages(from: usize, to: usize, out: &mut Vec<(usize, [usize; 2])>) -> bool {
    let mut pages = Vec::new();
    if !nativ64_gpu::xmem::mapped_pages(from, to, &mut pages) {
        return false;
    }
    out.extend(pages.into_iter().map(|(at, slot)| (at, [0, slot])));
    true
}

// ---- shim hooks ----

fn virtual_query(at: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    let i = nativ64::api_ms_win_core_memory::query_table(at)?;
    Some(MEMORY_BASIC_INFORMATION {
        BaseAddress: i.base as *mut c_void,
        AllocationBase: i.allocation_base as *mut c_void,
        AllocationProtect: i.allocation_protect,
        PartitionId: 0,
        RegionSize: i.size,
        State: i.state,
        Protect: i.protect,
        Type: i.kind,
    })
}

fn virtual_protect(at: usize, size: usize, protect: u32) -> Option<Result<u32, u32>> {
    nativ64::api_ms_win_core_memory::query_table(at)?;
    Some(nativ64::api_ms_win_core_memory::protect(at, size, protect))
}

/// larp-gpu's `VirtualAlloc(MEM_COMMIT)` of memory in nativ64's table: committed there (an
/// `mprotect` that keeps the range's write-watch registration).
fn virtual_commit(at: usize, size: usize, protect: u32) -> Option<Result<(), u32>> {
    const MEM_COMMIT: u32 = 0x1000;
    nativ64::api_ms_win_core_memory::query_table(at)?;
    Some(nativ64::api_ms_win_core_memory::alloc(at, size, MEM_COMMIT, protect, None).map(|_| ()))
}

/// larp-gpu's `VirtualFree(MEM_DECOMMIT)` of memory in nativ64's table: decommitted there, which
/// tells the decommit hook ([`decommitted`]).
fn virtual_decommit(at: usize, size: usize) -> Option<Result<(), u32>> {
    const MEM_DECOMMIT: u32 = 0x4000;
    nativ64::api_ms_win_core_memory::query_table(at)?;
    Some(nativ64::api_ms_win_core_memory::free(at, size, MEM_DECOMMIT))
}

/// `GetWriteWatch`: a range in which a physical page is also mapped at another address is
/// answered for every view of its pages ([`crate::aliases`]); everything else is the kernel's
/// answer.
unsafe fn get_write_watch(
    flags: u32,
    base: *const c_void,
    size: usize,
    out: *mut *mut c_void,
    count: *mut usize,
    granularity: *mut u32,
) -> Option<u32> {
    // SAFETY: the caller's arguments, as Win32 takes them.
    unsafe { crate::aliases::get_write_watch(flags, base, size, out, count, granularity) }
}

/// `ResetWriteWatch`: what was found through other views and kept for the range goes too; the
/// shim then resets the kernel's marks.
fn reset_write_watch(base: usize, size: usize) -> Option<u32> {
    crate::aliases::reset(base, size)
}

fn set_foreign_event(handle: usize) -> bool {
    nativ64::handles::set_event(handle) != 0
}

fn set_window_text(_hwnd: usize, _text: &str) -> bool {
    // The caption stays the title's (the layer would put its frame rate there).
    true
}

// Guest and DXGI handles are deliberately distinct. No descriptor-address
// cache for XCB: the worker gives out one strong pin per chain creation.
struct EmbeddedOutput(usize, std::sync::Arc<dyn nativ64::windowing::ContentOutput>);
// SAFETY: the ContentOutput pin carries the same descriptor lifetime guarantee.
unsafe impl win32_linux::hooks::AttachedWindow for EmbeddedOutput {
    fn descriptor(&self) -> usize { self.1.descriptor() }
    fn attached(&self) -> bool { self.1.attached() }
    fn presenting(&self, width: u32, height: u32) {
        nativ64::windowing::set_window_content_size(self.0, width, height);
    }
}
fn title_output() -> win32_linux::hooks::TitleOutput {
    use nativ64::windowing::TitleOutput as Host;
    use win32_linux::hooks::TitleOutput as Renderer;
    match nativ64::windowing::title_output() {
        Host::Attached(hwnd, pin) => Renderer::Attached(std::sync::Arc::new(EmbeddedOutput(hwnd, pin))),
        Host::Unavailable => Renderer::Unavailable,
        Host::Legacy => Renderer::Legacy,
    }
}

/// The dxgi-wayland `HWND` made for each of nativ64's windows, by nativ64 `HWND` (made once,
/// kept: the swap chain holds it).
static WRAPPED: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

/// The `HWND` dxgi-wayland takes for the title's window: its content surface.
fn title_window() -> Option<usize> {
    let Some(hwnd) = nativ64::windowing::main_window() else {
        tracing::warn!("nativ64-larp: the title has no window yet");
        return None;
    };
    let mut wrapped = WRAPPED.lock().unwrap_or_else(|e| e.into_inner());
    let wrapped = wrapped.get_or_insert_with(HashMap::new);
    if let Some(&w) = wrapped.get(&hwnd) {
        return Some(w);
    }
    // Made after the first configure is acked (it waits), and the window mapped by nativ64.
    let Some(RawSurface::Wayland { display, surface }) = nativ64::windowing::window_content_surface(hwnd) else {
        tracing::warn!(hwnd, "nativ64-larp: the title's window has no content surface");
        return None;
    };
    let (w, h) = nativ64::windowing::window_client_size(hwnd).unwrap_or((0, 0));
    let w = dxgi::dxgi_wayland_window_wrap(display, surface, w.max(0) as u32, h.max(0) as u32);
    if w.is_null() {
        return None;
    }
    tracing::info!(hwnd, "nativ64-larp: presenting to the title's window");
    wrapped.insert(hwnd, w as usize);
    Some(w as usize)
}

/// larp-gpu presents `width` x `height` to the window `wrapped` from now on.
fn presenting(wrapped: usize, width: u32, height: u32) {
    let hwnd = WRAPPED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.iter().find(|&(_, &w)| w == wrapped).map(|(&h, _)| h));
    if let Some(hwnd) = hwnd {
        nativ64::windowing::set_window_content_size(hwnd, width, height);
    }
}

// ---- the alias pool ----

/// The alias pool's labels: `XMemVirtualAlloc`'s kind, flags and protection of the reservation
/// the title maps its pool pages under (`L/regions.rs:134`).
pub const ALIAS_POOL: (u32, u64, u32) = (0x2040_2000, 0x23, 0x2404);

/// The reservations made with [`ALIAS_POOL`]'s labels, base to end, less the parts later
/// reservations with other labels took (an address belongs to the latest reservation that
/// holds it, as in `regions`).
static POOL: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

fn pool() -> std::sync::MutexGuard<'static, BTreeMap<usize, usize>> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// `[at, end)` is no longer the pool's.
fn cut_pool(p: &mut BTreeMap<usize, usize>, at: usize, end: usize) {
    let meets: Vec<(usize, usize)> = p
        .range(..end)
        .rev()
        .take_while(|&(_, &e)| e > at)
        .map(|(&a, &e)| (a, e))
        .collect();
    for (a, e) in meets {
        p.remove(&a);
        if a < at {
            p.insert(a, at);
        }
        if e > end {
            p.insert(end, e);
        }
    }
}

/// The parts of `[at, at + len)` outside the alias pool's reservations, in order.
pub fn outside_pool(at: usize, len: usize) -> Vec<(usize, usize)> {
    let end = at.saturating_add(len);
    let p = pool();
    let mut out = Vec::new();
    let mut from = at;
    let first = p.range(..=at).next_back().filter(|&(_, &e)| e > at).map(|(&a, _)| a).unwrap_or(at);
    for (&a, &e) in p.range(first..end) {
        if a > from {
            out.push((from, a - from));
        }
        from = from.max(e);
    }
    if from < end {
        out.push((from, end - from));
    }
    out
}

/// Whether any of `[at, at + len)` lies in the alias pool's reservations.
pub fn in_pool(at: usize, len: usize) -> bool {
    outside_pool(at, len) != [(at, len)]
}

/// Since the start: 4 KiB pages of new views, and of zeros, in the alias pool, left alone.
static POOL_LEFT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

// ---- page observer ----

pub struct Observer;
pub static OBSERVER: Observer = Observer;

thread_local! {
    /// The `title_memory_remapping` guards of this thread's changes in progress, one entry per
    /// change.
    static CHANGING: RefCell<Vec<Box<dyn Any>>> = const { RefCell::new(Vec::new()) };
}

/// The page observer, the title's `VirtualFree` hook and the decommit hook; false if xmem had an
/// observer already. [`install`] calls it; tests too.
pub fn observe_title_memory() -> bool {
    let set = nativ64_gpu::xmem::set_observer(&OBSERVER);
    nativ64::api_ms_win_core_memory::set_free_hook(Some(title_virtual_free));
    nativ64::api_ms_win_core_memory::set_decommit_hook(Some(decommitted));
    set
}

/// The title's `VirtualFree` (before it): a release of a whole allocation is no longer watched
/// (`crate::armed`), its views are views no longer, it is no longer the alias pool, and larp-gpu
/// forgets what it knew of the range (`title_memory_remapped`: its views and guards there).
fn title_virtual_free(at: usize, size: usize, kind: u32) {
    const MEM_RELEASE: u32 = 0x8000;
    if kind != MEM_RELEASE || size != 0 {
        return;
    }
    let Some(len) = nativ64::api_ms_win_core_memory::allocation_size(at) else {
        return;
    };
    cut_pool(&mut pool(), at, at.saturating_add(len));
    if decommit_on() {
        crate::armed::disarm(at, len);
        crate::aliases::forget_fresh(at, len);
        // Views of physical pages released with it (XMem is not told of the title's own
        // release): what was written through them goes to their pages' other views.
        if crate::aliases::has_views(at, len) {
            crate::aliases::changing(&[(at, len)]);
            crate::aliases::changed(at, len, crate::aliases::FREED);
        }
    }
    larp_gpu::title_memory_remapped(at, len);
}

/// Whether a decommit of watched memory is told ([`decommitted`]), and the title's release of a
/// whole allocation ([`title_virtual_free`]): on unless `NATIV64_VICTORY_DECOMMIT=0` (the name
/// `crate::aliases` reads). Read once.
pub(crate) fn decommit_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_DECOMMIT").is_none_or(|v| v != "0"))
}

thread_local! {
    /// Decommits made inside this thread's change of mappings (XMem's unmapping of physical
    /// pages decommits), for its `remapped`.
    static DECOMMITS: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

/// nativ64's decommit hook: `[at, at + len)` was decommitted (the title's `VirtualFree`,
/// larp-gpu's through the shim, or XMem unmapping physical pages), and holds a fresh mapping of
/// inaccessible pages that the watch's registration does not cover. For memory the glue
/// watches, the range is registered again now, and kept as written for the first question once
/// committed again (its zeros are new bytes to a host copy: `crate::aliases::fresh`). Views of
/// physical pages there are gone. Inside a change of mappings its `remapped` does both after it
/// forgets the range's views.
fn decommitted(at: usize, len: usize) {
    if !decommit_on() || !crate::armed::touches(at, at.saturating_add(len)) {
        return;
    }
    if CHANGING.with(|c| !c.borrow().is_empty()) {
        DECOMMITS.with(|d| d.borrow_mut().push((at, len)));
        return;
    }
    if crate::aliases::has_views(at, len) {
        crate::aliases::changed(at, len, crate::aliases::REMAPPED);
    }
    after_decommit(at, len);
}

/// [`decommitted`]'s registration and zeros.
fn after_decommit(at: usize, len: usize) {
    watch(at, len);
    if !crate::aliases::fresh(at, len) {
        TOUCHED[ZEROS_UNKEPT].fetch_add((len / 4096) as u64, Relaxed);
    }
    stats();
}

fn watch(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    crate::armed::arm(at, len);
    if crate::split::on() {
        // Pages on the split watch stay there (registering them here fails with EBUSY).
        for (a, e) in crate::split::async_runs(at, at.saturating_add(len)) {
            win32_linux::writewatch::register(a, e - a);
        }
        crate::split::registration_changed(at, len);
        return;
    }
    win32_linux::writewatch::register(at, len);
}

/// Whether a new view of physical pages, and a storage write into mapped physical pages, are
/// made writes the kernel's watch sees ([`touch`]); `NATIV64_VICTORY_TOUCH_VIEWS=0` turns it
/// off. Read once.
fn touch_views() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_TOUCH_VIEWS").is_none_or(|v| v != "0"))
}

/// Whether a commit of a range that is watched already leaves it be (`allocated`): registering
/// it again write-protects every page, which takes the marks of writes nobody asked about yet.
/// `NATIV64_VICTORY_KEEP_MARKS=0` registers again. Read once.
fn keep_marks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_KEEP_MARKS").is_none_or(|v| v != "0"))
}

/// Since the start ([`stats`]): 4 KiB pages touched after a view, after a storage write; pages
/// left alone (not committed writable, or not in the allocation table); pages whose touch
/// failed; commits whose write marks were kept; pages left showing zeros kept as written;
/// decommitted pages whose zeros nothing keeps; pages that could not be touched, kept as
/// written instead.
static TOUCHED: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const AFTER_VIEW: usize = 0;
const AFTER_WRITE: usize = 1;
const NOT_WRITABLE: usize = 2;
const TOUCH_FAILED: usize = 3;
const MARKS_KEPT: usize = 4;
const ZEROS_KEPT: usize = 5;
const ZEROS_UNKEPT: usize = 6;
const KEPT_UNTOUCHED: usize = 7;

/// Whether a page [`touch`] cannot touch is kept as written by `crate::aliases` (on unless
/// `NATIV64_VICTORY_TOUCH_KEEP=0`). Read once.
fn touch_keep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_TOUCH_KEEP").is_none_or(|v| v != "0"))
}

/// The pages of `[at, at + len)` count as written for the kernel's write watch from now on,
/// bytes unchanged, where they are committed and writable: `MADV_POPULATE_WRITE`, a write fault
/// per page taken by the kernel (the earlier integration's `touch`, see there). With the split watch its
/// pages are marked written there instead. The caller leaves the alias pool out.
fn touch(at: usize, len: usize, why: usize) {
    const PAGE: usize = 4096;
    let end = at.saturating_add(len).next_multiple_of(PAGE);
    if crate::split::on() {
        crate::split::mark(at, at.saturating_add(len));
        for (a, e) in crate::split::async_runs(at & !(PAGE - 1), end) {
            touch_run(a, e, why);
        }
    } else {
        touch_run(at & !(PAGE - 1), end, why);
    }
    stats();
}

/// [`touch`] of `[p, end)` (4 KiB aligned).
fn touch_run(mut p: usize, end: usize, why: usize) {
    const PAGE: usize = 4096;
    while p < end {
        let Some(i) = nativ64::api_ms_win_core_memory::query_table_until(p, end) else {
            TOUCHED[NOT_WRITABLE].fetch_add(((end - p) / PAGE) as u64, Relaxed);
            break;
        };
        let run = (i.base + i.size).min(end) - p;
        let pages = (run / PAGE) as u64;
        let writable = i.state == 0x1000 && matches!(i.protect & !0x700, 0x04 | 0x08 | 0x40 | 0x80);
        // A page that cannot be touched is kept as written by `crate::aliases` instead, where
        // it can be read.
        let readable = i.state == 0x1000 && !matches!(i.protect & 0xff, 0 | 0x01 | 0x10);
        let keep = || readable && touch_keep() && crate::aliases::keep_written(p, run);
        // SAFETY (madvise): a range of the allocation table; no byte is written.
        let counter = if !writable {
            if keep() {
                KEPT_UNTOUCHED
            } else {
                NOT_WRITABLE
            }
        } else if unsafe { libc::madvise(p as *mut c_void, run, libc::MADV_POPULATE_WRITE) } == 0 {
            why
        } else if keep() {
            KEPT_UNTOUCHED
        } else {
            TOUCH_FAILED
        };
        TOUCHED[counter].fetch_add(pages, Relaxed);
        p += run;
    }
}

/// Whether all of `[at, at + len)` is watched already (registered for write protection; with
/// the split watch, its pages count as watched and the rest is asked).
fn watched(at: usize, len: usize) -> bool {
    let end = at.saturating_add(len);
    if crate::split::on() {
        return crate::split::async_runs(at, end)
            .into_iter()
            .all(|(a, e)| win32_linux::writewatch::scan(a, e, false, usize::MAX, &mut Vec::new()).is_some());
    }
    win32_linux::writewatch::scan(at, end, false, usize::MAX, &mut Vec::new()).is_some()
}

/// The lines of [`TOUCHED`], of the write watch and of storage, at the 1024th, 2048th, ..
/// event (touch or commit) and at most once a minute otherwise.
fn stats() {
    static EVENTS: AtomicU64 = AtomicU64::new(0);
    static LAST: AtomicU64 = AtomicU64::new(0);
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let n = EVENTS.fetch_add(1, Relaxed) + 1;
    let secs = START.get_or_init(std::time::Instant::now).elapsed().as_secs();
    let last = LAST.load(Relaxed);
    let due = secs >= last + 60 && LAST.compare_exchange(last, secs, Relaxed, Relaxed).is_ok();
    if !due && !(n >= 1024 && n.is_power_of_two()) {
        return;
    }
    report();
}

/// The glue's lines (with each of larp-gpu's diagnostics reports, and from [`stats`]).
fn report() {
    crate::imports::report_upscaler();
    for line in lines() {
        tracing::info!("nativ64-larp: {line}");
    }
}

/// What [`report`] logs: the write watch's touches and answers, then storage. Public for tests.
pub fn lines() -> Vec<String> {
    let t = |i: usize| TOUCHED[i].load(Relaxed);
    let p = nativ64_gpu::xcrdapi::page_list_counts();
    let [unpacked, bytes, refused, failed] = nativ64_gpu::xcrdapi::bc_counts();
    vec![
        format!(
            "write-watch touches since the start: {} pages after views, {} after page writes, {} pages of zeros \
             kept as written, {} left alone (not committed writable), {} failed; {} commits kept their write marks, \
             {} bytes committed again; alias pool: {} pages of new views and {} of zeros left alone \
             (NATIV64_VICTORY_TOUCH_VIEWS={}, NATIV64_VICTORY_KEEP_MARKS={})",
            t(AFTER_VIEW),
            t(AFTER_WRITE),
            t(ZEROS_KEPT),
            t(NOT_WRITABLE),
            t(TOUCH_FAILED),
            t(MARKS_KEPT),
            nativ64_gpu::xmem::recommitted_bytes(),
            POOL_LEFT[0].load(Relaxed),
            POOL_LEFT[1].load(Relaxed),
            u8::from(touch_views()),
            u8::from(keep_marks()),
        ),
        crate::aliases::line(),
        crate::armed::line(),
        format!(
            "{}; {} decommitted pages of 4 KiB whose zeros nothing keeps; {} pages that could not be touched kept as \
             written (NATIV64_VICTORY_TOUCH_KEEP={})",
            crate::aliases::changes_line(),
            t(ZEROS_UNKEPT),
            t(KEPT_UNTOUCHED),
            u8::from(touch_keep())
        ),
        format!(
            "DirectStorage BCPack requests since the start: {unpacked} unpacked ({} MB), {refused} refused for want \
             of a decoder, {failed} failed as invalid data (NATIV64_LARP_BCPACK=0: all refused)",
            bytes >> 20
        ),
        format!(
            "DirectStorage page lists since the start: {} requests run, {} enqueued (with larp's pager none \
             should come); lists that differ: {} enqueue→submit, {} submit→read, {} enqueue→read; {} on the \
             enqueuing thread's stack; {} without a Submit copy (NATIV64_STORAGE_PAGES={})",
            p.requests,
            p.enqueued,
            p.enqueue_submit,
            p.submit_read,
            p.enqueue_read,
            p.on_stack,
            p.no_submit,
            p.mode.name(),
        ),
    ]
}

impl PageObserver for Observer {
    fn reserved(&self, at: usize, len: usize, kind: u32, flags: u64, protect: u32, title_placed: bool) {
        // Before larp-gpu hears of it: what is the pool's from now on is never touched.
        {
            let mut p = pool();
            let end = at.saturating_add(len);
            cut_pool(&mut p, at, end);
            if (kind, flags, protect) == ALIAS_POOL && len != 0 {
                p.insert(at, end);
            }
        }
        larp_gpu::regions::reserved(at, len, kind, flags, protect, title_placed);
    }

    fn commit_on_demand(&self, kind: u32, flags: u64, protect: u32) -> bool {
        larp_gpu::wcdemand::on_demand(kind, flags, protect)
    }

    fn reserved_on_demand(&self, at: usize, len: usize, host_protect: u32) {
        larp_gpu::wcdemand::reserved(at, len, host_protect);
    }

    fn remapping(&self, ranges: &[(usize, usize)]) {
        // One guard per range, held to `remapped`: no read in place of those bytes meanwhile.
        let guards: Vec<_> = ranges.iter().map(|&(at, len)| larp_gpu::title_memory_remapping(at, len)).collect();
        CHANGING.with(|c| c.borrow_mut().push(Box::new(guards)));
        // What was written through these views is kept for their pages' other views.
        crate::aliases::changing(ranges);
    }

    fn remapped(&self, ranges: &[(usize, usize)]) {
        for &(at, len) in ranges {
            crate::aliases::changed(at, len, crate::aliases::REMAPPED);
            larp_gpu::title_memory_remapped(at, len);
            // New mappings are new VMAs: watched again from here.
            watch(at, len);
        }
        // Decommitted by the change (an unmapping): zeros once committed again, kept after
        // the range's views were forgotten above.
        for (at, len) in DECOMMITS.with(|d| std::mem::take(&mut *d.borrow_mut())) {
            after_decommit(at, len);
        }
        CHANGING.with(|c| drop(c.borrow_mut().pop()));
    }

    fn viewed(&self, at: usize, len: usize, offset: u64) {
        // Noted before the touch below (see `crate::aliases`).
        crate::aliases::viewed(at, len, offset);
        // One pool file: one section, any stable number.
        larp_gpu::title_memory_view(at, len, 1, offset);
        // `remapped` registered the fresh mapping with every page unwritten: what it shows now
        // is written as far as a host copy of the address goes. Not in the alias pool.
        if touch_views() {
            let outside = outside_pool(at, len);
            let left: usize = len - outside.iter().map(|&(_, l)| l).sum::<usize>();
            POOL_LEFT[0].fetch_add((left / 4096) as u64, Relaxed);
            for (a, l) in outside {
                touch(a, l, AFTER_VIEW);
            }
        }
    }

    fn zeroed(&self, at: usize, len: usize) {
        // An unmapped tile or a freed page's view: kept as written for the next question
        // (`crate::aliases::zeroed`), else touched as a new view is. Not in the alias pool.
        if !touch_views() {
            return;
        }
        let outside = outside_pool(at, len);
        let left: usize = len - outside.iter().map(|&(_, l)| l).sum::<usize>();
        POOL_LEFT[1].fetch_add((left / 4096) as u64, Relaxed);
        for (a, l) in outside {
            if crate::aliases::zeroed(a, l) {
                TOUCHED[ZEROS_KEPT].fetch_add((l / 4096) as u64, Relaxed);
                stats();
            } else {
                touch(a, l, AFTER_VIEW);
            }
        }
    }

    fn written(&self, at: usize, len: usize) {
        // A storage write through the pool file (a page destination; with larp's pager none
        // should come): told as the kernel's writes are, after the fact.
        crate::aliases::stored(at, len);
        larp_gpu::kernel_write_begins(at, len);
        larp_gpu::kernel_wrote(at, len);
        // The bytes went in through the file: no page table of this view saw them.
        if touch_views() {
            for (a, l) in outside_pool(at, len) {
                touch(a, l, AFTER_WRITE);
            }
        }
    }

    fn allocated(&self, at: usize, len: usize, committed: bool, _protect: u32) {
        crate::aliases::observing();
        let len = len.next_multiple_of(4096);
        // A commit inside a watched reservation keeps its registration (commits are
        // `mprotect`): registering again would write-protect pages written before it.
        if committed && len != 0 && keep_marks() && watched(at, len) {
            TOUCHED[MARKS_KEPT].fetch_add(1, Relaxed);
            stats();
            return;
        }
        watch(at, len);
    }

    fn freeing(&self, at: usize, len: usize) {
        cut_pool(&mut pool(), at, at.saturating_add(len));
        crate::aliases::changing(&[(at, len)]);
        crate::aliases::changed(at, len, crate::aliases::FREED);
        win32_linux::writewatch::unregister(at, len);
        crate::armed::disarm(at, len);
        crate::split::registration_changed(at, len);
    }
}

// ---- kernel writes ----

// With the split watch, its pages of the range are opened (and held open) before the write
// and marked written after it, before the renderer hears of it (`crate::split`).
fn kernel_write(at: usize, len: usize, done: bool) {
    if done {
        crate::split::kernel_wrote(at, len);
        larp_gpu::kernel_wrote(at, len);
    } else {
        crate::split::kernel_will_write(at, len);
        larp_gpu::kernel_write_begins(at, len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_gpu::mips::{Destination, HANDLE};

    #[test]
    fn destinations_map_to_places() {
        assert!(matches!(place(Destination::Title), (Place::Title, None)));
        assert!(matches!(place(Destination::Refused), (Place::Refused, None)));
        // With no mip buffer made, any address is title memory, and a handle is refused.
        assert!(matches!(enqueue(0x7_0000_0000, 0x1000), (Place::Title, None)));
        assert!(matches!(enqueue(HANDLE as usize | 0x40, 0x1000), (Place::Refused, None)));
        // An end without a token, or with one that is not larp-gpu's, changes nothing.
        ended(None, true);
        ended(Some(Box::new(5u32)), false);
        ended(Some(Box::new(Destination::Title)), true);
    }

    /// A read into a mip buffer that never ran ends failed (as the storage queues end a dropped
    /// `Own` read): the handle's change has no read pending any more and the buffer is gone.
    #[test]
    fn a_failed_end_of_a_mip_read_releases_its_buffer() {
        use larp_gpu::mips;
        let len = 64u64;
        let handle = mips::hand_out(&mips::Range {
            kind: mips::Kind::Whole,
            texinfo: 0x1000,
            class: 0,
            desc: [0; 14],
            first: 0,
            size: len,
            cpu_read: true,
            shifted: false,
            content: None,
        });
        let at = mips::read_into(handle, 0, len) as usize;
        mips::issued(handle);
        assert!(mips::reads_pending(handle));
        let (where_, kept) = enqueue(at, len as usize);
        assert_eq!(where_, Place::Own);
        assert!(kept.is_some());
        ended(kept, false);
        assert!(!mips::reads_pending(handle), "the change waits for no read");
        assert!(matches!(mips::destination(at, len as usize), Destination::Title), "the buffer is gone");
        mips::release(handle);
    }

    #[test]
    fn pool_ranges_follow_the_order_of_reservations() {
        let o = &OBSERVER;
        let (k, f, p) = ALIAS_POOL;
        const B: usize = 0x7f12_0000_0000;
        o.reserved(B, 0x10_0000, k, f, p, false);
        assert!(in_pool(B, 0x1000) && in_pool(B + 0xf_f000, 0x1000) && !in_pool(B + 0x10_0000, 0x1000));
        // A part the title placed with other labels is not the pool's.
        o.reserved(B + 0x4_0000, 0x1_0000, 0x2000, 3, 4, true);
        assert_eq!(outside_pool(B, 0x10_0000), [(B + 0x4_0000, 0x1_0000)]);
        assert_eq!(
            outside_pool(B - 0x1000, 0x10_2000),
            [(B - 0x1000, 0x1000), (B + 0x4_0000, 0x1_0000), (B + 0x10_0000, 0x1000)]
        );
        // The same labels again over it: the pool's again.
        o.reserved(B + 0x4_0000, 0x1_0000, k, f, p, true);
        assert!(outside_pool(B, 0x10_0000).is_empty());
        // A reservation with other labels where the pool was (released, the address reused).
        o.reserved(B, 0x10_0000, 0x2000, 3, 4, false);
        assert!(!in_pool(B, 0x10_0000));
    }

    /// An image of 1.0.2.1's size (untouched anonymous memory) with PE headers of `stamp`.
    fn image(stamp: u32) -> (*mut u8, usize) {
        let size = BUILD.1 as usize;
        // SAFETY: a fresh anonymous mapping.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        } as *mut u8;
        assert_ne!(base.cast(), libc::MAP_FAILED);
        // SAFETY: the headers' bytes, inside the mapping above.
        let put = |at: usize, v: &[u8]| unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), base.add(at), v.len()) };
        put(0x3c, &0x100u32.to_le_bytes());
        put(0x100, b"PE\0\0");
        put(0x108, &stamp.to_le_bytes());
        put(0x150, &BUILD.1.to_le_bytes());
        (base, size)
    }

    #[test]
    fn the_watchdog_is_fed_only_for_the_known_build_with_its_heartbeat_writable() {
        use nativ64::image_patch::Prot;
        let writable = [Prot { start: 0, len: BUILD.1 as usize, prot: libc::PROT_READ | libc::PROT_WRITE }];
        let read_only = [Prot { start: 0, len: BUILD.1 as usize, prot: libc::PROT_READ }];
        let (other, size) = image(0x1234_5678);
        let p = Patcher::new(other, size, &writable);
        assert_eq!(build_of(&p), Some((0x1234_5678, BUILD.1)));
        assert!(check_build(&p).unwrap_err().contains("not 1.0.2.1"));
        assert!(!feed_watchdog(&p));
        let (known, size) = image(BUILD.0);
        assert_eq!(check_build(&Patcher::new(known, size, &read_only)), Ok(()));
        assert!(!feed_watchdog(&Patcher::new(known, size, &read_only)));
        assert!(feed_watchdog(&Patcher::new(known, size, &writable)));
    }

    #[test]
    fn keys_act_once_per_press_until_the_window_loses_the_keyboard() {
        use nativ64_gpu::wsi::KeyEvent;
        let held = [const { std::sync::atomic::AtomicBool::new(false) }; KEY_COUNT];
        let key = |code, down| key_pressed(KeyEvent::Key { code, down }, &held, false);
        // The window gets the keyboard, then F9 goes down, again (a held key), and up.
        assert_eq!(key_pressed(KeyEvent::Focus(true), &held, false), None);
        assert_eq!(key(67, true), Some(KeyAction::PerfPanel));
        assert_eq!(key(67, true), None, "still held");
        assert_eq!(key(67, false), None);
        assert_eq!(key(67, true), Some(KeyAction::PerfPanel), "pressed again");
        // Keys of no action here: F1, F6 (larp's padding cleanup is always on now), F10 and
        // Escape (the settings menu's, `menu_held`), letters.
        for code in [59, 64, 68, 30, 1] {
            assert_eq!(key(code, true), None, "evdev {code}");
        }
        // The focus lost with F9 held: pressed anew on the next down.
        assert_eq!(key_pressed(KeyEvent::Focus(false), &held, false), None);
        assert_eq!(key(67, true), Some(KeyAction::PerfPanel));
        // F7 and F8: actions only in diagnostics builds, F8 only while the recorder is on.
        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(key(65, true), Some(KeyAction::Capture));
            assert_eq!(key(66, true), None, "recorder off");
            assert_eq!(key_pressed(KeyEvent::Key { code: 66, down: true }, &held, true), Some(KeyAction::PassRecorder));
        }
        #[cfg(not(feature = "diagnostics"))]
        for code in [65, 66] {
            assert_eq!(key_pressed(KeyEvent::Key { code, down: true }, &held, true), None, "evdev {code}");
        }
    }

    #[test]
    fn the_menu_keys_give_the_menu_its_actions_while_held() {
        use crate::hle::settings as m;
        use nativ64_gpu::wsi::KeyEvent;
        let keys = std::cell::RefCell::new(MenuKeyboard::default());
        let key = |code, down| keys.borrow_mut().held(KeyEvent::Key { code, down });
        assert_eq!(key(68, true), Some(m::TOGGLE));
        assert_eq!(key(68, true), Some(m::TOGGLE), "a repeated down changes nothing");
        assert_eq!(key(28, true), Some(m::TOGGLE | m::CONFIRM));
        assert_eq!(key(96, true), Some(m::TOGGLE | m::CONFIRM));
        assert_eq!(key(28, false), Some(m::TOGGLE | m::CONFIRM), "keypad Enter still held");
        assert_eq!(key(68, false), Some(m::CONFIRM));
        // no menu key: the menu is not told
        assert_eq!(key(30, true), None, "a letter");
        assert_eq!(key(67, true), None, "F9, the performance panel's");
        assert_eq!(key(65, true), None, "F7, the capture's");
        assert_eq!(keys.borrow_mut().held(KeyEvent::Focus(true)), Some(0));
        // a focus loss lets every key go
        assert_eq!(keys.borrow_mut().held(KeyEvent::Focus(false)), Some(0));
        assert_eq!(key(96, false), Some(0));
        assert_eq!(keys.borrow_mut().held(KeyEvent::Focus(true)), Some(0));
        for (code, action) in [
            (103, m::UP),
            (108, m::DOWN),
            (105, m::LEFT),
            (106, m::RIGHT),
            (1, m::BACK),
            (15, m::NEXT_PAGE),
            (104, m::PREV_PAGE),
            (109, m::NEXT_PAGE),
        ] {
            assert_eq!(key(code, true), Some(action), "evdev {code}");
            assert_eq!(key(code, false), Some(0), "evdev {code}");
        }
    }

    #[test]
    fn mapped_pages_name_one_section() {
        let mut out = vec![(1, [2, 3])];
        assert!(mapped_pages(0x1000_0000, 0x2000_0000, &mut out));
        // Nothing mapped there; what was in `out` stays.
        assert_eq!(out, [(1, [2, 3])]);
    }
}

#[cfg(test)]
mod xcb_test;
