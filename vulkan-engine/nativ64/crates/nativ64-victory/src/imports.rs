//! Imports of the title's own libraries bound to the renderer's wrappers, through the loader's
//! import hook (`nativ64::import_hook`). Each wrapper is behind its switch, off by default.
//!
//! - `VICTORY_BVH_SIZE_ANSWER=1` (with `VICTORY_BVH_BUILDER=1`): the main image's imports of
//!   two methods of the title's `XboxBvhBuilder.dll` (prebuild info and the batched build) go
//!   to `victory_gpu::dxr`, which calls the builder's own methods and answers compacted sizes
//!   at the call (upstream VIctory-NVIDIA PR #718).
//!
//! Only with this renderer selected (`NATIV64_D3D12=victory`), and only for exports of a DLL
//! the package ships. No byte of the title's code changes: the address bound in its import
//! table is the wrapper's, and the wrapper holds the DLL's.

use nativ64::import_hook::{Hook, Import};

/// The hook `nativ64-run` gives the loader.
pub fn hook() -> Hook {
    Hook::new(|import| bound(import, crate::selected()))
}

/// The wrapper's address for `import`, if one of the switches asks for it.
pub fn bound(import: &Import, selected: bool) -> Option<u64> {
    if !selected || !import.from_package || !is_builder(import.module) {
        return None;
    }
    let wrapper = victory_gpu::dxr::hook(import.name, import.address as usize)?;
    // The wrappers feed the reference host's ray tracing sidecar and size answers
    // (`victory_gpu::dxr`): bound only when that host is the one chosen, as the glue's
    // reference-only hooks are (`glue.rs`). With the direct Vulkan host (or a choice that is
    // not valid) the title keeps its own builder, and the switch that asked for the wrapper
    // is counted and logged as refused.
    #[cfg(feature = "direct-vulkan")]
    if crate::host_choice() != Ok("d3d12") {
        let _ = victory_gpu::vulkan::unsupported_export("ray-tracing-builder-import");
        return None;
    }
    Some(wrapper as u64)
}

/// Whether `module` names the title's acceleration-structure builder library.
pub fn is_builder(module: &str) -> bool {
    nativ64::normalize_module(module) == nativ64::normalize_module(victory_gpu::dxr::BUILDER_DLL)
}
