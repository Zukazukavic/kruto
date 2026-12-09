//! Real first-fit units and submitted GPU bytes. A and B have identical sizes
//! and share one parent. Holding just the parent produces B in A's readback.
use super::*;
use crate::{descriptor, gputest, list::TestList};
use crate::d3d12::*;

const A: u32 = 0xa123;
const B: u32 = 0xb456;

fn open_for_test() {
    static OPEN: std::sync::Once = std::sync::Once::new();
    OPEN.call_once(|| open(0x1800000000, LARGE as usize));
}

fn alloc(word: &u32) -> u64 {
    open_for_test();
    let address = std::ptr::from_ref(word) as usize;
    make_in_arena(address, 0, address, 4, 0).unwrap()
}

fn flush(gpu: &gputest::Gpu) {
    let l = gpu.host.new_list().unwrap();
    l.close();
    gpu.host.execute(&[&l]);
}

fn wait_free(a: u64) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let mut g = state();
        let s = g.as_mut().unwrap();
        let detached = s.settle();
        let slot = slot_of(a);
        let unit = ((a - slot_address(slot)) / UNIT) as u32;
        let free = s.buffers[&slot].free.as_ref().unwrap().range(..=unit).next_back()
            .is_some_and(|(&first, &n)| unit - first < n);
        drop(g);
        drop(detached);
        if free { break; }
        assert!(std::time::Instant::now() < until, "final extent lease never returned");
        std::thread::yield_now();
    }
}

/// A physical single CBV in the real recording's arena. No title heap or
/// temporary descriptor-owner reference escapes this function.
fn record(gpu: &gputest::Gpu, address: u64) -> (TestList, ID3D12Resource) {
    record_binding(gpu, address, Input::Single)
}

#[derive(Clone, Copy)]
enum Input { Single, Raw, Directory, Root(u8) }

fn record_binding(gpu: &gputest::Gpu, address: u64, input: Input) -> (TestList, ID3D12Resource) {
    let heap = descriptor::test_view_heap();
    let (root, pso) = gputest::compute(gpu.device(), match input {
        Input::Root(0) => r#"
        cbuffer Input : register(b0) { uint value; }; RWByteAddressBuffer dst : register(u0);
        [RootSignature("CBV(b0), UAV(u0)")]
        [numthreads(1,1,1)] void main() { dst.Store(0,value); }"#,
        Input::Root(1) => r#"
        ByteAddressBuffer src : register(t0); RWByteAddressBuffer dst : register(u0);
        [RootSignature("SRV(t0), UAV(u0)")]
        [numthreads(1,1,1)] void main() { dst.Store(0,src.Load(0)); }"#,
        Input::Root(_) => r#"
        RWByteAddressBuffer src : register(u1); RWByteAddressBuffer dst : register(u0);
        [RootSignature("DescriptorTable(UAV(u1)), UAV(u0)")]
        [numthreads(1,1,1)] void main() { dst.Store(0,src.Load(0) + src.Load(256)); }"#,
        Input::Directory => r#"
        RWByteAddressBuffer sources[] : register(u0);
        RWByteAddressBuffer dst : register(u0, space1);
        ByteAddressBuffer dir : register(t0); RWByteAddressBuffer faults : register(u1, space1);
        cbuffer Address : register(b0) { uint entry; uint offset; };
        [RootSignature("DescriptorTable(UAV(u0,numDescriptors=unbounded)), UAV(u0,space=1), SRV(t0), RootConstants(num32BitConstants=2,b0), UAV(u1,space=1)")]
        [numthreads(1,1,1)] void main() { uint2 p = dir.Load2(entry); if (p.x == 0) faults.Store(4*(1+(entry/8)%4095),entry/8); dst.Store(0, sources[p.x].Load(p.y + offset)); }"#,
        Input::Raw => r#"
        ByteAddressBuffer src : register(t0);
        RWByteAddressBuffer dst : register(u0);
        [RootSignature("DescriptorTable(SRV(t0)), UAV(u0)")]
        [numthreads(1,1,1)] void main() { dst.Store(0, src.Load(0)); }"#,
        Input::Single => r#"
        cbuffer Input : register(b0) { uint value; };
        RWByteAddressBuffer dst : register(u0);
        [RootSignature("DescriptorTable(CBV(b0)), UAV(u0)")]
        [numthreads(1,1,1)] void main() { dst.Store(0, value); }"# });
    let output = gputest::buffer(gpu.device(), D3D12_HEAP_TYPE_DEFAULT, 4,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    let back = gputest::buffer(gpu.device(), D3D12_HEAP_TYPE_READBACK, 4,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    let guest = TestList::new();
    if matches!(input, Input::Root(_)) {
        crate::list::with_state(guest.0, |_, s| s.set_view(true, 0, address, 0));
        unmade(address); // only the setter has seen A; emit on a different part
        guest.cut();
    }
    crate::list::with_state(guest.0, |list, state| {
        let directory = matches!(input, Input::Directory).then(|| {
            crate::memory::ready(list, heap.host_owner().unwrap(), &[address], &[], false).unwrap()
        });
        let table = match input {
            Input::Root(_) => Default::default(),
            Input::Raw => state.test_table_cbv(list, &heap, address),
            Input::Single => state.test_single_view(list, &heap, &descriptor::View::Constant(address, 4)),
            Input::Directory => heap.host().unwrap().gpu_handle(directory.as_ref().unwrap().base),
        };
        list.keep(&heap.host().unwrap().heap);
        list.keep(&root);
        list.keep(&pso);
        list.keep(&output);
        list.keep(&back);
        unsafe {
            list.list.SetPipelineState(&pso);
            list.list.SetDescriptorHeaps(crate::d3d12::borrow_slice(&[Some(heap.host().unwrap().heap.clone())]));
            list.list.SetComputeRootSignature(&root);
            if let Input::Root(k) = input { state.test_emit_root(list, &heap, k); }
            else { list.list.SetComputeRootDescriptorTable(0, table); }
            list.list.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
            if let Some(dir) = directory {
                list.list.SetComputeRootShaderResourceView(2, dir.directory);
                list.list.SetComputeRootUnorderedAccessView(4, dir.faults);
                list.list.SetComputeRoot32BitConstant(3, (address >> 16) as u32 * 8, 0);
                list.list.SetComputeRoot32BitConstant(3, address as u32 & 0xffff, 1);
            }
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[gputest::transition(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.list.CopyBufferRegion(&back, 0, &output, 0, 4);
            list.list.ResourceBarrier(&[gputest::transition(&output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        }
    });
    guest.close();
    (guest, back)
}

fn check_new(gpu: &gputest::Gpu, b: u64) {
    let (l, back) = record(gpu, b);
    gpu.host.execute(&l.parts());
    assert_eq!(gputest::words(&back, 1), [B]);
}

#[test]
#[ignore = "needs the card: piece descriptor replay"]
fn device_piece_closed_list_bytes() {
    let gpu = gputest::gpu();
    let a = alloc(&A);
    flush(&gpu); // the pending upload must not mask a missing recording lease
    let (old, back) = record(&gpu, a);
    unmade(a);
    let b = alloc(&B);
    check_new(&gpu, b);
    for _ in 0..2 {
        gpu.host.execute(&old.parts());
        assert_eq!(gputest::words(&back, 1), [A]);
    }
    drop(old);
    wait_free(a);
    assert_eq!(alloc(&A), a); // B still occupies its unit
    unmade(a);
    unmade(b);
    flush(&gpu);
    gputest::check("closed piece descriptor replay");
}

#[test]
#[ignore = "needs the card: piece descriptor on two queues"]
fn device_piece_two_queue_bytes() {
    let gpu = gputest::gpu();
    for first in [0, 1] {
        let a = alloc(&A);
        flush(&gpu);
        let (old, back) = record(&gpu, a);
        unmade(a);
        let b = alloc(&B);
        check_new(&gpu, b);
        crate::queue::split_tests::replay_piece(old, first, |another_waits| {
            assert_eq!(gputest::words(&back, 1), [A]);
            if another_waits {
                let c = alloc(&0xcccc);
                assert_ne!(c, a, "first completion recycled the second queue's bytes");
                flush(&gpu);
                unmade(c);
            }
        });
        wait_free(a);
        assert_eq!(alloc(&A), a);
        unmade(a);
        unmade(b);
        flush(&gpu);
    }
    gputest::check("piece descriptor on two independently held queues");
}

#[test]
#[ignore = "needs the card: upload waiting before any submission"]
fn device_piece_unsent_copy_bytes() {
    let gpu = gputest::gpu();
    let a = alloc(&A);
    let withheld = take();
    assert_eq!(withheld.len(), 1);
    unmade(a);
    let b = alloc(&B);
    check_new(&gpu, b);
    // Deliver the older upload *after* B has been filled. No descriptor
    // or recording retained A; its unsent CopyUp is the only possible lease.
    {
        let mut g = state();
        let s = g.as_mut().unwrap();
        assert!(s.copies.is_empty());
        s.bytes = withheld.iter().map(|c| c.len).sum();
        s.copies = withheld;
        HAS_COPIES.store(true, Ordering::Release);
    }
    flush(&gpu);
    check_new(&gpu, b);
    wait_free(a);
    assert_eq!(alloc(&A), a);
    unmade(a);
    unmade(b);
    flush(&gpu);
    gputest::check("unsent piece upload after producer release");
}

#[test]
#[ignore = "needs the card: same-parent extent replacement and physical bounds"]
fn device_piece_publication_is_by_extent_not_parent() {
    let gpu = gputest::gpu();
    let a = alloc(&A);
    let b = alloc(&B);
    flush(&gpu);
    let heap = descriptor::test_view_heap();
    let arena = heap.host().unwrap();
    let slot = arena.dynamic(1).unwrap();
    let typed = |address: u64, uav: bool, first: u32| {
        let mut resource = [0; 14];
        resource[0] = 1;
        resource[4] = 256;
        let mut desc = [0; 16];
        desc[0] = 42; // R32_UINT
        desc[1] = 1; // BUFFER
        if uav { desc[2] = first; desc[4] = 1; }
        else { desc[2] = 0x1688; desc[4] = first; desc[6] = 1; }
        desc[10] = address as u32;
        desc[11] = (address >> 32) as u32;
        descriptor::View::Placed(uav, resource, desc)
    };
    for uav in [false, true] {
        assert_eq!(arena.make_held(slot, &typed(a, uav, 64), 1), Some(slot));
        assert!(!arena.keeps(slot), "first word of sibling must be null");
    }
    assert_eq!(arena.make_held(slot, &typed(a, false, 0), 1), Some(slot));
    assert!(arena.keeps(slot));
    let old = Arc::downgrade(&lease(a).unwrap().unwrap());
    // Padding belongs to the GPU reservation, not the producer's CPU pages.
    assert_eq!(copy_unwritten(a, 8, Reader::Constants, |_| Some(1)), None);
    assert_eq!(copy_unwritten(a, 4, Reader::Constants, |_| { unmade(a); Some(1) }), None);
    assert!(lease(a).is_none());
    drop(state().as_mut().unwrap().settle());
    assert!(old.upgrade().is_some(), "live physical SRV lost A");
    assert_eq!(arena.make_held(slot, &typed(b, true, 0), 1), Some(slot));
    assert!(arena.keeps(slot));
    wait_free(a);
    unmade(b);
    let c = alloc(&A);
    assert_eq!(c, a);
    let d = alloc(&0xcccc);
    assert_ne!(d, b, "same parent, but the physical UAV now owns B");
    arena.release(slot, 1);
    wait_free(b);
    unmade(c);
    unmade(d);
    flush(&gpu);
    gputest::check("same-parent physical view replacement");
}

// A closed guest copy, not a queued upload. Only the recorded copy can
// retain `victim`; never make a descriptor of it before withdrawal.
fn guest_copy_replay(write: bool) {
    let gpu = gputest::gpu();
    let victim = alloc(&A);
    let peer = alloc(&0xcccc);
    flush(&gpu);
    let old = TestList::new();
    if write {
        let buffer = |address| {
            let desc = D3D12_RESOURCE_DESC1 { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 4, Height: 1,
                DepthOrArraySize: 1, MipLevels: 1, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default() };
            let mut out = std::ptr::null();
            assert_eq!(crate::resource::create_at_address(std::ptr::null(), address, (&raw const desc).cast(), 0,
                std::ptr::null(), &crate::resource::PAGEABLE_IIDS[0], &mut out), crate::object::S_OK);
            crate::queue::split_tests::Target(out)
        };
        old.copy_buffer(buffer(victim).0, buffer(peer).0, 4);
    }
    else { old.copy_memory(peer, victim, 4); }
    // Observe the actual destination in the same execution (it can be
    // reclaimed immediately after the second fence). Keep only its parent:
    // a guest descriptor for A here would mask a missing copy-operand lease.
    let dest = if write { victim } else { peer };
    let parent = answer(dest).unwrap();
    let offset = parent.offset(dest);
    let back = gputest::buffer(gpu.device(), D3D12_HEAP_TYPE_READBACK, 4,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    crate::list::with_state(old.0, |l, _| unsafe {
        l.list.ResourceBarrier(&[gputest::transition(&parent.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        l.list.CopyBufferRegion(&back, 0, &parent.buffer, offset, 4);
        l.list.ResourceBarrier(&[gputest::transition(&parent.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        l.keep(&back);
    });
    old.close();
    unmade(victim);
    let b = alloc(&B);
    flush(&gpu);
    crate::queue::split_tests::replay_piece(old, usize::from(write), |first| {
        assert_eq!(gputest::words(&back, 1), [if write { 0xcccc } else { A }]);
        check_new(&gpu, b);
        if first {
            // Neither the first copy nor the first readback can satisfy the
            // second assertion if the second execution silently drops work.
            let poison = gpu.host.new_list().unwrap();
            let (src, at, _, ptr) = poison.scratch_view(4).unwrap();
            unsafe {
                ptr.cast::<u32>().write(0xdead);
                poison.list.CopyBufferRegion(&parent.buffer, offset, &*src, at, 4);
                poison.list.CopyBufferRegion(&back, 0, &*src, at, 4);
            }
            poison.close();
            gpu.host.execute(&[&poison]);
        }
    });
    wait_free(victim);
    unmade(peer);
    unmade(b);
    gputest::check("guest copy after producer withdrawal");
}

#[test]
#[ignore = "needs the card: guest copy reads old bytes"]
fn device_guest_copy_read_through() { guest_copy_replay(false); }

#[test]
#[ignore = "needs the card: guest copy cannot overwrite the replacement"]
fn device_guest_copy_overwrite() { guest_copy_replay(true); }

#[test]
#[ignore = "needs the card: raw table CBV after producer withdrawal"]
fn device_raw_table_piece_replay() {
    let gpu = gputest::gpu();
    let a = alloc(&A);
    flush(&gpu);
    let (old, back) = record_binding(&gpu, a, Input::Raw);
    unmade(a);
    let b = alloc(&B);
    check_new(&gpu, b);
    crate::queue::split_tests::replay_piece(old, 1, |_| assert_eq!(gputest::words(&back, 1), [A]));
    wait_free(a);
    unmade(b);
    gputest::check("raw table CBV on independently gated queues");
}

#[test]
#[ignore = "needs the card: rejected cross-piece copy leaves its destination intact"]
fn device_guest_copy_child_bounds() {
    let gpu = gputest::gpu();
    let a = alloc(&A);
    let b = alloc(&B);
    let c = alloc(&0xcccc);
    assert_eq!(a + UNIT, b);
    let old = TestList::new();
    // Both ranges fit the parent, neither fits the child it starts in.
    old.copy_memory(c, a + UNIT - 4, 8);
    old.copy_memory(a + UNIT - 4, c, 8);
    old.close();
    gpu.host.execute(&old.parts());
    for (at, word) in [(b, B), (c, 0xcccc)] {
        let (r, back) = record(&gpu, at);
        gpu.host.execute(&r.parts());
        assert_eq!(gputest::words(&back, 1), [word]);
    }
    for at in [a, b, c] { unmade(at); }
    gputest::check("cross-child guest copies");
}

#[test]
#[ignore = "needs the card: setter-time extent leases across a part cut"]
fn device_explicit_piece_bindings() {
    let gpu = gputest::gpu();
    let words = [11, 12, 13, 14, 15];
    let a = words.each_ref().map(alloc);
    flush(&gpu);
    let old = TestList::new();
    crate::list::with_state(old.0, |_, s| s.test_explicit_bindings(a));
    old.cut();
    old.close();
    for &at in &a { unmade(at); }
    drop(state().as_mut().unwrap().settle());
    assert_eq!(LEASE_ONLY_BYTES.load(Relaxed), 5 * UNIT);
    let b = alloc(&B);
    assert!(!a.contains(&b));
    drop(old);
    for &at in &a { wait_free(at); }
    assert_eq!(LEASE_ONLY_BYTES.load(Relaxed), 0);
    unmade(b);
    flush(&gpu);
    gputest::check("setter-time capture, cross-child rejection and final return");
}

#[test]
#[ignore = "needs the card: replay must not follow the recycled system mirror"]
fn device_piece_deferred_fill_snapshot() {
    let gpu = gputest::gpu();
    let mut system = A;
    let a = alloc(&system);
    flush(&gpu);
    let old = TestList::new();
    let mut dst = 0u32;
    crate::list::with_state(old.0, |list, _| {
        assert!(list.defer_fill((&raw mut dst).cast(), a as *const u8, 4, crate::host::StepFrom::FillUpload));
        assert!(!list.defer_fill((&raw mut dst).cast(), (a+4) as *const u8, 4, crate::host::StepFrom::FillUpload));
    });
    old.close();
    unmade(a);
    system = B;
    let b = alloc(&system);
    gpu.host.execute(&old.parts());
    assert_eq!(dst, A);
    assert_ne!(a, b);
    drop(old);
    wait_free(a);
    unmade(b);
    gputest::check("immutable piece fill");
}

#[test]
#[ignore = "needs the card: page-number reuse and replay of shared partial pages"]
fn device_piece_directory_replay() {
    open_for_test();
    let gpu = gputest::gpu();
    let page = |words: &[u32]| {
        let system = words.as_ptr() as usize;
        make_in_arena(system, 0, system, size_of_val(words), 0).unwrap()
    };
    let (a_words, b_words) = (vec![A; 16384], vec![B; 16384]);
    let a = page(&a_words);
    let (old, back) = record_binding(&gpu, a, Input::Directory);
    flush(&gpu);
    unmade(a);
    let b = page(&b_words);
    let partial = alloc(&0xcccc);
    let sibling = alloc(&0xdddd);
    assert_eq!(partial >> 16, sibling >> 16);
    for (address, expected) in [(b, B), (partial, 0xcccc), (sibling, 0xdddd), (a, 0)] {
        let (r, out) = record_binding(&gpu, address, Input::Directory);
        assert_eq!(crate::memory::test_shader_miss_notes(), 0, "CPU prefetch counted as a shader miss");
        gpu.host.execute(&r.parts());
        assert_eq!(gputest::words(&out, 1), [expected]);
    }
    assert_eq!(crate::memory::test_shader_miss_notes(), 1);
    let (edge, edge_back) = record_binding(&gpu, sibling, Input::Directory);
    let neighbor = Arc::downgrade(&lease(partial).unwrap().unwrap());
    unmade(partial);
    unmade(sibling);
    let replacement = alloc(&B);
    assert_ne!(replacement >> 16, sibling >> 16, "allocator handed out an exposed hole");
    assert!(neighbor.upgrade().is_some(), "prefetch of one child missed the neighboring lease");
    crate::queue::split_tests::replay_piece(edge, 1, |_| assert_eq!(gputest::words(&edge_back, 1), [0xdddd]));
    wait_free(partial);
    wait_free(sibling);
    assert_eq!(alloc(&0xeeee), partial); // after A and B's full pages
    unmade(partial);
    unmade(replacement);
    crate::queue::split_tests::replay_piece(old, 0, |_| assert_eq!(gputest::words(&back, 1), [A]));
    wait_free(a);
    assert_eq!(page(&a_words), a);
    for at in [a, b] { unmade(at); }
    flush(&gpu);
    gputest::check("immutable directory and its exact piece ranges");
}

#[test]
#[ignore = "needs the card: a two-page child replaces a numbered edge page"]
fn device_directory_edge_to_full_reuse() {
    const WORDS: usize = (1 << 16) / size_of::<u32>();
    let gpu = gputest::gpu();
    let p = alloc(&A);
    {
        let (first, back) = record_binding(&gpu, p, Input::Directory);
        gpu.host.execute(&first.parts());
        assert_eq!(gputest::words(&back, 1), [A]);
    }
    unmade(p);
    wait_free(p);
    // No directory lookup between withdrawal and first-fit reuse. The
    // authoring table still contains the original one-page UAV at offset 0.
    let mut words = vec![B; 2 * WORDS];
    words[WORDS + 3] = 0x7e57_cafe;
    let system = words.as_ptr() as usize;
    let new = make_in_arena(system, 0, system, size_of_val(&words[..]), 0).unwrap();
    assert_eq!(new, p);
    let at = new + ((WORDS + 3) * size_of::<u32>()) as u64;
    let (second, back) = record_binding(&gpu, at, Input::Directory);
    gpu.host.execute(&second.parts());
    assert_eq!(gputest::words(&back, 1), [words[WORDS + 3]]);
    assert_eq!(crate::memory::test_shader_miss_notes(), 0);
    drop(second);
    unmade(new);
    wait_free(new);
    gputest::check("second page of replacement child via raw directory");
}

#[test]
#[ignore = "needs the card: root CBV/SRV/UAV inherited across a cut"]
fn device_piece_root_replay() {
    let gpu = gputest::gpu();
    for kind in 0..3 {
        let a = alloc(&A);
        let guard = alloc(&0xcccc);
        assert_eq!(a + UNIT, guard);
        flush(&gpu);
        let (old, back) = record_binding(&gpu, a, Input::Root(kind));
        let b = alloc(&B);
        check_new(&gpu, b);
        gpu.host.execute(&old.parts());
        assert_eq!(gputest::words(&back, 1), [A]);
        drop(old);
        wait_free(a);
        unmade(guard);
        unmade(b);
        flush(&gpu);
    }
    gputest::check("inherited root view after withdrawal; bounded UAV excludes sibling");
}
