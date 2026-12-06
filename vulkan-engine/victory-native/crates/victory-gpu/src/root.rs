//! Root signatures.
//!
//! Serializing goes to the host's `D3D12SerializeRootSignature` (or its
//! versioned form): the description is laid out as on PC, and the blob it
//! returns works as the console's, whose two methods sit in the same slots.
//! The console's own flags (bit 24 and up) are dropped first.
//!
//! The host's blobs and deserializer are COM objects of the host's calling
//! convention (SysV on Linux), which the title, calling with Microsoft's,
//! cannot use: what goes to the title is an object of ours ([`TitleBlob`],
//! [`TitleDeserializer`]) whose methods are `extern "win64"`.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_void};
use std::sync::OnceLock;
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

impl Desc {
    /// No parameters, no samplers, no flags.
    #[cfg(test)]
    pub(crate) fn empty() -> Desc {
        Desc { parameter_count: 0, parameters: std::ptr::null(), sampler_count: 0, samplers: std::ptr::null(), flags: 0 }
    }
}

/// `ID3D12RootSignature`, as the title names it.
#[cfg(test)]
pub(crate) const IID: Iid = ROOT_SIGNATURE_IIDS[0];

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
        #[cfg(host_d3d12)]
        {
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
        }
        #[cfg(not(host_d3d12))]
        None
    })
}

fn without_console_flags(desc: Desc) -> Desc {
    if desc.flags & CONSOLE_FLAGS != 0 {
        tracing::debug!(
            flags = format_args!("{:#x}", desc.flags),
            "console root signature flags dropped"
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
        tracing::warn!("no host d3d12.dll to serialize root signatures");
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
/// out pointers as blobs of ours, and releases the host's.
unsafe fn hand_blobs(blob: *mut c_void, error: *mut c_void, blob_out: *mut *mut c_void, error_out: *mut *mut c_void) {
    for (host, out) in [(blob, blob_out), (error, error_out)] {
        // SAFETY: the caller's.
        let ours = unsafe { TitleBlob::from_host(host) };
        if out.is_null() {
            if !ours.is_null() {
                blob_release(ours.cast());
            }
        } else {
            // SAFETY: the title's out pointer.
            unsafe { *out = ours };
        }
    }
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
        tracing::warn!("no host d3d12.dll to serialize root signatures");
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
const BLOB_IIDS: [Iid; 2] = [
    guid(0x8BA5_FB08, 0x5195, 0x40e2, [0xAC, 0x58, 0x0D, 0x98, 0x9C, 0x3A, 0x01, 0x02]),
    guid(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]),
];

/// A blob for the title: `ID3DBlob`'s five methods, Microsoft x64
/// convention, holding a copy of a host blob's bytes.
#[repr(C)]
struct TitleBlob {
    functions: *const *const (),
    refs: AtomicU32,
    bytes: Vec<u8>,
}

static BLOB_FUNCTIONS: Table<5> =
    Table([blob_query as *const (), blob_add_ref as *const (), blob_release as *const (), blob_pointer as *const (), blob_size as *const ()]);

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

extern "win64" fn blob_add_ref(this: *const TitleBlob) -> u32 {
    // SAFETY: a live blob of ours.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "win64" fn blob_release(this: *const TitleBlob) -> u32 {
    // SAFETY: a live blob of ours; the last reference frees it.
    let n = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if n == 0 {
        // SAFETY: made by `Box::into_raw` in `from_host`.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    n
}

extern "win64" fn blob_pointer(this: *const TitleBlob) -> *const u8 {
    // SAFETY: a live blob of ours.
    unsafe { &*this }.bytes.as_ptr()
}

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
    // The host dereferences the interface id without checking it, so a null
    // one is answered here instead of crashing there; an empty blob is
    // malformed and rejected the same way.
    if blob.is_null() || size == 0 || iid.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) = host_export(&FUNCTION, c"D3D12CreateRootSignatureDeserializer") else {
        tracing::warn!("no host d3d12.dll to deserialize root signatures");
        return E_NOTIMPL;
    };
    if !object::is(iid, &DESERIALIZER_IIDS) {
        tracing::warn!(iid = %object::guid_text(&unsafe { *iid }), "root signature deserializer asked as an interface we do not wrap");
        return E_NOTIMPL;
    }
    let mut host = std::ptr::null_mut();
    // SAFETY: the export has this signature; the title's blob, our out
    // pointer.
    let hr = unsafe { std::mem::transmute::<usize, Deserialize>(address)(blob, size, iid, &mut host) };
    if hr < 0 || host.is_null() {
        return hr;
    }
    let ours = Box::new(TitleDeserializer { functions: DESERIALIZER_FUNCTIONS.0.as_ptr(), refs: AtomicU32::new(1), host });
    // SAFETY: the title's out pointer.
    unsafe { *out = Box::into_raw(ours).cast() };
    hr
}

/// `ID3D12RootSignatureDeserializer`, and IUnknown.
const DESERIALIZER_IIDS: [Iid; 1] = [guid(0x34AB_647B, 0x3CC8, 0x46AC, [0x84, 0x1B, 0xC0, 0x96, 0x56, 0x45, 0xC0, 0x46])];

/// The title's deserializer: IUnknown and `GetRootSignatureDesc`, Microsoft
/// x64 convention, over the host's (whose description it hands out).
#[repr(C)]
struct TitleDeserializer {
    functions: *const *const (),
    refs: AtomicU32,
    host: *mut c_void,
}

static DESERIALIZER_FUNCTIONS: Table<4> = Table([
    deserializer_query as *const (),
    deserializer_add_ref as *const (),
    deserializer_release as *const (),
    deserializer_desc as *const (),
]);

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

extern "win64" fn deserializer_add_ref(this: *const TitleDeserializer) -> u32 {
    // SAFETY: a live deserializer of ours.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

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
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    direct: Option<std::sync::Arc<vulkan::Layout>>,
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
    // One GPU: the node mask is taken, as on the reference host.
    if blob.is_null() || size == 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes `size` bytes.
    let blob = unsafe { std::slice::from_raw_parts(blob, size) }.to_vec();
    tracing::debug!(size, "root signature");
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    let direct = if crate::vulkan::active() {
        match vulkan::Layout::parse(&blob) {
            Ok(root) => Some(root),
            Err(e) => {
                if !out.is_null() {
                    unsafe { out.write(std::ptr::null()) };
                }
                return crate::vulkan::refused(format!("root/{e}"));
            }
        }
    } else {
        None
    };
    let root = Box::new(RootSignature {
        #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
        direct,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{E_NOINTERFACE, E_POINTER, S_FALSE, S_OK, slot};

    /// An interface we do not implement.
    const OTHER_IID: Iid = guid(0x5a5a_5a5a, 0x5a5a, 0x5a5a, [0x5a; 8]);

    /// The shim hands the blob to the host unchanged; `create` keeps it, so
    /// any bytes serve.
    const BLOB: [u8; 4] = [0x01, 0x02, 0x03, 0x04];

    fn created(iid: &Iid) -> This {
        let mut out = std::ptr::null();
        let hr = create(
            std::ptr::null(),
            0,
            BLOB.as_ptr(),
            BLOB.len(),
            iid,
            &mut out,
        );
        assert_eq!(hr, S_OK);
        assert!(!out.is_null());
        out
    }

    /// The host's structures, field for field (64-bit layout).
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn descriptions_keep_the_pc_layout() {
        assert_eq!(std::mem::size_of::<Desc>(), 40);
        assert_eq!(std::mem::offset_of!(Desc, parameter_count), 0);
        assert_eq!(std::mem::offset_of!(Desc, parameters), 8);
        assert_eq!(std::mem::offset_of!(Desc, sampler_count), 16);
        assert_eq!(std::mem::offset_of!(Desc, samplers), 24);
        assert_eq!(std::mem::offset_of!(Desc, flags), 32);
        assert_eq!(std::mem::size_of::<VersionedDesc>(), 48);
        assert_eq!(std::mem::offset_of!(VersionedDesc, version), 0);
        assert_eq!(std::mem::offset_of!(VersionedDesc, desc), 8);
    }

    #[test]
    fn console_flags_are_dropped_and_the_rest_kept() {
        assert_eq!(CONSOLE_FLAGS, 0xff00_0000);
        let desc = Desc {
            parameter_count: 2,
            parameters: BLOB.as_ptr().cast(),
            sampler_count: 1,
            samplers: BLOB.as_ptr().cast(),
            flags: 0xffff_ffff,
        };
        let plain = without_console_flags(desc);
        assert_eq!(plain.flags, 0x00ff_ffff);
        assert_eq!((plain.parameter_count, plain.sampler_count), (2, 1));
        assert!(std::ptr::eq(plain.parameters, desc.parameters));
        assert!(std::ptr::eq(plain.samplers, desc.samplers));

        let low = Desc {
            flags: 0x00ab_cdef,
            ..desc
        };
        assert_eq!(without_console_flags(low).flags, 0x00ab_cdef);
        let none = Desc { flags: 0, ..desc };
        assert_eq!(without_console_flags(none).flags, 0);
    }

    #[test]
    fn serializers_reject_a_null_description() {
        let mut blob = std::ptr::null_mut();
        let mut error = std::ptr::null_mut();
        assert_eq!(
            serialize(std::ptr::null(), 1, &mut blob, &mut error),
            E_INVALIDARG
        );
        assert_eq!(
            serialize_versioned(std::ptr::null(), &mut blob, &mut error),
            E_INVALIDARG
        );
        assert!(blob.is_null() && error.is_null());
    }

    /// A null `riid` used to be forwarded to the host, which dereferences it
    /// (an access violation in `d3d12.dll`); an empty blob is malformed.
    #[test]
    fn deserializer_creation_rejects_missing_arguments() {
        let iid = ROOT_SIGNATURE_IIDS[0];
        let mut out = std::ptr::null_mut();
        assert_eq!(
            create_deserializer(std::ptr::null(), BLOB.len(), &iid, &mut out),
            E_INVALIDARG
        );
        assert_eq!(
            create_deserializer(BLOB.as_ptr(), BLOB.len(), std::ptr::null(), &mut out),
            E_INVALIDARG
        );
        assert_eq!(
            create_deserializer(BLOB.as_ptr(), 0, &iid, &mut out),
            E_INVALIDARG
        );
        assert_eq!(
            create_deserializer(BLOB.as_ptr(), BLOB.len(), &iid, std::ptr::null_mut()),
            E_INVALIDARG
        );
        assert!(out.is_null());
    }

    #[test]
    fn creating_a_root_signature_checks_its_arguments() {
        let iid = ROOT_SIGNATURE_IIDS[0];
        let mut out = std::ptr::null();
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                std::ptr::null(),
                BLOB.len(),
                &iid,
                &mut out
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create(std::ptr::null(), 0, BLOB.as_ptr(), 0, &iid, &mut out),
            E_INVALIDARG
        );
        assert!(out.is_null());

        // An unknown interface is dropped, and the answer is null.
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                BLOB.as_ptr(),
                BLOB.len(),
                &OTHER_IID,
                &mut out
            ),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                BLOB.as_ptr(),
                BLOB.len(),
                std::ptr::null(),
                &mut out
            ),
            E_NOINTERFACE
        );
        assert!(out.is_null());

        // Nowhere to write means the title only asked whether creation works.
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                BLOB.as_ptr(),
                BLOB.len(),
                &iid,
                std::ptr::null_mut()
            ),
            S_FALSE
        );
    }

    #[test]
    fn every_known_interface_creates_a_working_object() {
        let root = created(&ROOT_SIGNATURE_IIDS[0]);
        let query = slot::<extern "win64" fn(This, *const Iid, *mut This) -> HRESULT>(root, 0);
        for iid in &ROOT_SIGNATURE_IIDS {
            let mut out = std::ptr::null();
            assert_eq!(query(root, iid, &mut out), S_OK);
            assert!(std::ptr::eq(out, root));
            assert_eq!(object::release(out), 1, "the original reference remains");
        }
        let mut out = std::ptr::null();
        assert_eq!(query(root, &OTHER_IID, &mut out), E_NOINTERFACE);
        assert!(out.is_null());
        assert_eq!(query(root, std::ptr::null(), &mut out), E_NOINTERFACE);
        assert_eq!(
            query(root, &ROOT_SIGNATURE_IIDS[0], std::ptr::null_mut()),
            E_POINTER
        );
        assert_eq!(object::release(root), 0);
    }

    #[test]
    fn the_table_has_the_object_and_device_child_slots() {
        let root = created(&ROOT_SIGNATURE_IIDS[1]);
        // SetPrivateDataInterface is the one object method left out.
        assert_eq!(
            slot::<extern "win64" fn() -> HRESULT>(root, 0x28)(),
            E_NOTIMPL
        );
        assert_eq!(
            slot::<extern "win64" fn(This, *const u16) -> HRESULT>(root, 0x30)(
                root,
                std::ptr::null()
            ),
            S_OK
        );
        // GetDevice: an unknown interface is answered, not dereferenced.
        let mut device = std::ptr::null();
        let get_device =
            slot::<extern "win64" fn(This, *const Iid, *mut This) -> HRESULT>(root, 0x38);
        assert_eq!(
            get_device(root, std::ptr::null(), &mut device),
            E_NOINTERFACE
        );
        assert!(device.is_null());
        assert_eq!(object::release(root), 0);
    }

    /// One 32-bit constant at b0, serialized by the host, then created.
    #[cfg(host_d3d12)]
    #[test]
    fn host_serialized_blobs_create_root_signatures() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_ROOT_CONSTANTS, D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0,
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, D3D12_SHADER_VISIBILITY_ALL,
        };
        let parameter = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 1,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let desc = Desc {
            parameter_count: 1,
            parameters: (&raw const parameter).cast(),
            sampler_count: 0,
            samplers: std::ptr::null(),
            flags: 0x0100_0001,
        };
        let (mut blob, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(serialize(&desc, 1, &mut blob, &mut error), S_OK);
        let blob = blob.cast_const().cast::<Object>();
        let data = slot::<extern "win64" fn(This) -> *const u8>(blob, 0x18)(blob);
        let size = slot::<extern "win64" fn(This) -> usize>(blob, 0x20)(blob);
        assert!(size > 0);
        let null = std::ptr::null();
        let mut root = null;
        assert_eq!(
            create(null, 0, data, size, &ROOT_SIGNATURE_IIDS[0], &mut root),
            S_OK
        );
        assert_eq!(slot::<extern "win64" fn(This) -> u32>(root, 0x10)(root), 0);
        slot::<extern "win64" fn(This) -> u32>(blob, 0x10)(blob);
    }

    /// The host's deserializer reads our blobs back (the upscaler's call).
    #[cfg(host_d3d12)]
    #[test]
    fn our_blobs_deserialize_on_the_host() {
        use windows::Win32::Graphics::Direct3D12::{D3D12_ROOT_SIGNATURE_DESC, ID3D12RootSignatureDeserializer};
        use windows::core::Interface;
        let desc = VersionedDesc {
            version: 1,
            desc: Desc {
                parameter_count: 0,
                parameters: std::ptr::null(),
                sampler_count: 0,
                samplers: std::ptr::null(),
                flags: 1,
            },
        };
        let (mut blob, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(serialize_versioned(&desc, &mut blob, &mut error), S_OK);
        let blob = blob.cast_const().cast::<Object>();
        let data = slot::<extern "win64" fn(This) -> *const u8>(blob, 0x18)(blob);
        let size = slot::<extern "win64" fn(This) -> usize>(blob, 0x20)(blob);
        let iid: Iid = ID3D12RootSignatureDeserializer::IID.to_u128().to_be_bytes();
        let iid = guid(
            u32::from_be_bytes(iid[0..4].try_into().unwrap()),
            u16::from_be_bytes(iid[4..6].try_into().unwrap()),
            u16::from_be_bytes(iid[6..8].try_into().unwrap()),
            iid[8..16].try_into().unwrap(),
        );
        let mut out = std::ptr::null_mut();
        assert_eq!(create_deserializer(data, size, &iid, &mut out), S_OK);
        // The title's object (Microsoft x64 methods): GetRootSignatureDesc
        // at 0x18, Release at 0x10.
        let deserializer = out.cast_const().cast::<Object>();
        let read = slot::<extern "win64" fn(This) -> *const D3D12_ROOT_SIGNATURE_DESC>(deserializer, 0x18)(deserializer);
        // SAFETY: valid while the deserializer lives.
        let read = unsafe { &*read };
        assert_eq!((read.NumParameters, read.Flags.0), (0, 1));
        assert_eq!(slot::<extern "win64" fn(This) -> u32>(deserializer, 0x10)(deserializer), 0);
        slot::<extern "win64" fn(This) -> u32>(blob, 0x10)(blob);
    }

    /// Version 1.0 through the versioned entry point, with a console flag.
    #[cfg(host_d3d12)]
    #[test]
    fn versioned_descriptions_serialize_on_the_host() {
        let desc = VersionedDesc {
            version: 1,
            desc: Desc {
                parameter_count: 0,
                parameters: std::ptr::null(),
                sampler_count: 0,
                samplers: std::ptr::null(),
                flags: 0x0200_0001,
            },
        };
        let (mut blob, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(serialize_versioned(&desc, &mut blob, &mut error), S_OK);
        let blob = blob.cast_const().cast::<Object>();
        assert!(slot::<extern "win64" fn(This) -> usize>(blob, 0x20)(blob) > 0);
        slot::<extern "win64" fn(This) -> u32>(blob, 0x10)(blob);
        assert_eq!(
            serialize_versioned(std::ptr::null(), &mut blob.cast_mut().cast(), &mut error),
            E_INVALIDARG
        );
    }

    /// Truncated and nonsense blobs reach the host, which rejects them
    /// without writing an object.
    #[cfg(host_d3d12)]
    #[test]
    fn malformed_blobs_are_rejected_by_the_host() {
        use windows::Win32::Graphics::Direct3D12::ID3D12RootSignatureDeserializer;
        use windows::core::Interface;
        let desc = VersionedDesc {
            version: 1,
            desc: Desc {
                parameter_count: 0,
                parameters: std::ptr::null(),
                sampler_count: 0,
                samplers: std::ptr::null(),
                flags: 1,
            },
        };
        let (mut blob, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(serialize_versioned(&desc, &mut blob, &mut error), S_OK);
        let blob = blob.cast_const().cast::<Object>();
        let data = slot::<extern "win64" fn(This) -> *const u8>(blob, 0x18)(blob);
        let size = slot::<extern "win64" fn(This) -> usize>(blob, 0x20)(blob);
        let iid: Iid = ID3D12RootSignatureDeserializer::IID.to_u128().to_be_bytes();
        let iid = guid(
            u32::from_be_bytes(iid[0..4].try_into().unwrap()),
            u16::from_be_bytes(iid[4..6].try_into().unwrap()),
            u16::from_be_bytes(iid[6..8].try_into().unwrap()),
            iid[8..16].try_into().unwrap(),
        );
        let mut out = std::ptr::null_mut();
        assert_eq!(
            create_deserializer(data, size - 1, &iid, &mut out),
            E_INVALIDARG
        );
        assert!(out.is_null());
        let garbage = [0xffu8; 64];
        assert_eq!(
            create_deserializer(garbage.as_ptr(), garbage.len(), &iid, &mut out),
            E_INVALIDARG
        );
        assert!(out.is_null());
        slot::<extern "win64" fn(This) -> u32>(blob, 0x10)(blob);
    }
}

#[cfg(all(host_d3d12, feature = "direct-vulkan"))]
pub(crate) mod vulkan;
