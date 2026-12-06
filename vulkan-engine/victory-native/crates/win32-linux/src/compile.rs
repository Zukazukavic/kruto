//! `D3DCompile` on Microsoft's DirectX Shader Compiler for Linux
//! (`libdxcompiler.so`, from `VICTORY_DXCOMPILER` or the library path).
//! There is no FXC on Linux: the host path's HLSL helpers (written for
//! `cs_5_1` and the like) are compiled to DXIL for shader model 6.0 of the
//! same stage, HLSL 2018, which vkd3d-proton takes as it takes DXBC. A
//! root signature in the source (`[RootSignature(...)]`) is kept in the
//! container, as FXC keeps it. Include handlers are not taken.
//!
//! Without the library `D3DCompile` fails with `E_NOTIMPL` (said once),
//! and the host path's own fallbacks apply where it has them.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::core::GUID;

use crate::{E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_OUTOFMEMORY, narrow};

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID { data1: d1, data2: d2, data3: d3, data4: d4 }
}
const CLSID_DXC_COMPILER: GUID = guid(0x73e2_2d93, 0xe6ce, 0x47f3, [0xb5, 0xbf, 0xf0, 0x66, 0x4f, 0x39, 0xc1, 0xb0]);
const IID_IDXC_COMPILER3: GUID = guid(0x228B_4687, 0x5A6A, 0x4730, [0x90, 0x0C, 0x97, 0x02, 0xB2, 0x20, 0x3F, 0x54]);
const IID_IDXC_RESULT: GUID = guid(0x5834_6CDA, 0xDDE7, 0x4497, [0x94, 0x61, 0x6F, 0x87, 0xAF, 0x5E, 0x06, 0x59]);
const IID_IUNKNOWN: GUID = guid(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
/// ID3D10Blob / ID3DBlob / IDxcBlob.
const IID_ID3D10BLOB: GUID = guid(0x8BA5_FB08, 0x5195, 0x40e2, [0xAC, 0x58, 0x0D, 0x98, 0x9C, 0x3A, 0x01, 0x02]);

fn same(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

type CreateInstance = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> i32;

/// DXC's `DxcCreateInstance`, loaded once; `None` (said once) without it.
fn dxc() -> Option<CreateInstance> {
    static F: OnceLock<Option<usize>> = OnceLock::new();
    let f = (*F.get_or_init(|| {
        let names: Vec<String> = match std::env::var("VICTORY_DXCOMPILER") {
            Ok(p) => vec![p],
            Err(_) => vec!["libdxcompiler.so".into()],
        };
        for n in &names {
            let Ok(c) = std::ffi::CString::new(n.as_str()) else { continue };
            // (LLVM in it sets signal handlers of its own when it loads.)
            let _keep = crate::exception::KeepSignals::new();
            // SAFETY: a NUL-terminated name.
            let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if h.is_null() {
                continue;
            }
            crate::exception::tame_dxc();
            // SAFETY: a loaded library and a NUL-terminated name.
            let f = unsafe { libc::dlsym(h, c"DxcCreateInstance".as_ptr()) };
            if !f.is_null() {
                tracing::info!(library = n.as_str(), "win32-linux: D3DCompile compiles with DXC (DXIL, shader model 6.0)");
                return Some(f as usize);
            }
        }
        tracing::warn!(
            "win32-linux: no DirectX Shader Compiler (libdxcompiler.so; VICTORY_DXCOMPILER names it): D3DCompile fails with E_NOTIMPL (said once)"
        );
        None
    }))?;
    // SAFETY: DXC's export of that signature.
    Some(unsafe { std::mem::transmute::<usize, CreateInstance>(f) })
}

// ---------------------------------------------------------------------
// The blobs D3DCompile hands out: ID3DBlob of our own (COM, SysV here).
// ---------------------------------------------------------------------

#[repr(C)]
struct BlobVtbl {
    query: unsafe extern "system" fn(*mut Blob, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut Blob) -> u32,
    release: unsafe extern "system" fn(*mut Blob) -> u32,
    pointer: unsafe extern "system" fn(*mut Blob) -> *mut c_void,
    size: unsafe extern "system" fn(*mut Blob) -> usize,
}

#[repr(C)]
struct Blob {
    vtbl: *const BlobVtbl,
    refs: AtomicU32,
    bytes: Vec<u8>,
}

unsafe extern "system" fn blob_query(this: *mut Blob, riid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: COM's contract: our object, the caller's arguments.
    unsafe {
        if out.is_null() || riid.is_null() {
            return E_INVALIDARG;
        }
        if same(&*riid, &IID_IUNKNOWN) || same(&*riid, &IID_ID3D10BLOB) {
            blob_add_ref(this);
            *out = this.cast();
            return 0;
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn blob_add_ref(this: *mut Blob) -> u32 {
    // SAFETY: our live object.
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn blob_release(this: *mut Blob) -> u32 {
    // SAFETY: our live object; the last reference frees it.
    unsafe {
        let n = (*this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if n == 0 {
            drop(Box::from_raw(this));
        }
        n
    }
}

unsafe extern "system" fn blob_pointer(this: *mut Blob) -> *mut c_void {
    // SAFETY: our live object.
    unsafe { (*this).bytes.as_mut_ptr().cast() }
}

unsafe extern "system" fn blob_size(this: *mut Blob) -> usize {
    // SAFETY: our live object.
    unsafe { (*this).bytes.len() }
}

static BLOB_VTBL: BlobVtbl =
    BlobVtbl { query: blob_query, add_ref: blob_add_ref, release: blob_release, pointer: blob_pointer, size: blob_size };

/// A new ID3DBlob holding `bytes` (one reference).
pub fn blob(bytes: Vec<u8>) -> *mut c_void {
    Box::into_raw(Box::new(Blob { vtbl: &BLOB_VTBL, refs: AtomicU32::new(1), bytes })).cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3DCreateBlob(size: usize, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's out pointer.
    unsafe { *out = blob(vec![0; size]) };
    0
}

// ---------------------------------------------------------------------
// DXC's interfaces, by vtable slot (IUnknown's three first).
// ---------------------------------------------------------------------

/// Slot `i` of COM object `this`'s vtable.
unsafe fn slot(this: *mut c_void, i: usize) -> usize {
    // SAFETY: a live COM object, whose first word is its vtable.
    unsafe { *(*(this as *const *const usize)).add(i) }
}

unsafe fn release(this: *mut c_void) {
    if !this.is_null() {
        // SAFETY: IUnknown::Release.
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(slot(this, 2));
            f(this);
        }
    }
}

/// The bytes of an IDxcBlob.
unsafe fn bytes(blob: *mut c_void) -> Vec<u8> {
    // SAFETY: IDxcBlob::GetBufferPointer (3) and GetBufferSize (4).
    unsafe {
        let p: unsafe extern "system" fn(*mut c_void) -> *const u8 = std::mem::transmute(slot(blob, 3));
        let n: unsafe extern "system" fn(*mut c_void) -> usize = std::mem::transmute(slot(blob, 4));
        let (p, n) = (p(blob), n(blob));
        if p.is_null() || n == 0 { Vec::new() } else { std::slice::from_raw_parts(p, n).to_vec() }
    }
}

#[repr(C)]
struct DxcBuffer {
    ptr: *const c_void,
    size: usize,
    encoding: u32,
}

/// `wchar_t` strings, as DXC on Linux takes them (four bytes a character).
fn wide32(s: &str) -> Vec<u32> {
    s.chars().map(|c| c as u32).chain([0]).collect()
}

/// The DXC target for an FXC one: shader model 6.0 for models below it.
fn target(fxc: &str) -> String {
    match fxc.split_once('_') {
        Some((stage, model)) if model.starts_with(['2', '3', '4', '5']) => format!("{stage}_6_0"),
        _ => fxc.to_owned(),
    }
}

/// DXC's options for `D3DCOMPILE_*` flags.
fn options(flags: u32) -> Vec<&'static str> {
    let mut o = Vec::new();
    let bit = |b: u32| flags & b != 0;
    if bit(1) {
        o.extend(["-Zi", "-Qembed_debug"]);
    }
    if bit(2) {
        o.push("-Vd");
    }
    if bit(8) {
        o.push("-Zpr");
    }
    if bit(16) {
        o.push("-Zpc");
    }
    if bit(1 << 9) {
        o.push("-Gfa");
    }
    if bit(1 << 10) {
        o.push("-Gfp");
    }
    if bit(1 << 11) {
        o.push("-Ges");
    }
    if bit(1 << 13) {
        o.push("-Gis");
    }
    if bit(1 << 18) {
        o.push("-WX");
    }
    if bit(1 << 19) {
        o.push("-res_may_alias");
    }
    if bit(1 << 21) {
        o.push("-all_resources_bound");
    }
    o.push(if bit(4) {
        "-Od"
    } else {
        match flags & (3 << 14) {
            0x4000 => "-O0",
            0xC000 => "-O2",
            0x8000 => "-O3",
            _ => "-O1",
        }
    });
    o
}

#[repr(C)]
struct Macro {
    name: *const u8,
    definition: *const u8,
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn D3DCompile(
    source: *const c_void,
    len: usize,
    _name: *const u8,
    defines: *const c_void,
    include: *mut c_void,
    entry: *const u8,
    fxc_target: *const u8,
    flags: u32,
    _effect_flags: u32,
    code: *mut *mut c_void,
    errors: *mut *mut c_void,
) -> i32 {
    // SAFETY: the caller's out pointers, cleared first as FXC does.
    unsafe {
        if !code.is_null() {
            *code = std::ptr::null_mut();
        }
        if !errors.is_null() {
            *errors = std::ptr::null_mut();
        }
    }
    if source.is_null() || code.is_null() {
        return E_INVALIDARG;
    }
    if !include.is_null() {
        crate::unsupported!("D3DCompile with an include handler");
        return E_NOTIMPL;
    }
    let Some(create) = dxc() else {
        crate::set_last_error(crate::ERROR_CALL_NOT_IMPLEMENTED);
        return E_NOTIMPL;
    };
    // (And may set them again while it compiles.)
    let _keep = crate::exception::KeepSignals::new();
    // SAFETY: the caller's strings.
    let (entry, fxc_target) = unsafe { (narrow(entry).unwrap_or_else(|| "main".into()), narrow(fxc_target).unwrap_or_default()) };
    let mut args: Vec<String> =
        ["-E", &entry, "-T", &target(&fxc_target), "-HV", "2018"].iter().map(|s| s.to_string()).collect();
    args.extend(options(flags).into_iter().map(str::to_owned));
    let mut m = defines.cast::<Macro>();
    // SAFETY: the caller's NULL-terminated macro list.
    unsafe {
        while !m.is_null() && !(*m).name.is_null() {
            let name = narrow((*m).name).unwrap_or_default();
            let value = narrow((*m).definition).unwrap_or_default();
            args.push(format!("-D{name}={value}"));
            m = m.add(1);
        }
    }
    let wides: Vec<Vec<u32>> = args.iter().map(|a| wide32(a)).collect();
    let pointers: Vec<*const u32> = wides.iter().map(|w| w.as_ptr()).collect();
    let mut compiler: *mut c_void = std::ptr::null_mut();
    // SAFETY: DXC's contract for each call; the objects are released here.
    unsafe {
        let hr = create(&CLSID_DXC_COMPILER, &IID_IDXC_COMPILER3, &mut compiler);
        if hr < 0 || compiler.is_null() {
            return if hr < 0 { hr } else { E_FAIL };
        }
        let buffer = DxcBuffer { ptr: source, size: len, encoding: 65001 };
        let compile: unsafe extern "system" fn(*mut c_void, *const DxcBuffer, *const *const u32, u32, *mut c_void, *const GUID, *mut *mut c_void) -> i32 =
            std::mem::transmute(slot(compiler, 3));
        let mut result: *mut c_void = std::ptr::null_mut();
        let hr = compile(compiler, &buffer, pointers.as_ptr(), pointers.len() as u32, std::ptr::null_mut(), &IID_IDXC_RESULT, &mut result);
        release(compiler);
        if hr < 0 || result.is_null() {
            return if hr < 0 { hr } else { E_OUTOFMEMORY };
        }
        // IDxcOperationResult: GetStatus (3), GetResult (4), GetErrorBuffer (5).
        let status: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32 = std::mem::transmute(slot(result, 3));
        let output: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 = std::mem::transmute(slot(result, 4));
        let error_buffer: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 = std::mem::transmute(slot(result, 5));
        let mut compiled = 0;
        status(result, &mut compiled);
        let mut text: *mut c_void = std::ptr::null_mut();
        if error_buffer(result, &mut text) >= 0 && !text.is_null() {
            let mut t = bytes(text);
            release(text);
            while t.last() == Some(&0) {
                t.pop();
            }
            if !t.is_empty() {
                if compiled < 0 {
                    tracing::debug!("win32-linux: D3DCompile ({fxc_target} as DXIL): {}", String::from_utf8_lossy(&t));
                }
                if !errors.is_null() {
                    t.push(0);
                    *errors = blob(t);
                }
            }
        }
        if compiled >= 0 {
            let mut object: *mut c_void = std::ptr::null_mut();
            if output(result, &mut object) >= 0 && !object.is_null() {
                *code = blob(bytes(object));
                release(object);
            } else {
                compiled = E_FAIL;
            }
        }
        release(result);
        compiled
    }
}
