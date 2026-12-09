use nativ64_loader::{Image, LoadOptions};
use std::process::ExitCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowChoice {
    Headless,
    Wayland,
    X11,
}

// WAYLAND_SOCKET alone has never opted a direct run into Wayland. Explicit
// Wayland still delegates to connect_to_env, including its inherited-fd support.
fn window_candidates(
    legacy_headless: bool,
    backend: Option<&str>,
    wayland_display: bool,
    x_display: bool,
    require_graphical: bool,
) -> Result<Vec<WindowChoice>, String> {
    use WindowChoice::*;
    if legacy_headless {
        return Ok(vec![Headless]);
    }
    match backend.unwrap_or("auto") {
        "headless" => Ok(vec![Headless]),
        "wayland" => Ok(vec![Wayland]),
        "x11" => Ok(vec![X11]),
        "auto" => Ok(wayland_display
            .then_some(Wayland)
            .into_iter()
            .chain(x_display.then_some(X11))
            .chain((!require_graphical).then_some(Headless))
            .collect()),
        other => Err(format!(
            "invalid NATIV64_WINDOW_BACKEND={other:?}; expected auto, wayland, x11 or headless"
        )),
    }
}

// Only the selected connection escapes this function. Installation, window
// creation and surface export are downstream; none can trigger another probe.
fn select_window<T>(
    candidates: &[WindowChoice],
    mut wayland: impl FnMut() -> Result<T, String>,
    mut x11: impl FnMut() -> Result<T, String>,
    mut failed: impl FnMut(WindowChoice, String),
) -> Result<(WindowChoice, Option<T>), String> {
    use WindowChoice::*;
    for &candidate in candidates {
        let result = match candidate {
            Headless => return Ok((Headless, None)),
            Wayland => wayland(),
            X11 => x11(),
        };
        match result {
            Ok(connection) => return Ok((candidate, Some(connection))),
            Err(reason) => failed(candidate, reason),
        }
    }
    Err("no usable graphical backend; check WAYLAND_DISPLAY or DISPLAY, or explicitly select headless".into())
}

fn install_window_backend() -> Result<(), String> {
    use nativ64::windowing::{set_backend, WindowBackend};
    let nonempty = |var| std::env::var_os(var).is_some_and(|s| !s.is_empty());
    let backend = std::env::var_os("NATIV64_WINDOW_BACKEND");
    let candidates = window_candidates(
        std::env::var("NATIV64_WINDOW").as_deref() == Ok("headless"),
        backend.as_deref().map(|s| s.to_string_lossy()).as_deref(),
        nonempty("WAYLAND_DISPLAY"),
        nonempty("DISPLAY"),
        // Play scripts set this on the actual run; title import checks skip selection.
        std::env::var("NATIV64_REQUIRE_GRAPHICAL").as_deref() == Ok("1"),
    )?;
    let (choice, backend) = select_window::<Box<dyn WindowBackend>>(
        &candidates,
        || {
            Ok(Box::new(
                nativ64_gpu::wsi::wayland::WaylandBackend::new().map_err(|e| e.to_string())?,
            ))
        },
        || {
            Ok(Box::new(
                nativ64_gpu::wsi::x11::X11Backend::new().map_err(|e| e.to_string())?,
            ))
        },
        |candidate, reason| eprintln!("nativ64-run: {candidate:?} backend failed: {reason}"),
    )?;
    if let Some(b) = backend {
        set_backend(b);
    }
    eprintln!("nativ64-run: selected window backend: {choice:?}");
    Ok(())
}

fn start_window_backend() -> ExitCode {
    match install_window_backend() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nativ64-run: {e}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Standalone connection diagnostic: never load a title. Play scripts do
    // not call this; they require graphics on the real execution instead.
    if args == ["--check", "--window-backend"] {
        return start_window_backend();
    }
    // The launcher includes --check so an older binary cannot start a title.
    if args.starts_with(&["--check".into(), "--convert-larp-saves".into()]) {
        return match nativ64::xgamesave::larp_import::convert_args(&args[2..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("save conversion: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if args.iter().any(|a| a == "--list-pads") {
        println!("{}", nativ64::gameinput::list_pads(args.iter().any(|a| a == "--picker")));
        return ExitCode::SUCCESS;
    }
    // Environment for the renderer before any worker thread starts.
    if !supported_renderer(std::env::var_os("NATIV64_D3D12").as_deref()) {
        eprintln!("nativ64-run: only NATIV64_D3D12=larp is supported; unset it or use larp");
        return ExitCode::from(64);
    }
    nativ64_larp::preinit();
    // `--prepare` on the larp base: the title's shaders translated into its shader cache, no
    // device. (The old base's prepare went with its Direct3D 12 engine.)
    if let Some(code) = nativ64_larp::prepare::from_args(&args) {
        return ExitCode::from(code);
    }
    let check = args.iter().any(|a| a == "--check");
    let all = args.iter().any(|a| a == "--all");
    let trace_imports = args.iter().any(|a| a == "--trace-imports");
    let mut timeout = 20u32;
    let mut path = None;
    let mut data_dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--data" {
            match it.next() {
                Some(v) => data_dirs.push(v.into()),
                None => {
                    eprintln!("nativ64-run: --data needs a directory");
                    return ExitCode::from(64);
                }
            }
            continue;
        }
        if a == "--timeout" {
            match it.next().and_then(|v| v.parse().ok()) {
                Some(v) => timeout = v,
                None => {
                    eprintln!("nativ64-run: --timeout needs a number of seconds");
                    return ExitCode::from(64);
                }
            }
        } else if !a.starts_with("--") {
            path = Some(a);
        }
    }
    let Some(path) = path else {
        eprintln!(
            "usage: nativ64-run --list-pads\n       nativ64-run --check --window-backend\n       nativ64-run [--check [--all]] [--timeout SECONDS] [--trace-imports] [--data DIR]... <exe>"
        );
        return ExitCode::from(64);
    };
    // The registry's console switch is read once, here, so a mistyped value stops the run.
    if let Err(e) = nativ64::api_ms_win_core_registry::console_mode_switch() {
        eprintln!("nativ64-run: {e}");
        return ExitCode::from(64);
    }
    // The console model it tells the title, and every place that follows it.
    let renderer = Some("nativ64-larp");

    let mode = nativ64::api_ms_win_core_registry::console_mode();
    for line in nativ64::console::start_lines(mode, renderer) {
        eprintln!("{line}");
    }
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("nativ64-run: {path}: {e}");
            return ExitCode::from(1);
        }
    };
    nativ64::paths::set_extra_package_dirs(data_dirs);
    // DLL search list: the exe's directory first, then the extra package directories.
    let mut search_dirs = vec![std::fs::canonicalize(path)
        .ok()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
        .unwrap_or_else(|| ".".into())];
    search_dirs.extend(nativ64::paths::extra_package_dirs());
    let native_modules = std::env::var("NATIV64_NATIVE_MODULES")
        .map(|v| {
            v.split(',')
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let _pad_session = (!check).then(nativ64::gameinput::init_host_pad);
    let img = match Image::load(
        &data,
        &LoadOptions {
            trace_imports,
            search_dirs,
            native_modules,
            // Hash the same source PE we map, before relocation or any provider writes.
            patches: Some(nativ64_larp::provider(&data, check)),
            imports: Some(nativ64_larp::import_hook()),
            ..LoadOptions::default()
        },
    ) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("nativ64-run: {path}: {e}");
            return ExitCode::from(1);
        }
    };
    drop(data);
    if !check {
        let code = start_window_backend();
        if code != ExitCode::SUCCESS {
            return code;
        }
        let full = std::fs::canonicalize(path)
            .map_or_else(|_| path.clone(), |p| p.to_string_lossy().into_owned());
        nativ64::process::set_main_module(img.base() as usize, &full);
        nativ64_loader::fault::install(img.base(), img.size());
        for d in img.dlls() {
            nativ64_loader::fault::register_dll(d.name(), d.base(), d.size());
        }
        nativ64_loader::fault::set_timeout(timeout);
        // After nativ64's fault handlers: the renderer's go on top and chain to them.
        nativ64_larp::install();
        // SAFETY: this is the image verified by the settings provider. It
        // remains mapped until both run_main and the LOD fallback return.
        let result = unsafe {
            nativ64_larp::hle::settings::with_world_lod(img.base() as usize, || img.run_main())
        };
        return match result {
            Ok(code) => ExitCode::from(code as u8),
            Err(e) => {
                eprintln!("nativ64-run: {path}: {e}");
                ExitCode::from(1)
            }
        };
    }
    let unresolved: Vec<_> = img.unresolved().collect();
    println!(
        "image base:   {:#x} (preferred {:#x})",
        img.base(),
        img.preferred_base
    );
    println!("entry point:  {:#x}", img.entry_point());
    println!("sections:     {}", img.section_count);
    println!(
        "imports:      {} total, {} resolved, {} unresolved",
        img.imports.len(),
        img.imports.len() - unresolved.len(),
        unresolved.len()
    );
    for i in unresolved.iter().take(if all { usize::MAX } else { 20 }) {
        println!("  unresolved: {}", i.display());
    }
    println!("package DLLs: {}", img.dlls().len());
    for d in img.dlls() {
        println!(
            "  {} at {:#x} ({}), {} imports, {} unresolved",
            d.name(),
            d.base(),
            d.path(),
            d.imports.len(),
            d.unresolved().count()
        );
    }
    // Unresolved imports per module, for the main image and each DLL.
    for (owner, im) in
        std::iter::once(("exe", &img)).chain(img.dlls().iter().map(|d| (d.name(), d)))
    {
        let mut per: std::collections::BTreeMap<&str, usize> = Default::default();
        for i in im.unresolved() {
            *per.entry(i.module.as_str()).or_default() += 1;
        }
        for (m, n) in per {
            println!("  unresolved in {owner}: {m}: {n}");
        }
    }
    ExitCode::SUCCESS
}

fn supported_renderer(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v == "larp")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_candidates_depend_on_nonempty_display_names_not_socket_or_session_type() {
        use WindowChoice::*;
        for (w, x, order) in [
            (true, true, vec![Wayland, X11]),
            (true, false, vec![Wayland]),
            (false, true, vec![X11]),
            (false, false, vec![]),
        ] {
            for backend in [None, Some("auto")] {
                assert_eq!(
                    window_candidates(false, backend, w, x, true).unwrap(),
                    order
                );
                let mut direct = order.clone();
                direct.push(Headless);
                assert_eq!(
                    window_candidates(false, backend, w, x, false).unwrap(),
                    direct
                );
            }
        }
    }

    #[test]
    fn overrides_ignore_display_names_and_interactive_requirement() {
        use WindowChoice::*;
        for w in [false, true] {
            for x in [false, true] {
                for required in [false, true] {
                    for (name, choice) in
                        [("headless", Headless), ("wayland", Wayland), ("x11", X11)]
                    {
                        assert_eq!(
                            window_candidates(false, Some(name), w, x, required).unwrap(),
                            [choice]
                        );
                    }
                    for name in [
                        None,
                        Some("wayland"),
                        Some("x11"),
                        Some("auto"),
                        Some("bad"),
                    ] {
                        assert_eq!(
                            window_candidates(true, name, w, x, required).unwrap(),
                            [Headless]
                        );
                    }
                }
            }
        }
        for name in ["", "X11", "invalid"] {
            let err = window_candidates(false, Some(name), true, true, false).unwrap_err();
            assert!(err.contains("auto, wayland, x11 or headless"));
        }
    }

    #[test]
    fn first_success_stops_and_only_failures_are_reported() {
        use WindowChoice::*;
        let mut errors = Vec::new();
        let candidates = [Wayland, X11, Headless];
        assert_eq!(
            select_window(&candidates, || Ok(1), || panic!(), |_, _| panic!()),
            Ok((Wayland, Some(1)))
        );
        assert_eq!(
            select_window(
                &candidates,
                || Err("socket".into()),
                || Ok(2),
                |c, e| errors.push((c, e))
            ),
            Ok((X11, Some(2)))
        );
        assert_eq!(errors, [(Wayland, "socket".into())]);
        errors.clear();
        assert_eq!(
            select_window::<()>(
                &candidates,
                || Err("wl".into()),
                || Err("xcb".into()),
                |c, e| errors.push((c, e))
            ),
            Ok((Headless, None))
        );
        assert_eq!(errors, [(Wayland, "wl".into()), (X11, "xcb".into())]);
        assert_eq!(
            select_window::<()>(&[Headless], || panic!(), || panic!(), |_, _| panic!()),
            Ok((Headless, None))
        );
    }

    #[test]
    fn no_implicit_headless_when_graphics_are_required() {
        use WindowChoice::*;
        for candidates in [&[][..], &[Wayland], &[X11], &[Wayland, X11]] {
            let mut failed = Vec::new();
            assert!(select_window::<()>(
                candidates,
                || Err("wl".into()),
                || Err("xcb".into()),
                |c, _| failed.push(c)
            )
            .unwrap_err()
            .contains("no usable graphical backend"));
            assert_eq!(failed, candidates);
        }
    }

    #[test]
    fn unset_means_larp_and_other_renderers_are_rejected() {
        assert!(supported_renderer(None));
        assert!(supported_renderer(Some("larp".as_ref())));
        assert!(!supported_renderer(Some("vulkan".as_ref())));
        assert!(!supported_renderer(Some("".as_ref())));
    }
}
