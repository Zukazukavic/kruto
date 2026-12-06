//! Inline ray queries on a card: DXIL from our own writer (`ray_query`)
//! traced against a host acceleration structure, both as a bound root SRV
//! (`t251, space1`, [`SLOT_TLAS_0`](super::SLOT_TLAS_0)) and as
//! `ResourceDescriptorHeap[0]` (that one by hand only, see its test). The
//! tests skip without a device of ray tracing tier 1.1.
//!
//! The scene's bottom level is built with `ALLOW_COMPACTION` and a
//! compacted-size query, copied in `COMPACT` mode and asked for its size
//! again, and the top level names the compacted copy: the calls the
//! hardware ray tracing sidecar makes for every structure of the title.
//!
//! From foxhound PR #40 (47deda8, commit 50c773a by Dastano):
//! `rayquery_tests.rs`, its opaque hit and miss test and scene runner, there
//! from aleksesipenko/VIctory-RTX and adapted from maren-halv/VIctory-DXR @
//! cd87189 (GPL-3.0). The compaction is added here (upstream builds plain
//! structures in this test and compacts in its sidecar's tests); the DXIL
//! validator is used where one is found, as in the other tests of this
//! tree. The scene runner also serves the lift's card tests
//! (`rayquery_multi_tests.rs`, `rayquery_wave64_tests.rs`, [`Bindings::Guest`]).
//! Upstream's three card tests of the other query shapes (non-opaque with
//! Proceed and commit, the two-pass loop, front and back tracking) are not
//! ported: the lift's own tests validate those shapes' DXIL only.

use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::bitcode::{Attr, Bin, Cast, Term, V, pred};
use super::host::Host;
use super::ray_query::{Ray, RayQuery, rq_op};
use super::shader::{ROOT_CBV_SPACE, Shader};
use super::validator::Validator;
use crate::dxbc::{Container, FourCC};

const D3D_SHADER_FEATURE_RAYTRACING_TIER_1_1: u64 = 0x10_0000;
const D3D_SHADER_FEATURE_RESOURCE_DESCRIPTOR_HEAP_INDEXING: u64 = 0x200_0000;

/// Dwords written per lane by the opaque hit/miss shader (22 used, padded to 24).
const OPAQUE_LANE_STRIDE_DWORDS: u32 = 24;

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

fn sfi0_flags(dxil: &[u8]) -> u64 {
    let c = Container::parse(dxil).expect("valid DXBC container");
    let part = c.part(FourCC::SFI0).expect("SFI0 part");
    u64::from_le_bytes(part.data[..8].try_into().expect("8-byte SFI0"))
}

/// Validates `dxil` where a validator is found (`VICTORY_DXIL`); says so where not.
fn validate_dxil(label: &str, dxil: &[u8]) -> bool {
    let Ok(mut validator) = Validator::load(Validator::default_path().as_deref()) else {
        eprintln!("{label}: no DXIL validator; not validated");
        return false;
    };
    let mut copy = dxil.to_vec();
    validator
        .validate(&mut copy)
        .unwrap_or_else(|e| panic!("{label}: DXIL validation failed: {e}"));
    true
}

fn store_i32(s: &mut Shader, b: usize, uav: V, byte_off: V, val: V) {
    let undef = s.m.undef(s.t.i32);
    let mask = s.m.i8(1);
    let align = s.m.i32(4);
    let void = s.t.void;
    s.op(
        b,
        "rawBufferStore.i32",
        Attr::NoUnwind,
        void,
        140,
        &[uav, byte_off, undef, val, undef, undef, undef, mask, align],
    );
}

fn store_f32(s: &mut Shader, b: usize, uav: V, byte_off: V, val: V) {
    let bits = s.m.cast(b, Cast::Bitcast, val, s.t.i32);
    store_i32(s, b, uav, byte_off, bits);
}

fn byte_offset(s: &mut Shader, b: usize, base: V, dword_index: u32) -> V {
    if dword_index == 0 {
        return base;
    }
    let off = s.m.i32(dword_index * 4);
    s.m.bin(b, Bin::Add, base, off)
}

/// `[numthreads(2, 1, 1)]` compute shader tracing lane 0 (hitting ray) and
/// lane 1 (missing ray) against either a bound root SRV (`t0, space1`) or
/// `ResourceDescriptorHeap[0]`, storing all committed hit fields to `u0, space1`.
fn emit_opaque_hit_miss_cs(use_heap: bool) -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([2, 1, 1]);
    let entry = s.entry;
    let loop_head = s.m.new_block();
    let loop_body = s.m.new_block();
    let done = s.m.new_block();

    let uav = s.root_uav_handle(0);
    let tlas = if use_heap {
        let idx = s.m.i32(0);
        s.heap_handle(entry, idx, false, false, (16, 0))
    } else {
        s.root_srv_handle(super::SLOT_TLAS_0)
    };

    let i32t = s.t.i32;
    let tid = s.op(
        entry,
        "flattenedThreadIdInGroup.i32",
        Attr::ReadNone,
        i32t,
        96,
        &[],
    );
    let zero_i = s.m.i32(0);
    let is_lane0 = s.m.cmp(entry, pred::EQ, tid, zero_i);

    let hit_ox = s.m.f32(11.0f32.to_bits());
    let hit_oy = s.m.f32(22.0f32.to_bits());
    let miss_o = s.m.f32(100.0f32.to_bits());
    let ox = s.m.select(entry, is_lane0, hit_ox, miss_o);
    let oy = s.m.select(entry, is_lane0, hit_oy, miss_o);
    let oz = s.m.f32(1.0f32.to_bits());
    let t_min = s.m.f32(0.001f32.to_bits());
    let dx = s.m.f32(0.0f32.to_bits());
    let dy = s.m.f32(0.0f32.to_bits());
    let dz = s.m.f32(1.0f32.to_bits());
    let t_max = s.m.f32(100.0f32.to_bits());

    let rq = RayQuery::allocate(&mut s, 0);
    let mask = s.m.i32(0xFF);
    rq.trace(
        &mut s,
        entry,
        tlas,
        zero_i,
        Ray {
            mask,
            origin: [ox, oy, oz],
            t_min,
            direction: [dx, dy, dz],
            t_max,
        },
    );
    s.m.terminate(entry, Term::Br(loop_head));

    let more = rq.proceed(&mut s, loop_head);
    s.m.terminate(loop_head, Term::CondBr(more, loop_body, done));

    // Opaque-only scene: abort if any non-opaque candidate unexpectedly appears.
    rq.abort(&mut s, loop_body);
    s.m.terminate(loop_body, Term::Br(loop_head));

    let stride = s.m.i32(OPAQUE_LANE_STRIDE_DWORDS * 4);
    let base = s.m.bin(done, Bin::Mul, tid, stride);

    let status = rq.integer(&mut s, done, rq_op::COMMITTED_STATUS);
    let ray_t = rq.scalar_float(&mut s, done, rq_op::COMMITTED_RAY_T);
    let bary_u = rq.vector(&mut s, done, rq_op::COMMITTED_TRIANGLE_BARYCENTRICS, 0);
    let bary_v = rq.vector(&mut s, done, rq_op::COMMITTED_TRIANGLE_BARYCENTRICS, 1);
    let inst_id = rq.integer(&mut s, done, rq_op::COMMITTED_INSTANCE_ID);
    let inst_idx = rq.integer(&mut s, done, rq_op::COMMITTED_INSTANCE_INDEX);
    let geom_idx = rq.integer(&mut s, done, rq_op::COMMITTED_GEOMETRY_INDEX);
    let prim_idx = rq.integer(&mut s, done, rq_op::COMMITTED_PRIMITIVE_INDEX);
    let contrib = rq.integer(&mut s, done, rq_op::COMMITTED_INSTANCE_CONTRIBUTION);
    let front_i1 = rq.scalar_bit(&mut s, done, rq_op::COMMITTED_TRIANGLE_FRONT_FACE);
    let front = s.m.cast(done, Cast::ZExt, front_i1, i32t);

    let mut mat = [zero_i; 12];
    for row in 0..3u32 {
        for col in 0..4u8 {
            mat[(row * 4 + u32::from(col)) as usize] =
                rq.matrix(&mut s, done, rq_op::COMMITTED_OBJECT_TO_WORLD_3X4, row, col);
        }
    }

    let o0 = byte_offset(&mut s, done, base, 0);
    store_i32(&mut s, done, uav, o0, status);
    let o1 = byte_offset(&mut s, done, base, 1);
    store_f32(&mut s, done, uav, o1, ray_t);
    let o2 = byte_offset(&mut s, done, base, 2);
    store_f32(&mut s, done, uav, o2, bary_u);
    let o3 = byte_offset(&mut s, done, base, 3);
    store_f32(&mut s, done, uav, o3, bary_v);
    let o4 = byte_offset(&mut s, done, base, 4);
    store_i32(&mut s, done, uav, o4, inst_id);
    let o5 = byte_offset(&mut s, done, base, 5);
    store_i32(&mut s, done, uav, o5, inst_idx);
    let o6 = byte_offset(&mut s, done, base, 6);
    store_i32(&mut s, done, uav, o6, geom_idx);
    let o7 = byte_offset(&mut s, done, base, 7);
    store_i32(&mut s, done, uav, o7, prim_idx);
    let o8 = byte_offset(&mut s, done, base, 8);
    store_i32(&mut s, done, uav, o8, contrib);
    let o9 = byte_offset(&mut s, done, base, 9);
    store_i32(&mut s, done, uav, o9, front);
    for (k, &m) in mat.iter().enumerate() {
        let ok = byte_offset(&mut s, done, base, 10 + k as u32);
        store_f32(&mut s, done, uav, ok, m);
    }

    s.m.terminate(done, Term::Ret);
    s.finish()
}

pub(super) struct TriangleGeom<'a> {
    pub(super) vertices: &'a [[f32; 3]],
    pub(super) flags: D3D12_RAYTRACING_GEOMETRY_FLAGS,
}

#[derive(Clone, Copy)]
pub(super) struct InstanceSpec {
    pub(super) transform: [f32; 12],
    pub(super) instance_id: u32,
    pub(super) instance_mask: u8,
    pub(super) contrib: u32,
    pub(super) flags: u8,
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(None),
            }),
        },
    }
}

fn transition_barrier(
    r: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn has_raytracing_tier_1_1(host: &Host) -> bool {
    let mut opts5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: CheckFeatureSupport writes into opts5 of the given byte size.
    unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            (&raw mut opts5).cast(),
            size_of_val(&opts5) as u32,
        )
    }
    .is_ok()
        && opts5.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0
}


/// What the scene's compaction measured: the bottom level's size as built,
/// the compacted size the build reported, and the size the compacted copy
/// reports of itself.
#[derive(Debug)]
pub(super) struct Compaction {
    pub(super) built: u64,
    pub(super) compacted: u64,
    pub(super) copy: u64,
}

/// Runs `list` on `queue` and waits for it.
///
/// # Safety
/// A closed list of `dev`; what it names lives until this returns.
unsafe fn run(dev: &ID3D12Device, queue: &ID3D12CommandQueue, list: &ID3D12GraphicsCommandList) -> Result<(), String> {
    // SAFETY: the caller's.
    unsafe {
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
        queue.Signal(&fence, 1).map_err(err)?;
        let began = std::time::Instant::now();
        while fence.GetCompletedValue() < 1 {
            if let Err(e) = dev.GetDeviceRemovedReason() {
                return Err(format!("device removed: {}", err(e)));
            }
            if began.elapsed().as_secs() > 30 {
                return Err("the card did not finish in 30 s".into());
            }
            std::thread::yield_now();
        }
        dev.GetDeviceRemovedReason().map_err(|e| format!("device removed: {}", err(e)))
    }
}

/// How [`run_scene`] gives the shader its top level and its output buffer.
pub(super) enum Bindings {
    /// The top level as root SRV `t251, space1`, the output as root UAV `u0, space1`.
    Bound,
    /// The top level at view heap slot 0, the output as root UAV `u0, space1`.
    Heap,
    /// A lowered guest program: these dwords as its user data (root constants), its raw UAV
    /// at view heap slot 0 (its descriptor table at byte 0 of the heap) and the top level as
    /// root SRV `t251, space1`, where the lift's lowering reads it in this tree. (Upstream
    /// puts a view of the structure at heap slot 1, where the guest's descriptor stands.)
    Guest(Vec<u32>),
}

/// Builds a bottom level of `geoms` (compacted, see the module's text) and
/// a top level of `instances` on `host`, dispatches `cs_dxil` once
/// (`(1, 1, 1)`) with the top level and the output bound as `bindings` says
/// and reads back `out_dwords` of the output.
pub(super) fn run_scene(
    host: &Host,
    cs_dxil: &[u8],
    bindings: Bindings,
    geoms: &[TriangleGeom<'_>],
    instances: &[InstanceSpec],
    out_dwords: u32,
) -> Result<(Vec<u32>, Compaction), String> {
    let use_heap = matches!(bindings, Bindings::Heap);
    let guest = matches!(bindings, Bindings::Guest(_));
    let dev = &host.device;
    let dev5: ID3D12Device5 = dev.cast().map_err(err)?;

    let mut params = Vec::new();
    if let Bindings::Guest(ref data) = bindings {
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: super::USER_DATA_SPACE,
                    Num32BitValues: data.len() as u32,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }
    if !use_heap {
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: u32::from(super::SLOT_TLAS_0),
                    RegisterSpace: ROOT_CBV_SPACE,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }
    if !guest {
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: ROOT_CBV_SPACE,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }
    let rs_flags = if use_heap || guest {
        D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
    } else {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    };
    let rs_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: rs_flags,
            },
        },
    };

    // SAFETY: D3D12 calls with live descriptors; every resource a list
    // names lives until `run` has waited for that list.
    unsafe {
        let mut blob = None;
        let mut error = None;
        D3D12SerializeVersionedRootSignature(&rs_desc, &mut blob, Some(&mut error)).map_err(err)?;
        let blob: ID3DBlob = blob.ok_or("no root signature blob")?;
        let rs_bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let root_sig: ID3D12RootSignature = dev.CreateRootSignature(0, rs_bytes).map_err(err)?;
        let pso = host.compute_pipeline_with(&root_sig, cs_dxil)?;

        let queue: ID3D12CommandQueue = dev
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
            .map_err(err)?;
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err)?;
        let list: ID3D12GraphicsCommandList =
            dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso).map_err(err)?;
        let list4: ID3D12GraphicsCommandList4 = list.cast().map_err(err)?;

        let buf_desc = |size: u64, flags: D3D12_RESOURCE_FLAGS| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let make = |heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES| {
            let mut r: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                desc,
                state,
                None,
                &mut r,
            )
            .map_err(err)?;
            r.ok_or_else(|| "no resource".to_string())
        };
        let upload_bytes = |bytes: &[u8]| -> Result<ID3D12Resource, String> {
            let size = (bytes.len() as u64).max(256).next_multiple_of(256);
            let b = make(D3D12_HEAP_TYPE_UPLOAD, &buf_desc(size, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_GENERIC_READ)?;
            let mut p = std::ptr::null_mut();
            b.Map(0, None, Some(&mut p)).map_err(err)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            b.Unmap(0, None);
            Ok(b)
        };
        let structure = |size: u64| {
            make(
                D3D12_HEAP_TYPE_DEFAULT,
                &buf_desc(size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            )
        };
        let unordered = |size: u64| {
            make(
                D3D12_HEAP_TYPE_DEFAULT,
                &buf_desc(size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )
        };
        let readback = |size: u64| {
            make(D3D12_HEAP_TYPE_READBACK, &buf_desc(size, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COPY_DEST)
        };
        let read_words = |from: &ID3D12Resource, words: usize| -> Result<Vec<u32>, String> {
            let mut p = std::ptr::null_mut();
            from.Map(0, None, Some(&mut p)).map_err(err)?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), words).to_vec();
            from.Unmap(0, None);
            Ok(out)
        };
        let as_align = u64::from(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT);
        let aligned = |size: u64| size.max(as_align).next_multiple_of(as_align);

        let mut keep: Vec<ID3D12Resource> = Vec::new();
        let mut geom_descs = Vec::with_capacity(geoms.len());
        for g in geoms {
            let bytes = std::slice::from_raw_parts(g.vertices.as_ptr().cast::<u8>(), size_of_val(g.vertices));
            let vb = upload_bytes(bytes)?;
            geom_descs.push(D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: g.flags,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: 0,
                        IndexFormat: DXGI_FORMAT_UNKNOWN,
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        IndexCount: 0,
                        VertexCount: g.vertices.len() as u32,
                        IndexBuffer: 0,
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                            StartAddress: vb.GetGPUVirtualAddress(),
                            StrideInBytes: 12,
                        },
                    },
                },
            });
            keep.push(vb);
        }

        // The bottom level, built to be compacted, with its compacted size
        // asked for at the build (as the sidecar asks).
        let blas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE
                | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION,
            NumDescs: geom_descs.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: geom_descs.as_ptr() },
        };
        let mut blas_info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        dev5.GetRaytracingAccelerationStructurePrebuildInfo(&blas_inputs, &mut blas_info);
        if blas_info.ResultDataMaxSizeInBytes == 0 {
            return Err("the bottom level's prebuild info is empty".into());
        }
        let blas_size = aligned(blas_info.ResultDataMaxSizeInBytes);
        let blas = structure(blas_size)?;
        let blas_scratch = unordered(aligned(blas_info.ScratchDataSizeInBytes))?;
        // Two answers of 8 bytes: the build's, and the compacted copy's own.
        let sizes = unordered(256)?;
        let sizes_back = readback(256)?;
        let blas_desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: blas.GetGPUVirtualAddress(),
            Inputs: blas_inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: blas_scratch.GetGPUVirtualAddress(),
        };
        let post = [D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: sizes.GetGPUVirtualAddress(),
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
        }];
        list4.BuildRaytracingAccelerationStructure(&blas_desc, Some(&post));
        list.ResourceBarrier(&[uav_barrier()]);
        list.ResourceBarrier(&[transition_barrier(&sizes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyBufferRegion(&sizes_back, 0, &sizes, 0, 8);
        list.ResourceBarrier(&[transition_barrier(&sizes, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.Close().map_err(err)?;
        run(dev, &queue, &list)?;
        let answer = read_words(&sizes_back, 2)?;
        let compacted = u64::from(answer[0]) | u64::from(answer[1]) << 32;
        if compacted == 0 || compacted > blas_size {
            return Err(format!("the build reported a compacted size of {compacted} bytes for a structure of {blas_size}"));
        }

        // The compacted copy, its own size asked of it, the top level over
        // the copy, and the dispatch.
        alloc.Reset().map_err(err)?;
        list.Reset(&alloc, &pso).map_err(err)?;
        let compact = structure(aligned(compacted))?;
        list4.CopyRaytracingAccelerationStructure(
            compact.GetGPUVirtualAddress(),
            blas.GetGPUVirtualAddress(),
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
        );
        list.ResourceBarrier(&[uav_barrier()]);
        let post = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: sizes.GetGPUVirtualAddress() + 8,
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
        };
        list4.EmitRaytracingAccelerationStructurePostbuildInfo(&post, &[compact.GetGPUVirtualAddress()]);
        list.ResourceBarrier(&[uav_barrier()]);

        let instances: Vec<_> = instances
            .iter()
            .map(|inst| D3D12_RAYTRACING_INSTANCE_DESC {
                Transform: inst.transform,
                _bitfield1: (inst.instance_id & 0x00FF_FFFF) | (u32::from(inst.instance_mask) << 24),
                _bitfield2: (inst.contrib & 0x00FF_FFFF) | (u32::from(inst.flags) << 24),
                AccelerationStructure: compact.GetGPUVirtualAddress(),
            })
            .collect();
        let inst_bytes =
            std::slice::from_raw_parts(instances.as_ptr().cast::<u8>(), std::mem::size_of_val(instances.as_slice()));
        let inst_buf = upload_bytes(inst_bytes)?;
        let tlas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: instances.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: inst_buf.GetGPUVirtualAddress() },
        };
        let mut tlas_info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        dev5.GetRaytracingAccelerationStructurePrebuildInfo(&tlas_inputs, &mut tlas_info);
        if tlas_info.ResultDataMaxSizeInBytes == 0 {
            return Err("the top level's prebuild info is empty".into());
        }
        let tlas = structure(aligned(tlas_info.ResultDataMaxSizeInBytes))?;
        let tlas_scratch = unordered(aligned(tlas_info.ScratchDataSizeInBytes))?;
        let tlas_desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: tlas.GetGPUVirtualAddress(),
            Inputs: tlas_inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: tlas_scratch.GetGPUVirtualAddress(),
        };
        list4.BuildRaytracingAccelerationStructure(&tlas_desc, None);
        list.ResourceBarrier(&[uav_barrier()]);

        let out_bytes = (u64::from(out_dwords) * 4).max(256);
        let out_buf = unordered(out_bytes)?;
        let out_back = readback(out_bytes)?;
        let srv_heap = if guest {
            // The guest's raw UAV, where its table's first descriptor is.
            let heap: ID3D12DescriptorHeap = dev
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .map_err(err)?;
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        NumElements: out_dwords,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            dev.CreateUnorderedAccessView(
                &out_buf,
                None::<&ID3D12Resource>,
                Some(&uav),
                heap.GetCPUDescriptorHandleForHeapStart(),
            );
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            Some(heap)
        } else if use_heap {
            let heap: ID3D12DescriptorHeap = dev
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .map_err(err)?;
            let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                        Location: tlas.GetGPUVirtualAddress(),
                    },
                },
            };
            dev.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc), heap.GetCPUDescriptorHandleForHeapStart());
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            Some(heap)
        } else {
            None
        };
        list.SetComputeRootSignature(&root_sig);
        if let Bindings::Guest(constants) = &bindings {
            list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, tlas.GetGPUVirtualAddress());
        } else if use_heap {
            list.SetComputeRootUnorderedAccessView(0, out_buf.GetGPUVirtualAddress());
        } else {
            list.SetComputeRootShaderResourceView(0, tlas.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(1, out_buf.GetGPUVirtualAddress());
        }
        list.Dispatch(1, 1, 1);

        list.ResourceBarrier(&[
            transition_barrier(&out_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition_barrier(&sizes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
        ]);
        list.CopyBufferRegion(&out_back, 0, &out_buf, 0, u64::from(out_dwords) * 4);
        list.CopyBufferRegion(&sizes_back, 8, &sizes, 8, 8);
        list.Close().map_err(err)?;
        run(dev, &queue, &list)?;

        let words = read_words(&out_back, out_dwords as usize)?;
        let answer = read_words(&sizes_back, 4)?;
        let copy = u64::from(answer[2]) | u64::from(answer[3]) << 32;
        drop(srv_heap);
        drop(keep);
        drop((blas, blas_scratch, compact, inst_buf, tlas, tlas_scratch, out_buf, sizes));
        Ok((words, Compaction { built: blas_size, compacted, copy }))
    }
}

/// The writer's output for a query: the feature bits of the bound and the
/// heap form, and the validator's word where one is found.
#[test]
fn dxil_of_a_ray_query_bound_and_from_the_heap() {
    let bound = emit_opaque_hit_miss_cs(false);
    let heap = emit_opaque_hit_miss_cs(true);
    assert_ne!(
        sfi0_flags(&bound) & D3D_SHADER_FEATURE_RAYTRACING_TIER_1_1,
        0,
        "bound RayQuery shader must set SFI0 RAYTRACING_TIER_1_1"
    );
    assert_eq!(
        sfi0_flags(&bound) & D3D_SHADER_FEATURE_RESOURCE_DESCRIPTOR_HEAP_INDEXING,
        0,
        "bound-only RayQuery shader must not set RESOURCE_HEAP"
    );
    assert_eq!(
        sfi0_flags(&heap) & (D3D_SHADER_FEATURE_RAYTRACING_TIER_1_1 | D3D_SHADER_FEATURE_RESOURCE_DESCRIPTOR_HEAP_INDEXING),
        D3D_SHADER_FEATURE_RAYTRACING_TIER_1_1 | D3D_SHADER_FEATURE_RESOURCE_DESCRIPTOR_HEAP_INDEXING,
        "heap RayQuery shader must set both RAYTRACING_TIER_1_1 and RESOURCE_HEAP"
    );
    validate_dxil("bound RayQuery CS", &bound);
    validate_dxil("heap RayQuery CS", &heap);
}

/// A shader that asks for no acceleration structure is what it was: no
/// feature bit, and its root SRVs raw buffers.
#[test]
fn a_shader_without_a_query_has_no_ray_tracing_bit() {
    let mut s = Shader::new(false);
    s.threads = Some([1, 1, 1]);
    let entry = s.entry;
    let _ = s.root_srv_handle(super::SLOT_MEMORY);
    s.m.terminate(entry, Term::Ret);
    let dxil = s.finish();
    assert_eq!(sfi0_flags(&dxil) & D3D_SHADER_FEATURE_RAYTRACING_TIER_1_1, 0);
}

/// On the card: a ray that hits and one that misses a compacted bottom
/// level under a one-instance top level, the top level bound as a root SRV.
/// Passed on the integrated Radeon (RADV) and on the RTX 5090, 2026-11-29.
#[test]
fn gpu_rayquery_opaque_hit_and_miss() {
    hit_and_miss("bound", false);
}

/// The same with the top level read from the view heap
/// (`ResourceDescriptorHeap[0]`), which is how a lifted title program
/// reaches it upstream (the title's descriptor of the structure). Passed
/// on the integrated Radeon (RADV, Mesa 26.3.1). On the RTX 5090 (driver
/// 620.73.04, vkd3d-proton 71cae09 with `VK_EXT_descriptor_heap`) the list
/// never finished and the kernel logged Xid 109, a context switch timeout
/// (2026-11-29, one run, right after the bound form had passed in the same
/// process). Not to be run on that card until someone looks into it;
/// `VKD3D_CONFIG=no_descriptor_heap` is the first thing to try there.
#[test]
#[ignore = "hung the RTX 5090 (Xid 109); passes on RADV. By hand, on a chosen card"]
fn gpu_rayquery_opaque_hit_and_miss_from_the_heap() {
    hit_and_miss("heap", true);
}

fn hit_and_miss(label: &str, use_heap: bool) {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; skipped");
        return;
    };
    if !has_raytracing_tier_1_1(&host) {
        eprintln!("hardware device lacks DXR Tier 1.1; skipped");
        return;
    }

    let tri = [[0.0f32, 0.0, 0.0], [4.0, 0.0, 0.0], [0.0, 4.0, 0.0]];
    let geoms = [TriangleGeom { vertices: &tri, flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE }];
    let transform = [1.0f32, 0.0, 0.0, 10.0, 0.0, 1.0, 0.0, 20.0, 0.0, 0.0, 1.0, 5.0];
    let inst = InstanceSpec { transform, instance_id: 0x12345, instance_mask: 0xFF, contrib: 7, flags: 0 };

    {
        let dxil = emit_opaque_hit_miss_cs(use_heap);
        let (out, compaction) =
            run_scene(
                &host,
                &dxil,
                if use_heap { Bindings::Heap } else { Bindings::Bound },
                &geoms,
                std::slice::from_ref(&inst),
                2 * OPAQUE_LANE_STRIDE_DWORDS,
            )
                .unwrap_or_else(|e| panic!("{label}: run_scene failed: {e}"));
        eprintln!("{label}: {compaction:?}");
        assert!(
            compaction.copy != 0 && compaction.copy <= compaction.compacted && compaction.compacted <= compaction.built,
            "{label}: the compacted copy reports {} bytes, the build promised {} of {} built",
            compaction.copy,
            compaction.compacted,
            compaction.built
        );

        // Lane 0: hitting ray (11, 22, 1) -> +Z hits z=5 at t=4, object point (1, 2, 0),
        // barycentrics (u=0.25, v=0.50).
        let hit = &out[..OPAQUE_LANE_STRIDE_DWORDS as usize];
        assert_eq!(hit[0], 1, "{label}: CommittedStatus");
        let ray_t = f32::from_bits(hit[1]);
        let bary_u = f32::from_bits(hit[2]);
        let bary_v = f32::from_bits(hit[3]);
        assert!((ray_t - 4.0).abs() < 1e-4, "{label}: CommittedRayT got {ray_t}, want 4.0");
        assert!(
            (bary_u - 0.25).abs() < 1e-4 && (bary_v - 0.50).abs() < 1e-4,
            "{label}: CommittedTriangleBarycentrics got ({bary_u}, {bary_v}), want (0.25, 0.50)"
        );
        assert_eq!(hit[4], 0x12345, "{label}: CommittedInstanceID");
        assert_eq!(hit[5], 0, "{label}: CommittedInstanceIndex");
        assert_eq!(hit[6], 0, "{label}: CommittedGeometryIndex");
        assert_eq!(hit[7], 0, "{label}: CommittedPrimitiveIndex");
        assert_eq!(hit[8], 7, "{label}: CommittedInstanceContributionToHitGroupIndex");
        // Triangle [(0,0,0),(4,0,0),(0,4,0)] viewed from -Z toward +Z is CCW (back-facing in LH DXR).
        assert_eq!(hit[9], 0, "{label}: CommittedTriangleFrontFace");
        for (k, &want) in transform.iter().enumerate() {
            let got = f32::from_bits(hit[10 + k]);
            assert!((got - want).abs() < 1e-5, "{label}: CommittedObjectToWorld3x4[{k}] got {got}, want {want}");
        }

        // Lane 1: missing ray (100, 100, 1) -> +Z.
        let miss = &out[OPAQUE_LANE_STRIDE_DWORDS as usize..];
        assert_eq!(miss[0], 0, "{label}: miss CommittedStatus");
        let miss_t = f32::from_bits(miss[1]);
        assert!((miss_t - 100.0).abs() < 1e-4, "{label}: miss CommittedRayT got {miss_t}, want 100.0");
    }
}
