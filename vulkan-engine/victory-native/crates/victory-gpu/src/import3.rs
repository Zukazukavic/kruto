//! The way back for five changes of the import of upstream's pull requests
//! of 2026-11-29 that are on: `VICTORY_IMPORT3_NOT=<name>,<name>...` turns
//! the named ones off, the code then doing what it did before that change.
//! Unset or empty, every one is on. The names:
//! - `late-draw-wait`: a late draw of an older frame gets no pipeline wait
//!   and leaves the frame's budget alone (`pipeline/make.rs` `reserve_wait`,
//!   VIctory-NVIDIA PR #2414); off, it starts that frame's budget again.
//! - `footprints`: `GetCopyableFootprints` places subresources from zero and
//!   adds the caller's base after, and packed RGB (formats 68, 69) is 4 bytes
//!   per 2x1 texels (`resource.rs`, PR #2411); off, aligned after the base
//!   and 2 bytes per texel.
//! - `depth-clear`: a depth clear naming neither plane is no clear (`list.rs`
//!   and `list/thin.rs` `clear_dsv`, PR #2395); off, it goes to the host
//!   with flags of 0, the texture made and moved to depth-write for it.
//! - `readback-rows`: a texture read back writes only the rows of the texels
//!   copied, at the corner asked for (`list.rs` `read_back`, PR #2412); off,
//!   every row of the whole destination footprint, and a corner other than
//!   the footprint's is refused.
//! - `worker-limits`: pipeline workers are three quarters of the processors,
//!   at most 24, and the slow and resolve shares follow
//!   `VICTORY_PIPELINE_WORKERS` (`pipeline/make.rs`, PR #2335); off, two
//!   thirds, at most 16, and the shares of the count nobody asked for.

use std::sync::OnceLock;

/// Every name the variable may hold.
pub(crate) const NAMES: [&str; 5] = ["late-draw-wait", "footprints", "depth-clear", "readback-rows", "worker-limits"];

/// The names of `text` that are off (by [`NAMES`]' order) and those that
/// name nothing. Commas or `+` separate them; case and spaces do not count.
fn parse(text: &str) -> ([bool; NAMES.len()], Vec<String>) {
    let mut off = [false; NAMES.len()];
    let mut unknown = Vec::new();
    for name in text.split([',', '+']).map(|n| n.trim().to_ascii_lowercase()).filter(|n| !n.is_empty()) {
        match NAMES.iter().position(|known| *known == name) {
            Some(i) => off[i] = true,
            None => unknown.push(name),
        }
    }
    (off, unknown)
}

/// What `VICTORY_IMPORT3_NOT` turns off, read once.
fn off() -> &'static [bool; NAMES.len()] {
    static OFF: OnceLock<[bool; NAMES.len()]> = OnceLock::new();
    OFF.get_or_init(|| {
        let text = std::env::var("VICTORY_IMPORT3_NOT").unwrap_or_default();
        if text.trim().is_empty() {
            return [false; NAMES.len()];
        }
        let (off, unknown) = parse(&text);
        if !unknown.is_empty() {
            if cfg!(debug_assertions) {
                panic!("VICTORY_IMPORT3_NOT names {unknown:?}, which are none of {NAMES:?}");
            }
            tracing::warn!(?unknown, known = ?NAMES, "VICTORY_IMPORT3_NOT: names left out, they are none of the known ones");
        }
        let names: Vec<&str> = NAMES.iter().zip(off).filter(|(_, o)| *o).map(|(n, _)| *n).collect();
        tracing::info!(off = ?names, "VICTORY_IMPORT3_NOT: these changes of the third import are off, as before them");
        off
    })
}

/// Whether the change `name` (one of [`NAMES`]) is on. Read where it is
/// asked many times through [`on_cached`], which keeps the answer.
pub(crate) fn on(name: &str) -> bool {
    let Some(i) = NAMES.iter().position(|known| *known == name) else {
        debug_assert!(false, "no change of the third import is named {name:?}");
        return true;
    };
    !off()[i]
}

/// [`on`] for a literal name, answered from a `static` of the place that
/// asks after the first time.
macro_rules! on_cached {
    ($name:literal) => {{
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| $crate::import3::on($name))
    }};
}
pub(crate) use on_cached;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_read_from_the_list() {
        assert_eq!(parse(""), ([false; 5], vec![]));
        assert_eq!(parse(" , "), ([false; 5], vec![]));
        assert_eq!(parse("footprints"), ([false, true, false, false, false], vec![]));
        assert_eq!(
            parse("Late-Draw-Wait, worker-limits+readback-rows,,depth-clear"),
            ([true, false, true, true, true], vec![])
        );
        assert_eq!(parse("footprint,depth-clear"), ([false, false, true, false, false], vec!["footprint".to_string()]));
    }

    #[test]
    fn every_change_is_on_without_the_variable() {
        // (The test process does not set it.)
        if std::env::var_os("VICTORY_IMPORT3_NOT").is_none() {
            for name in NAMES {
                assert!(on(name), "{name}");
            }
        }
    }
}
