use super::*;

#[test]
fn query_policy_preserves_build_flags_and_queries_fallback_builds() {
    for vkd3d in [false, true] {
        assert_eq!(
            SizeQuery::for_build(ALLOW_COMPACTION, vkd3d),
            SizeQuery::Emit
        );
        for compactable in [false, true] {
            // ALLOW_UPDATE and PREFER_FAST_TRACE are independent of post-build queries.
            let base = 0x5 | if compactable { ALLOW_COMPACTION } else { 0 };
            for (request_update, has_source, update) in [
                (false, true, false),
                (true, true, true),
                (true, false, false),
            ] {
                let flags =
                    effective_flags(base | if request_update { 0x20 } else { 0 }, has_source);
                let inputs = host_inputs(true, flags, 1, &[], 256);
                assert_eq!(inputs.Flags.0 as u32, base | if update { 0x20 } else { 0 });
                let actual = SizeQuery::for_build(flags, vkd3d);
                let expected = match (compactable, update, vkd3d) {
                    (false, _, _) => SizeQuery::None,
                    (true, true, true) => SizeQuery::Capacity,
                    (true, false, true) => SizeQuery::EmitWithCapacity,
                    _ => SizeQuery::Emit,
                };
                assert_eq!(actual, expected);
            }
        }
    }
}

#[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
mod device {
    use super::*;
    use crate::gputest;

    // Seed the qword the GPU would have written at full build; zero at slot 0 detects a
    // wrong slot. Two updates with no query must still name that first build's buffer.
    fn retained(value: u64) -> PostSlot {
        let post = post_build(3).unwrap();
        // SAFETY: three mapped qwords, not submitted to the card yet.
        unsafe { post.data.cast::<u64>().add(1).write(value / 2) };
        let mut slot = 1;
        let (first, full) = CompactionSizes::record(
            false,
            SizeQuery::EmitWithCapacity,
            value,
            None,
            Some(&post),
            &mut slot,
        );
        assert_eq!(full.query_slot, Some(1));
        assert_eq!(first.destination_size(value), Some(value));
        let query = SizeQuery::for_build(ALLOW_COMPACTION | 0x21, crate::host::on_vkd3d());
        let next_batch = post_build(2).unwrap();
        let mut next_slot = 0;
        let (second, out) = CompactionSizes::record(
            true,
            query,
            value,
            Some(&first),
            Some(&next_batch),
            &mut next_slot,
        );
        assert_eq!(out.query_slot, None);
        let (third, out) = CompactionSizes::record(
            true,
            query,
            value,
            Some(&second),
            Some(&next_batch),
            &mut next_slot,
        );
        assert_eq!((next_slot, out.query_slot), (0, None));
        assert_eq!(third.destination_size(value), Some(value));
        assert!(!third.resized()); // No new measurement to compare.
        out.answer.unwrap()
    }

    // Real D3D12 builds with a deliberately loose prebuild bound, so the
    // compacted size is strictly smaller even on a driver with no savings.
    fn blas(
        ready: &Ready,
        l: &HostList,
        block: &ID3D12Resource,
        extent: u64,
        update: bool,
        posts: &[u64],
    ) {
        let dest = unsafe { block.GetGPUVirtualAddress() };
        let header = [1u64, 0, 0];
        let mut j = job(l, dest, header.as_ptr() as u64).unwrap();
        let (vertices, data) = l.scratch(36).unwrap();
        let triangle = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.];
        unsafe { data.copy_from_nonoverlapping(triangle.as_ptr().cast(), 36) };
        j.geometries.push(D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    VertexCount: 3,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: vertices,
                        StrideInBytes: 12,
                    },
                    ..Default::default()
                },
            },
            ..Default::default()
        });
        #[cfg(feature = "diagnostics")]
        j.sources.push(Seen::default());
        j.count = 1;
        j.source = if update { dest } else { 0 };
        j.flags = 1 | ALLOW_COMPACTION | if update { 0x20 } else { 0 };
        j.posts.extend_from_slice(posts);
        size_job(ready, &mut j);
        assert!(j.info.ResultDataMaxSizeInBytes <= extent);
        j.info.ResultDataMaxSizeInBytes = extent;
        j.block = Some(block.clone());
        record_jobs(ready, l, vec![j], false);
    }

    fn as_block(size: u64) -> ID3D12Resource {
        let b = buffer(
            size,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            "test AS",
        )
        .unwrap();
        let (gpu, width) = unsafe { (b.GetGPUVirtualAddress(), b.GetDesc().Width) };
        blocks().by_gpu.insert(
            gpu,
            Block {
                resource: b.clone(),
                sparse: None,
                len: size,
                width,
                arena: false,
            },
        );
        b
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_late_transform_allocation_failure_keeps_original_ticket() {
        let gpu = gputest::gpu();
        let part = gpu.host.new_list().unwrap();
        let dest = 0x1234;
        let old = ticket(dest);
        part.rt.remember(Version { ticket: old.clone(), value: None });
        // Free and reuse between source selection and the transform upload.
        map().remove(&dest);
        let reused = ticket(dest);
        let header = [1u64, 0, 0];
        let mut job = job(&part, dest, header.as_ptr() as u64).unwrap();
        job.transforms.push((0, 0, [0; 12]));
        let mut jobs = vec![job];
        place_transforms(&part, &mut jobs, Publication::Pinned, |_| None);
        assert!(jobs.is_empty());
        assert!(Arc::ptr_eq(&part.rt.versions.lock().unwrap()[&dest].ticket, &old));
        assert!(reused.current(&map_read()));
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_mixed_batch_runs_local_build_late_updates_and_continuation() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let blocks = [(); 3].map(|_| as_block(1 << 20));
        let [a, b, c] = blocks.each_ref().map(|r| unsafe { r.GetGPUVirtualAddress() });
        let guest = crate::list::TestList::new();
        let scratch = vec![0u8; 4 * 65536];
        let tmp = scratch.as_ptr() as usize;
        let vertices = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.];
        let vb = vertices.as_ptr() as u64;
        let transform = [1f32, 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.];
        let geometry = [0u64, transform.as_ptr() as u64, 6 << 32, 3 << 32, 0, vb, 12];
        assert!(crate::regions::take(tmp, scratch.len()));
        crate::shadow::register(0, tmp as u64, scratch.len() as u64);
        crate::shadow::register(0, vb, 36);
        // A has a local producer. B has none, so the adjacent updates are encoded
        // at submission: one real update and one fallback build. C follows the cut.
        let batch = [(a, 1, 0), (a, 0x21, 1), (b, 0x21, 2), (c, 1, 3)].map(|(dest, flags, slot)| {
            [dest, 1 | flags << 32, 1, geometry.as_ptr() as u64, if flags == 1 { 0 } else { dest },
             tmp as u64 + slot * 65536, 0, 0, 0, 0]
        });
        let updates = C[C_UPDATES].load(Ordering::Relaxed);
        let builds = C[C_BUILDS].load(Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        let checked = TRANSFORM_CHECK[T_SAME].load(Ordering::Relaxed);
        record_build_call(ready, guest.0, 4, batch.as_ptr().cast());
        guest.close();
        let runs = guest.parts();
        assert_eq!(runs.len(), 2);
        gpu.host.execute(&runs);
        crate::shadow::unregister(0, tmp as u64);
        crate::shadow::unregister(0, vb);
        assert!(crate::regions::untake(tmp));
        for dest in [a, b, c] {
            assert!(map_read()[&dest].submitted.as_ref().unwrap().updatable);
            assert!(!freed(dest));
        }
        gputest::check("mixed BLAS build and update batch");
        assert_eq!(C[C_UPDATES].load(Ordering::Relaxed) - updates, 1);
        assert_eq!(C[C_BUILDS].load(Ordering::Relaxed) - builds, 3);
        #[cfg(feature = "diagnostics")]
        assert_eq!(TRANSFORM_CHECK[T_SAME].load(Ordering::Relaxed) - checked, 4);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_wait_resolves_the_rebuilt_source_extent() {
        let _gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let small = 1 << 16;
        let large = 1 << 18;
        let block = as_block(large);
        let copy = as_block(large);
        let (src, dst) = unsafe { (block.GetGPUVirtualAddress(), copy.GetGPUVirtualAddress()) };
        let gfx = crate::list::TestList::new();
        let compute = crate::list::TestList::new();
        let mut words = [0u64; 2];
        let first = words.as_mut_ptr() as u64;
        let second = first + 8;
        compute.wait_for_one(first);
        blas(ready, crate::list::host_list(gfx.0).unwrap(), &block, small, false, &[]);
        gfx.signal_one(first);
        gfx.wait_for_one(second);
        crate::list::with_rt_recording(gfx.0, |l| copy_on(ready, l, dst, src, 0)).unwrap();
        blas(ready, crate::list::host_list(compute.0).unwrap(), &block, large, false, &[]);
        compute.signal_one(second);
        for list in [&gfx, &compute] { list.close(); }
        // Queue the compute waiter first. Keep both queues alive until the handshake completes.
        crate::queue::test_handshake(compute.0, gfx.0);
        assert_eq!(words, [1, 1]);
        let extent = map_read()[&dst].submitted.as_ref().unwrap().size;
        for at in [src, dst] { assert!(!freed(at)); }
        assert_eq!(extent, large);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_foreign_copy_cut_replays_guest_state() {
        let _gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let guest = crate::list::TestList::new();
        crate::draw::assert_state_replayed(guest.0, || {
            crate::list::with_rt_recording(guest.0, |l| copy_on(ready, l, 2, 1, 0)).unwrap();
        });
        guest.close();
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_draw_uses_raster_bindings_replayed_after_cut() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let guest = crate::list::TestList::new();
        let (root, pso) = gputest::pixel(gpu.device(), r#"
            RWByteAddressBuffer result : register(u0);
            [RootSignature("UAV(u0)")] [earlydepthstencil]
            void main(float4 at : SV_Position) { result.Store(4 * uint(at.x), 29); }
        "#);
        let out = post_build(2).unwrap();
        crate::list::with_state(guest.0, |l, s| {
            s.set_topology(l, 4);
            s.set_viewports(l, &[D3D12_VIEWPORT { TopLeftX: 1., Width: 1., Height: 1., MaxDepth: 1., ..Default::default() }]);
            s.set_scissors(l, &[windows::Win32::Foundation::RECT { right: 4, bottom: 1, ..Default::default() }]);
        });
        crate::list::with_rt_recording(guest.0, |l| copy_on(ready, l, 2, 1, 0)).unwrap();
        let l = crate::list::host_list(guest.0).unwrap();
        unsafe {
            l.list.SetGraphicsRootSignature(&root);
            l.list.SetPipelineState(&pso);
            l.list.SetGraphicsRootUnorderedAccessView(0, out.resource.GetGPUVirtualAddress());
            l.list.DrawInstanced(3, 1, 0, 0);
        }
        guest.close();
        gpu.host.execute(&guest.parts());
        gputest::check("continuation draw");
        assert_eq!(unsafe { out.data.cast::<[u32; 4]>().read() }, [0, 29, 0, 0]);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_tlas_update_uses_submitted_source_and_requested_address() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let scratch = vec![0u8; 65536];
        let tmp = scratch.as_ptr() as usize;
        assert!(crate::regions::take(tmp, scratch.len()));
        crate::shadow::register(0, tmp as u64, scratch.len() as u64);
        let mut outcomes = Vec::new();
        for (in_place, updatable) in [(true, true), (false, true), (true, false)] {
            let block = as_block(1 << 20);
            let dst = unsafe { block.GetGPUVirtualAddress() };
            let a = gpu.host.new_list().unwrap();
            let header = [0u64; 3];
            let mut j = job(&a, dst, header.as_ptr() as u64).unwrap();
            j.flags = ALLOW_COMPACTION | u32::from(updatable);
            size_job(ready, &mut j);
            j.block = Some(block);
            record_jobs(ready, &a, vec![j], false);
            let first = local(&a, dst).unwrap().sizes.build.clone().unwrap();
            a.close();
            let consumer = crate::list::TestList::new();
            let flags = ALLOW_COMPACTION | 0x21;
            let desc = [dst, u64::from(flags) << 32, 0, 0, if in_place { dst } else { dst + 256 }, tmp as u64, 0, 0, 0, 0];
            record_build_call(ready, consumer.0, 1, desc.as_ptr().cast());
            consumer.close();
            let mut runs = consumer.parts();
            runs.insert(0, &a);
            gpu.host.execute(&runs);
            let built = map_read()[&dst].submitted.clone().unwrap();
            outcomes.push(Arc::ptr_eq(&built.sizes.build.as_ref().unwrap().0, &first.0));
            assert!(!freed(dst));
        }
        crate::shadow::unregister(0, tmp as u64);
        assert!(crate::regions::untake(tmp));
        assert_eq!(outcomes, [true, false, false]);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_prerecorded_compact_then_update_uses_destination_extent() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let extent = 1 << 20;
        let block = as_block(extent);
        let target = as_block(extent);
        let (src, dst) = unsafe { (block.GetGPUVirtualAddress(), target.GetGPUVirtualAddress()) };
        let a = gpu.host.new_list().unwrap();
        blas(ready, &a, &block, extent, false, &[]);
        a.close();
        let b = crate::list::TestList::new();
        crate::list::with_rt_recording(b.0, |l| copy_on(ready, l, dst, src, 1)).unwrap();
        let mut answer = u64::MAX;
        let addr = (&raw mut answer) as u64;
        let scratch = vec![0u8; 65536];
        let tmp = scratch.as_ptr() as usize;
        let triangle = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.];
        let vb = triangle.as_ptr() as u64;
        assert!(crate::regions::take(tmp, scratch.len()));
        for (start, len) in [(addr, 8), (vb, 36), (tmp as u64, scratch.len() as u64)] {
            crate::shadow::register(0, start, len);
        }
        let ask = [addr, 0u64];
        let geometry = [0u64, 0, 6 << 32, 3 << 32, 0, vb, 12];
        let flags = ALLOW_COMPACTION | 0x21;
        let build = [dst, 1 | (u64::from(flags) << 32), 1, geometry.as_ptr() as u64, dst,
            tmp as u64, 1, ask.as_ptr() as u64, 0, 0];
        record_build_call(ready, b.0, 1, build.as_ptr().cast());
        b.close();
        let mut runs = b.parts();
        runs.insert(0, &a);
        gpu.host.execute(&runs);
        for start in [addr, vb, tmp as u64] { crate::shadow::unregister(0, start); }
        assert!(crate::regions::untake(tmp));
        for at in [src, dst] { assert!(!freed(at)); }
        gputest::check("pre-recorded compact and update on the consuming list");
        assert_eq!(answer, extent);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_prerecorded_clone_uses_submitted_blas_only() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        for submit in [false, true] {
            let block = as_block(1 << 20);
            let target = as_block(1 << 20);
            let (src, dst) = unsafe { (block.GetGPUVirtualAddress(), target.GetGPUVirtualAddress()) };
            let a = gpu.host.new_list().unwrap();
            blas(ready, &a, &block, 1 << 20, false, &[]);
            a.close();
            let b = crate::list::TestList::new();
            crate::list::with_rt_recording(b.0, |l| copy_on(ready, l, dst, src, 0)).unwrap();
            b.close();
            let mut runs = b.parts();
            if submit { runs.insert(0, &a); } else { a.reset(); }
            gpu.host.execute(&runs);
            gputest::check("pre-recorded clone");
            assert_eq!(map_read().get(&dst).and_then(|n| n.submitted.as_ref()).is_some(), submit);
            for at in [src, dst] { assert!(!freed(at)); }
        }
    }

    #[test]
    #[ignore = "needs the card: ray query after streamed geometry replacement"]
    fn device_piece_blas_replay() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        crate::pieces::open(0x1800000000, crate::pieces::LARGE as usize);
        let piece = |words: &[u32]| {
            let ptr = words.as_ptr() as usize;
            crate::pieces::make_in_arena(ptr, 0, ptr, size_of_val(words), 0).unwrap()
        };
        let vertices = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.].map(f32::to_bits);
        let packed = [1, 1, 0, 0, 0, 0, 0, 128 | (2 << 14), 1 << 16, 2];
        let vb = piece(&vertices);
        let ib = piece(&packed);
        let flush = || { let l = gpu.host.new_list().unwrap(); l.close(); gpu.host.execute(&[&l]); };
        flush(); // retire the initial uploads; they must not protect the build
        let blocks = [(); 2].map(|_| as_block(1 << 20));
        let [blas, tlas] = blocks.each_ref().map(|b| unsafe { b.GetGPUVirtualAddress() });
        let guest = crate::list::TestList::new();
        let desc = [0u64, 0, 53 | (6 << 32), 3 | (3 << 32), ib, vb, 12];
        let l = crate::list::host_list(guest.0).unwrap();
        for bad in [ // quantised header before the child, then oversized native indices
            [0u64, 0, 16 << 32, 3 << 32, 0, vb, 8],
            [0, 0, 42 | (6 << 32), 11 | (3 << 32), ib, vb, 12],
        ] { assert!(geometry(bad.as_ptr() as u64, &mut Vec::new()).is_err()); }
        let header = [1u64, 1, desc.as_ptr() as u64];
        let mut bottom = job(l, blas, header.as_ptr() as u64).unwrap();
        size_job(ready, &mut bottom);
        bottom.block = Some(blocks[0].clone());
        record(ready, l, vec![bottom], false);
        let header = [0u64; 3];
        let mut top = job(l, tlas, header.as_ptr() as u64).unwrap();
        let (input, ptr) = l.scratch(64).unwrap();
        let mut instance = [0u32; 16];
        for i in [0, 5, 10] { instance[i] = 1f32.to_bits(); }
        instance[12] = 0xff00_0000;
        instance[14] = blas as u32;
        instance[15] = (blas >> 32) as u32;
        unsafe { ptr.copy_from_nonoverlapping(instance.as_ptr().cast(), 64) };
        top.count = 1;
        top.instances = Some((input, 0));
        size_job(ready, &mut top);
        top.block = Some(blocks[1].clone());
        // An instance build is a submission-time tail. Use the same entry
        // as the builder hook so the query cannot replace that pending tail.
        crate::list::with_rt_recording(guest.0, |part| record_jobs(ready, part, vec![top], false)).unwrap();
        let (root, pso) = gputest::compute_model(gpu.device(), r#"
            RaytracingAccelerationStructure scene : register(t0);
            RWByteAddressBuffer result : register(u1);
            [RootSignature("SRV(t0), UAV(u0), UAV(u1)")] [numthreads(1,1,1)] void main() {
                RayDesc r; r.Origin=float3(.25,.25,1); r.Direction=float3(0,0,-1); r.TMin=0; r.TMax=2;
                RayQuery<RAY_FLAG_FORCE_OPAQUE> q; q.TraceRayInline(scene,0,255,r); while(q.Proceed()) {}
                if(q.CommittedStatus()==COMMITTED_TRIANGLE_HIT) { uint was; result.InterlockedAdd(0,1,was); }
            }"#, s!("cs_6_5"));
        let output = post_build(1).unwrap();
        crate::draw::test_trace(guest.0, tlas, &root, &pso, unsafe { output.resource.GetGPUVirtualAddress() });
        guest.close();
        assert!(guest.parts().len() >= 2, "TLAS tail must precede the ray query");
        for at in [vb, ib] { crate::pieces::unmade(at); }
        let replacements = [piece(&[0; 9]), piece(&[0; 10])];
        flush();
        crate::queue::split_tests::replay_piece(guest, 1, |first| {
            assert_eq!(unsafe { output.data.cast::<u32>().read() }, if first { 1 } else { 2 });
        });
        for at in replacements { crate::pieces::unmade(at); }
        for at in [blas, tlas] { assert!(!freed(at)); }
        gputest::check("ray query against replayed BLAS with withdrawn streamed vertices and packed indices");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_prerecorded_trace_hits_built_and_cloned_tlas() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let shader = r#"
            RaytracingAccelerationStructure scene : register(t0);
            RWByteAddressBuffer instances : register(u0);
            RWByteAddressBuffer result : register(u1);
            [RootSignature("SRV(t0), UAV(u0), UAV(u1)")] ENTRY
            void main() {
                RayDesc ray; ray.Origin=float3(.25,.25,1); ray.Direction=float3(0,0,-1); ray.TMin=0; ray.TMax=2;
                RayQuery<RAY_FLAG_FORCE_OPAQUE> q;
                q.TraceRayInline(scene, 0, 255, ray); while (q.Proceed()) {}
                bool hit = q.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
                uint was; result.InterlockedAdd(8, 1, was);
                result.Store2(0, uint2(hit ? asuint(q.CommittedRayT()) : 0, hit ? instances.Load(4*q.CommittedInstanceIndex()) : ~0u));
            }"#;
        let (root, pso) = gputest::compute_model(gpu.device(), &shader.replace("ENTRY", "[numthreads(1,1,1)]"), s!("cs_6_5"));
        let (pixel_root, pixel_pso) = gputest::pixel(gpu.device(), &shader.replace("ENTRY", ""));
        // A pool-base binding must not accidentally read this BLAS's offset.
        let _padding = allocate(256, 0, false).unwrap();
        let block = as_block(1 << 20);
        let src = unsafe { block.GetGPUVirtualAddress() };
        let a = gpu.host.new_list().unwrap();
        blas(ready, &a, &block, 1 << 20, false, &[]);
        let expected = local(&a, src).unwrap().range.as_ref().unwrap().at as u32;
        let top = as_block(1 << 20);
        let dst = unsafe { top.GetGPUVirtualAddress() };
        let header = [0u64; 3];
        let mut j = job(&a, dst, header.as_ptr() as u64).unwrap();
        let (input, ptr) = a.scratch(64).unwrap();
        let mut instance = [0u32; 16];
        for i in [0,5,10] { instance[i] = 1f32.to_bits(); }
        instance[12] = 0xff00_0000;
        instance[14] = src as u32;
        instance[15] = (src >> 32) as u32;
        unsafe { ptr.copy_from_nonoverlapping(instance.as_ptr().cast(), 64) };
        j.count = 1;
        j.instances = Some((input, 0));
        size_job(ready, &mut j);
        j.block = Some(top);
        record_jobs(ready, &a, vec![j], false);
        a.close();
        let clone = as_block(1 << 20);
        let copy = unsafe { clone.GetGPUVirtualAddress() };
        let b = crate::list::TestList::new();
        let output = post_build(8).unwrap();
        let base = unsafe { output.resource.GetGPUVirtualAddress() };
        crate::draw::test_pixel_trace(b.0, dst, &pixel_root, &pixel_pso, base+32, false);
        crate::draw::test_trace(b.0, dst, &root, &pso, base);
        crate::list::with_rt_recording(b.0, |l| copy_on(ready, l, copy, dst, 0)).unwrap();
        crate::draw::test_pixel_trace(b.0, copy, &pixel_root, &pixel_pso, base+48, true);
        crate::draw::test_trace(b.0, copy, &root, &pso, base+16);
        b.close();
        // The first occurrence has no submitted TLAS. Observe its misses on
        // the GPU before reusing the very same recording after A's build.
        let before = post_build(8).unwrap();
        let observe = gpu.host.new_list().unwrap();
        unsafe {
            observe.list.ResourceBarrier(&[transition(&output.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            observe.list.CopyBufferRegion(&before.resource, 0, &output.resource, 0, 64);
            observe.list.ResourceBarrier(&[transition(&output.resource, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        }
        observe.close();
        let b = b.parts();
        let mut runs = b.clone();
        runs.extend([&observe, &a]);
        runs.extend(b);
        gpu.host.execute(&runs);
        let misses = unsafe { before.data.cast::<[u32; 16]>().read() };
        let result = unsafe { output.data.cast::<[u32; 16]>().read() };
        for at in [src, dst, copy] { assert!(!freed(at)); }
        gputest::check("ray query against a pre-recorded TLAS and its deferred clone");
        for words in misses.chunks_exact(4) { assert_eq!(words[..3], [0, u32::MAX, 1]); }
        for words in result.chunks_exact(4) { assert_eq!(words[..3], [1f32.to_bits(), expected, 2]); }
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_repeated_tlas_translates_each_occurrence() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let block = as_block(1 << 20);
        let src = unsafe { block.GetGPUVirtualAddress() };
        let b = gpu.host.new_list().unwrap();
        blas(ready, &b, &block, 1 << 20, false, &[]);
        let offset = local(&b, src).unwrap().range.as_ref().unwrap().at as u32;
        b.close();
        let t = gpu.host.new_list().unwrap();
        let top = as_block(1 << 20);
        let dst = unsafe { top.GetGPUVirtualAddress() };
        let header = [0u64; 3];
        let mut job = job(&t, dst, header.as_ptr() as u64).unwrap();
        let (input, ptr) = t.scratch(64).unwrap();
        let mut instance = [0u32; 16];
        for i in [0, 5, 10] { instance[i] = 1f32.to_bits(); }
        instance[12] = 0xff00_0000;
        instance[14] = src as u32;
        instance[15] = (src >> 32) as u32;
        unsafe { ptr.copy_from_nonoverlapping(instance.as_ptr().cast(), 64) };
        job.count = 1;
        job.instances = Some((input, 0));
        size_job(ready, &mut job);
        job.block = Some(top);
        record_jobs(ready, &t, vec![job], false);
        t.close();
        let array = arrays()[&dst].clone();
        let back = post_build(1).unwrap();
        let readers = [0, 4].map(|at| {
            let l = gpu.host.new_list().unwrap();
            unsafe {
                l.list.ResourceBarrier(&[transition(&ready.copies._pool, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                l.list.CopyBufferRegion(&back.resource, at, &ready.copies._pool, array.at, 4);
                l.list.ResourceBarrier(&[transition(&ready.copies._pool, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            }
            l.close();
            l
        });
        gpu.host.execute(&[&t, &readers[0], &b, &t, &readers[1]]);
        let actual = unsafe { back.data.cast::<[u32; 2]>().read() };
        for at in [src, dst] { assert!(!freed(at)); }
        gputest::check("same TLAS list run twice around a BLAS build");
        assert_eq!(actual, [NONE, offset]);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_prerecorded_tlas_uses_submitted_blas_only() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        for submit in [false, true] {
            let block = as_block(1 << 20);
            let dest = unsafe { block.GetGPUVirtualAddress() };
            let a = gpu.host.new_list().unwrap();
            blas(ready, &a, &block, 1 << 20, false, &[]);
            a.close();
            let b = gpu.host.new_list().unwrap();
            let header = [0u64; 3];
            let mut top = job(&b, 0, header.as_ptr() as u64).unwrap();
            let (input, ptr) = b.scratch(64).unwrap();
            let mut instance = [0u32; 16];
            for i in [0,5,10] { instance[i] = 1f32.to_bits(); }
            instance[12] = 0xff00_0000;
            instance[14] = dest as u32;
            instance[15] = (dest >> 32) as u32;
            unsafe { ptr.copy_from_nonoverlapping(instance.as_ptr().cast(), 64) };
            top.count = 1;
            top.instances = Some((input, 0));
            size_job(ready, &mut top);
            let tlas = as_block(top.info.ResultDataMaxSizeInBytes);
            let name = unsafe { tlas.GetGPUVirtualAddress() };
            top.dest = name;
            top.block = Some(tlas);
            record_jobs(ready, &b, vec![top], false);
            b.close();
            if submit { gpu.host.execute(&[&a, &b]); } else { a.reset(); gpu.host.execute(&[&b]); }
            gputest::check("pre-recorded consumer TLAS");
            let built = map_read()[&name].submitted.clone().unwrap();
            assert_eq!(built.holds.as_ref().unwrap()._buffers.contains(&block), submit);
            for at in [name, dest] { assert!(!freed(at)); }
        }
    }

    #[test]
    #[ignore = "needs the card"]
    #[cfg(feature = "diagnostics")]
    fn device_discarded_geometry_is_not_published() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let b = as_block(1 << 20);
        let at = unsafe { b.GetGPUVirtualAddress() };
        let list = gpu.host.new_list().unwrap();
        blas(ready, &list, &b, 1 << 20, false, &[]);
        list.close();
        list.reset();
        assert!(made_at(at).is_none());
        blas(ready, &list, &b, 1 << 20, false, &[]);
        list.close();
        gpu.host.execute(&[&list]);
        assert_eq!(made_at(at).unwrap().geometries.len(), 1);
        assert!(!freed(at));
        assert!(made_at(at).is_none());
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_update_without_a_prior_capacity_uses_its_extent() {
        let _gpu = gputest::gpu();
        let (_, output) = CompactionSizes::record(true, SizeQuery::Capacity, 4096, None, None, &mut 0);
        assert_eq!(output.query_slot, None);
        assert_eq!(CompactionSizes::qword(&output.answer.unwrap()), 4096);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_update_of_compacted_destination_answers_size() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let extent = 1 << 20;
        let b = as_block(extent);
        let d = as_block(extent);
        let (source, dest) = unsafe { (b.GetGPUVirtualAddress(), d.GetGPUVirtualAddress()) };
        let l = gpu.host.new_list().unwrap();
        let mut answer = u64::MAX;
        let addr = (&raw mut answer) as u64;
        crate::shadow::register(0, addr, 8);
        blas(ready, &l, &b, extent, false, &[]);
        copy_on(ready, &l, dest, source, 1);
        assert!(!standing(&l, dest).unwrap().compactable);
        blas(ready, &l, &d, extent, true, &[addr]);
        l.close();
        gpu.host.execute(&[&l]);
        crate::shadow::unregister(0, addr);
        for at in [source, dest] { assert!(!freed(at)); }
        gputest::check("update of the compact copy");
        assert_eq!(answer, extent);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_freed_name_not_republished_on_submission() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let b = as_block(1 << 20);
        let address = unsafe { b.GetGPUVirtualAddress() };
        let l = gpu.host.new_list().unwrap();
        blas(ready, &l, &b, 1 << 20, false, &[]);
        l.close();
        assert!(!freed(address));
        gpu.host.execute(&[&l]); // still holds its own resources, not the name
        let next = gpu.host.new_list().unwrap();
        assert!(standing(&next, address).is_none());
        gputest::check("submitting a build whose guest allocation has ended");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_advertised_capacity_survives_update_and_compact() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let b = as_block(1 << 20);
        let source = unsafe { b.GetGPUVirtualAddress() };
        let l = gpu.host.new_list().unwrap();
        let mut answer = 0u64;
        let addr = (&raw mut answer) as u64;
        crate::shadow::register(0, addr, 8);
        blas(ready, &l, &b, 1 << 20, false, &[addr]);
        l.close();
        gpu.host.execute(&[&l]);
        crate::shadow::unregister(0, addr);
        assert_ne!(answer, 0);
        let full = standing(&l, source).unwrap();
        let measured = CompactionSizes::qword(full.sizes.build.as_ref().unwrap());
        let target = as_block(answer);
        let dest = unsafe { target.GetGPUVirtualAddress() };
        l.reset();
        blas(ready, &l, &b, 1 << 20, true, &[]);
        copy_on(ready, &l, dest, source, 1);
        assert!(
            standing(&l, dest).is_some_and(|s| !s.top && s.gpu == dest),
            "copy missing at advertised size {answer}"
        );
        assert!(measured > 0 && measured < answer);

        let header = [0u64; 3];
        let mut top = job(&l, 0, header.as_ptr() as u64).unwrap();
        let (input, ptr) = l.scratch(64).unwrap();
        let mut instance = [0u32; 16];
        for i in [0, 5, 10] {
            instance[i] = 1f32.to_bits();
        }
        instance[12] = 0x7f00_0000;
        instance[14] = dest as u32;
        instance[15] = (dest >> 32) as u32;
        unsafe { ptr.copy_from_nonoverlapping(instance.as_ptr().cast(), 64) };
        top.count = 1;
        top.instances = Some((input, 0));
        size_job(ready, &mut top);
        let tlas = as_block(top.info.ResultDataMaxSizeInBytes);
        top.dest = unsafe { tlas.GetGPUVirtualAddress() };
        let top_name = top.dest;
        top.block = Some(tlas);
        record_jobs(ready, &l, vec![top], false);
        l.close();
        gpu.host.execute(&[&l]);
        assert!(map_read().get(&dest).unwrap().submitted.is_some());
        let built = map_read()[&top_name].submitted.clone().unwrap();
        assert!(built.holds.as_ref().unwrap()._buffers.contains(&target));
        // A discarded rebuild must not release the visible heap view's BLAS holds.
        let shown_holds = || {
            heap_slots().as_ref().unwrap().built[&top_name]
                .deps.lock().unwrap()
                .holds
                .clone()
                .unwrap()
        };
        let published = shown_holds();
        l.reset();
        let mut empty = job(&l, top_name, header.as_ptr() as u64).unwrap();
        size_job(ready, &mut empty);
        empty.block = Some(standing(&l, top_name).unwrap().resource.clone());
        record_jobs(ready, &l, vec![empty], false);
        l.close();
        l.reset();
        assert!(Arc::ptr_eq(&published, &shown_holds()));
        for at in [source, dest, top_name] {
            assert!(!freed(at));
        }
        gputest::check("TLAS with a compacted, updated BLAS");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_abandoned_build_cannot_supply_update_size() {
        let gpu = gputest::gpu();
        let ready = READY.get_or_init(make_ready).as_ref().unwrap();
        let b = as_block(1 << 20);
        let a = gpu.host.new_list().unwrap();
        let mut direct = 0u64;
        let mut staging = 0u64;
        let dst = (&raw mut direct) as u64;
        let slot = (&raw mut staging) as usize;
        crate::shadow::register(0, dst, 8);
        assert!(crate::regions::take(slot, 8));
        crate::shadow::register(0, slot as u64, 8);
        blas(ready, &a, &b, 1 << 20, false, &[dst]);
        a.close();
        gpu.host.execute(&[&a]);
        let advertised = direct;
        assert_ne!(advertised, 0);
        for reset in [true, false] {
            let other = gpu.host.new_list().unwrap();
            blas(ready, &other, &b, 1 << 19, false, &[]);
            let address = unsafe { b.GetGPUVirtualAddress() };
            assert_eq!(standing(&other, address).unwrap().size, 1 << 19);
            other.close();
            let update = if reset {
                other.reset();
                other
            } else {
                drop(other);
                gpu.host.new_list().unwrap()
            };
            direct = 0;
            staging = 0;
            blas(ready, &update, &b, 1 << 20, true, &[dst, slot as u64]);
            update.close();
            gpu.host.execute(&[&update]);
            assert_eq!((direct, staging), (advertised, advertised));
        }
        crate::shadow::unregister(0, dst);
        crate::shadow::unregister(0, slot as u64);
        assert!(crate::regions::untake(slot));
        assert!(!freed(unsafe { b.GetGPUVirtualAddress() }));
        gputest::check("both size paths after an abandoned replacement build");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_size_then_copy_lands_final_destination() {
        let gpu = gputest::gpu();
        let mut word = 0u64;
        let addr = (&raw mut word) as usize;
        let mut y = 913u64;
        let from = (&raw mut y) as u64;
        crate::shadow::register(0, from, 8);
        for (recognised, recycled) in [(true, false), (false, false), (false, true)] {
            word = 17;
            assert!(crate::regions::take(addr, 8));
            if recognised { crate::copyback::readbacks::created(addr, 8, false); }
            crate::shadow::register(0, addr as u64, 8);
            let list = crate::list::TestList::new();
            emit_mirrored_size(&list, addr as u64);
            list.copy_region(addr as u64, from, 8);
            list.close();
            if recycled {
                crate::shadow::unregister(0, addr as u64);
                crate::shadow::register(0, addr as u64, 8);
            }
            gpu.host.execute(&list.parts()); // synchronous fence and landing
            if recognised { assert!(crate::copyback::readbacks::released(addr)); }
            crate::shadow::unregister(0, addr as u64);
            assert!(crate::regions::untake(addr));
            assert_eq!(word, if recycled { 17 } else { y }, "recognised={recognised}, recycled={recycled}");
        }
        crate::shadow::unregister(0, from);
        gputest::check("postbuild size overwritten by a guest buffer copy");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_mirrored_size_copy_obeys_gpu_order() {
        mirrored_size_then_copy(false);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_mirrored_size_then_copy_memory_to_memory_x() {
        mirrored_size_then_copy(true);
    }

    fn mirrored_size_then_copy(memory_to_memory: bool) {
        let gpu = gputest::gpu();
        let mut words = [17u64, 913];
        let s = words.as_mut_ptr() as u64;
        let d = s + 8;
        for at in [s, d] { crate::shadow::register(0, at, 8); }
        for same_list in [true, false] {
            for read in [true, false] {
                words = [17, 913];
                let a = crate::list::TestList::new();
                let b = crate::list::TestList::new();
                let copy = |guest: &crate::list::TestList| {
                    let (to, from) = if read { (d, s) } else { (s, d) };
                    if memory_to_memory {
                        guest.copy_memory(to, from, 8);
                    } else {
                        guest.copy_region(to, from, 8);
                    }
                };
                if !same_list { copy(&b); }
                crate::list::with_rt_recording(a.0, |l| { give_size(l, s, &retained(256)); false }).unwrap();
                if same_list { copy(&a); }
                for guest in [&a, &b] { guest.close(); }
                let mut runs = a.parts();
                runs.extend(b.parts());
                gpu.host.execute(&runs);
                assert_eq!(words, if read { [256, 256] } else { [913, 913] }, "same_list={same_list}, read={read}");
            }
        }
        for at in [s, d] { crate::shadow::unregister(0, at); }
        gputest::check("ordinary mirrored copy after a size write");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_partial_fill_and_host_read_see_mirrored_size() {
        let gpu = gputest::gpu();
        let mut size = 17u64;
        let s = (&raw mut size) as u64;
        crate::shadow::register(0, s, 8);
        for host_read in [false, true] {
            size = 17;
            let mut observed = 0xffu8;
            let dst = (&raw mut observed) as usize;
            let guest = crate::list::TestList::new();
            crate::list::with_rt_recording(guest.0, |l| { give_size(l, s, &retained(256)); false }).unwrap();
            let suffix = crate::list::host_list(guest.0).unwrap();
            let src = (s + 1) as *const u8; // Second byte changes from 0 to 1.
            if host_read {
                suffix.defer_host_read(src, 1, move || {
                    // SAFETY: both bytes remain live through synchronous execution.
                    unsafe { (dst as *mut u8).write(((s + 1) as *const u8).read()) };
                });
            } else {
                suffix.defer_fill(dst as *mut u8, src, 1, crate::host::StepFrom::FillRoot);
            }
            guest.close();
            gpu.host.execute(&guest.parts());
            assert_eq!((size, observed), (256, 1), "host_read={host_read}");
        }
        crate::shadow::unregister(0, s);
        gputest::check("CPU access partially overlapping a mirrored size");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_mirrored_size_split_is_one_guest_submission() {
        let _gpu = gputest::gpu();
        assert!(crate::host::late());
        let mut words = [17u64, 0, 913];
        let s = words.as_mut_ptr() as u64;
        let d = s + 8;
        crate::shadow::register(0, s, 8);
        let a = crate::list::TestList::new();
        let b = crate::list::TestList::new();
        crate::list::with_rt_recording(a.0, |l| { give_size(l, s, &retained(256)); false }).unwrap();
        a.copy_memory(d, s, 8);
        b.copy_memory(s, s + 16, 8);
        for list in [&a, &b] { list.close(); }
        crate::queue::test_submit_at_landing(a.0, b.0);
        crate::shadow::unregister(0, s);
        assert_eq!(words, [913, 256, 913], "B's write ran between A's size and its copy");
        gputest::check("same-queue submission during a mirrored prefix landing");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_queue_signal_cannot_bisect_mirrored_submission() {
        let _gpu = gputest::gpu();
        assert!(crate::host::late());
        crate::host::settle_for_fence();
        let fence = crate::fence::TestFence::new();
        let mut words = [17u64, 0, u64::MAX, u64::MAX];
        let s = words.as_mut_ptr() as u64;
        crate::shadow::register(0, s, 8);
        let guest = crate::list::TestList::new();
        guest.copy_memory(s + 16, fence.address(), 8);
        crate::list::with_rt_recording(guest.0, |l| { give_size(l, s, &retained(256)); false }).unwrap();
        guest.copy_memory(s + 8, s, 8); // Forces the prefix to land.
        guest.copy_memory(s + 24, fence.address(), 8);
        guest.close();
        crate::queue::test_signal_across_split(guest.0, fence.0);
        crate::shadow::unregister(0, s);
        assert_eq!(words, [256, 256, 1, 1], "signal ran between the two fence reads");
        gputest::check("same-queue signal during a mirrored prefix landing");
    }

    fn emit_mirrored_size(list: &crate::list::TestList, dest: u64) {
        crate::list::with_rt_recording(list.0, |l| { give_size(l, dest, &retained(256)); false }).unwrap();
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_split_suffix_owns_replay_leases() {
        let gpu = gputest::gpu();
        let list = crate::list::TestList::new();
        let mut words = [17u64, 0];
        let s = words.as_mut_ptr() as u64;
        crate::shadow::register(0, s, 8);
        let backing = gputest::buffer(gpu.device(), D3D12_HEAP_TYPE_UPLOAD, 256,
            D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut pool = None;
        crate::list::with_state(list.0, |_, state| {
            pool = Some(crate::descriptor::stage::replay_pool::Pool::record(state, Some(backing)));
        });
        let pool = pool.unwrap();
        emit_mirrored_size(&list, s);
        list.copy_memory(s + 8, s, 8);
        list.close();
        let (mut parts, _) = crate::list::detach(&[list.0]);
        assert_eq!(parts.len(), 2);
        let suffix = parts.pop().unwrap();
        gpu.host.execute(&[parts[0].host()]);
        assert_eq!(words, [256, 0]);
        drop(parts);
        drop(list);
        // Neither the guest nor the landed prefix can keep the slots alive.
        pool.churn();
        pool.check(false);
        gpu.host.execute(&[suffix.host()]);
        drop(suffix);
        pool.check(true);
        crate::shadow::unregister(0, s);
        assert_eq!(words, [256, 256]);
        gputest::check("suffix descriptor and backing resource lifetime");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_repeated_split_list_in_one_execute() {
        crate::queue::split_tests::repeat_split(emit_mirrored_size);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_present_x_cannot_show_a_split_prefix() {
        crate::queue::split_tests::present_at_split(emit_mirrored_size);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_suspend_waits_for_the_split_suffix() {
        crate::queue::split_tests::suspend_at_split(emit_mirrored_size);
    }

    /// How 256 reaches the word the CPU reads.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Route {
        /// A size emitted straight into ordinary mirrored memory.
        Direct,
        /// A size emitted into GPU-owned staging S, then
        /// CopyBufferRegion(R <- S) into ordinary memory.
        Copied,
        /// A size emitted into GPU-owned staging and read through its CPU
        /// mirror.
        Staging,
        /// CopyBufferRegion(R <- object) from a buffer object's copy, on
        /// the card, into ordinary memory.
        Object,
        /// CopyTextureRegion of a texture whose first qword is 256 into an
        /// ordinary buffer.
        Texture,
        /// CopyBufferRegion(R <- M) between ordinary memory, M holding 256:
        /// made on the CPU when the list is prepared. No output, but a
        /// title copy all the same: it lands behind an earlier
        /// bottom-of-pipe write to its destination.
        Cpu,
    }

    #[derive(Clone, Copy, Debug)]
    enum Around {
        /// CopyMemoryToMemoryX(out <- destination) after the output.
        ReadAfter,
        /// Write64(destination, 17) before the output.
        WriteBefore,
        /// Write64(destination, 913) after the output.
        WriteAfter,
    }

    /// How the commands are spread over one queue.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Shape {
        /// One list, one Execute.
        List,
        /// A list each, one Execute.
        Lists,
        /// A list each; the second Execute starts at the later of the pair.
        /// As flights the first is kept in the air until the second has
        /// decided whether to wait for it
        /// (`split_tests::execute_behind_pending`).
        Executes,
    }

    const SHAPES: [Shape; 3] = [Shape::List, Shape::Lists, Shape::Executes];

    /// One or two guest Executes of `lists`, the second from `later` on.
    /// With two flights: whether the second waited for the first, which
    /// has landed once the word at `marker` is set.
    fn run_shape(lists: &[crate::list::TestList], shape: Shape, later: usize, late: bool, marker: u64) -> Option<bool> {
        use crate::queue::split_tests::{execute_batches, execute_behind_pending};
        let batch: Vec<_> = lists.iter().map(|l| l.0).collect();
        match shape {
            Shape::Executes if late => {
                // SAFETY: the caller's word, live through the Executes.
                let pending = move || unsafe { (marker as *const u64).read_volatile() } == 0;
                Some(execute_behind_pending(&batch[..later], &batch[later..], pending))
            }
            Shape::Executes => {
                execute_batches(&[&batch[..later], &batch[later..]], late);
                None
            }
            _ => {
                execute_batches(&[&batch], late);
                None
            }
        }
    }

    // One queue, no racing thread. The first list also sets a marker word
    // and a last list with an unrelated write always trails, so the output
    // is never in a batch's last list by accident. `primed` lands a first
    // 256 before, so a mirror already holds it when the bottom-of-pipe
    // write puts 17 in title memory. Returns the destination, the reader's
    // word, and with two flights whether the second waited for the first.
    fn output_destination(route: Route, around: Around, shape: Shape, late: bool, primed: bool) -> ([u64; 2], Option<bool>) {
        use crate::list::TestList;
        use crate::queue::split_tests::{Target, execute_batches};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_UNORM;
        let gpu = gputest::gpu();
        let mut staging = 5u64;
        let s = (&raw mut staging) as u64;
        let mut source = 256u64;
        let o = (&raw mut source) as u64;
        let mut stack = [5u64, 0, 0, 0];
        // The texture's destination is a title buffer; the others' are words here.
        let texture = (route == Route::Texture).then(|| {
            let target = Target::of(DXGI_FORMAT_R16G16B16A16_UNORM);
            let init = gpu.host.new_list().unwrap();
            target.clear(&init, [256. / 65535., 0., 0., 0.]);
            init.close();
            gpu.host.execute(&[&init]);
            let (buffer, at) = Target::buffer(32);
            // SAFETY: the buffer's own 32 bytes.
            unsafe { (at as *mut [u64; 4]).write(stack) };
            (target, buffer, at)
        });
        let r = texture.as_ref().map_or(stack.as_mut_ptr() as u64, |t| t.2);
        let (out, elsewhere, marker) = (r + 8, r + 16, r + 24);
        let owned = matches!(route, Route::Copied | Route::Staging);
        if owned {
            assert!(crate::regions::take(s as usize, 8));
            crate::shadow::register(0, s, 8);
        }
        let object = (route == Route::Object).then(|| {
            let object = crate::bufobj::Object::new(o as usize, 8, 0, 0, crate::bufobj::Heap::WcHeap, false, false);
            assert!(crate::bufobj::created(&object).is_empty());
            crate::shadow::register_object(object);
        });
        if texture.is_none() { crate::shadow::register(0, r, 32); }
        if route == Route::Cpu { crate::shadow::register(0, o, 8); }
        let dest = if route == Route::Staging { s } else { r };
        let output = |emit: &TestList, copy: &TestList| match route {
            Route::Direct => emit_mirrored_size(emit, r),
            Route::Copied => {
                emit_mirrored_size(emit, s);
                copy.copy_region(r, s, 8);
            }
            Route::Staging => emit_mirrored_size(emit, s),
            Route::Object | Route::Cpu => copy.copy_region(r, o, 8),
            Route::Texture => {
                let (target, buffer, _) = texture.as_ref().unwrap();
                copy.read_texture(buffer.0, 0, target.0, DXGI_FORMAT_R16G16B16A16_UNORM.0 as u32, 1);
            }
        };
        if primed {
            let first = TestList::new();
            output(&first, &first);
            first.close();
            execute_batches(&[&[first.0]], late);
        }
        let lists: Vec<TestList> = (0..5).map(|_| TestList::new()).collect();
        let at = |i: usize| &lists[if shape == Shape::List { 0 } else { i }];
        lists[0].write_value(marker, 1);
        if matches!(around, Around::WriteBefore) { at(0).write_value(dest, 17); }
        output(at(1), at(2));
        match around {
            Around::ReadAfter => at(3).copy_memory(out, dest, 8),
            Around::WriteAfter => at(3).write_value(dest, 913),
            Around::WriteBefore => {}
        }
        lists[4].write_value(elsewhere, 1);
        for list in &lists { list.close(); }
        let later = if matches!(around, Around::WriteBefore) { 1 } else { 3 };
        let waited = run_shape(&lists, shape, later, late, marker);
        // SAFETY: the words' memory, the stack's or the live buffer's.
        let words = unsafe { (r as *const [u64; 4]).read_volatile() };
        if texture.is_none() { crate::shadow::unregister(0, r); }
        if object.is_some() {
            crate::shadow::unregister(0, o);
            assert!(crate::bufobj::released(o as usize).is_some());
        }
        if route == Route::Cpu { crate::shadow::unregister(0, o); }
        if owned {
            crate::shadow::unregister(0, s);
            assert!(crate::regions::untake(s as usize));
        }
        assert_eq!(words[2..], [1, 1]);
        ([if route == Route::Staging { staging } else { words[0] }, words[1]], waited)
    }

    fn each_output_destination(around: Around, expect: impl Fn([u64; 2]) -> bool, must_wait: impl Fn(Route) -> bool) {
        let mut wrong = Vec::new();
        for route in [Route::Direct, Route::Copied, Route::Staging, Route::Object, Route::Texture, Route::Cpu] {
            for shape in SHAPES {
                for (late, primed) in [(false, false), (false, true), (true, false), (true, true)] {
                    let (got, waited) = output_destination(route, around, shape, late, primed);
                    let decided = waited != Some(false) || !must_wait(route);
                    if !expect(got) || !decided {
                        wrong.push(format!("{route:?} {shape:?} late={late} primed={primed}: {got:?} waited={waited:?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{around:?}: {wrong:#?}");
    }

    // Review case 1 of 3678d183 is `Copied`, `Lists`: A emits 256 into
    // owned S, B copies R <- S on the card, C copies out <- R on the CPU.
    // C must not be prepared before B has landed. Review case 2 of
    // c7ecbdec is `Object`: the copy's source is not the GPU's, its
    // destination lands all the same. Only the staging reader is a card
    // copy, which needs no wait.
    #[test]
    #[ignore = "needs the card"]
    fn device_output_lands_before_cpu_reader() {
        each_output_destination(Around::ReadAfter, |got| got == [256, 256], |route| !matches!(route, Route::Staging | Route::Cpu));
        gputest::check("CPU reader after an output");
    }

    // Review case 2 of 3678d183 is `Copied`, `List`: Write64(R, 17), emit
    // 256 into owned S, copy R <- S. Review case 1 of c7ecbdec is
    // `Texture`, `Lists`, waited for: list A's Write64(R, 17), list B's
    // texture read back to R. The earlier bottom-of-pipe write must not
    // land over the later output, and a mirror must be prepared with it.
    #[test]
    #[ignore = "needs the card"]
    fn device_output_lands_after_earlier_bottom_write() {
        each_output_destination(Around::WriteBefore, |got| got[0] == 256, |_| true);
        gputest::check("bottom-of-pipe write before an output");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_output_lands_before_later_bottom_write() {
        each_output_destination(Around::WriteAfter, |got| got[0] == 913, |_| false);
        gputest::check("bottom-of-pipe write after an output");
    }

    fn emit_size(list: &crate::list::TestList, dest: u64, value: u64) {
        crate::list::with_rt_recording(list.0, |l| { give_size(l, dest, &retained(value)); false }).unwrap();
    }

    // Review case 3 of c7ecbdec. Only the first 8 of 16 bytes at S are
    // GPU-owned staging. A size is emitted there, then all 16 bytes are
    // copied to ordinary memory: not wholly the GPU's, so on the CPU. The
    // copy must not be prepared before the size has landed in S.
    #[test]
    #[ignore = "needs the card"]
    fn device_cpu_copy_across_staging_waits_for_its_size() {
        use crate::list::TestList;
        let _gpu = gputest::gpu();
        let mut wrong = Vec::new();
        for memory_to_memory in [false, true] {
            for shape in SHAPES {
                for late in [false, true] {
                    let mut pair = [5u64, 3];
                    let s = pair.as_mut_ptr() as u64;
                    let mut words = [0u64; 4];
                    let r = words.as_mut_ptr() as u64;
                    let (elsewhere, marker) = (r + 16, r + 24);
                    assert!(crate::regions::take(s as usize, 8));
                    crate::shadow::register(0, s, 8);
                    crate::shadow::register(0, r, 32);
                    let lists: Vec<TestList> = (0..3).map(|_| TestList::new()).collect();
                    let at = |i: usize| &lists[if shape == Shape::List { 0 } else { i }];
                    lists[0].write_value(marker, 1);
                    emit_mirrored_size(at(0), s);
                    if memory_to_memory { at(1).copy_memory(r, s, 16) } else { at(1).copy_region(r, s, 16) }
                    lists[2].write_value(elsewhere, 1);
                    for list in &lists { list.close(); }
                    let waited = run_shape(&lists, shape, 1, late, marker);
                    crate::shadow::unregister(0, r);
                    crate::shadow::unregister(0, s);
                    assert!(crate::regions::untake(s as usize));
                    if (pair, words) != ([256, 3], [256, 3, 1, 1]) || waited == Some(false) {
                        wrong.push(format!("memory_to_memory={memory_to_memory} {shape:?} late={late}: {pair:?} {words:?} waited={waited:?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        gputest::check("CPU copy of a range partly in staging");
    }

    // Review case 4 of c7ecbdec. A size is emitted into staging S (no
    // readback object), which schedules its qword's hand-back. Then
    // Write64(S, 17), then a card copy of 512 from another owned buffer
    // into S. The copy changes what is handed back, so it lands after the
    // write: S ends at 512. `Executes`: the size has landed before; the
    // write is in the air when the copy is submitted.
    #[test]
    #[ignore = "needs the card"]
    fn device_card_copy_over_a_staged_size_lands_in_order() {
        use crate::list::TestList;
        use crate::queue::split_tests::execute_batches;
        let _gpu = gputest::gpu();
        let mut wrong = Vec::new();
        for shape in SHAPES {
            for late in [false, true] {
                let mut staging = 5u64;
                let s = (&raw mut staging) as u64;
                let mut other = 5u64;
                let t = (&raw mut other) as u64;
                let mut words = [0u64; 2];
                let (elsewhere, marker) = (words.as_mut_ptr() as u64, words.as_mut_ptr() as u64 + 8);
                for at in [s, t] {
                    assert!(crate::regions::take(at as usize, 8));
                    crate::shadow::register(0, at, 8);
                }
                let first = TestList::new();
                emit_size(&first, t, 512);
                if shape == Shape::Executes { emit_mirrored_size(&first, s); }
                first.close();
                execute_batches(&[&[first.0]], late);
                let lists: Vec<TestList> = (0..4).map(|_| TestList::new()).collect();
                let at = |i: usize| &lists[if shape == Shape::List { 0 } else { i }];
                if shape != Shape::Executes { emit_mirrored_size(at(0), s); }
                lists[1].write_value(marker, 1);
                at(1).write_value(s, 17);
                at(2).copy_region(s, t, 8);
                lists[3].write_value(elsewhere, 1);
                for list in &lists { list.close(); }
                let waited = run_shape(&lists[if shape == Shape::Executes { 1 } else { 0 }..], shape, 1, late, marker);
                for at in [s, t] {
                    crate::shadow::unregister(0, at);
                    assert!(crate::regions::untake(at as usize));
                }
                if (staging, other, words) != (512, 512, [1, 1]) || waited == Some(false) {
                    wrong.push(format!("{shape:?} late={late}: {staging} {other} {words:?} waited={waited:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        gputest::check("card copy into a staged size behind a bottom-of-pipe write");
    }

    // Review case 1 of 812b48a0. B, CopyBufferRegion(S <- T) with 512 in T,
    // is recorded and closed while S is plain GPU-owned memory. Then A is
    // recorded: it emits 256 into S, which stages the qword. A runs, then
    // B: the card has 512 in S, and title memory must too, though B knew of
    // no staging when it was recorded. A CPU copy of 16 bytes from S (its
    // first 8 the GPU's) reads it: in a later Execute, later in the batch,
    // or recorded in B's own list right behind the card copy. B may also
    // hold a Write64(S, 17) before its copy, or a Write64(S, 913) after it:
    // they land in that order though nothing was staged when B was cut.
    #[test]
    #[ignore = "needs the card"]
    fn device_copy_recorded_before_its_destination_was_staged_lands() {
        use crate::list::TestList;
        use crate::queue::split_tests::execute_batches;
        let _gpu = gputest::gpu();
        let mut wrong = Vec::new();
        for (same_list, one_execute, late, write) in (0..24).map(|i| (i & 1 != 0, i & 2 != 0, i & 4 != 0, i >> 3)) {
            {
                {
                    let mut pair = [5u64, 3];
                    let s = pair.as_mut_ptr() as u64;
                    let mut other = 5u64;
                    let t = (&raw mut other) as u64;
                    let mut out = [0u64; 2];
                    let r = out.as_mut_ptr() as u64;
                    for at in [s, t] {
                        assert!(crate::regions::take(at as usize, 8));
                        crate::shadow::register(0, at, 8);
                    }
                    crate::shadow::register(0, r, 16);
                    let first = TestList::new();
                    emit_size(&first, t, 512);
                    first.close();
                    execute_batches(&[&[first.0]], late);
                    let b = TestList::new();
                    if write == 1 { b.write_value(s, 17); }
                    b.copy_region(s, t, 8);
                    if write == 2 { b.write_value(s, 913); }
                    if same_list { b.copy_region(r, s, 16); }
                    b.close();
                    let a = TestList::new();
                    emit_mirrored_size(&a, s);
                    a.close();
                    let c = TestList::new();
                    if !same_list { c.copy_region(r, s, 16); }
                    c.close();
                    if one_execute {
                        execute_batches(&[&[a.0, b.0, c.0]], late);
                    } else {
                        execute_batches(&[&[a.0], &[b.0], &[c.0]], late);
                    }
                    crate::shadow::unregister(0, r);
                    for at in [s, t] {
                        crate::shadow::unregister(0, at);
                        assert!(crate::regions::untake(at as usize));
                    }
                    let last = if write == 2 { 913 } else { 512 };
                    if (pair, out) != ([last, 3], [last, 3]) {
                        wrong.push(format!("same_list={same_list} one_execute={one_execute} late={late} write={write}: {pair:?} {out:?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        gputest::check("card copy recorded before its destination was staged");
    }

    // Review case 2 of 812b48a0. A size is emitted into S. Write64 puts
    // 0x1122334400000011 in title memory there (the card does not see it).
    // Then a card copy writes the low 4 bytes of 512 into S: only those 4
    // bytes come back, and the upper half keeps what the write left.
    #[test]
    #[ignore = "needs the card"]
    fn device_partial_card_copy_into_a_staged_qword_lands_its_bytes_only() {
        use crate::list::TestList;
        use crate::queue::split_tests::execute_batches;
        let _gpu = gputest::gpu();
        let mut wrong = Vec::new();
        for shape in SHAPES {
            for late in [false, true] {
                let mut staging = 5u64;
                let s = (&raw mut staging) as u64;
                let mut other = 5u64;
                let t = (&raw mut other) as u64;
                for at in [s, t] {
                    assert!(crate::regions::take(at as usize, 8));
                    crate::shadow::register(0, at, 8);
                }
                let first = TestList::new();
                emit_size(&first, t, 512);
                first.close();
                execute_batches(&[&[first.0]], late);
                let lists: Vec<TestList> = (0..3).map(|_| TestList::new()).collect();
                let at = |i: usize| &lists[if shape == Shape::List { 0 } else { i }];
                emit_mirrored_size(at(0), s);
                at(1).write_value(s, 0x1122_3344_0000_0011);
                at(2).copy_region(s, t, 4);
                for list in &lists { list.close(); }
                let batch: Vec<_> = lists.iter().map(|l| l.0).collect();
                match shape {
                    Shape::Executes => execute_batches(&[&batch[..1], &batch[1..2], &batch[2..]], late),
                    _ => execute_batches(&[&batch], late),
                }
                for at in [s, t] {
                    crate::shadow::unregister(0, at);
                    assert!(crate::regions::untake(at as usize));
                }
                if staging != 0x1122_3344_0000_0200 {
                    wrong.push(format!("{shape:?} late={late}: {staging:#018x}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        gputest::check("partial card copy into a staged qword");
    }

    // The other side of a title copy: Write64(M, 913) into an ordinary
    // mirror, then a card copy S <- M into a staged qword. The copy's source
    // goes up from title memory when its list is prepared, so the write
    // must have landed by then: S ends at 913, not at what M held.
    #[test]
    #[ignore = "needs the card"]
    fn device_card_copy_reads_its_source_behind_an_earlier_bottom_write() {
        use crate::list::TestList;
        use crate::queue::split_tests::execute_batches;
        let _gpu = gputest::gpu();
        let mut wrong = Vec::new();
        for shape in SHAPES {
            for late in [false, true] {
                let mut staging = 5u64;
                let s = (&raw mut staging) as u64;
                let mut words = [256u64, 0, 0];
                let m = words.as_mut_ptr() as u64;
                let (elsewhere, marker) = (m + 8, m + 16);
                assert!(crate::regions::take(s as usize, 8));
                crate::shadow::register(0, s, 8);
                crate::shadow::register(0, m, 24);
                let first = TestList::new();
                emit_mirrored_size(&first, s);
                first.close();
                execute_batches(&[&[first.0]], late);
                let lists: Vec<TestList> = (0..3).map(|_| TestList::new()).collect();
                let at = |i: usize| &lists[if shape == Shape::List { 0 } else { i }];
                lists[0].write_value(marker, 1);
                at(0).write_value(m, 913);
                at(1).copy_region(s, m, 8);
                lists[2].write_value(elsewhere, 1);
                for list in &lists { list.close(); }
                let waited = run_shape(&lists, shape, 1, late, marker);
                crate::shadow::unregister(0, m);
                crate::shadow::unregister(0, s);
                assert!(crate::regions::untake(s as usize));
                if (staging, words) != (913, [913, 1, 1]) || waited == Some(false) {
                    wrong.push(format!("{shape:?} late={late}: {staging} {words:?} waited={waited:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        gputest::check("card copy from a mirror behind a bottom-of-pipe write");
    }

    // Review case 3 of 812b48a0. A flight that writes 256 to ordinary
    // mirror A is in the air (the card is held). The next Execute copies
    // R <- A between two distinct ordinary mirrors: a CPU step as recorded,
    // which the planner takes to the card behind the flight, where it lands
    // by R's hand-back. Alone, or with a Write64(R, 913) after it, that is
    // what must happen (the promotion is counted). Behind a Write64(R, 17)
    // the write must land first: the Execute waits for it instead.
    #[test]
    #[ignore = "needs the card"]
    fn device_promoted_copy_lands_after_earlier_bottom_write() {
        use crate::list::TestList;
        use crate::queue::split_tests::execute_behind_pending;
        let gpu = gputest::gpu();
        assert!(crate::host::late() && gpu.host.card_ready());
        // Write-watched, as title GPU memory is: the plan is kept only where
        // the journal can say the title has not written the source since.
        let watched = || {
            use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
            const MEM_WRITE_WATCH: u32 = 0x20_0000;
            // SAFETY: a fresh reservation of the test's own.
            let at = unsafe { VirtualAlloc(std::ptr::null(), 64 << 10, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) };
            assert!(!at.is_null());
            at as u64
        };
        let (a, r) = (watched(), watched());
        let registered = [a, r];
        for &at in &registered { crate::shadow::register(0, at, 64); }
        let word = |at: u64| unsafe { (at as *const u64).read_volatile() };
        let mut wrong = Vec::new();
        for (before, after) in [(false, false), (false, true), (true, false)] {
            // Both mirrors take their page as title memory has it now: the
            // title writes neither before the copy is planned.
            for at in [a, r] { unsafe { (at as *mut u64).write_volatile(5) }; }
            let fresh = TestList::new();
            for at in [a, r] {
                let ask = crate::askwhy::Ask::sized(crate::askwhy::Who::CopySource, 64 << 10);
                crate::shadow::find(at, 8).unwrap().refresh(crate::list::host_list(fresh.0).unwrap(), at, 64 << 10, ask);
            }
            fresh.close();
            crate::queue::split_tests::execute_batches(&[&[fresh.0]], true);
            let first = TestList::new();
            emit_mirrored_size(&first, a);
            first.close();
            let second = TestList::new();
            if before { second.write_value(r, 17); }
            second.copy_region(r, a, 8);
            if after { second.write_value(r, 913); }
            second.close();
            let made = crate::host::card_copies_made();
            let waited = execute_behind_pending(&[first.0], &[second.0], move || word(a) != 256);
            let promoted = crate::host::card_copies_made() - made;
            let got = (word(a), word(r), promoted, waited);
            let expect = match (before, after) {
                (true, _) => (256, 256, 0, true),
                (_, true) => (256, 913, 1, false),
                _ => (256, 256, 1, false),
            };
            if got != expect { wrong.push(format!("before={before} after={after}: {got:?}, not {expect:?}")); }
        }
        for at in registered {
            crate::shadow::unregister(0, at);
            // SAFETY: the reservation made above, with nothing in the air.
            assert_ne!(unsafe { windows_sys::Win32::System::Memory::VirtualFree(at as *mut _, 0, windows_sys::Win32::System::Memory::MEM_RELEASE) }, 0);
        }
        assert!(wrong.is_empty(), "(A, R, promoted, waited) {wrong:#?}");
        gputest::check("title buffer copy the planner takes to the card");
    }

    // Only a pair on the same bytes is kept apart: sizes into other words,
    // a CPU copy and bottom-of-pipe writes elsewhere stay one submission.
    #[test]
    #[ignore = "needs the card"]
    fn device_sizes_on_other_bytes_share_a_submission() {
        let gpu = gputest::gpu();
        let mut staging = 0u64;
        let s = (&raw mut staging) as u64;
        let mut words = [17u64, 17, 913, 0, 0];
        let r = words.as_mut_ptr() as u64;
        assert!(crate::regions::take(s as usize, 8));
        crate::shadow::register(0, s, 8);
        crate::shadow::register(0, r, 40);
        let list = crate::list::TestList::new();
        list.write_value(r + 32, 1);
        emit_mirrored_size(&list, s);
        list.copy_region(r, s, 8);
        list.copy_region(r + 8, s, 8);
        list.copy_memory(r + 24, r + 16, 8);
        list.write_value(r + 32, 2);
        list.close();
        let split = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = split.clone();
        crate::host::AFTER_MIRRORED_LANDING.set(Some(Box::new(move || seen.set(true))));
        gpu.host.execute(&list.parts());
        drop(crate::host::AFTER_MIRRORED_LANDING.take());
        crate::shadow::unregister(0, r);
        crate::shadow::unregister(0, s);
        assert!(crate::regions::untake(s as usize));
        assert_eq!((staging, words), (256, [256, 256, 913, 913, 2]));
        assert!(!split.get(), "outputs on other bytes split the batch");
        gputest::check("sizes beside unrelated CPU steps and bottom-of-pipe writes");
    }

    // A's read is recorded *after* B has selected the same staging address.
    fn overlapping_staging(discard: bool) {
        let gpu = gputest::gpu();
        let a = crate::list::TestList::new();
        let b = crate::list::TestList::new();
        let mut staging = 0u64;
        let mut readback = 0u64;
        let addr = (&raw mut staging) as usize;
        let dst = (&raw mut readback) as u64;
        assert!(crate::regions::take(addr, 8));
        crate::shadow::register(0, addr as u64, 8);
        crate::shadow::register(0, dst, 8);
        emit_mirrored_size(&a, addr as u64);
        let c = crate::list::TestList::new();
        c.copy_region(dst, addr as u64, 8);
        c.close();
        crate::list::with_rt_recording(b.0, |l| { give_size(l, addr as u64, &retained(512)); false }).unwrap();
        b.close();
        if discard {
            b.reset();
        }
        a.copy_region(dst, addr as u64, 8);
        a.close();
        gpu.host.execute(&a.parts());
        assert_eq!(readback, 256, "A read the wrong staging write");
        if !discard {
            // Record the consumer before submitting B. Its source is B by execution order.
            gpu.host.execute(&[b.parts(), c.parts()].concat());
            assert_eq!(readback, 512);
        }
        crate::shadow::unregister(0, addr as u64);
        crate::shadow::unregister(0, dst);
        assert!(crate::regions::untake(addr));
        // Same address, now an ordinary CPU-backed buffer.
        staging = 17;
        a.reset();
        a.copy_region(dst, (&raw mut staging) as u64, 8);
        a.close();
        gpu.host.execute(&a.parts());
        assert_eq!(readback, 17);
        gputest::check("interleaved staging writes and storage reuse");
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_staging_interleaved_lists() {
        overlapping_staging(false);
    }

    #[test]
    #[ignore = "needs the card"]
    fn device_staging_discarded_writer() {
        overlapping_staging(true);
    }

    #[test]
    #[ignore = "needs the card: run under the GPU lock, --no-default-features (gputest.rs)"]
    fn device_retained_size_copied_to_shadow() {
        let gpu = gputest::gpu();
        let list = gpu.host.new_list().unwrap();
        let mut dest = [0u64; 2];
        let base = dest.as_mut_ptr() as u64;
        crate::shadow::register(0, base, 16);
        let source = retained(256);
        give_size(&list, base + 8, &source);
        assert!(list.kept_for_test(&source.0.resource));
        drop(source);
        list.close();
        gpu.host.execute(&[&list]);
        crate::shadow::unregister(0, base);
        gputest::check("copy from the full build's compacted-size slot");
        assert_eq!(dest, [0, 256]);
    }

    #[test]
    #[ignore = "needs the card: run under the GPU lock, --no-default-features (gputest.rs)"]
    fn device_staging_lands_each_submission_at_slot_reuse() {
        let gpu = gputest::gpu();
        let first = gpu.host.new_list().unwrap();
        let mut staging = 0u64;
        let addr = (&raw mut staging) as usize;
        assert!(crate::regions::take(addr, 8));
        crate::shadow::register(0, addr as u64, 8);
        let source = retained(256);
        give_size(&first, addr as u64, &source);
        drop(source);
        first.close();

        let next = crate::list::TestList::new();
        let mut readback = 0u64;
        crate::list::with_rt_recording(next.0, |l| { give_size(l, addr as u64, &retained(512)); false }).unwrap();
        crate::shadow::register(0, (&raw mut readback) as u64, 8);
        next.copy_region((&raw mut readback) as u64, addr as u64, 8);
        next.close();
        // Each list owns its GPU copy source, independent of the next recording.
        gpu.host.execute(&[&first]);
        assert_eq!(staging, 256);
        gpu.host.execute(&next.parts());
        assert_eq!((staging, readback), (512, 512));
        assert!(crate::regions::untake(addr));
        crate::shadow::unregister(0, addr as u64);
        crate::shadow::unregister(0, (&raw mut readback) as u64);
        gputest::check("staging slot reused before its first mapped size landed");
    }
}
