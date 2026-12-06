//! nativ64-victory: VIctory's renderer (`victory-gpu`, host Direct3D 12 on native
//! vkd3d-proton) behind the title's `d3d12_xs` and `xg_xs` imports, in place of nativ64-gpu's.
//! Opt-in twice: `nativ64-loader` links this crate only with its `victory` feature, and even
//! then the imports bind here only when `NATIV64_D3D12=victory`.
//!
//! The two modules switch together: the renderer reads texture memory with
//! `victory_formats::texture::Layout`, so the title must lay its textures out with the same
//! XG. `xmem` and `xcrdapi` stay nativ64-gpu's; [`glue`] tells the renderer what they do.
//!
//! What `nativ64-run` calls, in order: [`preinit`] first thing in `main` (no thread exists
//! yet), [`lookup`] while binding imports, [`install`] after nativ64's fault handlers and
//! window backend are in place and before the title's entry point.
//!
//! Build: `--config crates/nativ64-victory/linux-native.toml` (sets `victory_linux_d3d12`).

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
compile_error!("nativ64-victory supports Linux x86_64 only");
#[cfg(not(victory_linux_d3d12))]
compile_error!(
    "nativ64-victory needs victory-gpu's host path: build with \
     `--config crates/nativ64-victory/linux-native.toml`"
);

mod aliases;
mod armed;
pub mod d3d12;
pub mod dsp;
pub mod glue;
pub mod imports;
pub mod patches;
pub mod prepare;
mod split;
pub mod xg;
pub mod xma;

use nativ64::{normalize_module, Export};
use std::path::PathBuf;
use std::sync::OnceLock;

/// The environment variable that selects this renderer, and its value.
pub const SWITCH: &str = "NATIV64_D3D12";
pub const SWITCH_VALUE: &str = "victory";

/// The modules served here when selected; every other module is nativ64's.
pub const MODULES: [&str; 2] = ["d3d12_xs", "xg_xs"];

/// One table per module file.
pub static TABLES: &[&[Export]] = &[d3d12::EXPORTS, xg::EXPORTS];

/// Whether `NATIV64_D3D12=victory` (read once).
pub fn selected() -> bool {
    static SELECTED: OnceLock<bool> = OnceLock::new();
    *SELECTED.get_or_init(|| std::env::var(SWITCH).as_deref() == Ok(SWITCH_VALUE))
}

/// The export `name` of `module` if this crate serves it (`d3d12_xs` and `xg_xs` only). Does
/// not look at [`selected`]; the loader does.
pub fn lookup(module: &str, name: &str) -> Option<&'static Export> {
    let m = normalize_module(module);
    if !MODULES.contains(&m.as_str()) {
        return None;
    }
    #[cfg(feature = "direct-vulkan")]
    if m == "d3d12_xs" && host_choice() == Ok("vulkan") {
        match name {
            "D3D12ConfigureVirtualMemoryX" => return Some(&direct::MEMORY_CONFIG),
            "D3D12SerializeRootSignature" | "D3D12SerializeVersionedRootSignature" => {
                return nativ64_gpu::lookup(module, name)
            }
            "D3D12CreateRootSignatureDeserializer" => return Some(&direct::DESERIALIZER),
            _ => {}
        }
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

/// The renderer's caches: `shaders`, `pipelines` and vkd3d-proton's `vkd3d`.
pub fn cache_dir() -> PathBuf {
    #[cfg(feature = "vulkan-client")]
    if let Some(dir) = synthetic::CACHE.get() {
        return dir.clone();
    }
    state_dir().join("victory-cache")
}

/// Sets `name` to `value` unless the user set it.
fn default_env(name: &str, value: impl AsRef<std::ffi::OsStr>) {
    if std::env::var_os(name).is_none() {
        // SAFETY (of `set_var`): `preinit` runs in `main` before any other thread is started.
        std::env::set_var(name, value);
    }
}

/// Before any thread exists: the environment the renderer's libraries read when they load
/// (each only when unset). Does nothing unless [`selected`].
/// - `VKD3D_FILTER_DEVICE_NAME` from nativ64's `NATIV64_GPU` (vkd3d-proton's card).
/// - `VKD3D_SHADER_CACHE_PATH`: `victory-cache/vkd3d` (else vkd3d writes into the cwd).
/// - `VICTORY_DXCOMPILER`: `dxc/lib/libdxcompiler.so` under the state folder, if there (the
///   run-time HLSL compiler; its `libdxil.so` sits beside it).
/// - `VICTORY_DRIVER_WATCH=0`: the driver-event watch needs the Windows event log.
/// - `VICTORY_NATIVE_1440P=1` when a 1440p output is asked of the title's image ([`patches`]).
pub fn preinit() {
    if selected() && host_choice() == Ok("vulkan") {
        #[cfg(feature = "direct-vulkan")]
        victory_gpu::vulkan::select_direct();
        if let Some(gpu) = std::env::var_os("NATIV64_GPU").filter(|s| !s.is_empty()) {
            default_env("VICTORY_VK_DEVICE", gpu);
        }
        return;
    }
    if !selected() || host_choice() != Ok("d3d12") {
        return;
    }
    patches::preinit();
    if let Some(gpu) = std::env::var_os("NATIV64_GPU").filter(|g| !g.is_empty()) {
        default_env("VKD3D_FILTER_DEVICE_NAME", gpu);
    }
    let vkd3d = cache_dir().join("vkd3d");
    let _ = std::fs::create_dir_all(&vkd3d);
    default_env("VKD3D_SHADER_CACHE_PATH", &vkd3d);
    let dxc = state_dir().join("dxc/lib/libdxcompiler.so");
    if dxc.exists() {
        default_env("VICTORY_DXCOMPILER", &dxc);
    }
    default_env("VICTORY_DRIVER_WATCH", "0");
}

/// After nativ64's fault handlers and window backend are installed, before the title's
/// entry point: logging, the shim's hooks, the page observer, the kernel-write hook and the
/// fault handler order (see [`glue::install`]), only when [`selected`]. The XMA decoder for
/// nativ64's SHAPE contexts ([`xma`]) and the convolution for its DSP streams ([`dsp`]) are
/// installed with either renderer.
pub fn install() {
    xma::install();
    dsp::install();
    if !selected() {
        return;
    }
    glue::install();
    tracing::info!(
        "nativ64-victory: {SWITCH}={SWITCH_VALUE}: d3d12_xs ({} exports) and xg_xs ({}) from VIctory",
        d3d12::EXPORTS.len(),
        xg::EXPORTS.len()
    );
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
}

/// Frozen before the console device and its objects are created.
pub fn host_choice() -> Result<&'static str, &'static str> {
    static HOST: OnceLock<Result<&str, &str>> = OnceLock::new();
    *HOST.get_or_init(|| match std::env::var("NATIV64_VICTORY_HOST") {
        Err(std::env::VarError::NotPresent) => Ok("d3d12"),
        Ok(s) if s == "d3d12" => Ok("d3d12"),
        Ok(s) if s == "vulkan" => {
            if cfg!(feature = "direct-vulkan") {
                Ok("vulkan")
            } else {
                Err("binary was built without direct-vulkan")
            }
        }
        _ => Err("NATIV64_VICTORY_HOST must be d3d12 or vulkan"),
    })
}
#[cfg(feature = "direct-vulkan")]
mod direct;
#[cfg(feature = "vulkan-client")]
pub mod synthetic;

/// A selected direct owner supplies the full graphics module namespace.
#[cfg(feature = "direct-vulkan")]
pub fn owns_graphics_module(module: &str) -> bool {
    selected()
        && host_choice() == Ok("vulkan")
        && MODULES.contains(&normalize_module(module).as_str())
}
#[cfg(feature = "direct-vulkan")]
pub fn missing_graphics_import(module: &str, name: &str) {
    victory_gpu::vulkan::unknown_export(&normalize_module(module), name);
}
