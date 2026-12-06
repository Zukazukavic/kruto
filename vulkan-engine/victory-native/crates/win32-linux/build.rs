//! Links native vkd3d-proton's d3d12 library, which provides the `D3D12*`
//! entry points, in the build that has the host path on Linux (`--cfg
//! victory_linux_d3d12`, see the checkout's `linux-native.toml`);
//! `VKD3D_PROTON_LIB` names the folder holding it.

fn main() {
    println!("cargo::rerun-if-env-changed=VKD3D_PROTON_LIB");
    println!("cargo::rustc-check-cfg=cfg(victory_linux_d3d12)");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") || std::env::var_os("CARGO_CFG_VICTORY_LINUX_D3D12").is_none() {
        return;
    }
    if let Some(dir) = std::env::var_os("VKD3D_PROTON_LIB") {
        println!("cargo::rustc-link-search=native={}", dir.to_string_lossy());
    }
    println!("cargo::rustc-link-lib=dylib=vkd3d-proton-d3d12");
}
