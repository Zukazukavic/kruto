//! Imports of the title's own libraries bound to forwarders, through the loader's import hook
//! (`nativ64::import_hook`), for larp's import hooks (`LA/run.rs` `bvh_builder`, `dlss`).
//!
//! larp rewrites a bound import slot once its detours are in (`hook_import`); nativ64 asks the
//! import hook while it binds imports, before the patch provider runs, so the hook cannot know
//! yet whether the detours went in (seam spec 3.5). So each import is bound to a forwarder that
//! keeps the address it resolved to and calls it, until the provider arms the forwarders of its
//! set: from then on they call larp-gpu instead. Unarmed, a forwarder changes nothing.
//!
//! - The ray-tracing structure builder (`XboxBvhBuilder.dll`): its four methods (prebuild info,
//!   batched build, batched rehydrate, copy) go to `larp_gpu::bvh` once [`arm_builder`] is
//!   called with the two structure-memory detours in place (`hooks::bvh_memory`), as larp
//!   does: all four imports and both detours, or none.
//! - The upscaler (`amd_fidelityfx_loader_xbox.dll`): its four functions go to
//!   `larp_gpu::dlss` once the providers and all upscaler detours are ready. Bound only when the upscaler is wanted
//!   (`LARP_UPSCALER`, which `preinit` sets to `off` by default).
//!
//! Only for the main image's imports
//! (larp hooks the executable's slots only), and only for exports of a DLL the package ships.
//! An original is always a title address called with the Windows convention, never one of our
//! functions.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};

use nativ64::import_hook::{Hook, Import};

/// The builder library, as `nativ64::normalize_module` writes it.
pub const BUILDER_DLL: &str = "xboxbvhbuilder";

/// The builder's four methods, by the start of their decorated names (larp matches the rest
/// loosely too): prebuild info, batched build, batched rehydrate, copy.
pub const BUILDER: [&str; 4] = [
    "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@",
    "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@",
    "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@",
    "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@",
];

/// The upscaler's library, as `nativ64::normalize_module` writes it.
pub const UPSCALER_DLL: &str = "amd_fidelityfx_loader_xbox";

/// The upscaler's four functions.
pub const UPSCALER: [&str; 4] = ["ffxCreateContext", "ffxDestroyContext", "ffxDispatch", "ffxQuery"];

/// What each builder import resolved to (0: not bound yet), by [`BUILDER`]'s order.
static BUILDER_ORIGINAL: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
/// The builder's forwarders call larp-gpu ([`arm_builder`]).
static BUILDER_ARMED: AtomicBool = AtomicBool::new(false);
static UPSCALER_ORIGINAL: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static UPSCALER_ARMED: AtomicBool = AtomicBool::new(false);

pub(crate) fn missing_upscaler_import() -> Option<&'static str> {
    UPSCALER_ORIGINAL.iter().position(|o| o.load(Acquire) == 0).map(|i| UPSCALER[i])
}

/// The installer has checked all imports, prepared the selected provider and placed every
/// detour. The forwarders and mode/size overrides all observe this one publication.
pub(crate) fn arm_upscaler() -> Result<(), &'static str> {
    // SAFETY: activate checked that all four slots were bound. These are the title's
    // Win64 entry points in UPSCALER order, not the stubs we returned to the loader.
    let originals = unsafe {
        larp_gpu::dlss::Originals {
            create: original(&UPSCALER_ORIGINAL[0]),
            destroy: original(&UPSCALER_ORIGINAL[1]),
            dispatch: original(&UPSCALER_ORIGINAL[2]),
            query: original(&UPSCALER_ORIGINAL[3]),
        }
    };
    larp_gpu::dlss::register_originals(originals)?;
    UPSCALER_ARMED.store(true, Release);
    Ok(())
}

pub(crate) fn upscaler_wanted() -> bool {
    // Also default off for a provider used without the runner's preinit.
    std::env::var_os("LARP_UPSCALER").is_some() && larp_gpu::dlss::wanted()
}

/// The hook `nativ64-run` gives the loader.
pub fn hook() -> Hook {
    Hook::new(bound)
}

/// The forwarder's address for `import`, if it is one of the imports forwarded here; the
/// address it resolved to is kept for the forwarder.
pub fn bound(import: &Import) -> Option<u64> {
    if !import.from_package || !import.importer.is_empty() || import.address == 0 {
        return None;
    }
    let module = nativ64::normalize_module(import.module);
    let (originals, forwarders, i) = if module == BUILDER_DLL {
        let i = BUILDER.iter().position(|p| import.name.starts_with(p))?;
        (&BUILDER_ORIGINAL, builder_forwarders(), i)
    } else if module == UPSCALER_DLL && upscaler_wanted() {
        let i = UPSCALER.iter().position(|n| import.name == *n)?;
        (&UPSCALER_ORIGINAL, upscaler_forwarders(), i)
    } else {
        return None;
    };
    originals[i].store(import.address as usize, Release);
    Some(forwarders[i] as u64)
}

/// Whether the builder's forwarders call larp-gpu.
pub fn builder_armed() -> bool {
    BUILDER_ARMED.load(Acquire)
}

/// Whether the upscaler's forwarders call larp-gpu.
pub fn upscaler_armed() -> bool {
    UPSCALER_ARMED.load(Acquire)
}

/// For the provider, once `hooks::bvh_memory` ran (`detoured`: it placed both structure-memory
/// detours): if all four builder imports were bound to forwarders, larp-gpu is told the
/// prebuild's own (`bvh::now_hooked`, called where the host has no ray tracing) and the
/// forwarders call it from now on. Else nothing changes and the error says why (larp's
/// warnings, `LA/run.rs:252,256`). Before the title runs.
pub fn arm_builder(detoured: bool) -> Result<(), String> {
    if let Some(i) = BUILDER_ORIGINAL.iter().position(|o| o.load(Acquire) == 0) {
        return Err(format!(
            "none for the ray-tracing structure builder: no bound import {}",
            BUILDER[i]
        ));
    }
    if !detoured {
        return Err(
            "none for the ray-tracing structure builder: its structure memory's functions are not detoured".into(),
        );
    }
    larp_gpu::bvh::now_hooked(BUILDER_ORIGINAL[0].load(Acquire));
    BUILDER_ARMED.store(true, Release);
    Ok(())
}

/// The original at `slot` as a function of type `F` (an `extern "win64"` pointer).
///
/// # Safety
/// `F` is the type of the function the slot's import resolved to, and the slot was bound.
unsafe fn original<F: Copy>(slot: &AtomicUsize) -> F {
    let at = slot.load(Acquire);
    debug_assert!(at != 0, "a forwarder ran before its import was bound");
    // SAFETY: the caller's; a pointer-sized function pointer from a non-null address.
    unsafe { std::mem::transmute_copy(&at) }
}

// ---- the builder's forwarders ----

type Prebuild = extern "win64" fn(usize, *const u8, *const u8, *mut u8);
type Build = extern "win64" fn(usize, usize, u32, *const u8);
type Rehydrate = extern "win64" fn(usize, usize, u32, *const u8, *const u64) -> i32;
type CopyStructure = extern "win64" fn(usize, usize, u64, u64, u32);

/// The builder's forwarders, by [`BUILDER`]'s order.
pub fn builder_forwarders() -> [usize; 4] {
    [
        prebuild as Prebuild as usize,
        build as Build as usize,
        rehydrate as Rehydrate as usize,
        copy as CopyStructure as usize,
    ]
}

extern "win64" fn prebuild(this: usize, inputs: *const u8, stream: *const u8, info: *mut u8) {
    if builder_armed() {
        return larp_gpu::bvh::prebuild(this, inputs, stream, info);
    }
    // SAFETY: the slot this forwarder was bound for, the method's own signature.
    let original: Prebuild = unsafe { original(&BUILDER_ORIGINAL[0]) };
    original(this, inputs, stream, info)
}

extern "win64" fn build(this: usize, list: usize, count: u32, descs: *const u8) {
    if builder_armed() {
        return larp_gpu::bvh::build(this, list, count, descs);
    }
    // SAFETY: as `prebuild`.
    let original: Build = unsafe { original(&BUILDER_ORIGINAL[1]) };
    original(this, list, count, descs)
}

extern "win64" fn rehydrate(this: usize, list: usize, count: u32, descs: *const u8, cpu: *const u64) -> i32 {
    if builder_armed() {
        return larp_gpu::bvh::rehydrate(this, list, count, descs, cpu);
    }
    // SAFETY: as `prebuild`.
    let original: Rehydrate = unsafe { original(&BUILDER_ORIGINAL[2]) };
    original(this, list, count, descs, cpu)
}

extern "win64" fn copy(this: usize, list: usize, dest: u64, source: u64, mode: u32) {
    if builder_armed() {
        return larp_gpu::bvh::copy(this, list, dest, source, mode);
    }
    // SAFETY: as `prebuild`.
    let original: CopyStructure = unsafe { original(&BUILDER_ORIGINAL[3]) };
    original(this, list, dest, source, mode)
}

// ---- the upscaler's forwarders ----

type CreateContext = extern "win64" fn(*mut *mut c_void, *const u8, *const c_void) -> u32;
type DestroyContext = extern "win64" fn(*mut *mut c_void, *const c_void) -> u32;
type Dispatch = extern "win64" fn(*mut *mut c_void, *const u8) -> u32;
type Query = extern "win64" fn(*mut *mut c_void, *mut u8) -> u32;

/// The upscaler's forwarders, by [`UPSCALER`]'s order.
pub fn upscaler_forwarders() -> [usize; 4] {
    [
        create_context as CreateContext as usize,
        destroy_context as DestroyContext as usize,
        dispatch as Dispatch as usize,
        query as Query as usize,
    ]
}

extern "win64" fn create_context(context: *mut *mut c_void, desc: *const u8, alloc: *const c_void) -> u32 {
    if upscaler_armed() {
        return larp_gpu::dlss::create_context(context, desc, alloc);
    }
    // SAFETY: as `prebuild`.
    let original: CreateContext = unsafe { original(&UPSCALER_ORIGINAL[0]) };
    original(context, desc, alloc)
}

extern "win64" fn destroy_context(context: *mut *mut c_void, alloc: *const c_void) -> u32 {
    if upscaler_armed() {
        return larp_gpu::dlss::destroy_context(context, alloc);
    }
    // SAFETY: as `prebuild`.
    let original: DestroyContext = unsafe { original(&UPSCALER_ORIGINAL[1]) };
    original(context, alloc)
}

static DISPATCHES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn report_upscaler() {
    if upscaler_wanted() {
        tracing::info!(dispatches = DISPATCHES.load(Relaxed), "upscaler: observed ffxDispatch calls this session");
    }
}

extern "win64" fn dispatch(context: *mut *mut c_void, desc: *const u8) -> u32 {
    let armed = upscaler_armed();
    let n = DISPATCHES.fetch_add(1, Relaxed) + 1;
    // ffxDispatch can carry other descriptor types. Only the upscale descriptor has
    // these sizes (the same guest ABI read by larp_gpu::dlss::dispatch).
    let sizes = if (n == 1 || n % 256 == 0) && !desc.is_null() {
        // SAFETY: the title supplies a FidelityFX descriptor of the type in its header.
        unsafe { (desc.cast::<u64>().read_unaligned() == 0x0001_0001)
            .then(|| desc.add(0x178).cast::<[u32; 4]>().read_unaligned()) }
    } else { None };
    let code = if armed {
        larp_gpu::dlss::dispatch(context, desc)
    } else {
        // SAFETY: as `prebuild`.
        let original: Dispatch = unsafe { original(&UPSCALER_ORIGINAL[2]) };
        original(context, desc)
    };
    if let Some([rw, rh, ow, oh]) = sizes {
        tracing::info!(dispatches = n, owner = if armed { "larp" } else { "title" }, code,
            render = %format_args!("{rw}x{rh}"), output = %format_args!("{ow}x{oh}"), "upscaler: ffxDispatch");
    }
    code
}

extern "win64" fn query(context: *mut *mut c_void, desc: *mut u8) -> u32 {
    if upscaler_armed() {
        return larp_gpu::dlss::query(context, desc);
    }
    // SAFETY: as `prebuild`.
    let original: Query = unsafe { original(&UPSCALER_ORIGINAL[3]) };
    original(context, desc)
}
