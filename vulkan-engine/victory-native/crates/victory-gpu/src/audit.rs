//! The texture audit (`VICTORY_TEXTURE_AUDIT`, on in builds with
//! diagnostics; `=0` off): for the textures that are drawn, whether the
//! card's copy holds what the title's memory holds now.
//!
//! Block noise on textures, and textures that never load, have two kinds of
//! cause, and a title run must tell which:
//! - the card's copy differs from what title memory holds now: a write the
//!   renderer was not told of, or an upload taken before the data arrived;
//! - the card's copy matches title memory and the picture is still wrong:
//!   decoding, detiling, format, level or layout, or title memory that is
//!   not texture data yet when it is drawn.
//!
//! When a texture's staging buffer is filled from title memory for an
//! upload (`crate::texture::Staging::detile`, every path of it) a
//! fingerprint of those bytes is taken ([`crate::texture::fingerprint`]'s,
//! the one the pass over textures picked by index compares with) and kept
//! with how the renderer came to read them then ([`Told`]). A thread of its
//! own looks at the textures drawn, a bounded number at a time, round
//! robin, and compares the fingerprint of their memory now with that one.
//! A texture found different is followed: uploaded again (the renderer
//! caught up), or still different later with its memory steady and no
//! upload (missed), or still changing.
//!
//! "Drawn" is what the renderer knows: a texture read through a table, if a
//! list sampled it lately; a texture picked by index, while its host copy
//! lives (no use of one is seen). The latter takes in host copies nothing
//! shows any more, whose title memory the title has given to other data
//! since: in run 23 such copies were 60,323 of the 78,599 followed at the
//! end, and its 118,163 "different, picked by index" did not say which were
//! which. So each texture found different, and each said steady, is said
//! by what the renderer knows of it then ([`Class`]): its copy let go; held
//! by no slot and no list (not drawn); its memory not all mapped; written
//! by the host GPU; told of a write since its upload (DirectStorage's into
//! physical pages, or the runtime's maps, unmaps and writes and the host's
//! copies: [`noted_write`]); or nothing told, a placed view's or a texture
//! object's (the title's CPU wrote it, or a writer nobody hears). Only the
//! last two, and the told ones that stay so, are host copies a shader may
//! read with bytes the title's memory no longer holds.
//!
//! Lines: `texture audit:` every 5 seconds (totals since the start and
//! since the line before), a second one with the different ones by class,
//! and one per texture found different, and per outcome of those (the
//! first 50 of each class for the different and the steady ones and then 6
//! a minute each, the first 200 of the others), with the texture's size, format and levels as they
//! were when its staging buffer was made.
//! `VICTORY_TEXTURE_AUDIT_DUMP=N` also writes the first N textures found
//! different and the first N found matching into `texture-audit/` under
//! the capture folder (`VICTORY_CAPTURE`): their top level as title memory
//! holds it now and as the staging buffer holds it (what was uploaded), as
//! DDS files, with a text file of what is known of them. These are the
//! title's assets: they stay with the run.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};

use windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT;

/// How the renderer came to read a texture's memory for an upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub(crate) enum Told {
    /// None of the below was noted.
    #[default]
    Other = 0,
    /// The staging buffer's first filling.
    First,
    /// The write watch said the memory was written.
    Watch,
    /// The guard of view memory saw a write.
    Guard,
    /// Nothing told of it: the hash every eighth frame (or every frame,
    /// hot) found it changed.
    Hash,
    /// Partly mapped: read again at most every 30 frames.
    Partial,
    /// Read through the kernel while the runtime remapped title memory.
    Kernel,
    /// A one-shot bake's exact refresh.
    Bake,
    /// The pass over textures picked by index (a slot written, memory
    /// mapped or noted written, or its own look again), one upload.
    Pass,
}

impl Told {
    const ALL: [Told; 9] =
        [Told::Other, Told::First, Told::Watch, Told::Guard, Told::Hash, Told::Partial, Told::Kernel, Told::Bake, Told::Pass];

    fn name(self) -> &'static str {
        match self {
            Told::Other => "other",
            Told::First => "first upload",
            Told::Watch => "write watch",
            Told::Guard => "guard of view memory",
            Told::Hash => "never (found by hashing)",
            Told::Partial => "partly mapped, read again",
            Told::Kernel => "read through the kernel while remapping",
            Told::Bake => "bake",
            Told::Pass => "index pass (slot write, remap or its look again)",
        }
    }
}

thread_local! {
    /// Set by a refresh before it detiles: why it reads the memory.
    static TOLD: std::cell::Cell<Told> = const { std::cell::Cell::new(Told::Other) };
}

/// The refresh on this thread reads a texture's memory because of `told`
/// (for the next [`detiled`]).
pub(crate) fn told(told: Told) {
    TOLD.set(told);
}

/// Whether the audit runs (`VICTORY_TEXTURE_AUDIT=0`: no).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_AUDIT").is_none_or(|v| v != "0"))
}

/// `VICTORY_TEXTURE_AUDIT_DUMP`: how many textures found different, and how
/// many found matching, are written out (0: none).
fn dump_most() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_TEXTURE_AUDIT_DUMP").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    })
}

/// Who draws a texture, as its staging buffer says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A draw samples it through a table.
    Table,
    /// Shaders pick it by index (the pass uploaded it), and no table.
    Index,
    /// The pass uploaded it, and a table samples it too.
    Both,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Table => "table",
            Kind::Index => "picked by index",
            Kind::Both => "picked by index and through a table",
        }
    }
}

/// What a staging buffer tells the audit of itself and its texture.
pub(crate) struct Facts {
    /// Title memory read for an upload, and its bytes.
    pub(crate) memory: u64,
    pub(crate) read: u64,
    /// The top level's place in the staging buffer, its rows, and where the
    /// buffer is mapped (for a dump).
    pub(crate) top: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pub(crate) rows: u32,
    pub(crate) data: usize,
    pub(crate) layout: victory_formats::texture::Layout,
    /// Levels of the title's texture, the first one read, the host copy's.
    pub(crate) mips: u32,
    pub(crate) first: u32,
    pub(crate) level0: u32,
}

/// What [`Entry::used`] reads: when a list last sampled the texture
/// (`crate::host::moment`), 0 unknown, and the kind.
pub(crate) trait Staged: Send + Sync {
    fn used(&self) -> u64;
    fn kind(&self) -> Kind;
    fn facts(&self) -> Facts;
}

/// Where a texture found different stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Not looked at since its last upload.
    Fresh,
    /// Found matching since.
    Matched,
    /// Found different at `frame` (memory's fingerprint then `now`); whether
    /// it was told as steady already, and changing.
    Differs { frame: u64, now: u64, steady: bool, moving: bool },
}

/// What the audit keeps of a texture's description, taken when a staging
/// buffer is made for it: the lines say it after the buffer is gone (one
/// made by the pass over textures picked by index serves one upload and is
/// let go when it has run, so run 23's lines of such textures said width 0,
/// height 0, format 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Desc {
    width: u32,
    height: u32,
    /// The host copy's DXGI format.
    format: i32,
    element_bytes: u32,
    block: u32,
    tiling: u32,
    /// Levels of the title's texture, and the first one read.
    levels: u32,
    first: u32,
}

impl Desc {
    /// Not known (no staging buffer was there to say).
    const NONE: Desc =
        Desc { width: 0, height: 0, format: 0, element_bytes: 0, block: 0, tiling: u32::MAX, levels: 0, first: 0 };

    fn of(facts: &Facts) -> Desc {
        let d = facts.layout.desc;
        Desc {
            width: d.width,
            height: d.height,
            format: facts.top.Footprint.Format.0,
            element_bytes: d.element_bytes,
            block: d.block,
            tiling: d.swizzle.0,
            levels: facts.mips,
            first: facts.first,
        }
    }
}

/// A host copy of a title texture the audit follows.
struct Entry {
    /// The host copy's (and its staging buffers') note of what it holds:
    /// alive while the copy is.
    holds: Weak<crate::resource::Holds>,
    /// Its newest staging buffer.
    staging: Weak<dyn Staged>,
    /// The host copy itself (whether a slot or a list holds it: [`observe`]),
    /// the title texture, and whether that is one of the title's placed
    /// views (`crate::resource::is_placed`; else a texture object).
    copy: Weak<crate::resource::HostTexture>,
    resource: usize,
    placed: bool,
    desc: Desc,
    /// The fingerprint the pass over textures picked by index took of the
    /// memory when it recorded an upload, and the frame ([`pass_print`]),
    /// until the upload's own bytes are noted; or the bytes' fingerprint of
    /// such an upload until the pass's comes.
    pass_print: Option<(u64, u64)>,
    pass_upload: Option<u64>,
    memory: u64,
    read: u64,
    kind: Kind,
    /// The fingerprint of the bytes of its last upload, and whether every
    /// byte that looked at was zero; how it was told; the frame.
    print: u64,
    zeros: bool,
    told: Told,
    frame: u64,
    /// Its first upload's frame, and uploads since.
    first_frame: u64,
    uploads: u32,
    /// Its bytes changed again within [`SETTLE_FRAMES`] of its first upload.
    unsettled: bool,
    state: State,
}

/// Frames after a texture's first upload within which another upload of
/// other bytes says the first was taken before its data had settled.
const SETTLE_FRAMES: u64 = 30;

/// Frames after which a texture found different, its memory unchanged
/// since and no upload made, counts as steady: missed.
const STEADY_FRAMES: u64 = 12;

/// Per-texture lines of each kind at most.
const LINES: u64 = 200;

/// The textures followed, by their host copy's note
/// ([`crate::resource::HostTexture::holds`]), and the order the thread that
/// looks takes them in.
#[derive(Default)]
struct Table {
    entries: HashMap<usize, Entry>,
    order: Vec<usize>,
    next: usize,
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

/// Counts since the start, by [`C`].
static COUNTS: [AtomicU64; C::COUNT] = [const { AtomicU64::new(0) }; C::COUNT];

/// Differing ones by how their last upload was told ([`Told`]).
static DIFFER_TOLD: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

#[derive(Clone, Copy)]
#[repr(usize)]
enum C {
    /// Uploads noted, and the microseconds taken noting them (the
    /// threads that upload).
    Uploads,
    UploadUs,
    /// Uploads whose bytes looked all zero, textures uploaded again within
    /// [`SETTLE_FRAMES`] of their first upload with other bytes.
    Zeros,
    Unsettled,
    /// Looks, textures drawn looked at, the microseconds of looking (the
    /// thread of its own), textures not drawn passed over.
    Looks,
    LookUs,
    Idle,
    /// Of the looks after an upload: matching, different.
    Matched,
    Differs,
    /// Of the different ones: uploaded again later (and the frames that
    /// took, summed), still different with memory steady and no upload,
    /// changing still, back to what was uploaded.
    Reuploaded,
    ReuploadFrames,
    Steady,
    Moving,
    Back,
    /// Of the different ones: by kind (table, index, both); found in the
    /// first 30 frames after the upload, 30 to 300, later.
    DiffTable,
    DiffIndex,
    DiffBoth,
    DiffYoung,
    DiffMiddle,
    DiffOld,
    /// Textures followed now (set, not summed).
    Followed,
    /// Files written.
    Dumped,
    /// Of the different ones: memory all zero now where the fingerprint
    /// looks; uploaded from bytes all zero there.
    NowZeros,
    ZerosAtUpload,
    /// Uploads of the pass over textures picked by index whose bytes are
    /// the ones the pass took its fingerprint of when it recorded them, and
    /// other bytes ([`pass_print`]).
    PassSame,
    PassOther,
    /// Writes told of too wide to note block by block ([`noted_write`]).
    WideWrites,
    Count,
}

impl C {
    const COUNT: usize = C::Count as usize;
}

fn add(c: C, n: u64) {
    COUNTS[c as usize].fetch_add(n, Relaxed);
}

/// Looks that found a texture's memory different from what was uploaded,
/// since the start (for `crate::flash`'s records).
pub(crate) fn differs() -> u64 {
    COUNTS[C::Differs as usize].load(Relaxed)
}

/// A staging buffer was made for the host copy `copy` (whose note is
/// `holds`) of title texture `resource`, a placed view's if `placed`.
pub(crate) fn staged(
    holds: &Arc<crate::resource::Holds>,
    staging: Weak<dyn Staged>,
    copy: &Arc<crate::resource::HostTexture>,
    resource: usize,
    placed: bool,
) {
    if !on() {
        return;
    }
    let desc = staging.upgrade().map_or(Desc::NONE, |s| Desc::of(&s.facts()));
    let key = Arc::as_ptr(holds) as usize;
    let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let table = table.get_or_insert_with(Table::default);
    // (An entry of a note let go whose place a new one took is that one's
    // no more.)
    if let Some(entry) = table.entries.get_mut(&key)
        && entry.holds.strong_count() > 0
    {
        entry.staging = staging;
        entry.copy = Arc::downgrade(copy);
        (entry.resource, entry.placed) = (resource, placed);
        if desc != Desc::NONE {
            entry.desc = desc;
        }
    } else {
        start();
        if !table.entries.contains_key(&key) {
            table.order.push(key);
        }
        table.entries.insert(
            key,
            Entry {
                holds: Arc::downgrade(holds),
                staging,
                copy: Arc::downgrade(copy),
                resource,
                placed,
                desc,
                pass_print: None,
                pass_upload: None,
                memory: 0,
                read: 0,
                kind: Kind::Table,
                print: 0,
                zeros: false,
                told: Told::Other,
                frame: 0,
                first_frame: 0,
                uploads: 0,
                unsettled: false,
                state: State::Fresh,
            },
        );
    }
}

/// A staging buffer of the host copy whose note is `holds` was filled from
/// title memory `tiled` (`memory`, its first byte), of a texture `kind`
/// draws: what it uploads next.
pub(crate) fn detiled(holds: &Arc<crate::resource::Holds>, memory: u64, tiled: &[u8], kind: Kind) {
    if !on() {
        return;
    }
    let began = std::time::Instant::now();
    let told = TOLD.replace(Told::Other);
    let (print, zeros) = crate::texture::fingerprint_bytes(tiled);
    let frame = crate::frame::current();
    let key = Arc::as_ptr(holds) as usize;
    let mut reuploaded = None;
    {
        let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = table.as_mut().and_then(|t| t.entries.get_mut(&key)) {
            note_upload(entry, memory, tiled.len() as u64, print, zeros, told, kind, frame, &mut reuploaded);
        }
    }
    add(C::Uploads, 1);
    add(C::Zeros, u64::from(zeros));
    if let Some((line, frames, memory, bytes, kind, print)) = reuploaded {
        add(C::Reuploaded, 1);
        add(C::ReuploadFrames, frames);
        if line < LINES {
            tracing::info!(
                address = format_args!("{memory:#x}"),
                bytes,
                kind = kind.name(),
                told = told.name(),
                frames_after_found = frames,
                upload_print = format_args!("{print:#018x}"),
                "texture audit: a texture found different was uploaded again"
            );
        }
    }
    add(C::UploadUs, began.elapsed().as_micros() as u64);
}

/// [`detiled`] for one entry. A texture found different and now uploaded
/// again leaves its line's number, the frames since it was found, and what
/// the line says in `reuploaded`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn note_upload(
    entry: &mut Entry,
    memory: u64,
    read: u64,
    print: u64,
    zeros: bool,
    told: Told,
    kind: Kind,
    frame: u64,
    reuploaded: &mut Option<(u64, u64, u64, u64, Kind, u64)>,
) {
    if let State::Differs { frame: found, .. } = entry.state
        && print != entry.print
    {
        static LINE: AtomicU64 = AtomicU64::new(0);
        *reuploaded = Some((LINE.fetch_add(1, Relaxed), frame.saturating_sub(found), memory, read, kind, print));
    }
    if entry.uploads == 0 {
        entry.first_frame = frame;
    } else if !entry.unsettled && print != entry.print && frame.saturating_sub(entry.first_frame) <= SETTLE_FRAMES {
        entry.unsettled = true;
        add(C::Unsettled, 1);
    }
    if print != entry.print || entry.uploads == 0 {
        entry.state = State::Fresh;
    }
    // An upload of the pass: what it read, against what the pass took for
    // its looks again when it recorded it ([`pass_print`]).
    if told == Told::Pass {
        match entry.pass_print.take() {
            Some((pass, _)) => pass_paired(pass == print),
            None => entry.pass_upload = Some(print),
        }
    }
    entry.uploads = entry.uploads.saturating_add(1);
    entry.memory = memory;
    entry.read = read;
    entry.print = print;
    entry.zeros = zeros;
    entry.told = told;
    entry.kind = kind;
    entry.frame = frame;
}

/// The pass over textures picked by index recorded an upload of the host
/// copy whose note is `holds`, and took the fingerprint `print` of its memory
/// then for its looks again (`crate::draw`, `Told::Recheck`). The upload
/// reads the memory later, when the list is submitted: the two are paired
/// here, whichever comes second, and counted as the same bytes or other
/// ones. Other ones mean the pass's looks again compare with bytes the host
/// copy does not hold (a change in between is found at the first look and
/// uploaded again; a change back to the recorded bytes is never found).
pub(crate) fn pass_print(holds: &Arc<crate::resource::Holds>, print: u64) {
    if !on() {
        return;
    }
    let key = Arc::as_ptr(holds) as usize;
    let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = table.as_mut().and_then(|t| t.entries.get_mut(&key)) {
        match entry.pass_upload.take() {
            Some(uploaded) => pass_paired(uploaded == print),
            None => entry.pass_print = Some((print, crate::frame::current())),
        }
    }
}

fn pass_paired(same: bool) {
    add(if same { C::PassSame } else { C::PassOther }, 1);
}

/// Blocks of title memory ([`WRITE_BLOCK`] bytes) by the frame a write
/// the renderer was told of last reached them, plus one (0: none): a
/// DirectStorage write into physical pages (`page_written`), and the
/// runtime mapping, unmapping or writing it, or the host copying into it
/// (`remapped`, `memory_written`). For the class of a texture found
/// different ([`Class`]): told of a write since its upload, or not.
static WRITES: Mutex<Option<HashMap<u64, [u64; 2]>>> = Mutex::new(None);

/// Ranges wider than [`WIDE_BLOCKS`] blocks, the last [`WIDE_KEPT`]: (start,
/// end, frame plus one, DirectStorage's).
static WIDE: Mutex<std::collections::VecDeque<(u64, u64, u64, bool)>> = Mutex::new(std::collections::VecDeque::new());

const WRITE_BLOCK: u64 = 64 << 10;
const WIDE_BLOCKS: u64 = 1 << 14;
const WIDE_KEPT: usize = 256;

/// The renderer was told that title memory `[at, at + len)` was written
/// (`pages`: by DirectStorage into physical pages; else mapped, unmapped,
/// written by the runtime or copied into by the host). Locks one mutex of
/// its own and calls nothing (its callers hold the runtime's locks).
pub(crate) fn noted_write(at: usize, len: usize, pages: bool) {
    if !on() || len == 0 {
        return;
    }
    let (start, end) = (at as u64, at.saturating_add(len) as u64);
    let stamp = crate::frame::current() + 1;
    let (first, last) = (start / WRITE_BLOCK, (end - 1) / WRITE_BLOCK);
    if last - first >= WIDE_BLOCKS {
        add(C::WideWrites, 1);
        let mut wide = WIDE.lock().unwrap_or_else(|e| e.into_inner());
        if wide.len() >= WIDE_KEPT {
            wide.pop_front();
        }
        wide.push_back((start, end, stamp, pages));
        return;
    }
    let mut writes = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let writes = writes.get_or_insert_with(HashMap::new);
    for block in first..=last {
        writes.entry(block).or_default()[usize::from(!pages)] = stamp;
    }
}

/// Whether a write the renderer was told of ([`noted_write`]) reached
/// `[memory, memory + read)` in frame `since` or later: by DirectStorage,
/// and otherwise. (A write in the upload's own frame counts: it may have
/// come after the read. So "nothing told" errs toward fewer.)
fn told_since(memory: u64, read: u64, since: u64) -> [bool; 2] {
    let mut told = [false; 2];
    if read == 0 {
        return told;
    }
    let (first, last) = (memory / WRITE_BLOCK, (memory + read - 1) / WRITE_BLOCK);
    {
        let writes = WRITES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(writes) = writes.as_ref() {
            for block in first..=last {
                if let Some(stamps) = writes.get(&block) {
                    for (t, &stamp) in told.iter_mut().zip(stamps) {
                        *t |= stamp > since;
                    }
                }
            }
        }
    }
    let wide = WIDE.lock().unwrap_or_else(|e| e.into_inner());
    for &(start, end, stamp, pages) in wide.iter() {
        if start < memory + read && memory < end && stamp > since {
            told[usize::from(!pages)] = true;
        }
    }
    told
}

/// What a texture found different is, by what the renderer knows of it at
/// that look (the first that applies):
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Class {
    /// Its host copy was let go: nothing draws it.
    Gone,
    /// No slot and no list holds its host copy: no shader can read it,
    /// whatever its memory holds now (a slot that showed it was made
    /// anew, or the title's slot moved on to other memory, and the sweep
    /// has not let it go yet).
    Unshown,
    /// Shown, but not all of its memory is mapped now: streamed out (the
    /// look reads what is not there as zeros); the pass makes its slots
    /// null a few seconds on.
    Away,
    /// The host GPU wrote the title texture (a copy or resolve): its host
    /// copy holds that, not title memory.
    HostWrote,
    /// Shown and mapped, and DirectStorage wrote into its memory since its
    /// upload (`VICTORY_PAGE_WRITES` without bit 2 leaves such slots as
    /// they were).
    ToldPages,
    /// Shown and mapped, and the runtime mapped, unmapped or wrote its
    /// memory, or the host copied into it, since its upload: told, and no
    /// upload followed yet.
    ToldOther,
    /// Shown and mapped, nothing told of a write: the title's CPU (or a
    /// writer nobody hears) changed it. A placed view's; a texture
    /// object's (whose slots no note of memory reaches).
    UntoldPlaced,
    UntoldObject,
}

impl Class {
    const COUNT: usize = 8;
    const ALL: [Class; Class::COUNT] = [
        Class::Gone,
        Class::Unshown,
        Class::Away,
        Class::HostWrote,
        Class::ToldPages,
        Class::ToldOther,
        Class::UntoldPlaced,
        Class::UntoldObject,
    ];

    fn name(self) -> &'static str {
        match self {
            Class::Gone => "copy let go",
            Class::Unshown => "held by no slot or list (not drawn)",
            Class::Away => "memory not all mapped now",
            Class::HostWrote => "written by the host GPU",
            Class::ToldPages => "DirectStorage wrote it since its upload",
            Class::ToldOther => "mapped, unmapped or written by the runtime or the host since its upload",
            Class::UntoldPlaced => "nothing told of a write (placed view)",
            Class::UntoldObject => "nothing told of a write (texture object)",
        }
    }
}

/// What a look knows of a texture found different, for [`Class`].
#[derive(Clone, Copy, Debug)]
struct Seen {
    /// Its host copy lives; a slot or a list holds it.
    alive: bool,
    shown: bool,
    /// All of its memory is mapped now.
    mapped: bool,
    host_wrote: bool,
    /// Told of a write since its upload: by DirectStorage, otherwise.
    told: [bool; 2],
    placed: bool,
}

fn classify(s: Seen) -> Class {
    if !s.alive {
        Class::Gone
    } else if !s.shown {
        Class::Unshown
    } else if !s.mapped {
        Class::Away
    } else if s.host_wrote {
        Class::HostWrote
    } else if s.told[0] {
        Class::ToldPages
    } else if s.told[1] {
        Class::ToldOther
    } else if s.placed {
        Class::UntoldPlaced
    } else {
        Class::UntoldObject
    }
}

/// [`Seen`] of `entry` now, and the bytes of its memory mapped.
fn observe(entry: &Entry) -> (Seen, u64) {
    let copy = entry.copy.upgrade();
    // A slot keeps a reference to the host texture it views; a list holds
    // the host copy (beside the title texture's own and this one).
    let shown = copy.as_ref().is_some_and(|c| crate::host::references(&c.texture) > 1 || Arc::strong_count(c) > 2);
    let mapped = crate::texture::mapped_bytes(entry.memory as *const u8, entry.read as usize);
    let seen = Seen {
        alive: copy.is_some(),
        shown,
        mapped: mapped >= entry.read,
        host_wrote: crate::texture::host_wrote(entry.resource),
        told: told_since(entry.memory, entry.read, entry.frame),
        placed: entry.placed,
    };
    (seen, mapped)
}

/// Textures found different by [`Class`], and those of them said steady
/// (missed: memory unchanged since, no upload).
static DIFFER_CLASS: [AtomicU64; Class::COUNT] = [const { AtomicU64::new(0) }; Class::COUNT];
static STEADY_CLASS: [AtomicU64; Class::COUNT] = [const { AtomicU64::new(0) }; Class::COUNT];

/// What a look at a texture found, for the lines and the dump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    /// Matching after an upload (counted once an upload).
    Matched,
    /// Matching again, or matching once more: nothing to say.
    Same,
    /// Found different the first time since its upload.
    Differs,
    /// Still different, memory steady, no upload: missed.
    Steady,
    /// Still different, and changing.
    Moving,
    /// Different before, back to what was uploaded.
    Back,
}

/// A look at `entry`, whose memory's fingerprint is `now`, at `frame`.
fn look(entry: &mut Entry, now: u64, frame: u64) -> Found {
    match entry.state {
        State::Fresh | State::Matched if now == entry.print => {
            let first = entry.state == State::Fresh;
            entry.state = State::Matched;
            if first { Found::Matched } else { Found::Same }
        }
        State::Fresh | State::Matched => {
            entry.state = State::Differs { frame, now, steady: false, moving: false };
            Found::Differs
        }
        State::Differs { .. } if now == entry.print => {
            entry.state = State::Matched;
            Found::Back
        }
        State::Differs { frame: found, now: was, steady, moving } => {
            if now != was {
                entry.state = State::Differs { frame: found, now, steady, moving: true };
                if moving { Found::Same } else { Found::Moving }
            } else if !steady && frame.saturating_sub(found) >= STEADY_FRAMES {
                entry.state = State::Differs { frame: found, now, steady: true, moving };
                Found::Steady
            } else {
                Found::Same
            }
        }
    }
}

/// Starts the thread that looks, once.
fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-audit".into()).spawn(run);
    });
}

/// The thread that looks: every 100 ms, as many textures as 20 ms of
/// looking allow (at most 2,000), round robin, and the line every 5 s.
fn run() {
    let mut last_line = std::time::Instant::now();
    let mut before = [0u64; C::COUNT];
    let mut frame_before = crate::frame::current();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        tick(std::time::Duration::from_millis(20), 2_000);
        if last_line.elapsed() >= std::time::Duration::from_secs(5) {
            last_line = std::time::Instant::now();
            let frame = crate::frame::current();
            summary(&mut before, frame.saturating_sub(frame_before));
            frame_before = frame;
        }
    }
}

/// One round of looks: at most `most` textures, for at most `span`.
fn tick(span: std::time::Duration, most: usize) {
    let began = std::time::Instant::now();
    let mut looked = 0;
    while looked < most && began.elapsed() < span {
        // The next texture, taken out of the table while it is looked at
        // (its memory is read without the table's lock).
        let Some((key, mut entry)) = next() else {
            break;
        };
        looked += 1;
        let alive = entry.holds.strong_count() > 0;
        if alive {
            look_at(&mut entry);
        }
        let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
        // (Uploaded meanwhile: what the upload noted stands.)
        if let Some(now) = table.as_mut().and_then(|t| t.entries.get_mut(&key))
            && now.uploads == entry.uploads
        {
            now.state = entry.state;
        }
    }
    add(C::LookUs, began.elapsed().as_micros() as u64);
}

/// The next texture to look at, round robin; textures gone are dropped
/// from the table on the way. A copy of its entry (the table keeps it).
fn next() -> Option<(usize, Entry)> {
    let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let table = table.as_mut()?;
    for _ in 0..table.order.len() {
        if table.next >= table.order.len() {
            table.next = 0;
            table.order.retain(|key| table.entries.get(key).is_some_and(|e| e.holds.strong_count() > 0));
            table.entries.retain(|_, e| e.holds.strong_count() > 0);
            COUNTS[C::Followed as usize].store(table.entries.len() as u64, Relaxed);
            if table.order.is_empty() {
                return None;
            }
        }
        let key = table.order[table.next];
        table.next += 1;
        if let Some(entry) = table.entries.get(&key) {
            return Some((key, entry.clone_light()));
        }
    }
    None
}

impl Entry {
    fn clone_light(&self) -> Entry {
        Entry {
            holds: self.holds.clone(),
            staging: self.staging.clone(),
            copy: self.copy.clone(),
            resource: self.resource,
            placed: self.placed,
            desc: self.desc,
            pass_print: self.pass_print,
            pass_upload: self.pass_upload,
            memory: self.memory,
            read: self.read,
            kind: self.kind,
            print: self.print,
            zeros: self.zeros,
            told: self.told,
            frame: self.frame,
            first_frame: self.first_frame,
            uploads: self.uploads,
            unsettled: self.unsettled,
            state: self.state,
        }
    }
}

/// Whether a texture is drawn as far as the renderer knows: a list sampled
/// it within the last 2 s (or 4 frames), or shaders pick it by index and
/// its host copy lives (no use of such a texture is seen).
fn drawn(entry: &Entry) -> bool {
    match entry.kind {
        Kind::Index | Kind::Both => true,
        Kind::Table => entry
            .staging
            .upgrade()
            .is_some_and(|s| s.used() != 0 && !crate::host::long_ago(s.used(), 2_000, 4)),
    }
}

/// Looks at one texture.
fn look_at(entry: &mut Entry) {
    if entry.uploads == 0 || entry.read == 0 {
        return;
    }
    if !drawn(entry) {
        add(C::Idle, 1);
        return;
    }
    add(C::Looks, 1);
    let (now, now_zeros) = crate::texture::fingerprint_zeros(entry.memory, entry.read);
    let frame = crate::frame::current();
    let found = look(entry, now, frame);
    let age = frame.saturating_sub(entry.frame);
    match found {
        Found::Matched => {
            add(C::Matched, 1);
            dump(entry, now, "match");
        }
        Found::Same => {}
        Found::Differs => {
            let (seen, mapped) = observe(entry);
            let class = classify(seen);
            DIFFER_CLASS[class as usize].fetch_add(1, Relaxed);
            add(C::NowZeros, u64::from(now_zeros));
            add(C::ZerosAtUpload, u64::from(entry.zeros));
            add(C::Differs, 1);
            DIFFER_TOLD[entry.told as usize].fetch_add(1, Relaxed);
            add(
                match entry.kind {
                    Kind::Table => C::DiffTable,
                    Kind::Index => C::DiffIndex,
                    Kind::Both => C::DiffBoth,
                },
                1,
            );
            add(if age < 30 { C::DiffYoung } else if age < 300 { C::DiffMiddle } else { C::DiffOld }, 1);
            // The first lines of each class (run 23's 200 were all of its
            // first 18 seconds, of the intro's textures), then a few each
            // minute ([`class_line`]).
            if class_line(&DIFFER_LINES, class) {
                texture_line(
                    entry,
                    now,
                    age,
                    (class, seen, mapped, now_zeros),
                    "texture audit: a drawn texture's title memory differs from what its host copy was uploaded from",
                );
            }
            dump(entry, now, "differ");
        }
        Found::Steady => {
            let (seen, mapped) = observe(entry);
            let class = classify(seen);
            STEADY_CLASS[class as usize].fetch_add(1, Relaxed);
            add(C::Steady, 1);
            // The first lines of each class: the classes the first textures
            // fall in are not the ones that matter most. Then a few each
            // minute ([`class_line`]).
            if class_line(&STEADY_LINES, class) {
                texture_line(
                    entry,
                    now,
                    age,
                    (class, seen, mapped, now_zeros),
                    "texture audit: a drawn texture stays different from its upload, its memory steady and no upload since",
                );
            }
        }
        Found::Moving => add(C::Moving, 1),
        Found::Back => add(C::Back, 1),
    }
}

/// Per-texture lines of a class of the different ones, and of the steady
/// ones: the first [`LINES`] / 4 at once, then [`LINES_A_MINUTE`] each
/// minute. With the first ones alone, run 39's were used up by 12:29:07, two
/// minutes in, before the world and its cutscenes (all of them, and the
/// steady ones that matter most, were the opening's textures).
static DIFFER_LINES: [crate::linecap::LineCap; Class::COUNT] =
    [const { crate::linecap::LineCap::new(LINES / 4, LINES_A_MINUTE, 60_000) }; Class::COUNT];
static STEADY_LINES: [crate::linecap::LineCap; Class::COUNT] =
    [const { crate::linecap::LineCap::new(LINES / 4, LINES_A_MINUTE, 60_000) }; Class::COUNT];

/// Per-texture lines a class may write each minute once its first ones are
/// written.
const LINES_A_MINUTE: u64 = 6;

/// Whether a per-texture line of `class` may be written now.
fn class_line(caps: &[crate::linecap::LineCap; Class::COUNT], class: Class) -> bool {
    caps[class as usize].take(crate::host::now_ms())
}

/// A line of one texture: what is known of it, and what the look saw
/// ([`Class`], [`Seen`], the bytes of its memory mapped, whether the memory
/// is all zero now where the fingerprint looks).
fn texture_line(entry: &Entry, now: u64, age: u64, (class, seen, mapped, now_zeros): (Class, Seen, u64, bool), what: &'static str) {
    let d = entry.desc;
    tracing::warn!(
        address = format_args!("{:#x}", entry.memory),
        bytes = entry.read,
        width = d.width,
        height = d.height,
        format = d.format,
        element_bytes = d.element_bytes,
        block = d.block,
        tiling = d.tiling,
        levels = d.levels,
        first_level = d.first,
        upload_print = format_args!("{:#018x}", entry.print),
        now_print = format_args!("{now:#018x}"),
        kind = entry.kind.name(),
        told = entry.told.name(),
        frames_since_upload = age,
        uploads = entry.uploads,
        zeros_at_upload = entry.zeros,
        zeros_now = now_zeros,
        unsettled = entry.unsettled,
        class = class.name(),
        shown = seen.shown,
        mapped_bytes = mapped,
        placed = seen.placed,
        written_by_directstorage_since = seen.told[0],
        written_otherwise_since = seen.told[1],
        "{what}"
    );
}

/// The line every 5 s: totals since the start, and since the line before
/// (`before`, updated), `frames` the frames since it.
fn summary(before: &mut [u64; C::COUNT], frames: u64) {
    let now: [u64; C::COUNT] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
    let d = |c: C| now[c as usize].saturating_sub(before[c as usize]);
    let t = |c: C| now[c as usize];
    let told: Vec<String> = Told::ALL
        .iter()
        .map(|&k| (k, DIFFER_TOLD[k as usize].load(Relaxed)))
        .filter(|&(_, n)| n > 0)
        .map(|(k, n)| format!("{} {n}", k.name()))
        .collect();
    let frames = frames.max(1);
    tracing::info!(
        "texture audit (VICTORY_TEXTURE_AUDIT=0: off): since the start {} looks at drawn textures, {} matching their upload, \
         {} different ({} through a table, {} picked by index, {} both; {} within 30 frames of their upload, {} within 300, \
         {} later); of those {} uploaded again later ({:.0} frames after on average), {} stayed different with their memory \
         steady and no upload, {} kept changing, {} came back; last told of by: {}; uploads noted {}, {} of them all zeros \
         where the fingerprint looks, {} textures uploaded again with other bytes within 30 frames of their first; in the \
         last 5 s: {} looks, {} matching, {} different, {} uploaded again, {} steady; {} textures followed, {} looks passed \
         over as not drawn; cost {:.0} us a frame noting uploads (the threads that upload), {:.0} us a frame looking (a \
         thread of its own); {} files written",
        t(C::Looks),
        t(C::Matched),
        t(C::Differs),
        t(C::DiffTable),
        t(C::DiffIndex),
        t(C::DiffBoth),
        t(C::DiffYoung),
        t(C::DiffMiddle),
        t(C::DiffOld),
        t(C::Reuploaded),
        t(C::ReuploadFrames) as f64 / t(C::Reuploaded).max(1) as f64,
        t(C::Steady),
        t(C::Moving),
        t(C::Back),
        if told.is_empty() { "-".to_owned() } else { told.join(", ") },
        t(C::Uploads),
        t(C::Zeros),
        t(C::Unsettled),
        d(C::Looks),
        d(C::Matched),
        d(C::Differs),
        d(C::Reuploaded),
        d(C::Steady),
        t(C::Followed),
        d(C::Idle),
        d(C::UploadUs) as f64 / frames as f64,
        d(C::LookUs) as f64 / frames as f64,
        t(C::Dumped),
    );
    let classes = |counts: &[AtomicU64; Class::COUNT]| -> String {
        Class::ALL.iter().map(|&c| format!("{} {}", c.name(), counts[c as usize].load(Relaxed))).collect::<Vec<_>>().join(", ")
    };
    tracing::info!(
        "texture audit, since the start, the different ones by what the look knew of them: {}; of those said steady (no \
         upload, memory unchanged since): {}; of the different ones {} with their memory all zero now where the fingerprint \
         looks, {} uploaded from bytes all zero there; uploads of the pass over textures picked by index whose bytes are those \
         it took its fingerprint of when it recorded them {}, other bytes {} (its looks again compare with the latter); \
         writes told of too wide to note by block {}",
        classes(&DIFFER_CLASS),
        classes(&STEADY_CLASS),
        t(C::NowZeros),
        t(C::ZerosAtUpload),
        t(C::PassSame),
        t(C::PassOther),
        t(C::WideWrites),
    );
    *before = now;
}

/// Writes out a texture found `verdict` ("differ", "match") if the dump
/// wants more of those: its top level as title memory holds it now and as
/// the staging buffer holds it, as DDS, and a text file.
fn dump(entry: &Entry, now: u64, verdict: &str) {
    static DIFFER: AtomicU64 = AtomicU64::new(0);
    static MATCH: AtomicU64 = AtomicU64::new(0);
    let most = dump_most();
    if most == 0 {
        return;
    }
    let counter = if verdict == "differ" { &DIFFER } else { &MATCH };
    let n = counter.fetch_add(1, Relaxed);
    if n >= most {
        return;
    }
    let Some(folder) = crate::capture::folder() else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("texture audit: VICTORY_TEXTURE_AUDIT_DUMP without VICTORY_CAPTURE: nothing written"));
        return;
    };
    let Some(staging) = entry.staging.upgrade() else {
        return;
    };
    let facts = staging.facts();
    let dir = folder.join("texture-audit");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let base = dir.join(format!("{verdict}-{n:03}-{:x}", entry.memory));
    let desc = facts.layout.desc;
    let width = (desc.width >> facts.first).max(1);
    let height = (desc.height >> facts.first).max(1);
    let row = (desc.element_bytes * width.div_ceil(desc.block)) as usize;
    let rows = facts.rows as usize;
    let pitch = facts.top.Footprint.RowPitch as usize;
    let format = facts.top.Footprint.Format.0 as u32;
    let mut written = 0;
    // As title memory holds it now, detiled as an upload would.
    let mut tiled = vec![0u8; facts.read as usize];
    crate::host::copy_mapped(tiled.as_mut_ptr(), facts.memory as *const u8, tiled.len(), false);
    let mut linear = vec![0u8; pitch * rows];
    let now_ok = facts.layout.detile(&tiled, facts.first, 0, &mut linear, pitch, pitch * rows).is_ok();
    if now_ok && std::fs::write(base.with_extension("now.dds"), dds(width, height, format, &tight(&linear, pitch, row, rows))).is_ok() {
        written += 1;
    }
    // As the staging buffer holds it: what was uploaded, unless it was
    // filled again since (read as it is: the upload thread may write it).
    let mut staged = vec![0u8; pitch * rows];
    if facts.data != 0 {
        // SAFETY: the top level's part of the live staging buffer's mapping
        // (`staging` holds it).
        unsafe {
            std::ptr::copy_nonoverlapping((facts.data as *const u8).add(facts.top.Offset as usize), staged.as_mut_ptr(), staged.len())
        };
        if std::fs::write(base.with_extension("uploaded.dds"), dds(width, height, format, &tight(&staged, pitch, row, rows))).is_ok() {
            written += 1;
        }
    }
    let text = format!(
        "verdict {verdict}\naddress {:#x}\nbytes {}\nkind {}\ntold {}\nupload_print {:#018x}\nnow_print {now:#018x}\n\
         frames_since_upload {}\nuploads {}\nzeros_at_upload {}\nunsettled {}\nwidth {width}\nheight {height}\n\
         dxgi_format {format}\nelement_bytes {}\nblock {}\ntiling {}\nlevels {}\nfirst_level {}\nhost_level0 {}\n\
         row_pitch {pitch}\nrows {rows}\nnow.dds {}\nuploaded.dds {} (the staging buffer now: what was uploaded unless \
         it was filled again since)\n",
        entry.memory,
        entry.read,
        entry.kind.name(),
        entry.told.name(),
        entry.print,
        crate::frame::current().saturating_sub(entry.frame),
        entry.uploads,
        entry.zeros,
        entry.unsettled,
        desc.element_bytes,
        desc.block,
        desc.swizzle.0,
        facts.mips,
        facts.first,
        facts.level0,
        if now_ok { "written" } else { "not detiled" },
        if facts.data != 0 { "written" } else { "no mapping" },
    );
    if std::fs::write(base.with_extension("txt"), text).is_ok() {
        written += 1;
    }
    add(C::Dumped, written);
}

/// `rows` rows of `row` bytes out of `linear`, `pitch` apart.
fn tight(linear: &[u8], pitch: usize, row: usize, rows: usize) -> Vec<u8> {
    let row = row.min(pitch);
    let mut out = Vec::with_capacity(row * rows);
    for r in 0..rows {
        out.extend_from_slice(linear.get(r * pitch..r * pitch + row).unwrap_or(&[]));
    }
    out
}

/// A DDS file (with the DX10 header) of one 2D level `width` by `height`
/// of DXGI format `format`, its rows tight in `data`.
fn dds(width: u32, height: u32, format: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(148 + data.len());
    let mut put = |v: u32| out.extend_from_slice(&v.to_le_bytes());
    put(u32::from_le_bytes(*b"DDS "));
    // DDS_HEADER: size, flags (caps, height, width, pixel format, linear
    // size), height, width, linear size, depth, levels, 11 reserved.
    put(124);
    put(0x1 | 0x2 | 0x4 | 0x1000 | 0x80000);
    put(height);
    put(width);
    put(data.len() as u32);
    put(0);
    put(1);
    for _ in 0..11 {
        put(0);
    }
    // DDS_PIXELFORMAT: size, flags (four cc), "DX10", 5 zeros.
    put(32);
    put(0x4);
    put(u32::from_le_bytes(*b"DX10"));
    for _ in 0..5 {
        put(0);
    }
    // Caps (texture), caps 2 to 4, reserved.
    put(0x1000);
    for _ in 0..4 {
        put(0);
    }
    // DDS_HEADER_DXT10: format, dimension (2D), flags, array size, flags 2.
    put(format);
    put(3);
    put(0);
    put(1);
    put(0);
    out.extend_from_slice(data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        struct Nothing;
        impl Staged for Nothing {
            fn used(&self) -> u64 {
                0
            }
            fn kind(&self) -> Kind {
                Kind::Table
            }
            fn facts(&self) -> Facts {
                unreachable!()
            }
        }
        let staging: Weak<dyn Staged> = Weak::<Nothing>::new();
        Entry {
            holds: Weak::new(),
            staging,
            copy: Weak::new(),
            resource: 0,
            placed: true,
            desc: Desc::NONE,
            pass_print: None,
            pass_upload: None,
            memory: 0x1000,
            read: 64,
            kind: Kind::Index,
            print: 0,
            zeros: false,
            told: Told::Other,
            frame: 0,
            first_frame: 0,
            uploads: 0,
            unsettled: false,
            state: State::Fresh,
        }
    }

    /// A look after an upload counts matching once; a different memory is
    /// found once, then said steady when it stays so without an upload, or
    /// changing; an upload of other bytes after that is a re-upload.
    #[test]
    fn a_texture_found_different_is_followed() {
        let mut e = entry();
        let mut again = None;
        note_upload(&mut e, 0x1000, 64, 7, false, Told::First, Kind::Index, 100, &mut again);
        assert_eq!((e.uploads, e.first_frame, e.state), (1, 100, State::Fresh));
        assert_eq!(look(&mut e, 7, 101), Found::Matched);
        assert_eq!(look(&mut e, 7, 102), Found::Same);
        assert_eq!(look(&mut e, 9, 103), Found::Differs);
        assert_eq!(look(&mut e, 9, 104), Found::Same, "not steady yet");
        assert_eq!(look(&mut e, 9, 103 + STEADY_FRAMES), Found::Steady);
        assert_eq!(look(&mut e, 9, 200), Found::Same, "said once");
        assert_eq!(look(&mut e, 11, 201), Found::Moving);
        assert_eq!(look(&mut e, 12, 202), Found::Same, "said once");
        // Uploaded again with what memory holds now.
        note_upload(&mut e, 0x1000, 64, 12, false, Told::Watch, Kind::Index, 210, &mut again);
        let (_, frames, ..) = again.expect("a re-upload");
        assert_eq!(frames, 210 - 103);
        assert_eq!(e.state, State::Fresh);
        assert_eq!(look(&mut e, 12, 211), Found::Matched);
        // Back to the upload's bytes.
        assert_eq!(look(&mut e, 13, 212), Found::Differs);
        assert_eq!(look(&mut e, 12, 213), Found::Back);
    }

    /// An upload of other bytes soon after the first says the first was
    /// taken before its data had settled; one later does not.
    #[test]
    fn an_upload_soon_after_the_first_with_other_bytes_is_unsettled() {
        let mut e = entry();
        let mut again = None;
        note_upload(&mut e, 0x1000, 64, 7, true, Told::First, Kind::Table, 100, &mut again);
        note_upload(&mut e, 0x1000, 64, 7, false, Told::Watch, Kind::Table, 105, &mut again);
        assert!(!e.unsettled, "the same bytes");
        note_upload(&mut e, 0x1000, 64, 8, false, Told::Watch, Kind::Table, 100 + SETTLE_FRAMES, &mut again);
        assert!(e.unsettled);
        let mut late = entry();
        note_upload(&mut late, 0x1000, 64, 7, false, Told::First, Kind::Table, 100, &mut again);
        note_upload(&mut late, 0x1000, 64, 8, false, Told::Watch, Kind::Table, 101 + SETTLE_FRAMES, &mut again);
        assert!(!late.unsettled);
        assert!(again.is_none(), "nothing was found different");
    }

    /// A texture found different is said by the first that applies: copy
    /// let go, held by nothing (not drawn), memory away, the host GPU's,
    /// told of a write (DirectStorage's first), nothing told (placed view or
    /// texture object).
    #[test]
    fn a_texture_found_different_is_said_by_what_the_renderer_knows() {
        let shown = Seen { alive: true, shown: true, mapped: true, host_wrote: false, told: [false; 2], placed: true };
        assert_eq!(classify(Seen { alive: false, ..shown }), Class::Gone);
        assert_eq!(classify(Seen { shown: false, mapped: false, told: [true; 2], ..shown }), Class::Unshown);
        assert_eq!(classify(Seen { mapped: false, host_wrote: true, ..shown }), Class::Away);
        assert_eq!(classify(Seen { host_wrote: true, told: [true; 2], ..shown }), Class::HostWrote);
        assert_eq!(classify(Seen { told: [true, true], ..shown }), Class::ToldPages);
        assert_eq!(classify(Seen { told: [false, true], ..shown }), Class::ToldOther);
        assert_eq!(classify(shown), Class::UntoldPlaced);
        assert_eq!(classify(Seen { placed: false, ..shown }), Class::UntoldObject);
    }

    /// A write told of reaches the textures whose memory it overlaps, from
    /// its frame on (its own frame included), by its kind; a wide one too.
    #[test]
    fn writes_told_of_are_found_by_the_memory_they_reached() {
        if !on() {
            return;
        }
        // Addresses no other test uses.
        let at = 0x7fd1_0000_0000u64;
        let frame = crate::frame::current();
        assert_eq!(told_since(at, 0x2_0000, frame), [false; 2]);
        noted_write(at as usize + 0x1_8000, 0x100, true);
        assert_eq!(told_since(at, 0x2_0000, frame), [true, false]);
        assert_eq!(told_since(at, 0x1_0000, frame), [false; 2], "the block before");
        assert_eq!(told_since(at, 0x2_0000, frame + 1), [false; 2], "uploaded after the write");
        noted_write(at as usize, 0x10, false);
        assert_eq!(told_since(at, 0x1_0000, frame), [false, true]);
        let far = at + 0x1_0000_0000;
        noted_write(far as usize, (WIDE_BLOCKS * WRITE_BLOCK) as usize, false);
        assert_eq!(told_since(far + 0x10_0000, 0x1000, frame), [false, true], "a wide write");
    }

    /// The pass's fingerprint taken when it records an upload and the
    /// upload's bytes are paired whichever comes first, once.
    #[test]
    fn the_pass_print_is_paired_with_its_upload_once() {
        let mut e = entry();
        let mut again = None;
        let count = |c: C| COUNTS[c as usize].load(Relaxed);
        let same = count(C::PassSame);
        e.pass_print = Some((7, 1));
        note_upload(&mut e, 0x1000, 64, 7, false, Told::Pass, Kind::Index, 2, &mut again);
        assert!(e.pass_print.is_none() && e.pass_upload.is_none());
        assert!(count(C::PassSame) > same);
        // Upload first (the pass's print comes after): kept for it.
        note_upload(&mut e, 0x1000, 64, 8, false, Told::Pass, Kind::Index, 3, &mut again);
        assert_eq!(e.pass_upload, Some(8));
        // Not a pass's upload: nothing paired.
        note_upload(&mut e, 0x1000, 64, 9, false, Told::Watch, Kind::Index, 4, &mut again);
        assert_eq!(e.pass_upload, Some(8));
    }

    /// The DDS file: its headers' sizes and the fields a reader goes by.
    #[test]
    fn a_dds_file_says_its_level() {
        let data = vec![5u8; 8 * 4];
        let file = dds(8, 4, 28, &data);
        assert_eq!(file.len(), 4 + 124 + 20 + data.len());
        let word = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
        assert_eq!(&file[..4], b"DDS ");
        assert_eq!((word(4), word(12), word(16)), (124, 4, 8));
        assert_eq!(word(4 + 72), 32, "pixel format size");
        assert_eq!(&file[4 + 80..4 + 84], b"DX10");
        assert_eq!((word(128), word(132), word(140)), (28, 3, 1));
        assert_eq!(&file[148..], &data[..]);
        // Rows out of a pitched buffer.
        let pitched: Vec<u8> = (0..3).flat_map(|r| [r, r, 0, 0]).collect();
        assert_eq!(tight(&pitched, 4, 2, 3), [0, 0, 1, 1, 2, 2]);
    }
}
