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
    // The engines this runner can start (the launcher asks before offering vkx): one line.
    if args == ["--check", "--engines"] || args == ["--engines"] {
        println!("engines: larp{}", if cfg!(feature = "vkx") { " vkx" } else { "" });
        // Where a vkx run would take DLSS 5's nvngx_dlssnr.dll from with no file set: the
        // launcher shows it (one search, the runner's).
        #[cfg(feature = "vkx")]
        {
            let exe = std::env::current_exe().ok();
            let get = |k: &str| std::env::var(k).ok();
            match nativ64_vkx::trust::dlssnr_path(None, exe.as_deref(), get) {
                Some(p) => println!("vkx dlss-nr: {}", p.display()),
                None => println!(
                    "vkx dlss-nr: none ({})",
                    nativ64_vkx::trust::dlssnr_candidates(exe.as_deref(), get)
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        }
        return ExitCode::SUCCESS;
    }
    if args == ["--check", "--build-features"] {
        // private build only: begin
        #[cfg(feature = "owner-durables")]
        println!("NATIV64_PRIVATE_BUILD=1\nowner-durables");
        // private build only: end
        return ExitCode::SUCCESS;
    }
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
    // The experimental vkx backend (`NATIV64_D3D12=vkx`, only in a runner built with `vkx`).
    #[cfg(feature = "vkx")]
    let vkx = nativ64_loader::vkx::requested();
    #[cfg(not(feature = "vkx"))]
    let vkx = false;
    // Environment for the renderer before any worker thread starts.
    if !vkx && !supported_renderer(std::env::var_os("NATIV64_D3D12").as_deref()) {
        eprintln!("nativ64-run: only NATIV64_D3D12=larp is supported; unset it or use larp");
        return ExitCode::from(64);
    }
    if vkx {
        // First, before anything maps memory: vkx's memory manager claims its windows.
        #[cfg(feature = "vkx")]
        if let Err(code) = vkx_preinit() {
            return code;
        }
        // `--prepare` under vkx: the shared port's prebuild fills vkx's pipeline store from the
        // game's shipped pipeline list (nativ64_vkx::prebuild), after the memory manager is up.
        #[cfg(feature = "vkx")]
        if args.first().map(String::as_str) == Some("--prepare") {
            return ExitCode::from(nativ64_vkx::prebuild::run(&args[1..], vkx_settings()));
        }
    } else {
        nativ64_larp::preinit();
        // `--prepare` on the larp base: the title's shaders translated into its shader cache, no
        // device. (The old base's prepare went with its Direct3D 12 engine.)
        if let Some(code) = nativ64_larp::prepare::from_args(&args) {
            return ExitCode::from(code);
        }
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
    if vkx {
        #[cfg(feature = "vkx")]
        eprintln!(
            "nativ64: renderer vkx ({}); XMem by vkx's memory manager",
            nativ64_vkx::build_info()
        );
    } else {
        for line in nativ64::console::start_lines(mode, renderer) {
            eprintln!("{line}");
        }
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
            // Hash the same source PE we map, before relocation or any provider writes. vkx
            // places its own observation rules.
            patches: if vkx { vkx_patches(&data) } else { Some(nativ64_larp::provider(&data, check)) },
            imports: if vkx { vkx_import_hook() } else { Some(nativ64_larp::import_hook()) },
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
    #[cfg(feature = "vkx")]
    if vkx && !check {
        return vkx_run(&img, path, timeout);
    }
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
    #[cfg(feature = "vkx")]
    if vkx {
        vkx_check_report(&img);
    }
    ExitCode::SUCCESS
}

/// The groups of vkx's observation rules placed so far (vkx phase 4: stream, then memory, then
/// graphics).
#[cfg(feature = "vkx")]
const VKX_RULE_GROUPS: &str = "stream,memory,graphics,timing";

/// vkx's rules (less those the settings leave out), then the larp hook sets that do not depend
/// on the renderer: the DualSense's pad effects and the button-prompt redraw (`LARP_PROMPTS`).
#[cfg(feature = "vkx")]
fn vkx_patches(source_pe: &[u8]) -> Option<nativ64_loader::patch::Provider> {
    let vkx = nativ64_vkx::patches::provider_leaving_out(VKX_RULE_GROUPS, vkx_settings().switches(), vkx_settings().left_out_rules());
    let larp_sets = nativ64_larp::vkx_provider(source_pe);
    Some(nativ64_loader::patch::Provider::new(move |patcher| {
        (vkx.0)(patcher);
        (larp_sets.0)(patcher);
    }))
}

/// F7's frame capture under vkx (`NATIV64_VKX_CAPTURE=on`): a new folder under nativ64's state
/// folder, named in the log, and the display's centre as the watched pixel.
#[cfg(feature = "vkx")]
fn vkx_capture_frames() -> Option<(std::path::PathBuf, Option<String>)> {
    let s = vkx_settings();
    if !s.capture {
        return None;
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dir = state.join("nativ64/vkx-captures").join(secs.to_string());
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("nativ64-vkx: no frame capture: {}: {e}", dir.display());
        return None;
    }
    let watch = s.capture_watch();
    eprintln!(
        "nativ64-vkx: frame capture: F7 takes two frames into {}, the draws under pixel {} one by one",
        dir.display(),
        watch.as_deref().unwrap_or("(none: no display size)")
    );
    Some((dir, watch))
}

/// A vkx run's settings: the launcher's, from the environment it composed (nativ64-vkx
/// `settings`); vkx's own `GFX_*` environment is not read.
#[cfg(feature = "vkx")]
fn vkx_settings() -> &'static nativ64_vkx::settings::Settings {
    static S: std::sync::OnceLock<nativ64_vkx::settings::Settings> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        let exe = std::env::current_exe().ok();
        nativ64_vkx::settings::from_env_at(|k| std::env::var(k).ok(), exe.as_deref())
    })
}

#[cfg(not(feature = "vkx"))]
fn vkx_patches(_source_pe: &[u8]) -> Option<nativ64_loader::patch::Provider> {
    None
}
#[cfg(feature = "vkx")]
fn vkx_import_hook() -> Option<nativ64::import_hook::Hook> {
    Some(nativ64_vkx::patches::import_hook(vkx_settings().switches()))
}
#[cfg(not(feature = "vkx"))]
fn vkx_import_hook() -> Option<nativ64::import_hook::Hook> {
    None
}

/// `NATIV64_D3D12=vkx`, first thing in `main`: vkx's memory manager starts (claiming its
/// address windows) before the loader, nativ64-gpu or anything else maps memory. The title
/// budget is `NATIV64_VKX_TITLE_BUDGET` ("auto", "stock" or MiB; default "auto").
#[cfg(feature = "vkx")]
fn vkx_preinit() -> Result<(), ExitCode> {
    let budget = std::env::var("NATIV64_VKX_TITLE_BUDGET").unwrap_or_else(|_| "auto".into());
    let config = nativ64_vkx::memory::Config {
        title_budget: budget,
        trace_vm: false,
    };
    nativ64_loader::vkx::select(&config).map_err(|e| {
        eprintln!("nativ64-run: {e}");
        ExitCode::from(70)
    })
}

/// A title run on vkx: its own SDL3 window and device instead of nativ64's window backend and
/// larp. Refused when vkx's observation rules are not all placed (below).
#[cfg(feature = "vkx")]
fn vkx_run(img: &Image, path: &str, timeout: u32) -> ExitCode {
    // A rule refused by its host function, or a pair placed half: the title must not run (their
    // host stops with exit code 2).
    if let Some(why) = nativ64_vkx::patches::refusal() {
        eprintln!("nativ64-run: vkx observation rules: {why}");
        return ExitCode::from(2);
    }
    let full = std::fs::canonicalize(path)
        .map_or_else(|_| path.to_string(), |p| p.to_string_lossy().into_owned());
    nativ64::process::set_main_module(img.base() as usize, &full);
    nativ64_loader::fault::install(img.base(), img.size());
    for d in img.dlls() {
        nativ64_loader::fault::register_dll(d.name(), d.base(), d.size());
    }
    nativ64_loader::fault::set_timeout(timeout);
    // The sound larp's crate computes for nativ64's audio, as under larp: the XMA decoder (music
    // and most effects) and the DSP's convolutions (TVs, phone calls, reverb). Neither touches
    // larp's renderer.
    #[cfg(feature = "larp")]
    {
        nativ64_larp::xma::install();
        nativ64_larp::dsp::install();
    }
    #[cfg(not(feature = "larp"))]
    eprintln!("nativ64-run: built without larp: no XMA decoder and no DSP convolutions under vkx");
    // After nativ64's fault handlers: the renderer's go on top and chain to them.
    let set_event = nativ64::lookup("kernel32.dll", "SetEvent").map(|e| {
        // SAFETY: nativ64's kernel32 SetEvent is an `extern "win64" fn(handle) -> BOOL`.
        unsafe { std::mem::transmute::<*const (), nativ64_vkx::device::SetEvent>(e.addr) }
    });
    // vkx's pipeline caches: built pipelines come back at the next start instead of being built
    // again (the shared port's own folder; NATIV64_VKX_PIPELINE_CACHE).
    let pipeline_cache = vkx_settings().pipeline_cache.as_deref().and_then(|dir| {
        match nativ64_vkx::device::claim_pipeline_cache(dir) {
            Ok((file, held)) => {
                eprintln!("nativ64-vkx: pipeline cache {} ({held})", dir.display());
                Some(file)
            }
            Err(e) => {
                eprintln!("nativ64-vkx: no pipeline cache for this run: {e}");
                None
            }
        }
    });
    if vkx_settings().pipeline_cache.is_none() {
        eprintln!("nativ64-vkx: no pipeline cache for this run (NATIV64_VKX_PIPELINE_CACHE=off)");
    }
    // The graphics descriptions the run builds, kept beside the store for the prepare's states
    // (the shared port keeps them in every run): only with the store this run claimed, under the
    // executable's identity.
    let capture = pipeline_cache.as_ref().and(vkx_settings().pipeline_cache.as_deref()).and_then(|dir| {
        let tag = nativ64_vkx::prebuild::capture_tag(std::path::Path::new(&full))?;
        Some((nativ64_vkx::prebuild::capture_file(dir), tag))
    });
    let device = nativ64_vkx::device::Config {
        window: nativ64_vkx::device::Window::Visible,
        pipeline_cache,
        title: std::env::var("NATIV64_WINDOW_TITLE").unwrap_or_else(|_| "nativ64".into()),
        set_event,
        // One owner: the launcher's settings (vkx_settings); vkx's GFX_* environment stays unread.
        read_env: false,
        device_name: vkx_settings().device_name.clone(),
        fullscreen: vkx_settings().fullscreen,
        width: vkx_settings().width,
        height: vkx_settings().height,
        dlss: vkx_settings().dlss.clone(),
        hud: vkx_settings().hud,
        shader_overrides: vkx_settings().shader_overrides.clone(),
        capture,
        // The launcher's themed icon as a PNG (larp's window names it to the compositor instead).
        icon: std::env::var_os("NATIV64_WINDOW_ICON_PNG")
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from),
        hdr: vkx_settings().hdr,
        output: vkx_settings().output.clone(),
        capture_frames: vkx_capture_frames(),
        // The window's keyboard, mouse, focus and close go through nativ64's own input path.
        input: true,
        ..Default::default()
    };
    if let Err(e) = nativ64_vkx::device::start(&device) {
        eprintln!("nativ64-run: {e}");
        return ExitCode::from(70);
    }
    // The title asks the runtime whether the screen can show HDR (XDisplayTryEnableHdrMode):
    // vkx's window answers.
    nativ64::xdisplay::set_hdr_source(Some(nativ64_vkx::device::display_hdr));
    // The DLSS features asked for, started and created once at the window's size before the
    // title runs (vkx.h 0.18): one line says which work on this card, and NGX's error if not.
    let d = &vkx_settings().dlss;
    if d.sr != 0 || d.fg != 0 || d.rr || d.nr {
        let (w, h) = match (vkx_settings().width, vkx_settings().height) {
            (0, _) | (_, 0) => (1280, 720),
            size => size,
        };
        let names = |m: u32| {
            ["SR", "FG", "RR", "NR"]
                .iter()
                .enumerate()
                .filter(|(i, _)| m & (1 << i) != 0)
                .map(|(_, n)| *n)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let status = nativ64_vkx::device::dlss_probe(w, h);
        match &status {
            Some(s) => eprintln!(
                "nativ64-vkx: DLSS started [{}], created at {w}x{h} [{}]{}{}",
                names(s.active),
                names(s.created),
                if s.fg_frames > 0 { format!(", {} generated frames per frame", s.fg_frames) } else { String::new() },
                if s.why.is_empty() { String::new() } else { format!("; {}", s.why) }
            ),
            None => eprintln!("nativ64-vkx: DLSS: the device gave no status"),
        }
        // DLSS super resolution asked for but not started: the DLSS patches are in place and
        // would send the game's upscaler nowhere, a black screen. Stop with the reason instead,
        // as the shared port's host does.
        if d.sr != 0 && status.as_ref().is_none_or(|s| s.active & 1 == 0) {
            eprintln!(
                "nativ64-run: DLSS super resolution did not start on this card{}. Set Upscaler to Off, \
                 or install NVIDIA's DLSS libraries, then play again",
                status.as_ref().filter(|s| !s.why.is_empty()).map_or(String::new(), |s| format!(" ({})", s.why))
            );
            nativ64_vkx::device::stop();
            return ExitCode::from(2);
        }
    }
    {
        let h = vkx_settings().hud;
        eprintln!(
            "nativ64-vkx: performance overlay {} at {}: F9 steps it (off, fps, frame, full); building-shaders line {}",
            nativ64_vkx::device::HUD_LEVELS[h.level as usize],
            nativ64_vkx::device::HUD_CORNERS[h.corner as usize],
            if h.compile_notice { "on" } else { "off" }
        );
    }
    // vkx's window is the title's: its messages, pumped at every peek of the title's queue.
    nativ64::windowing::set_backend(nativ64_vkx::window::backend());
    match img.run_main() {
        Ok(code) => ExitCode::from(code as u8),
        Err(e) => {
            eprintln!("nativ64-run: {path}: {e}");
            ExitCode::from(1)
        }
    }
}

/// `--check` with vkx: every import of the graphics modules and where it is bound, the start-up
/// order vkx recorded, and whether nativ64's own XMem stayed unused.
#[cfg(feature = "vkx")]
fn vkx_check_report(img: &Image) {
    let mut bound = 0;
    let mut unbound = 0;
    for (owner, im) in std::iter::once(("exe", img)).chain(img.dlls().iter().map(|d| (d.name(), d)))
    {
        for i in im
            .imports
            .iter()
            .filter(|i| nativ64_vkx::graphics_module(&i.module))
        {
            let vkx = nativ64_vkx::lookup(&i.module, &i.name).is_some();
            if i.resolved && vkx {
                bound += 1;
                println!("  vkx: {owner}: {} bound to vkx", i.display());
            } else {
                unbound += 1;
                println!("  vkx: {owner}: {} unresolved", i.display());
            }
        }
    }
    println!("vkx imports:  {bound} bound to vkx, {unbound} unresolved");
    let placements = nativ64_vkx::patches::report();
    for p in &placements {
        let near = p.stated_rva != 0 && p.match_rva.abs_diff(p.stated_rva) <= 0x400;
        let state = match (&p.result, p.wanted) {
            (Err(e), false) => format!("not placed, {e}"),
            (Ok(()), false) => "not placed".to_string(),
            (Ok(()), _) => format!(
                "placed at image+{:#x} ({} writes, {} jumps, {} stubs, {} targets; stated +{:#x}{})",
                p.match_rva,
                p.writes,
                p.jumps,
                p.stubs,
                p.targets,
                p.stated_rva,
                if near { ", near" } else { "" }
            ),
            (Err(e), _) => format!("NOT placed: {e}"),
        };
        println!("  vkx rule {}: {state}", p.name);
    }
    let wanted = placements.iter().filter(|p| p.wanted).count();
    let placed = placements.iter().filter(|p| p.wanted && p.result.is_ok()).count();
    let unported = placements.iter().filter(|p| !p.ported).count();
    println!(
        "vkx rules:    {placed} of {wanted} placed ({VKX_RULE_GROUPS}), {} off with these switches, {unported} not ported yet",
        placements.len() - wanted - unported
    );
    println!(
        "vkx wrapped:  {} package DLL imports",
        nativ64_vkx::patches::wrapped_imports()
    );
    println!(
        "vkx refusal:  {}",
        nativ64_vkx::patches::refusal().unwrap_or_else(|| "none".into())
    );
    for line in vkx_settings().lines() {
        println!("vkx setting:  {line}");
    }
    for note in &vkx_settings().notes {
        println!("vkx note:     {note}");
    }
    println!("vkx startup:  {}", nativ64_vkx::startup().join(", "));
    println!(
        "nativ64 xmem: {}",
        if nativ64_gpu::xmem::started() {
            "started"
        } else {
            "not started"
        }
    );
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
