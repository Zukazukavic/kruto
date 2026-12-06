//! Record the arguments consumed by the direct queue. State is copied at a
//! draw, while descriptor table memory is consumed at submission.
use super::*;
use crate::vulkan::{
    commands::{Arg, Command, Heap, Recording, Stream, Target},
    poison,
};
use crate::vulkan::diag::{Command as Site, Work};
use anyhow::{Context, Result, ensure};
use std::sync::Mutex;

fn rec(this: This) -> std::sync::MutexGuard<'static, Recording> {
    unsafe { &*this.cast::<List>() }
        .direct
        .as_ref()
        .unwrap()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
fn update(this: This, op: impl FnOnce(&mut Recording) -> Result<()>) {
    update_as(this, Site::ListState, op)
}
/// [`update`] for a method that records `kind` of work: a refusal or poison in it names that
/// command and the bound pipeline ([`crate::vulkan::diag`]).
fn update_as(this: This, kind: Site, op: impl FnOnce(&mut Recording) -> Result<()>) {
    let mut r = rec(this);
    let _site = crate::vulkan::diag::scope(|s| {
        s.command = Some(kind);
        s.pipeline = r.state.plan.as_ref().map(|p| p.name());
        s.queue = None;
        s.token = 0;
    });
    if let Err(e) = r.methods().and_then(op) {
        poison(format!("list/{e}"));
    }
}
/// A draw or dispatch left out while recording: attempted when the list is executed.
fn omitted(r: &mut Recording, w: crate::vulkan::diag::Work) {
    r.omitted[w as usize] += 1;
}
/// The list's commands, and the draws and dispatches left out while it was recorded.
pub(crate) fn commands(this: This) -> Result<(Vec<Command>, [u64; 2])> {
    let r = rec(this);
    ensure!(r.closed, "execute-open-list");
    Ok((r.ops.clone(), r.omitted))
}
pub(super) fn create(kind: u32, pipeline: This, iid: *const Iid, out: *mut This) -> HRESULT {
    if !matches!(kind, 0 | 2 | 3) {
        return crate::vulkan::refused("command-list-type");
    }
    let mut list = boxed(kind, std::ptr::null(), true);
    list.object = if crate::device::newer() {
        Object::new(&NEWER)
    } else {
        Object::new(&OLD)
    };
    list.direct = Some(Box::new(Mutex::new(Recording::new(pipeline))));
    object::hand_out(LIST, list, iid, &LIST_IIDS, out)
}
fn slice<'a, T>(p: *const T, n: u32) -> Result<&'a [T]> {
    if n == 0 {
        return Ok(&[]);
    }
    ensure!(!p.is_null(), "null argument array");
    Ok(unsafe { std::slice::from_raw_parts(p, n as usize) })
}
extern "win64" fn close(this: This) -> HRESULT {
    let mut r = rec(this);
    if r.closed {
        return E_INVALIDARG;
    }
    r.closed = true;
    S_OK
}
extern "win64" fn reset(this: This, allocator: This, p: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    unsafe { &*this.cast::<List>() }
        .uploads
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *rec(this) = Recording::new(p);
    S_OK
}
extern "win64" fn pipeline(this: This, p: This) {
    update(this, |r| {
        r.state.plan = (!p.is_null())
            .then(|| unsafe { crate::pipeline::vulkan::plan(p) })
            .flatten();
        Ok(())
    });
}
extern "win64" fn topology(this: This, t: u32) {
    update(this, |r| {
        r.state.dynamic.topology = t;
        Ok(())
    });
}
extern "win64" fn viewport(this: This, n: u32, p: *const [f32; 6]) {
    update(this, |r| {
        ensure!(n == 1 && !p.is_null(), "viewport-count");
        r.state.dynamic.viewport = Some(unsafe { p.read_unaligned() });
        Ok(())
    });
}
extern "win64" fn scissor(this: This, n: u32, p: *const [i32; 4]) {
    update(this, |r| {
        ensure!(n == 1 && !p.is_null(), "scissor-count");
        r.state.dynamic.scissor = Some(unsafe { p.read_unaligned() });
        Ok(())
    });
}
extern "win64" fn depth_bounds(this: This, min: f32, max: f32) {
    update(this, |r| {
        r.state.dynamic.depth_bounds = [min, max];
        Ok(())
    });
}
extern "win64" fn stencil(this: This, v: u32) {
    update(this, |r| {
        r.state.dynamic.stencil_reference = v;
        Ok(())
    });
}
extern "win64" fn blend(this: This, v: *const [f32; 4]) {
    update(this, |r| {
        r.state.dynamic.blend_constants = unsafe { v.as_ref() }.copied().unwrap_or([1.; 4]);
        Ok(())
    });
}
#[repr(C)]
#[derive(Clone, Copy)]
struct BufferView {
    address: u64,
    size: u32,
    last: u32,
}
extern "win64" fn vertices(this: This, first: u32, n: u32, p: *const BufferView) {
    update(this, |r| {
        for i in 0..n {
            let slot = first.checked_add(i).context("vertex-slot")?;
            if p.is_null() {
                r.state.streams.remove(&slot);
            } else {
                let v = unsafe { p.add(i as usize).read_unaligned() };
                r.state.streams.insert(
                    slot,
                    Stream {
                        at: v.address as usize,
                        size: v.size as usize,
                        stride: v.last,
                    },
                );
            }
        }
        Ok(())
    });
}
extern "win64" fn indices(this: This, p: *const BufferView) {
    update(this, |r| {
        r.state.index = unsafe { p.as_ref() }.map(|v| Stream {
            at: v.address as usize,
            size: v.size as usize,
            stride: v.last,
        });
        Ok(())
    });
}
extern "win64" fn targets(this: This, n: u32, p: *const u64, single: i32, d: *const u64) {
    update(this, |r| {
        ensure!(n <= 8 && (n == 0 || !p.is_null()), "target-count");
        r.state.targets = (0..n as usize)
            .map(|i| {
                Target::capture(
                    unsafe {
                        if single != 0 {
                            *p + 128 * i as u64
                        } else {
                            *p.add(i)
                        }
                    },
                    false,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        r.state.depth = unsafe { d.as_ref() }
            .filter(|&&h| h != 0)
            .map(|&h| Target::capture(h, true))
            .transpose()?;
        Ok(())
    });
}
extern "win64" fn clear(this: This, h: u64, v: *const [f32; 4], n: u32, p: *const [i32; 4]) {
    update_as(this, Site::Clear, |r| {
        r.ops.push(Command::Clear(
            Target::capture(h, false)?,
            *unsafe { v.as_ref() }.context("null-clear")?,
            slice(p, n)?.to_vec(),
        ));
        Ok(())
    });
}
extern "win64" fn heaps(this: This, n: u32, p: *const This) {
    update(this, |r| {
        r.state.heaps = [None; 2];
        for &h in slice(p, n)? {
            ensure!(!h.is_null(), "null-heap");
            let (start, count, sampler) = crate::descriptor::heap(h).direct_range();
            r.state.heaps[usize::from(sampler)] = Some(Heap {
                start,
                count,
                step: if sampler { 16 } else { 32 },
            });
        }
        Ok(())
    });
}
extern "win64" fn rootsig<const CS: bool>(this: This, p: This) {
    update(this, |r| {
        let i = usize::from(CS);
        if r.state.signatures[i] != p as usize {
            r.state.signatures[i] = p as usize;
            r.state.layouts[i] = crate::root::vulkan::layout(p);
            if CS {
                r.state.cs.clear();
            } else {
                r.state.gfx.clear();
            }
        }
        Ok(())
    });
}
extern "win64" fn root<const CS: bool, const KIND: u32>(this: This, slot: u32, v: u64) {
    update(this, |r| {
        r.state.layouts[usize::from(CS)]
            .as_ref()
            .context("unbound-root-signature")?
            .set_slot(slot, KIND, 0)?;
        let args = if CS {
            &mut r.state.cs
        } else {
            &mut r.state.gfx
        };
        args.insert(
            u8::try_from(slot)?,
            if KIND == 0 {
                Arg::Table(v)
            } else {
                Arg::Address(v as usize)
            },
        );
        Ok(())
    });
}
extern "win64" fn constants<const CS: bool>(
    this: This,
    slot: u32,
    n: u32,
    v: *const u32,
    offset: u32,
) {
    update(this, |r| {
        let end = offset.checked_add(n).context("constant range")?;
        r.state.layouts[usize::from(CS)]
            .as_ref()
            .context("unbound-root-signature")?
            .set_slot(slot, 1, end)?;
        let args = if CS {
            &mut r.state.cs
        } else {
            &mut r.state.gfx
        };
        let a = args
            .entry(u8::try_from(slot)?)
            .or_insert_with(|| Arg::Constants(vec![]));
        if !matches!(a, Arg::Constants(_)) {
            *a = Arg::Constants(vec![]);
        }
        if let Arg::Constants(data) = a {
            data.resize(data.len().max(end as usize), 0);
            data[offset as usize..end as usize].copy_from_slice(slice(v, n)?);
        }
        Ok(())
    });
}
extern "win64" fn constant<const CS: bool>(this: This, slot: u32, v: u32, offset: u32) {
    constants::<CS>(this, slot, 1, &v, offset);
}
extern "win64" fn draw(this: This, count: u32, instances: u32, first: u32, start_instance: u32) {
    draw_impl(this, false, count, instances, first, 0, start_instance);
}
extern "win64" fn indexed(
    this: This,
    count: u32,
    instances: u32,
    first: u32,
    base: i32,
    start_instance: u32,
) {
    draw_impl(this, true, count, instances, first, base, start_instance);
}
fn draw_impl(
    this: This,
    indexed: bool,
    count: u32,
    instances: u32,
    first: u32,
    base: i32,
    start_instance: u32,
) {
    update_as(this, Site::Draw, |r| {
        if without_pipeline(&r.state, "list/draw-without-pipeline") {
            omitted(r, Work::Draw);
            return Ok(());
        }
        drawn_under_mask(&r.state);
        let mut s = r.state.clone();
        s.dynamic.instance_count = instances;
        s.dynamic.base_vertex = base;
        s.dynamic.first_instance = start_instance;
        r.ops.push(Command::Draw(s, indexed, first, count));
        Ok(())
    });
}
/// A draw or dispatch with no pipeline bound, because the title's PSO creation was refused
/// (`pipeline/<reason>`, E_NOTIMPL and a null PSO) and the title went on without it: left out
/// and counted as `counter`, as the reference host leaves out draws without a host pipeline.
/// (It failed the submission at capture, which poisoned the queue.)
fn without_pipeline(s: &crate::vulkan::commands::State, counter: &str) -> bool {
    let without = s.plan.is_none();
    if without {
        crate::vulkan::refused(counter);
    }
    without
}
extern "win64" fn dispatch(this: This, x: u32, y: u32, z: u32) {
    update_as(this, Site::Dispatch, |r| {
        if without_pipeline(&r.state, "list/dispatch-without-pipeline") {
            omitted(r, Work::Dispatch);
            return Ok(());
        }
        r.ops.push(Command::Dispatch(r.state.clone(), [x, y, z]));
        Ok(())
    });
}
extern "win64" fn copy(this: This, dst: This, off: u64, src: This, from: u64, n: u64) {
    update_as(this, Site::Copy, |r| {
        r.ops.push(Command::Copy {
            dest: crate::resource::vulkan::get(dst as usize)?,
            src: crate::resource::vulkan::get(src as usize)?,
            dst_offset: off as usize,
            src_offset: from as usize,
            bytes: n as usize,
        });
        Ok(())
    });
}
extern "win64" fn resolve(this: This, dst: This, ds: u32, src: This, ss: u32, format: u32) {
    update_as(this, Site::Resolve, |r| {
        r.ops.push(Command::Resolve {
            src_sub: ss,
            dst_sub: ds,
            dest: crate::resource::vulkan::get(dst as usize)?,
            src: crate::resource::vulkan::get(src as usize)?,
            format,
        });
        Ok(())
    });
}
/// `ResourceBarrier(count, barriers)`, which returns the console's barrier "actions": none,
/// as on the reference host. Every recorded command already ends with a full memory barrier,
/// so a barrier is a point in the list's order (`Command::Barrier`). Of a split barrier, the
/// first half (BEGIN_ONLY) orders nothing and the second (END_ONLY) is the barrier. A type or
/// flag not known is counted (`list/unknown-barrier`) and taken as a full barrier, which orders
/// at least as much.
extern "win64" fn barrier(
    this: This,
    n: u32,
    p: *const windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER,
) -> u32 {
    const BEGIN_ONLY: i32 = 1;
    const END_ONLY: i32 = 2;
    update_as(this, Site::Barrier, |r| {
        let mut order = false;
        for b in slice(p, n)? {
            match (b.Type.0, b.Flags.0) {
                (0..=2, 0 | END_ONLY) => order = true,
                (0..=2, BEGIN_ONLY) => {}
                _ => {
                    crate::vulkan::refused("list/unknown-barrier");
                    order = true;
                }
            }
        }
        if order {
            r.ops.push(Command::Barrier);
        }
        Ok(())
    });
    0
}
/// Pipeline syncs at the top and bottom of the pipe `(flags, control, address, size)`: waits
/// for earlier work and cache flushes. A point in the list's order, as a barrier ([`barrier`]).
extern "win64" fn sync(this: This, _flags: u32, _control: u32, _address: u64, _size: u64) {
    update_as(this, Site::Barrier, |r| {
        r.ops.push(Command::Barrier);
        Ok(())
    });
}
/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: each query's result is written
/// into the buffer when the work recorded before it has run, with the reference host's values
/// (no query runs on the card): occlusion counts a million samples, binary occlusion visible,
/// a timestamp the GPU clock then (`crate::queue::gpu_ticks`), anything wider its first 8 bytes
/// zero and the rest as it was written in 8-byte pieces of zeros. A range outside the buffer is
/// counted (`list/resolve-query-range`) and written nowhere, as the reference host skips it.
extern "win64" fn resolve_queries(
    this: This,
    _heap: This,
    kind: u32,
    _first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    use crate::vulkan::commands::Word;
    update_as(this, Site::ValueWrite, |r| {
        let res = crate::resource::vulkan::get(buffer as usize)?;
        let (what, bytes) = match kind {
            0 => (Word::Value(1 << 20), 8),
            1 => (Word::Value(1), 8),
            2 => (Word::GpuTimestamp, 8),
            3 => (Word::Value(0), 88),
            _ => (Word::Value(0), 16),
        };
        let inside = offset
            .checked_add(u64::from(count) * bytes)
            .is_some_and(|end| end <= res.size as u64);
        if res.texture.is_some() || !inside {
            crate::vulkan::refused("list/resolve-query-range");
            return Ok(());
        }
        for i in 0..u64::from(count) {
            for piece in 0..bytes / 8 {
                r.ops.push(Command::WriteWord {
                    at: res.address + usize::try_from(offset + i * bytes + piece * 8)?,
                    value: if piece == 0 { what } else { Word::Value(0) },
                    bytes: 8,
                });
            }
        }
        Ok(())
    });
}
/// `DispatchMesh(x, y, z)` and `DispatchMeshX(x, flags, indirect, payload)`: this host makes no
/// mesh pipelines (their PSOs are refused at creation), so the dispatch draws nothing and is
/// counted (`list/mesh-dispatch`); the list goes on.
extern "win64" fn dispatch_mesh(this: This, _x: u32, _y: u32, _z: u32) {
    mesh_left_out(this);
}
extern "win64" fn dispatch_mesh_x(this: This, _x: u32, _flags: u64, _indirect: u64, _payload: u64) {
    mesh_left_out(this);
}
fn mesh_left_out(this: This) {
    let mut r = rec(this);
    let _site = crate::vulkan::diag::scope(|s| {
        s.command = Some(Site::MeshDispatch);
        s.pipeline = r.state.plan.as_ref().map(|p| p.name());
        s.queue = None;
        s.token = 0;
    });
    // A mesh pipeline draws.
    omitted(&mut r, Work::Draw);
    crate::vulkan::refused("list/mesh-dispatch");
}
extern "win64" fn clear_depth(
    this: This,
    h: u64,
    flags: u32,
    z: f32,
    stencil: u8,
    n: u32,
    rects: *const [i32; 4],
) {
    update_as(this, Site::Clear, |r| {
        ensure!(flags != 0 && flags & !3 == 0, "clear-depth-flags");
        r.ops.push(Command::ClearDepth(
            Target::capture(h, true)?,
            flags,
            z,
            stencil,
            slice(rects, n)?.to_vec(),
        ));
        Ok(())
    });
}
extern "win64" fn indirect(
    this: This,
    sign: This,
    max: u32,
    args: This,
    off: u64,
    counter: This,
    counter_offset: u64,
) {
    update_as(this, Site::IndirectDraw, |r| {
        let (stride, fields) = crate::signature::layout(sign).context("null-indirect-signature")?;
        let [[kind, ..]] = fields else {
            anyhow::bail!("compound-indirect-signature")
        };
        let kind = if *kind == 105 { 2 } else { *kind };
        let width = match kind {
            0 => 16,
            1 => 20,
            2 => 12,
            _ => anyhow::bail!("indirect-argument-kind"),
        };
        ensure!(
            stride >= width && stride.is_multiple_of(4) && off.is_multiple_of(4),
            "indirect-stride"
        );
        let arguments = crate::resource::vulkan::get(args as usize)?;
        if max == 0 {
            return Ok(());
        }
        let named = if kind == 2 {
            "list/dispatch-without-pipeline"
        } else {
            "list/draw-without-pipeline"
        };
        if without_pipeline(&r.state, named) {
            omitted(r, if kind == 2 { Work::Dispatch } else { Work::Draw });
            return Ok(());
        }
        let end = off
            .checked_add(u64::from(max - 1) * u64::from(stride))
            .and_then(|x| x.checked_add(u64::from(width)))
            .context("indirect range overflow")?;
        ensure!(
            arguments.texture.is_none() && end <= arguments.size as u64,
            "indirect-range"
        );
        let counter = if counter.is_null() {
            None
        } else {
            let c = crate::resource::vulkan::get(counter as usize)?;
            ensure!(
                counter_offset.is_multiple_of(4)
                    && counter_offset
                        .checked_add(4)
                        .is_some_and(|n| n <= c.size as u64),
                "indirect-count-range"
            );
            Some((c, counter_offset as usize))
        };
        if kind != 2 {
            drawn_under_mask(&r.state);
        }
        r.ops.push(Command::Indirect {
            state: r.state.clone(),
            kind,
            stride,
            max,
            arguments,
            offset: off as usize,
            counter,
        });
        Ok(())
    })
}
fn location(p: *const CopyLocation) -> Result<crate::vulkan::commands::Location> {
    use crate::vulkan::commands::Location;
    ensure!(!p.is_null(), "null copy location");
    let r = crate::resource::vulkan::get(unsafe { (*p).resource } as usize)?;
    match unsafe { (*p).kind } {
        0 => Ok(Location::Sub(r, unsafe {
            (&raw const (*p).footprint).cast::<u32>().read_unaligned()
        })),
        1 => {
            let f = crate::resource::vulkan::footprint(unsafe { &(*p).footprint });
            ensure!(
                r.texture.is_none() && f.offset.checked_add(f.span()?).is_some_and(|e| e <= r.size),
                "footprint outside resource"
            );
            Ok(Location::Linear(r, f))
        }
        _ => anyhow::bail!("copy-location-kind"),
    }
}
extern "win64" fn copy_texture(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    area: *const [u32; 6],
) {
    update_as(this, Site::Copy, |r| {
        r.ops.push(Command::TextureCopy {
            src: location(src)?,
            dst: location(dst)?,
            to: [x, y, z],
            area: unsafe { area.as_ref() }.copied(),
        });
        Ok(())
    });
}
extern "win64" fn copy_texture_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    area: *const [u32; 6],
    flags: u32,
) {
    // The reference host ignores the console's copy flags; they are counted here.
    if flags != 0 {
        crate::vulkan::refused("list/copy-texture-flags");
    }
    copy_texture(this, dst, x, y, z, src, area)
}
extern "win64" fn copy_whole(this: This, dst: This, src: This) {
    update_as(this, Site::Copy, |r| {
        let src = crate::resource::vulkan::get(src as usize)?;
        let dest = crate::resource::vulkan::get(dst as usize)?;
        if src.texture.is_none() && dest.texture.is_none() {
            ensure!(src.size == dest.size, "whole buffer size mismatch");
            let bytes = src.size;
            r.ops.push(Command::Copy {
                src,
                dest,
                src_offset: 0,
                dst_offset: 0,
                bytes,
            });
        } else {
            r.ops.push(Command::WholeCopy { src, dst: dest });
        }
        Ok(())
    });
}
extern "win64" fn copy_whole_x(this: This, dst: This, src: This, flags: u32) {
    // The reference host ignores the console's copy flags; they are counted here.
    if flags != 0 {
        crate::vulkan::refused("list/copy-resource-flags");
    }
    copy_whole(this, dst, src);
}
/// The bottom-of-pipe value writes `(address, value, flush, flags)`, 32 and 64 bits. The flush
/// asks for caches to be written back first: every recorded command here ends with a full
/// memory barrier, so they are. Flags 1 and 2 of the 64-bit form write the GPU and the system
/// timestamps, read when the write is encoded on the queue, as the reference host writes them
/// when its list has run; other flags write the value, as there, and are counted
/// (`list/value-write-flags`).
extern "win64" fn write_value<const WIDE: bool>(
    this: This,
    address: u64,
    value: u64,
    _flush: u32,
    flags: u32,
) {
    use crate::vulkan::commands::Word;
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    update_as(this, Site::ValueWrite, |r| {
        let word = match (WIDE, flags) {
            (_, 0) => Word::Value(value),
            (true, GPU_TIMESTAMP) => Word::GpuTimestamp,
            (true, SYSTEM_TIMESTAMP) => Word::SystemTimestamp,
            _ => {
                crate::vulkan::refused("list/value-write-flags");
                Word::Value(value)
            }
        };
        let bytes = if WIDE { 8 } else { 4 };
        ensure!(
            address != 0 && address.is_multiple_of(bytes as u64),
            "unaligned-value-write"
        );
        // A fence's value (the console hands out its address): written in queue order, and
        // what waits for the fence is woken then, as the reference host's
        // `crate::fence::written` does (VIctory-NVIDIA PR #906).
        if let Some(fence) = crate::fence::at_value(usize::try_from(address)?, bytes) {
            r.ops.push(Command::FenceWrite {
                fence: std::sync::Arc::new(fence),
                at: usize::try_from(address)?,
                value: word.now(),
                bytes,
            });
            return Ok(());
        }
        r.ops.push(Command::WriteWord {
            at: usize::try_from(address)?,
            value: word,
            bytes,
        });
        Ok(())
    });
}
extern "win64" fn wait_word<const WIDE: bool>(
    this: This,
    address: u64,
    comparison: u32,
    reference: u64,
) {
    update_as(this, Site::MemoryWait, |r| {
        ensure!((1..=8).contains(&comparison), "memory-comparison");
        ensure!(
            address != 0 && address.is_multiple_of(if WIDE { 8 } else { 4 }),
            "unaligned-memory-wait"
        );
        let wait = ValueWait {
            address,
            comparison,
            reference,
            wide: WIDE,
        };
        // A wait at a fence's value reads the fence, not title memory.
        let (at, bytes) = wait.place();
        r.ops.push(match crate::fence::at_value(at, bytes) {
            Some(fence) => Command::FenceWait(wait, std::sync::Arc::new(fence)),
            None => Command::Wait(wait),
        });
        Ok(())
    });
}
extern "win64" fn copy_address(this: This, dst: u64, src: u64, len: u64, flags: u32) {
    update_as(this, Site::Copy, |r| {
        ensure!(flags == 0, "copy-memory-flags");
        ensure!(
            dst != 0
                && src != 0
                && dst.checked_add(len).is_some()
                && src.checked_add(len).is_some(),
            "invalid address copy"
        );
        if len != 0 {
            r.ops.push(Command::CopyAddress {
                dest: dst as usize,
                src: src as usize,
                bytes: len as usize,
            });
        }
        Ok(())
    });
}
/// `DispatchX(x, y, z, flags)`. Of the console flags the reference host follows one, counts in
/// threads instead of groups (`draw.rs` THREAD_DIMENSIONS, the ray-tracing structure builder's
/// dispatches): the program is then told how many threads of the last group along X run, which
/// this host cannot tell it (`USER_DISPATCH_THREADS_X` is 0 here, all of every group). Such a
/// dispatch is counted (`list/dispatch-in-threads`) and not run: the reference host runs the
/// builder's programs only with `VICTORY_BVH_BUILDER=1`, and this host refuses the programs
/// that walk what it builds. Other flags are ignored, as there.
extern "win64" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    const THREAD_DIMENSIONS: u32 = 0x20;
    if flags & THREAD_DIMENSIONS != 0 {
        let mut r = rec(this);
        let _site = crate::vulkan::diag::scope(|s| {
            s.command = Some(Site::Dispatch);
            s.pipeline = r.state.plan.as_ref().map(|p| p.name());
            s.queue = None;
            s.token = 0;
        });
        omitted(&mut r, Work::Dispatch);
        crate::vulkan::refused("list/dispatch-in-threads");
        return;
    }
    dispatch(this, x, y, z);
}
/// ResetX `(allocator, pipeline, flags)`: the flags tune the console's command memory, which
/// this host does not have (the reference host ignores them; the title asserts when ResetX
/// fails). Counted (`list/reset-x-flags`), and the list is reset.
extern "win64" fn reset_x(this: This, a: This, p: This, flags: u32) -> HRESULT {
    if flags != 0 {
        crate::vulkan::refused("list/reset-x-flags");
    }
    reset(this, a, p)
}
extern "win64" fn discard(this: This, resource: This, region: *const std::ffi::c_void) {
    update_as(this, Site::Discard, |r| {
        ensure!(region.is_null(), "partial-resource-discard");
        let res = crate::resource::vulkan::get(resource as usize)?;
        ensure!(res.texture.is_some(), "discard-buffer");
        r.ops.push(Command::Discard(res));
        Ok(())
    });
}
/// `OMSetSampleMaskX(mask)`, slot 142 of the newer layout: which samples of each pixel of a 2x2
/// quad later draws may write, 16 bits a pixel (the title's state flush calls it; its fade
/// between two levels of detail leaves pixels out). The reference host ignores the mask unless
/// `VICTORY_SAMPLE_MASK=1`, where masked draws take a second pixel program that discards the
/// pixels left out (`Shader::masked`). Vulkan has no per-pixel mask, and the Vulkan pipelines
/// here take their sample mask from the PSO only (no dynamic sample mask), so the mask is kept
/// with the list's state and a draw under one that leaves samples of its targets out draws
/// them all, as the reference host does by default; each such draw is counted as
/// `list/sample-mask` (not a poison).
extern "win64" fn sample_mask(this: This, mask: u64) {
    update(this, |r| {
        r.state.sample_mask = (mask != u64::MAX).then_some(mask);
        Ok(())
    });
}
/// Whether the console sample `mask` (16 bits a pixel of a 2x2 quad) leaves out any of the
/// `samples` samples of any of the four pixels.
pub(crate) fn leaves_samples_out(mask: u64, samples: u32) -> bool {
    let keep = (1u64 << samples.clamp(1, 16)) - 1;
    (0..4).any(|pixel| (mask >> (16 * pixel)) & keep != keep)
}
/// A draw is recorded under `s`: counted if its sample mask is not met ([`sample_mask`]).
fn drawn_under_mask(s: &crate::vulkan::commands::State) {
    let Some(mask) = s.sample_mask else { return };
    let samples = s
        .targets
        .iter()
        .chain(&s.depth)
        .find_map(|t| t.res.texture)
        .map_or(1, |d| d.samples);
    if leaves_samples_out(mask, samples) {
        crate::vulkan::refused("list/sample-mask");
    }
}
/// The enhanced barriers `(group count, groups)`, slot 146 of the newer layout: buffer, texture
/// and global barriers with layouts instead of states. This host keeps no layouts of the
/// title's: every recorded command ends with a full memory barrier on its queue, and a barrier
/// of the title's is a point in that order (`Command::Barrier`), as `ResourceBarrier` is
/// ([`barrier`]). What the groups name is not read, as the reference host reads it only for
/// its counters and `VICTORY_GROUP_WAITS`.
extern "win64" fn barrier_groups(this: This, count: u32, _groups: *const u8) {
    update_as(this, Site::Barrier, |r| {
        if count > 0 {
            r.ops.push(Command::Barrier);
        }
        Ok(())
    });
}
const fn table(newer: bool) -> Table<160> {
    let mut f = object::d3d12_object(object::missing_table::<LIST, 160>());
    f[0] = list_query as _;
    f[2] = list_release as _;
    f[7] = object::parent_device as _;
    f[8] = list_type as _;
    f[9] = close as _;
    f[10] = reset as _;
    f[12] = draw as _;
    f[13] = indexed as _;
    f[14] = dispatch as _;
    f[15] = copy as _;
    f[16] = copy_texture as _;
    f[17] = copy_whole as _;
    f[if newer { newer_slot(83) } else { 83 }] = copy_texture_x as _;
    f[if newer { newer_slot(84) } else { 84 }] = copy_whole_x as _;
    f[19] = resolve as _;
    f[20] = topology as _;
    f[21] = viewport as _;
    f[22] = scissor as _;
    f[23] = blend as _;
    f[24] = stencil as _;
    f[25] = pipeline as _;
    f[26] = barrier as _;
    f[32] = heaps as _;
    f[33] = rootsig::<true> as _;
    f[34] = rootsig::<false> as _;
    f[35] = root::<true, 0> as _;
    f[36] = root::<false, 0> as _;
    f[37] = constant::<true> as _;
    f[38] = constant::<false> as _;
    f[39] = constants::<true> as _;
    f[40] = constants::<false> as _;
    f[41] = root::<true, 2> as _;
    f[42] = root::<false, 2> as _;
    f[43] = root::<true, 3> as _;
    f[44] = root::<false, 3> as _;
    f[45] = root::<true, 4> as _;
    f[46] = root::<false, 4> as _;
    f[47] = indices as _;
    f[48] = vertices as _;
    f[50] = targets as _;
    f[51] = clear_depth as _;
    f[if newer { newer_slot(59) } else { 59 }] = indirect as _;
    f[52] = clear as _;
    f[55] = discard as _;
    // Queries are answered when resolved, as on the reference host.
    f[28] = query_mark as _;
    f[29] = query_mark as _;
    f[30] = resolve_queries as _;
    let shift = if newer { 2 } else { 0 };
    f[60 + shift] = copy_address as _;
    f[68 + shift] = depth_bounds as _;
    f[69 + shift] = write_value::<false> as _;
    f[70 + shift] = write_value::<true> as _;
    f[71 + shift] = wait_word::<false> as _;
    f[72 + shift] = wait_word::<true> as _;
    // Hints with nothing for this host: pixel shader depth order, the shading rate (the
    // reference host's `ignored_state`), DriverHintX (answers 0).
    f[73 + shift] = ignored_state as _;
    f[124 + shift] = ignored_state as _;
    f[99 + shift] = driver_hint as _;
    f[78 + shift] = dispatch_x as _;
    f[98 + shift] = dispatch_mesh_x as _;
    f[127 + shift] = dispatch_mesh as _;
    f[129 + shift] = sync as _;
    f[130 + shift] = sync as _;
    f[137 + shift] = reset_x as _;
    if newer {
        f[142] = sample_mask as _;
        f[146] = barrier_groups as _;
        f[148] = allocate_upload as _;
    }
    Table(f)
}
static OLD: Table<160> = table(false);
static NEWER: Table<160> = table(true);

#[cfg(test)]
mod tests {
    use super::*;

    /// A list of this host's, recorded by calling its methods directly (no Vulkan device: the
    /// recording is all that is looked at).
    fn list() -> This {
        let mut out = std::ptr::null();
        assert_eq!(create(0, std::ptr::null(), &LIST_IIDS[0], &mut out), S_OK);
        out
    }
    fn release(list: This) {
        list_release(list);
    }
    /// A plan bound as if a pipeline were (recording does not look into it).
    fn bind_a_plan(list: This) {
        let shader = victory_shader::emit::HostShader {
            stage: victory_shader::HwStage::Cs,
            dxil: vec![],
            user_data: vec![],
            samplers: vec![],
            static_samplers: vec![],
            root_cbvs: vec![],
            root_srvs: vec![],
            root_uavs: vec![],
            root_indexed_views: vec![],
            top_levels: vec![],
        };
        rec(list).state.plan = Some(std::sync::Arc::new(crate::pipeline::vulkan::Plan::Compute {
            name: "compute:test".into(),
            root: None,
            shader: std::sync::Arc::new(shader),
            reads: Vec::new().into(),
            raw: Vec::new().into(),
        }));
    }

    #[test]
    fn draws_and_dispatches_without_a_pipeline_are_left_out_and_counted() {
        let counted = |name: &str| crate::vulkan::unsupported_counts().get(name).copied().unwrap_or_default();
        let before = [counted("list/draw-without-pipeline"), counted("list/dispatch-without-pipeline")];
        let l = list();
        draw(l, 3, 1, 0, 0);
        indexed(l, 3, 1, 0, 0, 0);
        dispatch(l, 1, 1, 1);
        assert!(rec(l).ops.is_empty(), "nothing recorded");
        assert!(counted("list/draw-without-pipeline") >= before[0] + 2);
        assert!(counted("list/dispatch-without-pipeline") > before[1]);
        bind_a_plan(l);
        dispatch(l, 1, 1, 1);
        assert_eq!(rec(l).ops.len(), 1, "with a pipeline it is recorded");
        release(l);
    }

    #[test]
    fn a_mask_leaves_samples_out_by_the_targets_sample_count() {
        assert!(!leaves_samples_out(u64::MAX, 1));
        assert!(!leaves_samples_out(u64::MAX, 4));
        // Sample 0 of each of the four pixels: whole for one sample, not for four.
        let first = 0x0001_0001_0001_0001;
        assert!(!leaves_samples_out(first, 1));
        assert!(leaves_samples_out(first, 4));
        // The fade between levels of detail: two of the four pixels.
        assert!(leaves_samples_out(0x0000_ffff_ffff_0000, 1));
        assert!(leaves_samples_out(0, 1));
        assert!(!leaves_samples_out(0x000f_000f_000f_000f, 4));
        assert!(leaves_samples_out(0x000f_000f_000f_000f, 8));
    }

    #[test]
    fn the_newer_layout_has_the_sample_mask_and_barrier_groups() {
        assert_eq!(NEWER.0[142], sample_mask as *const ());
        assert_eq!(NEWER.0[146], barrier_groups as *const ());
        assert_ne!(OLD.0[142], sample_mask as *const ());
        assert_ne!(OLD.0[146], barrier_groups as *const ());
    }

    #[test]
    fn the_sample_mask_is_kept_and_barrier_groups_order() {
        let l = list();
        sample_mask(l, 0x0000_ffff_ffff_0000);
        assert_eq!(rec(l).state.sample_mask, Some(0x0000_ffff_ffff_0000));
        sample_mask(l, u64::MAX);
        assert_eq!(rec(l).state.sample_mask, None);
        let groups = [0u8; 16];
        barrier_groups(l, 0, std::ptr::null());
        assert!(rec(l).ops.is_empty(), "no groups, no barrier");
        barrier_groups(l, 1, groups.as_ptr());
        assert!(matches!(rec(l).ops[..], [Command::Barrier]));
        assert!(!rec(l).closed);
        release(l);
    }

    /// Methods the reference host installs and the title calls (its state flush, profiling,
    /// streaming): in both layouts, where a missing slot poisoned the queue.
    #[test]
    fn the_reference_hosts_other_list_methods_are_installed() {
        for (table, shift) in [(&OLD, 0), (&NEWER, 2)] {
            let at = |slot: usize| table.0[if slot >= 59 { slot + shift } else { slot }];
            assert_eq!(at(28), query_mark as *const ());
            assert_eq!(at(29), query_mark as *const ());
            assert_eq!(at(30), resolve_queries as *const ());
            assert_eq!(at(73), ignored_state as *const ());
            assert_eq!(at(124), ignored_state as *const ());
            assert_eq!(at(99), driver_hint as *const ());
            assert_eq!(at(98), dispatch_mesh_x as *const ());
            assert_eq!(at(127), dispatch_mesh as *const ());
            assert_eq!(at(129), sync as *const ());
            assert_eq!(at(130), sync as *const ());
        }
    }

    #[test]
    fn barriers_order_split_halves_once_and_return_no_actions() {
        use windows::Win32::Graphics::Direct3D12::*;
        let l = list();
        let one = |kind: i32, flags: i32| {
            let mut b = D3D12_RESOURCE_BARRIER::default();
            b.Type = D3D12_RESOURCE_BARRIER_TYPE(kind);
            b.Flags = D3D12_RESOURCE_BARRIER_FLAGS(flags);
            b
        };
        let count = |r: &Recording| r.ops.iter().filter(|c| matches!(c, Command::Barrier)).count();
        assert_eq!(barrier(l, 1, &one(0, 1)), 0, "the first half: no actions");
        assert_eq!(count(&rec(l)), 0, "the first half orders nothing");
        assert_eq!(barrier(l, 1, &one(0, 2)), 0);
        assert_eq!(count(&rec(l)), 1, "the second half is the barrier");
        let before = crate::vulkan::unsupported_counts().get("list/unknown-barrier").copied().unwrap_or_default();
        barrier(l, 2, [one(1, 0), one(7, 0)].as_ptr());
        assert_eq!(count(&rec(l)), 2, "one barrier for the call");
        assert!(crate::vulkan::unsupported_counts()["list/unknown-barrier"] > before);
        sync(l, 0, 0, 0, 0);
        assert_eq!(count(&rec(l)), 3, "a pipeline sync orders");
        release(l);
    }

    #[test]
    fn value_writes_ignore_the_flush_and_take_timestamps() {
        use crate::vulkan::commands::Word;
        let l = list();
        let word = Box::new([0u64; 4]);
        let at = word.as_ptr() as u64;
        write_value::<true>(l, at, 9, 1, 0);
        write_value::<true>(l, at + 8, 0, 0, 1);
        write_value::<true>(l, at + 16, 0, 0, 2);
        write_value::<false>(l, at + 24, 4, 0, 1);
        let words: Vec<Word> = rec(l)
            .ops
            .iter()
            .filter_map(|c| match c {
                Command::WriteWord { value, .. } => Some(*value),
                _ => None,
            })
            .collect();
        assert_eq!(
            words,
            [Word::Value(9), Word::GpuTimestamp, Word::SystemTimestamp, Word::Value(4)]
        );
        assert!(crate::vulkan::unsupported_counts().contains_key("list/value-write-flags"));
        release(l);
    }

    #[test]
    fn writes_and_waits_at_a_fence_value_are_the_fences() {
        let mut f = std::ptr::null();
        assert_eq!(
            crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut f),
            S_OK
        );
        let at = crate::object::slot::<extern "win64" fn(This) -> u64>(f, 0x60)(f);
        let l = list();
        write_value::<true>(l, at, 7, 0, 0);
        write_value::<false>(l, at + 4, 1, 0, 0);
        wait_word::<true>(l, at, 7, 5);
        // Somewhere that is no fence's value.
        let word = Box::new(0u64);
        let elsewhere = &raw const *word as u64;
        write_value::<true>(l, elsewhere, 3, 0, 0);
        wait_word::<true>(l, elsewhere, 7, 3);
        {
            let r = rec(l);
            assert!(matches!(&r.ops[0],
                Command::FenceWrite { fence, at: a, value: 7, bytes: 8 } if fence.get() == f && *a == at as usize));
            assert!(matches!(&r.ops[1],
                Command::FenceWrite { at: a, value: 1, bytes: 4, .. } if *a == at as usize + 4));
            assert!(matches!(&r.ops[2], Command::FenceWait(_, fence) if fence.get() == f));
            assert!(matches!(&r.ops[3], Command::WriteWord { value: crate::vulkan::commands::Word::Value(3), bytes: 8, .. }));
            assert!(matches!(&r.ops[4], Command::Wait(_)));
        }
        release(l);
        assert_eq!(crate::object::slot::<extern "win64" fn(This) -> u32>(f, 0x10)(f), 0);
    }

    #[test]
    fn a_draw_under_a_partial_mask_is_recorded_and_counted() {
        let before = crate::vulkan::unsupported_counts()
            .get("list/sample-mask")
            .copied()
            .unwrap_or_default();
        let l = list();
        bind_a_plan(l);
        sample_mask(l, 0x0000_ffff_ffff_0000);
        draw(l, 3, 1, 0, 0);
        sample_mask(l, u64::MAX);
        draw(l, 3, 1, 0, 0);
        assert_eq!(rec(l).ops.len(), 2, "both drawn");
        assert!(matches!(&rec(l).ops[0], Command::Draw(s, ..) if s.sample_mask.is_some()));
        let after = crate::vulkan::unsupported_counts()["list/sample-mask"];
        assert!(after > before, "the masked draw is counted");
        release(l);
    }
}
