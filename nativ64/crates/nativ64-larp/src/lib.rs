//! nativ64-larp: larp's renderer (`larp-gpu`, host Direct3D 12 on native vkd3d-proton) behind
//! the title's `d3d12_xs` and `xg_xs` imports. The loader links this crate with its `larp`
//! feature, which the runner requires.
//!
//! The two modules switch together: the renderer reads texture memory with
//! `larp_formats::texture::Layout`, so the title must lay its textures out with the same XG.
//!
//! What `nativ64-run` calls, in order: [`preinit`] first thing in `main` (no thread exists
//! yet), [`provider`] and [`import_hook`] while the image loads (with `--check` too),
//! [`lookup`] while binding imports, [`install`] after nativ64's fault handlers and window
//! backend are in place and before the title's entry point.
//!
//! [`glue`] tells the renderer what nativ64's memory, storage and threads do; [`imports`] binds
//! the title's ray-tracing builder imports to forwarders the provider arms; [`hooks`] is
//! larp's hook package, placed by the provider.
//!
//! Build: `--config crates/nativ64-larp/linux-native-larp.toml` (sets `larp_linux_d3d12`).

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
compile_error!("nativ64-larp supports Linux x86_64 only");
#[cfg(not(larp_linux_d3d12))]
compile_error!(
    "nativ64-larp needs larp-gpu's host path: build with \
     `--config crates/nativ64-larp/linux-native-larp.toml`"
);

mod aliases;
mod legacy_env;
mod armed;
pub mod d3d12;
pub mod dsp;
pub mod glue;
pub mod hle;
pub mod hooks;
pub mod imports;
pub mod loader;
pub mod prepare;
mod split;
pub mod xg;
pub mod xma;

// The hook package's files name each other from the crate root, as upstream (`hooks/mod.rs`).
// `heap_events` and `mips` are named only in doc links there.
#[allow(unused_imports)]
pub(crate) use hooks::{copyback, heap_events, mips, pieces};

use nativ64::image_patch::Provider;
use nativ64::import_hook::Hook;
use nativ64::{normalize_module, Export};
use std::path::PathBuf;
/// The modules served here; every other module is nativ64's.
pub const MODULES: [&str; 2] = ["d3d12_xs", "xg_xs"];

/// One table per module file.
pub static TABLES: &[&[Export]] = &[d3d12::EXPORTS, xg::EXPORTS];

/// Find a larp export by module and name.
pub fn lookup(module: &str, name: &str) -> Option<&'static Export> {
    let m = normalize_module(module);
    if !MODULES.contains(&m.as_str()) {
        return None;
    }
    TABLES
        .iter()
        .flat_map(|t| t.iter())
        .find(|e| e.module == m && e.name == name)
}

/// `~/.local/state/nativ64-launcher`, where the launcher keeps its state.
pub fn state_dir() -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into());
    PathBuf::from(home).join(".local/state/nativ64-launcher")
}

/// larp's replacement shaders as this build compiled them (`build.rs`): 87 programs, with
/// the `.views` and `.interface` files beside them.
pub const SHADER_REPLACE: &str = env!("NATIV64_LARP_SHADER_REPLACE");

/// The renderer's caches: `shaders`, `pipelines` and vkd3d-proton's `vkd3d`. Not victory's
/// folder: the two bases' caches are not interchangeable.
pub fn cache_dir() -> PathBuf {
    // Keep prepare.lock and both producers of shader entries in the same
    // XDG state folder as the launcher. Ignore relative XDG paths as it does.
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from)
        .filter(|p| p.is_absolute()).map(|p| p.join("nativ64-launcher"));
    state.unwrap_or_else(state_dir).join("larp-cache")
}

/// Sets `name` to `value` unless the user set it.
fn default_env(name: &str, value: impl AsRef<std::ffi::OsStr>) {
    if std::env::var_os(name).is_none() {
        // SAFETY (of `set_var`): `preinit` runs in `main` before any other thread is started.
        unsafe { std::env::set_var(name, value) };
    }
}

/// Before any thread exists, set the window title and icon and configure the renderer:
/// - the `tracing` subscriber (filter `LARP_LOG`, else `RUST_LOG`, else info). Here and not in
///   [`install`]: the provider runs inside the image's load, before `install` and with
///   `--check` without it, and its lines would be lost.
/// - `LARP_UPSCALER=off`: no upscaler hooks unless explicitly enabled.
/// - `LARP_SHADER_REPLACE`: the replacement shaders this build compiled ([`SHADER_REPLACE`]).
/// - `VKD3D_FILTER_DEVICE_NAME` from nativ64's `NATIV64_GPU` (vkd3d-proton's card).
/// - `VKD3D_SHADER_CACHE_PATH`: `larp-cache/vkd3d` (else vkd3d writes into the cwd).
/// - `LARP_DXCOMPILER`: `dxc/lib/libdxcompiler.so` under the state folder, if there (larp's
///   `D3DCompile`; its `libdxil.so` sits beside it).
///
/// Each only when unset. Then the renderer is told the console model and the card budget
/// ([`d3d12::early`]), before the provider places the hook package, which reads the model.
pub fn preinit() {
    default_env("NATIV64_WINDOW_TITLE", nativ64_gpu::wsi::DEFAULT_WINDOW_TITLE);
    default_env("NATIV64_WINDOW_ICON", "applications-games");
    logging();
    // private build only: begin
    #[cfg(feature = "owner-durables")]
    nativ64::xstore::init_durables();
    // private build only: end
    default_env("LARP_UPSCALER", "off");
    if !SHADER_REPLACE.is_empty() {
        default_env("LARP_SHADER_REPLACE", SHADER_REPLACE);
    }
    if let Some(gpu) = std::env::var_os("NATIV64_GPU").filter(|g| !g.is_empty()) {
        default_env("VKD3D_FILTER_DEVICE_NAME", gpu);
    }
    let vkd3d = cache_dir().join("vkd3d");
    let _ = std::fs::create_dir_all(&vkd3d);
    default_env("VKD3D_SHADER_CACHE_PATH", &vkd3d);
    let dxc = state_dir().join("dxc/lib/libdxcompiler.so");
    if dxc.exists() {
        default_env("LARP_DXCOMPILER", &dxc);
    }
    d3d12::early();
}

/// The renderer's and the copied hooks' `tracing` lines, to stderr.
fn logging() {
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::EnvFilter;
    let filter = std::env::var("LARP_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .unwrap_or_else(|_| "info".into());
    let lines = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_filter(EnvFilter::new(filter));
    let _ = tracing_subscriber::registry().with(lines).try_init();
}

/// The image patch provider: larp-gpu feeds the title's hang detector during its pipeline
/// waits ([`glue::feed_watchdog`]); byte 8 of the title's TLS template is logged (seam spec
/// Q3); larp's hook sets are placed in larp's order ([`hooks::install`]) after the build check.
/// Pass the same unmodified source bytes supplied to `Image::load`: the range allocator
/// is keyed by their SHA-256, not just the mapped headers.
/// In `check_only` mode the image is inspected without preparing a GPU provider.
pub fn provider(source_pe: &[u8], check_only: bool) -> Provider {
    let range_source_matches = hooks::range_allocator::matches_source(source_pe);
    Provider::new(move |patcher| {
        glue::feed_watchdog(patcher);
        // Seam spec Q3: whether a thread's block reads as made before the title's `tls_init`.
        match hooks::tls_template_byte(patcher, 8) {
            Some(byte) => eprintln!("nativ64-larp: title TLS template byte 8: {byte:#04x}"),
            None => eprintln!("nativ64-larp: title TLS template byte 8: no TLS directory in the image"),
        }
        let check = glue::check_build(patcher);
        let cheat_digest = if check.is_ok() && hooks::cheats_on() {
            patcher.source().and_then(hooks::source_sha256)
        } else { None };
        hooks::install(patcher, check, range_source_matches, cheat_digest, check_only);
    })
}

/// The larp hook sets the vkx engine takes (it places vkx's own patches instead of the rest):
/// the DualSense's pad effects, and the button-prompt redraw when `LARP_PROMPTS` asks for one.
/// The same build check and source PE check as [`provider`].
pub fn vkx_provider(source_pe: &[u8]) -> Provider {
    let range_source_matches = hooks::range_allocator::matches_source(source_pe);
    Provider::new(move |patcher| {
        let check = glue::check_build(patcher);
        hooks::install_vkx_sets(patcher, check, range_source_matches);
    })
}

/// The import binding hook: the title's imports of its ray-tracing structure builder are bound
/// to forwarders that call the builder until the provider arms them ([`imports`]); the
/// upscaler's only with `LARP_UPSCALER` on.
pub fn import_hook() -> Hook {
    eprintln!(
            "nativ64-larp: import forwarders: the ray-tracing structure builder's four methods (calling the \
             builder until the hook sets arm them){}",
            if imports::upscaler_wanted() {
                ", the upscaler's four functions"
            } else {
                "; not the upscaler's (LARP_UPSCALER=off)"
            }
    );
    imports::hook()
}

/// After nativ64's fault handlers and window backend are installed, before the title's
/// entry point. The XMA decoder for nativ64's SHAPE contexts ([`xma`]) and the convolution
/// for its DSP streams ([`dsp`]) are installed. The
/// replacement shaders' folder is read (a failure ends the run, as in larp, since a program
/// must not be used before it is), and the glue is installed ([`glue::install`]). A run whose
/// hook sets were not placed (another build of the title) ends here with exit code 78.
pub fn install() {
    xma::install();
    dsp::install();
    if let Err(e) = larp_gpu::shader_replace::open() {
        eprintln!("nativ64-larp: {e}");
        std::process::exit(1);
    }
    if !hooks::ran() {
        eprintln!(
            "nativ64-larp: the hook sets were not placed (see the lines \
             above), and larp's renderer is fed by them, so the title is not started"
        );
        std::process::exit(78);
    }
    glue::install();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_serves_only_its_modules() {
        let e = lookup("XG_XS.dll", "XGCreateTextureComputer").unwrap();
        assert_eq!((e.module, e.status), ("xg_xs", nativ64::Status::Native));
        assert!(lookup("xg_xs", "XGSuggestSwizzleMode").is_some());
        assert!(lookup("xg_xs", "Nope").is_none());
        // other modules are never answered, whatever they export
        assert!(lookup("xmem", "XMemAlloc").is_none());
        assert!(lookup("kernel32", "XGCreateTextureComputer").is_none());
        for name in [
            "D3D12XboxCreateDevice",
            "D3D12ConfigureVirtualMemoryX",
            "D3D12SerializeRootSignature",
            "D3D12SerializeVersionedRootSignature",
            "D3D12CreateRootSignatureDeserializer",
            "IID_ID3D12Device",
        ] {
            assert!(lookup("d3d12_xs.dll", name).is_some(), "{name}");
        }
    }

    #[test]
    fn every_export_is_in_a_served_module() {
        for e in TABLES.iter().flat_map(|t| t.iter()) {
            assert!(MODULES.contains(&e.module), "{}", e.module);
            assert!(!e.addr.is_null());
        }
    }

    #[test]
    fn the_same_names_as_the_victory_base() {
        // the earlier integration's tables, by name (that crate cannot be linked here).
        let mut names: Vec<&str> = TABLES.iter().flat_map(|t| t.iter()).map(|e| e.name).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "D3D12ConfigureVirtualMemoryX",
                "D3D12CreateRootSignatureDeserializer",
                "D3D12SerializeRootSignature",
                "D3D12SerializeVersionedRootSignature",
                "D3D12XboxCreateDevice",
                "IID_ID3D12Device",
                "XGCreateTextureComputer",
                "XGSuggestSwizzleMode",
            ]
        );
    }
}
