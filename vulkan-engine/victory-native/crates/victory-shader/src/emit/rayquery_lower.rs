//! Adapted from maren-halv/VIctory-DXR @ cd87189 (GPL-3.0).
//! Connect recognized traversal regions to the per-lane IR lowering.
//!
//! Brought here from foxhound PR #40 (47deda8, by Dastano), which took it from
//! aleksesipenko/VIctory-RTX (GPL-3.0). Changed here: the top level a traversal traces is a
//! root SRV the host binds ([`Lower::top_level`], [`TopLevelView`]), where upstream reads it
//! from the view heap at the title's descriptor index (kept as `VICTORY_NATIVE_RT_TLAS=heap`);
//! and [`lower_rt`] is in this file.
use super::super::ray_query::{RayQuery, TopLevelView};
use super::super::shader::TLAS_SLOTS;
use super::super::rayquery_lift::{
    self as lift, CandidateInput, PendingAnyHit, RayInput, RayLoop, RayLoopKind, RayMetaKind,
    RayMetaLoad, RayOutput, ResolvedRayInputs,
};
use super::*;
/// Port note (Dastano/foxhound): VIctory-RTX lowers console wave64 programs
/// on 32-lane hosts in its "paired" form (#854, its 16bfabd: two console
/// lanes per host thread) and lifts those with one query per virtual lane.
/// This tree has no paired form (its wave64 programs on 32-lane hosts take
/// the exchange / half-wave forms), so the paired branches stay off: the
/// recognizer's non-paired policy applies to every program. Here a console
/// lane is a host thread of its own, so each lane's query is its thread's:
/// the isolation the paired form needs two queries per thread for holds by
/// construction (`rayquery_wave64_tests.rs`, all 64 lanes on the card). A
/// wave-wide branch around the trace stays refused (`widened`), as do the
/// counted and inactive-lane forms that only the paired lowering has.
/// In the title (1.0.2.1) 46 lifted programs are wave32 groups of 32. Its 9
/// wave64 trace programs were refused by the recognizer itself (no peel for
/// wave64, so their Bvh64 loops write EXEC before the first intersection),
/// in VIctory-RTX as well; the root-dispatch peel now takes a wave64 group of
/// up to 64 (one console wave, `initial::prefix`), and one of them
/// (`CS_CollisionRaytraced`) lifts (DXR-PORT.md, "Wave64 root dispatch").
struct Unpaired;
impl Unpaired {
    const fn get(&self) -> bool {
        false
    }
}
const PAIRED: Unpaired = Unpaired;

thread_local! {
    /// `VICTORY_WAVE_WHY=1`: the program the RayQuery lines of this thread are about
    /// (`hash=<16 hex> wave64=.. group=..`), set by `emit` before it lowers a trace program.
    static RT_LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// See [`RT_LABEL`].
pub(in crate::emit) fn set_rt_label(label: String) {
    RT_LABEL.with(|l| *l.borrow_mut() = label);
}

pub(in crate::emit) fn rt_label() -> String {
    RT_LABEL.with(|l| l.borrow().clone())
}


#[derive(Default)]
pub(super) struct LiftPlan {
    loops: Vec<RayLoop>,
    pub(super) entries: HashMap<usize, usize>,
    pub(super) skipped: HashSet<usize>,
    pub(super) meta: HashMap<Site, RayMetaLoad>,
    pub(super) skip_insts: HashSet<Site>,
    pub(super) anyhit_tails: HashMap<usize, usize>,
    pub(super) dead_lds: bool,
    guest_metadata_fallback: bool,
    pub(super) dead_exit_masks: HashSet<(usize, Value)>,
    inactive: HashMap<Value, Value>,
    timeouts: HashMap<Site, usize>,
    pub(super) counted_pair: bool,
    /// A loop needs its `stack_stores` removed and the plan cannot remove them.
    stack_refused: bool,
}

impl LiftPlan {
    pub(super) fn software(counted_pair: bool) -> Self {
        Self {
            counted_pair,
            ..Self::default()
        }
    }

    pub(super) fn recognize(x: &Parts, counted: bool) -> Self {
        if x.res.bvh.is_empty() {
            return Self::software(PAIRED.get() && counted);
        }
        let scalar = x.res.scalar.iter().copied().collect();
        let loops = lift::find_ray_loops(x.p, x.st, x.res, &scalar, true);
        let mut all = Self::admit(x, loops, counted);
        if all.stack_refused {
            // (the loops that needed their stack sentinel stores removed left out)
            let loops = lift::find_ray_loops(x.p, x.st, x.res, &scalar, false);
            all = Self::admit(x, loops, counted);
        }
        if !all.entries.is_empty() {
            return all;
        }
        let mut plan = all;
        lift::isolated_ray_loops(x.p, x.st, x.res, &scalar, |region| {
            let candidate = Self::admit_impl(x, region, counted, true);
            if candidate.entries.is_empty() {
                return false;
            }
            plan = candidate;
            true
        });
        if plan.entries.is_empty() && plan.loops.is_empty() && std::env::var_os("VICTORY_WAVE_WHY").is_some() {
            eprintln!("RayQuery not lifted: software traversal kept [{}]", rt_label());
        }
        plan
    }

    fn admit(x: &Parts, loops: Vec<RayLoop>, counted: bool) -> Self {
        Self::admit_impl(x, loops, counted, false)
    }
    fn admit_impl(x: &Parts, loops: Vec<RayLoop>, counted: bool, isolated: bool) -> Self {
        // #854. A retained guest AnyHit CFG cannot be entered independently by
        // both virtual lanes. A wave-wide outer branch can also bring an inactive
        // lane to a trace. Keep the complete paired software program in these
        // cases, before substituting metadata, LDS writes or loop tails.
        let mut fast_edges = Vec::new();
        for r in &loops {
            let Some((guard, pre)) = r.shared_entry else {
                continue;
            };
            let Some(edges) = guard.fast_edges(x.p, pre, r.entry_block) else {
                return Self::software(PAIRED.get() && counted);
            };
            for (b, next) in edges {
                let uniform = match x.st.exits[b] {
                    LaneExit::Jump(s) => s == next,
                    LaneExit::Branch { when, .. } => {
                        x.st.bools
                            .support(when)
                            .iter()
                            .all(|atom| matches!(atom, crate::structure::Atom::Uniform(_)))
                    }
                    _ => false,
                };
                if !uniform {
                    return Self::software(PAIRED.get() && counted);
                }
                fast_edges.push((b, next));
            }
        }
        let paired = PAIRED.get();
        // A branch the whole wave takes together could bring a lane whose EXEC bit is off to a
        // lifted trace. Exempt: a loop branch each host wave of a console wave64 takes
        // together (`structure_wide_host`, the WAVE-LOOPS form) in a loop that encloses no
        // trace: its masked lanes stay in that loop and reach none, and leave it with the rest.
        let widened = x.st.wide.iter().any(|&b| {
            !loops
                .iter()
                .any(|r| r.entry_block == b || r.skipped_blocks.contains(&b))
                && !(x.st.host_wide.contains(&b) && !encloses_trace(x.p, b, &loops))
        });
        let mut inactive = HashMap::new();
        if (widened && !paired)
            || paired
                && loops
                    .iter()
                    .any(|r| !paired_safe(x, r, widened, &mut inactive))
        {
            if !loops.is_empty() && std::env::var_os("VICTORY_WAVE_WHY").is_some() {
                eprintln!(
                    "Wave64: preserving software traversal and its guest EXEC/AnyHit control flow [{}]", rt_label()
                );
            }
            return Self::software(paired && counted);
        }
        // A shared guest metadata path after a software traversal must keep
        // reading the guest BVH. A previous hardware query can still be valid.
        let kept_inactive = isolated
            && !paired
            && loops.len() == 1
            && !every_entry_lane_traces(x, &loops[0])
            && inactive_outputs(x, &loops[0]).is_some_and(|values| {
                inactive.extend(values);
                true
            });
        let guest_fallback =
            isolated && loops.len() == 1 && !loops[0].committed_meta_loads.is_empty();
        if loops.iter().any(|r| {
            r.outputs
                .iter()
                .any(|o| o.output == RayOutput::CompletedWatchdog)
                && !every_entry_lane_traces(x, r)
                && !kept_inactive
        }) {
            return Self::software(paired && counted);
        }
        if loops.iter().any(|r| {
            !r.completed_timeouts.is_empty()
                && !(isolated
                    && loops.len() == 1
                    && (every_entry_lane_traces(x, r) || kept_inactive))
        }) {
            return Self::software(paired && counted);
        }
        if guest_fallback && !isolated_metadata_safe(x, &loops[0], kept_inactive) {
            return Self::software(PAIRED.get() && counted);
        }
        if !guest_fallback
            && loops.iter().any(|rl| !rl.committed_meta_loads.is_empty())
            && x.res.bvh.iter().any(|&((b, _), _)| {
                !loops
                    .iter()
                    .any(|rl| rl.entry_block == b || rl.skipped_blocks.contains(&b))
            })
        {
            if std::env::var_os("VICTORY_WAVE_WHY").is_some() {
                eprintln!("RayQuery declined: guest and hardware traversal may share metadata [{}]", rt_label());
            }

            return Self::software(PAIRED.get() && counted);
        }
        // One console wave in the group. A wave64 group of up to 64 threads is one: it runs on
        // a 32-lane host as two host waves, but the guest's LDS order is the console wave's
        // program order (all 64 lanes in step), which is what the ordering proof below
        // reasons about; a store it removes is one the other host half could only have seen
        // out of that order.
        let single_wave = matches!(x.native.io, StageIo::Cs(cs)
            if cs.threads.iter().product::<u32>()
                <= if PAIRED.get() || x.p.wave64 { 64 } else { 32 });
        // Once a whole-wave outer branch has permanently bypassed this
        // non-reentrant version, its sibling's private traversal is disjoint.
        if isolated
            && single_wave
            && !fast_edges.is_empty()
            && let [r] = loops.as_slice()
        {
            let mut before = HashSet::new();
            let mut work = vec![r.entry_block];
            while let Some(b) = work.pop() {
                if before.insert(b) {
                    work.extend(&x.p.blocks[b].preds);
                }
            }
            let mut after = HashSet::new();
            let mut work = vec![r.exit_block];
            while let Some(b) = work.pop() {
                if after.insert(b) {
                    work.extend(x.p.blocks[b].exit.successors());
                }
            }
            for &b in &before {
                if after.contains(&b)
                    || r.skipped_blocks.contains(&b)
                    || matches!(&r.kind, RayLoopKind::AnyHit(ah) if ah.body_blocks.contains(&b))
                    || b == r.entry_block
                    || fast_edges.iter().any(|(p, _)| *p == b)
                {
                    continue;
                }
                let LaneExit::Branch {
                    when,
                    taken,
                    not_taken,
                } = x.st.exits[b]
                else {
                    continue;
                };
                if before.contains(&taken) != before.contains(&not_taken)
                    && x.st.bools.uniform_on(when, x.st.reach[b])
                {
                    fast_edges.push((
                        b,
                        if before.contains(&taken) {
                            taken
                        } else {
                            not_taken
                        },
                    ));
                }
            }
        }
        let mut plan = Self::new(x.p, loops, single_wave, &fast_edges);
        plan.counted_pair = PAIRED.get() && counted;
        plan.guest_metadata_fallback = guest_fallback;
        plan.inactive = inactive;
        plan
    }

    fn new(
        p: &Program,
        loops: Vec<RayLoop>,
        single_wave: bool,
        fast_edges: &[(usize, usize)],
    ) -> Self {
        let mut plan = Self::default();
        for (idx, rl) in loops.iter().enumerate() {
            plan.entries.insert(rl.entry_block, idx);
            plan.dead_exit_masks
                .extend(rl.dead_exit_masks.iter().map(|&phi| (rl.exit_pred, phi)));
            plan.timeouts
                .extend(rl.completed_timeouts.iter().map(|&s| (s, rl.rq_group)));
            plan.skipped.extend(&rl.skipped_blocks);
            for &(site, kind) in &rl.committed_meta_loads {
                plan.meta.insert(
                    site,
                    RayMetaLoad {
                        loop_idx: rl.rq_group,
                        candidate: false,
                        kind,
                    },
                );
            }
            if let RayLoopKind::AnyHit(ah) = &rl.kind {
                plan.anyhit_tails.insert(ah.tail_block, idx);
                plan.skip_insts
                    .extend(ah.skipped_tail_insts.iter().map(|i| (ah.tail_block, *i)));
                for &(site, kind) in &ah.cand_meta_loads {
                    plan.meta.insert(
                        site,
                        RayMetaLoad {
                            loop_idx: rl.rq_group,
                            candidate: true,
                            kind,
                        },
                    );
                }
            }
        }
        match dead_bvh_lds_writes(p, &plan.entries, &plan.skipped, single_wave, fast_edges) {
            Ok(Some(dead)) => {
                plan.dead_lds = true;
                plan.skip_insts.extend(dead);
            }
            Ok(None) => {}
            Err(op) => {
                if std::env::var_os("VICTORY_WAVE_WHY").is_some() {
                    eprintln!("RayQuery declined: observable LDS operation {op} [{}]", rt_label());
                }
                return Self {
                    stack_refused: loops.iter().any(|r| !r.stack_stores.is_empty()),
                    ..Self::default()
                };
            }
        }
        // A live-out taken as "any value" because it only addresses LDS stores (a later
        // traversal's stack sentinel) needs those stores gone: no LDS reader may be left.
        let kept: Vec<Site> = loops
            .iter()
            .flat_map(|r| r.stack_stores.iter().copied())
            .filter(|s| !plan.skip_insts.contains(s))
            .collect();
        if !kept.is_empty() {
            if std::env::var_os("VICTORY_WAVE_WHY").is_some() {
                eprintln!(
                    "RayQuery declined: {} stack store(s) a lifted live-out addresses stay (an LDS reader is left) [{}]",
                    kept.len(),
                    rt_label()
                );
            }
            return Self {
                stack_refused: true,
                ..Self::default()
            };
        }
        if std::env::var_os("VICTORY_WAVE_WHY").is_some() && loops.iter().any(|r| !r.stack_stores.is_empty()) {
            eprintln!(
                "RayQuery: {} stack sentinel store(s) removed with the lifted traversals [{}]",
                loops.iter().map(|r| r.stack_stores.len()).sum::<usize>(),
                rt_label()
            );
        }
        plan.loops = loops;
        plan
    }

    pub(super) fn report_emitted(&self, dxil: &[u8]) {
        if self.loops.is_empty() || std::env::var_os("VICTORY_WAVE_WHY").is_none() {
            return;
        }
        let mut kinds = [0; 3];
        for region in &self.loops {
            kinds[match region.kind {
                RayLoopKind::OpaqueOnly => 0,
                RayLoopKind::FrontBackTrack { .. } => 1,
                RayLoopKind::AnyHit(_) => 2,
            }] += 1;
        }
        eprintln!(
            "RayQuery emitted opaque/front-back/AnyHit={kinds:?} dxil={} [{}]",
            blake3::hash(dxil),
            rt_label()
        );
    }

    /// The guest blocks of the lifted traversals: headers, removed scaffolding, AnyHit bodies.
    pub(super) fn blocks(&self) -> HashSet<usize> {
        let mut out: HashSet<usize> = self.entries.keys().copied().collect();
        out.extend(&self.skipped);
        for r in &self.loops {
            if let RayLoopKind::AnyHit(ah) = &r.kind {
                out.extend(&ah.body_blocks);
            }
        }
        out
    }

    pub(super) fn removed(&self, b: usize) -> bool {
        self.entries.contains_key(&b) || self.skipped.contains(&b)
    }
}

/// [`lower`] with the program's traversal loops lifted to hardware ray queries where they
/// are recognized, and the software traversal again where the lifted lowering fails. For
/// `emit`, which calls it for a trace program while `VICTORY_NATIVE_RT=1`.
pub(in crate::emit) fn lower_rt(parts: &Parts) -> Result<Lowered, ShaderError> {
    LIFTED.with(|l| l.borrow_mut().clear());
    let counted = counted_in_threads(parts);
    let plan = LiftPlan::recognize(parts, counted);
    let result = lower_impl(parts, counted, &plan);
    if let Ok(lowered) = &result {
        plan.report_emitted(&lowered.dxil);
        // (where the host finds each top level, for counting the programs by how they name it)
        if !lowered.top_levels.is_empty() && std::env::var_os("VICTORY_WAVE_WHY").is_some() {
            eprintln!("RayQuery top levels {:?} [{}]", lowered.top_levels, rt_label());
        }
        LIFTED.with(|l| *l.borrow_mut() = plan.blocks());
    }
    if let Err(ref e) = result
        && !plan.entries.is_empty()
    {
        if std::env::var_os("VICTORY_WAVE_WHY").is_some() {
            eprintln!("RayQuery lowering declined: {e}; retrying software traversal [{}]", rt_label());
        }
        return lower_impl(parts, counted, &LiftPlan::software(plan.counted_pair));
    }
    result
}

thread_local! {
    /// The guest blocks of the traversals [`lower_rt`]'s last translation on this thread
    /// lifted (none when it kept them in software).
    static LIFTED: std::cell::RefCell<HashSet<usize>> = std::cell::RefCell::new(HashSet::new());
}

/// See [`LIFTED`].
pub(in crate::emit) fn lifted_blocks() -> HashSet<usize> {
    LIFTED.with(|l| l.borrow().clone())
}

/// The loops through block `w` (the blocks on a cycle with it) hold a block of a lifted
/// traversal; also true for a `w` on no cycle (not a loop branch: its arms are not known here).
fn encloses_trace(p: &Program, w: usize, loops: &[RayLoop]) -> bool {
    let walk = |next: &dyn Fn(usize) -> Vec<usize>| {
        let mut seen = HashSet::new();
        let mut work = next(w);
        while let Some(b) = work.pop() {
            if seen.insert(b) {
                work.extend(next(b));
            }
        }
        seen
    };
    let ahead = walk(&|b| p.blocks[b].exit.successors());
    let behind = walk(&|b| p.blocks[b].preds.clone());
    let cycle: HashSet<usize> = ahead.intersection(&behind).copied().collect();
    if !cycle.contains(&w) {
        return true;
    }
    loops.iter().any(|r| {
        cycle.contains(&r.entry_block)
            || r.skipped_blocks.iter().any(|b| cycle.contains(b))
            || matches!(&r.kind, RayLoopKind::AnyHit(ah) if ah.body_blocks.iter().any(|b| cycle.contains(b)))
    })
}

/// Prove that a lane missing at entry cannot acquire guest EXEC anywhere
/// inside this traversal. Such a lane retains its own incoming VGPR words;
/// the query-valid bit selects the guest metadata path after reconvergence.
fn inactive_outputs(x: &Parts, r: &RayLoop) -> Option<Vec<(Value, Value)>> {
    if (r.template == lift::RayTemplate::Bvh32SharedTlas && r.shared_entry.is_none())
        || x.p.wave64
        || r.active_ray_mask.is_some()
        || !x.st.wide.is_empty()
    {
        return None;
    }
    let p = x.p;
    let entry = entry_value(p, r, Reg::S(EXEC))?;
    let incoming = entry_exec(p, x.st, r)?;
    let mut blocks = r.skipped_blocks.clone();
    blocks.push(r.entry_block);
    if let RayLoopKind::AnyHit(ah) = &r.kind {
        blocks.extend(&ah.body_blocks);
    }
    let mut regs = HashMap::new();
    let mut defs = HashMap::new();
    let mut phis = HashMap::new();
    let mut execs = Vec::new();
    let mut lane_writes = HashSet::new();
    for &b in &blocks {
        for phi in &p.blocks[b].phis {
            regs.insert(phi.value, phi.reg);
            phis.insert(phi.value, phi.args.as_slice());
        }
        for i in &p.blocks[b].insts {
            if let Some(v) = i.write(Reg::S(EXEC)) {
                execs.push(v);
            }
            if i.name() == "v_writelane_b32" {
                lane_writes.insert(i.writes.first()?.0);
            }
            for &(reg, v) in &i.writes {
                regs.insert(v, reg);
                defs.insert(v, i);
            }
        }
    }
    // Greatest fixed point for "subset of entry EXEC". Cyclic PHIs also
    // require all external seeds to satisfy the invariant on iteration zero.
    let mut proven: HashSet<_> = regs
        .keys()
        .copied()
        .filter(|v| matches!(regs[v], Reg::S(_)))
        .collect();
    loop {
        let valid = |v: Value| {
            v == entry
                || proven.contains(&v)
                || !regs.contains_key(&v)
                    && x.st
                        .masks
                        .get(&v)
                        .is_some_and(|&m| !x.st.bools.meet(&[(m, true), (incoming, false)]))
        };
        let remove: Vec<_> = proven
            .iter()
            .copied()
            .filter(|&v| {
                if let Some(args) = phis.get(&v) {
                    return !args.iter().copied().all(valid);
                }
                let Some(&i) = defs.get(&v) else {
                    return true;
                };
                let src = |o: &crate::gfx10::Operand| match *o {
                    crate::gfx10::Operand::Scalar { code, .. } => {
                        i.read(Reg::S(code)).is_some_and(valid)
                    }
                    crate::gfx10::Operand::Const(128) | crate::gfx10::Operand::Literal(0) => true,
                    _ => false,
                };
                let ok = match (&i.fields, i.name()) {
                    (Fields::Sop { src: ops, .. }, "s_mov_b32" | "s_andn2_b32") => {
                        ops.first().is_some_and(src)
                    }
                    (Fields::Sop { src: ops, .. }, "s_and_b32") => ops.iter().any(src),
                    (Fields::Sop { .. }, "s_and_saveexec_b32") => {
                        i.read(Reg::S(EXEC)).is_some_and(valid)
                    }
                    (Fields::Valu(_), name) if name.starts_with("v_cmp") => {
                        i.read(Reg::S(EXEC)).is_some_and(valid)
                    }
                    _ => false,
                };
                !ok
            })
            .collect();
        if remove.is_empty() {
            if !execs.iter().all(|v| valid(*v)) {
                return None;
            }
            break;
        }
        for v in remove {
            proven.remove(&v);
        }
    }
    let mut after = HashSet::new();
    let mut todo = vec![r.exit_block];
    while let Some(b) = todo.pop() {
        if after.insert(b) {
            todo.extend(p.blocks[b].exit.successors());
        }
    }
    let cross_lane_use = |reg: Reg| {
        after.iter().any(|&b| {
            p.blocks[b]
                .insts
                .iter()
                .any(|i| lift::reads_across_lanes(i) && i.read(reg).is_some())
        })
    };
    let mut inactive = Vec::new();
    for out in &r.outputs {
        let reg = regs.get(&out.value)?;
        if out.output == RayOutput::Zero && lane_writes.contains(reg) && !cross_lane_use(*reg) {
            // The live-out proof established constant zero or absence of any
            // observable post-loop use, including the WRITELANE destination.
            continue;
        }
        if matches!(reg, Reg::V(_)) && !lane_writes.contains(reg) {
            inactive.push((out.value, entry_value(p, r, *reg)?));
        } else {
            // Shared scalar words and WRITELANE results need an independent
            // value proof. A per-lane snapshot cannot reconstruct those.

            return None;
        }
    }
    Some(inactive)
}

fn every_entry_lane_traces(x: &Parts, r: &RayLoop) -> bool {
    // Untouched paths still execute the guest load. A sparse/inactive lane
    // may retain a guest pointer in a removed region. Only specialize loads
    // when every guest lane reaching the lifted region traces.
    let reach = x.st.reach[r.entry_block];
    let Some(exec) = entry_exec(x.p, x.st, r) else {
        return false;
    };
    let sparse = match r.active_ray_mask {
        Some(v) => x.st.masks.get(&v).copied(),
        None => Some(Bool::TRUE),
    };
    !PAIRED.get()
        && !x.st.bools.meet(&[(reach, true), (exec, false)])
        && sparse.is_some_and(|mask| !x.st.bools.meet(&[(reach, true), (mask, false)]))
}

fn isolated_metadata_safe(x: &Parts, r: &RayLoop, kept_inactive: bool) -> bool {
    if !kept_inactive && !every_entry_lane_traces(x, r) {
        return false;
    }
    // An untouched traversal could have produced a new pointer between the
    // query and a getter. Earlier and bypassed software traversals retain
    // their real pointers and execute the original load.
    let mut before = HashSet::new();
    let mut todo = Vec::new();
    for &((b, i), _) in &r.committed_meta_loads {
        if !matches!(x.p.blocks[b].insts[i].fields, Fields::Flat { .. }) {
            return false;
        }
        todo.push(b);
    }
    let mut after = HashSet::new();
    let mut work = vec![r.exit_block];
    while let Some(b) = work.pop() {
        if after.insert(b) {
            work.extend(x.p.blocks[b].exit.successors())
        }
    }
    while let Some(b) = todo.pop() {
        if after.contains(&b) && before.insert(b) {
            todo.extend(&x.p.blocks[b].preds)
        }
    }
    !x.res.bvh.iter().any(|&((b, _), _)| before.contains(&b))
}

fn paired_safe(
    x: &Parts,
    region: &RayLoop,
    widened: bool,
    inactive: &mut HashMap<Value, Value>,
) -> bool {
    if matches!(region.kind, RayLoopKind::AnyHit(_)) {
        return false;
    }
    let p = x.p;
    let h = region.entry_block;
    let first = (region.template == lift::RayTemplate::Bvh64)
        .then(|| {
            p.blocks[h]
                .insts
                .iter()
                .position(|i| i.name() == "image_bvh64_intersect_ray")
        })
        .flatten();
    if widened && first.is_none() {
        return false;
    }
    let Some(incoming) = entry_exec(p, x.st, region) else {
        return false;
    };
    let mut save_inactive = widened;
    let blocks = || std::iter::once(h).chain(region.skipped_blocks.iter().copied());
    for b in blocks() {
        for (j, i) in p.blocks[b].insts.iter().enumerate() {
            if region.template == lift::RayTemplate::Bvh32SharedTlas
                && matches!(i.name(), "s_and_b32" | "s_and_b64")
                && i.reads
                    .iter()
                    .any(|(r, _)| matches!(r,Reg::S(n) if *n==EXEC||*n==EXEC+1))
            {
                return false;
            }
            let (lo, hi) = (i.write(Reg::S(EXEC)), i.write(Reg::S(EXEC + 1)));
            if lo.is_none() && hi.is_none() {
                continue;
            }
            if first.is_none_or(|pos| b == h && j < pos) {
                return false;
            }
            save_inactive = true;
            // A disabled lane must stay disabled throughout the removed CFG.
            // CMPX and AND_SAVEEXEC only intersect the current EXEC.
            if incoming != Bool::TRUE
                && !i.name().starts_with("v_cmpx_")
                && i.name() != "s_and_saveexec_b64"
                && !lo
                    .zip(hi)
                    .and_then(|(l, r)| x.st.mask_bits(l, Some(r)))
                    .is_some_and(|m| !x.st.bools.meet(&[(m, true), (incoming, false)]))
            {
                return false;
            }
        }
    }
    if save_inactive && incoming != Bool::TRUE {
        // WRITELANE ignores EXEC. Scalar live-outs also need a wave-wide proof.
        let mut registers = HashMap::new();
        for b in blocks() {
            for ph in &p.blocks[b].phis {
                registers.insert(ph.value, ph.reg);
            }
            for i in &p.blocks[b].insts {
                if i.name() == "v_writelane_b32" {
                    return false;
                }
                registers.extend(i.writes.iter().map(|&(r, v)| (v, r)));
            }
        }
        for out in &region.outputs {
            let Some(&reg @ Reg::V(_)) = registers.get(&out.value) else {
                return false;
            };
            let Some(old) = entry_value(p, region, reg) else {
                return false;
            };
            inactive.insert(out.value, old);
        }
    }
    true
}

/// Read a register on external edges only, before any loop backedge.
fn entry_value(p: &Program, rl: &RayLoop, reg: Reg) -> Option<Value> {
    let internal = |b: usize| {
        b == rl.entry_block
            || rl.skipped_blocks.contains(&b)
            || matches!(&rl.kind, RayLoopKind::AnyHit(ah) if ah.body_blocks.contains(&b))
    };

    let initial = || p.inputs.iter().find(|(r, _)| *r == reg).map(|&(_, v)| v);
    let mut value = if rl.entry_block == 0 { initial() } else { None };
    let mut work: Vec<_> = p.blocks[rl.entry_block]
        .preds
        .iter()
        .copied()
        .filter(|&b| !internal(b))
        .collect();
    let mut seen = HashSet::new();
    while let Some(b) = work.pop() {
        if !seen.insert(b) {
            continue;
        }
        let bb = &p.blocks[b];
        let def = bb
            .insts
            .iter()
            .rev()
            .find_map(|i| i.write(reg))
            .or_else(|| bb.phis.iter().find(|ph| ph.reg == reg).map(|ph| ph.value));
        if let Some(v) = def.or_else(|| (b == 0).then(initial).flatten()) {
            if value.replace(v).is_some_and(|other| other != v) {
                return None;
            }
        } else {
            work.extend(&bb.preds);
        }
    }
    value
}

/// EXEC on the edges entering the guest loop, before its own back-edge masks.
fn entry_exec(p: &Program, st: &Structured, rl: &RayLoop) -> Option<Bool> {
    let lo = entry_value(p, rl, Reg::S(EXEC))?;
    let hi = if p.wave64 {
        Some(entry_value(p, rl, Reg::S(EXEC + 1))?)
    } else {
        None
    };
    st.mask_bits(lo, hi)
}

/// A query and its optional opaque pre-pass. Never shared between lo and hi.
#[derive(Clone, Copy)]
struct Queries {
    rq: RayQuery,
    opaque: Option<RayQuery>,
    flags: u32,
    opaque_flags: u32,
}

#[derive(Default)]
pub(super) struct RayState {
    groups: Vec<Vec<Queries>>,
    pending: HashMap<usize, PendingAnyHit>,
    pub(super) candidates: HashMap<Value, (usize, RayQuery, CandidateInput)>,
    pub(super) cache: lift::CandidateCache,
    // At a merge, the last trace may have been inactive or bypassed. On
    // those paths even CommittedStatus on the uninitialized handle is invalid.
    valid: HashMap<(usize, RayQuery), V>,
    valid_phis: Vec<(usize, RayQuery, V)>,
    /// The top levels the lifted traversals trace, each in its root SRV slot.
    pub(super) top_levels: Vec<TopLevelView>,
}

fn is_lds_memory_inst(i: &Inst) -> bool {
    (matches!(i.fields, Fields::Ds { .. })
        && !(i.name().starts_with("ds_swizzle") || i.name().contains("permute")))
        || matches!(
            i.fields,
            Fields::Buffer { lds: true, .. } | Fields::Flat { lds: true, .. }
        )
}

/// An external reader may observe a removed traversal store from another lane or
/// wave. Reject the whole candidate in that case. Read-only traversal only makes
/// outside stores dead if no remaining instruction can observe them.
fn dead_bvh_lds_writes(
    p: &Program,
    ray_entries: &HashMap<usize, usize>,
    ray_skipped: &HashSet<usize>,
    single_wave: bool,
    fast_edges: &[(usize, usize)],
) -> Result<Option<HashSet<Site>>, &'static str> {
    if ray_entries.is_empty() {
        return Ok(None);
    }
    let mut used = false;
    let mut writes = HashSet::new();
    let mut readers = HashMap::new();
    let mut dead_writes = HashSet::new();
    for (b, blk) in p.blocks.iter().enumerate() {
        let inside = ray_entries.contains_key(&b) || ray_skipped.contains(&b);
        for (i, inst) in blk
            .insts
            .iter()
            .enumerate()
            .filter(|(_, inst)| is_lds_memory_inst(inst))
        {
            if inside {
                // Global data share and ordered/counter DS operations carry state
                // beyond one group's local traversal stack.
                if matches!(inst.fields, Fields::Ds { gds: true, .. })
                    || !(inst.name().starts_with("ds_read")
                        || inst.name().starts_with("ds_write")
                        || inst.name() == "ds_wrxchg_rtn_b32")
                {
                    return Err(inst.name());
                }
                used = true;
                if !inst.name().starts_with("ds_read") {
                    writes.insert(b);
                }
            } else if inst.name().starts_with("ds_write")
                && inst.writes.is_empty()
                && !matches!(inst.fields, Fields::Ds { gds: true, .. })
            {
                dead_writes.insert((b, i));
            } else {
                readers.insert(b, inst.name());
            }
        }
    }
    if !writes.is_empty() && !readers.is_empty() {
        // Independently scheduled waves can observe the removed stores in any
        // order. Within one wave, a reader must finish before the store and
        // be unreachable from it, including on the next iteration.
        if !single_wave {
            return Err("shared LDS across waves");
        }
        let order = crate::ir::reverse_postorder(&p.blocks);
        let mut index = vec![usize::MAX; p.blocks.len()];
        for (i, &b) in order.iter().enumerate() {
            index[b] = i;
        }
        let dom = crate::ir::idoms(&p.blocks, &order, &index);
        let mut later = HashSet::new();
        let mut work: Vec<_> = writes.iter().copied().collect();
        while let Some(b) = work.pop() {
            if later.insert(b) {
                work.extend(p.blocks[b].exit.successors());
            }
        }
        // A single wave takes the scalar root/work decision together. Check
        // the original memory ordering on that fast path; the slow path alone
        // executes its guest copy. A reentrant dispatch cannot use this fact.
        let mut possible = HashSet::new();
        let successors = |b: usize| {
            fast_edges
                .iter()
                .find(|(guard, _)| *guard == b)
                .map_or_else(|| p.blocks[b].exit.successors(), |&(_, next)| vec![next])
        };
        if !fast_edges.is_empty() {
            if ray_entries.len() != 1 {
                return Err("multiple shared LDS versions");
            }
            let guards: HashSet<_> = fast_edges.iter().map(|&(b, _)| b).collect();
            let mut slow_seen = HashSet::new();
            let mut slow_work: Vec<_> = fast_edges
                .iter()
                .filter_map(|&(b, chosen)| match p.blocks[b].exit {
                    Exit::Branch { taken, not_taken } => {
                        Some(if taken == chosen { not_taken } else { taken })
                    }
                    _ => None,
                })
                .collect();
            while let Some(b) = slow_work.pop() {
                if slow_seen.insert(b) {
                    slow_work.extend(p.blocks[b].exit.successors());
                }
            }
            if !guards.is_disjoint(&later) || !guards.is_disjoint(&slow_seen) {
                return Err("reentrant shared LDS version");
            }
            let mut work = vec![0];
            while let Some(b) = work.pop() {
                if possible.insert(b) {
                    work.extend(successors(b));
                }
            }
        }
        for (&reader, &op) in &readers {
            if !fast_edges.is_empty() && !possible.contains(&reader) {
                continue;
            }

            if later.contains(&reader)
                || !PAIRED.get()
                    && writes.iter().any(|&b| {
                        let mut joins = HashSet::new();
                        let mut at = b;
                        loop {
                            joins.insert(at);
                            if at == 0 {
                                break;
                            }
                            if dom[at] == usize::MAX || dom[at] == at {
                                return true;
                            }
                            at = dom[at];
                        }
                        // An optional earlier reader can rejoin the wave before a
                        // later traversal. Every continuation of this reader must
                        // pass a dominator of the store (including the reader itself).
                        let mut seen = HashSet::new();
                        let mut work = vec![reader];
                        while let Some(at) = work.pop() {
                            if joins.contains(&at) || !seen.insert(at) {
                                continue;
                            }
                            let succ = successors(at);
                            if succ.is_empty() {
                                return true;
                            }
                            work.extend(succ);
                        }
                        false
                    })
            {
                if std::env::var_os("VICTORY_WAVE_WHY").is_some() {
                    let at = |b: usize| format!("B{b}@{:#x}", p.blocks[b].offset);
                    let mut w: Vec<_> = writes.iter().map(|&b| at(b)).collect();
                    w.sort();
                    eprintln!(
                        "RayQuery LDS: {op} in {} (after a removed write: {}) observes the lifted writes in [{}] [{}]",
                        at(reader),
                        later.contains(&reader),
                        w.join(", "),
                        rt_label()
                    );
                }
                return Err(op);
            }
        }
    }
    Ok((used && readers.is_empty()).then_some(dead_writes))
}

impl Lower<'_> {
    /// The handle of the top-level structure a lifted traversal traces, `load` being the
    /// scalar load of the title's descriptor of it: a root SRV of the slots of
    /// [`TLAS_SLOTS`], which the host binds to its own structure for that descriptor
    /// ([`TopLevelView`], listed in [`Lowered::top_levels`]). Traversals that name one
    /// descriptor share a slot. Refused (the program then keeps its software loops): a
    /// descriptor the host cannot find when it binds ([`Self::top_level_at`]), and a fourth
    /// top level in one program.
    ///
    /// With `VICTORY_NATIVE_RT_TLAS=heap`, upstream's form: the structure at the title's
    /// index of the view heap, where the host writes a view of its own.
    fn top_level(&mut self, load: Site) -> Result<V, Why> {
        if lift::native_rt_tlas_from_heap() {
            let src = Source::Loaded { load, first: 0 };
            return self.handle(load, &src, false, (16, 0));
        }
        let at = self.top_level_at(load)?;
        let same = |t: &TopLevelView| TopLevelView { slot: 0, ..*t } == at;
        let slot = match self.rays.top_levels.iter().find(|t| same(t)) {
            Some(t) => t.slot,
            None => {
                let slot = *TLAS_SLOTS
                    .get(self.rays.top_levels.len())
                    .ok_or("more than three top levels in one program")?;
                self.rays.top_levels.push(TopLevelView { slot, ..at });
                slot
            }
        };
        Ok(self.s.root_srv_handle(slot))
    }

    /// Where the title keeps the descriptor the scalar load at `load` reads, if the host
    /// can work that out when it binds a dispatch (the slot is left 0): a fixed place in a
    /// descriptor table or in the view heap, or one a root constant indexes (alone or
    /// shifted left by a constant). Not a descriptor each lane picks, nor one at an index
    /// the program computes or reads from memory.
    fn top_level_at(&self, load: Site) -> Result<TopLevelView, Why> {
        let a = *self
            .scalar
            .get(&load)
            .ok_or("an untracked top-level descriptor load")?;
        if self.x.res.waterfall.loads.contains(&load) {
            return Err("a top level each lane picks");
        }
        let rp = self
            .x
            .native
            .layout
            .get(a.param)
            .ok_or("a top-level descriptor outside the view heap")?;
        let table_slot = match rp.root {
            RootType::Table => Some(rp.slot),
            RootType::ResourceHeap => None,
            _ => return Err("a top-level descriptor outside the view heap"),
        };
        let index = match a.dynamic {
            None => None,
            Some(v) => Some(
                self.root_constant_index(v)
                    .ok_or("a top level at an index the host does not know when it binds")?,
            ),
        };
        Ok(TopLevelView {
            slot: 0,
            table_slot,
            byte_offset: a.offset,
            index,
        })
    }

    /// `v` as a root constant, or one shifted left by a constant: the title's root
    /// parameter, the dword in it and the shift.
    fn root_constant_index(&self, v: Value) -> Option<(u8, u32, u8)> {
        let constant = |v: Value| {
            let &(param, dword) = self.params.get(&v)?;
            let rp = self.x.native.layout.get(param)?;
            (rp.root == RootType::Constants).then_some((rp.slot, dword))
        };
        if let Some((slot, dword)) = constant(v) {
            return Some((slot, dword, 0));
        }
        let inst = self
            .x
            .p
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find(|i| i.writes.first().is_some_and(|w| w.1 == v))?;
        let Fields::Sop { src, .. } = &inst.fields else {
            return None;
        };
        let [Operand::Scalar { code, .. }, k] = src[..] else {
            return None;
        };
        let shift = match k {
            Operand::Const(c) => crate::resource::inline(c)?,
            Operand::Literal(x) => x,
            _ => return None,
        };
        if inst.name() != "s_lshl_b32" || shift > 31 {
            return None;
        }
        let (slot, dword) = constant(inst.read(Reg::S(code))?)?;
        Some((slot, dword, shift as u8))
    }

    pub(super) fn allocate_queries(&mut self) {
        let loops = &self.lift.loops;
        let Some(last) = loops.iter().map(|r| r.rq_group).max() else {
            return;
        };
        for group in 0..=last {
            let members = || loops.iter().filter(|r| r.rq_group == group);
            let base = members()
                .map(|r| lift::effective_const_ray_flags(r).unwrap_or(0))
                .reduce(|a, b| a & b)
                .expect("dense query groups");
            let two =
                lift::native_rt_two_pass() && members().all(lift::is_two_pass_eligible);
            let flags = if two {
                base | lift::ray_flag::CULL_OPAQUE
            } else {
                base
            };
            let opaque_flags = base | lift::ray_flag::CULL_NON_OPAQUE;
            let lanes = 1; // (no paired form here: one query per host lane)
            self.rays.groups.push(
                (0..lanes)
                    .map(|_| Queries {
                        rq: RayQuery::allocate(&mut self.s, flags),
                        opaque: two.then(|| RayQuery::allocate(&mut self.s, opaque_flags)),
                        flags,
                        opaque_flags,
                    })
                    .collect(),
            );
        }
    }

    pub(super) fn lift_ray_loop(&mut self, idx: usize) -> Result<(), Stop> {
        let rl = &self.lift.loops[idx];
        let exit = self.block[rl.exit_block].expect("lifted loop exit");
        // (VIctory-RTX runs a second traversal for the upper virtual lane of
        // its paired form; this tree has none)
        self.tail[rl.exit_pred] = Some(self.lift_lane(idx, exit)?);
        Ok(())
    }

    fn lift_lane(&mut self, idx: usize, exit: usize) -> Result<usize, Stop> {
        let rl = &self.lift.loops[idx];
        let offset = self.x.p.blocks[rl.entry_block].offset;
        let q = self.rays.groups[rl.rq_group][0];
        let resolve = |this: &mut Self, input: RayInput| match input {
            RayInput::Const(k) => Ok(this.s.m.i32(k)),
            RayInput::Val(v) | RayInput::ShiftedMask(v) => {
                this.i32_of(v).map_err(|w| unsupported(offset, w))
            }
        };
        let tlas = self
            .top_level(rl.tlas_load)
            .map_err(|w| unsupported(offset, w))?;
        let incoming = entry_exec(self.x.p, self.x.st, rl)
            .ok_or_else(|| unsupported(offset, "unresolved RayQuery entry EXEC"))?;
        let sparse = rl
            .active_ray_mask
            .map(|value| {
                self.x
                    .st
                    .masks
                    .get(&value)
                    .copied()
                    .ok_or_else(|| unsupported(offset, "unresolved active RayQuery lane mask"))
            })
            .transpose()?;
        // (VIctory-RTX starts from its counted paired dispatch's launch
        // predicate; here lanes past a count of threads have left already)
        let mut active_ray: Option<V> = None;
        for mask in [Some(incoming), sparse].into_iter().flatten() {
            if mask != Bool::TRUE {
                let lane = self
                    .boolean(mask, self.cur)
                    .map_err(|w| unsupported(offset, w))?;
                active_ray = Some(match active_ray {
                    Some(previous) => self.s.m.bin(self.cur, Bin::And, previous, lane),
                    None => lane,
                });
            }
        }
        let origin = [
            resolve(self, rl.origin[0])?,
            resolve(self, rl.origin[1])?,
            resolve(self, rl.origin[2])?,
        ];
        let t_min = rl.t_min.map(|i| resolve(self, i)).transpose()?;
        let dir = [
            resolve(self, rl.dir[0])?,
            resolve(self, rl.dir[1])?,
            resolve(self, rl.dir[2])?,
        ];
        let t_max = resolve(self, rl.t_max)?;
        let mut dynamic = |input| match input {
            RayInput::Const(_) => Ok(None),
            other => resolve(self, other).map(Some),
        };
        let instance_mask = dynamic(rl.instance_mask)?;
        let ray_flags = dynamic(rl.ray_flags)?;
        let init_min_front_t = match rl.kind {
            RayLoopKind::FrontBackTrack { init_min_front_t } => {
                Some(resolve(self, init_min_front_t)?)
            }
            _ => None,
        };
        let mut anyhit_inits = Vec::new();
        let mut anyhit_entry_dxil = None;
        let mut fallbacks = HashMap::new();
        if let RayLoopKind::AnyHit(ah) = &rl.kind {
            for sv in &ah.state_vars {
                anyhit_inits.push(resolve(self, sv.init)?);
            }
            anyhit_entry_dxil = Some(self.block[ah.entry_block].expect("anyhit entry"));
            for &(_, ci) in &ah.inputs {
                if let CandidateInput::CopyOf(pre) = ci {
                    fallbacks.insert(pre, self.i32_of(pre).map_err(|w| unsupported(offset, w))?);
                }
            }
        }
        for out in &rl.outputs {
            let copy = match out.output {
                RayOutput::CopyOf(pre) => Some(pre),
                _ => None,
            };
            for v in out.fallback.into_iter().chain(copy) {
                if let std::collections::hash_map::Entry::Vacant(entry) = fallbacks.entry(v) {
                    entry.insert(self.i32_of(v).map_err(|w| unsupported(offset, w))?);
                }
            }
        }
        let mut inactive = HashMap::new();
        for out in &rl.outputs {
            if let Some(&old) = self.lift.inactive.get(&out.value) {
                inactive.insert(
                    out.value,
                    self.i32_of(old).map_err(|w| unsupported(offset, w))?,
                );
            }
        }
        let inputs = ResolvedRayInputs {
            inactive,
            rq: q.rq,
            rq_opaque: q.opaque,
            tlas,
            active_ray,
            origin,
            t_min,
            dir,
            t_max,
            instance_mask,
            ray_flags,
            group_const_flags: q.flags,
            group_opaque_const_flags: q.opaque_flags,
            init_min_front_t,
            anyhit_inits,
            anyhit_entry_dxil,
            fallbacks,
        };

        let emitted = lift::emit_ray_loop(&mut self.s, self.cur, exit, rl, &inputs);
        for (val, dxil_v) in emitted.outs {
            self.vals.insert(val, Val::I32(dxil_v));
        }
        if let RayLoopKind::AnyHit(ah) = &rl.kind
            && let Some(pending) = emitted.pending_anyhit
        {
            let rq = q.rq;
            for &(val_id, ci) in &ah.inputs {
                if matches!(
                    ci,
                    CandidateInput::RayT | CandidateInput::Bary(_) | CandidateInput::FrontFace
                ) {
                    self.rays
                        .candidates
                        .insert(val_id, (pending.anyhit_bridge_blk, rq, ci));
                }
            }
            for &(atom_v, const_b) in &ah.const_lane_atoms {
                let bv = self.s.m.bool(const_b);
                self.lane_bits.insert(atom_v, bv);
            }
            self.tail[ah.opacity_block] = Some(pending.anyhit_bridge_blk);
            self.rays.pending.insert(idx, pending);
        }
        let ran = active_ray.unwrap_or_else(|| self.s.m.bool(true));
        self.rays.valid.insert((emitted.tail, q.rq), ran);
        Ok(emitted.tail)
    }

    pub(super) fn finish_anyhit(&mut self, idx: usize) -> Result<(), Stop> {
        let RayLoopKind::AnyHit(ah) = &self.lift.loops[idx].kind else {
            unreachable!()
        };
        let offset = self.x.p.blocks[ah.tail_block].offset;
        let pending = self.rays.pending.remove(&idx).expect("pending AnyHit");
        let mut accept = match self.x.st.masks.get(&ah.accept_mask).copied() {
            Some(bm) => self
                .boolean(bm, self.cur)
                .map_err(|w| unsupported(offset, w))?,
            None => self
                .lane_bits
                .get(&ah.accept_mask)
                .copied()
                .ok_or_else(|| unsupported(offset, "any-hit accept mask"))?,
        };
        if ah.accept_invert {
            let t = self.s.m.bool(true);
            accept = self.s.m.bin(self.cur, Bin::Xor, accept, t);
        }
        let mut next_vals = Vec::with_capacity(ah.state_vars.len());
        for sv in &ah.state_vars {
            next_vals.push(self.i32_of(sv.next).map_err(|w| unsupported(offset, w))?);
        }
        let tail_blk = self.cur;
        self.s.m.terminate(
            tail_blk,
            Term::CondBr(accept, pending.do_commit_blk, pending.latch_blk),
        );
        for k in 0..ah.state_vars.len() {
            let back_val = if let Some(cb) = pending.cand_check_blk {
                self.s.m.set_phi(
                    pending.latch_phis[k],
                    vec![
                        (pending.state_phis[k], cb),
                        (next_vals[k], tail_blk),
                        (next_vals[k], pending.do_commit_blk),
                    ],
                );
                pending.latch_phis[k]
            } else {
                next_vals[k]
            };
            self.s.m.set_phi(
                pending.state_phis[k],
                vec![
                    (pending.init_vals[k], pending.start_blk),
                    (back_val, pending.latch_blk),
                ],
            );
        }
        Ok(())
    }
    pub(super) fn completed_timeout(&mut self, site: Site, guest: V) -> V {
        let Some(&group) = self.lift.timeouts.get(&site) else {
            return guest;
        };
        let rq = self.rays.groups[group][0].rq;
        let traced = self.query_flag(self.cur, rq);
        let no = self.s.m.bool(false);
        self.s.m.select(self.cur, traced, no, guest)
    }
    fn query_flag(&mut self, block: usize, rq: RayQuery) -> V {
        if block == 0 {
            return self.s.m.bool(false);
        }
        *self.rays.valid.entry((block, rq)).or_insert_with(|| {
            let phi = self.s.m.phi(block, self.s.t.i1);
            self.rays.valid_phis.push((block, rq, phi));
            phi
        })
    }

    pub(super) fn finish_query_validity(&mut self) {
        if self.rays.valid_phis.is_empty() {
            return;
        }
        let preds = self.s.m.predecessors();
        while let Some((b, rq, phi)) = self.rays.valid_phis.pop() {
            let incoming = preds[b]
                .iter()
                .map(|&p| (self.query_flag(p, rq), p))
                .collect();
            self.s.m.set_phi(phi, incoming);
        }
    }

    pub(super) fn ray_metadata(
        &mut self,
        b: usize,
        i: usize,
        meta: RayMetaLoad,
    ) -> Result<(), Stop> {
        if meta.candidate || !self.lift.guest_metadata_fallback {
            return self.native_metadata(b, i, meta);
        }
        let inst = &self.x.p.blocks[b].insts[i];
        let q = self.rays.groups[meta.loop_idx][0];
        let traced = self.query_flag(self.cur, q.rq);
        let (guest, native, done) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        self.s
            .m
            .terminate(self.cur, Term::CondBr(traced, native, guest));
        self.cur = guest;
        self.flat(inst, b, i)
            .map_err(|w| unsupported(inst.machine.offset, w))?;
        let words = |l: &mut Self| {
            inst.writes
                .iter()
                .map(|&(_, v)| l.i32_of(v).map_err(|w| unsupported(inst.machine.offset, w)))
                .collect::<Result<Vec<_>, _>>()
        };
        let guest_words = words(self)?;
        let from_guest = self.cur;
        self.s.m.terminate(from_guest, Term::Br(done));
        self.cur = native;
        self.native_metadata(b, i, meta)?;
        let native_words = words(self)?;
        let from_native = self.cur;
        self.s.m.terminate(from_native, Term::Br(done));
        self.cur = done;
        for ((&(_, v), g), n) in inst.writes.iter().zip(guest_words).zip(native_words) {
            let phi = self.s.m.phi(done, self.s.t.i32);
            self.s
                .m
                .set_phi(phi, vec![(g, from_guest), (n, from_native)]);
            self.vals.insert(v, Val::I32(phi));
        }
        Ok(())
    }
    fn native_metadata(&mut self, b: usize, i: usize, meta: RayMetaLoad) -> Result<(), Stop> {
        let inst = &self.x.p.blocks[b].insts[i];
        let guard = self
            .guard(b, i) // (no partial final group kept for barriers here: memory_guard == guard)
            .map_err(|w| unsupported(inst.machine.offset, w))?;
        let q = self.rays.groups[meta.loop_idx][0];
        let n = inst.writes.len();
        // Scalar DXR state queries replace exactly one guest dword. Matrix
        // loads may span rows but cannot cross the 3x4 transform into the ID.
        let width_ok = match meta.kind {
            RayMetaKind::BlasBaseZero => true,
            RayMetaKind::ObjectToWorld(offset) => {
                offset.is_multiple_of(4) && (offset as usize / 4).saturating_add(n) <= 12
            }
            _ => n == 1,
        };
        if !width_ok {
            return Err(unsupported(
                inst.machine.offset,
                "ambiguous RayQuery metadata width",
            ));
        }
        let zero = self.s.m.i32(0);
        let vals = if meta.kind == RayMetaKind::BlasBaseZero {
            vec![zero; n]
        } else {
            let done = self.s.m.new_block();
            let mut edges = Vec::new();
            let can_read = if meta.candidate {
                guard
            } else {
                let valid = self.query_flag(self.cur, q.rq);
                Some(if let Some(g) = guard {
                    self.s.m.bin(self.cur, Bin::And, valid, g)
                } else {
                    valid
                })
            };
            if let Some(g) = can_read {
                let active = self.s.m.new_block();
                self.s.m.terminate(self.cur, Term::CondBr(g, active, done));
                edges.push((vec![zero; n], self.cur));
                self.cur = active;
            }
            if meta.candidate {
                let words =
                    lift::emit_ray_meta_load(&mut self.s, self.cur, q.rq, true, meta.kind, n);
                edges.push((words, self.cur));
            } else {
                for rq in std::iter::once(q.rq).chain(q.opaque) {
                    let hit = self.s.m.new_block();
                    let next = self.s.m.new_block();
                    let status = rq.status(&mut self.s, self.cur);
                    let one = self.s.m.i32(1);
                    let tri = self.s.m.cmp(self.cur, pred::EQ, status, one);
                    self.s.m.terminate(self.cur, Term::CondBr(tri, hit, next));
                    let words = lift::emit_ray_meta_load(&mut self.s, hit, rq, false, meta.kind, n);
                    self.s.m.terminate(hit, Term::Br(done));
                    edges.push((words, hit));
                    self.cur = next;
                }
                edges.push((vec![zero; n], self.cur));
            }
            self.s.m.terminate(self.cur, Term::Br(done));
            self.cur = done;
            (0..n)
                .map(|k| {
                    let phi = self.s.m.phi(done, self.s.t.i32);
                    self.s
                        .m
                        .set_phi(phi, edges.iter().map(|(v, at)| (v[k], *at)).collect());
                    phi
                })
                .collect()
        };
        for (&(reg, _), x) in inst.writes.iter().zip(vals) {
            self.write(inst, reg, x, guard);
        }
        Ok(())
    }
}

// VIctory-RTX's `rayquery_paired_tests.rs`, for this tree's form of wave64 programs.
#[cfg(all(test, host_d3d12))]
#[path = "rayquery_wave64_tests.rs"]
mod wave64_tests;

// Several traversals sharing one per-lane LDS stack, lifted together.
#[cfg(all(test, host_d3d12))]
#[path = "rayquery_multi_tests.rs"]
mod multi_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{ComputeIo, RootParam};

    /// A wave32 compute program of `layout` whose code is `s_mov_b32 s5, 0`, then `body`:
    /// its IR and what the lowering needs of it.
    struct Tops {
        native: NativeProgram,
        p: Program,
        st: Structured,
        io: Io,
        res: Resources,
    }

    fn tops(body: &[u32], layout: Vec<RootParam>) -> Tops {
        let mut words = vec![0xBE85_0380]; // s_mov_b32 s5, 0
        words.extend_from_slice(body);
        words.push(0xBF81_0000); // s_endpgm
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout,
            used: vec![],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
                threads: [32, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = crate::ir::build(&native.code, false, native.vgprs).unwrap();
        let st = crate::structure::structure(&p).unwrap();
        let io = crate::io::raise(&p, &native).unwrap();
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        Tops { native, p, st, io, res }
    }

    impl Tops {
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

        /// The descriptor loads (`s_load_dwordx4`), in program order.
        fn loads(&self) -> Vec<Site> {
            let insts = &self.p.blocks[0].insts;
            (0..insts.len()).filter(|&i| insts[i].name() == "s_load_dwordx4").map(|i| (0, i)).collect()
        }
    }

    /// Root constants in s0..s3 (root parameter 0) and `root` in s4 (root parameter 3).
    fn layout(root: RootType) -> Vec<RootParam> {
        let param = |root, user_data, sgprs, slot| RootParam {
            root,
            table_offset_dwords: 0,
            sgprs,
            base_register: 0,
            user_data,
            slot,
        };
        vec![param(RootType::Constants, 0, 4, 0), param(root, 4, 1, 3)]
    }

    /// `s_load_dwordx4 s[12:15], s[4:5], <soffset> + offset` (`soffset`: an SGPR, or 125 for none).
    fn load_x4(soffset: u32, offset: u32) -> [u32; 2] {
        [0x3d << 26 | 2 << 18 | 12 << 6 | 2, soffset << 25 | offset]
    }

    #[test]
    fn the_host_finds_a_top_level_in_a_table_in_the_heap_or_by_a_root_constant() {
        let at = |body: &[u32], root| {
            let t = tops(body, layout(root));
            let (parts, bad, plan) = (t.parts(), HashMap::new(), LiftPlan::default());
            let l = Lower::new(&parts, &bad, &plan);
            let load = *t.loads().last().unwrap();
            l.top_level_at(load)
        };
        let view = |table_slot, byte_offset, index| TopLevelView {
            slot: 0,
            table_slot,
            byte_offset,
            index,
        };
        // A fixed place in the table at root parameter 3, and in the view heap itself.
        assert_eq!(at(&load_x4(125, 32), RootType::Table), Ok(view(Some(3), 32, None)));
        assert_eq!(at(&load_x4(125, 96), RootType::ResourceHeap), Ok(view(None, 96, None)));
        // The table's entry a root constant counts in bytes (dword 0 of root parameter 0).
        assert_eq!(at(&load_x4(0, 64), RootType::Table), Ok(view(Some(3), 64, Some((0, 0, 0)))));
        // ... and one it counts in descriptors: `s_lshl_b32 s6, s1, 5`.
        let shifted = [&[0x8F06_8501][..], &load_x4(6, 0)].concat();
        assert_eq!(at(&shifted, RootType::Table), Ok(view(Some(3), 0, Some((0, 1, 5)))));
        assert_eq!(at(&shifted, RootType::ResourceHeap), Ok(view(None, 0, Some((0, 1, 5)))));
        // An index the program reads from memory (`s_load_dword s6, s[4:5], 0`) is not known
        // when the host binds: the traversal stays in software.
        let read = [&[0x3d << 26 | 6 << 6 | 2, 125 << 25][..], &load_x4(6, 0)].concat();
        assert_eq!(
            at(&read, RootType::Table),
            Err("a top level at an index the host does not know when it binds")
        );
        // ... and so is one that is twice a root constant (no shift by a constant).
        let doubled = [&[0x8006_0101][..], &load_x4(6, 0)].concat(); // s_add_u32 s6, s1, s1
        assert!(at(&doubled, RootType::Table).is_err());
    }

    #[test]
    fn traversals_of_one_descriptor_share_a_slot_and_a_fourth_top_level_is_refused() {
        let body = [load_x4(125, 32), load_x4(125, 64), load_x4(125, 32), load_x4(125, 96), load_x4(125, 128)].concat();
        let t = tops(&body, layout(RootType::Table));
        let (parts, bad, plan) = (t.parts(), HashMap::new(), LiftPlan::default());
        let mut l = Lower::new(&parts, &bad, &plan);
        let loads = t.loads();
        let handles: Vec<_> = loads[..4].iter().map(|&load| l.top_level(load).unwrap()).collect();
        assert_eq!(handles[0], handles[2], "the same descriptor: the same handle");
        assert!(handles[0] != handles[1] && handles[1] != handles[3] && handles[0] != handles[3]);
        assert_eq!(
            l.rays.top_levels.iter().map(|t| (t.slot, t.byte_offset)).collect::<Vec<_>>(),
            [(TLAS_SLOTS[0], 32), (TLAS_SLOTS[1], 64), (TLAS_SLOTS[2], 96)]
        );
        assert_eq!(l.top_level(loads[4]), Err("more than three top levels in one program"));
        // (the root SRVs the shader declares are those slots)
        assert_eq!(l.s.root_srvs.iter().map(|r| r.0).collect::<Vec<_>>(), TLAS_SLOTS);
    }

    #[test]
    fn live_lds_read_preserves_pretrace_stack_writes() {
        // Two IR blocks: preheader stack sentinel and a traversal stack pop.
        let mut words = vec![
            0xd834_0000u32,
            0x100,
            0xbf82_0000,
            0xd8d8_0000,
            0x0200_0000,
            0xbf81_0000,
        ];
        let make = |words: &[u32]| {
            let code = words
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>();
            crate::ir::build(&code, false, 8).unwrap()
        };
        let entries = HashMap::from([(1, 0)]);
        let skipped = HashSet::new();
        assert_eq!(
            dead_bvh_lds_writes(&make(&words), &entries, &skipped, false, &[]),
            Ok(Some(HashSet::from([(0, 0)])))
        );
        words.splice(2..2, [0xd8d8_0000, 0x0200_0000]); // add a read outside the lifted region
        assert_eq!(
            dead_bvh_lds_writes(&make(&words), &entries, &skipped, false, &[]),
            Ok(None)
        );
        // The same externally visible read also observes a traversal store:
        // software must execute the region, even if the value is read by another lane.
        words.splice(5..5, [0xd834_0000, 0x100]);
        assert_eq!(
            dead_bvh_lds_writes(&make(&words), &entries, &skipped, false, &[]),
            Err("shared LDS across waves")
        );
        assert_eq!(
            dead_bvh_lds_writes(&make(&words), &entries, &skipped, true, &[]),
            Ok(None)
        );
        // A read after the store remains observable even in one physical wave.
        words.splice(
            words.len() - 1..words.len() - 1,
            [0xbf82_0000, 0xd8d8_0000, 0x0200_0000],
        );
        assert_eq!(
            dead_bvh_lds_writes(&make(&words), &entries, &skipped, true, &[]),
            Err("ds_read_b32")
        );
    }
}
