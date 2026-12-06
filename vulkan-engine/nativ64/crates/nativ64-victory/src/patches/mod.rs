//! Changes to the title's image in memory, each behind a switch that is off by default (the
//! owner allowed patching the title on 2026-11-28). The tables are ported from VIctory-NVIDIA
//! pull requests and its forks (GPL-3.0-or-later); the mechanism is nativ64's
//! (`nativ64::image_patch`: the loader calls [`provider`]'s function once, after the image is
//! mapped, relocated and bound and before any title code runs). The file on disk is never
//! changed.
//!
//! Every patch names the bytes it expects (the title's executable 1.0.2.1 for Xbox Series,
//! whose addresses upstream's are) and is refused, with its whole set, where they differ.
//! With no switch set, [`provide`] asks for nothing and no byte of the image changes.
//!
//! The switches (read once, at the first [`Switches::get`]):
//! - The scene ([`scene`]), one choice: `VICTORY_NATIVE_1440P=1` (a 2560x1440 output with
//!   its scene at 2560x1440), `VICTORY_RENDER_1080P=1` (the same output, a 1920x1080 scene),
//!   `VICTORY_RENDER_720P=1` (a 1280x720 scene), the smallest asked for winning; else
//!   `VICTORY_NATIVE_4K=1` (the 3840x2160 output with a 3840x2160 scene and the title's
//!   memory budgets for it, `VICTORY_RT_HEAP_MB` and `VICTORY_SCENE_POOL_MB` overriding
//!   them). Series X only. The interface follows the 1440p output on its own (Series S's way
//!   of laying it out, PR #541).
//! - The upscaler: `VICTORY_RENDERER_TEMPORAL=1`, the title's own temporal pass where it
//!   would take its FidelityFX path (Series S).
//! - The frame rate the title is told: `VICTORY_TITLE_FPS=<1..1000>`, or `clock` for the one
//!   our frame clock ticks at ([`pacing`]).
//! - `VICTORY_IMAGE_HOLD=<name>=<offset>:<bytes>=<value>,...`: words of the title's data held
//!   at given values ([`hold`]).
//! - `VICTORY_TITLE_PATCH=<offset>:<old hex>:<new hex>,...`: patches of one's own, for
//!   experiments.
//! - `VICTORY_WATCHDOG=0`: the title's hang detector never raises its report ([`watchdog`]).
//!   It hides real hangs: for diagnosis and slow runs only.
//! - `VICTORY_PORT_DESCRIPTORS=1` (and `VICTORY_PORT_COPIES=1`): the title's descriptor record
//!   stores (and table copiers) tell the renderer which slots they wrote ([`descriptors`]).
//! - `NATIV64_PROBE_TEXTURES=1`: a log line for every texture the title's own code makes or
//!   swizzles, with its memory and mip count ([`texprobe`]). Log only: the title runs as before.

pub mod descriptors;
pub mod hold;
pub mod pacing;
pub mod scene;
pub mod texprobe;
pub mod watchdog;

use nativ64::image_patch::{Hold, Patch, PatchSet, Patcher, Provider};
use std::sync::OnceLock;

/// What the switches ask for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Switches {
    pub scene: Option<scene::Scene>,
    /// `VICTORY_RT_HEAP_MB`, `VICTORY_SCENE_POOL_MB` (with [`scene::Scene::Native4k`]).
    pub rt_heap_mb: Option<u64>,
    pub scene_pool_mb: Option<u32>,
    pub temporal: bool,
    pub title_fps: Option<u32>,
    pub holds: Vec<Hold>,
    pub own: Vec<Patch>,
    pub watchdog_off: bool,
    /// `VICTORY_PORT_DESCRIPTORS=1`, `VICTORY_PORT_COPIES=1`.
    pub descriptors: bool,
    pub copies: bool,
    /// `NATIV64_PROBE_TEXTURES=1`.
    pub probe_textures: bool,
    /// Said at the start: switches that were set but not taken, and why.
    pub notes: Vec<String>,
}

impl Switches {
    /// The process's switches, read once from the environment.
    pub fn get() -> &'static Switches {
        static SWITCHES: OnceLock<Switches> = OnceLock::new();
        SWITCHES.get_or_init(|| Switches::from(&|name| std::env::var(name).ok()))
    }

    /// The switches `var` gives (a variable's value, `None` when unset).
    pub fn from(var: &dyn Fn(&str) -> Option<String>) -> Switches {
        let mut notes = Vec::new();
        let on = |name: &str| var(name).is_some_and(|v| v.trim() == "1");
        let scene = scene::Scene::asked(&on);
        let number = |name: &str, notes: &mut Vec<String>| -> Option<u64> {
            let v = var(name)?;
            let n = v.trim().parse().ok();
            if n.is_none() {
                notes.push(format!("{name}={v}: not a number, left out"));
            }
            n
        };
        let rt_heap_mb = number("VICTORY_RT_HEAP_MB", &mut notes);
        let scene_pool_mb = number("VICTORY_SCENE_POOL_MB", &mut notes).map(|n| n.min(u64::from(u32::MAX)) as u32);
        let title_fps = var("VICTORY_TITLE_FPS").and_then(|v| match pacing::asked(&v, var) {
            Ok(rate) => rate,
            Err(e) => {
                notes.push(format!("VICTORY_TITLE_FPS={v}: {e}"));
                None
            }
        });
        let holds = var("VICTORY_IMAGE_HOLD").map_or_else(Vec::new, |v| {
            let (holds, bad) = hold::parse(&v);
            notes.extend(bad.into_iter().map(|b| format!("VICTORY_IMAGE_HOLD: {b}: not name=offset:bytes=value, left out")));
            holds
        });
        let own = var("VICTORY_TITLE_PATCH").map_or_else(Vec::new, |v| {
            let (own, bad) = own_patches(&v);
            notes.extend(bad.into_iter().map(|b| format!("VICTORY_TITLE_PATCH: {b}: not offset:old:new of the same length, left out")));
            own
        });
        Switches {
            scene,
            rt_heap_mb,
            scene_pool_mb,
            temporal: on("VICTORY_RENDERER_TEMPORAL"),
            title_fps,
            holds,
            own,
            watchdog_off: var("VICTORY_WATCHDOG").is_some_and(|v| v.trim() == "0"),
            descriptors: on("VICTORY_PORT_DESCRIPTORS"),
            copies: on("VICTORY_PORT_COPIES"),
            probe_textures: on("NATIV64_PROBE_TEXTURES"),
            notes,
        }
    }

    /// Whether anything is asked of the image.
    pub fn any(&self) -> bool {
        self.scene.is_some()
            || self.temporal
            || self.title_fps.is_some()
            || !self.holds.is_empty()
            || !self.own.is_empty()
            || self.watchdog_off
            || self.descriptors
            || self.probe_textures
    }
}

/// `VICTORY_TITLE_PATCH`'s list: `<offset hex>:<old hex>:<new hex>`, comma separated; each
/// entry's old and new bytes of the same length. The entries taken, and those that are not.
pub fn own_patches(text: &str) -> (Vec<Patch>, Vec<String>) {
    let (mut taken, mut bad) = (Vec::new(), Vec::new());
    for one in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let parts: Vec<&str> = one.split(':').map(str::trim).collect();
        let parsed = (|| {
            let [at, old, new] = parts.as_slice() else { return None };
            let at = u32::from_str_radix(at.trim_start_matches("0x"), 16).ok()?;
            let (old, new) = (from_hex(old)?, from_hex(new)?);
            (!old.is_empty() && old.len() == new.len()).then(|| Patch::new(format!("own patch +{at:#x}"), at, &old, &new))
        })();
        match parsed {
            Some(p) => taken.push(p),
            None => bad.push(one.to_string()),
        }
    }
    (taken, bad)
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// `NATIV64_VICTORY_SETTINGS_DUMP=1`, `NATIV64_VICTORY_SETTINGS_SET=<offset>:<type>=<value>,...`:
/// the title's graphics settings object written to the log, and single fields of it set. A
/// diagnostic with switches of its own ([`settings::Asked`]): it changes nothing of the image.
pub mod settings;

/// The loader's provider: [`provide`] with this process's switches, then [`settings`]. The
/// texture probe's records, if it hooked anything, are read into the log from here on
/// ([`texprobe::start`]).
pub fn provider() -> Provider {
    Provider::new(|p| {
        let switches = Switches::get();
        // The descriptor ports report the title's record stores to the reference host's slot
        // tables (`victory_gpu::port_descriptors`), which the direct Vulkan host does not
        // have: refused there, counted and logged; the other patches apply to either host.
        #[cfg(feature = "direct-vulkan")]
        let direct;
        #[cfg(feature = "direct-vulkan")]
        let switches = if crate::host_choice() == Ok("vulkan") && (switches.descriptors || switches.copies) {
            let _ = victory_gpu::vulkan::unsupported_export("port-descriptors-patch");
            direct = Switches { descriptors: false, copies: false, ..switches.clone() };
            &direct
        } else {
            switches
        };
        if let Some(reader) = provide_all(switches, nativ64::console::current(), p) {
            texprobe::start(reader);
        }
        settings::provide(settings::Asked::get(), nativ64::console::current(), p);
    })
}

/// Asks `patcher` for what `switches` ask on the console `model`. Nothing without a switch.
/// (The texture probe's records are left unread: [`provider`] reads them, a test drains
/// [`texprobe::apply`]'s reader itself.)
pub fn provide(switches: &Switches, model: nativ64::console::Model, patcher: &mut Patcher) {
    let _ = provide_all(switches, model, patcher);
}

/// [`provide`]; the reader of the texture probe's records, if the probe hooked a site.
fn provide_all(switches: &Switches, model: nativ64::console::Model, patcher: &mut Patcher) -> Option<texprobe::Reader> {
    for note in &switches.notes {
        eprintln!("nativ64-victory: {note}");
    }
    if !switches.any() {
        return None;
    }
    if let Some(choice) = switches.scene {
        scene::apply(choice, switches, model, patcher);
    }
    if switches.temporal {
        if model != nativ64::console::Model::SeriesS {
            eprintln!(
                "nativ64-victory: VICTORY_RENDERER_TEMPORAL=1 on {}: the title takes its own temporal pass there already",
                model.name()
            );
        }
        let _ = patcher.apply(&scene::temporal_renderer());
    }
    if let Some(rate) = switches.title_fps {
        let _ = patcher.apply(&pacing::title_rate(rate));
    }
    for h in &switches.holds {
        patcher.hold(h.clone());
    }
    for p in &switches.own {
        let _ = patcher.apply(&PatchSet { name: "VICTORY_TITLE_PATCH".into(), patches: vec![p.clone()] });
    }
    if switches.watchdog_off {
        let _ = patcher.apply(&watchdog::off());
    }
    if switches.descriptors {
        descriptors::apply(switches.copies, patcher);
    } else if switches.copies {
        eprintln!("nativ64-victory: VICTORY_PORT_COPIES=1 without VICTORY_PORT_DESCRIPTORS=1: nothing hooked");
    }
    if switches.probe_textures {
        return texprobe::apply(patcher);
    }
    None
}

/// Before any thread exists (`crate::preinit`): what the renderer must know of a patch it
/// asks for. A 1440p output: `VICTORY_NATIVE_1440P=1` (the renderer's frontend viewport,
/// `draw.rs`), as upstream's runner sets it.
pub(crate) fn preinit() {
    if Switches::get().scene.is_some_and(scene::Scene::is_1440p) && std::env::var_os("VICTORY_NATIVE_1440P").is_none() {
        // SAFETY (of `set_var`): `preinit` runs in `main` before any other thread is started.
        std::env::set_var("VICTORY_NATIVE_1440P", "1");
    }
}

/// Every set the tables here can make (rooms at `room`, the image at `base`), for the tests
/// that check their expected bytes.
pub fn every_set(base: u64, room: u64) -> Vec<PatchSet> {
    let mut sets = scene::all_sets(base, room);
    sets.push(pacing::title_rate(60));
    sets.push(watchdog::off());
    sets.extend(descriptors::hooks(base, room, 0, 0, true).into_iter().map(|h| h.set));
    sets.extend(texprobe::hooks(base, room, 0).into_iter().map(|h| h.set));
    sets
}

/// `jmp rel32` at absolute `at` to `to`, if it reaches.
pub fn jump(at: u64, to: u64) -> Option<[u8; 5]> {
    let rel = i32::try_from(to as i64 - (at as i64 + 5)).ok()?;
    let [a, b, c, d] = rel.to_le_bytes();
    Some([0xe9, a, b, c, d])
}

/// The displacement from the end of an instruction at `end` to `to` (absolute or both image
/// offsets), if it reaches.
pub fn rel32(end: u64, to: u64) -> Option<[u8; 4]> {
    i32::try_from(to as i64 - end as i64).ok().map(i32::to_le_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_list(list: &[(&str, &str)]) -> Switches {
        let list: Vec<(String, String)> = list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        Switches::from(&move |name| list.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()))
    }

    #[test]
    fn nothing_is_asked_without_a_switch() {
        let none = from_list(&[]);
        assert_eq!(none, Switches::default());
        assert!(!none.any());
        // values that ask for nothing
        let off = from_list(&[
            ("VICTORY_NATIVE_1440P", "0"),
            ("VICTORY_RENDERER_TEMPORAL", "0"),
            ("VICTORY_WATCHDOG", "1"),
            ("VICTORY_TITLE_FPS", "off"),
            ("VICTORY_RT_HEAP_MB", "8000"),
            ("NATIV64_PROBE_TEXTURES", "0"),
        ]);
        assert!(!off.any(), "{off:?}");
        let probe = from_list(&[("NATIV64_PROBE_TEXTURES", "1")]);
        assert!(probe.any() && probe.probe_textures);
        assert_eq!(Switches { probe_textures: false, ..probe }, Switches::default());
    }

    #[test]
    fn own_patches_are_read_and_checked() {
        let (taken, bad) = own_patches("7e93f0:4883ec28803d:b806000000c3, 0x10:90:cc, 20:9090:90, x:1:2,");
        assert_eq!(taken.len(), 2);
        assert_eq!((taken[0].rva, taken[0].expect.as_slice(), taken[0].write.as_slice()), (0x7e93f0, &[0x48, 0x83, 0xec, 0x28, 0x80, 0x3d][..], &[0xb8, 6, 0, 0, 0, 0xc3][..]));
        assert_eq!(taken[1].rva, 0x10);
        assert_eq!(bad, ["20:9090:90", "x:1:2"]);
    }

    #[test]
    fn jumps_and_displacements() {
        assert_eq!(jump(0x1000, 0x1005), Some([0xe9, 0, 0, 0, 0]));
        assert_eq!(jump(0x1005, 0x1000), Some([0xe9, 0xf6, 0xff, 0xff, 0xff]));
        assert_eq!(jump(0, 1 << 33), None);
        assert_eq!(rel32(0x10, 0x8), Some((-8i32).to_le_bytes()));
    }
}
