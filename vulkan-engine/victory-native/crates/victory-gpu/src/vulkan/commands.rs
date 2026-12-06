use super::super::{
    object::This,
    pipeline::vulkan::Plan,
    resource::vulkan::{self, Info},
};
use crate::descriptor;
use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeMap, sync::Arc};
use victory_vulkan::DrawState;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Stream {
    pub at: usize,
    pub size: usize,
    pub stride: u32,
}
#[derive(Clone)]
pub(crate) enum Arg {
    Constants(Vec<u32>),
    Table(u64),
    Address(usize),
}
#[derive(Clone)]
pub(crate) struct Target {
    pub res: Arc<Info>,
    pub view: Option<[u32; 6]>,
}
impl Target {
    pub fn capture(handle: u64, depth: bool) -> Result<Self> {
        let (object, view) =
            descriptor::direct_target(handle, depth).context("invalid-target-record")?;
        Ok(Self {
            res: vulkan::get(object)?,
            view,
        })
    }
}
#[derive(Clone, Copy)]
pub(crate) struct Heap {
    pub start: u64,
    pub count: u32,
    pub step: u32,
}
impl Heap {
    pub fn handle(self, table: u64, offset: u32) -> Result<u64> {
        let h = table
            .checked_add(u64::from(offset))
            .context("table overflow")?;
        let d = h.checked_sub(self.start).context("table before heap")?;
        ensure!(
            d.is_multiple_of(u64::from(self.step))
                && d / u64::from(self.step) < u64::from(self.count),
            "table outside heap"
        );
        Ok(h)
    }
}

#[derive(Default, Clone)]
pub(crate) struct State {
    pub signatures: [usize; 2],
    pub layouts: [Option<Arc<crate::root::vulkan::Layout>>; 2],
    pub plan: Option<Arc<Plan>>,
    pub gfx: BTreeMap<u8, Arg>,
    pub cs: BTreeMap<u8, Arg>,
    pub heaps: [Option<Heap>; 2],
    pub streams: BTreeMap<u32, Stream>,
    pub index: Option<Stream>,
    pub targets: Vec<Target>,
    pub depth: Option<Target>,
    pub dynamic: DrawState,
    /// `OMSetSampleMaskX`'s mask, 16 bits a pixel of a 2x2 quad; `None`: all samples.
    pub sample_mask: Option<u64>,
}
#[derive(Clone, Copy)]
pub(crate) struct Footprint {
    pub offset: usize,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub pitch: u32,
}
impl Footprint {
    pub fn span(&self) -> Result<usize> {
        let f = victory_formats::texture::format(self.format).context("footprint format")?;
        let row = self
            .width
            .div_ceil(f.block)
            .checked_mul(f.bytes)
            .context("footprint row overflow")?;
        let rows = u64::from(self.height.div_ceil(f.block)) * u64::from(self.depth);
        ensure!(
            row > 0 && rows > 0 && row <= self.pitch,
            "invalid footprint"
        );
        Ok(usize::try_from(
            (rows - 1)
                .checked_mul(self.pitch.into())
                .and_then(|n| n.checked_add(row.into()))
                .context("footprint overflow")?,
        )?)
    }
}
#[derive(Clone)]
pub(crate) enum Location {
    Sub(Arc<Info>, u32),
    Linear(Arc<Info>, Footprint),
}
/// What a bottom-of-pipe write stores: a value, or a clock read when the write is encoded on
/// the queue (`crate::queue::Written`'s timestamps).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Word {
    Value(u64),
    /// [`crate::queue::gpu_ticks`].
    GpuTimestamp,
    /// [`crate::queue::system_timestamp`].
    SystemTimestamp,
}
impl Word {
    pub fn now(self) -> u64 {
        match self {
            Word::Value(v) => v,
            Word::GpuTimestamp => crate::queue::gpu_ticks(),
            Word::SystemTimestamp => crate::queue::system_timestamp(),
        }
    }
}
#[derive(Clone)]
pub(crate) enum Command {
    Discard(Arc<Info>),
    Wait(crate::list::ValueWait),
    /// A wait for a memory value at a fence's value, which is not title memory
    /// (`crate::fence::at_value`).
    FenceWait(crate::list::ValueWait, Arc<crate::fence::FenceRef>),
    /// A bottom-of-pipe write of `bytes` at `at`, in a fence's value: lands when the work
    /// recorded before it has run, and wakes what waits for the fence
    /// (`crate::fence::write_into`).
    FenceWrite {
        fence: Arc<crate::fence::FenceRef>,
        at: usize,
        value: u64,
        bytes: usize,
    },
    WriteWord {
        at: usize,
        value: Word,
        bytes: usize,
    },
    CopyAddress {
        dest: usize,
        src: usize,
        bytes: usize,
    },
    TextureCopy {
        src: Location,
        dst: Location,
        to: [u32; 3],
        area: Option<[u32; 6]>,
    },
    WholeCopy {
        src: Arc<Info>,
        dst: Arc<Info>,
    },
    Barrier,
    ClearDepth(Target, u32, f32, u8, Vec<[i32; 4]>),
    Indirect {
        state: State,
        kind: u32,
        stride: u32,
        max: u32,
        arguments: Arc<Info>,
        offset: usize,
        counter: Option<(Arc<Info>, usize)>,
    },
    Draw(State, bool, u32, u32),
    Dispatch(State, [u32; 3]),
    Clear(Target, [f32; 4], Vec<[i32; 4]>),
    Copy {
        dest: Arc<Info>,
        src: Arc<Info>,
        dst_offset: usize,
        src_offset: usize,
        bytes: usize,
    },
    Resolve {
        src_sub: u32,
        dst_sub: u32,
        dest: Arc<Info>,
        src: Arc<Info>,
        format: u32,
    },
}
#[derive(Default)]
pub(crate) struct Recording {
    pub state: State,
    pub ops: Vec<Command>,
    pub closed: bool,
    /// Draws and dispatches left out while recording (no pipeline, mesh, counted in threads):
    /// attempted each time the list is executed ([`super::diag`]).
    pub omitted: [u64; 2],
}
impl Command {
    /// Whether it is a draw or a dispatch, as the diagnostics count them.
    pub fn work(&self) -> Option<super::diag::Work> {
        use super::diag::Work;
        match self {
            Command::Draw(..) | Command::Indirect { kind: 0 | 1, .. } => Some(Work::Draw),
            Command::Dispatch(..) | Command::Indirect { .. } => Some(Work::Dispatch),
            _ => None,
        }
    }
    /// What it is, and its pipeline's shaders, as the diagnostics name them.
    pub fn site(&self) -> (super::diag::Command, Option<Arc<str>>) {
        use super::diag::Command as K;
        let plan = |s: &State| s.plan.as_ref().map(|p| p.name());
        match self {
            Command::Draw(s, ..) => (K::Draw, plan(s)),
            Command::Dispatch(s, _) => (K::Dispatch, plan(s)),
            Command::Indirect { state, kind: 2, .. } => (K::IndirectDispatch, plan(state)),
            Command::Indirect { state, .. } => (K::IndirectDraw, plan(state)),
            Command::Discard(_) => (K::Discard, None),
            Command::Wait(_) | Command::FenceWait(..) => (K::MemoryWait, None),
            Command::FenceWrite { .. } | Command::WriteWord { .. } => (K::ValueWrite, None),
            Command::CopyAddress { .. }
            | Command::TextureCopy { .. }
            | Command::WholeCopy { .. }
            | Command::Copy { .. } => (K::Copy, None),
            Command::Barrier => (K::Barrier, None),
            Command::Clear(..) | Command::ClearDepth(..) => (K::Clear, None),
            Command::Resolve { .. } => (K::Resolve, None),
        }
    }
    /// This thread's diagnostic site names this command until the guard drops.
    pub fn scope(&self) -> super::diag::Scope {
        let (kind, pipeline) = self.site();
        super::diag::scope(|s| {
            s.command = Some(kind);
            s.pipeline = pipeline;
        })
    }
}
impl Recording {
    pub fn new(p: This) -> Self {
        let mut r = Self::default();
        if !p.is_null() {
            r.state.plan = unsafe { crate::pipeline::vulkan::plan(p) };
        }
        r
    }
    pub fn methods(&mut self) -> Result<&mut Self> {
        if self.closed {
            bail!("recording-on-closed-list")
        }
        Ok(self)
    }
}
