//! Run in a fresh process: the backend and hook table are process-wide.
use nativ64::windowing as w;
use std::sync::atomic::Ordering;
use win32_linux::hooks::TitleOutput;

#[test]
#[ignore = "requires isolated authenticated Xvfb"]
fn glue_pins_only_the_current_title_and_reports_its_source_size() {
    let display = std::env::var("NATIV64_TEST_XVFB").expect("private display required");
    assert_eq!(std::env::var("DISPLAY").unwrap(), display);
    assert!(std::env::var_os("WAYLAND_DISPLAY").is_none());
    w::set_backend(Box::new(nativ64_gpu::wsi::x11::X11Backend::new().unwrap()));
    static RELEASES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    assert!(w::on_surface_release(|| {
        RELEASES.fetch_add(1, Ordering::Relaxed);
    }));
    let lookup = super::HOOKS.title_output.unwrap();
    assert!(matches!(lookup(), TitleOutput::Unavailable));
    extern "win64" fn proc(h: usize, m: u32, wp: usize, lp: isize) -> isize {
        w::def_window_proc(h, m, wp, lp)
    }
    let class = c"xcb-present".as_ptr().cast();
    let wc = w::WndClassExA {
        cb_size: size_of::<w::WndClassExA>() as u32,
        class_name: class,
        wnd_proc: proc as *const () as usize,
        ..unsafe { std::mem::zeroed() }
    };
    assert_ne!(unsafe { w::register_class(&wc) }, 0);
    let create =
        || unsafe { w::create_window(0, class, class, w::WS_VISIBLE, 0, 0, 320, 240, 0, 0, 0, 0) };
    let first = create();
    let TitleOutput::Attached(pin) = lookup() else {
        panic!("expected attached output")
    };
    pin.presenting(64, 32);
    let d = unsafe { &*(pin.descriptor() as *const dxgi::DxgiXcbWindow) };
    let (cw, ch) = w::window_client_size(first).unwrap();
    assert_eq!(
        d.height.load(Ordering::Acquire),
        (ch as u32).min(cw as u32 / 2)
    );
    let second = create();
    assert!(w::destroy_window(first));
    assert!(!pin.attached());
    let TitleOutput::Attached(next) = lookup() else {
        panic!("missing replacement")
    };
    assert_ne!(pin.descriptor(), next.descriptor());
    pin.presenting(1, 1); // stale creation/resize notification must not address `second`
    let replacement = unsafe { &*(next.descriptor() as *const dxgi::DxgiXcbWindow) };
    assert_eq!(
        replacement.width.load(Ordering::Acquire),
        w::window_client_size(second).unwrap().0 as u32
    );
    assert!(w::destroy_window(second));
    assert!(matches!(lookup(), TitleOutput::Unavailable));
    w::set_backend(Box::new(w::HeadlessBackend));
    assert!(matches!(lookup(), TitleOutput::Legacy));
    assert_eq!(
        RELEASES.load(Ordering::Relaxed),
        0,
        "XCB destroy must not retire guest GPU work"
    );
}
