//! Released title textures held for a while before the host destroys them
//! (larp #1181).
//!
//! On the console the title cuts its textures from memory it reserves
//! itself, so a texture it released leaves its memory mapped, and a late
//! read of it returns the old bytes. Here the host destroys a released
//! texture once the submissions running at the release have finished
//! (`crate::host::retire`), and gives back its memory: a committed
//! texture's own, or a piece of a streamed textures' heap, which D3D12
//! Memory Allocator gives back to the driver as soon as the heap is empty
//! (`crate::texheap`; such a heap is held a while too, `crate::heaphold`).
//! Traces of the device loss in #1181 show a shader
//! reading such memory 5 to 15 s after the texture went, and once 117 s.
//! Whatever still names the texture, the read then hits unmapped memory and
//! the device is removed.
//!
//! So a released texture the title fills (no render target, depth or
//! unordered flags: `crate::resource` `fills`; and the textures of the
//! title's events, `crate::texevents` `Hosted`) is held here by a
//! reference of its own for [`Settings::hold_ms`]: the host keeps its
//! memory, and a streamed texture's piece (the texture's private data)
//! keeps its heap from emptying. Its owner's release runs as before; only
//! the host's last reference waits here. A stale read returns the
//! texture's old bytes, as on the console.
//!
//! Entries leave oldest first ([`sweep`], at the submitting thread's
//! sweep), to `crate::host::retire`: when they are older than the hold
//! time, when the bytes held pass the cap, or to cover a relief request when the
//! card's use plus the reserve passes the target (`crate::cardmem` says so
//! at each look, [`set_pressure`]; while it does, nothing new is held).
//! The bytes held and those let go lately count as free to the kept mip
//! textures' trim (`crate::mips`, [`reclaimable`]), and as a cache in the
//! budget's line (`crate::cardmem` `line`, [`held`]).
//!
//! `LARP_HOLD_RELEASED_S` (default 60) and `LARP_HOLD_RELEASED_MB` (default
//! 2048, at most an eighth of the target unless given) set the time and the
//! cap; either at 0 turns the hold off.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use crate::d3d12::ID3D12Resource;

/// The hold's time and cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    /// How long a released texture is held, in milliseconds.
    pub(crate) hold_ms: u64,
    /// The most bytes held.
    pub(crate) cap: u64,
    /// The cap was given (`LARP_HOLD_RELEASED_MB`): it is not scaled to the
    /// card ([`cap_for`]).
    pub(crate) cap_given: bool,
}

/// The defaults: 60 s and 2 GiB.
pub(crate) const DEFAULT_S: u64 = 60;
pub(crate) const DEFAULT_MB: u64 = 2048;

impl Settings {
    /// From the values of `LARP_HOLD_RELEASED_S` and `LARP_HOLD_RELEASED_MB`
    /// (junk reads as the default).
    pub(crate) fn from(seconds: Option<&str>, mb: Option<&str>) -> Settings {
        let parse = |v: Option<&str>| v.and_then(|v| v.trim().parse::<u64>().ok());
        let given_mb = parse(mb);
        Settings {
            hold_ms: parse(seconds).unwrap_or(DEFAULT_S).min(1 << 20) * 1000,
            cap: given_mb.unwrap_or(DEFAULT_MB).min(1 << 24) << 20,
            cap_given: given_mb.is_some(),
        }
    }

    /// Whether anything is held.
    pub(crate) fn on(&self) -> bool {
        self.hold_ms > 0 && self.cap > 0
    }
}

/// The run's settings, read once (and said once).
fn settings() -> Settings {
    static SETTINGS: std::sync::OnceLock<Settings> = std::sync::OnceLock::new();
    *SETTINGS.get_or_init(|| {
        let s = Settings::from(
            std::env::var("LARP_HOLD_RELEASED_S").ok().as_deref(),
            std::env::var("LARP_HOLD_RELEASED_MB").ok().as_deref(),
        );
        if s.on() {
            tracing::info!(
                seconds = s.hold_ms / 1000,
                mb = s.cap >> 20,
                scaled = !s.cap_given,
                "released textures: held before the host destroys them (LARP_HOLD_RELEASED_S, LARP_HOLD_RELEASED_MB; \
                 larp #1181)"
            );
        } else {
            tracing::info!("released textures: not held (LARP_HOLD_RELEASED_S or LARP_HOLD_RELEASED_MB is 0)");
        }
        s
    })
}

/// The cap in force with the card's target `target` (none: no figures): the
/// cap given, or the default no larger than an eighth of the target.
pub(crate) fn cap_for(settings: &Settings, target: Option<u64>) -> u64 {
    match target {
        Some(target) if !settings.cap_given => settings.cap.min(target / 8),
        _ => settings.cap,
    }
}

/// Why an entry left the hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Why {
    /// Held for the hold time.
    Age = 0,
    /// The bytes held passed the cap.
    Cap,
    /// The card's use plus the reserve passed the target.
    Pressure,
}

/// A byte charge whose owner is dropped *after* the corresponding COM ref.
/// Can account for a release even on the inline retirement path.
pub(crate) struct Charge<'a>(&'a AtomicU64, u64);

impl<'a> Charge<'a> {
    pub(crate) fn new(total: &'a AtomicU64, bytes: u64) -> Self {
        total.fetch_add(bytes, Relaxed);
        Self(total, bytes)
    }
}

impl Drop for Charge<'_> {
    fn drop(&mut self) { self.0.fetch_sub(self.1, Relaxed); }
}

/// Reservations are made under QUEUE, but final destruction can run on
/// any thread. Keep one charge per entry, against its own class only.
#[derive(Default)]
struct Retiring([AtomicU64; 2]);

impl Retiring {
    fn reserve(&self, bytes: u64, placed: bool) -> Charge<'_> {
        Charge::new(&self.0[if placed { PLACED } else { OBJECT }], bytes)
    }

    fn classes(&self) -> [u64; 2] { self.0.each_ref().map(|n| n.load(Relaxed)) }
    fn bytes(&self) -> u64 { self.classes().iter().sum() }
}

/// What the hold holds, oldest first.
pub(crate) struct Queue<T> {
    entries: VecDeque<Entry<T>>,
    bytes: u64,
    /// Of `bytes`, those in the streamed textures' heaps.
    placed: u64,
}

struct Entry<T> {
    at_ms: u64,
    bytes: u64,
    placed: bool,
    object: T,
}

impl<T> Queue<T> {
    pub(crate) const fn new() -> Self {
        Queue { entries: VecDeque::new(), bytes: 0, placed: 0 }
    }

    /// Holds `object` of `bytes` (`placed`: in a streamed textures' heap)
    /// from `at_ms`, after every entry held before (an earlier time is
    /// taken as the last entry's: the order is the order of the holds).
    pub(crate) fn push(&mut self, at_ms: u64, bytes: u64, placed: bool, object: T) {
        let at_ms = self.entries.back().map_or(at_ms, |last| at_ms.max(last.at_ms));
        self.bytes += bytes;
        if placed {
            self.placed += bytes;
        }
        self.entries.push_back(Entry { at_ms, bytes, placed, object });
    }

    /// The entries that leave at `now_ms`, oldest first, with why and their
    /// bytes: enough to relieve `relief` bytes; then those held `hold_ms` or longer,
    /// then the oldest until the bytes held are at or under `cap`.
    pub(crate) fn drain(&mut self, now_ms: u64, hold_ms: u64, cap: u64, relief: u64) -> Vec<(Why, u64, T)> {
        self.drain_with(now_ms, hold_ms, cap, relief, |_, _| ())
            .into_iter().map(|(why, bytes, object, ())| (why, bytes, object)).collect()
    }

    fn drain_with<C>(&mut self, now_ms: u64, hold_ms: u64, cap: u64, mut relief: u64,
        mut reserve: impl FnMut(u64, bool) -> C) -> Vec<(Why, u64, T, C)> {
        let mut out = Vec::new();
        while let Some(front) = self.entries.front() {
            let why = if relief != 0 {
                Why::Pressure
            } else if now_ms.saturating_sub(front.at_ms) >= hold_ms {
                Why::Age
            } else if self.bytes > cap {
                Why::Cap
            } else {
                break;
            };
            let charge = reserve(front.bytes, front.placed);
            let e = self.entries.pop_front().unwrap();
            relief = relief.saturating_sub(e.bytes);
            self.bytes -= e.bytes;
            if e.placed {
                self.placed -= e.bytes;
            }
            out.push((why, e.bytes, e.object, charge));
        }
        out
    }

    /// Never spend a retiring charge twice. If a replacement would fit
    /// once the pending releases finish, leave the rest of the FIFO alone.
    fn admit<'a>(&mut self, retiring: &'a Retiring, pressed: bool, at_ms: u64,
        bytes: u64, placed: bool, cap: u64, make: impl FnOnce() -> T,
    ) -> (bool, Vec<(Why, u64, T, Charge<'a>)>) {
        if pressed || bytes > cap { return (false, Vec::new()); }
        let room = cap - bytes;
        if self.bytes.saturating_add(retiring.bytes()) <= room {
            self.push(at_ms, bytes, placed, make());
            (true, Vec::new())
        } else {
            // Refuse this optional hold; retire only the excess that will
            // *still* be held after destruction. No driver calls under lock.
            (false, self.drain_with(0, u64::MAX, room, 0, |n, placed| retiring.reserve(n, placed)))
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The `n` entries held last, newest first.
    pub(crate) fn newest(&self, n: usize) -> impl Iterator<Item = &T> {
        self.entries.iter().rev().take(n).map(|e| &e.object)
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// Whether a texture of `bytes` released now is held: the hold is on, the
/// card's use is not past the target with the reserve, and the texture
/// alone is within the cap. A texture of no bytes is not: its memory is
/// counted with another's (an object at a loaded handle,
/// `crate::resource` `held_when_released`), and an entry of none would
/// keep it uncharged against the cap.
pub(crate) fn holds(settings: &Settings, pressure: bool, cap: u64, bytes: u64) -> bool {
    settings.on() && !pressure && bytes > 0 && bytes <= cap
}

/// A host texture's reference, held, and whether it is a piece of a
/// streamed textures' heap.
struct Held(ID3D12Resource, bool);
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Held {}

static QUEUE: Mutex<Queue<Held>> = Mutex::new(Queue::new());
/// [`QUEUE`]'s count, bytes and bytes in the streamed textures' heaps, read
/// without its lock.
static HELD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static RETIRING: Retiring = Retiring([const { AtomicU64::new(0) }; 2]);

pub(crate) fn retiring_bytes() -> u64 { RETIRING.bytes() }

static PRESSURE: AtomicBool = AtomicBool::new(false);
/// The cap in force ([`cap_for`]), as the last sweep found the card's
/// target; 0: no sweep yet (the settings' cap).
static CAP: AtomicU64 = AtomicU64::new(0);

/// The cap in force now, without a look at the card.
fn cap_now(s: &Settings) -> u64 {
    match CAP.load(Relaxed) {
        0 => s.cap,
        cap => cap,
    }
}

// Counts since the start: textures released (held or not), held, not held
// (the hold off, the card past the target, larger than the cap), then by
// [`Why`] the entries let go and their bytes.
const RELEASED: usize = 0;
const HELD_IN: usize = 1;
const PASSED: usize = 2;
const LET_GO: usize = 3;
const LET_GO_BYTES: usize = 6;
const EXITS: usize = 9; // placed, then title copy: age/cap/pressure
const REFUSED: usize = 15; // by class
const RECLAIMED: usize = 17; // destroyed resource allocation-info bytes, not freed heap blocks
const UNOBSERVED: usize = 19;
const COUNTS: usize = 20;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// The title released a texture whose host texture is `texture`, of
/// `bytes` on the card (`placed`: a piece of a streamed textures' heap);
/// its owner retires its own references as before. Held here by a
/// reference of the hold's, if it holds ([`holds`]).
pub(crate) fn release(texture: &ID3D12Resource, bytes: u64, placed: bool) {
    COUNT[RELEASED].fetch_add(1, Relaxed);
    let s = settings();
    let cap = cap_now(&s);
    if !holds(&s, PRESSURE.load(Relaxed), cap, bytes) {
        if placed && crate::heaphold::tracing() {
            crate::heaphold::trace_texture(texture, false, "not held");
        }
        crate::lifetime::event(texture, crate::lifetime::Event::Refuse);
        refused(bytes, placed);
        return;
    }
    let (admitted, over) = {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let mut relief = crate::cardmem::relief();
        let result = queue.admit(&RETIRING, PRESSURE.load(Relaxed), crate::host::now_ms(), bytes, placed, cap_now(&s), || {
            Held(texture.clone(), placed)
        });
        relief.credit(result.1.iter().map(|e| e.1).sum());
        drop(relief);
        if result.0 { crate::lifetime::event(texture, crate::lifetime::Event::Admit); }
        mirror(&queue);
        result
    };
    if placed && crate::heaphold::tracing() {
        crate::heaphold::trace_texture(texture, false, if admitted { "held" } else { "not held" });
    }
    if admitted {
        COUNT[HELD_IN].fetch_add(1, Relaxed);
    } else {
        crate::lifetime::event(texture, crate::lifetime::Event::Refuse);
        refused(bytes, placed);
    }
    let_go(over);
}

fn refused(bytes: u64, placed: bool) {
    COUNT[PASSED].fetch_add(1, Relaxed);
    let kind = if placed { PLACED } else { OBJECT };
    COUNT[REFUSED + kind].fetch_add(1, Relaxed);
    let mut by = [0; 2];
    by[kind] = bytes;
    pending(by);
}

/// The submitting thread's sweep (`crate::host`, before a submission
/// starts): lets go what was held long enough or past the cap, and
/// enough whole entries to cover the outstanding pressure relief request.
pub(crate) fn sweep(now_ms: u64) {
    // What was let go and is gone leaves its record at every sweep, the
    // card past its target or not, and the hold on or not: with it off,
    // every release still records its bytes (larp #1181 review).
    drop(going_now());
    let s = settings();
    if !s.on() {
        return;
    }
    let cap = cap_for(&s, crate::cardmem::figures().map(|f| f.target())).max(1);
    if CAP.load(Relaxed) == cap && HELD[0].load(Relaxed) == 0 {
        return;
    }
    let out = {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        // Set under the lock a hold reads it under ([`release`]).
        CAP.store(cap, Relaxed);
        let mut relief = crate::cardmem::relief();
        let out = queue.drain_with(now_ms, s.hold_ms, cap, relief.0, |n, placed| RETIRING.reserve(n, placed));
        relief.credit(out.iter().map(|e| e.1).sum());
        mirror(&queue);
        out
    };
    let_go(out);
}

/// `crate::cardmem`'s look at the card: whether the use plus the reserve is
/// past the target. While it is, nothing is held, and the next sweep lets
/// go of entries up to the outstanding relief request.
pub(crate) fn set_pressure(on: bool) {
    PRESSURE.store(on, Relaxed);
}

pub(crate) fn under_pressure() -> bool { PRESSURE.load(Relaxed) }

fn mirror(queue: &Queue<Held>) {
    HELD[0].store(queue.len() as u64, Relaxed);
    HELD[1].store(queue.bytes(), Relaxed);
    HELD[2].store(queue.placed, Relaxed);
}

/// Bytes let go lately, by the submissions started and the frame at the
/// release ([`reclaimable`]).
static GOING: Mutex<Going> = Mutex::new(Going::new());

/// Frames after a release when its bytes are taken to be given back (as
/// `crate::mips`'s own).
const GOING_FRAMES: u64 = 3;

/// Bytes of released textures, held no more (or never held), that the
/// host has not destroyed yet: it destroys a texture once the submissions
/// running at its release have finished. An estimate, not a count of
/// destructions: the submission count is read at the release, not the
/// one the texture's retirement waits for, and another reference (a view)
/// can keep a texture past both. One entry per submission count and frame
/// (releases of the same are added up), oldest first, with their sums
/// kept; an object's bytes whose submissions have finished wait for their
/// frames in one entry per frame they leave at. It is pruned at every
/// record ([`Going::note`]) and every sweep ([`sweep`]), the hold on or
/// not, so it holds a few frames of entries however long the card is
/// under its target, and a few entries however many submissions a frame
/// has.
///
/// Each byte has one owner on its way out: the kept mip textures
/// (`crate::mips`), then the hold, then this, then the allocator's free
/// space or the system. A streamed texture's piece ([`PLACED`]) is the
/// allocator's free space once the texture is destroyed, and leaves here
/// then; a texture object's bytes ([`OBJECT`]), committed or in the alias
/// pool's heap, go back to the system, whose figures may count them a few
/// frames longer.
pub(crate) struct Going {
    /// Submissions started, the frame, the bytes by [`PLACED`] and
    /// [`OBJECT`]: not finished.
    entries: VecDeque<(u64, u64, [u64; 2])>,
    /// Objects' bytes whose submissions have finished, by the frame they
    /// leave at (ascending).
    frames: VecDeque<(u64, u64)>,
    bytes: [u64; 2],
}

/// [`Going`]'s bytes of streamed textures' pieces, and of texture objects.
pub(crate) const PLACED: usize = 0;
pub(crate) const OBJECT: usize = 1;

impl Going {
    pub(crate) const fn new() -> Self {
        Going { entries: VecDeque::new(), frames: VecDeque::new(), bytes: [0; 2] }
    }

    /// `bytes` (`placed`: a streamed texture's piece) let go with `started`
    /// submissions started, at `frame` (no earlier than the last's: read
    /// under the lock).
    pub(crate) fn add(&mut self, started: u64, frame: u64, placed: bool, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let kind = if placed { PLACED } else { OBJECT };
        self.bytes[kind] += bytes;
        match self.entries.back_mut() {
            Some(last) if last.0 == started && last.1 == frame => last.2[kind] += bytes,
            _ => {
                let mut by = [0; 2];
                by[kind] = bytes;
                self.entries.push_back((started, frame, by));
            }
        }
    }

    /// Lets go of what is gone with submissions up to `finished` finished
    /// at `frame`: pieces once their submissions finished, objects a few
    /// frames later. Entries are looked at oldest first, and the first whose
    /// submissions have not finished stops it (later ones started no
    /// earlier).
    pub(crate) fn prune(&mut self, finished: u64, frame: u64) {
        while let Some(&(started, at, by)) = self.entries.front() {
            if finished < started {
                break;
            }
            self.entries.pop_front();
            self.bytes[PLACED] -= by[PLACED];
            if by[OBJECT] > 0 {
                // (Frames are in their order: one entry per frame.)
                let leaves = at + GOING_FRAMES;
                match self.frames.back_mut() {
                    Some(last) if last.0 >= leaves => last.1 += by[OBJECT],
                    _ => self.frames.push_back((leaves, by[OBJECT])),
                }
            }
        }
        while let Some(&(leaves, bytes)) = self.frames.front() {
            if frame < leaves {
                break;
            }
            self.frames.pop_front();
            self.bytes[OBJECT] -= bytes;
        }
    }

    /// Records `by` let go with `started` submissions started at `frame`,
    /// and prunes as of `finished` ([`Going::add`], [`Going::prune`]).
    pub(crate) fn note(&mut self, started: u64, frame: u64, by: [u64; 2], finished: u64) {
        self.add(started, frame, true, by[PLACED]);
        self.add(started, frame, false, by[OBJECT]);
        self.prune(finished, frame);
    }

    /// The bytes not yet gone, by [`PLACED`] and [`OBJECT`].
    pub(crate) fn bytes(&self) -> [u64; 2] {
        self.bytes
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len() + self.frames.len()
    }
}

/// [`GOING`]'s lock, pruned as of now.
fn going_now() -> std::sync::MutexGuard<'static, Going> {
    let mut going = GOING.lock().unwrap_or_else(|e| e.into_inner());
    going.prune(crate::host::finished(), crate::frame::current());
    going
}

/// Hands what left the hold to `crate::host::retire`, counted.
fn let_go(out: Vec<(Why, u64, Held, Charge<'static>)>) {
    if out.is_empty() {
        return;
    }
    let mut by = [0u64; 2];
    for (why, n, held, charge) in out {
        let kind = if held.1 { PLACED } else { OBJECT };
        crate::lifetime::event(&held.0, crate::lifetime::Event::Exit(why));
        COUNT[EXITS + kind * 3 + why as usize].fetch_add(1, Relaxed);
        COUNT[LET_GO + why as usize].fetch_add(1, Relaxed);
        COUNT[LET_GO_BYTES + why as usize].fetch_add(n, Relaxed);
        by[if held.1 { PLACED } else { OBJECT }] += n;
        if held.1 && crate::heaphold::tracing() {
            let how = match why {
                Why::Age => "held the hold time",
                Why::Cap => "past the cap",
                Why::Pressure => "the card past its target",
            };
            crate::heaphold::trace_texture(&held.0, true, how);
        }
        // The hold may not own the last COM reference. Keep the reservation
        // until both our Release returns and the actual destruction fires.
        let charge = std::sync::Arc::new(charge);
        let observed = charge.clone();
        if !crate::lifetime::backing::observe(&held.0, move || {
            COUNT[RECLAIMED + kind].fetch_add(n, Relaxed);
            drop(observed);
        }) {
            COUNT[UNOBSERVED].fetch_add(1, Relaxed);
        }
        // Tuple fields drop in order: Release first, then its byte charge.
        crate::host::retire_held(held.0, charge, n, why);
    }
    pending(by);
}

/// Bytes of released textures ([`release`]), held no more or never held,
/// by [`PLACED`] and [`OBJECT`], wait for the host to destroy them
/// ([`Going`]).
fn pending(by: [u64; 2]) {
    // (The count and frame read under the lock: entries go in their order.)
    let mut going = GOING.lock().unwrap_or_else(|e| e.into_inner());
    let (started, frame) = (crate::host::started(), crate::frame::current());
    going.note(started, frame, by, crate::host::finished());
}

/// Bytes of the streamed textures' heaps that become their free space if
/// the card asks: the pieces held now, and those released whose textures
/// are not destroyed yet ([`Going`]). The kept mip textures' trim counts
/// them as potential free space with the heaps' own (`crate::mips` `Store::trim`). Texture objects' bytes are not: they go back to the
/// system, not to those heaps. An estimate: the pieces not yet destroyed
/// are [`Going`]'s, and a texture larger than a heap of the pools is
/// counted as a piece although its heap is its own (larp #1181 review,
/// finding 3).
pub(crate) fn reclaimable() -> u64 {
    HELD[2].load(Relaxed) + going_now().bytes()[PLACED]
}

/// Textures held now, their bytes, and of them the bytes in the streamed
/// textures' heaps (`crate::cardmem` `line`).
pub(crate) fn held() -> [u64; 3] {
    HELD.each_ref().map(|h| h.load(Relaxed))
}

/// The memory line's part (`crate::shadow` `memory_line`, once a minute in
/// every build); the counts are since the last call.
pub(crate) fn line() {
    static LAST: Mutex<([u64; COUNTS], u64)> = Mutex::new(([0; COUNTS], 0));
    let now = crate::host::now_ms();

    let (since, seconds) = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let counts = COUNT.each_ref().map(|c| c.load(Relaxed));
        let since: [u64; COUNTS] = std::array::from_fn(|i| counts[i] - last.0[i]);
        let seconds = (now.saturating_sub(last.1) as f64 / 1000.0).max(0.001);
        *last = (counts, now);
        (since, seconds)
    };
    let s = settings();
    let mb = |b: u64| b >> 20;
    let [count, bytes, placed] = held();
    let [retiring_placed, retiring_object] = RETIRING.classes();
    tracing::info!("  hold: held_mb={} retiring_mb={} placed_retiring_mb={} title_copy_retiring_mb={} refused={} placed_refused={} title_copy_refused={} \
        placed_exits_age_cap_pressure={}/{}/{} title_copy_exits_age_cap_pressure={}/{}/{} \
        placed_reclaimed_mb={} title_copy_reclaimed_mb={} destruction_unobserved={}",
        mb(bytes), mb(retiring_placed + retiring_object), mb(retiring_placed), mb(retiring_object), since[PASSED], since[REFUSED], since[REFUSED+1],
        since[EXITS], since[EXITS+1], since[EXITS+2], since[EXITS+3], since[EXITS+4], since[EXITS+5],
        mb(since[RECLAIMED]), mb(since[RECLAIMED+1]), since[UNOBSERVED]);
    if !s.on() {
        let (going, records) = {
            let going = going_now();
            (going.bytes(), going.len())
        };
        tracing::info!(
            "  released textures: {:.1} released a second, not held (LARP_HOLD_RELEASED_S or _MB is 0); released and \
             not yet destroyed (estimated): {} MB of the streamed textures' heaps, {} MB of objects, in {records} records",
            since[RELEASED] as f64 / seconds,
            mb(going[PLACED]),
            mb(going[OBJECT]),
        );
        return;
    }
    let cap = cap_now(&s);
    let (going, records) = {
        let going = going_now();
        (going.bytes(), going.len())
    };
    let gone = |kind: usize| mb(going[kind]);
    tracing::info!(
        "  released textures held before the host destroys them ({} s, cap {} MB): {:.1} released a second, {} held, \
         {} not held{}; held now {count}, {} MB ({} MB in the streamed textures' heaps); let go since the last line: \
         {} by age ({} MB), {} by the cap ({} MB), {} as the card passed its target ({} MB); released and not yet \
         destroyed (estimated): {} MB of the streamed textures' heaps, {} MB of objects, in {records} records",
        s.hold_ms / 1000,
        mb(cap),
        since[RELEASED] as f64 / seconds,
        since[HELD_IN],
        since[PASSED],
        if PRESSURE.load(Relaxed) { ", the card past its target now" } else { "" },
        mb(bytes),
        mb(placed),
        since[LET_GO + Why::Age as usize],
        mb(since[LET_GO_BYTES + Why::Age as usize]),
        since[LET_GO + Why::Cap as usize],
        mb(since[LET_GO_BYTES + Why::Cap as usize]),
        since[LET_GO + Why::Pressure as usize],
        mb(since[LET_GO_BYTES + Why::Pressure as usize]),
        gone(PLACED),
        gone(OBJECT),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    fn ids(out: &[(Why, u64, u32)]) -> Vec<(Why, u32)> {
        out.iter().map(|&(why, _, id)| (why, id)).collect()
    }

    #[test]
    fn the_defaults_are_a_minute_and_two_gib() {
        let s = Settings::from(None, None);
        assert_eq!(s, Settings { hold_ms: 60_000, cap: 2048 * MB, cap_given: false });
        assert!(s.on());
        let s = Settings::from(Some(" 30 "), Some("512"));
        assert_eq!(s, Settings { hold_ms: 30_000, cap: 512 * MB, cap_given: true });
        assert_eq!(Settings::from(Some("soon"), Some("lots")), Settings::from(None, None));
    }

    /// `LARP_HOLD_RELEASED_S=0` or `LARP_HOLD_RELEASED_MB=0`: nothing is
    /// held, as before the hold.
    #[test]
    fn either_switch_at_zero_turns_the_hold_off() {
        for s in [Settings::from(Some("0"), None), Settings::from(None, Some("0"))] {
            assert!(!s.on());
            assert!(!holds(&s, false, cap_for(&s, None), MB));
        }
        let on = Settings::from(None, None);
        assert!(holds(&on, false, on.cap, MB));
    }

    /// Nothing is held while the card is past its target, nor a texture
    /// larger than the cap alone.
    #[test]
    fn nothing_is_held_under_pressure_or_past_the_cap() {
        let s = Settings::from(None, None);
        assert!(!holds(&s, true, s.cap, MB));
        assert!(!holds(&s, false, 64 * MB, 65 * MB));
        assert!(holds(&s, false, 64 * MB, 64 * MB));
    }

    /// A texture of no bytes is not held: its bytes are another entry's
    /// (an object at a loaded handle), and one of none would pass the cap.
    #[test]
    fn a_texture_of_no_bytes_is_not_held() {
        let s = Settings::from(None, None);
        assert!(!holds(&s, false, s.cap, 0));
        assert!(holds(&s, false, s.cap, 1));
    }

    /// The default cap is no more than an eighth of the card's target; a
    /// cap given is the cap.
    #[test]
    fn the_default_cap_scales_with_a_small_card() {
        let s = Settings::from(None, None);
        assert_eq!(cap_for(&s, Some(24_300 * MB)), 2048 * MB, "an RTX 5090");
        assert_eq!(cap_for(&s, Some(7_200 * MB)), 900 * MB, "an 8 GB card");
        assert_eq!(cap_for(&s, None), 2048 * MB, "no figures");
        let given = Settings::from(None, Some("4096"));
        assert_eq!(cap_for(&given, Some(7_200 * MB)), 4096 * MB);
    }

    /// Entries leave oldest first, each once it has been held the hold
    /// time, and not before.
    #[test]
    fn entries_leave_oldest_first_by_age() {
        let mut q = Queue::new();
        q.push(1_000, MB, false, 1);
        q.push(2_000, MB, true, 2);
        q.push(3_000, MB, false, 3);
        assert!(q.drain(60_999, 60_000, u64::MAX, 0).is_empty(), "none held a minute yet");
        assert_eq!(ids(&q.drain(62_000, 60_000, u64::MAX, 0)), [(Why::Age, 1), (Why::Age, 2)]);
        assert_eq!((q.len(), q.bytes(), q.placed), (1, MB, 0));
        assert_eq!(ids(&q.drain(63_000, 60_000, u64::MAX, 0)), [(Why::Age, 3)]);
        assert_eq!((q.len(), q.bytes()), (0, 0));
    }

    /// A hold whose clock reads earlier than the last one's keeps the order
    /// of the holds: the oldest still leaves first.
    #[test]
    fn the_order_is_the_order_of_the_holds() {
        let mut q = Queue::new();
        q.push(5_000, MB, false, 1);
        q.push(4_000, MB, false, 2);
        assert!(q.drain(64_999, 60_000, u64::MAX, 0).is_empty());
        assert_eq!(ids(&q.drain(65_000, 60_000, u64::MAX, 0)), [(Why::Age, 1), (Why::Age, 2)]);
    }

    /// Past the cap, the oldest leave until the bytes held are at or under
    /// it, however young.
    #[test]
    fn the_cap_lets_go_of_the_oldest() {
        let mut q = Queue::new();
        for id in 1..=4 {
            q.push(1_000 * u64::from(id), 3 * MB, false, id);
        }
        assert_eq!(ids(&q.drain(5_000, 60_000, 6 * MB, 0)), [(Why::Cap, 1), (Why::Cap, 2)]);
        assert_eq!(q.bytes(), 6 * MB);
        assert!(q.drain(5_000, 60_000, 6 * MB, 0).is_empty(), "at the cap");
    }

    /// A hold whose look at the card was before a sweep let go of
    /// everything for the card's target is refused when it reads the card
    /// again under the queue's lock, not held until the next sweep; else it
    /// is held, with the oldest past the cap let go.
    #[test]
    fn a_hold_reads_the_card_again_under_the_lock() {
        let mut q = Queue::new();
        q.push(1_000, 2 * MB, true, 1);
        assert_eq!(ids(&q.drain(1_000, 60_000, u64::MAX, u64::MAX)), [(Why::Pressure, 1)]);
        let retiring = Retiring::default();
        assert!(!q.admit(&retiring, true, 1_001, MB, true, 4 * MB, || 2).0);
        assert!(q.admit(&retiring, false, 1_002, 3 * MB, true, 4 * MB, || 3).0);
        assert!(!q.admit(&retiring, false, 1_002, 5 * MB, true, 4 * MB, || 4).0);
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn retiring_stock_is_charged_to_the_exiting_class_not_the_admitter() {
        let retiring = Retiring::default();
        let mut q = Queue::new();
        q.push(0, MB, true, ());
        q.push(1, 2 * MB, false, ());
        let (_, mut out) = q.admit(&retiring, false, 2, 2 * MB, false, 3 * MB, || ());
        assert_eq!(retiring.classes(), [MB, 2 * MB]);
        drop(out.pop());
        assert_eq!(retiring.classes(), [MB, 0]);
        drop(out);
        assert_eq!(retiring.bytes(), 0);
    }

    #[test]
    fn concurrent_burst_retires_only_the_excess_until_destruction() {
        let retiring = Retiring::default();
        let queue = Mutex::new(Queue::new());
        for id in 0..8 { queue.lock().unwrap().push(0, MB, true, id); }
        let exits = std::thread::scope(|s| {
            let threads: Vec<_> = (0..16).map(|_| s.spawn(|| {
                let (admitted, out) = queue.lock().unwrap().admit(&retiring, false, 1, 2 * MB, false, 8 * MB, || 9);
                assert!(!admitted);
                out
            })).collect();
            threads.into_iter().flat_map(|t| t.join().unwrap()).collect::<Vec<_>>()
        });
        assert_eq!(exits.len(), 2);
        assert_eq!(retiring.bytes(), 2 * MB);
        assert_eq!(queue.lock().unwrap().bytes(), 6 * MB);
        drop(exits);
        assert_eq!(retiring.bytes(), 0);
        assert!(queue.lock().unwrap().admit(&retiring, false, 2, 2 * MB, false, 8 * MB, || 10).0);
    }

    #[test]
    fn pressure_evicts_only_the_requested_bytes_in_whole_entries() {
        let mut q = Queue::new();
        for n in 1..=4 { q.push(1, MB, false, n); }
        assert_eq!(ids(&q.drain(2, 60_000, u64::MAX, MB + 1)), [(Why::Pressure, 1), (Why::Pressure, 2)]);
        assert_eq!(q.bytes(), 2 * MB);
    }

    /// A request larger than the queue releases all entries, oldest first.
    #[test]
    fn pressure_greater_than_the_hold_releases_every_entry() {
        let mut q = Queue::new();
        q.push(1_000, MB, true, 1);
        q.push(2_000, 2 * MB, true, 2);
        let out = q.drain(2_000, 60_000, u64::MAX, u64::MAX);
        assert_eq!(ids(&out), [(Why::Pressure, 1), (Why::Pressure, 2)]);
        assert_eq!(out.iter().map(|o| o.1).sum::<u64>(), 3 * MB);
        assert_eq!((q.len(), q.bytes(), q.placed), (0, 0, 0));
    }

    /// What was let go counts until the submissions running at its release
    /// have finished and a few frames have passed.
    #[test]
    fn bytes_let_go_count_until_they_are_gone() {
        let mut g = Going::new();
        g.add(10, 100, false, 5 * MB);
        g.prune(9, 200);
        assert_eq!(g.bytes(), [0, 5 * MB], "a submission running at the release has not finished");
        g.prune(10, 102);
        assert_eq!(g.bytes(), [0, 5 * MB], "finished, but within the frames");
        g.prune(10, 103);
        assert_eq!((g.bytes(), g.len()), ([0, 0], 0));
    }

    /// Releases at the same submission count and frame are one record, and
    /// a run of frames under the card's target (the sweeps prune, the trim
    /// never asks) keeps a few frames of records, not one per release
    /// since the start (larp #1181 review: it grew without bound).
    #[test]
    fn records_of_bytes_let_go_stay_few_under_the_target() {
        let mut g = Going::new();
        let mut started = 0;
        for frame in 0..10_000u64 {
            // Two submissions a frame, each finished by the next frame's
            // sweep, and a few releases at each.
            for _ in 0..2 {
                started += 1;
                for i in 0..5 {
                    g.add(started, frame, i % 2 == 0, MB);
                }
            }
            g.prune(started.saturating_sub(2), frame);
            assert!(g.len() <= 2 * (GOING_FRAMES as usize + 2), "{} records at frame {frame}", g.len());
        }
        // The sums are kept, not walked: they equal the records'.
        for kind in [PLACED, OBJECT] {
            let waiting = if kind == OBJECT { g.frames.iter().map(|f| f.1).sum::<u64>() } else { 0 };
            assert_eq!(g.bytes()[kind], g.entries.iter().map(|e| e.2[kind]).sum::<u64>() + waiting);
        }
        assert!(g.bytes()[OBJECT] > 0);
    }

    /// A streamed texture's piece leaves the record once its texture is
    /// destroyed, when it is the allocator's free space (counted there);
    /// counted here too, the trim took it twice. An object's bytes go back
    /// to the system, whose figures may count them a few frames longer.
    #[test]
    fn a_piece_leaves_once_destroyed_an_object_a_few_frames_later() {
        let mut g = Going::new();
        g.add(10, 100, true, 4 * MB);
        g.add(10, 100, false, MB);
        g.add(11, 100, true, 2 * MB);
        assert_eq!(g.len(), 2);
        g.prune(10, 100);
        assert_eq!(g.bytes(), [2 * MB, MB], "the first submission's piece is free space now");
        g.prune(11, 101);
        assert_eq!(g.bytes(), [0, MB]);
        g.prune(11, 103);
        assert_eq!((g.bytes(), g.len()), ([0, 0], 0));
    }

    /// With the hold off no sweep prunes (larp #1181 review, finding 1):
    /// every release still records its bytes, and the records are pruned
    /// as they are made, so a long run keeps a few of them.
    #[test]
    fn records_stay_few_with_no_sweep() {
        let mut g = Going::new();
        let mut started = 0;
        for frame in 0..2_000u64 {
            for _ in 0..5 {
                started += 1;
                g.note(started, frame, [MB, MB], started - 1);
            }
            assert!(g.len() <= GOING_FRAMES as usize + 2, "{} records at frame {frame}", g.len());
        }
    }

    /// Submissions that go on while the title's frame does not (a load
    /// screen): finished objects wait for their frames in one record, not
    /// one per submission.
    #[test]
    fn finished_objects_at_one_frame_are_one_record() {
        let mut g = Going::new();
        for started in 1..=10_000u64 {
            g.note(started, 7, [MB, MB], started);
        }
        assert_eq!(g.len(), 1);
        assert_eq!(g.bytes(), [0, 10_000 * MB]);
        g.prune(10_000, 7 + GOING_FRAMES);
        assert_eq!((g.len(), g.bytes()), (0, [0, 0]));
    }
}
