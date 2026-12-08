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
fn wave_lane_revision_fingerprints_row_off_sources() {
    let mut h = blake3::Hasher::new();
    feed(&mut h, false, false);
    assert_eq!(h.finalize().to_hex().as_str(), "c96798266520c0dc8bb3604ba75fac015f48dc03eda9c5e19312c9b18eb26997");
}

#[test]
fn wave_lane_revision_fingerprints_row_on_sources() {
    let mut h = blake3::Hasher::new();
    feed(&mut h, true, false);
    assert_eq!(h.finalize().to_hex().as_str(), "396a741f0821d0625585b0121265e782b6b033cbc58320008197375f5b46bc7d");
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
        "d40b021a484118fa94c1dfcf33b9f55f86bdd851be3aca385c33526ac31b1fa4",
        "571ed26c987428aedc68279b9ce3045df05aeaa94a8625b913b226921872518b",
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
        "bfb916c07d92eeeee11463df1899188b52ecdcbdcf3ded3713bcaf1d5e298198",
        "13cbc24571505af0d363f26df907aaa43518273ddcc5ec21977954036de4f1e1",
        || {
            let build = super::translation_build_key();
            blake3::hash(&super::entry_input(&build, &row_fixture::container()))
        },
    );
}
