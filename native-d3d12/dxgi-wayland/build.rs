// The examples call D3D12CreateDevice: vkd3d-proton's libd3d12.so (native-d3d12/lib, or
// D3D12_LIB_DIR). The library itself links no D3D12.
fn main() {
    let here = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let d3d12 = std::env::var("D3D12_LIB_DIR").unwrap_or_else(|_| here.join("../lib").display().to_string());
    println!("cargo:rustc-link-arg-examples=-L{d3d12}");
    println!("cargo:rustc-link-arg-examples=-ld3d12");
    println!("cargo:rerun-if-env-changed=D3D12_LIB_DIR");
}
