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
    ("2560x1440", &[("LARP_RESOLUTION", "2560x1440"), ("LARP_HUD_PLACEMENT", "screen edges"), ("LARP_HUD_SCALE", "75%")]),
    ("series s 2560x1440", &[("LARP_RESOLUTION", "2560x1440"), ("NATIV64_CONSOLE_MODE", "series-s")]),
];

/// The sites a scenario's run places.
fn config(scenario: &str) -> Config {
    let build = Config::this_build();
    match scenario {
        "retail native 1440p" | "retail stock 1440p" | "retail stale temporal" => Config {
            resolution: Some((2560, 1440)), range_allocator: true, ..build
        },
        "retail native 4K" | "retail stock 4K" => Config { resolution: Some((3840, 2160)), range_allocator: true, ..build },
        "2560x1440" => Config { resolution: Some((2560, 1440)), ..build },
        s if s.starts_with("retail wide ") => {
            let (w,h) = s.split_whitespace().nth(2).unwrap().split_once('x').unwrap();
            Config { resolution: Some((w.parse().unwrap(), h.parse().unwrap())), series_s: s.ends_with("series-s"), range_allocator: true, ..build }
        }
        "series s 2560x1440" => Config { resolution: Some((2560, 1440)), series_s: true, ..build },
        s if s.starts_with("retail ") => Config { range_allocator: true, ..build },
        "cheats on" => Config { cheats: true, ..build },
        _ => build,
    }
}

/// The provider's lines a build of this binary's features gives with `config`: each set by
/// name, in `hooks::install`'s order, and its counts when placed.
fn expected(config: &Config) -> Vec<(&'static str, Option<[usize; 3]>)> {
    let diag = cfg!(feature = "diagnostics");
    let output = config.resolution.filter(|&r| r != (3840, 2160)).map(|_| [0, 0, 1]);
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
    v.extend([("mousehook", None), ("menu_focus", None), ("map_input", None), ("prompts", None)]);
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

#[test]
fn native_render_request_leaves_an_unreviewed_image_untouched() {
    let out = common::in_child(CHILD_TEST, "unreviewed temporal", &[("LARP_NATIVE_RENDER", "1")]);
    assert!(out.status.success(), "{}", said(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("title render scale unchanged (native TAA2 patch refused: source PE SHA-256"));
}

#[test]
#[ignore = "requires reviewed source PE"]
fn ordinary_output_changes_only_the_taa2_scale_when_requested() {
    let path = std::env::var("NATIV64_TITLE_EXE").unwrap_or_default();
    // Issue #3: only native render above 2560x1440 (here 4K) arms larp's stock-size target check.
    for (name, size, title_scale, log_scale, checked) in [("retail native 1440p", "2560x1440", "1", "1.0", false),
                                          ("retail stock 1440p", "2560x1440", "0", "0.667", false),
                                          ("retail stale temporal", "2560x1440", "1", "unchanged", false),
                                          ("retail native 4K", "3840x2160", "1", "1.0", true),
                                          ("retail stock 4K", "3840x2160", "0", "0.667", false)] {
        let out = common::in_child(CHILD_TEST, name, &[("NATIV64_TITLE_EXE", &path),
            ("LARP_RESOLUTION", size), ("LARP_UPSCALER", "0"), ("LARP_NATIVE_RENDER", title_scale)]);
        assert!(out.status.success(), "{name}: {}", said(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<_> = stderr.lines().filter_map(|s| s.strip_prefix("nativ64-larp: title render scale ")).collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with(log_scale), "{name}: {}", lines[0]);
        let armed = format!("nativ64-larp: native render at {size}: title targets at a stock render size are logged");
        assert_eq!(stderr.contains(&armed), checked, "{name}");
    }
}

#[test]
#[ignore = "requires reviewed source PE"]
fn native_output_owns_all_five_sites_for_each_mode_and_console() {
    let path = std::env::var("NATIV64_TITLE_EXE").unwrap_or_default();
    for size in ["3440x1440", "5120x1440", "2560x1080"] {
        for model in ["series-x", "series-s"] {
            let name = format!("retail wide {size} {model}");
            let mut env = vec![("NATIV64_TITLE_EXE", path.as_str()), ("NATIV64_CONSOLE_MODE", model),
                ("LARP_HUD_PLACEMENT", "screen edges"), ("LARP_HUD_SCALE", "75%"),
                ("LARP_EXPERIMENTAL_VIRTUAL_HUD", "1"),
                ("LARP_MNK", "1"), ("LARP_PROMPTS", "keys")];
            if name != "retail wide 2560x1080 series-s" { env.push(("LARP_RESOLUTION", size)); }
            let out = common::in_child(CHILD_TEST, &name, &env);
            assert!(out.status.success(), "{name}: {}", said(&out));
            assert_eq!(String::from_utf8_lossy(&out.stderr).matches("ignoring LARP_EXPERIMENTAL_VIRTUAL_HUD=1").count(), 1);
            let lines = common::set_lines(&String::from_utf8_lossy(&out.stderr));
            assert_eq!(lines[0].name, "native_output");
            assert_eq!(lines[0].placed, Some([0,0,5]));
            assert!(!lines.iter().any(|l| matches!(l.name.as_str(), "ui_pool_for_resolution" | "output_size")));
        }
    }
    for (scenario, reason) in [("retail stale padding", "settings padding"),
                               ("retail stale upscaler", "unexpected upscaler entry")] {
        let out = common::in_child(CHILD_TEST, scenario, &[("NATIV64_TITLE_EXE", &path),
            ("LARP_RESOLUTION", "3440x1440"), ("LARP_UPSCALER", "fsr")]);
        assert_eq!(out.status.code(), Some(1), "{}", said(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(reason), "{}", said(&out));
        assert!(stderr.contains("hook set native_output: not placed"));
        assert!(!stderr.lines().any(|l| l.contains("image patch native_output:") && l.contains(" applied")));
    }
}

#[test]
fn wide_request_is_fatal_on_unreviewed_or_wrong_mapped_build() {
    for (name, why) in [("wrong digest", "SHA-256"), ("wrong mapped build", "build")] {
        let out = common::in_child(CHILD_TEST, name, &[("LARP_RESOLUTION", "2560x1080")]);
        assert_eq!(out.status.code(), Some(1), "{}", said(&out));
        let lines = common::set_lines(&String::from_utf8_lossy(&out.stderr));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].name, "native_output");
        assert!(lines[0].placed.is_none() && lines[0].line.contains(why), "{}", said(&out));
    }
}

#[test]
fn input_requests_do_not_activate_on_an_unreviewed_source() {
    for (mouse, prompts, kbm, why_mouse, why_prompts) in [
        ("0", "xbox", "1", "not requested", "not requested"),
        ("1", "xbox", "1", "SHA-256", "not requested"),
        ("0", "keys", "1", "not requested", "SHA-256"),
        ("0", "playstation", "1", "not requested", "SHA-256"),
        ("1", "keys", "1", "SHA-256", "SHA-256"),
        ("1", "xbox", "0", "NATIV64_KBM=0", "not requested"),
    ] {
        let out = common::in_child(CHILD_TEST, "input gates", &[("LARP_MNK", mouse), ("LARP_PROMPTS", prompts), ("NATIV64_KBM", kbm), ("NATIV64_DS_TRIGGERS", "1")]);
        assert!(out.status.success(), "{}", said(&out));
        let lines = common::set_lines(&String::from_utf8_lossy(&out.stderr));
        for (name, why) in [("mousehook", why_mouse), ("menu_focus",why_mouse),("map_input",why_mouse),("prompts", why_prompts), ("pad-effects", "SHA-256")] {
            let set = lines.iter().find(|l| l.name == name).unwrap();
            assert!(set.placed.is_none() && set.line.contains(why), "{}", set.line);
        }
    }
}

#[test]
#[ignore = "requires reviewed source PE"]
fn input_sites_are_independent_and_reject_stale_mapped_values() {
    let path = std::env::var("NATIV64_TITLE_EXE").unwrap_or_default();
    for (name, mouse, keys, camera_ok, prompt_ok) in [
        ("retail input off", "0", "xbox", false, false),
        ("retail input mouse", "1", "xbox", true, false),
        ("retail input keys", "0", "keys", false, true),
        ("retail input symbols", "0", "playstation", false, true),
        ("retail input both", "1", "keys", true, true),
        ("retail stale camera", "1", "keys", false, true),
        ("retail stale menu entry", "1", "keys", true, true),
        ("retail stale menu owner", "1", "keys", true, true),
        ("retail stale menu caller", "1", "keys", true, true),
        ("retail stale map call", "1", "keys", true, true),
        ("retail stale map helper", "1", "keys", true, true),
        ("retail kbm veto", "1", "keys", false, true),
        ("retail stale slot", "1", "keys", true, false),
    ] {
        let out = common::in_child(CHILD_TEST, name, &[("LARP_MNK", mouse), ("LARP_PROMPTS", keys), ("NATIV64_KBM",if name.ends_with("veto"){"0"}else{"1"}), ("NATIV64_TITLE_EXE", &path)]);
        assert!(out.status.success(), "{}", said(&out));
        let lines = common::set_lines(&String::from_utf8_lossy(&out.stderr));
        for (set, placed) in [("mousehook", camera_ok.then_some([1,0,0])), ("menu_focus",(camera_ok && !name.starts_with("retail stale menu")).then_some([7,0,0])), ("map_input",(camera_ok && !name.contains("stale map")).then_some([6,0,0])), ("prompts", prompt_ok.then_some([0,0,1]))] {
            let line = lines.iter().find(|l| l.name == set).unwrap();
            assert_eq!(line.placed, placed, "{name}: {}", line.line);
            if name.contains("stale") && placed.is_none() && !(name.ends_with("camera") && set!="mousehook") { assert!(line.line.contains("not the code")); }
        }
    }
}

#[test]
fn input_hooks_require_the_mapped_build() {
    let out = common::in_child(CHILD_TEST, "wrong mapped build", &[("LARP_MNK", "1"), ("LARP_PROMPTS", "keys")]);
    assert!(out.status.success(), "{}", said(&out));
    let lines = common::set_lines(&String::from_utf8_lossy(&out.stderr));
    assert_eq!(lines.iter().map(|l|l.name.as_str()).collect::<Vec<_>>(), ["mousehook","menu_focus","map_input","prompts"]);
    assert!(lines.iter().all(|l| l.placed.is_none()));
}

/// The real installer (not the fake provider seam): no fourth import, so the sole extra
/// detour observes the pick. No provider probe or FG setup is allowed in this CPU test.
#[test]
fn opt_in_with_an_incomplete_binder_only_observes_the_pick() {
    for provider in ["dlss", "fsr", "dittosr", "3"] {
        let out = common::in_child(CHILD_TEST, "missing ffxQuery", &[("LARP_UPSCALER", provider), ("LARP_NATIVE_RENDER", "1")]);
        assert!(out.status.success(), "{provider}: {}", said(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("LARP_NATIVE_RENDER=1 ignored: external upscaler requested"));
        let lines = common::set_lines(&stderr);
        let sr = lines.iter().find(|l| l.name == "upscaler").unwrap();
        assert_eq!(sr.placed, Some([1, 0, 0]));
        assert!(sr.line.contains("no bound import ffxQuery"), "{}", sr.line);
    }
}

/// The child's part of [`every_table_applies_where_only_its_expected_bytes_are`]: nothing when
/// this test runs alone.
#[test]
fn package_in_a_child_process() {
    let Some(scenario) = common::scenario() else { return };
    // Resolve the new port mode from the same saved Resolution choice as ordinary modes.
    if scenario == "retail wide 2560x1080 series-s" {
        std::fs::write(nativ64_larp::hooks::settings_file(), "resolution = 2560x1080\n").unwrap();
    }
    if scenario == "wrong mapped build" {
        let mut fixture = common::title_shaped();
        fixture[0x88] ^= 1;
        let image = common::load(&fixture, nativ64_larp::provider(&fixture, true));
        assert_eq!(image.bytes_at(common::CAMERA_RVA,8).unwrap(), [0;8]);
        assert_eq!(image.bytes_at(common::MOVIE_SLOT,8).unwrap(), [0;8]);
        assert!(!nativ64::gameinput::mnk::enabled());
        return;
    }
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
    if matches!(scenario.as_str(), "retail stale padding" | "retail stale upscaler") {
        seeded.extend(common::of_set(&common::sites(&Config { resolution: Some((3440,1440)), ..config }), "native_output"));
        let bad = if scenario.ends_with("padding") { "settings padding" } else { "frame_reset_cb_output_render_size" };
        *seeded.iter_mut().find(|site| site.name == bad).unwrap().expect.last_mut().unwrap() ^= 1;
    }

    // Seed stock bytes on ordinary output too. Only the reviewed opt-in case may change them.
    let mut temporal = common::temporal_site("native_taa2");
    if scenario == "retail stale temporal" { temporal.expect[0] ^= 1; }
    if !seeded.iter().any(|site| site.rva == temporal.rva) {
        seeded.push(temporal.clone());
        if matches!(scenario.as_str(), "retail native 1440p" | "retail native 4K") {
            sites.push(temporal);
        }
    }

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
    let stale_camera = scenario == "retail stale camera";
    let stale_slot = scenario == "retail stale slot";
    let camera_ok = config.range_allocator && std::env::var("NATIV64_KBM").as_deref()!=Ok("0") && !stale_camera && std::env::var("LARP_MNK").as_deref() == Ok("1");
    let prompt_ok = config.range_allocator && !stale_slot && matches!(std::env::var("LARP_PROMPTS").as_deref(), Ok("keys" | "playstation"));
    let menu_ok=camera_ok && !scenario.starts_with("retail stale menu");
    let map_ok=camera_ok && !scenario.starts_with("retail stale map");
    let damage=scenario.clone();
    let img = common::load(
        &fixture,
        Provider::new(move |p| {
            p.apply(&seeds).unwrap();
            common::seed_input(p, stale_camera, stale_slot);
            if let Some(source)=&source {common::seed_ui(p,source,&damage); }
            *kept.lock().unwrap() = Some(Snapshot::of(p.bytes(0, p.size()).unwrap()));
            (larp.0)(p);
        }),
    );
    let wide = config.resolution.filter(|(w,h)| w * 9 > h * 16);
    if wide.is_some() { assert!(!larp_gpu::hud_layout::virtual_hud()); }
    // Native render (the TAA2 patch, or a wide output's profile) above 2560x1440 arms the stock-size target check.
    let native = wide.is_some() || matches!(scenario.as_str(), "retail native 1440p" | "retail native 4K");
    let armed = native.then(|| config.resolution.unwrap_or((3840, 2160))).filter(|&(w, h)| w > 2560 || h > 1440);
    assert_eq!(larp_gpu::nativesize::armed(), armed, "{scenario}");
    assert_eq!(larp_core::NATIVE_OUTPUT.get().copied(), wide);
    assert_eq!(larp_gpu::selected_present_size(), config.resolution);
    assert_eq!(larp_gpu::hud_layout::selected_edges(), wide.is_some());
    let stage = larp_gpu::hud_layout::selected_virtual_size((5120,1440)).unwrap();
    assert_eq!(stage, if wide.is_some() { (10240,2880) } else { (3840,2160) });
    assert_eq!(nativ64::gameinput::mnk::enabled(), camera_ok);
    assert_eq!(img.bytes_at(common::CAMERA_RVA, 1).unwrap() == [0xe9], camera_ok);
    for (enabled,sites) in [(menu_ok,common::MENU_ENTRIES),(map_ok,common::MAP_ENTRIES)] {
        if enabled {for &(r,_) in sites {let b=img.bytes_at(r,5).unwrap();assert_eq!(b[0],if matches!(r,0x02322ec3|0x02323392){0xe8}else{0xe9});
            let dest=(img.base()+r as u64+5).wrapping_add_signed(i32::from_le_bytes(b[1..].try_into().unwrap())as i64);
            assert!(dest>=img.base()+img.size()as u64 && dest<img.base()+(1<<31));}}
    }
    let old = img.base() + common::MOVIE_BUILDER + u64::from(stale_slot);
    assert_eq!(img.bytes_at(common::MOVIE_SLOT,8).unwrap() != old.to_le_bytes(), prompt_ok);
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
    let outside: Vec<usize> = changed.iter().copied().filter(|&at| !(common::in_a_site(&sites, at)
        || camera_ok && (common::CAMERA_RVA..common::CAMERA_RVA+8).contains(&(at as u32))
        || [(menu_ok,common::MENU_ENTRIES),(map_ok,common::MAP_ENTRIES)].into_iter().any(|(on,sites)|on && sites.iter().any(|&(r,n)| (r as usize..r as usize+n).contains(&at)))
        || prompt_ok && (common::MOVIE_SLOT..common::MOVIE_SLOT+8).contains(&(at as u32)))).collect();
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
        .filter(|p| !p.is_empty()).unwrap_or_else(|| "/path/to/game/title.exe".into());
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
    // both console pools, the ordinary pool check, four more native sites and both cheats sites.
    assert_eq!(sites.len(), 125 + 16 + 1 + 3 + 2 + 1 + 4 + 2);
    assert_eq!(sets.len(), 29);

    // Exercise the production digest gate and both mapped writes without running title code.
    let path = std::env::var("NATIV64_TITLE_EXE").ok();
    let env = path.as_deref().map(|p| ("NATIV64_TITLE_EXE", p));
    let out = common::in_child(CHILD_TEST, "retail source", env.as_slice());
    assert!(out.status.success(), "{}", said(&out));
    let lines = common::set_lines(&String::from_utf8_lossy(&out.stderr));
    let range = lines.iter().find(|l| l.name == "range_allocator").unwrap();
    assert_eq!(range.placed, Some([1, 0, 1]), "{}", said(&out));
}
