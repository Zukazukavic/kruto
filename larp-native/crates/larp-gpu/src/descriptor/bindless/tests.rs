use super::*;
use crate::descriptor::host::NullShape;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

#[derive(Default)]
struct Physical {
    live: Mutex<HashMap<u32, Option<Recipe>>>,
    fail: AtomicBool,
    skip: AtomicBool,
    refuse_clear: AtomicBool,
}
impl physical::Slots for Physical {
    fn make(&self, i: u32, r: &Recipe, written: &mut i32) -> Result<()> {
        let skipped = self.skip.swap(false, Relaxed);
        let physical = (!skipped).then(|| r.clone());
        assert!(
            self.live.lock().unwrap().insert(i, physical).is_none(),
            "reused an uncleared physical slot"
        );
        if self.fail.swap(false, Relaxed) {
            Err(Error::Recipe)
        } else {
            if !skipped {
                *written = 1;
            }
            Ok(())
        }
    }
    fn clear(&self, i: u32) -> Result<()> {
        if self.refuse_clear.swap(false, Relaxed) {
            return Err(Error::Recipe);
        }
        assert!(self.live.lock().unwrap().remove(&i).is_some());
        Ok(())
    }
}
fn map(heap: u64, guest: u32, end: u32, bytes: u32, kind: Kind) -> (Map, Arc<Physical>) {
    let physical = Arc::<Physical>::default();
    let pool = Pool::new(Arena::cpu(bytes), kind, end, physical.clone()).unwrap();
    (Map::new(heap, guest, pool).unwrap(), physical)
}
fn view(x: u32) -> Recipe {
    Recipe {
        shape: Shape::Null(NullShape::RAW_BUFFER),
        target: None,
        class: 3,
        stride_format: x,
        shift_structure: x % 4 * 4,
        length: x.wrapping_mul(5),
    }
}
fn sampler(x: u32) -> Recipe {
    Recipe {
        shape: Shape::Sampler([x; 13]),
        target: None,
        class: 0,
        stride_format: 0,
        shift_structure: 0,
        length: 0,
    }
}
/// Walk bytes, not CPU ownership arrays. Check that the selected physical
/// descriptor *still exists* and agrees with all metadata in this epoch.
fn check(c: &Capture, slots: &Physical, snapshot: &[Option<u32>]) {
    let a = &c.0.dir.arena;
    let root = c.binding().1;
    assert_eq!(a.word(root) as usize, snapshot.len());
    let begin = a.word(root + 4);
    let end = a.word(root + 8);
    assert_eq!(a.word(root + 12), 0);
    assert_eq!(a.word(root + 16), begin);
    let slots = slots.live.lock().unwrap();
    for (i, want) in snapshot.iter().enumerate() {
        let leaf = a.word(root + 4 * (HEADER + i / PAGE) as u32);
        let at = leaf + 16 * (i % PAGE) as u32;
        let word = a.word(at);
        if let Some(x) = want {
            let index = word & 0x00ff_ffff;
            assert!((begin..end).contains(&index));
            assert_eq!(word >> 24, 3);
            let r = slots[&index].as_ref().expect("mapped slot was not written");
            assert_eq!(r.stride_format, *x);
            assert_eq!(
                [a.word(at + 4), a.word(at + 8), a.word(at + 12)],
                [*x, x % 4 * 4, x.wrapping_mul(5)]
            );
        } else {
            assert_eq!(word, INVALID);
        }
    }
}
#[test]
fn full_snapshots_match_random_writes_overlapping_copies_and_frees() {
    let (m, p) = map(1, 771, 5000, 2 << 20, Kind::Views);
    let mut snapshot = vec![None; 771];
    let mut epochs = Vec::new();
    let mut x = 1u32;
    let mut rand = || {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        x ^ x.rotate_left(13)
    };
    for n in 0..4000 {
        let i = rand() as usize % 771;
        match rand() % 4 {
            0 => {
                m.clear(1, i as u32).unwrap();
                snapshot[i] = None;
            }
            1 => {
                let to = rand() as usize % 771;
                let len = (rand() as usize % 270).min(771 - i.max(to));
                m.copy_within(i as u32, to as u32, len as u32).unwrap();
                snapshot.copy_within(i..i + len, to);
            }
            _ => {
                let v = rand();
                m.write(i as u32, view(v)).unwrap();
                snapshot[i] = Some(v);
            }
        }
        if n % 31 == 0 {
            epochs.push((m.capture(), snapshot.clone()));
            if epochs.len() > 9 {
                epochs.remove(1);
            }
        }
        if n % 173 == 0 {
            for (r, s) in &epochs {
                check(r, &p, s);
            }
        }
    }
    drop(m);
    for (r, s) in &epochs {
        check(r, &p, s);
    }
    drop(epochs);
    assert!(p.live.lock().unwrap().is_empty());
}
#[test]
fn concurrent_writers_merge_disjoint_pages_and_publish_whole_same_slot_results() {
    let (m, p) = map(1, 1024, 2000, 1 << 20, Kind::Views);
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        for t in 0..4 {
            let (m, p, start) = (&m, &p, &start);
            s.spawn(move || {
                start.wait();
                for i in 0..100 {
                    let x = t * 1000 + i;
                    m.write(t * 256 + i, view(x)).unwrap();
                    m.write(1023, view(x)).unwrap();
                    let c = m.capture();
                    let g = c.0.get(1023).unwrap();
                    let expected = p.live.lock().unwrap()[&g.slot].clone().unwrap();
                    assert!(g.same(&expected));
                    let a = &m.pool.arena;
                    let leaf = a.word(c.binding().1 + 4 * (HEADER as u32 + 3));
                    let at = leaf + 255 * 16;
                    assert_eq!(
                        [a.word(at), a.word(at + 4), a.word(at + 8), a.word(at + 12)],
                        g.entry()
                    );
                }
            });
        }
    });
    let c = m.capture();
    for t in 0..4 {
        for i in 0..100 {
            assert!(c.0.get(t * 256 + i).unwrap().same(&view(t * 1000 + i)));
        }
    }
}
#[test]
fn only_touched_pages_fork_and_an_execution_can_outlive_its_recording_and_heap() {
    let (m, p) = map(42, 1_245_184, 8, 1 << 20, Kind::Views);
    let a = m.pool.arena.clone();
    m.write(1, view(1)).unwrap();
    m.write(1_245_183, view(2)).unwrap();
    let rec = m.capture();
    let exec = rec.execution();
    let two = rec.execution();
    let old = rec.0.get(1).unwrap().slot;
    m.write(1, view(1)).unwrap();
    assert!(Arc::ptr_eq(&rec, &m.capture()));
    for x in 3..2000 {
        m.write(1, view(x)).unwrap();
    }
    let new = m.capture();
    assert_ne!(rec.identity(), new.identity());
    assert_ne!(new.0.get(1).unwrap().slot, old);
    assert!(Arc::ptr_eq(
        rec.0.pages.last().unwrap().as_ref().unwrap(),
        new.0.pages.last().unwrap().as_ref().unwrap()
    ));
    assert_eq!(
        (a.stats().roots, a.stats().leaves, a.stats().generations),
        (2, 5, 3)
    );
    assert_eq!(a.stats().oldest_pinned, Some(rec.identity().1));
    drop(rec);
    drop(new);
    drop(m);
    drop(two);
    assert!(p.live.lock().unwrap().contains_key(&old));
    assert_eq!(a.stats().oldest_pinned, Some(exec.identity().1));
    drop(exec);
    let s = a.stats();
    assert_eq!(
        (s.roots, s.leaves, s.generations, s.bytes, s.oldest_pinned),
        (0, 2, 0, arena::PERMANENT * 4, None)
    );
}
#[test]
fn write_failure_after_materialization_and_partial_cow_admission_exposes_nothing() {
    // Room for both directories but only one view leaf.
    let bytes = (arena::PERMANENT + 2 * (HEADER as u32 + 1) + PAGE as u32 * 4) * 4;
    let (m, p) = map(1, 4, 8, bytes, Kind::Views);
    m.write(0, view(7)).unwrap();
    let old = m.capture();
    let before = m.pool.arena.stats();
    p.fail.store(true, Relaxed);
    assert_eq!(m.write(0, view(8)), Err(Error::Recipe));
    assert_eq!(m.write(0, view(8)), Err(Error::Budget));
    assert_eq!(m.clear(2, 0), Err(Error::Stale));
    assert_eq!(m.clear(1, 0), Err(Error::Budget));
    assert_eq!(m.copy_within(0, u32::MAX, 10), Err(Error::Range));
    assert_eq!(m.write(4, view(0)), Err(Error::Range));
    assert_eq!(m.pool.arena.stats(), before);
    assert!(Arc::ptr_eq(&m.capture(), &old));
    check(&old, &p, &[Some(7), None, None, None]);
}
#[test]
fn a_silent_sampler_backend_cannot_publish_or_intern_a_generation() {
    let (m, backend) = map(1, 2, 2, 32000, Kind::Samplers);
    backend.skip.store(true, Relaxed);
    let old = m.capture();
    assert_eq!(m.write(0, sampler(7)), Err(Error::Recipe));
    assert!(Arc::ptr_eq(&old, &m.capture()));
    assert_eq!(m.pool.arena.stats().generations, 0);
    // Same recipe must retry and only now become shareable, in the sole slot.
    m.write(0, sampler(7)).unwrap();
    m.write(1, sampler(7)).unwrap();
    let c = m.capture();
    assert!(Arc::ptr_eq(c.0.get(0).unwrap(), c.0.get(1).unwrap()));
}
#[test]
fn a_silent_view_failure_preserves_the_previous_root() {
    let (m, backend) = map(1, 1, 6, 32000, Kind::Views);
    m.write(0, view(1)).unwrap();
    let old = m.capture();
    backend.skip.store(true, Relaxed);
    assert_eq!(m.write(0, view(2)), Err(Error::Recipe));
    assert!(Arc::ptr_eq(&old, &m.capture()));
    check(&old, &backend, &[Some(1)]);
    m.write(0, view(2)).unwrap(); // failed reservation was reclaimed
}
#[test]
fn released_view_slot_without_a_clear_receipt_is_not_reused() {
    let (m, backend) = map(1, 1, 5, 32000, Kind::Views); // one usable slot
    m.write(0, view(1)).unwrap();
    backend.refuse_clear.store(true, Relaxed);
    m.clear(1, 0).unwrap();
    let old = m.capture();
    assert_eq!(m.pool.arena.stats().generations, 0);
    assert_eq!(
        m.write(0, view(2)),
        Err(Error::SlotBudget {
            live: 0,
            quarantined: 1,
            available: 0
        })
    );
    assert!(Arc::ptr_eq(&old, &m.capture()));
}
#[test]
fn physical_pressure_interning_and_private_draft_admission() {
    let (m, p) = map(2, 128, 3, 20000, Kind::Samplers);
    m.write(110, sampler(7)).unwrap();
    let c = m.capture();
    let slot = c.0.get(110).unwrap().slot;
    m.write(0, sampler(7)).unwrap();
    m.write(110, sampler(8)).unwrap();
    let b = m.capture();
    assert_eq!(b.0.get(0).unwrap().slot, slot);
    assert_ne!(b.0.get(110).unwrap().slot, slot);
    let a = &m.pool.arena;
    let leaf = a.word(b.binding().1 + HEADER as u32 * 4);
    assert_eq!(a.word(leaf), slot);
    assert_eq!(a.word(leaf + 4 * 110), b.0.get(110).unwrap().slot);
    assert_eq!(
        m.write(3, sampler(9)),
        Err(Error::SlotBudget {
            live: 2,
            quarantined: 0,
            available: 0
        })
    );
    assert_eq!(m.write(1, view(1)), Err(Error::Recipe));
    m.clear(2, 0).unwrap();
    drop(b);
    assert_eq!(
        m.write(3, sampler(9)),
        Err(Error::SlotBudget {
            live: 2,
            quarantined: 0,
            available: 0
        })
    );
    drop(c);
    m.write(3, sampler(9)).unwrap();
    assert_eq!(m.capture().0.get(3).unwrap().slot, slot);
    drop(m);
    assert!(p.live.lock().unwrap().is_empty());
}
#[test]
fn exhausted_heap_root_and_generation_serials_never_wrap() {
    use std::sync::atomic::AtomicU64;
    let heaps = AtomicU64::new(u64::MAX - 1);
    assert_eq!(serial(&heaps), Ok(u64::MAX));
    assert_eq!(serial(&heaps), Err(Error::Exhausted));
    let (m, p) = map(1, 1, 16, 32000, Kind::Views);
    m.write(0, view(1)).unwrap();
    let old = m.capture();
    m.pool.arena.serials.store(u64::MAX - 1, Relaxed);
    assert_eq!(m.write(0, view(2)), Err(Error::Exhausted)); // slot succeeds, successor root fails
    assert_eq!(m.write(0, view(3)), Err(Error::Exhausted)); // generation fails
    assert_eq!(m.clear(1, 0), Err(Error::Exhausted));
    assert!(Arc::ptr_eq(&old, &m.capture()));
    check(&old, &p, &[Some(1)]);
}
#[test]
fn default_off_and_invalid_budget_is_not_an_unlimited_pool() {
    assert_eq!(configuration(None, Some("bad")), Ok(None));
    assert_eq!(configuration(Some("0"), None), Ok(None));
    assert_eq!(configuration(Some("1"), None), Ok(Some(64 << 20)));
    assert_eq!(
        configuration(Some("1"), Some("4294967296")),
        Err(Error::Budget)
    );
}
#[test]
fn publish_capture_percentiles() {
    use std::time::Instant;
    let (m, _) = map(1, 1_245_184, 8192, 1 << 20, Kind::Views);
    let mut times = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for i in 0..2048 {
        let r = m.capture();
        let t = Instant::now();
        m.write(123456, view(i * 2)).unwrap();
        times[0].push(t.elapsed().as_nanos());
        let t = Instant::now();
        m.write(123456, view(i * 2 + 1)).unwrap();
        times[1].push(t.elapsed().as_nanos());
        let t = Instant::now();
        let c = m.capture();
        times[2].push(t.elapsed().as_nanos());
        let t = Instant::now();
        let same = m.capture();
        times[3].push(t.elapsed().as_nanos());
        assert!(Arc::ptr_eq(&same, &c));
        drop(r);
    }
    for (mut times, label) in times.into_iter().zip([
        "COW publish",
        "draft publish",
        "freeze capture",
        "unchanged capture",
    ]) {
        times.sort_unstable();
        eprintln!(
            "{label}, ns p50/p95/p99: {:?}",
            [50, 95, 99].map(|p| times[(times.len() * p).div_ceil(100) - 1])
        );
    }
}

pub(crate) fn registered(start: u64, count: u32) -> Box<crate::descriptor::Heap> {
    use crate::{descriptor as d, object};
    let mut h = d::test_view_heap();
    h.start = start;
    h.desc.count = count;
    h.map = Some(map(h.serial(), count, 16, 128 << 10, Kind::Views).0);
    let ptr = std::ptr::from_ref(h.as_ref());
    object::add_ref(ptr.cast());
    d::shader_heaps_change(|hs| hs.push((start, h.end(), ptr as usize, h.serial())));
    h
}
pub(crate) fn mark(m: &Map) {
    mark_at(m, 0);
}
pub(crate) fn mark_at(m: &Map, i: u32) {
    m.write(i, view(99)).unwrap();
}
pub(crate) fn marked(c: &Capture) -> bool {
    marked_at(c, 0)
}
pub(crate) fn marked_at(c: &Capture, i: u32) -> bool {
    let a = &c.0.dir.arena;
    let leaf = a.word(c.binding().1 + 4 * (HEADER as u32 + i / PAGE as u32));
    let at = leaf + 16 * (i % PAGE as u32);
    a.word(at) != INVALID && a.word(at + 4) == 99
}

#[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "requires GPU lock, LARP_BINDLESS_MAP=1, and no_descriptor_heap"]
fn device_bindless_arena_frozen_directory_and_leaf_readback() {
    use crate::gputest::*;
    use crate::d3d12::*;
    use windows::core::Interface;
    let gpu = gpu();
    let device = gpu.device();
    let adapter = unsafe { gpu.host.adapter().unwrap().GetDesc1().unwrap() };
    let name = String::from_utf16_lossy(&adapter.Description);
    assert!(name.contains(&std::env::var("VKD3D_FILTER_DEVICE_NAME").unwrap()));
    let m = Map::configured(1, 270, Kind::Views).unwrap();
    let samplers = Map::configured(2, 2, Kind::Samplers).unwrap();
    if writer::Writer::query(device).unwrap().is_none() {
        assert!(m.is_none() && samplers.is_none());
        return;
    }
    let m = m.unwrap();
    {
        let samplers = samplers.unwrap();
        assert!(Arc::ptr_eq(&m.pool.arena, &samplers.pool.arena));
        let desc = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        // SAFETY: the 13 four-byte fields of a fully initialized host sampler.
        let r = Recipe {
            shape: Shape::Sampler(unsafe {
                std::mem::transmute::<D3D12_SAMPLER_DESC, [u32; 13]>(desc)
            }),
            ..sampler(0)
        };
        samplers.write(0, r.clone()).unwrap();
        samplers.write(1, r).unwrap();
        let sr = samplers.capture();
        assert!(Arc::ptr_eq(sr.0.get(0).unwrap(), sr.0.get(1).unwrap()));
    }
    let source = buffer(
        device,
        D3D12_HEAP_TYPE_UPLOAD,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    let va = unsafe { source.GetGPUVirtualAddress() };
    let owner = Target::new(source, None);
    let probe = Arc::downgrade(&owner);
    m.write(
        269,
        Recipe {
            shape: Shape::Constant(va, 256),
            target: Some(owner),
            length: 256,
            shift_structure: 0,
            ..view(123)
        },
    )
    .unwrap();
    let c = m.capture();
    let a = &m.pool.arena;
    let (base, root) = c.binding();
    assert_ne!(base, 0);
    let invalid = Recipe {
        shape: Shape::Constant(va + 256, 256),
        target: probe.upgrade(),
        length: 256,
        shift_structure: 0,
        ..view(123)
    };
    assert_eq!(m.write(269, invalid), Err(Error::Recipe));
    assert!(Arc::ptr_eq(&m.capture(), &c));
    let too_long = Recipe {
        shape: Shape::Constant(va, 256),
        target: probe.upgrade(),
        length: 257,
        shift_structure: 0,
        ..view(123)
    };
    assert_eq!(m.write(269, too_long), Err(Error::Recipe));
    m.clear(1, 269).unwrap();
    let b = m.capture();
    assert!(probe.upgrade().is_some());
    assert_eq!(base, b.binding().0);
    assert_ne!(root, b.binding().1);
    let leaf = c.0.pages[1].as_ref().unwrap().block.offset();
    let entry = c.0.get(269).unwrap().entry();
    let src = a.test_resource();
    let back = buffer(
        device,
        D3D12_HEAP_TYPE_READBACK,
        32,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let q = queue(device, D3D12_COMMAND_LIST_TYPE_DIRECT);
    // SAFETY: checked extents within the arena and readback buffer. Both epochs
    // and both buffers remain live until the queue's fence completes.
    unsafe {
        let alloc: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
            .unwrap();
        list.CopyBufferRegion(&back, 0, src, root.into(), 4);
        list.CopyBufferRegion(&back, 4, src, (root + 4 * HEADER as u32).into(), 8);
        list.CopyBufferRegion(&back, 12, src, (leaf + 13 * 16).into(), 16);
        list.CopyBufferRegion(
            &back,
            28,
            src,
            (b.binding().1 + 4 * (HEADER as u32 + 1)).into(),
            4,
        );
        list.Close().unwrap();
        q.ExecuteCommandLists(crate::d3d12::borrow_slice(&[Some(list.cast().unwrap())]));
        finish(device, &q, "old and new bindless map bytes");
    }
    let null = Arena::null(Kind::Views);
    assert_eq!(
        words(&back, 8),
        [
            270, null, leaf, entry[0], entry[1], entry[2], entry[3], null
        ]
    );
    drop(c);
    assert!(probe.upgrade().is_none());
    check("releasing last bindless recording");
}

#[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
mod checked;

#[test]
fn returning_an_empty_slot_invalidates_remakes_without_forking_the_root() {
    let mut words = [0u64; 32];
    let address = words.as_mut_ptr() as u64;
    let heap = registered(address, 8);
    let m = heap.map.as_ref().unwrap();
    let old = m.stamp();
    let frozen = m.capture();
    let mut pushed = false;
    assert_eq!(
        crate::descriptor::return_slot(address, heap.serial(), || (), || pushed = true),
        Ok(true)
    );
    assert!(pushed);
    assert!(Arc::ptr_eq(&frozen, &m.capture()));
    assert_eq!(m.write_if(Some(old), 0, view(7)), Err(Error::Stale));

    m.current.lock().unwrap().revision = u64::MAX;
    assert_eq!(
        crate::descriptor::return_slot(
            address,
            heap.serial(),
            || panic!("released"),
            || panic!("pushed")
        ),
        Err(Error::Exhausted)
    );
}
#[test]
fn a_late_remake_cannot_overwrite_a_successor_even_after_a_null_aba() {
    let (m, _) = map(14, 32, 12, 32000, Kind::Views);
    let start = m.stamp();
    m.write_if(Some(start), 0, view(0)).unwrap();
    m.clear(14, 0).unwrap();
    assert_eq!(m.write_if(Some(start), 0, view(3)), Err(Error::Stale));
    let fresh = m.stamp();
    let old = m.capture();
    m.write_if(Some(fresh), 0, view(4)).unwrap();
    assert!(old.0.get(0).is_none());
}
#[test]
fn captured_cross_heap_copy_recreates_physical_slots_or_rolls_back_whole_range() {
    let (src, _) = map(1, 4, 11, 32000, Kind::Views);
    src.write(0, view(11)).unwrap();
    src.write(1, view(22)).unwrap();
    let held = src.capture();
    drop(src);
    let sibling = |id, count, end| {
        let p = Arc::<Physical>::default();
        let pool = Pool::new(held.0.pool.arena.clone(), Kind::Views, end, p.clone()).unwrap();
        (Map::new(id, count, pool).unwrap(), p)
    };
    let (dst, p) = sibling(2, 4, 7);
    dst.write(3, view(33)).unwrap();
    dst.copy_from(&held, 0, 1, 2).unwrap();
    let c = dst.capture();
    check(&c, &p, &[None, Some(11), Some(22), Some(33)]);
    assert!(Arc::ptr_eq(&c, &{
        dst.copy_from(&held, 0, 1, 2).unwrap();
        dst.capture()
    }));
    let (small, p) = sibling(3, 2, 5);
    let before = small.capture();
    assert_eq!(
        small.copy_from(&held, 0, 0, 2),
        Err(Error::SlotBudget {
            live: 1,
            quarantined: 0,
            available: 0
        })
    );
    assert!(Arc::ptr_eq(&before, &small.capture()));
    assert!(p.live.lock().unwrap().is_empty());
}
#[test]
fn refused_slot_return_preserves_hold_and_retries_after_admission_recovers() {
    let mut words = [0u64; 32];
    let addr = words.as_mut_ptr() as u64;
    let h = registered(addr, 8);
    let m = h.map.as_ref().unwrap();
    mark(m);
    let c = m.capture();
    let a = &m.pool.arena;
    let pressure = a
        .reserve(((128 << 10) - a.stats().bytes) / 4, false)
        .unwrap();
    let retire = |released: &mut bool, pushed: &mut bool| {
        crate::descriptor::return_slot(
            addr,
            h.serial(),
            || *released = true,
            || {
                assert!(!marked(&m.capture()));
                *pushed = true;
            },
        )
    };
    let (mut released, mut pushed) = (false, false);
    assert_eq!(retire(&mut released, &mut pushed), Err(Error::Budget));
    assert!(!released && !pushed);
    assert!(marked(&m.capture()));
    drop(pressure);
    assert_eq!(retire(&mut released, &mut pushed), Ok(true));
    assert!(released && pushed);
    assert!(marked(&c));
}

#[test]
fn a_clearing_physical_slot_is_not_admissible_until_clear_finishes() {
    struct Paused {
        once: AtomicBool,
        entered: std::sync::Barrier,
        resume: std::sync::Barrier,
    }
    impl physical::Slots for Paused {
        fn make(&self, _: u32, _: &Recipe, written: &mut i32) -> Result<()> {
            *written = 1;
            Ok(())
        }
        fn clear(&self, _: u32) -> Result<()> {
            if self.once.swap(false, Relaxed) {
                self.entered.wait();
                self.resume.wait();
            }
            Ok(())
        }
    }
    let s = Arc::new(Paused {
        once: false.into(),
        entered: std::sync::Barrier::new(2),
        resume: std::sync::Barrier::new(2),
    });
    let pool = Pool::new(Arena::cpu(32000), Kind::Views, 6, s.clone()).unwrap(); // two generation slots
    let m = Map::new(1, 1, pool).unwrap();
    m.write(0, view(3)).unwrap();
    let old = m.capture();
    let slot = old.0.get(0).unwrap().slot;
    m.write(0, view(4)).unwrap();
    s.once.store(true, Relaxed);
    std::thread::scope(|scope| {
        scope.spawn(move || drop(old));
        s.entered.wait();
        let result = m.write(0, view(5));
        s.resume.wait();
        assert_eq!(
            result,
            Err(Error::SlotBudget {
                live: 2,
                quarantined: 0,
                available: 0
            })
        );
    });
    m.write(0, view(5)).unwrap();
    assert_eq!(m.capture().0.get(0).unwrap().slot, slot);
}
