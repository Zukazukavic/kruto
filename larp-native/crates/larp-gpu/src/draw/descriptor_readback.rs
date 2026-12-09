//! A table entry captured by `view_entry` (not a shader-computed heap index).
//! The guest rewrites the very same descriptor handle between Close and Execute.
use super::*;
use crate::{barriers, descriptor, gputest, list::TestList, queue::split_tests::Target};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_UINT, DXGI_SAMPLE_DESC};

const A: u32 = 17;
const B: u32 = 93;

fn read_after_replace(gpu: &gputest::Gpu, a: Target, b: Target, buffer: bool) {
    let mut records = [0u64; 32 * 4];
    let heap = descriptor::test_view_heap_at(records.as_mut_ptr() as u64);
    let arena = heap.host_owner().unwrap();
    let key = HeapKey {
        at: std::ptr::from_ref(&*heap) as usize,
        generation: arena.generation(),
    };
    let handle = heap.handle(1).unwrap();
    // One typed element at word 16, not the guard value at the base.
    let srv = [
        DXGI_FORMAT_R32_UINT.0 as u32,
        1,
        0x1688,
        0,
        16,
        0,
        1,
        0,
        0,
        0,
    ];
    let publish = |target: &Target| {
        descriptor::create_srv(
            std::ptr::null(),
            target.0,
            if buffer { &srv } else { std::ptr::null() },
            handle,
        );
        // Mirrored buffers are materialized at bind, not necessarily at write.
        assert!(arena.mirror(1, handle, true).is_some() && arena.keeps(1));
    };
    let declaration = if buffer {
        "Buffer<uint> src;"
    } else {
        "Texture2D<uint> src;"
    };
    let load = if buffer {
        "src[0]"
    } else {
        "src.Load(int3(0,0,0))"
    };
    let shader = format!(
        r#"{declaration}
        RWByteAddressBuffer dst : register(u0);
        [RootSignature("DescriptorTable(SRV(t0)), UAV(u0)")]
        [numthreads(1,1,1)] void main() {{ dst.Store(0, {load}); }}"#
    );
    let (root, pso) = gputest::compute(gpu.device(), &shader);
    let record = |target: &Target| {
        let output = gputest::buffer(
            gpu.device(),
            D3D12_HEAP_TYPE_DEFAULT,
            4,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        let back = gputest::buffer(
            gpu.device(),
            D3D12_HEAP_TYPE_READBACK,
            4,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let guest = TestList::new();
        let mut captured = None;
        crate::list::with_state(guest.0, |list, state| {
            let index = state
                .view_entry(list, arena, key, handle, ResourceType::Srv)
                .unwrap();
            captured = Some(index);
            let (read, restore) = if buffer {
                Default::default()
            } else {
                barriers::bracket(
                    &crate::resource::host_copy(target.0).unwrap(),
                    barriers::ACCESS_SHADER_RESOURCE,
                )
            };
            barriers::record_textures(&list.list, &read);
            // SAFETY: the capture path owns the input slot; the caller retains
            // both output buffers and the pipeline until synchronous execution.
            unsafe {
                list.list.SetPipelineState(&pso);
                list.list.SetDescriptorHeaps(crate::d3d12::borrow_slice(&[Some(arena.heap.clone())]));
                list.list.SetComputeRootSignature(&root);
                list.list
                    .SetComputeRootDescriptorTable(0, arena.gpu_handle(index));
                list.list
                    .SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
                list.list.Dispatch(1, 1, 1);
                list.list.ResourceBarrier(&[gputest::transition(
                    &output,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.list.CopyBufferRegion(&back, 0, &output, 0, 4);
            }
            barriers::record_textures(&list.list, &restore);
        });
        guest.close();
        (guest, captured.unwrap(), back, output)
    };

    let ticket = crate::resource::Ticket::at(a.0 as usize).unwrap();
    publish(&a);
    let (old, old_index, old_back, _old_output) = record(&a);
    publish(&b);
    drop(a);
    assert!(
        ticket.acquire().is_none(),
        "a title reference to A survived replacement"
    );
    let (new, new_index, new_back, _new_output) = record(&b);
    assert_ne!(
        old_index, new_index,
        "replacement reused the closed list's physical slot"
    );
    assert!(
        arena.keeps(old_index),
        "closed list no longer owns its descriptor"
    );
    gpu.host.execute(&old.parts());
    gpu.host.execute(&new.parts());
    gputest::check("captured descriptors after title-slot replacement");
    assert_eq!(
        (
            gputest::words(&old_back, 1)[0],
            gputest::words(&new_back, 1)[0]
        ),
        (A, B)
    );
    drop(old);
    assert!(!arena.keeps(old_index) && arena.keeps(new_index));
}

#[test]
#[ignore = "needs the selected card: texture descriptor readback"]
fn device_descriptor_readback_texture_after_replace() {
    let gpu = gputest::gpu();
    let (a, b) = (
        Target::of(DXGI_FORMAT_R32_UINT),
        Target::of(DXGI_FORMAT_R32_UINT),
    );
    let init = gpu.host.new_list().unwrap();
    a.clear(&init, [A as f32; 4]);
    b.clear(&init, [B as f32; 4]);
    init.close();
    gpu.host.execute(&[&init]);
    drop(init);
    read_after_replace(&gpu, a, b, false);
}

#[test]
#[ignore = "needs the selected card: typed suballocation descriptor readback"]
fn device_descriptor_readback_buffer_after_replace() {
    let gpu = gputest::gpu();
    // Sibling guest buffer objects in a single CPU allocation. Releasing the
    // object unregisters its shadow; the title bytes remain valid for a
    // recorded deferred upload, independently of any host descriptor owner.
    let mut memory = [0xccccccccu32; 512];
    let (lo, hi) = memory.split_at_mut(256);
    let at = |words: &mut [u32], value| {
        words[16] = value;
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: std::mem::size_of_val(words) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut this = std::ptr::null();
        assert_eq!(
            crate::resource::create_at_address(
                std::ptr::null(),
                words.as_mut_ptr() as u64,
                (&raw const desc).cast(),
                0,
                std::ptr::null(),
                &crate::resource::PAGEABLE_IIDS[0],
                &mut this
            ),
            crate::object::S_OK
        );
        Target(this)
    };
    read_after_replace(&gpu, at(lo, A), at(hi, B), true);
}
