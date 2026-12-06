//! The inputs of the command a stalled card is stuck in, kept so that one
//! death can be studied and replayed offline (diagnostics builds, with
//! breadcrumbs on, `VICTORY_CRUMBS=1`; `VICTORY_STALL_DUMP=0` keeps none).
//!
//! Three things are kept while the run goes on:
//!
//! - **What each host view-heap slot was last written with** ([`Log`]): every
//!   descriptor `descriptor::host` makes or copies into a slot of a host view
//!   heap (the `Create*View` calls and `CopyDescriptorsSimple` from the
//!   thread's staging slots), with the full D3D12 view description, the host
//!   resource, what wrote it ([`by`]) and when ([`Moment`]: a write counter,
//!   the clock, the frame, and the fence values of the submissions being sent
//!   and signalled then). A heap's slots start null (`HostHeap::fill_null`);
//!   that fill is not logged, so a slot with no entry still holds it.
//! - **Per noted draw or dispatch** ([`OpInputs`], `draw.rs` `op_inputs`): the
//!   pipeline, the user data and root arguments, and per table entry the
//!   shaders read: the title's record bytes and what they decode to, the host
//!   slot the shader's index comes to and that slot's log entry as it was
//!   when the command was recorded, the host copy of the memory it shows.
//!   Kept in the list's book ([`crate::crumbs::Book`]) until the list is
//!   reset.
//! - The fence value of the submission whose lists are being sent
//!   ([`sending`]).
//!
//! When the stall's report is written (`host.rs` `crumbs_report`), [`write`]
//! makes `stall-inputs-<pid>-<fence>/` beside the stall's file, for the first
//! unfinished command (and with `VICTORY_STALL_DUMP_ALSO=<n>`, the `n` noted
//! commands before it in the same list, in `before-<k>/`): a `manifest.txt`
//! ([`Manifest`] reads it back; sections `[name]`, lines `key = value`), one
//! `.bin` per title range the command reads (read with a safe read at the
//! stall; capped at [`MOST`]), the CPU side of each host copy, the host
//! descriptors' bytes and the program's console and host code.
//!
//! Cost with breadcrumbs off: one test of a flag per descriptor made.
//! With them on: per descriptor made, a lookup of its heap (a read lock and a
//! scan of the few host view heaps) and a copy of ~120 bytes under the slot's
//! lock; per noted draw or dispatch, a few hundred bytes per table entry.
//! Memory: ~130 bytes per host view-heap slot ever written, in chunks of
//! [`CHUNK`] made on first write.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// The most bytes any one range is dumped with.
pub(crate) const MOST: u64 = 256 << 20;

/// Whether the inputs are kept and dumped: breadcrumbs on, and not
/// `VICTORY_STALL_DUMP=0`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    #[cfg(test)]
    if SUSPENDED.load(Ordering::Relaxed) {
        return false;
    }
    crate::crumbs::on() && *ON.get_or_init(|| std::env::var_os("VICTORY_STALL_DUMP").is_none_or(|v| v != "0"))
}

/// Tests that time the hooks with the inputs not kept.
#[cfg(test)]
static SUSPENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `VICTORY_STALL_DUMP_ALSO`: how many noted commands before the first
/// unfinished one are dumped too.
pub(crate) fn also() -> usize {
    static ALSO: OnceLock<usize> = OnceLock::new();
    *ALSO.get_or_init(|| {
        std::env::var("VICTORY_STALL_DUMP_ALSO").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0).min(64)
    })
}

/// Slot writes logged since the start.
static SEQ: AtomicU64 = AtomicU64::new(0);
/// The fence value of the last submission whose lists began to be sent.
static SENDING: AtomicU64 = AtomicU64::new(0);

/// A submission whose fence value will be `value` is about to be sent
/// (before its `ExecuteCommandLists`).
pub(crate) fn sending(value: u64) {
    SENDING.fetch_max(value, Ordering::Relaxed);
}

/// When something happened, as far as the stall cares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Moment {
    /// Slot writes logged by then (for a write: its own number).
    pub(crate) seq: u64,
    /// `crate::host::coarse_ms`.
    pub(crate) ms: u64,
    pub(crate) frame: u64,
    /// [`sending`]'s value: the fence value of the newest submission whose
    /// lists had begun to go to the queue.
    pub(crate) sending: u64,
    /// The newest fence value signalled on the host queue.
    pub(crate) signalled: u64,
}

pub(crate) fn now() -> Moment {
    Moment {
        seq: SEQ.load(Ordering::Relaxed),
        ms: crate::host::coarse_ms(),
        frame: crate::frame::current(),
        sending: SENDING.load(Ordering::Relaxed),
        signalled: crate::host::signalled(),
    }
}

impl Moment {
    fn text(&self) -> String {
        format!(
            "seq {} at {:.3} s, frame {}, sending fence {}, signalled fence {}",
            self.seq,
            self.ms as f64 / 1e3,
            self.frame,
            self.sending,
            self.signalled
        )
    }
}

/// What kind of descriptor was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Kind {
    /// Copied from a slot no log knows.
    #[default]
    Unknown,
    Srv,
    Uav,
    Cbv,
}

/// A descriptor as it was made: the view description and the resource.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Made {
    pub(crate) kind: Kind,
    /// The D3D12 description's bytes (SRV and UAV: 40; CBV: 16); none
    /// passed: the resource's own view.
    pub(crate) desc: Option<[u8; 40]>,
    /// The host resource (its address; 0: a null view).
    pub(crate) resource: usize,
    pub(crate) counter: usize,
    /// Of a buffer: its GPU address; of any resource its dimension, width,
    /// height and format.
    pub(crate) resource_gpu: u64,
    pub(crate) resource_dim: i32,
    pub(crate) resource_width: u64,
    pub(crate) resource_height: u32,
    pub(crate) resource_format: i32,
    /// A raw view moved on in place after it was made (`move_raw`): its new
    /// start and bytes.
    pub(crate) moved: Option<(u64, u32)>,
}

/// One write of a host slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotWrite {
    pub(crate) made: Made,
    /// What wrote it ([`by`]).
    pub(crate) by: &'static str,
    pub(crate) at: Moment,
    /// A small number of the writing thread.
    pub(crate) thread: u32,
    /// Made in the slot itself (no staging slot to copy from).
    pub(crate) in_place: bool,
}

/// Slots per chunk of a [`Log`].
pub(crate) const CHUNK: usize = 4096;

/// The last write of each slot of one host view heap.
pub(crate) struct Log {
    cpu: usize,
    step: usize,
    slots: usize,
    chunks: Box<[OnceLock<Box<[Mutex<Option<SlotWrite>>]>>]>,
}

impl Log {
    /// The last logged write of slot `index`.
    pub(crate) fn get(&self, index: u32) -> Option<SlotWrite> {
        let i = index as usize;
        let chunk = self.chunks.get(i / CHUNK)?.get()?;
        *chunk[i % CHUNK].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, index: usize, write: SlotWrite) {
        let Some(chunk) = self.chunks.get(index / CHUNK) else { return };
        let chunk = chunk.get_or_init(|| (0..CHUNK).map(|_| Mutex::new(None)).collect());
        *chunk[index % CHUNK].lock().unwrap_or_else(|e| e.into_inner()) = Some(write);
    }

    fn index_of(&self, ptr: usize) -> Option<usize> {
        let at = ptr.checked_sub(self.cpu)?;
        (at % self.step == 0 && at / self.step < self.slots).then_some(at / self.step)
    }
}

/// The logs of the live host view heaps, and how many were ever made (a
/// thread's [`find`] keeps the one it found last while that stays).
static LOGS: RwLock<Vec<Weak<Log>>> = RwLock::new(Vec::new());
static LOGS_MADE: AtomicU64 = AtomicU64::new(0);

/// A log for a host view heap of `slots` slots of `step` bytes from CPU
/// handle `cpu` (none when the inputs are not kept). The heap holds it; it
/// goes with the heap.
pub(crate) fn new_log(cpu: usize, step: u32, slots: u32) -> Option<Arc<Log>> {
    if !on() || step == 0 {
        return None;
    }
    let slots = slots as usize;
    let log = Arc::new(Log {
        cpu,
        step: step as usize,
        slots,
        chunks: (0..slots.div_ceil(CHUNK)).map(|_| OnceLock::new()).collect(),
    });
    let mut logs = LOGS.write().unwrap_or_else(|e| e.into_inner());
    logs.retain(|l| l.strong_count() > 0);
    logs.push(Arc::downgrade(&log));
    LOGS_MADE.fetch_add(1, Ordering::Release);
    Some(log)
}

/// The log and slot a CPU handle is of. (The log this thread found last
/// is asked first, while no log was made since: a heap is let go only with
/// its title heap, and nothing writes its slots after.)
fn find(ptr: usize) -> Option<(Arc<Log>, usize)> {
    let made = LOGS_MADE.load(Ordering::Acquire);
    let cached = LAST.with(|last| {
        let last = last.borrow();
        let (at, log) = last.as_ref()?;
        (*at == made).then(|| log.index_of(ptr).map(|i| (log.clone(), i))).flatten()
    });
    if cached.is_some() {
        return cached;
    }
    let found = {
        let logs = LOGS.read().unwrap_or_else(|e| e.into_inner());
        // (Newest first: a heap's range may be a gone one's.)
        logs.iter().rev().filter_map(Weak::upgrade).find_map(|log| log.index_of(ptr).map(|i| (log, i)))
    };
    if let Some((log, _)) = &found {
        LAST.with(|last| *last.borrow_mut() = Some((made, log.clone())));
    }
    found
}

thread_local! {
    /// What this thread made last in slots no log covers (its staging
    /// slots, `staged`, and its list views), by CPU handle.
    static STAGED: RefCell<HashMap<usize, Made, std::hash::BuildHasherDefault<crate::host::AddressHash>>> =
        RefCell::new(HashMap::default());
    /// The log [`find`] found last, with [`LOGS_MADE`] then.
    static LAST: RefCell<Option<(u64, Arc<Log>)>> = const { RefCell::new(None) };
    /// What writes slots on this thread now ([`by`]).
    static BY: Cell<&'static str> = const { Cell::new("") };
    static THREAD: Cell<u32> = const { Cell::new(0) };
}

fn thread() -> u32 {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    THREAD.with(|t| {
        if t.get() == 0 {
            t.set(NEXT.fetch_add(1, Ordering::Relaxed));
        }
        t.get()
    })
}

/// Names what writes host slots on this thread until the guard goes (the
/// outermost name holds: a card step that remakes a constant buffer's slot
/// says so, not the call it makes).
pub(crate) struct By(bool);

pub(crate) fn by(label: &'static str) -> By {
    BY.with(|b| {
        if b.get().is_empty() {
            b.set(label);
            By(true)
        } else {
            By(false)
        }
    })
}

impl Drop for By {
    fn drop(&mut self) {
        if self.0 {
            let _ = BY.try_with(|b| b.set(""));
        }
    }
}

fn place(ptr: usize, made: Made) {
    match find(ptr) {
        Some((log, index)) => {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
            let at = Moment { seq, ..now() };
            let by = BY.with(Cell::get);
            log.set(index, SlotWrite { made, by: if by.is_empty() { "other" } else { by }, at, thread: thread(), in_place: true });
        }
        None => STAGED.with(|s| {
            let mut s = s.borrow_mut();
            if s.len() >= 1 << 14 {
                s.clear();
            }
            s.insert(ptr, made);
        }),
    }
}

fn resource_made(kind: Kind, resource: Option<&ID3D12Resource>, counter: Option<&ID3D12Resource>) -> Made {
    let mut made = Made { kind, ..Made::default() };
    if let Some(r) = resource {
        made.resource = r.as_raw() as usize;
        // SAFETY: a live resource; plain queries.
        let d = unsafe { r.GetDesc() };
        made.resource_dim = d.Dimension.0;
        made.resource_width = d.Width;
        made.resource_height = d.Height;
        made.resource_format = d.Format.0;
        if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            // SAFETY: as above.
            made.resource_gpu = unsafe { r.GetGPUVirtualAddress() };
        }
    }
    made.counter = counter.map_or(0, |c| c.as_raw() as usize);
    made
}

fn bytes_of<T: Copy>(desc: &T) -> [u8; 40] {
    let mut out = [0u8; 40];
    let n = std::mem::size_of::<T>().min(40);
    // SAFETY: `n` bytes of a plain description.
    unsafe { std::ptr::copy_nonoverlapping(std::ptr::from_ref(desc).cast::<u8>(), out.as_mut_ptr(), n) };
    out
}

/// A shader resource view was made at `at`.
pub(crate) fn made_srv(
    resource: Option<&ID3D12Resource>,
    desc: Option<&D3D12_SHADER_RESOURCE_VIEW_DESC>,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if !on() {
        return;
    }
    let mut made = resource_made(Kind::Srv, resource, None);
    made.desc = desc.map(bytes_of);
    place(at.ptr, made);
}

/// An unordered access view was made at `at`.
pub(crate) fn made_uav(
    resource: Option<&ID3D12Resource>,
    counter: Option<&ID3D12Resource>,
    desc: Option<&D3D12_UNORDERED_ACCESS_VIEW_DESC>,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if !on() {
        return;
    }
    let mut made = resource_made(Kind::Uav, resource, counter);
    made.desc = desc.map(bytes_of);
    place(at.ptr, made);
}

/// A constant buffer view was made at `at`.
pub(crate) fn made_cbv(desc: Option<&D3D12_CONSTANT_BUFFER_VIEW_DESC>, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    if !on() {
        return;
    }
    let made = Made { kind: Kind::Cbv, desc: desc.map(bytes_of), ..Made::default() };
    place(at.ptr, made);
}

/// The raw view at `at` was moved on in place to begin at `start`.
pub(crate) fn moved(at: D3D12_CPU_DESCRIPTOR_HANDLE, start: u64, bytes: u32) {
    if !on() {
        return;
    }
    STAGED.with(|s| {
        if let Some(m) = s.borrow_mut().get_mut(&at.ptr) {
            m.moved = Some((start, bytes));
        }
    });
}

/// One descriptor was copied from `src` to `dst`.
pub(crate) fn copied(dst: D3D12_CPU_DESCRIPTOR_HANDLE, src: D3D12_CPU_DESCRIPTOR_HANDLE) {
    if !on() {
        return;
    }
    let Some((log, index)) = find(dst.ptr) else { return };
    let made = STAGED
        .with(|s| s.borrow().get(&src.ptr).copied())
        .or_else(|| find(src.ptr).and_then(|(l, i)| l.get(i as u32)).map(|w| w.made))
        .unwrap_or_default();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let at = Moment { seq, ..now() };
    let by = BY.with(Cell::get);
    log.set(index, SlotWrite { made, by: if by.is_empty() { "other" } else { by }, at, thread: thread(), in_place: false });
}

// ---- What a view description says, in words and fields.

fn srv_of(bytes: &[u8; 40]) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    // SAFETY: 40 bytes in the description's layout.
    unsafe { bytes.as_ptr().cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>().read_unaligned() }
}

fn uav_of(bytes: &[u8; 40]) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    // SAFETY: as above.
    unsafe { bytes.as_ptr().cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>().read_unaligned() }
}

fn cbv_of(bytes: &[u8; 40]) -> D3D12_CONSTANT_BUFFER_VIEW_DESC {
    // SAFETY: as above (16 of the 40 bytes).
    unsafe { bytes.as_ptr().cast::<D3D12_CONSTANT_BUFFER_VIEW_DESC>().read_unaligned() }
}

/// A buffer view's kind by its fields.
fn buffer_kind(format: i32, stride: u32, raw: bool) -> &'static str {
    if raw {
        "raw"
    } else if stride > 0 {
        "structured"
    } else if format == 0 {
        "typed-without-format"
    } else {
        "typed"
    }
}

/// The fields of a made descriptor, as `(key, value)`.
pub(crate) fn made_fields(m: &Made) -> Vec<(String, String)> {
    let mut f: Vec<(String, String)> = Vec::new();
    let mut put = |k: &str, v: String| f.push((k.to_owned(), v));
    put("kind", format!("{:?}", m.kind));
    put("resource", format!("{:#x}", m.resource));
    if m.resource != 0 {
        put("resource.dimension", m.resource_dim.to_string());
        put("resource.width", m.resource_width.to_string());
        put("resource.height", m.resource_height.to_string());
        put("resource.format", m.resource_format.to_string());
        put("resource.gpu", format!("{:#x}", m.resource_gpu));
    }
    if m.counter != 0 {
        put("counter", format!("{:#x}", m.counter));
    }
    let Some(bytes) = &m.desc else {
        put("desc", "none (the resource's own view)".into());
        return f;
    };
    put("desc.bytes", hex(bytes));
    match m.kind {
        Kind::Srv => {
            let d = srv_of(bytes);
            put("format", d.Format.0.to_string());
            put("dimension", d.ViewDimension.0.to_string());
            put("component_mapping", format!("{:#x}", d.Shader4ComponentMapping));
            if d.ViewDimension == D3D12_SRV_DIMENSION_BUFFER {
                // SAFETY: the member its dimension names.
                let b = unsafe { d.Anonymous.Buffer };
                let raw = b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
                put("buffer.kind", buffer_kind(d.Format.0, b.StructureByteStride, raw).into());
                put("buffer.first_element", b.FirstElement.to_string());
                put("buffer.elements", b.NumElements.to_string());
                put("buffer.stride", b.StructureByteStride.to_string());
                put("buffer.flags", format!("{:#x}", b.Flags.0));
            }
        }
        Kind::Uav => {
            let d = uav_of(bytes);
            put("format", d.Format.0.to_string());
            put("dimension", d.ViewDimension.0.to_string());
            if d.ViewDimension == D3D12_UAV_DIMENSION_BUFFER {
                // SAFETY: the member its dimension names.
                let b = unsafe { d.Anonymous.Buffer };
                let raw = b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
                put("buffer.kind", buffer_kind(d.Format.0, b.StructureByteStride, raw).into());
                put("buffer.first_element", b.FirstElement.to_string());
                put("buffer.elements", b.NumElements.to_string());
                put("buffer.stride", b.StructureByteStride.to_string());
                put("buffer.counter_offset", b.CounterOffsetInBytes.to_string());
                put("buffer.flags", format!("{:#x}", b.Flags.0));
            }
        }
        Kind::Cbv => {
            let d = cbv_of(bytes);
            put("cbv.address", format!("{:#x}", d.BufferLocation));
            put("cbv.size", d.SizeInBytes.to_string());
        }
        Kind::Unknown => {}
    }
    if let Some((start, bytes)) = m.moved {
        put("moved_to", format!("{start:#x}+{bytes:#x}"));
    }
    f
}

/// A made descriptor in a few words: `srv buffer typed f2 [first 4, 96]`.
pub(crate) fn made_text(m: &Made) -> String {
    let null = if m.resource == 0 { " null" } else { "" };
    let Some(bytes) = &m.desc else {
        return format!("{:?}{null} (own view of {:#x})", m.kind, m.resource).to_lowercase();
    };
    match m.kind {
        Kind::Srv | Kind::Uav => {
            let (format, dim, buffer) = if m.kind == Kind::Srv {
                let d = srv_of(bytes);
                let b = (d.ViewDimension == D3D12_SRV_DIMENSION_BUFFER).then(|| {
                    // SAFETY: the member its dimension names.
                    let b = unsafe { d.Anonymous.Buffer };
                    (b.FirstElement, b.NumElements, b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0)
                });
                (d.Format.0, d.ViewDimension.0, b)
            } else {
                let d = uav_of(bytes);
                let b = (d.ViewDimension == D3D12_UAV_DIMENSION_BUFFER).then(|| {
                    // SAFETY: the member its dimension names.
                    let b = unsafe { d.Anonymous.Buffer };
                    (b.FirstElement, b.NumElements, b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0)
                });
                (d.Format.0, d.ViewDimension.0, b)
            };
            let kind = if m.kind == Kind::Srv { "srv" } else { "uav" };
            match buffer {
                Some((first, n, stride, raw)) => {
                    let unit = if raw {
                        4
                    } else if stride > 0 {
                        u64::from(stride)
                    } else {
                        crate::resource::element(format as u32).map_or(0, |(b, _)| b)
                    };
                    let at = if m.resource_gpu != 0 { format!(" at {:#x}", m.resource_gpu + first * unit) } else { String::new() };
                    format!(
                        "{kind} buffer {} f{format} [first {first}, {n}] stride {stride}{at}{null}",
                        buffer_kind(format, stride, raw)
                    )
                }
                None => format!("{kind} dim {dim} f{format}{null}"),
            }
        }
        Kind::Cbv => {
            let d = cbv_of(bytes);
            format!("cbv {:#x}+{:#x}", d.BufferLocation, d.SizeInBytes)
        }
        Kind::Unknown => "copied from a slot not logged".into(),
    }
}

/// A slot's log entry in a few words.
pub(crate) fn write_text(w: Option<&SlotWrite>) -> String {
    match w {
        None => "never written since the heap was made (its null fill)".into(),
        Some(w) => format!("{} (by {}, {}, thread {})", made_text(&w.made), w.by, w.at.text(), w.thread),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

// ---- What a command reads, kept when it is recorded.

/// The host view heap a command's tables are read through.
#[derive(Clone, Debug, Default)]
pub(crate) struct HeapInfo {
    pub(crate) title_heap: usize,
    pub(crate) title_start: u64,
    pub(crate) host_cpu: usize,
    pub(crate) host_gpu: u64,
    pub(crate) step: u32,
    /// Slots mirroring the title's, dynamic ones after them.
    pub(crate) title_slots: u32,
    pub(crate) dynamic_slots: u32,
    /// Where the raw twins begin (0: none).
    pub(crate) raw_twins: u32,
    /// The index shaders clamp view indices to.
    pub(crate) view_limit: u32,
    pub(crate) log: Option<Arc<Log>>,
}

impl std::fmt::Debug for Log {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Log({:#x}, {} slots)", self.cpu, self.slots)
    }
}

/// One user-data word a stage gets.
#[derive(Clone, Debug)]
pub(crate) struct UserWord {
    pub(crate) index: u32,
    pub(crate) root: String,
    pub(crate) slot: u8,
    pub(crate) dword: u32,
    /// What the title's root argument gives ([`crate::draw`] `user_value`).
    pub(crate) title: u32,
    /// What was bound (a table made afresh has another offset).
    pub(crate) bound: Option<u32>,
}

/// One root argument as the title set it.
#[derive(Clone, Debug)]
pub(crate) enum RootInput {
    None,
    Table { handle: u64, offset: Option<u32> },
    Constants(Vec<u32>),
    View { address: u64 },
}

/// A stage of the pipeline.
#[derive(Clone)]
pub(crate) struct StageInputs {
    pub(crate) hash: String,
    pub(crate) stage: &'static str,
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) user_param: Option<(u32, u32)>,
    pub(crate) user: Vec<UserWord>,
    /// Root views by (title root parameter, host parameter, srv/cbv/uav).
    pub(crate) root_views: Vec<(u8, u32, &'static str)>,
    /// The console's code and the host's (written at the stall).
    pub(crate) shader: Arc<crate::pipeline::Shader>,
}

/// A host copy of title memory a view shows.
#[derive(Clone)]
pub(crate) struct CopyInputs {
    pub(crate) copy: Arc<crate::shadow::Shadow>,
    /// The title range the view reads (address, bytes).
    pub(crate) range: (u64, u64),
}

/// One table entry a stage reads.
#[derive(Clone)]
pub(crate) struct EntryInput {
    pub(crate) stage: usize,
    pub(crate) kind: String,
    pub(crate) root: String,
    pub(crate) slot: u8,
    pub(crate) dword: u32,
    pub(crate) stride: u32,
    /// The title's table (its first descriptor) and this entry's handle.
    pub(crate) table: u64,
    pub(crate) handle: u64,
    /// The entry's index in the title's heap.
    pub(crate) title_index: Option<u32>,
    /// The title's descriptor bytes at the handle (32), as read then.
    pub(crate) record: Option<Vec<u8>>,
    /// What the renderer decoded from them.
    pub(crate) view: Option<crate::descriptor::View>,
    pub(crate) view_text: String,
    /// The title memory the view reads (address, bytes), and the whole
    /// buffer it is of.
    pub(crate) range: Option<(u64, u64)>,
    pub(crate) extent: Option<(u64, u64)>,
    /// The user-data word the shader takes the table's offset from, and the
    /// host slot its index comes to: `(word + dword * 4) / 32`.
    pub(crate) user_index: Option<u32>,
    pub(crate) host_index: Option<u32>,
    /// Whether the table was made afresh in dynamic slots.
    pub(crate) fresh: bool,
    /// The slot's log entry when the command was recorded.
    pub(crate) write: Option<SlotWrite>,
    pub(crate) twin_write: Option<SlotWrite>,
    pub(crate) stride_word: Option<u32>,
    pub(crate) copy: Option<CopyInputs>,
    /// A constant buffer of a fresh table: where its bytes go in the list's
    /// upload memory at submission (CPU address), from the title's address.
    pub(crate) constant_fill: Option<(usize, u64, u32)>,
}

/// A table the command reads: its handle, its slots, as made then.
#[derive(Clone)]
pub(crate) struct TableInputs {
    pub(crate) stage: usize,
    pub(crate) slot: u8,
    pub(crate) handle: u64,
    /// Bytes from the handle the entries reach.
    pub(crate) bytes: u64,
    /// The host slot of its first entry, as the shader reads it.
    pub(crate) host_first: Option<u32>,
    pub(crate) fresh: bool,
}

/// What one noted draw or dispatch reads, as it was recorded.
#[derive(Clone)]
pub(crate) struct OpInputs {
    pub(crate) what: String,
    pub(crate) args: Vec<u32>,
    pub(crate) compute: bool,
    pub(crate) pipeline: String,
    pub(crate) at: Moment,
    pub(crate) heap: Option<HeapInfo>,
    pub(crate) stages: Vec<StageInputs>,
    pub(crate) roots: Vec<RootInput>,
    pub(crate) entries: Vec<EntryInput>,
    pub(crate) tables: Vec<TableInputs>,
    /// Root views: (title parameter, address, its copy).
    pub(crate) root_views: Vec<(u8, u64, Option<CopyInputs>)>,
    /// Anything the capture could not say.
    pub(crate) notes: Vec<String>,
}

/// Which command a dump is of.
pub(crate) struct About {
    pub(crate) label: String,
    pub(crate) fence: u64,
    pub(crate) list: usize,
    pub(crate) lists: usize,
    pub(crate) command: usize,
}

// ---- The dump.

/// A manifest being written: sections of `key = value` lines.
#[derive(Default)]
struct Out {
    text: String,
}

impl Out {
    fn section(&mut self, name: &str) {
        let _ = writeln!(self.text, "\n[{name}]");
    }
    fn put(&mut self, key: &str, value: impl std::fmt::Display) {
        let value = value.to_string().replace('\n', " | ");
        let _ = writeln!(self.text, "{key} = {value}");
    }
    fn fields(&mut self, prefix: &str, fields: &[(String, String)]) {
        for (k, v) in fields {
            self.put(&format!("{prefix}.{k}"), v);
        }
    }
}

/// Reads `len` bytes of title memory at `address` (capped at [`MOST`]) into
/// `name` in `dir`; what it did, for the manifest.
fn dump_title(dir: &Path, name: &str, address: u64, len: u64) -> String {
    if address == 0 || len == 0 {
        return "nothing to read".into();
    }
    let n = len.min(MOST);
    let mut bytes = vec![0u8; n as usize];
    let got = crate::host::read_there(address as *const u8, &mut bytes);
    let cut = if n < len { format!(", cut at {MOST} of {len} bytes") } else { String::new() };
    match std::fs::write(dir.join(name), &bytes) {
        Ok(()) => format!("{name}: {n} bytes from {address:#x}, {got} of them readable (the rest zeros){cut}"),
        Err(e) => format!("{name} not written: {e}"),
    }
}

fn dump_bytes(dir: &Path, name: &str, bytes: &[u8]) -> String {
    match std::fs::write(dir.join(name), bytes) {
        Ok(()) => format!("{name}: {} bytes", bytes.len()),
        Err(e) => format!("{name} not written: {e}"),
    }
}

fn copy_fields(out: &mut Out, dir: &Path, prefix: &str, c: &CopyInputs) {
    let (start, len) = c.copy.span();
    let card = c.copy.gpu(start);
    out.put(&format!("{prefix}.title"), format!("{start:#x}+{len:#x}"));
    out.put(&format!("{prefix}.card"), format!("{card:#x}..{:#x}", card + len));
    out.put(&format!("{prefix}.card_buffer_bytes"), c.copy.width());
    out.put(&format!("{prefix}.id"), c.copy.id());
    out.put(&format!("{prefix}.in_place"), c.copy.in_place());
    out.put(&format!("{prefix}.in_pc_memory"), c.copy.in_pc_memory());
    let (address, bytes) = c.range;
    out.put(&format!("{prefix}.view_range"), format!("{address:#x}+{bytes:#x}"));
    if let Some(offset) = c.copy.offset_in(address) {
        out.put(&format!("{prefix}.view_offset"), offset);
        out.put(&format!("{prefix}.view_card"), format!("{:#x}", c.copy.gpu(address)));
    } else {
        out.put(&format!("{prefix}.view_offset"), "outside the copy");
    }
    let n = bytes.min(c.copy.left(address)).min(MOST);
    if n > 0 && c.copy.offset_in(address).is_some() {
        let (bytes, what) = c.copy.cpu_side(address, n as usize);
        let name = format!("{prefix}-cpu-side.bin");
        out.put(&format!("{prefix}.cpu_side"), what);
        if !bytes.is_empty() {
            out.put(&format!("{prefix}.cpu_side_file"), dump_bytes(dir, &name, &bytes));
        }
        let dirty = c.copy.card_dirty_now();
        if c.copy.carded() {
            out.put(
                &format!("{prefix}.card_dirty"),
                format!("{} runs not sent to the card side yet: {:?}", dirty.len(), dirty.iter().take(32).collect::<Vec<_>>()),
            );
        }
    }
}

/// The host heap's descriptor bytes of `n` slots from `first`.
fn host_bytes(heap: &HeapInfo, first: u32, n: u32) -> Option<Vec<u8>> {
    if heap.host_cpu == 0 || heap.step == 0 {
        return None;
    }
    let mut bytes = vec![0u8; n as usize * heap.step as usize];
    let at = heap.host_cpu + first as usize * heap.step as usize;
    crate::host::read_into(at as *const u8, &mut bytes).then_some(bytes)
}

fn write_one(dir: &Path, op: &OpInputs, about: &About, at_stall: Moment) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = Out { text: String::from("# victory-gpu stall inputs (stalldump.rs); sections [name], lines key = value\n") };
    out.section("dump");
    out.put("format", 1);
    out.put("what", &about.label);
    out.put("pid", std::process::id());
    out.put("fence", about.fence);
    out.put("list", format!("{} of {}", about.list, about.lists));
    out.put("command", about.command);
    out.put("recorded", op.at.text());
    out.put("stall", at_stall.text());
    out.put("ms_since_recorded", at_stall.ms.saturating_sub(op.at.ms));
    out.put(
        "evidence",
        "title memory (*-title.bin) is read at the stall and can differ from what the card read; the CPU side of a host \
         copy (*-cpu-side.bin) is the better evidence: for a copy in PC memory it is the bytes the card reads, for one in \
         the card's memory what was last sent (less the dirty runs listed); a constant buffer of a fresh table is copied \
         into the list's upload memory at submission (constant-*-upload.bin) unless VICTORY_CARD_STEPS moved it to the card",
    );
    for n in &op.notes {
        out.put("note", n);
    }
    out.section("command");
    out.put("what", &op.what);
    out.put("args", op.args.iter().map(u32::to_string).collect::<Vec<_>>().join(" "));
    out.put("compute", op.compute);
    out.put("pipeline", &op.pipeline);
    if let Some(h) = &op.heap {
        out.section("heap");
        out.put("title_heap", format!("{:#x}", h.title_heap));
        out.put("title_start", format!("{:#x}", h.title_start));
        out.put("host_cpu", format!("{:#x}", h.host_cpu));
        out.put("host_gpu", format!("{:#x}", h.host_gpu));
        out.put("step", h.step);
        out.put("title_slots", h.title_slots);
        out.put("dynamic_slots", h.dynamic_slots);
        out.put("raw_twins", h.raw_twins);
        out.put("view_limit", h.view_limit);
        out.put("logged", h.log.is_some());
    }
    for (i, s) in op.stages.iter().enumerate() {
        out.section(&format!("stage {i}"));
        out.put("hash", &s.hash);
        out.put("stage", s.stage);
        if let Some(t) = s.threads {
            out.put("threads", format!("{} {} {}", t[0], t[1], t[2]));
        }
        if let Some((param, dwords)) = s.user_param {
            out.put("user_param", format!("{param} {dwords}"));
        }
        let stem = format!("shader-{}.{}", s.hash, s.stage);
        out.put("container", dump_bytes(dir, &format!("{stem}.cdxil"), s.shader.container()));
        match s.shader.translated() {
            Some(t) => out.put("dxil", dump_bytes(dir, &format!("{stem}.dxil"), &t.host.dxil)),
            None => out.put("dxil", "not translated"),
        }
        for (title, host, kind) in &s.root_views {
            out.put("root_view", format!("{kind} title parameter {title} host parameter {host}"));
        }
        for u in &s.user {
            out.put(
                &format!("user.{}", u.index),
                format!(
                    "{} slot {} dword {} title {:#x} bound {}",
                    u.root,
                    u.slot,
                    u.dword,
                    u.title,
                    u.bound.map_or("-".to_owned(), |b| format!("{b:#x}"))
                ),
            );
        }
    }
    for (i, r) in op.roots.iter().enumerate() {
        out.section(&format!("root {i}"));
        match r {
            RootInput::None => out.put("kind", "none"),
            RootInput::Table { handle, offset } => {
                out.put("kind", "table");
                out.put("handle", format!("{handle:#x}"));
                out.put("offset", offset.map_or("-".to_owned(), |o| format!("{o:#x}")));
            }
            RootInput::Constants(v) => {
                out.put("kind", "constants");
                out.put("values", v.iter().map(|x| format!("{x:#x}")).collect::<Vec<_>>().join(" "));
            }
            RootInput::View { address } => {
                out.put("kind", "view");
                out.put("address", format!("{address:#x}"));
            }
        }
    }
    for (i, (param, address, copy)) in op.root_views.iter().enumerate() {
        out.section(&format!("root_view {i}"));
        out.put("parameter", param);
        out.put("address", format!("{address:#x}"));
        if let Some(c) = copy {
            let len = c.copy.left(*address).min(MOST);
            out.put("title_file", dump_title(dir, &format!("root-view-{i}-title.bin"), *address, len));
            copy_fields(&mut out, dir, &format!("root-view-{i}-copy"), c);
        }
    }
    for (i, t) in op.tables.iter().enumerate() {
        out.section(&format!("table {i}"));
        out.put("stage", t.stage);
        out.put("slot", t.slot);
        out.put("handle", format!("{:#x}", t.handle));
        out.put("bytes", t.bytes);
        out.put("fresh", t.fresh);
        out.put("title_file", dump_title(dir, &format!("table-{i}-title.bin"), t.handle, t.bytes));
        if let (Some(first), Some(h)) = (t.host_first, &op.heap) {
            let n = (t.bytes.div_ceil(32) as u32).max(1);
            out.put("host_first", first);
            out.put("host_slots", n);
            if let Some(bytes) = host_bytes(h, first, n) {
                out.put("host_file", dump_bytes(dir, &format!("table-{i}-host-descriptors.bin"), &bytes));
            }
            if let Some(log) = &h.log {
                for k in 0..n.min(512) {
                    out.put(&format!("host_slot.{}", first + k), write_text(log.get(first + k).as_ref()));
                }
            }
        }
    }
    for (i, e) in op.entries.iter().enumerate() {
        out.section(&format!("entry {i}"));
        out.put("stage", e.stage);
        out.put("kind", &e.kind);
        out.put("root", &e.root);
        out.put("slot", e.slot);
        out.put("dword", e.dword);
        out.put("stride", e.stride);
        out.put("table", format!("{:#x}", e.table));
        out.put("handle", format!("{:#x}", e.handle));
        out.put("title_index", e.title_index.map_or("-".to_owned(), |i| i.to_string()));
        if let Some(r) = &e.record {
            out.put("record", hex(r));
            let now = {
                let mut b = vec![0u8; r.len()];
                crate::host::read_into(e.handle as *const u8, &mut b).then_some(b)
            };
            out.put(
                "record_at_stall",
                match now {
                    Some(b) if &b == r => "the same".to_owned(),
                    Some(b) => format!("CHANGED: {}", hex(&b)),
                    None => "not readable".to_owned(),
                },
            );
        }
        out.put("decoded", &e.view_text);
        if let Some(v) = &e.view {
            out.put("decoded.debug", format!("{v:?}"));
        }
        if let Some((a, n)) = e.range {
            out.put("decoded.range", format!("{a:#x}+{n:#x}"));
        }
        if let Some((a, n)) = e.extent {
            out.put("decoded.extent", format!("{a:#x}+{n:#x}"));
        }
        out.put("user_index", e.user_index.map_or("-".to_owned(), |i| i.to_string()));
        out.put("fresh_table", e.fresh);
        match e.host_index {
            Some(index) => {
                out.put("host_slot", index);
                if let Some(h) = &op.heap {
                    let place = if index < h.title_slots {
                        "a title slot (mirrored)"
                    } else if index < h.title_slots + h.dynamic_slots {
                        "a dynamic slot"
                    } else if h.raw_twins != 0 && index >= h.raw_twins {
                        "a raw twin"
                    } else {
                        "past the dynamic slots (null)"
                    };
                    out.put("host_slot.place", place);
                    out.put("host_slot.gpu", format!("{:#x}", h.host_gpu + u64::from(index) * u64::from(h.step)));
                    if index > h.view_limit {
                        out.put("host_slot.clamped", format!("the shader clamps to {}", h.view_limit));
                    }
                }
                let stall = op.heap.as_ref().and_then(|h| h.log.as_ref()).and_then(|l| l.get(index));
                out.put("host_view_at_record", write_text(e.write.as_ref()));
                if let Some(w) = &e.write {
                    out.fields("host_view_at_record", &made_fields(&w.made));
                    out.put("host_view_at_record.by", w.by);
                    out.put("host_view_at_record.seq", w.at.seq);
                    out.put("host_view_at_record.frame", w.at.frame);
                    out.put("host_view_at_record.ms", w.at.ms);
                    out.put("host_view_at_record.sending", w.at.sending);
                    out.put("host_view_at_record.signalled", w.at.signalled);
                    out.put(
                        "host_view_at_record.written",
                        if w.at.sending >= about.fence {
                            "AFTER the stalled submission began to be sent"
                        } else {
                            "before the stalled submission was sent"
                        },
                    );
                }
                out.put("host_view_at_stall", write_text(stall.as_ref()));
                if let Some(w) = &stall {
                    out.fields("host_view_at_stall", &made_fields(&w.made));
                    out.put("host_view_at_stall.by", w.by);
                    out.put("host_view_at_stall.seq", w.at.seq);
                    out.put("host_view_at_stall.sending", w.at.sending);
                }
                let changed = match (&e.write, &stall) {
                    (Some(a), Some(b)) if a.at.seq == b.at.seq => "no".to_owned(),
                    (None, None) => "no (never written)".to_owned(),
                    (_, Some(b)) => format!(
                        "YES, rewritten after the command was recorded, {} (fence {} was {})",
                        if b.at.sending >= about.fence { "after the stalled submission began to be sent" } else { "before the stalled submission was sent: the card read the newer one" },
                        about.fence,
                        if b.at.sending >= about.fence { "on its way" } else { "not sent yet" }
                    ),
                    (Some(_), None) => "the log lost it".to_owned(),
                };
                out.put("host_view_changed_since_record", changed);
                if let Some(t) = &e.twin_write {
                    out.put("raw_twin_at_record", write_text(Some(t)));
                }
                if let Some(word) = e.stride_word {
                    out.put("strides_word_at_record", format!("{word:#x}"));
                }
                if let Some(h) = &op.heap
                    && let Some(bytes) = host_bytes(h, index, 1)
                {
                    out.put("host_descriptor_bytes_at_stall", hex(&bytes));
                }
            }
            None => out.put("host_slot", "-"),
        }
        if let Some((a, n)) = e.range {
            out.put("title_file", dump_title(dir, &format!("entry-{i}-title.bin"), a, n));
        }
        if let Some(c) = &e.copy {
            copy_fields(&mut out, dir, &format!("entry-{i}-copy"), c);
        }
        if let Some((cpu, title, size)) = e.constant_fill {
            out.put("constant_upload", format!("{cpu:#x} from {title:#x}, {size} bytes"));
            let mut bytes = vec![0u8; size as usize];
            if crate::host::read_into(cpu as *const u8, &mut bytes) {
                out.put("constant_upload_file", dump_bytes(dir, &format!("constant-{i}-upload.bin"), &bytes));
            } else {
                out.put("constant_upload_file", "not readable");
            }
        }
    }
    std::fs::write(dir.join("manifest.txt"), out.text).map_err(|e| format!("{}: {e}", dir.display()))
}

/// The inputs a list kept, by noted command ([`crate::crumbs::Book`]).
#[derive(Clone, Default)]
pub(crate) struct Kept(pub(crate) Vec<(usize, Arc<OpInputs>)>);

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} commands' inputs", self.0.len())
    }
}

impl Kept {
    /// Most commands a list keeps the inputs of (the rest are not kept).
    pub(crate) const MOST: usize = 1 << 16;

    pub(crate) fn of(&self, command: usize) -> Option<&Arc<OpInputs>> {
        self.0.iter().rev().find(|(k, _)| *k == command).map(|(_, op)| op)
    }
}

/// Writes the dump into `dir`: `first`, the stuck command (or, `Err`, why
/// none was kept for it), into the folder itself; `before`, commands before
/// it in the same list, into `before-<k>/`.
pub(crate) fn write(
    dir: &Path,
    first: Result<(About, Arc<OpInputs>), String>,
    before: &[(About, Arc<OpInputs>)],
) -> Result<PathBuf, String> {
    let at_stall = now();
    let mut said = Vec::new();
    match first {
        Ok((about, op)) => {
            if let Err(e) = write_one(dir, &op, &about, at_stall) {
                said.push(e);
            }
        }
        Err(why) => {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let mut out = Out { text: String::from("# victory-gpu stall inputs (stalldump.rs)\n") };
            out.section("dump");
            out.put("format", 1);
            out.put("what", why);
            out.put("stall", at_stall.text());
            let _ = std::fs::write(dir.join("manifest.txt"), out.text);
        }
    }
    for (about, op) in before {
        if let Err(e) = write_one(&dir.join(format!("before-{}", about.command)), op, about, at_stall) {
            said.push(e);
        }
    }
    match said.is_empty() {
        true => Ok(dir.to_owned()),
        false => Err(said.join("; ")),
    }
}

/// The folder of the stall of the submission with fence value `fence`.
pub(crate) fn folder(fence: u64) -> PathBuf {
    crate::crumbs::dump_dir().join(format!("stall-inputs-{}-{fence}", std::process::id()))
}

// ---- Reading a manifest back.

/// A manifest read back: its sections in order, each its lines.
#[derive(Debug, Default)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct Manifest {
    pub(crate) sections: Vec<(String, Vec<(String, String)>)>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl Manifest {
    pub(crate) fn parse(text: &str) -> Manifest {
        let mut m = Manifest::default();
        for line in text.lines() {
            let line = line.trim_end();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                m.sections.push((name.to_owned(), Vec::new()));
                continue;
            }
            if let Some((k, v)) = line.split_once(" = ")
                && let Some((_, lines)) = m.sections.last_mut()
            {
                lines.push((k.to_owned(), v.to_owned()));
            }
        }
        m
    }

    pub(crate) fn section(&self, name: &str) -> Option<&[(String, String)]> {
        self.sections.iter().find(|(n, _)| n == name).map(|(_, l)| l.as_slice())
    }

    /// The first value of `key` in section `name`.
    pub(crate) fn get(&self, name: &str, key: &str) -> Option<&str> {
        self.section(name)?.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// The sections whose names begin with `prefix` (`"entry "`).
    pub(crate) fn all(&self, prefix: &str) -> Vec<(&str, &[(String, String)])> {
        self.sections.iter().filter(|(n, _)| n.starts_with(prefix)).map(|(n, l)| (n.as_str(), l.as_slice())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_reads_back_as_written() {
        let mut out = Out::default();
        out.section("dump");
        out.put("format", 1);
        out.put("what", "two\nlines");
        out.section("entry 0");
        out.put("kind", "Srv");
        out.put("host_slot", 805_035);
        out.section("entry 1");
        out.put("kind", "Cbv");
        let m = Manifest::parse(&out.text);
        assert_eq!(m.get("dump", "format"), Some("1"));
        assert_eq!(m.get("dump", "what"), Some("two | lines"));
        assert_eq!(m.all("entry ").len(), 2);
        assert_eq!(m.get("entry 0", "host_slot"), Some("805035"));
        assert_eq!(m.get("entry 1", "kind"), Some("Cbv"));
    }

    #[test]
    fn made_descriptors_read_as_their_kind() {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32A32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV { FirstElement: 4, NumElements: 96, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_NONE },
            },
        };
        let m = Made { kind: Kind::Srv, desc: Some(bytes_of(&desc)), resource: 1, resource_gpu: 0x1000, ..Made::default() };
        assert_eq!(made_text(&m), "srv buffer typed f2 [first 4, 96] stride 0 at 0x1040");
        let f = made_fields(&m);
        let get = |k: &str| f.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        assert_eq!(get("buffer.kind").as_deref(), Some("typed"));
        assert_eq!(get("buffer.first_element").as_deref(), Some("4"));
        let raw = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { NumElements: 8, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() },
            },
        };
        let m = Made { kind: Kind::Uav, desc: Some(bytes_of(&raw)), ..Made::default() };
        assert_eq!(made_text(&m), "uav buffer raw f39 [first 0, 8] stride 0 null");
        let cbv = D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: 0x2000, SizeInBytes: 256 };
        let m = Made { kind: Kind::Cbv, desc: Some(bytes_of(&cbv)), ..Made::default() };
        assert_eq!(made_text(&m), "cbv 0x2000+0x100");
    }

    /// A stuck dispatch made by hand: a fresh table of a raw buffer view and
    /// a constant buffer, its slot rewritten after the command was recorded
    /// (while the stalled submission is on its way). The dump says what the
    /// host made, when, and that it changed; its files hold the bytes.
    #[test]
    fn a_stuck_commands_inputs_are_dumped_and_read_back() {
        use crate::descriptor::View;
        use crate::descriptor::host::HostHeap;
        crate::crumbs::force_on();
        let Some(host) = crate::host::host() else {
            eprintln!("no host device: skipped");
            return;
        };
        let Some(heap) = HostHeap::new(false, 64) else { return };
        assert!(heap.dump_info(0, 0).log.is_some(), "a view heap keeps a log with breadcrumbs on");
        // Title memory: a counting pattern, a 128-dword raw view of it at 256.
        let mut memory = vec![0u64; 1 << 12];
        let base = (memory.as_ptr() as u64).next_multiple_of(4096);
        for (k, w) in memory.iter_mut().enumerate() {
            *w = (k as u64).wrapping_mul(0x0101_0101_0101_0101);
        }
        let start = base + 256;
        let resource: [u32; 14] = [1, 0, 0, 0, 8192, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
        let mut words = [0u32; 16];
        words[..10].copy_from_slice(&[39, 1, 5768, 0, 0, 0, 128, 0, 1, 0]);
        (words[10], words[11]) = (start as u32, (start >> 32) as u32);
        let view = View::Placed(false, resource, words);
        let slot = heap.dynamic(2).expect("dynamic slots");
        heap.make_at(slot, &view);
        let recorded = heap.slot_write(slot).expect("the write is logged");
        assert_eq!(recorded.made.kind, Kind::Srv);
        assert_eq!(recorded.by, "make_at (a fresh table)");
        let fields = made_fields(&recorded.made);
        let field = |k: &str| fields.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        assert_eq!(field("buffer.kind").as_deref(), Some("raw"), "{fields:?}");
        assert_eq!(field("buffer.elements").as_deref(), Some("128"), "{fields:?}");
        // A constant buffer in the next slot.
        let (upload, _) = host.upload_buffer(4096).expect("an upload buffer");
        // SAFETY: a live buffer.
        let gpu = unsafe { upload.GetGPUVirtualAddress() };
        heap.constant_at(slot + 1, &upload, gpu + 256, 64);
        let cbv = heap.slot_write(slot + 1).expect("logged");
        assert_eq!(made_text(&cbv.made), format!("cbv {:#x}+0x100", gpu + 256));
        let info = heap.dump_info(0, 0);
        let copy = crate::descriptor::host::buffer_extent(&view)
            .and_then(|(b, w)| crate::shadow::peek_any(b, w))
            .map(|copy| CopyInputs { copy, range: (start, 512) });
        assert!(copy.is_some(), "the view's copy is found without making one");
        let entry = |dword: u32, kind: &str, index: u32, write: SlotWrite, view: Option<View>, range, copy| EntryInput {
            stage: 0,
            kind: kind.into(),
            root: "Table".into(),
            slot: 1,
            dword,
            stride: 0,
            table: base,
            handle: base + u64::from(dword) * 4,
            title_index: Some(dword / 8),
            record: Some(vec![0xab; 32]),
            view_text: "synthetic".into(),
            view,
            range,
            extent: None,
            user_index: Some(5),
            host_index: Some(index),
            fresh: true,
            write: Some(write),
            twin_write: None,
            stride_word: Some(1),
            copy,
            constant_fill: Some((memory.as_ptr() as usize, start, 64)).filter(|_| kind == "Cbv"),
        };
        let op = OpInputs {
            what: "dispatch 5x5x30".into(),
            args: vec![5, 5, 30],
            compute: true,
            pipeline: "[compute synthetic]".into(),
            at: now(),
            heap: Some(info),
            stages: Vec::new(),
            roots: vec![RootInput::Constants(vec![1, 2]), RootInput::Table { handle: base, offset: Some(slot * 32) }],
            entries: vec![
                entry(0, "Srv", slot, recorded, Some(view.clone()), Some((start, 512)), copy),
                entry(8, "Cbv", slot + 1, cbv, Some(View::Constant(start, 64)), Some((start, 64)), None),
            ],
            tables: vec![TableInputs { stage: 0, slot: 1, handle: base, bytes: 64, host_first: Some(slot), fresh: true }],
            root_views: Vec::new(),
            notes: vec!["made by hand".into()],
        };
        // The stalled submission goes out; then something rewrites the slot.
        let fence = SENDING.load(Ordering::Relaxed) + 1000;
        sending(fence);
        heap.make_null(slot);
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("stall-inputs-1-2");
        let about = |command| About { label: format!("FIRST UNFINISHED command {command} of list 0 of 1"), fence, list: 0, lists: 1, command };
        let op = Arc::new(op);
        let written = write(&folder, Ok((about(3), op.clone())), &[(about(2), op.clone())]).unwrap();
        let text = std::fs::read_to_string(written.join("manifest.txt")).unwrap();
        eprintln!("{text}");
        let m = Manifest::parse(&text);
        assert_eq!(m.get("dump", "fence"), Some(fence.to_string().as_str()));
        assert_eq!(m.get("command", "args"), Some("5 5 30"));
        assert_eq!(m.all("entry ").len(), 2);
        let e = |k: &str| m.get("entry 0", k).unwrap_or_else(|| panic!("entry 0 has no {k}: {text}"));
        assert_eq!(e("host_slot"), slot.to_string());
        assert_eq!(e("host_slot.place"), "a dynamic slot");
        assert_eq!(e("host_view_at_record.kind"), "Srv");
        assert_eq!(e("host_view_at_record.buffer.kind"), "raw");
        assert_eq!(e("host_view_at_record.by"), "make_at (a fresh table)");
        assert_eq!(e("host_view_at_record.written"), "before the stalled submission was sent");
        assert!(e("host_view_changed_since_record").starts_with("YES"), "{text}");
        assert!(e("host_view_changed_since_record").contains("after the stalled submission began"), "{text}");
        assert_eq!(e("host_view_at_stall.by"), "make_null");
        assert!(e("host_view_at_stall").contains("null"), "{text}");
        assert!(e("host_descriptor_bytes_at_stall").len() >= 64, "{text}");
        assert!(e("entry-0-copy.cpu_side").contains("PC memory") || e("entry-0-copy.cpu_side").contains("card"), "{text}");
        // The title's bytes of the view, as they are.
        let bin = std::fs::read(written.join("entry-0-title.bin")).unwrap();
        assert_eq!(bin.len(), 512);
        // SAFETY: inside `memory`.
        let want = unsafe { std::slice::from_raw_parts(start as *const u8, 512) };
        assert_eq!(bin, want);
        assert_eq!(std::fs::read(written.join("entry-0-copy-cpu-side.bin")).unwrap().len(), 512);
        assert_eq!(m.get("entry 1", "host_view_at_record.cbv.size"), Some("256"));
        assert!(m.get("entry 1", "constant_upload_file").is_some_and(|f| f.contains("64 bytes")), "{text}");
        assert_eq!(m.get("table 0", "host_slots"), Some("2"));
        assert!(m.get("table 0", &format!("host_slot.{}", slot + 1)).is_some_and(|w| w.contains("cbv")), "{text}");
        // The command before it, beside.
        let before = Manifest::parse(&std::fs::read_to_string(written.join("before-2/manifest.txt")).unwrap());
        assert_eq!(before.get("dump", "command"), Some("2"));
        // An unreadable range is said, not a crash.
        let said = dump_title(dir.path(), "nothing.bin", 0x10, 4096);
        assert!(said.contains("0 of them readable"), "{said}");
        drop(memory);
    }

    /// What the log costs a slot made for a fresh table (`make_at` of a raw
    /// buffer view, its copy found), kept and not kept. Prints the times;
    /// run alone (`--ignored --nocapture`): other tests share the switch.
    #[test]
    #[ignore = "a timing, not a check"]
    fn what_the_slot_log_costs() {
        use crate::descriptor::View;
        use crate::descriptor::host::HostHeap;
        crate::crumbs::force_on();
        let Some(_host) = crate::host::host() else { return };
        let Some(heap) = HostHeap::new(false, 64) else { return };
        let memory = vec![0u64; 1 << 12];
        let start = (memory.as_ptr() as u64).next_multiple_of(4096);
        let resource: [u32; 14] = [1, 0, 0, 0, 8192, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
        let mut words = [0u32; 16];
        words[..10].copy_from_slice(&[39, 1, 5768, 0, 0, 0, 128, 0, 1, 0]);
        (words[10], words[11]) = (start as u32, (start >> 32) as u32);
        let view = View::Placed(false, resource, words);
        let slot = heap.dynamic(1).unwrap();
        let time = |n: u32| {
            let began = std::time::Instant::now();
            for _ in 0..n {
                heap.make_at(slot, &view);
            }
            began.elapsed().as_nanos() as f64 / f64::from(n)
        };
        time(1000);
        let kept = time(20_000);
        SUSPENDED.store(true, Ordering::Relaxed);
        time(1000);
        let not = time(20_000);
        SUSPENDED.store(false, Ordering::Relaxed);
        eprintln!("make_at of a buffer view: {kept:.0} ns with the log, {not:.0} ns without ({:.0} ns more)", kept - not);
        let each = |what: &str, f: &dyn Fn()| {
            let began = std::time::Instant::now();
            for _ in 0..20_000 {
                f();
            }
            eprintln!("  {what}: {:.0} ns", began.elapsed().as_nanos() as f64 / 20_000.0);
        };
        let (buffer, _) = _host.shared_buffer(1 << 16).unwrap();
        let ptr = heap.dump_info(0, 0).host_cpu + 64 * slot as usize;
        each("now()", &|| {
            std::hint::black_box(now());
        });
        each("resource_made", &|| {
            std::hint::black_box(resource_made(Kind::Srv, Some(&buffer), None));
        });
        each("find", &|| {
            std::hint::black_box(find(ptr));
        });
        let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0x1234_5600 };
        each("find (a staged handle)", &|| {
            std::hint::black_box(find(at.ptr));
        });
        each("made_srv (staged)", &|| made_srv(Some(&buffer), None, at));
        let dst = D3D12_CPU_DESCRIPTOR_HANDLE { ptr };
        each("copied", &|| copied(dst, at));
        each("staged insert", &|| {
            STAGED.with(|s| s.borrow_mut().insert(12345, Made::default()));
        });
    }
}
