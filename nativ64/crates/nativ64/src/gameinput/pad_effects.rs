//! The title's own pad effects for a DualSense: its adaptive-trigger effects (L2, R2) and its
//! light bar colour (police lights and the rest), taken from the title's effect list handler
//! (slot 7 of the pad class vtable, image+0x65f1cf0, which holds image+0xc16250 in Series
//! 1.0.2.1) and handed to [`super::playstation`]'s writer.
//!
//! Ported from mythical - larp (`crates/larp-loader/src/pad_effects.rs` and the trigger encoder
//! of `sony_pad.rs`, GPL-3.0): the effect kinds, the PS5 build's two trigger records sent
//! together, the pad API's range check, and the encoding into the DualSense's eleven bytes.
//! The vtable slot is written through a [`PatchSet`] that checks it holds the stock handler
//! first; on any other build nothing is placed.
//!
//! On by default; `NATIV64_DS_TRIGGERS=0` leaves the title's effects alone (no hook, the
//! triggers stay plain). `NATIV64_DS_LIGHTBAR` keeps its fixed colour over the title's.
//! `NATIV64_PAD_EFFECTS_LOG=1` logs each kind of effect seen and each change of a trigger.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::playstation::{self, Triggers};
use crate::image_patch::{Patch, PatchSet, Patcher};

/// The pad class vtable's effect-list slot, and the stock handler it holds (Series 1.0.2.1).
const SLOT: u32 = 0x65f_1cf0;
const HANDLER: u64 = 0xc1_6250;

/// The light bar colour the title asks for when it resets the light bar (kind 2 on target 4).
pub const LIGHT_BAR_DEFAULT: [u8; 3] = [0, 0, 64];

#[repr(C)]
struct EffectList {
    items: *const *const u8,
    count: u32,
}

type Handler = extern "win64" fn(usize, *const EffectList);
type EffectKind = extern "win64" fn(*const u8) -> i32;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static LOG: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State { records: [None, None], dirty: false, sent: [None, None] });

/// One adaptive-trigger effect as the title describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Off,
    Feedback { position: u8, strength: u8 },
    Weapon { start: u8, end: u8, strength: u8 },
    Vibration { position: u8, amplitude: u8, frequency: u8 },
    MultiFeedback([u8; 10]),
    Slope { start: u8, end: u8, start_strength: u8, end_strength: u8 },
    MultiVibration { frequency: u8, amplitudes: [u8; 10] },
}

impl Effect {
    /// Whether the PS5 pad API (`scePadSetTriggerEffect`) takes these parameters: positions
    /// 0-9 (weapon start 2-7, end after start up to 8; slope start 0-8, end after start up to
    /// 9), strengths and amplitudes 0-8 (slope strengths 1-8). The PS5 build hands the title's
    /// bytes to it unchecked, so a value out of range fails the call instead of being clamped.
    pub fn in_range(&self) -> bool {
        match *self {
            Effect::Off => true,
            Effect::Feedback { position, strength } => position <= 9 && strength <= 8,
            Effect::Weapon { start, end, strength } => (2..=7).contains(&start) && end > start && end <= 8 && strength <= 8,
            Effect::Vibration { position, amplitude, .. } => position <= 9 && amplitude <= 8,
            Effect::MultiFeedback(zones) => zones.iter().all(|&s| s <= 8),
            Effect::Slope { start, end, start_strength, end_strength } => {
                start <= 8 && end > start && end <= 9 && (1..=8).contains(&start_strength) && (1..=8).contains(&end_strength)
            }
            Effect::MultiVibration { amplitudes, .. } => amplitudes.iter().all(|&a| a <= 8),
        }
    }

    /// The DualSense's eleven bytes for this effect.
    pub fn encode(self) -> playstation::Trigger {
        let mut out = [0u8; 11];
        match self {
            Effect::Off => out[0] = 0x05,
            Effect::Feedback { position, strength } => {
                let mut s = [0u8; 10];
                for slot in &mut s[usize::from(position.min(9))..] {
                    *slot = strength;
                }
                return zones(0x21, &s);
            }
            Effect::Weapon { start, end, strength } => {
                let start = start.clamp(2, 7);
                let end = end.clamp(start + 1, 8);
                if strength == 0 {
                    out[0] = 0x05;
                } else {
                    let mask = (1u16 << start) | (1u16 << end);
                    out[0] = 0x25;
                    out[1..3].copy_from_slice(&mask.to_le_bytes());
                    out[3] = (strength.min(8) - 1) & 7;
                }
            }
            Effect::Vibration { position, amplitude, frequency } => {
                if frequency == 0 {
                    out[0] = 0x05;
                } else {
                    let mut s = [0u8; 10];
                    for slot in &mut s[usize::from(position.min(9))..] {
                        *slot = amplitude;
                    }
                    out = zones(0x26, &s);
                    if out[0] == 0x26 {
                        out[9] = frequency;
                    }
                }
            }
            Effect::MultiFeedback(z) => return zones(0x21, &z),
            Effect::Slope { start, end, start_strength, end_strength } => {
                let start = start.min(8);
                let end = end.clamp(start + 1, 9);
                let slope = (f32::from(end_strength) - f32::from(start_strength)) / f32::from(end - start);
                let mut s = [0u8; 10];
                for (i, slot) in s.iter_mut().enumerate() {
                    if i >= usize::from(start) {
                        *slot = if i <= usize::from(end) {
                            (f32::from(start_strength) + slope * (i - usize::from(start)) as f32).round().clamp(0.0, 8.0) as u8
                        } else {
                            end_strength
                        };
                    }
                }
                return zones(0x21, &s);
            }
            Effect::MultiVibration { frequency, amplitudes } => {
                if frequency == 0 {
                    out[0] = 0x05;
                } else {
                    out = zones(0x26, &amplitudes);
                    if out[0] == 0x26 {
                        out[9] = frequency;
                    }
                }
            }
        }
        out
    }
}

/// Ten zone strengths (0 none, 1-8 a force) in the DualSense's multi-position form; all zero is
/// Off.
fn zones(mode: u8, strengths: &[u8; 10]) -> playstation::Trigger {
    let mut out = [0u8; 11];
    let mut active = 0u16;
    let mut force = 0u32;
    for (i, &raw) in strengths.iter().enumerate() {
        if raw > 0 {
            active |= 1u16 << i;
            force |= u32::from((raw.min(8) - 1) & 7) << (3 * i);
        }
    }
    if active == 0 {
        out[0] = 0x05;
        return out;
    }
    out[0] = mode;
    out[1..3].copy_from_slice(&active.to_le_bytes());
    out[3..7].copy_from_slice(&force.to_le_bytes());
    out
}

/// The PS5 pad's two trigger records (L2, R2) and what was last sent.
struct State {
    records: [Option<Effect>; 2],
    /// A trigger effect was written since the last send.
    dirty: bool,
    sent: [Option<Effect>; 2],
}

/// What one effect of the list asks for.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    Nothing,
    Trigger,
    LightBar([u8; 3]),
}

impl State {
    /// One effect of the list: `fields` are the 24 bytes after its vtable (target, then values).
    fn apply(&mut self, kind: i32, fields: &[u8; 24]) -> Asked {
        let target = u32::from_le_bytes([fields[0], fields[1], fields[2], fields[3]]);
        let v = &fields[8..];
        if target == 4 {
            return match kind {
                1 => Asked::LightBar([v[0], v[1], v[2]]),
                2 => Asked::LightBar(LIGHT_BAR_DEFAULT),
                _ => Asked::Nothing,
            };
        }
        let trigger = match target {
            2 => 0,
            3 => 1,
            _ => return Asked::Nothing,
        };
        let mut ten = [0u8; 10];
        ten.copy_from_slice(&v[..10]);
        let effect = match kind {
            2 => Effect::Off,
            3 => Effect::Feedback { position: v[0], strength: v[1] },
            4 => Effect::Weapon { start: v[0], end: v[1], strength: v[2] },
            5 => Effect::Vibration { position: v[0], amplitude: v[1], frequency: v[2] },
            7 => Effect::MultiFeedback(ten),
            8 => Effect::Slope { start: v[0], end: v[1], start_strength: v[2], end_strength: v[3] },
            9 => {
                let mut amplitudes = [0u8; 10];
                amplitudes.copy_from_slice(&v[1..11]);
                Effect::MultiVibration { frequency: v[0], amplitudes }
            }
            _ => return Asked::Nothing,
        };
        self.records[trigger] = Some(effect);
        self.dirty = true;
        Asked::Trigger
    }

    /// Both records, as the PS5 pad update sends them when a trigger effect came in (one never
    /// written goes out as Off). `None` when nothing came in, or when the PS5 would have had
    /// the call refused (a record out of range): both triggers then stay as they were.
    fn send(&mut self) -> Option<[Effect; 2]> {
        if !std::mem::take(&mut self.dirty) || !self.records.iter().flatten().all(Effect::in_range) {
            return None;
        }
        let both = self.records.map(|r| r.unwrap_or(Effect::Off));
        self.sent = both.map(Some);
        Some(both)
    }
}

extern "win64" fn hook(pad: usize, list: *const EffectList) {
    // SAFETY: the title passes its effect list; each item is an object whose vtable[1] returns
    // its kind, followed by at least 24 bytes of fields (mythical - larp, Series 1.0.2.1).
    unsafe {
        let list_ok = list.as_ref().filter(|l| !l.items.is_null() && l.count > 0 && l.count < 256);
        if let Some(list) = list_ok {
            let log = LOG.load(Ordering::Relaxed);
            let mut light_bar = None;
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let before = state.records;
            for i in 0..list.count as usize {
                let effect = *list.items.add(i);
                if effect.is_null() {
                    continue;
                }
                let table = *(effect as *const *const usize);
                if table.is_null() {
                    continue;
                }
                let get_kind: EffectKind = std::mem::transmute(*table.add(1));
                let kind = get_kind(effect);
                let mut fields = [0u8; 24];
                std::ptr::copy_nonoverlapping(effect.add(8), fields.as_mut_ptr(), 24);
                if let Asked::LightBar(rgb) = state.apply(kind, &fields) {
                    light_bar = Some(rgb);
                }
            }
            let sent = state.send();
            if log && state.records != before {
                eprintln!("nativ64: pad effects: L2 {:?}, R2 {:?}{}", state.records[0], state.records[1],
                    if sent.is_none() { " (out of the PS5's range: both triggers kept)" } else { "" });
            }
            drop(state);
            if let Some([left, right]) = sent {
                playstation::set_title_triggers(Triggers { left: left.encode(), right: right.encode() });
            }
            if let Some(rgb) = light_bar {
                playstation::set_title_lightbar(rgb);
            }
        }
        let original = ORIGINAL.load(Ordering::Acquire);
        if original != 0 {
            let original: Handler = std::mem::transmute(original);
            original(pad, list);
        }
    }
}

/// Points the title's effect-list slot at [`hook`] when it holds the stock handler, and turns
/// the DualSense's trigger effects on from the title. The patcher's image must be the title's,
/// checked as Series 1.0.2.1 by the caller.
pub fn place(p: &mut Patcher) -> Result<&'static str, String> {
    if std::env::var("NATIV64_DS_TRIGGERS").as_deref() == Ok("0") {
        return Err("NATIV64_DS_TRIGGERS=0".into());
    }
    LOG.store(std::env::var("NATIV64_PAD_EFFECTS_LOG").as_deref() == Ok("1"), Ordering::Relaxed);
    let stock = p.base().checked_add(HANDLER).ok_or("image base overflows")?;
    let ours = hook as *const () as u64;
    let set = PatchSet {
        name: "pad-effects".into(),
        patches: vec![Patch::new("pad-effects.vtable-slot", SLOT, &stock.to_le_bytes(), &ours.to_le_bytes())],
    };
    ORIGINAL.store(stock as usize, Ordering::Release);
    if let Err(why) = p.apply(&set) {
        ORIGINAL.store(0, Ordering::Release);
        return Err(why.to_string());
    }
    playstation::start_triggers(playstation::TriggerSource::Title);
    Ok("the title's trigger effects and light bar go to a DualSense")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(bytes: &[u8]) -> [u8; 24] {
        let mut f = [0u8; 24];
        f[..bytes.len()].copy_from_slice(bytes);
        f
    }

    fn state() -> State {
        State { records: [None, None], dirty: false, sent: [None, None] }
    }

    #[test]
    fn decodes_the_light_bar_and_a_weapon() {
        let mut s = state();
        assert_eq!(s.apply(1, &fields(&[4, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0x10, 0x20])), Asked::LightBar([0xFF, 0x10, 0x20]));
        assert_eq!(s.apply(2, &fields(&[4])), Asked::LightBar(LIGHT_BAR_DEFAULT));
        assert_eq!(s.apply(4, &fields(&[3, 0, 0, 0, 0, 0, 0, 0, 2, 6, 3])), Asked::Trigger);
        assert_eq!(s.send(), Some([Effect::Off, Effect::Weapon { start: 2, end: 6, strength: 3 }]));
        assert_eq!(s.send(), None, "nothing new: nothing sent");
    }

    #[test]
    fn out_of_range_keeps_both_triggers_until_in_range() {
        let mut s = state();
        let multi = |s: &mut State, target: u8, z: [u8; 10]| {
            let mut f = vec![target, 0, 0, 0, 0, 0, 0, 0];
            f.extend_from_slice(&z);
            s.apply(7, &fields(&f));
        };
        multi(&mut s, 2, [1; 10]);
        multi(&mut s, 3, [0, 0, 5, 5, 9, 9, 9, 9, 9, 9]);
        assert_eq!(s.send(), None);
        s.apply(2, &fields(&[3]));
        assert_eq!(s.send(), Some([Effect::MultiFeedback([1; 10]), Effect::Off]));
    }

    #[test]
    fn encodes_as_mythical_larp_does() {
        assert_eq!(Effect::Off.encode()[0], 0x05);
        let w = Effect::Weapon { start: 2, end: 6, strength: 3 }.encode();
        assert_eq!(&w[..4], &[0x25, 0x44, 0x00, 0x02]);
        let f = Effect::Feedback { position: 5, strength: 8 }.encode();
        assert_eq!(f[0], 0x21);
        assert_eq!(u16::from_le_bytes([f[1], f[2]]), 0b11_1110_0000);
        let v = Effect::Vibration { position: 0, amplitude: 4, frequency: 40 }.encode();
        assert_eq!((v[0], v[9]), (0x26, 40));
        assert_eq!(Effect::MultiFeedback([0; 10]).encode()[0], 0x05, "no zone: off");
        assert_eq!(Effect::Weapon { start: 2, end: 6, strength: 0 }.encode()[0], 0x05);
    }

    #[test]
    fn ranges_match_the_pad_api() {
        assert!(Effect::Feedback { position: 9, strength: 8 }.in_range());
        assert!(!Effect::Feedback { position: 10, strength: 8 }.in_range());
        assert!(!Effect::Weapon { start: 1, end: 8, strength: 4 }.in_range());
        assert!(!Effect::Slope { start: 0, end: 9, start_strength: 0, end_strength: 8 }.in_range());
        assert!(!Effect::MultiVibration { frequency: 30, amplitudes: [9; 10] }.in_range());
    }
}
