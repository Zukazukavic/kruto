//! Offscreen boundary test. Two jittered frames of a moving vertical edge;
//! sample the SR result with a D3D12 pixel shader on the very same list.
use crate::{gputest, host::HostList, vk_interop::Device};
use ash::vk;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

pub(crate) fn pan<F: Send + 'static>(
    gpu: &gputest::Gpu,
    bridge: &Device,
    trace: bool,
    create: impl FnOnce(&HostList) -> F,
    mut evaluate: impl FnMut(
        &HostList,
        &F,
        [&ID3D12Resource; 5],
        f32,
        bool,
        &mut dyn FnMut(vk::CommandBuffer, vk::Image, bool),
    ),
) {
    // Third frame repeats the second input with history discarded. Keep the
    // temporal assertion independent of this diagnostic control.
    const WIDTH: usize = 640;
    const FRAMES: usize = 8; // all eight recordings are held by the same list
    const PASSES: usize = 2 * FRAMES;
    const BYTES: u64 = (PASSES * WIDTH * 2 * 4) as u64;
    const SENTINEL: f32 = -4.;
    let dev = gpu.device();
    let tex = |w: u64, h: u32, format: DXGI_FORMAT, flags| {
        let properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: w,
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: flags,
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        unsafe {
            dev.CreateCommittedResource(
                &properties,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut r,
            )
        }
        .unwrap();
        r.unwrap()
    };
    let rt = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    let color = tex(320, 180, DXGI_FORMAT_R16G16B16A16_FLOAT, rt);
    let depth = tex(320, 180, DXGI_FORMAT_R32_FLOAT, rt);
    let motion = tex(320, 180, DXGI_FORMAT_R16G16_FLOAT, rt);
    let exposure = tex(1, 1, DXGI_FORMAT_R32_FLOAT, rt);
    let output = tex(
        640,
        360,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | rt,
    );
    let observe = gputest::buffer(
        dev,
        D3D12_HEAP_TYPE_DEFAULT,
        BYTES,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );
    let back = gputest::buffer(
        dev,
        D3D12_HEAP_TYPE_READBACK,
        BYTES,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // Word 0 of each 32-byte packet is a command-buffer execution stamp.
    // Bytes 8..32 are the actual RGBA16F texels SR sees, not D3D12 SRV reads.
    const PACKET: usize = 32;
    let direct = trace.then(|| {
        let r = gputest::buffer(
            dev,
            D3D12_HEAP_TYPE_READBACK,
            (PACKET * PASSES) as u64,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let (buffer, offset) = bridge.readback_buffer(&r);
        eprintln!(
            "D3D12 post-draw SRV resource={:p}; direct Vulkan readback buffer={buffer:?} offset={offset}",
            output.as_raw()
        );
        (r, buffer, offset)
    });
    let (root, pso) = gputest::pixel(
        dev,
        r#"
        Texture2D<float4> image : register(t0);
        Texture2D<float4> inputColor : register(t1);
        RWByteAddressBuffer observed : register(u0);
        cbuffer Address : register(b0) { uint base; };
        [RootSignature("DescriptorTable(SRV(t0,numDescriptors=2)), UAV(u0), RootConstants(num32BitConstants=1,b0)")] [earlydepthstencil]
        void main(float4 at:SV_Position) {
            uint x=uint(at.x);
            observed.Store2(base+8*x, asuint(float2(inputColor.Load(int3(x/2,90,0)).r,image.Load(int3(x,180,0)).r)));
        }"#,
    );
    let heap: ID3D12DescriptorHeap = unsafe {
        dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 2,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
    }
    .unwrap();
    unsafe {
        let mut h = heap.GetCPUDescriptorHandleForHeapStart();
        dev.CreateShaderResourceView(&output, None, h);
        h.ptr +=
            dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        dev.CreateShaderResourceView(&color, None, h);
    }
    let guest = crate::list::TestList::new();
    crate::list::with_state(guest.0, |l, state| {
        let cmd = &l.list;
        let transition = |r, a, b| unsafe { cmd.ResourceBarrier(&[gputest::transition(r, a, b)]) };
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let input = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let pixel = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        let resources = [&color, &depth, &motion, &exposure];
        for r in resources {
            transition(r, D3D12_RESOURCE_STATE_COMMON, target);
        }
        transition(&output, D3D12_RESOURCE_STATE_COMMON, target);
        state.set_topology(l, 4);
        state.set_viewports(
            l,
            &[D3D12_VIEWPORT {
                Width: WIDTH as f32,
                Height: 1.,
                MaxDepth: 1.,
                ..Default::default()
            }],
        );
        state.set_scissors(
            l,
            &[RECT {
                right: WIDTH as i32,
                bottom: 1,
                ..Default::default()
            }],
        );
        let feature = create(l);
        let draw = |pass: usize| unsafe {
            cmd.SetDescriptorHeaps(&[Some(heap.clone())]);
            cmd.SetGraphicsRootSignature(&root);
            cmd.SetPipelineState(&pso);
            cmd.SetGraphicsRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
            cmd.SetGraphicsRootUnorderedAccessView(1, observe.GetGPUVirtualAddress());
            cmd.SetGraphicsRoot32BitConstant(2, (pass * WIDTH * 8) as u32, 0);
            cmd.DrawInstanced(3, 1, 0, 0);
        };
        for frame in 0..FRAMES {
            let edge = if frame == 0 { 160 } else { 176 };
            let jitter = if frame == 0 { -0.25 } else { 0.25 };
            // Rasterize the translated half-plane, including the partially
            // covered pixel column. Motion is current -> previous, in pixels.
            let c = gpu.host.rtv(0, Some(&color), None);
            unsafe {
                cmd.ClearRenderTargetView(c, &[0., 0., 0., 1.], None);
                cmd.ClearRenderTargetView(
                    c,
                    &[1.; 4],
                    Some(&[RECT {
                        left: edge + 1,
                        top: 0,
                        right: 320,
                        bottom: 180,
                    }]),
                );
                cmd.ClearRenderTargetView(
                    c,
                    &[0.5 + jitter; 4],
                    Some(&[RECT {
                        left: edge,
                        top: 0,
                        right: edge + 1,
                        bottom: 180,
                    }]),
                );
                for (r, value) in [
                    (&depth, [0.5; 4]),
                    (&motion, [-16., 0., 0., 0.]),
                    (&exposure, [1.; 4]),
                ] {
                    cmd.ClearRenderTargetView(gpu.host.rtv(0, Some(r), None), &value, None);
                }
            }
            unsafe {
                cmd.ClearRenderTargetView(
                    gpu.host.rtv(0, Some(&output), None),
                    &[SENTINEL; 4],
                    None,
                )
            };
            transition(&color, target, pixel);
            transition(&output, target, pixel);
            state.after_foreign(l);
            draw(frame * 2);
            transition(&color, pixel, input);
            transition(&output, pixel, uav);
            for r in [&motion, &depth, &exposure] {
                transition(r, target, input);
            }
            evaluate(
                l,
                &feature,
                [&color, &depth, &motion, &output, &exposure],
                jitter,
                frame != 1,
                &mut |cmd, image, after| {
                    if let Some((_, buffer, offset)) = direct.as_ref() {
                        let pass = 2 * frame + usize::from(after);
                        let dst = *offset + (pass * PACKET) as u64;
                        // Same primary, image and subresource, on either side of the
                        // SDK call. No layout change, queue switch or interop End.
                        let vk = &bridge.device;
                        let rw = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
                        let barrier = vk::MemoryBarrier::default()
                            .src_access_mask(rw)
                            .dst_access_mask(rw);
                        let all = vk::PipelineStageFlags::ALL_COMMANDS;
                        unsafe {
                            vk.cmd_pipeline_barrier(
                                cmd,
                                all,
                                all,
                                Default::default(),
                                &[barrier],
                                &[],
                                &[],
                            );
                            vk.cmd_fill_buffer(cmd, *buffer, dst, 4, 0x51ab0000 | pass as u32);
                            let copies = [80, 336, 560]
                                .into_iter()
                                .enumerate()
                                .map(|(i, x)| {
                                    vk::BufferImageCopy::default()
                                        .buffer_offset(dst + 8 + i as u64 * 8)
                                        .image_subresource(
                                            vk::ImageSubresourceLayers::default()
                                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                                .layer_count(1),
                                        )
                                        .image_offset(vk::Offset3D { x, y: 180, z: 0 })
                                        .image_extent(vk::Extent3D {
                                            width: 1,
                                            height: 1,
                                            depth: 1,
                                        })
                                })
                                .collect::<Vec<_>>();
                            vk.cmd_copy_image_to_buffer(
                                cmd,
                                image,
                                vk::ImageLayout::GENERAL,
                                *buffer,
                                &copies,
                            );
                            vk.cmd_pipeline_barrier(
                                cmd,
                                all,
                                all | vk::PipelineStageFlags::HOST,
                                Default::default(),
                                &[barrier.dst_access_mask(rw | vk::AccessFlags::HOST_READ)],
                                &[],
                                &[],
                            );
                        }
                    }
                },
            );
            state.after_foreign(l);
            transition(&output, uav, pixel);
            transition(&color, input, pixel);
            draw(frame * 2 + 1);
            if frame + 1 < FRAMES {
                for r in [&depth, &motion, &exposure] {
                    transition(r, input, target);
                }
                transition(&color, pixel, target);
                transition(&output, pixel, target);
            }
        }
        transition(&observe, uav, D3D12_RESOURCE_STATE_COPY_SOURCE);
        unsafe { cmd.CopyBufferRegion(&back, 0, &observe, 0, BYTES) };
        l.hold(Box::new(feature));
    });
    guest.close();
    gpu.host.execute(&guest.parts());
    gputest::check("SR followed by normal D3D12 draw");
    let v = gputest::words(&back, BYTES as usize / 4)
        .into_iter()
        .map(f32::from_bits)
        .collect::<Vec<_>>();
    let rows = v.chunks_exact(WIDTH * 2).collect::<Vec<_>>();
    if crate::vk_interop::trace() {
        for (pass, row) in rows.iter().enumerate() {
            let crossings = [0, 1].map(|i| (0..WIDTH).find(|&x| row[2 * x + i] > 0.5));
            eprintln!(
                "pass {pass} (even=before SR): first bright input/output {crossings:?}; input/output at x=336 {:?}",
                &row[672..674]
            );
        }
    }
    if let Some((r, _, _)) = direct {
        let packets = gputest::words(&r, PASSES * PACKET / 4);
        for (pass, packet) in packets.chunks_exact(PACKET / 4).enumerate() {
            let red = [packet[2], packet[4], packet[6]].map(|x| x as u16);
            eprintln!(
                "inside SR bracket pass={pass} stamp={:08x}, red FP16 at x=[80,336,560]: {red:04x?} (-4=c400, 1=3c00)",
                packet[0]
            );
            assert_eq!(
                packet[0],
                0x51ab0000 | pass as u32,
                "borrowed command buffer did not publish stamp {pass}"
            );
            if pass % 2 == 0 {
                assert_eq!(
                    red, [0xc400; 3],
                    "SR did not receive the cleared D3D12 image"
                );
            }
        }
    }
    for (pass, row) in rows.iter().enumerate() {
        let frame = pass / 2;
        let edge = if frame == 0 { 160 } else { 176 };
        let partial = if frame == 0 { 0.25 } else { 0.75 };
        for (x, pair) in row.chunks_exact(2).enumerate() {
            let input = match (x / 2).cmp(&edge) {
                std::cmp::Ordering::Less => 0.,
                std::cmp::Ordering::Equal => partial,
                std::cmp::Ordering::Greater => 1.,
            };
            assert_eq!(pair[0], input, "pass {pass} input x={x}");
            if pass % 2 == 0 {
                assert_eq!(pair[1], SENTINEL, "frame {frame} pre-eval x={x}");
            } else {
                assert!(
                    pair[1].is_finite() && pair[1] != SENTINEL,
                    "frame {frame} output not written x={x}: {}",
                    pair[1]
                );
            }
        }
        if pass % 2 != 0 {
            assert!(
                row[2 * 80 + 1] < 0.25 && row[2 * 560 + 1] > 0.75,
                "frame {frame} outer probes"
            );
        }
    }
    assert!(
        rows[1][673] > 0.75 && rows[5][673] < 0.25,
        "reset control did not resolve the translated edge"
    );
    assert!(
        rows[3][673] < 0.25,
        "temporal frame did not pan; reset control did"
    );
}
