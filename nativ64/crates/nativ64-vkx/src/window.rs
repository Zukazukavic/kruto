//! vkx's window as the title's (`vkx.h` 0.10): its SDL3 events go to nativ64's own input path,
//! the one nativ64's Wayland and X11 windows feed ([`nativ64_gpu::wsi::external`]): the same key
//! map, bindings and mouse capture, and close and focus as the title window's `WM_CLOSE` and
//! `WM_ACTIVATE`. The capture is vkx's relative mouse mode. Start the device with
//! [`crate::device::Config::input`] and set [`backend`] as nativ64's window backend.

use nativ64_gpu::wsi::external::{self, Event, Owner};

/// `VkxWindowEvent` of `vkx.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RawEvent {
    kind: u32,
    down: i32,
    code: u32,
    repeat: i32,
    x: f32,
    y: f32,
    dx: f32,
    dy: f32,
    whole: i32,
    width: u32,
    height: u32,
    window_width: u32,
    window_height: u32,
}

const KEY: u32 = 1;
const BUTTON: u32 = 2;
const MOTION: u32 = 3;
const WHEEL: u32 = 4;
const FOCUS: u32 = 5;
const POINTER: u32 = 6;
const VIEWPORT: u32 = 7;
const RELATIVE: u32 = 8;

unsafe extern "C" {
    fn vkx_window_pump(wait_ms: i32) -> i32;
    fn vkx_window_set_relative_mouse(on: i32) -> i32;
}

/// vkx's event, as nativ64's; `None` for a kind this does not know.
fn translate(e: &RawEvent) -> Option<Event> {
    let at = [f64::from(e.x), f64::from(e.y)];
    Some(match e.kind {
        KEY => Event::Key {
            usage: e.code,
            down: e.down != 0,
            repeat: e.repeat != 0,
        },
        BUTTON => Event::Button {
            button: e.code,
            down: e.down != 0,
            at,
        },
        MOTION => Event::Motion {
            at,
            rel: [f64::from(e.dx), f64::from(e.dy)],
        },
        WHEEL => Event::Wheel {
            at,
            notches: f64::from(e.dy),
            whole: e.whole != 0,
        },
        FOCUS => Event::Focus(e.down != 0),
        POINTER => Event::Pointer(e.down != 0),
        VIEWPORT => Event::Viewport {
            content: (e.width, e.height),
            rect: [
                f64::from(e.x),
                f64::from(e.y),
                f64::from(e.dx),
                f64::from(e.dy),
            ],
        },
        RELATIVE => Event::Captured(e.down != 0),
        _ => return None,
    })
}

/// vkx's `on_window_event`.
pub(crate) unsafe extern "C" fn on_event(e: *const RawEvent) {
    // SAFETY: vkx passes a valid event for the call.
    let Some(e) = (unsafe { e.as_ref() }) else {
        return;
    };
    if let Some(ev) = translate(e) {
        external::event(ev, (e.window_width, e.window_height));
    }
}

/// vkx's `on_window_close`: the title's window gets `WM_CLOSE`.
pub(crate) unsafe extern "C" fn on_close() {
    external::event(Event::Close, (0, 0));
}

/// Hands out the window's pending events (on the thread that started the device; elsewhere
/// nothing, as SDL wants).
pub fn pump() {
    static ELSEWHERE: std::sync::Once = std::sync::Once::new();
    // SAFETY: no arguments to hold.
    if unsafe { vkx_window_pump(0) } == 0 {
        ELSEWHERE.call_once(|| {
            eprintln!(
                "nativ64-vkx: the title reads its window messages on another thread than the one that \
                 started vkx: the window's events are not pumped there (SDL wants its own thread)"
            )
        });
    }
}

fn set_relative(on: bool) {
    // SAFETY: a plain value.
    unsafe { vkx_window_set_relative_mouse(i32::from(on)) };
}

/// nativ64's window backend for vkx's window (`nativ64::windowing::set_backend`).
pub fn backend() -> Box<dyn nativ64::windowing::WindowBackend> {
    external::install(Owner { pump, set_relative })
}

#[cfg(test)]
pub(crate) mod tests {
    unsafe extern "C" {
        fn vkx_window_test_cursor_visible() -> i32;
        fn vkx_window_test_push(
            kind: u32,
            down: i32,
            code: u32,
            x: f32,
            y: f32,
            dx: f32,
            dy: f32,
        ) -> i32;
    }

    pub(crate) fn cursor_visible() -> bool {
        // SAFETY: no arguments.
        unsafe { vkx_window_test_cursor_visible() != 0 }
    }
    pub(crate) fn push(kind: u32, down: bool, code: u32, at: [f32; 2], d: [f32; 2]) -> i32 {
        // SAFETY: plain values.
        unsafe { vkx_window_test_push(kind, i32::from(down), code, at[0], at[1], d[0], d[1]) }
    }
    pub(crate) const CLOSE: u32 = 100;
    pub(crate) const K_KEY: u32 = super::KEY;
    pub(crate) const K_BUTTON: u32 = super::BUTTON;
    pub(crate) const K_MOTION: u32 = super::MOTION;
    pub(crate) const K_FOCUS: u32 = super::FOCUS;
}

#[cfg(test)]
mod window_tests {
    use super::tests::*;
    use nativ64::gameinput;
    use nativ64::windowing::{WM_ACTIVATE, WM_CLOSE};

    /// SDL events pushed at vkx's hidden window (`SDL_PushEvent`) reach gameinput's state
    /// through nativ64's own input path, and a close request reaches the title's window as
    /// `WM_CLOSE`. Needs a display (a hidden SDL window) and the GPU:
    /// `NATIV64_VKX_WINDOW_TEST=1 cargo test -p nativ64-vkx window_events -- --ignored`, alone
    /// (one device per process).
    #[test]
    #[ignore = "needs a display and the GPU; run alone"]
    fn window_events_reach_gameinput_through_nativ64s_input() {
        if std::env::var_os("NATIV64_VKX_WINDOW_TEST").is_none() {
            eprintln!("skipped: set NATIV64_VKX_WINDOW_TEST=1");
            return;
        }
        let _lock = crate::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::memory::start(&crate::memory::Config {
            title_budget: "stock".into(),
            trace_vm: false,
        })
        .unwrap();
        crate::device::start(&crate::device::Config {
            window: crate::device::Window::Hidden,
            title: "vkx window test".into(),
            input: true,
            ..crate::device::Config::default()
        })
        .unwrap();
        let mut b = super::backend();
        b.on_create(0x1_0000, 1280, 720, "title");
        let msgs = |b: &mut Box<dyn nativ64::windowing::WindowBackend>| -> Vec<u32> {
            b.poll_events().iter().map(|m| m.message).collect()
        };
        // Focus, then W and Enter (SDL scancodes, which are HID usages).
        assert_eq!(push(K_FOCUS, true, 0, [0.; 2], [0.; 2]), 1, "SDL_PushEvent");
        assert_eq!(msgs(&mut b), [WM_ACTIVATE]);
        push(K_KEY, true, 26, [0.; 2], [0.; 2]);
        push(K_KEY, true, 40, [0.; 2], [0.; 2]);
        msgs(&mut b);
        let st = gameinput::keyboard_mouse();
        eprintln!("after W and Enter: {st:?}");
        assert_eq!(st.axes.left_y, 1.0, "W: the left stick up");
        assert_eq!(st.buttons & gameinput::A, gameinput::A, "Enter: A");
        push(K_KEY, false, 40, [0.; 2], [0.; 2]);
        push(K_KEY, false, 26, [0.; 2], [0.; 2]);
        msgs(&mut b);
        assert_eq!(gameinput::keyboard_mouse().axes.left_y, 0.0);
        // A left click asks for the capture; vkx applies the relative mouse mode at the next pump
        // and says whether it holds (a hidden window may refuse it).
        push(K_BUTTON, true, 1, [100., 100.], [0.; 2]);
        push(K_BUTTON, false, 1, [100., 100.], [0.; 2]);
        msgs(&mut b);
        msgs(&mut b);
        let captured = gameinput::keyboard_mouse().mouse_captured;
        eprintln!("relative mouse mode on a hidden window: {captured}");
        if captured {
            push(K_MOTION, false, 0, [100., 100.], [30., 0.]);
            msgs(&mut b);
            assert!(
                gameinput::keyboard_mouse().mouse_speed.0 > 0.0,
                "relative motion turns the stick"
            );
            push(K_KEY, true, 67, [0.; 2], [0.; 2]); // F10
            msgs(&mut b);
            assert!(
                !gameinput::keyboard_mouse().mouse_captured,
                "F10 lets the mouse go"
            );
            push(K_KEY, false, 67, [0.; 2], [0.; 2]);
        }
        // nativ64's cursor rule (NATIV64_CURSOR unset: hidden over the game), outside the relative mode.
        msgs(&mut b);
        if !gameinput::keyboard_mouse().mouse_captured {
            assert_eq!(cursor_visible(), !nativ64_gpu::wsi::hide_cursor_over_game());
        }
        // The user closes the window: WM_CLOSE to the title's window.
        assert_eq!(push(CLOSE, true, 0, [0.; 2], [0.; 2]), 1);
        assert!(msgs(&mut b).contains(&WM_CLOSE));
        b.on_destroy(0x1_0000);
    }
}
