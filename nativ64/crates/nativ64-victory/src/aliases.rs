//! `GetWriteWatch` of physical pages the title shows at several addresses.
//!
//! The kernel's watch (the shim's userfaultfd + `PAGEMAP_SCAN`) marks the page table of the
//! address written through, so a write through one view of a pool page is not seen at its
//! others. Such ranges were refused ([`crate::glue`] before this module): victory-gpu then
//! takes their host copies for memory that is not watched and copies them whole at every
//! refresh, and sends them up to the card whole. Half of the title's mapped pool pages are
//! shown twice or more once in the world (run 19: 171,000 addresses, 10.7 GB), and their
//! buffers were 2.7 GB copied and 1.7 GB sent up a frame.
//!
//! Here such a range is answered for all the views of its pages: the pages written at its
//! own addresses and, through the page tables of every other view, those written there. What
//! one asking finds at another view's address is kept for that view ([`Views::owed`]) until
//! a question about it hears it, so a question resets only what it is told, as the kernel's
//! own does.
//!
//! The views are those the page observer is told of (`viewed`, `remapped`); writes the kernel
//! cannot see (storage writes through the pool file, a fresh view) are touched by
//! [`crate::glue`] so that every view's page table counts them. A view is noted before it is
//! touched, so a write through an old view that an asking of that view takes before the new
//! one is noted is older than the touch, which makes the new view's pages written anyway.
//! The page tables of a view about to change are asked about first (`remapping`), so that
//! what was written through it is kept for its other views. An address left showing fresh
//! zeros (an unmapped tile, a freed page's view) is kept as written here whole ([`zeroed`]):
//! nothing else tells a host copy of it that its bytes changed. A view that changes (a remap,
//! an unmap, a release) leaves all of its page owed to the page's other views: a title thread
//! may write through it after `remapping` asked its page table and before the new mapping
//! throws that page table away (`NATIV64_VICTORY_REMAP_CREDIT=0`: only what `remapping` found).
//! A decommitted range is kept as zeros to come ([`fresh`]) and told written at the first
//! question that finds it committed again. A question the kernel cannot answer goes to
//! [`crate::armed`] ("written" for memory the glue watches, else refused).
//!
//! `NATIV64_VICTORY_ALIAS_WATCH=0` refuses such ranges, as before.
//!
//! `NATIV64_VICTORY_ALIAS_SPLIT=1` (off by default) answers them from marks instead: every
//! view of a page shown at two or more addresses is watched through a second userfaultfd whose
//! faults mark the page at all its views ([`crate::split`]), so nothing asks the kernel about
//! other views, and the questions take no lock here. The tables below still keep the views
//! (the split watch's moves come from [`viewed`]); `owed` stays empty then.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// A physical page of the pool, the unit of views.
const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KPAGE: usize = 4096;
/// Past this many views of one page a range that shows it is refused (what the title shows
/// where it has nothing; victory-gpu's guards stop there too).
pub(crate) const MANY_VIEWS: usize = 64;
const ERROR_INVALID_PARAMETER: u32 = 87;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

/// Whether ranges shown elsewhere too are answered (`NATIV64_VICTORY_ALIAS_WATCH=0`: refused,
/// as before). Read once. How they are answered: `NATIV64_VICTORY_ALIAS_SPLIT=1` from the
/// split watch's marks ([`crate::split::on`]), else by asking every view here.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_ALIAS_WATCH").is_none_or(|v| v != "0"))
}

/// Whether the page observer has told of something: without it the views are not known here,
/// and ranges shown elsewhere are refused as before (`xmem::is_aliased`).
static OBSERVING: AtomicBool = AtomicBool::new(false);

/// The observer is in place (its first call).
pub(crate) fn observing() {
    OBSERVING.store(true, Relaxed);
}

#[derive(Default)]
struct Views {
    /// Address of each 64 KiB page that views a pool page → the pool page (byte offset / PAGE).
    slot: BTreeMap<usize, u64>,
    /// Pool page → the addresses that view it.
    views: HashMap<u64, Vec<usize>>,
    /// Addresses of the 64 KiB pages whose pool page is viewed elsewhere too.
    shared: BTreeSet<usize>,
    /// Writes found at some view's page and not yet told to a question about this address:
    /// a bit per 4 KiB part, by 64 KiB page address.
    owed: BTreeMap<usize, u16>,
    /// Decommitted 4 KiB parts that read zeros once committed again ([`fresh`]), by 64 KiB
    /// page address: moved to `owed` by the first question that finds them committed
    /// ([`ripen`]). Counted in [`FRESH`].
    fresh: BTreeMap<usize, u16>,
    /// With `VICTORY_REFRESH_CHECK=1` only ([`checking`]): what happened at each 64 KiB page
    /// address, for the renderer's stale blocks ([`stale_facts`]).
    facts: Option<HashMap<usize, Facts>>,
    /// With them: the latest questions with reset, (start, end, when, path as in
    /// [`Views::asked`]), at most [`ASKS_KEPT`] (noted by page, the 11-14 GB a frame asked
    /// about would cost more than the answers).
    asks: std::collections::VecDeque<(usize, usize, u64, u8)>,
}

/// The questions [`Views::asks`] keeps: some three frames' worth in the world.
const ASKS_KEPT: usize = 4096;

/// What happened last at a 64 KiB page address, in microseconds since the start plus one (0:
/// never). Kept with `VICTORY_REFRESH_CHECK=1` only.
#[derive(Default, Clone, Copy)]
struct Facts {
    /// It became a view of a pool page (`viewed`).
    viewed: u64,
    /// A storage write through the pool file landed in it (`stored`), and its bytes there.
    stored: u64,
    stored_bytes: u32,
    /// Its page table was asked about, with reset, for another range's question (an other
    /// view of the alias answer, or a view about to change, `changing`).
    by_other: u64,
    /// A write found through another view was kept for it, and the parts (bits of 4 KiB).
    credited: u64,
    credited_parts: u16,
    /// What was kept for it was told to a question about it, and the parts.
    told: u64,
    told_parts: u16,
    /// Its view and what was kept for it were forgotten ([`changed`]), and why: [`REMAPPED`]
    /// or [`FREED`].
    changed: u64,
    changed_why: u8,
    /// It was left showing fresh zeros ([`zeroed`]).
    zeroed: u64,
}

/// Why [`changed`] forgot a range: a change of mappings (`remapped`: a map, an unmap, a freed
/// page's views), or a release of its memory (`freeing`).
pub(crate) const REMAPPED: u8 = 1;
pub(crate) const FREED: u8 = 2;

/// Whether [`Facts`] are kept: `VICTORY_REFRESH_CHECK=1`, the renderer's check. Read once.
pub(crate) fn checking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REFRESH_CHECK").is_some_and(|v| v == "1"))
}

/// Microseconds since the first call, plus one.
fn now_us() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64 + 1
}

fn views() -> MutexGuard<'static, Views> {
    static V: OnceLock<Mutex<Views>> = OnceLock::new();
    V.get_or_init(|| {
        Mutex::new(Views {
            facts: checking().then(HashMap::new),
            ..Default::default()
        })
    })
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}

impl Views {
    /// With [`checking`]: a question with reset about `[start, end)` was answered for all
    /// views (`path` 1), by the kernel alone (2), or refused (3).
    fn asked(&mut self, start: usize, end: usize, path: u8) {
        if self.facts.is_none() {
            return;
        }
        if self.asks.len() == ASKS_KEPT {
            self.asks.pop_front();
        }
        self.asks.push_back((start, end, now_us(), path));
    }

    /// The latest question kept that asked about `at`: when, and its path.
    fn last_asked(&self, at: usize) -> Option<(u64, u8)> {
        self.asks.iter().rev().find(|&&(a, e, _, _)| a <= at && at < e).map(|&(_, _, t, p)| (t, p))
    }

    /// With [`checking`]: `f` on the facts of each 64 KiB page of `[at, end)`.
    fn note(&mut self, at: usize, end: usize, f: impl Fn(&mut Facts)) {
        let Some(facts) = self.facts.as_mut() else {
            return;
        };
        let mut p = at & !(PAGE - 1);
        while p < end {
            f(facts.entry(p).or_default());
            p += PAGE;
        }
    }

    /// Whether a question about `[start, end)` needs more than the kernel's answer there.
    fn touches(&self, start: usize, end: usize) -> bool {
        let first = start & !(PAGE - 1);
        self.shared.range(first..end).next().is_some()
            || self.owed.range(first..end).next().is_some()
            || self.fresh.range(first..end).next().is_some()
    }

    /// Forgets the decommitted parts kept for `[first, end)` (whole 64 KiB pages).
    fn drop_fresh(&mut self, first: usize, end: usize) {
        let gone: Vec<usize> = self.fresh.range(first..end).map(|(&p, _)| p).collect();
        if !gone.is_empty() {
            FRESH.fetch_sub(gone.len() as u64, Relaxed);
        }
        for p in gone {
            self.fresh.remove(&p);
        }
    }

    /// Every 4 KiB part of the pages shown elsewhere too in `[first, end)` (whole 64 KiB
    /// pages) is owed to their other views ([`remap_credit`]): 4 KiB parts credited.
    fn credit_others_whole(&mut self, first: usize, end: usize) -> u64 {
        let shared: Vec<usize> = self.shared.range(first..end).copied().collect();
        let mut n = 0;
        for at in shared {
            let Some(views) = self.slot.get(&at).and_then(|s| self.views.get(s)) else {
                continue;
            };
            let others: Vec<usize> = views.iter().copied().filter(|&q| q != at).collect();
            for q in others {
                *self.owed.entry(q).or_default() = u16::MAX;
                n += (PAGE / KPAGE) as u64;
            }
        }
        n
    }

    fn add(&mut self, at: usize, slot: u64) {
        self.remove(at);
        self.slot.insert(at, slot);
        let v = self.views.entry(slot).or_default();
        v.push(at);
        match v.len() {
            1 => {}
            2 => self.shared.extend(v.iter().copied()),
            _ => {
                self.shared.insert(at);
            }
        }
    }

    fn remove(&mut self, at: usize) {
        let Some(slot) = self.slot.remove(&at) else {
            return;
        };
        self.shared.remove(&at);
        let Some(v) = self.views.get_mut(&slot) else {
            return;
        };
        v.retain(|&a| a != at);
        match v.len() {
            0 => {
                self.views.remove(&slot);
                if crate::split::on() {
                    crate::split::slot_gone(slot as u32 + 1);
                }
            }
            1 => {
                self.shared.remove(&v[0]);
            }
            _ => {}
        }
    }

    /// The 4 KiB page at `page` was found written: owed to every view of its pool page, the
    /// address itself with `itself`.
    fn credit(&mut self, page: usize, itself: bool) {
        let at = page & !(PAGE - 1);
        let bit = 1u16 << (page % PAGE / KPAGE);
        if itself {
            *self.owed.entry(at).or_default() |= bit;
        }
        let Some(views) = self.slot.get(&at).and_then(|s| self.views.get(s)) else {
            return;
        };
        if views.len() < 2 {
            return;
        }
        let checking = self.facts.is_some();
        let mut credited = Vec::new();
        for &other in views {
            if other != at {
                *self.owed.entry(other).or_default() |= bit;
                if checking {
                    credited.push(other);
                }
            }
        }
        if !credited.is_empty() {
            let now = now_us();
            for other in credited {
                self.note(other, other + 1, |f| {
                    // (The parts of the latest microsecond.)
                    if f.credited != now {
                        f.credited_parts = 0;
                    }
                    f.credited = now;
                    f.credited_parts |= bit;
                });
            }
        }
    }

    /// The other views of the shared pages of `[first, end)` (whole pages) that lie outside
    /// it, as runs of whole pages, and with `many_written` the pages of it shown at too many
    /// places (whose views are left out); `None` if a page has too many and not `many_written`.
    fn others(&self, first: usize, end: usize, many_written: bool) -> Option<(Vec<(usize, usize)>, Vec<usize>)> {
        let mut at: Vec<usize> = Vec::new();
        let mut many = Vec::new();
        for p in self.shared.range(first..end) {
            let Some(views) = self.slot.get(p).and_then(|s| self.views.get(s)) else {
                continue;
            };
            if views.len() > MANY_VIEWS {
                if !many_written {
                    return None;
                }
                many.push(*p);
                continue;
            }
            at.extend(views.iter().copied().filter(|&q| q < first || q >= end));
        }
        at.sort_unstable();
        at.dedup();
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for q in at {
            match runs.last_mut() {
                Some((_, e)) if *e == q => *e += PAGE,
                _ => runs.push((q, q + PAGE)),
            }
        }
        Some((runs, many))
    }

    /// What is owed to `[start, end)`, at most `max` 4 KiB pages in address order, taken from
    /// the books with `reset`.
    fn take(&mut self, start: usize, end: usize, max: usize, reset: bool) -> Vec<usize> {
        let mut told = Vec::new();
        let mut emptied = Vec::new();
        // With `checking`: the parts told, by page.
        let mut parts: Vec<(usize, u16)> = Vec::new();
        for (&at, bits) in self.owed.range_mut(start & !(PAGE - 1)..end) {
            let mut left = *bits;
            let mut here = 0u16;
            while left != 0 && told.len() < max {
                let k = left.trailing_zeros() as usize;
                left &= left - 1;
                let page = at + k * KPAGE;
                if page < start || page >= end {
                    continue;
                }
                told.push(page);
                here |= 1 << k;
                if reset {
                    *bits &= !(1 << k);
                }
            }
            if here != 0 && reset {
                parts.push((at, here));
            }
            if *bits == 0 {
                emptied.push(at);
            }
            if told.len() >= max {
                break;
            }
        }
        for at in emptied {
            self.owed.remove(&at);
        }
        if self.facts.is_some() && !parts.is_empty() {
            let now = now_us();
            for (at, here) in parts {
                self.note(at, at + 1, |f| {
                    f.told = now;
                    f.told_parts = here;
                });
            }
        }
        told
    }
}

/// Since the start ([`line`]): questions answered for all views, by the kernel at their own
/// addresses alone, refused; runs of other views asked about; 4 KiB pages found written at
/// another view's address; nanoseconds of the questions answered for all views.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// A summary of [`STATS`] for the glue's line.
pub(crate) fn line() -> String {
    let s = |i: usize| STATS[i].load(Relaxed);
    if crate::split::on() {
        // (Answered from marks, by the kernel alone, refused.)
        return crate::split::line(s(0), s(1), s(2));
    }
    format!(
        "write-watch questions since the start (NATIV64_VICTORY_ALIAS_WATCH={}): {} answered for all the views of their \
         pages ({} runs of other views asked, {} pages of 4 KiB found written through another view, {:.1} ms), {} by the \
         kernel alone, {} refused",
        u8::from(on()),
        s(0),
        s(3),
        s(4),
        s(5) as f64 / 1e6,
        s(1),
        s(2),
    )
}

/// A summary of [`REMAPS`] for the glue's line.
pub(crate) fn changes_line() -> String {
    let r = |i: usize| REMAPS[i].load(Relaxed);
    format!(
        "write-watch changes since the start: {} pages of 4 KiB of other views credited written at a change of \
         mappings (NATIV64_VICTORY_REMAP_CREDIT={}), {} runs of changing views the kernel could not be asked about \
         (credited whole), {} decommits kept as zeros to come (NATIV64_VICTORY_DECOMMIT={}), {} pages of 4 KiB of \
         them told written once committed again, {} pages of 64 KiB waiting",
        r(0),
        u8::from(remap_credit()),
        r(1),
        r(2),
        u8::from(crate::glue::decommit_on()),
        r(3),
        FRESH.load(Relaxed),
    )
}

/// Pages of a view are about to show something else: what was written through them is kept
/// for their other views, and for the view itself (forgotten by [`changed`] once the change
/// is made; a change that fails before it changed anything names no range there, and the view
/// still hears of what was written through it).
pub(crate) fn changing(ranges: &[(usize, usize)]) {
    // (The split watch marks every view at the write itself: nothing to keep.)
    if !on() || crate::split::on() {
        return;
    }
    let mut v = views();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &(at, len) in ranges {
        let first = at & !(PAGE - 1);
        for &p in v.shared.range(first..at.saturating_add(len)) {
            match runs.last_mut() {
                Some((_, e)) if *e == p => *e += PAGE,
                _ => runs.push((p, p + PAGE)),
            }
        }
    }
    let mut found = Vec::new();
    let now = if v.facts.is_some() { now_us() } else { 0 };
    for (a, e) in runs {
        let before = found.len();
        if win32_linux::writewatch::scan(a, e, true, usize::MAX, &mut found).is_none() {
            // What was written through the run is not known (a mapping there the watch does
            // not cover, or the kernel refused): all of it, for every view of its pages.
            REMAPS[1].fetch_add(1, Relaxed);
            found.truncate(before);
            found.extend((a..e).step_by(KPAGE));
        }
        v.note(a, e, |f| f.by_other = now);
    }
    for page in found {
        v.credit(page, true);
    }
}

/// Whether a view that changes leaves every 4 KiB of its pages shown elsewhere too as written
/// to their other views ([`changed`]): `NATIV64_VICTORY_REMAP_CREDIT=0` leaves them only what
/// [`changing`] found. Read once.
///
/// [`changing`] asks the old view's page table before the change and the mapping is replaced
/// after it, with the title running: a write through the old view in between marks a page
/// table that the new mapping throws away, and the page's other views never hear of it.
fn remap_credit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_REMAP_CREDIT").is_none_or(|v| v != "0"))
}

/// Since the start: 4 KiB parts of other views credited at a change ([`remap_credit`]); runs
/// [`changing`] could not ask about (credited whole); decommitted ranges kept as zeros to come
/// ([`fresh`]); 4 KiB parts of them told once committed ([`ripen`]).
static REMAPS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// 64 KiB pages in [`Views::fresh`] now (no lock needed to see there are none).
static FRESH: AtomicU64 = AtomicU64::new(0);

/// `[at, at + len)` was decommitted (a later commit reads zeros where the title's bytes were):
/// kept, and told as written to the first question that finds a part committed again
/// ([`ripen`]); before that nothing of it can be read. `false` where nothing is kept here
/// (`NATIV64_VICTORY_ALIAS_WATCH=0`, or the split watch, whose questions do not look here).
pub(crate) fn fresh(at: usize, len: usize) -> bool {
    if !on() || crate::split::on() || len == 0 {
        return false;
    }
    let (start, end) = (at & !(KPAGE - 1), at.saturating_add(len).next_multiple_of(KPAGE));
    let mut v = views();
    let mut p = start & !(PAGE - 1);
    while p < end {
        let bits = parts(p, start, end);
        let e = v.fresh.entry(p).or_default();
        if *e == 0 {
            FRESH.fetch_add(1, Relaxed);
        }
        *e |= bits;
        p += PAGE;
    }
    REMAPS[2].fetch_add(1, Relaxed);
    true
}

/// Whether some 64 KiB page of `[at, at + len)` views a pool page, as far as this module knows.
pub(crate) fn has_views(at: usize, len: usize) -> bool {
    views().slot.range(at & !(PAGE - 1)..at.saturating_add(len)).next().is_some()
}

/// `[at, at + len)` was released: no decommitted part of it is kept any more.
pub(crate) fn forget_fresh(at: usize, len: usize) {
    if FRESH.load(Relaxed) != 0 {
        views().drop_fresh(at & !(PAGE - 1), at.saturating_add(len));
    }
}

/// The 4 KiB parts of the 64 KiB page at `at` that `[start, end)` holds.
fn parts(at: usize, start: usize, end: usize) -> u16 {
    let lo = start.saturating_sub(at) / KPAGE;
    let hi = end.saturating_sub(at).div_ceil(KPAGE).min(PAGE / KPAGE);
    if hi <= lo {
        return 0;
    }
    let bits = |n: usize| if n >= 16 { u16::MAX } else { (1u16 << n) - 1 };
    bits(hi) & !bits(lo)
}

/// Decommitted parts of `[start, end)` ([`fresh`]) that are committed and readable again move
/// to what is owed to their address. The allocation table is asked without this module's lock.
fn ripen(start: usize, end: usize) {
    if FRESH.load(Relaxed) == 0 {
        return;
    }
    let first = start & !(PAGE - 1);
    let last = end.next_multiple_of(PAGE);
    let kept: Vec<(usize, u16)> = views().fresh.range(first..last).map(|(&p, &b)| (p, b)).collect();
    if kept.is_empty() {
        return;
    }
    let mut ready: Vec<(usize, u16)> = Vec::new();
    for (p, bits) in kept {
        let readable = crate::armed::readable_pages(p, p + PAGE, usize::MAX)
            .into_iter()
            .fold(0u16, |m, q| m | 1 << ((q - p) / KPAGE));
        if bits & readable != 0 {
            ready.push((p, bits & readable));
        }
    }
    let mut v = views();
    for (p, bits) in ready {
        let Some(e) = v.fresh.get_mut(&p) else { continue };
        let bits = *e & bits;
        *e &= !bits;
        if *e == 0 {
            v.fresh.remove(&p);
            FRESH.fetch_sub(1, Relaxed);
        }
        *v.owed.entry(p).or_default() |= bits;
        REMAPS[3].fetch_add(u64::from(bits.count_ones()), Relaxed);
    }
}

/// `[at, at + len)` shows other memory now (or nothing): its views and what was owed to it
/// are forgotten. `why`: [`REMAPPED`] or [`FREED`] (with [`checking`], kept in its facts).
pub(crate) fn changed(at: usize, len: usize, why: u8) {
    let mut v = views();
    if crate::split::on() {
        crate::split::forget(at, len);
    }
    let (first, end) = (at & !(PAGE - 1), at.saturating_add(len));
    // (The split watch marks every view at the write itself.)
    if on() && !crate::split::on() && remap_credit() {
        let n = v.credit_others_whole(first, end);
        REMAPS[0].fetch_add(n, Relaxed);
    }
    let gone: Vec<usize> = v.slot.range(first..end).map(|(&p, _)| p).collect();
    for p in gone {
        v.remove(p);
    }
    let owed: Vec<usize> = v.owed.range(first..end).map(|(&p, _)| p).collect();
    for p in owed {
        v.owed.remove(&p);
    }
    // What shows there now is told by its own news (a view's touch, zeros, a decommit).
    v.drop_fresh(first, end);
    if v.facts.is_some() {
        let now = now_us();
        v.note(first, end, |f| {
            f.changed = now;
            f.changed_why = why;
        });
    }
}

/// `[at, at + len)` (whole 64 KiB pages) shows fresh zeros now, after its [`changed`]: every
/// 4 KiB of it is kept as written for the next question about it, as a new view's touch makes
/// it written for the kernel (the zeros are new bytes to a host copy of the address, and the
/// fresh mapping is registered with every page unwritten). Kept here, not touched: a touch of
/// zero memory would give every unmapped tile a page of its own. `false` where nothing is
/// kept here (`NATIV64_VICTORY_ALIAS_WATCH=0`, or the split watch, whose questions do not look
/// here): the caller touches the range then.
pub(crate) fn zeroed(at: usize, len: usize) -> bool {
    let kept = on() && !crate::split::on();
    let mut v = views();
    let (first, end) = (at & !(PAGE - 1), at.saturating_add(len));
    if kept {
        let mut p = first;
        while p < end {
            v.owed.insert(p, u16::MAX);
            p += PAGE;
        }
    }
    if v.facts.is_some() {
        let now = now_us();
        v.note(first, end, |f| f.zeroed = now);
    }
    kept
}

/// `[at, at + len)` (4 KiB aligned) changed with no page table seeing it, and could not be
/// touched (a read-only view, a touch the kernel refused): kept as written for the next
/// question about it. `false` where nothing is kept here, as [`zeroed`].
pub(crate) fn keep_written(at: usize, len: usize) -> bool {
    if !on() || crate::split::on() || len == 0 {
        return false;
    }
    let end = at.saturating_add(len);
    let mut v = views();
    let mut p = at & !(PAGE - 1);
    while p < end {
        *v.owed.entry(p).or_default() |= parts(p, at, end);
        p += PAGE;
    }
    true
}

/// `[at, at + len)` views the pool from byte `offset` on.
pub(crate) fn viewed(at: usize, len: usize, offset: u64) {
    observing();
    let mut v = views();
    for i in (0..len).step_by(PAGE) {
        v.add(at + i, (offset + i as u64) / PAGE as u64);
    }
    if crate::split::on() {
        // Pool pages now shown at two or more addresses go on the split watch, every view.
        let mut slots: Vec<u64> = (0..len)
            .step_by(PAGE)
            .filter_map(|i| v.slot.get(&(at + i)).copied())
            .filter(|s| v.views.get(s).is_some_and(|w| w.len() >= 2))
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let mut moves = Vec::new();
        let mut all = Vec::with_capacity(slots.len());
        for s in slots {
            let views = v.views[&s].clone();
            let slot1 = s as u32 + 1;
            moves.extend(views.iter().filter(|&&q| !crate::split::is_sync(q)).map(|&q| (q, slot1)));
            all.push((slot1, views));
        }
        moves.sort_unstable();
        if !all.is_empty() {
            crate::split::share(&moves, &all);
        }
    }
    if v.facts.is_some() {
        let now = now_us();
        v.note(at, at.saturating_add(len), |f| f.viewed = now);
    }
}

/// With [`checking`]: storage wrote `[at, at + len)` through the pool file.
pub(crate) fn stored(at: usize, len: usize) {
    if !checking() {
        return;
    }
    let now = now_us();
    views().note(at, at.saturating_add(len), |f| {
        f.stored = now;
        f.stored_bytes = len.min(u32::MAX as usize) as u32;
    });
}

/// Since the start, of the renderer's stale blocks ([`stale_facts`]): not a view of a pool
/// page; the only view of its page; one of several; written by storage within the second
/// before; whose page table another question asked about since a question about it was last
/// told something; of those not a view: left showing zeros since its last view (an unmap, a
/// freed page), forgotten by a remap with no view since (decommitted, or a change that did
/// not tell of its view), freed with its memory, a view all the same in XMem's own table
/// (the two books disagree).
static STALE: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// With [`checking`]: what the glue knows of the 64 KiB page at `address`, for a stale block
/// of the renderer's (`victory_refresh_stale`), as a line; also counted in [`STALE`].
pub(crate) fn stale_facts(address: usize) -> String {
    let at = address & !(PAGE - 1);
    // (XMem's reverse table, before this module's lock: its lock is never taken inside ours
    // elsewhere, and the observer is never called with it held.)
    let xmem_view = nativ64_gpu::xmem::is_pool_backed(at);
    let v = views();
    let now = now_us();
    let ago = |t: u64| if t == 0 { "never".to_owned() } else { format!("{:.1} ms ago", (now - t) as f64 / 1e3) };
    let f = v.facts.as_ref().and_then(|m| m.get(&at)).copied().unwrap_or_default();
    let others: Vec<usize> = v
        .slot
        .get(&at)
        .and_then(|s| v.views.get(s))
        .map(|views| views.iter().copied().filter(|&q| q != at).collect())
        .unwrap_or_default();
    let kind = match (v.slot.contains_key(&at), others.len()) {
        (false, _) => 0,
        (true, 0) => 1,
        _ => 2,
    };
    STALE[kind].fetch_add(1, Relaxed);
    if f.stored != 0 && now - f.stored <= 1_000_000 {
        STALE[3].fetch_add(1, Relaxed);
    }
    if f.by_other > f.told {
        STALE[4].fetch_add(1, Relaxed);
    }
    // Of a block that is no view: what became of its last view.
    let gone = if kind != 0 {
        String::new()
    } else {
        let (i, what) = if f.zeroed != 0 && f.zeroed >= f.viewed && f.zeroed >= f.changed {
            (5, "zeros since its last view")
        } else if f.changed > f.viewed && f.changed_why == REMAPPED {
            (6, "remapped with no view since")
        } else if f.changed > f.viewed && f.changed_why == FREED {
            (7, "freed")
        } else if f.viewed == 0 {
            (usize::MAX, "never a view")
        } else {
            (usize::MAX, "a view, then none with no change told")
        };
        if let Some(c) = STALE.get(i) {
            c.fetch_add(1, Relaxed);
        }
        if xmem_view {
            STALE[8].fetch_add(1, Relaxed);
        }
        format!(
            " ({what}; XMem's table: {})",
            if xmem_view { "a view, the books disagree" } else { "no view either" }
        )
    };
    let why = match f.changed_why {
        REMAPPED => "a remap",
        FREED => "a free",
        _ => "-",
    };
    // When each other view was last asked about itself, and by another's question.
    let of_others: Vec<String> = others
        .iter()
        .take(8)
        .map(|&q| {
            let g = v.facts.as_ref().and_then(|m| m.get(&q)).copied().unwrap_or_default();
            let asked = v.last_asked(q).map_or(0, |a| a.0);
            format!("{q:#x} (asked {}, by another {})", ago(asked), ago(g.by_other))
        })
        .collect();
    let (asked, path) = v.last_asked(address).unwrap_or((0, 0));
    let path = ["not among the latest kept", "for all views", "by the kernel alone", "refused"][usize::from(path.min(3))];
    let s = |i: usize| STALE[i].load(Relaxed);
    let split = if crate::split::on() { format!("; {}", crate::split::facts(at)) } else { String::new() };
    format!(
        "{}{gone}; viewed {}; changed {} ({why}); zeros {}; storage write {} ({} bytes); last asked {} ({path}); \
         asked by another view's question {}; a write through another view kept for it {} (parts {:#06x}); told {} \
         (parts {:#06x}); kept for it now {:#06x}{split}; other views: [{}]. Since the start: {} not a view ({} zeros, \
         {} remapped, {} freed, {} a view in XMem's table), {} alone, {} shown elsewhere, {} written by storage within \
         1 s, {} asked by another since last told",
        match kind {
            0 => "not a view of a pool page".to_owned(),
            1 => "the only view of its pool page".to_owned(),
            _ => format!("one of {} views of its pool page", others.len() + 1),
        },
        ago(f.viewed),
        ago(f.changed),
        ago(f.zeroed),
        ago(f.stored),
        f.stored_bytes,
        ago(asked),
        ago(f.by_other),
        ago(f.credited),
        f.credited_parts,
        ago(f.told),
        f.told_parts,
        v.owed.get(&at).copied().unwrap_or(0),
        of_others.join(", "),
        s(0),
        s(5),
        s(6),
        s(7),
        s(8),
        s(1),
        s(2),
        s(3),
        s(4),
    )
}

/// Ranges about to be reset (`ResetWriteWatch`): nothing owed to them stays. With the split
/// watch, a range showing its pages is reset here whole: `Some` answer (0, or `u32::MAX` with
/// the last error set); `None` leaves the kernel's reset to the shim.
pub(crate) fn reset(start: usize, size: usize) -> Option<u32> {
    if !on() || !OBSERVING.load(Relaxed) {
        return None;
    }
    if crate::split::on() {
        let (first, end) = (start & !(KPAGE - 1), start.saturating_add(size).next_multiple_of(KPAGE));
        return crate::split::reset_write_watch(first, end).map(|ok| {
            if ok {
                0
            } else {
                win32_linux::SetLastError(ERROR_INVALID_PARAMETER);
                u32::MAX
            }
        });
    }
    let mut v = views();
    let end = start.saturating_add(size);
    let _ = v.take(start, end, usize::MAX, true);
    None
}

/// How a question is answered: by the kernel alone (`NATIV64_VICTORY_ALIAS_WATCH=0`, or before
/// the observer's first call), for all the views of its pages, or from the split watch.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Kernel,
    Views,
    Split,
}

/// `GetWriteWatch` as the shim's hook: `None` leaves the question to the shim.
///
/// A question the kernel cannot answer about memory the glue watches ([`crate::armed`]) is
/// answered by halves, down to 64 KiB, and a piece that still fails is told written, every
/// committed readable 4 KiB of it ([`by_halves`]); anything else is refused, as before.
///
/// # Safety
/// Win32's arguments: `count` (and `out`, unless null) valid as `GetWriteWatch` takes them.
pub(crate) unsafe fn get_write_watch(
    flags: u32,
    base: *const std::ffi::c_void,
    size: usize,
    out: *mut *mut std::ffi::c_void,
    count: *mut usize,
    granularity: *mut u32,
) -> Option<u32> {
    let refuse = || {
        STATS[2].fetch_add(1, Relaxed);
        win32_linux::SetLastError(ERROR_INVALID_PARAMETER);
        Some(u32::MAX)
    };
    let start = base as usize & !(KPAGE - 1);
    let end = (base as usize).saturating_add(size).next_multiple_of(KPAGE);
    let reset = flags & WRITE_WATCH_FLAG_RESET != 0;
    let usable = !count.is_null() && (!out.is_null() || reset);
    let mode = if !on() || !OBSERVING.load(Relaxed) {
        // As before: the views are not known here, and a range showing a page shown
        // elsewhere too is refused.
        if nativ64_gpu::xmem::is_aliased(start, end) {
            return refuse();
        }
        // The shim's answer, but for memory the glue watches, whose holes are told written.
        if !usable || !crate::armed::covers(start, end) {
            return None;
        }
        Mode::Kernel
    } else if !usable {
        return None;
    } else if crate::split::on() {
        Mode::Split
    } else {
        Mode::Views
    };
    // SAFETY: the caller's count.
    let max = if out.is_null() { 0 } else { unsafe { *count } };
    let told = match ask(mode, start, end, reset, max, out.is_null()) {
        Ok(told) => told,
        Err(why) => match by_halves(mode, start, end, reset, max, out.is_null(), why) {
            Some(told) => told,
            None => return refuse(),
        },
    };
    // SAFETY: the caller's buffers.
    unsafe { tell(&told, max, out, count, granularity) }
}

/// The answer to a question about `[start, end)` (4 KiB aligned) in `mode`: the written 4 KiB
/// pages in address order, at most `max` (all with `no_out`, `GetWriteWatch` with no room,
/// which the kernel is asked as for one, as the shim asks it), or why it failed.
fn ask(mode: Mode, start: usize, end: usize, reset: bool, max: usize, no_out: bool) -> Result<Vec<usize>, Failure> {
    match mode {
        Mode::Kernel => {
            let mut found = Vec::new();
            if win32_linux::writewatch::scan(start, end, reset, max.max(usize::from(no_out)), &mut found).is_none() {
                return Err(Failure::Kernel(crate::armed::errno()));
            }
            STATS[1].fetch_add(1, Relaxed);
            Ok(found)
        }
        Mode::Views => views_answer(start, end, reset, max, no_out),
        Mode::Split => split_answer(start, end, reset, max, no_out),
    }
}

use crate::armed::Failure;

/// A question about `[start, end)` failed (`why`): `None` (refused, as before) unless the glue
/// watches all of it ([`crate::armed`], switch on) and the answer has room for every page.
/// Then each half is asked again, and so on down to 64 KiB: what the kernel answers is told
/// as it answers it, and a piece it still refuses is told written, every committed readable
/// 4 KiB of it. (The kernel resets nothing of a walk it refuses: its marks stay for the
/// halves.) A page shown at too many places is refused as before: no halving finds it
/// answerable (in the default mode such pages are told written in place, `views_answer`).
fn by_halves(mode: Mode, start: usize, end: usize, reset: bool, max: usize, no_out: bool, why: Failure) -> Option<Vec<usize>> {
    if matches!(why, Failure::ManyViews) || !crate::armed::as_written() || !crate::armed::covers(start, end) {
        crate::armed::refused();
        return None;
    }
    if !no_out && max < (end - start) / KPAGE {
        // (No room for the halves' answers in order: as the kernel's own refusal.)
        crate::armed::refused();
        return None;
    }
    crate::armed::note_failure(start, end, why);
    let mut told = Vec::new();
    halves(mode, start, end, reset, &mut told);
    if no_out {
        told.clear();
    }
    Some(told)
}

/// [`by_halves`] of `[a, e)`, a piece that failed, into `told`.
fn halves(mode: Mode, a: usize, e: usize, reset: bool, told: &mut Vec<usize>) {
    let mid = ((a + (e - a) / 2) & !(PAGE - 1)).max((a & !(PAGE - 1)) + PAGE);
    if e - a <= PAGE || mid >= e {
        // Told written: what can be read of it, and what was owed to it goes.
        let pages = crate::armed::readable_pages(a, e, usize::MAX);
        crate::armed::written(pages.len());
        if reset && mode != Mode::Kernel {
            let _ = views().take(a, e, usize::MAX, true);
        }
        told.extend(pages);
        return;
    }
    for (x, y) in [(a, mid), (mid, e)] {
        match ask(mode, x, y, reset, usize::MAX, false) {
            Ok(found) => told.extend(found),
            Err(_) => halves(mode, x, y, reset, told),
        }
    }
}

/// [`ask`] for all the views of the pages of `[start, end)`.
fn views_answer(start: usize, end: usize, reset: bool, max: usize, no_out: bool) -> Result<Vec<usize>, Failure> {
    use crate::armed::errno;
    // Decommitted parts committed again since: written (zeros where the title's bytes were).
    ripen(start, end);
    let mut found = Vec::new();
    let mut v = views();
    if !v.touches(start, end) {
        // The kernel's answer: the range shows no page shown elsewhere. Asked without the
        // lock; a view of these pages noted meanwhile hears what was found.
        drop(v);
        if win32_linux::writewatch::scan(start, end, reset, max.max(usize::from(no_out)), &mut found).is_none() {
            let why = Failure::Kernel(errno());
            if reset && checking() {
                views().asked(start, end, 3);
            }
            return Err(why);
        }
        if reset && checking() {
            views().asked(start, end, 2);
        }
        STATS[1].fetch_add(1, Relaxed);
        if let (Some(&first), Some(&last)) = (found.first(), found.last()) {
            let mut v = views();
            if v.shared.range(first & !(PAGE - 1)..=last).next().is_some() {
                for &page in &found {
                    v.credit(page, false);
                }
            }
        }
        return Ok(found);
    }
    // For all the views: held while the kernel is asked, so that two questions about views
    // of the same pages do not take each other's marks between asking and noting. Whole pages
    // of our own (their other parts are owed to us if not asked for now): a part of a page
    // outside the range may be another view of a page inside it.
    let started = std::time::Instant::now();
    let (first, last) = (start & !(PAGE - 1), end.next_multiple_of(PAGE));
    let written = crate::armed::as_written();
    let Some((others, many)) = v.others(first, last, written) else {
        if reset {
            v.asked(start, end, 3);
        }
        return Err(Failure::ManyViews);
    };
    if win32_linux::writewatch::scan(first, last, true, usize::MAX, &mut found).is_none() {
        let why = Failure::Kernel(errno());
        if reset {
            v.asked(start, end, 3);
        }
        return Err(why);
    }
    for page in found.drain(..) {
        v.credit(page, true);
    }
    let mut failed = None;
    for &(a, e) in &others {
        let before = found.len();
        if win32_linux::writewatch::scan(a, e, true, usize::MAX, &mut found).is_none() {
            let why = Failure::OtherView(errno());
            if !written {
                failed.get_or_insert(why);
                continue;
            }
            // A view that is not watched, or a walk the kernel refused: what was written
            // through it is not known, so all of it, at every view of its pages.
            crate::armed::note_failure(a, e, why);
            found.truncate(before);
            found.extend((a..e).step_by(KPAGE));
        }
    }
    // A page shown at too many places: its other views are not asked, it is written.
    for &p in &many {
        *v.owed.entry(p).or_default() = u16::MAX;
    }
    crate::armed::many(many.len());
    STATS[3].fetch_add(others.len() as u64, Relaxed);
    STATS[4].fetch_add(found.len() as u64, Relaxed);
    for page in found.drain(..) {
        v.credit(page, true);
    }
    // (Only questions with reset: the renderer's. Its check asks without, about the block it
    // reports, just before the facts are read.)
    if reset && v.facts.is_some() {
        let now = now_us();
        for &(a, e) in &others {
            v.note(a, e, |f| f.by_other = now);
        }
        v.asked(start, end, if failed.is_none() { 1 } else { 3 });
    }
    if let Some(why) = failed {
        // (`NATIV64_VICTORY_FAILED_ASK=refuse`, as before: what was found stays owed.)
        return Err(why);
    }
    let told = v.take(start, end, if no_out { usize::MAX } else { max }, reset);
    STATS[0].fetch_add(1, Relaxed);
    STATS[5].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    Ok(told)
}

/// Writes the answer `told` into the caller's buffers (`max` entries).
///
/// # Safety
/// As [`get_write_watch`]'s.
unsafe fn tell(
    told: &[usize],
    max: usize,
    out: *mut *mut std::ffi::c_void,
    count: *mut usize,
    granularity: *mut u32,
) -> Option<u32> {
    // SAFETY: the caller's buffers, `max` entries.
    unsafe {
        if !out.is_null() {
            for (i, &p) in told.iter().take(max).enumerate() {
                *out.add(i) = p as *mut std::ffi::c_void;
            }
            *count = told.len().min(max);
        } else {
            *count = 0;
        }
        if !granularity.is_null() {
            *granularity = KPAGE as u32;
        }
    }
    Some(0)
}

/// [`ask`] with the split watch (`NATIV64_VICTORY_ALIAS_SPLIT=1`): a range showing pages on it
/// is answered from their marks and the kernel's answer for the rest, no lock here; any other
/// range is the kernel's answer, as before.
fn split_answer(start: usize, end: usize, reset: bool, max: usize, no_out: bool) -> Result<Vec<usize>, Failure> {
    let started = std::time::Instant::now();
    thread_local! {
        static PAGES: std::cell::RefCell<Vec<crate::split::Page>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let told = PAGES.with(|pages| {
        let mut pages = pages.borrow_mut();
        if crate::split::pages_in(start, end, &mut pages) {
            return Err(Failure::ManyViews);
        }
        if pages.is_empty() {
            // The kernel's answer, as in `get_write_watch`.
            let mut found = Vec::new();
            if win32_linux::writewatch::scan(start, end, reset, max.max(usize::from(no_out)), &mut found).is_none() {
                return Err(Failure::Split(crate::armed::errno()));
            }
            if reset && checking() {
                views().asked(start, end, 2);
            }
            STATS[1].fetch_add(1, Relaxed);
            crate::split::timed(false, started);
            return Ok(found);
        }
        let Some(told) = crate::split::answer(start, end, reset, if no_out { usize::MAX } else { max }, &pages) else {
            return Err(Failure::Split(crate::armed::errno()));
        };
        if reset && checking() {
            views().asked(start, end, 1);
        }
        STATS[0].fetch_add(1, Relaxed);
        crate::split::timed(true, started);
        Ok(told)
    });
    if told.is_err() && reset && checking() {
        views().asked(start, end, 3);
    }
    told
}
