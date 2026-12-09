//! Offscreen boundary test. Two jittered frames of a moving vertical edge;
//! sample the SR result with a D3D12 pixel shader on the very same list.
use crate::{gputest, host::HostList, vk_interop::Device};
use ash::vk;
use windows::Win32::Foundation::RECT;
use crate::d3d12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

pub(crate) const EXPOSURE_PHASE: usize = 8;

fn light(frame: usize) -> f32 {
    if frame / EXPOSURE_PHASE == 1 {
        1. / 16.
    } else {
        4.
    }
}

#[derive(Copy, Clone)]
pub(crate) enum Output {
    Float,
    Packed,
    // Record, discard, then keep 65 dispatches live through two submissions.
    PackedReplay,
    Automatic,
    TitlePacked,
    TitleStorage,
    Fallback,
}

pub(crate) fn pan<F: Send + 'static>(
    gpu: &gputest::Gpu,
    bridge: &Device,
    trace: bool,
    mode: Output,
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
    let replay = matches!(mode, Output::PackedReplay);
    let title = matches!(mode, Output::TitlePacked | Output::TitleStorage);
    let rgb9e5 = !matches!(mode, Output::Float | Output::TitleStorage | Output::Fallback);
    let auto = matches!(mode, Output::Automatic) || title;
    let (ow, oh) = if title { (3840, 2160) } else { (640, 360) };
    let frames = if title { 1 } else if auto {
        3 * EXPOSURE_PHASE
    } else if replay {
        65
    } else {
        8
    };
    let passes = 2 * frames;
    let bytes = (passes * WIDTH * 2 * 4) as u64;
    let sentinel = if rgb9e5 || title { 2. } else { -4. };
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
    let converted = matches!(mode, Output::TitleStorage);
    let (w,h) = if title { (3072, 1728) } else { (320,180) };
    let color = tex(w, h, if converted { DXGI_FORMAT_R11G11B10_FLOAT } else { DXGI_FORMAT_R16G16B16A16_FLOAT }, rt);
    let depth = if converted { tex(w, h, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) }
                else { tex(w, h, DXGI_FORMAT_R32_FLOAT, rt) };
    let motion = tex(w, h, if converted { DXGI_FORMAT_R32G32_FLOAT } else { DXGI_FORMAT_R16G16_FLOAT }, rt);
    let exposure = tex(1, 1, DXGI_FORMAT_R32_FLOAT, rt);
    let storage = unsafe {
        bridge.instance.get_physical_device_format_properties(
            bridge.physical,
            vk::Format::E5B9G9R9_UFLOAT_PACK32,
        )
    }
    .optimal_tiling_features
    .contains(vk::FormatFeatureFlags::STORAGE_IMAGE);
    let output = tex(
        u64::from(ow + if matches!(mode, Output::TitleStorage) { 64 } else { 0 }),
        oh,
        if rgb9e5 {
            DXGI_FORMAT_R9G9B9E5_SHAREDEXP
        } else if matches!(mode, Output::TitleStorage) {
            DXGI_FORMAT_R11G11B10_FLOAT
        } else {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        },
        if !rgb9e5 {
            rt | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        } else if storage {
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        } else {
            D3D12_RESOURCE_FLAG_NONE
        },
    );
    // NVIDIA supports neither an RTV clear nor a typed UAV for RGB9E5.
    // Initialize the exact same real packed texture by transfer on both cards.
    let clear = rgb9e5.then(|| {
        let upload = gputest::buffer(
            dev,
            D3D12_HEAP_TYPE_UPLOAD,
            u64::from(ow * oh * 4),
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        unsafe {
            let mut addr = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut addr)).unwrap();
            std::slice::from_raw_parts_mut(addr.cast::<u32>(), (ow * oh) as usize).fill((17 << 27) | 256); // red = 2
            upload.Unmap(0, None);
        }
        upload
    });
    let observe = gputest::buffer(
        dev,
        D3D12_HEAP_TYPE_DEFAULT,
        bytes,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );
    let back = gputest::buffer(
        dev,
        D3D12_HEAP_TYPE_READBACK,
        bytes,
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
            (PACKET * passes) as u64,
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
        cbuffer Address : register(b0) { uint base; uint last; uint border; };
        [RootSignature("DescriptorTable(SRV(t0,numDescriptors=2)), UAV(u0), RootConstants(num32BitConstants=3,b0)")] [earlydepthstencil]
        void main(float4 at:SV_Position) {
            uint x=uint(at.x);
            observed.Store2(base+8*x, asuint(float2(inputColor.Load(int3(x/2,90,0)).r,image.Load(int3(x==639 ? last : (x==638 ? border : x),180,0)).r)));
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
    let sr_state = if rgb9e5 && !storage {
        D3D12_RESOURCE_STATE_COPY_DEST
    } else {
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS
    };
    let mut create = Some(create);
    let mut saved = None;
    if replay {
        let discarded = crate::list::TestList::new();
        crate::list::with_state(discarded.0, |l, _| {
            let f = create.take().unwrap()(l);
            let resources = [&color, &depth, &motion, &output, &exposure];
            for (i, r) in resources.iter().enumerate() {
                let to = if i == 3 {
                    sr_state
                } else {
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                };
                unsafe {
                    l.list.ResourceBarrier(&[gputest::transition(
                        r,
                        D3D12_RESOURCE_STATE_COMMON,
                        to,
                    )])
                };
            }
            evaluate(l, &f, resources, -0.5, false, &mut |_, _, _| {});
            saved = Some(f);
        });
        discarded.close();
        drop(discarded); // must not consume the next list's temporal initialization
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
        let depth_state = if converted { D3D12_RESOURCE_STATE_DEPTH_WRITE } else { target };
        for r in resources {
            transition(r, D3D12_RESOURCE_STATE_COMMON, if r == &depth { depth_state } else { target });
        }
        let clear_state = if rgb9e5 {
            D3D12_RESOURCE_STATE_COPY_DEST
        } else {
            target
        };
        transition(&output, D3D12_RESOURCE_STATE_COMMON, clear_state);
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
        let feature = saved.take().unwrap_or_else(|| create.take().unwrap()(l));
        let draw = |pass: usize| unsafe {
            cmd.SetDescriptorHeaps(crate::d3d12::borrow_slice(&[Some(heap.clone())]));
            cmd.SetGraphicsRootSignature(&root);
            cmd.SetPipelineState(&pso);
            cmd.SetGraphicsRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
            cmd.SetGraphicsRootUnorderedAccessView(1, observe.GetGPUVirtualAddress());
            cmd.SetGraphicsRoot32BitConstant(2, (pass * WIDTH * 8) as u32, 0);
            cmd.SetGraphicsRoot32BitConstant(2, ow - 1, 1);
            cmd.SetGraphicsRoot32BitConstant(2, if converted { ow } else { 638 }, 2);
            cmd.DrawInstanced(3, 1, 0, 0);
        };
        for frame in 0..frames {
            let edge = if frame == 0 { 160 } else { 176 };
            let jitter = if frame == 0 { -0.25 } else { 0.25 };
            // Rasterize the translated half-plane, including the partially
            // covered pixel column. Motion is current -> previous, in pixels.
            let c = gpu.host.rtv(0, Some(&color), None);
            unsafe {
                if auto {
                    let v = light(frame);
                    if title {
                        cmd.ClearRenderTargetView(c, &[0.; 4], None);
                        cmd.ClearRenderTargetView(c, &[v, v, v, 1.], Some(&[RECT {
                            left: 0, top: 0, right: 2560, bottom: 1440,
                        }]));
                    } else { cmd.ClearRenderTargetView(c, &[v, v, v, 1.], None); }
                } else {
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
                }
                for (r, value) in [
                    (&depth, [0.5; 4]),
                    (&motion, [-16., 0., 0., 0.]),
                    (&exposure, [1.; 4]),
                ] {
                    if converted && r == &depth {
                        cmd.ClearDepthStencilView(gpu.host.dsv(r, None), D3D12_CLEAR_FLAG_DEPTH, 0.5, 0, None);
                    } else {
                        cmd.ClearRenderTargetView(gpu.host.rtv(0, Some(r), None), &value, None);
                    }
                }
            }
            unsafe {
                if let Some(upload) = &clear {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&output),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: 0,
                        },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(upload),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
                                    Width: ow,
                                    Height: oh,
                                    Depth: 1,
                                    RowPitch: ow * 4,
                                },
                            },
                        },
                    };
                    cmd.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                } else {
                    cmd.ClearRenderTargetView(
                        gpu.host.rtv(0, Some(&output), None),
                        &[sentinel; 4],
                        None,
                    );
                }
            };
            transition(&color, target, pixel);
            transition(&output, clear_state, pixel);
            state.after_foreign(l);
            draw(frame * 2);
            transition(&color, pixel, input);
            transition(&output, pixel, sr_state);
            for r in [&motion, &depth, &exposure] {
                transition(r, if r == &depth { depth_state } else { target }, input);
            }
            evaluate(
                l,
                &feature,
                [&color, &depth, &motion, &output, &exposure],
                jitter,
                if auto { frame == 0 } else { frame != 1 },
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
            transition(&output, sr_state, pixel);
            transition(&color, input, pixel);
            draw(frame * 2 + 1);
            if frame + 1 < frames {
                for r in [&depth, &motion, &exposure] {
                    transition(r, input, target);
                }
                transition(&color, pixel, target);
                transition(&output, pixel, clear_state);
            }
        }
        transition(&observe, uav, D3D12_RESOURCE_STATE_COPY_SOURCE);
        unsafe { cmd.CopyBufferRegion(&back, 0, &observe, 0, bytes) };
        if replay {
            // Return resources to the recorded start states before resubmission.
            for r in [&depth, &motion, &exposure] {
                transition(r, input, D3D12_RESOURCE_STATE_COMMON);
            }
            for r in [&color, &output] {
                transition(r, pixel, D3D12_RESOURCE_STATE_COMMON);
            }
            transition(&observe, D3D12_RESOURCE_STATE_COPY_SOURCE, uav);
        }
        l.hold(Box::new(feature));
    });
    guest.close();
    gpu.host.execute(&guest.parts());
    gputest::check("SR followed by normal D3D12 draw");
    let first = gputest::words(&back, bytes as usize / 4);
    if replay {
        gpu.host.execute(&guest.parts());
        gputest::check("retained SR list resubmission");
        assert_eq!(
            first,
            gputest::words(&back, bytes as usize / 4),
            "resubmission changed the draw/readback"
        );
    }
    let v = first.into_iter().map(f32::from_bits).collect::<Vec<_>>();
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
        let packets = gputest::words(&r, passes * PACKET / 4);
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
            let input = if auto {
                light(frame)
            } else {
                match (x / 2).cmp(&edge) {
                    std::cmp::Ordering::Less => 0.,
                    std::cmp::Ordering::Equal => partial,
                    std::cmp::Ordering::Greater => 1.,
                }
            };
            assert_eq!(pair[0], input, "pass {pass} input x={x}");
            if pass % 2 == 0 || (converted && x == 638) {
                assert_eq!(pair[1], sentinel, "frame {frame} pre-eval x={x}");
            } else {
                assert!(
                    pair[1].is_finite() && pair[1] != sentinel,
                    "frame {frame} output not written x={x}: {}",
                    pair[1]
                );
            }
        }
        if !auto && pass % 2 != 0 {
            assert!(
                row[2 * 80 + 1] < 0.25 && row[2 * 560 + 1] > 0.75,
                "frame {frame} outer probes"
            );
        }
    }
    if title {
        assert!(rows[1][673] > 0.5 && rows[1][2*639+1] > 0.5, "4K HDR output was dark: {}", rows[1][673]);
        return;
    }
    if auto {
        let center = |frame: usize| rows[2 * frame + 1][2 * (WIDTH / 2) + 1];
        let [a, b, c] = [1, 2, 3].map(|i| center(i * EXPOSURE_PHASE - 1));
        assert!(
            a > b * 2. && c > b * 2.,
            "packed output did not follow input: {a} {b} {c}"
        );
        return;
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
