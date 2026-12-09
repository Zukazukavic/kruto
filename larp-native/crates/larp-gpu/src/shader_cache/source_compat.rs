//! The original build key hashes length-prefixed *source bytes* before the
//! variable-length settings. Even adding a test or the switch itself changes
//! every key. For these audited, output-compatible edits only, replay the
//! old bytes. Match the complete post-edit BLAKE3 first: a subsequent edit
//! uses its actual source, never a pinned translator version. No git at build
//! or runtime; the compatibility records contain just inverse diff hunks.
use crate::source_spans::{Recipe, Source};
use std::sync::OnceLock;

const NV_ROW_DEFAULT: &[Recipe] = include!("nv_row_default.rs");
const RCP_DEFAULT: &[Recipe] = include!("rcp_default.rs");
const RCP: &[Recipe] = include!("rcp.rs");
const FALLBACK: &[Recipe] = include!("fallback.rs");
const WATER: &[Recipe] = include!("water.rs");
const NV_ROW: &[Recipe] = include!("nv_row.rs");

pub(super) fn feed(hash: &mut blake3::Hasher, row_switch: bool, precise_rcp: bool, fence_global: bool) {
    static PREFIX: [OnceLock<blake3::Hasher>; 8] = [const { OnceLock::new() }; 8];
    *hash = PREFIX[usize::from(row_switch) + 2 * usize::from(precise_rcp) + 4 * usize::from(fence_global)].get_or_init(|| {
        let mut h = blake3::Hasher::new();
        for &s in larp_shader::sources().iter().chain([&include_str!("../shader_cache.rs")]) {
            let mut source = Source::for_fence(s, fence_global);
            source.undo(NV_ROW_DEFAULT);
            source.undo(RCP_DEFAULT);
            if !precise_rcp { source.undo(RCP); }
            source.undo(FALLBACK);
            source.undo(WATER);
            if !row_switch { source.undo(NV_ROW); }
            source.feed_prefixed(&mut h);
        }
        h
    }).clone();
}

#[test]
fn translator_revision_fingerprints_row_off_sources() {
    let mut h = blake3::Hasher::new();
    feed(&mut h, false, false, false);
    assert_eq!(h.finalize().to_hex().as_str(), "4919c3c3f3349dd25ac8735e58b7181aa35f8bb39d6898d8208dc891bfaac75b");
}

#[test]
fn translator_revision_fingerprints_row_on_sources() {
    let mut h = blake3::Hasher::new();
    feed(&mut h, true, false, false);
    assert_eq!(h.finalize().to_hex().as_str(), "3480a2fb13f8422e981327f6b8b14de8076be201f654be24606a7b2d6992ccf8");
}

#[test]
fn precise_rcp_separates_runtime_and_prepare_keys_in_every_row_mode() {
    for row in [None, Some(false), Some(true)] {
        let key = |rcp| super::build_key_for_modes(false, row, rcp, false);
        assert_ne!(key(false), key(true));
    }
}

#[cfg(test)]
#[path = "../../../larp-shader/tests/precise_rcp/fixture.rs"]
mod rcp_fixture;

#[test]
fn reciprocal_cache_input() {
    rcp_fixture::check_modes(
        "1dac7729d5e3c8831e67c678bf34ffaaba6c89d427db7ae926966801764835fc",
        "bf3687ee0b7eab291de984c32709a2ca5d214eff8c6144abd7b08d2bd83115c1",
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
        "6469088fb0e2613d20b5ad13a08cff007db76139653cb258dbe71f7de55ecee1",
        "83ef50a807b8168ce1ff14b29c6304a374bf57b58618ac732eee8847cfed1832",
        || {
            let build = super::translation_build_key();
            blake3::hash(&super::entry_input(&build, &row_fixture::container()))
        },
    );
}

#[test]
fn global_fence_has_separate_translation_keys_in_every_mode() {
    for row in [None, Some(false), Some(true)] {
        for rcp in [false, true] {
            let key = |fence| super::build_key_for_modes(false, row, rcp, fence);
            assert_ne!(key(false), key(true));
        }
    }
}
