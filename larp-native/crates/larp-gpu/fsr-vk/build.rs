use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

pub fn build() {
    println!("cargo:rerun-if-changed=fsr-vk");
    for key in ["LARP_FSR_SDK", "DXC", "LARP_DXCOMPILER"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let Some(sdk) = env::var_os("LARP_FSR_SDK").map(PathBuf::from) else {
        println!("cargo:warning=LARP_FSR_SDK not set; native Vulkan FSR unavailable");
        return;
    };
    let dxc = env::var_os("DXC")
        .map(PathBuf::from)
        .or_else(|| {
            Some(
                PathBuf::from(env::var_os("LARP_DXCOMPILER")?)
                    .parent()?
                    .join("../bin/dxc"),
            )
        })
        .unwrap_or_else(|| "dxc".into());
    let core = "upscalers/fsr3/internal/ffx_fsr3upscaler.cpp";
    if !sdk.join(core).is_file()
        || !Command::new(&dxc)
            .arg("--version")
            .output()
            .is_ok_and(|v| v.status.success())
    {
        println!(
            "cargo:warning=no FidelityFX SDK 2.4.0 or Linux DXC; native Vulkan FSR unavailable (LARP_FSR_SDK, DXC)"
        );
        return;
    }
    let sdk = sdk.canonicalize().unwrap();
    for dir in ["api", "upscalers/fsr3", "upscalers/include", "backend/vk"] {
        println!("cargo:rerun-if-changed={}", sdk.join(dir).display());
    }
    if dxc.is_file() {
        println!("cargo:rerun-if-changed={}", dxc.display());
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let pack = Path::new("src/vk_interop/rgb9e5");
    println!("cargo:rerun-if-changed={}", pack.display());
    assert!(
        Command::new(&dxc)
            .args([
                "-spirv",
                "-fspv-target-env=vulkan1.1",
                "-T",
                "cs_6_0",
                "-E",
                "main",
                "-Fo"
            ])
            .arg(out.join("rgb9e5.spv"))
            .arg(pack.join("pack.hlsl"))
            .status()
            .unwrap()
            .success(),
        "compiling RGB9E5 pack"
    );
    cc::Build::new()
        .cpp(true)
        .std("c++20")
        .file(pack.join("reference.cpp"))
        .compile("rgb9e5_reference");
    let headers = out.join("sr-permutations");
    let jobs = env::var("NUM_JOBS").unwrap_or_else(|_| "1".into());
    let status = Command::new("python3")
        .args(["-I", "fsr-vk/shaders.py"])
        .arg(&sdk)
        .arg(&headers)
        .arg(dxc)
        .arg("--jobs")
        .arg(jobs)
        .status()
        .unwrap();
    assert!(status.success(), "compiling SR shader permutations");
    let vk = "backend/vk/ffx_vk.cpp";
    for src in [vk, core] {
        fs::create_dir_all(out.join(src).parent().unwrap()).unwrap();
        fs::copy(sdk.join(src), out.join(src)).unwrap();
    }
    assert!(
        Command::new("patch")
            .args(["--batch", "--fuzz=0", "-p0", "-d"])
            .arg(&out)
            .arg("-i")
            .arg(Path::new("fsr-vk/sdk.patch").canonicalize().unwrap())
            .status()
            .unwrap()
            .success()
    );
    let mut cc = cc::Build::new();
    cc.cpp(true)
        .std("c++20")
        .include(&sdk)
        .include("fsr-vk")
        .include(headers)
        .include(sdk.join("backend/vk"))
        .include(sdk.join("upscalers/fsr3/internal"))
        .flag("-include")
        .flag("fsr-vk/host.h")
        .flag("-Wno-narrowing")
        .warnings(false)
        .file(out.join(vk))
        .file(out.join(core))
        .file("fsr-vk/sr.cpp");
    for path in [
        "api/internal/ffx_object_management.cpp",
        "api/internal/ffx_assert.cpp",
        "api/internal/ffx_message.cpp",
        "upscalers/fsr3/internal/ffx_fsr3upscaler_shaderblobs.cpp",
    ] {
        cc.file(sdk.join(path));
    }
    cc.compile("larp_vk_fsr");
    println!("cargo:rustc-link-lib=vulkan");
    println!("cargo:rustc-link-lib=z");
    println!("cargo:rustc-cfg=larp_vk_fsr");
}
