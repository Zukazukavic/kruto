//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`larp run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::{Arc, Mutex, MutexGuard};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`larp run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

pub(crate) fn effective_budget(system: u64) -> u64 {
    match ASKED.load(Relaxed) { 0 => system, asked => system.min(asked) }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
    pressure: bool,
    placed: Option<Arc<AtomicU64>>,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None, heaps: 0, pressure: false, placed: None });

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none.
fn look() -> MutexGuard<'static, Look> {
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Telemetry before host creation must neither create a device nor cache a miss.
    let Some(host) = crate::host::host_if_initialized() else { return l };
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return l;
    }
    l.figures = host.video_memory().map(|[system, used, ..]| Figures {
        budget: effective_budget(system),
        system,
        used,
    });
    l.heaps = resident_heaps();
    l.placed = None;
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    // Refuse new holds while reclaiming to the low watermark.
    let desired = pressure_request(l.figures, l.pressure);
    l.pressure = desired != 0;
    crate::hold::set_pressure(l.pressure);
    // Credit outstanding releases once per budget sample. Both holds draw
    // from one relief request, rather than each flushing for the same bytes.
    let mut relief = relief();
    relief.sample(desired, crate::heaphold::retiring_bytes() + crate::hold::retiring_bytes());
    l
}

/// Whether the card's use plus the reserve is past the target: what the
/// kept mip textures are dropped for (`crate::mips` `Store::trim`), and
/// what lets go of the released textures held (`crate::hold`). No figures:
/// no.
pub(crate) fn pressed(figures: Option<Figures>) -> bool {
    figures.is_some_and(|f| f.used.saturating_add(f.reserve()) > f.target())
}

fn pressure_request(figures: Option<Figures>, active: bool) -> u64 {
    let Some(f) = figures else { return 0 };
    if !active && !pressed(figures) { return 0; }
    let low = f.target() - f.target() / 16;
    f.used.saturating_add(f.reserve()).saturating_sub(low)
}

/// Sample replacement and held→retiring transfer share this lock. The sample
/// either sees the reservation or precedes its credit, never both.
#[derive(Default)]
pub(crate) struct Relief(pub u64);
impl Relief {
    fn sample(&mut self, desired: u64, pending: u64) { self.0 = desired.saturating_sub(pending); }
    pub(crate) fn credit(&mut self, bytes: u64) { self.0 = self.0.saturating_sub(bytes); }
}
static RELIEF: Mutex<Relief> = Mutex::new(Relief(0));
pub(crate) fn relief() -> MutexGuard<'static, Relief> { RELIEF.lock().unwrap_or_else(|e| e.into_inner()) }

#[cfg(test)]
#[test]
fn sample_on_either_side_of_transfer_credits_one_exit_once() {
    for sample_first in [true, false] {
        let mut r = Relief(64);
        if sample_first { r.sample(64, 0); }
        r.credit(32);
        if !sample_first { r.sample(64, 32); }
        assert_eq!(r.0, 32);
    }
}

fn resident_heaps() -> u64 {
    crate::heaphold::resident_bytes(crate::texheap::bytes().map_or(0, |[heaps, _]| heaps))
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().figures
}

/// The texture detail the player asked for (`larp_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/larp` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        larp_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (figures, at_look) = { let l = look(); (l.figures, l.heaps) };
    let Some(f) = figures else { return true };
    let grown = resident_heaps().saturating_sub(at_look);
    f.used.saturating_add(grown).saturating_add(bytes) <= f.target()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under four fifths of the budget. Copies are made as the world loads,
/// before its textures and targets are on the card: the fifth is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks.
fn may_place(bytes: u64, upload: bool) -> Option<Placement> {
    let mut l = look();
    let Some(f) = l.figures else { return (!upload).then_some(Placement(None, bytes)) };
    let limit = placement_limit(f, upload, l.pressure)?;
    let epoch = l.placed.get_or_insert_with(Default::default);
    reserve_placement(epoch, f.used, limit, bytes)
        .then(|| Placement(Some(epoch.clone()), bytes))
}

fn placement_limit(f: Figures, upload: bool, pressure: bool) -> Option<u64> {
    let limit = f.budget / 10 * 8;
    if !upload { return Some(limit); }
    (!pressure).then_some(limit.min(f.target().saturating_sub(f.reserve())))
}

/// The counter belongs to one sample. A failure after a new sample can
/// only refund the old counter, never a successful newer allocation.
struct Placement(Option<Arc<AtomicU64>>, u64);
impl Drop for Placement {
    fn drop(&mut self) {
        if let Some(epoch) = &self.0 { epoch.fetch_sub(self.1, Relaxed); }
    }
}

impl Placement {
    fn allocate<T>(mut self, local: &AtomicU64, cap: u64, refused: impl FnOnce(), make: impl FnOnce() -> Option<T>) -> Option<T> {
        if !reserve_placement(local, 0, cap, self.1) { refused(); return None; }
        let made = make();
        if made.is_some() { self.0 = None; } else { local.fetch_sub(self.1, Relaxed); }
        made
    }
}

pub(crate) fn place<T>(bytes: u64, local: &AtomicU64, cap: u64, refused: impl FnOnce(), make: impl FnOnce() -> Option<T>) -> Option<T> {
    let Some(reservation) = may_place(bytes, false) else { refused(); return None; };
    reservation.allocate(local, cap, refused, make)
}

/// Optional staging shares the placement epoch with shadow copies, but never
/// spends the streaming reserve or allocates during hold's pressure hysteresis.
/// `full` counts only the staging cap, not a budget refusal or a driver failure.
pub(crate) fn place_upload<T>(bytes: u64, local: &AtomicU64, cap: u64, full: impl FnOnce(), make: impl FnOnce() -> Option<T>) -> Option<T> {
    may_place(bytes, true)?.allocate(local, cap, full, make)
}

fn reserve_placement(placed: &AtomicU64, used: u64, limit: u64, bytes: u64) -> bool {
    placed.fetch_update(Relaxed, Relaxed, |current| {
        let next = current.checked_add(bytes)?;
        (next <= limit.checked_sub(used)?).then_some(next)
    }).is_ok()
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`]. Sharing saves memory and nothing else,
/// so a card with room keeps a host copy of its own for each resource.
/// `LARP_ALIAS_SHARE=1` or `0` says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("LARP_ALIAS_SHARE").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    // By the first figures there are, and then for the run: the budget
    // moves while the title runs, and a pool laid out is not taken apart.
    static BY_BUDGET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_BUDGET.get() {
        Some(&share) => share,
        None => figures().is_some_and(|f| *BY_BUDGET.get_or_init(|| f.budget < SHARE_UNDER)),
    })
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.)
const SHARE_UNDER: u64 = 10 << 30;

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The card's bytes by class ([`CLASSES`]), from its bytes by pool `pools`,
/// the free space of the layer's heaps `free`, the kept mip textures'
/// bytes `kept`, the bytes of the released textures held (`crate::hold`)
/// as streamed textures' pieces and as texture objects', and the card's use
/// `used` (what no pool names is with the required).
///
/// The kept textures and the held pieces are a cache, taken out of the
/// streamed pool they are in; the held objects are a cache taken out of the
/// pools of texture objects (committed, or in the alias pool's heaps). Each
/// is taken from its own pool, not from a class that holds others too (the
/// title's streaming holds geometry as well), and the held objects by what
/// the hold says they are, not by what was left of the pieces.
fn by_class(pools: &[(Pool, u64)], free: u64, kept: u64, held: [u64; 2], used: u64) -> [u64; CLASSES.len()] {
    let of = |wanted: &[Pool]| pools.iter().filter(|(p, _)| wanted.contains(p)).map(|&(_, b)| b).sum::<u64>();
    let streamed = of(&[Pool::Streamed]);
    let kept = kept.min(streamed);
    let held_placed = held[0].min(streamed - kept);
    let held_objects = held[1].min(of(&[Pool::Textures, Pool::AliasPool]));
    let mut by = [0u64; CLASSES.len()];
    for &(pool, bytes) in pools {
        by[class(pool) as usize] += bytes;
    }
    // (Streamed is the title's streaming, the objects' pools the required.)
    by[class(Pool::Streamed) as usize] -= kept + held_placed;
    by[class(Pool::Textures) as usize] -= held_objects;
    by[Class::Cache as usize] += kept + held_placed + held_objects + free;
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += used.saturating_sub(named);
    by
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let [held_n, held, held_placed] = crate::hold::held();
    // The streamed textures' heaps the allocator let go and the layer holds
    // (`crate::heaphold`) are in no pool: free space of a cache, as the
    // layer's heaps' own.
    let held_heaps = crate::heaphold::held_bytes(crate::texheap::bytes().map_or(0, |[heaps, _]| heaps));
    let by = by_class(
        &a.largest(crate::hostmem::Place::Card),
        a.free[crate::hostmem::Place::Card as usize] + held_heaps,
        kept,
        [held_placed, held.saturating_sub(held_placed)],
        f.used,
    );
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all]| {
        format!(
            "; the streamed textures' heaps: {blocks} of {} MB, {} MB in heaps of one texture",
            mb(crate::texheap::BLOCK),
            mb(all.saturating_sub(pooled))
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required; the cache has {held_n} released textures held, {} MB, and {} MB of heaps let go by the \
         allocator held){heaps}; since the last line: {} of \
         {} looks over the target, {} kept textures dropped for it ({} MB), {} textures placed in a heap made past it, {} \
         given a heap of their own; of {} streamed textures placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        mb(held),
        mb(held_heaps),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod tests {
    use super::{Class, Figures, Pool, by_class, pressed};

    const MB: u64 = 1 << 20;

    fn figures(budget: u64, used: u64) -> Option<Figures> {
        Some(Figures { budget, system: budget, used })
    }

    /// The released textures held (`crate::hold`) go, and none is held,
    /// once the use plus the reserve passes the target: on the RTX 5090 of
    /// the #1181 crash (a budget of 25.9 GB, 12.8 GB in use) they stay.
    #[test]
    fn the_hold_is_pressed_once_the_use_with_the_reserve_passes_the_target() {
        let budget = 25_900 * MB;
        let f = figures(budget, 0).unwrap();
        assert!(!pressed(figures(budget, 12_800 * MB)));
        let edge = f.target() - f.reserve();
        assert!(!pressed(figures(budget, edge)), "at the target with the reserve");
        assert!(pressed(figures(budget, edge + 1)));
        assert!(!pressed(None), "no figures: nothing is said");
        // An 8 GB card with 7 GB in use.
        assert!(pressed(figures(7_600 * MB, 7_000 * MB)));
    }

    #[test]
    fn pressure_relief_has_separate_entry_and_exit_thresholds() {
        let budget = 8192 * MB;
        let f = figures(budget, 0).unwrap();
        let high = f.target() - f.reserve();
        let low = high - f.target() / 16;
        let request = |used, active| super::pressure_request(figures(budget, used), active);
        assert_eq!(request(high, false), 0);
        assert_eq!(request(high + 1, false), high + 1 - low);
        assert_eq!(request(low + MB, true), MB);
        assert_eq!(request(low, true), 0);
    }

    /// The held textures are taken from the pools they are in: pieces from
    /// the streamed pool (not from geometry, in the same class), objects
    /// from the texture objects' pools by the hold's own split (not by what
    /// was left of the pieces), so no other pool's bytes are called a cache.
    #[test]
    fn held_textures_are_a_cache_taken_from_their_own_pools() {
        let pools = [(Pool::Streamed, 100 * MB), (Pool::Geometry, 500 * MB), (Pool::Textures, 300 * MB), (Pool::Copies, 50 * MB)];
        let used = 1_000 * MB;
        // 40 MB kept, 80 MB of pieces and 30 MB of objects held: of the
        // pieces only the 60 MB the streamed pool has left are its.
        let by = by_class(&pools, 0, 40 * MB, [80 * MB, 30 * MB], used);
        assert_eq!(by[Class::Cache as usize], (40 + 60 + 30) * MB);
        assert_eq!(by[Class::TitleDemand as usize], 500 * MB, "geometry is all the streaming left");
        assert_eq!(by[Class::Required as usize], (300 - 30 + 50) * MB, "the objects' pool less the held, and what no pool names");
        assert_eq!(by[Class::Placeable as usize], 50 * MB);
        assert_eq!(by.iter().sum::<u64>(), used);
        // Objects held past what the objects' pools hold are not taken from
        // another pool of the required class.
        let pools = [(Pool::Textures, 10 * MB), (Pool::FedHeap, 200 * MB)];
        let by = by_class(&pools, 0, 0, [0, 50 * MB], 210 * MB);
        assert_eq!(by[Class::Cache as usize], 10 * MB);
        assert_eq!(by[Class::Required as usize], 200 * MB);
    }
}

#[cfg(test)]
mod placement_budget_tests {
    use super::*;

    #[test]
    fn staging_keeps_the_texture_reserve_and_refuses_during_pressure_relief() {
        let f = Figures { budget: 1 << 30, system: 1 << 30, used: 0 };
        assert_eq!(placement_limit(f, true, false), Some(512 << 20));
        assert_eq!(placement_limit(f, true, true), None);
        assert_eq!(placement_limit(f, false, true), Some(f.budget / 10 * 8));
    }

    #[test]
    fn failed_placements_refund_both_limits_in_the_original_epoch() {
        let old = Arc::new(AtomicU64::new(0));
        let new = Arc::new(AtomicU64::new(0));
        let local = AtomicU64::new(0);
        let reserve = |epoch: &Arc<AtomicU64>| {
            assert!(reserve_placement(epoch, 0, 20, 10));
            Placement(Some(epoch.clone()), 10)
        };
        assert_eq!(reserve(&old).allocate(&local, 9, || (), || Some(())), None);
        assert_eq!((old.load(Relaxed), local.load(Relaxed)), (0, 0));
        assert_eq!(reserve(&old).allocate(&local, 20, || panic!(), || {
            reserve(&new).allocate(&local, 20, || panic!(), || Some(())).unwrap();
            None::<()>
        }), None);
        assert_eq!((old.load(Relaxed), new.load(Relaxed), local.load(Relaxed)), (0, 10, 10));
    }

    #[test]
    fn only_one_racing_request_can_take_the_last_bytes() {
        let placed = AtomicU64::new(0);
        let barrier = std::sync::Barrier::new(8);
        let winners = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8).map(|_| s.spawn(|| {
                barrier.wait();
                reserve_placement(&placed, 16, 24, 8)
            })).collect();
            workers.into_iter().map(|w| usize::from(w.join().unwrap())).sum::<usize>()
        });
        assert_eq!(winners, 1);
        assert_eq!(placed.load(Relaxed), 8);
        assert!(!reserve_placement(&placed, 25, 24, 0));
        assert!(!reserve_placement(&placed, 0, u64::MAX, u64::MAX));
        assert_eq!(placed.load(Relaxed), 8);
    }
}
