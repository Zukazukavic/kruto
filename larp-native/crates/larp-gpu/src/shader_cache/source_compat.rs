//! The original build key hashes length-prefixed *source bytes* before the
//! variable-length settings. Even adding a test or the switch itself changes
//! every key. For these audited, output-compatible edits only, replay the
//! old bytes. Match the complete post-edit BLAKE3 first: a subsequent edit
//! uses its actual source, never a pinned translator version. No git at build
//! or runtime; the compatibility records contain just inverse diff hunks.
use std::borrow::Cow;
use std::sync::OnceLock;

type Recipe = (usize, &'static str, &'static [(usize, usize, &'static str)]);
const NV_ROW_DEFAULT: &[Recipe] = include!("nv_row_default.rs");
const RCP_DEFAULT: &[Recipe] = include!("rcp_default.rs");
const RCP: &[Recipe] = include!("rcp.rs");
const FALLBACK: &[Recipe] = include!("fallback.rs");
const WATER: &[Recipe] = include!("water.rs");
const NV_ROW: &[Recipe] = include!("nv_row.rs");

fn preceding<'a>(source: Cow<'a, str>, recipes: &[Recipe]) -> Cow<'a, str> {
    for &(len, digest, edits) in recipes {
        if source.len() == len && blake3::hash(source.as_bytes()).to_hex().as_str() == digest {
            let mut s = source.into_owned();
            for &(start, end, old) in edits.iter().rev() {
                s.replace_range(start..end, old);
            }
            return Cow::Owned(s);
        }
    }
    source
}

pub(super) fn feed(hash: &mut blake3::Hasher, row_switch: bool, precise_rcp: bool) {
    static PREFIX: [OnceLock<blake3::Hasher>; 4] = [const { OnceLock::new() }; 4];
    *hash = PREFIX[usize::from(row_switch) + 2 * usize::from(precise_rcp)].get_or_init(|| {
        let mut h = blake3::Hasher::new();
        for &s in larp_shader::sources().iter().chain([&include_str!("../shader_cache.rs")]) {
            let source = preceding(Cow::Borrowed(s), NV_ROW_DEFAULT);
            let source = preceding(source, RCP_DEFAULT);
            let source = if precise_rcp { source } else { preceding(source, RCP) };
            let mut source = preceding(preceding(source, FALLBACK), WATER);
            if !row_switch {
                source = preceding(source, NV_ROW);
            }
            h.update(&(source.len() as u64).to_le_bytes());
            h.update(source.as_bytes());
        }
        h
    }).clone();
}

#[test]
fn translator_revision_fingerprints_row_off_sources() {
    let mut h = blake3::Hasher::new();
    feed(&mut h, false, false);
    assert_eq!(h.finalize().to_hex().as_str(), "4230a18a46516442fb5ae422d13e7c4fd6b69749c83b75e7570fb392479b0fd0");
}

#[test]
fn translator_revision_fingerprints_row_on_sources() {
    let mut h = blake3::Hasher::new();
    feed(&mut h, true, false);
    assert_eq!(h.finalize().to_hex().as_str(), "261988011235a69f8dec7a03b5e5007d0c2c8928dbe5ba006b16346608dc2d6b");
}

#[test]
fn precise_rcp_separates_runtime_and_prepare_keys_in_every_row_mode() {
    for row in [None, Some(false), Some(true)] {
        let key = |rcp| super::build_key_for_modes(false, row, rcp);
        assert_ne!(key(false), key(true));
    }
}

#[cfg(test)]
#[path = "../../../larp-shader/tests/precise_rcp/fixture.rs"]
mod rcp_fixture;

#[test]
fn reciprocal_cache_input() {
    rcp_fixture::check_modes(
        "e382376ddeee2577a705b3f75855a6e7e50636020c48d934fe97b5270f893b5a",
        "29f1f978b076c5711e2bd9b44e80b0204c64630517c93152378f3ac55a83aaa7",
        || {
            let build = super::translation_build_key();
            blake3::hash(&super::entry_input(&build, &rcp_fixture::container()))
        },
    );
}

#[cfg(test)]
#[path = "../../../larp-shader/tests/nv_cbuffer_row/fixture.rs"]
mod row_fixture;

#[test]
fn pixel_row_cache_input() {
    row_fixture::check_modes(
        "f6e1ebedc7045fb3ff1dfe8d878111229026d66d0e1dd39c311adb9d8fef6c5f",
        "de212ea853cd55adb7cf073b5d57156e9cf7706dfa72868bf727fd23de8ec575",
        || {
            let build = super::translation_build_key();
            blake3::hash(&super::entry_input(&build, &row_fixture::container()))
        },
    );
}
