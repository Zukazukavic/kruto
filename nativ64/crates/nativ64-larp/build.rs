//! `larp_linux_d3d12` comes from crates/nativ64-larp/linux-native-larp.toml.
//!
//! larp's replacement shaders, compiled here so that no build leaves them out or behind their
//! sources (seam spec section 5): each `<16 hex>.<stage>.hlsl` of `<shaders>/replace` into
//! `$OUT_DIR/shader-replace/<16 hex>.<stage>.dxil` when that is missing or older than the
//! source or than any include (`*.hlsli`, `*.h` under `<shaders>`), and each `.views` or
//! `.interface` file beside a source copied beside the output. The folder is handed to the
//! crate as `NATIV64_LARP_SHADER_REPLACE`; `preinit` names it to larp-gpu in
//! `LARP_SHADER_REPLACE`.
//!
//! `<shaders>` is `LARP_SHADERS`, else `../../../larp-native/shaders` from this crate. The
//! compiler is the `dxc` program `DXC` names (linux-native-larp.toml sets it), else `dxc` on
//! the path; it runs with `<its folder>/../lib` first in `LD_LIBRARY_PATH`, where it finds
//! `libdxcompiler.so`. No compiler, no sources, a failed or misnamed file: the build fails.
//!
//! Copied from larp's `apps/larp/build.rs` (GPL-3.0-or-later): `STAGES`, `profile`,
//! `modified`, `newest_include`, `compile`, and `replacements` and `dxc` changed as said
//! (the output folder, the sources, the compiler's library path, no Windows Kits, failure in
//! place of an empty folder, and the files compiled on several threads).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(larp_linux_d3d12)");
    println!("cargo::rerun-if-changed=build.rs");
    replacements();
    larp_gpu_version();
}

/// larp-gpu's package version, which its shader cache's key holds
/// (`env!("CARGO_PKG_VERSION")` in `shader_cache.rs`): the prepare (`src/prepare.rs`) makes the
/// same key. Its own `version`, else the larp workspace's `[workspace.package]` one.
fn larp_gpu_version() {
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../larp-native");
    let crate_toml = tree.join("crates/larp-gpu/Cargo.toml");
    let workspace_toml = tree.join("Cargo.toml");
    println!("cargo::rerun-if-changed={}", crate_toml.display());
    println!("cargo::rerun-if-changed={}", workspace_toml.display());
    let version_in = |path: &Path, section: &str| -> Option<String> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut inside = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                inside = line == section;
            } else if inside && let Some(v) = line.strip_prefix("version") {
                let v = v.trim_start();
                if let Some(v) = v.strip_prefix('=') {
                    return Some(v.trim().trim_matches('"').to_owned());
                }
            }
        }
        None
    };
    let version = version_in(&crate_toml, "[package]")
        .or_else(|| version_in(&workspace_toml, "[workspace.package]"))
        .unwrap_or_else(|| panic!("larp-gpu's version: found in neither {} nor {}", crate_toml.display(), workspace_toml.display()));
    println!("cargo::rustc-env=NATIV64_LARP_GPU_VERSION={version}");
}

/// A replacement's stage names and dxc's target profiles.
const STAGES: [(&str, &str); 4] = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];

/// The target profile of a file named `<16 hex>.<stage>` (without its extension); `None` for
/// any other name.
fn profile(name: &str) -> Option<&'static str> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The newest include under `dir`, by modification time.
fn newest_include(dir: &Path, newest: &mut Option<SystemTime>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            newest_include(&path, newest);
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("hlsli" | "h")) {
            *newest = (*newest).max(modified(&path));
        }
    }
}

/// The compiler: `DXC`, else `dxc` found on the path. Neither: the build fails.
fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join("dxc"))
        .find(|exe| exe.is_file())
        .unwrap_or_else(|| {
            panic!(
                "replacement shaders: no dxc: DXC is not set and no dxc is on the path; name the \
                 compiler in DXC (linux-native-larp.toml does, build with \
                 `--config crates/nativ64-larp/linux-native-larp.toml`)"
            )
        })
}

/// `LD_LIBRARY_PATH` for the compiler: `<its folder>/../lib` (where the release keeps
/// `libdxcompiler.so`), then what was there.
fn library_path(dxc: &Path) -> std::ffi::OsString {
    let mut dirs = Vec::new();
    if let Some(bin) = dxc.parent() {
        dirs.push(bin.join("..").join("lib"));
    }
    if let Some(was) = std::env::var_os("LD_LIBRARY_PATH") {
        dirs.extend(std::env::split_paths(&was));
    }
    std::env::join_paths(dirs).expect("no ':' in the compiler's path")
}

/// One file compiled; written beside the output and renamed, so a reader never sees half a
/// file, and on failure the old output stays.
fn compile(dxc: &Path, library: &std::ffi::OsStr, from: &Path, to: &Path, profile: &str) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let run = Command::new(dxc)
        .env("LD_LIBRARY_PATH", library)
        .args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect"])
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        return Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr)));
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

fn replacements() {
    println!("cargo::rerun-if-env-changed=LARP_SHADERS");
    println!("cargo::rerun-if-env-changed=DXC");
    let shaders = std::env::var_os("LARP_SHADERS").map(PathBuf::from).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../larp-native/shaders")
    });
    let sources = shaders.join("replace");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR")).join("shader-replace");
    println!("cargo::rerun-if-changed={}", shaders.display());
    // NATIV64_LARP_SHADER_REPLACE_AS (build.sh: empty) names the folder compiled in instead of
    // this one; empty: none, and larp-gpu looks beside the binary.
    println!("cargo::rerun-if-env-changed=NATIV64_LARP_SHADER_REPLACE_AS");
    let named = std::env::var("NATIV64_LARP_SHADER_REPLACE_AS").unwrap_or_else(|_| out.display().to_string());
    println!("cargo::rustc-env=NATIV64_LARP_SHADER_REPLACE={named}");
    let entries = std::fs::read_dir(&sources).unwrap_or_else(|e| {
        panic!(
            "replacement shaders: the sources' folder {} cannot be read ({e}); LARP_SHADERS names \
             the folder that holds `replace/`",
            sources.display()
        )
    });
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    files.sort();
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    let mut include = None;
    newest_include(&shaders, &mut include);
    let mut failed: Vec<String> = Vec::new();
    // (source, output, profile) of each program to compile.
    let mut work: Vec<(PathBuf, PathBuf, &'static str)> = Vec::new();
    let mut programs = 0;
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let from = modified(path);
        if kind != "hlsl" {
            let to = out.join(format!("{name}.{kind}"));
            if modified(&to) < from {
                if let Err(e) = std::fs::copy(path, &to) {
                    failed.push(format!("{}: {e}", to.display()));
                }
            }
            continue;
        }
        programs += 1;
        let to = out.join(format!("{name}.dxil"));
        if modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include) {
            continue;
        }
        work.push((path.clone(), to, profile));
    }
    assert!(programs > 0, "replacement shaders: no <16 hex>.<stage>.hlsl in {}", sources.display());
    if !work.is_empty() {
        let compiler = dxc();
        let library = library_path(&compiler);
        let next = AtomicUsize::new(0);
        let errors = Mutex::new(Vec::new());
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(work.len());
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    while let Some((from, to, profile)) = work.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if let Err(e) = compile(&compiler, &library, from, to, profile) {
                            errors.lock().unwrap().push(e);
                        }
                    }
                });
            }
        });
        let mut errors = errors.into_inner().unwrap();
        errors.sort();
        errors.dedup();
        failed.extend(errors);
    }
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
}
