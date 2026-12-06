//! With the direct Vulkan host chosen (`NATIV64_VICTORY_HOST=vulkan`), the loader's import hook
//! binds none of the renderer's builder wrappers, even with their switches on: the title keeps
//! its own `XboxBvhBuilder.dll` methods, and the switch is counted as
//! `ray-tracing-builder-import`. The host choice and the switches are process-wide and read
//! once, so this file holds one test that sets them.
#![cfg(feature = "direct-vulkan")]

use nativ64::import_hook::Import;
use nativ64_victory::imports;
use victory_gpu::dxr::{NATIVE_WRAPPED, WRAPPED};

fn import(name: &'static str, address: u64) -> Import<'static> {
    Import {
        importer: "",
        module: "XboxBvhBuilder.dll",
        name,
        address,
        from_package: true,
    }
}

#[test]
fn the_vulkan_host_keeps_the_builders_own_methods() {
    // Before anything reads them, in the one test of this process.
    std::env::set_var("NATIV64_VICTORY_HOST", "vulkan");
    std::env::set_var("VICTORY_BVH_SIZE_ANSWER", "1");
    std::env::set_var("VICTORY_BVH_BUILDER", "1");
    std::env::set_var("VICTORY_NATIVE_RT", "1");
    std::env::set_var("NATIV64_D3D12", "victory");
    assert_eq!(nativ64_victory::host_choice(), Ok("vulkan"));
    let counted = || {
        victory_gpu::vulkan::unsupported_counts()
            .get("ray-tracing-builder-import")
            .copied()
            .unwrap_or_default()
    };
    let before = counted();
    let hook = imports::hook();
    for (i, name) in WRAPPED.iter().chain(NATIVE_WRAPPED.iter()).enumerate() {
        let own = 0x1000 + 0x10 * i as u64;
        assert_eq!(hook.bind(&import(name, own)), own, "{name} is the builder's own");
        assert_eq!(imports::bound(&import(name, own), true), None);
    }
    assert!(counted() > before, "the switch that asked is counted");
}
