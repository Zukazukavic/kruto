//! The ray-tracing structure builder's imports through the loader's import hook
//! (`nativ64_larp::imports`, seam spec 3.5), modelled on nativ64-victory's `tests/bvh_imports.rs`:
//! which imports get forwarders; unarmed, each forwarder calls the builder's own method with
//! every argument intact and returns its answer; the provider's arming takes all four imports
//! and the structure-memory detours, and refuses otherwise; armed, the calls go to
//! `larp_gpu::bvh`. The upscaler's imports are not bound with `LARP_UPSCALER=off`.
//!
//! Armed, larp-gpu sets up host ray tracing at the first call, which makes a D3D12 device (run
//! it under the GPU lock; vkd3d-proton's cache is off). With host ray tracing the prebuild is
//! answered by the host; without, by the builder's own (the original the arming gave it). Either
//! way build, rehydrate and copy go to larp-gpu alone (the calls here name no structure, so it
//! makes none) and the rehydrate answers S_OK.
//!
//! Then, `#[ignore]`d, that the title's executable imports the four methods from its builder
//! library under names that start as `BUILDER` says, and that the library exports them.
//!
//! The switches are process-wide and read once, so this file holds one test that sets them.

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;

use nativ64::import_hook::Import;
use nativ64_larp::imports::{self, BUILDER, BUILDER_DLL, UPSCALER};
use nativ64_loader::Pe;

type Prebuild = extern "win64" fn(usize, *const u8, *const u8, *mut u8);
type Build = extern "win64" fn(usize, usize, u32, *const u8);
type Rehydrate = extern "win64" fn(usize, usize, u32, *const u8, *const u64) -> i32;
type Copy = extern "win64" fn(usize, usize, u64, u64, u32);

/// Calls of the fake builder's methods, by `BUILDER`'s order.
static CALLS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
/// The arguments of the fake's last call, as words.
static ARGS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// What the fake's rehydrate answers.
const REHYDRATED: i32 = 0x1234;

fn called(i: usize, args: &[u64]) {
    CALLS[i].fetch_add(1, SeqCst);
    *ARGS.lock().unwrap() = args.to_vec();
}

extern "win64" fn fake_prebuild(this: usize, inputs: *const u8, stream: *const u8, info: *mut u8) {
    called(0, &[this as u64, inputs as u64, stream as u64, info as u64]);
}
extern "win64" fn fake_build(this: usize, list: usize, count: u32, descs: *const u8) {
    called(1, &[this as u64, list as u64, count.into(), descs as u64]);
}
extern "win64" fn fake_rehydrate(this: usize, list: usize, count: u32, descs: *const u8, cpu: *const u64) -> i32 {
    called(2, &[this as u64, list as u64, count.into(), descs as u64, cpu as u64]);
    REHYDRATED
}
extern "win64" fn fake_copy(this: usize, list: usize, dest: u64, source: u64, mode: u32) {
    called(3, &[this as u64, list as u64, dest, source, mode.into()]);
}

fn import(importer: &'static str, module: &'static str, name: &'static str, address: u64, from_package: bool) -> Import<'static> {
    Import { importer, module, name, address, from_package }
}

/// The name the title imports method `i` by: `BUILDER[i]` and the rest of its decoration.
fn decorated(i: usize) -> &'static str {
    [
        "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@PEAX1@Z",
        "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList@@IPEBUX@@@Z",
        "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList@@IPEBUX@@PEB_K@Z",
        "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList@@_K1W4X@@@Z",
    ][i]
}

/// Calls of the fakes so far.
fn calls() -> [usize; 4] {
    CALLS.each_ref().map(|c| c.load(SeqCst))
}

/// Calls each forwarder once with distinct arguments; the rehydrate's answer.
fn call_all(forwarders: [u64; 4], info: &mut [u64; 3]) -> i32 {
    let inputs = [0u8; 64];
    let descs = [0u8; 160];
    let cpu = [0u64; 2];
    // SAFETY: the forwarders' signatures.
    let (prebuild, build, rehydrate, copy): (Prebuild, Build, Rehydrate, Copy) = unsafe {
        (
            std::mem::transmute(forwarders[0] as usize),
            std::mem::transmute(forwarders[1] as usize),
            std::mem::transmute(forwarders[2] as usize),
            std::mem::transmute(forwarders[3] as usize),
        )
    };
    prebuild(0x1111, inputs.as_ptr(), std::ptr::null(), info.as_mut_ptr().cast());
    build(0x2222, 0, 0, descs.as_ptr());
    let answer = rehydrate(0x3333, 0, 0, descs.as_ptr(), cpu.as_ptr());
    copy(0x4444, 0, 0x5_0000_0000, 0x6_0000_0000, 1);
    answer
}

#[test]
fn builder_imports_forward_until_armed_with_all_four_and_the_detours() {
    // Before anything reads them (one test in this binary, no other thread yet).
    #[allow(unused_unsafe)]
    // SAFETY (2024 edition): no other thread reads the environment yet.
    unsafe {
        std::env::set_var("LARP_UPSCALER", "off");
        std::env::set_var("VKD3D_SHADER_CACHE_PATH", "0");
    }
    let fakes = [fake_prebuild as Prebuild as u64, fake_build as Build as u64, fake_rehydrate as Rehydrate as u64, fake_copy as Copy as u64];
    let hook = nativ64::import_hook::Hook::new(|i| imports::bound(i, true));
    assert_eq!(BUILDER_DLL, nativ64::normalize_module("XboxBvhBuilder.dll"));

    // Left as resolved: not selected, not the package's, a package DLL's import, another
    // library, another method, the upscaler while it is off.
    let name = decorated(1);
    assert_eq!(imports::bound(&import("", "XboxBvhBuilder.dll", name, fakes[1], true), false), None);
    assert_eq!(hook.bind(&import("", "XboxBvhBuilder.dll", name, fakes[1], false)), fakes[1]);
    assert_eq!(hook.bind(&import("other.dll", "XboxBvhBuilder.dll", name, fakes[1], true)), fakes[1]);
    assert_eq!(hook.bind(&import("", "other.dll", name, fakes[1], true)), fakes[1]);
    assert_eq!(hook.bind(&import("", "XboxBvhBuilder.dll", "??1XboxBvhBuilder@@QEAA@XZ", 0x1234, true)), 0x1234);
    assert_eq!(hook.bind(&import("", "amd_fidelityfx_loader_xbox.dll", UPSCALER[2], 0x5678, true)), 0x5678);
    assert!(!imports::builder_armed());

    // Three of the four bound: forwarders, each its own.
    let mut forwarders = [0u64; 4];
    for i in 0..3 {
        forwarders[i] = hook.bind(&import("", ["XboxBvhBuilder.dll", "xboxbvhbuilder.DLL", "XBOXBVHBUILDER"][i], decorated(i), fakes[i], true));
        assert!(forwarders[i] != fakes[i] && forwarders[i] != 0, "{}", BUILDER[i]);
    }
    let missing = imports::arm_builder(true).unwrap_err();
    assert!(missing.contains(BUILDER[3]), "{missing}");
    forwarders[3] = hook.bind(&import("", "XboxBvhBuilder.dll", decorated(3), fakes[3], true));
    assert_eq!(forwarders.map(|f| f as usize), imports::builder_forwarders());
    let undetoured = imports::arm_builder(false).unwrap_err();
    assert!(undetoured.contains("not detoured"), "{undetoured}");
    assert!(!imports::builder_armed());

    // Unarmed: the builder's own, every argument intact, its answer returned.
    let mut info = [0u64; 3];
    assert!(ARGS.lock().unwrap().is_empty());
    // SAFETY: the forwarder's signature.
    let f: Prebuild = unsafe { std::mem::transmute(forwarders[0] as usize) };
    f(0xAAAA, 0x7000 as *const u8, 0x8000 as *const u8, 0x9000 as *mut u8);
    assert_eq!(*ARGS.lock().unwrap(), [0xAAAA, 0x7000, 0x8000, 0x9000]);
    // SAFETY: as above.
    let f: Build = unsafe { std::mem::transmute(forwarders[1] as usize) };
    f(0xBBBB, 0xC0FFEE, 0xFFFF_FFF7, 0xD000 as *const u8);
    assert_eq!(*ARGS.lock().unwrap(), [0xBBBB, 0xC0FFEE, 0xFFFF_FFF7, 0xD000]);
    // SAFETY: as above.
    let f: Rehydrate = unsafe { std::mem::transmute(forwarders[2] as usize) };
    assert_eq!(f(1, 2, 3, 4 as *const u8, 5 as *const u64), REHYDRATED);
    assert_eq!(*ARGS.lock().unwrap(), [1, 2, 3, 4, 5]);
    // SAFETY: as above.
    let f: Copy = unsafe { std::mem::transmute(forwarders[3] as usize) };
    f(6, 7, 0x8_0000_0008, 0x9_0000_0009, 0xFFFF_FFFF);
    assert_eq!(*ARGS.lock().unwrap(), [6, 7, 0x8_0000_0008, 0x9_0000_0009, 0xFFFF_FFFF]);
    assert_eq!(calls(), [1, 1, 1, 1]);

    // Armed: larp-gpu answers. Build, rehydrate and copy never reach the builder's own, and the
    // rehydrate answers S_OK; the prebuild reaches it only without host ray tracing, with the
    // title's arguments.
    imports::arm_builder(true).unwrap();
    assert!(imports::builder_armed());
    let answer = call_all(forwarders, &mut info);
    assert_eq!(answer, 0, "the rehydrate was not larp-gpu's");
    let [prebuilds, builds, rehydrates, copies] = calls();
    assert_eq!([builds, rehydrates, copies], [1, 1, 1], "an armed forwarder called the builder's own");
    if prebuilds == 2 {
        eprintln!("no host ray tracing: the prebuild went to the builder's own");
        let args = ARGS.lock().unwrap().clone();
        assert_eq!((args[0], args[2]), (0x1111, 0), "the prebuild reached the builder's own with other arguments");
    } else {
        assert_eq!(prebuilds, 1);
        eprintln!("host ray tracing: the prebuild was answered by the host: {info:#x?}");
    }
}

fn rva_bytes<'a>(pe: &Pe<'a>, rva: u32, len: usize) -> Option<&'a [u8]> {
    let s = pe.sections.iter().find(|s| rva >= s.virtual_address && rva + len as u32 <= s.virtual_address + s.raw_size)?;
    let o = (s.raw_offset + rva - s.virtual_address) as usize;
    pe.data.get(o..o + len)
}

fn dword(pe: &Pe, rva: u32) -> u32 {
    u32::from_le_bytes(rva_bytes(pe, rva, 4).unwrap().try_into().unwrap())
}

fn cstr(pe: &Pe, rva: u32) -> String {
    let s = pe.sections.iter().find(|s| rva >= s.virtual_address && rva < s.virtual_address + s.raw_size).unwrap();
    let o = (s.raw_offset + rva - s.virtual_address) as usize;
    let tail = &pe.data[o..];
    String::from_utf8_lossy(&tail[..tail.iter().position(|&b| b == 0).unwrap()]).into_owned()
}

/// The names `pe` imports from `module` (case ignored).
fn imported_from(pe: &Pe, module: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut desc = pe.dirs[1].rva;
    loop {
        let (oft, name, ft) = (dword(pe, desc), dword(pe, desc + 12), dword(pe, desc + 16));
        if oft == 0 && name == 0 {
            return names;
        }
        if cstr(pe, name).eq_ignore_ascii_case(module) {
            let table = if oft != 0 { oft } else { ft };
            for k in 0.. {
                let thunk = u64::from_le_bytes(rva_bytes(pe, table + 8 * k, 8).unwrap().try_into().unwrap());
                if thunk == 0 {
                    break;
                }
                if thunk >> 63 == 0 {
                    names.push(cstr(pe, thunk as u32 + 2));
                }
            }
        }
        desc += 20;
    }
}

/// The names `pe` exports.
fn exported(pe: &Pe) -> Vec<String> {
    let dir = pe.dirs[0].rva;
    let (count, names) = (dword(pe, dir + 24), dword(pe, dir + 32));
    (0..count).map(|k| cstr(pe, dword(pe, names + 4 * k))).collect()
}

/// The four methods against the title's executable and its builder library (1.0.2.1): only
/// names are compared, nothing of the files is kept. Passes without them.
#[test]
#[ignore = "reads the title's executable and builder library: cargo test -- --ignored"]
fn the_title_imports_the_four_methods_from_its_builder_library() {
    let dir = std::env::var_os("NATIV64_TITLE_DIR").unwrap_or_else(|| "/path/to/game".into());
    let dir = std::path::Path::new(&dir);
    let (Ok(exe), Ok(dll)) = (std::fs::read(dir.join("title.exe")), std::fs::read(dir.join("XboxBvhBuilder.dll"))) else {
        eprintln!("no title files: nothing compared");
        return;
    };
    let (exe, dll) = (Pe::parse(&exe).unwrap(), Pe::parse(&dll).unwrap());
    let (imported, exported) = (imported_from(&exe, "XboxBvhBuilder.dll"), exported(&dll));
    for prefix in BUILDER {
        let names: Vec<&String> = imported.iter().filter(|n| n.starts_with(prefix)).collect();
        assert_eq!(names.len(), 1, "imported as {prefix}...: {names:?}");
        assert!(exported.contains(names[0]), "not exported: {}", names[0]);
        eprintln!("{}", names[0]);
    }
}
