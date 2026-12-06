//! A console wave64 compute program on a host of 32-lane waves: a wave reduction inside a
//! per-lane branch, with that branch taken wave-wide ([`crate::structure::structure_wide`])
//! so that the two host waves can exchange their halves inside it. Lowered, validated by
//! `dxil.dll` when present, and run on the host GPU when it takes waves of 32.

use std::collections::HashSet;

use super::host::{Dispatch, Host, Root, View};
use super::{HostShader, lower, validator};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{ShaderError, io, ir, resource, structure};

mod host_waves;

const S_ENDPGM: u32 = 0xBF81_0000;

/// 64 threads in one console wave. Each thread t holds the bit `1 << (t >> 1)`; the threads
/// below s0 (a root constant) OR theirs over the wave inside `if (t < s0) { ... }` and store
/// the result to dword 0 of the raw UAV.
/// `skip`: the branch past the body when no thread is below s0: `s_cbranch_execz`, or
/// `s_cbranch_scc0` on the SCC `s_and_saveexec` sets ("some lane is left").
fn program(skip: u32) -> NativeProgram {
    let mut words = vec![
        0x7E0A_0281, // v_mov_b32 v5, 1
        0x2C0C_0081, // v_lshrrev_b32 v6, 1, v0
        0x340E_0B06, // v_lshlrev_b32 v7, v6, v5
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        skip | 23,   // the branch to the restore of EXEC
    ];
    words.extend_from_slice(&super::wave::WAVE_OR_V7_TO_S7);
    words.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ]);
    native(&words)
}

/// A wave64 compute program of 64 threads (one console wave; the thread index in v0) with 4
/// root constants in s0..s3 and a raw UAV's descriptor in s[8:11], then `body`.
fn native(body: &[u32]) -> NativeProgram {
    native_of(body, true, 64)
}

/// The same for a console of 32-lane waves when `wave64` is not set, with `threads` threads.
fn native_of(body: &[u32], wave64: bool, threads: u32) -> NativeProgram {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
    ];
    words.extend_from_slice(body);
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 16,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
            threads: [threads, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// `program()` for a host of 32-lane waves, with the branches closing `wide` taken wave-wide.
fn lowered(native: &NativeProgram, p: &ir::Program, wide: &HashSet<usize>) -> Result<HostShader, ShaderError> {
    lowered_on(native, p, wide, 32)
}

/// [`lowered`] for a host whose waves have at most `host_wave` lanes.
fn lowered_on(
    native: &NativeProgram,
    p: &ir::Program,
    wide: &HashSet<usize>,
    host_wave: u32,
) -> Result<HostShader, ShaderError> {
    lowered_counted(native, p, wide, host_wave, false)
}

fn lowered_counted(
    native: &NativeProgram,
    p: &ir::Program,
    wide: &HashSet<usize>,
    host_wave: u32,
    counted: bool,
) -> Result<HostShader, ShaderError> {
    let st = structure::structure_wide(p, wide).expect("structure");
    let res = resource::track(p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(p, native).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(host_wave));
    let lowered = lower::lower_counted(&lower::Parts {
        native,
        p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    }, counted);
    lower::TEST_HOST_WAVE.set(was);
    let lowered = lowered?;
    Ok(HostShader {
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: res.root_indexed_views,
        top_levels: Vec::new(),
    })
}

#[test]
fn backward_permute_wraps_within_its_half_and_zeros_inactive_sources() {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_D3D12_OPTIONS1, D3D12_FEATURE_DATA_D3D12_OPTIONS1,
    };

    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let host = Host::new(false).ok();
    let mut waves = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    if let Some(host) = &host {
        // SAFETY: the feature, output type and size agree.
        unsafe {
            host.device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS1,
                    (&raw mut waves).cast(),
                    size_of_val(&waves) as u32,
                )
                .unwrap();
        }
    }
    for threads in [64, 128] {
        let code = [
            0x3402_0082, // v_lshlrev_b32 v1, 2, v0
            0x3A04_00A0, // v_xor_b32 v2, 32, v0
            0x3404_0482, // v_lshlrev_b32 v2, 2, v2
            0x7E06_0280, // v_mov_b32 v3, 0
            0x4A08_008D, // v_add_nc_u32 v4, 13, v0
            0x7D82_0000, // v_cmp_lt_u32 vcc, s0, v0
            0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
            0xDACC_0004,
            0x0300_0402, // ds_bpermute_b32 v3, v2, v4 offset:4
            0xBEFE_040C, // s_mov_b64 exec, s[12:13]
            0xE070_1000,
            0x8002_0301, // buffer_store_dword v3, v1, s[8:11], 0
        ];
        let native = native_of(&code, true, threads);
        let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
        for width in [32, 64] {
            let shader = lowered_on(&native, &p, &HashSet::new(), width).expect("permute translation");
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                v.validate(&mut shader.dxil.clone()).expect("permute DXIL");
            }
            let Some(host) = &host else { continue };
            if !waves.WaveOps.as_bool()
                || !(waves.WaveLaneCountMin..=waves.WaveLaneCountMax).contains(&width)
            {
                continue;
            }
            let (root, pso) = host.compute_pipeline(&shader).expect("permute pipeline");
            for threshold in [0, 10, 31, 32, 53, 63, 101] {
                let mut words = vec![0; shader.user_data_dwords() as usize];
                words[0] = threshold;
                let actual = host
                    .dispatch(&root, &pso, &Dispatch {
                        roots: vec![(0, Root::Constants(words))],
                        views: &[View::RawUav(threads)],
                        samplers: &[],
                        groups: [1, 1, 1],
                    })
                    .unwrap();
                let expected: Vec<_> = (0..threads)
                    .map(|lane| {
                        let source = (lane & !31) | ((lane + 1) & 31);
                        if lane > threshold && source > threshold {
                            source + 13
                        } else {
                            0
                        }
                    })
                    .collect();
                assert_eq!(
                    actual[0], expected,
                    "threshold {threshold}, {threads} threads, wave {width}"
                );
            }
            eprintln!("permute GPU readback passed for {threads} threads at width {width}");
        }
    }
}

#[test]
fn a_sum_of_halves_over_the_wave_is_the_consoles_tree_bit_for_bit() {
    // thread t holds the 16-bit float with bits 0x3C00 + 37 t (1.0 and up, with odd
    // mantissas, so that additions round); all of them store the wave's sum
    let mut words = vec![
        0x340C_0085, // v_lshlrev_b32 v6, 5, v0
        0x340E_0082, // v_lshlrev_b32 v7, 2, v0
        0x4A0E_0F06, // v_add_nc_u32 v7, v6, v7
        0x4A0E_0F00, // v_add_nc_u32 v7, v0, v7
        0x4A0E_0EFF,
        0x0000_3C00, // v_add_nc_u32 v7, 0x3c00, v7
    ];
    // (the wave OR's words with v_add_f16 for v_or_b32: opcode 50 for 28)
    words.extend(super::wave::WAVE_OR_V7_TO_S7.iter().map(|&w| if w >> 25 == 28 { w & 0x01FF_FFFF | 50 << 25 } else { w }));
    words.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
    ]);
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    assert_eq!(p.blocks.iter().flat_map(|b| &b.insts).filter(|i| i.name() == "v_add_f16").count(), 6);
    let shader = lowered(&native, &p, &HashSet::new()).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // the console's sum: lanes 2k and 2k+1, then pairs, ... each addition rounded to 16 bits
    // (to nearest, ties to even); values here are normal numbers
    let wide = |h: u16| f32::from_bits((u32::from(h >> 10) + 112) << 23 | u32::from(h & 0x3FF) << 13);
    let narrow = |f: f32| {
        let b = f.to_bits();
        let h = ((b >> 23) - 112) << 10 | (b >> 13 & 0x3FF);
        let rest = b & 0x1FFF;
        (h + u32::from(rest > 0x1000 || rest == 0x1000 && h & 1 == 1)) as u16
    };
    let add = |a: u16, b: u16| narrow(wide(a) + wide(b));
    let terms: Vec<u16> = (0..64u16).map(|t| 0x3C00 + 37 * t).collect();
    let mut tree = terms.clone();
    while tree.len() > 1 {
        tree = tree.chunks(2).map(|c| add(c[0], c[1])).collect();
    }
    let in_a_row = terms.iter().copied().reduce(add).unwrap();
    assert_ne!(tree[0], in_a_row, "these terms tell the tree from another order");
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    let (root, pso) = match host.compute_pipeline(&shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program (waves of 32?): {e}; not run");
            return;
        }
    };
    let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
    let out = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots: vec![(0, Root::Constants(ud))],
                views: &[View::RawUav(1)],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
    // (the high half is lane 0's term's: zero)
    assert_eq!(out[0][0], u32::from(tree[0]), "tree {:#x}, in a row {in_a_row:#x}", tree[0]);
    eprintln!("ran on the hardware device: the sum {:#x} of the console's tree", tree[0]);
}

/// "Some lane is left" of a mask operation as a number: an upscaler's programs wait for
/// other groups in a loop that ends when every lane saw its flag, or after enough rounds:
/// both tests become -1 or 0 and SCC of `timeout | ~waiting` ends it.
#[test]
fn some_lane_of_a_mask_is_a_number_the_whole_wave_agrees_on() {
    let native = native(&[
        0xD765_0001,
        0x0001_00C1, // v_mbcnt_lo_u32_b32 v1, -1, 0
        0xD766_0001,
        0x0002_02C1, // v_mbcnt_hi_u32_b32 v1, -1, v1
        0x7D84_0200, // v_cmp_eq_u32 vcc, s0, v1
        0x8792_7E6A, // s_and_b64 s[18:19], vcc, exec
        0x8592_80C1, // s_cselect_b64 s[18:19], -1, 0
        0xBF09_8501, // s_cmp_ge_u32 s1, 5
        0x8594_80C1, // s_cselect_b64 s[20:21], -1, 0
        0x8B92_1214, // s_orn2_b64 s[18:19], s[20:21], s[18:19]
        0x8506_8081, // s_cselect_b32 s6, 1, 0
        0x7E04_0206, // v_mov_b32 v2, s6
        0xE070_0000,
        0x8002_0200, // buffer_store_dword v2, off, s[8:11], 0
    ]);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = on_64_lanes(&native, &p);
    // (lane s0 waits, if there is one; s1 rounds)
    for (wait, rounds, done) in [(0, 0, 0), (37, 4, 0), (63, 4, 0), (64, 0, 1), (37, 5, 1), (64, 9, 1)] {
        let Some(out) = dispatched(&shader, &[wait, rounds]) else {
            return;
        };
        assert_eq!(out, done, "lane {wait} after {rounds} rounds");
    }
}

/// `native` for a host of 64-lane waves.
fn on_64_lanes(native: &NativeProgram, p: &ir::Program) -> HostShader {
    let st = structure::structure(p).expect("structure");
    let res = resource::track(p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(p, native).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(64));
    let lowered = lower::lower(&lower::Parts {
        native,
        p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(was);
    let lowered = lowered.expect("lower");
    assert_eq!(lowered.wave_size, Some(64));
    let shader = HostShader {
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: res.root_indexed_views,
        top_levels: Vec::new(),
    };
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    shader
}

/// Dword 0 of the UAV after `shader` ran with root constants `constants`; none without a
/// device that takes it.
fn dispatched(shader: &HostShader, constants: &[u32]) -> Option<u32> {
    dispatched_words(shader, constants, 1).map(|words| words[0])
}

/// The first `dwords` dwords of the UAV after `shader` ran with root constants `constants`;
/// none without a device that takes it.
fn dispatched_words(shader: &HostShader, constants: &[u32], dwords: u32) -> Option<Vec<u32>> {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return None;
    };
    let (root, pso) = match host.compute_pipeline(shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program (waves of 64?): {e}; not run");
            return None;
        }
    };
    let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
    for u in &shader.user_data {
        if u.root == RootType::Constants {
            ud[u.index as usize] = constants.get(u.dword as usize).copied().unwrap_or(0);
        }
    }
    let out = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots: vec![(0, Root::Constants(ud))],
                views: &[View::RawUav(dwords)],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
    Some(out[0][..dwords as usize].to_vec())
}

/// The same sum inside `if (t >= s0) { ... }` on a host of 64-lane waves: the lanes below s0
/// are elsewhere, and count as +0 in the console's tree.
#[test]
fn a_sum_of_halves_where_not_every_lane_runs_on_a_wave_of_64() {
    let mut words = vec![
        0x340C_0085, // v_lshlrev_b32 v6, 5, v0
        0x340E_0082, // v_lshlrev_b32 v7, 2, v0
        0x4A0E_0F06, // v_add_nc_u32 v7, v6, v7
        0x4A0E_0F00, // v_add_nc_u32 v7, v0, v7
        0x4A0E_0EFF,
        0x0000_3C00, // v_add_nc_u32 v7, 0x3c00, v7
        0x7D86_0000, // v_cmp_le_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0000 | 23, // s_cbranch_execz to the restore of EXEC
    ];
    words.extend(super::wave::WAVE_OR_V7_TO_S7.iter().map(|&w| if w >> 25 == 28 { w & 0x01FF_FFFF | 50 << 25 } else { w }));
    words.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ]);
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = on_64_lanes(&native, &p);
    let wide = |h: u16| match h {
        0 => 0.0,
        h => f32::from_bits((u32::from(h >> 10) + 112) << 23 | u32::from(h & 0x3FF) << 13),
    };
    let narrow = |f: f32| {
        if f == 0.0 {
            return 0;
        }
        let b = f.to_bits();
        let h = ((b >> 23) - 112) << 10 | (b >> 13 & 0x3FF);
        let rest = b & 0x1FFF;
        (h + u32::from(rest > 0x1000 || rest == 0x1000 && h & 1 == 1)) as u16
    };
    for from in [0u32, 1, 5, 31, 32, 37, 63] {
        let mut tree: Vec<u16> = (0..64u16).map(|t| if u32::from(t) < from { 0 } else { 0x3C00 + 37 * t }).collect();
        while tree.len() > 1 {
            tree = tree.chunks(2).map(|c| narrow(wide(c[0]) + wide(c[1]))).collect();
        }
        let Some(out) = dispatched(&shader, &[from]) else {
            return;
        };
        assert_eq!(out, u32::from(tree[0]), "lanes from {from}");
    }
}

/// The console's 16-bit wave sum where the lanes at or past s0 have left the program (a
/// thread past the end of the data): on the console they add +0, and after each step of the
/// tree they hold their run's partial sum all the same. On a host of 64-lane waves (AMD) the
/// lanes that are here read each partner run's sum from a lane of it that is here.
#[test]
fn a_sum_of_halves_where_lanes_have_left_is_the_consoles_tree_bit_for_bit() {
    let mut words = vec![
        0x7DA8_0000, // v_cmpx_gt_u32 exec, s0, v0: the lanes below s0 stay
        0, // s_cbranch_execz to the end (filled in below)
        0x340C_0085, // v_lshlrev_b32 v6, 5, v0
        0x340E_0082, // v_lshlrev_b32 v7, 2, v0
        0x4A0E_0F06, // v_add_nc_u32 v7, v6, v7
        0x4A0E_0F00, // v_add_nc_u32 v7, v0, v7
        0x4A0E_0EFF,
        0x0000_3C00, // v_add_nc_u32 v7, 0x3c00, v7
    ];
    words.extend(super::wave::WAVE_OR_V7_TO_S7.iter().map(|&w| if w >> 25 == 28 { w & 0x01FF_FFFF | 50 << 25 } else { w }));
    words.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
    ]);
    // past every word after it, to the program's end
    words[1] = 0xBF88_0000 | (words.len() as u32 - 2);
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = lowered_on(&native, &p, &HashSet::new(), 64).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let wide = |h: u16| {
        if h == 0 {
            0.0
        } else {
            f32::from_bits((u32::from(h >> 10) + 112) << 23 | u32::from(h & 0x3FF) << 13)
        }
    };
    let narrow = |f: f32| {
        if f == 0.0 {
            return 0;
        }
        let b = f.to_bits();
        let h = ((b >> 23) - 112) << 10 | (b >> 13 & 0x3FF);
        let rest = b & 0x1FFF;
        (h + u32::from(rest > 0x1000 || rest == 0x1000 && h & 1 == 1)) as u16
    };
    let add = |a: u16, b: u16| narrow(wide(a) + wide(b));
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut ran = false;
    for stay in [64u32, 63, 40, 33, 32, 17, 5, 1] {
        let terms: Vec<u16> = (0..64u32)
            .map(|t| if t < stay { (0x3C00 + 37 * t) as u16 } else { 0 })
            .collect();
        let mut tree = terms.clone();
        while tree.len() > 1 {
            tree = tree.chunks(2).map(|c| add(c[0], c[1])).collect();
        }
        let Some(got) = on_the_card(&shader, [stay, 0]) else {
            return;
        };
        ran = true;
        // (the high half is lane 0's term's: zero)
        assert_eq!(got, u32::from(tree[0]), "{stay} lanes stay: got {got:#x}, the console's tree {:#x}", tree[0]);
    }
    if ran {
        eprintln!("ran on the hardware device: the console's tree with lanes gone, in every case");
    }
}

/// One `v_add_f16` whose exact result lies between two halves: 1 + 3/1024 (0x3C03) plus 2
/// (0x4000) is 3 + 1.5 steps of that range, which the console rounds up to 0x4202. The
/// host's `f32tof16` may give 0x4201 (toward zero); with `VICTORY_F16_NEAREST=1` the
/// translation gives the console's whatever the host does.
#[test]
fn a_16_bit_sum_rounds_to_nearest_when_asked_to() {
    let words = [
        0x7E0E_02FF,
        0x0000_3C03, // v_mov_b32 v7, 0x3c03
        0x7E0C_02FF,
        0x0000_4000, // v_mov_b32 v6, 0x4000
        0x6400_0D07, // v_add_f16 v0, v7, v6
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
    ];
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    assert!(p.blocks.iter().flat_map(|b| &b.insts).any(|i| i.name() == "v_add_f16"));
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for nearest in [false, true] {
        let was = lower::TEST_F16_NEAREST.replace(Some(nearest));
        let shader = lowered(&native, &p, &HashSet::new());
        lower::TEST_F16_NEAREST.set(was);
        let shader = shader.expect("lower");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let Ok(host) = Host::new(false) else {
            eprintln!("no SM 6.6 hardware device; not run");
            return;
        };
        let Ok((root, pso)) = host.compute_pipeline(&shader) else {
            eprintln!("the hardware device does not take this program; not run");
            return;
        };
        let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        let out = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views: &[View::RawUav(1)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
        let got = out[0][0] & 0xFFFF;
        eprintln!("v_add_f16 0x3c03 + 0x4000 on the hardware device, nearest {nearest}: {got:#x}");
        if nearest {
            assert_eq!(got, 0x4202);
        } else {
            assert!(got == 0x4201 || got == 0x4202, "{got:#x}");
        }
    }
}

#[test]
fn a_wave_or_inside_a_lane_branch_needs_the_branch_wave_wide() {
    for (skip, name) in [(0xBF88_0000, "s_cbranch_execz"), (0xBF84_0000, "s_cbranch_scc0")] {
        a_wave_or_inside(skip, name);
    }
}

fn a_wave_or_inside(skip: u32, name: &str) {
    let native = program(skip);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let branch = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == name))
        .expect("the branch");
    // per lane, the two host waves cannot meet inside the branch
    lower::take_needs();
    let per_lane = lowered(&native, &p, &HashSet::new());
    assert!(
        matches!(&per_lane, Err(ShaderError::Unsupported { what, .. }) if *what == "a wave reduction where not every lane runs"),
        "{:?}",
        per_lane.err()
    );
    // ... and the lowering names the block, around which that branch is the one to widen
    let needs = lower::take_needs();
    let st = structure::structure(&p).expect("structure");
    assert_eq!(lower::branches_around(&st, &needs), Some(vec![branch]));
    // (taken, past the body, when every lane's bit is clear)
    assert_eq!(st.wave_any[branch], Some(false));
    // wave-wide, every lane runs the reduction (EXEC stays a guard on what it does there)
    let wide = HashSet::from([branch]);
    let st = structure::structure_wide(&p, &wide).expect("structure");
    let inside = match p.blocks[branch].exit {
        ir::Exit::Branch { not_taken, .. } => not_taken,
        _ => unreachable!(),
    };
    assert!(st.guards[inside].iter().any(Option::is_some));
    let shader = lowered(&native, &p, &wide).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // On a GPU that takes waves of 32 (two host waves for the console's one): the OR is of
    // both halves, whichever half's lanes take the branch.
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    let (root, pso) = match host.compute_pipeline(&shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program (waves of 32?): {e}; not run");
            return;
        }
    };
    // (threads below s0 take the branch; thread t gives bit t >> 1)
    for (below, expected) in [(64u32, u32::MAX), (40, 0x000F_FFFF), (33, 0x0001_FFFF), (10, 0x1F), (1, 1)] {
        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for u in &shader.user_data {
            if let (RootType::Constants, 0, 0) = (u.root, u.slot, u.dword) {
                ud[u.index as usize] = below;
            }
        }
        let out = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views: &[View::RawUav(1)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
        assert_eq!(out[0][0], expected, "{name}: {below} threads in the branch");
    }
    eprintln!("ran on the hardware device ({name}): the OR of both halves in every case");
}

/// Runs `shader` on the hardware device with the root constants `s0`, `s1` and gives dword 0
/// of the UAV; None (and a line) without a device that takes it.
fn on_the_card(shader: &HostShader, constants: [u32; 2]) -> Option<u32> {
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return None;
    };
    let Ok((root, pso)) = host.compute_pipeline(shader) else {
        eprintln!("the hardware device does not take this program; not run");
        return None;
    };
    let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
    for u in &shader.user_data {
        if let (RootType::Constants, 0, d @ 0..=1) = (u.root, u.slot, u.dword) {
            ud[u.index as usize] = constants[d as usize];
        }
    }
    let out = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots: vec![(0, Root::Constants(ud))],
                views: &[View::RawUav(1)],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
    Some(out[0][0])
}

/// A 64-bit mask the program does not track, read as a number by a select, in a console wave of
/// 64 that runs as two host waves of 32 (the DPP move makes it take the console's lanes, so the
/// halves form): `v_cndmask_b32` reads s[2:3] (root constants), so each lane takes its own bit of
/// it, lanes 32-63 the high dword's. Their host lane numbers are 0-31 in the second host wave, so
/// they must be numbered by their console lane, not by the host lane.
#[test]
fn lanes_past_32_take_the_high_dword_of_a_mask_held_as_a_number() {
    let words = [
        0x7E0E_02FA,
        0xFFFF_B100, // v_mov_b32_dpp v7, v0 quad_perm:[1,0,3,2] row_mask:0xf bank_mask:0xf
        0xD501_0005,
        0x0009_0280, // v_cndmask_b32 v5, 0, 1, s[2:3]
        0x340C_0082, // v_lshlrev_b32 v6, 2, v0
        0xE070_1000,
        0x8002_0506, // buffer_store_dword v5, v6, s[8:11], 0 offen
    ];
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = lowered_on(&native, &p, &HashSet::new(), 32).expect("lower");
    for (lo, hi) in [(0x5555_0F0F, 0xA0F0_1234), (u32::MAX, 0), (0, u32::MAX)] {
        let Some(out) = dispatched_words(&shader, &[0, 0, lo, hi], 64) else {
            return;
        };
        for lane in 0..64u32 {
            let bit = if lane < 32 {
                (lo >> lane) & 1
            } else {
                (hi >> (lane - 32)) & 1
            };
            assert_eq!(
                out[lane as usize], bit,
                "lane {lane} of the mask {hi:08x}{lo:08x}"
            );
        }
    }
}

/// A 32-lane console wave. A register holds a lane mask on one path (the lanes below s0)
/// and a number on the other, and is read as a number after the join, as the trace programs
/// keep their lanes' masks and their node numbers on one stack
/// (`deferred_tiled:CS_LaserLightShadowRaytracing`, s46 at 0x104, 0x75c and 0x188). The
/// mask arrives as the ballot of its lanes.
#[test]
fn a_lane_mask_joined_with_a_number_is_read_as_the_number_it_is() {
    let words = [
        0x7D88_0000, // v_cmp_gt_u32 vcc_lo, s0, v0
        0xBE94_036A, // s_mov_b32 s20, vcc_lo
        0xBF06_8001, // s_cmp_eq_u32 s1, 0
        0xBF85_0001, // s_cbranch_scc1 over the next
        0xBE94_0385, // s_mov_b32 s20, 5
        0x7E00_0214, // v_mov_b32 v0, s20
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
    ];
    let native = native_of(&words, false, 32);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = lowered(&native, &p, &HashSet::new()).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (below, other, expected) in [(32u32, 0u32, u32::MAX), (10, 0, 0x3FF), (0, 0, 0), (10, 1, 5)] {
        let Some(got) = on_the_card(&shader, [below, other]) else { return };
        assert_eq!(got, expected, "{below} lanes in the mask, s1 = {other}");
    }
    eprintln!("ran on the hardware device: the mask's bits, or the number");
}

/// A 32-lane console wave. `if (t < s0) { ... SCC = (s1 == 7) }` and a branch on SCC after
/// the join: the skip brings the SCC of `s_and_saveexec` ("some lane is left") along
/// (`rtdirectionalshadows:CS_RTShadowTrace32HQ_TiledFarOnly`, 0x360-0x39c). On the console
/// the skip is taken by the wave, so with some lane inside every lane sees the inner test.
/// A lane that skipped on its own would see "some lane is left" instead: refused per lane,
/// right with the branch taken wave-wide. Lane 31 stores what it saw.
#[test]
fn scc_of_a_mask_operation_joined_with_a_scalar_test_needs_the_skip_wave_wide() {
    let words = [
        0x7D88_0000, // v_cmp_gt_u32 vcc_lo, s0, v0
        0xBE8D_3C6A, // s_and_saveexec_b32 s13, vcc_lo
        0xBF88_0001, // s_cbranch_execz over the next
        0xBF06_8701, // s_cmp_eq_u32 s1, 7
        0xBEFE_030D, // s_mov_b32 exec_lo, s13
        0xBF85_0002, // s_cbranch_scc1 to "seven"
        0x7E0A_0281, // v_mov_b32 v5, 1
        0xBF82_0001, // s_branch over the next
        0x7E0A_0282, // seven: v_mov_b32 v5, 2
        0x7DA4_009F, // v_cmpx_eq_u32 exec_lo, 31, v0
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16 | 5 << 8, // buffer_store_dword v5, off, s[8:11], 0
    ];
    let native = native_of(&words, false, 32);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let branch = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == "s_cbranch_execz"))
        .expect("the skip");
    lower::take_needs();
    let per_lane = lowered(&native, &p, &HashSet::new());
    assert!(
        matches!(&per_lane, Err(ShaderError::Unsupported { what, .. }) if *what == "a lane mask read as data"),
        "{:?}",
        per_lane.err()
    );
    let st = structure::structure(&p).expect("structure");
    assert_eq!(lower::branches_around(&st, &lower::take_needs()), Some(vec![branch]));
    let shader = lowered(&native, &p, &HashSet::from([branch])).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // (lanes below s0 inside, s1) -> what lane 31 stores: 2 if SCC was set at the branch
    for (below, s1, expected) in [(0u32, 7u32, 1u32), (10, 7, 2), (10, 3, 1), (32, 3, 1), (32, 7, 2)] {
        let Some(got) = on_the_card(&shader, [below, s1]) else { return };
        assert_eq!(got, expected, "{below} lanes inside, s1 = {s1}");
    }
    eprintln!("ran on the hardware device: the inner test's SCC for every lane once some lane is inside");
}

/// A dispatch counted in threads: of the last group only the lanes below the
/// count store (after DexNom/VIctory bc3cd4b0).
#[test]
fn the_lanes_past_a_count_of_threads_do_not_run() {
    // Each lane that runs adds 1 to counter[local x].
    let native = native(&[
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0x7e04_0281, // v_mov_b32 v2, 1
        0xe0c8_1000, 0x8002_0201, // buffer_atomic_add v2, v1, s[8:11], 0 offen
    ]);
    let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let shader = lowered_counted(&native, &p, &HashSet::new(), 64, true).unwrap();
    let limit = shader
        .user_data
        .iter()
        .find(|u| u.root == RootType::Other(super::USER_DISPATCH_THREADS_X))
        .unwrap();
    assert_eq!((limit.slot, limit.dword), (0, 64));
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(true) else { return };
    let Ok((root, pso)) = host.compute_pipeline(&shader) else { return };
    for count in [0u32, 1, 7, 63, 64, 65, 74, 77, 127, 128] {
        let mut constants = vec![0; shader.user_data_dwords() as usize];
        constants[limit.index as usize] = count;
        let result = host
            .dispatch(&root, &pso, &Dispatch {
                roots: vec![(0, Root::Constants(constants))],
                views: &[View::RawUav(68)],
                samplers: &[],
                groups: [2, 1, 1],
            })
            .unwrap();
        let active = if count == 0 { 128 } else { count };
        for (i, &word) in result[0].iter().enumerate().take(64) {
            let i = i as u32;
            assert_eq!(word, u32::from(i < active) + u32::from(i + 64 < active), "count {count}, word {i}");
        }
    }
}

/// The wave size a lowering of `native` at a host of 32-lane waves asks for, and the shader.
fn lowered_with_wave(
    native: &NativeProgram,
    p: &ir::Program,
    wide: &HashSet<usize>,
) -> (Option<u32>, HostShader) {
    let st = structure::structure_wide(p, wide).expect("structure");
    let res = resource::track(p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(p, native).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let lowered = lower::lower(&lower::Parts {
        native,
        p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(was);
    let lowered = lowered.expect("lower");
    let shader = HostShader {
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: res.root_indexed_views,
        top_levels: Vec::new(),
    };
    (lowered.wave_size, shader)
}

/// Two console waves in a group of 128 threads, each run as two host waves of 32. Lane t goes
/// round a per-lane loop (t >> 4) + 1 times: it writes its sum to LDS and adds that of lane
/// t ^ 63 (in the other host wave of its console wave) with no barrier between, as one console
/// wave may; after the loop every lane adds lane 63's sum (`v_readlane_b32`). The loop's back
/// edge is taken as the console takes it, by each console wave as a whole, and the two console
/// waves go round 4 and 8 times: their host waves meet per console wave
/// ([`lower::with_pair_meetings`]). A group barrier in the loop would wait for the threads of
/// the console wave that left it (`CS_DefragHeap_ComputeRelocations`, groups of 128, whose
/// console waves walk a heap each its own way).
#[test]
fn console_waves_of_one_group_meet_on_their_own_in_loops_of_their_own() {
    let words = [
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0: this lane's LDS dword
        0x3A06_00BF, // v_xor_b32 v3, 63, v0
        0x3406_0682, // v_lshlrev_b32 v3, 2, v3: the partner lane's (other half, same wave)
        0x4A04_0000, // v_add_nc_u32 v2, s0, v0: the sum starts at s0 + t
        0x2C0E_0084, // v_lshrrev_b32 v7, 4, v0
        0x4A0E_0E81, // v_add_nc_u32 v7, 1, v7: rounds (t >> 4) + 1
        0x7E0A_0280, // v_mov_b32 v5, 0
        0xBE8E_047E, // s_mov_b64 s[14:15], exec
        0xD834_0000,
        0x0000_0201, // loop: ds_write_b32 v1, v2
        0xD8D8_0000,
        0x0400_0003, // ds_read_b32 v4, v3
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x4A04_0902, // v_add_nc_u32 v2, v2, v4
        0x4A0A_0A81, // v_add_nc_u32 v5, 1, v5
        0x7DA8_0B07, // v_cmpx_gt_u32 exec, v7, v5: the lanes with rounds left
        0xBF89_FFF7, // s_cbranch_execnz loop
        0xBEFE_040E, // s_mov_b64 exec, s[14:15]
        0xD760_0007,
        0x0001_7F02, // v_readlane_b32 s7, v2, 63
        0x4A04_0407, // v_add_nc_u32 v2, s7, v2
        0xE070_1000,
        0x8002_0201, // buffer_store_dword v2, v1, s[8:11], 0 offen
    ];
    let mut native = native_of(&words, true, 128);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15; // 512 bytes of LDS
    }
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let back = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == "s_cbranch_execnz"))
        .expect("the back edge");
    // per lane, the loop's LDS write and read stand where not every lane runs: still 64 lanes,
    // and the lowering names the loop
    lower::take_needs();
    let (wave, _) = lower::with_pair_meetings(|| lowered_with_wave(&native, &p, &HashSet::new()));
    assert_eq!(wave, Some(64));
    let needs = lower::take_needs();
    let st = structure::structure(&p).expect("structure");
    assert_eq!(lower::with_pair_meetings(|| lower::branches_around(&st, &needs)), Some(vec![back]));
    // the back edge taken per console wave: waves of 32, meeting per console wave
    let wide = HashSet::from([back]);
    let (wave, shader) = lower::with_pair_meetings(|| lowered_with_wave(&native, &p, &wide));
    assert_eq!(wave, Some(32));
    assert!(lower::take_needs().is_empty());
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // the console: each wave's lanes in step, writes before reads
    let console = |s0: u32| {
        let mut out = [0u32; 128];
        let mut lds = [0u32; 128];
        for w in 0..2u32 {
            let lanes = 64 * w..64 * w + 64;
            let mut sum: Vec<u32> = lanes.clone().map(|t| s0.wrapping_add(t)).collect();
            for round in 0..8 {
                let on: Vec<u32> = lanes.clone().filter(|t| round < (t >> 4) + 1).collect();
                if on.is_empty() {
                    break;
                }
                for &t in &on {
                    lds[t as usize] = sum[(t - 64 * w) as usize];
                }
                for &t in &on {
                    let k = (t - 64 * w) as usize;
                    sum[k] = sum[k].wrapping_add(lds[(t ^ 63) as usize]);
                }
            }
            let last = sum[63];
            for t in lanes {
                out[t as usize] = sum[(t - 64 * w) as usize].wrapping_add(last);
            }
        }
        out
    };
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    let (root, pso) = match host.compute_pipeline(&shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program: {e}; not run");
            return;
        }
    };
    for s0 in [0u32, 1000, 0xFFFF_FF00] {
        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for u in &shader.user_data {
            if let (RootType::Constants, 0, 0) = (u.root, u.slot, u.dword) {
                ud[u.index as usize] = s0;
            }
        }
        let out = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views: &[View::RawUav(128)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
        let want = console(s0);
        assert_eq!(&out[0][..128], &want[..], "s0 = {s0:#x}");
    }
    eprintln!("ran on the hardware device: both console waves' loops, as the console runs them");
}

/// Which LDS accesses need the host waves of their console wave to meet
/// ([`lower::LdsOrder`]): before a barrier a lane writes its dword and reads it back (the
/// order counts); after it the lanes read and add with atomics only (it does not: a read
/// there may see another lane's atomic, so it is not taken as alike in every lane).
#[test]
fn lds_accesses_after_the_last_plain_write_need_no_meeting() {
    let words = [
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0xD834_0000,
        0x0000_0001, // ds_write_b32 v1, v0
        0xD8D8_0000,
        0x0400_0001, // ds_read_b32 v4, v1
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xBF8A_0000, // s_barrier
        0xD8D8_0000,
        0x0500_0001, // ds_read_b32 v5, v1
        0xD800_0000,
        0x0000_0001, // ds_add_u32 v1, v0
    ];
    let mut native = native_of(&words, true, 128);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15;
    }
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let order = lower::lds_order(&p, &st);
    let name = |&(b, i): &(usize, usize)| (p.blocks[b].insts[i].name(), p.blocks[b].insts[i].machine.offset);
    let mut unordered: Vec<_> = order.unordered.iter().map(name).collect();
    unordered.sort_unstable_by_key(|x| x.1);
    let unstable: Vec<_> = order.unstable.iter().map(name).collect();
    assert_eq!(unordered.iter().map(|x| x.0).collect::<Vec<_>>(), ["ds_read_b32", "ds_add_u32"]);
    assert_eq!(unstable.iter().map(|x| x.0).collect::<Vec<_>>(), ["ds_read_b32"]);
    assert!(unordered[0].1 > 0x10, "the read after the barrier");
}

/// 64 threads, one console wave, 512 bytes of LDS; the threads from s0 up are live. Thread 0,
/// if it is live, sets the LDS up (dword 0 = 0, dword 1 = all ones) as the water's tiled light
/// does; every live thread then takes the minimum of dword 1 and its own index (an LDS
/// atomic), reads it back and stores it to dword 0 of the UAV.
fn nearest_live_thread() -> NativeProgram {
    let mut native = native(&[
        0x7D86_0000, // v_cmp_le_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0x7E0A_0280, // v_mov_b32 v5, 0
        0x7E0C_02C1, // v_mov_b32 v6, -1
        0xBE8E_047E, // s_mov_b64 s[14:15], exec
        0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
        0xD838_0100,
        0x0006_0505, // ds_write2_b32 v5, v5, v6 offset1:1
        0xBEFE_040E, // s_mov_b64 exec, s[14:15]
        0xD81C_0004,
        0x0000_0005, // ds_min_u32 v5, v0 offset:4
        0xD8D8_0004,
        0x0700_0005, // ds_read_b32 v7, v5 offset:4
        0x7E00_0307, // v_mov_b32 v0, v7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ]);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15; // 512 bytes of LDS
    }
    native
}

/// A group whose thread 0 is not live does not run the program's own set-up of its LDS. Run
/// as two host waves, every thread stores that set-up at the group's start
/// (`lower::lds_start`), so the group does not work with what the host's memory held.
#[test]
fn a_groups_lds_starts_as_the_programs_first_store_leaves_it() {
    let native = nearest_live_thread();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    assert_eq!(lower::lds_start(&p), [(0, 0), (1, u32::MAX)]);
    let shader_of = |on: bool| {
        let was = lower::TEST_LDS_START.replace(Some(on));
        let (wave, shader) = lowered_with_wave(&native, &p, &HashSet::new());
        lower::TEST_LDS_START.set(was);
        assert_eq!(wave, Some(32));
        shader
    };
    let (with, without) = (shader_of(true), shader_of(false));
    assert_ne!(with.dxil, without.dxil, "two stores more in the entry block");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        for shader in [&with, &without] {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
    }
    // on a card of 32-lane waves: the nearest live thread, whether thread 0 is live or not
    for s0 in [0, 1, 37, 63] {
        let Some(out) = dispatched(&with, &[s0]) else {
            return;
        };
        assert_eq!(out, s0, "the threads below {s0} are not live");
    }
    eprintln!("ran on the hardware device: a group's LDS starts as its own set-up leaves it");
}

/// Only a plain store of constants that stands before every other LDS access is a set-up.
#[test]
fn an_lds_start_is_a_first_store_of_constants_only() {
    let start = |words: &[u32]| {
        let mut native = native(words);
        if let StageIo::Cs(cs) = &mut native.io {
            cs.rsrc2 |= 1 << 15;
        }
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        lower::lds_start(&p)
    };
    // an atomic first: the program counts on what is there
    assert!(start(&[
        0x7E0A_0280, // v_mov_b32 v5, 0
        0x7E0C_02C1, // v_mov_b32 v6, -1
        0xD81C_0004,
        0x0000_0005, // ds_min_u32 v5, v0 offset:4
        0xD838_0100,
        0x0006_0505, // ds_write2_b32 v5, v5, v6 offset1:1
    ])
    .is_empty());
    // a thread's own value: not a constant
    assert!(start(&[
        0x7E0A_0280, // v_mov_b32 v5, 0
        0xD834_0000,
        0x0000_0005, // ds_write_b32 v5, v0
    ])
    .is_empty());
    // one dword, at a byte offset
    assert_eq!(
        start(&[
            0x7E0A_0280, // v_mov_b32 v5, 0
            0x7E0C_02C1, // v_mov_b32 v6, -1
            0xD834_0008,
            0x0000_0605, // ds_write_b32 v5, v6 offset:8
        ]),
        [(2, u32::MAX)]
    );
    // no LDS access at all
    assert!(start(&[0x7E0A_0280]).is_empty());
}

/// `if (t < s0) { for (s6 = 1; s6 < s1; s6++) {} }`: with no lane below s0 the console does not
/// run the loop. Its skip may be left out only while the loop is left alone: for a program
/// taken wave-wide it stays (`ir::without_skips`, `loops_kept`), and the wave takes it.
#[test]
fn a_skip_around_a_loop_on_a_scalar_test_is_kept_for_the_wave_to_take() {
    let native = native(&[
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0004, // s_cbranch_execz past the loop
        0xBE86_0380, // s_mov_b32 s6, 0
        0x8106_8106, // loop: s_add_i32 s6, s6, 1
        0xBF09_0106, // s_cmp_ge_u32 s6, s1
        0xBF84_FFFD, // s_cbranch_scc0 loop
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ]);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let skips = |p: &ir::Program| {
        p.blocks.iter().flat_map(|b| &b.insts).filter(|i| i.name() == "s_cbranch_execz").count()
    };
    assert_eq!(skips(&p), 1);
    let out = ir::without_skips(&p, true, false).expect("left out: nothing after it reads s6 or SCC");
    assert_eq!(skips(&out), 0);
    assert!(ir::without_skips(&p, true, true).is_none(), "kept: the loop goes round on s6 < s1");
}

/// A console wave32 program with console lanes (`v_mbcnt`) in a 32 x 2 group: thread (x, y)
/// stores 1 at dword 32y + x. Every dword must be written once: the host's relabelled thread
/// ids are a bijection of the group. A 32-lane host need not give a host wave a 32-aligned run
/// of flat ids (2-D groups are filled from 16 x 2 tiles on NVIDIA and RDNA), so the first flat
/// id of a wave rounded down gave two waves the same ids (issue #1243); the waves now take
/// their threads from a group counter. With `VICTORY_THREAD_TICKET=0` (the old rounding) the
/// count of dwords written is printed, not checked: it depends on the card.
#[test]
fn the_console_threads_of_a_two_dimensional_group_are_each_given_once() {
    let words = [
        0xD765_0003, // v_mbcnt_lo_u32_b32 v3, exec_lo, 0
        0x0001_007E,
        0x3408_0285, // v_lshlrev_b32 v4, 5, v1
        0x4A08_0104, // v_add_nc_u32 v4, v4, v0
        0x3408_0882, // v_lshlrev_b32 v4, 2, v4
        0x7E0A_0281, // v_mov_b32 v5, 1
        0x38 << 26 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | 2 << 16 | 5 << 8 | 4, // buffer_store_dword v5, v4, s[8:11], 0 offen
    ];
    let mut native = native_of(&words, false, 64);
    native.io = StageIo::Cs(ComputeIo {
        rsrc2: 5 << 1 | 1 << 11, // 5 user SGPRs, thread ids x and y in v0, v1
        threads: [32, 2, 1],
    });
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let lower_with = |ticket: bool| {
        // SAFETY: tests that read this switch hold ONE_AT_A_TIME
        unsafe { std::env::set_var("VICTORY_THREAD_TICKET", if ticket { "1" } else { "0" }) };
        let shader = lowered_on(&native, &p, &HashSet::new(), 32);
        unsafe { std::env::remove_var("VICTORY_THREAD_TICKET") };
        shader.expect("lower")
    };
    let shader = lower_with(true);
    let old = lower_with(false);
    assert_ne!(shader.dxil, old.dxil, "the counter is used for a group of two host waves");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    let run = |shader: &HostShader| -> Option<Vec<u32>> {
        let (root, pso) = match host.compute_pipeline(shader) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("the hardware device does not take this program: {e}; not run");
                return None;
            }
        };
        let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        let out = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views: &[View::RawUav(64)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
        Some(out[0][..64].to_vec())
    };
    let Some(got) = run(&shader) else { return };
    let missing: Vec<usize> = (0..64).filter(|&i| got[i] != 1).collect();
    assert!(missing.is_empty(), "dwords not written once: {missing:?}");
    if let Some(before) = run(&old) {
        let written = before.iter().filter(|&&d| d == 1).count();
        eprintln!("the old rounding on this device: {written} of 64 dwords written");
    }
    eprintln!("ran on the hardware device: 64 of 64 console threads, each once");
}

/// A select on a lane mask held as a number takes the lane's own bit of it, so the program
/// needs the console's lanes, as one reading the mask through a guard or as data does. It
/// was lowered without them: in a release build each lane took the bit of its host lane
/// (with no wave size, whatever the host's waves are); a debug build stopped on the
/// assertion in `cross_lane`.
#[test]
fn a_select_on_a_mask_held_as_a_number_keeps_the_consoles_lanes() {
    let words = [
        0xBEEA_03FF, // s_mov_b32 vcc_lo, 0x55555555 (every other lane)
        0x5555_5555,
        0x7E0A_0281, // v_mov_b32 v5, 1
        0x0200_0A80, // v_cndmask_b32 v0, 0, v5, vcc_lo
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
    ];
    // 64 threads in waves of 32: two console waves, and no LDS
    let native = native_of(&words, false, 64);
    let p = crate::spill::build(&native).expect("build");
    let (wave, _) = lowered_with_wave(&native, &p, &HashSet::new());
    assert_eq!(wave, Some(32));
}

/// A console wave32 program of 32 threads with 512 bytes of LDS: every thread writes s0 to the
/// LDS byte address s1 and reads it back to dword 0 of the UAV. Outside the program's own
/// shared memory the console reads 0 and drops the write (trustno1 64d4931,
/// `VICTORY_LDS_BOUNDS`); behind the program's dwords lie the host's (ours, or undefined).
fn lds_at_s1() -> NativeProgram {
    let mut native = native_of(
        &[
            0x7E06_0200, // v_mov_b32 v3, s0
            0x7E02_0201, // v_mov_b32 v1, s1
            0xD834_0000,
            0x0000_0301, // ds_write_b32 v1, v3
            0xD8D8_0000,
            0x0200_0001, // ds_read_b32 v2, v1
            0x7E00_0302, // v_mov_b32 v0, v2
            0x38 << 26 | 0x1C << 18,
            0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
        ],
        false,
        32,
    );
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15; // 512 bytes of LDS
    }
    native
}

/// With the bounds, an LDS access past the program's 128 dwords reads 0 and writes nothing;
/// one inside is as before. Without them the lowering is the old one (no bounds test).
#[test]
fn lds_accesses_outside_the_programs_memory_read_zero() {
    let native = lds_at_s1();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader_of = |on: bool| {
        let was = lower::TEST_LDS_BOUNDS.replace(Some(on));
        let (_, shader) = lowered_with_wave(&native, &p, &HashSet::new());
        lower::TEST_LDS_BOUNDS.set(was);
        shader
    };
    let (with, without) = (shader_of(true), shader_of(false));
    assert_ne!(with.dxil, without.dxil, "a bounds test on each access");
    assert_eq!(shader_of(false).dxil, without.dxil, "the old lowering, unchanged");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        for shader in [&with, &without] {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
    }
    for (address, want) in [(0, 0x1234_5678), (508, 0x1234_5678), (512, 0), (4096, 0), (0xFFFF_FFFC, 0)] {
        let Some(out) = dispatched(&with, &[0x1234_5678, address]) else {
            return;
        };
        assert_eq!(out, want, "LDS byte address {address:#x}");
    }
    eprintln!("ran on the hardware device: LDS outside the program's memory reads 0");
}

/// A wave64 compute program of 128 threads that uses the host's full 32 KiB of LDS (8192
/// dwords) and, inside a lane branch after `s_barrier`, reads LDS and reserves output slots with
/// `ds_add_rtn_u32` (the allocation idiom over LDS). Pair meetings cannot fit past 32 KiB of
/// LDS, so the program lowers in local-waves mode without extra LDS dwords, validates, and
/// gives each active thread a distinct slot on the hardware device. (From VIctory-NVIDIA
/// PR #822, where it tests the same program shape as PR #388's `CS_CollectTriangles_Meshlets`.)
#[test]
fn full_lds_local_wave_lds_atomic_allocation_lowers_to_wave32() {
    let words = [
        0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
        0xBE82_246A, // s_and_saveexec_b64 s[2:3], vcc
        0xBF88_0003, // s_cbranch_execz +3
        0x7E02_0280, // v_mov_b32 v1, 0
        0xD834_0004,
        0x0000_0101, // ds_write_b32 v1, v1 offset:4
        0xBEFE_0402, // s_mov_b64 exec, s[2:3]
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0xD834_0010,
        0x0000_0001, // ds_write_b32 v1, v0 offset:16
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xBF8A_0000, // s_barrier
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE82_246A, // s_and_saveexec_b64 s[2:3], vcc
        0xBF88_001B, // s_cbranch_execz +27
        0xD8D8_0010,
        0x0200_0001, // ds_read_b32 v2, v1 offset:16
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xBE90_147E, // s_ff1_i32_b64 s16, exec
        0xBE8E_047E, // s_mov_b64 s[14:15], exec
        0xD765_0003,
        0x0001_00C1, // v_mbcnt_lo_u32_b32 v3, -1, 0
        0xD766_0004,
        0x0002_06C1, // v_mbcnt_hi_u32_b32 v4, -1, v3
        0xD765_0003,
        0x0001_007E, // v_mbcnt_lo_u32_b32 v3, exec_lo, 0
        0xD766_0003,
        0x0002_067F, // v_mbcnt_hi_u32_b32 v3, exec_hi, v3
        0x7D24_0810, // v_cmpx_eq_i32 exec, s16, v4
        0xBE8C_100E, // s_bcnt1_i32_b64 s12, s[14:15]
        0x7E08_0280, // v_mov_b32 v4, 0
        0x7E0A_020C, // v_mov_b32 v5, s12
        0xD880_0004,
        0x0400_0504, // ds_add_rtn_u32 v4, v4, v5 offset:4
        0xBEFE_040E, // s_mov_b64 exec, s[14:15]
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E20_0504, // v_readfirstlane_b32 s16, v4
        0x4A06_0610, // v_add_nc_u32 v3, s16, v3
        0x3406_0682, // v_lshlrev_b32 v3, 2, v3
        0x4A04_0481, // v_add_nc_u32 v2, 1, v2
        0xE070_1000,
        0x8002_0203, // buffer_store_dword v2, v3, s[8:11], 0 offen
    ];
    let mut native = native_of(&words, true, 128);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 64 << 15; // 64 * 512 B = 32 KiB (8192 dwords)
    }
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");

    // Negative control: without local waves, pair meetings overflow 32 KiB LDS and plain lowering
    // stays at wave64.
    let (wave_plain, _) = lowered_with_wave(&native, &p, &HashSet::new());
    assert_eq!(wave_plain, Some(64), "plain lowering should stay wave64");
    let pair_err = lower::with_pair_meetings(|| lowered(&native, &p, &HashSet::new())).err();
    assert!(
        matches!(pair_err, Some(ShaderError::Unsupported { what, .. }) if what.contains("32 KiB")),
        "expected 32 KiB LDS refusal under pair meetings, got {pair_err:?}",
    );

    // Allocation idiom recognizes `ds_add_rtn_u32`.
    lower::wave_local(&p, &st).expect("wave_local should accept ds_add_rtn_u32");

    // Local waves lowers to wave32 without exceeding 32 KiB LDS.
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource");
    let io = io::raise(&p, &native).expect("io");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let shader = super::emit(
        &crate::Container {
            bytes: &[],
            version: (1, 0),
            digest: [0; 16],
            parts: Vec::new(),
        },
        &native,
        &p,
        &st,
        &io,
        &res,
    );
    lower::TEST_HOST_WAVE.set(was);
    let shader = shader.expect("emit should lower to wave32");

    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    let Ok((root, pso)) = host.compute_pipeline(&shader) else {
        eprintln!("the hardware device does not take this program; not run");
        return;
    };
    let active = 75u32;
    let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
    for u in &shader.user_data {
        if let (RootType::Constants, 0, 0) = (u.root, u.slot, u.dword) {
            ud[u.index as usize] = active;
        }
    }
    let out = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots: vec![(0, Root::Constants(ud))],
                views: &[View::RawUav(128)],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
    let mut got: Vec<u32> = out[0][..active as usize].to_vec();
    got.sort_unstable();
    let want: Vec<u32> = (1..=active).collect();
    assert_eq!(got, want, "every active thread must get a distinct slot");
    assert!(out[0][active as usize..128].iter().all(|&x| x == 0));
    eprintln!("ran on the hardware device: 75 of 128 threads allocated unique slots in 32 KiB LDS");
}

/// The structure builder's group prefix sums (wave64, 256 or 512 threads),
/// words 0x14c..0x210 as the console compiler made them: each wave's last lane
/// parks its total in shared memory, a barrier, then every wave but the first
/// adds up the totals of the waves before it in a loop over a lane test
/// (`v_cmpx_eq_u32 exec, s18, v7`) that carries the running sum in `s17` with a
/// `v_readfirstlane_b32` of `s17 + lds[s18 * 4]`. `addr` is the register the
/// loop's `ds_read_b32` takes its address from: v8 (the program's,
/// `v_mov_b32 v8, s16`) or v0 (a per-lane address, to test refusal).
fn prefix_sum_words(addr: u32) -> Vec<u32> {
    vec![
        0x7E0C_0300, // v_mov_b32 v6, v0 (the lane's own partial sum)
        0x7E0E_0300, // v_mov_b32 v7, v0
        0xBE80_0380, // 14c s_mov_b32 s0, 0
        0xBE81_03C1, // 150 s_mov_b32 s1, -1
        0x4A0C_0D07, // 154 v_add_nc_u32 v6, v7, v6
        0xD765_0007, // 158 v_mbcnt_lo_u32_b32 v7, -1, 0
        0x0001_00C1,
        0xD760_0006, // 160 v_readlane_b32 s6, v6, 31
        0x0001_3F06,
        0xD766_0009, // 168 v_mbcnt_hi_u32_b32 v9, -1, v7
        0x0002_0EC1,
        0x2C0E_0086, // 170 v_lshrrev_b32 v7, 6, v0 (the console wave's number in the group)
        0xD501_0008, // 174 v_cndmask_b32 v8, 0, s6, s[0:1]
        0x0000_0C80,
        0xBE80_047E, // 17c s_mov_b64 s[0:1], exec
        0x4A0C_0D08, // 180 v_add_nc_u32 v6, v8, v6
        0x7DA4_12BF, // 184 v_cmpx_eq_u32 exec, 63, v9 (the wave's last lane)
        0x3410_0E82, // 188 v_lshlrev_b32 v8, 2, v7
        0xD834_0000, // 18c ds_write_b32 v8, v6 (the wave's total)
        0x0000_0608,
        0xBEFE_0400, // 194 s_mov_b64 exec, s[0:1]
        0xBF8C_C07F, // 198 s_waitcnt lgkmcnt(0)
        0xBF8A_0000, // 19c s_barrier
        0xBF80_0000, // 1a0 (pad)
        0xBF80_0000,
        0x7E10_0280, // 1a8 v_mov_b32 v8, 0
        0xBE80_047E, // 1ac s_mov_b64 s[0:1], exec
        0x7DAA_0E80, // 1b0 v_cmpx_ne_u32 exec, 0, v7 (every wave but the first)
        0xBF88_0014, // 1b4 s_cbranch_execz 0x208
        0xBE82_047E, // 1b8 s_mov_b64 s[2:3], exec
        0xBE86_047E, // 1bc s_mov_b64 s[6:7], exec
        0xBE92_0380, // 1c0 s_mov_b32 s18, 0
        0xBE91_0380, // 1c4 s_mov_b32 s17, 0
        0xBF82_0003, // 1c8 s_branch 0x1d8
        0xBF80_0000, // 1cc (pad)
        0x87FE_0610, // 1d0 s_and_b64 exec, s[16:17], s[6:7]
        0x7E22_0508, // 1d4 v_readfirstlane_b32 s17, v8 (the running sum)
        0x8F10_8212, // 1d8 s_lshl_b32 s16, s18, 2
        0x8112_8112, // 1dc s_add_i32 s18, s18, 1
        0x7E10_0210, // 1e0 v_mov_b32 v8, s16
        0xD8D8_0000, // 1e4 ds_read_b32 v8, v{addr}
        0x0800_0000 | addr,
        0xBF8C_C07F, // 1ec s_waitcnt lgkmcnt(0)
        0x4A10_1011, // 1f0 v_add_nc_u32 v8, s17, v8
        0xBE90_047E, // 1f4 s_mov_b64 s[16:17], exec
        0x7DA4_0E12, // 1f8 v_cmpx_eq_u32 exec, s18, v7
        0xBF80_0000, // 1fc s_nop 0
        0x8A86_7E06, // 200 s_andn2_b64 s[6:7], s[6:7], exec
        0xBF85_FFF2, // 204 s_cbranch_scc1 0x1d0
        0xBEFE_0400, // 208 s_mov_b64 exec, s[0:1]
        0x4A0C_0D08, // 20c v_add_nc_u32 v6, v8, v6
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0xD834_0040, // ds_write_b32 v1, v6 offset:64 (keeps the sum live)
        0x0000_0601,
        S_ENDPGM,
    ]
}

fn lower_wave64_on_32(words: &[u32], threads: u32) -> Result<lower::Lowered, ShaderError> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 15, // 2560 bytes: the totals and one dword a thread
            threads: [threads, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, true, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let prev = lower::TEST_HOST_WAVE.replace(Some(32));
    let out = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(prev);
    out
}

#[test]
fn the_builders_prefix_sum_lowers_exactly_on_32_lane_waves() {
    for threads in [256, 512] {
        if let Err(e) = lower_wave64_on_32(&prefix_sum_words(8), threads) {
            panic!("{threads} threads: the builder's prefix sum must lower on 32-lane waves, got: {e}");
        }
    }
}

#[test]
fn a_first_lane_read_of_a_per_lane_shared_memory_read_is_still_refused() {
    let err = lower_wave64_on_32(&prefix_sum_words(0), 256)
        .err()
        .expect("a per-lane shared-memory read must not count as uniform")
        .to_string();
    assert!(err.contains("a first-lane read where not every lane runs"), "got: {err}");
}

#[test]
fn a_first_lane_read_of_a_uniform_shared_memory_read_lowers_on_wave32() {
    let make = |addr: u32| {
        vec![
            0xBE90_0380, // s_mov_b32 s16, 0
            0xBE91_0380, // s_mov_b32 s17, 0
            0xD760_0004, // v_readlane_b32 s4, v0, 0 (halves exchange)
            0x0001_0100,
            0x7D88_0081, // v_cmp_gt_u32_e32 vcc, 1, v0
            0xBE86_246A, // s_and_saveexec_b64 s[6:7], vcc
            0xBF88_0005, // s_cbranch_execz -> restore exec
            0x7E02_0210, // v_mov_b32 v1, s16
            0xD8D8_0000, // ds_read_b32 v2, v{addr}
            0x0200_0000 | addr,
            0x4A10_0411, // v_add_nc_u32 v8, s17, v2
            0x7E22_0508, // v_readfirstlane_b32 s17, v8
            0xBEFE_0406, // s_mov_b64 exec, s[6:7]
            0x8011_0411, // s_add_u32 s17, s17, s4
            0x7E06_0211, // v_mov_b32 v3, s17
            0xD834_0000, // ds_write_b32 v0, v3
            0x0000_0300,
            S_ENDPGM,
        ]
    };
    // The analysis of upstream PR #403 is the structure builder's (spilled programs) only.
    if let Err(e) = lower_spilled_wave64_on_32(&make(1), 128) {
        panic!("a uniform ds_read_b32 plus a scalar must count as uniform, got: {e}");
    }
    let err = lower_spilled_wave64_on_32(&make(0), 128)
        .err()
        .expect("per-lane ds_read_b32 must be refused")
        .to_string();
    assert!(err.contains("a first-lane read where not every lane runs"), "got: {err}");
    // Any other program is translated as before: the old analysis refuses it.
    let err = lower_wave64_on_32(&make(1), 128)
        .err()
        .expect("a program that is not the builder's keeps the analysis it had")
        .to_string();
    assert!(err.contains("a first-lane read where not every lane runs"), "got: {err}");
}

/// [`lower_wave64_on_32`] for a program with a spilled user-data table (the
/// structure builder's kind, `spill::is_spilled`): its table pointer in
/// s[0:1], user data 16.
fn lower_spilled_wave64_on_32(words: &[u32], threads: u32) -> Result<lower::Lowered, ShaderError> {
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 256,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 16,
            slot: 0,
        }],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 2 << 1 | 5 << 15,
            threads: [threads, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    assert!(crate::spill::is_spilled(&native));
    let p = crate::spill::build(&native).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let prev = lower::TEST_HOST_WAVE.replace(Some(32));
    let out = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(prev);
    out
}

#[test]
fn the_builders_prefix_sum_lowers_and_validates_as_a_spilled_dispatch_x_program() {
    // Spilled user-data table (s[0:1], user data 16), so DispatchX counts
    // threads (`USER_DISPATCH_THREADS_X`) and threads past the count stay
    // under `partial_active` for the barrier and two-wave exchange.
    let words = prefix_sum_words(8);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 256,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 16,
            slot: 0,
        }],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 2 << 1 | 5 << 15, // s[0:1]: spilled table pointer; 2560 bytes LDS
            threads: [256, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    assert!(crate::spill::is_spilled(&native));
    let p = crate::spill::build(&native).expect("spill::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let prev = lower::TEST_HOST_WAVE.replace(Some(32));
    let out = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(prev);
    let out = out.unwrap_or_else(|e| panic!("spilled prefix sum must lower on 32-lane waves, got: {e}"));
    let counts = RootType::Other(super::USER_DISPATCH_THREADS_X);
    assert!(
        out.user_data.iter().any(|u| u.root == counts && u.dword == 256),
        "the program does not take the DispatchX thread count of x"
    );
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = out.dxil.clone();
        v.validate(&mut copy).unwrap_or_else(|e| panic!("DXIL validation failed: {e}"));
    }
}

/// Spilled 64-thread wave64 compute program dispatched with a thread count
/// (`USER_DISPATCH_THREADS_X`): stores `(bit count of EXEC on entry, wave OR of
/// 1 << (lane >> 1))` at `uav[lane * 2..]`. On 64-lane waves threads past the
/// count return at entry; on 32-lane waves they stay under `partial_active`
/// for the two-wave exchange while excluded from the ballot, wave OR, and store.
#[test]
fn threads_past_a_dispatch_x_count_do_nothing() {
    let mut words = vec![
        // The spilled table's descriptor-table offset (user data 16) from s[0:1] + 0.
        0x8703_FF01,
        0x0000_00FF, // s_and_b32 s3, s1, 0xff
        0xBE82_0300, // s_mov_b32 s2, s0
        0x3D << 26 | 4 << 6 | 1,
        125 << 25,   // s_load_dword s4, s[2:3], 0
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25,   // s_load_dwordx4 s[8:11], s[4:5], 0
        0xBE86_107E, // s_bcnt1_i32_b64 s6, exec
        0x7E0A_0281, // v_mov_b32 v5, 1
        0x2C0C_0081, // v_lshrrev_b32 v6, 1, v0
        0x340E_0B06, // v_lshlrev_b32 v7, v6, v5
    ];
    words.extend_from_slice(&super::wave::WAVE_OR_V7_TO_S7);
    words.extend_from_slice(&[
        0x3402_0083, // v_lshlrev_b32 v1, 3, v0 (8 bytes a lane)
        0x7E04_0206, // v_mov_b32 v2, s6
        0x7E06_0207, // v_mov_b32 v3, s7
        0x38 << 26 | 0x1D << 18 | 1 << 12,
        0x80 << 24 | 2 << 16 | 2 << 8 | 1, // buffer_store_dwordx2 v[2:3], v1, s[8:11], 0 offen
        S_ENDPGM,
    ]);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 16,
            slot: 0,
        }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 16,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 2 << 1, // s[0:1]: the spilled table's pointer
            threads: [64, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    assert!(crate::spill::is_spilled(&native));
    let p = crate::spill::build(&native).expect("spill::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let host = Host::new(false).ok();
    let counts = RootType::Other(super::USER_DISPATCH_THREADS_X);
    for host_wave in [64u32, 32] {
        let was = lower::TEST_HOST_WAVE.replace(Some(host_wave));
        let lowered = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        });
        lower::TEST_HOST_WAVE.set(was);
        let lowered = lowered.unwrap_or_else(|e| panic!("lower (waves of {host_wave}): {e}"));
        assert!(
            lowered.user_data.iter().any(|u| u.root == counts && u.dword == 64),
            "waves of {host_wave}: the program does not take the thread count of x"
        );
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: lowered.dxil,
            user_data: lowered.user_data,
            samplers: lowered.samplers,
            static_samplers: Vec::new(),
            root_cbvs: lowered.root_cbvs,
            root_srvs: lowered.root_srvs,
            root_uavs: lowered.root_uavs,
            root_indexed_views: res.root_indexed_views.clone(),
            top_levels: Vec::new(),
        };
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy)
                .unwrap_or_else(|e| panic!("DXIL validation failed (waves of {host_wave}): {e}"));
        }
        let Some(host) = host.as_ref() else { continue };
        let Ok((root, pso)) = host.compute_pipeline(&shader) else {
            eprintln!("the hardware device does not take the waves-of-{host_wave} form; not run");
            continue;
        };
        // (count, threads that run, their wave OR: bits 0..ceil(n / 2))
        for (count, active, or) in [(45u32, 45usize, 0x007F_FFFFu32), (1, 1, 1), (0, 64, u32::MAX)] {
            let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
            for u in shader.user_data.iter().filter(|u| u.root == counts && u.dword == 64) {
                ud[u.index as usize] = count;
            }
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(0, Root::Constants(ud))],
                        views: &[View::RawUav(128)],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap_or_else(|e| panic!("dispatch failed (waves of {host_wave}, count {count}): {e}"));
            for lane in 0..64 {
                let got = (out[0][lane * 2], out[0][lane * 2 + 1]);
                let expected = if lane < active { (active as u32, or) } else { (0, 0) };
                assert_eq!(got, expected, "waves of {host_wave}, count {count}, lane {lane}");
            }
        }
    }
}

/// [`native`] with `lds_blocks` blocks of LDS.
fn native_lds64(body: &[u32], lds_blocks: u32) -> NativeProgram {
    let mut prog = native(body);
    if let StageIo::Cs(cs) = &mut prog.io {
        cs.rsrc2 |= lds_blocks << 15;
    }
    prog
}

/// `native` through the whole translation ([`super::emit`]) for a host of 32-lane waves, as a
/// container with the digest `digest` and no signature.
fn ladder(native: &NativeProgram, p: &ir::Program, digest: [u8; 16]) -> Result<HostShader, ShaderError> {
    let st = structure::structure(p).expect("structure");
    let res = resource::track(p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(p, native).expect("io::raise");
    let bytes = crate::dxbc::build(&[]);
    let mut c = crate::Container::parse(&bytes).expect("container");
    c.digest = digest;
    let wave = lower::TEST_HOST_WAVE.replace(Some(32));
    let out = super::emit(&c, native, p, &st, &io, &res);
    lower::TEST_HOST_WAVE.set(wave);
    out
}

/// Inside a per-lane skip (`s_cbranch_execz`), a per-lane loop in which each lane writes its
/// sum to LDS and adds that of lane t ^ 32 (the other host wave), with no barrier between, as
/// one console wave may. Lane t is inside when (t & 31) < s0 (so its partner is too) and goes
/// round (t >> 4) + 1 times; the sum starts at s1 + t and is stored to dword t. (The shape of
/// two of the ray-tracing structure builder's programs, VIctory-NVIDIA PR #1700.)
fn exchange_loop_in_a_skip() -> NativeProgram {
    let words = [
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0: this lane's LDS dword
        0x3A06_00A0, // v_xor_b32 v3, 32, v0
        0x3406_0682, // v_lshlrev_b32 v3, 2, v3: the partner lane's (other half)
        0x3608_009F, // v_and_b32 v4, 31, v0
        0x7D88_0800, // v_cmp_gt_u32 vcc, s0, v4
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0011, // s_cbranch_execz to the restore of EXEC (17 words on)
        0x4A04_0001, // v_add_nc_u32 v2, s1, v0: the sum starts at s1 + t
        0x2C0E_0084, // v_lshrrev_b32 v7, 4, v0
        0x4A0E_0E81, // v_add_nc_u32 v7, 1, v7: rounds (t >> 4) + 1
        0x7E0A_0280, // v_mov_b32 v5, 0
        0xBE8E_047E, // s_mov_b64 s[14:15], exec
        0xD834_0000,
        0x0000_0201, // loop: ds_write_b32 v1, v2
        0xD8D8_0000,
        0x0400_0003, // ds_read_b32 v4, v3
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x4A04_0902, // v_add_nc_u32 v2, v2, v4
        0x4A0A_0A81, // v_add_nc_u32 v5, 1, v5
        0x7DA8_0B07, // v_cmpx_gt_u32 exec, v7, v5: the lanes with rounds left
        0xBF89_FFF7, // s_cbranch_execnz loop
        0xBEFE_040E, // s_mov_b64 exec, s[14:15]
        0xE070_1000,
        0x8002_0201, // buffer_store_dword v2, v1, s[8:11], 0 offen
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ];
    native_lds64(&words, 1)
}

/// What the console stores for [`exchange_loop_in_a_skip`]: the wave's lanes in step, each
/// round's writes before its reads.
fn exchange_loop_console(s0: u32, s1: u32) -> [u32; 64] {
    let mut out = [0u32; 64];
    let mut lds = [0u32; 64];
    let inside = |t: u32| (t & 31) < s0;
    let mut sum: Vec<u32> = (0..64u32).map(|t| s1.wrapping_add(t)).collect();
    for round in 0..4 {
        let on: Vec<u32> = (0..64u32).filter(|&t| inside(t) && round < (t >> 4) + 1).collect();
        for &t in &on {
            lds[t as usize] = sum[t as usize];
        }
        for &t in &on {
            sum[t as usize] = sum[t as usize].wrapping_add(lds[(t ^ 32) as usize]);
        }
    }
    for t in (0..64u32).filter(|&t| inside(t)) {
        out[t as usize] = sum[t as usize];
    }
    out
}

/// [`exchange_loop_in_a_skip`] with its skip a branch on SCC (`s_cbranch_scc0` on what
/// `s_and_saveexec` left: "some lane is inside"), which no form leaves out
/// ([`ir::without_skips`] takes `s_cbranch_execz` only).
fn exchange_loop_in_a_branch() -> NativeProgram {
    let mut native = exchange_loop_in_a_skip();
    // (three words of [`native_of`]'s before the body, then the skip, its seventh)
    let at = (3 + 6) * 4;
    assert_eq!(&native.code[at..at + 4], &0xBF88_0011u32.to_le_bytes());
    native.code[at..at + 4].copy_from_slice(&0xBF84_0011u32.to_le_bytes());
    native
}

fn no_wave32(r: &Result<HostShader, ShaderError>) -> bool {
    matches!(r, Err(ShaderError::Unsupported { what, .. }) if *what == "no wave32 lowering for this wave64 program")
}

/// `VICTORY_WAVE_WIDE_FALLBACK=1` (VIctory-NVIDIA 9bba2a20): a console wave64 program that
/// every form refuses on a host of 32-lane waves is tried once more with its lane branches
/// taken wave-wide, and only such a program; not one of the programs left out of it
/// (d1486134). On the card the result is the console's.
#[test]
fn a_program_no_form_lowers_takes_the_wave_wide_form_when_asked_to() {
    let native = exchange_loop_in_a_branch();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    // as before: refused, and its dispatches dropped
    super::WIDE_FALLBACK_FOR_TESTS.set(Some(false));
    let off = ladder(&native, &p, [0; 16]);
    assert!(no_wave32(&off), "{:?}", off.err());
    assert_eq!(super::switched_form(), None);
    super::WIDE_FALLBACK_FOR_TESTS.set(Some(true));
    let on = ladder(&native, &p, [0; 16]);
    let form = super::switched_form();
    // one of the reflections' programs, which the fallback leaves out by default
    let skipped = lower::with_program("068786c4b7e04851", || ladder(&native, &p, [0; 16]));
    // a program an earlier form translates (here the approximate one) is not touched
    let other = program(0xBF84_0000);
    let q = ir::build(&other.code, other.wave64, other.vgprs).expect("ir::build");
    let other_on = ladder(&other, &q, [0; 16]).expect("the approximate form");
    let other_form = super::switched_form();
    super::WIDE_FALLBACK_FOR_TESTS.set(Some(false));
    let other_off = ladder(&other, &q, [0; 16]).expect("the approximate form");
    super::WIDE_FALLBACK_FOR_TESTS.set(None);
    let shader = on.expect("the wave-wide form");
    assert!(form.is_some_and(|f| f.contains("VICTORY_WAVE_WIDE_FALLBACK")), "{form:?}");
    if std::env::var_os("VICTORY_WAVE_WIDE_FALLBACK_SKIP").is_none() {
        assert!(no_wave32(&skipped), "{:?}", skipped.err());
    }
    assert_eq!(other_on.dxil, other_off.dxil);
    assert_eq!(other_form, None);
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // (none inside, some lanes of each half, every lane)
    for (s0, s1) in [(0u32, 7u32), (5, 1000), (20, 0xFFFF_FF00), (32, 3)] {
        let Some(out) = dispatched_words(&shader, &[s0, s1], 64) else { return };
        assert_eq!(&out[..], &exchange_loop_console(s0, s1)[..], "s0 = {s0}, s1 = {s1:#x}");
    }
    eprintln!("ran on the hardware device: the exchange in the loop, as the console runs it");
}

/// `VICTORY_WAVE_WIDE_MORE` (the trees' instance culling, VIctory-NVIDIA PR #1571): a program
/// it names takes the wave-wide form where no exact form before it translates the program,
/// here in place of the approximate one; other programs, and these without the switch, come
/// out as before. On the card the wave OR is of both halves.
#[test]
fn the_programs_wide_more_names_take_the_wave_wide_form() {
    assert_eq!(super::wide_more_of(""), 0);
    assert_eq!(super::wide_more_of("0"), 0);
    assert_eq!(super::wide_more_of("trees"), super::MORE_TREES);
    assert_eq!(super::wide_more_of(" trees , nothing"), super::MORE_TREES);
    assert_eq!(super::wide_more_of("trees+collision"), super::MORE_TREES | super::MORE_COLLISION);
    assert_eq!(super::wide_more_of("irradiance"), super::MORE_IRRADIANCE);
    assert_eq!(
        super::wide_more_group(&[0xd3, 0x2c, 0xbc, 0xbf, 0xff, 0x6a, 0x0c, 0x04, 0x80, 0xb5, 0x06, 0xd8, 0xf7, 0xd6, 0x58, 0xf9]),
        super::MORE_COLLISION
    );
    assert_eq!(
        super::wide_more_group(&[0xeb, 0x1c, 0x06, 0x2c, 0xf6, 0xb4, 0x91, 0xb7, 0xf4, 0xaf, 0xa6, 0x5b, 0xd8, 0x1f, 0x0e, 0x48]),
        super::MORE_IRRADIANCE
    );
    assert_eq!(super::wide_more_of("1"), u8::MAX);
    let trees = [
        [0xc0, 0xf4, 0xa2, 0x3c, 0xaa, 0xa3, 0xe2, 0x34, 0xdc, 0xac, 0x7c, 0x40, 0x4c, 0x57, 0x48, 0x57],
        [0x6a, 0xc0, 0x3a, 0x0d, 0xa9, 0xb6, 0x80, 0x0d, 0xac, 0x87, 0x42, 0x32, 0x9d, 0x4f, 0x84, 0x82],
        [0xcc, 0x6a, 0x32, 0x5b, 0xc3, 0x17, 0xec, 0x87, 0x16, 0xde, 0xe7, 0x3f, 0x03, 0xd0, 0x2d, 0xf8],
        [0xa2, 0xa8, 0x3b, 0x0c, 0x51, 0x01, 0xd1, 0xfe, 0x9e, 0xd2, 0x14, 0xd3, 0x3f, 0xb6, 0x76, 0xff],
    ];
    for d in &trees {
        assert_eq!(super::wide_more_group(d), super::MORE_TREES);
    }
    assert_eq!(super::wide_more_group(&[0; 16]), 0);
    // a wave OR inside a branch on SCC: only the approximate form (each host wave's own OR)
    // and the wave-wide one translate it
    let native = program(0xBF84_0000);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    super::WIDE_MORE_FOR_TESTS.set(Some(0));
    let before = ladder(&native, &p, trees[0]).expect("the approximate form");
    super::WIDE_MORE_FOR_TESTS.set(Some(super::MORE_TREES));
    let named = ladder(&native, &p, trees[0]);
    let unnamed = ladder(&native, &p, [0; 16]);
    super::WIDE_MORE_FOR_TESTS.set(None);
    let shader = named.expect("the wave-wide form");
    assert_ne!(shader.dxil, before.dxil, "a named program takes another form with the switch");
    assert_eq!(unnamed.expect("the approximate form").dxil, before.dxil, "an unnamed one does not");
    assert_eq!(super::switched_form(), None);
    super::WIDE_MORE_FOR_TESTS.set(Some(super::MORE_TREES));
    ladder(&native, &p, trees[0]).expect("the wave-wide form");
    super::WIDE_MORE_FOR_TESTS.set(None);
    assert_eq!(super::switched_form(), Some("wave-wide (VICTORY_WAVE_WIDE_MORE)"));
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // (threads below s0 take the branch; thread t gives bit t >> 1)
    for (below, expected) in [(64u32, u32::MAX), (40, 0x000F_FFFF), (33, 0x0001_FFFF), (10, 0x1F), (1, 1)] {
        let Some(got) = dispatched(&shader, &[below, 0]) else { return };
        assert_eq!(got, expected, "{below} threads in the branch");
    }
    eprintln!("ran on the hardware device: the OR of both halves in every case");
}

/// MUBUF `buffer_store_dword v<vdata>, v<vaddr_bytes>, s[8:11], 0 offen`.
fn buffer_store_uav(vdata: u8, vaddr_bytes: u8) -> [u32; 2] {
    [
        0x38u32 << 26 | 0x1Cu32 << 18 | 0x1000,
        0x80u32 << 24 | 2u32 << 16 | (u32::from(vdata) << 8) | u32::from(vaddr_bytes),
    ]
}

/// The shape of the ray-tracing structure builder's two 64-thread programs refused on 32-lane
/// hosts (pipeline hashes 28918b7150a7aad5 and caa78b8ca62bc3d6; VIctory-NVIDIA PR #1700):
/// [`exchange_loop_in_a_skip`]. Per lane the lowering keeps 64-lane waves (refused at a
/// 32-lane host); with the branches the lowering names taken wave-wide it gives waves of 32,
/// and on the card the console's result.
#[test]
fn lds_exchange_in_a_loop_inside_a_lane_skip_needs_the_skip_wave_wide() {
    let native = exchange_loop_in_a_skip();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let skip = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == "s_cbranch_execz"))
        .expect("the skip");
    // per lane: still 64 lanes (what the emitter then refuses at a 32-lane host)
    lower::take_needs();
    let (wave, _) = lowered_with_wave(&native, &p, &HashSet::new());
    assert_eq!(wave, Some(64), "per lane, the exchange needs the console's whole wave");
    // the branches the lowering names, widened until it needs none ([`super::widen`]'s loop)
    let mut wide = HashSet::new();
    let shader = loop {
        lower::take_needs();
        let (wave, shader) = lowered_with_wave(&native, &p, &wide);
        let needs = lower::take_needs();
        if wave == Some(32) && needs.is_empty() {
            break shader;
        }
        let st = structure::structure_wide(&p, &wide).expect("structure");
        let more: Vec<usize> =
            lower::branches_around(&st, &needs).unwrap_or_default().into_iter().filter(|b| !wide.contains(b)).collect();
        assert!(!more.is_empty(), "stuck at wave {wave:?} with {wide:?} wave-wide");
        wide.extend(more);
    };
    assert!(wide.contains(&skip), "the skip is taken wave-wide: {wide:?}");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // (none inside, some lanes of each half, every lane)
    for (s0, s1) in [(0u32, 7u32), (5, 1000), (20, 0xFFFF_FF00), (32, 3)] {
        let Some(out) = dispatched_words(&shader, &[s0, s1], 64) else { return };
        assert_eq!(&out[..], &exchange_loop_console(s0, s1)[..], "s0 = {s0}, s1 = {s1:#x}");
    }
    eprintln!("ran on the hardware device: the exchange in the loop, as the console runs it");
}

/// The programs [`super::widen`] is tried for without `VICTORY_WAVE_WIDE`: the builder's three
/// that 32-lane hosts refused (two in groups of 64; pipeline hash e63d22c4def9ba6a in groups of
/// 512), each at its own group size only.
#[test]
fn the_structure_builders_programs_are_widened_by_default() {
    let builder = [
        [0xba, 0x30, 0x55, 0x38, 0xe2, 0x8d, 0x41, 0x4c, 0xaf, 0x39, 0xa5, 0x1a, 0x4b, 0xc2, 0xf3, 0x08],
        [0xd6, 0x35, 0x3b, 0xf6, 0xdf, 0x15, 0xff, 0x8e, 0xc4, 0xaa, 0xae, 0xc1, 0x0d, 0xbf, 0x39, 0x74],
    ];
    for d in &builder {
        assert!(super::wide_by_default(d, 64));
        assert!(!super::wide_by_default(d, 128));
        assert!(!super::wide_by_default(d, 512));
    }
    let of_512 = [0xcf, 0xde, 0x86, 0x1e, 0x43, 0xde, 0x13, 0x88, 0xac, 0x25, 0xea, 0x24, 0xdf, 0xce, 0xdc, 0xd8];
    assert!(super::wide_by_default(&of_512, 512));
    assert!(!super::wide_by_default(&of_512, 64));
    assert!(!super::wide_by_default(&of_512, 128));
    assert!(!super::wide_by_default(&[0; 16], 64));
    // (the list from before: each at its own group size)
    assert!(super::wide_by_default(&[0x58, 0x1d, 0xab, 0x2c, 0xd8, 0xbc, 0xf2, 0x2e, 0x5c, 0x96, 0x4b, 0x98, 0xe9, 0x03, 0x48, 0xd1], 64));
    let of_128 = [0x50, 0xcf, 0x28, 0x32, 0x8b, 0x58, 0x05, 0x3d, 0xa8, 0x9a, 0x8d, 0xa0, 0x1a, 0xa1, 0x23, 0xc6];
    assert!(super::wide_by_default(&of_128, 128));
    assert!(!super::wide_by_default(&of_128, 64));
}

/// The shape of the builder's third program refused on 32-lane hosts (pipeline hash
/// e63d22c4def9ba6a, groups of 512): a ballot in a block every thread of the group runs, read
/// as a number (`s_bcnt1`) inside a skip only each console wave's first lane takes. Two console
/// waves to a group (128 threads), whose host waves meet per console wave
/// ([`lower::with_pair_meetings`]): the ballot's exchange stands at the end of the block before
/// the skip, lowered already, where a meeting cannot go; every thread of the group is there
/// once, so a group barrier can. Lane t is in the mask when t < s0; console wave w stores the
/// count of its lanes in it to dword w.
fn first_lane_counts(wrapped: bool) -> NativeProgram {
    let mut body = vec![
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE90_046A, // s_mov_b64 s[16:17], vcc
        0xD765_0001,
        0x0001_00C1, // v_mbcnt_lo_u32_b32 v1, -1, 0
        0xD766_0001,
        0x0002_02C1, // v_mbcnt_hi_u32_b32 v1, -1, v1: the console lane
        0x7D84_0280, // v_cmp_eq_u32 vcc, 0, v1
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0006, // s_cbranch_execz to the restore of EXEC
        0xBE86_1010, // s_bcnt1_i32_b64 s6, s[16:17]
        0x7E04_0206, // v_mov_b32 v2, s6
        0x2C06_0086, // v_lshrrev_b32 v3, 6, v0: the console wave
        0x3406_0682, // v_lshlrev_b32 v3, 2, v3
    ];
    body.extend(buffer_store_uav(2, 3));
    body.push(0xBEFE_040C); // s_mov_b64 exec, s[12:13]
    let words = if wrapped {
        // all of it inside `if (t < s1)`, taken by each console wave as a whole
        let mut w = vec![
            0x7D88_0001,                       // v_cmp_gt_u32 vcc, s1, v0
            0xBE8E_246A,                       // s_and_saveexec_b64 s[14:15], vcc
            0xBF88_0000 | body.len() as u32,   // s_cbranch_execz past it
        ];
        w.extend(body);
        w.push(0xBEFE_040E); // s_mov_b64 exec, s[14:15]
        w
    } else {
        body
    };
    native_of(&words, true, 128)
}

#[test]
fn a_ballot_before_a_first_lane_skip_is_exchanged_with_the_whole_group() {
    let native = first_lane_counts(false);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    // (the ballot's block: the entry, which every thread runs once; the skip's block: not)
    let once = lower::once_per_thread(&st).expect("no indirect exit");
    let skip = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == "s_cbranch_execz"))
        .expect("the skip");
    let ir::Exit::Branch { not_taken: inside, .. } = p.blocks[skip].exit else { unreachable!() };
    assert!(once[skip] && !once[inside], "{once:?}");
    let (wave, shader) = lower::with_pair_meetings(|| lowered_with_wave(&native, &p, &HashSet::new()));
    assert_eq!(wave, Some(32));
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // (the console: each wave counts its own 64 lanes; masks across both halves)
    for s0 in [0u32, 1, 31, 32, 37, 64, 65, 100, 127, 128] {
        let Some(out) = dispatched_words(&shader, &[s0, 0], 2) else { return };
        let want = [s0.min(64), s0.saturating_sub(64).min(64)];
        assert_eq!(out, want, "s0 = {s0}");
    }
    eprintln!("ran on the hardware device: each console wave's count of both halves' lanes");
}

/// The same inside a branch each console wave takes as a whole: one console wave may skip
/// it while the other runs it, so a group barrier there would wait for threads that never
/// come. Still refused.
#[test]
fn a_ballot_inside_a_wave_wide_branch_of_several_console_waves_stays_refused() {
    let native = first_lane_counts(true);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let outer = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == "s_cbranch_execz"))
        .expect("the outer skip");
    let wide = HashSet::from([outer]);
    let st = structure::structure_wide(&p, &wide).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let r = lower::with_pair_meetings(|| {
        lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
    });
    lower::TEST_HOST_WAVE.set(was);
    lower::take_needs();
    assert!(
        matches!(&r, Err(ShaderError::Unsupported { what, .. })
            if *what == "a lane mask exchanged after its block, in a group of several console waves"),
        "{:?}",
        r.map(|l| l.wave_size)
    );
}

/// `VICTORY_SAFE_SINGLE_WAVE=1` (VIctory-NVIDIA PR #1006): in a group of one console wave a
/// forward lane branch outside any loop is taken wave-wide before the approximate form is
/// tried (here a wave OR inside a branch on SCC: both halves' OR on the card, where the
/// approximate form gives each host wave its own); a branch around a loop the lanes leave
/// one by one is not, and that program stays refused.
#[test]
fn a_forward_branch_of_one_console_wave_is_widened_before_the_approximate_form() {
    let native = program(0xBF84_0000);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    super::SAFE_SINGLE_WAVE_FOR_TESTS.set(Some(false));
    let before = ladder(&native, &p, [0; 16]).expect("the approximate form");
    super::SAFE_SINGLE_WAVE_FOR_TESTS.set(Some(true));
    let safe = ladder(&native, &p, [0; 16]);
    // a per-lane loop inside the branch: lanes leave it one by one
    let looped = exchange_loop_in_a_branch();
    let q = ir::build(&looped.code, looped.wave64, looped.vgprs).expect("ir::build");
    let refused = ladder(&looped, &q, [0; 16]);
    // two console waves to a group: not this form's
    // (the same body, [`native_of`]'s three words before it and its end left off)
    let body: Vec<u32> = native.code.chunks(4).map(|w| u32::from_le_bytes(w.try_into().expect("a word"))).collect();
    let two = native_of(&body[3..body.len() - 1], true, 128);
    let two_p = ir::build(&two.code, two.wave64, two.vgprs).expect("ir::build");
    let two_on = ladder(&two, &two_p, [0; 16]).map(|s| s.dxil).map_err(|e| e.to_string());
    super::SAFE_SINGLE_WAVE_FOR_TESTS.set(Some(false));
    let two_off = ladder(&two, &two_p, [0; 16]).map(|s| s.dxil).map_err(|e| e.to_string());
    super::SAFE_SINGLE_WAVE_FOR_TESTS.set(None);
    let shader = safe.expect("the wave-wide form");
    assert_ne!(shader.dxil, before.dxil, "the forward branch is taken wave-wide");
    assert!(no_wave32(&refused), "{:?}", refused.err());
    assert_eq!(two_on, two_off, "a group of two console waves comes out as before");
    assert_eq!(super::switched_form(), None);
    super::SAFE_SINGLE_WAVE_FOR_TESTS.set(Some(true));
    ladder(&native, &p, [0; 16]).expect("the wave-wide form");
    super::SAFE_SINGLE_WAVE_FOR_TESTS.set(None);
    assert_eq!(super::switched_form(), Some("wave-wide forward branches (VICTORY_SAFE_SINGLE_WAVE=1)"));
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // (threads below s0 take the branch; thread t gives bit t >> 1)
    for (below, expected) in [(64u32, u32::MAX), (40, 0x000F_FFFF), (33, 0x0001_FFFF), (10, 0x1F), (1, 1)] {
        let Some(got) = dispatched(&shader, &[below, 0]) else { return };
        assert_eq!(got, expected, "{below} threads in the branch");
    }
    eprintln!("ran on the hardware device: the OR of both halves in every case");
}

/// Tile compute shader LDS pattern: thread `s0` alone stores the tile's starting maximum (0,
/// dword 0) and minimum (-1, dword 1), then every thread `ds_max_u32`s and `ds_min_u32`s its
/// key (its index + 5) in and reads both back; the minimum goes to dword 0 of the UAV.
/// `max_start` replaces the 0; `stray` adds a dynamic-address write; `atomics: false` omits
/// the atomics. A console of 32-lane waves, 32 threads (one host wave: [`lower::lds_start`],
/// which is for a console wave run as two, does not apply).
fn tile_min_max(max_start: u32, stray: bool, atomics: bool) -> NativeProgram {
    let mut body = vec![
        0xBE8C_037E, // s_mov_b32 s12, exec_lo
        0x7DA4_0000, // v_cmpx_eq_u32 exec_lo, s0, v0
        0x7E06_02FF,
        max_start,   // v_mov_b32 v3, max_start
        0x7E08_02C1, // v_mov_b32 v4, -1
        0x7E0A_0280, // v_mov_b32 v5, 0
        0xD838_0100,
        0x0004_0305, // ds_write2_b32 v5, v3, v4 offset1:1
        0xBEFE_030C, // s_mov_b32 exec_lo, s12
        0x7E0A_0280, // v_mov_b32 v5, 0
        0x4A10_0085, // v_add_nc_u32 v8, 5, v0: the key
    ];
    if stray {
        body.extend([0xD834_0000, 0x0000_0000]); // ds_write_b32 v0, v0
    }
    if atomics {
        body.extend([
            0xD81C_0004,
            0x0000_0805, // ds_min_u32 v5, v8 offset:4
            0xD820_0000,
            0x0000_0805, // ds_max_u32 v5, v8
        ]);
    }
    body.extend([0xD8DC_0100, 0x0600_0005]); // ds_read2_b32 v[6:7], v5 offset1:1
    body.extend([
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16 | 7 << 8, // buffer_store_dword v7, off, s[8:11], 0
    ]);
    let mut program = native_of(&body, false, 32);
    if let StageIo::Cs(cs) = &mut program.io {
        cs.rsrc2 |= 1 << 15;
    }
    program
}

/// `VICTORY_LDS_INIT_HOIST=1` (VIctory-NVIDIA PR #35): the constants a program starts its
/// accumulators with are stored by every thread first thing. On the card, a group whose
/// setting-up thread does not run still gets the minimum of its keys.
#[test]
fn accumulator_inits_are_hoisted_to_the_start() {
    let hoists = |program: NativeProgram| {
        let p = crate::spill::build(&program).unwrap();
        lower::lds_init_hoists(&p, 128)
    };
    assert_eq!(hoists(tile_min_max(0, false, true)), [(0, 0), (1, u32::MAX)]);
    // A start value that is not the maximum's identity stays unhoisted.
    assert_eq!(hoists(tile_min_max(5, false, true)), [(1, u32::MAX)]);
    // Plain stores without atomics are not accumulators.
    assert_eq!(hoists(tile_min_max(0, false, false)), []);
    // Any dynamic-address write prevents hoisting.
    assert_eq!(hoists(tile_min_max(0, true, true)), []);
    // The shader still lowers and passes DXIL validation, with the switch and without.
    let program = tile_min_max(0, false, true);
    let p = crate::spill::build(&program).unwrap();
    let lowered_as = |hoist: bool| {
        let was = lower::TEST_LDS_INIT_HOIST.replace(Some(hoist));
        let shader = lowered(&program, &p, &HashSet::new()).expect("lower");
        lower::TEST_LDS_INIT_HOIST.set(was);
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut dxil = shader.dxil.clone();
            v.validate(&mut dxil).unwrap();
        }
        shader
    };
    let (off, on) = (lowered_as(false), lowered_as(true));
    assert_ne!(off.dxil, on.dxil, "the stores at the start are there with the switch only");
    // (s0: the thread that sets the accumulators up; 32: none does)
    for s0 in [0u32, 7, 32] {
        let Some(got) = dispatched(&on, &[s0, 0]) else { return };
        assert_eq!(got, 5, "the least key, set up by thread {s0}");
    }
    if let Some(got) = dispatched(&off, &[32, 0]) {
        eprintln!("ran on the hardware device: without the switch, a group nobody sets up reads {got:#x} for its least key 5");
    }
    eprintln!("ran on the hardware device: the least key in every case");
}

/// `VICTORY_WAVE_FOLDED=1` (VIctory-NVIDIA PR #1504) through the whole translation: a program
/// every other form refuses, and one only the approximate form translates, come out folded
/// (two console lanes per host lane) and give the console's results on the card; without
/// the switch both come out as before.
#[test]
fn stuck_programs_are_folded_when_asked_to() {
    let looped = exchange_loop_in_a_branch();
    let p = ir::build(&looped.code, looped.wave64, looped.vgprs).expect("ir::build");
    let or = program(0xBF84_0000);
    let q = ir::build(&or.code, or.wave64, or.vgprs).expect("ir::build");
    crate::fold::ENABLED_FOR_TESTS.set(Some(false));
    let refused = ladder(&looped, &p, [0; 16]);
    let approximate = ladder(&or, &q, [0; 16]).expect("the approximate form");
    crate::fold::ENABLED_FOR_TESTS.set(Some(true));
    let folded_loop = ladder(&looped, &p, [0; 16]);
    let folded_or = ladder(&or, &q, [0; 16]);
    assert_eq!(super::switched_form(), Some("folded (VICTORY_WAVE_FOLDED=1)"));
    crate::fold::ENABLED_FOR_TESTS.set(None);
    assert!(no_wave32(&refused), "{:?}", refused.err());
    let (folded_loop, folded_or) = (folded_loop.expect("folded"), folded_or.expect("folded"));
    assert_ne!(folded_or.dxil, approximate.dxil);
    for shader in [&folded_loop, &folded_or] {
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
    }
    for (s0, s1) in [(0u32, 7u32), (5, 1000), (20, 0xFFFF_FF00), (32, 3)] {
        let Some(out) = dispatched_words(&folded_loop, &[s0, s1], 64) else { return };
        assert_eq!(&out[..], &exchange_loop_console(s0, s1)[..], "s0 = {s0}, s1 = {s1:#x}");
    }
    for (below, expected) in [(64u32, u32::MAX), (40, 0x000F_FFFF), (33, 0x0001_FFFF), (10, 0x1F), (1, 1)] {
        let Some(got) = dispatched(&folded_or, &[below, 0]) else { return };
        assert_eq!(got, expected, "{below} threads in the branch");
    }
    eprintln!("ran on the hardware device: the exchange loop and the wave OR, folded, as the console runs them");
}

/// Spilled 64-thread wave64 compute program dispatched with a thread count
/// (`USER_DISPATCH_THREADS_X`): saves EXEC with `s_or_saveexec_b64`, zeroes
/// inactive lanes with `v_cndmask_b32`, runs a 64-lane DPP + readlane prefix
/// sum and reads lane 63's wave total, then restores EXEC across a block
/// boundary (so `v_cndmask_b32` lowers directly rather than collapsing into a
/// single-block whole-wave section) and stores `(prefix, total)` per active
/// lane. On 32-lane hosts, threads past the count stay live under
/// `partial_active` for the two-wave exchange, so `v_cndmask_b32` must
/// intersect saved EXEC with `partial_active` or lanes `>= count` pollute the
/// wave total (VIctory-NVIDIA PR #2059).
#[test]
fn cndmask_saved_exec_respects_dispatch_x_partial_active() {
    let dpp_row_shr = |shift: u32| -> [u32; 2] {
        [
            0x4A0A_0AFA, // v_add_nc_u32_dpp v5, v5, v5 ...
            0xFF08_0005 | ((0x110 + shift) << 8), // row_shr:shift row_mask:0xf bank_mask:0xf bound_ctrl:1
        ]
    };
    let mut words = vec![
        // The spilled table's descriptor-table offset (user data 16) from s[0:1] + 0.
        0x8703_FF01,
        0x0000_00FF, // s_and_b32 s3, s1, 0xff
        0xBE82_0300, // s_mov_b32 s2, s0
        0x3D << 26 | 4 << 6 | 1,
        125 << 25,   // s_load_dword s4, s[2:3], 0
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25,   // s_load_dwordx4 s[8:11], s[4:5], 0
        // Each lane starts with lane + 1 (1..=64).
        0x4A0A_0081, // v_add_nc_u32 v5, 1, v0
        // Enable all 64 lanes, saving entry EXEC in s[12:13], then zero inactive lanes.
        0xBE8C_25C1, // s_or_saveexec_b64 s[12:13], -1
        0xD501_0005,
        0x80 | (261 << 9) | (12 << 18), // v_cndmask_b32 v5, 0, v5, s[12:13]
    ];
    // 16-lane row inclusive prefix sum via DPP.
    for shift in [1u32, 2, 4, 8] {
        words.extend_from_slice(&dpp_row_shr(shift));
    }
    // Propagate row totals across rows 1, 2, and 3, then read lane 63's total.
    words.extend_from_slice(&[
        0xD760_0006,
        261 | ((128 + 15) << 9), // v_readlane_b32 s6, v5, 15
        0xBE8E_03FF,
        0xFFFF_0000, // s_mov_b32 s14, 0xffff0000
        0xBE8F_0380, // s_mov_b32 s15, 0
        0xD501_0006,
        0x80 | (6 << 9) | (14 << 18), // v_cndmask_b32 v6, 0, s6, s[14:15]
        0x4A0A_0B06,                  // v_add_nc_u32 v5, v6, v5
        0xD760_0006,
        261 | ((128 + 31) << 9), // v_readlane_b32 s6, v5, 31
        0xBE8E_0380, // s_mov_b32 s14, 0
        0xBE8F_03FF,
        0x0000_FFFF, // s_mov_b32 s15, 0x0000ffff
        0xD501_0006,
        0x80 | (6 << 9) | (14 << 18), // v_cndmask_b32 v6, 0, s6, s[14:15]
        0x4A0A_0B06,                  // v_add_nc_u32 v5, v6, v5
        0xD760_0006,
        261 | ((128 + 47) << 9), // v_readlane_b32 s6, v5, 47
        0xBE8E_0380, // s_mov_b32 s14, 0
        0xBE8F_03FF,
        0xFFFF_0000, // s_mov_b32 s15, 0xffff0000
        0xD501_0006,
        0x80 | (6 << 9) | (14 << 18), // v_cndmask_b32 v6, 0, s6, s[14:15]
        0x4A0A_0B06,                  // v_add_nc_u32 v5, v6, v5
        0xD760_0007,
        261 | ((128 + 63) << 9), // v_readlane_b32 s7, v5, 63
        // Restore EXEC in a separate basic block so `v_cndmask_b32` lowers directly.
        0xBF82_0000, // s_branch +0
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
        0x3402_0083, // v_lshlrev_b32 v1, 3, v0 (8 bytes a lane)
        0x7E04_0305, // v_mov_b32 v2, v5 (inclusive prefix sum)
        0x7E06_0207, // v_mov_b32 v3, s7 (wave total from lane 63)
        0x38 << 26 | 0x1D << 18 | 1 << 12,
        0x80 << 24 | 2 << 16 | 2 << 8 | 1, // buffer_store_dwordx2 v[2:3], v1, s[8:11], 0 offen
        S_ENDPGM,
    ]);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 16,
            slot: 0,
        }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 16,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 2 << 1, // s[0:1]: the spilled table's pointer
            threads: [64, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    assert!(crate::spill::is_spilled(&native));
    let p = crate::spill::build(&native).expect("spill::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let counts = RootType::Other(super::USER_DISPATCH_THREADS_X);
    // (Upstream runs the 64-lane form too. There the threads past the count leave at entry, and
    // the read of lane 63 is of a lane that has returned: undefined on a host, garbage on the
    // Radeon these tests run on, with or without this fix. `fixed` false: the way back,
    // `VICTORY_TRANSLATOR_NOT=launched-masks`, where the threads past the count are summed.)
    for (host_wave, fixed) in [(32u32, true), (32, false)] {
        let was = lower::TEST_HOST_WAVE.replace(Some(host_wave));
        if !fixed {
            super::FIXES_OFF_FOR_TESTS.with_borrow_mut(|off| off.push("launched-masks"));
        }
        let lowered = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        });
        lower::TEST_HOST_WAVE.set(was);
        super::FIXES_OFF_FOR_TESTS.with_borrow_mut(Vec::clear);
        let lowered = lowered.unwrap_or_else(|e| panic!("lower (waves of {host_wave}): {e}"));
        assert!(
            lowered.user_data.iter().any(|u| u.root == counts && u.dword == 64),
            "waves of {host_wave}: the program does not take the thread count of x"
        );
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: lowered.dxil,
            user_data: lowered.user_data,
            samplers: lowered.samplers,
            static_samplers: Vec::new(),
            root_cbvs: lowered.root_cbvs,
            root_srvs: lowered.root_srvs,
            root_uavs: lowered.root_uavs,
            root_indexed_views: res.root_indexed_views.clone(),
            top_levels: Vec::new(),
        };
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy)
                .unwrap_or_else(|e| panic!("DXIL validation failed (waves of {host_wave}): {e}"));
        }
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let Ok(host) = Host::new(warp) else { continue };
            let Ok((root, pso)) = host.compute_pipeline(&shader) else {
                eprintln!("{label} does not take the waves-of-{host_wave} form; not run");
                continue;
            };
            for (count, active) in [(5u32, 5usize), (37, 37), (0, 64)] {
                let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                for u in shader.user_data.iter().filter(|u| u.root == counts && u.dword == 64) {
                    ud[u.index as usize] = count;
                }
                let out = host
                    .dispatch(
                        &root,
                        &pso,
                        &Dispatch {
                            roots: vec![(0, Root::Constants(ud))],
                            views: &[View::RawUav(128)],
                            samplers: &[],
                            groups: [1, 1, 1],
                        },
                    )
                    .unwrap_or_else(|e| {
                        panic!("dispatch failed ({label}, waves of {host_wave}, count {count}): {e}")
                    });
                let total = if fixed { (active * (active + 1) / 2) as u32 } else { 64 * 65 / 2 };
                for lane in 0..64 {
                    let got = (out[0][lane * 2], out[0][lane * 2 + 1]);
                    let expected = if lane < active {
                        (((lane + 1) * (lane + 2) / 2) as u32, total)
                    } else {
                        (0, 0)
                    };
                    assert_eq!(
                        got, expected,
                        "{label}, waves of {host_wave}, fixed {fixed}, count {count}, lane {lane}"
                    );
                }
            }
        }
    }
}

/// Synthetic fixed-lane broadcast into one UAV dword per thread.
/// Every source is a nonzero base plus the thread index, not a uniform value.
fn nv05d1_lane_read_program(
    wave64: bool,
    threads: u32,
    lane: u32,
    whole_wave: bool,
) -> NativeProgram {
    let mov = |dst: u32, src: u32| {
        0x7E00_0200 | dst << 17 | src
    };

    let mut body = vec![
        0x4A0E_00FF, 0x1234_0000, // v_add_nc_u32 v7, 0x12340000, v0
    ];

    if whole_wave {
        body.push(if wave64 {
            0xBE8C_25C1 // s_or_saveexec_b64 s[12:13], -1
        } else {
            0xBE8C_3DC1 // s_or_saveexec_b32 s12, -1
        });
    }

    body.extend([
        0xD760_0006,
        263 | ((128 + lane) << 9),
        // v_readlane_b32 s6, v7, lane
    ]);

    if whole_wave {
        body.push(if wave64 {
            0xBEFE_040C // s_mov_b64 exec, s[12:13]
        } else {
            0xBEFE_030C // s_mov_b32 exec_lo, s12
        });
    }

    body.extend([
        mov(8, 6),   // v_mov_b32 v8, s6
        mov(10, 263), // ordinary vector use of v7
        0x3412_0082, // v_lshlrev_b32 v9, 2, v0
    ]);

    body.extend(buffer_store_uav(8, 9));

    native_of(&body, wave64, threads)
}

#[test]
fn nv05d1_native_readlane_gpu_reference() {
    for (wave64, threads, lane) in [
        (false, 32, 0),
        (false, 32, 15),
        (false, 32, 31),
        (true, 64, 0),
        (true, 64, 31),
        (true, 64, 32),
        (true, 64, 63),
    ] {
        let native = nv05d1_lane_read_program(
            wave64, threads, lane, false
        );

        let p = ir::build(
            &native.code,
            native.wave64,
            native.vgprs,
        ).expect("IR");

        assert!(
            p.blocks.iter()
                .flat_map(|b| &b.insts)
                .any(|i| i.name() == "v_readlane_b32"),
            "fixed-lane read must survive IR unspill"
        );

        let shader = lowered_on(
            &native,
            &p,
            &HashSet::new(),
            32,
        ).expect("ordinary lane-read lowering");

        if let Ok(mut validator) = validator::Validator::load(
            validator::Validator::default_path().as_deref()
        ) {
            let mut copy = shader.dxil.clone();
            validator.validate(&mut copy)
                .expect("DXIL validation");
        }

        let got = dispatched_words(
            &shader,
            &[0; 4],
            threads,
        ).expect("NV05D1 requires hardware GPU readback");

        assert_eq!(
            got,
            vec![0x1234_0000 + lane; threads as usize],
            "wave64={wave64}, selected lane={lane}"
        );

        eprintln!(
            "NV05D1_REFERENCE_PASS wave64={wave64} lane={lane}"
        );
    }
}

#[test]
fn nv05d1_whole_wave_readlane_refusal() {
    let mut refused = 0;

    for (wave64, threads, lane) in [
        (false, 32, 0),
        (false, 32, 15),
        (false, 32, 31),
        (true, 64, 0),
        (true, 64, 31),
        (true, 64, 32),
        (true, 64, 63),
    ] {
        let native = nv05d1_lane_read_program(
            wave64, threads, lane, true
        );

        let p = ir::build(
            &native.code,
            native.wave64,
            native.vgprs,
        ).expect("IR");

        let count: usize = (0..p.blocks.len())
            .map(|b| super::wave::sections(&p, b).len())
            .sum();

        assert_eq!(count, 1, "whole-wave section");

        assert!(
            p.blocks.iter()
                .flat_map(|b| &b.insts)
                .any(|i| i.name() == "v_readlane_b32"),
            "fixed-lane read must survive IR unspill"
        );

        match lowered_on(
            &native,
            &p,
            &HashSet::new(),
            32,
        ) {
            Err(error) => {
                assert!(
                    matches!(&error, ShaderError::Unsupported { what, .. }
                        if *what == "a whole-wave section step the simulation does not follow"),
                    "unexpected refusal: {error:?}"
                );
                eprintln!(
                    "NV05D1_REFUSAL wave64={wave64} lane={lane}: {error:?}"
                );
                refused += 1;
            }
            Ok(shader) => {
                let got = dispatched_words(
                    &shader,
                    &[0; 4],
                    threads,
                ).expect("unexpected accepted shader must run");

                panic!(
                    "NV05D1_UNEXPECTED_ACCEPTANCE wave64={wave64} lane={lane}: {got:?}"
                );
            }
        }
    }

    assert_eq!(refused, 7);
}

/// `VICTORY_TRANSLATOR_NOT=lane-sources`: the way back from VIctory-NVIDIA PR #1885. The
/// fixed-lane read above is taken as before it (each lane's own value: wrong, but translated).
#[test]
fn a_fixed_lane_read_in_a_section_is_taken_as_before_when_the_fix_is_turned_off() {
    let native = nv05d1_lane_read_program(false, 32, 15, true);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
    assert!(lowered_on(&native, &p, &HashSet::new(), 32).is_err(), "refused with the fix");
    super::FIXES_OFF_FOR_TESTS.with_borrow_mut(|off| off.push("lane-sources"));
    let before = lowered_on(&native, &p, &HashSet::new(), 32);
    super::FIXES_OFF_FOR_TESTS.with_borrow_mut(Vec::clear);
    assert!(before.is_ok(), "{:?}", before.err());
}

/// The LDS accesses of a program held to its header's size are counted for the program being
/// translated (`lower::lds_clamped`, VIctory-NVIDIA PR #1817): the log line that tells which
/// programs the bounds touch.
#[test]
fn lds_accesses_held_to_the_headers_size_are_counted() {
    let native = lds_at_s1();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let counted = |on: bool| {
        let was = lower::TEST_LDS_BOUNDS.replace(Some(on));
        let n = lower::with_program("0123456789abcdef", || {
            lowered_with_wave(&native, &p, &HashSet::new());
            (lower::lds_clamped(), lower::lds_clamped_mesh())
        });
        lower::TEST_LDS_BOUNDS.set(was);
        n
    };
    // (a write and a read)
    assert_eq!(counted(true), (2, false));
    assert_eq!(counted(false), (0, false));
}

/// A first-lane read, in a block not every lane runs, of the value `body` (five words) leaves
/// in `v5` or `s17`'s source: [`lower::lane_uniform`] decides whether it lowers. `v0` is the
/// thread index, `s16` and `s17` scalars.
fn first_lane_read_after(body: [u32; 5]) -> Vec<u32> {
    let mut words = vec![
        0xBE90_0380, // s_mov_b32 s16, 0
        0xBE91_0380, // s_mov_b32 s17, 0
        0xD760_0004, // v_readlane_b32 s4, v0, 0 (halves exchange)
        0x0001_0100,
        0x7D88_0088, // v_cmp_gt_u32_e32 vcc, 8, v0
        0xBE86_246A, // s_and_saveexec_b64 s[6:7], vcc
        0xBF88_0005, // s_cbranch_execz -> restore exec
    ];
    words.extend_from_slice(&body);
    words.extend_from_slice(&[
        0xBEFE_0406, // s_mov_b64 exec, s[6:7]
        0x8011_0411, // s_add_u32 s17, s17, s4
        0x7E06_0211, // v_mov_b32 v3, s17
        0xD834_0000, // ds_write_b32 v0, v3
        0x0000_0300,
        S_ENDPGM,
    ]);
    words
}

/// What an instruction reads outside its source operands is part of whether its result is one
/// value for the wave (VIctory-NVIDIA PR #2389): a MAC's accumulator and the other side of a
/// swap. With uniform sources and a per-lane accumulator the result was called uniform, and a
/// first-lane read of it took whichever host wave's first lane.
#[test]
fn a_value_from_an_implicit_per_lane_read_is_not_uniform() {
    let mac = first_lane_read_after([
        0x7E0A_0300, // v_mov_b32 v5, v0 (per lane)
        0x7E0C_0210, // v_mov_b32 v6, s16
        0x7E0E_0211, // v_mov_b32 v7, s17
        0x560A_0F06, // v_fmac_f32 v5, v6, v7
        0x7E22_0505, // v_readfirstlane_b32 s17, v5
    ]);
    let swap = first_lane_read_after([
        0x7E0A_0300, // v_mov_b32 v5, v0 (per lane)
        0x7E0C_0210, // v_mov_b32 v6, s16
        0x7E0A_CB06, // v_swap_b32 v5, v6
        0xBF80_0000, // s_nop 0
        0x7E22_0506, // v_readfirstlane_b32 s17, v6
    ]);
    // (the same with uniform values only: lowers, so the refusals above are of the per-lane read)
    let plain = first_lane_read_after([
        0x7E0A_0210, // v_mov_b32 v5, s16
        0x7E0C_0210, // v_mov_b32 v6, s16
        0x7E0E_0211, // v_mov_b32 v7, s17
        0x560A_0F06, // v_fmac_f32 v5, v6, v7
        0x7E22_0505, // v_readfirstlane_b32 s17, v5
    ]);
    type Form = fn(&[u32], u32) -> Result<lower::Lowered, ShaderError>;
    let forms: [(&str, Form); 2] = [("as before #403", lower_wave64_on_32), ("the builder's", lower_spilled_wave64_on_32)];
    let mut wrong = Vec::new();
    for (form, lowered) in forms {
        if let Err(e) = lowered(&plain, 128) {
            panic!("{form}: a MAC of uniform values is uniform, got: {e}");
        }
        for (what, words) in [("v_fmac_f32", &mac), ("v_swap_b32", &swap)] {
            match lowered(words, 128) {
                Ok(_) => wrong.push(format!("{form}: {what} with a per-lane implicit read was called uniform")),
                Err(e) => {
                    let err = e.to_string();
                    assert!(err.contains("a first-lane read where not every lane runs"), "{form}: {what}: {err}");
                }
            }
            // The way back (`VICTORY_TRANSLATOR_NOT=uniform-implicit`): called uniform, as before.
            super::FIXES_OFF_FOR_TESTS.with_borrow_mut(|off| off.push("uniform-implicit"));
            let before = lowered(words, 128);
            super::FIXES_OFF_FOR_TESTS.with_borrow_mut(Vec::clear);
            assert!(before.is_ok(), "{form}: {what} with the fix turned off: {:?}", before.err());
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// With `VICTORY_WAVE_FOLDED=1`, the folded form comes after the exact forms that keep a
/// program as it is, and last of all for a program whose folded code would need more
/// registers than machine words can name (VIctory-NVIDIA PR #2261; before, the folded form
/// came first for every program the first lowering left stuck. Upstream's own test programs
/// are not stuck in this tree, so the ones of the tests above stand in).
#[test]
fn the_folded_form_comes_after_the_exact_forms_and_last_past_255_registers() {
    let with_fold = |on: bool, native: &NativeProgram| {
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        crate::fold::ENABLED_FOR_TESTS.set(Some(on));
        let out = ladder(native, &p, [0; 16]);
        let form = super::switched_form();
        crate::fold::ENABLED_FOR_TESTS.set(None);
        (out, form)
    };
    const FOLDED: Option<&str> = Some("folded (VICTORY_WAVE_FOLDED=1)");
    // An exact form translates it (its skip left out): that form, with the switch too.
    let skip = exchange_loop_in_a_skip();
    let (exact, _) = with_fold(false, &skip);
    let (asked, form) = with_fold(true, &skip);
    assert_eq!(form, None, "an exact form was there");
    assert_eq!(asked.expect("with the switch").dxil, exact.expect("an exact form").dxil);
    // Only the approximate form translates it: folded while its registers fit...
    let or = program(0xBF84_0000);
    let (approximate, _) = with_fold(false, &or);
    let approximate = approximate.expect("the approximate form").dxil;
    let (folded, form) = with_fold(true, &or);
    assert_eq!(form, FOLDED);
    assert_ne!(folded.expect("folded").dxil, approximate);
    // ... and left in the approximate form past them.
    let mut big = program(0xBF84_0000);
    big.vgprs = 129;
    let (big_before, _) = with_fold(false, &big);
    let (big_asked, form) = with_fold(true, &big);
    assert_eq!(form, None, "129 console registers: the approximate form first");
    assert_eq!(big_asked.expect("with the switch").dxil, big_before.expect("the approximate form").dxil);
    // No other form translates it: folded, past the registers too.
    let mut looped = exchange_loop_in_a_branch();
    looped.vgprs = 129;
    let (refused, _) = with_fold(false, &looped);
    assert!(no_wave32(&refused), "{:?}", refused.err());
    let (folded, form) = with_fold(true, &looped);
    assert_eq!(form, FOLDED);
    folded.expect("folded as the last form");
}
