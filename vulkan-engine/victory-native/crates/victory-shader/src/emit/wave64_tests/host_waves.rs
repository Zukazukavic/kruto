//! Console wave64 compute programs on a host of 32-lane waves: the fixes taken from foxhound
//! (454ffea, 9f8838b), each behind its switch and off by default here. Every test first shows
//! the fault in the translation as it is without the switch, then the translation with it.

use super::*;

/// One console wave. The lanes from s1 up go round a loop, lane t (t >> 4) + 1 times, adding
/// that count to their sum (which starts at s0 + t) each time; behind the loop every lane adds
/// lane 63's sum (`v_readlane_b32`, which the two host waves exchange) and stores the result
/// to dword t. With `lane_read` unset the program reads no other lane.
fn uneven_loop(lane_read: bool) -> NativeProgram {
    let mut words = vec![
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0x4A04_0000, // v_add_nc_u32 v2, s0, v0: the sum starts at s0 + t
        0x2C0E_0084, // v_lshrrev_b32 v7, 4, v0
        0x4A0E_0E81, // v_add_nc_u32 v7, 1, v7: rounds (t >> 4) + 1
        0x7E0A_0280, // v_mov_b32 v5, 0
        0x7D86_0001, // v_cmp_le_u32 vcc, s1, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc: the lanes from s1 up
        0x4A04_0507, // loop: v_add_nc_u32 v2, v7, v2
        0x4A0A_0A81, // v_add_nc_u32 v5, 1, v5
        0x7DA8_0B07, // v_cmpx_gt_u32 exec, v7, v5: the lanes with rounds left
        0xBF89_FFFC, // s_cbranch_execnz loop
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ];
    if lane_read {
        words.extend([
            0xD760_0007,
            0x0001_7F02, // v_readlane_b32 s7, v2, 63
            0x4A04_0407, // v_add_nc_u32 v2, s7, v2
        ]);
    }
    words.extend([
        0xE070_1000,
        0x8002_0201, // buffer_store_dword v2, v1, s[8:11], 0 offen
    ]);
    native(&words)
}

/// What the console stores for [`uneven_loop`] with the lane read.
fn uneven_loop_console(s0: u32, s1: u32) -> Vec<u32> {
    let sum = |t: u32| {
        let rounds = (t >> 4) + 1;
        s0.wrapping_add(t).wrapping_add(if t >= s1 { rounds * rounds } else { 0 })
    };
    (0..64).map(|t| sum(t).wrapping_add(sum(63))).collect()
}

/// `VICTORY_LOOPS_WAVE=1` (foxhound 454ffea). Without it the loop's closing branch is each
/// lane's own, and the block behind the loop, where the two host waves exchange lane 63's sum,
/// is taken as code the whole wave runs together: true of a host that brings a wave's lanes
/// together behind a loop (the Radeon these tests run on), not of NVIDIA, where the lanes that
/// left early run on as a wave of their own and the exchange sees a part of the host wave.
/// With it each host wave takes that branch together. A program that reads no other lane is
/// not changed, nor is any program while the switch is off.
#[test]
fn a_loop_before_cross_lane_code_is_left_by_each_host_wave_together_when_asked_to() {
    let native = uneven_loop(true);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let latch = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == "s_cbranch_execnz"))
        .expect("the loop's closing branch");
    let behind = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.iter().any(|i| i.name() == "v_readlane_b32"))
        .expect("the lane read");
    // The fault's shape, as the program is translated today: a branch each lane takes for
    // itself closes the loop, the lane read behind it stands in no lane branch's region, and
    // the lowering gives waves of 32 that exchange there.
    let regions = lower::lane_regions(&st).expect("no indirect exit");
    assert!(regions.iter().any(|(d, _)| *d == latch), "the loop is left lane by lane");
    assert!(regions.iter().all(|(_, region)| !region[behind]), "the lane read: code every lane runs");
    assert!(st.wide.is_empty() && st.host_wide.is_empty());
    let (wave, plain) = lowered_with_wave(&native, &p, &HashSet::new());
    assert_eq!(wave, Some(32));
    // ... and the branches the switch has each host wave take together: that one.
    let loops = lower::loop_branches(&p, &st);
    assert_eq!(loops, HashSet::from([latch]));
    let host = structure::structure_wide_host(&p, &HashSet::new(), &loops).expect("structure");
    assert!(host.wide.contains(&latch) && host.host_wide.contains(&latch));
    // (the loop's block is still one the two host waves may run a different number of times)
    assert!(lower::lane_regions(&host).expect("no indirect exit").iter().any(|(d, _)| *d == latch));

    let translated = |on: Option<bool>, native: &NativeProgram, p: &ir::Program| {
        let was = super::super::LOOPS_WAVE_FOR_TESTS.replace(on);
        let shader = ladder(native, p, [0; 16]);
        super::super::LOOPS_WAVE_FOR_TESTS.set(was);
        (shader.expect("translates"), super::super::switched_form())
    };
    let (off, off_form) = translated(Some(false), &native, &p);
    let (on, on_form) = translated(Some(true), &native, &p);
    assert_eq!(off.dxil, plain.dxil, "off: the translation of before");
    assert_eq!(off_form, None);
    assert_ne!(on.dxil, off.dxil, "on: the loop's branch asks the host wave");
    assert!(on_form.is_some_and(|f| f.contains("VICTORY_LOOPS_WAVE")), "{on_form:?}");
    if std::env::var_os("VICTORY_LOOPS_WAVE").is_none() {
        let (unset, unset_form) = translated(None, &native, &p);
        assert_eq!(unset.dxil, off.dxil, "unset is off");
        assert_eq!(unset_form, None);
        assert!(!super::super::chosen_forms().contains("VICTORY_LOOPS_WAVE"));
    }
    // A program that does not depend on the host's waves is left as it is.
    let alone = uneven_loop(false);
    let q = ir::build(&alone.code, alone.wave64, alone.vgprs).expect("ir::build");
    let (alone_off, _) = translated(Some(false), &alone, &q);
    let (alone_on, alone_form) = translated(Some(true), &alone, &q);
    assert_eq!(alone_on.dxil, alone_off.dxil);
    assert_eq!(alone_form, None);
    // On the card, either way: the console's sums (every lane in the loop; the lower host
    // wave's lanes done before the upper one's; no lane of the lower host wave in the loop).
    for (name, shader) in [("off", &off), ("on", &on)] {
        for (s0, s1) in [(0u32, 0u32), (1000, 0), (0xFFFF_FF00, 20), (7, 40), (7, 64)] {
            let Some(out) = dispatched_words(shader, &[s0, s1], 64) else { return };
            assert_eq!(out, uneven_loop_console(s0, s1), "{name}: s0 = {s0:#x}, s1 = {s1}");
        }
    }
    eprintln!("ran on the hardware device: the loop taken lane by lane and by each host wave");
}

/// Lane t goes round a per-lane loop (t >> 4) + 1 times: it writes its sum to LDS and adds
/// that of lane t ^ 63 (in the other host wave of its console wave) with no barrier between.
/// Then `then`, and it adds lane 63's sum. (foxhound 9d1fba5, `lds_loop`.)
fn lds_loop(threads: u32, then: &[u32]) -> NativeProgram {
    let mut words = vec![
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
    ];
    words.extend_from_slice(then);
    words.extend_from_slice(&[
        0xD760_0007,
        0x0001_7F02, // v_readlane_b32 s7, v2, 63
        0x4A04_0407, // v_add_nc_u32 v2, s7, v2
        0xE070_1000,
        0x8002_0201, // buffer_store_dword v2, v1, s[8:11], 0 offen
    ]);
    let mut native = native_of(&words, true, threads);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15; // 512 bytes of LDS
    }
    native
}

/// foxhound PR #16 (9d1fba5), its test: the retry of `VICTORY_LOOPS_WAVE=1` cannot help a
/// separate LDS region behind the loop, and a retry that still asks for 64 lanes must leave
/// the blocks the first lowering named ([`lower::take_needs`]) for [`super::super::widen`],
/// which takes the branch around that region wave-wide. Without that, `widen` found nothing
/// to widen and the program was refused.
#[test]
fn the_host_loop_retry_keeps_the_blocks_that_need_widening() {
    let native = lds_loop(
        64,
        &[
            0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
            0xBE8E_246A, // s_and_saveexec_b64 s[14:15], vcc
            0xBF88_0006, // s_cbranch_execz restore
            0xD834_0000,
            0x0000_0201, // ds_write_b32 v1, v2
            0xD8D8_0000,
            0x0400_0003, // ds_read_b32 v4, v3
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A04_0902, // v_add_nc_u32 v2, v2, v4
            0xBEFE_040E, // restore: s_mov_b64 exec, s[14:15]
        ],
    );
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let bytes = crate::dxbc::build(&[]);
    let c = crate::Container::parse(&bytes).expect("empty container");
    let loops = lower::loop_branches(&p, &st);
    assert_eq!(loops.len(), 1);

    let wave = lower::TEST_HOST_WAVE.replace(Some(32));
    let was = super::super::LOOPS_WAVE_FOR_TESTS.replace(Some(true));
    lower::take_needs();
    let first = super::super::emit_program(&c, &native, &p, &st, &io, &res);
    let needs = lower::take_needs();
    let widened = super::super::widen(&c, &native, &p, false, super::super::WidenMode::All, true);
    super::super::LOOPS_WAVE_FOR_TESTS.set(was);
    lower::TEST_HOST_WAVE.set(wave);

    assert_eq!(first.expect("initial attempt").1, Some(64));
    let branches = lower::branches_around(&st, &needs).expect("widenable branches");
    assert_eq!(branches.len(), 1);
    assert!(!loops.contains(&branches[0]), "the LDS branch after the loop");
    assert_eq!(widened.expect("guest wave-wide retry").1, Some(32));
}

/// The first `dwords` dwords of the UAV after each of several dispatches of `shader`, one
/// after another on one device with one pipeline (a group then finds in its shared memory what
/// the dispatch before it left there); none without a device that takes it.
fn dispatched_in_turn(shader: &HostShader, constants: &[&[u32]], dwords: u32) -> Option<Vec<Vec<u32>>> {
    let _one = crate::emit::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return None;
    };
    let (root, pso) = match host.compute_pipeline(shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program: {e}; not run");
            return None;
        }
    };
    let mut all = Vec::new();
    for c in constants {
        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for u in &shader.user_data {
            if u.root == RootType::Constants {
                ud[u.index as usize] = c.get(u.dword as usize).copied().unwrap_or(0);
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
        all.push(out[0][..dwords as usize].to_vec());
    }
    Some(all)
}

/// [`nearest_live_thread`] with the set-up in two stores (dword 0 = 0, then dword 1 = all
/// ones), of which [`lower::lds_start`] takes the first; in a group of 8 by 8 threads with
/// `plane`, where thread (0, 0) sets up (`both`: tested as x | y; else as x alone, which is
/// eight threads) and a thread's number is x + 8y.
fn nearest_live_thread_two_stores(plane: bool, both: bool) -> NativeProgram {
    let mut words = Vec::new();
    // (the thread's number: v10)
    if plane {
        words.extend([
            0x3414_0283, // v_lshlrev_b32 v10, 3, v1
            0x4A14_010A, // v_add_nc_u32 v10, v10, v0
            0x3812_0300, // v_or_b32 v9, v0, v1
        ]);
    } else {
        words.extend([
            0x7E14_0300, // v_mov_b32 v10, v0
            0x7E12_0300, // v_mov_b32 v9, v0
        ]);
    }
    words.extend([
        0x7D86_1400, // v_cmp_le_u32 vcc, s0, v10
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBE8E_047E, // s_mov_b64 s[14:15], exec
        if plane && both { 0x7DA4_1280 } else { 0x7DA4_0080 }, // v_cmpx_eq_u32 exec, 0, v9 (or v0)
        0x7E0A_0280, // v_mov_b32 v5, 0
        0x7E0C_02C1, // v_mov_b32 v6, -1
        0xD834_0000,
        0x0000_0505, // ds_write_b32 v5, v5
        0xD834_0004,
        0x0000_0605, // ds_write_b32 v5, v6 offset:4
        0xBEFE_040E, // s_mov_b64 exec, s[14:15]
        0x7E0A_0280, // v_mov_b32 v5, 0
        0xD81C_0004,
        0x0000_0A05, // ds_min_u32 v5, v10 offset:4
        0xD8D8_0004,
        0x0700_0005, // ds_read_b32 v7, v5 offset:4
        0x7E00_0307, // v_mov_b32 v0, v7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ]);
    let mut native = native(&words);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15; // 512 bytes of LDS
        if plane {
            cs.threads = [8, 8, 1];
        }
    }
    native
}

/// `VICTORY_LDS_FIRST_INIT=1` (foxhound 454ffea). A group whose first thread is not live does
/// not run the program's set-up of its shared memory and works with what the group before it
/// left. The store at the group's start that this tree has ([`lower::lds_start`]) is of the
/// program's first LDS instruction: of a set-up in two stores it takes the first, and the
/// second dword keeps what was left (shown on the card below: the least of an earlier
/// dispatch). With the switch the first thread stores both whether its lane runs or not.
#[test]
fn a_groups_first_thread_sets_shared_memory_up_whether_it_runs_or_not_when_asked_to() {
    let translated = |on: Option<bool>, native: &NativeProgram| {
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let was = lower::TEST_LDS_FIRST_INIT.replace(on);
        let shader = ladder(native, &p, [0; 16]);
        lower::TEST_LDS_FIRST_INIT.set(was);
        shader.expect("translates")
    };
    let native = nearest_live_thread_two_stores(false, false);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    // (as the tree is: the first store only, the dword the atomic works on is not in it)
    assert_eq!(lower::lds_start(&p), [(0, 0)]);
    let (off, on) = (translated(Some(false), &native), translated(Some(true), &native));
    assert_ne!(on.dxil, off.dxil, "on: the two stores are the first thread's");
    if std::env::var_os("VICTORY_LDS_FIRST_INIT").is_none() {
        assert_eq!(translated(None, &native).dxil, off.dxil, "unset is off");
        assert!(!super::super::chosen_forms().contains("VICTORY_LDS_FIRST_INIT"));
    }
    // A group of 8 by 8: thread (0, 0) is the one whose x | y is 0. A test of x alone is of
    // eight threads, not of the first, and is left as it is.
    let plane = nearest_live_thread_two_stores(true, true);
    assert_ne!(translated(Some(true), &plane).dxil, translated(Some(false), &plane).dxil);
    let column = nearest_live_thread_two_stores(true, false);
    assert_eq!(translated(Some(true), &column).dxil, translated(Some(false), &column).dxil);
    // On the card: the threads from s0 up are live and store the least of their numbers. The
    // dispatches follow one another on one device; the first leaves 0 in the dword.
    let turns: [&[u32]; 7] = [&[0], &[1], &[37], &[63], &[5], &[0], &[9]];
    let want: Vec<Vec<u32>> = turns.iter().map(|c| vec![c[0]]).collect();
    let Some(before) = dispatched_in_turn(&off, &turns, 1) else { return };
    let Some(after) = dispatched_in_turn(&on, &turns, 1) else { return };
    eprintln!("ran on the hardware device: without the switch {before:?}, with it {after:?}");
    assert_eq!(after, want, "with the switch: the least live thread, whatever was left");
    if before == want {
        eprintln!("(this device did not show the fault: its shared memory held nothing lower)");
    }
}

/// `if (t < s0) { x += the wave's OR of t & 3; for (;;) { x += 1; if (some t < s1) { s6 += 1; if
/// (s6 >= s2) break; } } }`, x starting at t + 1 and stored to dword t by every lane (the wave
/// OR is of the lanes below s0: cross-lane code that not every lane runs). The loop finds its
/// end in a block behind an inner `s_cbranch_execz` and is closed by a plain jump: with no
/// lane left it never ends. (The shape foxhound describes in the water's tiled light, its
/// loop over a tile's slices.)
fn loop_that_needs_a_lane() -> NativeProgram {
    let mut words = vec![
        0x3416_0082, // v_lshlrev_b32 v11, 2, v0
        0x4A18_0081, // v_add_nc_u32 v12, 1, v0
        0x360E_0083, // v_and_b32 v7, 3, v0
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0022, // s_cbranch_execz join
    ];
    words.extend_from_slice(&crate::emit::wave::WAVE_OR_V7_TO_S7);
    words.extend([
        0x4A18_1807, // v_add_nc_u32 v12, s7, v12
        0xE070_1000,
        0x8002_0C0B, // buffer_store_dword v12, v11, s[8:11], 0 offen (stored again at the end)
        0xBE86_0380, // s_mov_b32 s6, 0
        0x4A18_1881, // loop: v_add_nc_u32 v12, 1, v12
        0x7D88_0001, // v_cmp_gt_u32 vcc, s1, v0
        0xBE8E_246A, // s_and_saveexec_b64 s[14:15], vcc
        0xBF88_0003, // s_cbranch_execz restore
        0x8106_8106, // s_add_i32 s6, s6, 1
        0xBF09_0206, // s_cmp_ge_u32 s6, s2
        0xBF85_0002, // s_cbranch_scc1 done
        0xBEFE_040E, // restore: s_mov_b64 exec, s[14:15]
        0xBF82_FFF7, // s_branch loop
        0xBEFE_040E, // done: s_mov_b64 exec, s[14:15]
        0xBEFE_040C, // join: s_mov_b64 exec, s[12:13]
        0xE070_1000,
        0x8002_0C0B, // buffer_store_dword v12, v11, s[8:11], 0 offen
    ]);
    native(&words)
}

/// What the console stores for [`loop_that_needs_a_lane`] (s1 at least 1 where s0 is).
fn loop_that_needs_a_lane_console(s0: u32, s2: u32) -> Vec<u32> {
    let or = (0..s0.min(64)).fold(0, |or, t| or | t & 3);
    (0..64).map(|t| if t < s0 { t + 1 + or + s2.max(1) } else { t + 1 }).collect()
}

/// `VICTORY_WAVE_STALL_SKIPS=1` (foxhound 454ffea, `stalls`). The console does not run a
/// skipped region; a form of the program with the skip left out ([`ir::without_skips`]) has
/// the lanes walk it with EXEC clear, and a loop that needs a lane to end then goes round to
/// the lowering's bound, where the lanes leave the program before what follows the region.
/// This tree keeps such a skip in one form only (`loops_kept`, tried for the programs taken
/// wave-wide when no exact form translates). This program translates in the first form
/// without skips: with no thread below s0 nothing is stored at all, where the console stores
/// every thread's value. With the switch every form keeps the skip, and for a program taken
/// wave-wide the wave takes it together.
/// (A wave with some threads below s0 and some not is not asked of this small program: its
/// inner skip stays each lane's own either way, and a lane that takes it never counts.)
#[test]
fn a_skip_around_a_loop_that_needs_a_lane_is_kept_when_asked_to() {
    // (`CS_TransmissionVolumetrics_Tiled`: one of the programs taken wave-wide by default)
    const WIDE: [u8; 16] = [0x24, 0x12, 0x6c, 0x14, 0xdc, 0x76, 0x19, 0xb0, 0x82, 0xef, 0x57, 0x12, 0x96, 0x03, 0x88, 0x90];
    let native = loop_that_needs_a_lane();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let skips = |p: Option<ir::Program>| -> Option<Vec<usize>> {
        p.map(|p| {
            let branches = p.blocks.iter().flat_map(|b| &b.insts).filter(|i| i.name() == "s_cbranch_execz");
            branches.map(|i| i.machine.offset).collect()
        })
    };
    let (outer, inner) = (0x20, 0x90);
    let forms = |on: Option<bool>| {
        let was = ir::TEST_STALL_SKIPS.replace(on);
        let out = [(false, false), (true, false), (true, true)].map(|(deep, kept)| skips(ir::without_skips(&p, deep, kept)));
        ir::TEST_STALL_SKIPS.set(was);
        out
    };
    // As the tree is: the outer skip is left out (the inner one leads out of the loop too, it
    // stays), and the form that would keep it changes nothing, so there is none.
    assert_eq!(forms(Some(false)), [Some(vec![inner]), Some(vec![inner]), None]);
    // With the switch: no form leaves it out.
    assert_eq!(forms(Some(true)), [None, None, None], "the skips at {outer:#x} and {inner:#x} stay");
    // A skip around a loop that ends by itself is left out as before (`if (t < s0) { for (s6 =
    // 0; s6 < s1; s6++) {} }`).
    let counted = native_of(
        &[
            0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
            0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
            0xBF88_0004, // s_cbranch_execz past the loop
            0xBE86_0380, // s_mov_b32 s6, 0
            0x8106_8106, // loop: s_add_i32 s6, s6, 1
            0xBF09_0106, // s_cmp_ge_u32 s6, s1
            0xBF84_FFFD, // s_cbranch_scc0 loop
            0xBEFE_040C, // s_mov_b64 exec, s[12:13]
        ],
        true,
        64,
    );
    let q = ir::build(&counted.code, counted.wave64, counted.vgprs).expect("ir::build");
    ir::TEST_STALL_SKIPS.set(Some(true));
    let left_out = skips(ir::without_skips(&q, true, false));
    ir::TEST_STALL_SKIPS.set(None);
    assert_eq!(left_out, Some(Vec::new()));

    let translated = |on: Option<bool>| {
        let was = ir::TEST_STALL_SKIPS.replace(on);
        let shader = ladder(&native, &p, WIDE);
        ir::TEST_STALL_SKIPS.set(was);
        shader.expect("translates")
    };
    let (off, on) = (translated(Some(false)), translated(Some(true)));
    assert_ne!(on.dxil, off.dxil, "on: the form with the skip");
    // A program that is not one of those taken wave-wide has no exact form left with the
    // skip kept, and comes out in the approximate one (each host wave its own OR), where it
    // had an exact form with the fault: the price of the switch for such a program.
    let unlisted = |on: bool| {
        let was = ir::TEST_STALL_SKIPS.replace(Some(on));
        let shader = ladder(&native, &p, [0; 16]);
        ir::TEST_STALL_SKIPS.set(was);
        shader.expect("translates")
    };
    assert_ne!(unlisted(true).dxil, unlisted(false).dxil);
    assert_ne!(unlisted(true).dxil, on.dxil);
    if std::env::var_os("VICTORY_WAVE_STALL_SKIPS").is_none() {
        assert_eq!(translated(None).dxil, off.dxil, "unset is off");
        assert!(!super::super::chosen_forms().contains("VICTORY_WAVE_STALL_SKIPS"));
    }
    // On the card: no thread below s0 (the console skips the region), some, all.
    let turns: [&[u32]; 4] = [&[0, 5, 3], &[64, 64, 2], &[0, 64, 7], &[64, 64, 0]];
    let want: Vec<Vec<u32>> = turns.iter().map(|c| loop_that_needs_a_lane_console(c[0], c[2])).collect();
    let Some(before) = dispatched_in_turn(&off, &turns[..1], 64) else { return };
    let Some(after) = dispatched_in_turn(&on, &turns, 64) else { return };
    eprintln!(
        "ran on the hardware device: no thread in the region, without the switch {:?}...",
        &before[0][..4]
    );
    assert_eq!(after, want, "with the switch: the console's values");
    if before[0] == want[0] {
        eprintln!("(this device did not show the fault)");
    }
}

/// One console wave counts into one LDS dword: every thread clears it, a group barrier, then
/// thread t adds 1 to it (t >> 4) + 1 times in a loop (an LDS atomic) and, behind the loop,
/// reads the count and stores it to dword t. `written`: the loop also writes the thread's own
/// LDS dword (a plain write in the loop).
fn counting_loop(written: bool) -> NativeProgram {
    let mut words = vec![
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0x2C0E_0084, // v_lshrrev_b32 v7, 4, v0
        0x4A0E_0E81, // v_add_nc_u32 v7, 1, v7: rounds (t >> 4) + 1
        0x7E0A_0280, // v_mov_b32 v5, 0
        0x7E0C_0280, // v_mov_b32 v6, 0: the count's dword
        0x7E10_0281, // v_mov_b32 v8, 1
        0xD834_0000,
        0x0000_0506, // ds_write_b32 v6, v5
        0xBF8A_0000, // s_barrier
        0xBE8E_047E, // s_mov_b64 s[14:15], exec
        0xD800_0000,
        0x0000_0806, // loop: ds_add_u32 v6, v8
    ];
    if written {
        words.extend([
            0xD834_0100,
            0x0000_0501, // ds_write_b32 v1, v5 offset:256
        ]);
    }
    words.extend([
        0x4A0A_0A81, // v_add_nc_u32 v5, 1, v5
        0x7DA8_0B07, // v_cmpx_gt_u32 exec, v7, v5: the lanes with rounds left
        if written { 0xBF89_FFF9 } else { 0xBF89_FFFB }, // s_cbranch_execnz loop
        0xBEFE_040E, // s_mov_b64 exec, s[14:15]
        0xD8D8_0000,
        0x0400_0006, // ds_read_b32 v4, v6
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xE070_1000,
        0x8002_0401, // buffer_store_dword v4, v1, s[8:11], 0 offen
    ]);
    native_lds64(&words, 2)
}

/// `VICTORY_LDS_LOOP_ATOMICS=1` (foxhound 9f8838b). A console wave run as two host waves gets
/// a group barrier before each LDS access. In a loop the host waves take a different number of
/// times, the one that is done stands at the barrier behind the loop while the other stands at
/// the one inside it; the host lets both go on, and the first reads the count before the other
/// has finished counting (shown on the card below: the lower host wave reads 144 of 160). With
/// the switch an LDS atomic in a loop that only atomics lead into gets a fence and no wait, so
/// the barrier behind the loop is the next one every thread stands at.
#[test]
fn lds_atomics_in_a_loop_get_no_group_barrier_when_asked_to() {
    let native = counting_loop(false);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let names = |p: &ir::Program, set: &HashSet<(usize, usize)>| {
        let mut names: Vec<&str> = set.iter().map(|&(b, i)| p.blocks[b].insts[i].name()).collect();
        names.sort_unstable();
        names
    };
    // the atomic in the loop, and nothing else: not the write before the barrier, not the read
    // behind the loop
    assert_eq!(names(&p, &lower::lds_order(&p, &st).looped), ["ds_add_u32"]);
    // (a plain write in the loop: its order against the atomic counts, both keep their meetings)
    let other = counting_loop(true);
    let q = ir::build(&other.code, other.wave64, other.vgprs).expect("ir::build");
    let qst = structure::structure(&q).expect("structure");
    assert!(lower::lds_order(&q, &qst).looped.is_empty());

    let translated = |on: Option<bool>, native: &NativeProgram, p: &ir::Program| {
        let was = lower::TEST_LDS_LOOP_ATOMICS.replace(on);
        let shader = ladder(native, p, [0; 16]);
        lower::TEST_LDS_LOOP_ATOMICS.set(was);
        shader.expect("translates")
    };
    let (off, on) = (translated(Some(false), &native, &p), translated(Some(true), &native, &p));
    assert_ne!(on.dxil, off.dxil, "on: a fence in the loop");
    assert_eq!(translated(Some(true), &other, &q).dxil, translated(Some(false), &other, &q).dxil);
    if std::env::var_os("VICTORY_LDS_LOOP_ATOMICS").is_none() {
        assert_eq!(translated(None, &native, &p).dxil, off.dxil, "unset is off");
        assert!(!super::super::chosen_forms().contains("VICTORY_LDS_LOOP_ATOMICS"));
    }
    // On the card: 16 threads each count 1, 2, 3 and 4 times; every thread reads 160.
    let turns: [&[u32]; 3] = [&[0], &[0], &[0]];
    let Some(before) = dispatched_in_turn(&off, &turns, 64) else { return };
    let Some(after) = dispatched_in_turn(&on, &turns, 64) else { return };
    let least = |outs: &[Vec<u32>]| outs.iter().flatten().copied().min();
    eprintln!(
        "ran on the hardware device: the least count read without the switch {:?}, with it {:?}",
        least(&before),
        least(&after)
    );
    assert_eq!(after, vec![vec![160u32; 64]; 3], "with the switch: every thread reads the whole count");
    if least(&before) == Some(160) {
        eprintln!("(this device did not show the fault)");
    }
    // The same with the loop taken by each host wave together (`VICTORY_LOOPS_WAVE=1`): the
    // two host waves still go round 2 and 4 times.
    let was = super::super::LOOPS_WAVE_FOR_TESTS.replace(Some(true));
    let both = translated(Some(true), &native, &p);
    super::super::LOOPS_WAVE_FOR_TESTS.set(was);
    assert_ne!(both.dxil, on.dxil);
    let Some(together) = dispatched_in_turn(&both, &turns, 64) else { return };
    assert_eq!(together, vec![vec![160u32; 64]; 3], "with both switches");
}

/// The four switches of this file are part of the shader cache's key through
/// [`super::super::chosen_forms`]: each adds its own text while it is on and nothing while it
/// is off, so with all four off the key's text is the one of before them, and a run with one
/// on never reads a translation made without it. (`victory-gpu`'s `shader_cache` hashes that
/// text; its test `every_switch_of_the_translator_is_in_the_key` knows the four names.)
#[test]
fn the_host_wave_switches_join_the_cache_key_only_while_they_are_on() {
    const NAMES: [&str; 4] =
        ["VICTORY_LOOPS_WAVE", "VICTORY_LDS_FIRST_INIT", "VICTORY_WAVE_STALL_SKIPS", "VICTORY_LDS_LOOP_ATOMICS"];
    let text = |on: [bool; 4]| {
        let was = (
            super::super::LOOPS_WAVE_FOR_TESTS.replace(Some(on[0])),
            lower::TEST_LDS_FIRST_INIT.replace(Some(on[1])),
            ir::TEST_STALL_SKIPS.replace(Some(on[2])),
            lower::TEST_LDS_LOOP_ATOMICS.replace(Some(on[3])),
        );
        let text = super::super::chosen_forms();
        super::super::LOOPS_WAVE_FOR_TESTS.set(was.0);
        lower::TEST_LDS_FIRST_INIT.set(was.1);
        ir::TEST_STALL_SKIPS.set(was.2);
        lower::TEST_LDS_LOOP_ATOMICS.set(was.3);
        text
    };
    let none = text([false; 4]);
    for name in NAMES {
        assert!(!none.contains(name), "{name} is in the key's text while off: {none:?}");
    }
    for (n, name) in NAMES.iter().enumerate() {
        let mut on = [false; 4];
        on[n] = true;
        let with = text(on);
        let own = format!("{name}=1 ");
        assert_eq!(with.matches(&own).count(), 1, "{name}: {with:?}");
        assert_eq!(with.replace(&own, ""), none, "{name} adds its own text and no more");
    }
    let all = text([true; 4]);
    assert!(NAMES.iter().all(|name| all.contains(&format!("{name}=1 "))), "{all:?}");
    // (every switch set to something else than 1 is off: read as the tree reads its others)
    if NAMES.iter().all(|name| std::env::var_os(name).is_none()) {
        assert!(!super::super::loops_wave());
        assert!(!lower::lds_first_init_on() && !lower::loop_atomics_on() && !ir::stall_skips_on());
    }
}
