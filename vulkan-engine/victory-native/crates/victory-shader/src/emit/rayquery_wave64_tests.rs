//! Port of aleksesipenko/VIctory-RTX `rayquery_paired_tests.rs` (6bfcaee, #854; GPL-3.0) to this
//! tree's form of a console wave64 program on a 32-lane host. VIctory-RTX runs such a program
//! "paired" (one host wave of 32 per console wave, each thread two console lanes n and n + 32, so
//! one thread needs two ray queries that must never be shared). Here each console lane is a host
//! thread of its own (the group keeps its 64 threads, two host waves of 32 that exchange through
//! LDS where a lane mask is read as data), so each lane's query is that thread's own. The test
//! checks exactly that on the card: a recognized loop is injected at the matcher/lowerer boundary
//! (so it runs without game assets), the surrounding guest program (EXEC compare, descriptor
//! loads, stores, both dwords of VCC as data) is lowered as a wave64 program for a 32-lane host,
//! and every result word of all 64 lanes is compared, with rays, instance masks, tMin, flags and
//! hits that differ between the two halves and inactive lanes in both.
//!
//! Here (the Linux fork): the top level is bound as root SRV `t251, space1`, not read from
//! the guest's heap slot (`Bindings::Guest`); there is no D3D12 debug layer under
//! vkd3d-proton, so the card test runs in this process, one at a time with the other card
//! tests, and runs where the host has waves of 32 lanes among its sizes (upstream: where 32
//! is its widest).
use super::*;
use crate::emit::{
    host::Host,
    rayquery_tests::{Bindings, InstanceSpec, TriangleGeom, run_scene},
    validator::Validator,
};
use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use crate::{io, ir, resource, structure};
use lift::{RayOutputBinding, RayTemplate};
use windows::Win32::Graphics::Direct3D12::D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE;

/// A wave64 compute program of `threads` threads: root constants in s0..s3, the descriptor
/// table in s4 (a raw UAV at its slot 0, the TLAS at slot 1), s[8:11] the UAV, then `body`.
fn native(body: &[u32], threads: u32) -> NativeProgram {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
    ];
    words.extend_from_slice(body);
    words.push(0xBF81_0000); // s_endpgm
    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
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

/// The guest program of VIctory-RTX's fixture (`wide`: with an EXECZ skip around a real guest
/// intersection, taken wave-wide), its matched region, and the parts to lower it from.
/// `looped`: a guest loop after the trace whose closing branch each host wave takes together
/// (the WAVE-LOOPS form, `structure_wide_host`), as in the title's wave64 trace programs.
struct Fixture {
    native: NativeProgram,
    p: ir::Program,
    st: structure::Structured,
    io: io::Io,
    res: resource::Resources,
}

fn fixture(wide: bool, looped: bool) -> Fixture {
    let mov = |dst: u32, src: u32| 0x7e00_0200 | dst << 17 | src;
    let cvt = |dst: u32, src: u32| 0x7e00_0c00 | dst << 17 | (256 + src);
    let op = |op: u32, dst: u32, a: u32, b: u32| op << 25 | dst << 17 | b << 9 | a;
    let mut code = vec![
        // s_load_dwordx4 s[12:15], s[4:5], 32 (the second heap slot).
        0x3d << 26 | 2 << 18 | 12 << 6 | 2,
        125 << 25 | 32,
        cvt(1, 0),
        op(3, 1, 255, 1),
        0.25f32.to_bits(),   // origin.x = lane + .25
        op(0x16, 2, 133, 0), // half = lane >> 5
        op(0x1b, 3, 135, 0), // lane & 7
        mov(4, 129),
        op(0x1a, 4, 258, 4), // inclusion mask = 1 << half
        cvt(5, 2),
        op(3, 5, 242, 5), // direction.z = float(half) + 1
        cvt(6, 2),
        op(8, 6, 240, 6), // tMin = float(half) * .5
        op(0x1b, 7, 131, 0),
        cvt(7, 7),
        op(3, 7, 255, 7),
        1.25f32.to_bits(), // keep hits off the tMax boundary
        op(0x1b, 8, 132, 0),
        op(0x1a, 8, 134, 8),                          // flags = (lane & 4) << 6
        0x7c00_0000 | 0xc5 << 17 | 3 << 9 | 258,      // v_cmp_ne_u32 vcc, v2, v3
        0xbe90_246a,                                  // s_and_saveexec_b64 s[16:17], vcc
        if wide { 0xbf88_000a } else { 0xbf82_0000 }, // EXECZ skips the trace for the whole wave
    ];
    if wide {
        code.extend([0xf19c_9f07, 0x0003_0801, 0x0504_0302, 0x0908_0706, 0x000c_0b0a]);
    }
    for reg in 1..=4 {
        code.push(mov(reg, 128));
    } // trace live-outs
    code.push(0xbf82_0000); // trace -> readback
    code.push(0xbefe_0410); // restore EXEC so every launched lane reads its result
    for reg in 5..=7 {
        code.push(mov(reg, 128));
    } // post-loop metadata loads
    code.extend([mov(8, 106), mov(9, 107)]); // materialize both dwords of VCC
    code.push(op(0x1a, 15, 134, 0)); // lane's 64-byte row
    for reg in 0..=9 {
        code.extend([0xe070_1000 | (4 * reg), 0x8002_0000 | reg << 8 | 15]);
    }
    if looped {
        code.extend([
            op(0x1b, 10, 131, 0),                   // v10 = lane & 3
            0xbe92_047e,                            // s_mov_b64 s[18:19], exec
            op(0x25, 10, 193, 10),                  // loop: v10 -= 1
            0x7c00_0000 | 0x84 << 17 | 10 << 9 | 129, // v_cmp_gt_i32 vcc, 1, v10
            0x8afe_6a7e,                            // s_andn2_b64 exec, exec, vcc
            0xbf89_fffc,                            // s_cbranch_execnz loop
            0xbefe_0412,                            // s_mov_b64 exec, s[18:19]
            0xe070_1000 | 40,
            0x8002_0000 | 10 << 8 | 15, // word 10: the loop's result
        ]);
    }
    let native = native(&code, 64);
    let p = ir::build(&native.code, true, native.vgprs).unwrap();
    assert_eq!(p.blocks.len(), if looped { 5 } else { 3 });
    let st = if wide {
        structure::structure_wide(&p, &HashSet::from([0]))
    } else if looped {
        structure::structure_wide_host(&p, &HashSet::new(), &HashSet::from([3]))
    } else {
        structure::structure(&p)
    }
    .unwrap();
    let io = io::raise(&p, &native).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    Fixture {
        native,
        p,
        st,
        io,
        res,
    }
}

impl Fixture {
    fn parts(&self) -> Parts<'_> {
        Parts {
            native: &self.native,
            p: &self.p,
            st: &self.st,
            io: &self.io,
            res: &self.res,
            inputs: vec![],
            outputs: vec![],
            prims: vec![],
            mesh_stride: 0,
        }
    }

    /// The region the matcher would hand over: block 1 is the traversal.
    fn region(&self) -> RayLoop {
        let p = &self.p;
        let written = |block: usize, reg| p.blocks[block].insts.iter().rev().find_map(|i| i.write(reg)).unwrap();
        let pre = |r| RayInput::Val(written(0, Reg::V(r)));
        let tmax = written(0, Reg::V(7));
        let tlas = p.blocks[0].insts.iter().position(|i| i.write(Reg::S(12)).is_some()).unwrap();
        let meta = [
            RayMetaKind::InstanceId,
            RayMetaKind::GeometryIndexShl8,
            RayMetaKind::PrimitiveIndex,
        ];
        let outputs = [
            RayOutput::CommittedStatusTriNode,
            RayOutput::CommittedRayT,
            RayOutput::CommittedBary(0),
            RayOutput::CommittedBary(1),
        ];
        RayLoop {
            rq_group: 0,
            entry_block: 1,
            exit_pred: 1,
            exit_block: 2,
            skipped_blocks: vec![],
            template: RayTemplate::Bvh64,
            kind: RayLoopKind::OpaqueOnly,
            tlas_load: (0, tlas),
            active_ray_mask: None,
            origin: [pre(1), RayInput::Const(0.25f32.to_bits()), RayInput::Const(0)],
            dir: [RayInput::Const(0), RayInput::Const(0), pre(5)],
            t_min: Some(pre(6)),
            t_max: pre(7),
            instance_mask: pre(4),
            ray_flags: pre(8),
            outputs: outputs
                .into_iter()
                .enumerate()
                .map(|(i, output)| RayOutputBinding {
                    value: written(1, Reg::V(1 + i as u16)),
                    output,
                    fallback: (output == RayOutput::CommittedRayT).then_some(tmax),
                })
                .collect(),
            completed_timeouts: vec![],
            stack_stores: vec![],
            dead_exit_masks: vec![],
            shared_entry: None,
            committed_meta_loads: meta.into_iter().enumerate().map(|(i, kind)| ((2, i + 1), kind)).collect(),
        }
    }
}

/// The fixture lowered for a host of 32-lane waves: (DXIL, root constants, its wave size).
fn lowered(looped: bool) -> (Vec<u8>, usize, Option<u32>) {
    let f = fixture(false, looped);
    let parts = f.parts();
    // The production admission rule for a matched region (no counted dispatch: this tree never
    // counts the threads of a console wave run as two host waves).
    let plan = LiftPlan::admit(&parts, vec![f.region()], false);
    assert_eq!(plan.entries.len(), 1, "a wave64 region with plain EXEC is admitted");
    let bad = HashMap::new();
    let was = TEST_HOST_WAVE.replace(Some(32));
    let result = Lower::new(&parts, &bad, &plan).run(false);
    TEST_HOST_WAVE.set(was);
    let lowered = match result {
        Ok(l) => l,
        Err(Stop::Fail(e)) => panic!("wave64 lowering: {e}"),
        Err(Stop::Retry(v, w)) => panic!("wave64 lowering: {v:?}: {w}"),
    };
    // (the top level, and no other root view)
    assert_eq!(lowered.root_srvs, [crate::emit::SLOT_TLAS_0]);
    assert_eq!(lowered.top_levels.len(), 1);
    assert!(lowered.root_uavs.is_empty());
    let n = lowered.user_data.iter().map(|d| d.index + 1).max().unwrap_or(0) as usize;
    (lowered.dxil, n, lowered.wave_size)
}

#[test]
fn wave64_lift_is_admitted_and_lowers_for_32_lane_hosts() {
    let (mut dxil, _, wave) = lowered(false);
    // Two host waves of 32 for the console wave (not a 64-lane host wave).
    assert_ne!(wave, Some(64), "a console wave64 program must not need 64-lane host waves");
    if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
        v.validate(&mut dxil).unwrap();
    }
}

/// `emit` with hardware ray tracing on, for a program with a ray-tracing node test in which
/// the recognizer finds no traversal loop (the fixture's one guest intersection is no loop):
/// it goes the lift's way (`emit_lifted`, `lower_rt`) and comes out as with the switch off,
/// byte for byte. So does a program without node tests, which does not go that way at all.
/// A program in a form with the lift off (`without_rt`) is not selected.
#[test]
fn a_program_the_recognizer_leaves_is_translated_as_without_the_switch() {
    let container = crate::dxbc::Container {
        bytes: b"a container of no title",
        digest: [0; 16],
        version: (1, 0),
        parts: Vec::new(),
    };
    for wide in [true, false] {
        let f = fixture(wide, false);
        assert_eq!(f.res.bvh.is_empty(), !wide, "only the wide fixture has a node test");
        // (the fixture's structure with its wave-wide branch is not what `emit` is given)
        let st = structure::structure(&f.p).unwrap();
        let res = resource::track(&f.p, &f.native.layout, f.native.stage, Some(&st)).unwrap();
        let translate = |on: bool| {
            let wave = TEST_HOST_WAVE.replace(Some(32));
            let was = crate::emit::NATIVE_RT_FOR_TESTS.replace(Some(on));
            let selected = crate::emit::rt_selected(&container);
            let r = crate::emit::emit(&container, &f.native, &f.p, &st, &f.io, &res);
            crate::emit::NATIVE_RT_FOR_TESTS.set(was);
            TEST_HOST_WAVE.set(wave);
            (selected, r)
        };
        let (off, on) = (translate(false), translate(true));
        assert!(!off.0 && on.0, "the switch selects the program");
        assert_eq!(on.1, off.1, "wide {wide}");
        let shader = on.1.unwrap_or_else(|e| panic!("wide {wide}: {e}"));
        assert!(!crate::emit::uses_ray_queries(&shader));
    }
    let was = crate::emit::NATIVE_RT_FOR_TESTS.replace(Some(true));
    assert!(crate::emit::rt_selected(&container));
    assert!(!crate::emit::without_rt(|| crate::emit::rt_selected(&container)));
    assert!(crate::emit::rt_selected(&container));
    crate::emit::NATIVE_RT_FOR_TESTS.set(was);
}

/// The text the shader cache's key takes from `emit::chosen_forms` holds nothing of hardware
/// ray tracing while it is off, and nothing more while it is on with the lift's own switches
/// at their defaults (the switch itself is in the key by its own piece, in `victory-gpu`).
#[test]
fn the_lifts_switches_join_the_cache_key_only_while_ray_tracing_is_on() {
    const NAMES: [&str; 5] = [
        "VICTORY_NATIVE_RT_ANYHIT",
        "VICTORY_NATIVE_RT_TWO_PASS",
        "VICTORY_NATIVE_RT_FBT_TWOPASS",
        "VICTORY_NATIVE_RT_TLAS",
        "VICTORY_NATIVE_RT_FILTER",
    ];
    let text = |on: bool| {
        let was = crate::emit::NATIVE_RT_FOR_TESTS.replace(Some(on));
        let text = crate::emit::chosen_forms();
        crate::emit::NATIVE_RT_FOR_TESTS.set(was);
        text
    };
    assert!(!text(false).contains("VICTORY_NATIVE_RT"), "{:?}", text(false));
    if NAMES.iter().all(|name| std::env::var_os(name).is_none()) {
        assert_eq!(text(true), text(false));
        assert!(lift::chosen_switches().is_empty());
    }
}

#[test]
fn wave64_lift_refuses_a_wave_wide_branch_around_the_trace() {
    // VIctory-RTX's paired form admits this (its `paired_safe`): every branch is wave-wide
    // there. Here a wave-wide branch outside the region can bring a lane whose EXEC bit is off
    // into the trace's CFG, which this tree's lowering does not keep apart: software traversal.
    let f = fixture(true, false);
    let plan = LiftPlan::admit(&f.parts(), vec![f.region()], false);
    assert!(plan.entries.is_empty());
}

#[test]
fn wave64_lift_admits_a_host_wave_loop_that_encloses_no_trace() {
    // The WAVE-LOOPS form takes the closing branch of a loop after the trace wave-wide per
    // host wave. Its masked lanes stay in that loop, so it may not stop the lift; a loop
    // around the trace would.
    let f = fixture(false, true);
    assert!(f.st.host_wide.contains(&3) && f.st.wide.contains(&3));
    let region = f.region();
    assert!(!encloses_trace(&f.p, 3, std::slice::from_ref(&region)));
    let around = RayLoop {
        entry_block: 3,
        ..f.region()
    };
    assert!(encloses_trace(&f.p, 3, &[around]));
    // (a block on no cycle is never exempt)
    assert!(encloses_trace(&f.p, 0, std::slice::from_ref(&region)));
    let plan = LiftPlan::admit(&f.parts(), vec![region], false);
    assert_eq!(plan.entries.len(), 1);
    let (mut dxil, _, wave) = lowered(true);
    assert_ne!(wave, Some(64));
    if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
        v.validate(&mut dxil).unwrap();
    }
}

/// On the card: passed on the integrated Radeon (RADV, Mesa 26.3.1, with waves of 32 lanes as
/// the translation asks), 2026-11-29. Not run on the RTX 5090 yet, where a structure view in
/// the view heap hung the card; this one binds the top level as a root SRV, the form that
/// passed there, but until someone has run it there it is by hand.
#[test]
#[ignore = "not run on the RTX 5090 yet; passes on RADV. By hand, on a chosen card"]
fn ada_wave64_lift_all_64_lanes() {
    ada_parity("ada_wave64_lift_all_64_lanes", false);
}

/// The same on the card with the WAVE-LOOPS loop after the trace (`fixture(_, true)`): every
/// lane's ray results and the loop's result word. By hand, as the one above.
#[test]
#[ignore = "not run on the RTX 5090 yet. By hand, on a chosen card"]
fn ada_wave64_lift_with_a_host_wave_loop() {
    ada_parity("ada_wave64_lift_with_a_host_wave_loop", true);
}

fn ada_parity(name: &str, looped: bool) {
    let _one = crate::emit::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let host = match Host::new(false) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{name} skipped: no SM 6.6 hardware device ({e})");
            return;
        }
    };
    let mut o5 = windows::Win32::Graphics::Direct3D12::D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: CheckFeatureSupport writes into o5 of the given byte size.
    let tier_ok = unsafe {
        host.device
            .CheckFeatureSupport(
                windows::Win32::Graphics::Direct3D12::D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut o5).cast(),
                size_of_val(&o5) as u32,
            )
            .is_ok()
    } && o5.RaytracingTier.0 >= windows::Win32::Graphics::Direct3D12::D3D12_RAYTRACING_TIER_1_1.0;
    let mut o1 = windows::Win32::Graphics::Direct3D12::D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    // SAFETY: CheckFeatureSupport writes into o1 of the given byte size.
    let lanes = unsafe {
        host.device.CheckFeatureSupport(
            windows::Win32::Graphics::Direct3D12::D3D12_FEATURE_D3D12_OPTIONS1,
            (&raw mut o1).cast(),
            size_of_val(&o1) as u32,
        )
    }
    .map_or(0..=0, |()| o1.WaveLaneCountMin..=o1.WaveLaneCountMax);
    if !tier_ok || !lanes.contains(&32) {
        eprintln!("{name} skipped: no DXR 1.1 hardware adapter with 32-lane waves (tier_ok={tier_ok}, lanes={lanes:?})");
        return;
    }
    let verts = [0, 1].map(|g| {
        (0..16)
            .flat_map(|prim| {
                let x = (prim * 2 + g) as f32;
                let z = (1 + (prim & 3)) as f32;
                [[x, 0., z], [x + 1., 0., z], [x, 1., z]]
            })
            .collect::<Vec<_>>()
    });
    let geoms = verts.each_ref().map(|vertices| TriangleGeom {
        vertices,
        flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
    });
    let instances = [0, 1].map(|h| InstanceSpec {
        transform: [1., 0., 0., h as f32 * 31., 0., 1., 0., 0., 0., 0., 1., h as f32],
        instance_id: [17, 93][h],
        instance_mask: 1 << h,
        contrib: 0,
        flags: 0,
    });
    let (mut dxil, n, wave) = lowered(looped);
    if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
        v.validate(&mut dxil).unwrap();
    }
    // The translation runs as host waves of 32 only if it asks for them.
    assert_eq!(wave, Some(32), "the fixture lowered for a 32-lane host names its wave size");
    // One group of 64 threads: both host waves of the console wave.
    let (words, _) =
        run_scene(&host, &dxil, Bindings::Guest(vec![0; n.max(1)]), &geoms, &instances, 64 * 16).unwrap();
    let active = |lane: usize| lane & 7 != lane >> 5;
    let masks = [0, 1].map(|half| (0..32).fold(0u32, |m, n| m | (u32::from(active(32 * half + n)) << n)));
    let mut hits = [0; 2];
    for lane in 0..64 {
        let half = lane >> 5;
        let x = lane - half * 31;
        let t = ((1 + ((x / 2) & 3)) + half) as f32 / (1 + half) as f32;
        let tmax = 1.25 + (lane & 3) as f32;
        let hit = active(lane) && lane & 4 == 0 && x < 32 && t <= tmax;
        hits[half] += u32::from(hit);
        let uv = if hit { 0.25f32.to_bits() } else { 0 };
        let want = [
            lane as u32,
            u32::from(hit),
            if hit { t } else { tmax }.to_bits(),
            uv,
            uv,
            if hit { [17, 93][half] } else { 0 },
            if hit { (x as u32 & 1) << 8 } else { 0 },
            if hit { x as u32 / 2 } else { 0 },
            masks[0],
            masks[1],
        ];
        assert_eq!(&words[lane * 16..lane * 16 + 10], &want, "console lane {lane}");
        if looped {
            let loop_result = if lane & 3 == 0 { u32::MAX } else { 0 };
            assert_eq!(words[lane * 16 + 10], loop_result, "console lane {lane}: the loop");
        }
    }
    assert!(hits[0] > 0 && hits[1] > 0, "both halves hit: {hits:?}");
    eprintln!("{name}: wave64 parity=64/64 hits={hits:?} VCC={masks:x?} host wave={wave:?}");
}
