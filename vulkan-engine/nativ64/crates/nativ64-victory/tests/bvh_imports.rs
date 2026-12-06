//! `VICTORY_BVH_SIZE_ANSWER=1` through the loader's import hook (`nativ64_victory::imports`):
//! which imports get the renderer's wrappers, and a build through them with a fake builder,
//! the title's read of the compacted size before the builder's store, and that store. Then,
//! `#[ignore]`d, that the title's executable imports both methods by name from its builder
//! library and that the library exports them.
//!
//! The switches are process-wide and read once, so this file holds one test that sets them.

use nativ64::import_hook::Import;
use nativ64_loader::Pe;
use nativ64_victory::imports;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use victory_gpu::dxr::{self, BUILDER_DLL, WRAPPED};

type Prebuild = extern "win64" fn(*mut c_void, *const c_void, *const c_void, *mut u64);
type Batched = extern "win64" fn(*mut c_void, *mut c_void, u32, *const c_void);

/// The fake builder's largest size for `instances` of a top level, and the compacted size its
/// card program stores later (never more, as D3D12 promises).
fn largest(instances: u32) -> u64 {
    0x400 + 0x80 * u64::from(instances)
}
fn compacted(instances: u32) -> u64 {
    0x100 + 0x40 * u64::from(instances)
}

extern "win64" fn fake_prebuild(_: *mut c_void, inputs: *const c_void, _: *const c_void, info: *mut u64) {
    // SAFETY: the test's inputs and three qwords.
    unsafe {
        let n = inputs.cast::<u32>().add(2).read_unaligned();
        info.write(largest(n));
        info.add(1).write(0x1000);
        info.add(2).write(0x200);
    }
}

/// The compacted size the card program of the last build will store.
static STORE: AtomicU64 = AtomicU64::new(0);

extern "win64" fn fake_batched(_: *mut c_void, _: *mut c_void, n: u32, descs: *const c_void) {
    assert_eq!(n, 1);
    // SAFETY: the test's element.
    let instances = unsafe { descs.cast::<u8>().add(16).cast::<u32>().read_unaligned() };
    STORE.store(compacted(instances), Ordering::Relaxed);
}

fn import(module: &'static str, name: &'static str, address: u64, from_package: bool) -> Import<'static> {
    Import {
        importer: "",
        module,
        name,
        address,
        from_package,
    }
}

#[test]
fn the_builders_two_methods_are_wrapped_and_answer_a_size_the_structure_fits_in() {
    // Before anything reads them.
    std::env::set_var("VICTORY_BVH_SIZE_ANSWER", "1");
    std::env::set_var("VICTORY_BVH_BUILDER", "1");
    std::env::set_var("NATIV64_D3D12", "victory");
    assert!(dxr::answers());
    let hook = imports::hook();
    let (batched_at, prebuild_at) = (fake_batched as *const () as u64, fake_prebuild as *const () as u64);
    // Not the builder library, not a package DLL's export, another of its methods: as resolved.
    assert_eq!(hook.bind(&import("XboxBvhBuilder.dll", WRAPPED[0], batched_at, false)), batched_at);
    assert_eq!(hook.bind(&import("other.dll", WRAPPED[0], batched_at, true)), batched_at);
    assert_eq!(hook.bind(&import("XboxBvhBuilder.dll", "??1XboxBvhBuilder@@QEAA@XZ", 0x1234, true)), 0x1234);
    assert_eq!(imports::bound(&import("XboxBvhBuilder.dll", WRAPPED[0], batched_at, true), false), None);
    assert!(imports::is_builder(BUILDER_DLL) && imports::is_builder("XBOXBVHBUILDER"));
    // The two methods: the wrappers, which hold the builder's own.
    let batched = hook.bind(&import("XboxBvhBuilder.dll", WRAPPED[0], batched_at, true));
    let prebuild = hook.bind(&import("xboxbvhbuilder.DLL", WRAPPED[1], prebuild_at, true));
    assert!(batched != batched_at && prebuild != prebuild_at && batched != prebuild);
    // SAFETY: the wrappers' signatures.
    let (batched, prebuild): (Batched, Prebuild) = unsafe { (std::mem::transmute(batched as usize), std::mem::transmute(prebuild as usize)) };

    // The title: a top level of 300 instances, its prebuild info asked first.
    let mut inputs = Vec::new();
    inputs.extend(0u32.to_le_bytes()); // top level
    inputs.extend(0x2u32.to_le_bytes()); // allow compaction
    inputs.extend(300u32.to_le_bytes());
    inputs.extend(0u32.to_le_bytes());
    inputs.extend(0x7_0000_0000u64.to_le_bytes()); // instances
    let mut info = [0u64; 3];
    prebuild(std::ptr::null_mut(), inputs.as_ptr().cast(), std::ptr::null(), info.as_mut_ptr());
    assert_eq!(info[0], largest(300));
    // Its compacted-size slot holds another structure's, smaller, size.
    let mut slot = Box::new(compacted(20));
    let at = std::ptr::from_mut(&mut *slot) as u64;
    let mut post = at.to_le_bytes().to_vec();
    post.extend(0u64.to_le_bytes()); // compacted size
    let mut element = 0xd_6000_0000u64.to_le_bytes().to_vec();
    element.extend(&inputs);
    element.extend(0u64.to_le_bytes()); // source
    element.extend(0x1_dc00_0000u64.to_le_bytes()); // scratch
    element.extend(1u64.to_le_bytes());
    element.extend((post.as_ptr() as u64).to_le_bytes());
    element.extend([0u8; 16]);
    assert_eq!(element.len(), 80);
    batched(std::ptr::null_mut(), std::ptr::null_mut(), 1, element.as_ptr().cast());
    // The builder's store has not landed; the title reads the slot now.
    // SAFETY: the slot, written through its address by the wrapper.
    let read = unsafe { std::ptr::read_volatile(at as *const u64) };
    let real = STORE.load(Ordering::Relaxed);
    assert_eq!(real, compacted(300));
    assert_eq!(read, largest(300));
    assert!(read >= real, "read {read:#x}, the structure needs {real:#x}");
    assert!(compacted(20) < real, "without the answer the title would have read too little");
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

/// The two methods against the title's executable and its builder library (1.0.2.1): only
/// names are compared, nothing of the files is kept. Passes without them.
#[test]
#[ignore = "reads the title's executable and builder library: cargo test -- --ignored"]
fn the_title_imports_both_methods_by_name_from_its_builder_library() {
    let dir = std::env::var_os("NATIV64_TITLE_DIR").unwrap_or_else(|| "/path/to/game".into());
    let dir = std::path::Path::new(&dir);
    let (Ok(exe), Ok(dll)) = (std::fs::read(dir.join("title.exe")), std::fs::read(dir.join(BUILDER_DLL))) else {
        eprintln!("no title files: nothing compared");
        return;
    };
    let (exe, dll) = (Pe::parse(&exe).unwrap(), Pe::parse(&dll).unwrap());
    let (imported, exported) = (imported_from(&exe, BUILDER_DLL), exported(&dll));
    for name in WRAPPED {
        assert!(imported.iter().any(|n| n == name), "not imported: {name}");
        assert!(exported.iter().any(|n| n == name), "not exported: {name}");
    }
}
