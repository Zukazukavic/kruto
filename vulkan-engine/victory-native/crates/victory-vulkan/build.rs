use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=src/bridge.c");
    if env::var_os("CARGO_FEATURE_DXIL").is_none() {
        return;
    }
    let shader = "src/present/planes.comp";
    println!("cargo:rerun-if-changed={shader}");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("planes.spv");
    let compiled = std::process::Command::new("glslc")
        .args(["--target-env=vulkan1.1", shader, "-o"])
        .arg(&out)
        .status()
        .expect("glslc is required for the display-plane shader");
    assert!(
        compiled.success(),
        "display-plane shader compilation failed"
    );
    let validated = std::process::Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3"])
        .arg(&out)
        .status()
        .expect("spirv-val is required for the display-plane shader");
    assert!(
        validated.success(),
        "invalid SPIR-V for the display-plane shader"
    );
    for key in ["VICTORY_DXIL_SPIRV_SOURCE", "VICTORY_DXIL_SPIRV_BUILD"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let source = PathBuf::from(
        env::var_os("VICTORY_DXIL_SPIRV_SOURCE")
            .expect("set VICTORY_DXIL_SPIRV_SOURCE to the dxil-spirv source directory"),
    );
    let build = env::var("VICTORY_DXIL_SPIRV_BUILD")
        .expect("set VICTORY_DXIL_SPIRV_BUILD to the absolute CMake build directory");
    println!(
        "cargo:rerun-if-changed={}",
        source.join("dxil_spirv_c.h").display()
    );
    cc::Build::new()
        .file("src/bridge.c")
        .include(source)
        .compile("victory_shader_bridge");
    println!("cargo:rustc-link-search=native={build}");
    println!("cargo:rustc-link-lib=dxil-spirv-c-shared");
}
