//! GI probe budgets follow frame time (port plan item 2b, after the shared C++ port's
//! `gi-probes-cadence-follows-time`).
//!
//! The world-space GI probes refresh a fixed number of probes per frame (256 gathered and 256
//! shaded, with a 64-frame minimum age), so at 60 fps the title gathers and shades twice the
//! probes per second it does on the console. Each frame, right after
//! `CIndirectLightProbes_UpdateFrameState` (the call at RVA 0x2299e6), this scales the primary
//! and irradiance-cache budget blocks by the smoothed unscaled frame time so they refresh at
//! 36 Hz or more of real time: at 36 fps or less they are the title's own values. Probes the
//! title marks urgent (new ones, camera cuts) still bypass the budget in its scheduler shaders.
//! If the title reloads its visual settings, the new values become the base.
//! `NATIV64_GI_CADENCE=0` leaves the budgets alone.

use std::sync::Mutex;

use nativ64::image_patch::{PatchSet, Patcher, Regs};
use std::sync::atomic::{AtomicU64, Ordering};

/// `call CIndirectDiffuseLighting_UpdateFrameState`, right after the probes' frame update.
const SITE: u32 = 0x0022_99eb;
const DIFFUSE_UPDATE: u32 = 0x0022_a3b0;
/// `g_CIndirectLightProbes_FrameActive`, written by the probes' frame update.
const FRAME_ACTIVE: u32 = 0x0876_d283;
/// The unscaled game timer; its frame delta in seconds is at +0x0c.
const UNSCALED_TIMER: u32 = 0x0a94_3768;
const TIMER_DT: u32 = 0x0c;
/// Budget blocks: max gather, max shade, min gather age, min shade age, age step max.
const PRIMARY: u32 = 0x06b4_dd80;
const IRRADIANCE_CACHE: u32 = 0x06b4_de0c;

static BASE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
#[repr(C)]
struct Budgets {
    max_gather: u32,
    max_shade: u32,
    min_gather_age: u32,
    min_shade_age: u32,
    age_step_max: u32,
}

#[derive(Default)]
struct Track {
    base: Option<Budgets>,
    written: Budgets,
}

impl Track {
    /// The block to write given what is there now: the title's own values scaled.
    fn next(&mut self, now: Budgets, scale: f32) -> Budgets {
        let base = match self.base {
            Some(base) if now == self.written => base,
            _ => now,
        };
        self.base = Some(base);
        let out = if scale < 0.999 {
            Budgets {
                max_gather: probes(base.max_gather, scale),
                max_shade: probes(base.max_shade, scale),
                min_gather_age: min_age(base.min_gather_age, scale),
                min_shade_age: min_age(base.min_shade_age, scale),
                age_step_max: age_step(base.age_step_max, scale),
            }
        } else {
            base
        };
        self.written = out;
        out
    }
}

/// A per-frame probe budget scaled down, never under 32 (or the base, if less).
fn probes(base: u32, scale: f32) -> u32 {
    if base == 0 {
        return 0;
    }
    let scaled = (f64::from(base) * f64::from(scale)).round() as u32;
    scaled.clamp(base.min(32), base)
}

/// A minimum age scaled up, never over 208 (the shaders divide by 255 - age).
fn min_age(base: u32, scale: f32) -> u32 {
    if base == 0 {
        return 0;
    }
    let scaled = (f64::from(base) / f64::from(scale)).round() as u32;
    scaled.clamp(base, base.max(208))
}

/// The age step scaled down a little, never under 2, so urgent and calm probes stay apart.
fn age_step(base: u32, scale: f32) -> u32 {
    if base <= 1 {
        return base;
    }
    let s = (scale * 1.6).clamp(0.75, 1.0);
    let scaled = (f64::from(base) * f64::from(s)).round() as u32;
    scaled.clamp(base.min(2), base)
}

struct Cadence {
    ema_dt: f32,
    primary: Track,
    cache: Track,
}

const CONSOLE_DT: f32 = 1.0 / 30.0;

impl Cadence {
    const fn new() -> Self {
        Cadence {
            ema_dt: CONSOLE_DT,
            primary: Track { base: None, written: ZERO },
            cache: Track { base: None, written: ZERO },
        }
    }

    /// The budget scale for this frame: 1 at 36 fps or less, down to 0.25.
    fn scale(&mut self, dt: f32, active: bool) -> f32 {
        const MIN_DT: f32 = 1.0 / 240.0;
        const MAX_DT: f32 = 1.0 / 15.0;
        const STALL: f32 = 0.25;
        const ALPHA: f32 = 0.125;
        const TARGET_HZ: f32 = 36.0;
        if !active || !dt.is_finite() || dt <= 0.0 || dt > STALL {
            self.ema_dt = CONSOLE_DT;
        } else {
            self.ema_dt = self.ema_dt * (1.0 - ALPHA) + dt.clamp(MIN_DT, MAX_DT) * ALPHA;
        }
        (self.ema_dt * TARGET_HZ).clamp(0.25, 1.0)
    }
}

const ZERO: Budgets = Budgets {
    max_gather: 0,
    max_shade: 0,
    min_gather_age: 0,
    min_shade_age: 0,
    age_step_max: 0,
};

static CADENCE: Mutex<Cadence> = Mutex::new(Cadence::new());

fn on(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

unsafe extern "win64" fn budgets(_regs: *mut Regs) {
    let base = BASE.load(Ordering::Relaxed) as usize;
    let at = |rva: u32| base + rva as usize;
    let mut guard = CADENCE.lock().unwrap_or_else(|e| e.into_inner());
    let c = &mut *guard;
    unsafe {
        let dt = ((at(UNSCALED_TIMER) + TIMER_DT as usize) as *const f32).read_unaligned();
        let active = *(at(FRAME_ACTIVE) as *const u8) != 0;
        let scale = c.scale(dt, active);
        for (rva, track) in [(PRIMARY, &mut c.primary), (IRRADIANCE_CACHE, &mut c.cache)] {
            let block = at(rva) as *mut Budgets;
            let out = track.next(block.read_unaligned(), scale);
            block.write_unaligned(out);
        }
    }
}

pub(super) fn install(p: &mut Patcher, reviewed: bool) -> Result<(), String> {
    if !reviewed {
        return Err("source PE SHA-256 does not match 1.0.2.1".into());
    }
    if !on(std::env::var("NATIV64_GI_CADENCE").ok().as_deref()) {
        return Err("NATIV64_GI_CADENCE=0".into());
    }
    BASE.store(p.base(), Ordering::Relaxed);
    let patch = p.redirect_call("gi probe cadence", SITE, DIFFUSE_UPDATE, budgets).ok_or("no room for the thunk")?;
    p.apply(&PatchSet {
        name: "gi_cadence".into(),
        patches: vec![patch],
    })
    .map_err(|why| why.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STOCK: Budgets = Budgets {
        max_gather: 256,
        max_shade: 256,
        min_gather_age: 64,
        min_shade_age: 64,
        age_step_max: 4,
    };

    fn settle(c: &mut Cadence, dt: f32) -> f32 {
        let mut s = 1.0;
        for _ in 0..200 {
            s = c.scale(dt, true);
        }
        s
    }

    #[test]
    fn at_36_fps_or_less_the_budgets_are_the_titles() {
        for fps in [20.0, 30.0, 36.0] {
            let mut c = Cadence::new();
            let s = settle(&mut c, 1.0 / fps);
            assert!(s >= 0.999, "{fps}: {s}");
            assert_eq!(c.primary.next(STOCK, s), STOCK);
        }
    }

    #[test]
    fn faster_frames_refresh_at_least_36_hz_of_real_time() {
        for fps in [60.0f32, 90.0, 120.0, 144.0] {
            let mut c = Cadence::new();
            let s = settle(&mut c, 1.0 / fps);
            let out = c.primary.next(STOCK, s);
            let per_second = out.max_gather as f32 * fps;
            assert!(per_second >= 256.0 * 36.0 * 0.98, "{fps}: {per_second}");
            assert!(out.max_gather < 256, "{fps}");
            assert!(out.min_gather_age <= 208 && out.min_gather_age >= 64, "{fps}");
            assert!(out.age_step_max >= 2, "{fps}");
        }
    }

    #[test]
    fn a_stall_or_inactive_frame_restores_the_titles_budgets() {
        let mut c = Cadence::new();
        settle(&mut c, 1.0 / 120.0);
        assert_eq!(c.scale(0.5, true), 1.0);
        settle(&mut c, 1.0 / 120.0);
        assert!(c.scale(1.0 / 120.0, false) >= 0.999);
        assert!(c.scale(f32::NAN, true) >= 0.999);
    }

    #[test]
    fn a_settings_reload_becomes_the_new_base() {
        let mut t = Track::default();
        let out = t.next(STOCK, 0.5);
        assert_eq!(out.max_gather, 128);
        // The block still holds what we wrote: the base is kept.
        assert_eq!(t.next(out, 0.5), out);
        // The title wrote new values: they are the base now.
        let reloaded = Budgets { max_gather: 512, ..STOCK };
        assert_eq!(t.next(reloaded, 0.5).max_gather, 256);
        assert_eq!(t.next(t.written, 1.0), reloaded);
    }

    #[test]
    fn scaling_keeps_its_floors_and_ceilings() {
        assert_eq!(probes(256, 0.01), 32);
        assert_eq!(probes(16, 0.25), 16);
        assert_eq!(probes(0, 0.5), 0);
        assert_eq!(min_age(64, 0.25), 208);
        assert_eq!(min_age(230, 0.5), 230);
        assert_eq!(age_step(4, 0.25), 3);
        assert_eq!(age_step(4, 0.6), 4, "60 fps");
        assert_eq!(age_step(1, 0.25), 1);
    }

    #[test]
    #[ignore = "reads the title's executable: cargo test -- --ignored"]
    fn the_site_calls_the_diffuse_update_after_the_probes() {
        let path = std::env::var_os("NATIV64_TITLE_EXE").filter(|p| !p.is_empty()).unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../title.exe").into()
        });
        let data = std::fs::read(path).expect("the title's executable");
        let pe = nativ64_loader::Pe::parse(&data).unwrap();
        let at = |rva: u32, len: usize| -> &[u8] {
            let s = pe
                .sections
                .iter()
                .find(|s| rva >= s.virtual_address && rva + len as u32 <= s.virtual_address + s.raw_size)
                .unwrap();
            let o = (s.raw_offset + rva - s.virtual_address) as usize;
            &data[o..o + len]
        };
        let base = 0x1_4000_0000u64;
        let a = |rva: u32| base + u64::from(rva);
        assert!(nativ64::image_patch::is_call_to(at(SITE - 5, 5), a(SITE - 5), a(0x0022_cba0)), "probes update first");
        assert!(nativ64::image_patch::is_call_to(at(SITE, 5), a(SITE), a(DIFFUSE_UPDATE)));
        // The probes' update stores the frame-active byte (mov [rip+..], al at 0x22cbed).
        let store = at(0x0022_cbed, 6);
        assert_eq!(&store[..2], [0x88, 0x05]);
        let rel = i32::from_le_bytes(store[2..6].try_into().unwrap());
        assert_eq!((0x0022_cbf3i64 + i64::from(rel)) as u32, FRAME_ACTIVE);
        // The schedulers read the budget blocks (mov eax, [rip+..] at 0x358a94a and 0x3577032).
        for (site, block) in [(0x0358_a94a, PRIMARY), (0x0357_7032, IRRADIANCE_CACHE)] {
            let load = at(site, 6);
            assert_eq!(&load[..2], [0x8b, 0x05], "{site:#x}");
            let rel = i32::from_le_bytes(load[2..6].try_into().unwrap());
            assert_eq!((i64::from(site) + 6 + i64::from(rel)) as u32, block, "{site:#x}");
        }
        // The timer is updated through `lea rcx, [rip+..]` at 0x222678a.
        let lea = at(0x0222_678a, 7);
        assert_eq!(&lea[..3], [0x48, 0x8d, 0x0d]);
        let rel = i32::from_le_bytes(lea[3..7].try_into().unwrap());
        assert_eq!((0x0222_6791i64 + i64::from(rel)) as u32, UNSCALED_TIMER);
    }
}
