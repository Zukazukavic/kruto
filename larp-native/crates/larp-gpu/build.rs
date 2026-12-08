//! Compiles D3D12 Memory Allocator and the layer's two C functions over it (`d3d12ma/`), for
//! `src/texheap.rs`. Only a Windows target has D3D12, and Linux against native vkd3d-proton
//! (`--cfg larp_linux_d3d12`, the checkout's `linux-native.toml`), where it is compiled
//! against vkd3d-proton's installed headers with `d3d12ma/linux/prelude.h` force-included
//! (larp-port-2026-12-06/STAGE0.md, section 3): `VKD3D_PROTON_INCLUDE` names the folder
//! holding `vkd3d_d3d12.h`, else `VKD3D_PROTON_LIB`'s `../include/vkd3d-proton`.

#[path = "fsr-vk/build.rs"]
mod fsr;

fn main() {
    println!("cargo:rerun-if-changed=d3d12ma");
    println!("cargo::rustc-check-cfg=cfg(larp_vk_ngx)");
    println!("cargo::rustc-check-cfg=cfg(larp_vk_fsr)");
    // Linux against native vkd3d-proton (the checkout's `linux-native.toml`).
    println!("cargo::rustc-check-cfg=cfg(larp_linux_d3d12)");
    println!("cargo::rerun-if-env-changed=VKD3D_PROTON_INCLUDE");
    println!("cargo::rerun-if-env-changed=VKD3D_PROTON_LIB");
    let os = std::env::var("CARGO_CFG_TARGET_OS");
    if os.as_deref() == Ok("windows") {
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .include("d3d12ma")
            .file("d3d12ma/D3D12MemAlloc.cpp")
            .file("d3d12ma/shim.cpp")
            .warnings(false)
            .compile("larp_d3d12ma");
        return;
    }
    if os.as_deref() != Ok("linux") || std::env::var_os("CARGO_CFG_LARP_LINUX_D3D12").is_none() {
        return;
    }
    let include = match std::env::var_os("VKD3D_PROTON_INCLUDE") {
        Some(dir) => std::path::PathBuf::from(dir),
        None => {
            let lib = std::env::var_os("VKD3D_PROTON_LIB")
                .expect("VKD3D_PROTON_LIB or VKD3D_PROTON_INCLUDE: vkd3d-proton's headers for D3D12 Memory Allocator");
            std::path::PathBuf::from(lib).join("../include/vkd3d-proton")
        }
    };
    assert!(
        include.join("vkd3d_d3d12.h").is_file(),
        "no vkd3d_d3d12.h in {}: VKD3D_PROTON_INCLUDE names the folder of vkd3d-proton's headers",
        include.display()
    );
    let here = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let mut build = cc::Build::new();
    build
        .cpp(true)
        // vkd3d's `__uuidof` is GNU `typeof`.
        .std("gnu++17")
        // `<combaseapi.h>` (empty) before the system's.
        .include("d3d12ma/linux")
        .include("d3d12ma")
        .include(&include)
        .flag("-include")
        .flag(here.join("d3d12ma/linux/prelude.h").to_str().expect("a UTF-8 path"))
        .file("d3d12ma/D3D12MemAlloc.cpp")
        .file("d3d12ma/shim.cpp")
        .file("d3d12ma/linux/guids.cpp")
        .warnings(false);
    // g++ only: one `-Wchanges-meaning` error in D3D12MemAlloc.h (a member named as its type).
    if build.get_compiler().is_like_gnu() && !build.get_compiler().is_like_clang() {
        build.flag("-fpermissive");
    }
    build.compile("larp_d3d12ma");
    build_ngx();
    fsr::build();
}

// Use the local SDK without embedding an SDK checkout (or any models) in larp.
fn build_ngx() {
    use std::{env, path::PathBuf};
    println!("cargo:rerun-if-changed=ngx");
    println!("cargo:rerun-if-env-changed=LARP_DLSS_SDK");
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("x86_64") {
        return;
    }
    let sdk = env::var_os("LARP_DLSS_SDK")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join("third_party/DLSS")));
    let Some(sdk) = sdk else { return };
    let headers = sdk.join("include");
    let libs = sdk.join("lib/Linux_x86_64");
    if !headers.join("nvsdk_ngx_vk.h").is_file() || !libs.join("libnvsdk_ngx.a").is_file() {
        println!("cargo:warning=no local DLSS SDK; native Vulkan DLSS unavailable (LARP_DLSS_SDK)");
        return;
    }
    println!("cargo:rerun-if-changed={}", headers.display());
    println!("cargo:rerun-if-changed={}", libs.join("libnvsdk_ngx.a").display());
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .include(headers)
        .flag_if_supported("-Wno-missing-field-initializers")
        .file("ngx/sr.cpp")
        .compile("larp_vk_sr");
    println!("cargo:rustc-link-search=native={}", libs.display());
    println!("cargo:rustc-link-lib=static=nvsdk_ngx");
    println!("cargo:rustc-link-lib=dl");
    println!("cargo:rustc-cfg=larp_vk_ngx");
}
