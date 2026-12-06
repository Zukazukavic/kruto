//! Fingerprints the shader translator, so that cached translations
//! (`src/shader_cache.rs`) last until the translator itself changes and not
//! only until the next build of anything.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// The workspace packages of the direct Vulkan host (feature `direct-vulkan`).
/// They do not translate shaders for the D3D12 host.
const DIRECT_HOST: [&str; 2] = ["victory-vulkan", "victory-vulkan-client"];

/// The lock file as it would be without the direct Vulkan host: the packages
/// that only [`DIRECT_HOST`] brings in are left out, and so are their names
/// in the dependency lists of the others. A lock file without them comes out
/// unchanged, so a tree that has the direct host keeps the translator
/// fingerprint of the same tree without it.
fn lock_without_direct_host(text: &str) -> String {
    const SEP: &str = "\n[[package]]\n";
    let mut chunks = text.split(SEP);
    let head = chunks.next().unwrap_or_default();
    let blocks: Vec<&str> = chunks.collect();
    let name = |block: &str| -> String {
        block
            .lines()
            .find_map(|l| l.strip_prefix("name = \"").and_then(|n| n.strip_suffix('"')))
            .unwrap_or_default()
            .to_owned()
    };
    // `  "name",` or `  "name version (source)",` in a dependency list.
    let dependency = |line: &str| -> String {
        line.trim().trim_end_matches(',').trim_matches('"').split(' ').next().unwrap_or_default().to_owned()
    };
    let deps = |block: &str| -> Vec<String> {
        let mut out = Vec::new();
        let mut inside = false;
        for l in block.lines() {
            if l == "dependencies = [" {
                inside = true;
            } else if inside && l == "]" {
                inside = false;
            } else if inside {
                out.push(dependency(l));
            }
        }
        out
    };
    let mut graph: std::collections::HashMap<String, Vec<String>> = Default::default();
    let mut stack = Vec::new();
    for block in &blocks {
        let n = name(block);
        graph.entry(n.clone()).or_default().extend(deps(block));
        // Workspace members have no `source`.
        if !block.contains("source = ") && !DIRECT_HOST.contains(&n.as_str()) {
            stack.push(n);
        }
    }
    let mut kept = std::collections::HashSet::new();
    while let Some(n) = stack.pop() {
        if DIRECT_HOST.contains(&n.as_str()) || !kept.insert(n.clone()) {
            continue;
        }
        stack.extend(graph.get(&n).into_iter().flatten().cloned());
    }
    let mut out = vec![head.to_owned()];
    for block in blocks {
        if !kept.contains(&name(block)) {
            continue;
        }
        let mut lines = Vec::new();
        let mut list: Option<Vec<&str>> = None;
        for l in block.split('\n') {
            match &mut list {
                None if l == "dependencies = [" => list = Some(Vec::new()),
                None => lines.push(l),
                Some(items) if l == "]" => {
                    if !items.is_empty() {
                        lines.push("dependencies = [");
                        lines.append(items);
                        lines.push("]");
                    }
                    list = None;
                }
                Some(items) => {
                    if kept.contains(&dependency(l)) {
                        items.push(l);
                    }
                }
            }
        }
        out.push(lines.join("\n"));
    }
    out.join(SEP)
}

fn main() {
    // `host_d3d12`: the host Direct3D 12 code is built (Windows, or Linux
    // against native vkd3d-proton with `--cfg victory_linux_d3d12`, set by
    // the checkout's `linux-native.toml`).
    println!("cargo::rustc-check-cfg=cfg(host_d3d12)");
    println!("cargo::rustc-check-cfg=cfg(victory_linux_d3d12)");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() || std::env::var_os("CARGO_CFG_VICTORY_LINUX_D3D12").is_some() {
        println!("cargo::rustc-cfg=host_d3d12");
    }
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = here.join("..");
    let root = crates.join("..");
    // The translator, what it is built from, and the form entries are kept in.
    let mut all = vec![
        crates.join("victory-shader/Cargo.toml"),
        here.join("src/shader_cache.rs"),
        root.join("Cargo.lock"),
        root.join("rust-toolchain.toml"),
    ];
    let source = crates.join("victory-shader/src");
    println!("cargo:rerun-if-changed={}", source.display());
    files(&source, &mut all);
    all.sort();
    let mut hash = blake3::Hasher::new();
    for path in &all {
        println!("cargo:rerun-if-changed={}", path.display());
        // Names and line endings as they are in every checkout.
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut bytes: Vec<u8> = std::fs::read(path).unwrap_or_default().into_iter().filter(|&b| b != 13).collect();
        if *path == root.join("Cargo.lock") {
            bytes = lock_without_direct_host(&String::from_utf8_lossy(&bytes)).into_bytes();
        }
        hash.update(name.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=VICTORY_TRANSLATOR={}", hash.finalize().to_hex());
}
