//! larp's hook package (`apps/larp/src/{hooks,heap_events,mips,pieces,copyback}.rs`,
//! GPL-3.0-or-later), copied whole with the seam spec's rules R1 to R8 and R12, and [`install`],
//! the order `apps/larp/src/run.rs:156-210` places them in.
//!
//! Upstream these files sit at the app's crate root and name each other as
//! `crate::hooks::..`, `crate::pieces::..`, `crate::copyback::..` and `crate::mips::..`.
//! Here `hooks.rs` is re-exported from this module and the other four from the crate root
//! (`lib.rs`), so those paths work with no edit in the copies.

#[allow(clippy::module_inception)]
mod hooks;
mod upscaler;
mod temporal;
mod fencewait;
mod gicadence;
mod water;
mod framerate;
mod titlefixes;
pub(crate) mod ultrawide;
mod mousehook;
mod menuhook;
mod mapmouse;
mod checked_ui;
mod prompts;
mod promptfont;
pub mod copyback;
pub mod heap_events;
pub mod mips;
pub mod pieces;
pub mod range_allocator;

pub use self::hooks::*;

use crate::hle;
use crate::loader;
use nativ64::image_patch::Patcher;

/// The settings file the hooks and the renderer read: larp keeps it beside the title's
/// storage (`<data>/<title id>/settings.ini`); this base keeps it in the launcher's state.
pub fn settings_file() -> std::path::PathBuf {
    crate::state_dir().join("larp-settings.ini")
}

/// The hash larp's tables are keyed by, for the build `check` found. The tables only compare
/// this string (`larp_game::identify`, `hooks::hooks`, `mips::mips`), so the build check by PE
/// stamp and image size stands in for larp's BLAKE3 of the file.
fn table_key() -> &'static str {
    larp_game::KNOWN_BUILDS[0].blake3
}

/// Places larp's hook sets in the image at `base`, in larp's order, with one line per set.
/// Native output must be committed before any upscaler can prepare a device.
pub(crate) fn install(p: &mut Patcher, check: Result<(), String>, range_source_matches: bool, cheat_digest: Option<[u8; 32]>, check_only: bool) {
    let resolution = hle::settings::load_for_image(settings_file(), check.is_ok());
    let wide = resolution.filter(|&s| ultrawide::supports(s));
    if let Err(why) = check {
        if wide.is_some() { fatal("native_output", Err(why.clone())); }
        eprintln!("nativ64-larp: {why}: no hook set is placed");
        skipped("mousehook", &why);
        skipped("menu_focus", &why);
        skipped("map_input", &why);
        skipped("prompts", &why);
        if nativ64::gameinput::pad_effects::requested() { skipped("pad-effects", &why); }
        return;
    }
    let series_s = matches!(nativ64::console::current(), nativ64::console::Model::SeriesS);
    let scale = temporal::Scale::select(
        wide.is_some(), crate::imports::upscaler_wanted(), std::env::var("LARP_NATIVE_RENDER").as_deref() == Ok("1"),
    );
    let mut scale_note = scale.description().to_owned();
    if let Some(size) = wide {
        match ultrawide::install(p, size, series_s, range_source_matches) {
            Ok(n) => {
                hle::settings::apply_native_radar();
                eprintln!("nativ64-larp: hook set native_output: placed (0 detours, 0 replaced, {n} patches), native SDR {}x{}, legacy UI 3840x2160", size.0, size.1);
                arm_native_size_check(p, size);
            }
            Err(why) => fatal("native_output", Err(why)),
        }
    } else if scale == temporal::Scale::Native {
        if let Err(why) = temporal::install(p, range_source_matches) {
            scale_note = format!("unchanged (native TAA2 patch refused: {why})");
        } else {
            arm_native_size_check(p, resolution.unwrap_or((3840, 2160)));
        }
    }
    eprintln!("nativ64-larp: title render scale {scale_note}");
    match framerate::install(p, range_source_matches) {
        Ok(n) => eprintln!("nativ64-larp: frame-rate fixes placed ({n} patches)"),
        Err(why) => eprintln!("nativ64-larp: frame-rate fixes not placed ({why})"),
    }
    match titlefixes::install(p, range_source_matches) {
        Ok((n, of)) => eprintln!("nativ64-larp: title fixes placed: {n} of {of}"),
        Err(why) => eprintln!("nativ64-larp: title fixes not placed ({why})"),
    }
    match water::install(p, range_source_matches) {
        Ok(n) => eprintln!("nativ64-larp: water solvers step at 30 Hz ({n} sites)"),
        Err(why) => eprintln!("nativ64-larp: water solvers unchanged ({why})"),
    }
    match gicadence::install(p, range_source_matches) {
        Ok(()) => eprintln!("nativ64-larp: GI probe budgets follow frame time"),
        Err(why) => eprintln!("nativ64-larp: GI probe budgets unchanged ({why})"),
    }
    match fencewait::install(p, range_source_matches) {
        Ok(n) => eprintln!("nativ64-larp: title fence wait wakes on fence publish ({n} sleep calls redirected)"),
        Err(why) => eprintln!("nativ64-larp: title fence wait unchanged ({why})"),
    }
    pad_effects(p, range_source_matches);
    let base = p.base() as usize;
    loader::with_patcher(p, || install_remaining(base, range_source_matches, cheat_digest, check_only, resolution, series_s));
}

/// Native render (the TAA2 scale at 1.0) above 2560x1440 smears (issue #3) and at or below it
/// does not: larp then logs each title target still made at a stock render size, with the title
/// code that made it (`larp_gpu::nativesize`).
fn arm_native_size_check(p: &Patcher, output: (u32, u32)) {
    if larp_gpu::nativesize::arm(output.0, output.1, p.base() as usize, p.size()) {
        eprintln!(
            "nativ64-larp: native render at {}x{}: title targets at a stock render size are logged (larp: native render: ...)",
            output.0, output.1
        );
    }
}

fn install_remaining(base: usize, range_source_matches: bool, cheat_digest: Option<[u8; 32]>, check_only: bool, resolution: Option<(u32, u32)>, series_s: bool) {
    let hash = table_key();
    loader::take_tally();
    match resolution {
        Some(res) if ultrawide::supports(res) => {},
        None => skipped("ui_pool_for_resolution", "the settings ask for no output size"),
        Some(res) => {
            ui_pool_for_resolution(hash, base, series_s, res);
            done("ui_pool_for_resolution", Ok(""), "the output size is the console's own");
        }
    }
    // Subrender (run.rs:177) is left out: larp's `LARP_SUBRENDER_WORKERS=5` path.
    let detoured = bvh_memory(hash, base);
    // The import half: the builder's four imports were bound to forwarders (`crate::imports`).
    done("bvh_builder", crate::imports::arm_builder(detoured).map(|()| "its 4 imports armed"), QUIET);
    constant_uploads(hash, base);
    done("constant_uploads", Ok(""), QUIET);
    capacities(hash, base);
    done("capacities", Ok(""), QUIET);
    if range_source_matches {
        // The source SHA-256 and mapped build both match; no guest code runs here.
        unsafe { range_allocator::place(base) };
        done("range_allocator", Ok(""), QUIET);
    } else {
        skipped("range_allocator", "source PE SHA-256 does not match 1.0.2.1");
    }
    fatal("pieces", pieces::install(hash, base));
    // larp's `--stream-budget` is not offered: the title's own budget.
    fatal("stream_pager", stream_pager(hash, base, None));
    fatal("mips", mips::install(hash, base));
    streamed_final(hash, base);
    done("streamed_final", Ok(""), QUIET);
    render_phases(hash, base);
    done("render_phases", Ok(""), "not a profiler build (larp-tracy's `tracy` feature is off)");
    render_phases_create(hash, base);
    done("render_phases_create", Ok(""), QUIET);
    reflex(hash, base);
    done("reflex", Ok(""), QUIET);
    global_tables(hash, base);
    done("global_tables", Ok(""), QUIET);
    descriptor_tables(hash, base);
    done("descriptor_tables", Ok(""), QUIET);
    wcheap_final(hash, base);
    done("wcheap_final", Ok(""), QUIET);
    upscaler::install(hash, base, check_only);
    view_pool_free(hash, base);
    done("view_pool_free", Ok(""), QUIET);
    if !resolution.is_some_and(ultrawide::supports) {
        output_size(base);
        done("output_size", Ok(""), "the output size is the console's 3840x2160, or none is asked");
    }
    stream_band_choice(hash, base);
    done("stream_band_choice", Ok(""), QUIET);
    settings(hash, base);
    done("settings", Ok(""), QUIET);
    // table_key() alone only checked the mapped headers. Unlike a detour,
    // a write to this global has no expected instruction bytes to compare.
    let rva = world_lod_rva(hash, range_source_matches);
    if rva.is_none() {
        tracing::warn!("settings: no verified world LOD scale for this image; not held");
    }
    hle::settings::lod_scale_rva(rva);
    first_person(hash, base);
    done("first_person", Ok(""), QUIET);
    rain_height_range(hash, base);
    done("rain_height_range", Ok(""), QUIET);
    // As larp-native's run.rs places it: after rain_height_range, and only with the switch on.
    if cheats_on() {
        hle::cheats::switch_on();
        cheats(hash, base, cheat_digest);
        done("cheats", Ok("cheats on (NATIV64_CHEATS=1): the Cheats page is in the F10 menu"), QUIET);
    } else {
        skipped("cheats", "cheats off (NATIV64_CHEATS is not 1): no Cheats page, the title's code unchanged");
    }
    fatal("copyback", copyback::install(hash, base));
    #[cfg(feature = "diagnostics")]
    {
        mip_counts(hash, base);
        done("mip_counts", Ok(""), QUIET);
        speech(hash, base);
        done("speech", Ok(""), QUIET);
    }
    video_planes(hash, base);
    done("video_planes", Ok(""), QUIET);
    heap_events::heap_events(hash, base);
    done("heap_events", Ok(""), QUIET);
    match input_gate(hle::settings::mouse_requested(), range_source_matches, std::env::var("NATIV64_KBM").as_deref() != Ok("0")) {
        Err(why) => {
            skipped("mousehook", why);
            skipped("menu_focus", why);
            skipped("map_input", why);
        }
        Ok(()) => {
            let camera = mousehook::install(base);
            let ready = camera.is_ok();
            done("mousehook", camera, QUIET);
            if ready {
                done("menu_focus", menuhook::install(base), QUIET);
                done("map_input", mapmouse::install(base), QUIET);
            } else {
                skipped("menu_focus", "camera hook refused");
                skipped("map_input", "camera hook refused");
            }
        }
    }
    install_prompts(base, range_source_matches);
    RAN.store(true, std::sync::atomic::Ordering::Release);
}

fn prompt_style() -> Option<larp_game::prompts::Style> {
    use larp_game::prompts::Style;
    match std::env::var("LARP_PROMPTS").as_deref() {
        Ok("keys") => Some(Style::KeyCaps),
        Ok("playstation") => Some(Style::PlayStation),
        _ => None,
    }
}

fn install_prompts(base: usize, reviewed: bool) {
    let Some(style) = prompt_style() else { return skipped("prompts", "not requested") };
    match input_gate(true, reviewed, true) {
        Err(why) => skipped("prompts", why),
        Ok(()) => done("prompts", prompts::install(base, table_key(), style), QUIET),
    }
}

pub(crate) fn input_requested() -> bool {
    prompt_style().is_some() || nativ64::gameinput::pad_effects::requested()
}

/// The renderer-independent input hooks run after vkx's own rules.
pub(crate) fn install_vkx_sets(p: &mut Patcher, check: Result<(), String>, reviewed: bool) {
    if let Err(why) = check {
        if nativ64::gameinput::pad_effects::requested() { skipped("pad-effects", &why); }
        skipped("prompts", &why);
        return;
    }
    pad_effects(p, reviewed);
    let base = p.base() as usize;
    loader::with_patcher(p, || install_prompts(base, reviewed));
}

/// The title's trigger effects and light bar to a DualSense ([`nativ64::gameinput::pad_effects`]).
fn pad_effects(p: &mut Patcher, range_source_matches: bool) {
    if !nativ64::gameinput::pad_effects::requested() { return; }
    if !range_source_matches {
        skipped("pad-effects", "source PE SHA-256 does not match 1.0.2.1");
        return;
    }
    match nativ64::gameinput::pad_effects::place(p) {
        Ok(what) => eprintln!("nativ64-larp: hook set pad-effects: {what}"),
        Err(why) => skipped("pad-effects", &why),
    }
}

// Called only after check_build accepts the mapped image. A request by itself never
// redirects input: the installer must first verify and change its own site.
fn input_gate(requested: bool, reviewed: bool, allowed: bool) -> Result<(), &'static str> {
    if !requested { return Err("not requested"); }
    if !allowed { return Err("NATIV64_KBM=0"); }
    if !reviewed { return Err("source PE SHA-256 does not match 1.0.2.1"); }
    Ok(())
}

fn world_lod_rva(hash: &str, exact_source: bool) -> Option<usize> {
    if !exact_source { return None; }
    Some(larp_game::hooks::hooks(hash)?.lod_scale?.scale)
}

/// SHA-256 of the file supplied to `Image::load`, not a reopened path or
/// relocated memory.
pub fn source_sha256(bytes: &[u8]) -> Option<[u8; 32]> {
    Some(nativ64::sha256::sha256(bytes))
}

pub const REVIEWED_SHA256: [u8; 32] = [
    0xe9, 0x50, 0x20, 0xb2, 0xfa, 0x4a, 0x72, 0x1d, 0xb3, 0xdf, 0x59, 0xfd, 0xec, 0xf7, 0x56, 0x21, 0x73, 0x0a, 0xc5, 0x59, 0xd8, 0x83, 0x52, 0x52, 0xf6, 0xc3, 0xb6, 0x58, 0xd5, 0xa0, 0x89, 0x93
];

/// `NATIV64_CHEATS=1`: the settings menu's Cheats page and its hook (`hle::cheats`). Off
/// otherwise.
pub fn cheats_on() -> bool {
    std::env::var("NATIV64_CHEATS").as_deref() == Ok("1")
}

/// Set once [`install`] went through every set of this build's image (a fatal set that was
/// not placed ends the process before).
static RAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether [`install`] placed the hook sets in this process. False after a build check that
/// failed, and when the provider did not run: the renderer must not be started then, since
/// it is fed by these hooks.
pub fn ran() -> bool {
    RAN.load(std::sync::atomic::Ordering::Acquire)
}

/// Why a set placed nothing when the loader refused nothing: the set's own line above says.
const QUIET: &str = "nothing to place (see the set's own line above)";

/// The line of a set that was not run.
fn skipped(name: &str, why: &str) {
    loader::take_tally();
    eprintln!("nativ64-larp: hook set {name}: not placed: {why}");
}

/// The line of a set that ran: what the loader placed for it since the last line. `outcome`
/// is the set's own answer (an `Ok` text is added to the line); `quiet` says why nothing was
/// placed when the loader refused nothing. A set placed in part says what was refused first.
fn done(name: &str, outcome: Result<&str, String>, quiet: &str) {
    let t = loader::take_tally();
    let placed = t.detours + t.replaced + t.patches;
    let refused = match &t.first_refusal {
        Some(e) => format!("{} refused, the first: {}", t.refused, e),
        None => String::new(),
    };
    if placed == 0 {
        let why = match (outcome, t.first_refusal) {
            (Err(why), _) => why,
            (Ok(_), Some(_)) => refused,
            (Ok(_), None) => quiet.to_owned(),
        };
        eprintln!("nativ64-larp: hook set {name}: not placed: {why}");
        return;
    }
    let mut line = format!(
        "nativ64-larp: hook set {name}: placed ({} detours, {} replaced, {} patches)",
        t.detours, t.replaced, t.patches
    );
    match outcome {
        Ok("") => {}
        Ok(more) => line += &format!(", {more}"),
        Err(why) => line += &format!("; {why}"),
    }
    if !refused.is_empty() {
        line += &format!("; {refused}");
    }
    eprintln!("{line}");
}

/// A fatal set (larp's `?` in `run.rs`): its line, and on an error the end of the process
/// with the set's message.
fn fatal(name: &str, outcome: Result<(), String>) {
    let failed = outcome.is_err();
    done(name, outcome.map(|()| ""), QUIET);
    if failed {
        eprintln!("nativ64-larp: hook set {name} is needed: the load ends");
        std::process::exit(1);
    }
}

/// Byte `at` of the image's TLS template (the bytes each thread's static TLS block starts
/// as), read from the mapped, relocated headers; 0 for a byte in the template's zero fill.
/// `None` when the image has no TLS directory or it does not lie in the image.
pub fn tls_template_byte(patcher: &Patcher, at: usize) -> Option<u8> {
    let u32_at = |rva: u32| patcher.bytes(rva, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let u64_at = |rva: u32| patcher.bytes(rva, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let pe = u32_at(0x3c)?;
    (patcher.bytes(pe, 4)? == b"PE\0\0").then_some(())?;
    // PE32+ optional header (magic 0x20b) at +0x18; data directory 9 (TLS) at +0x70 + 9 * 8.
    (patcher.bytes(pe + 0x18, 2)? == [0x0b, 0x02]).then_some(())?;
    let dir = u32_at(pe + 0x18 + 0x70 + 9 * 8)?;
    if dir == 0 {
        return None;
    }
    let (start, end) = (u64_at(dir)?, u64_at(dir + 8)?);
    let rva = u32::try_from(start.checked_sub(patcher.base())?).ok()?;
    if (at as u64) >= end.checked_sub(start)? {
        return Some(0);
    }
    patcher.bytes(rva + at as u32, 1).map(|b| b[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_lod_addresses_only_the_reviewed_builds_scale_not_its_metres() {
        assert_eq!(world_lod_rva(table_key(), true), Some(0x0a15_e200));
        assert_eq!(world_lod_rva(table_key(), false), None);
        assert_eq!(world_lod_rva("unknown", true), None);
    }

    /// Headers of a PE32+ image whose TLS directory (at 0x1000) names a 16-byte template at
    /// 0x2000, relocated to the buffer's address as the loader leaves it.
    fn image_with_tls(template: &[u8; 16]) -> Vec<u8> {
        let mut image = vec![0u8; 0x3000];
        let base = image.as_ptr() as u64;
        let pe = 0x80usize;
        image[0x3c..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        image[pe..pe + 4].copy_from_slice(b"PE\0\0");
        image[pe + 0x18..pe + 0x1a].copy_from_slice(&[0x0b, 0x02]);
        let entry = pe + 0x18 + 0x70 + 9 * 8;
        image[entry..entry + 8].copy_from_slice(&[0x00, 0x10, 0, 0, 40, 0, 0, 0]);
        image[0x1000..0x1008].copy_from_slice(&(base + 0x2000).to_le_bytes());
        image[0x1008..0x1010].copy_from_slice(&(base + 0x2010).to_le_bytes());
        image[0x2000..0x2010].copy_from_slice(template);
        image
    }

    #[test]
    fn tls_template_byte_reads_the_template_and_its_zero_fill() {
        let mut template = [0u8; 16];
        template[8] = 0x5a;
        let mut image = image_with_tls(&template);
        let len = image.len();
        let patcher = Patcher::new(image.as_mut_ptr(), len, &[]);
        assert_eq!(tls_template_byte(&patcher, 8), Some(0x5a));
        assert_eq!(tls_template_byte(&patcher, 7), Some(0));
        // past the template: the zero fill
        assert_eq!(tls_template_byte(&patcher, 0x10), Some(0));
        drop(patcher);
        // no TLS directory
        let entry = 0x80 + 0x18 + 0x70 + 9 * 8;
        image[entry..entry + 4].fill(0);
        let patcher = Patcher::new(image.as_mut_ptr(), len, &[]);
        assert_eq!(tls_template_byte(&patcher, 8), None);
    }

    #[test]
    fn the_tables_answer_to_the_key_the_build_check_stands_for() {
        assert!(larp_game::identify(table_key()).is_some());
        let hooks = larp_game::hooks::hooks(table_key()).expect("hooks for 1.0.2.1");
        assert!(hooks.pieces.is_some() && hooks.stream_pager.is_some() && hooks.copy_back.is_some());
        assert!(larp_game::mips::mips(table_key()).is_some());
    }
}
