//! A Linux `HWND` points to a tagged descriptor, never directly to an XID or surface.
//!
//! `CreateSwapChainForHwnd` (and `CreateSwapChain`'s `OutputWindow`) take
//! `HWND(ptr as *mut c_void)` where `ptr` points at a [`DxgiXcbWindow`] or a [`DxgiWaylandWindow`].
//! There are two ways to get a Wayland window:
//!
//! * A host that owns its Wayland window fills the struct itself (`magic`, `size`, the two
//!   pointers, the client size; `kind` 0) or calls [`dxgi_wayland_window_wrap`]. The surface
//!   must already have a role (an `xdg_toplevel`, a subsurface...) with its first configure
//!   acked, and the struct and the surface must outlive every swap chain made on them. The
//!   host keeps `width`/`height` current if it wants `0` sizes in `CreateSwapChainForHwnd` /
//!   `ResizeBuffers` to mean "the window's size", as on Windows; it dispatches its own
//!   events. On Wayland the window takes the size of the swap chain's buffers, so a resize
//!   is the host calling `ResizeBuffers`.
//! * [`dxgi_wayland_create_window`] makes an `xdg_toplevel` of our own on a connection of
//!   its own, with a thread that answers the compositor (pings, configures). Its size
//!   proposals and close requests are read with [`dxgi_wayland_window_poll`]. The window
//!   shows once the swap chain presents its first frame.
//!
//! The Wayland struct is `repr(C)`; C hosts see it as
//! `struct { uint32_t magic, size; void *display, *surface; uint32_t width, height, flags, kind; }`.

use core::ffi::{c_char, c_void};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

/// `"DXWL"` little-endian.
pub const DXGI_WAYLAND_WINDOW_MAGIC: u32 = u32::from_le_bytes(*b"DXWL");
/// `flags`: the compositor asked to close the window.
pub const DXGI_WAYLAND_CLOSE: u32 = 1;
/// `flags`: the compositor proposed a new size, now in `width`/`height` (cleared by poll).
pub const DXGI_WAYLAND_RESIZED: u32 = 2;

const KIND_EXTERNAL: u32 = 0;
const KIND_WRAPPED: u32 = 1;
const KIND_OWNED: u32 = 2;

/// The Linux `HWND`: see the module text.
#[repr(C)]
pub struct DxgiWaylandWindow {
    /// [`DXGI_WAYLAND_WINDOW_MAGIC`].
    pub magic: u32,
    /// `size_of::<DxgiWaylandWindow>()` (40), for later growth.
    pub size: u32,
    /// `struct wl_display *`.
    pub display: *mut c_void,
    /// `struct wl_surface *`.
    pub surface: *mut c_void,
    /// The client size in surface pixels; 0 when unknown.
    pub width: AtomicU32,
    pub height: AtomicU32,
    /// [`DXGI_WAYLAND_CLOSE`], [`DXGI_WAYLAND_RESIZED`].
    pub flags: AtomicU32,
    /// 0 when the host filled the struct; the library's own otherwise.
    pub kind: u32,
}

const _: () = assert!(size_of::<DxgiWaylandWindow>() == 40);

impl DxgiWaylandWindow {
    /// A descriptor for a host's own surface (`kind` 0); see the module text.
    pub fn external(display: *mut c_void, surface: *mut c_void, width: u32, height: u32) -> Self {
        DxgiWaylandWindow {
            magic: DXGI_WAYLAND_WINDOW_MAGIC,
            size: size_of::<DxgiWaylandWindow>() as u32,
            display,
            surface,
            width: AtomicU32::new(width),
            height: AtomicU32::new(height),
            flags: AtomicU32::new(0),
            kind: KIND_EXTERNAL,
        }
    }

    /// The descriptor behind an `HWND`, if it is one.
    ///
    /// # Safety
    /// A non-null, descriptor-aligned pointer must have a readable header. Only
    /// DXWL with sufficient declared size promises a live, initialized Wayland
    /// descriptor valid for the returned lifetime; other tags need no payload.
    pub unsafe fn from_hwnd<'a>(hwnd: *mut c_void) -> Option<&'a DxgiWaylandWindow> {
        let header = unsafe { Header::from_hwnd(hwnd)? };
        if header.magic != DXGI_WAYLAND_WINDOW_MAGIC {
            return None;
        }
        unsafe { Self::from_tagged_hwnd(hwnd, header.size) }
    }

    // The caller has checked alignment and the DXWL tag.
    unsafe fn from_tagged_hwnd<'a>(hwnd: *mut c_void, size: u32) -> Option<&'a Self> {
        if (size as usize) < size_of::<Self>() {
            return None;
        }
        let w = unsafe { &*hwnd.cast::<Self>() };
        (!w.display.is_null() && !w.surface.is_null()).then_some(w)
    }

    pub fn client_size(&self) -> (u32, u32) {
        (self.width.load(Ordering::Acquire), self.height.load(Ordering::Acquire))
    }
}

/// `"DXCB"` little-endian. The first two words follow the DXWL header convention.
pub const DXGI_XCB_WINDOW_MAGIC: u32 = u32::from_le_bytes(*b"DXCB");

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    magic: u32,
    size: u32,
}

// Both tags require the same descriptor alignment, stricter than Header's.
const _: () = assert!(align_of::<DxgiWaylandWindow>() == align_of::<DxgiXcbWindow>());

impl Header {
    unsafe fn from_hwnd<'a>(hwnd: *mut c_void) -> Option<&'a Self> {
        if hwnd.is_null() || !hwnd.cast::<DxgiWaylandWindow>().is_aligned() {
            return None;
        }
        Some(unsafe { &*hwnd.cast::<Self>() })
    }
}

/// Descriptor for a borrowed libxcb connection and drawable. Pass the address of
/// the boxed descriptor as the HWND. Keep it, the connection and the window alive
/// until all swap chains are released; then drop the box (no X resources are freed).
#[repr(C)]
pub struct DxgiXcbWindow {
    header: Header,
    pub(crate) connection: *mut c_void,
    pub(crate) window: u32,
    /// Update these when the drawable changes; explicit DXGI sizes take precedence.
    pub width: AtomicU32,
    pub height: AtomicU32,
}

impl DxgiXcbWindow {
    pub fn external(connection: *mut c_void, window: u32, width: u32, height: u32) -> Option<Box<Self>> {
        if connection.is_null() || window == 0 {
            return None;
        }
        Some(Box::new(Self {
            header: Header { magic: DXGI_XCB_WINDOW_MAGIC, size: size_of::<Self>() as u32 },
            connection,
            window,
            width: AtomicU32::new(width),
            height: AtomicU32::new(height),
        }))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Window<'a> {
    Wayland(&'a DxgiWaylandWindow),
    Xcb(&'a DxgiXcbWindow),
}

impl<'a> Window<'a> {
    /// # Safety
    /// Not an address probe. A non-null, descriptor-aligned HWND points to at
    /// least eight readable bytes. A recognized tag with sufficient declared size
    /// promises the entire initialized descriptor is readable and remains valid for `'a`.
    pub(crate) unsafe fn from_hwnd(hwnd: *mut c_void) -> Option<Self> {
        let header = unsafe { Header::from_hwnd(hwnd)? };
        match header.magic {
            DXGI_WAYLAND_WINDOW_MAGIC => {
                unsafe { DxgiWaylandWindow::from_tagged_hwnd(hwnd, header.size) }.map(Self::Wayland)
            }
            DXGI_XCB_WINDOW_MAGIC if header.size as usize >= size_of::<DxgiXcbWindow>() => {
                let w = unsafe { &*hwnd.cast::<DxgiXcbWindow>() };
                (!w.connection.is_null() && w.window != 0).then_some(Self::Xcb(w))
            }
            _ => None,
        }
    }

    pub(crate) fn size_fields(self) -> (&'a AtomicU32, &'a AtomicU32) {
        match self {
            Self::Wayland(w) => (&w.width, &w.height),
            Self::Xcb(w) => (&w.width, &w.height),
        }
    }
}

// ---- a window of our own ----

struct Shared {
    stop: AtomicBool,
    /// Set by the first `xdg_surface.configure`.
    configured: AtomicBool,
}

struct State {
    shared: Arc<Shared>,
    /// Points at the descriptor (which outlives the thread).
    window: *const DxgiWaylandWindow,
    /// Size of the last toplevel configure, applied at the surface configure.
    pending: Option<(i32, i32)>,
}

unsafe impl Send for State {}

impl State {
    fn window(&self) -> &DxgiWaylandWindow {
        unsafe { &*self.window }
    }
}

/// The library's own window; `window` comes first so its address is the `HWND`.
#[repr(C)]
struct Owned {
    window: DxgiWaylandWindow,
    conn: Connection,
    surface: wl_surface::WlSurface,
    xdg: XdgSurface,
    top: XdgToplevel,
    deco: Option<ZxdgToplevelDecorationV1>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

fn flush(conn: &Connection) -> Result<(), String> {
    match conn.flush() {
        Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(e.to_string()),
        Ok(()) => Ok(()),
    }
}

/// Reads and dispatches what arrives within `timeout_ms`.
fn pump(conn: &Connection, queue: &mut EventQueue<State>, state: &mut State, timeout_ms: i32) -> Result<(), String> {
    queue.dispatch_pending(state).map_err(|e| e.to_string())?;
    flush(conn)?;
    if let Some(guard) = queue.prepare_read() {
        let mut p = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut p, 1, timeout_ms) } > 0 {
            match guard.read() {
                Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.to_string()),
                Ok(_) => {}
            }
        } else {
            drop(guard);
        }
    }
    queue.dispatch_pending(state).map(|_| ()).map_err(|e| e.to_string())
}

fn create(width: u32, height: u32, title: &str) -> Result<Box<Owned>, String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("WAYLAND_SOCKET").is_none() {
        return Err("WAYLAND_DISPLAY is not set".into());
    }
    let conn = std::panic::catch_unwind(Connection::connect_to_env)
        .map_err(|_| "libwayland-client could not be loaded".to_string())?
        .map_err(|e| e.to_string())?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor =
        globals.bind(&qh, 1..=6, ()).map_err(|e| format!("wl_compositor: {e}"))?;
    let base: XdgWmBase = globals.bind(&qh, 1..=6, ()).map_err(|e| format!("xdg_wm_base: {e}"))?;
    let deco_mgr: Option<ZxdgDecorationManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
    let shared = Arc::new(Shared { stop: AtomicBool::new(false), configured: AtomicBool::new(false) });
    let surface = compositor.create_surface(&qh, ());
    let xdg = base.get_xdg_surface(&surface, &qh, ());
    let top = xdg.get_toplevel(&qh, ());
    top.set_title(title.to_string());
    top.set_app_id("dxgi-wayland".into());
    let deco = deco_mgr.as_ref().map(|m| {
        let d = m.get_toplevel_decoration(&top, &qh, ());
        d.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        d
    });
    surface.commit();
    let display = conn.backend().display_ptr().cast::<c_void>();
    let raw_surface = surface.id().as_ptr().cast::<c_void>();
    let mut owned = Box::new(Owned {
        window: DxgiWaylandWindow {
            magic: DXGI_WAYLAND_WINDOW_MAGIC,
            size: size_of::<DxgiWaylandWindow>() as u32,
            display,
            surface: raw_surface,
            width: AtomicU32::new(width),
            height: AtomicU32::new(height),
            flags: AtomicU32::new(0),
            kind: KIND_OWNED,
        },
        conn: conn.clone(),
        surface,
        xdg,
        top,
        deco,
        shared: shared.clone(),
        thread: None,
    });
    let mut state = State { shared: shared.clone(), window: &owned.window, pending: None };
    // The first configure must be acked before a buffer is attached.
    let start = Instant::now();
    while !shared.configured.load(Ordering::Acquire) {
        if start.elapsed() > Duration::from_secs(3) {
            return Err("the compositor sent no configure".into());
        }
        pump(&conn, &mut queue, &mut state, 50)?;
    }
    // The first configure's size, if any, was a proposal; we keep the asked size.
    owned.window.width.store(width, Ordering::Release);
    owned.window.height.store(height, Ordering::Release);
    owned.window.flags.fetch_and(!DXGI_WAYLAND_RESIZED, Ordering::AcqRel);
    let thread = std::thread::Builder::new().name("dxgi-wayland-window".into()).spawn(move || {
        // `base`, `compositor` and the queue live here.
        let _keep = (base, compositor, deco_mgr);
        while !state.shared.stop.load(Ordering::Relaxed) {
            if let Err(e) = pump(&conn, &mut queue, &mut state, 50) {
                eprintln!("dxgi-wayland: window connection: {e}");
                state.window().flags.fetch_or(DXGI_WAYLAND_CLOSE, Ordering::AcqRel);
                return;
            }
        }
    });
    owned.thread = Some(thread.map_err(|e| e.to_string())?);
    Ok(owned)
}

impl Drop for Owned {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some(d) = &self.deco {
            d.destroy();
        }
        self.top.destroy();
        self.xdg.destroy();
        self.surface.destroy();
        let _ = self.conn.roundtrip();
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore ZxdgDecorationManagerV1);
delegate_noop!(State: ignore ZxdgToplevelDecorationV1);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<XdgWmBase, ()> for State {
    fn event(_: &mut Self, base: &XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for State {
    fn event(st: &mut Self, xdg: &XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            if let Some((w, h)) = st.pending.take() {
                let win = st.window();
                let (cw, ch) = win.client_size();
                // 0 on an axis: our choice; keep it.
                let (nw, nh) = (if w > 0 { w as u32 } else { cw }, if h > 0 { h as u32 } else { ch });
                if (nw, nh) != (cw, ch) {
                    win.width.store(nw, Ordering::Release);
                    win.height.store(nh, Ordering::Release);
                    win.flags.fetch_or(DXGI_WAYLAND_RESIZED, Ordering::AcqRel);
                }
            }
            st.shared.configured.store(true, Ordering::Release);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for State {
    fn event(st: &mut Self, _: &XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => st.pending = Some((width, height)),
            xdg_toplevel::Event::Close => {
                st.window().flags.fetch_or(DXGI_WAYLAND_CLOSE, Ordering::AcqRel);
            }
            _ => {}
        }
    }
}

// ---- the C interface (also the Rust one) ----

/// Makes an `xdg_toplevel` of `width` x `height` titled `title` (UTF-8, may be null) and
/// returns its `HWND`, or null (the reason on stderr). Free with
/// [`dxgi_wayland_destroy_window`] after the swap chains made on it are released.
///
/// # Safety
/// `title` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxgi_wayland_create_window(width: u32, height: u32, title: *const c_char) -> *mut c_void {
    let title = if title.is_null() {
        "dxgi-wayland".to_string()
    } else {
        unsafe { std::ffi::CStr::from_ptr(title) }.to_string_lossy().into_owned()
    };
    match create(width.max(1), height.max(1), &title) {
        Ok(owned) => Box::into_raw(owned).cast(),
        Err(e) => {
            eprintln!("dxgi-wayland: no window: {e}");
            core::ptr::null_mut()
        }
    }
}

/// A descriptor for a host's own `wl_display`/`wl_surface` (see the module text), or null.
/// Free with [`dxgi_wayland_destroy_window`] (which leaves the surface alone).
#[unsafe(no_mangle)]
pub extern "C" fn dxgi_wayland_window_wrap(display: *mut c_void, surface: *mut c_void, width: u32, height: u32) -> *mut c_void {
    if display.is_null() || surface.is_null() {
        return core::ptr::null_mut();
    }
    let mut w = DxgiWaylandWindow::external(display, surface, width, height);
    w.kind = KIND_WRAPPED;
    Box::into_raw(Box::new(w)).cast()
}

/// The window's flags ([`DXGI_WAYLAND_CLOSE`], [`DXGI_WAYLAND_RESIZED`], which this clears)
/// and its client size; `u32::MAX` if `hwnd` is not one of ours.
///
/// # Safety
/// `hwnd` comes from this library or is a host's descriptor; the out pointers are null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxgi_wayland_window_poll(hwnd: *mut c_void, width: *mut u32, height: *mut u32) -> u32 {
    let Some(w) = (unsafe { DxgiWaylandWindow::from_hwnd(hwnd) }) else {
        return u32::MAX;
    };
    let flags = w.flags.fetch_and(!DXGI_WAYLAND_RESIZED, Ordering::AcqRel);
    let (cw, ch) = w.client_size();
    unsafe {
        if !width.is_null() {
            *width = cw;
        }
        if !height.is_null() {
            *height = ch;
        }
    }
    flags
}

/// Sets the title of a window made by [`dxgi_wayland_create_window`] (no-op for others).
///
/// # Safety
/// As [`dxgi_wayland_window_poll`]; `title` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxgi_wayland_window_set_title(hwnd: *mut c_void, title: *const c_char) {
    let Some(w) = (unsafe { DxgiWaylandWindow::from_hwnd(hwnd) }) else { return };
    if w.kind != KIND_OWNED || title.is_null() {
        return;
    }
    let owned = unsafe { &*(hwnd as *const Owned) };
    owned.top.set_title(unsafe { std::ffi::CStr::from_ptr(title) }.to_string_lossy().into_owned());
    let _ = flush(&owned.conn);
}

/// Frees what [`dxgi_wayland_create_window`] or [`dxgi_wayland_window_wrap`] returned.
///
/// # Safety
/// `hwnd` came from one of those and no swap chain uses it any more.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxgi_wayland_destroy_window(hwnd: *mut c_void) {
    let Some(w) = (unsafe { DxgiWaylandWindow::from_hwnd(hwnd) }) else { return };
    match w.kind {
        KIND_OWNED => drop(unsafe { Box::from_raw(hwnd as *mut Owned) }),
        KIND_WRAPPED => drop(unsafe { Box::from_raw(hwnd as *mut DxgiWaylandWindow) }),
        _ => {}
    }
}

#[cfg(test)]
mod descriptor_tests {
    use super::*;

    #[test]
    fn reject_null_short_and_unknown_before_payload() {
        assert!(unsafe { Window::from_hwnd(core::ptr::null_mut()) }.is_none());
        for (magic, size) in [(DXGI_WAYLAND_WINDOW_MAGIC, 8), (DXGI_XCB_WINDOW_MAGIC, 8), (0, 40)] {
            // Exactly a header, no readable variant payload is promised.
            let header = Box::new(Header { magic, size });
            let hwnd = core::ptr::from_ref(&*header).cast_mut().cast();
            assert!(unsafe { Window::from_hwnd(hwnd) }.is_none());
        }
    }

    #[test]
    fn reject_misalignment_before_header_and_foreign_tag_before_payload() {
        unsafe {
            let page = libc::sysconf(libc::_SC_PAGESIZE);
            assert!(page > 0);
            let page = page as usize;
            let mem = libc::mmap(core::ptr::null_mut(), 2 * page, libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
            assert_ne!(mem, libc::MAP_FAILED);
            let guard = mem.cast::<u8>().add(page);
            let header = Header { magic: DXGI_XCB_WINDOW_MAGIC, size: size_of::<DxgiXcbWindow>() as u32 };
            let aligned = guard.cast::<Header>().sub(1);
            let misaligned = guard.add(1).cast::<Header>();
            assert!(aligned.cast::<DxgiWaylandWindow>().is_aligned());
            aligned.write(header);
            misaligned.write_unaligned(header);
            assert_eq!(libc::mprotect(guard.cast(), page, libc::PROT_NONE), 0);

            // Neither decoder may touch the misaligned header in the protected page.
            assert!(Window::from_hwnd(misaligned.cast()).is_none());
            assert!(DxgiWaylandWindow::from_hwnd(misaligned.cast()).is_none());
            // Here the DXCB header is readable, but its connection and XID are not.
            assert!(DxgiWaylandWindow::from_hwnd(aligned.cast()).is_none());
            assert_eq!(libc::munmap(mem, 2 * page), 0);
        }
    }

    #[test]
    fn wayland_layout_and_wrap_still_decode() {
        use core::mem::offset_of;
        assert_eq!([offset_of!(DxgiWaylandWindow, magic), offset_of!(DxgiWaylandWindow, size),
            offset_of!(DxgiWaylandWindow, display), offset_of!(DxgiWaylandWindow, surface),
            offset_of!(DxgiWaylandWindow, width), offset_of!(DxgiWaylandWindow, height),
            offset_of!(DxgiWaylandWindow, flags), offset_of!(DxgiWaylandWindow, kind), size_of::<DxgiWaylandWindow>()],
            [0, 4, 8, 16, 24, 28, 32, 36, 40]);
        let handle = core::ptr::dangling_mut();
        let hwnd = dxgi_wayland_window_wrap(handle, handle, 64, 32);
        assert!(matches!(unsafe { Window::from_hwnd(hwnd) }, Some(Window::Wayland(_))));
        assert_eq!(unsafe { DxgiWaylandWindow::from_hwnd(hwnd) }.unwrap().client_size(), (64, 32));
        unsafe { dxgi_wayland_destroy_window(hwnd) };
    }

    #[test]
    fn xcb_handles_tag_and_live_drawable_size() {
        let connection = core::ptr::dangling_mut();
        assert!(DxgiXcbWindow::external(core::ptr::null_mut(), 1, 0, 0).is_none());
        assert!(DxgiXcbWindow::external(connection, 0, 0, 0).is_none());
        let w = DxgiXcbWindow::external(connection, 42, 320, 240).unwrap();
        let hwnd = core::ptr::from_ref(&*w).cast_mut().cast();
        let decoded = unsafe { Window::from_hwnd(hwnd) }.unwrap();
        assert!(matches!(decoded, Window::Xcb(x) if (x.connection, x.window) == (connection, 42)));
        assert!(unsafe { DxgiWaylandWindow::from_hwnd(hwnd) }.is_none());
        let (width, height) = decoded.size_fields();
        assert_eq!((width.load(Ordering::Acquire), height.load(Ordering::Acquire)), (320, 240));
        w.width.store(160, Ordering::Release);
        assert_eq!(width.load(Ordering::Acquire), 160);
    }
}
