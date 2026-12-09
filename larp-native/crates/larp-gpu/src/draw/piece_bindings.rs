//! Entry points for the piece byte-replay fixtures.
use super::*;

impl State {
    pub(crate) fn test_emit_root(&mut self, list: &HostList, heap: &crate::descriptor::Heap, kind: u8) {
        let Root::View(address, size) = self.compute[0] else { panic!("expected root view") };
        match kind {
            0 => {
                let gpu = root_view(list, &mut self.memo, address, size).unwrap();
                unsafe { list.list.SetComputeRootConstantBufferView(0, gpu); }
            }
            1 => {
                let gpu = self.root_srv(list, address, size, false).unwrap();
                unsafe { list.list.SetComputeRootShaderResourceView(0, gpu); }
            }
            _ => {
                self.set_heaps(&[std::ptr::from_ref(heap).cast()]);
                assert!(self.root_uav(list, Some((address, size)), 0, true, false));
            }
        }
    }

    pub(crate) fn test_explicit_bindings(&mut self, a: [u64; 5]) {
        self.set_view(true, 0, a[0] + 16, 0);
        assert!(matches!(self.compute[0], Root::View(_, 240)));
        self.set_vertex_buffers(0, &[VertexView { address: a[1], size: 256, stride: 4 }]);
        self.set_index_buffer(Some(&IndexView { address: a[2], size: 256, format: 42 }));
        assert!(self.indirect_inputs(a[3], 12, Some(a[4])).is_some());
        assert!(self.indirect_inputs(a[3] + 248, 12, None).is_none());
        assert!(self.indirect_inputs(a[3], 12, Some(a[4] + 254)).is_none());
        self.set_view(true, 0, a[0] + 252, 8);
        assert!(matches!(self.compute[0], Root::View(0, 0)));
        self.set_vertex_buffers(0, &[VertexView { address: a[1] + 4, size: 256, stride: 4 }]);
        self.set_index_buffer(Some(&IndexView { address: a[2] + 4, size: 256, format: 42 }));
        assert_eq!((self.vertex[0].address, self.index.address), (0, 0));
        assert_eq!(self.pieces.owners.len(), 5);

        // Batched wall-clock samples of the added resolution alone. No GPU
        // synchronization, pipeline work, logging or allocator churn in the loop.
        for (case, pair) in [("ordinary", [0x10000; 2]), ("repeat", [a[0]; 2]), ("alternating", [a[0], a[1]])] {
            let mut ns = [0f64; 101];
            for sample in &mut ns {
                let begin = std::time::Instant::now();
                for i in 0..2048 {
                    std::hint::black_box(self.pieces.bind(std::hint::black_box(pair[i % 2]), 4));
                }
                *sample = begin.elapsed().as_nanos() as f64 / 2048.;
            }
            ns.sort_by(f64::total_cmp);
            eprintln!("extent bind {case} ns/op p50 {:.2} p95 {:.2} p99 {:.2}", ns[50], ns[95], ns[99]);
        }
    }

    pub(crate) fn test_table_cbv(&mut self, list: &HostList, heap: &crate::descriptor::Heap, address: u64) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let arena = heap.host_owner().unwrap();
        let key = HeapKey { at: std::ptr::from_ref(heap) as usize, generation: arena.generation() };
        let mut words = [0u32; 8];
        let handle = words.as_mut_ptr() as u64;
        crate::descriptor::create_cbv(std::ptr::null(), &[address as u32, (address >> 32) as u32, 4, 0], handle);
        let entry = self.list_entry(list, Some(0), arena, key, false, handle, ResourceType::Cbv, true, None).unwrap();
        assert!(entry.word != arena.title_null());
        arena.gpu_handle(entry.word)
    }
}
