//! Water above 30 fps (port plan item 2b, after the shared C++ port's water patches).
//!
//! The title steps its shallow-water solver and its surface-wave solver once per frame with a
//! fixed 1/30 s step, so at 60 fps waves run twice as fast and the solvers cost twice the
//! dispatches. The engine already keeps a 30 Hz ring of its own for both, so the gates here run a
//! solver only when that ring advanced (or the grid origin moved, or the sim was reset):
//!
//! - shallow water (RVA 0xaa2a8c, before `CWaterSim_DispatchAdaptiveSubsteps`): on a frame that
//!   does not step, the height lookup resolve still runs, so the CPU's water-height queries
//!   stay current;
//! - surface waves (RVA 0xaa3f0b, pass 0x29): on a frame that does not step, the two filter
//!   passes that interpolate between history targets still run;
//! - grid scroll (RVA 0x5a76e): the scroll of the two single-buffered textures uses the cells
//!   moved since that buffer last scrolled, not since the last 30 Hz tick, so they no longer
//!   scroll 2x to 4.8x too far.
//!
//! At 30 fps every frame steps, exactly as before. `NATIV64_WATER_STEP=0` leaves all three as
//! the title has them.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use nativ64::image_patch::{Patch, PatchSet, Patcher, is_call_to, rel32};

/// `lea r9,[rsp+0x2c]; mov rcx,rsi; mov rdx,rdi; mov r8d,ebx; call DispatchAdaptiveSubsteps`.
const STEP_SITE: u32 = 0x00aa_2a8c;
const STEP_EXPECT: [u8; 19] = [
    0x4c, 0x8d, 0x4c, 0x24, 0x2c, 0x48, 0x89, 0xf1, 0x48, 0x89, 0xfa, 0x41, 0x89, 0xd8, 0xe8, 0xa1, 0x02, 0x00, 0x00,
];
const ADAPTIVE_SUBSTEPS: u32 = 0x00aa_2d40;
const HEIGHT_LOOKUP: u32 = 0x00aa_3c40;

/// `call GetFrameIndex; mov r14,[rdi+0x2b1a8]; mov eax,eax; mov rbx,[rbx+rax*8]`.
const WAVE_SITE: u32 = 0x00aa_3f0b;
const WAVE_EXPECT: [u8; 18] = [
    0xe8, 0x80, 0x90, 0x3c, 0x04, 0x4c, 0x8b, 0xb7, 0xa8, 0xb1, 0x02, 0x00, 0x89, 0xc0, 0x48, 0x8b, 0x1c, 0xc3,
];
const FRAME_INDEX: u32 = 0x04e6_cf90;
const WAVE_FILTERS: u32 = 0x00aa_411b;

/// `mov eax,[rcx+0x2d2e4]; not eax; and eax,1; vcvttss2si r14d,[..+0x2d2b0]; vcvttss2si ebx,[..+0x2d2b8]`.
const SCROLL_SITE: u32 = 0x0005_a76e;
const SCROLL_EXPECT: [u8; 29] = [
    0x8b, 0x81, 0xe4, 0xd2, 0x02, 0x00, 0xf7, 0xd0, 0x83, 0xe0, 0x01, 0xc5, 0x7a, 0x2c, 0xb4, 0x81, 0xb0, 0xd2, 0x02,
    0x00, 0xc5, 0xfa, 0x2c, 0x9c, 0x81, 0xb8, 0xd2, 0x02, 0x00,
];

// CWaterSimulation fields.
const UPDATE_PENDING: usize = 0x34;
const FIRST_UPDATE: usize = 0x2d1c0;
const GRID_ORIGIN_X_SAMPLES: usize = 0x2d2d0;
const GRID_ORIGIN_Y_SAMPLES: usize = 0x2d2d8;
const GRID_FLAGS: usize = 0x2d2e4;
const WAVE_CURSOR: usize = 0x2d250;
const WAVE_ORIGINS: usize = 0x2d254;
const CELL_SIZE_X: usize = 0x08;
const CELL_SIZE_Y: usize = 0x0c;
const ORIGIN_X: usize = 0x20;
const ORIGIN_Y: usize = 0x28;

// Read by the stubs.
static ADAPTIVE: AtomicU64 = AtomicU64::new(0);
static HEIGHT: AtomicU64 = AtomicU64::new(0);
static STEP_RESUME: AtomicU64 = AtomicU64::new(0);
static FRAME_INDEX_AT: AtomicU64 = AtomicU64::new(0);
static FILTERS: AtomicU64 = AtomicU64::new(0);
static WAVE_RESUME: AtomicU64 = AtomicU64::new(0);
static SCROLL_RESUME: AtomicU64 = AtomicU64::new(0);

static STEPPED: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);
const GATES_PER_LINE: u64 = 1 << 14;

fn on(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

/// What the gates last saw of one simulation.
#[derive(Clone, Copy, Default)]
struct Sim {
    sim: usize,
    grid: Option<(u32, u64)>,
    wave: Option<(u32, u64)>,
}

/// Where one buffer last scrolled to.
#[derive(Clone, Copy, Default)]
struct Scroll {
    key: (usize, usize),
    last: Option<(f32, f32)>,
}

struct Gates {
    sims: [Sim; 4],
    next_sim: usize,
    scrolls: [Scroll; 8],
    next_scroll: usize,
}

impl Gates {
    const fn new() -> Self {
        Gates {
            sims: [Sim { sim: 0, grid: None, wave: None }; 4],
            next_sim: 0,
            scrolls: [Scroll { key: (0, 0), last: None }; 8],
            next_scroll: 0,
        }
    }

    fn sim(&mut self, sim: usize) -> &mut Sim {
        if let Some(i) = self.sims.iter().position(|s| s.sim == sim) {
            return &mut self.sims[i];
        }
        let i = self.next_sim;
        self.next_sim = (i + 1) % self.sims.len();
        self.sims[i] = Sim { sim, ..Sim::default() };
        &mut self.sims[i]
    }

    fn scroll(&mut self, key: (usize, usize)) -> &mut Scroll {
        if let Some(i) = self.scrolls.iter().position(|s| s.key == key) {
            return &mut self.scrolls[i];
        }
        let i = self.next_scroll;
        self.next_scroll = (i + 1) % self.scrolls.len();
        self.scrolls[i] = Scroll { key, last: None };
        &mut self.scrolls[i]
    }

    /// Whether the shallow-water solver steps: on a reset, or when the ring or origin moved.
    fn grid(&mut self, sim: usize, force: bool, flags: u32, origin: u64) -> bool {
        let s = self.sim(sim);
        let step = force || s.grid != Some((flags, origin));
        if step {
            s.grid = Some((flags, origin));
        }
        step
    }

    /// Whether the surface-wave pass steps: on a reset, or when the cursor or origin moved.
    fn wave(&mut self, sim: usize, force: bool, cursor: u32, origins: u64) -> bool {
        let s = self.sim(sim);
        let step = force || s.wave != Some((cursor, origins));
        if step {
            s.wave = Some((cursor, origins));
        }
        step
    }

    /// The whole cells `(dx, dy)` the buffer must scroll by now.
    fn scroll_cells(&mut self, key: (usize, usize), first: bool, origin: (f32, f32), cell: (f32, f32)) -> (i32, i32) {
        let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
        let s = self.scroll(key);
        let Some(last) = s.last.filter(|_| !first) else {
            s.last = Some((finite(origin.0), finite(origin.1)));
            return (0, 0);
        };
        let (mut lx, mut ly) = last;
        let dx = axis_cells(origin.0, &mut lx, cell.0);
        let dy = axis_cells(origin.1, &mut ly, cell.1);
        s.last = Some((lx, ly));
        (dx, dy)
    }
}

/// Whole cells from `last` to `origin`, moving `last` by them; a jump of 65536 cells or more
/// (a teleport) is clamped and `last` snaps to `origin`.
fn axis_cells(origin: f32, last: &mut f32, cell: f32) -> i32 {
    const MAX: f64 = 65536.0;
    if !origin.is_finite() || !cell.is_finite() || cell <= 0.0 {
        *last = if origin.is_finite() { origin } else { 0.0 };
        return 0;
    }
    let delta = (f64::from(origin) - f64::from(*last)) / f64::from(cell);
    if !delta.is_finite() {
        *last = origin;
        return 0;
    }
    if delta.abs() >= MAX {
        *last = origin;
        return (MAX as i32) * if delta < 0.0 { -1 } else { 1 };
    }
    let cells = delta.floor() as i32;
    if cells != 0 {
        *last = (f64::from(*last) + f64::from(cells) * f64::from(cell)) as f32;
    }
    cells
}

static GATES: Mutex<Gates> = Mutex::new(Gates::new());

fn gates() -> std::sync::MutexGuard<'static, Gates> {
    GATES.lock().unwrap_or_else(|e| e.into_inner())
}

unsafe fn read<T: Copy>(sim: *const u8, at: usize) -> T {
    unsafe { sim.add(at).cast::<T>().read_unaligned() }
}

fn counted(step: bool) {
    let (n, other) = if step { (&STEPPED, &HELD) } else { (&HELD, &STEPPED) };
    let n = n.fetch_add(1, Ordering::Relaxed) + 1;
    let total = n + other.load(Ordering::Relaxed);
    if total % GATES_PER_LINE == 0 {
        tracing::info!(
            "water: {} solver steps run, {} held for the 30 Hz tick",
            STEPPED.load(Ordering::Relaxed),
            HELD.load(Ordering::Relaxed)
        );
    }
}

unsafe extern "win64" fn grid_gate(sim: *const u8, first_update: u8) -> u8 {
    if sim.is_null() {
        return 1;
    }
    let (force, flags, origin) = unsafe {
        let force = first_update != 0 || read::<u8>(sim, FIRST_UPDATE) != 0 || read::<u8>(sim, UPDATE_PENDING) != 0;
        let flags: u32 = read(sim, GRID_FLAGS);
        let cur = (flags & 1) as usize * 4;
        let x: u32 = read(sim, GRID_ORIGIN_X_SAMPLES + cur);
        let y: u32 = read(sim, GRID_ORIGIN_Y_SAMPLES + cur);
        (force, flags, u64::from(y) << 32 | u64::from(x))
    };
    let step = gates().grid(sim as usize, force, flags, origin);
    counted(step);
    step as u8
}

unsafe extern "win64" fn wave_gate(sim: *const u8) -> u8 {
    if sim.is_null() {
        return 1;
    }
    let (force, cursor, origins) = unsafe {
        let force = read::<u8>(sim, FIRST_UPDATE) != 0 || read::<u8>(sim, UPDATE_PENDING) != 0;
        (force, read::<u32>(sim, WAVE_CURSOR), read::<u64>(sim, WAVE_ORIGINS))
    };
    gates().wave(sim as usize, force, cursor, origins) as u8
}

unsafe extern "win64" fn scroll_delta(sim: *const u8, buffer: usize) -> u64 {
    if sim.is_null() {
        return 0;
    }
    let (first, origin, cell) = unsafe {
        (
            read::<u8>(sim, FIRST_UPDATE) != 0,
            (read::<f32>(sim, ORIGIN_X), read::<f32>(sim, ORIGIN_Y)),
            (read::<f32>(sim, CELL_SIZE_X), read::<f32>(sim, CELL_SIZE_Y)),
        )
    };
    let (dx, dy) = gates().scroll_cells((sim as usize, buffer), first, origin, cell);
    u64::from(dy as u32) << 32 | u64::from(dx as u32)
}

/// Entered by a jump from [`STEP_SITE`]: rsp as there (16-aligned), rsi the simulation, rdi the
/// context, bl first_update, `[rsp+0x2c]` the 1/30 s step.
#[unsafe(naked)]
unsafe extern "C" fn step_stub() {
    core::arch::naked_asm!(
        "mov rcx, rsi",
        "movzx edx, bl",
        "call {gate}",
        "test al, al",
        "jz 2f",
        "lea r9, [rsp + 0x2c]",
        "mov rcx, rsi",
        "mov rdx, rdi",
        "mov r8d, ebx",
        "call qword ptr [rip + {adaptive}]",
        "jmp qword ptr [rip + {resume}]",
        "2:",
        "mov rcx, rsi",
        "mov rdx, rdi",
        "call qword ptr [rip + {height}]",
        "jmp qword ptr [rip + {resume}]",
        gate = sym grid_gate,
        adaptive = sym ADAPTIVE,
        height = sym HEIGHT,
        resume = sym STEP_RESUME,
    )
}

/// Entered by a jump from [`WAVE_SITE`]: rsp 16-aligned, rdi the simulation, rbx its frame
/// ring (also in rcx), r15/r12/r13 the history indices. The skip path sets r14, ebx and ebp as
/// the title does before its filter passes.
#[unsafe(naked)]
unsafe extern "C" fn wave_stub() {
    core::arch::naked_asm!(
        "push r8",
        "push r9",
        "sub rsp, 0x60",
        "vmovaps [rsp + 0x20], xmm0",
        "vmovaps [rsp + 0x30], xmm1",
        "vmovaps [rsp + 0x40], xmm2",
        "vmovaps [rsp + 0x50], xmm3",
        "mov rcx, rdi",
        "call {gate}",
        "vmovaps xmm0, [rsp + 0x20]",
        "vmovaps xmm1, [rsp + 0x30]",
        "vmovaps xmm2, [rsp + 0x40]",
        "vmovaps xmm3, [rsp + 0x50]",
        "add rsp, 0x60",
        "pop r9",
        "pop r8",
        "test al, al",
        "jz 2f",
        "mov rcx, rbx",
        "call qword ptr [rip + {frame_index}]",
        "mov r14, qword ptr [rdi + 0x2b1a8]",
        "mov eax, eax",
        "mov rbx, qword ptr [rbx + rax*8]",
        "jmp qword ptr [rip + {resume}]",
        "2:",
        "mov r14d, 0x90f",
        "mov ebx, dword ptr [rdi + 0x2d1cc]",
        "shr ebx, 4",
        "mov ebp, dword ptr [rdi + 0x2d1d0]",
        "shr ebp, 4",
        "jmp qword ptr [rip + {filters}]",
        gate = sym wave_gate,
        frame_index = sym FRAME_INDEX_AT,
        resume = sym WAVE_RESUME,
        filters = sym FILTERS,
    )
}

/// Entered by a jump from [`SCROLL_SITE`] right after the prologue: rsp 16-aligned, rcx the
/// simulation, rdx/r8/r9 the context, texture and state buffer (kept). Leaves r14d = dx and
/// ebx = dy.
#[unsafe(naked)]
unsafe extern "C" fn scroll_stub() {
    core::arch::naked_asm!(
        "push rdx",
        "push r8",
        "push r9",
        "sub rsp, 0x68",
        "vmovaps [rsp + 0x20], xmm0",
        "vmovaps [rsp + 0x30], xmm1",
        "vmovaps [rsp + 0x40], xmm2",
        "vmovaps [rsp + 0x50], xmm3",
        "mov rdx, r9",
        "call {delta}",
        "vmovaps xmm0, [rsp + 0x20]",
        "vmovaps xmm1, [rsp + 0x30]",
        "vmovaps xmm2, [rsp + 0x40]",
        "vmovaps xmm3, [rsp + 0x50]",
        "add rsp, 0x68",
        "pop r9",
        "pop r8",
        "pop rdx",
        "mov r14d, eax",
        "shr rax, 32",
        "mov ebx, eax",
        "jmp qword ptr [rip + {resume}]",
        delta = sym scroll_delta,
        resume = sym SCROLL_RESUME,
    )
}

/// `jmp [rip+0]` and `to`.
fn relay(to: u64) -> Vec<u8> {
    let mut code = vec![0xff, 0x25, 0, 0, 0, 0];
    code.extend(to.to_le_bytes());
    code
}

/// `jmp relay` at `rva` over `expect`, the rest `int3`; the relay jumps to `stub`.
fn jump(p: &mut Patcher, name: &str, rva: u32, expect: &[u8], stub: u64) -> Option<Patch> {
    let site = p.base() + u64::from(rva);
    let relay = p.place_code(name, &relay(stub))?;
    let mut new = vec![0xe9];
    new.extend(rel32(site + 5, relay)?);
    new.resize(expect.len(), 0xcc);
    Some(Patch::new(name, rva, expect, &new))
}

pub(super) fn install(p: &mut Patcher, reviewed: bool) -> Result<usize, String> {
    if !reviewed {
        return Err("source PE SHA-256 does not match 1.0.2.1".into());
    }
    if !on(std::env::var("NATIV64_WATER_STEP").ok().as_deref()) {
        return Err("NATIV64_WATER_STEP=0".into());
    }
    let base = p.base();
    let at = |rva: u32| base + u64::from(rva);
    // The calls the stubs make in the title's place must still be the ones they replace.
    let calls = |p: &Patcher, rva: u32, to: u32| p.bytes(rva, 5).is_some_and(|b| is_call_to(b, at(rva), at(to)));
    if !calls(p, STEP_SITE + 14, ADAPTIVE_SUBSTEPS) || !calls(p, WAVE_SITE, FRAME_INDEX) {
        return Err("the solver calls are not where they were reviewed".into());
    }
    ADAPTIVE.store(at(ADAPTIVE_SUBSTEPS), Ordering::Relaxed);
    HEIGHT.store(at(HEIGHT_LOOKUP), Ordering::Relaxed);
    STEP_RESUME.store(at(STEP_SITE) + STEP_EXPECT.len() as u64, Ordering::Relaxed);
    FRAME_INDEX_AT.store(at(FRAME_INDEX), Ordering::Relaxed);
    FILTERS.store(at(WAVE_FILTERS), Ordering::Relaxed);
    WAVE_RESUME.store(at(WAVE_SITE) + WAVE_EXPECT.len() as u64, Ordering::Relaxed);
    SCROLL_RESUME.store(at(SCROLL_SITE) + SCROLL_EXPECT.len() as u64, Ordering::Relaxed);
    let patches = [
        jump(p, "water step gate", STEP_SITE, &STEP_EXPECT, step_stub as *const () as usize as u64),
        jump(p, "water wave gate", WAVE_SITE, &WAVE_EXPECT, wave_stub as *const () as usize as u64),
        jump(p, "water grid scroll", SCROLL_SITE, &SCROLL_EXPECT, scroll_stub as *const () as usize as u64),
    ];
    let patches: Vec<_> = patches.into_iter().collect::<Option<_>>().ok_or("no room for the relays")?;
    let n = patches.len();
    p.apply(&PatchSet {
        name: "water_step".into(),
        patches,
    })
    .map_err(|why| why.to_string())?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_steps_on_ring_or_origin_change_and_on_reset() {
        let mut g = Gates::new();
        assert!(g.grid(1, false, 0, 7), "first sight steps");
        assert!(!g.grid(1, false, 0, 7), "same tick holds");
        assert!(g.grid(1, false, 1, 7), "ring advanced");
        assert!(g.grid(1, false, 1, 8), "origin moved");
        assert!(!g.grid(1, false, 1, 8));
        assert!(g.grid(1, true, 1, 8), "reset or pending forces a step");
        assert!(g.grid(2, false, 1, 8), "another simulation is tracked apart");
        assert!(!g.grid(1, false, 1, 8));
    }

    #[test]
    fn wave_and_grid_are_tracked_apart() {
        let mut g = Gates::new();
        assert!(g.grid(1, false, 3, 0));
        assert!(g.wave(1, false, 3, 0), "the grid's state does not hold the wave");
        assert!(!g.wave(1, false, 3, 0));
        assert!(g.wave(1, false, 4, 0));
    }

    #[test]
    fn at_30_fps_every_frame_steps() {
        let mut g = Gates::new();
        for tick in 0..10u32 {
            assert!(g.grid(1, false, tick, 0));
            assert!(g.wave(1, false, tick % 3, u64::from(tick)));
        }
    }

    #[test]
    fn at_60_fps_every_other_frame_steps() {
        let mut g = Gates::new();
        let steps = (0..20u32).filter(|frame| g.grid(1, false, frame / 2, 0)).count();
        assert_eq!(steps, 10);
    }

    #[test]
    fn slots_recycle_without_mixing() {
        let mut g = Gates::new();
        for sim in 1..=5 {
            assert!(g.grid(sim, false, 0, 0));
        }
        // Slot of sim 1 was reused by sim 5: sim 1 is seen afresh and steps.
        assert!(g.grid(1, false, 0, 0));
        assert!(!g.grid(4, false, 0, 0));
    }

    #[test]
    fn scroll_moves_once_per_cell_crossed() {
        let mut g = Gates::new();
        let key = (1, 0xb190);
        assert_eq!(g.scroll_cells(key, false, (0.0, 0.0), (2.0, 2.0)), (0, 0), "first sight only records");
        assert_eq!(g.scroll_cells(key, false, (1.0, 0.0), (2.0, 2.0)), (0, 0), "under a cell");
        assert_eq!(g.scroll_cells(key, false, (2.5, -2.5), (2.0, 2.0)), (1, -2));
        assert_eq!(g.scroll_cells(key, false, (2.5, -2.5), (2.0, 2.0)), (0, 0), "a still frame does not scroll");
        assert_eq!(g.scroll_cells(key, false, (4.0, -4.0), (2.0, 2.0)), (1, 0));
        assert_eq!(g.scroll_cells(key, true, (100.0, 100.0), (2.0, 2.0)), (0, 0), "first_update resets");
        assert_eq!(g.scroll_cells(key, false, (102.0, 100.0), (2.0, 2.0)), (1, 0));
    }

    #[test]
    fn scroll_buffers_are_tracked_apart() {
        let mut g = Gates::new();
        let (a, b) = ((1, 0xa8), (1, 0xb190));
        g.scroll_cells(a, false, (0.0, 0.0), (1.0, 1.0));
        g.scroll_cells(b, false, (0.0, 0.0), (1.0, 1.0));
        assert_eq!(g.scroll_cells(a, false, (3.0, 0.0), (1.0, 1.0)), (3, 0));
        assert_eq!(g.scroll_cells(b, false, (3.0, 0.0), (1.0, 1.0)), (3, 0), "each buffer scrolls once");
    }

    #[test]
    fn axis_cells_clamps_teleports_and_bad_input() {
        let mut last = 0.0;
        assert_eq!(axis_cells(1e9, &mut last, 1.0), 65536);
        assert_eq!(last, 1e9);
        assert_eq!(axis_cells(-1e9, &mut last, 1.0), -65536);
        let mut last = 5.0;
        assert_eq!(axis_cells(f32::NAN, &mut last, 1.0), 0);
        assert_eq!(last, 0.0);
        let mut last = 5.0;
        assert_eq!(axis_cells(9.0, &mut last, 0.0), 0);
        assert_eq!(last, 9.0);
        let mut last = 0.0;
        assert_eq!(axis_cells(-0.5, &mut last, 1.0), -1, "floor, as the title does");
        assert_eq!(last, -1.0);
    }

    /// Registers a stub is entered with, and the stub to enter.
    #[repr(C)]
    #[derive(Default)]
    struct Entry {
        rcx: u64,
        rdx: u64,
        r8: u64,
        r9: u64,
        rbx: u64,
        rsi: u64,
        rdi: u64,
        rbp: u64,
        r14: u64,
        r15: u64,
        stub: u64,
    }

    /// rbx, rbp, r14, rdx, r8, r9, rsi, rdi, r15 where the stub resumed.
    static mut EXIT: [u64; 9] = [0; 9];
    static CALLS: Mutex<Vec<(&'static str, [u64; 4])>> = Mutex::new(Vec::new());
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    /// Loads `Entry`'s registers on a 16-aligned stack and jumps to its stub; [`land`] returns.
    #[unsafe(naked)]
    unsafe extern "win64" fn drive(_: *const Entry) {
        core::arch::naked_asm!(
            "push rbx", "push rbp", "push rsi", "push rdi", "push r12", "push r13", "push r14", "push r15",
            "sub rsp, 0x48",
            "mov rax, rcx",
            "mov rdx, [rax + 8]", "mov r8, [rax + 16]", "mov r9, [rax + 24]", "mov rbx, [rax + 32]",
            "mov rsi, [rax + 40]", "mov rdi, [rax + 48]", "mov rbp, [rax + 56]", "mov r14, [rax + 64]",
            "mov r15, [rax + 72]", "mov rcx, [rax]",
            "jmp qword ptr [rax + 80]",
        )
    }

    /// Where every stub resumes in these tests: records the registers and unwinds [`drive`].
    #[unsafe(naked)]
    unsafe extern "C" fn land() {
        core::arch::naked_asm!(
            "lea rax, [rip + {exit}]",
            "mov [rax], rbx", "mov [rax + 8], rbp", "mov [rax + 16], r14", "mov [rax + 24], rdx",
            "mov [rax + 32], r8", "mov [rax + 40], r9", "mov [rax + 48], rsi", "mov [rax + 56], rdi",
            "mov [rax + 64], r15",
            "add rsp, 0x48",
            "pop r15", "pop r14", "pop r13", "pop r12", "pop rdi", "pop rsi", "pop rbp", "pop rbx",
            "ret",
            exit = sym EXIT,
        )
    }

    unsafe extern "win64" fn fake_adaptive(a: u64, b: u64, c: u64, d: u64) {
        CALLS.lock().unwrap().push(("adaptive", [a, b, c, d]));
    }
    unsafe extern "win64" fn fake_height(a: u64, b: u64) {
        CALLS.lock().unwrap().push(("height", [a, b, 0, 0]));
    }
    unsafe extern "win64" fn fake_frame_index(a: u64) -> u32 {
        CALLS.lock().unwrap().push(("frame_index", [a, 0, 0, 0]));
        1
    }

    fn run(entry: &Entry) -> ([u64; 9], Vec<(&'static str, [u64; 4])>) {
        let land = land as *const () as usize as u64;
        for at in [&STEP_RESUME, &WAVE_RESUME, &FILTERS, &SCROLL_RESUME] {
            at.store(land, Ordering::Relaxed);
        }
        // The fake filter passes are told apart from the resume by the registers.
        ADAPTIVE.store(fake_adaptive as *const () as usize as u64, Ordering::Relaxed);
        HEIGHT.store(fake_height as *const () as usize as u64, Ordering::Relaxed);
        FRAME_INDEX_AT.store(fake_frame_index as *const () as usize as u64, Ordering::Relaxed);
        CALLS.lock().unwrap().clear();
        unsafe { drive(entry) };
        let exit = unsafe { *(&raw const EXIT) };
        (exit, std::mem::take(&mut *CALLS.lock().unwrap()))
    }

    fn sim() -> Vec<u8> {
        vec![0u8; 0x2e000]
    }

    #[test]
    fn step_stub_steps_then_holds_until_the_ring_moves() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = sim();
        s[GRID_FLAGS] = 5;
        let e = Entry {
            rsi: s.as_mut_ptr() as u64,
            rdi: 0xc0,
            rbx: 0,
            rbp: 0x1111,
            r15: 0x2222,
            stub: step_stub as *const () as usize as u64,
            ..Entry::default()
        };
        let (exit, calls) = run(&e);
        assert_eq!(calls.len(), 1);
        let (what, args) = calls[0];
        assert_eq!(what, "adaptive");
        assert_eq!(&args[..3], [e.rsi, 0xc0, 0]);
        assert_ne!(args[3], 0, "r9 points at the 1/30 s step");
        assert_eq!((exit[1], exit[6], exit[7], exit[8]), (0x1111, e.rsi, 0xc0, 0x2222), "kept registers");
        let (_, calls) = run(&e);
        assert_eq!(calls.iter().map(|c| c.0).collect::<Vec<_>>(), ["height"], "same tick: height lookup only");
        assert_eq!(calls[0].1[..2], [e.rsi, 0xc0]);
        s[GRID_FLAGS] = 6;
        let (_, calls) = run(&e);
        assert_eq!(calls[0].0, "adaptive");
        let (_, calls) = run(&Entry { rbx: 1, ..e });
        assert_eq!(calls[0].0, "adaptive", "first_update in bl forces a step");
        assert_eq!(calls[0].1[2], 1);
    }

    #[test]
    fn wave_stub_steps_or_sets_up_the_filter_passes() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = sim();
        let ring = [0x10u64, 0x20, 0x30];
        s[0x2b1a8..0x2b1b0].copy_from_slice(&0x7777u64.to_le_bytes());
        s[0x2d1cc..0x2d1d0].copy_from_slice(&1920u32.to_le_bytes());
        s[0x2d1d0..0x2d1d4].copy_from_slice(&1088u32.to_le_bytes());
        s[WAVE_CURSOR] = 2;
        let e = Entry {
            rdi: s.as_mut_ptr() as u64,
            rsi: 0xc0,
            rbx: ring.as_ptr() as u64,
            r8: 0x88,
            r9: 0x99,
            r15: 2,
            stub: wave_stub as *const () as usize as u64,
            ..Entry::default()
        };
        let (exit, calls) = run(&e);
        assert_eq!(calls.iter().map(|c| c.0).collect::<Vec<_>>(), ["frame_index"]);
        assert_eq!(calls[0].1[0], e.rbx, "rcx is the frame ring");
        assert_eq!((exit[0], exit[2]), (0x20, 0x7777), "rbx = ring[1], r14 = [rdi+0x2b1a8]");
        let (exit, calls) = run(&e);
        assert!(calls.is_empty(), "same tick: straight to the filter passes");
        assert_eq!((exit[0], exit[1], exit[2]), (1920 >> 4, 1088 >> 4, 0x90f));
        assert_eq!((exit[4], exit[5], exit[7], exit[8]), (0x88, 0x99, e.rdi, 2), "r8, r9, rdi, r15 kept");
    }

    #[test]
    fn scroll_stub_returns_the_cells_in_r14_and_ebx() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = sim();
        s[CELL_SIZE_X..CELL_SIZE_X + 4].copy_from_slice(&2.0f32.to_le_bytes());
        s[CELL_SIZE_Y..CELL_SIZE_Y + 4].copy_from_slice(&2.0f32.to_le_bytes());
        let e = Entry {
            rcx: s.as_mut_ptr() as u64,
            rdx: 0xdd,
            r8: 0x88,
            r9: 0x99,
            stub: scroll_stub as *const () as usize as u64,
            ..Entry::default()
        };
        let (exit, _) = run(&e);
        assert_eq!((exit[0], exit[2]), (0, 0));
        s[ORIGIN_X..ORIGIN_X + 4].copy_from_slice(&4.5f32.to_le_bytes());
        s[ORIGIN_Y..ORIGIN_Y + 4].copy_from_slice(&(-2.0f32).to_le_bytes());
        let (exit, _) = run(&e);
        assert_eq!(exit[2], 2, "r14 = dx");
        assert_eq!(exit[0] as u32 as i32, -1, "ebx = dy");
        assert_eq!((exit[3], exit[4], exit[5]), (0xdd, 0x88, 0x99), "rdx, r8, r9 kept");
    }

    #[test]
    #[ignore = "reads the title's executable: cargo test -- --ignored"]
    fn sites_hold_the_reviewed_bytes() {
        let path = std::env::var_os("NATIV64_TITLE_EXE").filter(|p| !p.is_empty()).unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../title.exe").into()
        });
        let data = std::fs::read(path).expect("the title's executable");
        let pe = nativ64_loader::Pe::parse(&data).unwrap();
        let at = |rva: u32, len: usize| -> &[u8] {
            let s = pe
                .sections
                .iter()
                .find(|s| rva >= s.virtual_address && rva + len as u32 <= s.virtual_address + s.raw_size)
                .unwrap();
            let o = (s.raw_offset + rva - s.virtual_address) as usize;
            &data[o..o + len]
        };
        assert_eq!(at(STEP_SITE, STEP_EXPECT.len()), STEP_EXPECT);
        assert_eq!(at(WAVE_SITE, WAVE_EXPECT.len()), WAVE_EXPECT);
        assert_eq!(at(SCROLL_SITE, SCROLL_EXPECT.len()), SCROLL_EXPECT);
        let base = 0x1_4000_0000u64;
        let a = |rva: u32| base + u64::from(rva);
        assert!(is_call_to(at(STEP_SITE + 14, 5), a(STEP_SITE + 14), a(ADAPTIVE_SUBSTEPS)));
        assert!(is_call_to(at(WAVE_SITE, 5), a(WAVE_SITE), a(FRAME_INDEX)));
        // The height lookup and the filter passes start where the stubs jump.
        assert_eq!(at(HEIGHT_LOOKUP, 4), [0x41, 0x56, 0x56, 0x57], "push r14; push rsi; push rdi");
        assert_eq!(at(WAVE_FILTERS, 8), [0x4a, 0x8b, 0x94, 0xff, 0xe8, 0xd1, 0x02, 0x00], "mov rdx, [rdi+r15*8+0x2d1e8]");
        // The stock code before the filter passes sets r14d, ebx and ebp as the skip path does.
        assert_eq!(at(0x00aa_40b8, 6), [0x41, 0xbe, 0x0f, 0x09, 0x00, 0x00], "mov r14d, 0x90f");
    }
}
