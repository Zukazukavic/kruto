//! Root signatures.
//!
//! Serializing goes to the host's `D3D12SerializeRootSignature` (or its
//! versioned form): the description is laid out as on PC, and the blob it
//! returns works as the console's, whose two methods sit in the same slots.
//! The console's own flags (bit 24 and up) are dropped first.
//!
//! Off Windows the host's blobs and deserializer are COM objects of the
//! host's calling convention (SysV on Linux), which the title, calling with
//! Microsoft's, cannot use: what goes to the title is an object of ours
//! ([`TitleBlob`], [`TitleDeserializer`]) whose methods are `extern
//! "win64"`, as in the victory-gpu port. On Windows the host's go as they
//! are.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_void};
use std::sync::OnceLock;
#[cfg(not(windows))]
use std::sync::atomic::{AtomicU32, Ordering};

use crate::object::{
    self, E_INVALIDARG, E_NOTIMPL, HRESULT, Iid, Object, ROOT_SIGNATURE, Table, This, guid,
};
use crate::resource::PAGEABLE_IIDS;

const ROOT_SIGNATURE_IIDS: [Iid; 3] = [
    guid(
        0xc54a6b66,
        0x72df,
        0x4ee8,
        [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

const CONSOLE_FLAGS: u32 = 0xff00_0000;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Desc {
    parameter_count: u32,
    parameters: *const c_void,
    sampler_count: u32,
    samplers: *const c_void,
    flags: u32,
}

/// Every version's description starts with the fields of [`Desc`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VersionedDesc {
    version: u32,
    desc: Desc,
}

type Serialize =
    unsafe extern "system" fn(*const Desc, u32, *mut *mut c_void, *mut *mut c_void) -> HRESULT;
type SerializeVersioned =
    unsafe extern "system" fn(*const VersionedDesc, *mut *mut c_void, *mut *mut c_void) -> HRESULT;

/// An export of the host's `d3d12.dll` in System32, looked up once.
fn host_export(cache: &OnceLock<Option<usize>>, name: &CStr) -> Option<usize> {
    *cache.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let dll: Vec<u16> = "d3d12.dll".encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated name; System32 only.
        let module = unsafe {
            LoadLibraryExW(
                dll.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return None;
        }
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }.map(|f| f as usize)
    })
}

fn without_console_flags(desc: Desc) -> Desc {
    if desc.flags & CONSOLE_FLAGS != 0 {
        tracing::debug!(
            flags = format_args!("{:#x}", desc.flags),
            "root signature: the console's flags dropped"
        );
    }
    Desc {
        flags: desc.flags & !CONSOLE_FLAGS,
        ..desc
    }
}

/// `d3d12_xs!D3D12SerializeRootSignature`.
pub extern "win64" fn serialize(
    desc: *const Desc,
    version: u32,
    blob: *mut *mut c_void,
    error: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) = host_export(&FUNCTION, c"D3D12SerializeRootSignature") else {
        tracing::warn!("root signatures: no host d3d12.dll to serialize them");
        return E_NOTIMPL;
    };
    let (mut host_blob, mut host_error) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: the export has this signature; it takes what the title
    // passed, and out pointers of ours.
    let hr = unsafe {
        std::mem::transmute::<usize, Serialize>(address)(
            &without_console_flags(desc),
            version,
            &mut host_blob,
            if error.is_null() { std::ptr::null_mut() } else { &mut host_error },
        )
    };
    // SAFETY: the host's blobs, handed over; the title's out pointers.
    unsafe { hand_blobs(host_blob, host_error, blob, error) };
    hr
}

/// Puts the host's `blob` and `error` (each may be null) into the title's
/// out pointers (each may be null), as blobs the title can call.
unsafe fn hand_blobs(blob: *mut c_void, error: *mut c_void, blob_out: *mut *mut c_void, error_out: *mut *mut c_void) {
    for (host, out) in [(blob, blob_out), (error, error_out)] {
        // SAFETY: the caller's.
        let ours = unsafe { for_title(host) };
        if out.is_null() {
            if !ours.is_null() {
                // SAFETY: a blob nobody else holds.
                unsafe { release_for_title(ours) };
            }
        } else {
            // SAFETY: the title's out pointer.
            unsafe { *out = ours };
        }
    }
}

/// The blob that goes to the title for the host's `host` (null for null):
/// the host's own on Windows.
#[cfg(windows)]
unsafe fn for_title(host: *mut c_void) -> *mut c_void {
    host
}

/// The blob that goes to the title for the host's `host` (null for null): a
/// copy of ours; the host's is released.
#[cfg(not(windows))]
unsafe fn for_title(host: *mut c_void) -> *mut c_void {
    // SAFETY: the caller's.
    unsafe { TitleBlob::from_host(host) }
}

/// Releases a blob [`for_title`] made.
#[cfg(windows)]
unsafe fn release_for_title(blob: *mut c_void) {
    // SAFETY: a live host ID3DBlob; Release is its method 2.
    unsafe {
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*(*(blob as *const *const usize)).add(2));
        release(blob);
    }
}

/// Releases a blob [`for_title`] made.
#[cfg(not(windows))]
unsafe fn release_for_title(blob: *mut c_void) {
    blob_release(blob.cast());
}

/// `d3d12_xs!D3D12SerializeVersionedRootSignature`.
pub extern "win64" fn serialize_versioned(
    desc: *const VersionedDesc,
    blob: *mut *mut c_void,
    error: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) = host_export(&FUNCTION, c"D3D12SerializeVersionedRootSignature") else {
        tracing::warn!("root signatures: no host d3d12.dll to serialize them");
        return E_NOTIMPL;
    };
    let desc = VersionedDesc {
        desc: without_console_flags(desc.desc),
        ..desc
    };
    let (mut host_blob, mut host_error) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: the export has this signature; it takes what the title
    // passed, and out pointers of ours.
    let hr = unsafe {
        std::mem::transmute::<usize, SerializeVersioned>(address)(
            &desc,
            &mut host_blob,
            if error.is_null() { std::ptr::null_mut() } else { &mut host_error },
        )
    };
    // SAFETY: the host's blobs, handed over; the title's out pointers.
    unsafe { hand_blobs(host_blob, host_error, blob, error) };
    hr
}

/// `ID3DBlob` (IUnknown) and `IUnknown`.
#[cfg(not(windows))]
const BLOB_IIDS: [Iid; 2] = [
    guid(0x8BA5_FB08, 0x5195, 0x40e2, [0xAC, 0x58, 0x0D, 0x98, 0x9C, 0x3A, 0x01, 0x02]),
    guid(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]),
];

/// A blob for the title: `ID3DBlob`'s five methods, Microsoft x64
/// convention, holding a copy of a host blob's bytes.
#[cfg(not(windows))]
#[repr(C)]
struct TitleBlob {
    functions: *const *const (),
    refs: AtomicU32,
    bytes: Vec<u8>,
}

#[cfg(not(windows))]
static BLOB_FUNCTIONS: Table<5> =
    Table([blob_query as *const (), blob_add_ref as *const (), blob_release as *const (), blob_pointer as *const (), blob_size as *const ()]);

#[cfg(not(windows))]
impl TitleBlob {
    /// Ours (one reference) for the host blob `host`, which is released;
    /// null for null.
    unsafe fn from_host(host: *mut c_void) -> *mut c_void {
        if host.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: a live host ID3DBlob, called with the host's convention:
        // GetBufferPointer (3), GetBufferSize (4), Release (2).
        let bytes = unsafe {
            let table = *(host as *const *const usize);
            let pointer: unsafe extern "system" fn(*mut c_void) -> *const u8 = std::mem::transmute(*table.add(3));
            let size: unsafe extern "system" fn(*mut c_void) -> usize = std::mem::transmute(*table.add(4));
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*table.add(2));
            let (p, n) = (pointer(host), size(host));
            let bytes = if p.is_null() || n == 0 { Vec::new() } else { std::slice::from_raw_parts(p, n).to_vec() };
            release(host);
            bytes
        };
        Box::into_raw(Box::new(TitleBlob { functions: BLOB_FUNCTIONS.0.as_ptr(), refs: AtomicU32::new(1), bytes })).cast()
    }
}

#[cfg(not(windows))]
extern "win64" fn blob_query(this: *const TitleBlob, iid: *const Iid, out: *mut *const TitleBlob) -> HRESULT {
    if out.is_null() {
        return object::E_POINTER;
    }
    if object::is(iid, &BLOB_IIDS) {
        blob_add_ref(this);
        // SAFETY: the caller's out pointer.
        unsafe { *out = this };
        return object::S_OK;
    }
    // SAFETY: as above.
    unsafe { *out = std::ptr::null() };
    object::E_NOINTERFACE
}

#[cfg(not(windows))]
extern "win64" fn blob_add_ref(this: *const TitleBlob) -> u32 {
    // SAFETY: a live blob of ours.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

#[cfg(not(windows))]
extern "win64" fn blob_release(this: *const TitleBlob) -> u32 {
    // SAFETY: a live blob of ours; the last reference frees it.
    let n = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if n == 0 {
        // SAFETY: made by `Box::into_raw` in `from_host`.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    n
}

#[cfg(not(windows))]
extern "win64" fn blob_pointer(this: *const TitleBlob) -> *const u8 {
    // SAFETY: a live blob of ours.
    unsafe { &*this }.bytes.as_ptr()
}

#[cfg(not(windows))]
extern "win64" fn blob_size(this: *const TitleBlob) -> usize {
    // SAFETY: a live blob of ours.
    unsafe { &*this }.bytes.len()
}

type Deserialize =
    unsafe extern "system" fn(*const u8, usize, *const Iid, *mut *mut c_void) -> HRESULT;

/// `d3d12_xs!D3D12CreateRootSignatureDeserializer`: our blobs are the
/// host's serialization, so the host's deserializer reads them, and its
/// object (IUnknown, then the description getter) is laid out as the
/// console's. The title's upscaler asks with the PC interface id.
pub extern "win64" fn create_deserializer(
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HRESULT {
    if blob.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) = host_export(&FUNCTION, c"D3D12CreateRootSignatureDeserializer") else {
        tracing::warn!("root signatures: no host d3d12.dll to deserialize them");
        return E_NOTIMPL;
    };
    #[cfg(windows)]
    {
        // SAFETY: the export has this signature; it takes what the title passed.
        unsafe { std::mem::transmute::<usize, Deserialize>(address)(blob, size, iid, out) }
    }
    #[cfg(not(windows))]
    {
        // The host dereferences the interface id without checking it.
        if !object::is(iid, &DESERIALIZER_IIDS) {
            tracing::warn!("root signatures: a deserializer asked as an interface we do not wrap");
            return E_NOTIMPL;
        }
        let mut host = std::ptr::null_mut();
        // SAFETY: the export has this signature; the title's blob, our out
        // pointer.
        let hr = unsafe { std::mem::transmute::<usize, Deserialize>(address)(blob, size, iid, &mut host) };
        if hr < 0 || host.is_null() {
            // SAFETY: the title's out pointer.
            unsafe { *out = std::ptr::null_mut() };
            return hr;
        }
        let ours = Box::new(TitleDeserializer { functions: DESERIALIZER_FUNCTIONS.0.as_ptr(), refs: AtomicU32::new(1), host });
        // SAFETY: the title's out pointer.
        unsafe { *out = Box::into_raw(ours).cast() };
        hr
    }
}

/// `ID3D12RootSignatureDeserializer`.
#[cfg(not(windows))]
const DESERIALIZER_IIDS: [Iid; 1] = [guid(0x34AB_647B, 0x3CC8, 0x46AC, [0x84, 0x1B, 0xC0, 0x96, 0x56, 0x45, 0xC0, 0x46])];

/// The title's deserializer: IUnknown and `GetRootSignatureDesc`, Microsoft
/// x64 convention, over the host's (whose description it hands out).
#[cfg(not(windows))]
#[repr(C)]
struct TitleDeserializer {
    functions: *const *const (),
    refs: AtomicU32,
    host: *mut c_void,
}

#[cfg(not(windows))]
static DESERIALIZER_FUNCTIONS: Table<4> = Table([
    deserializer_query as *const (),
    deserializer_add_ref as *const (),
    deserializer_release as *const (),
    deserializer_desc as *const (),
]);

#[cfg(not(windows))]
extern "win64" fn deserializer_query(this: *const TitleDeserializer, iid: *const Iid, out: *mut *const TitleDeserializer) -> HRESULT {
    if out.is_null() {
        return object::E_POINTER;
    }
    if object::is(iid, &DESERIALIZER_IIDS) || object::is(iid, &BLOB_IIDS[1..]) {
        deserializer_add_ref(this);
        // SAFETY: the caller's out pointer.
        unsafe { *out = this };
        return object::S_OK;
    }
    // SAFETY: as above.
    unsafe { *out = std::ptr::null() };
    object::E_NOINTERFACE
}

#[cfg(not(windows))]
extern "win64" fn deserializer_add_ref(this: *const TitleDeserializer) -> u32 {
    // SAFETY: a live deserializer of ours.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

#[cfg(not(windows))]
extern "win64" fn deserializer_release(this: *const TitleDeserializer) -> u32 {
    // SAFETY: a live deserializer of ours; the last reference frees it and
    // releases the host's, with the host's convention.
    unsafe {
        let n = (*this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if n == 0 {
            let ours = Box::from_raw(this.cast_mut());
            let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*(*(ours.host as *const *const usize)).add(2));
            release(ours.host);
        }
        n
    }
}

#[cfg(not(windows))]
extern "win64" fn deserializer_desc(this: *const TitleDeserializer) -> *const c_void {
    // SAFETY: a live deserializer of ours over the host's; its method 3,
    // with the host's convention.
    unsafe {
        let host = (*this).host;
        let get: unsafe extern "system" fn(*mut c_void) -> *const c_void = std::mem::transmute(*(*(host as *const *const usize)).add(3));
        get(host)
    }
}

#[repr(C)]
struct RootSignature {
    object: Object,
    /// The serialized form, kept for translating pipelines later.
    blob: Vec<u8>,
}

/// Device method.
pub(crate) extern "win64" fn create(
    _: This,
    _nodes: u32,
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if blob.is_null() || size == 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes `size` bytes.
    let blob = unsafe { std::slice::from_raw_parts(blob, size) }.to_vec();
    tracing::debug!(size, "root signature: created");
    let root = Box::new(RootSignature {
        object: Object::new(&FUNCTIONS),
        blob,
    });
    object::hand_out(ROOT_SIGNATURE, root, iid, &ROOT_SIGNATURE_IIDS, out)
}

extern "win64" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ROOT_SIGNATURE_IIDS).then_some(this);
    object::answer(ROOT_SIGNATURE, iid, found, out)
}
extern "win64" fn release(this: This) -> u32 {
    object::release_boxed::<RootSignature>(this)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ROOT_SIGNATURE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use crate::object::S_OK;

    /// Method `index` of the COM object `this`, as a pointer of type `F`.
    fn method<F: Copy>(this: *mut c_void, index: usize) -> F {
        // SAFETY: a live COM object whose table has the method; `F` is a
        // function pointer type.
        unsafe { std::mem::transmute_copy::<usize, F>(&*(*(this as *const *const usize)).add(index)) }
    }

    /// The title's way in: the exports and the objects they hand out, called
    /// with Microsoft's x64 convention, through addresses as the title holds
    /// them. Serializing and deserializing run on the CPU (vkd3d-proton's
    /// exports, no device).
    #[test]
    fn the_title_calls_blobs_and_deserializers_with_its_convention() {
        type SerializeIn = extern "win64" fn(*const Desc, u32, *mut *mut c_void, *mut *mut c_void) -> HRESULT;
        type DeserializeIn = extern "win64" fn(*const u8, usize, *const Iid, *mut *mut c_void) -> HRESULT;
        type Release = extern "win64" fn(*mut c_void) -> u32;
        // SAFETY: addresses of functions of these types.
        let (serialize, deserialize) = unsafe {
            (
                std::mem::transmute::<usize, SerializeIn>(super::serialize as *const () as usize),
                std::mem::transmute::<usize, DeserializeIn>(create_deserializer as *const () as usize),
            )
        };
        // ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT, and a console flag, dropped.
        let desc = Desc { parameter_count: 0, parameters: std::ptr::null(), sampler_count: 0, samplers: std::ptr::null(), flags: 1 | 1 << 24 };
        let (mut blob, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(serialize(&desc, 1, &mut blob, &mut error), S_OK);
        assert!(!blob.is_null() && error.is_null());
        // ID3DBlob: GetBufferPointer (3), GetBufferSize (4).
        let bytes = method::<extern "win64" fn(*mut c_void) -> *const u8>(blob, 3)(blob);
        let size = method::<extern "win64" fn(*mut c_void) -> usize>(blob, 4)(blob);
        assert!(!bytes.is_null() && size > 0);
        // QueryInterface (0) as IUnknown, then AddRef (1) and Release (2) count.
        let mut same = std::ptr::null_mut();
        assert_eq!(method::<extern "win64" fn(*mut c_void, *const Iid, *mut *mut c_void) -> HRESULT>(blob, 0)(blob, &BLOB_IIDS[1], &mut same), S_OK);
        assert_eq!(same, blob);
        assert_eq!(method::<Release>(blob, 2)(blob), 1);
        assert_eq!(method::<extern "win64" fn(*mut c_void) -> u32>(blob, 1)(blob), 2);
        assert_eq!(method::<Release>(blob, 2)(blob), 1);
        let mut deserializer = std::ptr::null_mut();
        assert_eq!(deserialize(bytes, size, &DESERIALIZER_IIDS[0], &mut deserializer), S_OK);
        assert!(!deserializer.is_null());
        // GetRootSignatureDesc (3): the host's description of the blob.
        let back = method::<extern "win64" fn(*mut c_void) -> *const Desc>(deserializer, 3)(deserializer);
        // SAFETY: the host's description, alive with the deserializer.
        let back = unsafe { &*back };
        assert_eq!((back.parameter_count, back.sampler_count, back.flags), (0, 0, 1));
        assert_eq!(method::<Release>(deserializer, 2)(deserializer), 0);
        assert_eq!(method::<Release>(blob, 2)(blob), 0);
        // A null interface id is refused here, not dereferenced by the host.
        let mut none = std::ptr::null_mut();
        assert_eq!(deserialize(bytes, size, std::ptr::null(), &mut none), E_NOTIMPL);
    }
}
