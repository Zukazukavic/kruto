//! What nativ64 tells victory-gpu, and what the win32-linux shim under it asks nativ64.
//!
//! - Logging: a `tracing` subscriber on stderr, filtered by `VICTORY_LOG`, else `RUST_LOG`,
//!   else `info`.
//! - Shim hooks ([`HOOKS`]): `VirtualQuery`/`VirtualProtect` of memory in nativ64's
//!   allocation table go to that table (raw `mprotect` would put it out of step); `SetEvent`
//!   of a title handle goes to nativ64's handle table; the title's window is the content
//!   surface of nativ64's main window (`window_content_surface`: the swap chain's buffers are
//!   scaled into the window aspect-fitted, as nativ64's own presentation does), wrapped as a
//!   dxgi-wayland `HWND`, and the size victory-gpu presents at (`presenting`) is passed on
//!   for the fit; captions are left alone. Write watching stays the shim's (userfaultfd), on
//!   ranges registered here; a range whose physical pages are also mapped elsewhere is
//!   answered for all their views ([`crate::aliases`]: the kernel's watch is per mapping).
//! - Page observer ([`Observer`]): XMem's mapping changes become `title_memory_remapping` /
//!   `title_memory_freeing` before and `title_memory_remapped` after (the guard is held
//!   across the change), new views of physical pages become `title_memory_view` on one section
//!   (the pool memfd, registered in the shim's handle table so victory-gpu can map it too),
//!   storage writes through the pool become `title_memory_written(.., true)`, commits
//!   `title_memory_committed`, releases `title_memory_freeing`. XMem memory asked for
//!   write-combined (protection bit 0x400) becomes `title_memory_write_combined`, and the title's
//!   `VirtualFree` calls `title_memory_freed` (which forgets it), as victory-hle does on Windows
//!   ([`report_write_combined`]; `NATIV64_VICTORY_WC=0`: neither). XMem memory asked for a
//!   read-only GPU protection (`PAGE_GRAPHICS_READONLY` and the two execute ones, no writable
//!   GPU bit) becomes `title_memory_gpu_readonly`; any other protection given by XMem or the
//!   title's `VirtualAlloc`/`VirtualProtect` (nativ64's protect hook), and every free, decommit
//!   or placeholder split or join, `title_memory_gpu_writable` ([`note_gpu_protection`]; what
//!   victory-gpu's `VICTORY_GPU_RO_SKIP` and `VICTORY_GPU_RO_CHECK` go by). XMem reservations and every
//!   remapped range are (re)registered for write watching (a commit in a watched range is
//!   not: that would take the marks of earlier writes); new views and storage writes into
//!   mapped pages are then touched so the kernel's watch counts them written (`touch`), and
//!   addresses left showing zeros (`zeroed`: an unmapped tile, a freed page's view) are kept as
//!   written by `crate::aliases` (touched with its watch off or the split watch on). A
//!   decommit of watched memory (nativ64's decommit hook: the title's `VirtualFree`, XMem's
//!   unmapping) is registered again and kept as written once committed again, and the title's
//!   release of an allocation forgets its views (`NATIV64_VICTORY_DECOMMIT=0`: neither). A
//!   question the kernel cannot answer about memory registered here is answered "written"
//!   (`crate::armed`; `NATIV64_VICTORY_FAILED_ASK=refuse`: refused).
//! - Kernel writes (`nativ64::kernel_write`): `kernel_will_write` before,
//!   `title_memory_written(.., false)` after. Kernel reads (its read hook: `WriteFile`,
//!   `fwrite`) and the title's own `VirtualAlloc`/`VirtualProtect` (the protect hook, before the
//!   call) tell `kernel_will_read` / `title_memory_protecting`, and XMem's default blocks of their
//!   own (`private_block`) `title_memory_private`: what victory-gpu's lazy landing
//!   (`VICTORY_LAZY_LAND=1`) needs to bring back pages it made inaccessible before the kernel or
//!   the title's protection change meets them.
//! - With `NATIV64_VICTORY_ALIAS_SPLIT=1` (off by default) pool pages shown at two or more
//!   addresses are watched through a second userfaultfd ([`crate::split`]): its SIGBUS handler
//!   goes in front of the shim's ([`install`]); views of such pages, and storage writes into
//!   them, are marks there instead of touches; registrations and touches of the shim's watch
//!   leave its pages out; kernel writes open its pages first and hold them open until done.
//! - Keys ([`on_key`]): the keys of the title's window (nativ64-gpu's key observer) go to the
//!   shim's key table as virtual keys ([`virtual_key`]: F1 to F12, the arrows, Enter, Escape),
//!   and its focus to the shim's window in front, so that victory-gpu's F1 settings menu, F3
//!   stats panel and F9 capture see them through `GetAsyncKeyState`. While the menu is open
//!   (`victory_gpu::SETTINGS_MENU_OPEN`) nativ64's gamepad takes nothing from the keyboard and
//!   mouse (`gameinput::set_keyboard_taken`), as victory-hle's input gives the title no keyboard
//!   on Windows. (`--cfg victory_keys`, linux-native-opt.toml: the shim of that tree has the
//!   key table.)
//! - Faults: nativ64-run installs its own handlers first; [`install`] then registers a
//!   vectored handler that declines everything, which makes the shim install its SIGSEGV and
//!   SIGBUS handlers on top. A fault reaches victory-gpu's vectored handlers first (write
//!   guards, from title or host code); whatever they decline goes to the action that was in
//!   place before, nativ64's, which dispatches guest faults to the title's SEH and reports
//!   the rest. The `add_vectored_exception_handler` hook is left unset for that reason.

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use nativ64::windowing::RawSurface;
use nativ64_gpu::xmem::PageObserver;
use win32_linux::hooks::Hooks;
use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS;
use windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION;

pub static HOOKS: Hooks = Hooks {
    virtual_query: Some(virtual_query),
    virtual_protect: Some(virtual_protect),
    get_write_watch: Some(get_write_watch),
    reset_write_watch: Some(reset_write_watch),
    set_foreign_event: Some(set_foreign_event),
    add_vectored_exception_handler: None,
    title_window: Some(title_window),
    set_window_text: Some(set_window_text),
    presenting: Some(presenting),
};

/// DirectStorage's BCPack decoder (`nativ64_gpu::xcrdapi::set_bc_decoder`): the renderer
/// tree's `victory_formats::bcpack` with its built-in tables. Until 2026-11-29 nativ64 refused
/// every BCPack request, so the title's packed textures kept whatever their memory held: skin
/// and other textures drawn as blocks of every colour or not loaded.
/// `NATIV64_VICTORY_BCPACK=0`: not registered, as before.
fn unpack_bc(bc: u8, source: &[u8], out: &mut [u8]) -> bool {
    use victory_formats::bcpack::{decode, Tables};
    static TABLES: std::sync::OnceLock<Option<Tables>> = std::sync::OnceLock::new();
    let tables = TABLES.get_or_init(|| match Tables::builtin() {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!("nativ64-victory: no BCPack tables, packed textures are not loaded: {}", e.0);
            None
        }
    });
    match tables {
        Some(t) => decode(bc, source, out, t).is_ok(),
        None => false,
    }
}

/// Where the list of BCPack requests goes (`xcrdapi::set_bc_log`): the file
/// `NATIV64_VICTORY_BCPACK_LOG` names, else `bcpack-requests.tsv` beside the folder
/// `VICTORY_CAPTURE` names (a launcher run's folder). `NATIV64_VICTORY_BCPACK_LOG=0`: none.
fn bc_log_path() -> Option<std::path::PathBuf> {
    match std::env::var_os("NATIV64_VICTORY_BCPACK_LOG") {
        Some(v) if v == "0" => None,
        Some(v) if !v.is_empty() => Some(v.into()),
        _ => {
            let frames = std::path::PathBuf::from(std::env::var_os("VICTORY_CAPTURE")?);
            Some(frames.parent()?.join("bcpack-requests.tsv"))
        }
    }
}

/// Everything in the module text, once.
pub fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        logging();
        if !win32_linux::hooks::install(&HOOKS) {
            tracing::warn!("nativ64-victory: the shim had hooks already");
        }
        // The reference host's page observer, kernel write watch and lazy-copy landing
        // before a kernel read. The direct Vulkan host imports or stages title memory itself
        // and has no write watch, so it takes none of them.
        if crate::host_choice() == Ok("d3d12") {
            if !observe_title_memory() {
                tracing::warn!("nativ64-victory: xmem had a page observer already");
            }
            nativ64::kernel_write::set_hook(Some(kernel_write));
            nativ64::kernel_write::set_read_hook(Some(kernel_read));
        }
        // BCPack is unpacked by the storage layer into title memory, before either host sees it.
        if std::env::var_os("NATIV64_VICTORY_BCPACK").is_none_or(|v| v != "0") {
            nativ64_gpu::xcrdapi::set_bc_decoder(unpack_bc);
        }
        if let Some(path) = bc_log_path() {
            match nativ64_gpu::xcrdapi::set_bc_log(&path) {
                Ok(()) => tracing::info!("nativ64-victory: BCPack requests are listed in {}", path.display()),
                Err(e) => tracing::warn!("nativ64-victory: no list of BCPack requests in {}: {e}", path.display()),
            }
        }
        #[cfg(victory_keys)]
        if !nativ64_gpu::wsi::set_key_observer(on_key) {
            tracing::warn!("nativ64-victory: the window backend had a key observer already");
        }
        #[cfg(victory_nv)]
        if !nativ64::gameinput::set_keyboard_taken(settings_menu_open) {
            tracing::warn!("nativ64-victory: the gamepad had a keyboard taker already");
        }
        // SAFETY: registers a handler of the right type; the shim installs its signal
        // handlers now, over nativ64's, and chains to them.
        let h = unsafe {
            win32_linux::exception::AddVectoredExceptionHandler(
                0,
                Some(decline as win32_linux::exception::Handler),
            )
        };
        if h.is_null() {
            tracing::warn!("nativ64-victory: the shim's fault handlers are not in place");
        }
        // The split watch's SIGBUS handler in front of the shim's, and nativ64's map hook for its
        // kept checks (only with its switch).
        if crate::host_choice() == Ok("d3d12") {
            crate::split::arm();
            crate::split::hook_mappings();
        }
    });
}

/// The glue's write-watch line (the one [`stats`] logs): public for tests.
pub fn write_watch_line() -> String {
    crate::aliases::line()
}

/// The glue's lines of failed write-watch questions and of changes of mappings (logged with
/// [`write_watch_line`]): public for tests.
pub fn write_watch_failures_line() -> String {
    format!("{}; {}", crate::armed::line(), crate::aliases::changes_line())
}

fn logging() {
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::{filter::Targets, EnvFilter};
    let filter = std::env::var("VICTORY_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .unwrap_or_else(|_| "info".into());
    let lines = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_filter(EnvFilter::new(filter));
    // With the renderer's check: its stale blocks, each, whatever the filter says.
    let stale = crate::aliases::checking().then(|| {
        Stale.with_filter(Targets::new().with_target("victory_refresh_stale", tracing::Level::DEBUG))
    });
    let _ = tracing_subscriber::registry().with(lines).with(stale).try_init();
}

/// With `VICTORY_REFRESH_CHECK=1`: each block victory-gpu's check finds stale three refreshes
/// in a row (`victory_refresh_stale`, every one) is counted with what the glue knows of its
/// page ([`crate::aliases::stale_facts`]); a line for the first 64 and then at powers of two,
/// as the renderer's own warning.
struct Stale;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Stale {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Fields {
            address: u64,
            said: u64,
            kind: String,
        }
        impl tracing::field::Visit for Fields {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                match field.name() {
                    "address" => self.address = value,
                    "said" => self.said = value,
                    _ => {}
                }
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "kind" {
                    self.kind = value.to_owned();
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        let mut f = Fields::default();
        event.record(&mut f);
        if f.address == 0 {
            return;
        }
        let facts = crate::aliases::stale_facts(f.address as usize);
        if f.said <= 64 || f.said.is_power_of_two() {
            // Straight to stderr, as the fmt layer writes: no event from inside another's.
            eprintln!(
                "{}  WARN nativ64_victory::glue: nativ64-victory: stale block {:#x} (said {}, the renderer's kind {}): {facts}",
                utc_now(),
                f.address,
                f.said,
                f.kind
            );
        }
    }
}

/// With `VICTORY_REFRESH_CHECK=1`: what the glue knows of the 64 KiB page at `address`, the
/// line a stale block of the renderer's gets ([`Stale`]). Public for tests.
pub fn stale_facts(address: usize) -> String {
    crate::aliases::stale_facts(address)
}

/// The time now as the fmt layer writes it (`2026-11-28T08:57:38.778001Z`).
fn utc_now() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let (secs, micros) = (t.as_secs() as i64, t.subsec_micros());
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{micros:06}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

/// `EXCEPTION_CONTINUE_SEARCH` for everything: only there to put the shim's signal handlers in
/// place (see the module text).
unsafe extern "system" fn decline(_: *mut EXCEPTION_POINTERS) -> i32 {
    0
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

/// `GetWriteWatch` of a range in which a physical page is also mapped at another address is
/// answered for every view of its pages ([`crate::aliases`]); everything else is the kernel's
/// answer. The kernel marks the page table of the address written through only, so a write
/// through the other mapping (Bink's decoder writing the intro's planes through the title's
/// heap, read by the renderer at the textures' own address) was answered "nothing written".
/// With `NATIV64_VICTORY_ALIAS_WATCH=0` such a range is refused (`xmem::is_aliased`), as
/// nativ64-gpu's own watch does, and victory-gpu copies it whole at every refresh. With
/// `NATIV64_VICTORY_ALIAS_SPLIT=1` (off by default) such a range is answered from the marks of
/// a second, synchronous userfaultfd instead of by asking every view ([`crate::split`];
/// `NATIV64_VICTORY_ALIAS_SPLIT_CHECK=0` also skips its walk for unwatched memory). Tests:
/// `tests/writewatch.rs`, `tests/aliases.rs`, `tests/split.rs`.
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

/// The dxgi-wayland `HWND` made for each of nativ64's windows, by nativ64 `HWND` (made once,
/// kept: the swap chain holds it).
static WRAPPED: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

/// The `HWND` dxgi-wayland takes for the title's window: its content surface.
fn title_window() -> Option<usize> {
    let Some(hwnd) = nativ64::windowing::main_window() else {
        tracing::warn!("nativ64-victory: the title has no window yet");
        return None;
    };
    let mut wrapped = WRAPPED.lock().unwrap_or_else(|e| e.into_inner());
    let wrapped = wrapped.get_or_insert_with(HashMap::new);
    if let Some(&w) = wrapped.get(&hwnd) {
        return Some(w);
    }
    // Made after the first configure is acked (it waits), and the window mapped by nativ64.
    let Some(RawSurface::Wayland { display, surface }) =
        nativ64::windowing::window_content_surface(hwnd)
    else {
        tracing::warn!(
            hwnd,
            "nativ64-victory: the title's window has no content surface"
        );
        return None;
    };
    let (w, h) = nativ64::windowing::window_client_size(hwnd).unwrap_or((0, 0));
    let w = dxgi::dxgi_wayland_window_wrap(display, surface, w.max(0) as u32, h.max(0) as u32);
    if w.is_null() {
        return None;
    }
    tracing::info!(hwnd, "nativ64-victory: presenting to the title's window");
    wrapped.insert(hwnd, w as usize);
    Some(w as usize)
}

/// victory-gpu presents `width` x `height` to the window `wrapped` from now on.
fn presenting(wrapped: usize, width: u32, height: u32) {
    let hwnd = WRAPPED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.iter().find(|(_, &w)| w == wrapped).map(|(&h, _)| h));
    if let Some(hwnd) = hwnd {
        nativ64::windowing::set_window_content_size(hwnd, width, height);
    }
}

// ---- keys ----

/// The Windows virtual key of a Linux evdev key code, for the keys victory-gpu polls: F1 (the
/// settings menu), F3 (the stats panel), F9 (a capture), the arrows, Enter and Escape (the
/// menu), and the other function keys.
pub fn virtual_key(code: u32) -> Option<u8> {
    Some(match code {
        1 => 0x1B,                      // Escape
        28 | 96 => 0x0D,                // Enter, keypad Enter
        59..=68 => 0x70 + (code - 59) as u8, // F1 to F10
        87 => 0x7A,                     // F11
        88 => 0x7B,                     // F12
        103 => 0x26,                    // Up
        105 => 0x25,                    // Left
        106 => 0x27,                    // Right
        108 => 0x28,                    // Down
        _ => return None,
    })
}

/// nativ64-gpu's key observer: keys and focus of the title's window into the shim's key table.
/// A focus loss lets every key go (the shim's rule).
#[cfg(victory_keys)]
pub fn on_key(event: nativ64_gpu::wsi::KeyEvent) {
    use nativ64_gpu::wsi::KeyEvent;
    match event {
        KeyEvent::Focus(front) => {
            static ONCE: std::sync::Once = std::sync::Once::new();
            if front {
                ONCE.call_once(|| {
                    tracing::info!(
                        "nativ64-victory: the title's window has the keyboard: F1 settings menu, F3 stats panel, F9 capture"
                    );
                });
            }
            win32_linux::window::set_foreground(front);
        }
        KeyEvent::Key { code, down } => {
            if let Some(vk) = virtual_key(code) {
                win32_linux::window::set_key(vk, down);
            }
        }
    }
}

/// The settings menu has the keyboard (`gameinput::set_keyboard_taken`).
#[cfg(victory_nv)]
fn settings_menu_open() -> bool {
    victory_gpu::SETTINGS_MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed)
}

// ---- page observer ----

pub struct Observer;
pub static OBSERVER: Observer = Observer;

thread_local! {
    /// The `title_memory_remapping` guards of this thread's changes in progress.
    static CHANGING: RefCell<Vec<Box<dyn Any>>> = const { RefCell::new(Vec::new()) };
}

/// The pool memfd as a section handle of the shim (a duplicate, so that closing it leaves the
/// pool alone); announced to victory-gpu once.
fn section() -> Option<usize> {
    static SECTION: OnceLock<Option<usize>> = OnceLock::new();
    *SECTION.get_or_init(|| {
        let (fd, bytes) = nativ64_gpu::xmem::pool_file()?;
        // SAFETY: duplicates a descriptor that stays open.
        let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        if dup < 0 {
            return None;
        }
        let h = win32_linux::handles::insert_fd(
            dup,
            win32_linux::handles::Object::Mapping {
                size: bytes,
                reserve: false,
                committed: Vec::new(),
            },
        ) as usize;
        victory_gpu::title_memory_section(h, bytes, true);
        tracing::info!(
            section = format_args!("{h:#x}"),
            gib = bytes >> 30,
            "nativ64-victory: the physical page pool is one section"
        );
        Some(h)
    })
}

/// The page observer, and with [`report_write_combined`] the title's `VirtualFree` hook (see the
/// module text); false if xmem had an observer already. [`install`] calls it; tests too.
pub fn observe_title_memory() -> bool {
    let set = nativ64_gpu::xmem::set_observer(&OBSERVER);
    nativ64::api_ms_win_core_memory::set_free_hook(Some(title_virtual_free));
    nativ64::api_ms_win_core_memory::set_decommit_hook(Some(decommitted));
    nativ64::api_ms_win_core_memory::set_protect_hook(Some(title_protected));
    set
}

// ---- GPU page protections (VIctory-NVIDIA PR #1014) ----

/// The console's GPU page protections, in the bits above the host's of a protection
/// (`PAGE_GRAPHICS_*`). `PAGE_GRAPHICS_NOACCESS` (0x800) is left out: titles pass it with
/// `PAGE_NOACCESS` on empty placeholder reservations before replacing their parts.
const PAGE_GRAPHICS_READONLY: u32 = 0x0000_1000;
const PAGE_GRAPHICS_READWRITE: u32 = 0x0000_2000;
const PAGE_GRAPHICS_EXECUTE: u32 = 0x0000_4000;
const PAGE_GRAPHICS_EXECUTE_READ: u32 = 0x0000_8000;
const PAGE_GRAPHICS_EXECUTE_READWRITE: u32 = 0x0001_0000;
const PAGE_GRAPHICS_RO_MASK: u32 = PAGE_GRAPHICS_READONLY | PAGE_GRAPHICS_EXECUTE | PAGE_GRAPHICS_EXECUTE_READ;
const PAGE_GRAPHICS_RW_MASK: u32 = PAGE_GRAPHICS_READWRITE | PAGE_GRAPHICS_EXECUTE_READWRITE;

/// `[at, at + size)` grown to the whole 4 KiB pages a protection change applies to.
pub fn page_aligned_range(at: usize, size: usize) -> Option<(usize, usize)> {
    const PAGE: usize = 4096;
    if at == 0 || size == 0 {
        return None;
    }
    let start = at & !(PAGE - 1);
    let end = at.checked_add(size)?.checked_next_multiple_of(PAGE)?;
    Some((start, end - start))
}

/// Whether a protection asked for makes memory GPU-read-only: a read-only GPU bit and no
/// writable one.
pub fn gpu_readonly(protect: u32) -> bool {
    protect & PAGE_GRAPHICS_RO_MASK != 0 && protect & PAGE_GRAPHICS_RW_MASK == 0
}

/// `[at, at + size)` was given the protection `asked` (XMem's allocations and commits, the
/// title's `VirtualAlloc` and `VirtualProtect`): victory-gpu is told it GPU-read-only, or not
/// any more (`title_memory_gpu_readonly` / `title_memory_gpu_writable`). Anything but a
/// read-only GPU protection counts as writable, also a protection with no GPU bits at all:
/// a range told writable that the console keeps read-only only costs what the renderer did
/// before; the other way round its writes would be left out.
fn note_gpu_protection(at: usize, size: usize, asked: u32) {
    let Some((at, size)) = page_aligned_range(at, size) else {
        return;
    };
    victory_gpu::title_memory_gpu_writable(at, size);
    if gpu_readonly(asked) {
        victory_gpu::title_memory_gpu_readonly(at, size);
    }
}

/// nativ64's protect hook, for the title's own `VirtualAlloc` and `VirtualProtect`: before the
/// call, pages victory-gpu made inaccessible there (a lazy copy's, `VICTORY_LAZY_LAND=1`) are
/// put right first (`title_memory_protecting`); after it, [`note_gpu_protection`] (the calls
/// refuse the GPU bits today, so that only takes ranges out).
fn title_protected(at: usize, size: usize, protect: u32, done: bool) {
    if !done {
        if at != 0 {
            victory_gpu::title_memory_protecting(at, size);
        }
        return;
    }
    note_gpu_protection(at, size, protect);
}

/// Title memory `[at, at + size)` goes (a release, a decommit, a placeholder split or join):
/// none of it is GPU-read-only from now on. A new allocation or commit there says again.
fn gpu_protection_gone(at: usize, size: usize) {
    if let Some((at, size)) = page_aligned_range(at, size) {
        victory_gpu::title_memory_gpu_writable(at, size);
    }
}

/// Whether XMem memory the title asks for write-combined (protection bit 0x400; the title's
/// GPU memory is 0x2404) is told to victory-gpu (`title_memory_write_combined`, at the
/// allocation), and the title's `VirtualFree` and `VirtualFreeEx` calls too
/// (`title_memory_freed`, which forgets such memory, and what victory-gpu's guards noted, at a
/// release or decommit), as victory-hle does on Windows. Its switches `VICTORY_WC_NO_BACK` and
/// `VICTORY_WC_BAR` act only on memory told so. On unless `NATIV64_VICTORY_WC=0`, which tells
/// neither. Read once.
#[cfg(victory_nv)]
fn report_write_combined() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_WC").is_none_or(|v| v != "0"))
}

/// The title's `VirtualFree` (before it): a release of a whole allocation is no longer watched
/// by the glue (`crate::armed`); with [`report_write_combined`], as victory-hle's, except for the
/// calls that split or join placeholders, which change nothing they show.
fn title_virtual_free(at: usize, size: usize, kind: u32) {
    const MEM_RELEASE: u32 = 0x8000;
    // Whatever the call does to the range, nothing of it stays GPU-read-only (a release with no
    // size: the whole allocation). Before the call, whether it then succeeds or not.
    let whole = if size == 0 { nativ64::api_ms_win_core_memory::allocation_size(at) } else { Some(size) };
    if let Some(len) = whole {
        gpu_protection_gone(at, len);
    }
    if kind == MEM_RELEASE && size == 0 && decommit_on() {
        if let Some(len) = nativ64::api_ms_win_core_memory::allocation_size(at) {
            crate::armed::disarm(at, len);
            crate::aliases::forget_fresh(at, len);
            // Views of physical pages released with it (XMem is not told of the title's own
            // release): what was written through them goes to their pages' other views, and
            // they are views no longer (a question about another view would ask the released
            // address's page table, and fail, for good).
            if crate::aliases::has_views(at, len) {
                crate::aliases::changing(&[(at, len)]);
                crate::aliases::changed(at, len, crate::aliases::FREED);
            }
        }
    }
    #[cfg(victory_nv)]
    {
        const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;
        const MEM_PRESERVE_PLACEHOLDER: u32 = 0x2;
        if report_write_combined() && kind & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) == 0 {
            victory_gpu::title_memory_freed(at, size);
        }
    }
}

/// Whether a decommit of watched memory is told ([`decommitted`]), and the title's release of a
/// whole allocation ([`title_virtual_free`]): on unless `NATIV64_VICTORY_DECOMMIT=0`, which
/// leaves both as before (a decommitted range drops out of the watch, and the zeros a later
/// commit shows are told to nobody; a released view stays one in the books). Read once.
pub(crate) fn decommit_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_DECOMMIT").is_none_or(|v| v != "0"))
}

thread_local! {
    /// Decommits made inside this thread's change of mappings (XMem's unmapping of physical
    /// pages decommits), for its `remapped`.
    static DECOMMITS: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

/// nativ64's decommit hook: `[at, at + len)` was decommitted (the title's `VirtualFree`, or XMem
/// unmapping physical pages), and holds a fresh mapping of inaccessible pages that the watch's
/// registration does not cover: a later write there would be told to nobody, and a question
/// about the range is refused. For memory the glue watches, the range is registered again now,
/// and kept as written for the first question once committed again (its zeros are new bytes
/// to a host copy: `crate::aliases::fresh`). Views of physical pages there are gone, and what
/// was written through them goes to their pages' other views (`crate::aliases::changed`).
/// Inside a change of mappings its `remapped` does both after it forgets the range's views.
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
        // (The split watch, or NATIV64_VICTORY_ALIAS_WATCH=0: nothing keeps them, and the
        // pages cannot be touched before they are committed.)
        TOUCHED[ZEROS_UNKEPT].fetch_add((len / 4096) as u64, std::sync::atomic::Ordering::Relaxed);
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
        // (Failed or not: a kept check of the range is asked again.)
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
/// `NATIV64_VICTORY_KEEP_MARKS=0` registers again, as before. Read once.
fn keep_marks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_KEEP_MARKS").is_none_or(|v| v != "0"))
}

/// Since the start ([`stats`]): 4 KiB pages touched after a view, after a storage write; pages
/// left alone (not committed writable, or not in the allocation table); pages whose touch
/// failed; commits whose write marks were kept; pages left showing zeros kept as written
/// (`crate::aliases::zeroed`; touched, and counted after views, where not kept).
static TOUCHED: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];
const AFTER_VIEW: usize = 0;
const AFTER_WRITE: usize = 1;
const NOT_WRITABLE: usize = 2;
const TOUCH_FAILED: usize = 3;
const MARKS_KEPT: usize = 4;
const ZEROS_KEPT: usize = 5;
/// Decommitted pages whose zeros nothing keeps ([`after_decommit`]).
const ZEROS_UNKEPT: usize = 6;
/// Pages that could not be touched, kept as written instead ([`touch_run`]).
const KEPT_UNTOUCHED: usize = 7;

/// Whether a page [`touch`] cannot touch is kept as written by `crate::aliases` (on unless
/// `NATIV64_VICTORY_TOUCH_KEEP=0`). Read once.
fn touch_keep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_TOUCH_KEEP").is_none_or(|v| v != "0"))
}

/// The pages of `[at, at + len)` count as written for the kernel's write watch from now on,
/// bytes unchanged, where they are committed and writable (the rest is left alone and
/// counted under [`NOT_WRITABLE`]). For changes no page table of the address sees: a fresh
/// view of other physical pages (registered by `watch` with every page unwritten) and
/// storage writes through the pool file. On Windows victory-gpu guards such memory instead;
/// here the guards are not used and its buffer copies go by the watch alone.
///
/// The touch is `MADV_POPULATE_WRITE`, a write fault per page taken by the kernel: it
/// changes no byte (no race with the title's own writes) and fails, instead of faulting,
/// where a page has gone or is not writable. (`AtomicU64::fetch_or(0)` is no write: LLVM
/// makes it a load. Test: `tests/pool_watch.rs`.)
///
/// With the split watch (`NATIV64_VICTORY_ALIAS_SPLIT=1`) its pages are marked written there
/// instead (`MADV_POPULATE_WRITE` is a kernel write: it fails on them), and the rest touched.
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
    use std::sync::atomic::Ordering::Relaxed;
    const PAGE: usize = 4096;
    while p < end {
        let Some(i) = nativ64::api_ms_win_core_memory::query_table_until(p, end) else {
            TOUCHED[NOT_WRITABLE].fetch_add(((end - p) / PAGE) as u64, Relaxed);
            break;
        };
        let run = (i.base + i.size).min(end) - p;
        let pages = (run / PAGE) as u64;
        let writable = i.state == 0x1000 && matches!(i.protect & !0x700, 0x04 | 0x08 | 0x40 | 0x80);
        // SAFETY (madvise): a range of the allocation table; no byte is written.
        // A page that cannot be touched (a read-only view, a touch the kernel refuses) is kept
        // as written by `crate::aliases` instead, where it can be read (with its watch on and
        // the split watch off; `NATIV64_VICTORY_TOUCH_KEEP=0`: left as before, unreported).
        let readable = i.state == 0x1000 && !matches!(i.protect & 0xff, 0 | 0x01 | 0x10);
        let keep = || readable && touch_keep() && crate::aliases::keep_written(p, run);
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
        return crate::split::async_runs(at, end).into_iter().all(|(a, e)| {
            win32_linux::writewatch::scan(a, e, false, usize::MAX, &mut Vec::new()).is_some()
        });
    }
    win32_linux::writewatch::scan(at, end, false, usize::MAX, &mut Vec::new()).is_some()
}

/// A line of [`TOUCHED`] and of XMem's commits of committed memory, at the 1024th, 2048th, ..
/// event (touch or commit) and at most once a minute otherwise.
fn stats() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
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
    let t = |i: usize| TOUCHED[i].load(Relaxed);
    tracing::info!(
        "nativ64-victory: write-watch touches since the start: {} pages after views, {} after \
         page writes, {} pages of zeros kept as written, {} left alone (not committed writable), \
         {} failed; {} commits kept their write marks, {} bytes committed again; {n} events \
         (NATIV64_VICTORY_TOUCH_VIEWS={}, NATIV64_VICTORY_KEEP_MARKS={})",
        t(AFTER_VIEW),
        t(AFTER_WRITE),
        t(ZEROS_KEPT),
        t(NOT_WRITABLE),
        t(TOUCH_FAILED),
        t(MARKS_KEPT),
        nativ64_gpu::xmem::recommitted_bytes(),
        u8::from(touch_views()),
        u8::from(keep_marks()),
    );
    tracing::info!("nativ64-victory: {}", crate::aliases::line());
    tracing::info!("nativ64-victory: {}", crate::armed::line());
    tracing::info!(
        "nativ64-victory: {}; {} decommitted pages of 4 KiB whose zeros nothing keeps; {} pages that could not \
         be touched kept as written (NATIV64_VICTORY_TOUCH_KEEP={})",
        crate::aliases::changes_line(),
        t(ZEROS_UNKEPT),
        t(KEPT_UNTOUCHED),
        u8::from(touch_keep())
    );
    let [unpacked, bytes, refused, failed] = nativ64_gpu::xcrdapi::bc_counts();
    tracing::info!(
        "nativ64-victory: DirectStorage BCPack requests since the start: {unpacked} unpacked ({} MB), {refused} refused for want of a decoder, {failed} failed as invalid data (NATIV64_VICTORY_BCPACK=0: all refused)",
        bytes >> 20
    );
    let t = nativ64_gpu::xcrdapi::storage_times();
    let ms = |us: u64, n: u64| us as f64 / 1000.0 / n.max(1) as f64;
    tracing::info!(
        "nativ64-victory: DirectStorage batches, from their Submit to their last command: {} since the last line, \
         {:.1} ms each, the longest {:.0} ms; {} since the start, {:.1} ms each, the longest {:.0} ms; BCPack: \
         {:.1} s of reading and unpacking over all threads, {} requests unpacked ahead of their turn in {} groups \
         on {} threads, which their queues waited {:.1} s for (NATIV64_STORAGE_UNPACK_THREADS=1: none ahead)",
        t.lately[0],
        ms(t.lately[1], t.lately[0]),
        ms(t.lately[2], 1),
        t.batches[0],
        ms(t.batches[1], t.batches[0]),
        ms(t.batches[2], 1),
        t.unpack_us as f64 / 1e6,
        t.ahead[0],
        t.ahead[1],
        t.threads,
        t.ahead_wait_us as f64 / 1e6,
    );
    let p = nativ64_gpu::xcrdapi::page_list_counts();
    tracing::info!(
        "nativ64-victory: DirectStorage page lists since the start: {} requests; lists that differ: {} \
         enqueue→submit, {} submit→read, {} enqueue→read; {} on the enqueuing thread's stack; {} without a \
         Submit copy (NATIV64_STORAGE_PAGES={}: each read writes {})",
        p.requests,
        p.enqueue_submit,
        p.submit_read,
        p.enqueue_read,
        p.on_stack,
        p.no_submit,
        p.mode.name(),
        match p.mode {
            nativ64_gpu::xcrdapi::PageMode::Read => "the pages its list names when it runs",
            nativ64_gpu::xcrdapi::PageMode::Submit => "the pages named at Submit",
            nativ64_gpu::xcrdapi::PageMode::Enqueue => "the pages named at the enqueue",
        }
    );
}

impl PageObserver for Observer {
    fn remapping(&self, ranges: &[(usize, usize)]) {
        let guard = victory_gpu::title_memory_remapping();
        CHANGING.with(|c| c.borrow_mut().push(Box::new(guard)));
        for &(at, len) in ranges {
            victory_gpu::title_memory_freeing(at, len);
            // The VIctory-NVIDIA base (`--cfg victory_nv`, linux-native-nv.toml): its guards
            // there are forgotten too, as its own runtime does before an unmapping.
            #[cfg(victory_nv)]
            victory_gpu::title_memory_unmapping(at, len);
        }
        // What was written through these views is kept for their pages' other views.
        crate::aliases::changing(ranges);
    }

    fn remapped(&self, ranges: &[(usize, usize)]) {
        for &(at, len) in ranges {
            crate::aliases::changed(at, len, crate::aliases::REMAPPED);
            victory_gpu::title_memory_remapped(at, len);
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
        if let Some(s) = section() {
            victory_gpu::title_memory_view(at, len, s, offset);
        }
        // `remapped` registered the fresh mapping with every page unwritten: what it shows
        // now is written as far as a host copy of the address goes. (Inside the title's map
        // call, without the pool lock, before the call returns.)
        if touch_views() {
            touch(at, len, AFTER_VIEW);
        }
    }

    fn zeroed(&self, at: usize, len: usize) {
        // An unmapped tile or a freed page's view: the zeros are new bytes to a host copy of
        // the address, and `remapped` registered the fresh mapping with every page unwritten
        // (victory-gpu's `title_memory_remapped` marks no copy). Kept as written for the next
        // question (`crate::aliases::zeroed`), else touched as a new view is.
        if !touch_views() {
            return;
        }
        if crate::aliases::zeroed(at, len) {
            TOUCHED[ZEROS_KEPT].fetch_add((len / 4096) as u64, std::sync::atomic::Ordering::Relaxed);
            stats();
        } else {
            touch(at, len, AFTER_VIEW);
        }
    }

    fn written(&self, at: usize, len: usize) {
        crate::aliases::stored(at, len);
        victory_gpu::title_memory_written(at, len, true);
        // The bytes went in through the file: no page table of this view saw them.
        if touch_views() {
            touch(at, len, AFTER_WRITE);
        }
    }

    fn allocated(&self, at: usize, len: usize, committed: bool, protect: u32) {
        crate::aliases::observing();
        note_gpu_protection(at, len, protect);
        // Write-combined: memory the title's CPU writes and does not read.
        #[cfg(victory_nv)]
        if protect & 0x400 != 0 && report_write_combined() {
            victory_gpu::title_memory_write_combined(at, len);
        }
        #[cfg(not(victory_nv))]
        let _ = protect;
        if committed {
            #[cfg(not(victory_nv))]
            victory_gpu::title_memory_committed(at, len);
            // (The VIctory-NVIDIA base's name for it: holes noted there are asked again.)
            #[cfg(victory_nv)]
            victory_gpu::title_memory_allocated(at, len);
        }
        let len = len.next_multiple_of(4096);
        // A commit inside a watched reservation keeps its registration (commits are
        // `mprotect`): registering again would write-protect pages written before it.
        if committed && len != 0 && keep_marks() && watched(at, len) {
            TOUCHED[MARKS_KEPT].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            stats();
            return;
        }
        watch(at, len);
    }

    fn private_block(&self, at: usize, len: usize) {
        // Copies of it may hold what shaders wrote ahead of it (`VICTORY_LAZY_LAND=1`); forgotten
        // at its `freeing` (`title_memory_freed`).
        victory_gpu::title_memory_private(at, len);
    }

    fn freeing(&self, at: usize, len: usize) {
        gpu_protection_gone(at, len);
        victory_gpu::title_memory_freeing(at, len);
        // The VIctory-NVIDIA base: what its guards noted of the blocks goes too.
        #[cfg(victory_nv)]
        victory_gpu::title_memory_freed(at, len);
        crate::aliases::changing(&[(at, len)]);
        crate::aliases::changed(at, len, crate::aliases::FREED);
        win32_linux::writewatch::unregister(at, len);
        crate::armed::disarm(at, len);
        crate::split::registration_changed(at, len);
    }
}

// ---- kernel reads ----

/// nativ64's read hook: the kernel reads `[at, at + len)` of title memory next (the title's
/// `WriteFile`, `fwrite`). Pages victory-gpu made inaccessible there come back first
/// (`kernel_will_read`): the kernel's read would fail with `EFAULT` where the title's own faults
/// into victory-gpu's handler.
fn kernel_read(at: usize, len: usize) {
    victory_gpu::kernel_will_read(at, len);
}

// ---- kernel writes ----

// With the split watch, its pages of the range are opened (and held open) before the write
// and marked written after it, before the renderer hears of it (`crate::split`).

#[cfg(not(victory_nv))]
fn kernel_write(at: usize, len: usize, done: bool) {
    if done {
        crate::split::kernel_wrote(at, len);
        victory_gpu::title_memory_written(at, len, false);
    } else {
        crate::split::kernel_will_write(at, len);
        victory_gpu::kernel_will_write(at, len);
    }
}

#[cfg(victory_nv)]
thread_local! {
    /// The VIctory-NVIDIA base: this thread's kernel writes under way, each holding off the
    /// refreshes that would guard its blocks again (`victory_gpu::kernel_writing`).
    static KERNEL_WRITES: RefCell<Vec<Box<dyn Any>>> = const { RefCell::new(Vec::new()) };
}

/// The VIctory-NVIDIA base: before the write, its guarded blocks are opened and stay open
/// until it is done (as that base's own runtime does around a file read).
#[cfg(victory_nv)]
fn kernel_write(at: usize, len: usize, done: bool) {
    if done {
        crate::split::kernel_wrote(at, len);
        victory_gpu::title_memory_written(at, len, false);
        KERNEL_WRITES.with(|w| drop(w.borrow_mut().pop()));
    } else {
        crate::split::kernel_will_write(at, len);
        let guard = victory_gpu::kernel_writing(at, len);
        KERNEL_WRITES.with(|w| w.borrow_mut().push(Box::new(guard)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evdev_codes_map_to_the_keys_the_renderer_polls() {
        let cases = [
            (59, 0x70), // F1: the settings menu
            (61, 0x72), // F3: the stats panel
            (67, 0x78), // F9: a capture
            (68, 0x79),
            (87, 0x7A),
            (88, 0x7B),
            (103, 0x26),
            (108, 0x28),
            (105, 0x25),
            (106, 0x27),
            (28, 0x0D),
            (96, 0x0D),
            (1, 0x1B),
        ];
        for (code, vk) in cases {
            assert_eq!(virtual_key(code), Some(vk), "evdev {code}");
        }
        // Letters, the space bar, Backspace, modifiers: not the renderer's.
        for code in [0, 14, 15, 17, 30, 42, 57, 69, 86, 89, 104, 107, 999] {
            assert_eq!(virtual_key(code), None, "evdev {code}");
        }
    }

    /// What victory-gpu's polls see (`host/menu.rs`: the window in front is this process's,
    /// then `GetAsyncKeyState`) after the backend's key events, and after a focus loss.
    #[cfg(victory_keys)]
    #[test]
    fn the_windows_keys_reach_the_renderers_polls_until_it_loses_the_keyboard() {
        use nativ64_gpu::wsi::KeyEvent;
        use win32_linux::window::{GetAsyncKeyState, GetForegroundWindow, GetWindowThreadProcessId};
        let ours = || {
            let mut process = 0;
            // SAFETY: room for the answer.
            unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
            process == std::process::id()
        };
        // The window gets the keyboard with Up already held, then F1 goes down and up.
        on_key(KeyEvent::Focus(true));
        on_key(KeyEvent::Key { code: 103, down: true });
        on_key(KeyEvent::Key { code: 59, down: true });
        assert!(ours());
        assert!(GetAsyncKeyState(0x70) < 0 && GetAsyncKeyState(0x26) < 0);
        on_key(KeyEvent::Key { code: 59, down: false });
        assert_eq!(GetAsyncKeyState(0x70), 0);
        // A key the renderer does not poll is not in the table.
        on_key(KeyEvent::Key { code: 30, down: true });
        assert_eq!(GetAsyncKeyState(i32::from(b'A')), 0);
        // F3 tapped between two polls, then the focus lost: nothing is held or pending.
        on_key(KeyEvent::Key { code: 61, down: true });
        on_key(KeyEvent::Key { code: 61, down: false });
        on_key(KeyEvent::Focus(false));
        assert!(!ours());
        assert_eq!((GetAsyncKeyState(0x26), GetAsyncKeyState(0x72)), (0, 0));
    }
}
