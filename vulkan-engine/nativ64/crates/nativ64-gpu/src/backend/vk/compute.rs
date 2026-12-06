//! Dispatches (chunk 10c, `docs/shaders.md`, Chunk 10c design, part 2): `Dispatch` recorded as
//! a compute pipeline bound with the bindless set, the root block's address pushed (the block
//! is filled from the list's compute root arguments and the CS's layout rows, as for a draw)
//! and `vkCmdDispatch`, followed by the global barrier (simple and correct; finer if a profile
//! asks).
//!
//! A dispatch is skipped, counted by reason in `ReplayStats::dispatch_skips` and logged once,
//! when no compute pipeline is bound, the pipeline did not build (the translator refuses
//! most compute programs until chunk 10c part 1 covers them; the reason is its error), an
//! address of the root block is not GPU memory, or the state is otherwise unusable (no
//! bindless set or arena room, a group count above 65535). Mesh dispatches and indirect
//! executions are not replayed (they stay counted in `ReplayStats::dispatches`).
//!
//! Unordered access views (`View::Unordered` of a texture) reach the shader through binding 1
//! of the bindless set, written by `textures.rs` at the view's registry index; buffers written
//! by a CS need nothing here: title memory is imported host memory.

use super::bindless::{PUSH_STAGES, buffer_view};
use super::draw::{Skip, pipeline_data};
use super::gpumem::GpuMemory;
use super::log_once;
use super::pipeline::Outcome;
use super::pipeline::TypedView;
use super::replay::{VkBackend, global_barrier};
use super::rootblock::{self, RootArgs};
use crate::d3d12::command::Command;
use ash::{Device, vk};

/// Dispatches skipped, by reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchSkips {
    /// No pipeline, not a compute pipeline, or one that did not build.
    pub pipeline: u64,
    /// An address of the root block is not GPU memory.
    pub memory: u64,
    /// Anything else (bindless set, arena, group counts).
    pub state: u64,
}

impl DispatchSkips {
    pub fn total(&self) -> u64 {
        self.pipeline + self.memory + self.state
    }
}

/// The most groups of one dimension (the Vulkan minimum for `maxComputeWorkGroupCount`).
pub(super) const MAX_GROUPS: u32 = 65535;

/// The compute side of a list's state: a fresh `RootArgs` for the compute root signature.
pub(super) fn new_args() -> RootArgs {
    RootArgs::compute()
}

/// For a refused program inspect the descriptors it would actually see. The addresses in
/// the root table are guest data: let the kernel copy the eight-byte slot or return EFAULT,
/// rather than dereference a potentially stale pointer for the sake of a diagnostic.
fn trace_cs_views(serial: u64, args: &RootArgs) {
    // pipeline serial:root slot:comma-separated byte offsets, all decimal
    static QUERY: std::sync::LazyLock<Option<(u64, u32, Vec<u64>)>> =
        std::sync::LazyLock::new(|| {
            let input = std::env::var("NATIV64_TRACE_CS_VIEWS").ok()?;
            let mut parts = input.splitn(3, ':');
            Some((
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts
                    .next()?
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()
                    .ok()?,
            ))
        });
    let Some((wanted, slot, offsets)) = QUERY.as_ref() else {
        return;
    };
    if *wanted != serial {
        return;
    }
    let Some(table) = args.tables.get(slot) else {
        log_once(format!("CS view {serial}: root slot {slot} is unset"));
        return;
    };
    for &off in offsets {
        let Some(addr) = table.checked_add(off) else {
            continue;
        };
        let view = view_index_at(addr).and_then(crate::d3d12::descriptor::view_at);
        use crate::d3d12::descriptor::View;
        if let Some(View::Placed(true, rd, d)) = &view {
            // Keep the console-specific words uninterpreted until their layout is known.
            log_once(format!(
                "CS view {serial} slot {slot} +{off}: placed UAV, resource dimension {}, descriptor[0..10] {:x?}",
                rd[0],
                &d[..10]
            ));
            continue;
        }
        let desc = match view {
            Some(View::Unordered(_, _, Some(d))) if d[1] == 1 => {
                Some(("uav", d[0], d[1], d[4], d[5], d[8]))
            }
            Some(View::Shader(_, Some(d))) if d[1] == 1 => {
                Some(("srv", d[0], d[1], d[6], d[7], d[8]))
            }
            Some(View::Placed(false, _, d)) => Some(("placed srv", d[0], d[1], d[5], d[6], d[7])),
            _ => None,
        };
        log_once(format!(
            "CS view {serial} slot {slot} +{off}: (kind, DXGI format, dimension, count, stride, flags) {desc:?}"
        ));
    }
}

/// Inspect the first attempted dispatch's table ranges before a synchronous build can stall.
/// Metadata only: never read the contents of a constant buffer or storage resource.
fn trace_reflected_tables(
    pd: &crate::d3d12::pipeline::PipelineData,
    args: &RootArgs,
    groups: [u32; 3],
) {
    use crate::d3d12::descriptor::{View, view_at};
    use std::sync::{LazyLock, Once};
    static WANT: LazyLock<Option<u64>> =
        LazyLock::new(|| std::env::var("NATIV64_TRACE_CS_TABLES").ok()?.parse().ok());
    static FIRST: Once = Once::new();
    if *WANT != Some(pd.serial) {
        return;
    }
    FIRST.call_once(|| {
        let Some(blob) = pd.stages.iter().find(|s| s.name == "compute") else {
            return;
        };
        let Ok(shader) = crate::shader::parse(&blob.bytes) else {
            return;
        };
        let Some(rec) = shader.record() else {
            return;
        };
        eprintln!("nativ64-gpu: CS tables {} groups {groups:?}", pd.serial);
        for u in rec.used.iter().filter(|u| u.root_type == 3) {
            let off = u64::from(u.table_offset) * 4;
            let index = args
                .tables
                .get(&u32::from(u.root_slot))
                .and_then(|t| t.checked_add(off))
                .and_then(view_index_at);
            let view = index.and_then(view_at);
            let summary = match view {
                Some(View::Constant(_, n)) => format!("cbv {n} bytes"),
                Some(View::Shader(_, d)) => format!("srv desc {d:x?}"),
                Some(View::Unordered(_, c, d)) => format!("uav counter={} desc {d:x?}", c != 0),
                Some(View::Placed(uav, rd, d)) => format!(
                    "placed uav={uav} resource dimension {} desc prefix {:x?}",
                    rd[0],
                    &d[..8]
                ),
                Some(View::Sampler(_) | View::ConsoleSampler(_)) => "sampler".into(),
                None => "no registered view".into(),
            };
            eprintln!(
                "nativ64-gpu: CS table {} slot {} +{off} registry {index:?}: {summary}",
                pd.serial, u.root_slot
            );
        }
    });
}

/// Reads the registry index of the descriptor at `addr` (guest memory, through the kernel:
/// None when unreadable or not one of our views).
pub(super) fn view_index_at(addr: u64) -> Option<usize> {
    if addr % 4 != 0 {
        return None;
    }
    let mut words = [0u32; 2];
    let dst = libc::iovec {
        iov_base: words.as_mut_ptr().cast(),
        iov_len: 8,
    };
    let src = libc::iovec {
        iov_base: addr as *mut _,
        iov_len: 8,
    };
    // SAFETY: dst is writable, both iovecs are live; the kernel checks src.
    let n = unsafe { libc::process_vm_readv(libc::getpid(), &dst, 1, &src, 1, 0) };
    (n == 8 && words[0] == u32::from_le_bytes(*b"nVEW")).then_some(words[1] as usize)
}

/// The dispatch-time guard of typed `buffer_load_format_x` (R32_UINT) reads: each descriptor
/// the program loads that way must, now, be an ordinary typed buffer SRV of DXGI format 42
/// whose component 0 reads memory component 0 (X), with no raw, structured or unknown flag,
/// 4-byte aligned, a whole number of elements smaller than `u32::MAX` bytes (the GPU table
/// encodes 0xffffffff as unbounded), over memory the device can read. The GPU's record of the
/// view (`record`: the synchronized view table) must exist and agree, so a view registered
/// after the table was written, or one whose memory did not translate, is refused. Anything
/// unset, unreadable, of another kind or rebound refuses the dispatch, whatever the pipeline
/// was built against.
fn check_typed(
    reqs: &[TypedView],
    args: &RootArgs,
    mem: &mut GpuMemory<'_>,
    lookup: &dyn Fn(usize) -> Option<crate::d3d12::descriptor::View>,
    record: &dyn Fn(usize) -> Option<[u8; super::bindless::RECORD]>,
) -> Result<(), Skip> {
    use crate::d3d12::descriptor::View;
    for r in reqs {
        let what = if r.uav { "UAV" } else { "SRV" };
        let at = format!("typed {what} at root slot {} +{}", r.slot, r.offset);
        let Some(table) = args.tables.get(&r.slot) else {
            return Err(Skip::State(format!("{at}: the table is unset")));
        };
        let Some(addr) = table.checked_add(u64::from(r.offset)) else {
            return Err(Skip::State(format!("{at}: address overflow")));
        };
        let Some(index) = view_index_at(addr) else {
            return Err(Skip::State(format!("{at}: no readable view descriptor")));
        };
        let Some(view) = lookup(index) else {
            return Err(Skip::State(format!("{at}: view {index} is not registered")));
        };
        let ordinary = match &view {
            // an ordinary typed buffer SRV, component 0 from memory component 0
            View::Shader(_, Some(d)) if !r.uav => {
                d[1] == 1 && d[0] == 42 && d[2] & 7 == 0 && d[7] == 0 && d[8] == 0
            }
            // an ordinary typed buffer UAV: no counter resource or offset, no flags
            View::Unordered(_, counter, Some(d)) if r.uav => {
                *counter == 0
                    && d[1] == 1
                    && d[0] == 42
                    && d[5] == 0
                    && d[6] == 0
                    && d[7] == 0
                    && d[8] == 0
            }
            _ => false,
        };
        let Some((42, base, size, 4)) = buffer_view(&view).filter(|_| ordinary) else {
            return Err(Skip::State(format!(
                "{at}: not an ordinary R32_UINT typed buffer view of that kind"
            )));
        };
        if size == 0 || size % 4 != 0 || size >= u64::from(u32::MAX) || base % 4 != 0 {
            return Err(Skip::State(format!(
                "{at}: {size} bytes at {base:#x} do not fit a 4-byte aligned bounded view"
            )));
        }
        let Some(m) = mem.translate(base, size) else {
            return Err(Skip::Memory(format!(
                "{at}: {size} bytes at {base:#x} are not readable GPU memory"
            )));
        };
        let word = |rec: &[u8], at: usize| u32::from_le_bytes(rec[at..at + 4].try_into().unwrap());
        let ok = record(index).is_some_and(|rec| {
            word(&rec, 0) == 1
                && word(&rec, 4) == 42
                && u64::from_le_bytes(rec[8..16].try_into().unwrap()) == m.address
                && u64::from(word(&rec, 16)) == size
                && word(&rec, 20) == 4
        });
        if !ok {
            return Err(Skip::State(format!(
                "{at}: the GPU's record of view {index} is missing or differs"
            )));
        }
    }
    Ok(())
}

impl VkBackend<'_> {
    /// Records a `Dispatch`.
    pub(super) fn dispatch_command(&mut self, d: &Device, cb: vk::CommandBuffer, c: &Command) {
        let Command::Dispatch { x, y, z, .. } = c else {
            return;
        };
        match self.try_dispatch(d, cb, [*x, *y, *z]) {
            Ok(()) => self.stats.dispatched += 1,
            Err(s) => {
                let (n, why) = match s {
                    Skip::Pipeline(w) => (&mut self.stats.dispatch_skips.pipeline, w),
                    Skip::Memory(w) => (&mut self.stats.dispatch_skips.memory, w),
                    Skip::Target(w) | Skip::State(w) => (&mut self.stats.dispatch_skips.state, w),
                };
                *n += 1;
                log_once(format!("dispatch skipped: {why}"));
            }
        }
    }

    fn try_dispatch(
        &mut self,
        d: &Device,
        cb: vk::CommandBuffer,
        groups: [u32; 3],
    ) -> Result<(), Skip> {
        let ptr = self.draw.list.pipeline;
        if ptr == 0 {
            return Err(Skip::Pipeline("no pipeline bound".into()));
        }
        // SAFETY: the pointer was recorded from a live pipeline object of ours.
        let Some(pd) = (unsafe { pipeline_data(ptr) }) else {
            return Err(Skip::Pipeline("the bound object is not a pipeline".into()));
        };
        if pd.graphics.is_some() {
            return Err(Skip::Pipeline(
                "a graphics pipeline is bound at a dispatch".into(),
            ));
        }
        // an exact match of the opt-in bundle replaces the built-in translator for this stage
        if let Some(b) = super::nativecs::matching(pd) {
            return self.native_dispatch(d, cb, groups, pd.serial, b);
        }
        trace_cs_views(pd.serial, &self.draw.list.croot);
        trace_reflected_tables(pd, &self.draw.list.croot, groups);
        if self.draw.bindless().is_none() {
            return Err(Skip::State("no bindless descriptor set".into()));
        }
        let draw = &mut self.draw;
        let Some(Some(bl)) = draw.bindless.as_mut() else {
            return Err(Skip::State("no bindless descriptor set".into()));
        };
        let set = bl.set;
        let built = match draw.pipelines.get(bl, &mut draw.samplers, pd, false, &[]) {
            Outcome::Built(b) => b.clone(),
            Outcome::Failed(w) => return Err(Skip::Pipeline(w.clone())),
        };
        if groups.iter().any(|&g| g > MAX_GROUPS) {
            return Err(Skip::State(format!(
                "group counts {groups:?} above {MAX_GROUPS}"
            )));
        }
        let Some(view_table) = self.draw.view_table() else {
            return Err(Skip::State("no view table".into()));
        };
        let views = self.draw.views.as_ref();
        check_typed(
            &built.typed_views,
            &self.draw.list.croot,
            &mut self.draw.mem,
            &crate::d3d12::descriptor::view_at,
            &|i| views.and_then(|v| v.record(i)),
        )?;
        let mem = &mut self.draw.mem;
        let block = rootblock::fill(&built.rows, &self.draw.list.croot, view_table, &mut |a| {
            mem.translate(a, 1).map(|m| m.address)
        })
        .map_err(|e| match e {
            rootblock::FillError::Memory(w) => Skip::Memory(w),
            rootblock::FillError::Layout(w) => Skip::State(w),
        })?;
        let Some((arena, at)) = self.draw.arena_slot() else {
            return Err(Skip::State("no room for the root block".into()));
        };
        arena.write(at, &block);
        let root_address = arena.address + at as u64;
        if groups.contains(&0) {
            return Ok(());
        }
        let bind = vk::PipelineBindPoint::COMPUTE;
        let layout = built.layouts.layout;
        // SAFETY: `cb` is recording outside a rendering instance (`record` ended it); every
        // handle is live until the submission completes.
        unsafe {
            d.cmd_bind_pipeline(cb, bind, built.pipeline);
            let sets: Vec<vk::DescriptorSet> = [Some(set), built.layouts.set1]
                .into_iter()
                .flatten()
                .collect();
            d.cmd_bind_descriptor_sets(cb, bind, layout, 0, &sets, &[]);
            d.cmd_push_constants(
                cb,
                layout,
                PUSH_STAGES & vk::ShaderStageFlags::COMPUTE,
                0,
                &root_address.to_le_bytes(),
            );
            d.cmd_dispatch(cb, groups[0], groups[1], groups[2]);
        }
        global_barrier(d, cb);
        self.note_recorded_pipeline(cb, "compute", pd.serial);
        static TRACE_DISPATCH: std::sync::LazyLock<Option<u64>> =
            std::sync::LazyLock::new(|| std::env::var("NATIV64_TRACE_DISPATCH").ok()?.parse().ok());
        if *TRACE_DISPATCH == Some(pd.serial) {
            log_once(format!("recorded dispatch {} groups {groups:?}", pd.serial));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::bindless::ViewTable;
    use super::super::draw::tests::title_memory;
    use super::super::pipeline::COMPUTE_MODULES;
    use super::super::replay::tests::buffer;
    use super::super::replay::tests::texture;
    use super::super::tests::gpu_or_skip;
    use super::*;
    use crate::d3d12::command::RootView;
    use crate::d3d12::descriptor::{create_unordered_access_view, registry_index_at};
    use crate::d3d12::pipeline::{PIPELINE_IIDS, create_compute};
    use crate::shader::native::RootLayout;

    /// `glslc --target-env=vulkan1.3` of this (a test fixture standing for what the translator
    /// makes of a compute program): 4x2 groups, the root block through the push constant,
    /// user dwords 0 and 1 a buffer address, dword 2 the index of a storage image.
    ///
    /// ```glsl
    /// layout(local_size_x = 4, local_size_y = 2, local_size_z = 1) in;
    /// layout(buffer_reference, std430) buffer Words { uint w[]; };
    /// layout(buffer_reference, std430) readonly buffer Root { uint user[32]; };
    /// layout(push_constant) uniform P { Root root; } pc;
    /// layout(set = 0, binding = 1) uniform writeonly image2D images[];
    /// void main() {
    ///     uint x = gl_GlobalInvocationID.x, y = gl_GlobalInvocationID.y;
    ///     Words out_ = Words(uvec2(pc.root.user[0], pc.root.user[1]));
    ///     uint lin = y * 8 + x;
    ///     out_.w[lin] = 0xCAFE0000u | lin;
    ///     imageStore(images[nonuniformEXT(pc.root.user[2])], ivec2(x, y),
    ///                vec4(1.0, 0.5, 0.0, 1.0));
    /// }
    /// ```
    const WRITER: &[u32] = &[
        0x07230203, 0x00010600, 0x000d000b, 0x0000005a, 0x00000000, 0x00020011, 0x00000001,
        0x00020011, 0x00000038, 0x00020011, 0x000014b5, 0x00020011, 0x000014b6, 0x00020011,
        0x000014bd, 0x00020011, 0x000014e3, 0x0006000b, 0x00000001, 0x4c534c47, 0x6474732e,
        0x3035342e, 0x00000000, 0x0003000e, 0x000014e4, 0x00000001, 0x0008000f, 0x00000005,
        0x00000004, 0x6e69616d, 0x00000000, 0x0000000b, 0x0000001f, 0x00000046, 0x00060010,
        0x00000004, 0x00000011, 0x00000004, 0x00000002, 0x00000001, 0x00030003, 0x00000002,
        0x000001c2, 0x00070004, 0x455f4c47, 0x625f5458, 0x65666675, 0x65725f72, 0x65726566,
        0x0065636e, 0x00090004, 0x455f4c47, 0x625f5458, 0x65666675, 0x65725f72, 0x65726566,
        0x5f65636e, 0x63657675, 0x00000032, 0x00080004, 0x455f4c47, 0x6e5f5458, 0x6e756e6f,
        0x726f6669, 0x75715f6d, 0x66696c61, 0x00726569, 0x000a0004, 0x475f4c47, 0x4c474f4f,
        0x70635f45, 0x74735f70, 0x5f656c79, 0x656e696c, 0x7269645f, 0x69746365, 0x00006576,
        0x00080004, 0x475f4c47, 0x4c474f4f, 0x6e695f45, 0x64756c63, 0x69645f65, 0x74636572,
        0x00657669, 0x00040005, 0x00000004, 0x6e69616d, 0x00000000, 0x00030005, 0x00000008,
        0x00000078, 0x00080005, 0x0000000b, 0x475f6c67, 0x61626f6c, 0x766e496c, 0x7461636f,
        0x496e6f69, 0x00000044, 0x00030005, 0x00000010, 0x00000079, 0x00040005, 0x00000016,
        0x64726f57, 0x00000073, 0x00040006, 0x00000016, 0x00000000, 0x00000077, 0x00040005,
        0x00000018, 0x5f74756f, 0x00000000, 0x00030005, 0x0000001a, 0x00000050, 0x00050006,
        0x0000001a, 0x00000000, 0x746f6f72, 0x00000000, 0x00040005, 0x0000001d, 0x746f6f52,
        0x00000000, 0x00050006, 0x0000001d, 0x00000000, 0x72657375, 0x00000000, 0x00030005,
        0x0000001f, 0x00006370, 0x00030005, 0x00000030, 0x00786469, 0x00030005, 0x00000036,
        0x006e696c, 0x00040005, 0x00000046, 0x67616d69, 0x00007365, 0x00040047, 0x0000000b,
        0x0000000b, 0x0000001c, 0x00040047, 0x00000015, 0x00000006, 0x00000004, 0x00030047,
        0x00000016, 0x00000002, 0x00050048, 0x00000016, 0x00000000, 0x00000023, 0x00000000,
        0x00030047, 0x00000018, 0x000014ec, 0x00030047, 0x0000001a, 0x00000002, 0x00050048,
        0x0000001a, 0x00000000, 0x00000023, 0x00000000, 0x00040047, 0x0000001c, 0x00000006,
        0x00000004, 0x00030047, 0x0000001d, 0x00000002, 0x00040048, 0x0000001d, 0x00000000,
        0x00000018, 0x00050048, 0x0000001d, 0x00000000, 0x00000023, 0x00000000, 0x00030047,
        0x00000046, 0x00000019, 0x00040047, 0x00000046, 0x00000021, 0x00000001, 0x00040047,
        0x00000046, 0x00000022, 0x00000000, 0x00030047, 0x00000048, 0x000014b4, 0x00030047,
        0x0000004a, 0x000014b4, 0x00030047, 0x0000004b, 0x000014b4, 0x00020013, 0x00000002,
        0x00030021, 0x00000003, 0x00000002, 0x00040015, 0x00000006, 0x00000020, 0x00000000,
        0x00040020, 0x00000007, 0x00000007, 0x00000006, 0x00040017, 0x00000009, 0x00000006,
        0x00000003, 0x00040020, 0x0000000a, 0x00000001, 0x00000009, 0x0004003b, 0x0000000a,
        0x0000000b, 0x00000001, 0x0004002b, 0x00000006, 0x0000000c, 0x00000000, 0x00040020,
        0x0000000d, 0x00000001, 0x00000006, 0x0004002b, 0x00000006, 0x00000011, 0x00000001,
        0x00030027, 0x00000014, 0x000014e5, 0x0003001d, 0x00000015, 0x00000006, 0x0003001e,
        0x00000016, 0x00000015, 0x00040020, 0x00000014, 0x000014e5, 0x00000016, 0x00040020,
        0x00000017, 0x00000007, 0x00000014, 0x00030027, 0x00000019, 0x000014e5, 0x0003001e,
        0x0000001a, 0x00000019, 0x0004002b, 0x00000006, 0x0000001b, 0x00000020, 0x0004001c,
        0x0000001c, 0x00000006, 0x0000001b, 0x0003001e, 0x0000001d, 0x0000001c, 0x00040020,
        0x00000019, 0x000014e5, 0x0000001d, 0x00040020, 0x0000001e, 0x00000009, 0x0000001a,
        0x0004003b, 0x0000001e, 0x0000001f, 0x00000009, 0x00040015, 0x00000020, 0x00000020,
        0x00000001, 0x0004002b, 0x00000020, 0x00000021, 0x00000000, 0x00040020, 0x00000022,
        0x00000009, 0x00000019, 0x00040020, 0x00000025, 0x000014e5, 0x00000006, 0x0004002b,
        0x00000020, 0x0000002a, 0x00000001, 0x00040017, 0x0000002d, 0x00000006, 0x00000002,
        0x0004002b, 0x00000020, 0x00000033, 0x00000002, 0x0004002b, 0x00000006, 0x00000038,
        0x00000008, 0x0004002b, 0x00000006, 0x0000003e, 0xcafe0000, 0x00030016, 0x00000042,
        0x00000020, 0x00090019, 0x00000043, 0x00000042, 0x00000001, 0x00000000, 0x00000000,
        0x00000000, 0x00000002, 0x00000000, 0x0003001d, 0x00000044, 0x00000043, 0x00040020,
        0x00000045, 0x00000000, 0x00000044, 0x0004003b, 0x00000045, 0x00000046, 0x00000000,
        0x00040020, 0x00000049, 0x00000000, 0x00000043, 0x00040017, 0x00000050, 0x00000020,
        0x00000002, 0x00040017, 0x00000052, 0x00000042, 0x00000004, 0x0004002b, 0x00000042,
        0x00000053, 0x3f800000, 0x0004002b, 0x00000042, 0x00000054, 0x3f000000, 0x0004002b,
        0x00000042, 0x00000055, 0x00000000, 0x0007002c, 0x00000052, 0x00000056, 0x00000053,
        0x00000054, 0x00000055, 0x00000053, 0x0004002b, 0x00000006, 0x00000057, 0x00000004,
        0x0004002b, 0x00000006, 0x00000058, 0x00000002, 0x0006002c, 0x00000009, 0x00000059,
        0x00000057, 0x00000058, 0x00000011, 0x00050036, 0x00000002, 0x00000004, 0x00000000,
        0x00000003, 0x000200f8, 0x00000005, 0x0004003b, 0x00000007, 0x00000008, 0x00000007,
        0x0004003b, 0x00000007, 0x00000010, 0x00000007, 0x0004003b, 0x00000017, 0x00000018,
        0x00000007, 0x0004003b, 0x00000007, 0x00000030, 0x00000007, 0x0004003b, 0x00000007,
        0x00000036, 0x00000007, 0x00050041, 0x0000000d, 0x0000000e, 0x0000000b, 0x0000000c,
        0x0004003d, 0x00000006, 0x0000000f, 0x0000000e, 0x0003003e, 0x00000008, 0x0000000f,
        0x00050041, 0x0000000d, 0x00000012, 0x0000000b, 0x00000011, 0x0004003d, 0x00000006,
        0x00000013, 0x00000012, 0x0003003e, 0x00000010, 0x00000013, 0x00050041, 0x00000022,
        0x00000023, 0x0000001f, 0x00000021, 0x0004003d, 0x00000019, 0x00000024, 0x00000023,
        0x00060041, 0x00000025, 0x00000026, 0x00000024, 0x00000021, 0x00000021, 0x0006003d,
        0x00000006, 0x00000027, 0x00000026, 0x00000002, 0x00000004, 0x00050041, 0x00000022,
        0x00000028, 0x0000001f, 0x00000021, 0x0004003d, 0x00000019, 0x00000029, 0x00000028,
        0x00060041, 0x00000025, 0x0000002b, 0x00000029, 0x00000021, 0x0000002a, 0x0006003d,
        0x00000006, 0x0000002c, 0x0000002b, 0x00000002, 0x00000004, 0x00050050, 0x0000002d,
        0x0000002e, 0x00000027, 0x0000002c, 0x0004007c, 0x00000014, 0x0000002f, 0x0000002e,
        0x0003003e, 0x00000018, 0x0000002f, 0x00050041, 0x00000022, 0x00000031, 0x0000001f,
        0x00000021, 0x0004003d, 0x00000019, 0x00000032, 0x00000031, 0x00060041, 0x00000025,
        0x00000034, 0x00000032, 0x00000021, 0x00000033, 0x0006003d, 0x00000006, 0x00000035,
        0x00000034, 0x00000002, 0x00000004, 0x0003003e, 0x00000030, 0x00000035, 0x0004003d,
        0x00000006, 0x00000037, 0x00000010, 0x00050084, 0x00000006, 0x00000039, 0x00000037,
        0x00000038, 0x0004003d, 0x00000006, 0x0000003a, 0x00000008, 0x00050080, 0x00000006,
        0x0000003b, 0x00000039, 0x0000003a, 0x0003003e, 0x00000036, 0x0000003b, 0x0004003d,
        0x00000014, 0x0000003c, 0x00000018, 0x0004003d, 0x00000006, 0x0000003d, 0x00000036,
        0x0004003d, 0x00000006, 0x0000003f, 0x00000036, 0x000500c5, 0x00000006, 0x00000040,
        0x0000003e, 0x0000003f, 0x00060041, 0x00000025, 0x00000041, 0x0000003c, 0x00000021,
        0x0000003d, 0x0005003e, 0x00000041, 0x00000040, 0x00000002, 0x00000004, 0x0004003d,
        0x00000006, 0x00000047, 0x00000030, 0x00040053, 0x00000006, 0x00000048, 0x00000047,
        0x00050041, 0x00000049, 0x0000004a, 0x00000046, 0x00000048, 0x0004003d, 0x00000043,
        0x0000004b, 0x0000004a, 0x0004003d, 0x00000006, 0x0000004c, 0x00000008, 0x0004007c,
        0x00000020, 0x0000004d, 0x0000004c, 0x0004003d, 0x00000006, 0x0000004e, 0x00000010,
        0x0004007c, 0x00000020, 0x0000004f, 0x0000004e, 0x00050050, 0x00000050, 0x00000051,
        0x0000004d, 0x0000004f, 0x00040063, 0x0000004b, 0x00000051, 0x00000056, 0x000100fd,
        0x00010038,
    ];

    fn row(root_type: u32, count: u32, first: u8, slot: u8) -> RootLayout {
        RootLayout {
            root_type,
            table_offset: 0,
            user_sgprs: count,
            base_register: 0,
            first_user_dword: first,
            root_slot: slot,
        }
    }

    /// A compute pipeline object whose translation is `module` (None: the blob is garbage and
    /// the real translator decides).
    fn compute_pipeline(module: Option<&[u32]>) -> usize {
        typed_pipeline(module, &[], &[])
    }

    /// As `compute_pipeline`, the program also loading `reqs` (user SGPR, table offset) as
    /// typed R32_UINT buffer SRVs and `uavs` likewise as UAVs; the layout adds the table of parameter 2 at user dword 3.
    fn typed_pipeline(module: Option<&[u32]>, srvs: &[(u16, u32)], uavs: &[(u16, u32)]) -> usize {
        let ptr = compute_from_bytes(&[0; 16]);
        if let Some(words) = module {
            inject_module(ptr, words, srvs, uavs);
        }
        ptr
    }

    fn compute_from_bytes(blob: &[u8]) -> usize {
        let mut desc = [0u8; 24];
        desc[8..16].copy_from_slice(&(blob.as_ptr() as u64).to_le_bytes());
        desc[16..24].copy_from_slice(&(blob.len() as u64).to_le_bytes());
        let mut out = std::ptr::null_mut();
        // SAFETY: a valid description and out pointer.
        let hr = unsafe {
            create_compute(
                std::ptr::null_mut(),
                desc.as_ptr(),
                &PIPELINE_IIDS[0],
                &mut out,
            )
        };
        assert_eq!(hr, 0);
        out as usize
    }

    fn inject_module(ptr: usize, words: &[u32], srvs: &[(u16, u32)], uavs: &[(u16, u32)]) {
        // SAFETY: the object was just made.
        let serial = unsafe { pipeline_data(ptr) }.expect("a pipeline").serial;
        let mut rows = vec![row(1, 2, 0, 0), row(0, 1, 2, 1)];
        if !(srvs.is_empty() && uavs.is_empty()) {
            rows.push(row(3, 1, 3, 2));
        }
        COMPUTE_MODULES.with(|m| {
            m.borrow_mut().insert(
                serial,
                (words.to_vec(), rows, (srvs.to_vec(), uavs.to_vec())),
            )
        });
    }

    /// Use the production pipeline path with local stage bytes, without submitting a dispatch.
    #[test]
    #[ignore = "needs NATIV64_CAPTURED_CS pointing to a local compute stage and a Vulkan GPU"]
    fn build_local_compute_capture() {
        use super::super::{
            bindless::Bindless, device::Gpu, pipeline::Pipelines, sampler::SamplerCache,
        };
        let bytes =
            std::fs::read(std::env::var_os("NATIV64_CAPTURED_CS").expect("local capture")).unwrap();
        let g = Gpu::open().expect("Vulkan device");
        let mut bindless = Bindless::new(&g).unwrap();
        let mut samplers = SamplerCache::new(&g);
        let mut pipes = Pipelines::new(&g);
        let ptr = compute_from_bytes(&bytes);
        // SAFETY: a live pipeline just returned by create_compute.
        let pd = unsafe { pipeline_data(ptr) }.unwrap();
        eprintln!("capture: building {} bytes on {}", bytes.len(), g.name());
        if let Outcome::Failed(why) = pipes.get(&mut bindless, &mut samplers, pd, false, &[]) {
            panic!("capture pipeline: {why}");
        }
        // SAFETY: release the probe's only reference after its final use.
        unsafe {
            crate::xobj::XObject::<crate::d3d12::pipeline::PipelineData>::release(ptr as *mut _)
        };
    }

    /// The commands of a dispatch of two groups: the output buffer `out` (root parameter 0),
    /// the registry index of the storage image (parameter 1), the table that holds its view.
    fn dispatch(pipe: usize, out: u64, index: u32, table: u64) -> Vec<Command> {
        vec![
            Command::SetPipeline { pipeline: pipe },
            Command::RootView {
                compute: true,
                slot: 0,
                view: RootView::Uav,
                address: out,
            },
            Command::RootConstants {
                compute: true,
                slot: 1,
                offset: 0,
                values: vec![index],
            },
            Command::RootTable {
                compute: true,
                slot: 2,
                handle: table,
            },
            Command::Dispatch {
                x: 2,
                y: 1,
                z: 1,
                flags: 0,
            },
        ]
    }

    /// An 8x2 RGBA8 texture (with `flags`), a UAV of it in a table, and the index of the view.
    fn unordered(flags: u32) -> (usize, u64, u32) {
        let tex = texture(8, 2, 28, flags);
        let table = title_memory(&[0u8; 256]);
        // SAFETY: a live resource, no description, a slot in title memory.
        let index = unsafe {
            create_unordered_access_view(
                std::ptr::null_mut(),
                tex as *mut _,
                std::ptr::null_mut(),
                std::ptr::null(),
                table,
            );
            registry_index_at(table)
        };
        (tex, table, index.expect("a registered view"))
    }

    fn words_at(address: u64, n: usize) -> Vec<u32> {
        // SAFETY: title memory of at least `n` words that the test made.
        unsafe { std::slice::from_raw_parts(address as *const u32, n) }.to_vec()
    }

    #[test]
    fn a_dispatch_writes_a_buffer_and_a_storage_image_and_owns_the_image() {
        let Some(g) = gpu_or_skip() else { return };
        let mut b = VkBackend::new(&g);
        let (tex, table, index) = unordered(4);
        let out = title_memory(&[0u8; 64]);
        let pipe = compute_pipeline(Some(WRITER));
        b.execute(&[dispatch(pipe, out, index, table)]);
        assert_eq!(
            (
                b.stats.dispatches,
                b.stats.dispatched,
                b.stats.dispatch_skips.total()
            ),
            (1, 1, 0),
            "{:?}",
            b.stats
        );
        let want: Vec<u32> = (0..16).map(|i| 0xCAFE_0000 | i).collect();
        assert_eq!(words_at(out, 16), want, "the root buffer");
        let r = b.read_back(tex).expect("the image");
        assert_eq!((r.width, r.height), (8, 2));
        for p in r.bytes.chunks(4) {
            assert_eq!((p[0], p[2], p[3]), (255, 0, 255), "{:?}", r.bytes);
            assert!((127..=128).contains(&p[1]), "{:?}", r.bytes);
        }
        let t = b.images[&tex].as_ref().unwrap();
        assert!(
            t.storage && t.gpu_owned,
            "STORAGE usage, and the GPU's from now on"
        );
        // a second submission keeps working (the descriptor and the views are reused)
        b.execute(&[dispatch(pipe, out, index, table)]);
        assert_eq!((b.stats.dispatched, b.stats.dispatch_skips.total()), (2, 0));
    }

    #[test]
    fn an_image_without_unordered_access_reads_the_storage_hole() {
        let Some(g) = gpu_or_skip() else { return };
        let mut b = VkBackend::new(&g);
        let (tex, table, index) = unordered(0);
        let out = title_memory(&[0u8; 64]);
        b.execute(&[dispatch(compute_pipeline(Some(WRITER)), out, index, table)]);
        assert_eq!(b.stats.dispatched, 1, "{:?}", b.stats);
        assert_eq!(
            words_at(out, 2),
            [0xCAFE_0000, 0xCAFE_0001],
            "the buffer is written"
        );
        assert!(!b.images[&tex].as_ref().unwrap().storage);
    }

    #[test]
    fn dispatches_that_cannot_be_replayed_are_counted_by_reason() {
        let Some(g) = gpu_or_skip() else { return };
        let mut b = VkBackend::new(&g);
        let (_, table, index) = unordered(4);
        let go = Command::Dispatch {
            x: 1,
            y: 1,
            z: 1,
            flags: 0,
        };
        // no pipeline
        b.execute(&[vec![go]]);
        // a pipeline the translator does not make a module of (a garbage blob)
        b.execute(&[dispatch(compute_pipeline(None), 0, index, table)]);
        // a root buffer that is not GPU memory
        let ok = compute_pipeline(Some(WRITER));
        b.execute(&[dispatch(ok, 0x10, index, table)]);
        // too many groups
        let mut huge = dispatch(ok, title_memory(&[0u8; 64]), index, table);
        huge.pop();
        huge.push(Command::Dispatch {
            x: 70000,
            y: 1,
            z: 1,
            flags: 0,
        });
        b.execute(&[huge]);
        let s = b.stats.dispatch_skips;
        assert_eq!(
            (
                b.stats.dispatches,
                b.stats.dispatched,
                s.pipeline,
                s.memory,
                s.state
            ),
            (4, 0, 2, 1, 1),
            "{:?}",
            b.stats
        );
    }

    #[test]
    fn compute_and_graphics_root_arguments_are_apart() {
        let mut gfx = RootArgs::default();
        let mut cs = RootArgs::compute();
        for compute in [false, true] {
            let c = Command::RootTable {
                compute,
                slot: 1,
                handle: if compute { 0xc0 } else { 0x90 },
            };
            assert!(gfx.apply(&c) && cs.apply(&c));
        }
        assert_eq!((gfx.tables[&1], cs.tables[&1]), (0x90, 0xc0));
        let sig = |compute| Command::RootSignature {
            compute,
            signature: 7,
        };
        cs.apply(&sig(false));
        assert_eq!(
            cs.tables.len(),
            1,
            "a graphics signature leaves the compute arguments"
        );
        cs.apply(&sig(true));
        assert!(cs.tables.is_empty() && gfx.tables.len() == 1);
    }

    use crate::d3d12::descriptor::{View, create_shader_resource_view};

    /// A typed buffer SRV description: format, dimension 1 (buffer), first element 0, `count`
    /// elements, structure stride and flags as given.
    fn srv_desc(format: u32, count: u32, stride: u32, flags: u32) -> [u32; 10] {
        [format, 1, 0x1688, 0, 0, 0, count, stride, flags, 0]
    }

    fn set_srv(res: usize, desc: Option<[u32; 10]>, slot: u64) {
        // SAFETY: a live resource, a valid description and a slot in title memory.
        unsafe {
            create_shader_resource_view(
                std::ptr::null_mut(),
                res as *mut _,
                desc.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
                slot,
            )
        };
    }

    fn typed_args(table: u64) -> RootArgs {
        let mut args = new_args();
        args.apply(&Command::RootTable {
            compute: true,
            slot: 2,
            handle: table,
        });
        args
    }

    #[test]
    fn typed_requirements_need_one_unique_table_row() {
        use super::super::pipeline::resolve_typed;
        let rows = [row(0, 2, 0, 0), row(3, 1, 2, 5), row(1, 2, 4, 6)];
        let ok = resolve_typed(&[(2, 384), (2, 1600)], false, &rows).unwrap();
        assert_eq!(
            ok.iter().map(|t| (t.slot, t.offset)).collect::<Vec<_>>(),
            [(5, 384), (5, 1600)]
        );
        // a constants SGPR, a root descriptor, an SGPR no row covers, and the middle of a row
        for sgpr in [0, 4, 9] {
            assert!(resolve_typed(&[(sgpr, 0)], false, &rows).is_err(), "{sgpr}");
        }
        let wide = [row(3, 2, 2, 5)];
        assert!(resolve_typed(&[(3, 0)], false, &wide).is_err());
        // two stages repeating one row agree; another meaning for the SGPR does not
        let twice = [row(3, 1, 2, 5), row(3, 1, 2, 5)];
        assert!(resolve_typed(&[(2, 0)], false, &twice).is_ok());
        let clash = [row(3, 1, 2, 5), row(3, 1, 2, 6)];
        assert!(resolve_typed(&[(2, 0)], false, &clash).is_err());
        assert!(resolve_typed(&[], false, &[]).unwrap().is_empty());
    }

    #[test]
    fn the_typed_check_reads_the_current_descriptor() {
        let Some(g) = gpu_or_skip() else { return };
        let mut mem = GpuMemory::new(&g);
        let base = title_memory(&[0u8; 4096]);
        // SAFETY: committed title memory of 4096 bytes.
        let res = buffer(unsafe { std::slice::from_raw_parts_mut(base as *mut u8, 4096) });
        let tex = texture(4, 4, 28, 0);
        let table = title_memory(&[0u8; 256]);
        let want = [TypedView {
            uav: false,
            slot: 2,
            offset: 64,
        }];
        let slot = table + 64;
        let mut views = ViewTable::new(&g).unwrap();
        // the check against the table as last synchronized
        let check = |mem: &mut GpuMemory<'_>, views: &ViewTable<'_>, args: &RootArgs| {
            check_typed(&want, args, mem, &crate::d3d12::descriptor::view_at, &|i| {
                views.record(i)
            })
        };
        let args = typed_args(table);
        // nothing there yet: not a view
        assert!(check(&mut mem, &views, &args).is_err());
        set_srv(res, Some(srv_desc(42, 16, 0, 0)), slot);
        // registered after the table was written: the GPU has no record of it
        assert!(check(&mut mem, &views, &args).is_err());
        views.update(&mut mem);
        assert!(check(&mut mem, &views, &args).is_ok());
        // rebound to the other formats, raw, structured, a texture, no description, too big
        let map = |m: u32| {
            let mut d = srv_desc(42, 16, 0, 0);
            d[2] = m;
            Some(d)
        };
        let bad: [(usize, Option<[u32; 10]>); 14] = [
            // R16_UINT, and component 0 reading Y, Z, W, forced 0 or forced 1 instead of X
            (res, Some(srv_desc(57, 16, 0, 0))),
            (res, map(0x1689)),
            (res, map(0x168a)),
            (res, map(0x168b)),
            (res, map(0x168c)),
            (res, map(0x168d)),
            // a flag this code does not know
            (res, Some(srv_desc(42, 16, 0, 2))),
            (res, Some(srv_desc(41, 16, 0, 0))),
            (res, Some(srv_desc(0, 16, 0, 0))),
            (res, Some(srv_desc(42, 16, 0, 1))),
            (res, Some(srv_desc(42, 16, 4, 0))),
            (res, Some(srv_desc(42, 0, 0, 0))),
            (res, Some(srv_desc(42, 2000, 0, 0))),
            (tex, None),
        ];
        for (r, d) in bad {
            set_srv(r, d, slot);
            views.update(&mut mem);
            assert!(check(&mut mem, &views, &args).is_err(), "{d:?}");
        }
        // the descriptor is read again each time: rebinding back is accepted
        set_srv(res, Some(srv_desc(42, 16, 0, 0)), slot);
        views.update(&mut mem);
        assert!(check(&mut mem, &views, &args).is_ok());
        // an address that is not 4-byte aligned
        let odd = buffer(unsafe { std::slice::from_raw_parts_mut((base + 2) as *mut u8, 64) });
        set_srv(odd, Some(srv_desc(42, 16, 0, 0)), slot);
        views.update(&mut mem);
        assert!(check(&mut mem, &views, &args).is_err());
        set_srv(res, Some(srv_desc(42, 16, 0, 0)), slot);
        views.update(&mut mem);
        // an unset table, an unreadable one, and an offset that overflows
        assert!(check(&mut mem, &views, &new_args()).is_err());
        assert!(check(&mut mem, &views, &typed_args(0x10)).is_err());
        assert!(check(&mut mem, &views, &typed_args(u64::MAX - 8)).is_err());
        // a view that is not a buffer SRV of ours
        assert!(
            check_typed(
                &want,
                &args,
                &mut mem,
                &|_| Some(View::Constant(base, 64)),
                &|_| None
            )
            .is_err()
        );
        assert!(check_typed(&want, &args, &mut mem, &|_| None, &|_| None).is_err());
    }

    #[test]
    fn a_dispatch_is_refused_when_a_typed_load_is_rebound() {
        let Some(g) = gpu_or_skip() else { return };
        let mut b = VkBackend::new(&g);
        let (_, table, index) = unordered(4);
        let out = title_memory(&[0u8; 64]);
        let base = title_memory(&[0u8; 4096]);
        // SAFETY: committed title memory of 4096 bytes.
        let res = buffer(unsafe { std::slice::from_raw_parts_mut(base as *mut u8, 4096) });
        let slot = table + 128;
        // the program loads user SGPR 3's table at byte 128; SGPR 3 is parameter 2's table
        let pipe = typed_pipeline(Some(WRITER), &[(3, 128)], &[]);
        let run = |b: &mut VkBackend<'_>| b.execute(&[dispatch(pipe, out, index, table)]);
        let word0 = || words_at(out, 1)[0];

        // Only emitted commands belong in a failed-submission report.
        b.recorded_pipelines = Some(Default::default());
        // never set: refused, nothing written
        run(&mut b);
        assert!(b.recorded_pipelines.as_ref().unwrap().is_empty());
        assert_eq!(
            (b.stats.dispatched, b.stats.dispatch_skips.state, word0()),
            (0, 1, 0),
            "{:?}",
            b.stats
        );
        set_srv(res, Some(srv_desc(42, 16, 0, 0)), slot);
        run(&mut b);
        assert_eq!(
            (b.stats.dispatched, word0()),
            (1, 0xCAFE_0000),
            "{:?}",
            b.stats
        );
        assert_eq!(b.recorded_pipelines.as_ref().unwrap().len(), 1);
        assert_eq!(b.recorded_pipelines.as_ref().unwrap()[0].0, "compute");
        // rebound to R32_FLOAT: refused again, and the buffer keeps its old contents
        // (written after the zeroing below, so a stale write would show)
        // SAFETY: `out` is 4096 bytes of committed title memory.
        unsafe { (out as *mut u32).write(0) };
        set_srv(res, Some(srv_desc(41, 16, 0, 0)), slot);
        run(&mut b);
        assert_eq!(
            (b.stats.dispatched, b.stats.dispatch_skips.state, word0()),
            (1, 2, 0),
            "{:?}",
            b.stats
        );
        // R16_UINT and a Y source
        let mut y = srv_desc(42, 16, 0, 0);
        y[2] = 0x1689;
        for d in [srv_desc(57, 16, 0, 0), y] {
            set_srv(res, Some(d), slot);
            run(&mut b);
        }
        assert_eq!((b.stats.dispatched, b.stats.dispatch_skips.state), (1, 4));
        // raw, then back to the ordinary view
        set_srv(res, Some(srv_desc(42, 16, 0, 1)), slot);
        run(&mut b);
        assert_eq!((b.stats.dispatched, b.stats.dispatch_skips.state), (1, 5));
        set_srv(res, Some(srv_desc(42, 16, 0, 0)), slot);
        run(&mut b);
        assert_eq!((b.stats.dispatched, word0()), (2, 0xCAFE_0000));
    }

    /// A buffer UAV description: format, dimension 1, first element, count, stride, counter
    /// offset and flags as given.
    fn uav_desc(
        format: u32,
        first: u32,
        count: u32,
        stride: u32,
        counter: u32,
        flags: u32,
    ) -> [u32; 10] {
        [format, 1, first, 0, count, stride, counter, 0, flags, 0]
    }

    fn set_uav(res: usize, counter: usize, desc: [u32; 10], slot: u64) {
        // SAFETY: live resources, a valid description and a slot in title memory.
        unsafe {
            create_unordered_access_view(
                std::ptr::null_mut(),
                res as *mut _,
                counter as *mut _,
                &desc,
                slot,
            )
        };
    }

    #[test]
    fn the_typed_check_tells_uavs_from_srvs() {
        let Some(g) = gpu_or_skip() else { return };
        let mut mem = GpuMemory::new(&g);
        let mut views = ViewTable::new(&g).unwrap();
        let base = title_memory(&[0u8; 4096]);
        // SAFETY: committed title memory of 4096 bytes.
        let res = buffer(unsafe { std::slice::from_raw_parts_mut(base as *mut u8, 4096) });
        let table = title_memory(&[0u8; 256]);
        let slot = table + 64;
        let args = typed_args(table);
        let check = |mem: &mut GpuMemory<'_>, uav: bool, views: &ViewTable<'_>| {
            let want = [TypedView {
                uav,
                slot: 2,
                offset: 64,
            }];
            check_typed(
                &want,
                &args,
                mem,
                &crate::d3d12::descriptor::view_at,
                &|i| views.record(i),
            )
            .is_ok()
        };
        // an ordinary UAV is accepted as a UAV and refused as an SRV
        set_uav(res, 0, uav_desc(42, 0, 16, 0, 0, 0), slot);
        views.update(&mut mem);
        assert!(check(&mut mem, true, &views) && !check(&mut mem, false, &views));
        // the first element and count are honored, with checked bounds (4096 bytes)
        for (first, count, fits) in [
            (1020, 4, true),
            (1021, 4, false),
            (0, 1025, false),
            (u32::MAX, 4, false),
            (0, 0, false),
        ] {
            set_uav(res, 0, uav_desc(42, first, count, 0, 0, 0), slot);
            views.update(&mut mem);
            assert_eq!(check(&mut mem, true, &views), fits, "{first} {count}");
        }
        // counter resource, counter offset, stride, raw, other flags, other formats
        let other = buffer(unsafe { std::slice::from_raw_parts_mut((base + 2048) as *mut u8, 64) });
        let bad = [
            (other, uav_desc(42, 0, 16, 0, 0, 0)),
            (0, uav_desc(42, 0, 16, 0, 16, 0)),
            (0, uav_desc(42, 0, 16, 4, 0, 0)),
            (0, uav_desc(42, 0, 16, 0, 0, 1)),
            (0, uav_desc(42, 0, 16, 0, 0, 2)),
            (0, uav_desc(41, 0, 16, 0, 0, 0)),
            (0, uav_desc(57, 0, 16, 0, 0, 0)),
        ];
        for (counter, d) in bad {
            set_uav(res, counter, d, slot);
            views.update(&mut mem);
            assert!(!check(&mut mem, true, &views), "{counter} {d:?}");
        }
        // swapped: an SRV where a UAV is expected
        set_srv(res, Some(srv_desc(42, 16, 0, 0)), slot);
        views.update(&mut mem);
        assert!(check(&mut mem, false, &views) && !check(&mut mem, true, &views));
        // a view the registry has not seen before: no record until the table is synchronized
        // (an identical view reuses its entry, so the description must be new)
        set_uav(res, 0, uav_desc(42, 0, 24, 0, 0, 0), slot);
        assert!(!check(&mut mem, true, &views));
        views.update(&mut mem);
        assert!(check(&mut mem, true, &views));
    }

    #[test]
    fn a_dispatch_is_refused_when_a_typed_uav_or_swapped_view_is_rebound() {
        let Some(g) = gpu_or_skip() else { return };
        let mut b = VkBackend::new(&g);
        let (_, table, index) = unordered(4);
        let out = title_memory(&[0u8; 64]);
        let base = title_memory(&[0u8; 4096]);
        // SAFETY: committed title memory of 4096 bytes.
        let res = buffer(unsafe { std::slice::from_raw_parts_mut(base as *mut u8, 4096) });
        let (srv, uav) = (table + 128, table + 160);
        let pipe = typed_pipeline(Some(WRITER), &[(3, 128)], &[(3, 160)]);
        let run = |b: &mut VkBackend<'_>| {
            // SAFETY: `out` is committed title memory.
            unsafe { (out as *mut u32).write(0) };
            b.execute(&[dispatch(pipe, out, index, table)]);
            (
                b.stats.dispatched,
                b.stats.dispatch_skips.state,
                words_at(out, 1)[0],
            )
        };
        set_srv(res, Some(srv_desc(42, 16, 0, 0)), srv);
        set_uav(res, 0, uav_desc(42, 0, 16, 0, 0, 0), uav);
        assert_eq!(run(&mut b), (1, 0, 0xCAFE_0000));
        // swapped: the UAV where the SRV is expected and the SRV where the UAV is
        set_uav(res, 0, uav_desc(42, 0, 16, 0, 0, 0), srv);
        set_srv(res, Some(srv_desc(42, 16, 0, 0)), uav);
        assert_eq!(run(&mut b), (1, 1, 0));
        // restored
        set_srv(res, Some(srv_desc(42, 16, 0, 0)), srv);
        set_uav(res, 0, uav_desc(42, 0, 16, 0, 0, 0), uav);
        assert_eq!(run(&mut b), (2, 1, 0xCAFE_0000));
        // the UAV rebound to R32_FLOAT, then with a counter, then raw
        for d in [
            uav_desc(41, 0, 16, 0, 0, 0),
            uav_desc(42, 0, 16, 0, 8, 0),
            uav_desc(42, 0, 16, 0, 0, 1),
        ] {
            set_uav(res, 0, d, uav);
            let (dispatched, _, word) = run(&mut b);
            assert_eq!((dispatched, word), (2, 0), "{d:?}");
        }
        assert_eq!(b.stats.dispatch_skips.state, 4);
        // and back to the ordinary view
        set_uav(res, 0, uav_desc(42, 0, 16, 0, 0, 0), uav);
        assert_eq!(run(&mut b), (3, 4, 0xCAFE_0000));
    }
}
