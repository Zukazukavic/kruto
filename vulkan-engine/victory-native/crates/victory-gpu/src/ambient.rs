//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `VICTORY_AMBIENT_ONCE=1`: one bounce of the title's own light, without the
//! stand-in's light coming back to it ([`once`]).
//! `VICTORY_AMBIENT_FLOOR=<share>`: every point gets at least that share of
//! the room's slow mean ([`floor`]). `VICTORY_AMBIENT_SETTLE=<ms>[,<jump>[,<fresh>]]`:
//! the slow mean follows by the clock, not 0.04 of the way a frame ([`settle`]).
//! `VICTORY_AMBIENT_RT=<least>,<most>[,<level>]`: with the structure builder
//! running too, the title's traced light kept between those multiples of the
//! estimate ([`rt_band`]). The three are 507KAZ's (Project-507 fork, GPL-3.0-or-later);
//! unset, the stand-in does what it did before them.
//! `VICTORY_AMBIENT_MOST=<k>`: the title's leftover kept up to k times the
//! estimate, not 4 ([`most_set`]); `VICTORY_AMBIENT_MAGENTA=1`: only the
//! magenta filter of the probes' memory, not the blue one ([`magenta_only`]).
//! Both from VIctory-NVIDIA PR #62, off unless set.
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! Reflections are traced too, at half the picture's size: rays the
//! title's screen-space march resolves (`CS_ResolveScreenSpace`) take the
//! light seen on screen; the others go to the structures, find nothing, and
//! `CS_RayMiss` gives each the sky's light from the sky's cube maps (in a
//! cutscene frame, capture haze2: 10 to 30 against 0.01 to 0.1 for the room
//! the eyes and floors are in, and blue). `VICTORY_AMBIENT_SPECULAR` puts in,
//! right after that program, the same estimate taken along the reflected
//! direction ([`Role::Miss`]); the screen-space resolve that comes next
//! still writes what it found over it.
//!
//! Where that estimate cannot be made or is wrong, the sky's light can be
//! bounded instead by a multiple of the room's light (VIctory-NVIDIA PR
//! #393; each off unless set): the alpha layer's with
//! `VICTORY_AMBIENT_SPECULAR_ALPHA=bound[:<k>]` ([`alpha`]), the opaque
//! layer's where the miss program has no depth of the picture with
//! `VICTORY_AMBIENT_SPECULAR_NO_DEPTH=<k>` ([`opaque_bound`]).
//! `VICTORY_AMBIENT_SECOND=<k>` caps the resolve's second image of light, a
//! probe ([`second`]). `VICTORY_AMBIENT_SPECULAR_BOUND=1` gives the misses
//! of a program without a depth the light around, whatever its direction
//! ([`without_depth`], PR #124).
//!
//! The light the reflections' own resolves write can be held to a multiple
//! of the light around too (`VICTORY_AMBIENT_REFLECT=<k>` with
//! `VICTORY_AMBIENT_REFLECT_IN` naming the resolves: [`Role::Reflect`], PR
//! #818; off unless both are set).

use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

#[cfg(test)]
mod bench;
mod bound;
mod lean;

use crate::host::{HostList, host};

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Gives the reflection rays that found nothing the sky's light
    /// (`CS_RayMiss`, not `CS_RayMiss_Volumetrics` nor the screen probes').
    Miss,
    /// Resolves the traced reflections (`VICTORY_AMBIENT_REFLECT_IN` names
    /// the programs): after it each texel is held to a multiple of the light
    /// around ([`reflect`]).
    Reflect,
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    role_in(container, reflect_in())
}

/// [`role`], with the texts that name the reflections' resolves (looked for
/// last, so that no text takes a program of the other roles).
fn role_in(container: &[u8], reflect_in: &[String]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if let Some(found) = role_fixed(container) {
        return Some(found);
    }
    reflect_in.iter().any(|name| has(name.as_bytes())).then_some(Role::Reflect)
}

/// The roles named in the code.
fn role_fixed(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else {
        None
    }
}

/// `CS_RayMiss_` and the eight hex digits of a variant's hash.
fn is_miss(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RayMiss_";
    container.windows(NAME.len() + 9).any(|w| {
        w.starts_with(NAME) && w[NAME.len()..NAME.len() + 8].iter().all(u8::is_ascii_hexdigit) && w[NAME.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the miss program writes the reflected light (R11G11B10, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size).
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of.
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| match parse(&std::env::var("VICTORY_AMBIENT").unwrap_or_default()) {
        // With the band asked for and no share, the band's level.
        Set::Off => rt_band().map_or(Set::Off, |b| Set::Estimate(b.level)),
        set => set,
    })
}

/// Whether a stand-in is on (for the diffuse light or for reflections):
/// set, and the title's rays find nothing (or, for the diffuse light, the
/// band is asked for with them: [`rt_band`]).
pub(crate) fn on() -> bool {
    let rays = crate::pipeline::builder_runs();
    (set() != Set::Off && (!rays || rt_band().is_some())) || (specular().is_some() && !rays)
}

/// With ray tracing (`VICTORY_AMBIENT_RT=<least>,<most>[,<level>]`; unset:
/// off, the title's own light whenever the builder runs): the stand-in runs
/// after the title's resolve while the builder runs too, and keeps the
/// diffuse light the resolve left between `least` and `most` times the
/// estimate (`level`: the share of the estimate when `VICTORY_AMBIENT` is not
/// set, 0.8). Without rays the bounds stay at least the estimate and at most
/// four times it. 507KAZ's fork (77137b9), where the title's traced light
/// flickered and went black indoors while the structures were partly wrong.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Band {
    least: f32,
    most: f32,
    level: f32,
}

pub(crate) fn rt_band() -> Option<Band> {
    static SET: OnceLock<Option<Band>> = OnceLock::new();
    *SET.get_or_init(|| {
        let band = parse_band(&std::env::var("VICTORY_AMBIENT_RT").ok()?)?;
        tracing::info!(
            least = band.least,
            most = band.most,
            level = band.level,
            "the stand-in keeps the traced indirect light in a band while the structure builder runs (VICTORY_AMBIENT_RT)"
        );
        Some(band)
    })
}

fn parse_band(set: &str) -> Option<Band> {
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0));
    let least = parts.next().flatten()?;
    let most = parts.next().flatten().unwrap_or(4.0).max(least).max(1e-3);
    let level = parts.next().flatten().filter(|v| *v > 0.0).unwrap_or(0.8);
    Some(Band { least, most, level })
}

/// The title's leftover light is kept between these multiples of the
/// estimate: with rays and the band, the band's; otherwise at least the
/// estimate and at most four times it, as before, or `most` times
/// (`VICTORY_AMBIENT_MOST`).
fn bounds(band: Option<Band>, rays: bool, most: Option<f32>) -> (f32, f32) {
    match band {
        Some(b) if rays => (b.least, b.most),
        _ => (1.0, most.unwrap_or(4.0)),
    }
}

/// `VICTORY_AMBIENT_MOST=<multiple>` (unset: 4, as before; 0: the estimate
/// alone where it is lower): the most of the light the title's resolve left
/// that is kept, as a multiple of the estimate, without the band of
/// [`rt_band`]. PR #62.
fn most_set() -> Option<f32> {
    static SET: OnceLock<Option<f32>> = OnceLock::new();
    *SET.get_or_init(|| {
        let most = parse_most(&std::env::var("VICTORY_AMBIENT_MOST").ok()?)?;
        tracing::info!(most, "the title's leftover diffuse light is kept up to a multiple of the estimate (VICTORY_AMBIENT_MOST)");
        Some(most)
    })
}

fn parse_most(set: &str) -> Option<f32> {
    set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v >= 0.0)
}

/// `VICTORY_AMBIENT_MAGENTA=1` (unset: both filters, as before): of the two
/// filters of the probes' memory in the raise, the magenta one alone, as the
/// reference (VIctory-Belobug-AMD) has it; the bluer kind is kept. PR #62.
fn magenta_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_MAGENTA").is_some_and(|v| v == "1"))
}

/// `VICTORY_AMBIENT_CHROMA_SCRUB=1` (off): the raise also drops acid-green
/// and electric-cyan leftovers of the probes' memory, as it drops the
/// magenta kind. For green or cyan speckle on foliage edges. VIctory-NVIDIA
/// PR #48 (there a 13th root constant; here a form of the program).
fn chroma_scrub() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_CHROMA_SCRUB").is_some_and(|v| v == "1"))
}

/// `VICTORY_AMBIENT_PROBE_OUTLIERS=1` (off): on dim surfaces the raise fades
/// what the title left towards the estimate where it is two to five times
/// brighter. For a grid of bright rectangles on dim floors that moves with
/// the screen. VIctory-NVIDIA PR #1995 (open upstream). Only while the
/// ray-tracing structure builder is off ([`fades_outliers`]): light the
/// title traced is raised by the plain form, bound alone (its ceacb436).
fn probe_outliers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_PROBE_OUTLIERS").is_some_and(|v| v == "1"))
}

/// Whether a raise takes the form with the outliers' fade: it was asked
/// for and made, and no ray was traced for the light it raises.
fn fades_outliers(made: bool, builder_runs: bool) -> bool {
    made && !builder_runs
}

/// The raise's form: what is defined before the source for these switches.
fn raise_part(magenta_only: bool, chroma_scrub: bool, outliers: bool) -> String {
    let mut part = String::from("RAISE");
    for (on, name) in [(magenta_only, "MAGENTA_ONLY"), (chroma_scrub, "CHROMA_SCRUB"), (outliers, "OUTLIERS")] {
        if on {
            part += "\n#define ";
            part += name;
        }
    }
    part
}

/// The least light around a point the estimate gives, as a share of the
/// room's slow mean (`VICTORY_AMBIENT_FLOOR=<share>`; unset or 0: none, as
/// before). The estimate is one bounce of what the visible surfaces send out:
/// a room lit by a few lamps sends out little and stays near black where the
/// title's traced light would have filled it. With a floor every point of the
/// diffuse light gets at least that share of what the room's windows and
/// lamps send out (shaded in creases as the rest); a share, since the title
/// scales all its light by a factor that follows the scene. It reaches the
/// raise as a negative `constant`, which the estimate's path otherwise
/// ignores. 507KAZ's fork (c60a822, 7591eff).
fn floor() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let floor = parse_floor(&std::env::var("VICTORY_AMBIENT_FLOOR").unwrap_or_default());
        if floor > 0.0 {
            tracing::info!(floor, "the stand-in's diffuse light is at least a share of the room's slow mean (VICTORY_AMBIENT_FLOOR)");
        }
        floor
    })
}

fn parse_floor(set: &str) -> f32 {
    set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
}

/// How the slow mean of the light around follows the frames
/// (`VICTORY_AMBIENT_SETTLE=<time constant in ms>[,<jump factor>[,<fresh
/// seconds>]]`; unset or `0`: 0.04 of the way a frame, as before, which is
/// 25 frames: 0.8 s at the console's 30 frames a second, 2.5 s at 10). Set,
/// it goes the same share of the way a second whatever the frame rate, and a
/// change by more than the jump factor (default 3; 0: none) is taken at once.
/// Fresh seconds (default 0: none): for that long after such a jump the light
/// the title's own resolve left is bounded by the estimate, not `most` times
/// it, rising back to `most` by the end. 507KAZ's fork (b4ba4bb), where it is
/// on by default (250,3).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Settle {
    ms: f32,
    jump: f32,
    fresh: f32,
}

fn settle() -> Option<Settle> {
    static SET: OnceLock<Option<Settle>> = OnceLock::new();
    *SET.get_or_init(|| {
        let settle = parse_settle(&std::env::var("VICTORY_AMBIENT_SETTLE").ok()?)?;
        tracing::info!(
            ms = settle.ms,
            jump = settle.jump,
            fresh = settle.fresh,
            "the stand-in's mean of the light around settles by the clock (VICTORY_AMBIENT_SETTLE)"
        );
        Some(settle)
    })
}

fn parse_settle(set: &str) -> Option<Settle> {
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok());
    let ms = parts.next().flatten().filter(|v| v.is_finite() && *v > 0.0)?;
    let jump = parts.next().flatten().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(3.0);
    let fresh = parts.next().flatten().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0);
    Some(Settle { ms, jump, fresh })
}

/// The share of the way the slow mean goes at a keeping `dt_ms` after the
/// last one.
fn follow_of(settle: Option<Settle>, dt_ms: f32) -> f32 {
    match settle {
        Some(s) => 1.0 - (-dt_ms / s.ms).exp(),
        None => 0.04,
    }
}

/// Milliseconds between two keepings ([`Role::Radiance`], once a frame): the
/// first, and after a pause of over a second, as a frame of 30.
fn keep_ms(now: u64, last: u64) -> f32 {
    match now.saturating_sub(last) {
        0 => 1.0,
        dt if last == 0 || dt > 1000 => 33.0,
        dt => dt as f32,
    }
}

/// `VICTORY_AMBIENT_SPECULAR=<share>[,<sky>]`: reflections whose rays found
/// nothing take `share` of the estimate along the reflected direction
/// instead of the sky's light; `sky` (0 to 1, 0 if not given) of them stays
/// the title's sky, made no brighter than the estimate. Unset or 0: the
/// title's sky.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    Some(Specular { share, sky })
}

fn specular() -> Option<Specular> {
    static SET: OnceLock<Option<Specular>> = OnceLock::new();
    *SET.get_or_init(|| parse_specular(&std::env::var("VICTORY_AMBIENT_SPECULAR").unwrap_or_default()))
}

/// Where the reflections' resolves write them: the first of these places
/// that holds a 2D image of their format (R32_UINT holding R9G9B9E5; the
/// opaque surfaces' resolve has it at the first, the transparent ones' at the
/// second).
pub(crate) const REFLECTIONS: [(u8, u32); 2] = [(1, 128), (1, 136)];

/// The most a resolved reflection may hold, as a multiple of the light
/// around (`VICTORY_AMBIENT_REFLECT=<multiple>`; unset, `0` or `off`: the
/// title's own, as upstream has it). Acts only while `VICTORY_AMBIENT` is set,
/// `VICTORY_AMBIENT_REFLECT_IN` names the resolves, and the builder does not
/// run. Indoors the reflections came out of `CS_TemporalResolve2_Opaque` and
/// `CS_TemporalResolve1_Alpha` far brighter than the room (eyes, glossy
/// floors and glass glowed with the sky's light); bounding the miss rays does
/// not reach that, the glow enters after them. Ported by PR #818 from
/// An upstream fork's PR #99 (fc9ef8a, fa90adf), itself from Serph91P's
/// avatarmanz/VIctory-7900XTX#314 (6c7e3a87, GPL-3.0); the idea and the
/// switch's name are beloooo's (VIctory-Belobug-AMD 44dcd437).
fn reflect() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| parse_reflect(&std::env::var("VICTORY_AMBIENT_REFLECT").unwrap_or_default()))
}

fn parse_reflect(set: &str) -> f32 {
    set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
}

/// The texts in the names of the programs that resolve the reflections
/// (`VICTORY_AMBIENT_REFLECT_IN=<text>[,<text>]`, e.g.
/// `CS_TemporalResolve2_Opaque,CS_TemporalResolve1_Alpha`); none while the
/// hold is off.
fn reflect_in() -> &'static [String] {
    static SET: OnceLock<Vec<String>> = OnceLock::new();
    SET.get_or_init(|| {
        let held = reflect();
        if held == 0.0 {
            return Vec::new();
        }
        let names = parse_reflect_in(&std::env::var("VICTORY_AMBIENT_REFLECT_IN").unwrap_or_default());
        if names.is_empty() {
            tracing::warn!("VICTORY_AMBIENT_REFLECT without VICTORY_AMBIENT_REFLECT_IN: no reflections are held");
        } else {
            tracing::info!(held, ?names, "reflections held to a multiple of the light around (VICTORY_AMBIENT_REFLECT)");
        }
        names
    })
}

fn parse_reflect_in(set: &str) -> Vec<String> {
    set.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).collect()
}

/// Reflections' resolves held since the start.
static HELD: AtomicU64 = AtomicU64::new(0);

/// A resolve of the reflections was held after.
fn note_held() {
    let n = HELD.fetch_add(1, AtomicOrdering::Relaxed) + 1;
    if n == 1 || n.is_multiple_of(5000) {
        tracing::info!(n, "reflections held after their resolve, since the start (VICTORY_AMBIENT_REFLECT)");
    }
}

/// What becomes of the alpha layer's reflections (glass, decals, paper on a
/// wall, foam and wakes on water) whose rays found nothing.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Alpha {
    /// The title's sky light, whatever is around.
    Title,
    /// The estimate along the reflected direction, as opaque surfaces get
    /// (wrong on water: the depth read there is the bottom's).
    Estimate,
    /// The title's sky light, no brighter than this multiple of the light
    /// around.
    Bound(f32),
}

/// The multiple of the light around the alpha layer's sky light is bounded
/// by with `VICTORY_AMBIENT_SPECULAR_ALPHA=bound` (PR #393).
///
/// 1: at 6 a player still saw eyes and glass shine too much indoors (RTX
/// 5080, Series X, 1440p, DLSS Quality, 2026-11-27); at 1 they saw none.
/// Without a bound the café's close-ups give the whites of the eyes a
/// blue-violet sheen (the sky); at 1 they are as dark as the room.
const ALPHA_BOUND: f32 = 1.0;

fn parse_alpha(set: &str) -> Alpha {
    let set = set.trim();
    match set {
        "0" | "off" | "title" => Alpha::Title,
        "bound" => Alpha::Bound(ALPHA_BOUND),
        _ => match set.strip_prefix("bound:") {
            Some(k) => Alpha::Bound(k.trim().parse::<f32>().ok().filter(|k| k.is_finite() && *k > 0.0).unwrap_or(ALPHA_BOUND)),
            None => Alpha::Estimate,
        },
    }
}

/// `VICTORY_AMBIENT_SPECULAR_ALPHA`: unset or `1`, the alpha layer takes the
/// estimate as opaque surfaces do (as before); `bound[:<multiple>]`, it keeps
/// the title's sky light up to that multiple (1) of the light around; `0`,
/// it is left as the title has it. (Upstream's PR #393 makes the bound its
/// default; here it is asked for.)
///
/// The alpha layer's rays that find nothing take the sky's light twice over:
/// from `CS_DeferredFallbacksAlpha_SkyProbe` and from `CS_RayMiss`, into one
/// image (`CS_TemporalResolve1_Alpha` reads it). Left so, the sheets of paper
/// on a cell's wall (drawn by `PS_AlphaPrepass`) show the sky at 10 to 30
/// where the room around sends out 0.01 to 0.1: saturated blue-violet patches
/// by the bunk of the title's first playable room (RTX 5080, Series S and X,
/// 2026-11-27). The estimate cannot be used for this layer on water (its
/// module's notes), but a bound needs neither the surface's depth nor its
/// normal: outdoors the light around is of the sky's order and the bound
/// does little; indoors it takes the sky away.
pub(crate) fn alpha() -> Alpha {
    static SET: OnceLock<Alpha> = OnceLock::new();
    *SET.get_or_init(|| parse_alpha(&std::env::var("VICTORY_AMBIENT_SPECULAR_ALPHA").unwrap_or_default()))
}

/// The multiple of the light around the opaque layer's sky light is bounded
/// by where the miss program has no depth of the picture to make the
/// estimate from, per unit of `VICTORY_AMBIENT_SPECULAR`'s share, when the
/// switch is set but not to a number.
///
/// 1, as [`ALPHA_BOUND`]: at 6 the same player still saw an oily look on
/// the floors (pale patches where the rays found nothing, beside what the
/// screen-space resolve wrote); at 1 they saw none. Without a bound the day
/// room's floor is covered in white patches of the sky.
const OPAQUE_BOUND: f32 = 1.0;

fn parse_opaque_bound(set: &str, share: f32) -> Option<f32> {
    match set.trim() {
        "" | "0" | "off" => None,
        set => Some(set.parse::<f32>().ok().filter(|k| k.is_finite() && *k > 0.0).unwrap_or(OPAQUE_BOUND) * share),
    }
}

/// `VICTORY_AMBIENT_SPECULAR_NO_DEPTH=<multiple>` (unset or `0`: the title's
/// sky light, as before; upstream's PR #393 has 1 by default): what the
/// opaque layer's reflections that found nothing keep of the sky's light
/// where the estimate cannot be made, as a multiple of the light around (as
/// the alpha layer's bound: the same program, the same measure of the light
/// around). `None` without `VICTORY_AMBIENT_SPECULAR`.
///
/// On the RTX 5080 profile (Series S and X) `CS_RayMiss_de6b91a6` (variant
/// `06bb6e728c7c99bf`) has a 1x1 texture at its depth's place in every
/// frame of the world, so the estimate for reflections never ran: floors and
/// glass indoors mirrored the sky.
pub(crate) fn opaque_bound() -> Option<f32> {
    static SET: OnceLock<Option<f32>> = OnceLock::new();
    *SET.get_or_init(|| {
        let share = specular()?.share;
        parse_opaque_bound(&std::env::var("VICTORY_AMBIENT_SPECULAR_NO_DEPTH").unwrap_or_default(), share)
    })
}

/// What becomes of the opaque layer's reflections whose rays found nothing
/// (`VICTORY_AMBIENT_SPECULAR_OPAQUE`, read at every dispatch of the miss
/// program, so that `VICTORY_HOT_AB` can change it while the title runs).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum OpaqueSky {
    /// Unset: the estimate along the reflected direction (as before).
    Estimate,
    /// `title`: the title's sky light, as without `VICTORY_AMBIENT_SPECULAR`.
    Title,
    /// `bound[:<k>]`: the title's sky light, no brighter than k times the
    /// light around (the alpha layer's bound, PR #393; k as
    /// `VICTORY_AMBIENT_SPECULAR_NO_DEPTH` takes it, 1 if not given).
    Bound(f32),
}

fn parse_opaque_sky(set: &str, share: f32) -> OpaqueSky {
    let set = set.trim();
    match set {
        "title" | "sky" => OpaqueSky::Title,
        "bound" => OpaqueSky::Bound(OPAQUE_BOUND * share),
        _ => match set.strip_prefix("bound:") {
            Some(k) => OpaqueSky::Bound(
                k.trim().parse::<f32>().ok().filter(|k| k.is_finite() && *k > 0.0).unwrap_or(OPAQUE_BOUND) * share,
            ),
            None => OpaqueSky::Estimate,
        },
    }
}

/// `VICTORY_AMBIENT_SPECULAR_OPAQUE=title|bound[:<k>]` (unset: the estimate,
/// as before; acts only with `VICTORY_AMBIENT_SPECULAR`). The estimate
/// along the reflected direction is made from the light the surfaces on
/// screen send out, each cell weighted by its nearness to the point and not
/// by whether the point's surface faces it: the surface's own cells weigh
/// most. A metal surface sends out only what it reflects, so out of the sun
/// its reflection is made mostly of itself and may stay dark, where the
/// title's rays would find the sky and the sea (run 39: a yacht's hull flat
/// near-black from its shaded side, silver from the sunlit one; not yet
/// shown to be this). `title`
/// gives those rays the title's sky light again; `bound` keeps the sky but
/// bounds it by the light around, which indoors is what keeps floors and
/// eyes from mirroring the sky. Followed live with `VICTORY_HOT_AB`.
pub(crate) fn opaque_sky() -> OpaqueSky {
    let Some(s) = specular() else {
        return OpaqueSky::Estimate;
    };
    static ENV: OnceLock<String> = OnceLock::new();
    let set = crate::hot::over("VICTORY_AMBIENT_SPECULAR_OPAQUE")
        .unwrap_or_else(|| ENV.get_or_init(|| std::env::var("VICTORY_AMBIENT_SPECULAR_OPAQUE").unwrap_or_default()).clone());
    parse_opaque_sky(&set, s.share)
}

/// Whether the bound of the sky light may be asked for the opaque layer
/// ([`opaque_sky`]): set at the start, or switches followed live.
fn opaque_sky_asked() -> bool {
    std::env::var_os("VICTORY_AMBIENT_SPECULAR_OPAQUE").is_some() || std::env::var_os("VICTORY_HOT_AB").is_some()
}

/// The passes of [`bound`] the switches ask for (none unset).
fn extras() -> u32 {
    let mut bits = 0;
    if specular().is_some() && (matches!(alpha(), Alpha::Bound(_)) || opaque_bound().is_some() || opaque_sky_asked()) {
        bits |= bound::GEO;
    }
    if second().is_some() {
        bits |= bound::CAP;
    }
    if specular().is_some() && bound_asked() {
        bits |= bound::AROUND;
    }
    if !reflect_in().is_empty() {
        bits |= bound::HOLD;
    }
    bits
}

/// `VICTORY_AMBIENT_ONCE=1`: the estimate is one bounce of the light the
/// title's own lighting put there, not of the stand-in's too.
///
/// The light the visible surfaces send out (the estimate's source) is that of
/// the frame before, which the stand-in had raised: its own light comes back
/// to it, reflected. With a share `level` of what surfaces send out, and
/// surfaces sending out a share `a` of the light they get (`e` their own),
/// the light settles at `level * e / (1 - level * a)` instead of
/// `level * (a * l + e)`: at 0.8 and walls that send out 0.6, 1.9 times
/// one bounce, more near pale surfaces and lamps (the overexposed rooms).
/// With this switch the raise notes, at the 25 places of each cell that the
/// next keep reads, which share of the light there is the title's own; the
/// keep counts each place's light by that share. Light that is the
/// surface's own (lamps) is counted down as well where the stand-in raised
/// it: shortcut, no albedo to tell the two apart.
fn once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_ONCE").is_some_and(|v| v == "1"))
}

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_AIR").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// `VICTORY_AMBIENT_AIR_NEAR=1` (off: as before): near the eye the air's cap
/// is the lesser of the room's slow mean and the light of the surface seen
/// in that direction, not the slow mean alone. For a milky haze in dark
/// rooms and menus. From VIctory-NVIDIA PR #1930, which is open upstream and
/// has no switch.
fn air_near() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_AIR_NEAR").is_some_and(|v| v == "1"))
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float once;
    float jump; float fresh; float dt; float least;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on the share of the title's own
// light at each of the 25 places of a cell the keep reads (x; y: written).
#define SHARES (2 * CELLS + 1)
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        c /= max(1.0, dot(c, LUMA) / 20.0);
        // Not the stand-in's own light, reflected (`once`).
        float4 share = cells[SHARES + (at.y * CX + at.x) * 25 + y * 5 + x];
        sum += once > 0.0 && share.y > 0.0 ? c * saturate(share.x) : c;
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    // (`jump` > 0, `VICTORY_AMBIENT_SETTLE`: a change of more than that factor
    // either way is taken at once, as a new room is; with `fresh` the fourth
    // part counts the seconds since.)
    float a = max(dot(now, LUMA), 1e-5), b = max(dot(was.rgb, LUMA), 1e-5);
    bool jumped = jump > 0.0 && max(a / b, b / a) > jump;
    float age = was.a > 0.0 && !jumped ? was.a + dt : 0.001;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, jumped ? 1.0 : follow) : now, fresh > 0.0 ? age : 1.0);
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
#ifndef GATHER_X
#define GATHER_X 8
#endif
[RootSignature(RS)]
[numthreads(GATHER_X, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float3 L = cells[i].rgb;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
#ifdef AIR_NEAR
    // (`VICTORY_AMBIENT_AIR_NEAR=1`, VIctory-NVIDIA PR #1930.) Near the eye
    // no more than the surface seen there either: in a dark room with a
    // bright menu or a far lamp in the picture, the slow mean alone let the
    // air before a dark wall glow (a milky haze).
    float seen_luma = max(dot(seen_there, LUMA), 0.0);
    float cap = air * lerp(min(max(dot(cells[CELLS].rgb, LUMA), 0.0), seen_luma), seen_luma, far);
#else
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
#endif
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    // Radiance from the first moments: three times the direction's share
    // for an even spread of directions, a little less for a smooth image.
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
float number(float v) { return isnan(v) || isinf(v) ? 0.0 : max(v, 0.0); }
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    // `width` and `height` are the depth's size, and the pass is dispatched
    // over the image's, which can be smaller (with DLSS Performance the depth
    // follows the title's upscaler context, 1280x720, while the image is the
    // 960x540 render). A write past the image faults the card under vkd3d
    // (Xid 13) where D3D12 drops it, so the image's bounds are checked too,
    // as `reflect_light`, `bound_light` and `clear_air` do.
    uint lw, lh;
    light.GetDimensions(lw, lh);
    if (at.x >= width || at.y >= height || at.x >= lw || at.y >= lh) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * open;
    // A channel that is no number counts for nothing, the others stay: with
    // one the bound below came out 1e-6 and what the title left went black
    // (VIctory-NVIDIA PR #521; what was left is unpacked, always a number).
    found = float3(number(found.r), number(found.g), number(found.b));
    // The floor (`VICTORY_AMBIENT_FLOOR`, a negative constant): a share of the
    // room's slow mean, so a lamp-lit room or a surface facing away from the
    // windows does not go black for want of a second bounce. Taken after the
    // bound of the title's leftover below, which stays the estimate's own:
    // raised by the floor, the bound let the probes' violet memory through
    // outdoors (VIctory-NVIDIA PR #475, `VICTORY_AMBIENT_LEAST`).
    float3 floored = constant < 0.0 ? max(found, cells[CELLS].rgb * -constant * open) : found;
    float3 was = unpack(light[p]);
    // Magenta/violet garbage the probes' memory held (green far under red and
    // blue): dropped, as VIctory-Belobug-AMD does (ambient.rs, "Filter magenta
    // garbage probes"). Seen on an RTX 5080 as a purple-blue glow on a lit
    // sheet of paper in the prison cell; not an AMD-only fault.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    // And the bluer kind of it (blue over 2.5x green and over red): left as
    // a faint violet by the line above. The sky's light keeps green above
    // 0.4x blue, sunsets keep blue low, so neither is touched.
    // (Not with `VICTORY_AMBIENT_MAGENTA=1`.)
#ifndef MAGENTA_ONLY
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
#endif
#ifdef CHROMA_SCRUB
    // (`VICTORY_AMBIENT_CHROMA_SCRUB=1`, VIctory-NVIDIA PR #48.) Acid green
    // (over 2.5x the greater of red and blue) and electric cyan (red under
    // 0.35x the lesser of green and blue) left by unbuilt or stale probes on
    // thin foliage edges: dropped. Daylight, the sky, water, lamps and the
    // bounce off foliage stay within these ratios.
    if (was.g > 2.5 * max(was.r, was.b) && was.g > 0.02) was = 0.0;
    if (was.r < 0.35 * min(was.g, was.b) && max(was.g, was.b) > 0.02) was = 0.0;
#endif
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    // For `fresh` seconds after the light around jumped (a new room) the
    // title's leftover counts for no more than the estimate, then up to
    // `most` times it again (`VICTORY_AMBIENT_SETTLE`).
    float bound = fresh > 0.0 ? lerp(1.0, most, saturate(cells[CELLS].a / fresh)) : most;
    float top = max(dot(found, LUMA) * bound, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    // (`least`: the band's, `VICTORY_AMBIENT_RT`; 1 otherwise)
    float3 now = max(was, floored * least);
#ifdef OUTLIERS
    // (`VICTORY_AMBIENT_PROBE_OUTLIERS=1`, VIctory-NVIDIA PR #1995.) The
    // title's temporal resolve can keep tiles of high light on a dim floor:
    // on dim surfaces, what was left is faded towards the estimate where it
    // was two to five times brighter, before its bound.
    float predicted = max(dot(found, LUMA), 1e-6);
    float reject = (1.0 - smoothstep(0.06, 0.18, predicted)) * smoothstep(2.0, 5.0, has / predicted);
    now = lerp(now, floored * least, reject);
    // (Only what is kept of it counts as the title's own, below.)
    was *= 1.0 - reject;
#endif
    light[p] = pack(now);
    if (once > 0.0) {
        // At the places the next keep reads, the share of the light that is
        // the title's own.
        float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
        uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
        uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
        uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
        if (q.x == uint(p.x) && q.y == uint(p.y)) {
            float share = dot(was, LUMA) / max(dot(now, LUMA), 1e-6);
            cells[SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x] = float4(share, 1.0, 0.0, 0.0);
        }
    }
}
#endif
"#;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
/// (The last 16 bytes: the geometric mean of [`bound::GEO`].)
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS + 1) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    /// The raise with the outliers' fade (`VICTORY_AMBIENT_PROBE_OUTLIERS`),
    /// if asked for and it compiled.
    raise_outliers: Option<ID3D12PipelineState>,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    /// The lean forms asked for (`VICTORY_AMBIENT_LEAN`), if they compiled.
    gather_wide: Option<ID3D12PipelineState>,
    mean_wide: Option<ID3D12PipelineState>,
    /// The passes of [`bound`] asked for, if they compiled: the geometric
    /// mean and the bound of the sky's light ([`bound::GEO`]), the cap of the
    /// second image of light ([`bound::CAP`]).
    geo: Option<ID3D12PipelineState>,
    bound: Option<ID3D12PipelineState>,
    cap: Option<ID3D12PipelineState>,
    /// The light around for reflections without a depth ([`bound::AROUND`]).
    around: Option<ID3D12PipelineState>,
    /// The hold of the resolved reflections ([`bound::HOLD`]).
    hold: Option<ID3D12PipelineState>,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>, bits: u32) -> windows::core::Result<Pass> {
    make_with(device, buffer, bits, extras())
}

/// [`make`], with the passes of [`bound`] named by `extra`.
fn make_with(
    device: &ID3D12Device,
    buffer: impl Fn(u64) -> Option<ID3D12Resource>,
    bits: u32,
    extra: u32,
) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{SOURCE}{}{}", lean::SOURCE, bound::SOURCE), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline(&raise_part(magenta_only(), chroma_scrub(), false), s!("raise"))?;
    let raise_outliers = if probe_outliers() {
        pipeline(&raise_part(magenta_only(), chroma_scrub(), true), s!("raise"))
            .inspect_err(|e| tracing::warn!(%e, "the raise with the outliers' fade could not be made: the plain raise is used (VICTORY_AMBIENT_PROBE_OUTLIERS)"))
            .ok()
    } else {
        None
    };
    let air = pipeline(if air_near() { "AIR\n#define AIR_NEAR" } else { "AIR" }, s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("reflect_light"))?;
    let mut lean_form = |bit, part: &str, entry| {
        (bits & bit != 0)
            .then(|| {
                pipeline(part, entry)
                    .inspect_err(|e| tracing::warn!(error = %e, part, "a lean form of the stand-in did not compile: the plain one runs"))
                    .ok()
            })
            .flatten()
    };
    let gather_wide = lean_form(lean::GATHER_WIDE, "GATHER\n#define GATHER_X 16", s!("gather"));
    let mean_wide = lean_form(lean::MEAN_WIDE, "KEEP\n#define MEAN_WIDE", s!("mean_wide"));
    // Asked for by a switch, each on its own: without it the rest still runs.
    let mut extra_pass = |bit, part: &str, entry| {
        (extra & bit != 0)
            .then(|| {
                pipeline(part, entry)
                    .inspect_err(|e| tracing::warn!(error = %e, part, "a pass of the stand-in asked for did not compile: left out"))
                    .ok()
            })
            .flatten()
    };
    let geo = extra_pass(bound::GEO, "KEEP\n#define GEO_MEAN", s!("geo_mean"));
    let bound = extra_pass(bound::GEO, "REFLECT\n#define BOUND", s!("bound_sky"));
    let cap = extra_pass(bound::CAP, "RAISE\n#define CAP", s!("cap_light"));
    let around = extra_pass(bound::AROUND, "REFLECT\n#define AROUND", s!("bound_light"));
    let hold = extra_pass(bound::HOLD, "RAISE\n#define HOLD", s!("hold"));
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        raise_outliers,
        air,
        reflect,
        gather_wide,
        mean_wide,
        geo,
        bound,
        cap,
        around,
        hold,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
    })
}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn build() -> Option<Pass> {
    let host = host()?;
    make(&host.device, |bytes| host.uav_buffer(bytes), lean::lean())
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
        .ok()
}

/// Whether the passes are made by a thread of ours and left out until they
/// are (`VICTORY_AMBIENT_ASIDE=1`). Made by the list thread that first wants
/// them, the seven creations took the driver as long as the title's own
/// pipelines in a run with an empty cache, tens of seconds; the list threads
/// behind it waited too, the submission they were translating stood at the
/// head of the line, and the present behind it with the title's thread in it
/// past the title's 30 s watchdog.
fn aside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_ASIDE").is_some_and(|v| v == "1"))
}

fn pass() -> Option<&'static Pass> {
    if !aside() {
        return PASS.get_or_init(build).as_ref();
    }
    static ASKED: std::sync::Once = std::sync::Once::new();
    ASKED.call_once(|| {
        let made = std::thread::Builder::new()
            .name("victory-ambient".into())
            .spawn(|| {
                let began = std::time::Instant::now();
                PASS.get_or_init(build);
                tracing::info!(
                    ms = began.elapsed().as_millis() as u64,
                    "the passes of the stand-in for the indirect light are made"
                );
            });
        if let Err(e) = made {
            tracing::warn!(error = %e, "no thread to make the stand-in for the indirect light");
            let _ = PASS.set(None);
        }
    });
    PASS.get()?.as_ref()
}

/// For the light of a mirror's view ([`crate::mirror`]): what the resolve's
/// stand-in gives a room, to be given to the mirror's view too. The cells
/// (their last one the slow mean of the light the picture sends out) and the
/// points (each colour's light at a place of the picture, in `w`), both
/// buffers in the unordered access state; the share of the estimate and the
/// constant. `None` while the stand-in is off or has kept no frame yet
/// (VIctory-NVIDIA PR #1762).
pub(crate) fn around() -> Option<(&'static ID3D12Resource, &'static ID3D12Resource, f32, f32)> {
    let (level, constant) = match set() {
        Set::Off => return None,
        Set::Estimate(level) => (level, 0.0),
        Set::Constant(level) => (0.0, level),
    };
    if constant == 0.0 && !KEPT.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let pass = pass()?;
    Some((&pass.cells, &pass.points, level, constant))
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the points have been gathered once (by either stand-in): what
/// [`without_depth`] may read of them.
static GATHERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `VICTORY_AMBIENT_SPECULAR_BOUND=1` (off by default, as upstream has it): a
/// dispatch of the miss program whose tables hold the rays' image and no
/// depth of the picture is followed all the same, by [`without_depth`].
///
/// Why: in the title's first minutes (the office of the opening, sessions
/// 2026-11-28 00:37 and 00:45 of PR #124's author) the place of the depth
/// held a 1x1 texture and no table entry was a depth of twice the image's
/// size, so the stand-in ran in no frame for about three minutes: 241 to 570
/// dispatches every ten seconds left with the sky's light, in a room a
/// hundred times darker. Skin, glasses and eyes mirrored the sky.
/// `VICTORY_AMBIENT_SPECULAR_NO_DEPTH` ([`opaque_bound`]) takes the opaque
/// layer's such dispatches first when both are set.
fn bound_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_SPECULAR_BOUND").is_some_and(|v| v == "1"))
}

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's but for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program it followed, frames they were in,
    /// and those it left as they were: of water, and before a frame's
    /// light was kept (or no tables).
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    last_frame: AtomicU64,
    /// Bit 0 opaque surfaces, 1 alpha, 2 water, 3 others.
    layers: AtomicU64,
    /// Dispatches whose sky light was bounded ([`alpha`], [`opaque_bound`]).
    bounded: AtomicU64,
    /// Those followed without a depth ([`without_depth`]).
    around: AtomicU64,
    /// Of the opaque layer, left as the title has it ([`opaque_sky`]).
    title: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
    bounded: AtomicU64::new(0),
    around: AtomicU64::new(0),
    title: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    /// Its sky light bounded ([`after`]'s `bound`).
    Bounded,
    /// Followed without a depth ([`without_depth`]).
    Around,
    Water,
    NotReady,
    /// The opaque layer left as the title has it ([`opaque_sky`]).
    Title,
}

/// Counts what came of a dispatch of the miss program; every ten seconds an
/// info line says it, so a run shows that the stand-in ran and where.
pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Bounded => {
            s.bounded.fetch_add(1, Relaxed);
        }
        MissNote::Around => {
            s.around.fetch_add(1, Relaxed);
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotReady => {
            s.not_ready.fetch_add(1, Relaxed);
        }
        MissNote::Title => {
            s.title.fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0 });
    tracing::info!(
        "a stand-in for reflections (VICTORY_AMBIENT_SPECULAR={share},{sky}) in the last {:.0} s: \
         {} frames, {} dispatches of CS_RayMiss followed (surfaces: {}), each by an estimate along \
         the reflected direction put in right after it (before CS_ResolveScreenSpace); {} \
         kept the title's sky light, bounded by the light around (the alpha layer: {:?}; the opaque layer \
         where the program has no depth of the picture: {:?}); {} of water or the alpha layer \
         and {} before a frame's light was kept left as the title had them; {} without a depth among their tables \
         given the light around instead, whatever its direction (VICTORY_AMBIENT_SPECULAR_BOUND=1: now {}); \
         {} of the opaque layer left with the title's sky light (VICTORY_AMBIENT_SPECULAR_OPAQUE now: {:?})",
        now.duration_since(since).as_secs_f32(),
        s.frames.swap(0, Relaxed),
        s.ran.swap(0, Relaxed),
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        s.bounded.swap(0, Relaxed),
        alpha(),
        opaque_bound(),
        s.water.swap(0, Relaxed),
        s.not_ready.swap(0, Relaxed),
        s.around.swap(0, Relaxed),
        if bound_asked() { "on" } else { "off" },
        s.title.swap(0, Relaxed),
        opaque_sky(),
    );
}

/// After a dispatch of the miss program whose tables hold the rays' image
/// (`views.image`) and no depth of the picture, in `list` with the program's
/// view heap set ([`bound_asked`]). No point and no normal can be had, so no
/// reflected direction: every texel takes the light the points gathered
/// around the surface seen there (the last gather's, by its place on
/// screen), and the room's slow mean before any were gathered. The
/// screen-space resolve that comes next still writes what it found over it,
/// as after [`after`]. Replaces the list's compute root signature and
/// pipeline; false if it recorded nothing (the switch is off, the builder
/// runs, or no frame's light was kept yet).
pub(crate) fn without_depth(list: &HostList, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(Specular { share, sky }) = specular() else {
        return false;
    };
    if !bound_asked() || crate::pipeline::builder_runs() || !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    let Some(around) = &pass.around else {
        return false;
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            size = ?views.size,
            share,
            sky,
            "a stand-in for reflections without the scene's depth (VICTORY_AMBIENT_SPECULAR_BOUND=1)"
        );
    });
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let gathered = if GATHERED.load(Ordering::Relaxed) { 1.0f32 } else { 0.0 };
    let mut words = [0u32; 16];
    for (to, v) in words.iter_mut().zip([share, sky, gathered]) {
        *to = v.to_bits();
    }
    let l = &list.list;
    // SAFETY: an open list with the heap of the view set; the title's program
    // has just written the image through this view, so its texture is in the
    // state the view needs; the pass reads no depth (the table is given the
    // image's view); buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.image);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(around);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
        uav_barrier(l);
    }
    true
}

/// The settings the passes' constants carry besides the role's level and
/// constant, as they stand for one dispatch.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Knobs {
    strength: f32,
    radius: f32,
    air: f32,
    once: bool,
    /// [`floor`]; 0: none.
    floor: f32,
    /// The slow mean's step, and [`Settle`]'s jump and fresh (0: none), and
    /// the seconds since the last keeping.
    follow: f32,
    jump: f32,
    fresh: f32,
    dt: f32,
    /// [`bounds`].
    least: f32,
    most: f32,
}

impl Knobs {
    /// The switches' values; `rays`: the builder runs.
    fn now(rays: bool, dt_ms: f32) -> Knobs {
        let [strength, radius] = shade();
        let (least, most) = bounds(rt_band(), rays, most_set());
        Knobs {
            strength,
            radius,
            air: air(),
            once: once(),
            floor: floor(),
            follow: follow_of(settle(), dt_ms),
            jump: settle().map_or(0.0, |s| s.jump),
            fresh: settle().map_or(0.0, |s| s.fresh),
            dt: dt_ms / 1000.0,
            least,
            most,
        }
    }
}

/// The passes' root constants. The first twelve are what they were before
/// the floor, the settling and the band; the last four (jump, fresh, the
/// seconds since the last keeping, least) leave the passes as they were at
/// 0, 0, any, 1.
fn constants(role: Role, level: f32, constant: f32, depth_size: [u32; 2], k: &Knobs) -> [u32; 16] {
    // With the estimate, its floor goes to the raise as a negative constant.
    let slot = if role == Role::Resolve && constant == 0.0 && k.floor > 0.0 { -k.floor } else { constant };
    let mut words = [0u32; 16];
    for (to, v) in words.iter_mut().zip([level, slot, k.strength, k.radius, 0.1, 0.45]) {
        *to = v.to_bits();
    }
    words[6] = depth_size[0];
    words[7] = depth_size[1];
    words[8] = k.follow.to_bits();
    words[9] = k.most.to_bits();
    words[10] = k.air.to_bits();
    words[11] = if k.once { 1.0f32 } else { 0.0 }.to_bits();
    words[12] = k.jump.to_bits();
    words[13] = k.fresh.to_bits();
    words[14] = k.dt.to_bits();
    words[15] = k.least.to_bits();
    words
}

/// Dispatches the switches acted in since the last line: raises with a
/// floor, keepings settled by the clock, raises in the band with rays.
static KNOBS_USED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Counts what the floor, the settling and the band acted on; every ten
/// seconds, while one of them is set, an info line says it.
fn note_knobs(role: Role, constant: f32, k: &Knobs) {
    use AtomicOrdering::Relaxed;
    let band = rt_band().is_some();
    if k.floor == 0.0 && settle().is_none() && !band {
        return;
    }
    if role == Role::Resolve && constant == 0.0 && k.floor > 0.0 {
        KNOBS_USED[0].fetch_add(1, Relaxed);
    }
    if role == Role::Radiance && settle().is_some() {
        KNOBS_USED[1].fetch_add(1, Relaxed);
    }
    if role == Role::Resolve && band && (k.least, k.most) != (1.0, 4.0) {
        KNOBS_USED[2].fetch_add(1, Relaxed);
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    tracing::info!(
        "the stand-in's switches in the last {:.0} s: {} raises with a floor (VICTORY_AMBIENT_FLOOR={}), \
         {} keepings settled by the clock (VICTORY_AMBIENT_SETTLE={:?}), \
         {} raises in the band with rays (VICTORY_AMBIENT_RT={:?})",
        now.duration_since(since).as_secs_f32(),
        KNOBS_USED[0].swap(0, Relaxed),
        k.floor,
        KNOBS_USED[1].swap(0, Relaxed),
        settle(),
        KNOBS_USED[2].swap(0, Relaxed),
        rt_band(),
    );
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing. `bound`, for [`Role::Miss`]: the image's sky light
/// is only bounded, by that multiple of the light around ([`alpha`],
/// [`opaque_bound`]); nothing of the depth is read.
pub(crate) fn after(list: &HostList, role: Role, views: &Views, bound: Option<f32>) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let rays = crate::pipeline::builder_runs();
    let (level, constant) = match (role, set(), specular()) {
        // (Not with rays: [`on`] may hold for the band's sake.)
        (Role::Miss, _, Some(s)) if !rays => bound.map_or((s.share, s.sky), |k| (k, 0.0)),
        (Role::Miss, _, _) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
    };
    let estimate = role == Role::Miss || constant == 0.0;
    if role != Role::Radiance && estimate && !KEPT.load(Ordering::Relaxed) {
        if role == Role::Miss {
            note_miss(MissNote::NotReady);
        }
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    // (Its pass did not compile: as without the switch.)
    if role == Role::Miss && bound.is_some() && pass.bound.is_none() {
        return false;
    }
    // The traced reflections are the title's own while its rays run.
    if role == Role::Reflect && (pass.hold.is_none() || rays) {
        return false;
    }
    // Milliseconds since the last keeping (the slow mean's step).
    let dt_ms = if role == Role::Radiance {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        keep_ms(now, LAST.swap(now, AtomicOrdering::Relaxed))
    } else {
        33.0
    };
    let knobs = Knobs::now(rays, dt_ms);
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 5 {
            *said += 1;
            tracing::info!(
                ?role,
                size = ?views.size,
                level,
                constant,
                floor = knobs.floor,
                follow = knobs.follow,
                least = knobs.least,
                most = knobs.most,
                "a stand-in for the indirect light"
            );
        }
    }
    note_knobs(role, constant, &knobs);
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let mut words = constants(role, level, constant, views.depth_size, &knobs);
    if role == Role::Reflect {
        words[9] = reflect().to_bits();
    }
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        // The points of this depth (`VICTORY_AMBIENT_LEAN`: in groups of
        // 32, or left out when the list's last gather made them).
        let points = || {
            GATHERED.store(true, Ordering::Relaxed);
            if !lean::gather_needed(list, views.depth.ptr, views.depth_size) {
                return;
            }
            run(&pass.place, 8, 9, 1);
            match pass.gather_wide.as_ref().filter(|_| lean::has(lean::GATHER_WIDE)) {
                Some(wide) => run(wide, 10, 45, 1),
                None => run(&pass.gather, 20, 45, 1),
            }
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                match pass.mean_wide.as_ref().filter(|_| lean::has(lean::MEAN_WIDE)) {
                    Some(wide) => run(wide, 1, 1, 1),
                    None => run(&pass.mean, 1, 1, 1),
                }
                if let Some(geo) = &pass.geo {
                    run(geo, 1, 1, 1);
                }
                lean::kept();
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air => run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2)),
            Role::Resolve => {
                if constant == 0.0 {
                    points();
                }
                // (Asked only with the form made: the builder's check can wait.)
                let raise = match &pass.raise_outliers {
                    Some(outliers) if fades_outliers(true, crate::pipeline::builder_runs()) => outliers,
                    _ => &pass.raise,
                };
                run(raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::Reflect => {
                if let Some(hold) = &pass.hold {
                    run(hold, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                    note_held();
                }
            }
            // The bound reads the cells' means alone, as the last keep left
            // them.
            Role::Miss if bound.is_some() => {
                if let Some(bound) = &pass.bound {
                    run(bound, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                }
            }
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame.
                points();
                run(&pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
        }
    }
    true
}

/// Where the resolve writes its second image of light (as [`LIGHT`]:
/// R9G9B9E5 as 32-bit integers, of the picture's size, another texture).
pub(crate) const SECOND_LIGHT: (u8, u32) = (1, 160);

fn parse_second(set: &str) -> Option<f32> {
    match set.trim() {
        "" | "0" | "off" => None,
        set => Some(set.parse::<f32>().ok().filter(|k| k.is_finite() && *k > 0.0).unwrap_or(1.0)),
    }
}

/// `VICTORY_AMBIENT_SECOND=<multiple>` (unset or `0`: as the title has it):
/// the most the resolve's second image of light keeps, as a multiple of the
/// estimate's light around the point. `None` without the estimate.
///
/// A probe, off unless asked for (PR #393). At 0.001 (RTX 5080, Series X,
/// 2026-11-27) the blue-violet sheets of paper by the cell's bunk stayed as
/// they were and dark blocks appeared on the wall beside the window: the
/// image is not where that light comes from, and opaque walls do read it.
pub(crate) fn second() -> Option<f32> {
    static SET: OnceLock<Option<f32>> = OnceLock::new();
    *SET.get_or_init(|| match set() {
        Set::Estimate(_) => parse_second(&std::env::var("VICTORY_AMBIENT_SECOND").unwrap_or_default()),
        _ => None,
    })
}

/// Right after [`after`] for [`Role::Resolve`], which left the points and
/// its root signature set: the second image of light is capped
/// ([`second`]). `views.image` is that image's view.
pub(crate) fn cap_second(list: &HostList, views: &Views, multiple: f32) -> bool {
    let (Some(pass), Set::Estimate(level)) = (pass(), set()) else {
        return false;
    };
    let Some(cap) = &pass.cap else {
        return false;
    };
    if !KEPT.load(AtomicOrdering::Relaxed) {
        return false;
    }
    let mut words = [0u32; 16];
    for (to, v) in words.iter_mut().zip([level, 0.0, 0.0, 0.0, 0.1, 0.45]) {
        *to = v.to_bits();
    }
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[9] = multiple.to_bits();
    let l = &list.list;
    // SAFETY: as in `after`, whose root signature, depth and buffers are
    // still set in this list; the image's view is of the same heap.
    unsafe {
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetPipelineState(cap);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
        uav_barrier(l);
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(size = ?views.size, multiple, "a stand-in for the indirect light: the resolve's second image of light is capped (VICTORY_AMBIENT_SECOND)"));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn specular_settings() {
        assert_eq!(parse_specular(""), None);
        assert_eq!(parse_specular("0"), None);
        assert_eq!(parse_specular("off"), None);
        assert_eq!(parse_specular("1"), Some(Specular { share: 1.0, sky: 0.0 }));
        assert_eq!(parse_specular("0.6, 0.25"), Some(Specular { share: 0.6, sky: 0.25 }));
        assert_eq!(parse_specular("0.6,7"), Some(Specular { share: 0.6, sky: 1.0 }));
        assert_eq!(parse_specular("0.6,x"), Some(Specular { share: 0.6, sky: 0.0 }));
    }

    #[test]
    fn opaque_layer_sky_settings() {
        assert_eq!(parse_opaque_sky("", 1.0), OpaqueSky::Estimate, "unset: the estimate, as before");
        assert_eq!(parse_opaque_sky("estimate", 1.0), OpaqueSky::Estimate);
        assert_eq!(parse_opaque_sky(" title ", 1.0), OpaqueSky::Title);
        assert_eq!(parse_opaque_sky("bound", 0.5), OpaqueSky::Bound(0.5));
        assert_eq!(parse_opaque_sky("bound:4", 1.0), OpaqueSky::Bound(4.0));
        assert_eq!(parse_opaque_sky("bound:-2", 1.0), OpaqueSky::Bound(1.0));
    }

    #[test]
    fn alpha_layer_settings() {
        assert_eq!(parse_alpha(""), Alpha::Estimate, "unset: the estimate, as before");
        assert_eq!(parse_alpha("1"), Alpha::Estimate);
        assert_eq!(parse_alpha("estimate"), Alpha::Estimate);
        assert_eq!(parse_alpha("bound"), Alpha::Bound(ALPHA_BOUND));
        assert_eq!(parse_alpha(" bound:2.5 "), Alpha::Bound(2.5));
        assert_eq!(parse_alpha("bound:0"), Alpha::Bound(ALPHA_BOUND));
        assert_eq!(parse_alpha("bound:nan"), Alpha::Bound(ALPHA_BOUND));
        assert_eq!(parse_alpha("0"), Alpha::Title);
        assert_eq!(parse_alpha("title"), Alpha::Title);
    }

    #[test]
    fn opaque_layer_without_depth() {
        assert_eq!(parse_opaque_bound("", 1.0), None, "unset: the title's sky, as before");
        assert_eq!(parse_opaque_bound("x", 0.5), Some(OPAQUE_BOUND * 0.5));
        assert_eq!(parse_opaque_bound(" 2 ", 0.5), Some(1.0));
        assert_eq!(parse_opaque_bound("0", 1.0), None);
        assert_eq!(parse_opaque_bound("off", 1.0), None);
    }

    #[test]
    fn second_light_setting() {
        assert_eq!(parse_second(""), None);
        assert_eq!(parse_second("1"), Some(1.0));
        assert_eq!(parse_second("0.5"), Some(0.5));
        assert_eq!(parse_second("x"), Some(1.0));
        assert_eq!(parse_second("0"), None);
        assert_eq!(parse_second("off"), None);
    }

    #[test]
    fn reflections_hold_settings() {
        assert_eq!(parse_reflect(""), 0.0);
        assert_eq!(parse_reflect("off"), 0.0);
        assert_eq!(parse_reflect("0"), 0.0);
        assert_eq!(parse_reflect(" 1.5 "), 1.5);
        assert_eq!(parse_reflect_in(" CS_TemporalResolve2_Opaque, ,CS_TemporalResolve1_Alpha "), [
            "CS_TemporalResolve2_Opaque",
            "CS_TemporalResolve1_Alpha"
        ]);
        assert!(parse_reflect_in("").is_empty());
        let named = parse_reflect_in("CS_TemporalResolve2_Opaque");
        assert_eq!(role_in(b"..CS_TemporalResolve2_Opaque_1234abcd..", &named), Some(Role::Reflect));
        assert_eq!(role_in(b"..CS_TemporalResolve2_Opaque_1234abcd..", &[]), None, "unset: no role");
        // A text never takes a program of the other roles.
        let wide = parse_reflect_in("CS_");
        assert_eq!(role_in(b"..CS_RayMiss_de6b91a6_Wrapped..", &wide), Some(Role::Miss));
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"CS_TemporalResolve"), None);
        assert_eq!(role(b"..CS_RayMiss_de6b91a6_Wrapped.."), Some(Role::Miss));
        assert_eq!(role(b"..CS_RayMiss_Volumetrics_3c5d8c00_Wrapped.."), None);
        assert_eq!(role(b"..CS_ScreenProbe_RayMiss_80a88544_Wrapped.."), None);
    }

    /// The keep and raise as they act on the light, frame after frame, for
    /// surfaces that send out `a` of the light they get and the title's own
    /// light `title` on each (`VICTORY_AMBIENT_ONCE`'s model): the light it
    /// settles at on each surface.
    fn settle(level: f32, a: f32, title: &[f32], once: bool) -> Vec<f32> {
        let mut light = title.to_vec();
        let mut share = vec![1.0f32; title.len()];
        for _ in 0..500 {
            // Keep: what the surfaces sent out (the frame before), counted by
            // the share of the title's own light there with `once`.
            let sent: f32 = light
                .iter()
                .zip(&share)
                .map(|(l, s)| a * l * if once { *s } else { 1.0 })
                .sum::<f32>()
                / title.len() as f32;
            // Raise: never below the title's own light.
            for (i, t) in title.iter().enumerate() {
                light[i] = t.max(level * sent);
                share[i] = t / light[i].max(1e-6);
            }
        }
        light
    }

    /// Without it the stand-in's own light comes back to it: a lit wall and a
    /// dark one settle at `level a t / 2 / (1 - level a / 2)` on the dark one,
    /// a third more than one bounce at walls that send out 0.6, three
    /// quarters more at 0.9. With it, one bounce of the title's light.
    #[test]
    fn once_is_one_bounce_of_the_titles_light() {
        for a in [0.6f32, 0.9] {
            let one_bounce = 0.8 * a * 1.0 / 2.0;
            let fed = settle(0.8, a, &[1.0, 0.0], false)[1];
            let once = settle(0.8, a, &[1.0, 0.0], true)[1];
            assert!(
                (fed - one_bounce / (1.0 - 0.8 * a / 2.0)).abs() < 1e-4,
                "a={a}: fed back {fed}"
            );
            assert!((once - one_bounce).abs() < 1e-4, "a={a}: once {once}");
            assert!(fed > 1.3 * once);
        }
        // Where the title's light is above the estimate nothing changes.
        assert_eq!(settle(0.8, 0.6, &[1.0, 1.0], true), vec![1.0, 1.0]);
    }

    #[test]
    fn settings_of_the_floor_the_settling_and_the_band() {
        assert_eq!(parse_floor(""), 0.0);
        assert_eq!(parse_floor("0"), 0.0);
        assert_eq!(parse_floor("-1"), 0.0);
        assert_eq!(parse_floor("0.3"), 0.3);
        assert_eq!(parse_settle(""), None);
        assert_eq!(parse_settle("0"), None, "0: as before");
        assert_eq!(parse_settle("250"), Some(Settle { ms: 250.0, jump: 3.0, fresh: 0.0 }));
        assert_eq!(parse_settle("400, 0, 2"), Some(Settle { ms: 400.0, jump: 0.0, fresh: 2.0 }));
        assert_eq!(parse_band("0.5,1.5"), Some(Band { least: 0.5, most: 1.5, level: 0.8 }));
        assert_eq!(parse_band("1,1,0.6"), Some(Band { least: 1.0, most: 1.0, level: 0.6 }));
        // The top is never under the floor; a missing top is four times.
        assert_eq!(parse_band("2,1"), Some(Band { least: 2.0, most: 2.0, level: 0.8 }));
        assert_eq!(parse_band("0.7"), Some(Band { least: 0.7, most: 4.0, level: 0.8 }));
        assert_eq!(parse_band(""), None);
        assert_eq!(parse_band("x,1"), None);
        // The band holds only while the builder runs.
        let band = parse_band("0.5,1.5");
        assert_eq!(bounds(band, true, None), (0.5, 1.5));
        assert_eq!(bounds(band, false, None), (1.0, 4.0));
        assert_eq!(bounds(None, true, None), (1.0, 4.0));
        // `VICTORY_AMBIENT_MOST` stands for the 4, not for the band.
        assert_eq!(bounds(None, false, Some(2.0)), (1.0, 2.0));
        assert_eq!(bounds(band, false, Some(0.0)), (1.0, 0.0));
        assert_eq!(bounds(band, true, Some(2.0)), (0.5, 1.5));
        assert_eq!(parse_most(""), None);
        assert_eq!(parse_most("x"), None);
        assert_eq!(parse_most("-1"), None);
        assert_eq!(parse_most(" 0 "), Some(0.0));
        assert_eq!(parse_most("2.5"), Some(2.5));
    }

    /// The knobs with every new switch unset.
    fn unset(dt_ms: f32) -> Knobs {
        Knobs {
            strength: 1.0,
            radius: 0.6,
            air: 0.0,
            once: false,
            floor: 0.0,
            follow: follow_of(None, dt_ms),
            jump: 0.0,
            fresh: 0.0,
            dt: dt_ms / 1000.0,
            least: 1.0,
            most: 4.0,
        }
    }

    /// Unset, the first twelve constants are what `after` gave before the
    /// switches, for every role and mode; the floor changes only the raise's
    /// constant, and only with the estimate.
    #[test]
    fn unset_the_constants_are_as_before() {
        for role in [Role::Resolve, Role::Radiance, Role::Air, Role::Miss] {
            for (level, constant) in [(0.8, 0.0), (0.0, 0.3), (1.0, 0.25)] {
                let k = unset(100.0);
                let words = constants(role, level, constant, [1280, 720], &k);
                let mut before = [0u32; 12];
                for (to, v) in before.iter_mut().zip([level, constant, 1.0, 0.6, 0.1, 0.45]) {
                    *to = v.to_bits();
                }
                before[6] = 1280;
                before[7] = 720;
                before[8] = 0.04f32.to_bits();
                before[9] = 4.0f32.to_bits();
                before[10] = 0.0f32.to_bits();
                before[11] = 0.0f32.to_bits();
                assert_eq!(words[..12], before, "{role:?} {level} {constant}");
                assert_eq!([words[12], words[13], words[15]], [0, 0, 1.0f32.to_bits()]);
                let floored = constants(role, level, constant, [1280, 720], &Knobs { floor: 0.5, ..k });
                let raise_with_estimate = role == Role::Resolve && constant == 0.0;
                assert_eq!(f32::from_bits(floored[1]), if raise_with_estimate { -0.5 } else { constant });
            }
        }
    }

    /// At 10 frames a second the slow mean took 5.6 s to go 90% of the way
    /// (0.04 a frame); settled by the clock at 250 ms it takes 0.6 s, at any
    /// frame rate.
    #[test]
    fn the_slow_mean_settles_by_the_clock() {
        let time_to_90 = |settle: Option<Settle>, dt_ms: f32| {
            let mut left = 1.0f32;
            let mut ms = 0.0;
            while left > 0.1 {
                left *= 1.0 - follow_of(settle, dt_ms);
                ms += dt_ms;
            }
            ms
        };
        assert_eq!(follow_of(None, 100.0), 0.04);
        assert_eq!(follow_of(None, 33.0), 0.04, "unset: a share a frame, as before");
        assert!((time_to_90(None, 100.0) - 5700.0).abs() < 1.0);
        let settle = parse_settle("250");
        for dt in [33.0, 100.0] {
            let t = time_to_90(settle, dt);
            assert!((550.0..=700.0).contains(&t), "{dt} ms frames: {t} ms");
        }
        assert_eq!(keep_ms(1000, 0), 33.0, "the first keeping");
        assert_eq!(keep_ms(5000, 1000), 33.0, "after a pause");
        assert_eq!(keep_ms(1100, 1000), 100.0);
    }

    /// The pieces of the raise that only its forms have
    /// (`VICTORY_AMBIENT_CHROMA_SCRUB`, `VICTORY_AMBIENT_PROBE_OUTLIERS`).
    const CHROMA_FORM: &str = "#ifdef CHROMA_SCRUB
    // (`VICTORY_AMBIENT_CHROMA_SCRUB=1`, VIctory-NVIDIA PR #48.) Acid green
    // (over 2.5x the greater of red and blue) and electric cyan (red under
    // 0.35x the lesser of green and blue) left by unbuilt or stale probes on
    // thin foliage edges: dropped. Daylight, the sky, water, lamps and the
    // bounce off foliage stay within these ratios.
    if (was.g > 2.5 * max(was.r, was.b) && was.g > 0.02) was = 0.0;
    if (was.r < 0.35 * min(was.g, was.b) && max(was.g, was.b) > 0.02) was = 0.0;
#endif
";
    const OUTLIERS_FORM: &str = "#ifdef OUTLIERS
    // (`VICTORY_AMBIENT_PROBE_OUTLIERS=1`, VIctory-NVIDIA PR #1995.) The
    // title's temporal resolve can keep tiles of high light on a dim floor:
    // on dim surfaces, what was left is faded towards the estimate where it
    // was two to five times brighter, before its bound.
    float predicted = max(dot(found, LUMA), 1e-6);
    float reject = (1.0 - smoothstep(0.06, 0.18, predicted)) * smoothstep(2.0, 5.0, has / predicted);
    now = lerp(now, floored * least, reject);
    // (Only what is kept of it counts as the title's own, below.)
    was *= 1.0 - reject;
#endif
";

    /// The passes' source as it was before the floor, the settling and the
    /// band: each piece they added taken out (checked against the length
    /// and FNV-1a of the parent commit's source).
    fn source_before() -> String {
        const UNDO: [(&str, &str); 13] = [
            // (the two forms of the raise asked for by switches)
            (CHROMA_FORM, ""),
            (OUTLIERS_FORM, ""),
            // (the scrub of the estimate's channels, VIctory-NVIDIA PR #521)
            ("float number(float v) { return isnan(v) || isinf(v) ? 0.0 : max(v, 0.0); }\n", ""),
            (
                "    // A channel that is no number counts for nothing, the others stay: with
    // one the bound below came out 1e-6 and what the title left went black
    // (VIctory-NVIDIA PR #521; what was left is unpacked, always a number).
    found = float3(number(found.r), number(found.g), number(found.b));
",
                "",
            ),
            // (the air's cap near the eye, `VICTORY_AMBIENT_AIR_NEAR`)
            (
                "#ifdef AIR_NEAR
    // (`VICTORY_AMBIENT_AIR_NEAR=1`, VIctory-NVIDIA PR #1930.) Near the eye
    // no more than the surface seen there either: in a dark room with a
    // bright menu or a far lamp in the picture, the slow mean alone let the
    // air before a dark wall glow (a milky haze).
    float seen_luma = max(dot(seen_there, LUMA), 0.0);
    float cap = air * lerp(min(max(dot(cells[CELLS].rgb, LUMA), 0.0), seen_luma), seen_luma, far);
#else
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
#endif
",
                "    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
",
            ),
            ("num32BitConstants=16", "num32BitConstants=12"),
            // (the lean gather's group width, `VICTORY_AMBIENT_LEAN`)
            ("#ifdef GATHER\n#ifndef GATHER_X\n#define GATHER_X 8\n#endif\n", "#ifdef GATHER\n"),
            ("[numthreads(GATHER_X, 2, 1)]", "[numthreads(8, 2, 1)]"),
            ("\n    float jump; float fresh; float dt; float least;", ""),
            (
                "    // (`jump` > 0, `VICTORY_AMBIENT_SETTLE`: a change of more than that factor
    // either way is taken at once, as a new room is; with `fresh` the fourth
    // part counts the seconds since.)
    float a = max(dot(now, LUMA), 1e-5), b = max(dot(was.rgb, LUMA), 1e-5);
    bool jumped = jump > 0.0 && max(a / b, b / a) > jump;
    float age = was.a > 0.0 && !jumped ? was.a + dt : 0.001;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, jumped ? 1.0 : follow) : now, fresh > 0.0 ? age : 1.0);",
                "    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, follow) : now, 1.0);",
            ),
            (
                "    // The floor (`VICTORY_AMBIENT_FLOOR`, a negative constant): a share of the
    // room's slow mean, so a lamp-lit room or a surface facing away from the
    // windows does not go black for want of a second bounce. Taken after the
    // bound of the title's leftover below, which stays the estimate's own:
    // raised by the floor, the bound let the probes' violet memory through
    // outdoors (VIctory-NVIDIA PR #475, `VICTORY_AMBIENT_LEAST`).
    float3 floored = constant < 0.0 ? max(found, cells[CELLS].rgb * -constant * open) : found;
",
                "",
            ),
            (
                "    // (Not with `VICTORY_AMBIENT_MAGENTA=1`.)
#ifndef MAGENTA_ONLY
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
#endif
",
                "    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
",
            ),
            (
                "    // For `fresh` seconds after the light around jumped (a new room) the
    // title's leftover counts for no more than the estimate, then up to
    // `most` times it again (`VICTORY_AMBIENT_SETTLE`).
    float bound = fresh > 0.0 ? lerp(1.0, most, saturate(cells[CELLS].a / fresh)) : most;
    float top = max(dot(found, LUMA) * bound, 1e-6);",
                "    float top = max(dot(found, LUMA) * most, 1e-6);",
            ),
        ];
        let mut text = SOURCE.to_owned();
        for (new, old) in UNDO {
            assert_eq!(text.matches(new).count(), 1, "{new}");
            text = text.replacen(new, old, 1);
        }
        let least = "    // (`least`: the band's, `VICTORY_AMBIENT_RT`; 1 otherwise)\n    float3 now = max(was, floored * least);";
        assert_eq!(text.matches(least).count(), 1);
        text = text.replacen(least, "    float3 now = max(was, found);", 1);
        let fnv = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
        assert_eq!((text.len(), fnv), (12260, 0xc151_8692_e31f_a9d2), "the parent commit's source");
        text
    }

    /// A device of its own on the default adapter (the integrated Radeon under
    /// `radv-env.sh`), a list, and the passes' buffers in memory both sides
    /// see.
    struct Rig {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        done: u64,
    }

    /// The picture of the raise test.
    const W: u32 = 16;
    const H: u32 = 16;

    impl Rig {
        fn new() -> Option<Rig> {
            // SAFETY: plain object creation on a device of our own.
            unsafe {
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(None, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
                let device = device?;
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                    .ok()?;
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                Some(Rig { device, queue, allocator, list, fence, done: 0 })
            }
        }

        /// A buffer the card and the CPU share, mapped.
        fn shared(&self, bytes: u64) -> (ID3D12Resource, *mut u8) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut buffer: Option<ID3D12Resource> = None;
            let mut data = std::ptr::null_mut();
            // SAFETY: plain buffer creation and a persistent mapping.
            unsafe {
                self.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
                    .unwrap();
                let buffer = buffer.unwrap();
                buffer.Map(0, None, Some(&mut data)).unwrap();
                std::ptr::write_bytes(data.cast::<u8>(), 0, bytes as usize);
                (buffer, data.cast())
            }
        }

        /// A W x H texture of one 32-bit channel, in the copy destination state.
        fn texture(&self, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT, uav: bool) -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(W),
                Height: H,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
                ..Default::default()
            };
            let mut texture: Option<ID3D12Resource> = None;
            // SAFETY: plain texture creation.
            unsafe {
                self.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut texture)
                    .unwrap();
            }
            texture.unwrap()
        }

        /// Runs what the list holds and waits for it.
        fn run(&mut self) {
            self.done += 1;
            // SAFETY: our own list, queue and fence.
            unsafe {
                self.list.Close().unwrap();
                let list: ID3D12CommandList = windows::core::Interface::cast(&self.list).unwrap();
                self.queue.ExecuteCommandLists(&[Some(list)]);
                self.queue.Signal(&self.fence, self.done).unwrap();
                let began = std::time::Instant::now();
                while self.fence.GetCompletedValue() < self.done {
                    assert!(began.elapsed().as_secs() < 20, "the card did not finish");
                    std::thread::yield_now();
                }
                self.allocator.Reset().unwrap();
                self.list.Reset(&self.allocator, None).unwrap();
            }
        }
    }

    /// The copy of a W x H texture of 32-bit texels to or from a buffer with
    /// rows of 256 bytes.
    fn footprint(buffer: &ID3D12Resource, texture: &ID3D12Resource, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> [D3D12_TEXTURE_COPY_LOCATION; 2] {
        // SAFETY: borrowed pointers; the locations never release them.
        unsafe {
            [
                D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(buffer),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: W, Height: H, Depth: 1, RowPitch: 256 },
                        },
                    },
                },
                D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                },
            ]
        }
    }

    /// The scene of the card tests: a wall 5 m away seen at every texel (no
    /// creases: strength 0), the points around all sending out `around`, the
    /// room's slow mean `mean`, and the light the title's resolve left
    /// (R9G9B9E5 as integers) `left`.
    struct Scene {
        around: f32,
        mean: [f32; 4],
        now: f32,
        left: Vec<u32>,
    }

    /// Runs `entry` of `part` of `source` with `words` as its constants over
    /// the scene: the light texture after it, and the room's slow mean (with
    /// `GEO_MEAN`, the geometric one of `bound::GEO`).
    fn on_the_card(rig: &mut Rig, source: &str, part: &str, entry: windows::core::PCSTR, words: &[u32], scene: &Scene) -> (Vec<u32>, [f32; 4]) {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT};
        let code = crate::host::compile(&format!("#define {part}\n{source}"), entry, s!("cs_5_1")).expect("the pass compiles");
        // SAFETY: plain creations and recording on our own list; every
        // resource lives until the list has run; the mappings hold what is
        // written and read.
        unsafe {
            let root: ID3D12RootSignature = rig.device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = rig
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .unwrap();
            let (cells, cells_at) = rig.shared(CELL_BYTES);
            let (points, points_at) = rig.shared(POINT_BYTES);
            let cells_f = cells_at.cast::<f32>();
            for i in 0..CELLS as usize {
                for c in 0..3 {
                    *cells_f.add(4 * i + c) = scene.now;
                }
                *cells_f.add(4 * i + 3) = 1.0;
            }
            for c in 0..4 {
                *cells_f.add(4 * CELLS as usize + c) = scene.mean[c];
            }
            let points_f = points_at.cast::<f32>();
            for i in 0..(POINT_BYTES / 16) as usize {
                *points_f.add(4 * i + 3) = scene.around;
            }
            let (depth_up, depth_at) = rig.shared(256 * u64::from(H));
            let (light_io, light_at) = rig.shared(256 * u64::from(H));
            for y in 0..H as usize {
                for x in 0..W as usize {
                    // near 0.1 over 0.02: 5 m away
                    *depth_at.add(256 * y).cast::<f32>().add(x) = 0.02;
                    *light_at.add(256 * y).cast::<u32>().add(x) = scene.left[y * W as usize + x];
                }
            }
            let depth = rig.texture(DXGI_FORMAT_R32_FLOAT, false);
            let light = rig.texture(DXGI_FORMAT_R32_UINT, true);
            let heap: ID3D12DescriptorHeap = rig
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();
            let step = rig.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let gpu = heap.GetGPUDescriptorHandleForHeapStart();
            rig.device.CreateShaderResourceView(
                &depth,
                Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_FLOAT,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
                }),
                cpu,
            );
            rig.device.CreateUnorderedAccessView(
                &light,
                None,
                Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_UINT,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                }),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step as usize },
            );
            let l = &rig.list;
            let [from, to] = footprint(&depth_up, &depth, DXGI_FORMAT_R32_FLOAT);
            l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            let [from, to] = footprint(&light_io, &light, DXGI_FORMAT_R32_UINT);
            l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            l.ResourceBarrier(&[
                crate::host::transition(&depth, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                crate::host::transition(&light, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            l.SetDescriptorHeaps(&[Some(heap.clone())]);
            l.SetComputeRootSignature(&root);
            l.SetPipelineState(&pso);
            l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, gpu);
            l.SetComputeRootDescriptorTable(2, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + u64::from(step) });
            l.SetComputeRootUnorderedAccessView(3, cells.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(4, points.GetGPUVirtualAddress());
            if part.starts_with("RAISE") {
                l.Dispatch(W / 8, H / 8, 1);
            } else {
                l.Dispatch(1, 1, 1);
            }
            l.ResourceBarrier(&[crate::host::transition(&light, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let [to, from] = footprint(&light_io, &light, DXGI_FORMAT_R32_UINT);
            l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            rig.run();
            let out = (0..(W * H) as usize)
                .map(|i| *light_at.add(256 * (i / W as usize)).cast::<u32>().add(i % W as usize))
                .collect();
            let mean_at = if part.contains("GEO_MEAN") { 27 * CELLS as usize + 1 } else { CELLS as usize };
            let mean = std::array::from_fn(|c| *cells_f.add(4 * mean_at + c));
            (out, mean)
        }
    }

    /// R9G9B9E5 as the raise packs it, for a grey `v`.
    fn grey_of(packed: u32) -> f32 {
        (packed & 511) as f32 * 2f32.powi((packed >> 27) as i32 - 24)
    }

    /// The raise on the card: unset, the light it writes is bit for bit what
    /// the parent commit's raise wrote; the floor lifts a dim estimate to
    /// its share of the room's slow mean; the band's least scales the
    /// estimate where the title left nothing.
    #[test]
    fn the_raise_unset_is_as_before_and_the_floor_and_band_act() {
        let Some(mut rig) = Rig::new() else {
            eprintln!("no D3D12 device; skipped");
            return;
        };
        let before = source_before();
        // Black where the title's resolve left nothing, some light elsewhere,
        // a magenta block of the probes' memory, and a texel far too bright.
        let mut left = vec![0u32; (W * H) as usize];
        left[3] = 0x8000_0000 | 300 | 300 << 9 | 300 << 18;
        left[17] = 0x7000_0000 | 400 | 10 << 9 | 400 << 18;
        left[40] = 0xF000_0000 | 500 | 500 << 9 | 500 << 18;
        let scene = Scene { around: 0.01, mean: [1.0, 1.0, 1.0, 1.0], now: 0.0, left };
        let k = Knobs { strength: 0.0, ..unset(33.0) };
        let words = constants(Role::Resolve, 0.8, 0.0, [W, H], &k);
        let (now, _) = on_the_card(&mut rig, SOURCE, "RAISE", s!("raise"), &words, &scene);
        let (was, _) = on_the_card(&mut rig, &before, "RAISE", s!("raise"), &words[..12], &scene);
        assert_eq!(now, was, "unset: what the raise wrote before");
        // found = lerp(0.01, 1.0, 0.2) * 0.8 = 0.1664 where nothing was left
        assert!((grey_of(now[0]) - 0.1664).abs() < 0.002, "{}", grey_of(now[0]));
        // The constant estimate is untouched too.
        let constant = constants(Role::Resolve, 0.0, 0.3, [W, H], &k);
        let (c_now, _) = on_the_card(&mut rig, SOURCE, "RAISE", s!("raise"), &constant, &scene);
        let (c_was, _) = on_the_card(&mut rig, &before, "RAISE", s!("raise"), &constant[..12], &scene);
        assert_eq!(c_now, c_was, "unset, the constant: as before");
        // The floor: half the room's slow mean.
        let floored = constants(Role::Resolve, 0.8, 0.0, [W, H], &Knobs { floor: 0.5, ..k });
        let (lifted, _) = on_the_card(&mut rig, SOURCE, "RAISE", s!("raise"), &floored, &scene);
        assert!((grey_of(lifted[0]) - 0.5).abs() < 0.004, "floor: {}", grey_of(lifted[0]));
        // The floor does not raise the bound of what the title left: that
        // stays four times the estimate under it (0.1664 * 4), not four
        // times the floor, so a bright leftover of the probes' memory (1.17
        // at texel 3) is held as it is without the floor.
        assert!((grey_of(lifted[3]) - 0.6656).abs() < 0.006, "bound under a floor: {}", grey_of(lifted[3]));
        assert!((grey_of(now[3]) - 0.6656).abs() < 0.006, "bound unset: {}", grey_of(now[3]));
        // A floor under the estimate changes nothing.
        let low = constants(Role::Resolve, 0.8, 0.0, [W, H], &Knobs { floor: 0.1, ..k });
        assert_eq!(on_the_card(&mut rig, SOURCE, "RAISE", s!("raise"), &low, &scene).0, now);
        // The band: at least half the estimate where nothing was left.
        let band = constants(Role::Resolve, 0.8, 0.0, [W, H], &Knobs { least: 0.5, most: 1.5, ..k });
        let (banded, _) = on_the_card(&mut rig, SOURCE, "RAISE", s!("raise"), &band, &scene);
        assert!((grey_of(banded[0]) - 0.0832).abs() < 0.001, "band: {}", grey_of(banded[0]));
    }

    /// The probes' memory filters on the card (`VICTORY_AMBIENT_MAGENTA`):
    /// unset, a bluish leftover is dropped and the estimate stands; with the
    /// magenta filter alone it is kept, and nothing else changes.
    #[test]
    fn the_magenta_filter_alone_keeps_the_bluer_kind() {
        let Some(mut rig) = Rig::new() else {
            eprintln!("no D3D12 device; skipped");
            return;
        };
        let mut left = vec![0u32; (W * H) as usize];
        left[3] = 0x8000_0000 | 300 | 300 << 9 | 300 << 18;
        // magenta: dropped by both
        left[17] = 0x7000_0000 | 400 | 10 << 9 | 400 << 18;
        // blue over 2.5x green, green over half of red: 0.012, 0.10, 0.40
        left[20] = 0x8000_0000 | 3 | 26 << 9 | 102 << 18;
        let scene = Scene { around: 0.01, mean: [1.0, 1.0, 1.0, 1.0], now: 0.0, left };
        let words = constants(Role::Resolve, 0.8, 0.0, [W, H], &Knobs { strength: 0.0, ..unset(33.0) });
        let (both, _) = on_the_card(&mut rig, SOURCE, "RAISE", s!("raise"), &words, &scene);
        let (alone, _) = on_the_card(&mut rig, SOURCE, "RAISE\n#define MAGENTA_ONLY", s!("raise"), &words, &scene);
        let blue = |v: u32| ((v >> 18) & 511) as f32 * 2f32.powi((v >> 27) as i32 - 24);
        assert!((blue(both[20]) - 0.1664).abs() < 0.002, "both filters: the estimate, {}", blue(both[20]));
        assert!((blue(alone[20]) - 0.398).abs() < 0.004, "magenta alone: kept, {}", blue(alone[20]));
        assert_eq!(both[17], alone[17], "magenta dropped by both");
        for i in (0..(W * H) as usize).filter(|&i| i != 20) {
            assert_eq!(both[i], alone[i], "texel {i}");
        }
    }

    /// The keep's slow mean on the card: unset, what the parent commit's
    /// gave; settled, a jump by more than the factor is taken at once, a
    /// smaller change goes the clock's share of the way.
    #[test]
    fn the_slow_mean_unset_is_as_before_and_jumps_when_settled() {
        let Some(mut rig) = Rig::new() else {
            eprintln!("no D3D12 device; skipped");
            return;
        };
        let before = source_before();
        let left = vec![0u32; (W * H) as usize];
        let dark = Scene { around: 0.0, mean: [0.1, 0.1, 0.1, 1.0], now: 1.0, left: left.clone() };
        let k = unset(100.0);
        let words = constants(Role::Radiance, 0.8, 0.0, [W, H], &k);
        let (_, now) = on_the_card(&mut rig, SOURCE, "KEEP", s!("mean"), &words, &dark);
        let (_, was) = on_the_card(&mut rig, &before, "KEEP", s!("mean"), &words[..12], &dark);
        assert_eq!(now.map(f32::to_bits), was.map(f32::to_bits), "unset: as before");
        assert!((now[0] - (0.1 + 0.04 * 0.9)).abs() < 1e-5, "0.04 of the way: {}", now[0]);
        // Settled (250 ms, jump 3): from 0.1 to 1.0 is a jump.
        let settle = parse_settle("250");
        let settled = Knobs {
            follow: follow_of(settle, 100.0),
            jump: 3.0,
            ..k
        };
        let words = constants(Role::Radiance, 0.8, 0.0, [W, H], &settled);
        let (_, jumped) = on_the_card(&mut rig, SOURCE, "KEEP", s!("mean"), &words, &dark);
        assert_eq!(jumped[..3], [1.0; 3], "a jump is taken at once");
        // From 0.5 to 1.0 is not: 1 - e^(-100/250) of the way.
        let nearer = Scene { mean: [0.5, 0.5, 0.5, 1.0], ..dark };
        let (_, went) = on_the_card(&mut rig, SOURCE, "KEEP", s!("mean"), &words, &nearer);
        let share = 1.0 - (-0.4f32).exp();
        assert!((went[0] - (0.5 + share * 0.5)).abs() < 1e-5, "by the clock: {}", went[0]);
        assert_eq!(went[3], 1.0, "without fresh seconds the fourth part stays 1");
    }

    /// A channel of the estimate that is no number (here the red of the room's
    /// slow mean) takes nothing from the others: what the title left keeps
    /// its bound by the green and the blue. Before, the bound was 1e-6 and
    /// the leftover went black (VIctory-NVIDIA PR #521).
    #[test]
    fn a_channel_that_is_no_number_leaves_the_others() {
        let Some(mut rig) = Rig::new() else {
            eprintln!("no D3D12 device; skipped");
            return;
        };
        let mut left = vec![0u32; (W * H) as usize];
        left[3] = 0x8000_0000 | 300 | 300 << 9 | 300 << 18;
        let scene = Scene { around: 0.01, mean: [f32::NAN, 1.0, 1.0, 1.0], now: 0.0, left };
        let k = Knobs { strength: 0.0, ..unset(33.0) };
        let words = constants(Role::Resolve, 0.8, 0.0, [W, H], &k);
        let (now, _) = on_the_card(&mut rig, SOURCE, "RAISE", s!("raise"), &words, &scene);
        // Where nothing was left: no red, the green and blue of the estimate.
        let rgb = |packed: u32| [0, 9, 18].map(|at| (packed >> at & 511) as f32 * 2f32.powi((packed >> 27) as i32 - 24));
        let [r, g, b] = rgb(now[0]);
        assert_eq!(r, 0.0);
        assert!((g - 0.1664).abs() < 0.002 && (b - 0.1664).abs() < 0.002, "{g} {b}");
        // The grey the title left (1.17) is held to four times the estimate's
        // luminance, (0.7152 + 0.0722) * 0.1664 * 4 = 0.524, hue kept.
        let [r, g, b] = rgb(now[3]);
        assert!((r - 0.524).abs() < 0.006 && (g - 0.524).abs() < 0.006 && (b - 0.524).abs() < 0.006, "{r} {g} {b}");
        // The source before did not: the leftover is gone there.
        let before = source_before();
        let (was, _) = on_the_card(&mut rig, &before, "RAISE", s!("raise"), &words[..12], &scene);
        assert!(rgb(was[3])[0] < 0.01, "before: {:?}", rgb(was[3]));
    }

    /// The raise's two forms asked for by switches, on the card. Unset
    /// nothing changes (the forms are not compiled in). With the chroma scrub
    /// an acid-green and a cyan leftover give way to the estimate and a grey
    /// one stays; with the outliers' fade a leftover five times the estimate
    /// on a dim surface gives way and one at one and a half times stays.
    #[test]
    fn the_raises_forms_drop_what_they_name() {
        let Some(mut rig) = Rig::new() else {
            eprintln!("no D3D12 device; skipped");
            return;
        };
        assert_eq!(raise_part(false, false, false), "RAISE");
        // The fade's form only without rays (VIctory-NVIDIA PR #1995, ceacb436).
        assert!(fades_outliers(true, false));
        assert!(!fades_outliers(true, true) && !fades_outliers(false, false) && !fades_outliers(false, true));
        assert_eq!(raise_part(true, true, true), "RAISE\n#define MAGENTA_ONLY\n#define CHROMA_SCRUB\n#define OUTLIERS");
        let rgb = |packed: u32| [0, 9, 18].map(|at| (packed >> at & 511) as f32 * 2f32.powi((packed >> 27) as i32 - 24));
        let k = Knobs { strength: 0.0, ..unset(33.0) };
        let words = constants(Role::Resolve, 0.8, 0.0, [W, H], &k);
        // The estimate 0.2 everywhere; the leftovers' luminance under its
        // bound (0.8), so only their hue can drop them.
        let mut left = vec![0u32; (W * H) as usize];
        left[5] = 0x8000_0000 | 13 | 179 << 9 | 13 << 18; // acid green 0.05, 0.70, 0.05
        left[6] = 0x8000_0000 | 5 | 154 << 9 | 179 << 18; // cyan 0.02, 0.60, 0.70
        left[7] = 0x8000_0000 | 141 | 138 << 9 | 133 << 18; // daylight 0.55, 0.54, 0.52
        left[8] = 0x8000_0000 | 72 | 133 << 9 | 61 << 18; // foliage bounce 0.28, 0.52, 0.24
        let scene = Scene { around: 0.25, mean: [0.25, 0.25, 0.25, 1.0], now: 0.0, left };
        let (plain, _) = on_the_card(&mut rig, SOURCE, &raise_part(false, false, false), s!("raise"), &words, &scene);
        let (scrubbed, _) = on_the_card(&mut rig, SOURCE, &raise_part(false, true, false), s!("raise"), &words, &scene);
        assert!((rgb(plain[5])[1] - 0.70).abs() < 0.01 && (rgb(plain[6])[2] - 0.70).abs() < 0.01, "unset: kept");
        for i in [5, 6] {
            let [r, g, b] = rgb(scrubbed[i]);
            assert!((r - 0.2).abs() < 0.004 && (g - 0.2).abs() < 0.004 && (b - 0.2).abs() < 0.004, "texel {i}: {r} {g} {b}");
        }
        for i in (0..(W * H) as usize).filter(|i| ![5, 6].contains(i)) {
            assert_eq!(plain[i], scrubbed[i], "texel {i}: daylight, foliage and the rest as unset");
        }
        // A dim floor: the estimate 0.02, its bound 0.08.
        let mut left = vec![0u32; (W * H) as usize];
        left[5] = 0x7000_0000 | 102 | 102 << 9 | 102 << 18; // 0.1: five times the estimate
        left[6] = 0x7000_0000 | 31 | 31 << 9 | 31 << 18; // 0.03: one and a half times
        let scene = Scene { around: 0.025, mean: [0.025, 0.025, 0.025, 1.0], now: 0.0, left };
        let (plain, _) = on_the_card(&mut rig, SOURCE, &raise_part(false, false, false), s!("raise"), &words, &scene);
        let (faded, _) = on_the_card(&mut rig, SOURCE, &raise_part(false, false, true), s!("raise"), &words, &scene);
        assert!((grey_of(plain[5]) - 0.08).abs() < 0.002, "unset: held to the bound, {}", grey_of(plain[5]));
        assert!((grey_of(faded[5]) - 0.02).abs() < 0.001, "faded to the estimate, {}", grey_of(faded[5]));
        for i in (0..(W * H) as usize).filter(|&i| i != 5) {
            assert_eq!(plain[i], faded[i], "texel {i}");
        }
        // On a lit surface (the estimate 0.2) nothing is faded.
        let mut left = vec![0u32; (W * H) as usize];
        left[5] = 0x8000_0000 | 256 | 256 << 9 | 256 << 18; // 1.0: five times the estimate
        let scene = Scene { around: 0.25, mean: [0.25, 0.25, 0.25, 1.0], now: 0.0, left };
        let (plain, _) = on_the_card(&mut rig, SOURCE, &raise_part(false, false, false), s!("raise"), &words, &scene);
        let (faded, _) = on_the_card(&mut rig, SOURCE, &raise_part(false, false, true), s!("raise"), &words, &scene);
        assert_eq!(plain, faded, "a lit surface");
    }

    /// The air's cap with the surface seen near the eye
    /// (`VICTORY_AMBIENT_AIR_NEAR=1`) compiles.
    #[test]
    fn the_airs_cap_near_the_eye_builds() {
        crate::host::compile(&format!("#define AIR\n#define AIR_NEAR\n{SOURCE}"), s!("clear_air"), s!("cs_5_1")).unwrap();
        crate::host::compile(&format!("#define AIR\n{SOURCE}"), s!("clear_air"), s!("cs_5_1")).unwrap();
    }

    /// Every form of the raise compiles with the source the host builds it
    /// from (the bound on the image's size included); no card needed.
    #[test]
    fn the_raises_forms_compile() {
        for form in 0..8 {
            let part = raise_part(form & 1 != 0, form & 2 != 0, form & 4 != 0);
            let source = format!("#define {part}\n{SOURCE}{}{}", lean::SOURCE, bound::SOURCE);
            crate::host::compile(&source, s!("raise"), s!("cs_5_1")).unwrap_or_else(|e| panic!("{part}: {e}"));
        }
    }

    /// The passes compile with the system's compiler and the host takes them;
    /// those of `bound` only when asked for.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        let pass = make(&host.device, |bytes| host.uav_buffer(bytes), 7).expect("the passes");
        assert!(pass.gather_wide.is_some() && pass.mean_wide.is_some(), "the lean forms");
        assert!(pass.geo.is_none() && pass.bound.is_none() && pass.cap.is_none(), "unset: none of bound's");
        let every = bound::GEO | bound::CAP | bound::AROUND | bound::HOLD;
        let all = make_with(&host.device, |bytes| host.uav_buffer(bytes), 7, every).expect("the passes");
        assert!(all.geo.is_some() && all.bound.is_some() && all.cap.is_some() && all.around.is_some(), "bound's passes");
        assert!(all.hold.is_some(), "the hold");
        assert!(pass.around.is_none() && pass.hold.is_none());
    }

    /// The geometric mean of the cells' luminance (`bound::GEO`), on the card:
    /// of cells that all send out 0.5, 0.5, taken at once the first time.
    #[test]
    fn the_geometric_mean_of_the_cells() {
        let Some(mut rig) = Rig::new() else {
            eprintln!("no D3D12 device; skipped");
            return;
        };
        let source = format!("{SOURCE}{}", bound::SOURCE);
        let scene = Scene { around: 0.0, mean: [0.1, 0.1, 0.1, 1.0], now: 0.5, left: vec![0; (W * H) as usize] };
        let words = constants(Role::Radiance, 0.8, 0.0, [W, H], &unset(33.0));
        let (_, geo) = on_the_card(&mut rig, &source, "KEEP\n#define GEO_MEAN", s!("geo_mean"), &words, &scene);
        assert!((geo[0] - 0.5).abs() < 1e-4, "{geo:?}");
        assert_eq!(geo[3], 1.0, "made");
    }

    /// The hold of the resolved reflections (`VICTORY_AMBIENT_REFLECT`) on the
    /// card: a texel over the multiple of the light around is held to it with
    /// its hue, one under it is left.
    #[test]
    fn the_resolved_reflections_are_held() {
        let Some(mut rig) = Rig::new() else {
            eprintln!("no D3D12 device; skipped");
            return;
        };
        let source = format!("{SOURCE}{}", bound::SOURCE);
        let mut left = vec![0u32; (W * H) as usize];
        // 1.17 and 0.0625, grey; 1.56 red and 0.04 green and blue
        left[3] = 0x8000_0000 | 300 | 300 << 9 | 300 << 18;
        left[5] = 0x6000_0000 | 256 | 256 << 9 | 256 << 18;
        left[9] = 0x8000_0000 | 400 | 10 << 9 | 10 << 18;
        let scene = Scene { around: 0.01, mean: [1.0, 1.0, 1.0, 1.0], now: 0.0, left: left.clone() };
        let mut words = constants(Role::Reflect, 0.8, 0.0, [W, H], &unset(33.0));
        words[9] = 1.0f32.to_bits();
        let (out, _) = on_the_card(&mut rig, &source, "RAISE\n#define HOLD", s!("hold"), &words, &scene);
        // around = lerp(0.01, 1.0, 0.2) = 0.208
        assert!((grey_of(out[3]) - 0.208).abs() < 0.002, "{}", grey_of(out[3]));
        assert_eq!(out[5], left[5], "under the hold");
        // Its luminance held, red still far over green.
        let c = |v: u32, at: u32| ((v >> at) & 511) as f32 * 2f32.powi((v >> 27) as i32 - 24);
        let (r, g, b) = (c(out[9], 0), c(out[9], 9), c(out[9], 18));
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        assert!((luma - 0.208).abs() < 0.004 && r > 20.0 * g, "{r} {g} {b}");
    }

    /// The cap of the resolve's second image of light (`VICTORY_AMBIENT_SECOND`)
    /// on the card: a texel over the multiple of the light around is brought
    /// down to it, one under it and an empty one are left.
    #[test]
    fn the_second_light_is_capped() {
        let Some(mut rig) = Rig::new() else {
            eprintln!("no D3D12 device; skipped");
            return;
        };
        let source = format!("{SOURCE}{}", bound::SOURCE);
        let mut left = vec![0u32; (W * H) as usize];
        // 1.17 and 0.0625, grey
        left[3] = 0x8000_0000 | 300 | 300 << 9 | 300 << 18;
        left[5] = 0x6000_0000 | 256 | 256 << 9 | 256 << 18;
        let scene = Scene { around: 0.01, mean: [1.0, 1.0, 1.0, 1.0], now: 0.0, left: left.clone() };
        let mut words = constants(Role::Resolve, 0.8, 0.0, [W, H], &Knobs { strength: 0.0, ..unset(33.0) });
        words[9] = 1.0f32.to_bits();
        let (out, _) = on_the_card(&mut rig, &source, "RAISE\n#define CAP", s!("cap_light"), &words, &scene);
        // found = lerp(0.01, 1.0, 0.2) * 0.8 = 0.1664
        assert!((grey_of(out[3]) - 0.1664).abs() < 0.002, "{}", grey_of(out[3]));
        assert_eq!(out[5], left[5], "under the cap");
        assert_eq!(out[0], 0, "nothing raised");
    }
}
