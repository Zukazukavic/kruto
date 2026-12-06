//! Watches the title's acceleration-structure builder so the compacted
//! size it asks for is present when the title reads it
//! (`VICTORY_BVH_SIZE_ANSWER=1`; off by default).
//!
//! The title writes a compacted-size query into a batched build element,
//! reads the answer slot a frame or two later and copies the structure into
//! memory of that size. The builder's own compute program stores the answer
//! on the card after the call has returned, so the title can read the slot
//! before it holds this structure's size and copy over its neighbours.
//!
//! With the switch (and `VICTORY_BVH_BUILDER=1`), the two builder methods
//! involved are bound to wrappers here (the title's main image imports them
//! from its `XboxBvhBuilder.dll` by name; the runtime asks [`hook`] while it
//! binds them). The wrappers call the builder's own methods with the title's
//! arguments and change nothing of what it runs. The prebuild-info wrapper
//! remembers, for each input shape, the largest result size the builder told
//! the title. At the batched build, that size is written into every
//! compacted-size slot before the real call and again after it. Later stores
//! from the builder into those slots are kept out of title memory
//! ([`keep_answers`]); a slot asked for another kind of information belongs
//! to the builder again.
//!
//! The answer is the builder's `ResultDataMaxSizeInBytes` for those inputs,
//! which a compacted structure never exceeds: the title takes at least as
//! much memory as the copy writes, sometimes more.
//!
//! Unset or `0`: [`hook`] binds nothing, and nothing here runs.
//!
//! From upstream PR #718 (801070ae), where it is on unless `0`.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// `VICTORY_BVH_SIZE_ANSWER`'s meaning: on only with `1`.
pub fn parse_answers(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Whether compacted sizes are answered at the builder's call.
pub fn answers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        parse_answers(std::env::var("VICTORY_BVH_SIZE_ANSWER").ok().as_deref()) && crate::pipeline::builder_allowed()
    })
}

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC`, as the title
/// passes it (48 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildDesc {
    pub dest: u64,
    pub inputs: Inputs,
    /// A refit or update's source structure (0 for a build).
    pub source: u64,
    pub scratch: u64,
}

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS` (24 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inputs {
    pub top: bool,
    pub flags: u32,
    /// Instances, or geometry descs.
    pub count: u32,
    /// The descs are an array of pointers (`DescsLayout` 1), else an array.
    pub pointers: bool,
    pub descs: u64,
}

/// `D3D12_RAYTRACING_GEOMETRY_DESC` (56 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Geometry {
    Triangles {
        flags: u32,
        transform: u64,
        index_format: u32,
        vertex_format: u32,
        indices: u32,
        vertices: u32,
        index_buffer: u64,
        vertex_buffer: u64,
        vertex_stride: u64,
    },
    Boxes {
        flags: u32,
        count: u64,
        boxes: u64,
        stride: u64,
    },
}

/// One element of the batched build's array: the standard desc, at 48 the
/// number of postbuild-info descs, and at 56 their address (the builder's
/// own loop walks 80-byte elements and reads them there).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Element {
    pub desc: BuildDesc,
    pub postbuilds: u32,
    pub postbuild_descs: u64,
}

pub const BUILD_DESC_BYTES: usize = 48;
pub const INPUTS_BYTES: usize = 24;
pub const GEOMETRY_DESC_BYTES: usize = 56;
pub const ELEMENT_BYTES: usize = 80;
pub const POSTBUILD_DESC_BYTES: usize = 16;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE`.
pub const COMPACTED_SIZE: u32 = 0;
const PERFORM_UPDATE: u32 = 0x20;

fn dword(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn qword(bytes: &[u8], at: usize) -> u64 {
    u64::from(dword(bytes, at)) | u64::from(dword(bytes, at + 4)) << 32
}

impl BuildDesc {
    fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < BUILD_DESC_BYTES {
            return None;
        }
        Some(Self {
            dest: qword(bytes, 0),
            inputs: Inputs::parse(&bytes[8..])?,
            source: qword(bytes, 32),
            scratch: qword(bytes, 40),
        })
    }

    fn plausible(&self) -> bool {
        let address = |a: u64| a != 0 && a < 1 << 40 && a.is_multiple_of(256);
        address(self.dest)
            && self.inputs.flags < 0x100
            && self.inputs.count < 1 << 24
            && (self.inputs.count == 0 || self.inputs.descs != 0)
            && (self.source == 0 || address(self.source))
            && (self.inputs.flags & PERFORM_UPDATE == 0 || self.source != 0)
    }
}

impl Inputs {
    fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < INPUTS_BYTES {
            return None;
        }
        let (kind, layout) = (dword(bytes, 0), dword(bytes, 12));
        if kind > 1 || layout > 1 {
            return None;
        }
        Some(Self {
            top: kind == 0,
            flags: dword(bytes, 4),
            count: dword(bytes, 8),
            pointers: layout == 1,
            descs: qword(bytes, 16),
        })
    }

    /// What the maximum size follows from: the input kind and flags and
    /// each geometry's kind, flags, formats and counts. Buffer addresses
    /// are not part of it: the builder is told sizes before it places data.
    fn key(&self, geometries: &[Geometry]) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.top, self.flags, self.count).hash(&mut h);
        for g in geometries {
            match *g {
                Geometry::Triangles { flags, index_format, vertex_format, indices, vertices, .. } => {
                    (0u8, flags, index_format, vertex_format, indices, vertices).hash(&mut h);
                }
                Geometry::Boxes { flags, count, .. } => (1u8, flags, count).hash(&mut h),
            }
        }
        h.finish()
    }
}

impl Geometry {
    fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < GEOMETRY_DESC_BYTES {
            return None;
        }
        let flags = dword(bytes, 4);
        match dword(bytes, 0) {
            0 => Some(Self::Triangles {
                flags,
                transform: qword(bytes, 8),
                index_format: dword(bytes, 16),
                vertex_format: dword(bytes, 20),
                indices: dword(bytes, 24),
                vertices: dword(bytes, 28),
                index_buffer: qword(bytes, 32),
                vertex_buffer: qword(bytes, 40),
                vertex_stride: qword(bytes, 48),
            }),
            1 => Some(Self::Boxes {
                flags,
                count: qword(bytes, 8),
                boxes: qword(bytes, 16),
                stride: qword(bytes, 24),
            }),
            _ => None,
        }
    }
}

impl Element {
    fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < ELEMENT_BYTES {
            return None;
        }
        Some(Self {
            desc: BuildDesc::parse(bytes)?,
            postbuilds: dword(bytes, 48),
            postbuild_descs: qword(bytes, 56),
        })
    }
}

/// `len` bytes of committed title CPU memory at `at`, if it can be read.
fn title_bytes(at: u64, len: usize) -> Option<Vec<u8>> {
    if at == 0 || len == 0 || !crate::texture::committed(at as *const u8, len) {
        return None;
    }
    // SAFETY: committed memory read while the title's calling thread waits
    // in one of the wrappers below.
    Some(unsafe { std::slice::from_raw_parts(at as *const u8, len) }.to_vec())
}

/// The geometry descs of bottom-level `inputs`, all or none.
fn geometries(inputs: &Inputs) -> Option<Vec<Geometry>> {
    if inputs.top {
        return Some(Vec::new());
    }
    let n = inputs.count as usize;
    if n == 0 || n > 4096 {
        return None;
    }
    if inputs.pointers {
        let pointers = title_bytes(inputs.descs, 8 * n)?;
        (0..n)
            .map(|k| Geometry::parse(&title_bytes(qword(&pointers, 8 * k), GEOMETRY_DESC_BYTES)?))
            .collect()
    } else {
        title_bytes(inputs.descs, GEOMETRY_DESC_BYTES * n)?
            .chunks_exact(GEOMETRY_DESC_BYTES)
            .map(Geometry::parse)
            .collect()
    }
}

/// The largest result sizes the builder told the title, by input shape,
/// with a bound on how many are remembered.
#[derive(Default)]
struct Told {
    sizes: HashMap<u64, u64>,
    order: VecDeque<u64>,
}

const TOLD: usize = 4096;

impl Told {
    /// Keeps the largest size told for `key` (upstream keeps the last): the
    /// same shape asked with and without a stream desc, or a hash shared by
    /// two shapes, must not make the answer smaller than either needs.
    fn put(&mut self, key: u64, size: u64) {
        if let Some(had) = self.sizes.get_mut(&key) {
            *had = (*had).max(size);
            return;
        }
        self.sizes.insert(key, size);
        self.order.push_back(key);
        if self.order.len() > TOLD
            && let Some(oldest) = self.order.pop_front()
        {
            self.sizes.remove(&oldest);
        }
    }
}

static TOLD_SIZES: std::sync::LazyLock<Mutex<Told>> = std::sync::LazyLock::new(Mutex::default);
/// Title calls to the builder's prebuild method, without and with a stream
/// desc. A size asked now uses the title's form only when it has been seen.
static STREAMS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

type Prebuild = extern "win64" fn(*mut c_void, *const c_void, *const c_void, *mut u64);
type Batched = extern "win64" fn(*mut c_void, *mut c_void, u32, *const c_void);

/// The real builder methods, where the title's imports pointed.
static REAL: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
const BATCHED: usize = 0;
const PREBUILD: usize = 1;

/// Since the start: batched builds seen, slots answered with a size told to
/// the title, slots answered with a size asked again, compacted-size slots
/// left to the builder (no size known), the builder's late stores kept off
/// an answered slot.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const BUILDS: usize = 0;
const BY_TOLD: usize = 1;
const BY_ASKING: usize = 2;
const UNKNOWN: usize = 3;
const KEPT: usize = 4;

/// `XboxBvhBuilder::GetRaytracingAccelerationStructurePrebuildInfo`: the
/// sizes the builder says a structure and its scratch memory need.
extern "win64" fn prebuild(this: *mut c_void, inputs: *const c_void, stream: *const c_void, info: *mut u64) {
    let real = REAL[PREBUILD].load(Ordering::Relaxed);
    if real == 0 {
        return;
    }
    // SAFETY: the builder's method, with the title's arguments.
    let real: Prebuild = unsafe { std::mem::transmute(real) };
    real(this, inputs, stream, info);
    STREAMS[usize::from(!stream.is_null())].fetch_add(1, Ordering::Relaxed);
    let read = title_bytes(inputs as u64, INPUTS_BYTES).as_deref().and_then(Inputs::parse);
    let said = title_bytes(info as u64, 24).map(|b| [0, 8, 16].map(|at| qword(&b, at)));
    let key = read.as_ref().and_then(|i| Some(i.key(&geometries(i)?)));
    if let (Some(key), Some([size, ..])) = (key, said) {
        TOLD_SIZES.lock().unwrap_or_else(|e| e.into_inner()).put(key, size);
    }
}

/// The most bytes a structure of `inputs` can take, as the builder itself
/// said: remembered from the title's prebuild call, else asked again when
/// the title was seen to ask without a stream desc only.
fn max_size(this: *mut c_void, inputs: &Inputs, at: u64) -> Option<(u64, usize)> {
    let told = geometries(inputs).and_then(|g| {
        TOLD_SIZES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sizes
            .get(&inputs.key(&g))
            .copied()
    });
    let size = match told {
        Some(size) => (size, BY_TOLD),
        None => {
            let real = REAL[PREBUILD].load(Ordering::Relaxed);
            if real == 0 || STREAMS[0].load(Ordering::Relaxed) == 0 || STREAMS[1].load(Ordering::Relaxed) != 0 {
                return None;
            }
            let mut info = [0u64; 3];
            // SAFETY: the builder's method, with the builder the title is
            // calling and the inputs the title passed to the batched build.
            let real: Prebuild = unsafe { std::mem::transmute(real) };
            real(this, at as *const c_void, std::ptr::null(), info.as_mut_ptr());
            (info[0], BY_ASKING)
        }
    };
    (size.0 != 0 && size.0 < 1 << 32).then_some(size)
}

/// Slots holding an answer of ours, and the span they lie in.
static SLOTS: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
static SPAN: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(0)];
/// The title uses a ring of slots in a small buffer.
const SLOTS_MOST: usize = 1 << 16;

fn hold_slot(slot: u64) -> bool {
    let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    if slots.len() >= SLOTS_MOST && !slots.contains(&slot) {
        return false;
    }
    slots.insert(slot);
    SPAN[0].fetch_min(slot, Ordering::Relaxed);
    SPAN[1].fetch_max(slot + 8, Ordering::Relaxed);
    true
}

fn free_slot(slot: u64) {
    if slot < SPAN[1].load(Ordering::Relaxed) {
        SLOTS.lock().unwrap_or_else(|e| e.into_inner()).remove(&slot);
    }
}

#[cfg(test)]
static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
fn reset_slots() {
    SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    SPAN[0].store(u64::MAX, Ordering::Relaxed);
    SPAN[1].store(0, Ordering::Relaxed);
}

/// Whether `[from, to)` may hold a slot: two loads, and nothing more while
/// no slot was ever answered (the switch off).
fn in_span(from: u64, to: u64) -> bool {
    from < SPAN[1].load(Ordering::Relaxed) && to > SPAN[0].load(Ordering::Relaxed)
}

/// Whether `[at, at + len)` overlaps a slot that holds an answer of ours.
pub(crate) fn answered(at: usize, len: usize) -> bool {
    let (from, to) = (at as u64, (at + len) as u64);
    in_span(from, to)
        && SLOTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .range(from.saturating_sub(7)..to)
            .next()
            .is_some()
}

/// Before what shaders wrote goes into title memory at `at`, the bytes of
/// slots holding an answer stay as they are. The builder's store of a
/// compacted size lands frames later, by when the slot may be another
/// structure's. `None` if `merged` is already right.
pub(crate) fn keep_answers(at: usize, title: &[u8], merged: &[u8]) -> Option<Vec<u8>> {
    let (from, to) = (at as u64, (at + merged.len().min(title.len())) as u64);
    if !in_span(from, to) {
        return None;
    }
    let slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let mut kept: Option<Vec<u8>> = None;
    for &slot in slots.range(from.saturating_sub(7)..to) {
        let (a, b) = ((slot.max(from) - from) as usize, ((slot + 8).min(to) - from) as usize);
        if merged[a..b] == title[a..b] {
            continue;
        }
        kept.get_or_insert_with(|| merged.to_vec())[a..b].copy_from_slice(&title[a..b]);
        COUNTS[KEPT].fetch_add(1, Ordering::Relaxed);
    }
    kept
}

fn put_answer(slot: u64, size: u64) {
    let bytes = size.to_le_bytes();
    crate::host::write_mapped(slot as *mut u8, bytes.as_ptr(), bytes.len());
}

/// Writes the answer into each compacted-size slot of a batched build.
fn answer_sizes(this: *mut c_void, n: u32, descs: u64) -> Vec<(u64, u64)> {
    let mut answered = Vec::new();
    let Some(bytes) = title_bytes(descs, ELEMENT_BYTES * (n as usize).min(4096)) else {
        return answered;
    };
    for (k, bytes) in bytes.chunks_exact(ELEMENT_BYTES).enumerate() {
        let Some(element) = Element::parse(bytes).filter(|e| e.desc.plausible() && (1..=8).contains(&e.postbuilds)) else {
            continue;
        };
        let Some(posts) = title_bytes(element.postbuild_descs, POSTBUILD_DESC_BYTES * element.postbuilds as usize) else {
            continue;
        };
        for post in posts.chunks_exact(POSTBUILD_DESC_BYTES) {
            let (slot, kind) = (qword(post, 0), dword(post, 8));
            if kind != COMPACTED_SIZE || title_bytes(slot, 8).is_none() {
                free_slot(slot);
                continue;
            }
            let inputs_at = descs + (k * ELEMENT_BYTES + 8) as u64;
            let Some((size, how)) = max_size(this, &element.desc.inputs, inputs_at) else {
                COUNTS[UNKNOWN].fetch_add(1, Ordering::Relaxed);
                free_slot(slot);
                continue;
            };
            if !hold_slot(slot) {
                COUNTS[UNKNOWN].fetch_add(1, Ordering::Relaxed);
                free_slot(slot);
                continue;
            }
            put_answer(slot, size);
            COUNTS[how].fetch_add(1, Ordering::Relaxed);
            answered.push((slot, size));
        }
    }
    answered
}

/// `XboxBvhBuilder::BuildRaytracingAccelerationStructureBatched2X`. Bound
/// only with [`answers`] ([`hook`]).
extern "win64" fn batched(this: *mut c_void, list: *mut c_void, n: u32, descs: *const c_void) {
    // Not with the direct Vulkan host: the answers stand in for the reference host's builder
    // gating, which that host does not have (the loader does not bind this wrapper there).
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    if crate::vulkan::active() {
        crate::vulkan::refused("ray-tracing-size-answer");
        let real = REAL[BATCHED].load(Ordering::Relaxed);
        if real != 0 {
            // SAFETY: the method the title imported, with the title's arguments.
            let real: Batched = unsafe { std::mem::transmute(real) };
            real(this, list, n, descs);
        }
        return;
    }
    let answered = answer_sizes(this, n, descs as u64);
    let real = REAL[BATCHED].load(Ordering::Relaxed);
    if real != 0 {
        // SAFETY: the method the title imported, with the title's arguments.
        let real: Batched = unsafe { std::mem::transmute(real) };
        real(this, list, n, descs);
    }
    // The builder may have recorded a size while it ran; the title needs
    // ours when it reads the slot.
    for &(slot, size) in &answered {
        if title_bytes(slot, 8).is_some_and(|b| qword(&b, 0) != size) {
            put_answer(slot, size);
        }
    }
    let builds = COUNTS[BUILDS].fetch_add(1, Ordering::Relaxed) + 1;
    if builds.is_power_of_two() {
        let [_, told, asked, unknown, kept] = COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
        tracing::info!(
            builds,
            told,
            asked,
            unknown,
            kept,
            "VICTORY_BVH_SIZE_ANSWER: compacted-size slots answered at the builder's call (told: sizes the title was told; asked: asked of the builder again; unknown: left to the builder; kept: its late stores kept off an answered slot)"
        );
    }
}

const BATCHED_SYMBOL: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z";
const PREBUILD_SYMBOL: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@PEBUD3D12XBOX_XDXR_STREAM_DESC@@PEAUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO@@@Z";

/// The library the two methods are imported from.
pub const BUILDER_DLL: &str = "XboxBvhBuilder.dll";
/// The builder's methods that get wrappers (the title's import names).
pub const WRAPPED: [&str; 2] = [BATCHED_SYMBOL, PREBUILD_SYMBOL];

fn wrapper_of(symbol: &str) -> Option<(usize, usize)> {
    match symbol {
        BATCHED_SYMBOL => Some((BATCHED, batched as *const () as usize)),
        PREBUILD_SYMBOL => Some((PREBUILD, prebuild as *const () as usize)),
        _ => None,
    }
}

/// The address to bind instead of the builder's own method `real`, when
/// compacted sizes are answered and `symbol` (an export of [`BUILDER_DLL`])
/// is one of the two methods involved. `None`: bind `real`.
pub fn hook(symbol: &str, real: usize) -> Option<usize> {
    if !answers() {
        return None;
    }
    let (which, wrapper) = wrapper_of(symbol)?;
    REAL[which].store(real, Ordering::Relaxed);
    Some(wrapper)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc_bytes(dest: u64, flags: u32, count: u32, descs: u64) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(dest.to_le_bytes()); // result
        b.extend(1u32.to_le_bytes()); // bottom level
        b.extend(flags.to_le_bytes());
        b.extend(count.to_le_bytes());
        b.extend(0u32.to_le_bytes()); // desc layout: an array
        b.extend(descs.to_le_bytes());
        b.extend(0u64.to_le_bytes()); // source
        b.extend(0x1_dc00_0000u64.to_le_bytes()); // scratch
        assert_eq!(b.len(), BUILD_DESC_BYTES);
        b
    }

    fn element_bytes(desc: &[u8], postbuilds: u32, postbuild_descs: u64) -> Vec<u8> {
        let mut b = desc.to_vec();
        b.extend(u64::from(postbuilds).to_le_bytes());
        b.extend(postbuild_descs.to_le_bytes());
        b.extend([0u8; 16]);
        assert_eq!(b.len(), ELEMENT_BYTES);
        b
    }

    fn triangles(indices: u32, vertices: u32, buffer: u64) -> Geometry {
        Geometry::Triangles {
            flags: 1,
            transform: 0,
            index_format: 57,
            vertex_format: 6,
            indices,
            vertices,
            index_buffer: buffer,
            vertex_buffer: buffer + 0x100,
            vertex_stride: 12,
        }
    }

    /// `n` triangle geometry descs of `indices` and `vertices` each.
    fn geometry_bytes(n: usize, indices: u32, vertices: u32) -> Vec<u8> {
        let mut b = vec![0u8; GEOMETRY_DESC_BYTES];
        b[0..4].copy_from_slice(&0u32.to_le_bytes()); // triangles
        b[4..8].copy_from_slice(&1u32.to_le_bytes());
        b[16..20].copy_from_slice(&57u32.to_le_bytes());
        b[20..24].copy_from_slice(&6u32.to_le_bytes());
        b[24..28].copy_from_slice(&indices.to_le_bytes());
        b[28..32].copy_from_slice(&vertices.to_le_bytes());
        b.repeat(n)
    }

    fn post(slot: u64, kind: u32) -> Vec<u8> {
        let mut b = slot.to_le_bytes().to_vec();
        b.extend(u64::from(kind).to_le_bytes());
        b
    }

    #[test]
    fn sizes_are_answered_only_when_asked_for() {
        assert!(!parse_answers(None));
        assert!(parse_answers(Some("1")));
        assert!(parse_answers(Some(" 1 ")));
        assert!(!parse_answers(Some("0")));
        assert!(!parse_answers(Some("yes")));
    }

    #[test]
    fn only_the_two_methods_are_wrapped() {
        assert_eq!(wrapper_of(BATCHED_SYMBOL).map(|w| w.0), Some(BATCHED));
        assert_eq!(wrapper_of(PREBUILD_SYMBOL).map(|w| w.0), Some(PREBUILD));
        assert_eq!(wrapper_of("?SomethingElse@XboxBvhBuilder@@QEAAXXZ"), None);
        // The test process does not ask for it: nothing is bound.
        if !answers() {
            assert_eq!(hook(BATCHED_SYMBOL, 0x1234), None);
        }
    }

    #[test]
    fn a_batched_element_holds_its_postbuild_descs() {
        let desc = desc_bytes(0xd_6000_8700, 0xa, 1, 0xd_1000_6ed0);
        let e = element_bytes(&desc, 1, 0x5f_f000_5d50);
        let got = Element::parse(&e).unwrap();
        assert_eq!(
            (got.desc.dest, got.postbuilds, got.postbuild_descs),
            (0xd_6000_8700, 1, 0x5f_f000_5d50)
        );
        assert!(got.desc.plausible());
        assert_eq!(got.desc.inputs, Inputs::parse(&desc[8..]).unwrap());
        assert_eq!(Element::parse(&e[..72]), None);
    }

    #[test]
    fn sizes_follow_from_counts_not_from_addresses() {
        let inputs = |flags, descs| Inputs {
            top: false,
            flags,
            count: 1,
            pointers: false,
            descs,
        };
        let key = inputs(0xa, 0x1000).key(&[triangles(300, 120, 0x7000)]);
        assert_eq!(key, inputs(0xa, 0x2000).key(&[triangles(300, 120, 0x9000)]));
        assert_ne!(key, inputs(0xa, 0x1000).key(&[triangles(303, 120, 0x7000)]));
        assert_ne!(key, inputs(0xa, 0x1000).key(&[triangles(300, 121, 0x7000)]));
        assert_ne!(key, inputs(0xb, 0x1000).key(&[triangles(300, 120, 0x7000)]));
        assert_ne!(
            key,
            inputs(0xa, 0x1000).key(&[Geometry::Boxes {
                flags: 1,
                count: 100,
                boxes: 0x7000,
                stride: 24
            }])
        );
    }

    #[test]
    fn told_sizes_are_bounded_and_the_largest_is_kept() {
        let mut told = Told::default();
        for key in 0..TOLD as u64 + 10 {
            told.put(key, key + 1);
        }
        told.put(TOLD as u64 + 9, 7);
        told.put(TOLD as u64 + 8, 0x10_0000);
        assert_eq!((told.sizes.len(), told.order.len()), (TOLD, TOLD));
        assert_eq!(told.sizes.get(&9), None);
        assert_eq!(told.sizes.get(&10), Some(&11));
        assert_eq!(told.sizes.get(&(TOLD as u64 + 9)), Some(&(TOLD as u64 + 10)));
        assert_eq!(told.sizes.get(&(TOLD as u64 + 8)), Some(&0x10_0000));
    }

    #[test]
    fn a_late_store_stays_off_an_answered_slot() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_slots();
        let title = Box::new([0x11u8; 32]);
        let at = title.as_ptr() as usize;
        let mut merged = *title;
        merged[4..20].fill(0x22);
        assert_eq!(keep_answers(at, &*title, &merged), None);
        assert!(!answered(at, 32));
        let slot = at as u64 + 8;
        assert!(hold_slot(slot));
        assert!(answered(at, 32) && answered(at + 15, 1) && !answered(at + 16, 8) && !answered(at, 8));
        let kept = keep_answers(at, &*title, &merged).unwrap();
        assert_eq!(
            (&kept[4..8], &kept[8..16], &kept[16..20]),
            (&[0x22; 4][..], &[0x11; 8][..], &[0x22; 4][..])
        );
        let kept = keep_answers(at + 12, &title[12..], &merged[12..]).unwrap();
        assert_eq!((&kept[..4], &kept[4..8]), (&[0x11; 4][..], &[0x22; 4][..]));
        assert_eq!(keep_answers(at, &*title, &*title), None);
        assert_eq!(keep_answers(at + 16, &title[16..], &merged[16..]), None);
        free_slot(slot);
        assert_eq!(keep_answers(at, &*title, &merged), None);
        assert!(!answered(at, 32));
    }

    /// The builder's prebuild method in the test below: 0x1000 a geometry.
    extern "win64" fn told(_: *mut c_void, inputs: *const c_void, _: *const c_void, info: *mut u64) {
        // SAFETY: the test's inputs and its three qwords.
        unsafe {
            let n = inputs.cast::<u32>().add(2).read_unaligned();
            info.write(u64::from(n) * 0x1000);
            info.add(1).write(0x40);
            info.add(2).write(0x20);
        }
    }

    #[test]
    fn a_compacted_size_is_answered_with_what_the_builder_said() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_slots();
        REAL[PREBUILD].store(told as *const () as usize, Ordering::Relaxed);
        let slots = Box::new([0xAAAAu64; 4]);
        let slot = |k: usize| std::ptr::from_ref(&slots[k]) as u64;
        let posts = [
            post(slot(0), COMPACTED_SIZE),
            post(slot(1), COMPACTED_SIZE),
            [post(slot(2), COMPACTED_SIZE), post(slot(3), 3)].concat(),
        ];
        // The title asks the first structure's size before the build.
        let asked = geometry_bytes(2, 300, 120);
        let asked_desc = desc_bytes(0x100, 0xa, 2, asked.as_ptr() as u64);
        let mut info = [0u64; 3];
        prebuild(
            std::ptr::null_mut(),
            asked_desc[8..].as_ptr().cast(),
            std::ptr::null(),
            info.as_mut_ptr(),
        );
        assert_eq!(info[0], 0x2000);
        // Three builds: one was told, two are asked of the builder again.
        let (one, two, three) = (geometry_bytes(2, 300, 120), geometry_bytes(3, 30, 90), geometry_bytes(1, 30, 90));
        let descs = [
            element_bytes(&desc_bytes(0xd_6000_0100, 0xa, 2, one.as_ptr() as u64), 1, posts[0].as_ptr() as u64),
            element_bytes(&desc_bytes(0xd_6000_4100, 0xa, 3, two.as_ptr() as u64), 1, posts[1].as_ptr() as u64),
            element_bytes(&desc_bytes(0xd_6000_8100, 0xa, 1, three.as_ptr() as u64), 2, posts[2].as_ptr() as u64),
        ];
        let elements = [descs[0].as_slice(), descs[1].as_slice(), descs[2].as_slice()].concat();
        // A slot that held an older answer and is now asked for another
        // kind of information is the builder's again.
        assert!(hold_slot(slot(3)));
        let before = COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
        let answered = answer_sizes(std::ptr::null_mut(), 3, elements.as_ptr() as u64);
        assert_eq!(answered, [(slot(0), 0x2000), (slot(1), 0x3000), (slot(2), 0x1000)]);
        assert_eq!(*slots, [0x2000, 0x3000, 0x1000, 0xAAAA]);
        let after = COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
        assert!(after[BY_TOLD] > before[BY_TOLD] && after[BY_ASKING] >= before[BY_ASKING] + 2);
        // The builder's stores land late: off the answered slots only.
        let title: Vec<u8> = slots.iter().flat_map(|s| s.to_le_bytes()).collect();
        let kept = keep_answers(slot(0) as usize, &title, &[0x77; 32]).unwrap();
        assert_eq!((&kept[..24], &kept[24..]), (&title[..24], &[0x77; 8][..]));
        for s in [slot(0), slot(1), slot(2)] {
            free_slot(s);
        }
    }

    // The answer path end to end, without the title: a fake builder whose
    // prebuild method says a largest size, whose batched build stores the
    // real compacted size only later (as its compute program on the card
    // does), and a title that reads the slot before that store lands and
    // takes memory of what it read.

    /// What the fake builder's card program will store, by slot: the real
    /// compacted size of the structure built (a quarter of the largest, and
    /// never more than it, as D3D12 promises).
    static CARD: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

    fn fake_largest(triangles: u64) -> u64 {
        0x200 + 0x80 * triangles
    }

    fn fake_compacted(triangles: u64) -> u64 {
        (0x200 + 0x80 * triangles) / 4 + 0x40
    }

    /// The triangles of `inputs` (an array of triangle descs).
    fn fake_triangles(inputs: *const u8) -> u64 {
        // SAFETY: the test's inputs and geometry descs.
        unsafe {
            let count = inputs.add(8).cast::<u32>().read_unaligned() as usize;
            let descs = inputs.add(16).cast::<u64>().read_unaligned() as *const u8;
            (0..count)
                .map(|k| u64::from(descs.add(k * GEOMETRY_DESC_BYTES + 24).cast::<u32>().read_unaligned()) / 3)
                .sum()
        }
    }

    extern "win64" fn fake_prebuild(_: *mut c_void, inputs: *const c_void, _: *const c_void, info: *mut u64) {
        let largest = fake_largest(fake_triangles(inputs.cast()));
        // SAFETY: the caller's three qwords.
        unsafe {
            info.write(largest);
            info.add(1).write(0x800);
            info.add(2).write(0x100);
        }
    }

    /// Records, for each compacted-size query, the store its program makes
    /// later; writes nothing to title memory now.
    extern "win64" fn fake_batched(_: *mut c_void, _: *mut c_void, n: u32, descs: *const c_void) {
        let mut card = CARD.lock().unwrap();
        for k in 0..n as usize {
            // SAFETY: the test's elements and postbuild descs.
            unsafe {
                let e = descs.cast::<u8>().add(k * ELEMENT_BYTES);
                let real = fake_compacted(fake_triangles(e.add(8)));
                let posts = e.add(56).cast::<u64>().read_unaligned() as *const u8;
                for p in 0..e.add(48).cast::<u32>().read_unaligned() as usize {
                    let at = posts.add(p * POSTBUILD_DESC_BYTES);
                    if at.add(8).cast::<u32>().read_unaligned() == COMPACTED_SIZE {
                        card.push((at.cast::<u64>().read_unaligned(), real));
                    }
                }
            }
        }
    }

    /// The landing of the fake builder's stores, as `crate::shadow`'s
    /// `put_changed` does it: what title memory holds, what the card wrote,
    /// [`keep_answers`] between them.
    fn land_card_stores(slots: &mut [u64]) {
        let at = slots.as_ptr() as usize;
        let title: Vec<u8> = slots.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut merged = title.clone();
        for (slot, size) in CARD.lock().unwrap().drain(..) {
            let o = slot as usize - at;
            merged[o..o + 8].copy_from_slice(&size.to_le_bytes());
        }
        let merged = keep_answers(at, &title, &merged).unwrap_or(merged);
        for (k, s) in slots.iter_mut().enumerate() {
            *s = qword(&merged, 8 * k);
        }
    }

    #[test]
    fn the_title_reads_a_size_its_structure_fits_in_before_the_builder_stores_it() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_slots();
        CARD.lock().unwrap().clear();
        REAL[PREBUILD].store(fake_prebuild as *const () as usize, Ordering::Relaxed);
        REAL[BATCHED].store(fake_batched as *const () as usize, Ordering::Relaxed);
        // The title's ring of two compacted-size slots, a frame's worth.
        let mut ring = Box::new([0u64; 2]);
        let slot = |ring: &mut [u64; 2], k: usize| ring.as_mut_ptr() as u64 + 8 * k as u64;
        // (flags 0x6: shapes of this test alone)
        let build = |slot: u64, geometry: &[u8], count: u32, dest: u64| -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            let inputs = desc_bytes(dest, 0x6, count, geometry.as_ptr() as u64);
            let posts = post(slot, COMPACTED_SIZE);
            let element = element_bytes(&inputs, 1, posts.as_ptr() as u64);
            (inputs, posts, element)
        };
        let mut took = Vec::new();
        // Frames 1 and 2: two new structures, the title asking each one's
        // prebuild info, then building it with a compacted-size query.
        let shapes = [geometry_bytes(2, 900, 400), geometry_bytes(1, 90, 60)];
        let counts = [2u32, 1];
        let mut kept_alive = Vec::new();
        for (k, (geometry, count)) in shapes.iter().zip(counts).enumerate() {
            let (inputs, posts, element) = build(slot(&mut ring, k), geometry, count, 0xd_6000_0000 + 0x10_0000 * k as u64);
            let mut info = [0u64; 3];
            let call_prebuild: Prebuild = prebuild;
            call_prebuild(std::ptr::null_mut(), inputs[8..].as_ptr().cast(), std::ptr::null(), info.as_mut_ptr());
            let call_batched: Batched = batched;
            call_batched(std::ptr::null_mut(), std::ptr::null_mut(), 1, element.as_ptr().cast());
            // The title reads the slot now: the builder's store has not
            // landed (it lands two frames late).
            let read = ring[k];
            assert_eq!(read, info[0], "the answer is what the builder told the title");
            took.push((read, fake_compacted(fake_triangles(inputs[8..].as_ptr()))));
            kept_alive.push((inputs, posts, element));
        }
        // The stores land: they stay off the answered slots.
        land_card_stores(&mut ring[..]);
        assert_eq!(*ring, [took[0].0, took[1].0]);
        // Frame 3: the ring comes round. The second slot is the next new
        // structure's, a large one, while the store of the small structure
        // that had the slot before is still on its way and lands first.
        let large = geometry_bytes(2, 900, 400);
        let (inputs, posts, element) = build(slot(&mut ring, 1), &large, 2, 0xd_6020_0000);
        let mut info = [0u64; 3];
        let call_prebuild: Prebuild = prebuild;
        call_prebuild(std::ptr::null_mut(), inputs[8..].as_ptr().cast(), std::ptr::null(), info.as_mut_ptr());
        let call_batched: Batched = batched;
        call_batched(std::ptr::null_mut(), std::ptr::null_mut(), 1, element.as_ptr().cast());
        let pending: Vec<_> = CARD.lock().unwrap().drain(..).collect();
        CARD.lock().unwrap().push((slot(&mut ring, 1), took[1].1));
        land_card_stores(&mut ring[..]);
        let read = ring[1];
        took.push((read, fake_compacted(fake_triangles(inputs[8..].as_ptr()))));
        CARD.lock().unwrap().extend(pending);
        land_card_stores(&mut ring[..]);
        assert_eq!(ring[1], read);
        kept_alive.push((inputs, posts, element));
        // Every structure fits in the memory the title took for it.
        for (read, real) in &took {
            assert!(read >= real, "read {read:#x}, the compacted structure needs {real:#x}");
        }
        assert_eq!(took[2].0, fake_largest(600));
        // Off (the builder's own methods bound, nothing answered), the same
        // frame 3: the title reads what the slot held, the small structure's
        // size, and the copy of the large one runs over its neighbours.
        reset_slots();
        let mut ring = Box::new([took[0].1, 0]);
        let (_inputs, _posts, element) = build(slot(&mut ring, 1), &large, 2, 0xd_6030_0000);
        fake_batched(std::ptr::null_mut(), std::ptr::null_mut(), 1, element.as_ptr().cast());
        let pending: Vec<_> = CARD.lock().unwrap().drain(..).collect();
        CARD.lock().unwrap().push((slot(&mut ring, 1), took[1].1));
        land_card_stores(&mut ring[..]);
        assert!(ring[1] < took[2].1, "off: read {:#x}, needs {:#x}", ring[1], took[2].1);
        CARD.lock().unwrap().extend(pending);
        land_card_stores(&mut ring[..]);
        assert_eq!(ring[1], took[2].1, "off: the right size comes, late");
        REAL[BATCHED].store(0, Ordering::Relaxed);
        drop(kept_alive);
    }
}
