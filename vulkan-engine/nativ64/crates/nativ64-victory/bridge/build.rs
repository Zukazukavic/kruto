// D3D12 is vkd3d-proton's libd3d12 (native-d3d12/lib links to it); its d3d12core is found
// through the rpath (or LD_LIBRARY_PATH).
fn main() {
    let here = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let lib = std::env::var("D3D12_LIB_DIR").unwrap_or_else(|_| {
        here.join("../../../../native-d3d12/lib")
            .display()
            .to_string()
    });
    let prefix = std::env::var("VKD3D_PROTON_LIB").unwrap_or_else(|_| {
        format!(
            "{}/.local/state/nativ64-launcher/vkd3d-native/prefix/lib",
            std::env::var("HOME").unwrap_or_default()
        )
    });
    println!("cargo:rustc-link-search=native={lib}");
    println!("cargo:rustc-link-lib=dylib=d3d12");
    println!("cargo:rustc-link-arg=-Wl,--disable-new-dtags,-rpath,{prefix}");
    println!("cargo:rerun-if-env-changed=D3D12_LIB_DIR");
    println!("cargo:rerun-if-env-changed=VKD3D_PROTON_LIB");
}
