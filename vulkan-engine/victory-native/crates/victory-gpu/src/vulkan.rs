//! Direct-host objects use the same console layouts. Each table starts with
//! refusing slots and installs only methods supported by this owner.
use crate::{
    device,
    object::{self, HRESULT, Iid, Object, Table, This},
};
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
};

pub(crate) mod commands;
pub mod diag;
mod features;
mod frame;
pub mod runtime;
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};
static OWNER: OnceLock<bool> = OnceLock::new();
static POISONED: AtomicBool = AtomicBool::new(false);
pub fn active() -> bool {
    OWNER.get() == Some(&true)
}
/// The process selector may reserve this owner before creating any device.
pub fn select_direct() -> bool {
    *OWNER.get_or_init(|| true)
}
pub(crate) fn reference() -> bool {
    !*OWNER.get_or_init(|| false)
}
/// Stops the queue for good; the first `reason` is the fatal one ([`diag`]).
/// Returns where the queue stopped, when this call stopped it.
fn stop_queue(reason: &str) -> Option<diag::Site> {
    if !POISONED.swap(true, Ordering::AcqRel) {
        let site = diag::refusal(reason, true);
        runtime::abort_submissions();
        Some(site)
    } else {
        None
    }
}
pub(crate) fn poison_error(operation: &str, e: &anyhow::Error) -> HRESULT {
    let site = stop_queue(&format!("{operation}/{e}"));
    // The Vulkan leaf already counted and logged an unavailable feature.
    if e.is::<victory_vulkan::Unsupported>() {
        return object::E_NOTIMPL;
    }
    count(format!("{operation}/{e}"), site)
}
/// A refusal that leaves the queue going (work left out, or a call refused).
pub(crate) fn report_error(operation: &str, e: &anyhow::Error) -> HRESULT {
    // The Vulkan leaf already counted and logged an unavailable feature; noted here for where.
    if e.is::<victory_vulkan::Unsupported>() {
        diag::refusal(&format!("{operation}/{e}"), false);
        return object::E_NOTIMPL;
    }
    refused(format!("{operation}/{e}"))
}
pub(crate) fn poison(kind: impl Into<String>) -> HRESULT {
    let kind = kind.into();
    let site = stop_queue(&kind);
    count(kind, site)
}
pub fn healthy() -> bool {
    !POISONED.load(Ordering::Acquire)
}
pub use runtime::{finish, install_backing, read_target};
static REFUSALS: LazyLock<Mutex<BTreeMap<String, u64>>> = LazyLock::new(Default::default);
pub fn unsupported_counts() -> BTreeMap<String, u64> {
    REFUSALS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
/// A refusal that leaves the queue going: counted, logged at its first occurrence with where it
/// happened, and noted in [`diag`].
pub(crate) fn refused(kind: impl Into<String>) -> HRESULT {
    let kind = kind.into();
    let hr = count(kind.clone(), None);
    diag::refusal(&kind, false);
    hr
}
/// Counts `kind` and logs its first occurrence, with where it happened: `site`, or this thread's.
fn count(kind: String, site: Option<diag::Site>) -> HRESULT {
    let first = {
        let mut stats = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
        let count = stats.entry(kind.clone()).or_default();
        *count += 1;
        *count == 1
    };
    if first {
        let site = site.unwrap_or_else(diag::here);
        eprintln!("VIctory direct Vulkan: unsupported {kind} at {site}");
    }
    object::E_NOTIMPL
}
pub(crate) fn is_device(this: This) -> bool {
    this == (&raw const device::VULKAN_DEVICE).cast()
}
extern "win64" fn nodes(_: This) -> u32 {
    1
}
/// Device methods 0x1c8 and 0x218 (`SLOT`): pipeline creations of the title's whose
/// description is not known (`crate::device`, `unknown_pipeline`). The reference host fails
/// them and the title goes without those pipelines, silently; so does this host, counted as
/// `device-pipeline-0x1c8` and `device-pipeline-0x218`, where the slot refusal poisoned the
/// queue.
extern "win64" fn unknown_pipeline<const SLOT: usize>(
    _: This,
    _desc: *const u8,
    _iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if !out.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    let _site = diag::scope(|s| s.command = Some(diag::Command::Pipeline));
    refused(format!("device-pipeline-{SLOT:#x}"))
}
pub(crate) static DEVICE_METHODS: Table<160> = {
    let mut f = object::d3d12_object(object::missing_table::<{ object::DEVICE }, 160>());
    f[0] = device::query_interface as _;
    f[7] = nodes as *const ();
    f[78] = frame::interval as _;
    f[79] = frame::schedule as _;
    f[80] = frame::wait as _;
    f[13] = features::query as _;
    f[37] = features::removed as _;
    f[11] = crate::pipeline::create_compute as _;
    f[62] = crate::pipeline::create_compute_x as _;
    f[8] = crate::queue::create as *const ();
    f[48] = crate::queue::create_x as *const ();
    f[9] = crate::list::create_allocator as *const ();
    f[12] = crate::list::create_list as *const ();
    f[73] = crate::list::create_list_x as *const ();
    f[14] = crate::descriptor::create_heap as *const ();
    f[15] = crate::descriptor::increment_size as *const ();
    f[16] = crate::root::create as *const ();
    f[17] = crate::descriptor::create_cbv as *const ();
    f[18] = crate::descriptor::create_srv as *const ();
    f[19] = crate::descriptor::create_uav as *const ();
    f[20] = crate::descriptor::create_rtv as *const ();
    f[21] = crate::descriptor::create_dsv as *const ();
    f[22] = crate::descriptor::create_sampler as *const ();
    f[23] = crate::descriptor::copy as *const ();
    f[24] = crate::descriptor::copy_simple as *const ();
    f[61] = crate::descriptor::create_sampler_x as *const ();
    f[25] = crate::resource::allocation_info as *const ();
    f[26] = crate::resource::custom_heap_properties as *const ();
    f[27] = crate::resource::create_committed as *const ();
    f[28] = crate::resource::create_heap as *const ();
    f[29] = crate::resource::create_placed as *const ();
    f[36] = crate::fence::create as *const ();
    f[38] = crate::resource::copyable_footprints as _;
    f[108] = crate::resource::allocation_info2 as _;
    f[127] = crate::resource::create_committed3 as _;
    f[41] = crate::signature::create as _;
    f[70] = crate::descriptor::create_placed_srv as *const ();
    f[71] = crate::descriptor::create_placed_uav as *const ();
    f[133] = crate::resource::create_at_address as *const ();
    f[86] = crate::pipeline::create_stream as *const ();
    // As on the reference host, which needs no device of its own for these: query heaps (their
    // results are written when resolved), the debug error filter, the page pools that
    // CopyPageMappingsBatchX maps from, CreateCommittedResourceX (PC's description plus DCC
    // options), frame statistics (none kept).
    f[39] = crate::query::create as *const ();
    f[57] = unknown_pipeline::<0x1c8> as *const ();
    f[67] = unknown_pipeline::<0x218> as *const ();
    f[69] = object::ignore as *const ();
    f[74] = crate::resource::register_page_pool as *const ();
    f[75] = crate::resource::unregister_page_pool as *const ();
    f[76] = crate::resource::create_committed as *const ();
    f[81] = crate::frame::statistics as *const ();
    Table(f)
};

/// Create the direct device for a client whose process selected this host.
///
/// # Safety
/// The non-null arguments must point to the console ABI's creation parameters,
/// interface ID and writable interface pointer respectively.
pub unsafe extern "win64" fn create_device(
    adapter: *const std::ffi::c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null()) };
    }
    if !adapter.is_null() {
        return refused("explicit-console-adapter");
    }
    if parameters.is_null() || iid.is_null() {
        return object::E_INVALIDARG;
    }
    if !device::is_device(iid) {
        return object::answer(object::DEVICE, iid, None, out);
    }
    if unsafe { parameters.read() } != device::CHECKED_VERSION {
        return refused("console-device-version");
    }
    if !select_direct() {
        return refused("process-already-owns-reference-host");
    }
    if let Err(e) = runtime::start() {
        return refused(format!("device/{e}"));
    }
    // The launcher's played set asks for written-down lists for every run.
    if crate::list::thin::wanted() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            eprintln!(
                "VIctory direct Vulkan: VICTORY_THIN=1 is ignored: this host records lists through its own table"
            )
        });
    }
    if out.is_null() {
        return object::S_FALSE;
    }
    device::direct_version(unsafe { &*iid });

    object::answer(
        object::DEVICE,
        iid,
        Some((&raw const device::VULKAN_DEVICE).cast()),
        out,
    )
}

/// Capability probe for synthetic differential clients.
pub fn reference_available() -> bool {
    use windows::Win32::Graphics::{
        Direct3D::D3D_FEATURE_LEVEL_12_0,
        Direct3D12::{D3D12CreateDevice, ID3D12Device},
    };
    let mut device: Option<ID3D12Device> = None;
    !active()
        && unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_ok()
        && device.is_some()
}

type Present = fn(u64, usize, Option<usize>, [u64; 2]) -> anyhow::Result<()>;
static PRESENT: OnceLock<Present> = OnceLock::new();
pub fn install_present(f: Present) -> bool {
    PRESENT.set(f).is_ok()
}
pub(crate) fn present(
    queue: u64,
    resource: usize,
    overlay: Option<usize>,
    tokens: [u64; 2],
) -> anyhow::Result<()> {
    if let Some(f) = PRESENT.get() {
        f(queue, resource, overlay, tokens)
    } else {
        anyhow::bail!("no present output installed")
    }
}

pub fn unsupported_export(name: &'static str) -> HRESULT {
    refused(name)
}

pub fn unknown_export(module: &str, name: &str) {
    refused(format!("export/{module}/{name}"));
}
