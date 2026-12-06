// `victory_linux_d3d12` comes from crates/nativ64-victory/linux-native.toml.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(victory_linux_d3d12)");
    // `victory_nv`: the VIctory-NVIDIA base of the renderer, from linux-native-nv.toml.
    println!("cargo::rustc-check-cfg=cfg(victory_nv)");
    // `victory_keys`: the renderer tree's win32-linux has the key table the glue fills (the
    // opt tree, linux-native-opt.toml).
    println!("cargo::rustc-check-cfg=cfg(victory_keys)");
}
