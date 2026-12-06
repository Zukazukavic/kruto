//! The wrappers of the title's builder library for hardware ray tracing
//! (`VICTORY_NATIVE_RT=1`; off by default): the batched build, the copy and
//! the batched rehydrate. Each calls the builder's own method with the
//! title's arguments, changes nothing of what it runs or returns, and hands
//! a captured copy of the call to the sidecar ([`super::Captured`]).
//!
//! The title's main image imports the methods from `XboxBvhBuilder.dll` by
//! name; the runtime asks [`super::hook`] while it binds them. Unset or
//! `0`: nothing is bound here and nothing here runs.
//!
//! From foxhound PR #40 (47deda8, commit 339f843 by Dastano):
//! `victory-hle/src/modules/bvh_builder.rs`, there from
//! aleksesipenko/VIctory-RTX 32a6462, export names and x64 signatures
//! adapted from maren-halv/VIctory-DXR @ e1740b3 (both GPL-3.0). Upstream
//! takes the exports from the loaded library and checks all seven before
//! any title code runs; here the runtime's import hook offers each import
//! as it is bound, so a method the title does not import is never wrapped
//! and nothing is checked up front.

use super::{GuestBatchedDesc2, GuestBuildAsDesc};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const SYM_BUILD_BATCHED_2X: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z";
const SYM_COPY: &str = "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@_K1W4D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE@@@Z";
const SYM_REHYDRATE_BATCHED_2X: &str = "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@PEB_K@Z";

/// The builder's methods that get a wrapper here (the title's import
/// names): the batched build, the copy, the batched rehydrate.
pub const WRAPPED: [&str; 3] = [SYM_BUILD_BATCHED_2X, SYM_COPY, SYM_REHYDRATE_BATCHED_2X];

type FnBuildBatched2X = unsafe extern "win64" fn(*mut c_void, *const c_void, u32, *const GuestBatchedDesc2);
type FnCopy = unsafe extern "win64" fn(*mut c_void, *const c_void, u64, u64, u32);
type FnRehydrateBatched2X = unsafe extern "win64" fn(*mut c_void, *const c_void, u32, *const GuestBuildAsDesc, *const u64) -> i32;

/// The builder's own methods (or whatever the wrapper stands in front of).
static REAL: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
const BUILD: usize = 0;
const COPY: usize = 1;
const REHYDRATE: usize = 2;

unsafe extern "win64" fn build(this: *mut c_void, list: *const c_void, count: u32, descs: *const GuestBatchedDesc2) {
    let batch = super::capture_build(count, descs);
    let real = REAL[BUILD].load(Relaxed);
    if real != 0 {
        // SAFETY: the method the title imported, with the title's arguments.
        unsafe { std::mem::transmute::<usize, FnBuildBatched2X>(real)(this, list, count, descs) };
    }
    // SAFETY: the list the title records into, as it passed it.
    unsafe { batch.enqueue(list) };
}

unsafe extern "win64" fn copy(this: *mut c_void, list: *const c_void, dst: u64, src: u64, mode: u32) {
    let real = REAL[COPY].load(Relaxed);
    if real != 0 {
        // SAFETY: as above. Only COMPACT has an effect in the console DLL.
        unsafe { std::mem::transmute::<usize, FnCopy>(real)(this, list, dst, src, mode) };
    }
    // SAFETY: as above.
    unsafe { super::Captured::copy(dst, src, mode).enqueue(list) };
}

unsafe extern "win64" fn rehydrate(
    this: *mut c_void,
    list: *const c_void,
    count: u32,
    descs: *const GuestBuildAsDesc,
    extra: *const u64,
) -> i32 {
    let mut batch = super::capture_rehydrate(count, descs, extra);
    let real = REAL[REHYDRATE].load(Relaxed);
    // The real DLL validates the whole batch; its HRESULT belongs to the caller.
    let hr = if real != 0 {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, FnRehydrateBatched2X>(real)(this, list, count, descs, extra) }
    } else {
        0
    };
    if hr < 0 {
        tracing::warn!(target: "victory_gpu::host", count, hresult = format_args!("{:#010x}", hr as u32), "native RT rehydrate rejected by title DLL");
    }
    batch.rehydrated(hr);
    // SAFETY: as above.
    unsafe { batch.enqueue(list) };
    hr
}

fn wrapper_of(symbol: &str) -> Option<(usize, usize)> {
    match symbol {
        SYM_BUILD_BATCHED_2X => Some((BUILD, build as *const () as usize)),
        SYM_COPY => Some((COPY, copy as *const () as usize)),
        SYM_REHYDRATE_BATCHED_2X => Some((REHYDRATE, rehydrate as *const () as usize)),
        _ => None,
    }
}

/// [`hook`] for this value of the switch.
fn hook_as(on: bool, symbol: &str, real: usize) -> Option<usize> {
    if !on {
        return None;
    }
    let (which, wrapper) = wrapper_of(symbol)?;
    REAL[which].store(real, Relaxed);
    Some(wrapper)
}

/// The address to bind instead of the builder's own method `real`, when
/// hardware ray tracing is asked for and `symbol` is one of [`WRAPPED`].
/// `None`: bind `real`.
pub(super) fn hook(symbol: &str, real: usize) -> Option<usize> {
    hook_as(super::requested(), symbol, real)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static SEEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

    unsafe extern "win64" fn real_build(this: *mut c_void, list: *const c_void, count: u32, descs: *const GuestBatchedDesc2) {
        SEEN[BUILD].store(this as u64 ^ list as u64 ^ u64::from(count) ^ descs as u64, Relaxed);
    }
    unsafe extern "win64" fn real_copy(this: *mut c_void, list: *const c_void, dst: u64, src: u64, mode: u32) {
        SEEN[COPY].store(this as u64 ^ list as u64 ^ dst ^ src ^ u64::from(mode), Relaxed);
    }
    unsafe extern "win64" fn real_rehydrate(
        this: *mut c_void,
        list: *const c_void,
        count: u32,
        descs: *const GuestBuildAsDesc,
        extra: *const u64,
    ) -> i32 {
        SEEN[REHYDRATE].store(this as u64 ^ list as u64 ^ u64::from(count) ^ descs as u64 ^ extra as u64, Relaxed);
        -0x7ff8_ffa9 // E_INVALIDARG: the caller's to see
    }

    /// Off, nothing is bound. On, the three methods get three wrappers,
    /// any other export none; each wrapper calls the builder's own method
    /// with the title's arguments and returns what it returned.
    #[test]
    fn the_three_methods_are_wrapped_only_when_asked_and_pass_the_call_on() {
        for name in WRAPPED {
            assert_eq!(hook_as(false, name, 0x1234), None);
        }
        assert_eq!(hook_as(true, "??1XboxBvhBuilder@@QEAA@XZ", 0x1234), None);
        let b = hook_as(true, WRAPPED[0], real_build as *const () as usize).unwrap();
        let c = hook_as(true, WRAPPED[1], real_copy as *const () as usize).unwrap();
        let r = hook_as(true, WRAPPED[2], real_rehydrate as *const () as usize).unwrap();
        assert!(b != c && c != r && b != r);
        assert!(b != real_build as *const () as usize);
        // SAFETY: the wrappers' signatures. No batch: counts of 0, a null list.
        unsafe {
            let (this, list) = (0x10 as *mut c_void, std::ptr::null::<c_void>());
            std::mem::transmute::<usize, FnBuildBatched2X>(b)(this, list, 0, std::ptr::null());
            assert_eq!(SEEN[BUILD].load(Relaxed), 0x10);
            std::mem::transmute::<usize, FnCopy>(c)(this, list, 0x4000, 0x8000, 1);
            assert_eq!(SEEN[COPY].load(Relaxed), 0x10 ^ 0x4000 ^ 0x8000 ^ 1);
            let hr = std::mem::transmute::<usize, FnRehydrateBatched2X>(r)(this, list, 0, std::ptr::null(), std::ptr::null());
            assert_eq!(hr, -0x7ff8_ffa9);
            assert_eq!(SEEN[REHYDRATE].load(Relaxed), 0x10);
        }
    }
}
