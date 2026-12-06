//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

use victory_shader::resource::RootIndexedView;
use victory_shader::{ResourceType, RootType, UsedResource};

use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// Shader interface metadata shared by every pipeline variant and draw.
pub(crate) struct TablePlan {
    groups: Vec<TableGroup>,
    // Direct entries can interleave slots. Preserve their declaration order
    // when recording resource reads, writes, and transitions.
    direct: Vec<(usize, usize)>,
}

struct TableGroup {
    slot: u8,
    has_cbv: bool,
    has_uav: bool,
    max_dword: u32,
    entries: Vec<UsedResource>,
    indexed: Vec<RootIndexedView>,
    // Descriptor number -> first declaration, matching the bind-time search.
    by_descriptor: Vec<(u32, usize)>,
}

impl TablePlan {
    pub(crate) fn new(used: &[UsedResource], indexed: &[RootIndexedView]) -> Self {
        let mut slots: Vec<_> = used
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| u.slot)
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let mut groups: Vec<_> = slots
            .iter()
            .map(|&slot| TableGroup {
                slot,
                has_cbv: false,
                has_uav: false,
                max_dword: 0,
                entries: Vec::new(),
                by_descriptor: Vec::new(),
                indexed: indexed.iter().filter(|v| v.table_slot == slot).copied().collect(),
            })
            .collect();
        let mut direct = Vec::new();
        for &u in used.iter().filter(|u| u.root == RootType::Table) {
            let i = slots
                .binary_search(&u.slot)
                .expect("table slot collected from these declarations");
            let group = &mut groups[i];
            group.has_cbv |= u.kind == ResourceType::Cbv;
            group.has_uav |= u.kind == ResourceType::Uav;
            group.max_dword = group.max_dword.max(u.table_offset_dwords);
            direct.push((i, group.entries.len()));
            group
                .by_descriptor
                .push((u.table_offset_dwords / 8, group.entries.len()));
            group.entries.push(u);
        }
        for group in &mut groups {
            group.by_descriptor.sort_unstable();
            group.by_descriptor.dedup_by_key(|item| item.0);
        }
        Self { groups, direct }
    }
}

impl TableGroup {
    fn entry(&self, descriptor: u32) -> Option<&UsedResource> {
        let i = self
            .by_descriptor
            .binary_search_by_key(&descriptor, |item| item.0)
            .ok()?;
        Some(&self.entries[self.by_descriptor[i].1])
    }

    /// Whether a read of this table, `n` entries long as the draw makes it
    /// (`wide`: its longest reading by any stage of the pipeline), cannot
    /// also be a shader's pick by index of the slots it lies over: at most
    /// [`EXACT_TABLE_MOST`] entries, every one of them named by the shader,
    /// none indexed by a constant, and no other stage reading further. Slot
    /// eviction lets go of a texture only slots read through such tables
    /// show (`crate::descriptor::host::Hold::Table`); a read through any
    /// other leaves the slot held as one shaders may pick by index
    /// (`Hold::Wide`), for nothing would make it again for them. Nothing
    /// here proves that no shader picks such a slot by index; a table the
    /// title builds per draw, all of it named, is the case the rule is for.
    fn exact(&self, n: u32, wide: u32) -> bool {
        n == wide && n <= EXACT_TABLE_MOST && self.indexed.is_empty() && (0..n).all(|k| self.entry(k).is_some())
    }

    fn needs_snapshot(&self, heap: &crate::descriptor::Heap, host_count: u32, table: u64) -> bool {
        let index_at = |dword: u32| {
            table
                .checked_add(u64::from(dword) * 4)
                .and_then(|end| heap.index(end))
        };
        match index_at(self.max_dword) {
            Some(i) => i >= host_count,
            None => self
                .entries
                .iter()
                .any(|u| index_at(u.table_offset_dwords).is_some_and(|i| i >= host_count)),
        }
    }
}

/// The longest table whose reads can count as exact ([`TableGroup::exact`]):
/// the length past which a table counts as a big one that may lie over
/// slots shaders pick by index, as for the slots a draw notes as a table's
/// (`State::tables`).
const EXACT_TABLE_MOST: u32 = 64;

/// A root argument as the title set it.
#[derive(Debug, Clone, Default, PartialEq)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address.
    View(u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// Host states of a depth target, and of a texture shaders read.
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;
const SHADER_RESOURCE: u32 = 0x40 | 0x80;

thread_local! {
    /// While a draw is prepared (`State::bind`, then its targets' states):
    /// the depth target the draw only tests (0: none, or one it writes),
    /// and whether a view its shaders read is of that same texture.
    static TESTED_DEPTH: std::cell::Cell<(usize, bool)> =
        const { std::cell::Cell::new((0, false)) };
    /// While a stage's tables are walked (`State::tables`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// While `State::early_textures` runs the texture pass: the
    /// milliseconds and the bytes that run may take, in place of the
    /// pass's own per frame.
    static PASS_BUDGET: std::cell::Cell<Option<(u64, u64, bool)>> = const { std::cell::Cell::new(None) };
    /// Entries of tables not made afresh that a list brought up to date,
    /// by a hash of the entry: the list's epoch ([`HostList::epoch`]) then,
    /// the entry, and whether that read the tested depth target
    /// ([`table_same`]).
    static SAME_ENTRIES: std::cell::RefCell<Vec<(u64, SameEntry, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A table entry as [`SAME_ENTRIES`] knows it: its handle, the heap, read
/// as what (the kind, whether the stage stores, whether its table is read
/// exactly), the record, the depth target the draw only tests.
type SameEntry = (u64, usize, (ResourceType, bool, bool), [u64; 4], usize);

/// Places in [`SAME_ENTRIES`] (one entry each: a later one with the same
/// hash takes the place).
const SAME_MOST: usize = 512;

/// The place of `key` in [`SAME_ENTRIES`].
fn same_at(key: &SameEntry) -> usize {
    // (The handle tells entries apart; the record, what one held before.)
    let h = (key.0 ^ key.3[0].rotate_left(29) ^ key.3[1].rotate_left(47)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> 40) as usize % SAME_MOST
}

/// Whether the list at `epoch` brought `key` up to date already
/// ([`table_same`]): then whether that read the tested depth target.
fn same_known(key: &SameEntry, epoch: u64) -> Option<bool> {
    SAME_ENTRIES.with_borrow(|seen| {
        let (at, k, depth) = seen.get(same_at(key))?;
        (*at == epoch && k == key).then_some(*depth)
    })
}

/// The list at `epoch` brought `key` up to date (`depth`: reading the
/// tested depth target).
fn same_note(key: SameEntry, epoch: u64, depth: bool) {
    SAME_ENTRIES.with_borrow_mut(|seen| {
        if seen.is_empty() {
            seen.resize(SAME_MOST, (0, (0, 0, (ResourceType::Srv, false, false), [0; 4], 0), false));
        }
        let at = same_at(&key);
        seen[at] = (epoch, key, depth);
    });
}

/// The milliseconds of every frame the pass that uploads textures picked
/// by index takes before a shader that picks by index has asked for it
/// (`VICTORY_EARLY_TEXTURES_MS`, 12; 0: never, as before), and the
/// milliseconds it may take just before a draw of the title's decoration
/// bake (`VICTORY_BAKE_TEXTURES_MS`, 1500; 0: nothing special).
///
/// The pass ran only from the first world frame on, where it met some
/// 24,000 slots at once and needed 60-80 frames for them. The title bakes
/// its characters' skin and decorations into textures of its own while it
/// loads, 159-1,165 frames before that (runs 156-174), with a pixel shader
/// that picks its sources by index: whatever was not on the card then was
/// baked as nothing, once, for the run. On the console a texture is there
/// when its bytes are.
fn early_budgets() -> (u64, u64) {
    static MS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        let ms = |name: &str, default: u64| {
            std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
        };
        (ms("VICTORY_EARLY_TEXTURES_MS", 12), ms("VICTORY_BAKE_TEXTURES_MS", 1500))
    })
}

/// Whether a draw of the title's bake finds the textures it picks by index
/// as title memory has them at that moment (`VICTORY_BAKE_EXACT=0`: as the
/// pass leaves them, as before). The pass looks at a slot whose memory was
/// written or mapped a frame or two later, by when the rest of it has
/// landed, and at one uploaded whole a few frames later again, for a title
/// that fills memory unnoticed: a bake in between took the bytes from before
/// (another texture's), and what it bakes stays: coloured specks all over
/// the waitress's face for the whole diner scene (run n01), none in other
/// runs. So the pass ahead of a bake takes those slots too, and its uploads
/// wait for title memory that is being remapped (`crate::texture` `BAKING`).
fn bake_exact() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_EXACT").is_none_or(|v| v != "0"))
}

/// Whether a texture found changed with nothing to tell of it is looked at
/// again in the next frame (`VICTORY_RECHECK_SOON=0`: after four, as
/// before).
fn recheck_soon() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RECHECK_SOON").is_none_or(|v| v != "0"))
}

/// Whether a texture picked by index that keeps changing with nothing to tell
/// of it is looked at every frame (an upstream fork's PR #303; on, `VICTORY_HOT_RECHECK=0`:
/// off, as upstream has it). Upstream's figures (RTX 5080, Proton, Series S,
/// standing still in the opening area, two runs of about 3 minutes): all 200
/// logged changes had blocks shown elsewhere, 32 slots, three of them 117 of
/// the 200; found mostly 13, 41, 45 frames after upload without the switch,
/// mostly 1-3 with it; 30 slots looked at every frame; no visible difference
/// found.
///
/// On here since run 37 (2026-11-29): three 128x72 R32F textures of 55,552
/// bytes (slots 110, 116 and 124) are a ring the title's CPU fills, one a
/// frame in turn, through other addresses of their pages; the looks of
/// [`RECHECK_FRAMES`] found 160 of the run's first 200 changes in them, 13 to
/// 1,376 frames after the upload the card still showed, and the user saw tree
/// shadows flash in the distance. In a diagnostics build `VICTORY_AB` can flip
/// it.
fn hot_recheck() -> bool {
    #[cfg(all(host_d3d12, feature = "diagnostics"))]
    if let Some(on) = crate::ab::pick("VICTORY_HOT_RECHECK") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HOT_RECHECK").is_none_or(|v| v != "0"))
}

/// Changes found per slot and texture address, and the frame of the last
/// ([`hot_recheck`]); a slot is hot from its second change on. At most
/// [`HOT_MOST`] are kept.
static HOT: std::sync::Mutex<Option<std::collections::HashMap<(u32, u64), (u32, u64)>>> = std::sync::Mutex::new(None);
const HOT_MOST: usize = 1024;
/// Frames without a change found after which a hot slot is looked at every
/// [`HOT_WARM`] frames instead of every frame, and after which a slot with
/// one change makes room for another when [`HOT_MOST`] are kept. (A hot slot
/// stays one: the title standing still writes the same bytes, and the first
/// change after that would wait for a look of [`recheck_long`].)
const HOT_COOL: u64 = 240;
/// Frames between the looks at a hot slot nothing changed in for [`HOT_COOL`]
/// frames: [`HOT_MOST`] of them are 128 looks a frame.
const HOT_WARM: u64 = 8;
/// Looks at hot slots, and of them the ones that found a change, since the start.
pub(crate) static HOT_LOOKS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Counts a change found in `frame` at `index` showing the texture at `at`
/// (once a frame: two heaps may show it); whether the slot is hot now.
fn hot_changed(index: u32, at: u64, frame: u64) -> bool {
    let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
    let hot = hot.get_or_insert_with(Default::default);
    if hot.len() >= HOT_MOST && !hot.contains_key(&(index, at)) {
        hot.retain(|_, &mut (n, last)| n >= 2 || frame.saturating_sub(last) <= HOT_COOL);
        if hot.len() >= HOT_MOST {
            return false;
        }
    }
    let kept = hot.len();
    let (n, last) = hot.entry((index, at)).or_insert((0, u64::MAX));
    if *last != frame {
        *n += 1;
        *last = frame;
        if *n == 2 && kept <= 64 {
            tracing::info!(
                slot = index,
                address = format_args!("{at:#x}"),
                "a texture picked by index is looked at every frame from now on (VICTORY_HOT_RECHECK=0: not)"
            );
        }
    }
    *n >= 2
}

/// In how many frames slot `index` showing the texture at `at`, looked at in
/// `frame` and found as uploaded, is looked at again if it is hot
/// ([`hot_changed`]): the next one, or [`HOT_WARM`] frames on once nothing
/// changed for [`HOT_COOL`]. `None`: not hot, the looks of [`next_look`].
fn hot_wait(index: u32, at: u64, frame: u64) -> Option<u64> {
    let hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
    let &(n, last) = hot.as_ref()?.get(&(index, at))?;
    (n >= 2).then(|| if frame.saturating_sub(last) <= HOT_COOL { 1 } else { HOT_WARM })
}

/// Frames ahead the pass before a bake takes slots from that are due only
/// then ([`bake_exact`]): those of notices (1 and 2), and the first looks
/// again ([`RECHECK_FRAMES`]), these at the frame's first bake alone (a
/// look reads 48 KiB, and a frame bakes up to sixteen times).
const BAKE_AHEAD: [u64; 2] = [12, 2];

/// What [`crate::descriptor::host::HostHeap::texture_news`] said when the
/// pass before a bake last served all there was, plus one (0: it did not):
/// until something is new, the next bakes of the frame need no pass.
static BAKE_SERVED: AtomicU64 = AtomicU64::new(0);

/// Whether the flights in the air are settled before a bake reads title
/// memory on the CPU (`VICTORY_BAKE_SETTLE=1`; off here, on upstream: it is
/// a wait at every draw of a bake, on the thread that prepares it).
/// VIctory-NVIDIA PR #1912 (open upstream).
fn bake_settle() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_SETTLE").is_some_and(|v| v == "1"))
}

/// The counts [`State::bring_bake_sources`] keeps, since the start: bake
/// draws; sources found; of them, already what title memory holds; slots
/// that showed another view; textures without a host copy yet; host
/// written textures published; sources whose memory is not mapped; host
/// copies that held other bytes; uploads that could not be made.
const BAKE_SOURCE_COUNTS: usize = 9;
static BAKE_SOURCES: [AtomicU64; BAKE_SOURCE_COUNTS] = [const { AtomicU64::new(0) }; BAKE_SOURCE_COUNTS];

/// The records of its decorations a bake reads ([`State::bake_sources`]),
/// from the words of a constant buffer of its: the first and the end record
/// at byte 0x78, if they make a range of at most 256 records.
fn bake_record_range(constants: &[u32]) -> Option<(u32, u32)> {
    const RANGE_AT: usize = 0x78 / 4;
    const MOST_RECORDS: u32 = 256;
    match constants.get(RANGE_AT..RANGE_AT + 2) {
        Some(&[first, end]) if end > first && end - first <= MOST_RECORDS => Some((first, end)),
        _ => None,
    }
}

/// The slot numbers among `words` (each once, in the order they come: the
/// constants' first, at most 1,024): those not 0 that `names_texture` says
/// hold a texture view.
fn bake_candidates(words: Vec<u32>, names_texture: impl Fn(u32) -> bool) -> Vec<u32> {
    const MOST_SOURCES: usize = 1024;
    let mut seen = std::collections::HashSet::new();
    words
        .into_iter()
        .filter(|&w| w != 0 && seen.insert(w) && names_texture(w))
        .take(MOST_SOURCES)
        .collect()
}

/// Says why a bake's source could not be brought up to date (the first
/// 64 times): the bake reads it as it stands.
fn bake_source_failed(index: u32, view: &View, why: &str) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 64 {
        let text: String = format!("{view:?}").chars().take(200).collect();
        tracing::warn!(slot = index, frame = crate::frame::current(), "a decoration bake's source was not brought up to date: {why}; {text}");
    }
}

/// Adds one bake's counts to [`BAKE_SOURCES`] and says them: every bake
/// that found a source not up to date (the first 256), and the totals at
/// bakes 1, 2, 4, 8 ...
fn note_bake_sources(frame: u64, n: [u64; BAKE_SOURCE_COUNTS]) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let all: Vec<u64> = BAKE_SOURCES
        .iter()
        .zip(n)
        .map(|(total, one)| total.fetch_add(one, Ordering::Relaxed) + one)
        .collect();
    let stale = n[3] + n[4] + n[7] + n[5];
    if stale > 0 && SAID.fetch_add(1, Ordering::Relaxed) < 256 {
        tracing::info!(
            frame,
            sources = n[1],
            current = n[2],
            showed_another_view = n[3],
            no_host_copy = n[4],
            other_bytes = n[7],
            host_written_published = n[5],
            not_mapped = n[6],
            failed = n[8],
            "a decoration bake's sources were not what title memory holds: brought up to date before the bake (VICTORY_BAKE_SOURCES=0: not)"
        );
    }
    if all[0].is_power_of_two() {
        tracing::info!(
            bakes = all[0],
            sources = all[1],
            current = all[2],
            showed_another_view = all[3],
            no_host_copy = all[4],
            other_bytes = all[7],
            host_written_published = all[5],
            not_mapped = all[6],
            failed = all[8],
            "decoration bakes' sources, since the start"
        );
    }
}

/// Whether every draw of the title's bake gets a line that says, for each
/// texture it can pick, what the card held of it at that moment
/// (`VICTORY_BAKE_LOG=0`: not; diagnostics builds). The counts of
/// [`note_bake_sources`] were alike in runs with skin and runs with a
/// mannequin's face (runs 43 to 45): they say a source was brought up to
/// date, not which texture it is, from which level its view starts, which
/// levels its host copy holds, or whether the slot shows it once the bake's
/// uploads have run.
#[cfg(feature = "diagnostics")]
fn bake_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_LOG").is_none_or(|v| v != "0"))
}

/// A title slot's texture as the card has it, for the lines of
/// [`bake_log`] and of the slots left on the neutral texture
/// ([`neutral_line`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Debug, Default, PartialEq)]
struct SlotTexture {
    slot: u32,
    /// What [`State::bring_bake_sources`] found of it (a bake's source).
    class: &'static str,
    /// A view placed in title memory ('p'), of a texture object ('o'), or
    /// no texture view ('-').
    kind: char,
    /// The title's texture: where it lies, its size, format and levels.
    address: u64,
    width: u64,
    height: u32,
    format: u32,
    levels: u32,
    /// The title's view: first level, levels (`u32::MAX`: all), min-LOD.
    view_first: u32,
    view_levels: u32,
    view_min_lod: f32,
    /// The host copy: the title's level its level 0 is, and the first
    /// level its last noted upload filled. `None` there: no upload noted
    /// what it was filled from, which is not "empty": the uploads of a
    /// texture draws read through a table are checked at each submission
    /// and note nothing (run 48: the title's 1x1 default at slot 30 said
    /// so at all 176 bakes, uploaded each time). `None`: no host copy.
    copy: Option<(u32, Option<u32>)>,
    /// The bytes of the levels from the view's first on, and those of them
    /// mapped (a placed view; 0 and 0 for a texture object).
    bytes: u64,
    mapped: u64,
    /// The host wrote it by a copy, or the title asked for one
    /// (`crate::texture::host_wrote`).
    host_wrote: bool,
    /// Its host copy is filled from title memory
    /// (`crate::resource::title_fills`): not a texture the host renders to.
    title_fills: bool,
    /// What the host slot shows of the record ([`HostHeap::texture_slot_shows`]).
    shows: &'static str,
    /// Where the record is and which it was (not said).
    handle: u64,
    key: u64,
}

#[cfg(feature = "diagnostics")]
impl SlotTexture {
    /// Of `view`, the record `key` at `handle` of slot `index`.
    fn of(index: u32, handle: u64, key: u64, view: &View, class: &'static str) -> Self {
        let mut t = SlotTexture { slot: index, class, kind: '-', view_levels: u32::MAX, handle, key, ..Default::default() };
        let resource = match view {
            View::Placed(false, r, d) if r[0] != 1 => {
                t.kind = 'p';
                t.address = u64::from(d[10]) | u64::from(d[11]) << 32;
                t.width = u64::from(r[4]) | u64::from(r[5]) << 32;
                t.height = r[6];
                t.levels = r[7] >> 16;
                t.format = r[8];
                t.view_first = crate::resource::first_mip(d);
                if d[1] == 4 {
                    t.view_levels = d[5];
                    t.view_min_lod = f32::from_bits(d[7]);
                }
                t.bytes = crate::resource::placed_bytes_from(r, t.view_first).unwrap_or(0);
                t.mapped = crate::texture::mapped_bytes(t.address as *const u8, t.bytes as usize);
                // (Looked up, never made here: a line must not count as
                // a use of the texture or ask for a level of it.)
                crate::resource::texture_at_made(t.address, r).map_or(0, |resource| resource as usize)
            }
            &View::Shader(resource, d) if resource != 0 => {
                t.kind = 'o';
                if let Some(said) = crate::resource::texture_said(resource as This) {
                    (t.address, t.width, t.height, t.levels, t.format) = said;
                }
                if let Some(d) = d.filter(|d| d[1] == 4) {
                    t.view_first = d[4];
                    t.view_levels = d[5];
                    t.view_min_lod = f32::from_bits(d[7]);
                }
                resource
            }
            _ => 0,
        };
        if resource != 0 {
            t.host_wrote = crate::texture::host_wrote(resource);
            t.title_fills = crate::resource::title_fills(resource as This);
            t.copy = crate::resource::made_copy(resource as This).map(|copy| {
                let filled = (*copy.holds.lock().unwrap_or_else(|e| e.into_inner())).map(|(from, _)| from);
                (copy.base, filled)
            });
        }
        t
    }

    /// In a few words, for a line that holds a dozen of them:
    /// `slot:class kind WxH fF LN @address view first+levels lod N copy
    /// base/filled mapped N/N [host-wrote] shows what`.
    fn text(&self) -> String {
        use std::fmt::Write;
        let mut text = format!("{}:{}", self.slot, self.class);
        if self.kind == '-' {
            text.push_str(" no texture view");
            return text;
        }
        let _ = write!(
            text,
            " {} {}x{} f{} L{} @{:#x} view {}+",
            self.kind, self.width, self.height, self.format, self.levels, self.address, self.view_first
        );
        match self.view_levels {
            u32::MAX => text.push_str("all"),
            n => {
                let _ = write!(text, "{n}");
            }
        }
        let _ = write!(text, " lod {}", self.view_min_lod);
        match self.copy {
            None => text.push_str(" copy none"),
            Some((base, None)) => {
                let _ = write!(text, " copy {base}/not-noted");
            }
            Some((base, Some(filled))) => {
                let _ = write!(text, " copy {base}/{filled}");
            }
        }
        if self.kind == 'p' {
            let _ = write!(text, " mapped {}/{}", self.mapped, self.bytes);
        }
        if self.host_wrote {
            text.push_str(" host-wrote");
        }
        if !self.title_fills {
            text.push_str(" host-own");
        }
        if !self.shows.is_empty() {
            let _ = write!(text, " shows {}", self.shows);
        }
        text
    }

    /// Whether the bake cannot have read the texture's own top level from
    /// this slot: the slot does not show the record, the title's view of a
    /// texture it fills starts below the top, the host copy lacks levels
    /// the view shows or was filled from a lower one, or a min-LOD clamp.
    /// (For the count in the line: a run's lines are searched for `low=`
    /// above 0.) Not counted: a copy with no upload noted, and a view of one
    /// level of a texture the host renders to (a bake names the levels of
    /// its own targets: run 48 counted 5 to 7 of them at every draw).
    fn low(&self) -> bool {
        if self.kind == '-' {
            return false;
        }
        // (A texture the host renders to or copied into is never filled
        // from title memory.)
        let uploaded = self.title_fills && !self.host_wrote;
        let copy_low = match self.copy {
            None => true,
            Some((base, filled)) => {
                base > self.view_first || (uploaded && filled.is_some_and(|from| from > self.view_first.max(base)))
            }
        };
        (!self.shows.is_empty() && self.shows != "it")
            || (self.title_fills && self.view_first > 0)
            || self.view_min_lod > 0.0
            || copy_low
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// The sources of the bake draw this thread prepares, while
    /// [`bake_log`] wants its line ([`State::bring_bake_sources`] fills
    /// it, [`bake_line`] says it).
    static BAKE_NOTES: std::cell::RefCell<Option<Vec<SlotTexture>>> = const { std::cell::RefCell::new(None) };
}

/// Notes a source of the bake draw in preparation ([`BAKE_NOTES`]).
#[cfg(feature = "diagnostics")]
fn bake_note(index: u32, handle: u64, key: u64, view: Option<&View>, class: &'static str) {
    BAKE_NOTES.with_borrow_mut(|notes| {
        if let Some(notes) = notes.as_mut() {
            notes.push(match view {
                Some(view) => SlotTexture::of(index, handle, key, view, class),
                None => SlotTexture { slot: index, class, kind: '-', ..Default::default() },
            });
        }
    });
}

/// The line of [`bake_log`] for one draw of the title's bake, after its
/// uploads have run and its slots were published: the draw (its pixel
/// program, its first target and how many, its viewport), and each source
/// ([`SlotTexture::text`]), now with what its slot shows. The first 600
/// draws, then 20 a second.
#[cfg(feature = "diagnostics")]
fn bake_line(
    frame: u64,
    shader: &str,
    targets: usize,
    target: Option<(u64, u32, u32)>,
    viewport: Option<[f32; 4]>,
    (uploads, published): (bool, usize),
    host: &crate::descriptor::host::HostHeap,
) {
    let Some(mut notes) = BAKE_NOTES.with_borrow_mut(Option::take) else {
        return;
    };
    static DRAWS: AtomicU64 = AtomicU64::new(0);
    let n = DRAWS.fetch_add(1, Ordering::Relaxed) + 1;
    for t in &mut notes {
        if t.kind != '-' {
            t.shows = host.texture_slot_shows(t.slot, t.key);
            // (The host copy as it is after the bake's uploads.)
            let fresh = heap_record_view(t.handle, t.key).map(|view| SlotTexture::of(t.slot, t.handle, t.key, &view, t.class));
            if let Some(fresh) = fresh {
                t.copy = fresh.copy;
            }
        }
    }
    let low = notes.iter().filter(|t| t.low()).count();
    let sources: Vec<String> = notes.iter().map(SlotTexture::text).collect();
    let target = target.map_or_else(|| "none".to_owned(), |(w, h, f)| format!("{w}x{h} f{f}"));
    let viewport = viewport.map_or_else(|| "none".to_owned(), |[x, y, w, h]| format!("{x} {y} {w} {h}"));
    tracing::info!(
        frame,
        draw = n,
        shader,
        targets,
        target = %target,
        viewport = %viewport,
        uploads_ran = uploads,
        published,
        low,
        sources = %sources.join(" | "),
        "a draw of the title's decoration bake, each texture it can pick as the card has it now: slot:found kind WxH format levels address, the view's first level+levels and min-LOD, the host copy's base level/first level filled, bytes mapped of the view's, what the slot shows (VICTORY_BAKE_LOG=0: off)"
    );
}

/// The view of record `key` if the record at `handle` is still that one.
#[cfg(feature = "diagnostics")]
fn heap_record_view(handle: u64, key: u64) -> Option<View> {
    crate::descriptor::host::keyed_view(handle).filter(|&(_, now)| now == key).map(|(view, _)| view)
}

/// Every 5 s while there are some, and every 30 s (diagnostics builds;
/// `VICTORY_NEUTRAL_LOG=0`: never): the slots of the view heap that were
/// given the neutral texture (1x1 gray, in the place of a texture shown
/// once its upload has run) and have shown no record for 60 frames or more
/// since, and what 16 of them are (of the 256 first whose record still
/// stands, those whose texture is there, the largest first: a slot whose
/// texture's memory went away, or that the title wrote again, stays so
/// rightly), with why flips that came due made no slot. A slot is meant to
/// stay so for a fraction of a frame. A material whose slots stay so reads gray in every
/// map: one flat colour, smooth, glossy, which is what the mannequin faces
/// of runs 39 to 45 look like for whole cutscenes.
#[cfg(feature = "diagnostics")]
fn neutral_line(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !crate::descriptor::host::neutral_log() {
        return;
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    static SAID: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Relaxed);
    if now.saturating_sub(last) < 5_000 || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    const OLDER: u64 = 60;
    // (Of the 256 first whose record stands: a slot whose texture's memory
    // went away stays so rightly.)
    const LOOKED_AT: usize = 256;
    const NAMED: usize = 16;
    let record = |index: u32| heap.handle(index).and_then(crate::descriptor::host::keyed_view).map_or(0, |(_, key)| key);
    let (left, flips) = host.neutral_left(frame, OLDER, LOOKED_AT, record);
    let said = SAID.load(Relaxed);
    if left.old == 0 && now.saturating_sub(said) < 30_000 {
        return;
    }
    SAID.store(now, Relaxed);
    // What each is now, and whether its texture is there to be shown: a
    // texture object, or a placed one with mapped memory, whose record is
    // still the one that was to be shown.
    let mut slots: Vec<_> = left
        .oldest
        .into_iter()
        .zip(flips)
        .map(|((index, slot, same), flip)| {
            let texture = heap
                .handle(index)
                .and_then(crate::descriptor::host::keyed_view)
                .map(|(view, key)| SlotTexture::of(index, slot.handle, key, &view, "now"));
            let there = same && texture.as_ref().is_some_and(|t| t.kind == 'o' || (t.kind == 'p' && t.mapped > 0));
            (index, slot, same, flip, texture, there)
        })
        .collect();
    let there = slots.iter().filter(|s| s.5).count();
    let there_no_flip = slots.iter().filter(|s| s.5 && s.3 == "none").count();
    // What those with their texture there are, by size and format: the
    // six kinds with the most slots.
    let mut kinds: std::collections::BTreeMap<(u64, u32, u32), usize> = std::collections::BTreeMap::new();
    for t in slots.iter().filter(|s| s.5).filter_map(|s| s.4.as_ref()) {
        *kinds.entry((t.width, t.height, t.format)).or_default() += 1;
    }
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    let kinds: Vec<String> = kinds.iter().take(6).map(|((w, h, f), n)| format!("{n} of {w}x{h} f{f}")).collect();
    let lost = crate::descriptor::host::FLIPS_LOST.each_ref().map(|n| n.load(Relaxed));
    tracing::info!(
        frame,
        given_the_neutral_texture_and_showing_no_record = left.tracked,
        of_them_for_60_frames_or_more = left.old,
        of_those_written_again_by_the_title = left.old_rewritten,
        of_the_256_first_whose_record_stands_with_their_texture_there = there,
        of_those_with_no_flip_waiting = there_no_flip,
        their_kinds = %kinds.join(", "),
        flips_due_that_made_no_slot = format_args!(
            "{} written again, {} showed nothing, {} view gone, {} not mapped, {} not made by the host",
            lost[0], lost[1], lost[2], lost[3], lost[4]
        ),
        bake_uploads_not_published = format_args!("{} written again, {} view gone, {} not made by the host", lost[5], lost[6], lost[7]),
        "slots left on the neutral texture: given it until their texture's upload had run, and made from no record since (every 5 s while there are some, VICTORY_NEUTRAL_LOG=0: none); up to 16 follow, those whose record stands and whose texture is there first, the largest of them first, one line each"
    );
    // Those with their texture there first, the largest of them first (a
    // face's maps are 1024 and 2048 wide; run 48 named 32x32 ones).
    slots.sort_by_key(|s| (!s.5, std::cmp::Reverse(s.4.as_ref().map_or(0, |t| t.width * u64::from(t.height)))));
    for (index, slot, same, flip, texture, there) in slots.into_iter().take(NAMED) {
        let texture = texture.map_or_else(|| format!("{index}:no record now"), |t| t.text());
        tracing::info!(
            slot = index,
            frames = frame.saturating_sub(slot.since),
            given_again = slot.again,
            record_still_the_one_to_show = same,
            texture_there = there,
            flip,
            queue = %host.texture_slot_state(index, frame),
            texture = %texture,
            "slots left on the neutral texture: a slot"
        );
    }
}

/// Title slots found made from another record than the one the title has
/// there, by slot: the title's record then and the frame it was first found
/// so ([`other_record_line`]). Apart from the heap so that it can be tested.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct OtherBook {
    seen: std::collections::HashMap<u32, (u64, u64)>,
}

#[cfg(feature = "diagnostics")]
impl OtherBook {
    /// A look at `frame`: `slots` are (slot, the record it is made from,
    /// the record the title has there). Those made from a record (not 0)
    /// other than the title's (not 0) are kept, the rest forgotten; a slot
    /// the title wrote again since the last look starts anew. Returns how
    /// many are kept, and those found so at a look `older` frames ago or
    /// more, the oldest first: slot, made from, the title's record, the
    /// frame first found.
    fn look(
        &mut self,
        frame: u64,
        older: u64,
        slots: impl IntoIterator<Item = (u32, u64, u64)>,
    ) -> (usize, Vec<(u32, u64, u64, u64)>) {
        let mut now = std::collections::HashMap::new();
        let mut old = Vec::new();
        for (index, made, record) in slots {
            if made == 0 || record == 0 || made == record {
                continue;
            }
            let since = match self.seen.get(&index) {
                Some(&(was, since)) if was == record => since,
                _ => frame,
            };
            now.insert(index, (record, since));
            if frame.saturating_sub(since) >= older {
                old.push((index, made, record, since));
            }
        }
        self.seen = now;
        old.sort_by_key(|&(index, _, _, since)| (since, index));
        (self.seen.len(), old)
    }
}

/// Every 5 s while there are some, and every 30 s (diagnostics builds;
/// `VICTORY_NEUTRAL_LOG=0`: never): the slots of the queue of textures
/// picked by index that are made from another record than the one the
/// title has there now, and were so at a look 60 frames ago or more with
/// that same record; what 8 of them show and what they should. A slot
/// written with another view or texture goes on showing the old one until
/// the new one's upload has run (`VICTORY_KEEP_VIEWS`, `VICTORY_KEEP_SHOWN`),
/// a frame or two: one that stays so shows a texture the title replaced,
/// as the result of a first bake where the title has baked again since.
#[cfg(feature = "diagnostics")]
fn other_record_line(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !crate::descriptor::host::neutral_log() {
        return;
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    static SAID: AtomicU64 = AtomicU64::new(0);
    static BOOK: std::sync::Mutex<Option<OtherBook>> = std::sync::Mutex::new(None);
    let now = crate::host::now_ms();
    let last = LAST.load(Relaxed);
    if now.saturating_sub(last) < 5_000 || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    const OLDER: u64 = 60;
    const NAMED: usize = 8;
    let slots = host.queued_slots_made().into_iter().map(|(index, made)| {
        (index, made, heap.handle(index).map_or(0, crate::descriptor::host::record_key_at))
    });
    let (other, old) = BOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .look(frame, OLDER, slots);
    let said = SAID.load(Relaxed);
    if old.is_empty() && now.saturating_sub(said) < 30_000 {
        return;
    }
    SAID.store(now, Relaxed);
    tracing::info!(
        frame,
        made_from_another_record_than_the_title_has = other,
        of_them_for_60_frames_or_more = old.len(),
        "slots that go on showing another record than the one the title wrote there (every 5 s while there are some, VICTORY_NEUTRAL_LOG=0: none); up to 8 follow, the oldest first, one line each"
    );
    for (index, _, record, since) in old.into_iter().take(NAMED) {
        let wanted = heap
            .handle(index)
            .and_then(crate::descriptor::host::keyed_view)
            .filter(|&(_, key)| key == record)
            .map_or_else(|| format!("{index}:written again"), |(view, key)| SlotTexture::of(index, 0, key, &view, "wanted").text());
        let shown = host
            .made_view(index)
            .map_or_else(|| format!("{index}:nothing now"), |(view, key)| SlotTexture::of(index, 0, key, &view, "shown").text());
        tracing::info!(
            slot = index,
            frames = frame.saturating_sub(since),
            flip = host.flip_waiting(index),
            queue = %host.texture_slot_state(index, frame),
            wanted = %wanted,
            shown = %shown,
            "slots that go on showing another record: a slot"
        );
    }
}

/// Free-threaded wrapper around a reusable upload-only [`HostList`] protected
/// by [`BAKE_UPLOAD`]. D3D12 command allocators, lists, and retained COM
/// resources are free-threaded when externally synchronized.
struct BakeList(HostList);
// SAFETY: accessed exclusively under `BAKE_UPLOAD`'s mutex.
unsafe impl Send for BakeList {}

/// Serializes synchronous one-shot ped/decoration bake uploads across
/// concurrent `VICTORY_THIN=1` recording threads and owns the reusable
/// upload-only host command list.
static BAKE_UPLOAD: std::sync::Mutex<Option<BakeList>> = std::sync::Mutex::new(None);

/// Pending descriptor publications for a synchronous bake upload pass: slots
/// stay on `neutral()` (or their previous compatible view) until the dedicated
/// upload list has finished executing on the host GPU.
struct BakeSync {
    publish: Vec<(u32, u64, u64)>,
    keep: Vec<std::sync::Arc<crate::resource::HostTexture>>,
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: [&str; 7] = [
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    "fa455c8a3c32577b",
    "d126bcae5d5d8d26",
    "fcee612943c008e0",
];

/// Geometry stages shared by every ped texture compositor / decoration bake
/// permutation (`vertex 089d6271be6650ef` fullscreen-triangle ped baker and
/// `mesh d4111a6e6ea49d91` decoration projection mesh), catching pixel-shader
/// permutations beyond `BAKE_PIXEL_SHADERS`.
const BAKE_GEOMETRY_SHADERS: [&str; 2] = ["089d6271be6650ef", "d4111a6e6ea49d91"];

/// Whether `shader` is a program of the title's decoration bake, by its hash.
pub(crate) fn bake_shader(shader: &crate::pipeline::Shader) -> bool {
    let h = shader.hash.as_str();
    BAKE_PIXEL_SHADERS.contains(&h) || BAKE_GEOMETRY_SHADERS.contains(&h)
}

/// Whether a draw with the title pipeline `pipeline` bound gets the pass of
/// its own ahead of a bake ([`State::early_textures`]) by its programs:
/// written-down lists (`crate::list::thin`, `VICTORY_THIN_BAKE`) translate
/// such draws at the title's call. Known at the bind, before any host
/// pipeline is made. The bakes [`State::is_bake_draw`] finds by their
/// targets alone are not known there. From VIctory-NVIDIA PR #620
/// (commit 1586707f) by kp; the same code is in foxhound 7c53527.
pub(crate) fn bake_pipeline(pipeline: This) -> bool {
    early_budgets().1 > 0 && crate::pipeline::bakes(pipeline)
}

/// Since the start: early runs of the texture pass, and those of them
/// made for a bake draw.
pub(crate) static EARLY_TEXTURE_PASSES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Whether a buffer range a shader names through an unordered access view
/// is given to shaders as written (snapshot before the submission, compare
/// and write back after) only if that shader's code can store to buffers.
/// The title binds buffers its shaders only read through such views, and
/// every range declared costs a snapshot and a compare of its bytes: 3.97
/// GB a frame in 31 submissions, 0.49 s of snapshots and 0.28 s of
/// comparing (run 28). On by default; `VICTORY_WRITE_SKIP=0` declares
/// every such range, as before.
fn write_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WRITE_SKIP").is_none_or(|v| v != "0"))
}

/// A run of indirect records clamped in one pass ([`windows`]): the host
/// copy they came from (its number), their kind and stride, the offset of
/// the first in that copy, how many, and the list's scratch buffer that
/// holds them clamped, record `i` at `i * step`.
#[derive(Clone)]
struct Window {
    copy: u64,
    kind: u32,
    stride: u32,
    /// How far apart the records are in the copy, and in the scratch
    /// buffer: what the title walks them by ([`windows`]).
    step: u32,
    base: u64,
    records: u32,
    scratch: ID3D12Resource,
}

/// The most records clamped in one pass ([`windows`]).
const WINDOW_MOST: u64 = 64;

/// Whether indirect draws that read record after record of one argument
/// buffer are clamped a window at a time (`VICTORY_INDIRECT_WINDOW=1`; off
/// by default).
///
/// The title issues its mesh draws one record per call, each from the next
/// slot of the same argument buffer: 3,460 a frame in gameplay, and before
/// each our clamp ran as a compute dispatch of its own between two waits,
/// so the card went from drawing to compute and back for every record. In
/// the timing run of the lit scene (run 79) a shadow draw of next to
/// nothing cost 14-16 microseconds, 4,126 records a frame.
///
/// With the switch, when a draw asks for a record a short step after the
/// one drawn before, the clamp takes that record and the ones that step
/// apart after it (16, then twice as many each time, [`WINDOW_MOST`] at
/// most, never past the buffer) into
/// the list's scratch buffer in one pass, and the draws that follow read
/// their record there with no pass of ours and no barrier (the scratch
/// buffer stays readable as arguments until the next clamp), until one of
/// these: a compute
/// dispatch, a direct draw, an indirect call with a count buffer or more
/// than one record, a draw whose shaders can store to buffers, a record
/// outside the window, another host list.
///
/// The step is the one the title is seen to take, not the stride its
/// command signature names: it draws one record a call, for which the
/// stride means nothing, and the title names 12 bytes (the three
/// words of a mesh dispatch) for records it keeps 32 bytes apart (2,173 of
/// a frame's 3,349 mesh records in run 87's listed frame; 283 are 16
/// apart, which ends a window). Walked by the named stride the window
/// never opened: run 87, with the switch, still clamped 5,068 records a
/// frame one at a time.
///
/// What it costs the guard against garbage records: nothing against a
/// hang (every record is bounded as before and charged to the list's
/// budget as before), but the budget is charged when a window is clamped,
/// so also for records of the window's tail that are never drawn. Those
/// hold garbage in this title (slots of all ones: run 93 spent lists'
/// budgets on them and emptied the draws after), so in a window a record
/// that asks for more than can run is left empty and charges nothing
/// (`crate::indirect::bound_ahead`); a tail record that looks real is
/// charged what it asks, a few thousand of 2^27. And arguments the title's CPU side changes are seen as
/// before, at the next submission.
fn windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_WINDOW").is_some_and(|v| v == "1"))
}

/// Whether indirect executions of one record are clamped in batches
/// (`crate::indirect::batch`; `VICTORY_INDIRECT_BATCH=0`: each on its own,
/// or in windows ([`windows`])).
///
/// A frame of gameplay has 4,809 indirect executions (a capture: 3,523 mesh
/// draws, 948 dispatches, 338 draws), and with the windows still 2,355
/// clamps: each a dispatch between two full waits, with the scratch buffer
/// moved twice. The replayed frame's 84.6 ms are 75.3 ms with the clamps in
/// 133 passes, and 77.7 ms in the 980 of this.
///
/// A batch is opened by the first execution after a point where arguments
/// may have changed, and all executions up to the next such point read
/// theirs from it, each exactly the record it asks for (windows guess which
/// are next, and clamp what they do not know). Arguments in buffers change
/// by dispatches and by draws whose shaders store to buffers; those end the
/// batch, so the record an execution reads is clamped after all that was
/// recorded before it, and the pass waits for all of it, exactly as the
/// clamp of its own did. Between two executions of a batch is no wait of
/// ours: there is nothing between them to wait for but draws that store to
/// no buffer.
///
/// `VICTORY_INDIRECT_BATCH=2`: a dispatch does not end the batch before the
/// title waits for it (a barrier, or a pipeline sync) or draws: what a
/// dispatch writes is not there for a later command without a wait, and
/// dispatches the title runs side by side (its tile classes, up to 92 at a
/// time) are not held up by waits of ours. Off: whether the title has ways
/// to wait that do not pass through its lists' methods is not known.
fn batches() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_INDIRECT_BATCH").as_deref() {
        Ok("0") => 0,
        Ok("2") => 2,
        _ => 1,
    })
}

/// Whether a full wait (a title barrier on buffers, a pipeline sync or
/// barrier group, the wait before a clamp or a batch of clamps) is left out
/// when nothing that writes was recorded in the list since the last one
/// (`VICTORY_QUIET_WAITS=1`; off by default).
///
/// Every barrier group and clamp pass is a wait for every earlier shader
/// write, and each is a call into the host on the thread that translates
/// the list. The title waits after each of its compute passes, often two or
/// three times in a row with nothing between, and a batch opened after a
/// title wait waits again. What writes: dispatches, draws whose shaders
/// store to buffers or textures, copies, clears, resolves and work of ours
/// at a place in the list (`crate::list::external`). Draws that only write
/// render targets and depth are not waited for by these (their textures
/// move state at use). The clamps write only their scratch buffers, which
/// move state before the draws read them, and the budget, by atomics; the
/// ambient light brings its own waits. The first wait in each host list is
/// always kept.
///
/// Off: a wait the title asks for before a pass that writes what earlier
/// draws only read is left out too, and whether the host orders that by
/// itself is not known. The log's line of waits says how many a frame
/// would go (diagnostics builds, whatever the switch says).
pub(crate) fn quiet_waits() -> bool {
    crate::asked_for!("VICTORY_QUIET_WAITS")
}

/// The records clamped by the pass opened last ([`batches`]).
struct Batch {
    table: crate::indirect::batch::Table,
    scratch: ID3D12Resource,
    /// Dispatches since, which may have written arguments
    /// (`VICTORY_INDIRECT_BATCH=2`).
    wrote: bool,
}

/// The host copies arguments were read from last: what a batch opens with,
/// as the executions after the first may read theirs from another one.
static ARGUMENT_COPIES: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

/// [`ARGUMENT_COPIES`] that live, and `first` put in front of them.
fn argument_copies(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = ARGUMENT_COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> = copies.iter().filter_map(std::sync::Weak::upgrade).filter(|s| s.id() != first.id()).collect();
    *copies = std::iter::once(first)
        .chain(&live)
        .take(crate::indirect::batch::SOURCES)
        .map(std::sync::Arc::downgrade)
        .collect();
    live.iter().map(|s| (s.id(), s.buffer.clone())).collect()
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    pipeline: usize,
    /// `OMSetSampleMaskX`'s mask when it leaves samples out (`None`: all,
    /// and always while `VICTORY_SAMPLE_MASK` is off).
    sample_mask: Option<u64>,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The host state the bound depth view needs ([`depth_state`]).
    depth_state: u32,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The render target views and the depth view the host list has, once
    /// it has any ([`State::set_targets`]): per view the host texture (0:
    /// a null view) and what its descriptor says.
    host_targets: Option<(Vec<TargetKey>, Option<TargetKey>)>,
    /// With `VICTORY_DEPTH_PLANES_EARLY=1` or `VICTORY_MIRROR_AMBIENT`: the
    /// textures and descriptions those views were made from, to set them
    /// again after a pass of ours in the middle of the list
    /// ([`State::after_pass`]).
    kept_targets: Option<KeptTargets>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The indirect records clamped last, if later draws may still read
    /// them ([`windows`]).
    window: Option<Window>,
    /// The records clamped in a batch, if later executions may still read
    /// them ([`batches`]).
    batch: Option<Batch>,
    /// Nothing that writes through shaders, copies or clears was recorded
    /// in this host list since its last full wait ([`quiet_waits`]).
    quiet: bool,
    /// The user data bound last, of the last stage that has some (for the
    /// report of a removed device, `crate::host::indirects`).
    #[cfg(feature = "diagnostics")]
    user: Vec<u32>,
    /// With the stall's inputs kept (`crate::stalldump`): the user data the
    /// last bind gave each stage (empty: none), and the constant buffers of
    /// tables made afresh in this list, by host slot: where their bytes go
    /// at submission (CPU address), from which title address, how many.
    #[cfg(feature = "diagnostics")]
    stage_user: Vec<Vec<u32>>,
    #[cfg(feature = "diagnostics")]
    constant_fills: std::collections::HashMap<u32, (usize, u64, u32)>,
    /// The tables the last bind made afresh for a program the stand-in for
    /// the indirect light follows (`crate::ambient`): root parameter, bytes
    /// into the view heap.
    ambient_tables: Vec<(u8, u32)>,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    host_heaps: [usize; 2],
    host_heaps_set: bool,
    /// Tables made afresh in this list: (table, slot count, contents) → first
    /// dynamic slot.
    fresh_tables: std::collections::HashMap<(u64, u32, u64), FreshTable, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The dynamic slots the list holds: title heap, host heap id, first,
    /// count; given back when the list has run, is reset or released.
    dynamic: Vec<(usize, u64, u32, u32)>,
    /// Root SRVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_srv_slots: std::collections::HashMap<(usize, u64), RootSlot, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// Root UAVs bound as one-view tables in this list, likewise.
    root_uav_slots: std::collections::HashMap<(usize, u64), RootSlot, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// Root views the list bound by the address of their buffer's host copy
    /// (root SRVs, and CBVs not copied to scratch): (address, SRV) → list
    /// epoch, count of buffer changes, GPU address, bytes. The same view
    /// again before either moves finds the same copy and asks the refresh
    /// the list already holds, so it is bound without looking
    /// (`VICTORY_ROOT_SAME`).
    root_views: std::collections::HashMap<(u64, u64), (u64, u64, u64, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The tails of host copies the list's root SRV tables asked to be
    /// brought up to date: host copy → list epoch, lowest address asked.
    /// A tail runs to the copy's end, so a later ask from at or above that
    /// address is already covered and one below it needs only the bytes up
    /// to it. Forgotten when the epoch moves (it moves at every title
    /// write the list records, and at more). The copies are held by
    /// `root_srv_slots`, so a key is not another copy's
    /// (`VICTORY_ROOT_TAILS`).
    root_tails: std::collections::HashMap<usize, (u64, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// This recording, for [`crate::descriptor::host::HostHeap::make_listed`]
    /// (0: it has none yet).
    recording: u64,
    /// See [`State::rebinds`].
    rebinds: [u64; 2],
    /// The longest copy this list made of each table: its address in the
    /// title's heap -> slots, first dynamic slot, the hash of its records.
    fresh_longest: std::collections::HashMap<u64, (u32, u32, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// For `crate::host::slot_stats`: the dynamic slots held, where the list
    /// is (0: not submitted yet, 1: submitted, 2: sent to the card), and
    /// when it took its first.
    slots_held: u32,
    slots_stage: u8,
    slots_since: Option<std::time::Instant>,
}

impl Drop for State {
    fn drop(&mut self) {
        crate::descriptor::release_dynamic_batch(&self.dynamic);
        self.slots_back();
    }
}

impl State {
    /// The title pipeline set now (for the log of dropped indirect calls).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn pipeline_now(&self) -> usize {
        self.pipeline
    }

    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its tables were made in are given back, not kept
    /// until the title resets the list. A frame of the opening cutscene
    /// asks for 12,500 tables; held until the resets they ran the 131,072
    /// slots out, and up to 4,900 draws a frame went without their tables.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a list ran again after its descriptor tables were given back"));
        }
        crate::descriptor::release_dynamic_batch(&self.dynamic);
        self.dynamic.clear();
        self.slots_back();
        self.fresh_tables.clear();
        self.fresh_longest.clear();
        #[cfg(feature = "diagnostics")]
        self.constant_fills.clear();
        self.recording = 0;
        self.root_srv_slots.clear();
        self.root_uav_slots.clear();
        self.root_views.clear();
        self.root_tails.clear();
        self.tables_gone = true;
    }

    /// For `crate::host::slot_stats`: a list at `stage` took `n` dynamic
    /// slots (`since`, `held`: its `slots_since` and `slots_held`; by field,
    /// for callers that hold other fields of the list).
    fn slots_taken(since: &mut Option<std::time::Instant>, held: &mut u32, stage: u8, n: u32) {
        since.get_or_insert_with(std::time::Instant::now);
        *held += n;
        crate::host::slot_stats::held(stage, i64::from(n));
    }

    /// The list is at `stage` now (1: submitted, 2: sent to the card).
    pub(crate) fn slots_at(&mut self, stage: u8) {
        if self.slots_held > 0 {
            crate::host::slot_stats::held(self.slots_stage, -i64::from(self.slots_held));
            crate::host::slot_stats::held(stage, i64::from(self.slots_held));
        }
        self.slots_stage = stage;
    }

    /// The list gave its dynamic slots back.
    fn slots_back(&mut self) {
        let held = std::mem::take(&mut self.slots_held);
        let since = self.slots_since.take();
        if held > 0 {
            crate::host::slot_stats::held(self.slots_stage, -i64::from(held));
            crate::host::slot_stats::back(held, since.map_or(0, |s| s.elapsed().as_millis() as u64));
        }
    }
}

/// An experiment on the title's scissor rectangles (`VICTORY_SCISSOR_TEST=full`):
/// they are all widened to the whole target. The title's room at
/// the start of the prologue lost its walls in five runs of seven, and in
/// those runs the player's body and the world outside were cut by one
/// rectangle around the window (run 85, frame 2046): one run with this on
/// says whether the walls are drawn and cut away by such a rectangle, or
/// not drawn at all. Off by default: a rectangle the title sets is part of
/// its picture.
fn scissor_test() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SCISSOR_TEST").as_deref() == Ok("full"))
}

/// An experiment on mesh draws (`VICTORY_MESH_TEST`): 1 for `skip` (none
/// is issued), 2 for `scissor` (each runs its shaders but rasterises one
/// pixel), 0 otherwise. It tells a card hung by a mesh shader from one hung
/// by what the shader's triangles cover.
fn mesh_test() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_MESH_TEST").as_deref() {
        Ok("skip") => 1,
        Ok("scissor") => 2,
        _ => 0,
    })
}

/// `VICTORY_MESH_TEST=keep:<hex digits>[:<hex digits>]`: only the mesh
/// draws whose mesh shader's hash ends in one of the first digits (and
/// whose digit before it is one of the second, if given) are issued: a
/// search for the shaders that stop the card.
fn mesh_kept(pipeline: usize) -> bool {
    static KEEP: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();
    let Some((last, before)) = KEEP.get_or_init(|| {
        let value = std::env::var("VICTORY_MESH_TEST").ok()?;
        let mut parts = value.strip_prefix("keep:")?.split(':');
        Some((parts.next()?.to_owned(), parts.next().unwrap_or("").to_owned()))
    }) else {
        return true;
    };
    let Some(p) = crate::pipeline::host_pipeline(pipeline as This) else {
        return true;
    };
    let Some(at) = p.name.find("mesh ") else {
        return true;
    };
    let hash = p.name[at + 5..].as_bytes();
    if hash.len() < 16 {
        return true;
    }
    last.as_bytes().contains(&hash[15]) && (before.is_empty() || before.as_bytes().contains(&hash[14]))
}

/// Draws recorded on the host GPU since the last frame line.
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The draws dropped since [`take_dropped`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree; with `VICTORY_VIEW_EXTENT=0` it counts the views that were
/// read stale.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Of the passes, nanoseconds since the last frame line: looking at slots,
/// the spans and refreshes of their copies, the texture side.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SPLIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Passes after which every buffer slot of the heap was looked at again.
const HEAP_ROUND: u64 = 16;

/// Whether the slots looked at again for no write are a part of them at
/// every pass, each slot at every sixteenth (`VICTORY_HEAP_SPREAD=0`: all of
/// them at every sixteenth pass, as before).
///
/// All at once was some 115 ms on a thread that records the frame, every
/// sixteenth frame (72,000 slots; run record-1: 11 ms a pass in the lines
/// without such a pass, 22 in those of ten frames with one). A slot is
/// looked at as often as before.
fn heap_spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SPREAD").is_none_or(|v| v != "0"))
}

/// The host copy and range the buffer view of each of a heap's slots reads
/// ([`State::heap_buffers`]), by slot.
///
/// The ranges are packed together, each with its slot, and each slot has
/// its range's place: a pass went through every slot of the heap, most of
/// them empty, to find a few thousand.
struct HeapRanges<T> {
    /// The place in `dense` of each slot's range (`u32::MAX`: none).
    index: Vec<u32>,
    dense: Vec<(u32, (T, u64, u64))>,
}

impl<T> Default for HeapRanges<T> {
    fn default() -> Self {
        Self { index: Vec::new(), dense: Vec::new() }
    }
}

/// Descriptor-derived references belong to the heap that produced them.
#[derive(Default)]
pub(crate) struct BufferSweep {
    passes: u64,
    ranges: HeapRanges<std::sync::Arc<crate::shadow::Shadow>>,
    // Last refresh frame and covered interval for throttled, unwatched copies.
    unwatched: std::collections::HashMap<u64, (u64, u64, u64)>,
    /// How many host copies the last pass found (the next one's table is
    /// made that large at once).
    last_spans: usize,
}

impl<T> HeapRanges<T> {
    fn clear(&mut self) {
        self.index.fill(u32::MAX);
        self.dense.clear();
    }

    fn remove(&mut self, slot: usize) {
        let Some(&at) = self.index.get(slot) else {
            return;
        };
        if at == u32::MAX {
            return;
        }
        self.index[slot] = u32::MAX;
        self.dense.swap_remove(at as usize);
        if let Some(&(moved, _)) = self.dense.get(at as usize) {
            self.index[moved as usize] = at;
        }
    }

    fn set(&mut self, slot: u32, range: Option<(T, u64, u64)>) {
        let Some(range) = range else {
            self.remove(slot as usize);
            return;
        };
        let at = slot as usize;
        if at >= self.index.len() {
            self.index.resize(at + 1, u32::MAX);
        }
        match self.index[at] {
            u32::MAX => {
                self.index[at] = self.dense.len() as u32;
                self.dense.push((slot, range));
            }
            i => self.dense[i as usize].1 = range,
        }
    }

    /// Forgets the slots of one of `parts` parts
    /// (`HostHeap::buffer_slots_of`).
    fn forget_part(&mut self, part: u32, parts: u32) {
        let mut slot = part as usize;
        while slot < self.index.len() {
            self.remove(slot);
            slot += parts as usize;
        }
    }

    fn ranges(&self) -> impl Iterator<Item = &(T, u64, u64)> {
        self.dense.iter().map(|(_, r)| r)
    }

    #[cfg(test)]
    fn is_none(&self, slot: u32) -> bool {
        self.index.get(slot as usize).is_none_or(|&at| at == u32::MAX)
    }
}

#[cfg(test)]
mod recheck_tests {
    use super::{RECHECK_FRAMES, next_look};

    /// A texture picked by index uploaded whole at frame 0, whose memory the
    /// title rewrites at frame `changed` with nothing to tell of it (no slot
    /// written, nothing mapped or noted: the title's CPU writing it): the
    /// frame of the look again that finds it, if one comes before `until`.
    /// The looks as the pass makes them (`State::heap_textures`): the first
    /// [`RECHECK_FRAMES`]`[0]` frames after the upload, each next one as
    /// [`next_look`] says after a look that found the memory unchanged.
    fn found(changed: u64, until: u64) -> Option<u64> {
        let (mut due, mut looks) = (RECHECK_FRAMES[0], 0u8);
        while due < until {
            if due >= changed {
                return Some(due);
            }
            let (wait, next) = next_look(looks)?;
            (due, looks) = (due + wait, next);
        }
        None
    }

    /// A write within the first looks is found at the next; one after the
    /// last of them was never found (the slot had left the queue at frame
    /// 576), and the host copy kept the bytes of its upload for the rest of
    /// the run.
    #[test]
    fn a_texture_picked_by_index_written_after_its_last_look_again_is_found() {
        assert_eq!(found(10, 100_000), Some(16));
        assert_eq!(found(500, 100_000), Some(576));
        for changed in [577, 600, 5_000, 50_000] {
            let at = found(changed, 100_000)
                .unwrap_or_else(|| panic!("a write {changed} frames after the upload is never looked at"));
            assert!(at < changed + super::RECHECK_LONG, "found {} frames after the write at {changed}", at - changed);
        }
    }
}

#[cfg(test)]
mod away_slot_tests {
    use super::{HEAP_TEXTURES_AWAY_SLOTS, away_slot};
    use std::sync::atomic::Ordering::Relaxed;

    /// A slot found away is counted once however many looks find it so,
    /// and once as brought up to date; one never found away is not.
    #[test]
    fn slots_found_away_are_counted_once_until_brought_up_to_date() {
        let count = || HEAP_TEXTURES_AWAY_SLOTS.each_ref().map(|n| n.load(Relaxed));
        let heap = 0x7fd2_0000_0000usize;
        let [found, brought] = count();
        away_slot(heap, 7, true);
        away_slot(heap, 7, true);
        away_slot(heap, 8, false);
        assert_eq!(count(), [found + 1, brought]);
        away_slot(heap, 7, false);
        away_slot(heap, 7, false);
        assert_eq!(count(), [found + 1, brought + 1]);
        away_slot(heap, 7, true);
        assert_eq!(count(), [found + 2, brought + 1], "away again");
    }
}

#[cfg(test)]
mod hot_recheck_tests {
    use super::{HOT_COOL, HOT_MOST, HOT_WARM, hot_changed, hot_wait};

    /// `VICTORY_HOT_RECHECK` (an upstream fork's PR #303): a slot is hot from its
    /// second change found at the same texture address on, the changes two
    /// heaps find in one frame counted once; another address in the same
    /// slot starts over. A hot slot is looked at in the next frame while it
    /// changes, every [`HOT_WARM`] frames once it has not for [`HOT_COOL`],
    /// and every frame again from the next change. Once [`HOT_MOST`] are
    /// kept, a new one is hot only if slots that changed once, long ago,
    /// make room. (The only test that counts changes.)
    #[test]
    fn a_slot_is_hot_from_its_second_unnoticed_change() {
        let at = 0x7fe1_0000_0000u64;
        assert_eq!(hot_wait(5, at, 10), None);
        assert!(!hot_changed(5, at, 10), "one change: not hot yet");
        assert!(!hot_changed(5, at, 10), "the same change found by another heap");
        assert_eq!(hot_wait(5, at, 11), None);
        assert!(hot_changed(5, at, 13), "the second: hot");
        assert_eq!(hot_wait(5, at, 14), Some(1));
        assert_eq!(hot_wait(5, at, 13 + HOT_COOL), Some(1));
        assert_eq!(hot_wait(5, at, 14 + HOT_COOL), Some(HOT_WARM), "nothing changed for long: fewer looks");
        assert!(hot_changed(5, at, 5000));
        assert_eq!(hot_wait(5, at, 5001), Some(1), "it changes again: every frame");
        assert!(!hot_changed(5, at + 0x10000, 5000), "another texture in the slot");
        assert_eq!(hot_wait(5, at + 0x10000, 5001), None);
        assert_eq!(hot_wait(6, at, 5001), None);
        for slot in 0..HOT_MOST as u32 {
            hot_changed(1000 + slot, at, 5000);
        }
        let late = 1000 + HOT_MOST as u32 + 1;
        assert!(!hot_changed(late, at, 5001) && !hot_changed(late, at, 5002), "past the cap");
        assert_eq!(hot_wait(late, at, 5003), None);
        assert!(hot_changed(5, at, 5003), "a kept one still counts");
        let later = 5003 + HOT_COOL + 1;
        assert!(!hot_changed(late, at, later), "the ones that changed once make room");
        assert!(hot_changed(late, at, later + 3));
        assert_eq!(hot_wait(5, at, later + 4), Some(HOT_WARM), "a hot one was kept");
    }
}

#[cfg(test)]
mod heap_range_tests {
    use super::{HEAP_ROUND, HeapRanges};

    /// Round by round every slot is looked at again once, whatever was
    /// written between, and what a slot holds is what was found last.
    #[test]
    fn every_slot_is_looked_at_again_in_a_round() {
        const SLOTS: u32 = 1000;
        let mut ranges = HeapRanges::default();
        ranges.set(7, None);
        assert_eq!(ranges.ranges().count(), 0);
        for slot in (0..SLOTS).step_by(3) {
            ranges.set(slot, Some(((), 0, 1)));
        }
        let parts = HEAP_ROUND as u32;
        for pass in 1..=HEAP_ROUND {
            let part = (pass % HEAP_ROUND) as u32;
            ranges.forget_part(part, parts);
            for slot in (0..SLOTS).step_by(3).filter(|slot| slot % parts == part) {
                assert!(ranges.is_none(slot), "slot {slot} not forgotten");
                ranges.set(slot, Some(((), pass, pass)));
            }
            assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize);
        }
        assert!(ranges.ranges().all(|r| r.1 != 0), "a slot not looked at in a round");
        ranges.set(3, None);
        assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize - 1);
    }

    /// The spans of 4,400 copies from the ranges of 72,000 slots, as a pass
    /// makes them, by slot and from the table they were in. Run with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn spans_of_a_pass() {
        use std::collections::HashMap;
        use std::sync::Arc;
        let copies: Vec<Arc<u64>> = (0..4400).map(Arc::new).collect();
        let (mut table, mut slots) = (HashMap::new(), HeapRanges::default());
        for slot in 0..72_000u32 {
            let copy = &copies[slot as usize * 7919 % 4400];
            table.insert(slot, (copy.clone(), u64::from(slot), u64::from(slot) + 64));
            slots.set(slot, Some((copy.clone(), u64::from(slot), u64::from(slot) + 64)));
        }
        fn join<S: std::hash::BuildHasher + Default>(ranges: &mut dyn Iterator<Item = &(Arc<u64>, u64, u64)>) -> usize {
            let mut spans: HashMap<usize, (Arc<u64>, u64, u64), S> = HashMap::default();
            for (copy, from, to) in ranges {
                let span = spans.entry(Arc::as_ptr(copy) as usize).or_insert_with(|| (copy.clone(), *from, *to));
                span.1 = span.1.min(*from);
                span.2 = span.2.max(*to);
            }
            spans.len()
        }
        let best = |f: &mut dyn FnMut() -> usize| {
            (0..30)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert_eq!(f(), 4400);
                    t.elapsed().as_secs_f64() * 1e3
                })
                .fold(f64::MAX, f64::min)
        };
        println!(
            "{:.2} ms from the table, {:.2} ms by slot",
            best(&mut || join::<std::hash::RandomState>(&mut table.values())),
            best(&mut || join::<std::hash::BuildHasherDefault<crate::host::AddressHash>>(&mut slots.ranges())),
        );
    }
}

/// Textures brought up to date for shaders that pick them by index
/// ([`State::heap_textures`]), the bytes of their memory, and the slots
/// still waiting.
pub(crate) static HEAP_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_WAITING: AtomicU64 = AtomicU64::new(0);
/// Passes that made no texture because the card had no room
/// (`crate::resource::room`), for the memory line.
pub(crate) static HEAP_TEXTURES_FULL: AtomicU64 = AtomicU64::new(0);
/// Looks of the pass over textures picked by index at a slot whose host
/// copy found no place in a block while the card had no room for a new one
/// (`crate::pool::gate`): the slot stayed due. Since the start, and since
/// the last line of the log.
pub(crate) static HEAP_TEXTURES_NO_PLACE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Frames after a whole upload of a texture picked by index at which its
/// memory is looked at again, each counted from the look before.
const RECHECK_FRAMES: [u64; 5] = [4, 12, 40, 120, 400];

/// The look again that follows one which found a texture's memory as it was
/// uploaded, the `looks`-th look since the upload (0 the first): in how many
/// frames, and the number the next one has. `None`: no more looks, the slot
/// leaves the queue until it is written or its memory noted.
///
/// Past [`RECHECK_FRAMES`] the looks go on every [`recheck_long`] frames for
/// as long as the slot shows the texture. They stopped at the fifth, 576
/// frames after the upload: what the title's CPU wrote into such a texture
/// after that reached no slot write, no remap and no note of the runtime
/// (nothing tells the pass of the title's own stores), and the host copy
/// kept the bytes of its upload for the rest of the run. (Run 23: 28,283
/// looks of the texture audit found an index-picked texture different more
/// than 300 frames after its upload; the pass's looks again found 61
/// changes in all.)
fn next_look(looks: u8) -> Option<(u64, u8)> {
    match RECHECK_FRAMES.get(usize::from(looks) + 1) {
        Some(&wait) => Some((wait, looks + 1)),
        None => {
            let long = recheck_long();
            (long > 0).then(|| (long, looks.saturating_add(1)))
        }
    }
}

/// Frames between the looks again at a texture picked by index once those
/// of [`RECHECK_FRAMES`] are spent ([`next_look`]):
/// `VICTORY_HEAP_RECHECK_LONG` (default 400, the table's last step; 0: no
/// more looks, the slot leaves the queue after the fifth, as before). Each
/// look reads 48 KiB of the texture's memory (`crate::texture::fingerprint`).
pub(crate) fn recheck_long() -> u64 {
    static LONG: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LONG.get_or_init(|| {
        std::env::var("VICTORY_HEAP_RECHECK_LONG").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(RECHECK_LONG)
    })
}

/// [`recheck_long`]'s default.
const RECHECK_LONG: u64 = 400;

/// Looks again past [`RECHECK_FRAMES`] ([`recheck_long`]) since the start:
/// those that found the memory as uploaded, and those that found it changed
/// (uploaded again: a write the slot would have kept missing before).
pub(crate) static HEAP_TEXTURES_LONG_LOOKS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Looks at uploaded textures picked by index that found the memory as it
/// was, and that found it changed (uploaded again), since the start.
pub(crate) static HEAP_TEXTURES_RECHECKED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Uploads of textures already on the card made while it had no room for
/// new ones, since the start.
pub(crate) static HEAP_TEXTURES_REUPLOADED_FULL: AtomicU64 = AtomicU64::new(0);

/// Whether a pass over the textures picked by index on a full card holds
/// back the slots that need a new host copy (`VICTORY_FULL_CARD_PASS=0`:
/// no, as before: they stay due, each pass looks at the same ones again
/// and stops at the 257th). Held back, such a slot is looked at again
/// after about four seconds or as soon as the card has room, and the pass
/// goes on to the slots behind it: the ones whose host copy exists and
/// only wants bringing up to date, and the ones whose memory went (letting
/// their host copies go is what makes room). What is uploaded while the
/// card has room is the same either way.
fn full_card_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FULL_CARD_PASS").is_none_or(|v| v != "0"))
}

/// Whether a texture that has its host copy is still brought up to date
/// while the card has no room for new ones (`VICTORY_REUPLOAD_WHEN_FULL=0`:
/// no).
fn reupload_when_full() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REUPLOAD_WHEN_FULL").is_none_or(|v| v != "0"))
}

/// Whether textures picked by index are looked at again after their upload
/// (`VICTORY_HEAP_RECHECK=0`: no).
fn heap_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_RECHECK").is_none_or(|v| v != "0"))
}
/// Times a placed texture's slot was passed over because its memory is not
/// mapped.
pub(crate) static HEAP_TEXTURES_SAME: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_AWAY: AtomicU64 = AtomicU64::new(0);

/// [`HEAP_TEXTURES_AWAY`] counts looks (a slot whose memory is away is
/// looked at after 1, 2, 4, ... frames). Since the start: slots found so,
/// each once until it is brought up to date (uploaded, found the same, or
/// left to the draws that read it through a table); and of them those
/// brought up to date since. The difference is the slots found away that
/// never were since: memory never mapped again, or the slot written with
/// another view first.
pub(crate) static HEAP_TEXTURES_AWAY_SLOTS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The slots of [`HEAP_TEXTURES_AWAY_SLOTS`] not brought up to date yet,
/// by heap and slot.
static AWAY_SLOTS: std::sync::Mutex<Option<std::collections::HashSet<(usize, u32)>>> = std::sync::Mutex::new(None);

/// The pass found slot `index` of heap `heap` with its memory away
/// (`away`), or brought it up to date.
fn away_slot(heap: usize, index: u32, away: bool) {
    let [found, brought] = HEAP_TEXTURES_AWAY_SLOTS.each_ref().map(|n| n.load(Ordering::Relaxed));
    if !away && found == brought {
        return;
    }
    let mut slots = AWAY_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let slots = slots.get_or_insert_with(Default::default);
    if away {
        if slots.insert((heap, index)) {
            HEAP_TEXTURES_AWAY_SLOTS[0].fetch_add(1, Ordering::Relaxed);
        }
    } else if slots.remove(&(heap, index)) {
        HEAP_TEXTURES_AWAY_SLOTS[1].fetch_add(1, Ordering::Relaxed);
    }
}
/// Slots the pass found up to date already: their texture is uploaded by
/// the draws that read it through a table (it has a staging buffer).
pub(crate) static HEAP_TEXTURES_TABLED: AtomicU64 = AtomicU64::new(0);
/// The queue of textures picked by index at the last pass
/// (`TextureQueue::census`): slots in it, due, waiting for their memory,
/// uploaded in part, the frames the oldest due one has waited, and those
/// uploaded whole that wait for a look again.
pub(crate) static HEAP_TEXTURES_QUEUE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Since the start: looks at a slot uploaded in part that found no more of
/// its memory mapped; uploads of textures not all mapped; and of those,
/// the ones whose first page was not there (asked by the first page alone,
/// as before, they counted as not there at all).
pub(crate) static HEAP_TEXTURES_PARTLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Microseconds the pass over textures picked by index spent, since the
/// last 5-second line, on: looks again at slots uploaded whole (a
/// fingerprint of 48 KiB), asking how much of a texture's memory is mapped,
/// asking whether a host copy holds what memory holds (a digest of all of
/// it), staging uploads (`readable`); the passes in all; making host copies
/// (`resource::host_resource`: creation, residency); and making the slots'
/// views (`mirror`, the placed texture's resource). In the first runs with
/// the line (2026-11-26 16:52) the first four were a third of the passes'
/// time. The pass stops at `VICTORY_TEXTURE_STAGE_MS` (16 in
/// the launcher), and in play it ran 18-20 ms a frame for about 20
/// textures: these say what took the time.
/// In nanoseconds: in microseconds each call lost what it took below the
/// next whole one, and a slot asks five or six such short questions.
pub(crate) static HEAP_TEXTURE_NANOS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// `f`'s result, its time added to [`HEAP_TEXTURE_NANOS`]' place `slot`.
fn timed<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_NANOS[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// Nanoseconds of the pass over textures picked by index outside the parts
/// of [`HEAP_TEXTURE_NANOS`], since the last 5-second line (2026-11-26 in a
/// cutscene: 846 of 1,408 ms were none of those): telling the queue what
/// came of each slot (`TextureQueue`, its lock included); reading the slots'
/// records (the view a slot holds, what its host slot was made from);
/// fingerprints made after an upload or a look that found the host copy
/// the same (for the looks again, `RECHECK_FRAMES`); handing first uploads
/// to the copy queue ahead (`texture::ahead`: the staging buffer is made
/// here); slots shown after their upload, flipped, or made at once; asking
/// whether a staged texture's memory is all there (`texture::staged`); the
/// other checks of an upload (the device, the staging map, the commit
/// reserve); and the pass's work before its loop over the slots (not in
/// [`HEAP_TEXTURE_NANOS`]' place 4: what was due made due, the slots due
/// found and ordered, the flips and remade views of earlier uploads).
pub(crate) static HEAP_TEXTURE_REST: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// `f`'s result, its time added to [`HEAP_TEXTURE_REST`]' place `slot`.
fn rest<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_REST[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// Slots the pass took up since the last 5-second line, and what came of
/// them: looked at again after an upload and found unchanged; memory not
/// mapped; no more of it mapped than at its upload in part; nothing to
/// bring up to date (a texture the host writes, no texture); held back for
/// want of room on the card; the host copy held those bytes; uploaded by
/// the copy queue ahead; uploaded in the pass's list; read through tables
/// (the draws upload it). Places: [`slot_outcome`].
pub(crate) static HEAP_TEXTURE_SLOTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
/// Places of [`HEAP_TEXTURE_SLOTS`].
mod slot_outcome {
    pub(super) const TAKEN: usize = 0;
    pub(super) const UNCHANGED: usize = 1;
    pub(super) const AWAY: usize = 2;
    pub(super) const NO_MORE: usize = 3;
    pub(super) const NOTHING: usize = 4;
    pub(super) const HELD: usize = 5;
    pub(super) const SAME: usize = 6;
    pub(super) const AHEAD: usize = 7;
    pub(super) const LISTED: usize = 8;
    pub(super) const TABLED: usize = 9;
}

fn outcome(which: usize) {
    HEAP_TEXTURE_SLOTS[which].fetch_add(1, Ordering::Relaxed);
}

/// Whether the pass over textures picked by index tells the queue what came
/// of its slots a batch at a time ([`Tells`]), and takes what the queue
/// knows of a slot looked at again with the slots due
/// (`HostHeap::texture_slots_due_known`; `VICTORY_QUEUE_BATCH=0`: each told
/// and asked at its turn, a take of the queue's lock each, as before).
fn queue_batch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_BATCH").is_none_or(|v| v != "0"))
}

/// What the pass over textures picked by index found of its slots, told to
/// the queue [`Tells::BATCH`] slots at a time and when the pass ends
/// (`HostHeap::texture_slots_told`): a take of the queue's lock for a batch,
/// where each slot took it once or twice (90,000-250,000 slots in 5 s of a
/// cutscene, coolfox-20261126-233017, while the recording threads took it for
/// every record they made). A slot's entry is told of after a few more slots'
/// work, as it would be if the pass's thread had been held up for that long;
/// the queue drops what is told of a write that is not the one it holds
/// (`TextureQueue::same`), as before. With [`queue_batch`] off, each at once.
struct Tells<'a> {
    host: &'a crate::descriptor::host::HostHeap,
    told: Vec<(u32, u64, u64, crate::descriptor::host::Told)>,
}

impl Tells<'_> {
    /// Few slots' work (some microseconds each), so that a pass that takes
    /// the slots due meanwhile on another thread finds few of these told
    /// late.
    const BATCH: usize = 16;

    fn tell(&mut self, index: u32, write: u64, what: crate::descriptor::host::Told) {
        use crate::descriptor::host::Told;
        let host = self.host;
        if !queue_batch() {
            rest(0, || match what {
                Told::Done(again) => host.texture_slot_done(index, write, again),
                Told::Recheck(due, at, print, looks, uploaded) => {
                    host.texture_slot_recheck(index, write, due, at, print, looks, uploaded);
                }
                Told::Later(frame, most) => host.texture_slot_later(index, write, frame, most),
                Told::Held(due) => host.texture_slot_held(index, write, due),
            });
            return;
        }
        self.told.push((index, write, crate::frame::current(), what));
        if self.told.len() >= Self::BATCH {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if !self.told.is_empty() {
            let host = self.host;
            rest(0, || host.texture_slots_told(&mut self.told));
        }
    }
}

impl Drop for Tells<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Of [`HEAP_TEXTURE_REST`]' place 4 (slots shown after their upload,
/// flipped or made at once), since the last 5-second line: nanoseconds and
/// calls of slots made at once (`HostHeap::mirror` by the pass), of slots
/// shown after their upload (`texture_slot_show_after`), and of slots
/// flipped (`texture_slot_flip`, or made at once as they show an earlier
/// view of the same texture): [ns made, ns after, ns flipped, made, after,
/// flipped].
pub(crate) static HEAP_TEXTURE_SHOWN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// `f`'s result, its time added to [`HEAP_TEXTURE_REST`]' place 4 and to
/// [`HEAP_TEXTURE_SHOWN`]' place `which`.
fn shown<T>(which: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    let ns = started.elapsed().as_nanos() as u64;
    HEAP_TEXTURE_REST[4].fetch_add(ns, Ordering::Relaxed);
    HEAP_TEXTURE_SHOWN[which].fetch_add(ns, Ordering::Relaxed);
    HEAP_TEXTURE_SHOWN[3 + which].fetch_add(1, Ordering::Relaxed);
    out
}

/// Of the slots the pass found nothing to bring up to date for
/// ([`slot_outcome::NOTHING`]), since the last 5-second line: views of a
/// texture object the host renders to or writes (the queue held them for
/// nothing: a host texture is never uploaded); slots with no texture view
/// or no texture the host can make; slots whose host texture is the host's
/// own (a target, depth or unordered access texture placed in title
/// memory); and of all these, the ones the pass made at once.
pub(crate) static HEAP_TEXTURE_NOTHING: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Of [`HEAP_TEXTURE_REST`]' place 7 (the passes' work before their loops),
/// since the last 5-second line, in nanoseconds: slots made due (room on the
/// card again, memory mapped, unmapped or written, levels waiting); views
/// made again and slots flipped after earlier uploads; the slots due taken
/// from the queue and ordered. (The rest of it: budgets, counts, the card
/// accounting line.)
pub(crate) static HEAP_TEXTURE_BEFORE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `f`'s result, its time added to [`HEAP_TEXTURE_BEFORE`]' place `slot`.
fn before<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_BEFORE[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// Passes since the last 5-second line by kind (the frame's, from
/// [`State::heap_buffers`]; the early one at a frame's first draw; before a
/// bake draw), their loops' nanoseconds by kind, and the passes that stopped
/// at their time and at their bytes.
pub(crate) static HEAP_TEXTURE_PASSES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far.
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// `VICTORY_SAMPLE_MASK=1` (off: the mask is ignored, as before): draws
/// under a console sample mask that leaves pixels out
/// (`OMSetSampleMaskX`, the title's fade between two levels of detail) take
/// a second pipeline whose pixel shader discards those pixels
/// (VIctory-NVIDIA PR #1407). Without it both levels draw every pixel
/// through the fade.
pub(crate) fn sample_mask_on() -> bool {
    crate::asked_for!("VICTORY_SAMPLE_MASK")
}

/// Draws prepared under a sample mask that leaves pixels out since the last
/// frame-rate line: with the plain pipeline (the masked one is not made yet,
/// or the pipeline has no pixel shader), and with the masked one.
pub(crate) static MASKED_DRAWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Of a console sample mask (16 bits a pixel of a 2x2 quad), the pixels
/// whose sample 0 it keeps, bit `i` for pixel `i`; `None` when all four.
fn pixels_of(mask: u64) -> Option<u32> {
    let pixels = (0..4).fold(0, |m, i| m | (((mask >> (16 * i)) & 1) as u32) << i);
    (pixels != 0xf).then_some(pixels)
}

/// What a render target or depth view of the host is made from: the host
/// texture, and [`crate::descriptor::RtvRecord::key`].
type TargetKey = (usize, (usize, [u32; 7]));

/// The render targets and the depth target the host list has, as they were
/// when the title set them: the host textures and the views' descriptions,
/// not the title's handles, whose descriptors the title may have rewritten
/// since (VIctory-NVIDIA PR #1541, its `BoundTargets`).
struct KeptTargets {
    colour: Vec<(Option<ID3D12Resource>, Option<D3D12_RENDER_TARGET_VIEW_DESC>)>,
    depth: Option<(ID3D12Resource, Option<D3D12_DEPTH_STENCIL_VIEW_DESC>)>,
}

impl KeptTargets {
    /// Sets them on `list` again, through new host views.
    fn restore(&self, list: &HostList, host: &crate::host::Host) {
        // (More than eight cannot be set; the title sets no more.)
        let mut rtvs: Few<D3D12_CPU_DESCRIPTOR_HANDLE, 8> = Few::default();
        for (texture, desc) in self.colour.iter().take(8) {
            rtvs.push(host.rtv(texture.as_ref(), desc.as_ref()));
        }
        let dsv = self.depth.as_ref().map(|(texture, desc)| host.dsv(texture, desc.as_ref()));
        // SAFETY: an open list; the views were just made of textures held here.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
    }
}

/// The host address of a root view: its buffer's host copy, or for a
/// constant buffer not 256-byte aligned there (the console needs 16) a
/// copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end), other views as all that is left of their
/// buffer. (They were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
/// streams of a cutscene frame reach further, and what lay past the first
/// megabyte was never brought up to date - meshes without bodies, exploded
/// triangles. `VICTORY_ROOT_VIEW_MB` sets a limit again.)
fn root_view(list: &HostList, address: u64, srv: bool) -> Option<u64> {
    root_view_len(list, address, srv).map(|(gpu, _)| gpu)
}

/// [`root_view`], with the bytes asked to be brought up to date (none for a
/// constant buffer copied to scratch).
fn root_view_len(list: &HostList, address: u64, srv: bool) -> Option<(u64, Option<u64>)> {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("VICTORY_ROOT_VIEW_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX, |mb| mb << 20)
    });
    let shadow = crate::shadow::find(address, 1)?;
    let len = shadow
        .left(address)
        .min(if srv { limit } else { 1 << 16 });
    let gpu = shadow.gpu(address);
    if srv || gpu % 256 == 0 {
        shadow.refresh(list, address, len);
        #[cfg(feature = "diagnostics")]
        crate::book::root(gpu, len);
        return Some((gpu, Some(len)));
    }
    list.fill_scratch(address as *const u8, len).map(|gpu| (gpu, None))
}

/// Whether a root SRV table asks only for the part of its host copy that
/// no earlier one of the list asked for ([`State::refresh_tail`];
/// `VICTORY_ROOT_TAILS=1`, off by default).
///
/// A root SRV has no size: each asks for its buffer's host copy from its
/// address to the end. The mesh draws of a list name many addresses of the
/// same few copies, and every address was a step of its own for the
/// submission to take, each over the tail the one before it already
/// covered.
fn root_tails() -> bool {
    crate::asked_for!("VICTORY_ROOT_TAILS")
}

/// Whether a root view the list bound before is bound again without
/// looking it up ([`State::root_view`]; `VICTORY_ROOT_SAME=1`, off by
/// default).
fn root_same() -> bool {
    crate::asked_for!("VICTORY_ROOT_SAME")
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// Sets root argument `slot`: whether that changed it.
fn set(roots: &mut Vec<Root>, slot: u32, root: Root) -> bool {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    let changed = roots[slot] != root;
    roots[slot] = root;
    changed
}

/// [`State::rebinds`]'s counts: of root constants, of the rest.
const CONSTANTS: usize = 0;
const OTHERS: usize = 1;

/// The pass over the buffer views of `heap` that shaders pick by index
/// ([`State::heap_buffers`]): their host slots are made, and the host copies
/// they show are to be refreshed.
fn heap_buffer_pass(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) -> Vec<crate::host::aside::Refresh> {
    let started = std::time::Instant::now();
    // Per host heap: the host copy and range each slot's buffer view
    // reads, kept from pass to pass. Only the slots written since the
    // last pass are looked at again (83,000 slots a pass otherwise, 0.1 s
    // at best); all of them every 16 passes, because a view of a
    // released resource goes stale without a write, and a slot written
    // before its memory had a host copy is only made then.
    let mut kept = host.buffer_sweep.lock().unwrap_or_else(|e| e.into_inner());
    let BufferSweep { passes, ranges, unwatched, last_spans } = &mut *kept;
    let changed = host.buffer_changes();
    let all = *passes == 0 || (*passes % HEAP_ROUND == 0 && !heap_spread());
    let slots = if all {
        ranges.clear();
        host.buffer_slots()
    } else if heap_spread() {
        // The written ones, and this pass's part of the others.
        let (part, parts) = ((*passes % HEAP_ROUND) as u32, HEAP_ROUND as u32);
        ranges.forget_part(part, parts);
        let mut slots = host.buffer_slots_of(part, parts);
        slots.extend(changed);
        slots
    } else {
        changed
    };
    *passes += 1;
    // Whether the device was there before the pass: a view that removes
    // it is named below.
    static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
    let mut unordered = Vec::new();
    /// The title's heap, for the threads that look.
    struct Shared<'a>(&'a crate::descriptor::Heap);
    // SAFETY: a heap is free-threaded (its methods are called by any thread of
    // the title's), and it lives until all of them have looked.
    unsafe impl Sync for Shared<'_> {}
    impl Shared<'_> {
        fn handle(&self, index: u32) -> Option<u64> {
            self.0.handle(index)
        }
    }
    let heap = Shared(heap);
    // What a slot of the title's shows: its copy and range, and whether it is
    // an unordered view.
    let look = |index: u32| {
        // A draw's table's: the draw brings what it reads up to date.
        if host.copied_tabled(index, frame) {
            return None;
        }
        let view = host.mirror_for_pass(index, heap.handle(index)?)?;
        // The copy the slot shows (`buffer_copy`), not the one the
        // view's range alone would find.
        let (shadow, address, len) = crate::descriptor::host::buffer_copy(&view)?;
        #[cfg(feature = "diagnostics")]
        if host.shows(index, &shadow.buffer) == Some(false) {
            HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
        }
        let written = crate::picked::on() && view_kind(&view) == Some(ResourceType::Uav);
        Some(((shadow, address, address + len), written))
    };
    // Some slots at a time, on several threads.
    const AT_A_TIME: usize = 256;
    let parts: Vec<&[u32]> = slots.chunks(AT_A_TIME).collect();
    let found: Vec<std::sync::OnceLock<Vec<_>>> = parts.iter().map(|_| Default::default()).collect();
    crate::land::each_view(false, parts.len(), &|n| {
        let looked: Vec<_> = parts[n].iter().map(|&index| (index, look(index))).collect();
        // (After each piece while the device lives: a cheap query.)
        if alive
            && let Some(why) = crate::descriptor::host::device_removed()
            && !GONE.swap(true, Ordering::Relaxed)
        {
            let last: Vec<String> = parts[n]
                .iter()
                .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                .map(|s| s.chars().take(200).collect())
                .collect();
            tracing::error!(why, "the host device went while buffer views of the heap were made; perhaps one of: {last:#?}");
            crate::host::log_removal_context();
        }
        let _ = found[n].set(looked);
    });
    for (index, shows) in found.into_iter().filter_map(std::sync::OnceLock::into_inner).flatten() {
        let range = shows.map(|(range, written)| {
            if written {
                unordered.push(range.clone());
            }
            range
        });
        ranges.set(index, range);
    }
    if crate::picked::on() {
        crate::picked::shown(unordered, all);
    }
    #[cfg(feature = "diagnostics")]
    let looked = std::time::Instant::now();
    // Per host copy, the span its picked views cover.
    let mut spans: crate::host::ByCopy<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> =
        std::collections::HashMap::with_capacity_and_hasher(*last_spans, Default::default());
    let mut views = 0u32;
    for (shadow, from, to) in ranges.ranges() {
        views += 1;
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let span = spans.entry(key).or_insert_with(|| (shadow.clone(), *from, *to));
        span.1 = span.1.min(*from);
        span.2 = span.2.max(*to);
    }
    let copies = spans.len();
    *last_spans = copies;
    let bytes: u64 = spans.values().map(|s| s.2 - s.1).sum();
    // Memory that is not write-watched is copied whole by every refresh.
    // It was once refreshed only every 120 frames (unmapped pages read
    // one by one cost 14 GB a frame in run 11, before they were
    // remembered): streamed geometry then drew from stale buffers, and
    // the garbage ended runs (the card stopped answering 14-90 frames
    // into the opening cutscene; with every frame it ran on). The pass
    // costs some 30 ms a frame this way.
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        std::env::var("VICTORY_UNWATCHED_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
    });
    let mut found = Vec::with_capacity(spans.len());
    let mut next_unwatched = std::collections::HashMap::new();
    // (The table's own references go on: none taken again.)
    for (_, (shadow, from, to)) in spans {
        if every > 1 && shadow.unwatched() {
            let id = shadow.id();
            if let Some(&(last, low, high)) = unwatched.get(&id)
                && frame >= last && frame - last < every && low <= from && to <= high
            {
                next_unwatched.insert(id, (last, low, high));
                continue;
            }
            next_unwatched.insert(id, (frame, from, to));
        }
        let end = to.min(from + shadow.left(from));
        found.push((shadow, from, end));
    }
    *unwatched = next_unwatched;
    drop(kept);
    #[cfg(feature = "diagnostics")]
    let refreshed = std::time::Instant::now();
    crate::watch::look_at_holes();
    #[cfg(feature = "diagnostics")]
    for (sum, time) in HEAP_SPLIT.iter().zip([looked - started, refreshed - looked]) {
        sum.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
    }
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    // The first pass and every growth of the set by half.
    let seen = LOGGED.load(Ordering::Relaxed);
    if u64::from(views) > seen + seen / 2 {
        LOGGED.store(u64::from(views), Ordering::Relaxed);
        tracing::info!(
            slots = slots.len(),
            views,
            copies,
            mb = bytes >> 20,
            ms = started.elapsed().as_millis(),
            "buffer views of the heap made ready for shaders that pick them by index"
        );
    }
    found
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        *self = State::default();
        self.pipeline = pipeline as usize;
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        self.topology = topology;
        self.topology_set = true;
        let host = match topology {
            RECTANGLES => 4,
            TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
                once!(topology, "console topology drawn as a triangle list");
                4
            }
            t => t,
        };
        // SAFETY: an open list.
        unsafe {
            list.list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
        };
    }

    /// `OMSetSampleMaskX(mask)`: the mask later draws are made under
    /// ([`State::pixel_mask`]). Kept only with `VICTORY_SAMPLE_MASK=1`
    /// ([`sample_mask_on`]); a change counts as one of what the next draw
    /// binds (an indirect execution held back is not joined across it).
    pub(crate) fn set_sample_mask(&mut self, mask: u64) {
        if !sample_mask_on() {
            return;
        }
        let mask = (mask != u64::MAX).then_some(mask);
        self.rebound(OTHERS, self.sample_mask != mask);
        self.sample_mask = mask;
    }

    /// The pixels of each 2x2 quad the sample mask keeps, as the masked
    /// pixel shaders read them (`victory_shader::emit::USER_PIXEL_MASK`):
    /// bit `i` is sample 0 of pixel `i` (16 mask bits a pixel). `None` when
    /// it keeps all four.
    fn pixel_mask(&self) -> Option<u32> {
        pixels_of(self.sample_mask?)
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.rebound(OTHERS, self.pipeline != pipeline as usize);
        self.pipeline = pipeline as usize;
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        let was = std::mem::take(&mut self.heaps);
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
        self.rebound(OTHERS, was != self.heaps);
    }

    /// The title changed (`changed`) what the next draw or dispatch binds:
    /// root constants ([`CONSTANTS`]) or the rest ([`OTHERS`]).
    fn rebound(&mut self, what: usize, changed: bool) {
        self.rebinds[what] += u64::from(changed);
    }

    /// The times the title changed what the next draw or dispatch binds:
    /// root constants, and the rest (pipeline, heaps, tables, root views,
    /// vertex and index buffers). Setting what is set changes nothing
    /// ([`crate::indirect::merge`]).
    pub(crate) fn rebinds(&self) -> [u64; 2] {
        self.rebinds
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        let changed = set(self.roots(compute), slot, Root::Table(handle));
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64) {
        let changed = set(self.roots(compute), slot, Root::View(address));
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        let mut changed = false;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            changed = set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
                changed = true;
            }
            changed |= c[offset as usize..end] != *values;
            c[offset as usize..end].copy_from_slice(values);
        }
        self.rebound(CONSTANTS, changed);
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        let mut changed = false;
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                changed |= *slot != *v;
                *slot = *v;
            }
        }
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        let mut changed = false;
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            changed |= *slot != VertexView::default();
            *slot = VertexView::default();
        }
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let index = view.copied().unwrap_or_default();
        self.rebound(OTHERS, self.index != index);
        self.index = index;
    }

    /// Render targets and depth, set on the host list at once, unless it has
    /// the same ones already: the title sets the same targets again and
    /// again, each time a host view per target and a call of the driver
    /// (25,662 times in a frame of another fork). `VICTORY_BIND_CACHE=0`
    /// sets them every time.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        let Some(host) = crate::host::host() else {
            return;
        };
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.targets.clear();
        let mut views = Vec::with_capacity(handles.len());
        let mut keys = Vec::with_capacity(handles.len());
        for &h in handles {
            let Some(record) = crate::descriptor::rtv_record(h) else {
                once!(
                    handle = format_args!("{h:#x}"),
                    "render target without a recorded view"
                );
                continue;
            };
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    views.push((None, Some(desc)));
                    keys.push((0, record.key()));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            views.push((Some(texture), record.desc()));
            keys.push((texture.as_raw() as usize, record.key()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = crate::descriptor::dsv_record(depth).and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            if crate::resource::depth_and_unordered(record.resource) {
                crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some((texture, record))
        });
        let now = (keys, dsv.as_ref().map(|(texture, record)| (texture.as_raw() as usize, record.key())));
        static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CACHE.get_or_init(|| std::env::var("VICTORY_BIND_CACHE").map_or(true, |v| v != "0"))
            && self.host_targets.as_ref() == Some(&now)
        {
            return;
        }
        self.host_targets = Some(now);
        self.kept_targets = (crate::host::planes_early() || crate::mirror::level() != 0.0).then(|| KeptTargets {
            colour: views.iter().map(|(texture, desc)| (texture.cloned(), *desc)).collect(),
            depth: dsv.as_ref().map(|(texture, record)| ((*texture).clone(), record.depth_desc())),
        });
        // (Eight at most, on the stack.)
        let mut rtvs: Few<D3D12_CPU_DESCRIPTOR_HANDLE, 8> = Few::default();
        for (texture, desc) in &views {
            rtvs.push(host.rtv(*texture, desc.as_ref()));
        }
        let dsv = dsv.map(|(texture, record)| host.dsv(texture, record.depth_desc().as_ref()));
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
        #[cfg(feature = "diagnostics")]
        list.mark_between(crate::host::between::TARGETS);
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        #[cfg(feature = "diagnostics")]
        if let Some(v) = viewports.first() {
            crate::host::spans::viewport(v.Width as u32, v.Height as u32);
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        crate::draw::viewports(list, viewports);
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        if scissor_test() {
            // The experiment: every rectangle the title sets is widened to
            // the largest target there is, so nothing is cut by one. What
            // the listing shows (`op_text`) stays the title's own.
            let full = RECT {
                left: 0,
                top: 0,
                right: 16384,
                bottom: 16384,
            };
            crate::draw::scissors(list, &vec![full; rects.len()]);
            return;
        }
        crate::draw::scissors(list, rects);
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        self.blend = factor.copied();
        crate::draw::blend_factor(list, factor);
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        self.stencil = Some(reference);
        crate::draw::stencil_ref(list, reference);
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        self.depth_bounds = Some([min, max]);
        crate::draw::depth_bounds(list, min, max);
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the tables made in
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list is reset.
    /// shortcut: the render target views are made again from the handles'
    /// descriptors as they are now, not as they were when the title set
    /// the targets (a descriptor rewritten in between names another view).
    pub(crate) fn replay(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.host_heaps_set = false;
        if self.topology_set {
            self.set_topology(list, self.topology);
        }
        self.host_targets = None;
        if self.targets_set {
            let handles = std::mem::take(&mut self.target_handles);
            self.set_targets(list, &handles, self.depth_handle);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            let rects = std::mem::take(&mut self.scissors);
            self.set_scissors(list, &rects);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table outside the bound heaps"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "a shader reads a root argument the title did not set"
                );
                0
            }
        }
    }

    /// A user-data dword the host computes for a translated shader
    /// (`victory_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use victory_shader::emit::{USER_MEMORY_BASE, USER_ROOT_ADDRESS, USER_VIEW_ADDRESS, USER_VIEW_BIAS};
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == victory_shader::emit::USER_PIXEL_MASK {
            return self.pixel_mask().unwrap_or(0xf);
        }
        // All of every group, unless the dispatch says otherwise.
        if kind == victory_shader::emit::USER_DISPATCH_THREADS_X {
            return 0;
        }
        if kind == USER_ROOT_ADDRESS || kind == USER_ROOT_ADDRESS + 1 {
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) if kind == USER_ROOT_ADDRESS => address as u32,
                Some(&Root::View(address)) => (address >> 32) as u32,
                _ => 0,
            };
        }
        if kind == USER_VIEW_BIAS {
            // The view begins on 16 bytes of the copy the address finds
            // (`root_uav`, `root_srv_table`).
            // shortcut: found again here, not taken from the list's slot.
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) => crate::shadow::find(address, 1).map_or(0, |s| {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    ((s.gpu(address) - base) & 15) as u32
                }),
                _ => 0,
            };
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "a shader reads a host value this build does not know");
            return 0;
        }
        let address = self.view_address(compute, slot, dword);
        if address == 0 {
            // The first few say what lies there instead.
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                let view = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
                    _ => None,
                };
                tracing::warn!(slot, dword, ?view, "a shader takes the address of a buffer view that is not there: it reads 0");
            }
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// The title address the view at dword `dword` of the table in root
    /// slot `slot` starts at, 0 without one.
    fn view_address(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::view_address(&view))
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages made ready of the root views the list has set and of
    /// the views whose addresses it takes (`t`: the ray-tracing structures
    /// it walks).
    fn memory_ready(
        &self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        compute: bool,
        use_: crate::memory::Use,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let (mut addresses, mut constants) = (Vec::new(), Vec::new());
        // (What it may write: its root views of unordered access.)
        let written: Vec<u64> = t
            .used
            .iter()
            .filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Descriptor)
            .filter_map(|u| match self.roots_ref(compute).get(usize::from(u.slot)) {
                Some(&Root::View(address)) => Some(address),
                _ => None,
            })
            .collect();
        for root in self.roots_ref(compute) {
            match root {
                // (Of a program that only walks structures, the structures'
                // views below: its root views are constants and tables.)
                Root::View(address) if use_ != crate::memory::Use::Reads => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        for u in &t.host.user_data {
            if u.root == RootType::Other(victory_shader::emit::USER_VIEW_ADDRESS) {
                addresses.push(self.view_address(compute, u.slot, u.dword));
            }
        }
        crate::memory::ready(list, heap, &addresses, &written, &constants, use_, t.threads)
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// The draw that makes a mirror view's material mask reads the view's
    /// colour: the 2D texture of 8 bits a channel among its tables' views
    /// (VIctory-NVIDIA PR #1762, as the next one).
    fn mirror_colour(&self, p: &HostPipeline) {
        for stage in &p.stages {
            let t = stage.translated();
            for u in t.used.iter().filter(|u| u.kind == ResourceType::Srv && u.root == RootType::Table) {
                let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
                let View::Shader(resource, _) = view else {
                    continue;
                };
                let Some(texture) = crate::resource::host_resource(resource as This) else {
                    continue;
                };
                // SAFETY: a live resource.
                let d = unsafe { texture.GetDesc() };
                if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && matches!(d.Format.0, 27..=29) {
                    crate::mirror::note_colour(resource);
                    return;
                }
            }
        }
    }

    /// Before the sky is drawn into a mirror view's lit image (this draw's
    /// first target): the light around, added there within the draw's
    /// scissor. True if the pass was recorded (it leaves its own state on
    /// the host list).
    fn mirror_light(&self, list: &HostList) -> bool {
        const RENDER_TARGET: u32 = 0x4;
        const PIXEL_SHADER_RESOURCE: u32 = 0x80;
        let (Some(&lit), Some(colour)) = (self.targets.first(), crate::mirror::colour()) else {
            return false;
        };
        if crate::mirror::level() == 0.0 || colour == lit {
            return false;
        }
        let rect = match (self.scissors.first(), self.viewports.first()) {
            (Some(rect), _) => *rect,
            (None, Some(v)) => RECT {
                left: v.TopLeftX as i32,
                top: v.TopLeftY as i32,
                right: (v.TopLeftX + v.Width) as i32,
                bottom: (v.TopLeftY + v.Height) as i32,
            },
            (None, None) => return false,
        };
        crate::list::ensure_state(list, lit as This, RENDER_TARGET);
        crate::list::ensure_state(list, colour as This, PIXEL_SHADER_RESOURCE);
        crate::mirror::light(list, lit as This, colour as This, rect)
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        // Under a sample mask (`VICTORY_SAMPLE_MASK=1`): the pipeline whose
        // pixel shader discards the pixels it leaves out, once made (the
        // plain one meanwhile).
        let masked = self.pixel_mask().and_then(|_| {
            let masked = crate::pipeline::host_pipeline_masked(self.pipeline as This);
            MASKED_DRAWS[usize::from(masked.is_some())].fetch_add(1, Ordering::Relaxed);
            masked
        });
        let Some(p) = masked.or_else(|| crate::pipeline::host_pipeline(self.pipeline as This)) else {
            return false;
        };
        if p.compute || p.mesh != mesh {
            once!(mesh, "a draw or mesh dispatch with another kind of pipeline");
            return false;
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!("a rectangle pipeline drawn with another topology");
        }
        // A mirror's view (`crate::mirror`, `VICTORY_MIRROR_AMBIENT`): the
        // draw that makes its material mask names the image of its
        // surfaces' colour; right before the sky is drawn into its lit image
        // the light around is added there (the view's own lighting has the
        // sun's alone without the title's rays).
        if let Some(part) = p.stages.iter().find_map(|s| s.shader.mirror) {
            match part {
                crate::mirror::Part::Mask => self.mirror_colour(p),
                crate::mirror::Part::Sky => {
                    if self.mirror_light(list) {
                        self.after_pass(list);
                    }
                }
            }
        }
        if !self.bind(list, p, false) {
            return false;
        }
        let l = &list.list;
        // Vertex buffers the input layout reads.
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
        let mut count = 0;
        for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
            if p.slots & 1 << slot == 0 {
                continue;
            }
            count = slot + 1;
            if v.address == 0 || v.size == 0 {
                continue;
            }
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                continue;
            };
            shadow.refresh(list, v.address, u64::from(v.size));
            *view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                StrideInBytes: v.stride,
            };
        }
        // SAFETY: an open list; the views name live host buffers.
        unsafe {
            if count > 0 {
                l.IASetVertexBuffers(0, Some(&views[..count]));
            }
        }
        if indexed {
            let v = self.index;
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                return false;
            };
            shadow.refresh(list, v.address, u64::from(v.size));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { l.IASetIndexBuffer(Some(&view)) };
        }
        const RENDER_TARGET: u32 = 0x4;
        for &t in &self.targets {
            crate::list::ensure_state(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(self.depth as This, false, true);
            // A view that writes neither plane keeps the texture readable:
            // the depth read state, together with the shader read states
            // if this draw's shaders read the same texture (the write state
            // put it out of the state those views need, and a move to it
            // and back for every such draw).
            let state = if self.depth_state == DEPTH_READ {
                let (tested, read) = TESTED_DEPTH.get();
                if read && tested == self.depth {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    DEPTH_READ
                }
            } else {
                DEPTH_WRITE
            };
            crate::list::ensure_state(list, self.depth as This, state);
        }
        true
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let l = &list.list;
        // Textures picked by index, before anything asks for them.
        self.early_textures(list, p, compute);
        if crate::host::walls_trace() {
            self.walls_census(p, compute);
        }
        // A list without a view heap: one of the title's for the views the
        // host itself puts into heap slots.
        if self.heaps[0] == 0
            && p.stages.iter().any(|s| !s.root_uavs.is_empty() || !s.root_srvs.is_empty())
            && let Some(heap) = crate::descriptor::lent_heap()
        {
            once!("a dispatch without a view heap that needs one gets the title's");
            self.heaps[0] = heap;
        }
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them, with both a view heap and a sampler heap bound.
        if !self.host_heaps_set || self.host_heaps != self.heaps {
            let mut view_heap: Option<ID3D12DescriptorHeap> = None;
            let mut sampler_heap: Option<ID3D12DescriptorHeap> = None;
            for &h in &self.heaps {
                if h == 0 {
                    continue;
                }
                let title_heap = crate::descriptor::heap(h as This);
                if let Some(host_heap) = title_heap.host() {
                    if title_heap.samplers() {
                        sampler_heap = Some(host_heap.heap.clone());
                    } else {
                        view_heap = Some(host_heap.heap.clone());
                    }
                }
            }
            if view_heap.is_none() {
                view_heap = crate::host::host().and_then(|h| h.fallback_view_heap().cloned());
            }
            if sampler_heap.is_none() {
                sampler_heap = crate::host::host().and_then(|h| h.fallback_sampler_heap().cloned());
            }
            let mut heaps: [Option<ID3D12DescriptorHeap>; 2] = [None, None];
            let mut n = 0;
            for h in [view_heap, sampler_heap].into_iter().flatten() {
                list.keep(&h);
                heaps[n] = Some(h);
                n += 1;
            }
            if n > 0 {
                // SAFETY: an open list and shader-visible heaps.
                unsafe { l.SetDescriptorHeaps(&heaps[..n]) };
                #[cfg(feature = "diagnostics")]
                list.mark_between(crate::host::between::HEAPS);
            }
            self.host_heaps = self.heaps;
            self.host_heaps_set = true;
            self.host_roots = [0; 2];
        }
        // The depth target a draw only tests, for the views of it that the
        // draw's shaders read (`readable`).
        let tested = if !compute && self.depth_state == DEPTH_READ {
            self.depth
        } else {
            0
        };
        TESTED_DEPTH.set((tested, false));
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            self.host_roots[usize::from(compute)] = root;
            #[cfg(feature = "diagnostics")]
            list.mark_between(crate::host::between::ROOT);
        }
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != p.pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            unsafe { l.SetPipelineState(&p.pso) };
            #[cfg(feature = "diagnostics")]
            list.mark_between(crate::host::between::PIPELINE);
            self.host_pipeline = p.pso.as_raw() as usize;
            // The title may release the pipeline before it submits the list.
            list.bind_pipeline(&p.name, &p.pso, &p.root);
        }
        // A table two stages read through the same root parameter is one
        // table: the first stage copies it as far as any of them reads, and
        // the others find that copy ([`State::tables`]).
        let mut reach: Few<(u8, u32), 16> = Few::default();
        if p.stages.len() > 1 {
            for stage in &p.stages {
                for group in stage.translated().tables.groups.iter().filter(|g| g.has_cbv) {
                    match reach.iter_mut().find(|r| r.0 == group.slot) {
                        Some(r) => r.1 = r.1.max(group.max_dword),
                        None => reach.push((group.slot, group.max_dword)),
                    }
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        let keep_user = crate::stalldump::on();
        #[cfg(feature = "diagnostics")]
        if keep_user {
            self.stage_user.clear();
        }
        for stage in &p.stages {
            let t = stage.translated();
            #[cfg(feature = "diagnostics")]
            if keep_user {
                self.stage_user.push(Vec::new());
            }
            STORES.set(t.stores);
            if t.stores && crate::picked::on() && crate::picked::picks(&stage.shader, &t.picks) {
                crate::picked::runs_in(list);
            }
            let made = self.tables(list, &t.tables, compute, &reach);
            STORES.set(true);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!("a draw whose descriptor table found no free slots is dropped");
                return false;
            }
            if stage.shader.ambient.is_some() {
                self.ambient_tables.clear();
                self.ambient_tables.extend(made.iter().copied());
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = (t.stores || !write_skip())
                && !crate::pipeline::builder_quarantined(self.pipeline as This);
            // Title memory by address: what the shader finds it by.
            let memory = if t.host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY) {
                // Only through a store by address: what it stores through
                // views is declared with them.
                let use_ = if crate::pipeline::is_builder(self.pipeline as This) || writes && t.stores_by_address {
                    crate::memory::Use::Builds { back: writes }
                } else {
                    crate::memory::Use::Reads
                };
                let Some(ready) = self.memory_ready(list, &t, compute, use_) else {
                    once!("a shader that reads title memory by address without a view heap to hold its views: the draw is dropped");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                // (A root signature holds 64 dwords.)
                let mut room = [0u32; 64];
                let mut more = Vec::new();
                let values: &mut [u32] = match room.get_mut(..dwords as usize) {
                    Some(values) => values,
                    None => {
                        more.resize(dwords as usize, 0);
                        &mut more
                    }
                };
                for u in &t.host.user_data {
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let fresh = made
                        .iter()
                        .find(|m| m.0 == u.slot && u.root == RootType::Table);
                    values[u.index as usize] = match fresh {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                #[cfg(feature = "diagnostics")]
                {
                    self.user.clear();
                    self.user.extend_from_slice(values);
                    if keep_user && let Some(last) = self.stage_user.last_mut() {
                        last.extend_from_slice(values);
                    }
                }
                // SAFETY: an open list; `values` covers the parameter.
                unsafe {
                    if compute {
                        l.SetComputeRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                    } else {
                        l.SetGraphicsRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                    }
                }
            }
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == victory_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, m.directory);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, m.directory);
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_STRIDES {
                        #[cfg(feature = "diagnostics")]
                        list.mark_own(crate::host::between::PICKS);
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            None => once!("a shader picks buffers from a view heap that is not set"),
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_TABLE_STRIDES {
                        // Ours: the shader inspects typed view kinds for its
                        // descriptor tables only (already mirrored by `tables`),
                        // so bind the strides buffer without sweeping the heap.
                        match self.heap_strides(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            None => once!("a shader inspects table view kinds without a view heap set"),
                        }
                        continue;
                    }
                    if srv && crate::dxr::top_level_slot(slot).is_some() {
                        // Ours (hardware ray tracing, `VICTORY_NATIVE_RT=1`):
                        // a top level a lifted trace program asks its
                        // queries of, bound by address. The translation
                        // says which of the title's descriptors stands
                        // behind the slot ([`State::top_level_named`]); the
                        // sidecar gives the host structure that mirrors the
                        // title's, or its empty one: never address 0, and
                        // never a structure view in a table or the heap
                        // (the form of `VICTORY_NATIVE_RT_TLAS=heap`, which
                        // hung the RTX 5090 and which this host refuses,
                        // `crate::dxr::Sidecar::new`).
                        let named = self.top_level_named(&t.host.top_levels, slot, compute);
                        match crate::dxr::top_level(named) {
                            // SAFETY: an open list, which keeps the
                            // structure (and with it its bottom levels).
                            Some(top) => unsafe {
                                list.keep(&top);
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, top.GetGPUVirtualAddress());
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, top.GetGPUVirtualAddress());
                                }
                            },
                            None => once!(slot, "a shader traces a top level and hardware ray tracing has no sidecar"),
                        }
                        continue;
                    }
                    let tabled = srv && crate::pipeline::host::bounded_root_srvs();
                    let Some(&Root::View(address)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "a shader reads a root view the title did not set");
                        // A table left unset is undefined: a null view.
                        if tabled && !self.root_srv_table(list, None, param, compute, false) {
                            return false;
                        }
                        continue;
                    };
                    // The shader adds the bytes a raw view begins early by.
                    let biased = srv
                        && t.host.user_data.iter().any(|u| {
                            u.slot == slot
                                && u.root == RootType::Other(victory_shader::emit::USER_VIEW_BIAS)
                        });
                    if tabled {
                        if !self.root_srv_table(list, Some(address), param, compute, biased) {
                            return false;
                        }
                        continue;
                    }
                    let Some(mut gpu) = self.root_view(list, address, srv) else {
                        continue;
                    };
                    if biased {
                        gpu -= u64::from(self.host_word(
                            compute,
                            victory_shader::emit::USER_VIEW_BIAS,
                            slot,
                            0,
                            None,
                        ));
                    }
                    // SAFETY: an open list; the address is in live memory.
                    unsafe {
                        match (compute, srv) {
                            (false, false) => l.SetGraphicsRootConstantBufferView(param, gpu),
                            (false, true) => l.SetGraphicsRootShaderResourceView(param, gpu),
                            (true, false) => l.SetComputeRootConstantBufferView(param, gpu),
                            (true, true) => l.SetComputeRootShaderResourceView(param, gpu),
                        }
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if slot == victory_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, m.faults);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, m.faults);
                            }
                        }
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address)) => Some(address),
                    _ => {
                        once!(slot, "a shader writes through a root view the title did not set");
                        None
                    }
                };
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
            }
        }
        // Depth textures it writes through unordered access: their colour
        // twins hold what they lack from here on.
        list.twins_written();
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes), or as a root descriptor with
    /// `VICTORY_ROOT_SRV_DIRECT=1` (the dispatch is dropped then if there
    /// is nothing to bind). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer
    /// (`VICTORY_ROOT_UAV_MB` sets a limit for all three).
    fn root_uav(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        writes: bool,
    ) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let limit = *LIMIT.get_or_init(|| {
            std::env::var("VICTORY_ROOT_UAV_MB")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(u64::MAX, |mb| mb << 20)
        });
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            // SAFETY: a live buffer.
            let flags = unsafe { s.buffer.GetDesc() }.Flags;
            if flags.0 & UNORDERED == 0 {
                once!("a root UAV of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a).min(limit);
            s.refresh(list, a, len);
            if writes {
                s.shader_writes(list, a, len, self.pipeline);
            }
        };
        if !crate::pipeline::host::bounded_root_srvs() {
            let Some((a, s)) = address.and_then(|a| Some((a, find(a)?))) else {
                once!("a root UAV with nothing to bind: the draw is dropped");
                return false;
            };
            ready(a, &s);
            // From the 16 bytes below: the shader adds the rest.
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let gpu = base + ((s.gpu(a) - base) & !15);
            // SAFETY: an open list; the address is in a live buffer.
            unsafe {
                if compute {
                    list.list.SetComputeRootUnorderedAccessView(param, gpu);
                } else {
                    list.list.SetGraphicsRootUnorderedAccessView(param, gpu);
                }
            }
            return true;
        }
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root UAV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0));
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => {
                // (Through the list's own reference: none taken again.)
                if let Some((a, s)) = address.zip(shadow.as_ref()) {
                    ready(a, s);
                }
                (*index, None)
            }
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic(1).or_else(|| crate::host::wait_for_slots(|| host.dynamic(1))) else {
                    return false;
                };
                self.dynamic.push((key.0, host.id(), index, 1));
                Self::slots_taken(&mut self.slots_since, &mut self.slots_held, self.slots_stage, 1);
                crate::host::slot_stats::root_view();
                if let Some((a, s)) = &shadow {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`victory_shader::emit::USER_VIEW_BIAS`). (An address
                    // not on 16 bytes got a null view at first: the
                    // builder's counters are at such addresses.)
                    let bias = offset & 15;
                    host.raw_uav_at(index, &s.buffer, offset - bias, s.left(*a).min(limit) + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// Binds a root SRV as a one-view table
    /// ([`crate::pipeline::host::bounded_root_srvs`]): a raw view of the
    /// title buffer's host copy from `address` to the copy's end, or a null
    /// view (no address, no host copy, or an address not on 16 bytes). One
    /// dynamic slot per address per list, given back with the list's
    /// others. False if no slot could be had or no view heap is bound.
    fn root_srv_table(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        biased: bool,
    ) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root SRV without a bound view heap: the draw is dropped");
            return false;
        };
        // A view that begins early is another view than one that does not
        // (title addresses stay below bit 63).
        let key = (
            std::ptr::from_ref(heap) as usize,
            address.unwrap_or(0) | u64::from(biased) << 63,
        );
        let (index, shadow) = match self.root_srv_slots.get(&key) {
            Some((index, shadow)) => {
                // (As below, through the list's own reference: none taken
                // again.)
                if let Some((a, s)) = address.zip(shadow.as_ref()) {
                    Self::refresh_tail(&mut self.root_tails, list, s, a, root_tails());
                }
                (*index, None)
            }
            None => {
                let shadow = address.and_then(|a| crate::shadow::find(a, 1).map(|s| (a, s)));
                let Some(index) = host.dynamic(1).or_else(|| crate::host::wait_for_slots(|| host.dynamic(1))) else {
                    return false;
                };
                self.dynamic.push((key.0, host.id(), index, 1));
                Self::slots_taken(&mut self.slots_since, &mut self.slots_held, self.slots_stage, 1);
                crate::host::slot_stats::root_view();
                self.root_srv_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                match &shadow {
                    Some((a, s)) => {
                        // SAFETY: a live buffer.
                        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                        let offset = s.gpu(*a) - base;
                        if biased {
                            // From the 16 bytes below; the shader adds the
                            // rest (`victory_shader::emit::USER_VIEW_BIAS`).
                            let bias = offset & 15;
                            host.raw_at(index, &s.buffer, offset - bias, s.left(*a) + bias);
                        } else if offset.is_multiple_of(16) {
                            host.raw_at(index, &s.buffer, offset, s.left(*a));
                        } else {
                            // Raw views start on 16 bytes; one from the
                            // aligned start would shift every read.
                            once!(
                                address = format_args!("{a:#x}"),
                                "a root SRV not on 16 bytes reads zeros"
                            );
                            host.null_raw_at(index);
                        }
                    }
                    None => host.null_raw_at(index),
                }
                (index, shadow)
            }
        };
        // As for root descriptors (`root_view`): all that is left of the
        // buffer is brought up to date. The first 1 MiB only left what lay
        // past it stale (most mesh vertex streams reach further).
        if let Some((a, s)) = &shadow {
            Self::refresh_tail(&mut self.root_tails, list, s, *a, root_tails());
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// Brings a host copy up to date from `address` to its end for a root
    /// SRV table; if `less` ([`root_tails`]), less what an earlier tail of
    /// the list since its last title write already asked for (`tails`, the
    /// list's `root_tails`). (By field, for callers that hold other fields
    /// of the list.)
    fn refresh_tail(
        tails: &mut std::collections::HashMap<usize, (u64, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
        list: &HostList,
        s: &std::sync::Arc<crate::shadow::Shadow>,
        address: u64,
        less: bool,
    ) {
        let left = s.left(address);
        if !less {
            s.refresh(list, address, left);
            return;
        }
        let (copy, epoch) = (std::sync::Arc::as_ptr(s) as usize, list.epoch());
        let low = match tails.get(&copy) {
            Some(&(e, low)) if e == epoch => low,
            _ => u64::MAX,
        };
        let len = left.min(low.saturating_sub(address));
        #[cfg(feature = "diagnostics")]
        {
            crate::copystat::add(crate::copystat::C::RootTailAsked, left);
            crate::copystat::add(crate::copystat::C::RootTailCovered, left - len);
        }
        if len > 0 {
            s.refresh(list, address, len);
            tails.insert(copy, (epoch, address));
        }
    }

    /// [`root_view`], or what it gave for the same view earlier in the list
    /// when nothing it looks at has moved since (`root_views`). Draws mostly
    /// bind the root views the draw before bound. The list's epoch moves
    /// whenever it forgets what it brought up to date (a title write
    /// recorded, its reset), so the refresh left out here is one the list
    /// still holds.
    fn root_view(&mut self, list: &HostList, address: u64, srv: bool) -> Option<u64> {
        if !root_same() {
            return root_view(list, address, srv);
        }
        self.root_view_again(list, address, srv)
    }

    /// [`State::root_view`] with `VICTORY_ROOT_SAME=1`.
    fn root_view_again(&mut self, list: &HostList, address: u64, srv: bool) -> Option<u64> {
        let key = (address, u64::from(srv));
        let at = (list.epoch(), crate::shadow::changes());
        if let Some(&(epoch, changes, gpu, _len)) = self.root_views.get(&key)
            && (epoch, changes) == at
        {
            #[cfg(feature = "diagnostics")]
            {
                crate::copystat::add(crate::copystat::C::RootSameHit, 1);
                crate::book::root(gpu, _len);
            }
            return Some(gpu);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::RootSameMiss, 1);
        let (gpu, len) = root_view_len(list, address, srv)?;
        if let Some(len) = len {
            self.root_views.insert(key, (at.0, at.1, gpu, len));
        }
        Some(gpu)
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Stride buffers have aligned GPU addresses. Tag the list key so it
        // is distinct from aligned guest resource pointers.
        if !list.first_use(gpu as usize | 1) {
            return Some(gpu);
        }
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame (2026-11-24, run 11).
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        let frame = crate::frame::current();
        if host.buffer_frame.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        let mut stage = crate::timeline::span("the heap pass: begun, or done here");
        if crate::host::aside::on() {
            let at = std::ptr::from_ref(heap) as usize;
            list.refreshes_coming(move || {
                crate::descriptor::with_heap(at, |heap| {
                    // The list retains the original stride buffer. A newly
                    // allocated heap at the same CPU address has another one.
                    heap.host().filter(|h| h.strides_gpu() == Some(gpu)).map(|h| heap_buffer_pass(heap, h, frame))
                })
                    .flatten()
                    .unwrap_or_default()
            });
        } else {
            for (shadow, from, to) in heap_buffer_pass(heap, host, frame) {
                shadow.refresh(list, from, to - from);
            }
        }
        #[cfg(feature = "diagnostics")]
        let refreshed = std::time::Instant::now();
        stage.next("the heap pass: textures");
        let _ = self.heap_textures(list, heap, host, None);
        stage.end();
        #[cfg(feature = "diagnostics")]
        HEAP_SPLIT[2].fetch_add(refreshed.elapsed().as_nanos() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        Some(gpu)
    }

    /// Hardware ray tracing: the title address of the acceleration
    /// structure behind top-level slot `slot` of translated program
    /// `shader`, as the title's state on this list says it now. `None`:
    /// not known (no such entry, the table or the constants it is found
    /// through not set, or no structure view at the place); the empty top
    /// level is bound then and every ray misses.
    ///
    /// The translation names the title's descriptor
    /// (`HostShader::top_levels`): its index in the view heap comes out of
    /// the program's own arithmetic over the user data
    /// (`TopLevelView::heap_index`), and the descriptor there, a view of
    /// dimension `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE`,
    /// holds the structure's address in its words 4 and 5. Upstream reads
    /// the same two words where it writes its own view into the host heap
    /// (`native_tlas`, foxhound PR #40).
    fn top_level_named(&self, top_levels: &[victory_shader::emit::TopLevelView], slot: u8, compute: bool) -> Option<u64> {
        const STRUCTURE: u32 = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
        let view = top_levels.iter().find(|v| v.slot == slot)?;
        let roots = self.roots_ref(compute);
        // The heap the descriptor lies in: the table's, or the bound view heap.
        let heap = match view.table_slot {
            Some(table) => match roots.get(usize::from(table)) {
                Some(&Root::Table(handle)) => self.heap_of(handle)?,
                _ => return None,
            },
            None => self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers())?,
        };
        let index = view.heap_index(
            |table| match roots.get(usize::from(table)) {
                Some(&Root::Table(handle)) => Some(handle.checked_sub(heap.start)? as u32),
                _ => None,
            },
            |constants, dword| match roots.get(usize::from(constants)) {
                Some(Root::Constants(c)) => c.get(dword as usize).copied(),
                _ => None,
            },
        )?;
        let handle = heap.start + u64::from(index) * 32;
        // (inside the heap, or nothing is read)
        heap.index(handle)?;
        match crate::descriptor::view(handle)? {
            crate::descriptor::View::Shader(0, Some(d)) if d[1] == STRUCTURE => Some(u64::from(d[4]) | u64::from(d[5]) << 32),
            _ => None,
        }
    }

    /// The GPU address of the bound view heap's stride/kind table without
    /// running the bindless heap buffer/texture sweep (for shaders that only
    /// inspect descriptors already mirrored via their descriptor tables).
    fn heap_strides(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Tag bit 1 (distinct from `heap_buffers`'s `| 1` and aligned guest pointers).
        if list.first_use(gpu as usize | 2)
            && let Some(buffer) = host.strides_buffer()
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// Ensures textures claimed by background copy-queue uploads
    /// (`VICTORY_UPLOAD_AHEAD=1`) or deferred behind the `neutral()` gray
    /// stand-in (`VICTORY_SHOW_AFTER=1` / `shows_other`) have finished
    /// uploading and flipped to their real descriptors before a one-shot
    /// decoration bake draw samples them.
    fn flush_for_bake(
        &self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) {
        static RESCUED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
        let drained = crate::texture::ahead::drain();
        let mut settled = false;
        let mut flipped = 0usize;
        for _ in 0..4 {
            let need_settle = host.needs_gpu_settle_for_bake();
            if need_settle {
                settled = true;
                crate::host::settle_for_fence();
            }
            flipped += host.texture_views_remade();
            flipped += host.texture_slots_flip();
            if !need_settle || !host.needs_gpu_settle_for_bake() {
                break;
            }
        }
        let pending = host.take_pending_list_flips();
        let mut promoted = 0usize;
        if !pending.is_empty() {
            let this_list = (std::ptr::from_ref(list) as usize, list.epoch());
            let sampled = UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            };
            for item in pending {
                let (origin, index, handle, key) = (item.origin, item.index(), item.handle(), item.key());
                if !host.slot_still_at(handle, key) {
                    continue;
                }
                let Some(view) = crate::descriptor::view(handle) else {
                    continue;
                };
                if let View::Placed(_, resource, desc) = &view {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                    if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                        host.restore_pending_list_flip(item);
                        continue;
                    }
                }
                if sync.is_some() || origin != this_list {
                    let placed = crate::descriptor::host::placed_texture(&view);
                    if let Some(&View::Shader(resource, _)) = placed.as_ref().or(Some(&view)) {
                        let resource = resource as This;
                        // (The card has no memory for it now: asked again,
                        // VIctory-NVIDIA PR #2349.)
                        let Ok(texture) = crate::resource::host_resource_for_upload(resource) else {
                            host.restore_pending_list_flip(item);
                            continue;
                        };
                        let title_fills = texture.is_some_and(crate::texture::title_written);
                        let first = match (&placed, &view) {
                            (Some(_), View::Placed(_, _, desc)) => crate::resource::first_mip(desc),
                            _ => 0,
                        };
                        if let (Some(sync), Some(copy)) = (sync.as_deref_mut(), crate::resource::host_copy(resource)) {
                            sync.keep.push(copy);
                        }
                        if title_fills
                            && !crate::texture::ahead::there(resource)
                            && (sync.is_some() || !crate::texture::unchanged(resource, first))
                        {
                            let was_staged = crate::texture::is_staged(resource);
                            let _ = crate::residency::take_staging_deferred();
                            readable(list, sampled.kind, &view);
                            let failed = crate::residency::take_staging_deferred() || crate::residency::upload_refused();
                            if !was_staged {
                                crate::texture::unstage(resource);
                            }
                            if failed {
                                host.restore_pending_list_flip(item);
                                continue;
                            }
                        }
                    }
                }
                if let Some(sync) = sync.as_deref_mut() {
                    sync.publish.push((index, handle, key));
                } else {
                    let _ = host.mirror(index, handle, true);
                }
                promoted += 1;
            }
        }
        if drained > 0 || settled || flipped > 0 || promoted > 0 {
            let n = RESCUED[0].fetch_add(1, Ordering::Relaxed) + 1;
            let all_drained = RESCUED[1].fetch_add(drained as u64, Ordering::Relaxed) + drained as u64;
            let all_flipped = RESCUED[2].fetch_add(flipped as u64, Ordering::Relaxed) + flipped as u64;
            let all_promoted = RESCUED[3].fetch_add(promoted as u64, Ordering::Relaxed) + promoted as u64;
            if n.is_power_of_two() {
                tracing::info!(
                    frame = crate::frame::current(),
                    flushes = n,
                    drained_ahead = all_drained,
                    flipped = all_flipped,
                    promoted_from_lists = all_promoted,
                    settled,
                    "flushed deferred texture stand-ins before decoration bake"
                );
            }
        }
    }

    /// Whether a graphics draw is a one-shot texture compositor / decoration
    /// bake whose bindless texture inputs must be flushed and up to date
    /// before recording the draw. Matches known bake pixel/geometry shaders
    /// and structurally detects depth-less 4+ MRT square atlas bakes
    /// (`>= 512x512`) so unseen NPC/head/clothing shader permutations never
    /// bake `neutral()` or `null` stand-ins into permanent ped textures.
    fn is_bake_draw(&self, p: &HostPipeline) -> bool {
        if p.stages.iter().any(|s| bake_shader(&s.shader)) {
            return true;
        }
        self.depth == 0
            && self.targets.len() >= 4
            && self
                .targets
                .first()
                .and_then(|&t| crate::resource::texture_kind(t as This))
                .is_some_and(|(w, h, _)| w >= 512 && w == u64::from(h))
    }

    /// The title slots a draw of the title's bake can pick textures from.
    ///
    /// The bake programs (`PS_BakeDecorations_*`, `PS_DecorationBlend_*`,
    /// from their native code) name no texture in a table: the skin's own
    /// texture is the heap slot at byte 0x20 of the constants at table 1,
    /// and each decoration's textures are slots named in its record of the
    /// structured buffer at table 1 (304 bytes a record), the records from
    /// the one the constants hold at 0x78 to the one at 0x7c. So: every
    /// word of the draw's constants (root and table) and of the records of
    /// its buffers that is the number of a slot holding a texture view. The
    /// records of a buffer are those the constants' words at 0x78 and 0x7c
    /// name when they make a range of a few records inside it; else its
    /// first 64 KiB. A word that is a slot number by chance costs one look
    /// at that texture's memory (and its upload if the card's copy is not
    /// what that memory holds).
    fn bake_sources(&self, p: &HostPipeline, heap: &crate::descriptor::Heap) -> Vec<u32> {
        const MOST_BYTES: u64 = 64 << 10;
        let read = |address: u64, len: u64, words: &mut Vec<u32>| {
            let mut bytes = vec![0u8; (len.min(MOST_BYTES) as usize) & !3];
            if !bytes.is_empty() && crate::host::read_into(address as *const u8, &mut bytes) {
                words.extend(bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])));
            }
        };
        let roots = self.roots_ref(false);
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = roots.get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut words = Vec::new();
        // (Vertex or mesh stage, then the pixel stage: the one that samples.)
        let last = p.stages.len().saturating_sub(1);
        for (i, stage) in p.stages.iter().enumerate() {
            let t = stage.translated();
            // Constants first: they say which records the buffers' are.
            let mut range = None;
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Cbv) {
                let Some(View::Constant(address, size)) = entry(u.slot, u.table_offset_dwords) else {
                    continue;
                };
                let from = words.len();
                read(address, u64::from(size), &mut words);
                range = bake_record_range(&words[from..]).or(range);
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Constants) {
                if let Some(Root::Constants(constants)) = roots.get(usize::from(u.slot)) {
                    words.extend_from_slice(constants);
                }
            }
            // The pixel stage's buffers alone: a mesh stage's are vertices and
            // meshlets, whose small integers would name slots by the hundred.
            if i != last {
                continue;
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Srv) {
                let Some((address, len)) = entry(u.slot, u.table_offset_dwords)
                    .as_ref()
                    .and_then(crate::descriptor::host::buffer_range)
                else {
                    continue;
                };
                let stride = u64::from(u.stride);
                match range {
                    Some((first, end)) if stride > 0 && u64::from(end) * stride <= len => {
                        let at = u64::from(first) * stride;
                        read(address + at, u64::from(end - first) * stride, &mut words);
                    }
                    _ => read(address, len, &mut words),
                }
            }
        }
        // (Not a null view: slot 1 and others hold views of no resource,
        // which small numbers among the words name all the time; they were
        // the "failed" sources of the first runs, 588 of 3,720.)
        bake_candidates(words, |w| {
            heap.handle(w).and_then(crate::descriptor::view).as_ref().is_some_and(|view| {
                crate::descriptor::host::is_texture_view(view) && !matches!(view, View::Shader(0, _))
            })
        })
    }

    /// Before a draw of the title's bake: every slot it can pick a texture
    /// from ([`State::bake_sources`]) shows that texture as title memory
    /// holds it now, whatever the pass over the queue got to. That pass
    /// serves due slots newest write first within a budget, refuses new
    /// host copies while the card has no room (and holds such slots back
    /// for about four seconds), and does not look at a slot it served
    /// before unless something told of a change: a bake that ran with one
    /// of its sources missed baked that slot's stand-in (another texture of
    /// the same kind, `VICTORY_KEEP_SHOWN`) or the texture's old bytes, for
    /// good. Here, a source whose host slot is not made from its present
    /// view, or whose host copy was not filled from the bytes its memory
    /// holds now (`crate::texture::unchanged`), is uploaded on `list` (the
    /// bake's own, run before the bake) whatever the card's room and the
    /// pass's budget, and published with the others in `sync`. Returns
    /// the counts for the line ([`BAKE_SOURCES`]). `VICTORY_BAKE_SOURCES=0`:
    /// not done (only the pass, as before).
    fn bring_bake_sources(
        &self,
        list: &HostList,
        p: &HostPipeline,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        sync: &mut BakeSync,
    ) -> Option<[u64; BAKE_SOURCE_COUNTS]> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_SOURCES").is_none_or(|v| v != "0")) {
            return None;
        }
        let mut n = [0u64; BAKE_SOURCE_COUNTS];
        n[0] = 1;
        for index in self.bake_sources(p, heap) {
            let Some(handle) = heap.handle(index) else {
                #[cfg(feature = "diagnostics")]
                bake_note(index, 0, 0, None, "no-handle");
                continue;
            };
            let Some((view, key)) = host.prepare_texture_slot(index, handle) else {
                #[cfg(feature = "diagnostics")]
                bake_note(index, handle, 0, None, "no-record");
                continue;
            };
            n[1] += 1;
            let placed = crate::descriptor::host::placed_texture(&view);
            let resource = match placed.as_ref().or(Some(&view)) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => {
                    // (A placed view whose texture could not be made, as
                    // one at address 0: counted as a source and as nothing
                    // else, so the counts of the line do not add up; two
                    // draws of run 44. The bake reads what the slot shows.)
                    #[cfg(feature = "diagnostics")]
                    bake_note(index, handle, key, Some(&view), "no-texture");
                    continue;
                }
            };
            // (What was found of it, for the line of `bake_log`.)
            #[cfg(feature = "diagnostics")]
            let note = |class: &'static str| bake_note(index, handle, key, Some(&view), class);
            let mut first = 0;
            if let View::Placed(false, desc_words, desc) = &view {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                first = crate::resource::first_mip(desc);
                let len = crate::resource::placed_bytes_from(desc_words, first).unwrap_or(1);
                if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                    // Not there (yet): what the console reads there is no
                    // texture either.
                    n[6] += 1;
                    #[cfg(feature = "diagnostics")]
                    note("not-mapped");
                    continue;
                }
            }
            let shown = host.texture_slot_made_from(index, handle);
            let had_copy = crate::resource::made_copy(resource).is_some();
            let Some(texture) = crate::resource::host_resource(resource) else {
                // The host refused it (its creation failed).
                n[8] += 1;
                bake_source_failed(index, &view, "the host has no copy of it (refused)");
                #[cfg(feature = "diagnostics")]
                note("failed-no-copy");
                continue;
            };
            // A view placed in the memory of a texture the host writes, in
            // another format (`crate::resource::alias_of`): `readable`
            // copies that texture's texels into it on the host, no upload.
            // (Lighting tables read as R9G9B9E5: 6 to 13 sources a run were
            // counted as failed for want of an upload.)
            if crate::resource::is_aliased(resource) {
                readable(list, ResourceType::Srv, &view);
                n[if shown { 2 } else { 5 }] += 1;
                if !shown {
                    sync.publish.push((index, handle, key));
                }
                #[cfg(feature = "diagnostics")]
                note(if shown { "alias-shown" } else { "alias-published" });
                continue;
            }
            if !crate::texture::title_written(texture) || crate::texture::host_wrote(resource as usize) {
                // A texture the host renders to, writes or copied into: its
                // contents are the host's own; the slot only has to show it.
                if shown {
                    n[2] += 1;
                } else {
                    n[5] += 1;
                    sync.publish.push((index, handle, key));
                }
                #[cfg(feature = "diagnostics")]
                note(if shown { "host-shown" } else { "host-published" });
                continue;
            }
            if shown && crate::texture::unchanged(resource, first) {
                n[2] += 1;
                #[cfg(feature = "diagnostics")]
                note("current");
                continue;
            }
            // Why it is not what the bake must read: the slot shows
            // another view; the texture has no host copy yet; its host copy
            // holds other bytes than its memory now.
            n[if !shown { 3 } else if !had_copy { 4 } else { 7 }] += 1;
            #[cfg(feature = "diagnostics")]
            let why_stale = if !shown { "another-view" } else if !had_copy { "no-copy" } else { "other-bytes" };
            // The pass recorded its upload on this list already (with
            // `BAKING`: read exactly at submission): nothing more to do.
            if crate::texture::upload_listed(list, resource, first) {
                sync.publish.push((index, handle, key));
                #[cfg(feature = "diagnostics")]
                note(match why_stale {
                    "another-view" => "another-view,listed",
                    "no-copy" => "no-copy,listed",
                    _ => "other-bytes,listed",
                });
                continue;
            }
            let was_staged = crate::texture::is_staged(resource);
            let _ = crate::residency::take_staging_deferred();
            crate::texture::UPLOAD_STAGED.set(false);
            readable(list, ResourceType::Srv, &view);
            let why = if crate::residency::take_staging_deferred() {
                Some("its staging buffer was deferred")
            } else if crate::residency::upload_refused() {
                Some("uploads are refused for a moment after the host ran out of memory")
            } else if !crate::texture::UPLOAD_STAGED.get() {
                Some("no upload was recorded (no console layout, an XOR mode, or no staging buffer)")
            } else {
                None
            };
            if !was_staged {
                crate::texture::unstage(resource);
            }
            if let Some(why) = why {
                n[8] += 1;
                bake_source_failed(index, &view, why);
                #[cfg(feature = "diagnostics")]
                note("failed-upload");
                continue;
            }
            if let Some(copy) = crate::resource::host_copy(resource) {
                sync.keep.push(copy);
            }
            sync.publish.push((index, handle, key));
            #[cfg(feature = "diagnostics")]
            note(why_stale);
        }
        Some(n)
    }

    /// Runs the pass that uploads textures picked by index
    /// ([`State::heap_textures`]) where nothing has asked for it yet
    /// ([`early_budgets`]): once a frame for a few milliseconds, at the
    /// frame's first draw with a view heap set, and with a larger budget
    /// of its own before every draw whose pixel shader is one of the
    /// title's bake programs. For decoration bakes, uploads run synchronously
    /// on a dedicated internal command list and descriptors are published only
    /// after the GPU copy finishes so concurrent `VICTORY_THIN=1` lists can
    /// never submit a bake draw ahead of its texture uploads.
    fn early_textures(&self, list: &HostList, p: &HostPipeline, compute: bool) {
        let (early_ms, bake_ms) = early_budgets();
        if compute || (early_ms == 0 && bake_ms == 0) {
            return;
        }
        let is_bake = bake_ms > 0 && self.is_bake_draw(p);
        if is_bake {
            // (For the line of `VICTORY_THIN_BAKE`: who translates it.)
            crate::list::thin::bake_drawn();
        }
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        // The milliseconds this frame's bake draws have taken so far: a
        // frame has several, and together they get `bake_ms`.
        static BAKED_MS: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        let first = FRAME.swap(frame, Ordering::Relaxed) != frame;
        if first {
            BAKED_MS.store(0, Ordering::Relaxed);
        }
        if !is_bake && !(first && early_ms > 0) {
            return;
        }
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return;
        };
        let Some(host) = heap.host() else {
            return;
        };
        if is_bake {
            let began = std::time::Instant::now();
            let mut bake_slot = BAKE_UPLOAD.lock().unwrap_or_else(|e| e.into_inner());
            let gpu = crate::host::host();
            if bake_slot.is_none()
                && let Some(gpu) = gpu
            {
                match gpu.new_list() {
                    Ok(upload_list) => *bake_slot = Some(BakeList(upload_list)),
                    Err(e) => tracing::warn!(error = %e, "no host list for synchronous bake uploads"),
                }
            }
            let exact = bake_exact();
            if let (Some(gpu), Some(BakeList(bake_list))) = (gpu, bake_slot.as_ref()) {
                let mut sync = BakeSync { publish: Vec::new(), keep: Vec::new() };
                // `VICTORY_BAKE_SETTLE=1`: the flights in the air settled
                // first. With placed reads a submission no longer waits for
                // them, and `bake_sources` reads the title's constants and
                // records on the CPU, which flights still in the air may be
                // writing (upstream: colour noise on skin, like static).
                if bake_settle() {
                    crate::host::settle_for_fence();
                }
                crate::texture::BAKING.set(exact);
                self.flush_for_bake(bake_list, host, Some(&mut sync));
                let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
                let run_pass = left > 0
                    && (first
                        || !exact
                        || {
                            let (writes, noted) = host.texture_news();
                            noted || BAKE_SERVED.load(Ordering::Relaxed) != writes + 1
                        });
                let mut served = false;
                if run_pass {
                    let n = EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_power_of_two() {
                        let [slots, due, ..] = HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Ordering::Relaxed));
                        tracing::info!(
                            frame,
                            bakes = n,
                            queued_at_the_last_pass = slots,
                            due_at_the_last_pass = due,
                            uploaded_so_far = HEAP_TEXTURES.load(Ordering::Relaxed),
                            "a draw of the title's decoration bake: textures picked by index are uploaded synchronously first (VICTORY_BAKE_TEXTURES_MS=0: not)"
                        );
                    }
                    BAKE_SERVED.store(0, Ordering::Relaxed);
                    PASS_BUDGET.set(Some((left, 2 << 30, true)));
                    served = self.heap_textures(bake_list, heap, host, Some(&mut sync));
                    PASS_BUDGET.set(None);
                }
                // Whatever the pass got to: the slots this very draw picks
                // from are what title memory holds (still uploading with
                // `BAKING`, on the bake's own list).
                #[cfg(feature = "diagnostics")]
                {
                    static CAP: crate::linecap::LineCap = crate::linecap::LineCap::new(600, 20, 1000);
                    let wanted = bake_log() && CAP.take(crate::host::now_ms());
                    BAKE_NOTES.set(wanted.then(Vec::new));
                }
                if let Some(n) = self.bring_bake_sources(bake_list, p, heap, host, &mut sync) {
                    note_bake_sources(frame, n);
                }
                crate::texture::BAKING.set(false);
                #[cfg(feature = "diagnostics")]
                let (uploads_ran, published) = (bake_list.has_recorded_work(), sync.publish.len());
                if bake_list.has_recorded_work() {
                    bake_list.close();
                    gpu.execute_sync_internal(bake_list);
                    bake_list.reset();
                } else if !sync.publish.is_empty() {
                    crate::host::settle_for_fence();
                }
                for (index, handle, key) in sync.publish {
                    let _ = host.publish_uploaded_slot(index, handle, key);
                }
                host.texture_views_remade();
                host.texture_slots_flip();
                // What each source is on the card now, and what its slot
                // shows: the draw is recorded next (`VICTORY_BAKE_LOG`).
                #[cfg(feature = "diagnostics")]
                bake_line(
                    frame,
                    p.stages.last().map_or("", |s| s.shader.hash.as_str()),
                    self.targets.len(),
                    self.targets.first().and_then(|&t| crate::resource::texture_kind(t as This)),
                    self.viewports.first().map(|v| [v.TopLeftX, v.TopLeftY, v.Width, v.Height]),
                    (uploads_ran, published),
                    host,
                );
                drop(sync.keep);
                if run_pass && served && exact {
                    BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
                }
                BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                return;
            }
            // Fallback when no host GPU list can be created (e.g. headless tests).
            crate::texture::BAKING.set(exact);
            self.flush_for_bake(list, host, None);
            crate::texture::BAKING.set(false);
            let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
            if left == 0 {
                return;
            }
            if !first && exact {
                let (writes, noted) = host.texture_news();
                if !noted && BAKE_SERVED.load(Ordering::Relaxed) == writes + 1 {
                    return;
                }
            }
            EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed);
            PASS_BUDGET.set(Some((left, 2 << 30, true)));
            crate::texture::BAKING.set(exact);
            let _ = self.heap_textures(list, heap, host, None);
            crate::texture::BAKING.set(false);
            PASS_BUDGET.set(None);
            BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
            return;
        }
        let budget = if first && early_ms > 0 {
            (early_ms, 64 << 20)
        } else {
            return;
        };
        EARLY_TEXTURE_PASSES[0].fetch_add(1, Ordering::Relaxed);
        PASS_BUDGET.set(Some((budget.0, budget.1, false)));
        let _ = self.heap_textures(list, heap, host, None);
        PASS_BUDGET.set(None);
    }

    /// The queue's side of the card accounting line
    /// (`crate::resource::card_accounting`, which says what the line
    /// holds): the slots that are due, by what their texture has on the
    /// card. Off unless `VICTORY_CARD_ACCOUNTING=1`; then at the first pass
    /// that finds the card without room, and every five seconds after it.
    /// Nothing is made, uploaded or counted as used here. For 18,000 due
    /// slots: 18,000 looks at a title slot and at the texture it views, a
    /// lock each, some milliseconds of the thread that records the frame.
    fn card_accounting(
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
        room: bool,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ACCOUNTING").is_some_and(|v| v == "1")) {
            return;
        }
        // When the next line is due (0: none yet, the card has had room).
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms().max(1);
        let next = NEXT.load(Ordering::Relaxed);
        // (With levels on demand the card may never be without room: the
        // lines then start with the first texture made that way.)
        let by_level = crate::tiles::STATS[4].load(Ordering::Relaxed) > 0;
        let due_now = if next == 0 { !room || by_level } else { now >= next };
        if !due_now || NEXT.compare_exchange(next, now + 5000, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        // Due slots; of them uploaded before; of them viewing nothing the
        // title fills; and the textures (each once) whose host copy is
        // alive, with their bytes on the card.
        let mut due = [0u64; 5];
        // Textures (each once) that never had a host copy, and ones whose
        // host copy was let go: where their memory is, and its bytes.
        let (mut never, mut gone) = (Vec::new(), Vec::new());
        let mut seen = std::collections::BTreeSet::new();
        for (index, uploaded) in host.texture_slots_all_due(frame) {
            due[0] += 1;
            due[1] += u64::from(uploaded);
            let state = match heap.handle(index).and_then(crate::descriptor::view) {
                Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    match crate::resource::placed_known(address, &resource) {
                        Some(texture) => crate::resource::copy_state(texture),
                        // No title texture was made for it: the pass never
                        // got as far as making one.
                        None => Some((0, crate::resource::placed_bytes(&resource).unwrap_or(0), address)),
                    }
                }
                Some(View::Shader(object, _)) if crate::resource::title_fills(object as This) => {
                    crate::resource::copy_state(object as This)
                }
                _ => None,
            };
            let Some((state, bytes, memory)) = state else {
                due[2] += 1;
                continue;
            };
            if !seen.insert(memory) {
                continue;
            }
            match state {
                2 => {
                    due[3] += 1;
                    due[4] += bytes;
                }
                1 => gone.push((memory, bytes)),
                _ => never.push((memory, bytes)),
            }
        }
        crate::resource::card_accounting(room, due, never, gone);
    }

    /// The texture side of [`State::heap_buffers`]: textures the title fills
    /// itself (streamed pages, layout-library copies) whose views sit in the
    /// view heap are created (placed textures have no host texture until
    /// something reads them) and uploaded, as a table read would do, for
    /// shaders that pick them by a computed index. Within a budget of bytes
    /// per frame and in all; the rest waits for later lists and frames.
    /// The most recently written slots first (`TextureQueue::due`); slots
    /// draws read through tables are not in the queue.
    /// shortcut: uploaded once, and again only when the title rewrites the
    /// slot. A placed texture not all mapped yet is uploaded with what is
    /// there and looked at again (1, 2, 4, ... frames later, at most about
    /// a second): uploaded again when more of it is mapped. Pages mapped
    /// in place of others, and contents changed with no descriptor write,
    /// are missed (hook the page-mapping events for those).
    /// `VICTORY_HEAP_TEXTURES=0` turns it off.
    fn heap_textures(
        &self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_TEXTURES").is_none_or(|v| v != "0")) {
            return true;
        }
        /// Marks this thread as the pass's while it runs
        /// (`crate::descriptor::IN_TEXTURE_PASS`).
        struct InPass(bool);
        impl Drop for InPass {
            fn drop(&mut self) {
                crate::descriptor::IN_TEXTURE_PASS.set(self.0);
            }
        }
        let _in_pass = InPass(crate::descriptor::IN_TEXTURE_PASS.replace(true));
        let entered = std::time::Instant::now();
        let memory = crate::host::host().and_then(|h| h.video_memory());
        // `VICTORY_TEXTURE_STAGE_MB` sets it: a backlog of tens of thousands of
        // textures (a scene's first minutes) then drains in fewer frames.
        static PER_FRAME_MB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let asked = *PER_FRAME_MB.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok())
        });
        let per_frame = match asked {
            Some(mb) => mb << 20,
            None => {
                let base = staging_budget_per_frame(memory.map(|[budget, ..]| budget));
                if crate::residency::limited_host_ram() {
                    base.min(128 << 20)
                } else {
                    base
                }
            }
        };
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static SPENT: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Ordering::Relaxed) != frame {
            SPENT.store(0, Ordering::Relaxed);
        }
        // No more of them are made while the card has no room
        // (`resource::room`): by what is alive now, not by what was ever
        // staged (4 GB in all, after which later textures stayed empty for
        // the run). The ones nothing names any more are let go, which
        // makes room again: so the slots are still looked at (the pass
        // returned here, and a slot whose texture had been streamed out
        // kept its host copy for as long as the card was full).
        let mut room = crate::resource::room(memory);
        // Bytes uploaded by this pass since the card was last asked
        // whether it has room: asked again every 32 MiB (a pass may upload
        // 192 MB and more, and one asking a pass let the queue run some
        // 400 MB past its line while the world loaded: run 193).
        let mut since_asked = 0u64;
        if !room {
            HEAP_TEXTURES_FULL.fetch_add(1, Ordering::Relaxed);
            once!("textures picked by index: the card has no room for more; they wait");
        }
        let mut refused = 0;
        let baking = crate::texture::BAKING.get();
        before(0, || {
            // Room again: the slots held back while the card was full are
            // due now (`full_card_pass`).
            if room {
                host.texture_slots_room(frame);
            }
            // Slots whose texture's memory the runtime mapped, unmapped or
            // wrote since the last pass are due again.
            host.texture_slots_remapped(frame);
            if baking {
                host.texture_slots_bake_written(frame);
            }
            host.texture_slots_short(frame);
        });
        before(1, || {
            // The slots of textures whose first level with memory (levels
            // on demand), or whose host copy for one with more levels,
            // changed since the last pass are made again from it; those
            // whose new view's upload has run are made from that.
            host.texture_views_remade();
            host.texture_slots_flip();
        });
        // And with room, the textures whose upload left a held level
        // without the card's memory are uploaded again.
        if room {
            before(0, || host.texture_slots_waiting(frame));
        }
        let required = PASS_BUDGET.get().is_some_and(|(_, _, bake)| bake);
        // (And what the queue knew of each, `known`: see `Tells`.)
        let (mut due, mut known, census) =
            before(2, || host.texture_slots_due_known(frame, if baking { 1 << 16 } else { 4096 }));
        // (Those that are due later after all that are due.)
        let on_time = due.len();
        if baking {
            before(2, || {
                let taken: std::collections::HashSet<u32> = due.iter().map(|&(index, _)| index).collect();
                static AHEAD: AtomicU64 = AtomicU64::new(u64::MAX);
                let again = AHEAD.swap(frame, Ordering::Relaxed) == frame;
                let (ahead, ahead_known, _) = host.texture_slots_due_known(frame + BAKE_AHEAD[usize::from(again)], 1 << 16);
                for (slot, knew) in ahead.into_iter().zip(ahead_known) {
                    if !taken.contains(&slot.0) {
                        due.push(slot);
                        known.push(knew);
                    }
                }
            });
        }
        HEAP_TEXTURES_WAITING.store(census[0], Ordering::Relaxed);
        for (count, now) in HEAP_TEXTURES_QUEUE.iter().zip(census) {
            count.store(now, Ordering::Relaxed);
        }
        // Where the card's memory is, and what the due slots would need
        // (`VICTORY_CARD_ACCOUNTING=1`; a line when the card first has no
        // room, and every five seconds after it).
        Self::card_accounting(heap, host, frame, room);
        // Slots that wait for their memory or were uploaded in part for
        // long: what they are (every 30 s; diagnostics builds).
        #[cfg(feature = "diagnostics")]
        stuck_slots_line(heap, host, frame);
        // Slots left on the neutral texture for long (every 5 s while
        // there are some; diagnostics builds).
        #[cfg(feature = "diagnostics")]
        neutral_line(heap, host, frame);
        #[cfg(feature = "diagnostics")]
        other_record_line(heap, host, frame);
        // The frames in about four seconds, between 16 and 256: how long a
        // slot with nothing to upload waits at most for its next look. In
        // frames alone it was 120: four minutes at the opening cutscene's
        // half a frame per second, while the title streams by the clock.
        // (About a second before the runtime told of the memory it maps:
        // the looks are now only for what that does not tell.)
        static PASSED: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let took = now.saturating_sub(PASSED.swap(now, Ordering::Relaxed)).max(1);
        let most = (4000 / took).clamp(16, 256);
        // What a table entry of a texture a shader samples says.
        let sampled = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        };
        // Also within a time per pass: the pass runs on a thread that
        // records the frame, and making and staging 192 MB of textures took
        // 1.6-2.2 s of each of the world's first twenty frames (run 20).
        // The rest waits for the next frames, as it does past the bytes.
        static SPAN_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let span = std::time::Duration::from_millis(*SPAN_MS.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250)
        }));
        // A backlog (a scene's first minutes: 22,000 slots due, 2-3 minutes of black
        // surfaces at 192 MB a frame) gets three times the bytes and the time until it
        // drains; `VICTORY_TEXTURE_CATCHUP=0` keeps the plain budget.
        static CATCHUP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let catchup = *CATCHUP.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_CATCHUP").is_none_or(|v| v != "0"));
        let (per_frame, span) = if catchup && on_time >= 1024 { (per_frame * 3, span * 3) } else { (per_frame, span) };
        // `VICTORY_TEXSPK_CAP_SCALE=1` (off by default; follows
        // `VICTORY_HOT_AB`): the frame's cap below grows with the card and
        // with the backlog too ([`texspk_cap_ms`]). Without it a backlog's
        // three times the span is cut back to the calm frame's cap.
        let cap_scale = crate::asked_for!("VICTORY_TEXSPK_CAP_SCALE").then(|| {
            let pressured = crate::residency::pressured();
            (memory.map(|[budget, ..]| budget), room, pressured, catchup && on_time >= 1024 && room && !pressured)
        });
        // A run made early (`State::early_textures`) has a budget of its
        // own: its bytes on top of what the frame has spent so far.
        // (Not `most`: that is the longest wait between looks, used below.)
        let (span, bytes_at_most) = match PASS_BUDGET.get() {
            Some((ms, bytes, _)) => {
                (std::time::Duration::from_millis(ms), SPENT.load(Ordering::Relaxed).saturating_add(bytes))
            }
            None => (span, per_frame),
        };
        // Apply the shared frame ceiling after early-pass and catch-up budgets.
        // A bake samples its inputs immediately and cannot retry that draw.
        let bytes_at_most = if required || asked.is_some() {
            bytes_at_most
        } else {
            crate::residency::prefetch_limit(
                bytes_at_most,
                crate::residency::pressured(),
                crate::residency::critical_commit(),
                crate::residency::limited_host_ram(),
                crate::texture::live_staging_bytes(),
            )
        };

        // A frame's runs of the pass (its own and the early ones, not those
        // before a bake) within `VICTORY_TEXSPK_PASS_MS` together
        // ([`texspk_pass_ms`]).
        let frame_pass = !required && !baking && sync.is_none();
        let span = match texspk_pass_ms() {
            Some(cap) if frame_pass => {
                if PASS_FRAME.swap(frame, Ordering::Relaxed) != frame {
                    PASS_FRAME_NANOS.store(0, Ordering::Relaxed);
                }
                let cap = match cap_scale {
                    Some((budget, room, pressured, catching_up)) => {
                        texspk_cap_ms(cap, budget, room, pressured, catching_up)
                    }
                    None => cap,
                };
                pass_span_left(span, cap, PASS_FRAME_NANOS.load(Ordering::Relaxed))
            }
            _ => span,
        };
        let began = std::time::Instant::now();
        HEAP_TEXTURE_REST[7].fetch_add(began.duration_since(entered).as_nanos() as u64, Ordering::Relaxed);
        // The frame's pass, the early one, or the one before a bake.
        let kind = match PASS_BUDGET.get() {
            None => 0,
            Some((_, _, false)) => 1,
            Some((_, _, true)) => 2,
        };
        HEAP_TEXTURE_PASSES[kind].fetch_add(1, Ordering::Relaxed);
        if sync.is_none() {
            BAKE_SERVED.store(0, Ordering::Relaxed);
        }
        let mut served = true;
        let mut tells = Tells { host, told: Vec::with_capacity(Tells::BATCH) };
        use crate::descriptor::host::Told;
        for ((index, write), knew) in due.into_iter().zip(known) {
            let at_time = began.elapsed() > span;
            if at_time || SPENT.load(Ordering::Relaxed) >= bytes_at_most {
                HEAP_TEXTURE_PASSES[if at_time { 6 } else { 7 }].fetch_add(1, Ordering::Relaxed);
                served = false;
                break;
            }
            outcome(slot_outcome::TAKEN);
            // A placed texture whose memory is not mapped (not streamed in
            // yet, or streamed out again: the heap keeps tens of thousands
            // of such views) gets no host texture; looked at again soon (a
            // title writes a texture's view before its pages are mapped,
            // and the pass runs early in a frame). One of which some is
            // mapped (a texture streaming in: its smaller mips lie at the
            // start of its memory and arrive first) is uploaded with what
            // is there, and again when more is. (It was uploaded again
            // every 120 frames, changed or not; and asked by its first
            // page alone, one whose first page is the one missing counted
            // as not there.)
            // A slot uploaded whole is looked at again a few times
            // (`RECHECK_FRAMES`): the title writes a texture's view, and
            // may fill the texture's memory itself only afterwards, with
            // no descriptor write and nothing from the runtime to tell of
            // it. The host copy then kept what the memory held at the
            // first look for the rest of the run. The look reads 48 KiB;
            // only a changed texture is uploaded again. After the table's
            // five looks, one every `VICTORY_HEAP_RECHECK_LONG` frames for as
            // long as the slot shows the texture (`next_look`).
            // `VICTORY_HEAP_RECHECK=0`: uploaded once, as before.
            // One found changed by such a look is looked at in the next frame
            // again: the textures left that change unnoticed are ones the
            // title paints all the time through another view of their pages
            // (all their blocks are shown at other addresses too), and each
            // was shown four frames late, over and over.
            let mut again_in = RECHECK_FRAMES[0];
            // What the queue knew of it when the slots due were taken, while
            // its marks say it holds the write handed out still; else (or with
            // `VICTORY_QUEUE_BATCH=0`) asked now.
            let checked = match knew {
                knew if queue_batch() && host.texture_slot_write(index) == Some(write) => knew,
                _ => rest(0, || host.texture_slot_checked(index)),
            };
            if let Some((at, len, print, looks, uploaded)) = checked {
                let looked = timed(0, || crate::texture::fingerprint(at, len));
                // A look of those past the table's (`next_look`).
                if usize::from(looks) >= RECHECK_FRAMES.len() {
                    HEAP_TEXTURES_LONG_LOOKS[usize::from(looked != print)].fetch_add(1, Ordering::Relaxed);
                }
                if looked == print {
                    HEAP_TEXTURES_RECHECKED[0].fetch_add(1, Ordering::Relaxed);
                    outcome(slot_outcome::UNCHANGED);
                    if hot_recheck()
                        && let Some(wait) = hot_wait(index, at, frame)
                    {
                        HOT_LOOKS[0].fetch_add(1, Ordering::Relaxed);
                        tells.tell(index, write, Told::Recheck(frame + wait, (at, len), print, looks, uploaded));
                        continue;
                    }
                    tells.tell(index, write, match next_look(looks) {
                        Some((wait, next)) => Told::Recheck(frame + wait, (at, len), print, next, uploaded),
                        None => Told::Done(None),
                    });
                    continue;
                }
                if recheck_soon() {
                    again_in = 1;
                }
                if hot_recheck() && hot_changed(index, at, frame) {
                    HOT_LOOKS[0].fetch_add(1, Ordering::Relaxed);
                    HOT_LOOKS[1].fetch_add(1, Ordering::Relaxed);
                    again_in = 1;
                }
                let n = HEAP_TEXTURES_RECHECKED[1].fetch_add(1, Ordering::Relaxed);
                if hot_recheck() && (n + 1).is_multiple_of(250) {
                    tracing::info!(
                        unchanged = HEAP_TEXTURES_RECHECKED[0].load(Ordering::Relaxed),
                        changed = n + 1,
                        hot_looks = HOT_LOOKS[0].load(Ordering::Relaxed),
                        hot_changed = HOT_LOOKS[1].load(Ordering::Relaxed),
                        "looks at uploaded textures picked by index since the start (VICTORY_HOT_RECHECK)"
                    );
                }
                if n < 200 || n.is_multiple_of(1000) {
                    // Whether its pages are the title's at other addresses
                    // too: what is written there is told of there alone.
                    let elsewhere = crate::inplace::shown_elsewhere(at as usize & !0xffff, (at + len) as usize);
                    let first = heap.handle(index).and_then(crate::descriptor::view).map_or(0, |view| match view {
                        View::Placed(false, _, desc) => crate::resource::first_mip(&desc),
                        _ => 0,
                    });
                    tracing::warn!(
                        first_level = first,
                        blocks_shown_elsewhere = elsewhere.len(),
                        slot = index,
                        address = format_args!("{at:#x}"),
                        bytes = len,
                        frames_after_upload = frame.saturating_sub(uploaded),
                        looks,
                        changed = n + 1,
                        "a texture picked by index changed after its upload with nothing to tell of it: uploaded again"
                    );
                }
            }
            let mut partly = None;
            let mut there = None;
            // The view the slot holds now, read once for the looks below, and
            // the key of the record it came from: the upload made from it and
            // the flip that shows it later refer to that record, not to one
            // the title writes to the slot meanwhile (mandy 57ddb4c92).
            let (held, held_key) = match rest(1, || heap.handle(index).and_then(crate::descriptor::host::keyed_view)) {
                Some((view, key)) => (Some(view), Some(key)),
                None => (None, None),
            };
            if let Some(View::Placed(false, resource, desc)) = &held {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let first = crate::resource::first_mip(desc);
                let len = crate::resource::placed_bytes_from(resource, first).unwrap_or(1);
                let mapped = timed(1, || crate::texture::mapped_bytes(address as *const u8, len as usize));
                if mapped == 0 {
                    HEAP_TEXTURES_AWAY.fetch_add(1, Ordering::Relaxed);
                    outcome(slot_outcome::AWAY);
                    away_slot(std::ptr::from_ref(host) as usize, index, true);
                    // Streamed out: what the slot showed is let go.
                    rest(0, || host.texture_slot_gone(index));
                    tells.tell(index, write, Told::Later(frame, most));
                    continue;
                }
                rest(0, || host.texture_slot_here(index));
                there = Some(mapped);
                if mapped < len {
                    if mapped <= rest(0, || host.texture_slot_mapped(index)) {
                        HEAP_TEXTURES_PARTLY[0].fetch_add(1, Ordering::Relaxed);
                        outcome(slot_outcome::NO_MORE);
                        tells.tell(index, write, Told::Later(frame, most));
                        continue;
                    }
                    if !crate::texture::committed(address as *const u8, 1) {
                        HEAP_TEXTURES_PARTLY[2].fetch_add(1, Ordering::Relaxed);
                    }
                    partly = Some(mapped);
                }
            }
            // A texture object the host renders to or writes holds the
            // host's own contents: nothing to bring up to date, and this
            // pass is no use of it (its host copy is made when something
            // uses it, and its slots then: `descriptor::make_waiting`).
            if let Some(View::Shader(object, _)) = held
                && crate::resource::buffer_bytes(object as This).is_none()
                && !crate::resource::title_fills(object as This)
            {
                outcome(slot_outcome::NOTHING);
                HEAP_TEXTURE_NOTHING[0].fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(None));
                continue;
            }
            // From here on a host texture is made: not without room. The
            // slot stays due.
            // Not so a slot already made from this very view: its host
            // texture exists, and uploading it again takes none of the
            // card's memory. It was refused all the same, so a texture the
            // title filled after its first upload kept its empty host copy
            // from the moment the card reached the line, which is the first
            // world frame in eight launches of nine: the same slots were
            // found changed again at every pass and never uploaded (run
            // 179: 33,000 such findings), and the main character's face
            // had its colour only in the launches that entered the world
            // under the line. `VICTORY_REUPLOAD_WHEN_FULL=0`: refused, as
            // before.
            // Nor in a bake's pass with `VICTORY_BAKE_ROOM=1` while the card
            // is under the hard line (`resource::bake_room`; counted, off).
            if !room && !(baking && crate::resource::bake_room(memory)) {
                let has_its_texture = reupload_when_full()
                    && rest(1, || heap.handle(index).is_some_and(|handle| host.texture_slot_made_from(index, handle)));
                if !has_its_texture {
                    refused += 1;
                    outcome(slot_outcome::HELD);
                    if full_card_pass() {
                        // Held back for the frames of about four seconds
                        // (`most`), or until the card has room; the pass
                        // goes on, within a count that bounds one pass.
                        tells.tell(index, write, Told::Held(frame + most));
                        if refused > 1024 {
                            break;
                        }
                    } else if refused > 256 {
                        break;
                    }
                    continue;
                }
                let n = HEAP_TEXTURES_REUPLOADED_FULL.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n.is_multiple_of(500) {
                    tracing::info!(
                        so_far = n,
                        slot = index,
                        "a texture already on the card is brought up to date although the card has no room for new ones"
                    );
                }
            }
            // Gate new host texture creation / staging on commit reserve after
            // `mapped == 0` reclamation (`texture_slot_gone`) has run, and
            // before mirroring a slot to an unuploaded texture.
            if !rest(6, || crate::residency::admit_texture_pass(required)) {
                served = false;
                break;
            }
            // The card has no room for a new block of textures
            // (`crate::pool::gate`): the host copy this slot wants is made
            // first, before anything of the slot changes. If no block there
            // is has a place for it, it is not made and the slot waits as
            // one without room does: it shows what it showed, and is looked
            // at again after 1, 2, 4, ... frames, at most about four
            // seconds. (A bake cannot wait: its textures get their block.)
            if room && crate::pool::full() && !baking && sync.is_none() && !required {
                let wanted = held.as_ref().and_then(crate::descriptor::host::placed_texture).or_else(|| held.clone());
                if let Some(View::Shader(wanted, _)) = wanted
                    && crate::resource::title_fills(wanted as This)
                    && let (None, true) = crate::pool::waiting(|| crate::resource::host_resource(wanted as This))
                {
                    for count in &HEAP_TEXTURES_NO_PLACE {
                        count.fetch_add(1, Ordering::Relaxed);
                    }
                    outcome(slot_outcome::HELD);
                    tells.tell(index, write, Told::Later(frame, most));
                    continue;
                }
            }
            // A slot that shows the texture by an earlier view of it (one
            // from another level) goes on doing so until the upload of what
            // the new one shows has run.
            let sync_bake = sync.is_some();
            let shows_other = !baking
                && !sync_bake
                && crate::resource::held_only()
                && rest(1, || heap.handle(index).is_some_and(|handle| host.texture_slot_shows_other(index, handle)));
            // A slot that shows nothing of it yet, or something else, shows it
            // when the upload has run too.
            let late = !shows_other
                && !baking
                && !sync_bake
                && crate::descriptor::host::show_after()
                && rest(1, || heap.handle(index).is_some_and(|handle| !host.texture_slot_made_from(index, handle)));
            let (view, upload_key) = timed(6, || {
                if sync_bake {
                    match heap.handle(index).and_then(|handle| host.prepare_texture_slot(index, handle)) {
                        Some((view, key)) => (Some(view), Some(key)),
                        None => (None, None),
                    }
                } else if shows_other || late {
                    // The view read at the start of this slot's turn (read
                    // again, the views' table was asked twice a slot), with
                    // its record's key.
                    (held.clone(), held_key)
                } else {
                    (heap.handle(index).and_then(|handle| host.mirror(index, handle, true)), None)
                }
            });
            // (`nothing`: the slot has nothing to bring up to date.)
            let at_once = |nothing: bool| {
                if (late || (sync_bake && upload_key.is_some())) && let Some(handle) = heap.handle(index) {
                    HEAP_TEXTURE_NOTHING[3].fetch_add(u64::from(nothing), Ordering::Relaxed);
                    shown(0, || {
                        let _ = host.mirror(index, handle, true);
                    });
                }
            };
            let placed = timed(6, || view.as_ref().and_then(crate::descriptor::host::placed_texture));
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            let resource = match placed.as_ref().or(view.as_ref()) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => {
                    at_once(true);
                    outcome(slot_outcome::NOTHING);
                    HEAP_TEXTURE_NOTHING[1].fetch_add(1, Ordering::Relaxed);
                    tells.tell(index, write, Told::Done(None));
                    continue;
                }
            };
            let Ok(texture) = timed(5, || crate::resource::host_resource_for_upload(resource)) else {
                served = false;
                break;
            };
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            let title_fills = rest(6, || texture.is_some_and(crate::texture::title_written));
            if !title_fills {
                at_once(true);
                // a render target, a depth or unordered access texture: the host's own
                outcome(slot_outcome::NOTHING);
                HEAP_TEXTURE_NOTHING[2].fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(None));
                continue;
            }
            // A texture that has a staging buffer now is one draws read
            // through a table: they upload it, and check it at every
            // submission that samples it.
            let tabled = rest(6, || crate::texture::is_staged(resource));
            // The host copy holds these very bytes: nothing to upload.
            let first = match (&placed, &view) {
                (Some(_), Some(View::Placed(_, _, desc))) => crate::resource::first_mip(desc),
                _ => 0,
            };
            let same = !tabled && timed(2, || crate::texture::unchanged(resource, first));
            if same {
                HEAP_TEXTURES_SAME.fetch_add(1, Ordering::Relaxed);
                outcome(slot_outcome::SAME);
                away_slot(std::ptr::from_ref(host) as usize, index, false);
                if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), upload_key, heap.handle(index)) {
                    if let Some(copy) = crate::resource::host_copy(resource) {
                        sync.keep.push(copy);
                    }
                    sync.publish.push((index, handle, key));
                } else {
                    if shows_other && let Some(handle) = heap.handle(index) {
                        shown(2, || {
                            let _ = host.mirror(index, handle, true);
                        });
                    }
                    // Its bytes are in, or on the way there in a list before.
                    if late && texture.is_some_and(crate::pool::fresh) && !crate::texture::ahead::there(resource) {
                        if let (Some(handle), Some(key)) = (heap.handle(index), upload_key) {
                            shown(1, || host.texture_slot_show_after(list, index, handle, key));
                        }
                    } else {
                        at_once(false);
                    }
                }
                let again = partly.map(|mapped| (frame + 1, mapped));
                let memory = rest(2, || {
                    let memory = if again.is_none() && heap_recheck() { crate::texture::title_span(resource, first) } else { None };
                    memory.map(|(at, len)| (at, len, crate::texture::fingerprint(at, len)))
                });
                tells.tell(index, write, match memory {
                    Some((at, len, print)) => Told::Recheck(frame + again_in, (at, len), print, 0, frame),
                    None => Told::Done(again),
                });
                continue;
            }
            // The first upload of a texture no list has used: on a queue of
            // its own, and the slot shows it as soon as that has run.
            let ahead = if late && !tabled && texture.is_some_and(crate::pool::fresh) {
                rest(3, || {
                    crate::texture::ahead::take(resource, first, there.filter(|_| partly.is_none()).unwrap_or(u64::MAX))
                })
            } else {
                None
            };
            if let Some(ahead) = &ahead {
                use crate::texture::ahead::Taken;
                let (Taken::New(job) | Taken::Known(job)) = ahead;
                rest(3, || {
                    if let (Some(handle), Some(key)) = (heap.handle(index), upload_key) {
                        host.texture_slot_show_ahead(job, index, handle, key);
                    }
                    if let Taken::New(job) = ahead {
                        crate::texture::ahead::send(job);
                    }
                });
            }
            if ahead.is_none() && crate::residency::upload_refused() {
                served = false;
                break;
            }
            let late = late && ahead.is_none();
            let _ = crate::residency::take_staging_deferred();
            if let Some(view) = &view
                && ahead.is_none()
            {
                // (What was found mapped of it a moment ago is not asked
                // again, unless the host copy may need more.)
                crate::texture::PICKING.set(Some(there.filter(|_| partly.is_none()).unwrap_or(u64::MAX)));
                timed(3, || readable(list, sampled.kind, view));
                crate::texture::PICKING.set(None);
            }
            // A failed or deferred staging allocation leaves this slot due.
            // Publishing it or marking it served would lose the only retry for
            // some materials.
            if ahead.is_none()
                && (crate::residency::take_staging_deferred() || crate::residency::upload_refused())
            {
                served = false;
                break;
            }
            if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), upload_key, heap.handle(index)) {
                if let Some(copy) = crate::resource::host_copy(resource) {
                    sync.keep.push(copy);
                }
                sync.publish.push((index, handle, key));
            }
            if shows_other && let (Some(handle), Some(key)) = (heap.handle(index), upload_key) {
                shown(2, || host.texture_slot_flip(list, index, handle, key));
            }
            if late && let (Some(handle), Some(key)) = (heap.handle(index), upload_key) {
                shown(1, || host.texture_slot_show_after(list, index, handle, key));
            }
            #[cfg(feature = "diagnostics")]
            if crate::book::on()
                && let Some(texture) = texture.filter(|t| crate::pool::fresh(t))
            {
                use windows::core::Interface;
                let raw = texture.as_raw() as usize;
                let asked = crate::host::submissions();
                list.defer_host(move || {
                    let (started, finished) = crate::host::submissions();
                    crate::book::note(raw, || {
                        format!(
                            "; upload for slot {index} recorded at submissions {asked:?}, sent as submission {started} (finished {finished}) at {:.3} s",
                            crate::host::now_ms() as f64 / 1e3
                        )
                    });
                });
            }
            // A texture view the host refuses removes the device: name it.
            static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !GONE.load(Ordering::Relaxed)
                && let Some(why) = rest(6, crate::descriptor::host::device_removed)
            {
                GONE.store(true, Ordering::Relaxed);
                let text: String = format!("{view:?}").chars().take(300).collect();
                tracing::error!(why, slot = index, "the host device went while textures picked by index were made ready; last: {text}");
                crate::host::log_removal_context();
                return false;
            }
            let (bytes, whole) = rest(5, || crate::texture::staged(resource, there.is_none())).unwrap_or((0, true));
            // Not all of it there: looked at again next frame, and from
            // then on as a slot with nothing new (a placed texture: until
            // more of it is mapped; a texture object at an address the
            // title mapped: again in 120 frames, as before).
            let again = match partly {
                Some(mapped) => Some((frame + 1, mapped)),
                None => (!whole).then_some((frame + 120, 0)),
            };
            if again.is_some() {
                HEAP_TEXTURES_PARTLY[1].fetch_add(1, Ordering::Relaxed);
            }
            if tabled {
                // Nothing was staged here, so nothing is counted or spent,
                // and the staging buffer stays: taking it away made the
                // next draw that reads the texture through a table stage,
                // detile and upload all of it once more.
                HEAP_TEXTURES_TABLED.fetch_add(1, Ordering::Relaxed);
                outcome(slot_outcome::TABLED);
                away_slot(std::ptr::from_ref(host) as usize, index, false);
                tells.tell(index, write, Told::Done(again));
                continue;
            }
            // Uploaded: the list holds the staging buffer until it has run;
            // a table read, or the next look at a texture not all mapped
            // yet, makes it anew. (Kept for those until now: every partly
            // streamed texture of the heap held a staging buffer of its full
            // size for good.)
            outcome(if ahead.is_some() { slot_outcome::AHEAD } else { slot_outcome::LISTED });
            away_slot(std::ptr::from_ref(host) as usize, index, false);
            let memory = rest(2, || {
                let memory = if again.is_none() && heap_recheck() { crate::texture::staged_memory(resource) } else { None };
                memory.map(|(at, len)| (at, len, crate::texture::fingerprint(at, len)))
            });
            // (The texture audit pairs this, taken now, with the bytes the
            // upload reads when the list is submitted.)
            #[cfg(feature = "diagnostics")]
            if let Some((_, _, print)) = memory
                && let Some(copy) = crate::resource::made_copy(resource)
            {
                crate::audit::pass_print(&copy.holds, print);
            }
            rest(6, || crate::texture::unstage(resource));
            SPENT.fetch_add(bytes, Ordering::Relaxed);
            since_asked += bytes;
            if room && since_asked >= 32 << 20 {
                since_asked = 0;
                room = rest(6, || crate::resource::room(crate::host::host().and_then(|h| h.video_memory())));
            }
            HEAP_TEXTURE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            HEAP_TEXTURES.fetch_add(1, Ordering::Relaxed);
            tells.tell(index, write, match memory {
                // Whole and uploaded: looked at again (see above).
                Some((at, len, print)) => Told::Recheck(frame + again_in, (at, len), print, 0, frame),
                None => Told::Done(again),
            });
        }
        // Told before anything after the loop looks at the queue.
        tells.flush();
        if sync.is_none() && baking && served {
            BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
        }
        let took = began.elapsed().as_nanos() as u64;
        HEAP_TEXTURE_NANOS[4].fetch_add(took, Ordering::Relaxed);
        HEAP_TEXTURE_PASSES[3 + kind].fetch_add(took, Ordering::Relaxed);
        if frame_pass && texspk_pass_ms().is_some() {
            PASS_FRAME_NANOS.fetch_add(took, Ordering::Relaxed);
        }
        served
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written (the
    /// ray-tracing structure builder passes its buffers this way).
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Runs a dispatch on the host.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, flags: u32) {
        // It may write the arguments a window holds clamped.
        self.window = None;
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // The ray-tracing structure builder's stages run all or none.
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_why("a stage of the ray-tracing structure builder, which is off".to_owned());
                self.list_dropped_roots([x, y, z]);
            }
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "a dispatch without a host pipeline dropped"
            );
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("a dispatch with a graphics pipeline");
            return;
        }
        if self.sky_miss_left_out(p) {
            return;
        }
        if !self.bind(list, p, true) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            // A stage of the structure builder that cannot be bound is a
            // dropped stage: the others stop too.
            if crate::pipeline::is_builder(self.pipeline as This) {
                crate::pipeline::builder_rests("one of its dispatches could not be bound");
            }
            return;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(feature = "diagnostics")]
        list.note_inputs(|| self.op_inputs(format!("dispatch {x}x{y}x{z}"), vec![x, y, z], true));
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_builder(self.pipeline as This) {
            crate::capture::op(list as *const _ as usize, || format!("builder {}", p.name));
            self.list_dropped_roots([x, y, z]);
        }
        // Counted in threads: whole groups of them, and the program is told
        // how many of the last one run, where it asks (its `bind` set that to
        // all of them).
        let size = (flags & THREAD_DIMENSIONS != 0 && thread_dimensions())
            .then(|| p.stages.first().and_then(|s| s.translated().threads))
            .flatten();
        let threads = [x, y, z];
        let [x, y, z] = size.map_or(threads, |size| dispatch_groups(threads, size));
        if size.is_some() {
            if !crate::pipeline::is_builder(self.pipeline as This) {
                once!(pipeline = p.name, "a dispatch counted in threads that is not the structure builder's");
            }
            if let Some((param, word)) = compute_word(p, victory_shader::emit::USER_DISPATCH_THREADS_X) {
                // SAFETY: an open list; the root signature has the word.
                unsafe { list.list.SetComputeRoot32BitConstant(param, threads[0], word) };
            }
        }
        let timed = crate::passtime::begin(&list.list, p.pso.as_raw() as usize, &p.name);
        // SAFETY: an open list with everything set.
        unsafe { list.list.Dispatch(x, y, z) };
        crate::passtime::end(&list.list, timed);
        self.buffers_written();
        DISPATCHED.fetch_add(1, Ordering::Relaxed);
        if let Some(role) = p.stages.first().and_then(|s| s.shader.ambient)
            && crate::ambient::on()
            // A resolve of no groups writes nothing: a hold would rewrite what the image held before.
            && !(role == crate::ambient::Role::Reflect && (x == 0 || y == 0 || z == 0))
            && self.ambient(list, p, role)
        {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
        self.finish_depth_writes(list);
    }

    /// Which surfaces a dispatch of the reflections' miss program
    /// (`CS_RayMiss`) is of: its first root constant
    /// (`crate::ambient::MISS_OPAQUE`, `MISS_ALPHA`, then water's);
    /// `u32::MAX` if unknown.
    fn miss_layer(&self, p: &HostPipeline) -> u32 {
        p.stages
            .first()
            .map(|s| s.translated())
            .and_then(|t| t.used.iter().find(|u| u.root == RootType::Constants))
            .and_then(|u| match self.roots_ref(true).get(usize::from(u.slot)) {
                Some(Root::Constants(c)) => c.first().copied(),
                _ => None,
            })
            .unwrap_or(u32::MAX)
    }

    /// Whether this dispatch of `p` is the reflections' miss program for
    /// opaque or transparent surfaces and is left out
    /// (`VICTORY_RAYMISS_KEEP=0`; unset it runs, as before). Without the
    /// ray-tracing structures nearly every ray the screen-space march does
    /// not resolve reaches it, and it gives each the sky's light: on floors
    /// seen at a grazing angle, a white grain the title's denoiser cannot
    /// smooth (PR #428: RTX 4070 Ti, the house's parquet looked frosted).
    /// Left out, those rays keep what the image held: what the screen-space
    /// passes found, or older bytes. Water's are kept: without them its
    /// reflections hold earlier frames' bytes. Not while the builder runs,
    /// where its misses are real ones (upstream leaves it out then too).
    /// With it left out, `VICTORY_AMBIENT_SPECULAR` and its bounds have
    /// nothing to follow on those surfaces.
    fn sky_miss_left_out(&self, p: &HostPipeline) -> bool {
        let left_out = !crate::toggled!("VICTORY_RAYMISS_KEEP")
            && !crate::pipeline::builder_runs()
            && p.stages.first().and_then(|s| s.shader.ambient) == Some(crate::ambient::Role::Miss)
            && matches!(self.miss_layer(p), crate::ambient::MISS_OPAQUE | crate::ambient::MISS_ALPHA);
        if left_out {
            once!("reflections' miss program left out for opaque and transparent surfaces (VICTORY_RAYMISS_KEEP=0)");
        }
        left_out
    }

    /// The stand-in for the indirect light after a dispatch of `p`
    /// (`crate::ambient`). Whether it recorded anything.
    fn ambient(&self, list: &HostList, p: &HostPipeline, role: crate::ambient::Role) -> bool {
        use crate::ambient::{AIR, DEPTH, LIGHT, MISS_DEPTH, MISS_LIGHT, MissNote, RADIANCE, REFLECTIONS, Role, Views};
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        // Which surfaces the miss program's rays are of (its first root
        // constant): water's reflections are left as they are (the depth
        // here is of what lies under it).
        let layer = match role {
            Role::Miss => self.miss_layer(p),
            _ => 0,
        };
        // The alpha layer: its pixels are of transparent surfaces (glass, foam,
        // wakes on water) and the depth read is the opaque one behind them.
        // On again by default (2026-11-27): without it glass in a dark room
        // mirrors the bright sky (run fix2, spectacles 75 s into the opening). `=0`: off.
        // With `=bound[:<k>]` its sky light is kept and bounded by the light
        // around instead (`crate::ambient::alpha`, PR #393), which needs
        // neither depth nor normal.
        let mut bound = None;
        if role == Role::Miss && layer != crate::ambient::MISS_OPAQUE {
            match crate::ambient::alpha() {
                crate::ambient::Alpha::Estimate if layer == crate::ambient::MISS_ALPHA => {}
                crate::ambient::Alpha::Bound(multiple) if layer == crate::ambient::MISS_ALPHA => bound = Some(multiple),
                _ => {
                    crate::ambient::note_miss(MissNote::Water);
                    return false;
                }
            }
        }
        // The opaque layer's misses: the estimate (unset), the title's sky
        // light, or that bounded by the light around
        // (`crate::ambient::opaque_sky`, followed live).
        if role == Role::Miss && layer == crate::ambient::MISS_OPAQUE {
            match crate::ambient::opaque_sky() {
                crate::ambient::OpaqueSky::Estimate => {}
                crate::ambient::OpaqueSky::Title => {
                    crate::ambient::note_miss(MissNote::Title);
                    return false;
                }
                crate::ambient::OpaqueSky::Bound(multiple) => bound = Some(multiple),
            }
        }
        let Some(heap) = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()
        else {
            return false;
        };
        // The title resources of the shader views found, by their handle: the
        // depth the pass reads can be made readable before it runs
        // (`VICTORY_AMBIENT_DEPTH_STATE=1`, below).
        let found_views: std::cell::RefCell<Vec<(u64, usize)>> = std::cell::RefCell::default();
        let entry = |kind: ResourceType, (slot, offset): (u8, u32)| {
            t.used.iter().find(|u| {
                u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            // A view of a texture the title placed in its memory is a placed
            // record; its host texture is the one placed_texture names (run
            // final-3: the miss program's depth and most of its textures).
            let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            let resource = match view {
                View::Shader(r, _) | View::Unordered(r, ..) => r,
                _ => return None,
            };
            let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
                Some(m) => m.1,
                None => self.user_value(true, slot, RootType::Table, 0),
            };
            let host = crate::resource::host_resource(resource as This)?;
            // SAFETY: a live resource.
            let desc = unsafe { host.GetDesc() };
            let handle = heap.gpu_handle((start + offset * 4) / 32);
            if kind == ResourceType::Srv {
                found_views.borrow_mut().push((handle.ptr, resource));
            }
            Some((desc, handle))
        };
        let at = match role {
            Role::Resolve => LIGHT,
            Role::Radiance => RADIANCE,
            Role::Air => AIR,
            Role::Miss => MISS_LIGHT,
            Role::Reflect => REFLECTIONS[0],
        };
        // Variants of the miss program bind the rays' image and the depth at
        // other places of their tables than the one found first (run
        // final-1: 416 of 472 dispatches had "other tables"): where the
        // usual place has none, the first table entry of that kind that
        // fits (a 2D R11G11B10 image; a 2D 32-bit depth at least its size).
        // A depth-stencil texture's view of its stencil plane (formats
        // X32_TYPELESS_G8X24_UINT, X24_TYPELESS_G8_UINT, or a 2D view of plane
        // 1) is no depth: the estimate made of it puts every point far away
        // with its normal to the camera (flat floors). Seen in the capture
        // haze2: after the _ReflectiveCaustics variant 34fb51b8a0312e82 the
        // place (0,464) named #6481's stencil plane.
        // (The description's words are D3D12_SHADER_RESOURCE_VIEW_DESC's: its
        // union starts at word 4, so a 2D view's plane is word 6; word 5 is
        // its levels, which run final-3 mistook for the plane.)
        fn stencil_view(view: Option<View>) -> bool {
            let view = view.map(|v| crate::descriptor::host::placed_texture(&v).unwrap_or(v));
            match view {
                Some(View::Shader(_, Some(d))) => {
                    matches!(crate::resource::pc_format(d[0]), 22 | 47) || (d[1] == 4 && d[6] == 1)
                }
                _ => false,
            }
        }
        let stencil_at = |(slot, offset): (u8, u32)| {
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return false;
            };
            stencil_view(crate::descriptor::view(table + u64::from(offset) * 4))
        };
        let depth_like = |d: &D3D12_RESOURCE_DESC| {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
            };
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && matches!(
                    d.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        | DXGI_FORMAT_R24G8_TYPELESS
                        | DXGI_FORMAT_D24_UNORM_S8_UINT
                )
        };
        let scan = |kind: ResourceType, fits: &dyn Fn(&D3D12_RESOURCE_DESC) -> bool| {
            t.used
                .iter()
                .filter(|u| u.kind == kind && u.root == RootType::Table)
                .filter(|u| kind != ResourceType::Srv || !stencil_at((u.slot, u.table_offset_dwords)))
                .filter_map(|u| entry(kind, (u.slot, u.table_offset_dwords)))
                .find(|(desc, _)| fits(desc))
        };
        let image = match role {
            Role::Miss => entry(ResourceType::Uav, at).or_else(|| {
                scan(ResourceType::Uav, &|d| {
                    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format.0 == 26
                })
            }),
            // The first of the places that holds a 2D image of the format
            // (R32_UINT holding R9G9B9E5), else the first such in the tables.
            Role::Reflect => {
                let fits = |d: &D3D12_RESOURCE_DESC| d.Format.0 == 42 && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D;
                REFLECTIONS
                    .iter()
                    .find_map(|&at| entry(ResourceType::Uav, at).filter(|(d, _)| fits(d)))
                    .or_else(|| scan(ResourceType::Uav, &fits))
            }
            _ => entry(ResourceType::Uav, at),
        };
        let usual_depth = |at: (u8, u32)| {
            if stencil_at(at) {
                static STENCIL: AtomicU64 = AtomicU64::new(0);
                if STENCIL.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::info!(?role, ?at, "stand-in: the depth place names a stencil plane; another depth view of the tables is taken (counted once)");
                }
                None
            } else {
                entry(ResourceType::Srv, at)
            }
        };
        let depth = match role {
            Role::Resolve => usual_depth(DEPTH).or_else(|| {
                let size = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                scan(ResourceType::Srv, &|d| depth_like(d) && size == Some((d.Width, d.Height)))
            }),
            Role::Miss => usual_depth(MISS_DEPTH)
                .filter(|(d, _)| {
                    image.as_ref().is_some_and(|(i, _)| {
                        d.Width.abs_diff(i.Width * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(i.Height) * 2) <= 1
                    })
                })
                .or_else(|| {
                let half = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                // The picture's depth: twice the rays' image each way (run
                // final-4: a looser match took another depth texture, which the
                // size check then refused, "another image").
                scan(ResourceType::Srv, &|d| {
                    use windows::Win32::Graphics::Dxgi::Common::{
                        DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                        DXGI_FORMAT_R32G8X24_TYPELESS,
                    };
                    depth_like(d)
                        && matches!(
                            d.Format,
                            DXGI_FORMAT_R32_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT
                                | DXGI_FORMAT_R32G8X24_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        )
                        && half.is_some_and(|(w, h)| {
                            d.Width.abs_diff(w * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1
                        })
                })
            })
            .or_else(|| {
                // In the opening's cutscenes the miss program's own places hold no depth of
                // the picture (its usual place a 1x1 texture; run loops1: no stand-in for 80 s,
                // reflections of the bright sky in dark rooms and on eyes). The picture's
                // depth is still in the frame's table, at a place this program does not read
                // (capture haze2: place 752 of table 0, the depth plane of the depth-stencil
                // target; place 448 its stencil plane). So: every place of that table, the
                // depth-stencil target's depth plane first, then any 32-bit depth of that size.
                use windows::Win32::Graphics::Dxgi::Common::{
                    DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                    DXGI_FORMAT_R32G8X24_TYPELESS,
                };
                let (w, h) = image.as_ref().map(|(d, _)| (d.Width, d.Height))?;
                let Some(Root::Table(table)) = self.roots_ref(true).first() else { return None };
                let start = match self.ambient_tables.iter().find(|m| m.0 == 0) {
                    Some(m) => m.1,
                    None => self.user_value(true, 0, RootType::Table, 0),
                };
                let mut plain = None;
                for offset in (0..1600u32).step_by(8) {
                    let Some(view) = crate::descriptor::view(table + u64::from(offset) * 4) else { continue };
                    if stencil_view(Some(view.clone())) {
                        continue;
                    }
                    let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
                    let View::Shader(resource, _) = view else { continue };
                    let Some(host) = crate::resource::host_resource(resource as This) else { continue };
                    // SAFETY: a live resource.
                    let d = unsafe { host.GetDesc() };
                    let fits = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                        && d.Width.abs_diff(w * 2) <= 1
                        && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1;
                    if !fits {
                        continue;
                    }
                    let found = (d, heap.gpu_handle((start + offset * 4) / 32));
                    found_views.borrow_mut().push((found.1.ptr, resource));
                    match d.Format {
                        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
                            static WIDE: AtomicU64 = AtomicU64::new(0);
                            if WIDE.fetch_add(1, Ordering::Relaxed) == 0 {
                                tracing::info!(offset, "reflections stand-in: the picture's depth taken from the frame's table, a place the miss program does not read (counted once)");
                            }
                            return Some(found);
                        }
                        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT if plain.is_none() => plain = Some(found),
                        _ => {}
                    }
                }
                plain
            }),
            Role::Radiance | Role::Air | Role::Reflect => image,
        };
        // A miss program with its rays' image but no depth of the picture
        // in its tables (RTX 5080, Series S and X, 2026-11-27: variant
        // 06bb6e728c7c99bf has a 1x1 texture at the depth's place and
        // only textures of the rays' own size beside it, in every frame of
        // the world; the estimate never ran and glossy surfaces indoors
        // mirrored the sky). With `VICTORY_AMBIENT_SPECULAR_NO_DEPTH` the
        // opaque layer's sky light is bounded there as the alpha layer's is,
        // which reads no depth (`crate::ambient::opaque_bound`, PR #393).
        if role == Role::Miss && image.is_some() && depth.is_none() && bound.is_none() {
            bound = crate::ambient::opaque_bound();
        }
        // (The bound reads no depth: the table is given the image's view.)
        let depth = if bound.is_some() { depth.or(image) } else { depth };
        // The rays' image alone, for a miss program whose tables hold no depth
        // of the picture (`crate::ambient::without_depth`, PR #124).
        let without_depth = |of: &D3D12_RESOURCE_DESC, image: D3D12_GPU_DESCRIPTOR_HANDLE| {
            role == Role::Miss
                && of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && of.Format.0 == 26
                && crate::ambient::without_depth(list, &Views {
                    image,
                    depth: image,
                    size: [of.Width as u32, of.Height],
                    slices: 1,
                    depth_size: [of.Width as u32, of.Height],
                })
        };
        let (Some((of, image)), Some((seen, depth))) = (image, depth) else {
            once!(?role, "no stand-in for the indirect light: other tables");
            // With the image and no depth: the light around, without a
            // direction, if that is asked for.
            let around = image.is_some_and(|(of, image)| without_depth(&of, image));
            if role == Role::Miss {
                crate::ambient::note_miss(if around { MissNote::Around } else { MissNote::NotReady });
                // Once per program: what its tables hold, so one run names
                // the place of the rays' image and of the depth.
                // Again at its 1024th and 8192nd such dispatch: the first is
                // often before the world, with other textures in the tables
                // than a frame of the world has (RTX 5080, 2026-11-27: the
                // one listing of a run named a 1x1 texture at the depth's
                // place, and the stand-in never ran afterwards).
                static SEEN: std::sync::Mutex<Vec<(String, u32)>> = std::sync::Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                let nth = match seen.iter().position(|(name, _)| *name == p.name) {
                    Some(at) => {
                        seen[at].1 = seen[at].1.saturating_add(1);
                        seen[at].1
                    }
                    None if seen.len() < 16 => {
                        seen.push((p.name.clone(), 1));
                        1
                    }
                    None => 0,
                };
                if matches!(nth, 1 | 1024 | 8192) {
                    tracing::info!(
                        program = %p.name,
                        nth,
                        layer,
                        image = ?image.as_ref().map(|(d, _)| (d.Width, d.Height, d.Format.0)),
                        depth = ?depth.as_ref().map(|(d, _)| (d.Width, d.Height, d.Format.0)),
                        usual_depth = ?entry(ResourceType::Srv, MISS_DEPTH).map(|(d, _)| (d.Width, d.Height, d.Format.0)),
                        usual_depth_stencil = stencil_at(MISS_DEPTH),
                        "reflections stand-in: what was found of the miss program's rays' image and depth"
                    );
                    let held: Vec<String> = t
                        .used
                        .iter()
                        .filter(|u| u.root == RootType::Table && matches!(u.kind, ResourceType::Uav | ResourceType::Srv))
                        .map(|u| {
                            let at = (u.slot, u.table_offset_dwords);
                            match entry(u.kind, at) {
                                Some((d, _)) => format!(
                                    "{:?}{:?} {}x{} f{} dim{}{}",
                                    u.kind,
                                    at,
                                    d.Width,
                                    d.Height,
                                    d.Format.0,
                                    d.Dimension.0,
                                    if stencil_at(at) { " stencil" } else { "" }
                                ),
                                None => format!("{:?}{:?} -", u.kind, at),
                            }
                        })
                        .collect();
                    tracing::info!(program = %p.name, tables = %held.join("; "), "reflections stand-in: a miss program whose rays' image or depth was not found");
                }
            }
            return around;
        };
        // (R32_UINT holding R9G9B9E5; R11G11B10_FLOAT.)
        let format = if matches!(role, Role::Resolve | Role::Reflect) { 42 } else { 26 };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        // The miss program's image is of half the picture's size, its depth
        // (32-bit) of the whole.
        let sizes = match role {
            // The bound reads the rays' image alone.
            Role::Miss if bound.is_some() => true,
            Role::Miss => {
                use windows::Win32::Graphics::Dxgi::Common::{
                    DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_FLOAT,
                    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
                };
                matches!(
                    seen.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_R32_FLOAT
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                ) && seen.Width >= of.Width
                    && seen.Height >= of.Height
                    && seen.Width <= of.Width * 4
            }
            _ => (seen.Width, seen.Height) == (of.Width, of.Height),
        };
        if of.Format.0 != format || !sizes || volume != (role == Role::Air) {
            once!(?role, format = of.Format.0, "no stand-in for the indirect light: another image");
            // The image is the rays', the depth found is not the picture's.
            if without_depth(&of, image) {
                crate::ambient::note_miss(MissNote::Around);
                return true;
            }
            if role == Role::Miss {
                crate::ambient::note_miss(MissNote::NotReady);
            }
            return false;
        }
        // The depth the pass reads (the resolve's and the miss program's; the
        // others read none): a depth found at a place of the tables the
        // title's program does not read was not made readable by its
        // binding, and may still be in the state the title's draws left it
        // in. With `VICTORY_AMBIENT_DEPTH_STATE=1` (off: as before) it is
        // moved to the shader states, with the depth-read state for a depth
        // target (VIctory-NVIDIA PR #787: D3D12 debug layer message 538; the
        // Vulkan layout under vkd3d-proton).
        if matches!(role, Role::Resolve | Role::Miss) && bound.is_none() && crate::asked_for!("VICTORY_AMBIENT_DEPTH_STATE") {
            let title = found_views.borrow().iter().find(|(h, _)| *h == depth.ptr).map(|&(_, r)| r);
            if let Some(resource) = title {
                let state = if seen.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    SHADER_RESOURCE
                };
                crate::list::ensure_state(list, resource as This, state);
            }
        }
        let ran = crate::ambient::after(list, role, &Views {
            image,
            depth,
            size: [of.Width as u32, of.Height],
            slices: u32::from(of.DepthOrArraySize),
            depth_size: [seen.Width as u32, seen.Height],
        }, bound);
        // The resolve's second image of light, where it is another texture
        // of the same kind and size as the first (`VICTORY_AMBIENT_SECOND`).
        if ran && role == Role::Resolve
            && let Some(multiple) = crate::ambient::second()
        {
            let host_at = |(slot, offset): (u8, u32)| {
                let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                    return None;
                };
                let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
                let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
                match view {
                    View::Shader(r, _) | View::Unordered(r, ..) => Some(r),
                    _ => None,
                }
            };
            let (first, other) = (host_at(LIGHT), host_at(crate::ambient::SECOND_LIGHT));
            if let (Some(first), Some(other), Some((d, second))) =
                (first, other, entry(ResourceType::Uav, crate::ambient::SECOND_LIGHT))
                && first != other
                && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && d.Format.0 == 42
                && (d.Width, d.Height) == (of.Width, of.Height)
            {
                crate::ambient::cap_second(list, &Views {
                    image: second,
                    depth,
                    size: [of.Width as u32, of.Height],
                    slices: 1,
                    depth_size: [seen.Width as u32, seen.Height],
                }, multiple);
            }
        }
        if ran && role == Role::Miss {
            crate::ambient::note_miss(if bound.is_some() { MissNote::Bounded } else { MissNote::Ran(layer) });
        }
        ran
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        // `self.user` is the user data of the last stage that has some.
        let last_user = p.stages.iter().rposition(|s| !s.translated().host.user_data.is_empty());
        for (at, stage) in p.stages.iter().enumerate() {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                // What the shader got: a table holding a constant buffer is
                // made afresh in dynamic slots (`tables`), and the title's
                // own slot, never made then, reads "null" below.
                let bound = (Some(at) == last_user).then(|| self.user.get(u.index as usize).copied()).flatten().filter(|&b| b != v);
                if let Some(b) = bound {
                    let _ = write!(text, " (bound {b:#x}, a fresh table at heap {})", b / 32);
                }
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let note = if bound.is_some() { " (the title's slot, not read)" } else { "" };
                    let _ = write!(text, " [heap {index}: {slot}{note}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        if !compute && !list_slots().is_empty() {
            text.push_str(&self.slots_text());
        }
        text
    }

    /// The host slot the shader of stage `stage` reads table entry `u`
    /// through, as its index comes to: the user-data word that holds the
    /// table's offset (a table made afresh has its own), plus the entry's
    /// bytes, over 32, clamped as the shader clamps it; and whether the
    /// table was made afresh.
    #[cfg(feature = "diagnostics")]
    fn entry_host_index(&self, compute: bool, stage: usize, u: &UsedResource) -> Option<(u32, bool)> {
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let t = p.stages.get(stage)?.translated();
        let word = t.host.user_data.iter().find(|w| w.root == RootType::Table && w.slot == u.slot)?;
        let title = self.user_value(compute, u.slot, RootType::Table, word.dword);
        let last = p.stages.iter().rposition(|s| !s.translated().host.user_data.is_empty());
        let bound = self
            .stage_user
            .get(stage)
            .filter(|v| !v.is_empty())
            .or_else(|| (Some(stage) == last).then_some(&self.user))
            .and_then(|v| v.get(word.index as usize).copied())
            .unwrap_or(title);
        let index = bound.wrapping_add(u.table_offset_dwords * 4) / 32;
        Some((index.min(victory_shader::emit::view_heap_limit()), bound != title))
    }

    /// What a draw or dispatch reads, kept for the stall's dump
    /// (`crate::stalldump`): see [`crate::stalldump::OpInputs`].
    #[cfg(feature = "diagnostics")]
    fn op_inputs(&self, what: String, args: Vec<u32>, compute: bool) -> crate::stalldump::OpInputs {
        use crate::stalldump::{CopyInputs, EntryInput, OpInputs, RootInput, StageInputs, TableInputs, UserWord};
        let mut op = OpInputs {
            what,
            args,
            compute,
            pipeline: String::new(),
            at: crate::stalldump::now(),
            heap: None,
            stages: Vec::new(),
            roots: Vec::new(),
            entries: Vec::new(),
            tables: Vec::new(),
            root_views: Vec::new(),
            notes: Vec::new(),
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            op.notes.push("no host pipeline".into());
            return op;
        };
        op.pipeline = p.name.clone();
        let title_heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        let host = title_heap.and_then(|h| h.host());
        if let (Some(h), Some(host)) = (title_heap, host) {
            op.heap = Some(host.dump_info(self.heaps[0], h.start));
        }
        let roots = self.roots_ref(compute);
        for r in roots {
            op.roots.push(match r {
                Root::None => RootInput::None,
                &Root::Table(handle) => {
                    RootInput::Table { handle, offset: self.heap_of(handle).map(|h| (handle - h.start) as u32) }
                }
                Root::Constants(v) => RootInput::Constants(v.clone()),
                &Root::View(address) => RootInput::View { address },
            });
        }
        // The copy the slot was made on, without making one (`peek`): by
        // the whole buffer, as `make` finds it, else by the view's range. (A
        // view off its copy's elements is made on a copy of its own bytes,
        // `shadow::exact`, which this does not find: the slot's own resource,
        // in its log entry, tells.)
        let copy_of = |view: &View| -> Option<CopyInputs> {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            let copy = crate::descriptor::host::buffer_extent(view)
                .and_then(|(base, width)| crate::shadow::peek_any(base, width.max(1)))
                .or_else(|| crate::shadow::peek_any(address, len.max(1)))?;
            Some(CopyInputs { copy, range: (address, len) })
        };
        let last_user = p.stages.iter().rposition(|s| !s.translated().host.user_data.is_empty());
        for (si, stage) in p.stages.iter().enumerate() {
            let t = stage.translated();
            let bound = self
                .stage_user
                .get(si)
                .filter(|v| !v.is_empty())
                .or_else(|| (Some(si) == last_user).then_some(&self.user));
            let user = t
                .host
                .user_data
                .iter()
                .map(|u| UserWord {
                    index: u.index,
                    root: format!("{:?}", u.root),
                    slot: u.slot,
                    dword: u.dword,
                    title: match u.root {
                        RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                        _ => self.user_value(compute, u.slot, u.root, u.dword),
                    },
                    bound: bound.and_then(|b| b.get(u.index as usize).copied()),
                })
                .collect();
            let mut root_views = Vec::new();
            for (views, kind) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav")] {
                for &(slot, param) in views {
                    root_views.push((slot, param, kind));
                    if let Some(&Root::View(address)) = roots.get(usize::from(slot)) {
                        let copy = crate::shadow::peek_any(address, 1)
                            .map(|copy| CopyInputs { range: (address, copy.left(address)), copy });
                        op.root_views.push((slot, address, copy));
                    }
                }
            }
            op.stages.push(StageInputs {
                hash: stage.shader.hash.clone(),
                stage: stage.shader.stage,
                threads: t.threads,
                user_param: stage.user_data,
                user,
                root_views,
                shader: stage.shader.clone(),
            });
            for group in &t.tables.groups {
                let Some(&Root::Table(table)) = roots.get(usize::from(group.slot)) else {
                    op.notes.push(format!("stage {si} reads table {} the title did not set", group.slot));
                    continue;
                };
                let first = group.entries.first().and_then(|u| self.entry_host_index(compute, si, u)).map(|(index, fresh)| {
                    let first_dword = group.entries.first().map_or(0, |u| u.table_offset_dwords);
                    (index - first_dword / 8, fresh)
                });
                if !group.indexed.is_empty() {
                    op.notes.push(format!(
                        "stage {si} picks {} entries of table {} by index from constants: only the entries it names are dumped",
                        group.indexed.len(),
                        group.slot
                    ));
                }
                op.tables.push(TableInputs {
                    stage: si,
                    slot: group.slot,
                    handle: table,
                    bytes: u64::from(group.max_dword / 8 + 1) * 32,
                    host_first: first.map(|f| f.0),
                    fresh: first.is_some_and(|f| f.1),
                });
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else { continue };
                let handle = table + u64::from(u.table_offset_dwords) * 4;
                let title_index = self.heap_of(handle).and_then(|h| h.index(handle));
                // (A plain read, as `descriptor::view` reads the record: the
                // handle is a slot of the title's heap the title set.)
                // SAFETY: the 32 bytes of a descriptor slot in title memory.
                let inside = self.heap_of(handle).is_some_and(|h| h.index(handle + 31).is_some());
                let record = if inside {
                    // SAFETY: as above, the 32 bytes lie in the title's heap.
                    Some(unsafe { (handle as *const [u8; 32]).read_unaligned() }.to_vec())
                } else {
                    let mut bytes = vec![0u8; 32];
                    crate::host::read_into(handle as *const u8, &mut bytes).then_some(bytes)
                };
                let view = crate::descriptor::view(handle);
                let found = self.entry_host_index(compute, si, u);
                let host_index = found.map(|f| f.0);
                let word = t.host.user_data.iter().find(|w| w.root == RootType::Table && w.slot == u.slot);
                let user_index = word.map(|w| w.index);
                let write = host.zip(host_index).and_then(|(h, i)| h.slot_write(i));
                let twin_write = host.zip(host_index).and_then(|(h, i)| h.slot_write(h.twin_index(i)?));
                let stride_word = host.zip(host_index).and_then(|(h, i)| h.stride_word(i));
                let (range, extent, copy) = match &view {
                    Some(View::Constant(address, size)) => (Some((*address, u64::from(*size))), None, None),
                    Some(v) => (crate::descriptor::host::buffer_range(v), crate::descriptor::host::buffer_extent(v), copy_of(v)),
                    None => (None, None, None),
                };
                let constant_fill = host_index.and_then(|i| self.constant_fills.get(&i).copied());
                op.entries.push(EntryInput {
                    stage: si,
                    kind: format!("{:?}", u.kind),
                    root: format!("{:?}", u.root),
                    slot: u.slot,
                    dword: u.table_offset_dwords,
                    stride: u.stride,
                    table,
                    handle,
                    title_index,
                    record,
                    view_text: describe(view.as_ref()),
                    view,
                    range,
                    extent,
                    user_index,
                    host_index,
                    fresh: found.is_some_and(|f| f.1),
                    write,
                    twin_write,
                    stride_word,
                    copy,
                    constant_fill,
                });
            }
        }
        op
    }

    /// For the frame listing, after a draw whose shader `VICTORY_LIST_SLOTS`
    /// names: the heap slots it will pick textures from by index, and what
    /// the title and the host hold there (one `~slot` line each), with the
    /// words they were read from (`~raw` lines, to decode offline what is
    /// not decoded here).
    ///
    /// Where the slots are, for the title's character shaders
    /// (`PS_DeferredPedTexturedNC`, from their native code): in the small
    /// buffers and constants of the draw's own table (every word of those
    /// that names a texture view gets a line); in the material record, at
    /// the byte offset the draw's constants (table 1, dword 56) hold at
    /// 0x1c, of the buffer at table 0, dword 160; and in the record at the
    /// byte offset the second root constant holds of the buffer at table 0,
    /// dword 688. A word that is a small number by chance and names a
    /// texture gets a line too.
    #[cfg(feature = "diagnostics")]
    fn slots_text(&self) -> String {
        use std::fmt::Write;
        const MATERIALS: u32 = 160;
        const GLOBAL: u32 = 688;
        const DRAW_CONSTANTS: u32 = 56;
        let wanted = list_slots();
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return String::new();
        };
        let Some(stage) = p.stages.iter().find(|s| wanted.iter().any(|w| s.shader.hash.starts_with(w.as_str())))
        else {
            return String::new();
        };
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return String::new();
        };
        let t = stage.translated();
        let mut text = String::new();
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut material = None;
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let label = format!("s{}+{}", u.slot, u.table_offset_dwords);
            let Some(view) = entry(u.slot, u.table_offset_dwords) else {
                let _ = write!(text, "\n    ~table {label} no view");
                continue;
            };
            let range = match &view {
                View::Constant(address, size) => Some((*address, u64::from(*size))),
                other => crate::descriptor::host::buffer_range(other),
            };
            match range {
                // A small buffer or constants: its words.
                Some((address, len)) if len <= 2048 => {
                    Self::slot_words(&mut text, heap, &label, address, len as usize);
                    if u.slot == 1 && u.table_offset_dwords == DRAW_CONSTANTS && len >= 0x20 {
                        let mut word = [0u8; 4];
                        if crate::host::read_into((address + 0x1c) as *const u8, &mut word) {
                            material = Some(u32::from_le_bytes(word));
                        }
                    }
                }
                Some(_) => {}
                // A texture read through the table: the title slot it sits in.
                None => {
                    let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                        continue;
                    };
                    match heap.index(table + u64::from(u.table_offset_dwords) * 4) {
                        Some(index) => text.push_str(&Self::slot_line(heap, &format!("table:{label}"), 0, index)),
                        None => {
                            let _ = write!(text, "\n    ~table {label} title=[{}]", view_state(Some(&view)));
                        }
                    }
                }
            }
        }
        let uses = |slot: u8, dwords: u32| {
            t.used.iter().any(|u| u.root == RootType::Table && u.slot == slot && u.table_offset_dwords == dwords)
        };
        if let Some(at) = material
            && uses(0, MATERIALS)
            && let Some((base, len)) = entry(0, MATERIALS).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~material record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "M", base + at, 64);
            }
            if at + 1936 + 512 <= len {
                Self::slot_words(&mut text, heap, "M+1936", base + at + 1936, 512);
            }
        }
        if uses(0, GLOBAL)
            && let Some(slot) = t.used.iter().find(|u| u.root == RootType::Constants).map(|u| u.slot)
            && let Some(Root::Constants(words)) = self.roots_ref(false).get(usize::from(slot))
            && let Some(&at) = words.get(1)
            && let Some((base, len)) = entry(0, GLOBAL).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~root constants {words:08x?}: record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "G", base + at, 64);
            }
        }
        text
    }

    /// Up to 512 bytes of title memory at `address` as hex words (a `~raw`
    /// line), and a `~slot` line for every word of them that names a
    /// texture view in `heap`.
    #[cfg(feature = "diagnostics")]
    fn slot_words(text: &mut String, heap: &crate::descriptor::Heap, label: &str, address: u64, len: usize) {
        use std::fmt::Write;
        let mut bytes = vec![0u8; len.min(512) & !3];
        if bytes.is_empty() || !crate::host::read_into(address as *const u8, &mut bytes) {
            let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}: unreadable");
            return;
        }
        let words: Vec<u32> =
            bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}:");
        for w in &words {
            let _ = write!(text, " {w:08x}");
        }
        for (i, &index) in words.iter().enumerate() {
            let names = index != 0
                && heap
                    .handle(index)
                    .and_then(crate::descriptor::view)
                    .as_ref()
                    .is_some_and(crate::descriptor::host::is_texture_view);
            if names {
                text.push_str(&Self::slot_line(heap, label, i * 4, index));
            }
        }
    }

    /// One `~slot` line: where the slot number was read (`from`, byte
    /// `at`), what the title's heap holds in slot `index` with the state
    /// of that texture ([`view_state`]), what the host slot was made from,
    /// and what the queue of textures picked by index knows of it.
    #[cfg(feature = "diagnostics")]
    fn slot_line(heap: &crate::descriptor::Heap, from: &str, at: usize, index: u32) -> String {
        let title = heap.handle(index).and_then(crate::descriptor::view);
        let host: String = heap
            .host()
            .and_then(|h| h.describe_slot(index))
            .unwrap_or_else(|| "none".into())
            .chars()
            .take(90)
            .collect();
        let queue = match heap.host() {
            Some(h) => h.texture_slot_state(index, crate::frame::current()),
            None => "no host heap".into(),
        };
        format!(
            "\n    ~slot from={from}+{at:#x} slot={index} title=[{}] host=[{host}] queue=[{queue}]",
            view_state(title.as_ref())
        )
    }

    /// A mesh draw under `VICTORY_MESH_TEST=scissor` rasterises one pixel:
    /// the scissors before it (`on`), the title's after it.
    fn mesh_scissor(&self, list: &HostList, on: bool) {
        if mesh_test() != 2 {
            return;
        }
        if on {
            let one = RECT { left: 0, top: 0, right: 1, bottom: 1 };
            crate::draw::scissors(list, &vec![one; self.scissors.len().max(1)]);
        } else if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let ran = mesh_test() != 1
            && mesh_kept(self.pipeline)
            && self.prepare_for(list, false, true)
            && match list.list.cast::<ID3D12GraphicsCommandList6>() {
                Ok(l6) => {
                    #[cfg(feature = "diagnostics")]
                    list.note_op(|| self.op_text(format!("mesh {x}"), false));
                    #[cfg(feature = "diagnostics")]
                    list.note_inputs(|| self.op_inputs(format!("mesh {x}"), vec![x], false));
                    self.mesh_scissor(list, true);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) {
                        list.ran_indirect(p.pso.as_raw() as usize, &p.name, crate::host::indirects::DIRECT, x, &self.user);
                    }
                    // (The host takes 65,535 groups in a dimension: more is
                    // undefined there.)
                    if x > 65_535 {
                        once!(x, "a mesh dispatch of more groups than the host takes: cut");
                    }
                    let timed = crate::passtime::begin_of(&list.list, self.pipeline as This);
                    // SAFETY: an open list with everything set.
                    unsafe { l6.DispatchMesh(x.min(65_535), 1, 1) };
                    crate::passtime::end(&list.list, timed);
                    self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
                    self.mesh_scissor(list, false);
                    self.finish_depth_writes(list);
                    DRAWN.fetch_add(1, Ordering::Relaxed);
                    true
                }
                Err(_) => false,
            };
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// The walls trace (`crate::host::walls_trace`): one log line per
    /// frame with the draws of its main pass (four or more colour targets)
    /// by scissor rectangle, and how often each of the title's culling
    /// programs was dispatched. The title clips what it draws
    /// through a window or door to that opening's rectangle while it holds
    /// the camera to be in a room (run 182, frame 1529: 1,386 draws under
    /// `531 0 1789 1337`); in a launch without the room's walls the same
    /// shot has no such rectangle (run 187, frame 1414). The line shows
    /// the frame in which that changes.
    fn walls_census(&self, p: &HostPipeline, compute: bool) {
        const CULL: [(&str, &str); 9] = [
            ("55679a0547649d0b", "tree"),
            ("89d08e561897d4e5", "tree_imposter"),
            ("9209777e8face9dd", "grass"),
            ("17af15c4015cb4b6", "prop"),
            ("fdd56d97a806bcca", "prop_nocull"),
            ("42f717f1b4d18e94", "simple"),
            ("1c4b3c0547e3e6fa", "slod"),
            ("9146291b38ea9ce1", "meshlet_args"),
            ("42683eebec081520", "depth_pyramid_cpu_occlusion"),
        ];
        type Census = (u64, std::collections::BTreeMap<[i32; 4], u32>, [u32; 9]);
        static CENSUS: std::sync::Mutex<Census> =
            std::sync::Mutex::new((u64::MAX, std::collections::BTreeMap::new(), [0; 9]));
        let frame = crate::frame::current();
        let mut census = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
        if census.0 != frame {
            let draws: u32 = census.1.values().sum();
            if draws > 0 {
                let mut rects: Vec<([i32; 4], u32)> = census.1.iter().map(|(r, n)| (*r, *n)).collect();
                rects.sort_unstable_by(|a, b| b.1.cmp(&a.1));
                let scissors: Vec<String> = rects
                    .iter()
                    .take(5)
                    .map(|(r, n)| format!("{} {} {} {} x{n}", r[0], r[1], r[2], r[3]))
                    .collect();
                let counts = census.2;
                let culling: Vec<String> = CULL
                    .iter()
                    .zip(counts)
                    .filter(|(_, n)| *n > 0)
                    .map(|(c, n)| format!("{}={n}", c.1))
                    .collect();
                tracing::info!(
                    frame = census.0,
                    main_pass_draws = draws,
                    rectangles = rects.len(),
                    scissors = ?scissors,
                    culling = ?culling,
                    "walls trace: the frame's main pass by scissor rectangle, and its culling dispatches"
                );
            }
            census.0 = frame;
            census.1.clear();
            census.2 = [0; 9];
        }
        if compute {
            for (i, c) in CULL.iter().enumerate() {
                if p.stages.iter().any(|s| s.shader.hash.as_str() == c.0) {
                    census.2[i] += 1;
                }
            }
        } else if self.targets.iter().filter(|&&t| t != 0).count() >= 4 {
            let r = self.scissors.first().map_or([0; 4], |r| [r.left, r.top, r.right, r.bottom]);
            *census.1.entry(r).or_insert(0) += 1;
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// `exact`: [`TableGroup::exact`] of the entry's table.
    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool, exact: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TableEntries, 1);
        // The same entry brought up to date in this list for the same
        // reader, with nothing changed in the list since: done already.
        let key: Option<SameEntry> = (table_same() && u.kind != ResourceType::Uav).then(|| {
            // SAFETY: a descriptor slot in title memory.
            let record = unsafe { (handle as *const [u64; 4]).read_unaligned() };
            (handle, std::ptr::from_ref(heap) as usize, (u.kind, STORES.get(), exact), record, TESTED_DEPTH.get().0)
        });
        if let Some(key) = &key
            && let Some(depth) = same_known(key, list.epoch())
        {
            if depth {
                TESTED_DEPTH.set((key.4, true));
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TableEntriesSame, 1);
            return;
        }
        let depth_before = TESTED_DEPTH.get();
        if key.is_some() {
            TESTED_DEPTH.set((depth_before.0, false));
        }
        if let Some(view) = host.mirror(index, handle, true) {
            readable(list, u.kind, &view);
            // Up to date by this draw: not the texture pass's to make.
            if crate::descriptor::host::is_texture_view(&view) {
                host.texture_slot_tabled(index, true, exact);
            } else {
                host.slot_tabled(index);
            }
            if let Some(key) = key {
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                // (The epoch as it is now: what this entry changed itself it
                // need not do again.)
                same_note(key, list.epoch(), depth);
            }
        } else if key.is_some() {
            TESTED_DEPTH.set(depth_before);
        }
    }

    /// The descriptors a shader reads through tables. Tables holding a
    /// constant buffer are made afresh for the draw in dynamic slots, with
    /// the constant data copied to upload memory when the list is
    /// submitted: the host wants constant buffers 256-byte aligned, the
    /// console only 16. Returns those tables' new byte offsets by root
    /// parameter; the other tables' slots are made from the title's.
    ///
    /// Within a list, the same table holding the same descriptors is made
    /// once: its constant data is copied at submission either way, and the
    /// big tables the world binds would otherwise take hundreds of slots per
    /// draw, wrapping the dynamic slots onto lists not yet submitted.
    ///
    /// Once, whatever length it is read to: a copy is as long as any stage
    /// of the pipeline reads the table (`reach`: root parameter, highest
    /// dword), and a shorter reading of a table the list has a longer copy
    /// of, with the title's records as they were, reads that copy. Each
    /// length took slots of its own before: 7,500 to 28,000 of a frame's
    /// 180,000 to 260,000 in four frames looked at (shots 1265, 2461, 2651,
    /// 2851: the fixed tables around title slot 330,000 read to 179 and 181
    /// slots, to 191, 193 and 197, by one list).
    pub(crate) fn tables(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        compute: bool,
        reach: &[(u8, u32)],
    ) -> Few<(u8, u32), 16> {
        let mut fresh = [0u64; 4];
        let selected_slot = |mask: &[u64; 4], slot: u8| mask[usize::from(slot / 64)] & (1u64 << (slot % 64)) != 0;
        for group in &plan.groups {
            let slot = group.slot;
            let needs_snapshot = group.has_cbv
                || match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => self.heap_of(table).is_some_and(|heap| {
                        heap.host()
                            .is_some_and(|host| group.needs_snapshot(heap, host.count(), table))
                    }),
                    _ => false,
                };
            if needs_snapshot {
                fresh[usize::from(slot / 64)] |= 1u64 << (slot % 64);
            }
        }
        for &(g, e) in &plan.direct {
            let group = &plan.groups[g];
            if !selected_slot(&fresh, group.slot) {
                // Read in place, as far as this stage names it (and the
                // pipeline's others, `reach`).
                let own = group.max_dword / 8 + 1;
                let wide = reach.iter().find(|r| r.0 == group.slot).map_or(own, |r| own.max(r.1 / 8 + 1));
                self.table_entry(list, &group.entries[e], compute, group.exact(own, wide));
            }
        }
        let mut made = Few::default();
        for group in &plan.groups {
            let slot = group.slot;
            if !selected_slot(&fresh, slot) {
                continue;
            }
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            let entries = &group.entries;
            let Some(heap) = self.heap_of(table) else {
                continue;
            };
            if heap.samplers() || (table - heap.start) % 32 != 0 {
                continue;
            }
            let Some(host) = heap.host() else {
                continue;
            };
            let mut selected: Vec<u32> = group
                .indexed
                .iter()
                .map(|index| {
                    let constant = self.user_value(
                        compute,
                        index.constant_slot,
                        RootType::Constants,
                        index.constant_dword,
                    );
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                })
                .collect();
            selected.sort_unstable();
            selected.dedup();
            // As far as this stage reads it, and as far as the pipeline's
            // others do if that lies inside the heap too.
            let own = (group.max_dword / 8).max(selected.last().copied().unwrap_or(0)) + 1;
            let wide = reach.iter().find(|r| r.0 == slot).map_or(own, |r| own.max(r.1 / 8 + 1));
            let inside = |n: u32| {
                n <= crate::descriptor::host::DYNAMIC
                    && table.checked_add(u64::from(n - 1) * 32).and_then(|handle| heap.index(handle)).is_some()
            };
            let n = if wide > own && inside(wide) { wide } else { own };
            // Whether its reads may also be picks by index (slot eviction).
            let exact = group.exact(own, wide) && n == own;
            let last = table.checked_add(u64::from(n - 1) * 32);
            if n > crate::descriptor::host::DYNAMIC
                || last.and_then(|handle| heap.index(handle)).is_none()
            {
                once!(slot, n, "fresh descriptor table exceeds the available span");
                continue;
            }
            // The table and what its entries hold (record words).
            let key = (table, n, records_hash(table, n));
            // Who reads of it, and as what, as far as [`readable`] goes by it.
            let reader = (std::ptr::from_ref(plan) as usize, plan.direct.len(), STORES.get(), TESTED_DEPTH.get().0);
            // The title's own slots of this table, if the host has them.
            let title_first = heap.index(table).filter(|first| first + n <= host.count());
            // A longer copy of this table made in this list, whose records
            // are the title's still: its first `n` slots are this table.
            // The same list holds them, so they live as long as this
            // reading; its constants are copied at submission as the copy's.
            if !self.fresh_tables.contains_key(&key)
                && let Some(&(longest, first, hashed)) = self.fresh_longest.get(&table)
                && longest > n
                && records_hash(table, longest) == hashed
            {
                self.fresh_tables.insert(key, FreshTable { first, epoch: 0, ready: Vec::new(), told: [0; 3] });
                if let Some(title) = title_first {
                    for k in (0..n).filter(|&k| n <= 64 || group.entry(k).is_some()) {
                        host.slot_tabled(title + k);
                    }
                }
            }
            if let Some(known) = self.fresh_tables.get_mut(&key) {
                crate::host::slot_stats::cache(crate::host::slot_stats::HAD, n);
                let first = known.first;
                // This reader had it brought up to date, and nothing in the
                // list changed since: nothing to do again.
                let once = ready_once() && selected.is_empty() && !group.has_uav;
                if once
                    && known.epoch == list.epoch()
                    && let Some((_, depth)) = known.ready.iter().find(|(r, _)| *r == reader)
                {
                    if *depth {
                        TESTED_DEPTH.set((reader.3, true));
                    }
                    made.push((slot, first * 32));
                    continue;
                }
                // A stage that did not make the copy tells of the textures
                // it reads, once, as the maker did of its own (below): the
                // copy was made for it too.
                let tells = match known.told.iter().position(|&t| t == reader.0 || t == 0) {
                    Some(i) if known.told[i] == 0 => {
                        known.told[i] = reader.0;
                        title_first
                    }
                    _ => None,
                };
                let depth_before = TESTED_DEPTH.get();
                TESTED_DEPTH.set((depth_before.0, false));
                for u in entries.iter().filter(|u| u.kind != ResourceType::Cbv) {
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    if let Some(view) = crate::descriptor::view(handle) {
                        readable(list, u.kind, &view);
                        if let Some(title) = tells
                            && crate::descriptor::host::is_texture_view(&view)
                        {
                            let k = u.table_offset_dwords / 8;
                            host.texture_slot_tabled(title + k, true, exact);
                            host.mirror_after(list, title + k, table + u64::from(k) * 32);
                        }
                    }
                }
                for k in selected {
                    if group.entry(k).is_some() {
                        continue;
                    }
                    let handle = table + u64::from(k) * 32;
                    if let Some(view) = crate::descriptor::view(handle)
                        && let Some(kind) = view_kind(&view)
                    {
                        readable(list, kind, &view);
                    }
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                if once && let Some(known) = self.fresh_tables.get_mut(&key) {
                    // (The epoch as it is now: what this changed itself it
                    // need not do again.)
                    let epoch = list.epoch();
                    if known.epoch != epoch {
                        known.epoch = epoch;
                        known.ready.clear();
                    }
                    if known.ready.len() < 16 {
                        known.ready.push((reader, depth));
                    }
                }
                made.push((slot, first * 32));
                continue;
            }
            let Some(first) = host.dynamic(n).or_else(|| crate::host::wait_for_slots(|| host.dynamic(n))) else {
                // No room: the draw must not run with the title's own
                // offsets (slots never made for it); `bind` drops it.
                made.push((slot, u32::MAX));
                continue;
            };
            self.fresh_tables.insert(key, FreshTable { first, epoch: 0, ready: Vec::new(), told: [reader.0, 0, 0] });
            self.dynamic
                .push((std::ptr::from_ref(heap) as usize, host.id(), first, n));
            Self::slots_taken(&mut self.slots_since, &mut self.slots_held, self.slots_stage, n);
            self.count_made(key, first, compute);
            // The title's own slots of this table (`title_first`): what the
            // draw reads of them it brings up to date here, in the dynamic
            // slots.
            // They are such a table's, whatever they hold. (Of a big one,
            // which may lie over slots shaders pick by index, only the ones
            // the shader names; of one made longer for another stage, also
            // all this stage's own if those are few.)
            if let Some(title) = title_first {
                for k in (0..n).filter(|&k| n <= 64 || (k < own && own <= 64) || group.entry(k).is_some()) {
                    host.slot_tabled(title + k);
                }
            }
            let list_views = crate::descriptor::host::list_views();
            if self.recording == 0 {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                self.recording = NEXT.fetch_add(1, Ordering::Relaxed);
            }
            let recording = self.recording;
            // (`VICTORY_TABLE_BATCH=1`: the copies of this table's slots go
            // in one call, when this is dropped at the latest.)
            let batch = crate::descriptor::host::table_scope();
            // The whole range: a shader may index past the entries its
            // used-resource list names (descriptor arrays).
            for k in 0..n {
                let index = first + k;
                // A view this list has made before: its descriptor copied,
                // and nothing more if nothing changed in the list since.
                if list_views
                    && let Some(words) = crate::descriptor::record_at(table + u64::from(k) * 32)
                    && let Some(mut listed) = host.make_listed(recording, words, index)
                {
                    let kind = group
                        .entry(k)
                        .map(|u| u.kind)
                        .or_else(|| selected.binary_search(&k).ok().and(listed.kind));
                    let was = (listed.ready, listed.tabled);
                    if let Some(kind) = kind {
                        let tested = TESTED_DEPTH.get();
                        if kind == ResourceType::Srv && listed.ready.0 == list.epoch() && listed.ready.1 == tested.0 {
                            if listed.ready.2 {
                                TESTED_DEPTH.set((tested.0, true));
                            }
                        } else if let Some(view) = crate::descriptor::host::listed_view(recording, words) {
                            let _ = crate::residency::take_staging_deferred();
                            TESTED_DEPTH.set((tested.0, false));
                            readable(list, kind, &view);
                            let depth = TESTED_DEPTH.get().1;
                            TESTED_DEPTH.set((tested.0, tested.1 || depth));
                            if kind == ResourceType::Srv && !crate::residency::take_staging_deferred() {
                                listed.ready = (list.epoch(), tested.0, depth);
                            }
                        }
                    }
                    // (Told once per record and recording; with
                    // `VICTORY_TABLED_REREAD=1` also of a slot the queue
                    // holds again since: written after its first read.)
                    if let Some(title) = title_first
                        && listed.texture
                        && (listed.tabled != Some((title + k, kind.is_some()))
                            || (crate::descriptor::host::tabled_reread()
                                && kind.is_some()
                                && host.texture_slot_queued(title + k)))
                    {
                        listed.tabled = Some((title + k, kind.is_some()));
                        host.texture_slot_tabled(title + k, kind.is_some(), exact);
                        if kind.is_some() {
                            host.mirror_after(list, title + k, table + u64::from(k) * 32);
                        }
                    }
                    if was != (listed.ready, listed.tabled) {
                        crate::descriptor::host::note_listed(recording, words, listed);
                    }
                    continue;
                }
                let used = group.entry(k);
                match crate::descriptor::view(table + u64::from(k) * 32) {
                    Some(View::Constant(address, size)) => {
                        let slot = (std::ptr::from_ref(heap) as usize, index);
                        let Some((buffer, gpu, _to)) = list.constants_held(address as *const u8, u64::from(size), slot) else {
                            host.make_null(index);
                            continue;
                        };
                        #[cfg(feature = "diagnostics")]
                        if crate::stalldump::on() {
                            self.constant_fills.insert(index, (_to as usize, address, size));
                        }
                        host.constant_at(index, &buffer, gpu, size);
                    }
                    Some(view) => {
                        host.make_at(index, &view);
                        let kind = used.map(|u| u.kind).or_else(|| {
                            selected.binary_search(&k).ok().and_then(|_| view_kind(&view))
                        });
                        if let Some(kind) = kind {
                            readable(list, kind, &view);
                        }
                        // The title's slot is a table's: out of the queue
                        // of textures picked by index if the draw read it
                        // (its texture is up to date now), and made in
                        // place as the texture pass would have made it,
                        // for a shader that picks it by index all the same.
                        if let Some(title) = title_first
                            && crate::descriptor::host::is_texture_view(&view)
                        {
                            host.texture_slot_tabled(title + k, kind.is_some(), exact);
                            if kind.is_some() {
                                host.mirror_after(list, title + k, table + u64::from(k) * 32);
                            }
                        }
                    }
                    None => {
                        host.make_null(index);
                        if used.is_some() {
                            once!(slot, "a table entry without a view");
                        }
                    }
                }
            }
            drop(batch);
            made.push((slot, first * 32));
        }
        made
    }

    /// For `crate::host::slot_stats`: a copy of `n` slots of the table at
    /// `table` with the records `hash` was made at dynamic slot `first`.
    /// Counts it, and whether the list had another length of that table, or
    /// another list made the same copy this frame.
    fn count_made(&mut self, (table, n, hash): (u64, u32, u64), first: u32, compute: bool) {
        use crate::host::slot_stats::{self, ELSEWHERE, LONGER, SHORTER};
        slot_stats::made(n, compute);
        match self.fresh_longest.get(&table).copied() {
            Some((longest, _, hashed)) if longest > n => {
                // (Only if the longer copy's records are the title's still.)
                if records_hash(table, longest) == hashed {
                    slot_stats::cache(LONGER, n);
                }
            }
            Some((shorter, _, _)) => {
                slot_stats::cache(SHORTER, shorter);
                self.fresh_longest.insert(table, (n, first, hash));
            }
            None => {
                self.fresh_longest.insert(table, (n, first, hash));
            }
        }
        // One entry a key, the frame in its low byte: the same list finds its
        // own copies in `fresh_tables`, so a key met again is another list's.
        static SEEN: [AtomicU64; 1 << 14] = [const { AtomicU64::new(0) }; 1 << 14];
        let mixed = (hash ^ table.rotate_left(29) ^ u64::from(n).rotate_left(51)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let tag = mixed & !0xff | crate::frame::current() & 0xff;
        if SEEN[(mixed >> 50) as usize].swap(tag, Ordering::Relaxed) == tag {
            slot_stats::cache(ELSEWHERE, n);
        }
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for (at, stage) in p.stages.iter().enumerate() {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        let mut what = describe(crate::descriptor::view(handle).as_ref());
                        // The host slot the shader's index comes to and what
                        // is made there (with the stall's inputs kept).
                        if let Some((index, fresh)) = self.entry_host_index(compute, at, u) {
                            let host = (self.heaps[0] != 0)
                                .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
                                .flatten();
                            let made = host.and_then(|h| h.slot_write(index));
                            what.push_str(&format!(
                                " -> host slot {index}{}: {}",
                                if fresh { " (fresh)" } else { "" },
                                match &made {
                                    Some(w) => format!("{} by {}", crate::stalldump::made_text(&w.made), w.by),
                                    None if crate::stalldump::on() => "never written (null fill)".to_owned(),
                                    None => "not logged".to_owned(),
                                }
                            ));
                        }
                        what
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        let ready = self.prepare(list, false);
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        let rects = self.topology == RECTANGLES && !self.completes_rects();
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        if ran {
            // Rectangles were expanded into their own vertex buffers.
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(feature = "diagnostics")]
            list.note_inputs(|| self.op_inputs(format!("draw {count}x{instances}"), vec![count, instances, from, first_instance], false));
            let frontend = if count == 3 && instances == 1 { self.native_frontend_viewport() } else { None };
            if let Some(viewport) = frontend {
                viewports(list, &[viewport]);
            }
            let timed = crate::passtime::begin_of(&list.list, self.pipeline as This);
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            crate::passtime::end(&list.list, timed);
            if frontend.is_some() {
                viewports(list, &self.viewports);
            }
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            self.finish_depth_writes(list);
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// With frame generation (`crate::streamline`), before a draw into one
    /// colour target without depth: if the target is one the title presents,
    /// the draw is told there, where the colour without the interface is
    /// copied in front of the title's interface composite. `triangle`: one
    /// triangle, one instance (the composite's shape). Only copies and
    /// barriers are recorded; the target is moved back to a render target by
    /// the draw's own preparation.
    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::streamline::before_target_draw(list, target as This, p, triangle);
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    /// With a 1440p output (`VICTORY_NATIVE_1440P=1`, set by the runner when
    /// it patches the image for it): the frontend's last triangle is drawn
    /// in output pixels, but some screens project it against the legacy
    /// 3840x2160 canvas; for that draw the viewport is the canvas, so that
    /// the projection lands on the 2560x1440 target. The scissor and target
    /// stay 1440p. From DexNom's fork (`State::native_frontend_viewport`,
    /// GPL-3.0-or-later).
    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| std::env::var("VICTORY_NATIVE_1440P").as_deref() == Ok("1"))
            || self.depth != 0
        {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, 2560.0, 1440.0) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        if !pipeline.stages.iter().any(|stage| stage.shader.hash == "0602c2384acbb3b2")
            || !pipeline.stages.iter().any(|stage| stage.shader.hash == "a78d088fa55aa495")
        {
            return None;
        }
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        #[rustfmt::skip]
        let legacy_projection: [f32; 16] = [
            2.0 / 3840.0, 0.0, 0.0, 0.0,
            0.0, -2.0 / 2160.0, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ];
        if !matrix.as_chunks::<4>().0.iter().zip(legacy_projection).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
        {
            return None;
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("the frontend's legacy 4K projection drawn on the 1440p target"));
        Some(D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport })
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            if v.address == 0
                || stride == 0
                || u64::from(first + count) * stride > u64::from(v.size)
                || crate::shadow::find(from, rects * 3 * stride).is_none()
            {
                once!(slot, "rectangle vertices outside their buffer");
                return false;
            }
            let Some((gpu, to)) = list.scratch(rects * 6 * stride) else {
                return false;
            };
            let (from, to, stride) = (from as usize, to as usize, stride as usize);
            let n = rects as usize;
            list.defer_host_read(from, n * 3 * stride, move || {
                // The vertices are read through the kernel, at submission; in
                // place only if that fails, with no change of mapping under
                // the read (see `crate::watch::title_memory_reading`): while
                // the world streams a change is under way most of the time,
                // and this is the thread that submits.
                let mut read = vec![0u8; n * 3 * stride];
                let held = (!crate::host::read_into(from as *const u8, &mut read)).then(crate::watch::title_memory_reading);
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded) and the scratch memory is the list's.
                let (src, dst) = unsafe {
                    (
                        if held.is_some() { std::slice::from_raw_parts(from as *const u8, n * 3 * stride) } else { &read[..] },
                        std::slice::from_raw_parts_mut(to as *mut u8, n * 6 * stride),
                    )
                };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: (rects * 6 * stride as u64) as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, false);
        }
        // Indexed rectangles are drawn by the rectangle geometry stage
        // alone (nothing expands them on the CPU).
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!("indexed rectangles not drawn");
        }
        let ran = !lost && self.prepare(list, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(feature = "diagnostics")]
            list.note_inputs(|| {
                self.op_inputs(format!("indexed {indices}x{instances}"), vec![indices, instances, first, base as u32, first_instance], false)
            });
            let timed = crate::passtime::begin_of(&list.list, self.pipeline as This);
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawIndexedInstanced(indices, instances, first, base, first_instance)
            };
            crate::passtime::end(&list.list, timed);
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            self.finish_depth_writes(list);
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// A draw or dispatch was recorded. If it wrote the twin of a depth
    /// plane and `VICTORY_DEPTH_PLANES_EARLY=1`, the plane is drawn from the
    /// twin here, before the list's later draws test it
    /// ([`HostList::planes_written`], VIctory-NVIDIA PR #1541).
    fn finish_depth_writes(&mut self, list: &HostList) {
        if list.planes_written() {
            self.after_pass(list);
        }
    }

    /// A pass of ours was recorded in the middle of the list (a depth plane
    /// drawn from its twin, the light of a mirror's view): what it set of
    /// its own is the title's again. The topology, the targets (from the
    /// views kept, not from the handles as [`State::replay`] does), the
    /// viewports and the scissors; the heaps, the root signatures and the
    /// pipeline by the next draw or dispatch.
    fn after_pass(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.host_heaps_set = false;
        if self.topology_set {
            self.set_topology(list, self.topology);
        }
        match (&self.kept_targets, crate::host::host()) {
            (Some(kept), Some(host)) => kept.restore(list, host),
            // (The switch came on in the middle of the list: by the handles.)
            _ if self.targets_set => {
                self.host_targets = None;
                let handles = std::mem::take(&mut self.target_handles);
                self.set_targets(list, &handles, self.depth_handle);
            }
            _ => {}
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            let rects = std::mem::take(&mut self.scissors);
            self.set_scissors(list, &rects);
        }
    }

    /// Shaders that can write buffers were recorded: arguments may be others
    /// from here on.
    fn buffers_written(&mut self) {
        self.quiet = false;
        match &mut self.batch {
            Some(batch) if batches() == 2 => batch.wrote = true,
            batch => *batch = None,
        }
    }

    /// A draw with the pipeline `p` was recorded (as [`State::buffers_written`]
    /// if its shaders can store to buffers).
    fn drew(&mut self, p: Option<&HostPipeline>) {
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().stores)) {
            self.batch = None;
        }
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().writes)) {
            self.quiet = false;
        }
    }

    /// A copy, clear or resolve was recorded, or work of ours
    /// ([`quiet_waits`]).
    pub(crate) fn wrote(&mut self) {
        self.quiet = false;
    }

    /// Whether a full wait recorded now in `list` has anything to wait for,
    /// or is kept anyway ([`quiet_waits`]).
    pub(crate) fn wait_needed(&mut self, list: &HostList) -> bool {
        let needed = self.wait_after_writes(list);
        #[cfg(feature = "diagnostics")]
        if !needed {
            crate::copystat::add(crate::copystat::C::WaitsQuiet, 1);
        }
        needed || !quiet_waits()
    }

    /// Whether something that writes was recorded in `list` since its last
    /// full wait, or it had none yet; a full wait is recorded now, or left
    /// out as it has nothing to wait for.
    fn wait_after_writes(&mut self, list: &HostList) -> bool {
        const QUIET_USE: usize = usize::MAX - 0x79;
        // Another host list, or this one after its reset.
        if list.first_use(QUIET_USE) {
            self.quiet = false;
        }
        !std::mem::replace(&mut self.quiet, true)
    }

    /// A buffer was copied to: what was clamped of it ahead is clamped anew.
    pub(crate) fn copied(&mut self) {
        self.quiet = false;
        self.window = None;
        self.batch = None;
    }

    /// The title waits for earlier work (a barrier or a pipeline sync).
    pub(crate) fn synced(&mut self) {
        if self.batch.as_ref().is_some_and(|b| b.wrote) {
            self.batch = None;
        }
    }

    /// Where the clamped record of `kind` at `arguments` of the copy `args`
    /// is, from the open batch or a new one ([`batches`]): the scratch
    /// buffer, the offset, the step between records there (a slot), and
    /// whether the pass of a new batch was recorded for it. `None` if it
    /// cannot be clamped in one.
    fn batched(
        &mut self,
        list: &HostList,
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        kind: u32,
    ) -> Option<(ID3D12Resource, u64, u32, bool)> {
        const SLOT: u32 = crate::indirect::batch::SLOT;
        const BATCH_USE: usize = usize::MAX - 0x78;
        const DISPATCH: u32 = 2;
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(BATCH_USE) {
            self.batch = None;
        }
        // A draw after dispatches waits for them.
        if kind != DISPATCH {
            self.synced();
        }
        let (id, offset) = (args.id(), args.offset(arguments));
        if let Some(b) = &mut self.batch
            && let Some(at) = b.table.place(id, offset, kind)
        {
            return Some((b.scratch.clone(), at, SLOT, false));
        }
        self.batch = None;
        // What is held back runs before the new batch's pass.
        unsettle_indirect(list);
        let wait = self.wait_needed(list);
        let (mut table, scratch) = crate::indirect::open_batch(list, (id, &args.buffer), &argument_copies(args), wait)?;
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        let at = table.place(id, offset, kind)?;
        self.batch = Some(Batch { table, scratch: scratch.clone(), wrote: false });
        Some((scratch, at, SLOT, true))
    }

    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        // Skip before the argument clamp can mutate the indirect buffer.
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        };
        // (Left out on purpose: handled, not dropped.)
        if kind == DISPATCH && self.sky_miss_left_out(p) {
            return true;
        }
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("indirect rectangles without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return false;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = crate::shadow::find_any(arguments, len) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match crate::shadow::find_any(at, 4) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            why("no host signature");
            return false;
        };
        if kind == MESH && (mesh_test() == 1 || !mesh_kept(self.pipeline)) {
            why("mesh draws are switched off (VICTORY_MESH_TEST=skip)");
            return false;
        }
        // One record without a count: clamped in a batch (`batches`).
        let batch = if batches() > 0 && max == 1 && count.is_none() {
            args.refresh(list, arguments, len);
            self.batched(list, &args, arguments, kind)
        } else {
            None
        };
        if batch.is_some() {
            self.window = None;
        }
        // A window of records clamped in one pass (`windows`): for single
        // records without a count buffer, drawn by shaders that store to no
        // buffer. Anything else ends the window: it uses the scratch buffer
        // or may write the arguments.
        const WINDOW_USE: usize = usize::MAX - 0x77;
        let offset = args.offset(arguments);
        let windowed = windows()
            && kind != DISPATCH
            && max == 1
            && count.is_none()
            && !p.stages.iter().any(|stage| stage.translated().stores);
        // Another host list (a new one after a cut, or this one after its
        // reset) has another scratch buffer, or this one's with old bytes.
        if !windowed || list.first_use(WINDOW_USE) {
            self.window = None;
        }
        let same = |w: &Window| w.copy == args.id() && w.kind == kind && w.stride == stride;
        let hit = self
            .window
            .as_ref()
            .filter(|w| same(w) && offset >= w.base)
            .filter(|w| (offset - w.base) % u64::from(w.step) == 0 && (offset - w.base) / u64::from(w.step) < u64::from(w.records))
            .map(|w| (w.scratch.clone(), offset - w.base, w.step, false));
        // The scratch buffer, the record's offset there, the step to the
        // next record there, and whether a clamp pass was recorded for it.
        let (bounded, at, step, clamped) = match batch.or(hit) {
            Some(hit) => hit,
            None => {
                // A record a short step after the last window's last one
                // (the same step as that window's, if it had one): the
                // title walks the buffer, so the ones that step apart
                // after it are clamped with it.
                let (step, records) = match &self.window {
                    Some(w) if windowed && same(w) => {
                        let last = w.base + u64::from(w.records - 1) * u64::from(w.step);
                        let step = offset.saturating_sub(last);
                        let walks = step >= u64::from(stride)
                            && step <= 256
                            && step % 4 == 0
                            && (w.records == 1 || step == u64::from(w.step));
                        if walks {
                            let fit = (args.left(arguments) / step).min(WINDOW_MOST) as u32;
                            (step as u32, (if w.records == 1 { 16 } else { w.records * 2 }).min(fit).max(1))
                        } else {
                            (stride, max)
                        }
                    }
                    _ => (stride, max),
                };
                args.refresh(list, arguments, len.max(u64::from(step) * u64::from(records)));
                if let Some((s, at)) = &counter {
                    s.refresh(list, *at, 4);
                }
                // Bounded first: the clamp binds a compute pipeline of its
                // own and copies clamped active records into a scratch
                // buffer at offset 0. What is held back runs before it.
                unsettle_indirect(list);
                let count_arg = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                // More than the record asked for: a window clamped ahead,
                // whose unfilled slots must not spend the list's budget.
                let wait = self.wait_needed(list);
                let bounded = if windowed && records > 1 {
                    crate::indirect::bound_ahead(list, (&args.buffer, offset), (kind, step, records), wait)
                } else {
                    crate::indirect::bound(list, (&args.buffer, offset), count_arg, (kind, step, records), wait)
                };
                let Some(bounded) = bounded else {
                    self.window = None;
                    self.quiet = false;
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.window = windowed.then(|| Window {
                    copy: args.id(),
                    kind,
                    stride,
                    step,
                    base: offset,
                    records,
                    scratch: bounded.clone(),
                });
                (bounded, 0, step, true)
            }
        };
        // Joined to the run before it, or weighed for the frame line
        // (`crate::indirect::merge`).
        use crate::indirect::merge;
        let call = merge::Call {
            calls: list.title_calls(),
            rebinds: self.rebinds(),
            kind,
            pipeline: p.pso.as_raw() as usize,
            single: max == 1 && count.is_none(),
            alone: crate::pipeline::is_builder(self.pipeline as This) || kind == MESH && mesh_test() == 2,
            clamped,
            epoch: list.epoch(),
            buffer: bounded.as_raw() as usize,
            at,
            step,
        };
        let joining = merge::on();
        let verdict;
        let joined = {
            let mut run = list.indirect_run();
            verdict = merge::verdict(run.as_ref().map(|(r, _)| r), &call);
            // One record more for the execution held back, recorded with a
            // signature of the run's step; this one's binding would be the
            // same as the run's.
            let joined = verdict == merge::Verdict::Joins
                && joining
                && match run.as_mut() {
                    Some((r, Some(held))) => match host_signature(kind, r.step) {
                        Some(signature) => {
                            held.signature = signature;
                            r.join(&call, call.epoch);
                            true
                        }
                        None => false,
                    },
                    _ => false,
                };
            if !joined {
                // What is held back runs before this binding; a binding
                // that fails halfway leaves the list as no run's.
                list.record_held(&mut run);
                if let Some((r, _)) = run.as_mut() {
                    r.settled = false;
                }
            }
            joined
        };
        merge::count(verdict, joined);
        if !joined {
            let ran = match kind {
                DRAW | INDEXED => self.prepare(list, kind == INDEXED),
                MESH => self.prepare_for(list, false, true),
                DISPATCH => self.bind(list, p, true),
                _ => false,
            };
            if !ran {
                why("prepare failed");
                return false;
            }
            #[cfg(feature = "diagnostics")]
            list.note_op(|| {
                self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
            });
            #[cfg(feature = "diagnostics")]
            list.note_inputs(|| {
                self.op_inputs(format!("indirect kind {kind} max {max} at {arguments:#x}"), vec![kind, max], kind == DISPATCH)
            });
            let epoch = list.epoch();
            if joining && call.single && !call.alone {
                // Held back for the next ones to join.
                *list.indirect_run() = Some((
                    merge::Run::of(&call, epoch),
                    Some(merge::Held { signature: signature.clone(), buffer: bounded.clone() }),
                ));
                list.hold_indirect();
            } else {
                if kind == MESH {
                    self.mesh_scissor(list, true);
                }
                let timed = crate::passtime::begin(&list.list, p.pso.as_raw() as usize, &p.name);
                // SAFETY: an open list with everything set; the scratch buffer and
                // host copies are kept alive by the list, and the signature is cached.
                unsafe {
                    list.list.ExecuteIndirect(
                        &signature,
                        max,
                        &bounded,
                        at,
                        counter.as_ref().map(|(s, _)| &s.buffer),
                        counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                    )
                };
                crate::passtime::end(&list.list, timed);
                if kind == MESH {
                    self.mesh_scissor(list, false);
                }
                if counter.is_some() || (kind == DISPATCH && max > 1) {
                    list.crumb_indirect_many(|| {
                        format!(
                            "indirect kind {kind} max {max}{} [{}]",
                            if counter.is_some() { " with a count buffer" } else { "" },
                            p.name
                        )
                    });
                }
                let mut run = list.indirect_run();
                match run.as_mut() {
                    Some((r, _)) if verdict == merge::Verdict::Joins => r.join(&call, epoch),
                    _ => *run = Some((merge::Run::of(&call, epoch), None)),
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        list.ran_indirect(p.pso.as_raw() as usize, &p.name, kind, max, &self.user);
        if kind == DISPATCH {
            self.buffers_written();
        } else {
            self.drew(Some(p));
        }
        // The stand-in for reflections after the program that gives rays
        // that found nothing the sky (`crate::ambient`, `Role::Miss`): the
        // execution held back is recorded first. (Not after one joined to
        // the run before: the tables noted are another program's.)
        if kind == DISPATCH
            && !joined
            && let Some(role @ (crate::ambient::Role::Miss | crate::ambient::Role::Reflect)) =
                p.stages.first().and_then(|s| s.shader.ambient)
            // The reflections' resolve not after a count buffer: a count of 0
            // runs no resolve, and the hold would rewrite the image's earlier
            // contents (an upstream fork, fa90adf).
            && (role == crate::ambient::Role::Miss || counter.is_none())
            && crate::ambient::on()
        {
            unsettle_indirect(list);
            if self.ambient(list, p, role) {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
        }
        self.finish_depth_writes(list);
        // The scratch buffer stays readable as arguments: the next draw of
        // the window reads it with no barrier, and the next clamp moves it
        // back (`crate::indirect`).
        if kind == DISPATCH {
            DISPATCHED.fetch_add(1, Ordering::Relaxed);
        } else {
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        true
    }
}

/// Before something is recorded into `list` for an indirect execution (a
/// clamp pass, a binding): the execution held back is recorded first, and
/// the list's run is no longer one the next execution can join without
/// binding again ([`crate::indirect::merge`]).
/// Every 30 s (diagnostics builds; `VICTORY_STUCK_SLOTS=0`: never): up to
/// 16 slots of the queue of textures picked by index that have waited for
/// their memory, or stayed uploaded in part, for more than 300 frames since
/// their write, the longest first, each with what its view is and which
/// 64 KiB blocks of its memory are mapped. Run 39 had about 200 slots
/// waiting for their memory and 9 uploaded in part for its whole length,
/// and nothing said which textures they were or whether a draw reads them
/// (`picked`: shaders pick the slot by index, its record is the queue's;
/// `tabled`: a table read it lately).
#[cfg(feature = "diagnostics")]
fn stuck_slots_line(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_STUCK_SLOTS").is_none_or(|v| v != "0")) {
        return;
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Relaxed);
    if now.saturating_sub(last) < 30_000 || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    const OLDER: u64 = 300;
    let stuck = host.texture_slots_stuck(frame, OLDER, 16);
    if stuck.is_empty() {
        return;
    }
    tracing::info!(
        shown = stuck.len(),
        older_than_frames = OLDER,
        "textures picked by index, the slots that waited longest for their memory or stayed uploaded in part (every 30 s, VICTORY_STUCK_SLOTS=0: none); one line each follows"
    );
    for ((index, frames, looks, mapped_at_upload, due), picked, tabled) in stuck {
        let state = if mapped_at_upload > 0 { "uploaded in part" } else { "waiting for its memory" };
        let view = heap.handle(index).and_then(crate::descriptor::host::keyed_view).map(|(view, _)| view);
        match view {
            Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let first = crate::resource::first_mip(&desc);
                let whole = crate::resource::placed_bytes(&resource).unwrap_or(0);
                let from_first = crate::resource::placed_bytes_from(&resource, first).unwrap_or(whole);
                let mapped = crate::texture::mapped_bytes(address as *const u8, whole as usize);
                let mapped_first = crate::texture::mapped_bytes(address as *const u8, from_first as usize);
                // The first 64 blocks of 64 KiB of its memory (the smaller
                // levels lie first): 'v' all in the runtime's views of
                // physical pages, 'p' partly, 'c' committed memory of
                // another kind (no view; Windows says it is there), '.'
                // neither. A texture whose blocks mix 'v' and 'c' is one
                // the views alone call not all there (upstream #2062,
                // `VICTORY_SPARSE_READS`).
                let blocks: String = (0..whole.div_ceil(64 << 10).min(64))
                    .map(|b| {
                        let at = address + (b << 16);
                        let n = (64u64 << 10).min(whole - (b << 16));
                        match crate::inplace::shown_bytes(at as usize, n as usize) {
                            Some(v) if v >= n => 'v',
                            Some(_) => 'p',
                            None if crate::texture::committed_now(at as *const u8, n as usize) => 'c',
                            None => '.',
                        }
                    })
                    .collect();
                tracing::info!(
                    slot = index,
                    state,
                    frames_since_write = frames,
                    looks,
                    due_in = due.saturating_sub(frame),
                    picked,
                    tabled,
                    address = format_args!("{address:#x}"),
                    width = u64::from(resource[4]) | u64::from(resource[5]) << 32,
                    height = resource[6],
                    levels = resource[7] >> 16,
                    format = resource[8],
                    view_first = first,
                    view_levels = desc[5],
                    view_min_lod = f32::from_bits(desc[7]),
                    whole_bytes = whole,
                    bytes_from_view_first = from_first,
                    mapped_bytes = mapped,
                    mapped_from_view_first = mapped_first,
                    mapped_at_upload,
                    blocks = %blocks,
                    "textures picked by index: a slot that waits"
                );
            }
            other => {
                let kind = match &other {
                    None => "no view now",
                    Some(View::Shader(..)) => "a view of a texture object",
                    Some(View::Placed(..)) => "a placed view of a buffer or unordered access",
                    Some(_) => "another view",
                };
                tracing::info!(slot = index, state, frames_since_write = frames, looks, picked, tabled, kind, "textures picked by index: a slot that waits");
            }
        }
    }
}

fn unsettle_indirect(list: &HostList) {
    list.flush_indirect();
    if let Some((run, _)) = list.indirect_run().as_mut() {
        run.settled = false;
    }
}

/// `DispatchX`: the counts are threads (the console's dispatch initiator bit
/// "use thread dimensions"; DexNom/VIctory bc3cd4b0). Taken for groups, a
/// rehydration stage of the structure builder ran up to 64 times its threads
/// and stored over the structures after its own (runs light-1 to light-9).
const THREAD_DIMENSIONS: u32 = 0x20;

/// `VICTORY_THREAD_DIMENSIONS=0`: such counts are taken for groups, as before.
fn thread_dimensions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THREAD_DIMENSIONS").is_none_or(|v| v != "0"))
}

/// The groups of `size` threads that hold `threads`.
fn dispatch_groups(threads: [u32; 3], size: [u32; 3]) -> [u32; 3] {
    std::array::from_fn(|i| threads[i].div_ceil(size[i]))
}

/// Where a compute pipeline's user data has a word the host computes: the
/// root parameter and the dword in it.
fn compute_word(p: &HostPipeline, kind: u32) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let word = stage.translated().host.user_data.iter().find(|u| u.root == RootType::Other(kind))?;
    Some((param, word.index))
}

#[cfg(test)]
mod thread_tests {
    use super::*;

    #[test]
    fn threads_are_counted_in_the_programs_groups() {
        assert_eq!(dispatch_groups([8847, 1, 1], [64, 1, 1]), [139, 1, 1]);
        assert_eq!(dispatch_groups([74, 1, 1], [64, 1, 1]), [2, 1, 1]);
        assert_eq!(dispatch_groups([32, 1, 1], [32, 1, 1]), [1, 1, 1]);
        assert_eq!(dispatch_groups([0, 12, 9], [64, 4, 4]), [0, 3, 3]);
    }
}

/// A command signature that may be read from every thread.
struct SyncSignature(ID3D12CommandSignature);

// SAFETY: D3D12 command signatures are immutable and free-threaded.
unsafe impl Send for SyncSignature {}
// SAFETY: as above.
unsafe impl Sync for SyncSignature {}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once. The four plain ones (draw, indexed draw, dispatch, mesh dispatch,
/// at their own record sizes) without a lock.
fn host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static PLAIN: [std::sync::OnceLock<Option<SyncSignature>>; 4] = [const { std::sync::OnceLock::new() }; 4];
    let plain = match (kind, stride) {
        (0, 16) => Some(0),
        (1, 20) => Some(1),
        (2, 12) => Some(2),
        (10, 12) => Some(3),
        _ => None,
    };
    if let Some(at) = plain {
        return PLAIN[at].get_or_init(|| make_host_signature(kind, stride).map(SyncSignature)).as_ref().map(|s| s.0.clone());
    }
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let signature = make_host_signature(kind, stride)?;
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// A new host command signature for [`host_signature`].
fn make_host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature refused");
        return None;
    }
    signature
}

/// Gets what a shader reads or writes through a view ready: buffer data
/// copied, textures moved to the state they need.
pub(crate) fn view_kind(view: &View) -> Option<ResourceType> {
    match view {
        View::Shader(..) | View::Placed(false, ..) => Some(ResourceType::Srv),
        View::Unordered(..) | View::Placed(true, ..) => Some(ResourceType::Uav),
        _ => None,
    }
}

/// The host state a depth view needs of its texture: the read state if the
/// view writes no plane the format has (the title's read-only flags), else
/// the write state.
/// shortcut: whole textures have one state, so a view that writes one of
/// two planes counts as writing.
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// A few things, up to `N` of them without memory of the heap: what a draw's
/// tables are gone through with, some six lists a stage.
pub(crate) struct Few<T, const N: usize> {
    few: [T; N],
    len: usize,
    /// All of them, if they are more.
    many: Vec<T>,
}

impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Few { few: [T::default(); N], len: 0, many: Vec::new() }
    }
}

impl<T: Copy, const N: usize> Few<T, N> {
    fn push(&mut self, what: T) {
        if self.many.is_empty() && self.len < N {
            self.few[self.len] = what;
            self.len += 1;
        } else {
            if self.many.is_empty() {
                self.many.extend_from_slice(&self.few);
            }
            self.many.push(what);
        }
    }
}

impl<T, const N: usize> std::ops::Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        if self.many.is_empty() { &self.few[..self.len] } else { &self.many }
    }
}

impl<T, const N: usize> std::ops::DerefMut for Few<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.many.is_empty() { &mut self.few[..self.len] } else { &mut self.many }
    }
}

/// A table made afresh in dynamic slots, in a list ([`State::tables`]).
struct FreshTable {
    first: u32,
    /// The stages (their plans) that told of the textures they read through
    /// it: the one that made it, and the first two others.
    told: [usize; 3],
    /// The list's epoch ([`HostList::epoch`]) at which all its entries that
    /// these readers (a stage's list of what it reads, whether it stores, the
    /// tested depth target) read were brought up to date, and whether that read the
    /// tested depth target.
    epoch: u64,
    ready: Vec<((usize, usize, bool, usize), bool)>,
}

/// Whether a table a list reads again, with nothing changed in the list
/// since, is left as it is (`VICTORY_READY_ONCE=0`: every entry is gone
/// through again at every draw).
fn ready_once() -> bool {
    crate::toggled!("VICTORY_READY_ONCE")
}

/// Whether an entry of a table not made afresh, read again in a list for the
/// same reader with nothing changed in the list since, is left as it is
/// (`VICTORY_TABLE_SAME=1`; off by default: every entry is gone through again
/// at every draw). Not entries read as unordered access. What
/// `VICTORY_READY_ONCE` does for the tables made afresh.
fn table_same() -> bool {
    crate::asked_for!("VICTORY_TABLE_SAME")
}

/// A hash of records' words: 64 bits, two multiplications a record. (The
/// standard library's took 3 % of the recording threads' time.)
#[derive(Default)]
struct RecordHash(u64);

impl RecordHash {
    fn add(&mut self, [a, b, c]: [u32; 3]) {
        let fold = |x: u64, y: u64| {
            let p = u128::from(x) * u128::from(y);
            p as u64 ^ (p >> 64) as u64
        };
        let words = u64::from(a) << 32 | u64::from(b);
        let first = fold(self.0 ^ words ^ 0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        self.0 = fold(first ^ 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47 ^ self.0.rotate_left(23)) ^ first;
    }
}

/// The hash of the `n` records of the table at `table` in the title's heap
/// (all `n` lie inside the heap).
fn records_hash(table: u64, n: u32) -> u64 {
    let mut h = RecordHash::default();
    for k in 0..n {
        let at = table + u64::from(k) * 32;
        // SAFETY: a descriptor slot in title memory.
        h.add(unsafe { (at as *const [u32; 3]).read_unaligned() });
    }
    h.0
}

fn readable(list: &HostList, kind: ResourceType, view: &View) {
    const UNORDERED_ACCESS: u32 = 0x8;
    let placed = crate::descriptor::host::placed_texture(view);
    let view = placed.as_ref().unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    if let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(view) {
        shadow.refresh(list, address, len);
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() || !write_skip() {
                shadow.shader_writes(list, address, len, 0);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let aliased = crate::resource::alias_of(*resource as This)
                .is_some_and(|source| crate::texture::alias(list, *resource as This, source.get()));
            if !aliased
                && let Some(t) = crate::resource::host_copy(*resource as This)
                && t.flags() & 0x7 == 0
            {
                // (A texture the title writes: no target, depth or unordered
                // access, `crate::texture::title_written`.)
                // Of a texture the title placed, the levels the view shows.
                let first = match (&placed, view) {
                    (Some(_), View::Shader(_, Some(desc))) => crate::resource::first_mip(desc),
                    _ => 0,
                };
                crate::texture::upload_from(list, *resource as This, first);
            }
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(*resource as This, false, false);
            // The depth target the draw only tests is read in both ways at
            // once: both read states, which its preparation asks for too.
            let (tested, _) = TESTED_DEPTH.get();
            let state = if tested != 0 && tested == *resource {
                TESTED_DEPTH.set((tested, true));
                DEPTH_READ | SHADER_RESOURCE
            } else {
                SHADER_RESOURCE
            };
            crate::list::ensure_state(list, *resource as This, state);
            // `VICTORY_DUMP_READS=1`: textures shaders read are dumped with the
            // targets too (a pass's input written in an earlier frame, which no
            // pass of the frame writes); only those the card writes (targets,
            // depth, unordered access), not materials. PR #428.
            #[cfg(feature = "diagnostics")]
            {
                static READS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *READS.get_or_init(|| std::env::var_os("VICTORY_DUMP_READS").is_some_and(|v| v == "1"))
                    && crate::resource::host_copy(*resource as This).is_some_and(|t| t.flags() & 0x7 != 0)
                {
                    crate::capture::note_target(*resource as This);
                }
            }
            #[cfg(feature = "diagnostics")]
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some(t) = crate::resource::host_resource(*resource as This)
            {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                if d.Flags.0 & 7 == 0 {
                    tracing::debug!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Some compute-written textures are also read by the title CPU.
            list.texture_written(*resource as This);
            // Unordered access to a depth texture is its colour twin's.
            if !list.twin_use(*resource as This, true, true) {
                crate::list::ensure_state(list, *resource as This, UNORDERED_ACCESS);
            }
        }
        _ => {}
    }
}

/// The pixel shaders whose draws get their slots listed
/// ([`State::slots_text`]): `VICTORY_LIST_SLOTS`, hash prefixes separated
/// by commas. None by default.
#[cfg(feature = "diagnostics")]
fn list_slots() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        std::env::var("VICTORY_LIST_SLOTS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

/// A fingerprint of the 4 KiB of title memory at `at` (FNV-1a, 64 bits; of
/// 4 KiB of zeros it is always the same value, which `slots.py` knows), or
/// "unreadable".
#[cfg(feature = "diagnostics")]
fn print_4k(at: u64) -> String {
    let mut bytes = [0u8; 4096];
    if at == 0 || !crate::host::read_into(at as *const u8, &mut bytes) {
        return "unreadable".into();
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The `bytes` of title memory at `at`: how many are mapped, and the
/// fingerprints of the first and the last 4 KiB (a texture's smallest
/// levels lie first, its largest last).
#[cfg(feature = "diagnostics")]
fn memory_state(at: u64, bytes: u64) -> String {
    let mapped = crate::texture::mapped_bytes(at as *const u8, bytes as usize);
    let last = at + bytes.saturating_sub(4096);
    format!("memory={at:#x} mapped={mapped}/{bytes} first4k={} last4k={}", print_4k(at), print_4k(last))
}

/// Title texture `this` for the frame listing: its size, whether it has a
/// host copy (not made here), its staging buffer's state, whether the host
/// copied into it, and its memory ([`memory_state`]).
#[cfg(feature = "diagnostics")]
fn texture_state(this: This) -> String {
    let Some((at, desc)) = crate::resource::texture_memory(this) else {
        return "not a texture".into();
    };
    // SAFETY: 56 bytes in the description's layout.
    let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
    let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
    let staged = match crate::texture::staged_state(this) {
        Some((uploaded, dirty)) => format!("staged=yes uploaded={uploaded} dirty={dirty}"),
        None => "staged=no".into(),
    };
    format!(
        "{}x{} f{} levels={} host_copy={} {staged} host_written={} title_fills={} {}",
        u64::from(words[4]) | u64::from(words[5]) << 32,
        words[6],
        words[8],
        words[7] >> 16,
        crate::resource::host_made(this).is_some(),
        crate::texture::host_wrote(this as usize),
        crate::resource::title_fills(this),
        memory_state(at as u64, bytes)
    )
}

/// A view of the title's heap for the frame listing: a texture with its
/// state ([`texture_state`]; a placed one that has no resource yet with
/// its memory alone), anything else in a few words.
#[cfg(feature = "diagnostics")]
fn view_state(view: Option<&View>) -> String {
    match view {
        None => "no view".into(),
        Some(View::Placed(false, r, d)) if r[0] != 1 => {
            let address = u64::from(d[10]) | u64::from(d[11]) << 32;
            let state = match crate::resource::texture_at_made(address, r) {
                Some(this) => texture_state(this),
                None => format!(
                    "{}x{} f{} levels={} resource=none {}",
                    u64::from(r[4]) | u64::from(r[5]) << 32,
                    r[6],
                    r[8],
                    r[7] >> 16,
                    memory_state(address, crate::resource::placed_bytes(r).unwrap_or(0))
                ),
            };
            // (Last, so that readers of the older lines still find
            // theirs: the level the view starts at, and how many it shows.)
            format!("placed texture view_format={} {state} view_levels={}+{}", d[0], d[4], d[5] as i32)
        }
        Some(View::Shader(r, d)) if crate::resource::texture_memory(*r as This).is_some() => {
            format!(
                "texture object {r:#x} view_format={} {} view_levels={}",
                d.as_ref().map_or(0, |d| d[0]),
                texture_state(*r as This),
                d.as_ref().map_or("all".to_owned(), |d| format!("{}+{}", d[4], d[5] as i32))
            )
        }
        Some(v) => format!("{v:?}").chars().take(80).collect(),
    }
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // SAFETY: 16 committed bytes of title memory.
            let v = unsafe { (*address as *const [f32; 4]).read_unaligned() };
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds())
        && let Ok(l1) = list.list.cast::<ID3D12GraphicsCommandList1>()
    {
        // SAFETY: an open list on a device that supports depth bounds.
        unsafe { l1.OMSetDepthBounds(min, max) };
    }
}

/// The frame [`PASS_FRAME_NANOS`] counts for, and the nanoseconds its runs
/// of the pass over textures picked by index took ([`texspk_pass_ms`]).
static PASS_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static PASS_FRAME_NANOS: AtomicU64 = AtomicU64::new(0);

/// The milliseconds a frame's runs of the pass over textures picked by index
/// take together at most (`VICTORY_TEXSPK_PASS_MS=<n>`, 1 to 1000; unset or
/// 0: each run within `VICTORY_TEXTURE_STAGE_MS` alone, as before). The
/// slots left wait for the next frame's runs, as those past a run's time do
/// now; runs before a bake keep their own budget.
///
/// The pass runs several times a frame (its own, the early one at the
/// frame's first draw, 16 ms each in the launcher): walking through the
/// world it took 2.2-2.7 s of each 5 seconds in the stretches with frames
/// over 50 ms (3,000 uploads a second, every one through a staging buffer
/// made for it and detiled whole), 0.6-0.9 s in calm ones. With 8 ms (RTX
/// 4090, Ryzen 9 7950X3D, DLSS Quality, no frame cap, the walking route
/// through the first boat mission) the mean went from 39.4 to 47.0 fps.
/// What changes for the picture: a texture picked by index may show a frame
/// or more later in such a burst (its slot shows what it showed until then,
/// `VICTORY_SHOW_NEW_LATER`).
fn texspk_pass_ms() -> Option<u64> {
    static MS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_TEXSPK_PASS_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .map(|ms| ms.min(1000))
    })
}

/// A run's time within the frame's cap of `cap_ms` milliseconds when the
/// frame's runs took `spent_ns` nanoseconds already: no more than `span`.
fn pass_span_left(span: std::time::Duration, cap_ms: u64, spent_ns: u64) -> std::time::Duration {
    let cap = std::time::Duration::from_millis(cap_ms);
    span.min(cap.saturating_sub(std::time::Duration::from_nanos(spent_ns)))
}

/// Effective per-frame texture pass cap in milliseconds from the configured
/// `VICTORY_TEXSPK_PASS_MS` baseline, with `VICTORY_TEXSPK_CAP_SCALE=1`
/// (VIctory-NVIDIA PR #532).
///
/// Cards with > 12 GiB VRAM and free room get twice the baseline cap (capped
/// at 1000 ms) so larger staging budgets can drain, and an active catch-up
/// burst (`on_time >= 1024`, `room`, not pressured) triples the baseline cap
/// instead of being clamped back down to the calm-frame cap. Cards at
/// `<= 12 GiB`, full cards (`!room`), or pressured host RAM keep the baseline
/// cap.
fn texspk_cap_ms(
    base_cap_ms: u64,
    vram_budget: Option<u64>,
    room: bool,
    pressured: bool,
    catchup_active: bool,
) -> u64 {
    const GIB: u64 = 1 << 30;
    if !room || pressured {
        return base_cap_ms;
    }
    let scaled = if catchup_active {
        base_cap_ms.saturating_mul(3)
    } else if vram_budget.is_some_and(|b| b > 12 * GIB) {
        base_cap_ms.saturating_mul(2)
    } else {
        base_cap_ms
    };
    scaled.min(1000)
}

/// Per-frame texture staging byte budget scaled from the adapter's local VRAM
/// budget (`None` keeps the 192 MiB 12 GiB baseline).
fn staging_budget_per_frame(vram_budget: Option<u64>) -> u64 {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    match vram_budget {
        Some(budget) if budget <= 6 * GIB => 96 * MIB,
        Some(budget) if budget >= 20 * GIB => 384 * MIB,
        Some(budget) if budget > 12 * GIB => 256 * MIB,
        _ => 192 * MIB,
    }
}

#[cfg(test)]
mod tests {
    use super::staging_budget_per_frame;

    /// Hardware ray tracing: the title structure behind a program's
    /// top-level slot is the one its descriptor names, found at the heap
    /// index the program's own arithmetic gives (table start, byte offset,
    /// a root constant shifted); nothing is named where the table or the
    /// constant is not set, the place holds another kind of view, or the
    /// index leaves the heap.
    #[test]
    fn a_top_level_slot_names_the_structure_of_the_titles_descriptor() {
        use super::{Root, State};
        use victory_shader::emit::{SLOT_TLAS_0, SLOT_TLAS_1, SLOT_TLAS_2, TopLevelView};
        const STRUCTURE: u32 = super::D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
        let heap = crate::descriptor::test_view_heap(64);
        let start = crate::descriptor::heap(heap).start;
        // The title's views: a structure at slot 5 and another at slot 9, a texture at slot 6.
        let structure = |address: u64| [0u32, STRUCTURE, 0x1688, 0, address as u32, (address >> 32) as u32, 0, 0, 0, 0];
        crate::descriptor::create_srv(std::ptr::null(), std::ptr::null(), &structure(0x12_3456_7800), start + 5 * 32);
        crate::descriptor::create_srv(std::ptr::null(), std::ptr::null(), &structure(0x9_0000_0100), start + 9 * 32);
        crate::descriptor::create_srv(std::ptr::null(), std::ptr::null(), &[28, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0], start + 6 * 32);
        let mut state = State::default();
        state.heaps[0] = heap as usize;
        // Root 2: a table that starts at slot 4. Root 3: constants.
        state.compute = vec![Root::None, Root::None, Root::Table(start + 4 * 32), Root::Constants(vec![7, 5])];
        let views = [
            // slot 4 + 32 bytes = 5
            TopLevelView { slot: SLOT_TLAS_0, table_slot: Some(2), byte_offset: 32, index: None },
            // the heap itself: 4 * 32 bytes + (5 << 5) = slot 9
            TopLevelView { slot: SLOT_TLAS_1, table_slot: None, byte_offset: 4 * 32, index: Some((3, 1, 5)) },
            // slot 4 + 64 bytes = 6: a texture
            TopLevelView { slot: SLOT_TLAS_2, table_slot: Some(2), byte_offset: 64, index: None },
        ];
        assert_eq!(state.top_level_named(&views, SLOT_TLAS_0, true), Some(0x12_3456_7800));
        assert_eq!(state.top_level_named(&views, SLOT_TLAS_1, true), Some(0x9_0000_0100));
        assert_eq!(state.top_level_named(&views, SLOT_TLAS_2, true), None, "not a structure view");
        // The graphics side has neither table nor constants.
        assert_eq!(state.top_level_named(&views, SLOT_TLAS_0, false), None);
        assert_eq!(state.top_level_named(&views, SLOT_TLAS_1, false), None);
        // No entry for the slot; an empty slot of the heap; past the heap's end.
        assert_eq!(state.top_level_named(&views[..1], SLOT_TLAS_1, true), None);
        let empty = [TopLevelView { slot: SLOT_TLAS_0, table_slot: Some(2), byte_offset: 3 * 32, index: None }];
        assert_eq!(state.top_level_named(&empty, SLOT_TLAS_0, true), None);
        let past = [TopLevelView { slot: SLOT_TLAS_0, table_slot: Some(2), byte_offset: 100 * 32, index: None }];
        assert_eq!(state.top_level_named(&past, SLOT_TLAS_0, true), None);
    }

    /// A console sample mask has 16 bits a pixel of the quad: a pixel is kept
    /// by its sample 0 (VIctory-NVIDIA PR #1407).
    #[test]
    fn a_sample_mask_keeps_pixels_by_their_first_sample() {
        use super::pixels_of;
        assert_eq!(pixels_of(u64::MAX), None, "all four: no masked pipeline");
        assert_eq!(pixels_of(0x0001_0001_0001_0001), None, "sample 0 of each");
        assert_eq!(pixels_of(0), Some(0));
        assert_eq!(pixels_of(0x0000_0000_0000_ffff), Some(0b0001));
        assert_eq!(pixels_of(0xffff_0000_0000_ffff), Some(0b1001));
        assert_eq!(pixels_of(0x0000_ffff_ffff_0000), Some(0b0110));
        // (other samples of a pixel do not keep it: host targets have one)
        assert_eq!(pixels_of(0xfffe_ffff_ffff_ffff), Some(0b0111));
    }

    #[test]
    fn a_frames_pass_runs_share_the_texspk_cap() {
        use super::pass_span_left;
        use std::time::Duration;
        let ms = Duration::from_millis;
        // The first run of a frame: the run's own time, or the cap if less.
        assert_eq!(pass_span_left(ms(16), 8, 0), ms(8));
        assert_eq!(pass_span_left(ms(4), 8, 0), ms(4));
        // Later runs: what the frame has left.
        assert_eq!(pass_span_left(ms(16), 8, 5_000_000), ms(3));
        // Spent: nothing (the run stops at its first slot).
        assert_eq!(pass_span_left(ms(16), 8, 9_000_000), Duration::ZERO);
    }

    #[test]
    fn texspk_cap_scales_with_vram_and_catchup() {
        use super::texspk_cap_ms;
        const GIB: u64 = 1 << 30;
        // 12 GiB baseline keeps 8 ms when calm and scales to 24 ms on catchup.
        assert_eq!(texspk_cap_ms(8, Some(12 * GIB), true, false, false), 8);
        assert_eq!(texspk_cap_ms(8, Some(12 * GIB), true, false, true), 24);
        // >12 GiB (e.g. 16 GiB RTX 5080) with room doubles calm cap to 16 ms, 24 ms on catchup.
        assert_eq!(texspk_cap_ms(8, Some(16 * GIB), true, false, false), 16);
        assert_eq!(texspk_cap_ms(8, Some(16 * GIB), true, false, true), 24);
        // Full card or host-RAM pressure never expands the cap.
        assert_eq!(texspk_cap_ms(8, Some(16 * GIB), false, false, true), 8);
        assert_eq!(texspk_cap_ms(8, Some(16 * GIB), true, true, true), 8);
        // Clamped at 1000 ms.
        assert_eq!(texspk_cap_ms(600, Some(16 * GIB), true, false, true), 1000);
    }

    #[test]
    fn staging_budget_scales_with_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        assert_eq!(staging_budget_per_frame(None), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(4 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(6 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(8 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(12 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(13 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(14 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(16 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(20 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(24 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(32 * GIB)), 384 * MIB);
    }

    /// The bake's decoration records: the range at byte 0x78 of its
    /// constants, only a plausible one.
    #[test]
    fn a_bakes_record_range_is_read_at_0x78() {
        use super::bake_record_range;
        let mut constants = vec![0u32; 0x80 / 4];
        assert_eq!(bake_record_range(&constants), None);
        constants[0x78 / 4] = 3;
        constants[0x7c / 4] = 7;
        assert_eq!(bake_record_range(&constants), Some((3, 7)));
        // Empty, reversed, implausibly long, or not there.
        constants[0x7c / 4] = 3;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 2;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 3 + 257;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 3 + 256;
        assert_eq!(bake_record_range(&constants), Some((3, 259)));
        assert_eq!(bake_record_range(&constants[..0x78 / 4 + 1]), None);
    }

    /// Slot numbers among a bake's words: each once in the order they come,
    /// not 0, only those that hold a texture view, at most 1,024.
    #[test]
    fn bake_candidates_are_texture_slots_once() {
        use super::bake_candidates;
        let words = vec![12, 0, 9, 12, 0x3f80_0000, 5, 9, 7];
        assert_eq!(bake_candidates(words, |w| w < 1000 && w != 7), vec![12, 9, 5]);
        let many: Vec<u32> = (1..3000).rev().collect();
        let got = bake_candidates(many, |_| true);
        assert_eq!(got.len(), 1024);
        assert_eq!(got.first(), Some(&2999));
        assert!(bake_candidates(vec![0, 0], |_| true).is_empty());
    }
}

#[cfg(test)]
mod table_same_tests {
    use super::{SAME_MOST, SameEntry, same_at, same_known, same_note};
    use victory_shader::ResourceType;

    /// What `VICTORY_TABLE_SAME=1` remembers of a table entry: known at the
    /// epoch it was noted at for the very same entry and reader, and for
    /// nothing else: another record in the slot, another reader, another
    /// epoch. A later entry in the same place takes it.
    #[test]
    fn an_entry_is_known_for_its_epoch_record_and_reader_alone() {
        let key = |handle: u64, word: u64, kind, depth: usize| -> SameEntry {
            (handle, 0x1000, (kind, false, true), [word, 2, 3, 4], depth)
        };
        let a = key(0x7000_0020, 0x11, ResourceType::Srv, 0);
        assert_eq!(same_known(&a, 5), None);
        same_note(a, 5, true);
        assert_eq!(same_known(&a, 5), Some(true), "whether it read the tested depth is kept");
        assert_eq!(same_known(&a, 6), None, "the list changed something since");
        assert_eq!(same_known(&key(0x7000_0020, 0x12, ResourceType::Srv, 0), 5), None, "the title wrote the slot");
        assert_eq!(same_known(&key(0x7000_0020, 0x11, ResourceType::Sampler, 0), 5), None, "read as something else");
        assert_eq!(same_known(&key(0x7000_0020, 0x11, ResourceType::Srv, 0x99), 5), None, "another tested depth");
        let mut stores = a;
        stores.2.1 = true;
        assert_eq!(same_known(&stores, 5), None, "a stage that stores");
        // Entries 32 bytes apart with records of their own do not all land
        // in one place, and whatever lands on another's place is told apart.
        let table: Vec<SameEntry> = (0..64u64).map(|k| key(0x7000_1000 + k * 32, 0x5256_5476 + (k << 32), ResourceType::Srv, 0)).collect();
        let places: std::collections::HashSet<usize> = table.iter().map(same_at).collect();
        assert!(places.len() > 32 && places.iter().all(|&p| p < SAME_MOST), "{} places", places.len());
        for e in &table {
            same_note(*e, 7, false);
        }
        let known = table.iter().filter(|e| same_known(e, 7) == Some(false)).count();
        assert_eq!(known, places.len(), "one entry a place");
        assert!(table.iter().all(|e| same_known(e, 8).is_none()));
    }
}

#[cfg(test)]
mod root_same_tests {
    use super::State;

    /// `len` bytes of memory of our own registered as a title buffer (never
    /// freed: the copy stays registered).
    pub(super) fn title_buffer(resource: usize, len: usize) -> usize {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        // SAFETY: memory of our own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        crate::shadow::register(resource, base as u64, len as u64);
        base
    }

    /// With `VICTORY_ROOT_SAME=1` a root view the list bound before is bound
    /// at the same host address and asks nothing; after the list records a
    /// write to title memory, and in another host list, its refresh is
    /// asked again.
    #[test]
    fn a_root_view_bound_again_asks_its_refresh_once_until_a_title_write() {
        let Some(host) = crate::host::host() else {
            return;
        };
        const LEN: usize = 1 << 20;
        let base = title_buffer(0x1722, LEN);
        let (list, other) = (host.new_list().unwrap(), host.new_list().unwrap());
        let mut s = State::default();
        let at = (base + 0x1000) as u64;
        let first = s.root_view_again(&list, at, true).expect("a view of the buffer");
        assert_eq!(super::root_view(&other, at, true), Some(first), "the address the lookup gives");
        assert_eq!(list.refreshes_asked(), [(base + 0x1000, LEN - 0x1000)]);
        for _ in 0..3 {
            assert_eq!(s.root_view_again(&list, at, true), Some(first));
        }
        assert_eq!(list.refreshes_asked().len(), 1, "bound again without asking");
        // A constant view of the same address is another view: 64 KiB.
        assert_eq!(s.root_view_again(&list, at, false), Some(first));
        assert_eq!(list.refreshes_asked(), [(base + 0x1000, LEN - 0x1000), (base + 0x1000, 1 << 16)]);
        // The list records a copy into title memory: what it brought up to
        // date before is not any more, and the view asks again.
        list.defer_copy((base + 0x2000) as *mut u8, base as *const u8, 16);
        assert_eq!(s.root_view_again(&list, at, true), Some(first));
        assert_eq!(list.refreshes_asked().len(), 3, "asked again after a title write");
        assert_eq!(s.root_view_again(&list, at, true), Some(first));
        assert_eq!(list.refreshes_asked().len(), 3);
        // The state goes on in another host list: asked there.
        assert_eq!(s.root_view_again(&other, at, true), Some(first));
        assert_eq!(other.refreshes_asked(), [(base + 0x1000, LEN - 0x1000)]);
        // A constant buffer not on 256 bytes is copied to scratch, each
        // time anew as far as this goes (the list knows its fills).
        assert!(s.root_view_again(&list, at + 16, false).is_some());
        assert!(!s.root_views.contains_key(&(at + 16, 0)));
        list.close();
        other.close();
    }
}

#[cfg(test)]
mod root_tail_tests {
    use super::State;

    /// With `VICTORY_ROOT_TAILS=1` a tail at or above one the list asked
    /// for asks nothing, a lower one asks only up to it, and after a write
    /// to title memory recorded in the list every tail is asked anew.
    /// Without the switch each is asked whole.
    #[test]
    fn a_tail_asks_only_what_no_earlier_tail_of_the_list_covers() {
        let Some(host) = crate::host::host() else {
            return;
        };
        const LEN: usize = 1 << 20;
        let base = super::root_same_tests::title_buffer(0x1723, LEN);
        let copy = crate::shadow::find(base as u64, 1).expect("a copy");
        let list = host.new_list().unwrap();
        let mut s = State::default();
        let mut tail = |at: usize, less: bool| {
            State::refresh_tail(&mut s.root_tails, &list, &copy, (base + at) as u64, less);
            list.refreshes_asked()
        };
        let whole = |at: usize| (base + at, LEN - at);
        assert_eq!(tail(0x4000, true), [whole(0x4000)]);
        assert_eq!(tail(0x4000, true).len(), 1, "the same tail again");
        assert_eq!(tail(0x9000, true).len(), 1, "a tail inside it");
        assert_eq!(tail(0x1000, true), [whole(0x4000), (base + 0x1000, 0x3000)], "a lower one, up to it");
        assert_eq!(tail(0x2000, true).len(), 2, "now covered too");
        // A copy into title memory: asked anew, whole.
        list.defer_copy((base + 0x8000) as *mut u8, base as *const u8, 16);
        assert_eq!(tail(0x9000, true).last(), Some(&whole(0x9000)));
        assert_eq!(tail(0x9000, true).len(), 3);
        // Without the switch: whole, whatever was asked (the list itself
        // leaves out only the very same range).
        assert_eq!(tail(0xa000, false).last(), Some(&whole(0xa000)));
        assert_eq!(tail(0xa000, false).len(), 4);
        list.close();
    }
}

#[cfg(test)]
mod quiet_wait_tests {
    use super::State;

    /// What `VICTORY_QUIET_WAITS=1` leaves out: a full wait with nothing
    /// that writes recorded since the host list's last one. The first wait
    /// of a host list, and of the same list after its reset, is never one
    /// of those, nor is the wait after a dispatch, a draw whose shaders are
    /// not known, a copy, or other work.
    #[test]
    fn a_wait_is_quiet_only_after_a_wait_and_nothing_that_writes() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let (Ok(list), Ok(other)) = (host.new_list(), host.new_list()) else {
            return;
        };
        let mut s = State::default();
        assert!(s.wait_after_writes(&list), "the first wait of a host list is kept");
        assert!(!s.wait_after_writes(&list));
        assert!(!s.wait_after_writes(&list));
        let writers: [(&str, fn(&mut State)); 4] = [
            ("a dispatch", |s| s.buffers_written()),
            ("a draw of a pipeline not known", |s| s.drew(None)),
            ("a copy into a buffer", |s| s.copied()),
            ("a copy, clear or resolve", |s| s.wrote()),
        ];
        for (what, record) in writers {
            record(&mut s);
            assert!(s.wait_after_writes(&list), "the wait after {what} is kept");
            assert!(!s.wait_after_writes(&list), "the wait after that one and nothing else is not");
        }
        // The state goes on in another host list (a list cut at a wait for
        // a memory value): what the last one waited for says nothing there.
        assert!(s.wait_after_writes(&other));
        assert!(!s.wait_after_writes(&other));
        // With the switch off every wait is recorded.
        assert!(!super::quiet_waits());
        assert!(s.wait_needed(&other));
        list.close();
        other.close();
        host.execute(&[&list, &other]);
        list.reset();
        assert!(s.wait_after_writes(&list), "a reset list waits first again");
    }
}

#[cfg(test)]
mod record_hash_tests {
    use super::{Few, RecordHash};

    #[test]
    fn a_few_things_are_kept_in_order_however_many() {
        for n in 0..10u32 {
            let mut few: Few<u32, 4> = Few::default();
            (0..n).for_each(|i| few.push(n - i));
            assert_eq!(few.to_vec(), (0..n).map(|i| n - i).collect::<Vec<_>>());
            few.sort_unstable();
            assert_eq!(few.to_vec(), (1..=n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn records_that_differ_hash_apart() {
        let of = |records: &[[u32; 3]]| {
            let mut h = RecordHash::default();
            records.iter().for_each(|r| h.add(*r));
            h.0
        };
        let mut seen = std::collections::HashSet::new();
        // One record, one word or two of it different; runs of zeros; order.
        for a in 0..64u32 {
            for b in 0..64u32 {
                for c in [0, 1, 0x8000_0000, u32::MAX] {
                    assert!(seen.insert(of(&[[a, b, c]])));
                    assert!(seen.insert(of(&[[1, 2, 3], [a, b, c]])));
                    assert!(seen.insert(of(&[[a, b, c], [1, 2, 3], [0, 0, 0]])));
                }
            }
        }
        assert!(seen.insert(of(&[])));
        // (One record of zeros is among the above.)
        let zeros: Vec<u64> = (2..100).map(|n| of(&vec![[0; 3]; n])).collect();
        assert!(zeros.iter().all(|h| seen.insert(*h)));
    }
}

#[cfg(test)]
mod exact_table_tests {
    use super::{EXACT_TABLE_MOST, TablePlan};
    use victory_shader::resource::RootIndexedView;
    use victory_shader::{ResourceType, RootType, UsedResource};

    fn named(slot: u8, entries: &[u32]) -> Vec<UsedResource> {
        entries
            .iter()
            .map(|&k| UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: k * 8,
                lower_bound: k,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot,
            })
            .collect()
    }

    /// A table read counts as exact (slot eviction may take what its slots
    /// show) only if the shader names every entry of it, indexes none by a
    /// constant, no other stage reads further, and it is not a big one: a
    /// read through any other may lie over slots shaders pick by index.
    #[test]
    fn only_a_table_its_shader_names_all_of_is_exact() {
        let plan = TablePlan::new(&named(0, &[0, 1, 2]), &[]);
        let group = &plan.groups[0];
        assert!(group.exact(3, 3));
        assert!(!group.exact(3, 5), "another stage reads further");
        assert!(!group.exact(4, 4), "an entry no one names");
        // A gap in what the shader names.
        let gap = TablePlan::new(&named(0, &[0, 2]), &[]);
        assert!(!gap.groups[0].exact(3, 3));
        // Indexed by a root constant: a pick by index through the table.
        let index = RootIndexedView { table_slot: 0, constant_slot: 1, constant_dword: 0, byte_offset: 0, shift: 5 };
        let indexed = TablePlan::new(&named(0, &[0, 1, 2]), &[index]);
        assert!(!indexed.groups[0].exact(3, 3));
        // A big table, all of it named.
        let all: Vec<u32> = (0..=EXACT_TABLE_MOST).collect();
        let big = TablePlan::new(&named(0, &all), &[]);
        assert!(!big.groups[0].exact(EXACT_TABLE_MOST + 1, EXACT_TABLE_MOST + 1));
        let most = TablePlan::new(&named(0, &all[..EXACT_TABLE_MOST as usize]), &[]);
        assert!(most.groups[0].exact(EXACT_TABLE_MOST, EXACT_TABLE_MOST));
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod other_book_tests {
    use super::OtherBook;

    /// A slot made from another record than the title's is old once it was
    /// found so, with that same record, at a look far enough back; one the
    /// title wrote again starts anew, one that shows its record, or none,
    /// or has none, is forgotten.
    #[test]
    fn a_slot_that_stays_on_another_record_is_found_at_the_second_look() {
        let mut book = OtherBook::default();
        // Slot 3 shows record 0x30 where the title has 0x31; slot 4 shows
        // its record; slot 5 shows nothing; slot 6 has no record.
        let first = [(3, 0x30, 0x31), (4, 0x40, 0x40), (5, 0, 0x50), (6, 0x60, 0)];
        assert_eq!(book.look(100, 60, first), (1, vec![]));
        // 150 frames on: slot 3 is still so (old); slot 7 is new.
        let (kept, old) = book.look(250, 60, [(3, 0x30, 0x31), (7, 0x70, 0x71)]);
        assert_eq!((kept, old), (2, vec![(3, 0x30, 0x31, 100)]));
        // The title writes slot 3 again (record 0x32): it starts anew;
        // slot 7 is old now.
        let (kept, old) = book.look(400, 60, [(3, 0x30, 0x32), (7, 0x70, 0x71)]);
        assert_eq!((kept, old), (2, vec![(7, 0x70, 0x71, 250)]));
        // Slot 7 shows its record: forgotten, and anew if it comes back.
        assert_eq!(book.look(550, 60, [(7, 0x71, 0x71)]), (0, vec![]));
        assert_eq!(book.look(700, 60, [(7, 0x70, 0x71)]), (1, vec![]));
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod slot_texture_tests {
    use super::SlotTexture;

    /// A head texture as a line of `VICTORY_BAKE_LOG` says it, in the cases
    /// the line is read for.
    fn head() -> SlotTexture {
        SlotTexture {
            slot: 12345,
            class: "current",
            kind: 'p',
            address: 0xbc12_3400_0000,
            width: 2048,
            height: 2048,
            format: 99,
            levels: 12,
            view_first: 0,
            view_levels: 12,
            view_min_lod: 0.0,
            copy: Some((0, Some(0))),
            bytes: 5_636_096,
            mapped: 5_636_096,
            host_wrote: false,
            title_fills: true,
            shows: "it",
            handle: 0,
            key: 7,
        }
    }

    #[test]
    fn a_source_is_said_in_one_piece_of_the_line() {
        assert_eq!(
            head().text(),
            "12345:current p 2048x2048 f99 L12 @0xbc1234000000 view 0+12 lod 0 copy 0/0 mapped 5636096/5636096 shows it"
        );
        let none = SlotTexture { slot: 7, class: "no-record", kind: '-', ..Default::default() };
        assert_eq!(none.text(), "7:no-record no texture view");
        // A texture object the host copied a bake into, viewed whole.
        let baked = SlotTexture {
            kind: 'o',
            class: "host-published",
            view_levels: u32::MAX,
            copy: Some((0, None)),
            host_wrote: true,
            ..head()
        };
        assert_eq!(
            baked.text(),
            "12345:host-published o 2048x2048 f99 L12 @0xbc1234000000 view 0+all lod 0 copy 0/not-noted host-wrote shows it"
        );
    }

    #[test]
    fn low_is_a_source_the_bake_cannot_read_whole() {
        // Whole on the card and shown: not low.
        assert!(!head().low());
        // The slot shows the neutral texture or another record.
        assert!(SlotTexture { shows: "nothing", ..head() }.low());
        assert!(SlotTexture { shows: "another", ..head() }.low());
        // The title's view starts below the top level, or clamps.
        assert!(SlotTexture { view_first: 3, view_levels: 9, copy: Some((3, Some(3))), ..head() }.low());
        assert!(SlotTexture { view_min_lod: 2.0, ..head() }.low());
        // The host copy begins below the view's first level, was filled
        // from a lower level, or never.
        assert!(SlotTexture { copy: Some((2, Some(2))), ..head() }.low());
        assert!(SlotTexture { copy: Some((0, Some(3))), ..head() }.low());
        assert!(SlotTexture { copy: None, ..head() }.low());
        // No upload noted what the copy was filled from: not known, not low
        // (a texture read through tables; run 48's slot 30).
        assert!(!SlotTexture { copy: Some((0, None)), ..head() }.low());
        // One level of a target of the bake's own, viewed below the top.
        assert!(!SlotTexture { kind: 'o', view_first: 3, view_levels: 1, copy: Some((0, None)), title_fills: false, ..head() }.low());
        // A texture the host copied into or renders to is never filled
        // from title memory: that alone is not low.
        assert!(!SlotTexture { copy: Some((0, None)), host_wrote: true, ..head() }.low());
        assert!(!SlotTexture { copy: Some((0, None)), title_fills: false, ..head() }.low());
        // No texture view: nothing to say of levels.
        assert!(!SlotTexture { kind: '-', ..Default::default() }.low());
    }
}
