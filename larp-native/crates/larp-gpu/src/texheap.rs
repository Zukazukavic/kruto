//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of [`BLOCK`]
//! bytes in two pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A heap the allocator lets go (its last piece gone) is held a while
//! longer, its memory mapped (`crate::heaphold`, larp #1181). A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::ffi::c_void;
use once_cell::sync::OnceCell;

use crate::d3d12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FailedPlace {
    resource: *mut c_void,
    allocation: *mut c_void,
}

// The shim transfers one IUnknown reference per non-null output.
unsafe fn release_native(ptr: *mut c_void) {
    if !ptr.is_null() {
        crate::release_scope::com(unsafe { windows::core::IUnknown::from_raw(ptr) });
    }
}

unsafe extern "C" {
    fn larp_d3d12ma_create(device: *mut c_void, adapter: *mut c_void, block: u64, heaps: *mut *mut c_void, failed: *mut *mut c_void) -> HRESULT;
    fn larp_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
        heap: *mut *mut c_void,
        offset: *mut u64,
        failed: *mut FailedPlace,
        refuse_attach: i32,
    ) -> HRESULT;
    fn larp_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn larp_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
}

/// The size of a heap of the pools': textures of up to this are cut from
/// such heaps (the allocator's own default size for its heaps).
pub(crate) const BLOCK: u64 = 64 << 20;

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator(*mut c_void);
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceCell<Option<Allocator>> = OnceCell::new();

/// A speculative allocator or texture shares a successful initialization with
/// demand. Only demand may cache a permanent failure (`get_or_init`).
pub(crate) fn prepare<T>(cell: &OnceCell<Option<T>>, make: impl FnOnce() -> Option<T>) -> Option<&T> {
    cell.get_or_try_init(|| make().map(Some).ok_or(())).ok()?.as_ref()
}

/// Do not enter the ordinary texture path until the shared allocator is ready:
/// on a cold start *it* caches demand failure, independently of Hosted.
pub(crate) fn prepare_allocator(host: &crate::host::Host) -> Option<()> {
    prepare(&ALLOCATOR, || make_allocator(host)).map(|_| ())
}

fn make_allocator(host: &crate::host::Host) -> Option<Allocator> {
    // SAFETY: plain queries and object creation; the allocator
    // holds the device and the adapter it is given.
    let made = unsafe {
        (|| -> windows::core::Result<Allocator> {
            let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
            let mut allocator = std::ptr::null_mut();
            let mut failed = [std::ptr::null_mut(); 4];
            let hr = larp_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), BLOCK, &mut allocator, failed.as_mut_ptr());
            for owner in failed { release_native(owner); } // pools before allocator
            hr.ok()?;
            Ok(Allocator(allocator))
        })()
    };
    match made {
        Ok(allocator) => {
            tracing::info!(
                "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                 layer's pools, a heap made while the card's budget allows",
                BLOCK >> 20
            );
            Some(allocator)
        }
        Err(e) => {
            tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
            None
        }
    }
}

// The shim returns the successful placement's size (including a retry at
// default alignment). Never round a small placement up to a 64 KiB page.
fn placement_size(bytes: u64, query: impl FnOnce() -> u64) -> Option<u64> {
    let valid = |n: &u64| *n != 0 && *n != u64::MAX;
    Some(bytes).filter(valid).or_else(|| Some(query()).filter(valid))
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<(ID3D12Resource, u64)> {
    place(host, desc, state, false, |_| {})
}

#[track_caller]
fn place(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    refuse_attach: bool,
    mut observe_failure: impl FnMut(&ID3D12Resource),
) -> Option<(ID3D12Resource, u64)> {
    let allocator = ALLOCATOR.get_or_init(|| make_allocator(host)).as_ref()?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved, mut heap, mut offset) = (0u64, 0u32, 0u64, std::ptr::null_mut(), 0u64);
    let grow = crate::cardmem::may_grow(BLOCK);
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let mut failed = [FailedPlace::default(); 2];
    let made = unsafe {
        larp_d3d12ma_texture(
            allocator.0,
            host.device.as_raw(),
            desc,
            state.0,
            grow.into(),
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
            &mut heap,
            &mut offset,
            failed.as_mut_ptr(),
            refuse_attach.into(),
        )
    };
    for attempt in failed {
        // The failed attachment did not transfer ownership to the resource.
        // Enqueue in dependency order; the allocation still backs the image.
        if !attempt.resource.is_null() {
            let resource = unsafe { ID3D12Resource::from_raw(attempt.resource) };
            observe_failure(&resource);
            drop(resource);
        }
        unsafe { release_native(attempt.allocation) };
    }
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    match how & 3 {
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    // SAFETY: a reference the call gave us.
    let texture = unsafe { ID3D12Resource::from_raw(texture) };
    // SAFETY: query only a live resource, using its actual alignment.
    let bytes = placement_size(bytes, || unsafe {
        host.device.GetResourceAllocationInfo(0, &[texture.GetDesc()]).SizeInBytes
    })?;
    crate::made::at("texture placed in a heap", bytes);
    // Its heap, held a while once the allocator lets it go (larp #1181): a
    // heap of the pools, or one of its own (the texture's size).
    crate::lifetime::backing::allocate(&texture, heap as usize, offset, bytes, if how & 3 == 2 { bytes } else { BLOCK });
    crate::heaphold::placed(heap, if how & 3 == 2 { bytes } else { BLOCK });
    if crate::heaphold::tracing() {
        // SAFETY: the caller's whole description.
        crate::heaphold::trace_placed(heap, &texture, offset, bytes, unsafe { &*desc });
    }
    Some((texture, bytes))
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { larp_d3d12ma_bytes(allocator.0, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        larp_d3d12ma_blocks(allocator.0, &mut count, &mut pooled);
        larp_d3d12ma_bytes(allocator.0, &mut all, &mut taken);
    }
    Some([count, pooled, all])
}

/// D3D12 Memory Allocator on the host device (stage 1 review: no counterpart in the older
/// renderer; built against vkd3d-proton's headers): its `Init` on the device and the adapter,
/// a texture placed in each of the layer's three pools, one of them written and read back
/// through the card, and each piece given back when the host destroys its texture (vkd3d-proton
/// releases the `D3D12MA::Allocation` held as the texture's private data).
#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
mod tests {
    use crate::d3d12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

    use windows::core::Interface;

    use crate::gputest::{self, buffer, check, fill, finish, queue, transition, words};

    #[test]
    fn speculative_allocator_failure_leaves_demand_initialization_available() {
        let cell = super::OnceCell::new();
        assert_eq!(super::prepare(&cell, || None), None);
        assert_eq!(cell.get_or_init(|| Some(7)), &Some(7));
        assert_eq!(super::prepare(&cell, || panic!("already initialized")), Some(&7));

        let failed = super::OnceCell::<Option<u8>>::new();
        failed.get_or_init(|| None);
        assert_eq!(super::prepare(&failed, || panic!("demand failure is sticky")), None);
    }

    #[test]
    fn placement_size_uses_the_selected_alignment_and_only_queries_invalid_sizes() {
        for size in [4096, 16384, 65536, 4 << 20] {
            assert_eq!(super::placement_size(size, || panic!("redundant query")), Some(size));
        }
        for invalid in [0, u64::MAX] {
            assert_eq!(super::placement_size(invalid, || 4096), Some(4096));
            assert_eq!(super::placement_size(invalid, || invalid), None);
        }
    }

    fn desc(width: u64, height: u32, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: flags,
            ..Default::default()
        }
    }

    #[test]
    #[ignore = "requires placed D3D12 resources"]
    fn device_outer_unlock_failed_placed_attachment() {
        let gpu = gputest::gpu();
        let before = super::bytes().map_or(0, |b| b[1]);
        let (tx, rx) = std::sync::mpsc::channel();
        let q = crate::queue::split_tests::PresentQueue::new();
        q.during_turn(|| {
            let result = super::place(gpu.host, &desc(256, 256, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET),
                D3D12_RESOURCE_STATE_RENDER_TARGET, true, |resource| {
                    let tx = tx.clone();
                    assert!(crate::host::on_destroy(resource, move || {
                        let _ = tx.send(super::bytes().unwrap()[1]);
                    }));
                });
            assert!(result.is_none());
            assert!(rx.try_recv().is_err());
        });
        assert!(rx.try_recv().unwrap() > before, "allocation must outlive the resource");
        assert_eq!(super::bytes().unwrap()[1], before);
    }

    #[test]
    #[ignore = "needs the card: run under the GPU lock, --no-default-features (gputest.rs)"]
    fn device_d3d12ma_places_textures_and_takes_their_pieces_back() {
        let gpu = gputest::gpu();
        let (host, device) = (gpu.host, gpu.device());
        let taken_before = super::bytes().map_or(0, |[_, taken]| taken);
        // Small enough for 4 KiB placement where the host allows it (pool 2), larger (pool 0),
        // and a target (pool 1).
        let small_desc = desc(64, 64, D3D12_RESOURCE_FLAG_NONE);
        let (small, small_bytes) = super::texture(host, &small_desc, D3D12_RESOURCE_STATE_COPY_DEST).expect("a small texture placed");
        assert!(super::ALLOCATOR.get().is_some_and(Option::is_some), "D3D12 Memory Allocator's Init failed");
        let (large, large_bytes) = super::texture(host, &desc(1024, 1024, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COMMON)
            .expect("a large texture placed");
        let (target, target_bytes) = super::texture(
            host,
            &desc(256, 256, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET),
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        )
        .expect("a target placed");
        for (resource, bytes) in [(&small, small_bytes), (&large, large_bytes), (&target, target_bytes)] {
            // SAFETY: compare the returned charge with the live resource's final description.
            assert_eq!(bytes, unsafe { device.GetResourceAllocationInfo(0, &[resource.GetDesc()]).SizeInBytes });
        }
        check("three textures placed");
        let [heaps, taken] = super::bytes().expect("the allocator's counts");
        let [blocks, pooled, all] = super::blocks().expect("the pools' heaps");
        eprintln!(
            "device test: D3D12MA holds {} MB in heaps, {} KB in pieces taken; the pools: {blocks} heaps of {} MB, {} \
             MB in all heaps",
            heaps >> 20,
            taken >> 10,
            pooled >> 20,
            all >> 20
        );
        // 64 KiB at least for the small one, 4 MiB for the large one, 256 KiB for the target.
        assert!(taken >= taken_before + (4 << 20) + (256 << 10) + (16 << 10), "pieces taken: {taken}");
        assert!(blocks >= 3 && pooled >= 3 * super::BLOCK, "a heap in each pool: {blocks} heaps, {pooled} bytes");

        // The small texture holds what is copied into it: words in, through the card, out again.
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        // SAFETY: out pointers of ours for one subresource.
        unsafe { device.GetCopyableFootprints(&small_desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total)) };
        assert_eq!(footprint.Footprint.RowPitch, 256);
        let pattern: Vec<u32> = (0..64 * 64).map(|i| 0x9E37_79B9u32.wrapping_mul(i + 1)).collect();
        let up = buffer(device, D3D12_HEAP_TYPE_UPLOAD, total, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
        fill(&up, &pattern);
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, total, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let direct = queue(device, D3D12_COMMAND_LIST_TYPE_DIRECT);
        // SAFETY: plain recording on objects that live until `finish` returns; the copy
        // locations borrow their resources.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let at = |buffer: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            let whole = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&small),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&whole, 0, 0, 0, &at(&up), None);
            list.ResourceBarrier(&[transition(&small, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyTextureRegion(&at(&back), 0, 0, 0, &whole, None);
            list.Close().unwrap();
            direct.ExecuteCommandLists(crate::d3d12::borrow_slice(&[Some(list.cast().unwrap())]));
            finish(device, &direct, "a copy into the placed texture and back");
        }
        assert!(words(&back, pattern.len()) == pattern, "the placed texture did not hold what was copied into it");

        // Destroyed: the pieces go back to the allocator (vkd3d-proton releases them with the
        // textures' private data).
        drop((small, large, target));
        let given_back = std::time::Instant::now();
        let left = loop {
            let [_, now] = super::bytes().unwrap();
            if now == taken_before || given_back.elapsed() > std::time::Duration::from_secs(2) {
                break now;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(left, taken_before, "pieces not given back when their textures were destroyed");
        check("the placed textures' destruction");
    }
}
