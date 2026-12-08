//! The whole hook package through the provider (seam spec WP15 (a)): an image shaped as the
//! title's build where only the bytes larp's tables expect are written, loaded with
//! `nativ64_larp::provider`. Eligible sets report the counts their tables give;
//! every site holds its jump, call or new bytes; no other byte of the image changed. With an
//! output size asked for, the two sets that depend on it too; with a fatal set's entry
//! changed, the load ends there. Then, `#[ignore]`d, every expected byte against the title's
//! own executable.
//!
//! The sets keep state that is set once per process (the pager's globals, the heap events'
//! table, larp-gpu's setters), so each load runs in a child process of its own
//! (`package_in_a_child_process`, which does nothing when run alone).

mod common;

use common::{Config, Site, Snapshot};
use nativ64::image_patch::Provider;
use std::sync::{Arc, Mutex};

const CHILD_TEST: &str = "package_in_a_child_process";

/// The scenarios that place every set: the settings' default (no output size, cheats off),
/// output sizes asked for through `LARP_RESOLUTION` on either console model
/// (`NATIV64_CONSOLE_MODE`), and the cheats on (`NATIV64_CHEATS=1`).
const PLACED: [(&str, &[(&str, &str)]); 7] = [
    ("default", &[("NATIV64_SPEEDOMETER", "1")]),
    ("cheats zero", &[("NATIV64_CHEATS", "0"), ("NATIV64_SPEEDOMETER", "1")]),
    ("cheats true", &[("NATIV64_CHEATS", "true"), ("NATIV64_SPEEDOMETER", "mph")]),
    ("cheats padded", &[("NATIV64_CHEATS", "1 ")]),
    ("cheats on", &[("NATIV64_CHEATS", "1")]),
    ("2560x1080", &[("LARP_RESOLUTION", "2560x1080")]),
    ("series s 2560x1440", &[("LARP_RESOLUTION", "2560x1440"), ("NATIV64_CONSOLE_MODE", "series-s")]),
];

/// The sites a scenario's run places.
fn config(scenario: &str) -> Config {
    let build = Config::this_build();
    match scenario {
        "2560x1080" => Config { resolution: Some((2560, 1080)), ..build },
        "series s 2560x1440" => Config { resolution: Some((2560, 1440)), series_s: true, ..build },
        "retail source" => Config { range_allocator: true, ..build },
        "cheats on" => Config { cheats: true, ..build },
        _ => build,
    }
}

/// The provider's lines a build of this binary's features gives with `config`: each set by
/// name, in `hooks::install`'s order, and its counts when placed.
fn expected(config: &Config) -> Vec<(&'static str, Option<[usize; 3]>)> {
    let diag = cfg!(feature = "diagnostics");
    // the pool check, and a display mode's width for the two ultrawide sizes
    let output = config.resolution.filter(|&r| r != (3840, 2160)).map(|r| [0, 0, 1 + usize::from(matches!(r, (3440, 1440) | (2560, 1080)))]);
    let mut v = vec![
        ("ui_pool_for_resolution", config.resolution.map(|_| [0, 0, 1])),
        ("bvh_builder", Some([2, 0, 0])),
        ("constant_uploads", Some([0, 0, 6])),
        ("capacities", Some([2, 0, 8])),
        ("range_allocator", config.range_allocator.then_some([1, 0, 1])),
        ("pieces", Some([0, 6, 13])),
        ("stream_pager", Some([0, 5, 0])),
        ("mips", Some([0, 23, 2])),
        ("streamed_final", Some([5, 1, 0])),
        ("render_phases", None),
        ("render_phases_create", Some([1, 0, 0])),
        ("reflex", Some([2, 0, 0])),
        ("global_tables", Some([2, 0, 0])),
        ("descriptor_tables", Some([2, 0, 0])),
        ("wcheap_final", Some([if diag { 10 } else { 9 }, 0, 0])),
        ("view_pool_free", Some([1, 0, 0])),
        ("output_size", output),
        ("stream_band_choice", Some([0, 1, 0])),
        ("settings", Some([if diag { 3 } else { 2 }, 0, 0])),
        ("first_person", Some([1, 0, 0])),
        ("rain_height_range", Some([1, 0, 2])),
        ("cheats", config.cheats.then_some([0, 0, 1])),
        ("copyback", Some([if diag { 3 } else { 0 }, 7, 1])),
    ];
    if diag {
        v.push(("mip_counts", Some([7, 0, 0])));
        v.push(("speech", Some([3, 0, 0])));
    }
    v.push(("video_planes", Some([1, 0, 0])));
    v.push(("heap_events", Some([if diag { 18 } else { 17 }, 0, 0])));
    v
}

/// The child's output, said when the child failed.
fn said(out: &std::process::Output) -> String {
    format!(
        "status {:?}\n--- stdout\n{}\n--- stderr\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn every_table_applies_where_only_its_expected_bytes_are() {
    for (scenario, env) in PLACED {
        let config = config(scenario);
        let sites = common::sites(&config);
        let out = common::in_child(CHILD_TEST, scenario, env);
        assert!(out.status.success(), "{scenario}: {}", said(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(&format!("hook package test: {} sites placed and checked", sites.len())), "{scenario}: {}", said(&out));
        let lines = common::set_lines(&stderr);
        let got: Vec<(&str, Option<[usize; 3]>)> = lines.iter().map(|l| (l.name.as_str(), l.placed)).collect();
        assert_eq!(got, expected(&config), "{scenario}: {}", said(&out));
        // what a set says when it is placed: nothing refused; the builder's imports armed
        for l in &lines {
            assert!(!l.line.contains("refused"), "{}", l.line);
        }
        let bvh = lines.iter().find(|l| l.name == "bvh_builder").unwrap();
        assert!(bvh.line.ends_with(", its 4 imports armed"), "{}", bvh.line);
        // the counts are the tables' (each set's sites by kind), and the totals the spec's
        let tables: Vec<(&str, Option<[usize; 3]>)> =
            common::tallies(&sites).into_iter().map(|(s, t)| (s, Some(t))).collect();
        let placed: Vec<(&str, Option<[usize; 3]>)> = got.iter().filter(|(_, p)| p.is_some()).copied().collect();
        assert_eq!(placed, tables, "{scenario}");
        let total = placed.iter().fold([0; 3], |t, (_, p)| {
            let p = p.unwrap();
            [t[0] + p[0], t[1] + p[1], t[2] + p[2]]
        });
        let more_detours = if cfg!(feature = "diagnostics") { 16 } else { 0 };
        let more_patches = expected(&config).iter().filter(|(n, _)| ["ui_pool_for_resolution", "output_size"].contains(n)).map(|(_, p)| p.map_or(0, |p| p[2])).sum::<usize>();
        // 32 patches of larp's sets, and the cheats' call when they are on
        assert_eq!(total, [48 + more_detours, 43, 32 + usize::from(config.cheats) + more_patches], "{scenario}");
        // the cheats' line says which
        let cheats = lines.iter().find(|l| l.name == "cheats").unwrap();
        let want = if config.cheats { "cheats on (NATIV64_CHEATS=1)" } else { "cheats off (NATIV64_CHEATS is not 1)" };
        assert!(cheats.line.contains(want), "{scenario}: {}", cheats.line);
        assert!(stderr.contains(&format!("hook package test: the menu's pages {}", if config.cheats { "with Cheats" } else { "without Cheats" })), "{scenario}: {}", said(&out));
    }

    // a fatal set whose entry is not the table's: the load ends at it, with the sets before it
    // placed and none after it run
    for (scenario, set, at) in [("fatal pieces", "pieces", "tex_lock at title+0x5121690"), ("fatal copyback", "copyback", "")] {
        let out = common::in_child(CHILD_TEST, scenario, &[]);
        assert_eq!(out.status.code(), Some(1), "{scenario}: {}", said(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines = common::set_lines(&stderr);
        let last = lines.last().unwrap();
        assert_eq!(last.name, set, "{scenario}: {}", said(&out));
        assert!(last.placed.is_none() && last.line.contains("is not the code the table names") && last.line.contains(at), "{}", last.line);
        assert!(stderr.contains(&format!("nativ64-larp: hook set {set} is needed: the load ends")), "{}", said(&out));
        let before: Vec<&str> = expected(&Config::this_build()).iter().map(|e| e.0).take_while(|n| *n != set).collect();
        let got: Vec<&str> = lines[..lines.len() - 1].iter().map(|l| l.name.as_str()).collect();
        assert_eq!(got, before, "{scenario}");
    }
}

/// The real installer (not the fake provider seam): no fourth import, so the sole extra
/// detour observes the pick. No provider probe or FG setup is allowed in this CPU test.
#[test]
fn opt_in_with_an_incomplete_binder_only_observes_the_pick() {
    let out = common::in_child(CHILD_TEST, "missing ffxQuery", &[("LARP_UPSCALER", "dlss")]);
    assert!(out.status.success(), "{}", said(&out));
    let lines = common::set_lines(&String::from_utf8_lossy(&out.stderr));
    let sr = lines.iter().find(|l| l.name == "upscaler").unwrap();
    assert_eq!(sr.placed, Some([1, 0, 0]));
    assert!(sr.line.contains("no bound import ffxQuery"), "{}", sr.line);
}

/// The child's part of [`every_table_applies_where_only_its_expected_bytes_are`]: nothing when
/// this test runs alone.
#[test]
fn package_in_a_child_process() {
    let Some(scenario) = common::scenario() else { return };
    let config = config(&scenario);
    let mut sites = common::sites(&config);
    let mut seeded: Vec<Site> = sites.clone();
    // A synthetic PE has the right stamp and site bytes, but a different digest.
    if !config.range_allocator {
        seeded.extend(common::range_sites());
    }
    // the cheats off: their site has the title's bytes too, and must keep them
    if !config.cheats {
        seeded.push(common::cheats_site());
    }
    seeded.push(common::script_site()); // synthetic source digest never qualifies
    // the fatal scenarios: one byte of one entry of the set is another
    let broken = match scenario.as_str() {
        "fatal pieces" => Some(("pieces", "tex_lock")),
        "fatal copyback" => Some(("copyback", "tex_water_targets_a_clear_cpu_q")),
        _ => None,
    };
    if let Some((set, name)) = broken {
        let s = seeded.iter_mut().find(|s| s.set == set && s.name == name).unwrap();
        *s.expect.last_mut().unwrap() ^= 0xff;
    }

    // A usable upscaler table alone must not change a single extra byte by default.
    let sr_sites = common::of_set(&common::sites(&Config { upscaler: true, ..config }), "upscaler");
    if scenario == "missing ffxQuery" {
        sites.push(sr_sites.iter().find(|s| s.name == "frame_upscaler_pick_mode").unwrap().clone());
        for name in &nativ64_larp::imports::UPSCALER[..3] {
            let import = nativ64::import_hook::Import { importer: "", module: nativ64_larp::imports::UPSCALER_DLL,
                name, address: 0x7000_0100, from_package: true };
            assert!(nativ64_larp::imports::bound(&import).is_some());
        }
    }
    seeded.extend(sr_sites);

    // the builder's four imports, bound by the loader's import hook before the provider runs
    for (i, name) in nativ64_larp::imports::BUILDER.iter().enumerate() {
        let import = nativ64::import_hook::Import {
            importer: "",
            module: "XboxBvhBuilder.dll",
            name,
            address: 0x7000_0000 + i as u64 * 0x10,
            from_package: true,
        };
        assert!(nativ64_larp::imports::bound(&import).is_some());
    }

    let snapshot: Arc<Mutex<Option<Snapshot>>> = Arc::default();
    let kept = snapshot.clone();
    let seeds = common::seeds(&seeded);
    let fixture = common::title_shaped();
    let source = config.range_allocator.then(|| title_exe().expect("retail source PE"));
    let larp = nativ64_larp::provider(source.as_deref().unwrap_or(&fixture), false);
    let img = common::load(
        &fixture,
        Provider::new(move |p| {
            p.apply(&seeds).unwrap();
            *kept.lock().unwrap() = Some(Snapshot::of(p.bytes(0, p.size()).unwrap()));
            (larp.0)(p);
        }),
    );
    let (base, size) = (img.base(), img.size());
    assert!(nativ64_larp::imports::builder_armed());
    assert!(!nativ64_larp::imports::upscaler_armed());

    // every site placed as its kind says
    for s in &sites {
        common::check_placed(base, size, s);
    }
    // the capacities set's four instructions address one table of ours, zeroed and writable,
    // as large as the pool's pages
    let leas: Vec<u64> = sites
        .iter()
        .filter(|s| s.kind == common::Kind::Lea)
        .map(|s| {
            let at = base + u64::from(s.rva);
            (at + 7).wrapping_add_signed(i64::from(i32::from_le_bytes(img.bytes_at(s.rva + 3, 4).unwrap().try_into().unwrap())))
        })
        .collect();
    assert_eq!(leas.len(), 4);
    assert!(leas.windows(2).all(|w| w[0] == w[1]), "{leas:x?}");
    unsafe {
        let table = leas[0] as *mut u64;
        let last = common::ALIAS_PAGES as usize - 1;
        assert_eq!(table.add(last).read(), 0);
        table.add(last).write(7);
    }
    // no byte changed but those of the sites
    let changed = snapshot.lock().unwrap().as_ref().unwrap().changed(img.bytes_at(0, size).unwrap());
    let outside: Vec<usize> = changed.iter().copied().filter(|&at| !common::in_a_site(&sites, at)).collect();
    assert!(outside.is_empty(), "changed outside the sites: {:x?}", &outside[..outside.len().min(16)]);
    // and every site changed
    for s in &sites {
        assert_ne!(img.bytes_at(s.rva, s.expect.len()).unwrap(), s.expect.as_slice(), "{} {}", s.set, s.name);
    }
    if !config.cheats {
        use nativ64_larp::hle::cheats;
        for i in 0..larp_game::cheats::ITEMS.len() {
            assert_eq!(cheats::request(i), Err(cheats::Refusal::NotHooked));
        }
        cheats::tick();
        assert_eq!(larp_gpu::overlay::perf::vehicle_speed_text(), None);
        assert_eq!(cheats::runs(), 0);
        let s = common::cheats_site();
        assert_eq!(img.bytes_at(s.rva, 5).unwrap(), s.expect.as_slice(), "the cheats' call is the title's");
    }
    // the menu: F10, then Tab twice reaches the Cheats page only with the cheats on
    use nativ64_larp::hle::settings;
    let press = |held| {
        settings::input(held, true);
        settings::input(0, false);
    };
    press(settings::TOGGLE);
    press(settings::NEXT_PAGE);
    press(settings::NEXT_PAGE);
    let text = settings::menu_text().unwrap().join("\n");
    assert_eq!(text.contains("[Cheats]"), config.cheats, "{text}");
    assert_eq!(nativ64_larp::hle::cheats::on(), config.cheats);
    eprintln!("hook package test: the menu's pages {}", if config.cheats { "with Cheats" } else { "without Cheats" });
    eprintln!("hook package test: {} sites placed and checked", sites.len());
}

/// A matching stamp/digest alone does not authorize stale mapped instructions. Spoil
/// the last byte of each span in turn; upstream refuses just that site, not its sibling.
#[test]
fn range_allocator_checks_both_mapped_spans_independently() {
    use nativ64_larp::{hooks::range_allocator, loader};
    for bad in 0..2 {
        let mut sites = common::range_sites();
        *sites[bad].expect.last_mut().unwrap() ^= 1;
        let seeds = common::seeds(&sites);
        let img = common::load(&common::title_shaped(), Provider::new(move |p| {
            p.apply(&seeds).unwrap();
            let base = p.base() as usize;
            loader::take_tally();
            loader::with_patcher(p, || unsafe { range_allocator::place(base) });
            assert_eq!(loader::take_tally().refused, 1);
        }));
        let stale = &sites[bad];
        assert_eq!(img.bytes_at(stale.rva, stale.expect.len()), Some(stale.expect.as_slice()));
        common::check_placed(img.base(), img.size(), &sites[1 - bad]);
    }
}

/// The title's executable: `NATIV64_TITLE_EXE`, else where this machine keeps it.
fn title_exe() -> Option<Vec<u8>> {
    let path = std::env::var_os("NATIV64_TITLE_EXE")
        .unwrap_or_else(|| "/path/to/game/title.exe".into());
    std::fs::read(path).ok()
}

/// Every expected byte of every set (the diagnostics and profiler sets, the upscaler's, both
/// consoles' pool sizes and both ultrawide modes too) against the title's executable (version
/// 1.0.2.1). Requires that file. No title code is run and no file bytes are written.
#[test]
#[ignore = "reads the title's executable: cargo test -- --ignored"]
fn every_expected_byte_is_the_titles() {
    let data = title_exe().expect("real-image hook-package test needs the title executable");
    let pe = nativ64_loader::Pe::parse(&data).unwrap();
    assert_eq!(pe.size_of_image, common::BUILD.1);
    let at = |rva: u32, len: usize| -> Option<&[u8]> {
        let s = pe.sections.iter().find(|s| rva >= s.virtual_address && rva + len as u32 <= s.virtual_address + s.raw_size)?;
        let o = (s.raw_offset + rva - s.virtual_address) as usize;
        data.get(o..o + len)
    };
    let sites = Config::everything();
    for binding in larp_game::cheats::script::HANDLERS {
        assert!(binding.matches(|r, bytes| at(r as u32, bytes.len()) == Some(bytes)), "{:?}", binding.native);
    }
    let mut differ = Vec::new();
    for s in &sites {
        if at(s.rva, s.expect.len()) != Some(s.expect.as_slice()) {
            differ.push(format!("{} {} at +{:#x}: {:02x?} in the file, {:02x?} expected", s.set, s.name, s.rva, at(s.rva, s.expect.len()), s.expect));
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n"));
    let mut sets: Vec<&str> = sites.iter().map(|s| s.set).collect();
    sets.sort_unstable();
    sets.dedup();
    eprintln!("{} sites of {} sets compared, every byte the title's", sites.len(), sets.len());
    // The verified retail build's 125, 16 more of the diagnostics, the profiler's 1, the upscaler's 3,
    // both consoles' pool sizes, the pool check and both display modes, and both cheats sites.
    assert_eq!(sites.len(), 125 + 16 + 1 + 3 + 2 + 3 + 2);
    assert_eq!(sets.len(), 28);

    // Exercise the production digest gate and both mapped writes without running title code.
    let path = std::env::var("NATIV64_TITLE_EXE").ok();
    let env = path.as_deref().map(|p| ("NATIV64_TITLE_EXE", p));
    let out = common::in_child(CHILD_TEST, "retail source", env.as_slice());
    assert!(out.status.success(), "{}", said(&out));
    let lines = common::set_lines(&String::from_utf8_lossy(&out.stderr));
    let range = lines.iter().find(|l| l.name == "range_allocator").unwrap();
    assert_eq!(range.placed, Some([1, 0, 1]), "{}", said(&out));
}
