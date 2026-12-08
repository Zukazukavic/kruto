//! All or none for the fatal sets (seam spec 1.4, WP13, WP14): pieces, stream_pager, mips and
//! copyback compare every entry and call site before the first is written. With one expected
//! byte changed in any one of them, the set's own install function returns its error, naming
//! that place, and no byte of the image changed. (Through `hooks::install` that error ends the
//! process: `hook_package.rs` shows it for pieces and copyback.)
//!
//! Each set returns before it sets any state of its own, so the loads share this process.

mod common;

use common::{Config, HASH, Snapshot};
use nativ64::image_patch::Provider;
use nativ64_larp::hooks;
use nativ64_larp::loader;
use std::sync::{Arc, Mutex};

/// For each site of `set` in turn: the image seeded with every site of the set, the last byte of
/// that one changed; `install` run on it as the provider would. Its error names the site and
/// the image is as the seeds left it.
fn refused_whole(set: &'static str, install: fn(&str, usize) -> Result<(), String>) {
    // the places compared first; not copyback's three detours of a diagnostics build, placed
    // after the rest and left out alone when their bytes differ
    let mut sites = common::of_set(&common::sites(&Config::this_build()), set);
    sites.retain(|s| !matches!(s.kind, common::Kind::Detour(_)));
    assert!(sites.len() >= 5, "{set}: {}", sites.len());
    let f = common::title_shaped();
    for k in 0..sites.len() {
        let mut seeded = sites.clone();
        *seeded[k].expect.last_mut().unwrap() ^= 0xff;
        let seeds = common::seeds(&seeded);
        let out: Arc<Mutex<Option<(Result<(), String>, Snapshot, usize, usize)>>> = Arc::default();
        let kept = out.clone();
        let img = common::load(
            &f,
            Provider::new(move |p| {
                p.apply(&seeds).unwrap();
                let snapshot = Snapshot::of(p.bytes(0, p.size()).unwrap());
                let seeded = p.applied().len();
                let base = p.base() as usize;
                loader::take_tally();
                let result = loader::with_patcher(p, || install(HASH, base));
                // nothing was asked of the loader at all
                assert_eq!(loader::take_tally(), loader::Tally::default(), "{set}");
                *kept.lock().unwrap() = Some((result, snapshot, seeded, p.applied().len()));
            }),
        );
        let (result, snapshot, seeded_n, applied) = out.lock().unwrap().take().unwrap();
        let site = &sites[k];
        let why = result.expect_err(&format!("{set}: {} with a byte changed was placed", site.name));
        assert!(why.contains(&format!("title+{:#x}", site.rva)), "{set} {}: {why}", site.name);
        // the seeds alone were applied, and no byte changed since
        assert_eq!(applied, seeded_n, "{set} {}", site.name);
        let changed = snapshot.changed(img.bytes_at(0, img.size()).unwrap());
        assert!(changed.is_empty(), "{set} {}: changed {:x?}", site.name, &changed[..changed.len().min(16)]);
        assert_eq!(img.bytes_at(site.rva, site.expect.len()).unwrap(), seeded[k].expect.as_slice());
    }
}

#[test]
fn pieces_is_placed_whole_or_not_at_all() {
    refused_whole("pieces", nativ64_larp::hooks::pieces::install);
}

#[test]
fn stream_pager_is_placed_whole_or_not_at_all() {
    refused_whole("stream_pager", |hash, base| hooks::stream_pager(hash, base, None));
}

#[test]
fn mips_is_placed_whole_or_not_at_all() {
    refused_whole("mips", nativ64_larp::hooks::mips::install);
}

#[test]
fn copyback_is_placed_whole_or_not_at_all() {
    refused_whole("copyback", nativ64_larp::hooks::copyback::install);
}

/// Unlike the fatal sets, the upscaler may leave passive detours behind. Refusing even
/// the last one (reset) must return failure to the installer, not arm the imports.
#[test]
fn a_refused_reset_detour_refuses_the_upscaler_set() {
    let mode = larp_game::hooks::hooks(HASH).unwrap().upscaler_mode.unwrap();
    let sites = common::sites(&Config { upscaler: true, ..Config::this_build() });
    let mut seeded = common::of_set(&sites, "upscaler");
    seeded.iter_mut().find(|s| s.rva as usize == mode.reset_sizes.rva).unwrap().expect[0] ^= 1;
    let seeds = common::seeds(&seeded);
    let _image = common::load(&common::title_shaped(), Provider::new(move |p| {
        p.apply(&seeds).unwrap();
        let base = p.base() as usize;
        loader::take_tally();
        assert!(!loader::with_patcher(p, || hooks::upscaler_mode(base, &mode)));
        let tally = loader::take_tally();
        assert_eq!((tally.detours, tally.refused), (2, 1));
    }));
}
