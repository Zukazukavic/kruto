use super::*;

#[test]
fn scratch_table_null_tail_stops_before_next_allocation() {
    use std::mem::MaybeUninit;
    for (n, padded) in [(0, 64), (1, 64), (63, 64), (64, 64), (65, 128)] {
        assert_eq!(padded_table_words(n), Some(padded));
        let mut words = vec![MaybeUninit::new(37); padded + 1];
        null_table_tail(&mut words[..padded], n, 91);
        for (i, word) in words.iter().enumerate() {
            // SAFETY: all words were initialized before the fill.
            assert_eq!(
                unsafe { word.assume_init() },
                if (n..padded).contains(&i) { 91 } else { 37 }
            );
        }
    }
}

#[test]
fn cbv_requires_nonzero_aligned_host_va() {
    assert!(valid_cbv_va(&0x10100));
    assert!(!valid_cbv_va(&0));
    assert!(!valid_cbv_va(&0x10010));
}

#[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs the card: graphics and compute root CBV readback"]
fn device_root_cbv_replaces_previous_data() {
    use crate::{gputest, hostmem::Pool};
    const DATA: u32 = 0x1234_abcd;
    let gpu = gputest::gpu();
    let (source, src) = gpu.host.shared_buffer(Pool::Bind, 256).unwrap();
    let (output, dst) = gpu.host.shared_buffer(Pool::Bind, 24).unwrap();
    let queue = gputest::queue(gpu.device(), D3D12_COMMAND_LIST_TYPE_DIRECT);
    let declarations = r#"
        cbuffer Input : register(b0) { uint value; };
        cbuffer Index : register(b1) { uint index; };
        RWByteAddressBuffer output : register(u0);
        [RootSignature("CBV(b0), UAV(u0), RootConstants(num32BitConstants=1,b1)")]
    "#;
    let guest = src as u64;
    assert!(guest.is_multiple_of(16));
    // SAFETY: both shared buffers are mapped. Each list finishes before
    // another CPU access; all objects and mappings live through the wait.
    unsafe {
        src.cast::<u32>().write(DATA);
        for compute in [false, true] {
            let (root, pso) = if compute {
                gputest::compute(
                    gpu.device(),
                    &format!(
                        "{declarations}[numthreads(1,1,1)] void main() {{ output.Store(index*4, value); }}"
                    ),
                )
            } else {
                gputest::pixel(
                    gpu.device(),
                    &format!("{declarations} void main() {{ output.Store(index*4, value); }}"),
                )
            };
            dst.write_bytes(0xff, 24);
            let list = gpu.host.new_list().unwrap();
            let mut state = State::default();
            // Model a list upload block whose bytes have already been filled.
            state.upload_blocks.push(UploadBlock {
                start: guest,
                len: 256,
                copy: Some((source.clone(), 0, source.GetGPUVirtualAddress())),
            });
            let l = &list.list;
            l.SetPipelineState(&pso);
            if compute {
                l.SetComputeRootSignature(&root);
                l.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
            } else {
                l.SetGraphicsRootSignature(&root);
                l.SetGraphicsRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
                state.set_topology(&list, 4);
                state.set_viewports(
                    &list,
                    &[D3D12_VIEWPORT {
                        Width: 1.,
                        Height: 1.,
                        MaxDepth: 1.,
                        ..Default::default()
                    }],
                );
                state.set_scissors(
                    &list,
                    &[RECT {
                        right: 1,
                        bottom: 1,
                        ..Default::default()
                    }],
                );
            }
            // Rebind valid data before each negative control. 0x10000 is
            // above the null page but its unregistered shadow window would
            // start at zero, so lookup refuses it.
            let queue_turn = crate::queue::split_tests::PresentQueue::new();
            for (i, address) in [
                Some(guest),
                None,
                Some(guest),
                Some(guest + 1),
                Some(guest),
                Some(0x10000),
            ]
            .into_iter()
            .enumerate()
            {
                if let Some(address) = address {
                    state.set_view(compute, 0, address, 256);
                } else {
                    state.roots(compute).clear();
                }
                queue_turn.during_turn(|| assert!(state.bind_root_cbv(&list, compute, 0, 0)));
                if compute {
                    l.SetComputeRoot32BitConstant(2, i as u32, 0);
                    l.Dispatch(1, 1, 1);
                } else {
                    l.SetGraphicsRoot32BitConstant(2, i as u32, 0);
                    l.DrawInstanced(3, 1, 0, 0);
                }
            }
            list.close();
            queue.ExecuteCommandLists(&[Some(l.cast().unwrap())]);
            gputest::finish(gpu.device(), &queue, "root CBV readback");
            assert_eq!(
                std::slice::from_raw_parts(dst.cast::<u32>(), 6),
                [DATA, 0, DATA, 0, DATA, 0],
                "compute={compute}"
            );
            list.release();
        }
    }
}
