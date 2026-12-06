//! Mouse and keyboard as one gamepad, Darner's way, for a title whose patches turn it on
//! ([`enable`]; off otherwise, and nothing here runs).
//!
//! Copied and adapted from the larp fork (`crates/larp-hle/src/modules/gameinput/mnk.rs`, which
//! ported it from Darner, GPL-3.0, TrustNo1, release v2026.12.04.01):
//! - the mouse turns the title's camera 1:1: a patch of the title's takes the raw motion with
//!   [`take_mouse_delta_for_block`] (radians per count: [`sensitivity`], `[` and `]` a step of
//!   15% down and up while captured, logged, not saved);
//! - the mouse buttons by seat: on foot, as a passenger and flying, left RT (fire), right LT
//!   (aim); driving, left RB, right LB; middle R3 everywhere;
//! - the keys: Darner's stand-in table (WASD move, I/J/K/L look, Z / C triggers, Space and
//!   Enter A, R and Backspace B, X, Y, Q / E shoulders, F and Shift L3, H and Ctrl R3, Tab View,
//!   Escape Menu, the arrows the d-pad) plus `bindings.ini` (Darner's format, [`parse`]): a key
//!   the file binds drives only what the file says; `bindings_only`: the file's keys alone.
//!   Driving, W and S are throttle and brake (RT, LT) and Shift / Ctrl pitch;
//! - the weapon wheel: while it is open the mouse pushes the right stick toward where it moves
//!   (`wheel_sensitivity`), and the camera gets no motion.
//!
//! What differs from larp: the window's side is Wayland's (`nativ64-gpu`'s `wsi/wayland.rs`):
//! key codes are evdev codes, which are places on the keyboard, so letters are read by place as
//! Darner does without asking the layout; the mouse's counts are the relative pointer's
//! unaccelerated motion; capture is the window's pointer lock. There is no F6: F10 lets the
//! mouse go (as without this mode) and a click takes it back. While the title shows a menu,
//! pause or map ([`in_menu`]), or the host's own menu has the keyboard, the window lets the
//! mouse go and takes it back when it closes, unless F10 let it go. Keys held when the host's
//! menu closes stay released until let go. Seat, menus and the wheel come from the title's
//! patch through [`Title`].

use super::bindings::{parse_key, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};
use super::{PadState, A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_THUMB, MENU, RIGHT, RIGHT_SHOULDER, RIGHT_THUMB, UP, VIEW, X, Y};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

pub const DEFAULT_MOUSE_SENS: f32 = 0.0015;
pub const MIN_MOUSE_SENS: f32 = 0.00005;
pub const MAX_MOUSE_SENS: f32 = 0.05;
pub const DEFAULT_WHEEL_SENS: f32 = 0.008;
const WHEEL_DEADZONE: f32 = 0.28;
/// `[` and `]`: the sensitivity a step down and up.
pub const KEY_SENS_DOWN: u32 = 26;
pub const KEY_SENS_UP: u32 = 27;

/// The player's vehicle seat, from the title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Seat {
    #[default]
    None,
    Driver,
    AircraftPilot,
    Passenger,
}

/// What the title's patch knows: the seat, the first reason the mouse is to be let go (a menu,
/// a pause, no player yet), and whether the weapon wheel is open. Called on input threads.
#[derive(Clone, Copy)]
pub struct Title {
    pub seat: fn() -> Seat,
    pub menu: fn() -> Option<&'static str>,
    pub radial_wheel: fn() -> bool,
}

/// The mode's settings (the title's patch reads them from its switches).
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// The mouse turns the camera (else the patch is not placed and the camera stays the pad's).
    pub native_mouse: bool,
    /// Radians per count.
    pub sensitivity: f32,
    pub wheel_sensitivity: f32,
    /// Mouse up looks down.
    pub invert_y: bool,
    /// The bindings file's keys alone.
    pub bindings_only: bool,
    /// Where the bindings come from, and their text.
    pub bindings_from: String,
    pub bindings: String,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            native_mouse: true,
            sensitivity: DEFAULT_MOUSE_SENS,
            wheel_sensitivity: DEFAULT_WHEEL_SENS,
            invert_y: false,
            bindings_only: false,
            bindings_from: "Darner's defaults".into(),
            bindings: DEFAULT_BINDINGS.into(),
        }
    }
}

struct Mode {
    config: Config,
    title: Title,
    bindings: Bindings,
}

static MODE: OnceLock<Mode> = OnceLock::new();

fn mode() -> Option<&'static Mode> {
    MODE.get()
}

/// Turns the mode on (once; false if it is on already). The bindings that do not parse are
/// logged and Darner's own used.
pub fn enable(config: Config, title: Title) -> bool {
    let bindings = match parse(&config.bindings) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("nativ64: mouse and keyboard: {}: a binding is wrong ({e}), Darner's defaults used", config.bindings_from);
            parse(DEFAULT_BINDINGS).expect("Darner's defaults parse")
        }
    };
    SENS_BITS.store(config.sensitivity.clamp(MIN_MOUSE_SENS, MAX_MOUSE_SENS).to_bits(), Ordering::Relaxed);
    eprintln!(
        "nativ64: mouse and keyboard (Darner's): bindings from {} ({} buttons{}), mouse camera {}, {:.5} rad per count; F10 lets the mouse go, a click takes it back, [ and ] sensitivity",
        config.bindings_from,
        bindings.buttons.len(),
        if config.bindings_only { ", the file's keys only" } else { "" },
        if config.native_mouse { "on" } else { "off" },
        config.sensitivity
    );
    MODE.set(Mode { config, title, bindings }).is_ok()
}

/// Whether the mode is on.
pub fn enabled() -> bool {
    MODE.get().is_some()
}

/// The keys the bindings give each control, for prompts that name keys (larp's
/// `prompt_keys`); `None` while the mode is off.
pub fn bound_keys() -> Option<Vec<(super::pad::PadControl, Vec<u32>)>> {
    mode().map(|m| super::pad::darner_keys(&m.bindings.buttons, &m.bindings.axes))
}

/// Whether the mouse turns the camera.
pub fn native_mouse() -> bool {
    mode().is_some_and(|m| m.config.native_mouse)
}

static SENS_BITS: AtomicU32 = AtomicU32::new(0);

/// Radians per count, now.
pub fn sensitivity() -> f32 {
    f32::from_bits(SENS_BITS.load(Ordering::Relaxed))
}

pub fn invert_y() -> bool {
    mode().is_some_and(|m| m.config.invert_y)
}

/// The sensitivity times `factor` (`[`, `]`), within its bounds; logged.
pub fn adjust_sensitivity(factor: f32) -> f32 {
    let next = (sensitivity() * factor).clamp(MIN_MOUSE_SENS, MAX_MOUSE_SENS);
    SENS_BITS.store(next.to_bits(), Ordering::Relaxed);
    eprintln!("nativ64: mouse and keyboard: mouse sensitivity now {next:.5} rad per count");
    next
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

// ---------------------------------------------------------------------------
// Keys: Darner's stand-in table and `bindings.ini`.
// ---------------------------------------------------------------------------

// evdev codes (places on the keyboard).
const KEY_ESC: u32 = 1;
const KEY_TAB: u32 = 15;
const KEY_ENTER: u32 = 28;
const KEY_BACKSPACE: u32 = 14;
const KEY_SPACE: u32 = 57;
const KEY_UP: u32 = 103;
const KEY_DOWN: u32 = 108;
const KEY_LEFT: u32 = 105;
const KEY_RIGHT: u32 = 106;
const KEY_LSHIFT: u32 = 42;
const KEY_RSHIFT: u32 = 54;
const KEY_LCTRL: u32 = 29;
const KEY_RCTRL: u32 = 97;
const KEY_Q: u32 = 16;
const KEY_W: u32 = 17;
const KEY_E: u32 = 18;
const KEY_R: u32 = 19;
const KEY_Y: u32 = 21;
const KEY_I: u32 = 23;
const KEY_A: u32 = 30;
const KEY_S: u32 = 31;
const KEY_D: u32 = 32;
const KEY_F: u32 = 33;
const KEY_H: u32 = 35;
const KEY_J: u32 = 36;
const KEY_K: u32 = 37;
const KEY_L: u32 = 38;
const KEY_Z: u32 = 44;
const KEY_X: u32 = 45;
const KEY_C: u32 = 46;

/// The stand-in pad's keys (Darner's table): key, button.
const FALLBACK_BUTTONS: [(u32, u32); 20] = [
    (KEY_ESC, MENU),
    (KEY_TAB, VIEW),
    (KEY_ENTER, A),
    (KEY_BACKSPACE, B),
    (KEY_X, X),
    (KEY_Y, Y),
    (KEY_UP, UP),
    (KEY_DOWN, DOWN),
    (KEY_LEFT, LEFT),
    (KEY_RIGHT, RIGHT),
    (KEY_Q, LEFT_SHOULDER),
    (KEY_E, RIGHT_SHOULDER),
    (KEY_F, LEFT_THUMB),
    (KEY_H, RIGHT_THUMB),
    (KEY_SPACE, A),
    (KEY_R, B),
    (KEY_LSHIFT, LEFT_THUMB),
    (KEY_RSHIFT, LEFT_THUMB),
    (KEY_LCTRL, RIGHT_THUMB),
    (KEY_RCTRL, RIGHT_THUMB),
];
const KEY_LT: u32 = KEY_Z;
const KEY_RT: u32 = KEY_C;

pub const BUTTON_NAMES: &[(&str, u32)] = &[
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("LB", LEFT_SHOULDER),
    ("RB", RIGHT_SHOULDER),
    ("LS", LEFT_THUMB),
    ("RS", RIGHT_THUMB),
    ("Menu", MENU),
    ("View", VIEW),
    ("DpadUp", UP),
    ("DpadDown", DOWN),
    ("DpadLeft", LEFT),
    ("DpadRight", RIGHT),
];
/// The triggers, the left stick's four ways, the right stick's.
pub const AXES: [&str; 10] = ["LT", "RT", "MoveLeft", "MoveRight", "MoveDown", "MoveUp", "LookLeft", "LookRight", "LookDown", "LookUp"];

/// Darner's own `bindings.ini`, for when none is named.
pub const DEFAULT_BINDINGS: &str = "\
Sensitivity = 0.135
MoveUp = W
MoveDown = S
MoveLeft = A
MoveRight = D
RT = Mouse1
LT = Mouse2
A = Shift, Enter
B = R, Backspace
X = Space
Y = F
LB = Tab
RB = Q
LS = Ctrl
RS = Mouse3
Menu = Esc
View = V
DpadUp = Up
DpadDown = Down
DpadLeft = Left
DpadRight = Right
";

/// Parsed bindings: (key, button) pairs and the keys of each of [`AXES`]. Keys are evdev
/// codes; the mouse buttons a file names are kept (the seat's rule drives the mouse, so they
/// press nothing here, as in Darner).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bindings {
    pub buttons: Vec<(u32, u32)>,
    pub axes: [Vec<u32>; 10],
}

/// Darner's key names: [`parse_key`]'s, and `WheelUp` / `WheelDown` (accepted, never held).
fn key(name: &str) -> Option<Vec<u32>> {
    match name.trim().to_ascii_uppercase().as_str() {
        "WHEELUP" | "WHEELDOWN" => Some(Vec::new()),
        _ => parse_key(name),
    }
}

/// A `bindings.ini`: `Output = key[, key...]` lines, `#` comments; `Sensitivity` (the old stick
/// mode's) left out. The first wrong line is the error.
pub fn parse(file: &str) -> Result<Bindings, String> {
    let mut b = Bindings::default();
    for (i, line) in file.trim_start_matches('\u{FEFF}').lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let err = || format!("line {}: {}", i + 1, line);
        let (out, input) = line.split_once('=').ok_or_else(err)?;
        let out = out.trim();
        if out.eq_ignore_ascii_case("Sensitivity") {
            continue;
        }
        let keys: Vec<u32> = input
            .split(',')
            .map(|k| key(k).ok_or_else(err))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect();
        if let Some((_, bit)) = BUTTON_NAMES.iter().find(|(name, _)| name.eq_ignore_ascii_case(out)) {
            b.buttons.extend(keys.into_iter().map(|k| (k, *bit)));
        } else {
            let index = AXES.iter().position(|s| s.eq_ignore_ascii_case(out)).ok_or_else(err)?;
            b.axes[index].extend(keys);
        }
    }
    Ok(b)
}

/// The pad from the bindings alone. Driving, MoveUp and MoveDown also press the right and left
/// triggers.
fn bound_only_pad(keys: &[u32], b: &Bindings, driving: bool) -> PadState {
    let held = |code: u32| keys.contains(&code);
    let axis = |i: usize| -> f32 { f32::from(u8::from(b.axes[i].iter().any(|&c| held(c)))) };
    let buttons = b.buttons.iter().fold(0, |all, &(c, bit)| if held(c) { all | bit } else { all });
    let (lt, rt, left_x, up, down) = (axis(0), axis(1), axis(3) - axis(2), axis(5), axis(4));
    let (left_trigger, right_trigger, left_y) = if driving { (lt.max(down), rt.max(up), 0.0) } else { (lt, rt, up - down) };
    PadState { buttons, left_trigger, right_trigger, left_x, left_y, right_x: axis(7) - axis(6), right_y: axis(9) - axis(8) }
}

/// The keys' pad: the table, and the file's buttons, a key the file binds driving only that.
/// Driving: W and S are the triggers, Shift and Ctrl pitch (the table's stick clicks on them
/// are off).
fn stand_in_pad(keys: &[u32], b: &Bindings, bindings_only: bool, seat: Seat) -> PadState {
    let driving = seat == Seat::Driver;
    if bindings_only {
        return bound_only_pad(keys, b, driving);
    }
    let on_key = |code: u32| -> f32 { f32::from(u8::from(keys.contains(&code))) };
    let rebound = |code: u32| b.buttons.iter().any(|&(k, _)| k == code);
    let on = |code: u32| if rebound(code) { 0.0 } else { on_key(code) };
    let modifier = |code: u32| matches!(code, KEY_LSHIFT | KEY_RSHIFT | KEY_LCTRL | KEY_RCTRL);
    let buttons = FALLBACK_BUTTONS
        .iter()
        .filter(|&&(code, _)| !(driving && modifier(code)) && !rebound(code) && on_key(code) != 0.0)
        .fold(0, |all, (_, bit)| all | bit);
    let buttons = b.buttons.iter().fold(buttons, |all, &(code, bit)| if keys.contains(&code) { all | bit } else { all });
    let (left_trigger, right_trigger, left_y) = if driving {
        (on(KEY_LT).max(on(KEY_S)), on(KEY_RT).max(on(KEY_W)), on_key(KEY_LSHIFT) - on_key(KEY_LCTRL))
    } else {
        (on(KEY_LT), on(KEY_RT), on(KEY_W) - on(KEY_S))
    };
    PadState {
        buttons,
        left_trigger,
        right_trigger,
        left_x: on(KEY_D) - on(KEY_A),
        left_y,
        right_x: on(KEY_L) - on(KEY_J),
        right_y: on(KEY_I) - on(KEY_K),
    }
}

// ---------------------------------------------------------------------------
// The mouse.
// ---------------------------------------------------------------------------

/// Motion since the camera last took it (counts, x right, y down).
static RAW: Mutex<(f64, f64)> = Mutex::new((0.0, 0.0));
/// The block and time of the last delta handed out, and the delta: both of the title's look
/// cameras may ask within one frame.
static BLEND_LATCH: Mutex<(usize, u64, f64, f64)> = Mutex::new((0, 0, 0.0, 0.0));
/// The weapon wheel's stick, from the mouse, and whether the wheel was open.
static WHEEL: Mutex<(f32, f32, bool)> = Mutex::new((0.0, 0.0, false));
/// The window has the mouse captured.
static CAPTURED: AtomicBool = AtomicBool::new(false);
/// The title (or the host's menu) wants the mouse let go: set at each poll.
static IN_MENU: AtomicBool = AtomicBool::new(false);
/// Keys held while the host's menu had the keyboard and not let go since.
static SWALLOWED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Relative motion while captured (the window's).
pub(super) fn add_motion(dx: f64, dy: f64) {
    if !CAPTURED.load(Ordering::Relaxed) {
        return;
    }
    let mut r = lock(&RAW);
    r.0 += dx;
    r.1 += dy;
}

/// The window captured or let go of the mouse; the motion not taken yet is dropped.
pub fn set_captured(on: bool) {
    CAPTURED.store(on, Ordering::Relaxed);
    *lock(&RAW) = (0.0, 0.0);
}

/// Whether the mouse is to be let go now: a menu, a pause, the map, no player yet, or the
/// host's menu (as of the last poll).
pub fn in_menu() -> bool {
    IN_MENU.load(Ordering::Relaxed)
}

/// The mouse's motion since the last call, for the camera; repeated for the second camera that
/// asks within 1.5 ms. Nothing while not captured.
pub fn take_mouse_delta_for_block(block: usize) -> (f64, f64) {
    if !CAPTURED.load(Ordering::Relaxed) {
        *lock(&RAW) = (0.0, 0.0);
        return (0.0, 0.0);
    }
    let now = now_us();
    let mut latch = lock(&BLEND_LATCH);
    let (last_block, last_us, last_dx, last_dy) = *latch;
    if block != 0 && last_block != 0 && block != last_block && now.saturating_sub(last_us) < 1_500 {
        return (last_dx, last_dy);
    }
    let (dx, dy) = std::mem::take(&mut *lock(&RAW));
    *latch = (block, now, dx, dy);
    (dx, dy)
}

/// The mouse buttons (evdev codes held while captured) as the pad, by seat, and the weapon
/// wheel's stick.
fn mouse_pad(mouse: &[u32], seat: Seat, wheel_open: bool, wheel_sens: f32) -> PadState {
    let mut pad = PadState::default();
    let captured = CAPTURED.load(Ordering::Relaxed);
    let wheel = captured && wheel_open;
    {
        let mut w = lock(&WHEEL);
        if wheel {
            let (dx, dy) = std::mem::take(&mut *lock(&RAW));
            (pad.right_x, pad.right_y) = wheel_stick(&mut w, dx as f32, dy as f32, wheel_sens);
        } else if w.2 {
            // the wheel closed: what the mouse did on it does not turn the camera
            *w = (0.0, 0.0, false);
            *lock(&RAW) = (0.0, 0.0);
        }
    }
    if !captured {
        return pad;
    }
    let (lmb, rmb, mmb) = (mouse.contains(&BTN_LEFT), mouse.contains(&BTN_RIGHT), mouse.contains(&BTN_MIDDLE));
    if mmb {
        pad.buttons |= RIGHT_THUMB;
    }
    if seat == Seat::Driver {
        if !wheel {
            if rmb {
                pad.buttons |= LEFT_SHOULDER;
            }
            if lmb {
                pad.buttons |= RIGHT_SHOULDER;
            }
        }
    } else {
        pad.left_trigger = f32::from(u8::from(rmb));
        pad.right_trigger = f32::from(u8::from(lmb));
    }
    pad
}

/// The weapon wheel's stick after motion `dx`, `dy`: pushed all the way toward where the
/// mouse went once past the wheel's deadzone.
fn wheel_stick(w: &mut (f32, f32, bool), dx: f32, dy: f32, sens: f32) -> (f32, f32) {
    let (mut x, mut y) = (w.0 + dx * sens, w.1 - dy * sens);
    let mut len = (x * x + y * y).sqrt();
    if len > 1.0 {
        // (larp divides by the length a second time here, which shrinks the stick after a
        // fast flick; kept on the unit circle instead)
        (x, y, len) = (x / len, y / len, 1.0);
    }
    *w = (x, y, true);
    if len >= WHEEL_DEADZONE {
        (x / len, y / len)
    } else {
        (0.0, 0.0)
    }
}

/// One poll's pad from the keys and mouse buttons held (`taken`: the host's menu has them).
/// Also notes whether the mouse is to be let go ([`in_menu`]).
pub(super) fn pad(keys: &[u32], mouse: &[u32], taken: bool) -> PadState {
    let Some(m) = mode() else { return PadState::default() };
    let menu = taken || (m.title.menu)().is_some();
    IN_MENU.store(menu, Ordering::Relaxed);
    let keys: Vec<u32> = {
        let mut swallowed = lock(&SWALLOWED);
        if taken {
            for &k in keys {
                if !swallowed.contains(&k) {
                    swallowed.push(k);
                }
            }
        } else {
            swallowed.retain(|k| keys.contains(k));
        }
        keys.iter().copied().filter(|k| !swallowed.contains(k)).collect()
    };
    if taken {
        return PadState::default();
    }
    let seat = (m.title.seat)();
    let k = stand_in_pad(&keys, &m.bindings, m.config.bindings_only, seat);
    let w = mouse_pad(mouse, seat, (m.title.radial_wheel)(), m.config.wheel_sensitivity);
    combine(&k, &w)
}

/// Keys and mouse together: buttons added, the further of two values for the triggers and the
/// right stick.
fn combine(k: &PadState, m: &PadState) -> PadState {
    let further = |a: f32, b: f32| if b.abs() > a.abs() { b } else { a };
    PadState {
        buttons: k.buttons | m.buttons,
        left_trigger: further(k.left_trigger, m.left_trigger),
        right_trigger: further(k.right_trigger, m.right_trigger),
        left_x: k.left_x,
        left_y: k.left_y,
        right_x: further(k.right_x, m.right_x),
        right_y: further(k.right_y, m.right_y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> Bindings {
        parse(DEFAULT_BINDINGS).unwrap()
    }

    #[test]
    fn darners_default_file_parses() {
        let b = defaults();
        assert!(b.buttons.contains(&(KEY_SPACE, X)));
        assert!(b.buttons.contains(&(KEY_LSHIFT, A)) && b.buttons.contains(&(KEY_RSHIFT, A)), "Shift is both");
        assert_eq!(b.axes[5], vec![KEY_W]);
        assert_eq!(b.axes[1], vec![BTN_LEFT], "RT = Mouse1 is kept");
    }

    #[test]
    fn wrong_lines_are_named() {
        assert_eq!(parse("A = Nope").unwrap_err(), "line 1: A = Nope");
        assert_eq!(parse("\n# c\nZoom = W").unwrap_err(), "line 3: Zoom = W");
        assert!(parse("Y = WheelUp # accepted, never held\n").unwrap().buttons.is_empty());
        assert!(parse("Sensitivity = 9\n").is_ok());
    }

    #[test]
    fn a_bound_key_drives_only_its_binding() {
        // Space is A in the table and X in the file: X alone
        let pad = stand_in_pad(&[KEY_SPACE], &defaults(), false, Seat::None);
        assert_eq!(pad.buttons, X);
        // a key the file does not bind keeps the table's meaning
        assert_eq!(stand_in_pad(&[KEY_H], &defaults(), false, Seat::None).buttons, RIGHT_THUMB);
        // the file's keys alone: H does nothing
        assert_eq!(stand_in_pad(&[KEY_H], &defaults(), true, Seat::None).buttons, 0);
    }

    #[test]
    fn driving_w_is_the_throttle() {
        let b = defaults();
        let on_foot = stand_in_pad(&[KEY_W], &b, false, Seat::None);
        assert_eq!((on_foot.left_y, on_foot.right_trigger), (1.0, 0.0));
        let driving = stand_in_pad(&[KEY_W], &b, false, Seat::Driver);
        assert_eq!((driving.left_y, driving.right_trigger), (0.0, 1.0));
        let braking = stand_in_pad(&[KEY_S], &b, true, Seat::Driver);
        assert_eq!((braking.left_y, braking.left_trigger), (0.0, 1.0));
        // Shift pitches while driving; on foot the file makes it A (sprint)
        let pitch = stand_in_pad(&[KEY_LSHIFT], &b, false, Seat::Driver);
        assert_eq!(pitch.left_y, 1.0);
        assert_eq!(stand_in_pad(&[KEY_LSHIFT], &b, false, Seat::None).buttons, A);
    }

    #[test]
    fn look_keys_and_triggers() {
        let p = stand_in_pad(&[KEY_I, KEY_L, KEY_Z], &defaults(), false, Seat::None);
        assert_eq!((p.right_x, p.right_y, p.left_trigger), (1.0, 1.0, 1.0));
    }

    #[test]
    fn mouse_buttons_follow_the_seat() {
        CAPTURED.store(true, Ordering::Relaxed);
        let foot = mouse_pad(&[BTN_LEFT, BTN_RIGHT], Seat::None, false, DEFAULT_WHEEL_SENS);
        assert_eq!((foot.buttons, foot.left_trigger, foot.right_trigger), (0, 1.0, 1.0));
        let driver = mouse_pad(&[BTN_LEFT, BTN_RIGHT, BTN_MIDDLE], Seat::Driver, false, DEFAULT_WHEEL_SENS);
        assert_eq!((driver.buttons, driver.right_trigger), (LEFT_SHOULDER | RIGHT_SHOULDER | RIGHT_THUMB, 0.0));
        let pilot = mouse_pad(&[BTN_LEFT], Seat::AircraftPilot, false, DEFAULT_WHEEL_SENS);
        assert_eq!(pilot.right_trigger, 1.0);
        CAPTURED.store(false, Ordering::Relaxed);
    }

    #[test]
    fn the_wheel_stick_points_where_the_mouse_went() {
        let mut w = (0.0, 0.0, false);
        // small motion: inside the wheel's deadzone
        assert_eq!(wheel_stick(&mut w, 10.0, 0.0, DEFAULT_WHEEL_SENS), (0.0, 0.0));
        // on to the right: all the way right
        assert_eq!(wheel_stick(&mut w, 30.0, 0.0, DEFAULT_WHEEL_SENS), (1.0, 0.0));
        // a long way up turns it up (mouse up is negative y)
        let (x, y) = wheel_stick(&mut w, 0.0, -1000.0, DEFAULT_WHEEL_SENS);
        assert!(y > 0.9 && x.abs() < 0.2, "{x} {y}");
    }

    #[test]
    fn keys_and_mouse_take_the_further_value() {
        let k = PadState { buttons: A, right_x: 0.5, ..PadState::default() };
        let m = PadState { buttons: RIGHT_THUMB, right_x: -1.0, right_trigger: 1.0, ..PadState::default() };
        let c = combine(&k, &m);
        assert_eq!((c.buttons, c.right_x, c.right_trigger), (A | RIGHT_THUMB, -1.0, 1.0));
    }
}
