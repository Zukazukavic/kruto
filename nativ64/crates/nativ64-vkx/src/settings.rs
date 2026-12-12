//! A vkx run's settings come from nativ64's launcher alone: its environment (the launcher's
//! switches.toml, composed into the run's environment) becomes the device's start config and the
//! observation rules' switches here. vkx's own `GFX_*` environment stays unread (`read_env` off);
//! vkx's compiled-in defaults apply only where nativ64 has no setting.
//!
//! What maps (the launcher's variable, then vkx's counterpart):
//! - `LARP_UPSCALER` `dlss` with `LARP_UPSCALER_SCALE`: DLSS super resolution, its mode from the
//!   scale (1 DLAA, 2/3 quality, 0.58 balanced, 0.5 performance, 1/3 ultra performance; the
//!   nearest mode for another number; quality when unset). `off`, `fsr` and `fsr4`: no host
//!   upscaler, so the game's own (FSR 3 in the title) runs.
//! - `LARP_DLSS_PRESET`: the render preset (A..O are NGX's 1..15, `0` and unset its default).
//! - `LARP_DLSS_PATH`: the NGX model folder ([`crate::device::dlss_model_dir`] reads it).
//! - `LARP_RESOLUTION`: the native display mode at that size (the display-size rules), and at an
//!   ultrawide size the ultrawide layout, its HUD centred in 16:9 (`LARP_HUD_PLACEMENT` unset or
//!   `centered`; `screen edges` has no counterpart: centred, with a note).
//! - `NATIV64_WINDOW` and `NATIV64_WINDOW_SIZE`: fullscreen, or the window's size.
//! - `NATIV64_OUTPUT`: the screen to open on by connector name, full screen there (over both).
//! - `NATIV64_GPU`: the Vulkan device to run on (a part of its name: the launcher's card identity).
//! - vkx's own, `NATIV64_VKX_*` (the launcher's "vkx (experimental)" section): the graphics
//!   preset, DLSS frame generation, ray reconstruction, neural rendering and its DLL, the GPU
//!   memory checking mode.
//! - `NATIV64_VKX_PIPELINE_CACHE`: the folder of vkx's pipeline caches (the driver's
//!   `vk_pipeline_cache.bin`, the pipeline binaries `pipelines.bin.*`, `samplers.bin`); `off`
//!   for none. Unset: `$XDG_CACHE_HOME/nativ64/vkx-pipelines`, else `~/.cache/nativ64/vkx-pipelines`.
//!
//! - `LARP_FRAME_RATE`: their `--fps-limit` (vkx.h 0.17): the preset's frame-rate limit, Reflex's
//!   pacing interval without frame generation, and above 30 their timing rules (the game clock's
//!   carried milliseconds, the motion, AI, rope, water and GI steps that follow time).
//! - `NATIV64_VKX_FOV`, `NATIV64_VKX_FOV_SCALE`: their `--fov`, `--fov-scale` (the camera hook).
//!   The camera hook is on with the ultrawide layout, a FOV setting, DLSS ray reconstruction or
//!   frame generation, as their main decides.
//! - The game's own settings on top of the preset ([`PRESET_FIELDS`], `NATIV64_VKX_GI_QUALITY` ...
//!   `NATIV64_VKX_LOD_SCALE`): their `--gi-quality` ... `--lod-scale`.
//!
//! - `NATIV64_VKX_HUD` (`off`, `fps`, `frame`, `full`) and `NATIV64_VKX_HUD_CORNER`
//!   (`top-left` ...): the performance overlay's level at the start and its corner (vkx.h 0.19);
//!   F9 on the window steps the level. `NATIV64_VKX_BUILD_NOTICE` `off`: no "Building shaders"
//!   line while the driver compiles (on by default).
//!
//! No counterpart (larp's only): `LARP_SHARPENING` (DLSS has no sharpening; the game's own
//! sharpen is `NATIV64_VKX_SHARPEN`), `LARP_NATIVE_RENDER` (vkx's native display mode renders
//! natively whenever it has a size), `LARP_HUD_SCALE`, `LARP_FRAME_GENERATION` and
//! `LARP_FRAME_GENERATOR` (larp's MVFG; vkx's frame generation is DLSS's). The launcher has no
//! Reflex setting: vkx's default (on) stays.

use crate::device::{BREADCRUMB_MODES, Dlss, HDR_MODES, HUD_CORNERS, HUD_LEVELS, Hud};
use crate::patches::Switches;
use std::ffi::{CString, c_char};

/// What a vkx run takes from the launcher's settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub device_name: Option<String>,
    pub fullscreen: bool,
    /// The screen to open on, full screen, by connector name (`HDMI-A-1`).
    pub output: Option<String>,
    /// The window's size (0: vkx's 1280 x 720).
    pub width: u32,
    pub height: u32,
    pub dlss: Dlss,
    /// DLSS gets the colour from before the transparent pass (smoke, dust, glass) and a
    /// reactive mask made from the difference (`NATIV64_VKX_DLSS_RR_PRETRANSP`; needs DLSS).
    pub rr_pretransp: bool,
    pub display: Option<(u32, u32)>,
    pub ultrawide: bool,
    /// Keep the interface in the display buffer instead of requesting a separate plane.
    pub interface_plane_off: bool,
    pub graphics_preset: Option<String>,
    pub checking: bool,
    /// GPU hang trace detail, in [`BREADCRUMB_MODES`] order.
    pub breadcrumbs: u32,
    /// F7 takes two frames' passes into a capture folder, the draws under the screen's centre one
    /// by one (`NATIV64_VKX_CAPTURE`, vkx.h 0.26).
    pub capture: bool,
    /// The shared port's built shaders (`<hash>.spv` and `.desc`, phase 2's override builder);
    /// None: every program goes through the translator.
    pub shader_overrides: Option<std::path::PathBuf>,
    /// The folder of vkx's pipeline caches ([`crate::device::claim_pipeline_cache`]); None: no
    /// cache, every pipeline built again at each start.
    pub pipeline_cache: Option<std::path::PathBuf>,
    /// The frame-rate limit (`LARP_FRAME_RATE`; 0: the game's own pacing).
    pub fps_limit: u32,
    /// The camera's vertical FOV in degrees (`NATIV64_VKX_FOV`; 0: the game's) and its
    /// multiplier in percent (`NATIV64_VKX_FOV_SCALE`; 0 or 100: unchanged).
    pub fov_deg: i32,
    pub fov_scale_pct: i32,
    /// The game's own settings on top of the preset ([`PRESET_FIELDS`]), in that order.
    pub preset_fields: Vec<(&'static str, String)>,
    /// The performance overlay and the shader-building line.
    pub hud: Hud,
    /// HDR10 output (`NATIV64_VKX_HDR`), an index of [`HDR_MODES`]: vkx.h's `VKX_HDR_*`.
    pub hdr: u32,
    /// What did not map, said once per run.
    pub notes: Vec<String>,
}

/// The game's settings a vkx run can set on top of its preset: (vkx's key, the launcher's
/// variable, the values it takes besides `preset`). Their `--gi-quality` ... `--lod-scale`.
pub const PRESET_FIELDS: [(&str, &str, &[&str]); 20] = {
    const LEVELS: &[&str] = &["low", "medium", "high", "ultra"];
    const ON_OFF: &[&str] = &["off", "on"];
    [
        ("gi_quality", "NATIV64_VKX_GI_QUALITY", LEVELS),
        ("shadow_quality", "NATIV64_VKX_SHADOW_QUALITY", LEVELS),
        ("rt_shadows", "NATIV64_VKX_RT_SHADOWS", &["off", "medium", "high", "ultra"]),
        ("reflection_quality", "NATIV64_VKX_REFLECTION_QUALITY", LEVELS),
        ("hair_quality", "NATIV64_VKX_HAIR_QUALITY", LEVELS),
        ("tessellation", "NATIV64_VKX_TESSELLATION", LEVELS),
        ("volumetrics_quality", "NATIV64_VKX_VOLUMETRICS_QUALITY", LEVELS),
        ("bvh_quality", "NATIV64_VKX_BVH_QUALITY", LEVELS),
        ("texture_quality", "NATIV64_VKX_TEXTURE_QUALITY", LEVELS),
        ("terrain_quality", "NATIV64_VKX_TERRAIN_QUALITY", LEVELS),
        ("tree_quality", "NATIV64_VKX_TREE_QUALITY", LEVELS),
        ("grass_quality", "NATIV64_VKX_GRASS_QUALITY", LEVELS),
        ("water_quality", "NATIV64_VKX_WATER_QUALITY", LEVELS),
        ("particle_quality", "NATIV64_VKX_PARTICLE_QUALITY", LEVELS),
        ("population_density", "NATIV64_VKX_POPULATION_DENSITY", LEVELS),
        ("ai_quality", "NATIV64_VKX_AI_QUALITY", LEVELS),
        ("physics_quality", "NATIV64_VKX_PHYSICS_QUALITY", LEVELS),
        ("motion_blur", "NATIV64_VKX_MOTION_BLUR", ON_OFF),
        ("sharpen", "NATIV64_VKX_SHARPEN", ON_OFF),
        ("lod_scale", "NATIV64_VKX_LOD_SCALE", &[]),
    ]
};

/// A whole number in `lo..=hi` from a setting; None (and a note) for anything else.
fn number_in(get: &impl Fn(&str) -> Option<String>, var: &str, lo: i64, hi: i64, notes: &mut Vec<String>) -> Option<i64> {
    let v = get(var)?;
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    match v.trim_end_matches('%').parse::<i64>() {
        Ok(n) if (lo..=hi).contains(&n) => Some(n),
        _ => {
            notes.push(format!("{var}={v}: not a whole number from {lo} to {hi}; left at the game's"));
            None
        }
    }
}

fn size(v: &str) -> Option<(u32, u32)> {
    let (w, h) = v.trim().split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

/// DLSS super resolution's mode for an upscaler scale (`LARP_UPSCALER_SCALE`).
fn sr_mode(scale: Option<&str>) -> (u32, Option<String>) {
    let Some(s) = scale.filter(|s| !s.is_empty()) else {
        return (2, None);
    };
    let Ok(f) = s.parse::<f64>() else {
        return (
            2,
            Some(format!(
                "LARP_UPSCALER_SCALE={s} is not a number: DLSS quality"
            )),
        );
    };
    // (scale, mode): DLAA, quality, balanced, performance, ultra performance.
    const MODES: [(f64, u32, &str); 5] = [
        (1.0, 1, "DLAA"),
        (2.0 / 3.0, 2, "quality"),
        (0.58, 3, "balanced"),
        (0.5, 4, "performance"),
        (1.0 / 3.0, 5, "ultra performance"),
    ];
    let (at, mode, name) = MODES
        .iter()
        .min_by(|a, b| (a.0 - f).abs().total_cmp(&(b.0 - f).abs()))
        .copied()
        .unwrap();
    let note = ((at - f).abs() > 0.01)
        .then(|| format!("LARP_UPSCALER_SCALE={s}: DLSS {name}, the nearest mode vkx has"));
    (mode, note)
}

fn preset(v: Option<&str>) -> u32 {
    match v.map(str::trim) {
        Some(p) if p.len() == 1 && ('A'..='O').contains(&p.chars().next().unwrap()) => {
            u32::from(p.as_bytes()[0] - b'A') + 1
        }
        _ => 0,
    }
}

fn ultrawide_size((w, h): (u32, u32)) -> bool {
    // Wider than 16:9 by a margin (their is_ultrawide_resolution decides at placement too).
    u64::from(w) * 9 > u64::from(h) * 16 + u64::from(h)
}

/// The settings of a vkx run from the environment the launcher composed.
pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Settings {
    from_env_at(get, None)
}

/// [`from_env`] for the runner at `exe`: with neural rendering on and no path set, the DLL is
/// looked for where [`crate::trust::dlssnr_candidates`] says.
pub fn from_env_at(
    get: impl Fn(&str) -> Option<String>,
    exe: Option<&std::path::Path>,
) -> Settings {
    let mut s = Settings::default();
    let on = |k: &str| get(k).is_some_and(|v| matches!(v.trim(), "on" | "1" | "yes"));
    s.device_name = get("NATIV64_GPU").filter(|v| !v.trim().is_empty());
    // Window.
    match get("NATIV64_WINDOW").as_deref().map(str::trim) {
        Some("fullscreen") => s.fullscreen = true,
        Some(w) if w.starts_with("windowed:") => {
            if let Some((x, y)) = size(&w["windowed:".len()..]) {
                (s.width, s.height) = (x, y);
            }
        }
        Some("windowed") => (s.width, s.height) = (1920, 1080),
        _ => {}
    }
    if let Some((x, y)) = get("NATIV64_WINDOW_SIZE").as_deref().and_then(size) {
        (s.width, s.height, s.fullscreen) = (x, y, false);
    }
    s.output = get("NATIV64_OUTPUT")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    if s.output.is_some() {
        s.fullscreen = true;
    }
    // Upscaler.
    match get("LARP_UPSCALER").as_deref().map(str::trim) {
        Some("dlss") | Some("1") => {
            let (mode, note) = sr_mode(get("LARP_UPSCALER_SCALE").as_deref());
            s.notes.extend(note);
            // Without NVIDIA's DLSS libraries NGX cannot start super resolution, and vkx's DLSS
            // patches would still send the game's upscaler there: a black screen. The game's own
            // upscaler runs instead.
            let path = get("LARP_DLSS_PATH");
            if crate::device::dlss_model_dir_in(path.as_deref()).is_some() {
                s.dlss.sr = mode;
            } else {
                let dirs = path.filter(|v| !v.trim().is_empty());
                s.notes.push(format!(
                    "LARP_UPSCALER=dlss: no DLSS files (libnvidia-ngx-dlss.so) in {}; DLSS is off and \
                     the game's own upscaler runs. Install NVIDIA's DLSS libraries or set DLSS model search path",
                    dirs.as_deref().unwrap_or(crate::device::DLSS_MODEL_DIRS).replace(':', ", ")
                ));
            }
        }
        Some(u @ ("fsr" | "fsr4" | "2")) => s.notes.push(format!(
            "LARP_UPSCALER={u}: no counterpart under vkx; the game's own upscaler runs"
        )),
        _ => {}
    }
    s.dlss.preset = preset(get("LARP_DLSS_PRESET").as_deref());
    // Output resolution: the native display mode, the ultrawide layout at a wide size.
    if let Some(d) = get("LARP_RESOLUTION").as_deref().and_then(size) {
        s.display = Some(d);
        if ultrawide_size(d) {
            s.ultrawide = true;
            if get("LARP_HUD_PLACEMENT").as_deref().map(str::trim) == Some("screen edges") {
                s.notes.push("LARP_HUD_PLACEMENT=screen edges: no counterpart under vkx; the HUD stays centred".into());
            }
        }
    }
    // vkx's own.
    s.graphics_preset =
        get("NATIV64_VKX_PRESET").filter(|v| !v.trim().is_empty() && v.trim() != "medium");
    s.dlss.fg = match get("NATIV64_VKX_DLSS_FG").as_deref().map(str::trim) {
        Some(f @ ("2x" | "3x" | "4x" | "5x" | "6x")) => u32::from(f.as_bytes()[0] - b'0') - 1,
        _ => 0,
    };
    s.dlss.rr = on("NATIV64_VKX_DLSS_RR");
    s.dlss.nr = on("NATIV64_VKX_DLSS_NR");
    s.dlss.nr_dll = get("NATIV64_VKX_DLSS_NR_DLL")
        .filter(|v| !v.trim().is_empty())
        .map(std::path::PathBuf::from);
    if s.dlss.nr {
        s.dlss.nr_dll = crate::trust::dlssnr_path(s.dlss.nr_dll.as_deref(), exe, &get);
        if s.dlss.nr_dll.is_none() {
            s.notes.push(format!(
                "NATIV64_VKX_DLSS_NR=on: no nvngx_dlssnr.dll in {}; set Neural rendering file",
                crate::trust::dlssnr_candidates(exe, &get)
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    if s.dlss.rr && s.dlss.sr == 0 {
        s.notes.push(
            "NATIV64_VKX_DLSS_RR=on needs DLSS super resolution (Upscaler: DLSS): off".into(),
        );
        s.dlss.rr = false;
    }
    s.rr_pretransp = on("NATIV64_VKX_DLSS_RR_PRETRANSP");
    if s.rr_pretransp && s.dlss.sr == 0 {
        s.notes.push(
            "NATIV64_VKX_DLSS_RR_PRETRANSP=on needs DLSS super resolution (Upscaler: DLSS): off".into(),
        );
        s.rr_pretransp = false;
    }
    s.checking = on("NATIV64_VKX_CHECKING");
    s.capture = on("NATIV64_VKX_CAPTURE");
    // The frame-rate cap (larp's variable; under vkx their --fps-limit): 0 the game's pacing.
    s.fps_limit = number_in(&get, "LARP_FRAME_RATE", 0, 1000, &mut s.notes).unwrap_or(0) as u32;
    // The camera (their --fov, --fov-scale).
    s.fov_deg = number_in(&get, "NATIV64_VKX_FOV", 0, 120, &mut s.notes)
        .filter(|&d| d == 0 || d >= 30)
        .unwrap_or(0) as i32;
    s.fov_scale_pct = number_in(&get, "NATIV64_VKX_FOV_SCALE", 50, 180, &mut s.notes).unwrap_or(100) as i32;
    // The game's own settings on top of the preset.
    for (key, var, values) in PRESET_FIELDS {
        let Some(v) = get(var).map(|v| v.trim().to_string()) else {
            continue;
        };
        if v.is_empty() || v == "preset" {
            continue;
        }
        if key == "lod_scale" {
            if let Some(n) = number_in(&get, var, 25, 300, &mut s.notes) {
                s.preset_fields.push((key, n.to_string()));
            }
        } else if values.contains(&v.as_str()) {
            s.preset_fields.push((key, v));
        } else {
            s.notes.push(format!("{var}={v}: not one of preset, {}; left at the preset's", values.join(", ")));
        }
    }
    // The shared port's shaders: the setting's folder, `off` for the translator alone, else the
    // first default folder there is (lib/vkx-shaders/ of the package, then the data folder's).
    match get("NATIV64_VKX_SHADERS").as_deref().map(str::trim) {
        Some("off") => {}
        Some(p) if !p.is_empty() => s.shader_overrides = Some(p.into()),
        _ => {
            s.shader_overrides = crate::trust::package_candidates(exe, &get, "vkx-shaders")
                .into_iter()
                .find(|d| d.is_dir());
            if s.shader_overrides.is_none() {
                s.notes.push(format!(
                    "no shared-port shaders in {}: every program goes through the translator",
                    crate::trust::package_candidates(exe, &get, "vkx-shaders")
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }
    s.pipeline_cache = pipeline_cache_dir(&get);
    // The performance overlay: its level and corner, and the shader-building line.
    let pick = |var: &str, names: &[&str], notes: &mut Vec<String>| -> u32 {
        match get(var).as_deref().map(str::trim) {
            None | Some("") => 0,
            Some(v) => names.iter().position(|n| *n == v).map_or_else(
                || {
                    notes.push(format!("{var}={v}: not one of {}; {}", names.join(", "), names[0]));
                    0
                },
                |i| i as u32,
            ),
        }
    };
    s.hud.level = pick("NATIV64_VKX_HUD", &HUD_LEVELS, &mut s.notes);
    s.hud.corner = pick("NATIV64_VKX_HUD_CORNER", &HUD_CORNERS, &mut s.notes);
    s.hud.compile_notice = get("NATIV64_VKX_BUILD_NOTICE").as_deref().map(str::trim) != Some("off");
    s.breadcrumbs = pick("NATIV64_VKX_BREADCRUMBS", &BREADCRUMB_MODES, &mut s.notes);
    s.interface_plane_off = pick("NATIV64_VKX_INTERFACE_PLANE", &["on", "off"], &mut s.notes) == 1;
    s.hdr = pick("NATIV64_VKX_HDR", &HDR_MODES, &mut s.notes);
    s
}

/// `NATIV64_VKX_PIPELINE_CACHE`: `off`, a folder, or (unset or empty) the user's cache folder.
fn pipeline_cache_dir(get: &impl Fn(&str) -> Option<String>) -> Option<std::path::PathBuf> {
    match get("NATIV64_VKX_PIPELINE_CACHE").as_deref().map(str::trim) {
        Some("off") => None,
        Some(p) if !p.is_empty() => Some(p.into()),
        _ => {
            // The XDG rule: a relative XDG_CACHE_HOME is ignored.
            let base = get("XDG_CACHE_HOME")
                .filter(|v| v.starts_with('/'))
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    get("HOME")
                        .filter(|v| !v.trim().is_empty())
                        .map(|h| std::path::Path::new(&h).join(".cache"))
                })?;
            Some(base.join("nativ64/vkx-pipelines"))
        }
    }
}

impl Settings {
    /// Settings shared by the play and shader-prepare devices. In particular, checking changes
    /// the translator's sampler instrumentation, which is part of the pipeline cache key.
    pub fn device_base(&self) -> crate::device::Config {
        crate::device::Config {
            device_name: self.device_name.clone(),
            shader_overrides: self.shader_overrides.clone(),
            checking: self.checking,
            breadcrumbs: self.breadcrumbs,
            ..Default::default()
        }
    }

    /// The observation rules' switches: their host's defaults, with the launcher's settings on top.
    pub fn switches(&self) -> Switches {
        let mut sw = Switches::default();
        sw.checking = i32::from(self.checking);
        sw.interface_plane = i32::from(!self.interface_plane_off);
        sw.dlss_sr = i32::from(self.dlss.sr != 0);
        sw.dlss_rr_capture = i32::from(self.dlss.rr);
        sw.dlss_rr_pretransp_capture = i32::from(self.rr_pretransp);
        // Their main: the HUD-less capture with frame generation or neural rendering.
        sw.dlss_hudless_capture = i32::from(self.dlss.fg != 0 || self.dlss.nr);
        if let Some((w, h)) = self.display {
            (sw.display_width, sw.display_height) = (w, h);
            sw.ultrawide = i32::from(self.ultrawide);
        }
        sw.fps_limit = self.fps_limit;
        sw.frame_generation = i32::from(self.dlss.fg != 0);
        sw.fov_deg = self.fov_deg;
        sw.fov_scale_pct = if self.fov_scale_pct == 0 { 100 } else { self.fov_scale_pct };
        // Their main.cpp:1257: the camera hook with the ultrawide layout, a FOV setting, DLSS ray
        // reconstruction or frame generation (their camera reader pairs those with the frame).
        sw.viewport_perspective = i32::from(
            sw.ultrawide != 0
                || sw.fov_deg != 0
                || sw.fov_scale_pct != 100
                || self.dlss.rr
                || self.dlss.fg != 0,
        );
        if !self.preset_fields.is_empty() {
            let spec = self
                .preset_fields
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",");
            // The rules keep the pointer for the process: one string per run.
            let c: &'static CString = Box::leak(Box::new(CString::new(spec).unwrap_or_default()));
            sw.preset_fields = c.as_ptr();
        }
        if let Some(p) = &self.graphics_preset {
            // The rules keep the pointer for the process: one string per run.
            let c: &'static CString =
                Box::leak(Box::new(CString::new(p.as_str()).unwrap_or_default()));
            sw.graphics_preset = c.as_ptr() as *const c_char;
        }
        sw
    }

    /// The capture's watched pixel, vkx's `capture_watch`: the centre of the display size, so
    /// of every image the scene draws at that size or a half, quarter or eighth of it. None
    /// without a display size.
    pub fn capture_watch(&self) -> Option<String> {
        let (w, h) = self.display?;
        Some(format!("{w}x{h}:{},{}:4", w / 2, h / 2))
    }

    /// One line per setting in effect, for `--check` and the run log.
    pub fn lines(&self) -> Vec<String> {
        let sw = self.switches();
        let preset = self.graphics_preset.as_deref().unwrap_or("medium");
        vec![
            format!(
                "device {}",
                self.device_name
                    .as_deref()
                    .unwrap_or("(the first discrete GPU)")
            ),
            format!(
                "window {}",
                if let Some(o) = &self.output {
                    format!("fullscreen on {o}")
                } else if self.fullscreen {
                    "fullscreen".into()
                } else if self.width > 0 {
                    format!("{}x{}", self.width, self.height)
                } else {
                    "vkx default".into()
                }
            ),
            format!(
                "shaders {}",
                self.shader_overrides
                    .as_ref()
                    .map_or("translator only".into(), |p| p.display().to_string())
            ),
            format!(
                "pipelines {}",
                self.pipeline_cache
                    .as_ref()
                    .map_or("off".into(), |p| p.display().to_string())
            ),
            format!(
                "dlss sr {} fg {} rr {} nr {} preset {}{}",
                self.dlss.sr,
                self.dlss.fg,
                u8::from(self.dlss.rr),
                u8::from(self.dlss.nr),
                self.dlss.preset,
                self.dlss
                    .nr_dll
                    .as_ref()
                    .map_or(String::new(), |p| format!(" nr_dll {}", p.display()))
            ),
            format!("GPU breadcrumbs {}", BREADCRUMB_MODES[self.breadcrumbs as usize]),
            format!(
                "rules: display {} ultrawide {} preset {} checking {} reflex {} viewport {} dlss_sr {} rr_capture {} hudless {} pretransp {}",
                self.display
                    .map_or("off".into(), |(w, h)| format!("{w}x{h}")),
                sw.ultrawide,
                preset,
                sw.checking,
                sw.reflex_markers,
                sw.viewport_perspective,
                sw.dlss_sr,
                sw.dlss_rr_capture,
                sw.dlss_hudless_capture,
                sw.dlss_rr_pretransp_capture
            ),
            format!(
                "frame rate {} (timing rules {}), fov {} scale {}%",
                if self.fps_limit == 0 { "the game's".into() } else { format!("{} fps", self.fps_limit) },
                if self.fps_limit > 30 { "on" } else { "off" },
                if self.fov_deg == 0 { "the game's".into() } else { format!("{} degrees", self.fov_deg) },
                sw.fov_scale_pct
            ),
            format!(
                "overlay {} at {} (F9 steps it: off, fps, frame, full), building-shaders line {}",
                HUD_LEVELS[self.hud.level as usize],
                HUD_CORNERS[self.hud.corner as usize],
                if self.hud.compile_notice { "on" } else { "off" }
            ),
            format!(
                "game settings: {}",
                if self.preset_fields.is_empty() {
                    "the preset's".into()
                } else {
                    self.preset_fields
                        .iter()
                        .map(|(k, v)| format!("{k} {v}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A folder with a stand-in DLSS library, so DLSS settings do not depend on this machine's.
    fn dlss_files() -> &'static str {
        static DIR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        DIR.get_or_init(|| {
            let d = std::env::temp_dir().join(format!("nativ64-vkx-dlss-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("libnvidia-ngx-dlss.so.310.9.16"), b"").unwrap();
            d.to_string_lossy().into_owned()
        })
    }

    fn env(pairs: &[(&str, &str)]) -> Settings {
        // The shader folder's lookup has its own tests; here it is off unless a test sets it.
        let mut m: HashMap<String, String> = HashMap::from([
            ("NATIV64_VKX_SHADERS".into(), "off".into()),
            ("LARP_DLSS_PATH".into(), dlss_files().into()),
        ]);
        m.extend(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        from_env(|k| m.get(k).cloned())
    }

    #[test]
    fn without_dlss_files_dlss_and_what_needs_it_are_off() {
        let empty = std::env::temp_dir().join(format!("nativ64-vkx-nodlss-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        let s = env(&[
            ("LARP_UPSCALER", "dlss"),
            ("NATIV64_VKX_DLSS_RR", "on"),
            ("NATIV64_VKX_DLSS_RR_PRETRANSP", "on"),
            ("LARP_DLSS_PATH", empty.to_str().unwrap()),
        ]);
        assert_eq!((s.dlss.sr, s.dlss.rr, s.rr_pretransp), (0, false, false));
        assert_eq!(s.switches().dlss_sr, 0, "no DLSS patches");
        assert!(
            s.notes.iter().any(|n| n.starts_with("LARP_UPSCALER=dlss: no DLSS files") && n.contains(empty.to_str().unwrap())),
            "{:?}",
            s.notes
        );
        // With the files there, DLSS stays on.
        let s = env(&[("LARP_UPSCALER", "dlss"), ("NATIV64_VKX_DLSS_RR", "on")]);
        assert!(s.dlss.sr != 0 && s.dlss.rr);
    }

    #[test]
    fn the_frame_rate_cap_and_the_timing_rules() {
        let s = env(&[]);
        assert_eq!((s.fps_limit, s.switches().fps_limit), (0, 0));
        let s = env(&[("LARP_FRAME_RATE", "60")]);
        assert_eq!(s.switches().fps_limit, 60);
        assert!(s.lines().iter().any(|l| l == "frame rate 60 fps (timing rules on), fov the game's scale 100%"), "{:?}", s.lines());
        let s = env(&[("LARP_FRAME_RATE", "30")]);
        assert!(s.lines().iter().any(|l| l.starts_with("frame rate 30 fps (timing rules off)")));
        let s = env(&[("LARP_FRAME_RATE", "fast")]);
        assert_eq!(s.fps_limit, 0);
        assert!(s.notes.iter().any(|n| n.contains("LARP_FRAME_RATE=fast")), "{:?}", s.notes);
        // Frame generation paces itself.
        let s = env(&[("LARP_FRAME_RATE", "60"), ("NATIV64_VKX_DLSS_FG", "2x")]);
        assert_eq!(s.switches().frame_generation, 1);
    }

    #[test]
    fn the_camera_hook_comes_with_ultrawide_fov_or_dlss_rr_and_fg() {
        assert_eq!(env(&[]).switches().viewport_perspective, 0);
        assert_eq!(env(&[("LARP_RESOLUTION", "2560x1440")]).switches().viewport_perspective, 0);
        assert_eq!(env(&[("LARP_RESOLUTION", "3440x1440")]).switches().viewport_perspective, 1);
        let s = env(&[("NATIV64_VKX_FOV", "75")]);
        assert_eq!((s.switches().fov_deg, s.switches().viewport_perspective), (75, 1));
        let s = env(&[("NATIV64_VKX_FOV_SCALE", "115")]);
        assert_eq!((s.switches().fov_scale_pct, s.switches().viewport_perspective), (115, 1));
        assert_eq!(env(&[("NATIV64_VKX_FOV_SCALE", "100")]).switches().viewport_perspective, 0);
        assert_eq!(env(&[("NATIV64_VKX_DLSS_FG", "3x")]).switches().viewport_perspective, 1);
        let rr = env(&[("LARP_UPSCALER", "dlss"), ("NATIV64_VKX_DLSS_RR", "on")]);
        assert_eq!(rr.switches().viewport_perspective, 1);
        // Out of range: the game's, with a note.
        let s = env(&[("NATIV64_VKX_FOV", "200")]);
        assert_eq!(s.fov_deg, 0);
        assert!(s.notes.iter().any(|n| n.contains("NATIV64_VKX_FOV=200")));
        assert_eq!(env(&[("NATIV64_VKX_FOV", "10")]).fov_deg, 0);
    }

    #[test]
    fn the_game_settings_become_one_spec_in_their_order() {
        assert!(env(&[]).switches().preset_fields.is_null());
        let s = env(&[
            ("NATIV64_VKX_SHARPEN", "off"),
            ("NATIV64_VKX_GI_QUALITY", "ultra"),
            ("NATIV64_VKX_MOTION_BLUR", "preset"),
            ("NATIV64_VKX_LOD_SCALE", "150"),
            ("NATIV64_VKX_RT_SHADOWS", "off"),
            ("NATIV64_VKX_TEXTURE_QUALITY", "huge"),
        ]);
        let sw = s.switches();
        // SAFETY: the leaked spec string.
        let spec = unsafe { std::ffi::CStr::from_ptr(sw.preset_fields) }.to_str().unwrap();
        assert_eq!(spec, "gi_quality=ultra,rt_shadows=off,sharpen=off,lod_scale=150");
        assert!(s.notes.iter().any(|n| n.contains("NATIV64_VKX_TEXTURE_QUALITY=huge")), "{:?}", s.notes);
        assert!(s.lines().iter().any(|l| l == "game settings: gi_quality ultra, rt_shadows off, sharpen off, lod_scale 150"));
        assert_eq!(env(&[("NATIV64_VKX_LOD_SCALE", "10")]).preset_fields, vec![]);
    }

    #[test]
    fn the_pipeline_cache_folder_default_override_and_off() {
        let at = |pairs: &[(&str, &str)]| {
            let mut m: HashMap<String, String> =
                HashMap::from([("NATIV64_VKX_SHADERS".into(), "off".into())]);
            m.extend(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())));
            from_env(|k| m.get(k).cloned())
        };
        let p = |s: &str| Some(std::path::PathBuf::from(s));
        assert_eq!(
            at(&[("HOME", "/home/somebody")]).pipeline_cache,
            p("/home/somebody/.cache/nativ64/vkx-pipelines")
        );
        assert_eq!(
            at(&[("HOME", "/home/somebody"), ("XDG_CACHE_HOME", "/c")]).pipeline_cache,
            p("/c/nativ64/vkx-pipelines")
        );
        // A relative XDG_CACHE_HOME is not one (the XDG rule).
        assert_eq!(
            at(&[("HOME", "/home/somebody"), ("XDG_CACHE_HOME", "rel")]).pipeline_cache,
            p("/home/somebody/.cache/nativ64/vkx-pipelines")
        );
        let set = at(&[("HOME", "/home/somebody"), ("NATIV64_VKX_PIPELINE_CACHE", "/srv/pc")]);
        assert_eq!(set.pipeline_cache, p("/srv/pc"));
        assert!(set.lines().iter().any(|l| l == "pipelines /srv/pc"));
        let off = at(&[("HOME", "/home/somebody"), ("NATIV64_VKX_PIPELINE_CACHE", "off")]);
        assert_eq!(off.pipeline_cache, None);
        assert!(off.lines().iter().any(|l| l == "pipelines off"));
        assert!(off.notes.is_empty() && set.notes.is_empty());
        // No home at all: no cache, nothing said.
        assert_eq!(at(&[]).pipeline_cache, None);
    }

    #[test]
    fn the_shared_ports_shaders_setting_default_folders_and_off() {
        let tmp = std::env::temp_dir().join(format!("n64-vkx-shaders-{}", std::process::id()));
        let pkg = tmp.join("pkg");
        let data = tmp.join("data");
        let release = pkg.join("nativ64/target/larp/release");
        std::fs::create_dir_all(&release).unwrap();
        let exe = release.join("nativ64-run");
        let at = |pairs: &[(&str, &str)]| {
            let mut m: HashMap<String, String> =
                HashMap::from([("XDG_DATA_HOME".into(), data.to_string_lossy().into_owned())]);
            m.extend(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())));
            from_env_at(|k| m.get(k).cloned(), Some(&exe))
        };
        // None anywhere: the translator alone, said once.
        let s = at(&[]);
        assert_eq!(s.shader_overrides, None);
        assert!(
            s.notes
                .iter()
                .any(|n| n.contains("every program goes through the translator")),
            "{:?}",
            s.notes
        );
        assert!(s.lines().iter().any(|l| l == "shaders translator only"));
        // The data folder's, then the package's before it.
        std::fs::create_dir_all(data.join("nativ64/vkx-shaders")).unwrap();
        assert_eq!(
            at(&[]).shader_overrides,
            Some(data.join("nativ64/vkx-shaders"))
        );
        std::fs::create_dir_all(pkg.join("lib/vkx-shaders")).unwrap();
        let s = at(&[]);
        assert_eq!(s.shader_overrides, Some(pkg.join("lib/vkx-shaders")));
        assert!(s.notes.is_empty(), "{:?}", s.notes);
        // The setting's folder over both; `off` is the translator alone with no note.
        assert_eq!(
            at(&[("NATIV64_VKX_SHADERS", "/x/y")]).shader_overrides,
            Some("/x/y".into())
        );
        let s = at(&[("NATIV64_VKX_SHADERS", "off")]);
        assert_eq!(s.shader_overrides, None);
        assert!(s.notes.is_empty(), "{:?}", s.notes);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn nothing_set_is_vkxs_and_their_hosts_defaults() {
        let s = env(&[]);
        assert_eq!(s.dlss, Dlss::default());
        assert_eq!(
            (s.display, s.ultrawide, s.fullscreen, s.width),
            (None, false, false, 0)
        );
        assert!(s.notes.is_empty());
        let sw = s.switches();
        let d = Switches::default();
        assert_eq!(sw, d);
    }

    #[test]
    fn the_launchers_upscaler_and_its_options_map_to_dlss() {
        let s = env(&[
            ("LARP_UPSCALER", "dlss"),
            ("LARP_UPSCALER_SCALE", "0.5"),
            ("LARP_DLSS_PRESET", "M"),
        ]);
        assert_eq!((s.dlss.sr, s.dlss.preset), (4, 13));
        assert_eq!(s.switches().dlss_sr, 1);
        assert_eq!(
            env(&[("LARP_UPSCALER", "dlss")]).dlss.sr,
            2,
            "quality when unset"
        );
        assert_eq!(
            env(&[("LARP_UPSCALER", "dlss"), ("LARP_UPSCALER_SCALE", "1")])
                .dlss
                .sr,
            1
        );
        let near = env(&[("LARP_UPSCALER", "dlss"), ("LARP_UPSCALER_SCALE", "0.77")]);
        assert_eq!(near.dlss.sr, 2);
        assert_eq!(near.notes.len(), 1, "{:?}", near.notes);
        let fsr = env(&[("LARP_UPSCALER", "fsr4")]);
        assert_eq!(fsr.dlss.sr, 0);
        assert!(fsr.notes[0].contains("no counterpart"));
        assert_eq!(env(&[("LARP_DLSS_PRESET", "0")]).dlss.preset, 0);
        assert_eq!(env(&[("LARP_DLSS_PRESET", "A")]).dlss.preset, 1);
    }

    #[test]
    fn the_output_resolution_drives_the_display_and_ultrawide_rules() {
        let s = env(&[("LARP_RESOLUTION", "2560x1440")]);
        let sw = s.switches();
        assert_eq!(
            (sw.display_width, sw.display_height, sw.ultrawide),
            (2560, 1440, 0)
        );
        let s = env(&[("LARP_RESOLUTION", "3440x1440")]);
        let sw = s.switches();
        assert_eq!(
            (sw.display_width, sw.display_height, sw.ultrawide),
            (3440, 1440, 1)
        );
        let edges = env(&[
            ("LARP_RESOLUTION", "5120x1440"),
            ("LARP_HUD_PLACEMENT", "screen edges"),
        ]);
        assert_eq!(edges.switches().ultrawide, 1);
        assert!(edges.notes[0].contains("centred"));
    }

    #[test]
    fn the_window_and_card_go_to_the_device() {
        let s = env(&[
            ("NATIV64_WINDOW", "fullscreen"),
            ("NATIV64_GPU", "RTX 5090"),
        ]);
        assert!(s.fullscreen);
        assert_eq!(s.device_name.as_deref(), Some("RTX 5090"));
        let s = env(&[("NATIV64_WINDOW", "windowed:1600x900")]);
        assert_eq!((s.width, s.height, s.fullscreen), (1600, 900, false));
        let s = env(&[
            ("NATIV64_WINDOW", "fullscreen"),
            ("NATIV64_WINDOW_SIZE", "1920x1080"),
        ]);
        assert_eq!((s.width, s.height, s.fullscreen), (1920, 1080, false));
    }

    #[test]
    fn vkxs_own_knobs() {
        let s = env(&[
            ("LARP_UPSCALER", "dlss"),
            ("NATIV64_VKX_PRESET", "ultra"),
            ("NATIV64_VKX_DLSS_FG", "3x"),
            ("NATIV64_VKX_DLSS_RR", "on"),
            ("NATIV64_VKX_DLSS_NR", "on"),
            ("NATIV64_VKX_DLSS_NR_DLL", "/games/x/nvngx_dlssnr.dll"),
            ("NATIV64_VKX_CHECKING", "on"),
        ]);
        assert_eq!((s.dlss.fg, s.dlss.rr, s.dlss.nr), (2, true, true));
        assert_eq!(
            s.dlss.nr_dll.as_deref(),
            Some(std::path::Path::new("/games/x/nvngx_dlssnr.dll"))
        );
        let sw = s.switches();
        assert_eq!(
            (sw.checking, sw.dlss_rr_capture, sw.dlss_hudless_capture),
            (1, 1, 1)
        );
        // SAFETY: the switches keep a 'static string.
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(sw.graphics_preset) }
                .to_str()
                .unwrap(),
            "ultra"
        );
        // RR without DLSS super resolution: off, said.
        let s = env(&[("NATIV64_VKX_DLSS_RR", "on")]);
        assert!(!s.dlss.rr && s.notes[0].contains("needs DLSS"));
        let s = env(&[("NATIV64_VKX_DLSS_RR_PRETRANSP", "on")]);
        assert!(!s.rr_pretransp && s.notes[0].contains("needs DLSS"));
        assert_eq!(s.switches().dlss_rr_pretransp_capture, 0);
        let s = env(&[("LARP_UPSCALER", "dlss"), ("NATIV64_VKX_DLSS_RR_PRETRANSP", "on")]);
        assert!(s.rr_pretransp && s.notes.is_empty());
        assert_eq!(s.switches().dlss_rr_pretransp_capture, 1);
        assert_eq!(env(&[("LARP_UPSCALER", "dlss")]).switches().dlss_rr_pretransp_capture, 0, "off by default");
        // medium is vkx's default preset: none written.
        assert_eq!(
            env(&[("NATIV64_VKX_PRESET", "medium")]).graphics_preset,
            None
        );
    }

    #[test]
    fn the_overlay_takes_its_level_corner_and_building_line() {
        let s = env(&[]);
        assert_eq!(s.hud, Hud { level: 0, corner: 0, compile_notice: true });
        let s = env(&[
            ("NATIV64_VKX_HUD", "full"),
            ("NATIV64_VKX_HUD_CORNER", "bottom-right"),
            ("NATIV64_VKX_BUILD_NOTICE", "off"),
        ]);
        assert_eq!(s.hud, Hud { level: 3, corner: 3, compile_notice: false });
        assert!(s.lines().iter().any(|l| l == "overlay full at bottom-right (F9 steps it: off, fps, frame, full), building-shaders line off"));
        let s = env(&[("NATIV64_VKX_HUD", "loud"), ("NATIV64_VKX_HUD_CORNER", "middle")]);
        assert_eq!((s.hud.level, s.hud.corner), (0, 0));
        assert_eq!(s.notes.len(), 2, "{:?}", s.notes);
    }

    #[test]
    fn a_named_screen_means_full_screen_there() {
        assert_eq!(env(&[]).output, None);
        assert_eq!(env(&[("NATIV64_OUTPUT", " ")]).output, None);
        let s = env(&[
            ("NATIV64_WINDOW_SIZE", "1600x900"),
            ("NATIV64_OUTPUT", "HDMI-A-1"),
        ]);
        assert_eq!(s.output.as_deref(), Some("HDMI-A-1"));
        assert!(s.fullscreen);
        assert!(s.lines().iter().any(|l| l == "window fullscreen on HDMI-A-1"), "{:?}", s.lines());
    }

    #[test]
    fn the_capture_watches_the_centre_of_the_display() {
        assert!(!env(&[]).capture);
        let s = env(&[("NATIV64_VKX_CAPTURE", "on"), ("LARP_RESOLUTION", "3440x1440")]);
        assert!(s.capture);
        assert_eq!(s.capture_watch().as_deref(), Some("3440x1440:1720,720:4"));
    }

    #[test]
    fn interface_plane_defaults_on_and_off_preserves_native_display() {
        let var = "NATIV64_VKX_INTERFACE_PLANE";
        assert_eq!(env(&[]).switches().interface_plane, 1);
        for (value, wanted) in [("on", 1), ("off", 0)] {
            let sw = env(&[(var, value), ("LARP_RESOLUTION", "5120x1440")]).switches();
            assert_eq!(sw.interface_plane, wanted);
            assert_eq!((sw.display_width, sw.display_height, sw.ultrawide), (5120, 1440, 1));
        }
        let s = env(&[(var, "maybe")]);
        assert_eq!(s.switches().interface_plane, 1);
        assert!(s.notes.iter().any(|n| n.contains("NATIV64_VKX_INTERFACE_PLANE=maybe")));
    }

    #[test]
    fn breadcrumbs_use_only_the_launcher_setting() {
        let var = "NATIV64_VKX_BREADCRUMBS";
        let base = env(&[("GFX_BREADCRUMBS", "full")]).device_base();
        assert_eq!((base.breadcrumbs, base.checking, base.read_env), (0, false, false));
        for (value, mode) in [("list", 0), ("off", 1), ("full", 2)] {
            let s = env(&[(var, value), ("NATIV64_VKX_CHECKING", "on")]);
            let base = s.device_base();
            assert_eq!((base.breadcrumbs, base.checking, base.read_env), (mode, true, false));
            assert!(s.lines().contains(&format!("GPU breadcrumbs {value}")));
        }
        let s = env(&[(var, "maybe")]);
        assert_eq!(s.breadcrumbs, 0);
        assert!(s.notes.iter().any(|n| n.contains("NATIV64_VKX_BREADCRUMBS=maybe")));
    }

    #[test]
    fn hdr_is_auto_on_or_off() {
        assert_eq!(env(&[]).hdr, 0);
        for (v, mode) in [("auto", 0), ("on", 1), ("off", 2)] {
            assert_eq!(env(&[("NATIV64_VKX_HDR", v)]).hdr, mode, "{v}");
        }
        let s = env(&[("NATIV64_VKX_HDR", "maybe")]);
        assert_eq!(s.hdr, 0);
        assert!(s.notes.iter().any(|n| n.contains("NATIV64_VKX_HDR=maybe")), "{:?}", s.notes);
    }

}
