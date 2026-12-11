//! One process per adapter and mode: startup, budget counters and heap choice
//! are process-scoped. Time CPU fill + command recording + GPU copy + fence;
//! exclude device setup, the warmup and the final correctness readback.
use super::*;
use crate::{d3d12::*, gputest};
use std::time::{Duration, Instant};
use windows::core::Interface;

fn thread_cpu() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) },
        0
    );
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

#[test]
#[ignore = "game-free upload benchmark; run alone per adapter with LARP_UPLOAD_REBAR=0 and 1"]
fn device_upload_arena_roundtrip() {
    const PIECE: usize = 256 << 10;
    const N: usize = ARENA as usize;
    const BATCHES: usize = 32;
    larp_core::logging::init();
    let gpu = gputest::gpu();
    let device = gpu.device();
    let desc = unsafe { gpu.host.adapter().unwrap().GetDesc1().unwrap() };
    let name = String::from_utf16_lossy(&desc.Description);
    let name = name.trim_end_matches('\0');
    if let Ok(filter) = std::env::var("VKD3D_FILTER_DEVICE_NAME") {
        assert!(name.contains(&filter));
    }
    let active = gpu.host.rebar_staging;
    if std::env::var("LARP_UPLOAD_REBAR").as_deref() == Ok("1") {
        assert!(active);
    }
    let queue = gputest::queue(device, D3D12_COMMAND_LIST_TYPE_COPY);
    // Play runs already have a mapped Bind buffer. vkd3d's subsequent UPLOAD
    // placement can depend on that; prime it identically in both arms.
    let _bind = gpu
        .host
        .card_mapped_buffer(crate::hostmem::Pool::Bind, 65536);
    let dest = gputest::buffer(
        device,
        D3D12_HEAP_TYPE_DEFAULT,
        ARENA,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COMMON,
    );
    let read = gputest::buffer(
        device,
        D3D12_HEAP_TYPE_READBACK,
        ARENA,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let mut staging = Staging::new("roundtrip", |_, _| {});
    let mut src: Vec<u8> = (0..N).map(|i| (i ^ (i >> 7) ^ (i >> 16)) as u8).collect();
    let mut rates = Vec::new();
    let mut times = Vec::new();
    // SAFETY: allocator and list reset only after their queue fence. All
    // resources outlive submission. The CPU reads only the READBACK buffer.
    unsafe {
        let alloc: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)
            .unwrap();
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &alloc, None)
            .unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let lists = [Some(list.cast().unwrap())];
        list.Close().unwrap();
        let mut serial = 0u64;
        let submit = |serial| {
            list.Close().unwrap();
            queue.ExecuteCommandLists(borrow_slice(&lists));
            queue.Signal(&fence, serial).unwrap();
            fence
                .SetEventOnCompletion(serial, Default::default())
                .unwrap();
            assert_eq!(fence.GetCompletedValue(), serial);
        };
        for sample in 0..6 {
            let start = Instant::now();
            let cpu = thread_cpu();
            for _ in 0..if sample == 0 { 2 } else { BATCHES } {
                serial += 1;
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                for (i, chunk) in src.chunks_exact_mut(PIECE).enumerate() {
                    chunk[..8].copy_from_slice(&(serial + i as u64).to_le_bytes());
                    let piece = staging
                        .cut_after(PIECE as u64, || fence.GetCompletedValue())
                        .unwrap_or_else(|want| {
                            let made = want.make().unwrap();
                            assert_eq!(
                                made.card, active,
                                "benchmark must exercise the requested backing"
                            );
                            let mut heap = Default::default();
                            made.buffer
                                .GetHeapProperties(Some(&mut heap), None)
                                .unwrap();
                            assert_eq!(heap.Type == D3D12_HEAP_TYPE_GPU_UPLOAD, active);
                            staging.cut_with(PIECE as u64, made).ok().unwrap()
                        });
                    staging.fill_with(&piece, |dst| dst.copy_from_slice(chunk));
                    list.CopyBufferRegion(
                        &dest,
                        (i * PIECE) as u64,
                        &piece.buffer,
                        piece.offset,
                        PIECE as u64,
                    );
                    staging.taken(piece.arena, serial);
                }
                submit(serial);
            }
            if sample != 0 {
                times.push((thread_cpu() - cpu).as_secs_f64() * 1000.0);
                rates.push(
                    (BATCHES * N) as f64 / (1u64 << 30) as f64 / start.elapsed().as_secs_f64(),
                );
            }
        }
        assert_eq!(
            staging.arenas.len(),
            1,
            "every batch recycled the completed arena"
        );
        alloc.Reset().unwrap();
        list.Reset(&alloc, None).unwrap();
        list.CopyBufferRegion(&read, 0, &dest, 0, ARENA);
        submit(serial + 1);
    }
    let out = gputest::words(&read, N / 4);
    assert!(
        src.chunks_exact(4)
            .zip(out)
            .all(|(s, w)| s == w.to_ne_bytes())
    );
    gputest::check("upload, recycle, and readback");
    line();
    rates.sort_by(f64::total_cmp);
    times.sort_by(f64::total_cmp);
    eprintln!(
        "{name} rebar={active} median of 5 x 512 MiB: {:.2} GiB/s, {:.2} ms submitter CPU",
        rates[2], times[2]
    );
}

#[test]
#[ignore = "requires D3D12 staging; use LARP_UPLOAD_REBAR=1 to exercise the VRAM cap"]
fn device_upload_arena_cap_and_fence_lifetime() {
    let gpu = gputest::gpu();
    let make = |own| {
        Want {
            len: ARENA_PIECE_MOST,
            own,
            name: "cap probe",
            made: |_, _| {},
        }
        .make()
        .unwrap()
    };
    assert!(!make(true).card, "single-shot buffers never spend VRAM");
    let first = make(false);
    if !gpu.host.rebar_staging {
        assert!(!first.card);
        return;
    }
    let second = make(false);
    assert!(first.card && second.card);
    assert!(!make(false).card, "cap shared across staging users");

    let mut pool = Staging::new("cap probe", |_, _| {});
    let piece = pool.cut_with(32, first).ok().unwrap();
    assert!(pool.trim_when(12, 0, true).is_empty());
    pool.taken(piece.arena, 12);
    assert!(pool.trim_when(11, 0, true).is_empty());
    assert!(
        pool.trim_when(12, 0, false).is_empty(),
        "keep current without pressure"
    );
    assert_eq!(pool.trim_when(12, 0, true).len(), 1);
    assert!(pool.current.is_none());
    assert!(
        !make(false).card,
        "a surviving resource reference still owns its charge"
    );
    drop(piece);
    assert!(make(false).card, "last release returned a slot");
    drop(second);
    gputest::check("staging cap and retirement");
}
