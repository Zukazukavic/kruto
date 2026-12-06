//! The sidecar's tests: captures from memory, the budget, and on a card of
//! ray tracing tier 1.1 the builds, compaction, top levels, rehydration,
//! refits, the expansion of compressed index streams and steady rebuilds.
//!
//! From foxhound PR #40 (47deda8, commits 339f843, bd035b2, f36beee and
//! 9f61072 by Dastano), there from aleksesipenko/VIctory-RTX (GPL-3.0).
//! What differs here:
//!
//! - No debug layer (vkd3d-proton has none): a device removed is the only
//!   error the card tests see. Upstream's main test, `dxr_ada_debug_layer`,
//!   is `dxr_sidecar_on_the_card` here.
//! - The device is this file's own ([`rig`]), not `victory_shader`'s test
//!   host (this crate does not ask for that feature).
//! - The rays of [`assert_trace`] are traced by a kernel in HLSL written
//!   here, with the top level bound as a root SRV in the slot of
//!   `victory_shader::emit::SLOT_TLAS_0`. Upstream takes the kernel from
//!   `victory_shader::emit::rt_replay`, which is not in this tree yet.
//! - No structure view is written into a view heap (see the module's text).
//! - The card tests do not run on an NVIDIA card unless
//!   `VICTORY_DXR_TESTS_NVIDIA=1`: a trace through a view heap hung the
//!   RTX 5090 on 2026-11-29, and nothing here has been tried on it.

use super::*;
use abi::{
    GuestBuildAsInputs, GuestGeometryDesc, GuestGeometryTrianglesDesc, GuestGeometryUnion,
    GuestPostbuildInfoDesc, GuestStreamDesc,
};
use windows::Win32::Graphics::Dxgi::{
    Common::*, CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIFactory4,
};

fn guest(dst: u64, kind: u32, count: u32, data: u64) -> GuestBatchedDesc2 {
    GuestBatchedDesc2 {
        desc: GuestBuildAsDesc {
            dest_va: dst,
            inputs: GuestBuildAsInputs {
                kind,
                flags: 0,
                num_descs: count,
                descs_layout: 0,
                ptr_or_va: data,
            },
            source_va: 0,
            scratch_va: 0,
        },
        num_postbuild_info_descs: 0,
        _pad: 0,
        postbuild_info_descs: 0,
        stream_desc: GuestStreamDesc {
            size_in_bytes: 0,
            data: 0,
        },
    }
}

fn triangle() -> GuestGeometryDesc {
    GuestGeometryDesc {
        kind: 0,
        flags: 1,
        data: GuestGeometryUnion {
            triangles: GuestGeometryTrianglesDesc {
                transform3x4: 0,
                index_format: DXGI_FORMAT_UNKNOWN.0 as u32,
                vertex_format: DXGI_FORMAT_R32G32B32_FLOAT.0 as u32,
                index_count: 0,
                vertex_count: 3,
                index_buffer: 0,
                vertex_buffer_va: 0x10_0000,
                vertex_buffer_stride: 12,
            },
        },
    }
}

#[test]
fn descriptor_batch_survives_reuse_and_rejects_each_bad_element() {
    let mut geom = triangle();
    let mut pointers = [&raw const geom as u64];
    let mut pb = GuestPostbuildInfoDesc {
        dest_buffer: 0xa000,
        info_type: 2,
        _pad: 0,
    };
    let mut e = guest(0x100, 1, 1, pointers.as_ptr() as u64);
    e.desc.inputs.descs_layout = 1;
    e.num_postbuild_info_descs = 1;
    e.postbuild_info_descs = &raw const pb as u64;
    let mut batch = [e, e];
    batch[1].desc.inputs.ptr_or_va = 0;
    let c = capture_build(2, batch.as_ptr());
    pointers[0] = 0;
    geom.flags = 0;
    pb.info_type = 99;
    std::hint::black_box((pointers, geom, pb));
    assert_eq!(c.count(), 2);
    let Op::Build(b) = &c.0[0] else { panic!() };
    let Ok(capture::Inputs::Blas(g)) = &b.inputs else {
        panic!()
    };
    assert!(matches!(g[..], [capture::Geometry::Triangles(1, _)]));
    assert_eq!(b.postbuild[0].info_type, 2);
    assert!(matches!(&c.0[1],Op::Build(b) if b.inputs.is_err()));
}

#[test]
fn rehydrate_uses_header_address_even_when_extra_is_zero() {
    let src = [0u32; 16];
    let mut extra = [0u32; 16];
    extra[0] = 0x0100_0006;
    let mut d = guest(0x100, 0, 0, 0).desc;
    d.source_va = src.as_ptr() as u64;
    for (p, want) in [
        (None, Some(0)),
        (Some(extra.as_ptr() as u64), Some(extra[0])),
        (Some(0), None),
    ] {
        let mut b = capture_rehydrate(
            1,
            &d,
            p.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
        );
        b.rehydrated(0x80070057u32 as i32);
        let Op::Build(op) = &b.0[0] else { panic!() };
        let r = op.rehydrate.as_ref().unwrap();
        assert_eq!(op.desc.source_va, d.source_va);
        assert_eq!(r.extra, p);
        assert_eq!(r.header.as_ref().ok().map(|h| h[0]), want);
        assert_eq!(r.hr, 0x80070057u32 as i32);
    }
}

#[test]
fn phase_two_budget_uses_the_smaller_ceiling() {
    let gib = 1 << 30;
    assert_eq!(memory::limit(12800 << 20, 16 * gib), 12800 << 20);
    assert_eq!(memory::limit(12800 << 20, 8 * gib), 7 * gib);
    assert_eq!(
        memory::limit(12800 << 20, 12 * gib),
        12 * gib - (12 * gib) / 10
    );
    assert_eq!(memory::limit(12800 << 20, gib / 2), 0);
}

/// A device of this test's own.
struct Rig {
    device: ID3D12Device,
}

/// A device with ray tracing tier 1.1, a direct queue on it and its
/// adapter, for the card test `name`; `None`, with the reason said, where
/// there is none or the card is NVIDIA's and was not asked for.
fn rig(name: &str) -> Option<(Rig, ID3D12CommandQueue, IDXGIAdapter3)> {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creation.
    if unsafe { D3D12CreateDevice(None, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
        eprintln!("skipping {name}: no D3D12 device");
        return None;
    }
    let device = device?;
    let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: the feature query writes the structure of the given size.
    let tier_ok = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32).is_ok()
    } && o5.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0;
    if !tier_ok {
        eprintln!("skipping {name}: the device lacks ray tracing tier 1.1");
        return None;
    }
    // SAFETY: plain creation on our device.
    let made: windows::core::Result<(ID3D12CommandQueue, IDXGIAdapter3)> = unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).and_then(|factory| {
            Ok((
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?,
                factory.EnumAdapterByLuid(device.GetAdapterLuid())?,
            ))
        })
    };
    let (queue, adapter) = match made {
        Ok(made) => made,
        Err(e) => {
            eprintln!("skipping {name}: no queue or no DXGI adapter of the device ({e})");
            return None;
        }
    };
    // SAFETY: a live adapter.
    let vendor = unsafe { adapter.GetDesc1() }.map(|d| d.VendorId).unwrap_or(0);
    if vendor == 0x10de && std::env::var_os("VICTORY_DXR_TESTS_NVIDIA").is_none_or(|v| v != "1") {
        eprintln!("skipping {name}: an NVIDIA card (VICTORY_DXR_TESTS_NVIDIA=1 runs it there)");
        return None;
    }
    eprintln!("{name}: on adapter vendor {vendor:#x}");
    Some((Rig { device }, queue, adapter))
}

fn send(side: &Sidecar, captured: Captured, input: &ID3D12Resource) {
    let work = captured
        .0
        .into_iter()
        .map(|o| Work::bind(o, |_, _| Ok((input.clone(), 0))))
        .collect();
    side.execute(work);
}
fn finish(side: &Sidecar) {
    let mut e = side.lock();
    let n = e.next - 1;
    e.wait(n).unwrap();
}
fn instance(blas: u64) -> [u8; 64] {
    let mut a = [0; 64];
    for i in [0, 5, 10] {
        a[4 * i..4 * i + 4].copy_from_slice(&1.0f32.to_le_bytes());
    }
    a[48..52].copy_from_slice(&0xd5123456u32.to_le_bytes());
    a[52..56].copy_from_slice(&0x01765432u32.to_le_bytes());
    a[56..].copy_from_slice(&blas.to_le_bytes());
    a
}

#[test]
fn dxr_sidecar_on_the_card() {
    // (upstream: D3D12's debug switch is process-wide and must precede
    // device creation. Kept: a process of its own for the sidecar.)
    const NAME: &str = "dxr::tests::dxr_sidecar_on_the_card";
    if std::env::var_os("VICTORY_TEST_ISOLATED_DXR").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("VICTORY_TEST_ISOLATED_DXR", "1")
            .status()
            .unwrap();
        assert!(status.success(), "isolated Ada gate failed");
        return;
    }
    let Some((h, queue, adapter)) = rig(NAME) else {
        return;
    };
    let side = Sidecar::new(&h.device, &queue, Some(&adapter)).unwrap();
    let geom = triangle();
    let mut blas = guest(0x1000, 1, 1, &raw const geom as u64);
    blas.desc.inputs.flags = 1;
    let vb: Vec<_> = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    let vertex = commands::upload(&mut side.lock().mem, &vb).unwrap();
    send(&side, capture_build(1, &blas), &vertex);
    send(&side, Captured::copy(0x2000, 0x1000, 1), &vertex); // query still pending is a valid case
    let mut bytes = Vec::from(instance(0x2000));
    bytes.extend_from_slice(&instance(0)); // legal inactive instance, including a nonzero mask
    let input = commands::upload(&mut side.lock().mem, &bytes).unwrap();
    let tlas = guest(0x3000, 0, 2, 0x30_0000);
    send(&side, capture_build(1, &tlas), &input);
    // Read back the production patcher's *output* independently; byte 56..64
    // of the live instance is the only field allowed to change.
    let (out, expected_va) = {
        let e = side.lock();
        let f = e.pending.back().unwrap();
        (f.patched[0].clone(), e.entries[&0x2000].storage.gpu)
    };
    let patched = read_patched(&side, &out, bytes.len());
    let mut expected = bytes.clone();
    expected[56..64].copy_from_slice(&expected_va.to_le_bytes());
    assert_eq!(patched, expected);
    finish(&side);
    let top = side.srv(0x3000).expect("complete TLAS");
    let empty = side.srv(0).expect("built empty TLAS");
    // (upstream writes views of `top` and `empty` into a view heap here; left out)
    {
        let e = side.lock();
        let s = &e.stats;
        assert_eq!(
            (
                s.input,
                s.built,
                s.failed,
                s.skipped,
                s.missing_blas,
                s.compacted,
                s.tlas
            ),
            (3, 3, 0, 0, 0, 1, 1)
        );
        eprintln!(
            "DXR>=1.1 dynamic_blas={} compacted={} tlas={} missing_blas=0 compacted_size={}B",
            s.dynamic,
            s.compacted,
            s.tlas,
            e.entries[&0x1000].compact_size.load(Relaxed)
        );
    }
    // Freeze actual GPU versions at this point; pre-existing BLAS/TLAS use DXR
    // serialization, including an address map for TLAS relocation.
    let dir = tempfile::tempdir().unwrap();
    let snapshot: Vec<_> = capture_build(1, &tlas)
        .0
        .into_iter()
        .map(|o| Work::bind(o, |_, _| Ok((input.clone(), 0))))
        .collect();
    packet::save(&mut side.lock(), &snapshot, dir.path(), 7, 2).unwrap();
    let mut files = 0;
    for file in std::fs::read_dir(dir.path().join("native-rt")).unwrap() {
        let data = std::fs::read(file.unwrap().path()).unwrap();
        let (body, digest) = data.split_at(data.len() - 32);
        assert_eq!(blake3::hash(body).as_bytes(), digest);
        if body.starts_with(b"VRTBATCH") {
            assert!(body.ends_with(&bytes));
        } else {
            assert_eq!(&body[..8], b"VRTSEEDS");
            assert_eq!(u64::from_le_bytes(body[16..24].try_into().unwrap()), 4);
        }
        files += 1;
    }
    assert_eq!(files, 2);
    assert_trace(&h, &side, &top, 0);
    // Rehydrate two real geometries in order. The first triangle is outside the
    // ray. Hardware must report geometry index 1 for the second triangle.
    let mut second = geom;
    unsafe {
        second.data.triangles.vertex_buffer_va += 0x10000;
    }
    let geoms = [geom, second];
    let header = [0x0100_0000u32; 16];
    let mut static_desc = guest(0x8000, 1, 2, geoms.as_ptr() as u64).desc;
    static_desc.source_va = header.as_ptr() as u64;
    let shifted: Vec<u8> = [4f32, 0., 0., 5., 0., 0., 4., 1., 0.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .chain(vb.iter().copied())
        .collect();
    let static_vb = commands::upload(&mut side.lock().mem, &shifted).unwrap();
    let ops = capture_rehydrate(1, &static_desc, std::ptr::null())
        .0
        .into_iter()
        .map(|op| {
            Work::bind(op, |va, _| {
                Ok((static_vb.clone(), if va == 0x10_0000 { 0 } else { 36 }))
            })
        })
        .collect();
    side.execute(ops);
    let si = commands::upload(&mut side.lock().mem, &instance(0x8000)).unwrap();
    send(
        &side,
        capture_build(1, &guest(0x9000, 0, 1, 0x90_0000)),
        &si,
    );
    finish(&side);
    assert_trace(&h, &side, &side.srv(0x9000).unwrap(), 1);
    assert_eq!(side.lock().stats.static_blas, 1);
    eprintln!(
        "Ada inline RayQuery dynamic GeometryIndex=0, rehydrated GeometryIndex=1, mask and instance attributes verified"
    );
    // A legal inactive float triangle (NaN x) cannot replace an active one
    // by refit. In strict mode (`VICTORY_DXR_STRICT_TLAS=1`), a full build
    // invalidates TLAS 0x3000 without harming its held `top` SRV; in live mode
    // (`!strict_tlas()`), the full rebuild writes to a fresh immutable slab slice
    // so TLAS 0x3000 stays live and traces its pinned previous BLAS.
    let old_2000_gpu = side.lock().entries[&0x2000].storage.gpu;
    blas.desc.dest_va = 0x2000;
    blas.desc.source_va = 0x2000;
    blas.desc.inputs.flags = 0x21;
    let mut inactive = vb.clone();
    inactive[..4].copy_from_slice(&f32::NAN.to_le_bytes());
    let changed = commands::upload(&mut side.lock().mem, &inactive).unwrap();
    send(&side, capture_build(1, &blas), &changed);
    finish(&side);
    if strict_tlas() {
        assert!(side.srv(0x3000).is_none());
    } else {
        assert_eq!(side.srv(0x3000), Some(top.clone()));
        // Verify P2 #3: diagnostic seed capture includes the older pinned BLAS 0x2000
        // generation still referenced by live TLAS 0x3000 so every serialized TLAS
        // relocation pointer resolves in `VRTSEEDS`.
        let new_2000_gpu = side.lock().entries[&0x2000].storage.gpu;
        assert_ne!(new_2000_gpu, old_2000_gpu);
        let seed_dir = tempfile::tempdir().unwrap();
        packet::save(&mut side.lock(), &[], seed_dir.path(), 8, 0).unwrap();
        let raw = std::fs::read(seed_dir.path().join("native-rt").join("initial.vrt")).unwrap();
        let (body, digest) = raw.split_at(raw.len() - 32);
        assert_eq!(blake3::hash(body).as_bytes(), digest);
        assert_eq!(&body[..8], b"VRTSEEDS");
        let mut cursor = 16usize;
        let read_u64 = |pos: &mut usize| -> u64 {
            let v = u64::from_le_bytes(body[*pos..*pos + 8].try_into().unwrap());
            *pos += 8;
            v
        };
        let count = read_u64(&mut cursor) as usize;
        let mut blas_vas = std::collections::HashSet::new();
        let mut blas_2000_count = 0usize;
        let mut tlas_3000_blob = None;
        for _ in 0..count {
            let key = read_u64(&mut cursor);
            let _serial = read_u64(&mut cursor);
            let is_top = read_u64(&mut cursor) != 0;
            let gpu_va = read_u64(&mut cursor);
            let blob_len = read_u64(&mut cursor) as usize;
            let blob = &body[cursor..cursor + blob_len];
            cursor += blob_len;
            if is_top {
                if key == 0x3000 {
                    tlas_3000_blob = Some(blob);
                }
            } else {
                blas_vas.insert(gpu_va);
                if key == 0x2000 {
                    blas_2000_count += 1;
                }
            }
        }
        assert_eq!(cursor, body.len());
        assert_eq!(
            blas_2000_count, 2,
            "VRTSEEDS must serialize both the older pinned and newer BLAS 0x2000 generations"
        );
        assert!(blas_vas.contains(&old_2000_gpu));
        assert!(blas_vas.contains(&new_2000_gpu));
        let tlas_blob = tlas_3000_blob.expect("live TLAS 0x3000 serialized in VRTSEEDS");
        let hdr_size = size_of::<D3D12_SERIALIZED_RAYTRACING_ACCELERATION_STRUCTURE_HEADER>();
        assert!(tlas_blob.len() >= hdr_size);
        // (Windows only: vkd3d-proton's serialized structure is the Vulkan
        // driver's own blob, without D3D12's header and its list of bottom
        // level pointers. RADV gave 0 at the count's place, 2026-11-29.)
        let num_ptrs = if cfg!(windows) { u64::from_le_bytes(tlas_blob[48..56].try_into().unwrap()) as usize } else { 0 };
        assert!(num_ptrs >= 1 || !cfg!(windows), "TLAS 0x3000 must serialize BLAS relocation pointers");
        let mut found_old = !cfg!(windows);
        for i in 0..num_ptrs {
            let off = hdr_size + i * 8;
            let ptr = u64::from_le_bytes(tlas_blob[off..off + 8].try_into().unwrap());
            if ptr != 0 {
                assert!(
                    blas_vas.contains(&ptr),
                    "TLAS relocation pointer {ptr:#x} missing from VRTSEEDS BLAS set"
                );
                if ptr == old_2000_gpu {
                    found_old = true;
                }
            }
        }
        assert!(
            found_old,
            "TLAS 0x3000 relocation table must resolve old pinned BLAS 0x2000 VA"
        );
    }
    assert_eq!(side.lock().stats.refits, 0);
    assert_trace(&h, &side, &top, 0); // this SRV still pins the previous BLAS
    assert!(side.srv(0x9000).is_some());

    let mut norm_geom = triangle();
    norm_geom.data.triangles.vertex_format = DXGI_FORMAT_R16G16B16A16_SNORM.0 as u32;
    norm_geom.data.triangles.vertex_buffer_stride = 8;
    let mut norm = guest(0xb000, 1, 1, &raw const norm_geom as u64);
    norm.desc.inputs.flags = 1;
    let vertices: Vec<_> = [0i16, 0, 0, 0, 32767, 0, 0, 0, 0, 32767, 0, 0]
        .into_iter()
        .flat_map(i16::to_le_bytes)
        .collect();
    let fixed = commands::upload(&mut side.lock().mem, &vertices).unwrap();
    send(&side, capture_build(1, &norm), &fixed);
    norm.desc.source_va = norm.desc.dest_va;
    norm.desc.inputs.flags = 0x21;
    send(&side, capture_build(1, &norm), &fixed);
    finish(&side);
    assert_eq!(side.lock().stats.refits, 1);
    eprintln!(
        "Ada refit: SNORM updated; float active-to-inactive full rebuild, old TLAS still traces"
    );

    let missing = commands::upload(&mut side.lock().mem, &instance(0x5000)).unwrap();
    let one = guest(0x4000, 0, 1, 0x40_0000);
    send(&side, capture_build(1, &one), &missing);
    finish(&side);
    assert!(side.srv(0x4000).is_none());
    send(&side, Captured::copy(0x3000, 0x2000, 0), &vertex);
    finish(&side);
    {
        let e = side.lock();
        assert_eq!(
            (e.stats.missing_blas, e.stats.failed, e.stats.skipped),
            (1, 1, 1)
        );
        assert_eq!(
            e.stats.input,
            e.stats.built + e.stats.skipped + e.stats.failed
        );
    }

    // Track A hardware verification on Ada under D3D12 Debug Layer:
    // 1. Canonical R16_UINT / R32_UINT indexed BLAS builds + `ScratchBatcher`
    //    multi-BLAS batching in one submit.
    // 2. Self-`CopyAs` (`dst == src`, mode=1) allocates a fresh non-overlapping slice.
    // 3. Steady-state in-place TLAS reuse (in live mode) preserves the exact same
    //    `ID3D12Resource`, replaces old BLAS pins after fence completion, preserves
    //    later queued rebuilds when an earlier rebuild fails, and retains candidate
    //    BLAS pins on failed latest in-place builds until resource destruction.
    let mut ib_vb = vb.clone(); // offset 0..36: 3 float3 vertices
    ib_vb.resize(64, 0);
    for idx in [0u16, 1, 2] {
        ib_vb.extend_from_slice(&idx.to_le_bytes()); // offset 64..70: R16 indices
    }
    ib_vb.resize(80, 0);
    for idx in [0u32, 1, 2] {
        ib_vb.extend_from_slice(&idx.to_le_bytes()); // offset 80..92: R32 indices
    }
    let idx_buf = commands::upload(&mut side.lock().mem, &ib_vb).unwrap();
    let mut g_r16 = triangle();
    g_r16.data.triangles.index_format = DXGI_FORMAT_R16_UINT.0 as u32;
    g_r16.data.triangles.index_count = 3;
    g_r16.data.triangles.index_buffer = 0x20_0000;
    let mut g_r32 = triangle();
    g_r32.data.triangles.index_format = DXGI_FORMAT_R32_UINT.0 as u32;
    g_r32.data.triangles.index_count = 3;
    g_r32.data.triangles.index_buffer = 0x20_0100;
    let indexed_batch = [
        guest(0xc000, 1, 1, &raw const g_r16 as u64),
        guest(0xd000, 1, 1, &raw const g_r32 as u64),
    ];
    let ops: Arc<[Work]> = capture_build(2, indexed_batch.as_ptr())
        .0
        .into_iter()
        .map(|op| {
            Work::bind(op, |va, _| {
                let off = match va {
                    0x10_0000 => 0,
                    0x20_0000 => 64,
                    0x20_0100 => 80,
                    _ => unreachable!(),
                };
                Ok((idx_buf.clone(), off))
            })
        })
        .collect();
    side.execute(ops);
    finish(&side);
    assert!(
        side.lock().stats.blas_batched >= 1,
        "ScratchBatcher must batch independent BLASes in one submit"
    );

    // Build TLAS 0xe000 referencing R16_UINT BLAS 0xc000.
    let inst_c = commands::upload(&mut side.lock().mem, &instance(0xc000)).unwrap();
    send(
        &side,
        capture_build(1, &guest(0xe000, 0, 1, 0xe0_0000)),
        &inst_c,
    );
    finish(&side);
    let stable_tlas = side.srv(0xe000).expect("R16_UINT TLAS");
    assert_trace(&h, &side, &stable_tlas, 0);

    // Self-CopyAs (dst == src == 0xd000) must allocate a distinct non-overlapping slice.
    let (old_d_gpu, old_d_bytes) = {
        let e = side.lock();
        let entry = &e.entries[&0xd000];
        (entry.storage.gpu, entry.storage.bytes)
    };
    send(&side, Captured::copy(0xd000, 0xd000, 1), &vertex);
    finish(&side);
    {
        let e = side.lock();
        let entry = &e.entries[&0xd000];
        let new_gpu = entry.storage.gpu;
        let new_bytes = entry.storage.bytes;
        assert_ne!(new_gpu, old_d_gpu, "self-CopyAs must not alias source VA");
        assert!(
            new_gpu + new_bytes <= old_d_gpu || old_d_gpu + old_d_bytes <= new_gpu,
            "self-CopyAs must allocate a non-overlapping slice"
        );
    }

    // Rebuild TLAS 0xe000 referencing self-compacted R32_TYPELESS BLAS 0xd000.
    let c_entry = side.lock().entries[&0xc000].clone();
    let d_entry = side.lock().entries[&0xd000].clone();
    let inst_d = commands::upload(&mut side.lock().mem, &instance(0xd000)).unwrap();
    send(
        &side,
        capture_build(1, &guest(0xe000, 0, 1, 0xe0_0000)),
        &inst_d,
    );
    finish(&side);
    if strict_tlas() {
        let strict_rebuilt = side.srv(0xe000).expect("strict TLAS rebuild");
        assert_ne!(
            strict_rebuilt, stable_tlas,
            "strict mode must allocate a fresh TLAS resource"
        );
        assert_eq!(side.lock().stats.tlas_reused, 0);
        assert_trace(&h, &side, &strict_rebuilt, 0);
        drop(strict_rebuilt);
        drop(c_entry);
        drop(d_entry);
        drop(stable_tlas);
    } else {
        assert_eq!(
            side.srv(0xe000),
            Some(stable_tlas.clone()),
            "steady-state TLAS rebuild must reuse the same ID3D12Resource in-place"
        );
        assert_trace(&h, &side, &stable_tlas, 0);
        {
            let e = side.lock();
            assert!(e.stats.tlas_reused >= 1);
            let pins = e.entries[&0xe000]
                .pins
                .as_ref()
                .unwrap()
                .lock()
                .unwrap();
            assert!(
                !pins.iter().any(|(_, p)| Arc::ptr_eq(p, &c_entry)),
                "old BLAS 0xc000 pin must be released after in-place TLAS fence completes"
            );
            assert!(
                pins.iter().any(|(_, p)| Arc::ptr_eq(p, &d_entry)),
                "new BLAS 0xd000 pin must be held by the reused TLAS PinSlot"
            );
        }

        // P1 #2 regression 1 (same batch): failed in-place TLAS f1 (all missing)
        // followed by valid in-place TLAS f2 (0xc000) in ONE batch must keep 0xe000
        // present, ready, and traceable.
        let both_inst_bytes: Vec<u8> = instance(0x5000)
            .into_iter()
            .chain(instance(0xc000))
            .collect();
        let both_inst = commands::upload(&mut side.lock().mem, &both_inst_bytes).unwrap();
        let pair_batch = [
            guest(0xe000, 0, 1, 0xe1_0000),
            guest(0xe000, 0, 1, 0xe1_0040),
        ];
        let pair_ops: Arc<[Work]> = capture_build(2, pair_batch.as_ptr())
            .0
            .into_iter()
            .map(|op| {
                Work::bind(op, |va, _| {
                    let off = if va == 0xe1_0000 { 0 } else { 64 };
                    Ok((both_inst.clone(), off))
                })
            })
            .collect();
        side.execute(pair_ops);
        finish(&side);
        assert_eq!(
            side.srv(0xe000),
            Some(stable_tlas.clone()),
            "earlier failed in-place rebuild in same batch must not evict later valid rebuild"
        );
        assert_trace(&h, &side, &stable_tlas, 0);
        {
            let e = side.lock();
            let pins = e.entries[&0xe000]
                .pins
                .as_ref()
                .unwrap()
                .lock()
                .unwrap();
            assert!(pins.iter().any(|(_, p)| Arc::ptr_eq(p, &c_entry)));
        }

        // P1 #2 regression 2 (separate queued flights, deterministic): stall DIRECT
        // behind an unsignaled fence so f1 (all missing) and f2 (valid 0xd000) are
        // guaranteed to both be pending simultaneously before collection.
        let gate: ID3D12Fence = unsafe {
            h.device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("gate fence")
        };
        unsafe { queue.Wait(&gate, 1).expect("queue wait on gate") };
        send(
            &side,
            capture_build(1, &guest(0xe000, 0, 1, 0xe2_0000)),
            &missing,
        );
        send(
            &side,
            capture_build(1, &guest(0xe000, 0, 1, 0xe2_0040)),
            &inst_d,
        );
        assert!(
            side.lock().pending.len() >= 2,
            "both f1 and f2 must be pending simultaneously before collection"
        );
        unsafe { gate.Signal(1).expect("signal gate fence") };
        finish(&side);
        assert_eq!(
            side.srv(0xe000),
            Some(stable_tlas.clone()),
            "earlier failed in-place flight must not evict later queued valid flight"
        );
        assert_trace(&h, &side, &stable_tlas, 0);
        {
            let e = side.lock();
            let pins = e.entries[&0xe000]
                .pins
                .as_ref()
                .unwrap()
                .lock()
                .unwrap();
            assert!(pins.iter().any(|(_, p)| Arc::ptr_eq(p, &d_entry)));
            assert!(
                !pins.iter().any(|(_, p)| Arc::ptr_eq(p, &c_entry)),
                "c_entry must not be in PinSlot prior to the failed-latest retention test"
            );
        }

        // P1 #1 regression: verify a brand-new candidate BLAS (`c_entry`, NOT in
        // PinSlot before the failed build) is merged into PinSlot by `retain_table_pins`
        // even when a later BLAS rebuild replaces `0xc000` and clears `self.table`
        // before `f_bad` is collected, stays alive while the external `stable_tlas`
        // COM resource is held, and releases once `stable_tlas` drops after
        // `finish_slot_readers()`.
        let c_weak = Arc::downgrade(&c_entry);
        drop(c_entry);
        drop(d_entry);
        let gate2: ID3D12Fence = unsafe {
            h.device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("gate2 fence")
        };
        unsafe { queue.Wait(&gate2, 1).expect("queue wait on gate2") };
        send(
            &side,
            capture_build(1, &guest(0xe000, 0, 1, 0xe3_0000)),
            &missing,
        );
        // Replace 0xc000 while f_bad is still pending on GPU (clears `self.table` too).
        let replace_c: Arc<[Work]> = capture_build(1, &guest(0xc000, 1, 1, &raw const g_r16 as u64))
            .0
            .into_iter()
            .map(|op| {
                Work::bind(op, |va, _| {
                    let off = if va == 0x10_0000 { 0 } else { 64 };
                    Ok((idx_buf.clone(), off))
                })
            })
            .collect();
        side.execute(replace_c);
        assert!(
            side.lock().pending.len() >= 2,
            "failed TLAS and replacement BLAS must both be pending before collection"
        );
        unsafe { gate2.Signal(1).expect("signal gate2 fence") };
        finish(&side);
        assert!(side.srv(0xe000).is_none());
        assert!(
            c_weak.strong_count() > 0,
            "brand-new candidate BLAS must be retained by PinSlot while external TLAS handle is held"
        );
        side.finish_slot_readers();
        drop(stable_tlas);
        assert_eq!(
            c_weak.strong_count(),
            0,
            "retained candidate BLAS must release once external TLAS handle drops"
        );
    }
    {
        let e = side.lock();
        assert_eq!(
            e.stats.input,
            e.stats.built + e.stats.skipped + e.stats.failed
        );
        assert!(!e.free_inst.is_empty(), "inst buffer must be returned to pool");
        assert!(
            !e.free_table_uploads.is_empty(),
            "table upload buffer must be returned to pool"
        );
    }
    drop(top);
    drop(empty);
    drop(side);
    unsafe { h.device.GetDeviceRemovedReason() }.unwrap();
}

#[test]
fn index_format_rejects_compressed_typeless_and_validates_indexed() {
    let mut mock_addr = |va: u64, len: u64, align: u64| -> Checked<u64> {
        if va == 0 || !va.is_multiple_of(align) || len == 0 || va.checked_add(len).is_none() {
            return Err("invalid GPU input range");
        }
        Ok(0x1_0000_0000 + va)
    };
    let mut build_for = |index_format: DXGI_FORMAT,
                         index_buffer: u64,
                         index_count: u32,
                         rehydrate: bool|
     -> Checked<D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC> {
        let mut t = unsafe { triangle().data.triangles };
        t.index_format = index_format.0 as u32;
        t.index_buffer = index_buffer;
        t.index_count = index_count;
        let b = capture::Build {
            desc: GuestBuildAsDesc {
                dest_va: 0x1000,
                inputs: GuestBuildAsInputs {
                    kind: 1,
                    flags: 0,
                    num_descs: 1,
                    descs_layout: 0,
                    ptr_or_va: 0,
                },
                source_va: 0,
                scratch_va: 0,
            },
            inputs: Ok(capture::Inputs::Blas(vec![capture::Geometry::Triangles(
                1, t,
            )])),
            postbuild: vec![],
            stream: vec![],
            rehydrate: rehydrate.then_some(capture::Rehydrate {
                extra: None,
                header: Ok([0x0100_0000; 16]),
                hr: 0,
            }),
        };
        match geometry::translate(&b, &mut mock_addr)? {
            Native::Blas(geoms, _) => Ok(unsafe { geoms[0].Anonymous.Triangles }),
            _ => panic!("expected BLAS"),
        }
    };

    // Standard R16_UINT (57) and R32_UINT (42) indexed triangles succeed.
    for rehydrate in [false, true] {
        let r16 = build_for(DXGI_FORMAT_R16_UINT, 0x20_0002, 3, rehydrate).unwrap();
        assert_eq!(r16.IndexFormat, DXGI_FORMAT_R16_UINT);
        assert_eq!(r16.IndexCount, 3);
        assert_eq!(r16.IndexBuffer, 0x1_0020_0002);
    }
    let r32 = build_for(DXGI_FORMAT_R32_UINT, 0x20_0004, 3, false).unwrap();
    assert_eq!(r32.IndexFormat, DXGI_FORMAT_R32_UINT);
    assert_eq!(r32.IndexCount, 3);
    assert_eq!(r32.IndexBuffer, 0x1_0020_0004);

    // Xbox XDXR compressed typeless streams (`R16_TYPELESS` = 53, `R32_TYPELESS` = 39)
    // must fail closed rather than aliasing raw integer indices.
    for rehydrate in [false, true] {
        assert_eq!(
            build_for(DXGI_FORMAT_R16_TYPELESS, 0x20_0002, 3, rehydrate).unwrap_err(),
            "compressed XDXR index format"
        );
    }
    assert_eq!(
        build_for(DXGI_FORMAT_R32_TYPELESS, 0x20_0004, 3, false).unwrap_err(),
        "compressed XDXR index format"
    );

    // Non-indexed cases normalize to DXGI_FORMAT_UNKNOWN with IndexBuffer = 0.
    let stale_unknown = build_for(DXGI_FORMAT_UNKNOWN, 0xdead_beef, 0, false).unwrap();
    assert_eq!(stale_unknown.IndexFormat, DXGI_FORMAT_UNKNOWN);
    assert_eq!(stale_unknown.IndexBuffer, 0);
    assert_eq!(stale_unknown.IndexCount, 0);

    let zero_r16 = build_for(DXGI_FORMAT_R16_UINT, 0, 0, false).unwrap();
    assert_eq!(zero_r16.IndexFormat, DXGI_FORMAT_UNKNOWN);
    assert_eq!(zero_r16.IndexBuffer, 0);
    assert_eq!(zero_r16.IndexCount, 0);

    for fmt in [DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R32_TYPELESS] {
        let zero_typeless = build_for(fmt, 0, 0, false).unwrap();
        assert_eq!(zero_typeless.IndexFormat, DXGI_FORMAT_UNKNOWN);
        assert_eq!(zero_typeless.IndexBuffer, 0);
        assert_eq!(zero_typeless.IndexCount, 0);
    }

    // Malformed cases remain rejected.
    assert_eq!(
        build_for(DXGI_FORMAT_R16_UINT, 0x20_0000, 0, false).unwrap_err(),
        "invalid index format or buffer"
    );
    assert_eq!(
        build_for(DXGI_FORMAT_R16_UINT, 0, 3, false).unwrap_err(),
        "invalid GPU input range"
    );
    assert_eq!(
        build_for(DXGI_FORMAT_R16_TYPELESS, 0x20_0000, 0, false).unwrap_err(),
        "invalid index format or buffer"
    );
    assert_eq!(
        build_for(DXGI_FORMAT_R8_UINT, 0x20_0000, 3, false).unwrap_err(),
        "invalid index format or buffer"
    );
}

#[test]
fn scratch_batcher_bumps_aligns_and_flushes_on_hazards() {
    let mut b = ScratchBatcher::default();
    assert!(!b.has_pending());

    // Consecutive independent BLAS builds bump-allocate on 256B boundaries without barriers.
    assert_eq!(b.alloc(1, 2048, 100, 0x1000, 0), (false, 0));
    assert_eq!(b.alloc(1, 2048, 300, 0x2000, 0), (false, 256));
    assert_eq!(b.alloc(1, 2048, 512, 0x3000, 0), (false, 768));
    assert!(b.has_pending());

    // Reading an unbarriered dest as a refit source forces a UAV barrier and resets cursor.
    assert_eq!(b.alloc(1, 2048, 256, 0x4000, 0x2000), (true, 0));

    // Overwriting an unbarriered dest forces a UAV barrier and resets cursor.
    assert_eq!(b.alloc(1, 2048, 256, 0x4000, 0), (true, 0));

    // Exhausting scratch capacity forces a UAV barrier and resets cursor.
    assert_eq!(b.alloc(1, 2048, 1536, 0x5000, 0), (false, 256));
    assert_eq!(b.alloc(1, 2048, 512, 0x6000, 0), (true, 0));

    // Growing to a new scratch buffer resets cursor to 0 without dropping hazard tracking.
    assert_eq!(b.alloc(2, 4096, 512, 0x7000, 0), (false, 0));
    assert_eq!(b.alloc(2, 4096, 256, 0x8000, 0x6000), (true, 0));

    b.reset();
    assert!(!b.has_pending());
}

/// The three root SRV slots of a translated program's top levels, in the
/// translator's order, and no other slot.
#[test]
fn the_top_level_slots_are_the_translators_three() {
    use victory_shader::emit::{SLOT_MEMORY, SLOT_TABLE_STRIDES, SLOT_TLAS_0, SLOT_TLAS_1, SLOT_TLAS_2};
    assert_eq!([SLOT_TLAS_0, SLOT_TLAS_1, SLOT_TLAS_2].map(top_level_slot), [Some(0), Some(1), Some(2)]);
    assert_eq!([0, 248, SLOT_TABLE_STRIDES, SLOT_MEMORY].map(top_level_slot), [None; 4]);
}

/// Only `heap` asks for the heap form.
#[test]
fn the_heap_form_is_asked_by_one_word() {
    use std::ffi::OsStr;
    assert!(heap_form_asked(Some(OsStr::new("heap"))));
    assert!(![None, Some(OsStr::new("")), Some(OsStr::new("root")), Some(OsStr::new("1"))].into_iter().any(heap_form_asked));
}

#[test]
fn cull_mask_and_refit_period_parsing() {
    use commands::{CULL_MASK_TAG_MODE, parse_cull_mask_cfg};
    assert_eq!(parse_cull_mask_cfg(None), 0);
    assert_eq!(parse_cull_mask_cfg(Some("")), 0);
    assert_eq!(parse_cull_mask_cfg(Some("0")), 0);
    assert_eq!(parse_cull_mask_cfg(Some("off")), 0);
    assert_eq!(parse_cull_mask_cfg(Some("false")), 0);
    assert_eq!(parse_cull_mask_cfg(Some("1")), 0x80);
    assert_eq!(parse_cull_mask_cfg(Some("on")), 0x80);
    assert_eq!(parse_cull_mask_cfg(Some("0x80")), 0x80);
    assert_eq!(parse_cull_mask_cfg(Some("64")), 0x40);
    assert_eq!(parse_cull_mask_cfg(Some("tag:0x80")), CULL_MASK_TAG_MODE | 0x80);
    assert_eq!(parse_cull_mask_cfg(Some("TAG:1")), CULL_MASK_TAG_MODE | 0x80);
    assert_eq!(parse_cull_mask_cfg(Some("tag:0")), 0);
    assert_eq!(parse_cull_mask_cfg(Some("256")), 0);
    assert_eq!(parse_cull_mask_cfg(Some("bogus")), 0);

    assert_eq!(parse_refit_period(None), DEFAULT_REFIT_PERIOD);
    assert_eq!(parse_refit_period(Some("0")), 0);
    assert_eq!(parse_refit_period(Some("128")), 128);
    assert_eq!(parse_refit_period(Some("nope")), DEFAULT_REFIT_PERIOD);
}

/// The trace kernel of [`assert_trace`]: `t0, space1` holds a count and 48
/// bytes a ray (origin and tMin, direction and tMax, mask), the top level
/// is the root SRV `t251, space1`, and `u0, space1` takes ten dwords a ray
/// (status, t, u, v, instance ID, instance index, contribution, geometry
/// index, primitive index, front face; zeros for a miss). The layout of
/// upstream's `rt_replay` kernel in its closest-hit mode.
const TRACE_HLSL: &str = r#"
#define RS "SRV(t0, space=1), SRV(t251, space=1), UAV(u0, space=1)"
ByteAddressBuffer rays : register(t0, space1);
RaytracingAccelerationStructure top : register(t251, space1);
RWByteAddressBuffer hits : register(u0, space1);
[RootSignature(RS)]
[numthreads(32, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= rays.Load(0)) return;
    uint at = 16 + id.x * 48;
    RayDesc r;
    r.Origin = asfloat(rays.Load3(at));
    r.TMin = asfloat(rays.Load(at + 12));
    r.Direction = asfloat(rays.Load3(at + 16));
    r.TMax = asfloat(rays.Load(at + 28));
    RayQuery<RAY_FLAG_NONE> q;
    q.TraceRayInline(top, RAY_FLAG_NONE, rays.Load(at + 32), r);
    while (q.Proceed()) {
        if (q.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE) q.CommitNonOpaqueTriangleHit();
    }
    uint o = id.x * 40;
    if (q.CommittedStatus() == COMMITTED_TRIANGLE_HIT) {
        hits.Store(o, 1);
        hits.Store(o + 4, asuint(q.CommittedRayT()));
        hits.Store2(o + 8, asuint(q.CommittedTriangleBarycentrics()));
        hits.Store(o + 16, q.CommittedInstanceID());
        hits.Store(o + 20, q.CommittedInstanceIndex());
        hits.Store(o + 24, q.CommittedInstanceContributionToHitGroupIndex());
        hits.Store(o + 28, q.CommittedGeometryIndex());
        hits.Store(o + 32, q.CommittedPrimitiveIndex());
        hits.Store(o + 36, q.CommittedTriangleFrontFace() ? 1 : 0);
    } else {
        for (uint k = 0; k < 40; k += 4) hits.Store(o + k, 0);
    }
}
"#;
const HIT_WORDS: usize = 10;

fn assert_trace(h: &Rig, side: &Sidecar, top: &ID3D12Resource, geometry: u32) {
    let code = crate::host::compile(TRACE_HLSL, windows::core::s!("main"), windows::core::s!("cs_6_5")).expect("the trace kernel compiles");
    // SAFETY: the embedded root signature; the bytecode lives through the creation.
    let (root, pso): (ID3D12RootSignature, ID3D12PipelineState) = unsafe {
        let root: ID3D12RootSignature = h.device.CreateRootSignature(0, &code).expect("the trace kernel's root signature");
        let pso = h
            .device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
            .expect("the trace kernel's pipeline");
        (root, pso)
    };
    let mut words = vec![2u32, 0, 0, 0];
    for mask in [1, 2] {
        words.extend([0.25f32, 0.25, -1., 0., 0., 0., 1., 10.].map(f32::to_bits));
        words.extend([mask, 0, 0, 0]);
    }
    let rays: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let mut e = side.lock();
    let rays = commands::upload(&mut e.mem, &rays).unwrap();
    let bytes = (2 * HIT_WORDS * 4) as u64;
    let out = e
        .mem
        .buffer(
            bytes,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            memory::Class::Report,
        )
        .unwrap();
    let read = e
        .mem
        .buffer(
            bytes,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
            memory::Class::Report,
        )
        .unwrap();
    unsafe {
        let alloc: ID3D12CommandAllocator = h
            .device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let list: ID3D12GraphicsCommandList4 = h
            .device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
            .unwrap();
        list.SetPipelineState(&pso);
        list.SetComputeRootSignature(&root);
        list.SetComputeRootShaderResourceView(0, rays.GetGPUVirtualAddress());
        list.SetComputeRootShaderResourceView(1, top.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(2, out.GetGPUVirtualAddress());
        list.Dispatch(1, 1, 1);
        list.ResourceBarrier(&[crate::host::transition(
            &out,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.CopyBufferRegion(&read, 0, &out, 0, bytes);
        list.Close().unwrap();
        e.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        let n = e.next;
        e.next += 1;
        e.queue.Signal(&e.fence, n).unwrap();
        e.wait(n).unwrap();
    }
    let data = commands::read_bytes(&read, bytes as usize).unwrap();
    let hits: Vec<_> = data
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
        .collect();
    assert_eq!(
        &hits[..9],
        &[
            1,
            1f32.to_bits(),
            0.25f32.to_bits(),
            0.25f32.to_bits(),
            0x123456,
            0,
            0x765432,
            geometry,
            0
        ]
    );
    assert!(
        hits[HIT_WORDS..].iter().all(|&w| w == 0),
        "excluded instance mask must miss"
    );
}

fn read_patched(side: &Sidecar, src: &ID3D12Resource, len: usize) -> Vec<u8> {
    let mut e = side.lock();
    let dst = e
        .mem
        .buffer(
            len as u64,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
            memory::Class::Report,
        )
        .unwrap();
    // Separate Execute on the same queue: the buffer has decayed to COMMON.
    unsafe {
        let alloc: ID3D12CommandAllocator = e
            .mem
            .dev
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let list: ID3D12GraphicsCommandList = e
            .mem
            .dev
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
            .unwrap();
        list.CopyBufferRegion(&dst, 0, src, 0, len as u64);
        list.Close().unwrap();
        e.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        let n = e.next;
        e.next += 1;
        e.queue.Signal(&e.fence, n).unwrap();
        e.wait(n).unwrap();
    }
    commands::read_bytes(&dst, len).unwrap()
}


/// A compressed index stream in the console's layout (`decode.hlsl`), made
/// here from `clusters` of (vertex-list entries, local triangles), and the R32
/// indices it decodes to. Synthetic, so that no title data is checked in; the
/// shapes follow streams dumped from the title (one small cluster; two
/// clusters; three clusters with an odd vertex-list length).
fn xdxr_stream(clusters: &[(Vec<u16>, Vec<[u8; 3]>)]) -> (Vec<u8>, Vec<u8>) {
    let tris: usize = clusters.iter().map(|c| c.1.len()).sum();
    let listed: usize = clusters.iter().map(|c| c.0.len()).sum();
    let mut s = Vec::new();
    s.extend((clusters.len() as u16).to_le_bytes());
    s.extend(0u16.to_le_bytes());
    s.extend((tris as u32).to_le_bytes());
    s.extend((listed as u32).to_le_bytes());
    let (mut vbase, mut tbase) = (0u32, 0u32);
    for (verts, t) in clusters {
        let shape = (verts.len() as u32 - 1) | ((t.len() as u32 - 1) << 7);
        s.extend(shape.to_le_bytes());
        s.extend((vbase | (tbase << 16)).to_le_bytes());
        s.extend([0u8; 8]);
        vbase += verts.len() as u32;
        tbase += t.len() as u32;
    }
    let mut indices = Vec::new();
    for (c, (verts, t)) in clusters.iter().enumerate() {
        for tri in t {
            let w = u32::from(tri[0]) | (u32::from(tri[1]) << 7) | (u32::from(tri[2]) << 14) | ((c as u32) << 21);
            s.extend(w.to_le_bytes());
            for &l in tri {
                indices.extend(u32::from(verts[usize::from(l)]).to_le_bytes());
            }
        }
    }
    for (verts, _) in clusters {
        for v in verts {
            s.extend(v.to_le_bytes());
        }
    }
    (s, indices)
}

/// Synthetic compressed streams ([`xdxr_stream`]), their decoded indices and
/// vertex counts: clusters of (vertices, triangles) over `vcount` vertices.
fn xdxr_fixtures() -> Vec<(Vec<u8>, Vec<u8>, u32)> {
    let mut seed = 0x2545_f491_u32;
    let mut next = move |n: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) % n
    };
    let shapes: [(&[(u32, u32)], u32); 3] = [(&[(10, 6)], 10), (&[(100, 100), (46, 52)], 172), (&[(128, 200), (101, 150), (60, 80)], 538)];
    shapes
        .iter()
        .map(|&(clusters, vcount)| {
            let clusters: Vec<(Vec<u16>, Vec<[u8; 3]>)> = clusters
                .iter()
                .map(|&(nv, nt)| {
                    let verts = (0..nv).map(|_| next(vcount) as u16).collect();
                    let tris = (0..nt).map(|_| std::array::from_fn(|_| next(nv) as u8)).collect();
                    (verts, tris)
                })
                .collect();
            let (stream, indices) = xdxr_stream(&clusters);
            (stream, indices, vcount)
        })
        .collect()
}

fn xdxr_header(stream: &[u8]) -> [u32; 3] {
    std::array::from_fn(|i| u32::from_le_bytes(stream[4 * i..4 * i + 4].try_into().unwrap()))
}

#[test]
fn xdxr_stream_length_matches_the_fixtures() {
    let fixtures = xdxr_fixtures();
    assert_eq!(fixtures[0].0.len(), 72, "one cluster, 10 vertices, 6 triangles");
    assert_eq!(fixtures[2].0.len() % 4, 2, "an odd vertex-list length");
    for (stream, indices, _) in &fixtures {
        let tris = (indices.len() / 12) as u32;
        assert_eq!(geometry::stream_len(xdxr_header(stream), tris), Some(stream.len() as u64));
        assert_eq!(geometry::stream_len(xdxr_header(stream), tris + 1), None);
    }
    assert_eq!(geometry::stream_len([0, 1, 3], 1), None, "no cluster");
    assert_eq!(geometry::stream_len([1, 1, 200], 1), None, "list too long");
}

#[test]
fn typeless_expansions_bind_an_aligned_source() {
    let mut mock_addr = |va: u64, len: u64, align: u64| -> Checked<u64> {
        if va == 0 || !va.is_multiple_of(align) || len == 0 || va.checked_add(len).is_none() {
            return Err("invalid GPU input range");
        }
        Ok(0x1_0000_0000 + va)
    };
    let mut build_for = |index_format: DXGI_FORMAT,
                         index_buffer: u64,
                         index_count: u32,
                         opts: geometry::Opts,
                         header: Option<[u32; 3]>|
     -> Checked<(D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC, Vec<geometry::Expand>)> {
        let mut t = unsafe { triangle().data.triangles };
        t.index_format = index_format.0 as u32;
        t.index_buffer = index_buffer;
        t.index_count = index_count;
        t.vertex_format = DXGI_FORMAT_R32G32_FLOAT.0 as u32;
        t.vertex_buffer_stride = 8;
        let b = capture::Build {
            desc: guest(0x1000, 1, 1, 0).desc,
            inputs: Ok(capture::Inputs::Blas(vec![
                capture::Geometry::Triangles(1, unsafe { triangle().data.triangles }),
                capture::Geometry::Triangles(1, t),
            ])),
            postbuild: vec![],
            stream: vec![],
            rehydrate: None,
        };
        match geometry::translate_with(&b, &mut mock_addr, opts, &mut |_| header)? {
            Native::Blas(geoms, ex) => Ok((unsafe { geoms[1].Anonymous.Triangles }, ex)),
            _ => panic!("expected BLAS"),
        }
    };
    let off = geometry::Opts {
        as_uint: false,
        decode: geometry::Decode::Off,
    };
    let clamp = geometry::Opts { as_uint: true, ..off };
    let full = geometry::Opts {
        decode: geometry::Decode::Full,
        ..off
    };
    let idx = geometry::Opts {
        decode: geometry::Decode::Indices,
        ..off
    };
    // Off: refused as before.
    assert_eq!(
        build_for(DXGI_FORMAT_R16_TYPELESS, 0x20_0002, 6, off, None).unwrap_err(),
        "compressed XDXR index format"
    );
    // The plain-index experiment.
    let (t, ex) = build_for(DXGI_FORMAT_R16_TYPELESS, 0x20_0002, 6, clamp, None).unwrap();
    assert_eq!((t.IndexFormat, t.IndexCount, t.IndexBuffer), (DXGI_FORMAT_R32_UINT, 6, 0));
    assert_eq!(
        ex,
        [geometry::Expand {
            geom: 1,
            src: 0x1_0020_0000,
            shift: 2,
            wide: false,
            tris: 2,
            vertices: 3,
            len: 0,
            decode: false,
        }]
    );
    let (_, ex) = build_for(DXGI_FORMAT_R32_TYPELESS, 0x20_0004, 3, clamp, None).unwrap();
    assert_eq!((ex[0].src, ex[0].shift, ex[0].wide), (0x1_0020_0004, 0, true));
    assert_eq!(
        build_for(DXGI_FORMAT_R16_TYPELESS, 0x20_0002, 4, clamp, None).unwrap_err(),
        "compressed XDXR index format"
    );
    assert_eq!(
        build_for(DXGI_FORMAT_R32_TYPELESS, 0x20_0002, 3, clamp, None).unwrap_err(),
        "invalid typeless index buffer"
    );
    // Decode: the header sizes the bound range; the vertices move to UNORM16 at +2.
    let (t, ex) = build_for(DXGI_FORMAT_R16_TYPELESS, 0x20_0002, 6, full, Some([1, 2, 4])).unwrap();
    assert_eq!((t.IndexFormat, t.IndexCount, t.IndexBuffer), (DXGI_FORMAT_R32_UINT, 6, 0));
    assert_eq!(t.VertexFormat, DXGI_FORMAT_R16G16B16A16_UNORM);
    assert_eq!(t.VertexBuffer.StartAddress, 0x1_0010_0002);
    assert_eq!(
        ex,
        [geometry::Expand {
            geom: 1,
            src: 0x1_0020_0000,
            shift: 2,
            wide: false,
            tris: 2,
            vertices: 3,
            len: 12 + 16 + 8 + 8,
            decode: true,
        }]
    );
    let (t, ex) = build_for(DXGI_FORMAT_R16_TYPELESS, 0x20_0000, 6, idx, None).unwrap();
    assert_eq!(t.VertexFormat, DXGI_FORMAT_R32G32_FLOAT);
    assert_eq!(t.VertexBuffer.StartAddress, 0x1_0010_0000);
    assert_eq!((ex[0].shift, ex[0].len), (0, 12 + 26 * 2 + 256));
    assert_eq!(
        build_for(DXGI_FORMAT_R16_TYPELESS, 0x20_0002, 6, full, Some([1, 3, 4])).unwrap_err(),
        "invalid compressed stream header"
    );
    // R32 streams are not seen yet: refused.
    assert_eq!(
        build_for(DXGI_FORMAT_R32_TYPELESS, 0x20_0004, 6, full, None).unwrap_err(),
        "compressed XDXR index format"
    );
}

/// The expansion passes on hardware under the debug layer: the three dumped
/// streams decode to the reference indices (stream at a 2-byte offset,
/// vertices as UNORM16), a corrupted stream fails closed per triangle, and
/// the plain-index clamp makes its out-of-range triangle degenerate.
#[test]
fn dxr_typeless_expansion_on_hardware() {
    const NAME: &str = "dxr::tests::dxr_typeless_expansion_on_hardware";
    if std::env::var_os("VICTORY_TEST_ISOLATED_DXR").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("VICTORY_TEST_ISOLATED_DXR", "1")
            .env("VICTORY_NATIVE_RT_TYPELESS_AS_UINT", "1")
            .env("VICTORY_NATIVE_RT_DECODE", "1")
            .status()
            .unwrap();
        assert!(status.success(), "isolated expansion gate failed");
        return;
    }
    let Some((h, queue, adapter)) = rig(NAME) else {
        return;
    };
    let side = Sidecar::new(&h.device, &queue, Some(&adapter)).unwrap();
    const BASE: u64 = 0x10_0000;
    // Builds one typeless geometry (vertices at BASE, the stream at BASE +
    // `at`) and gives back the pass's output.
    let run = |dest: u64,
               fmt: DXGI_FORMAT,
               vfmt: DXGI_FORMAT,
               stride: u64,
               vertices: &[u8],
               vcount: u32,
               stream: &[u8],
               count: u32|
     -> Vec<u32> {
        let shift = if fmt == DXGI_FORMAT_R16_TYPELESS { 2 } else { 0 };
        let at = (vertices.len() as u64 + 16).next_multiple_of(16) + shift;
        let mut data = vertices.to_vec();
        data.resize(at as usize, 0);
        data.extend_from_slice(stream);
        data.resize(data.len().next_multiple_of(16) + 16, 0);
        let input = commands::upload(&mut side.lock().mem, &data).unwrap();
        let mut geom = triangle();
        unsafe {
            let t = &mut geom.data.triangles;
            t.vertex_buffer_va = BASE;
            t.vertex_format = vfmt.0 as u32;
            t.vertex_buffer_stride = stride;
            t.vertex_count = vcount;
            t.index_format = fmt.0 as u32;
            t.index_buffer = BASE + at;
            t.index_count = count;
        }
        let header = (stream.len() >= 12).then(|| xdxr_header(stream));
        let work = capture_build(1, &guest(dest, 1, 1, &raw const geom as u64))
            .0
            .into_iter()
            .map(|o| {
                Work::bind_with(o, |va, _| Ok((input.clone(), va - BASE)), |_| header)
            })
            .collect();
        side.execute(work);
        let out = side.lock().pending.back().unwrap().expand.clone().expect("expansion ran");
        finish(&side);
        read_patched(&side, &out, count as usize * 4)
            .chunks_exact(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect()
    };
    let words = |b: &[u8]| -> Vec<u32> {
        b.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect()
    };
    let unorm = |n: u32| -> Vec<u8> {
        (0..n)
            .flat_map(|i| [0u16, (i * 97 % 65536) as u16, (i * 31 % 65536) as u16, (i * 7 % 65536) as u16])
            .flat_map(u16::to_le_bytes)
            .collect()
    };
    let mut tris = 0;
    let fixtures = xdxr_fixtures();
    for (k, (stream, indices, vcount)) in fixtures.iter().enumerate() {
        let (vcount, stream, indices) = (*vcount, &stream[..], &indices[..]);
        let count = (indices.len() / 4) as u32;
        let got = run(
            0x1000 * (k as u64 + 1),
            DXGI_FORMAT_R16_TYPELESS,
            DXGI_FORMAT_R32G32_FLOAT,
            8,
            &unorm(vcount),
            vcount,
            stream,
            count,
        );
        assert_eq!(got, words(indices), "fixture {k}");
        tris += u64::from(count / 3);
    }
    // Corrupt the second: triangle 5 names cluster 7, triangle 120 (cluster
    // 1, 46 vertices) a local vertex 127.
    let (stream, indices, vcount) = (&fixtures[1].0[..], &fixtures[1].1[..], fixtures[1].2);
    let mut bad = stream.to_vec();
    let tri_at = 12 + 16 * 2;
    bad[tri_at + 4 * 5 + 2] |= 0xe0;
    bad[tri_at + 4 * 120] |= 0x7f;
    let count = (indices.len() / 4) as u32;
    let got = run(0x8000, DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R32G32_FLOAT, 8, &unorm(vcount), vcount, &bad, count);
    let mut want = words(indices);
    want[15..18].fill(0);
    want[360..363].fill(0);
    assert_eq!(got, want);
    tris += u64::from(count / 3);
    // The plain-index clamp (R32 streams are not decoded).
    let vb: Vec<u8> = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.].into_iter().flat_map(f32::to_le_bytes).collect();
    let plain: Vec<u8> = [0u32, 1, 2, 0, 1, 7, 2, 1, 0].into_iter().flat_map(u32::to_le_bytes).collect();
    let got = run(0x9000, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G32B32_FLOAT, 12, &vb, 3, &plain[..], 9);
    assert_eq!(got, [0, 1, 2, 0, 0, 0, 2, 1, 0]);
    {
        let e = side.lock();
        let s = &e.stats;
        assert_eq!(
            (s.built, s.failed, s.decoded_blas, s.decoded_tris, s.decode_rejected),
            (5, 0, 4, tris, 2)
        );
        assert_eq!((s.clamped_blas, s.clamped_tris, s.clamped_degenerate), (1, 3, 1));
        assert!(!e.free_expand.is_empty(), "expansion buffer must return to the pool");
    }
    drop(side);
    unsafe { h.device.GetDeviceRemovedReason() }.unwrap();
    eprintln!("typeless expansion on hardware: {tris} triangles decoded, 2 rejected, clamp 1 of 3, debug-layer errors 0");
}

#[test]
fn expansion_pool_is_bounded_by_count_and_bytes() {
    let mut pool: Vec<u64> = Vec::new();
    for w in [1 << 20, 2 << 20, 4 << 20, 8 << 20, 16 << 20] {
        pool_bounded(&mut pool, w, |&w| w);
    }
    // Five given back: the smallest goes.
    pool.sort();
    assert_eq!(pool, [2 << 20, 4 << 20, 8 << 20, 16 << 20]);
    // Past the bytes the largest goes, even the one just given back.
    pool_bounded(&mut pool, 512 << 20, |&w| w);
    pool.sort();
    assert_eq!(pool, [2 << 20, 4 << 20, 8 << 20, 16 << 20]);
    pool_bounded(&mut pool, 200 << 20, |&w| w);
    assert_eq!(pool.len(), 4);
    assert!(pool.iter().sum::<u64>() <= MAX_FREE_EXPAND_BYTES);
    assert!(pool.contains(&(200 << 20)));
}

/// A title that rebuilds the same dynamic BLAS at the same address every
/// frame and a TLAS over it, standing still (r162): after the first frames
/// the sidecar's own bytes stay flat, the old BLAS slices go back to the
/// slab once the GPU is past them, and only one BLAS stays named.
#[test]
fn dxr_steady_rebuilds_keep_own_memory_flat() {
    const NAME: &str = "dxr::tests::dxr_steady_rebuilds_keep_own_memory_flat";
    if std::env::var_os("VICTORY_TEST_ISOLATED_DXR").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("VICTORY_TEST_ISOLATED_DXR", "1")
            .status()
            .unwrap();
        assert!(status.success(), "isolated steady-state gate failed");
        return;
    }
    let Some((h, queue, adapter)) = rig(NAME) else {
        return;
    };
    let side = Sidecar::new(&h.device, &queue, Some(&adapter)).unwrap();
    let geom = triangle();
    let blas = guest(0x1000, 1, 1, &raw const geom as u64);
    let vb: Vec<_> = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    let vertex = commands::upload(&mut side.lock().mem, &vb).unwrap();
    let input = commands::upload(&mut side.lock().mem, &instance(0x1000)).unwrap();
    let tlas = guest(0x3000, 0, 1, 0x30_0000);
    let frame = || {
        send(&side, capture_build(1, &blas), &vertex);
        send(&side, capture_build(1, &tlas), &input);
        side.collect();
    };
    for _ in 0..32 {
        frame();
    }
    finish(&side);
    let (own, slab) = (memory::own_local(), memory::slab_bytes());
    let classes = |_: ()| {
        [Class::Slab, Class::Tlas, Class::Scratch, Class::Expand, Class::Instances, Class::Table, Class::Report, Class::Host]
            .map(memory::own)
    };
    let before = classes(());
    for _ in 0..400 {
        frame();
    }
    finish(&side);
    let e = side.lock();
    let c = e.census();
    eprintln!(
        "steady rebuilds: own {own} -> {} bytes ({before:?} -> {:?}), slab {slab} -> {}, census {c:?}, dynamic_blas={} tlas={} reused={}",
        memory::own_local(),
        classes(()),
        memory::slab_bytes(),
        e.stats.dynamic,
        e.stats.tlas,
        e.stats.tlas_reused
    );
    assert_eq!(e.stats.failed, 0);
    assert_eq!(e.stats.dynamic, 432);
    assert_eq!(memory::slab_bytes(), slab, "no new slab for rebuilds at the same address");
    // BLAS slabs, TLAS, scratch and expansion output exactly flat; the
    // bounded pools (instances, tables, reports, uploads) may still fill to
    // their bounds while in-flight counts vary.
    let after = classes(());
    assert_eq!(after[..4], before[..4], "own bytes grew in a still scene");
    assert!(memory::own_local() <= own + (16 << 20));
    assert_eq!(c.blas_entries, 1);
    assert_eq!(c.blas_retiring, 0, "old BLAS slices retire once the GPU is past them");
    assert!(memory::own(Class::Slab) >= c.blas_live && memory::own(Class::Tlas) > 0);
    drop(e);
    drop(side);
    unsafe { h.device.GetDeviceRemovedReason() }.unwrap();
}
