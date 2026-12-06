//! Steps of a submission that read title memory flights in the air may
//! still write, done on the card in the flights' order instead of on the
//! CPU after a wait for them (`VICTORY_CARD_STEPS`, see [`stage`]).

use std::sync::Arc;

use super::*;
use crate::shadow::Shadow;

/// The stage (`VICTORY_CARD_STEPS`; off by default): `1` constant buffers
/// of descriptor tables (`Step::Fill` with a slot of its own), `2` the
/// title's buffer copies (`Step::Copy`) too, with the steps of the same
/// submission that depend on them. Only with the relay's second stage
/// (`relay_exact`).
///
/// Why: eleven dispatches a frame (the skinning passes, in two early
/// submissions) write through a view of the title's whole 174 MB heap, at
/// places they read out of job records in buffers: no bound of what they
/// write is known before they ran (frame capture replay2: 17af15c4015cb4b6,
/// 55679a0547649d0b, 89d08e561897d4e5, fdd56d97a806bcca and three more,
/// all through one view at offset 5920 of the title's bindless table). The
/// title's ring of constants lies in the same heap. One constant buffer of
/// 480 bytes and one copy of 20 KiB a frame, at a new place of the ring
/// each time, waited for these passes to land: 25-30 ms of a 105 ms frame,
/// the submitting thread standing (run record-1; with `VICTORY_FILL_TITLE=1`
/// in run relaycopy-1 the copy alone took over the wait).
///
/// What is done: a list of ours goes to the card in front of the
/// submission's lists, in the same call. It copies the bytes read from the
/// host copy that the flights write into a buffer of ours, and from there
/// to the destination's host copy (a copy), or the fill's descriptor slot
/// is pointed at that buffer (a fill; the slot is the fill's alone, the
/// root signatures say such descriptors are volatile, and the list that
/// names it has not gone to the card).
///
/// Why that is the value the CPU would have read after the wait. After the
/// wait title memory holds, for every byte read, what the title wrote, or
/// what the last of the flights that wrote it wrote (the landings put it
/// there, in order). The host copy on the card holds the same when our list
/// runs: every flight that may write one of these bytes writes this same
/// host copy ([`holder`]: a write through another host copy, a read-back
/// or a value written behind a flight there, and the old wait is taken),
/// they are all ahead of our list on the queue, and the title's own bytes
/// are brought up to date by a refresh step of our list, which is prepared
/// like any other list's (also under flights' declared writes:
/// `stale_under_flights`, which settles if it cannot). Nothing of this
/// submission writes these bytes earlier than our list: the steps are done
/// in front of all its lists in either case, and among themselves in the
/// order they stand in wherever one depends on another: [`plan_with`] takes
/// every copy and fill of the submission that writes what a taken one
/// reads or writes, or reads what a taken one writes. Every draw that
/// reads a buffer view of the heap relies on the same refresh and the same
/// order; what is new is only that a constant buffer and a copy do too.
/// Where a page is not mapped the host copy may hold other bytes than the
/// CPU's copy would have left: refused.
///
/// For a copy's destination our list declares a shader write, exactly the
/// bytes copied, after a refresh of them: from there on it is what any
/// shader's write is. The relay compares, and puts what changed into title
/// memory before the title is told anything of this flight (its
/// bottom-of-pipe writes and fences come after, in order); CPU steps of
/// later submissions that read it find it declared and wait, or are done
/// here. Refused: a step of the submission that cannot be taken (a texture,
/// vertices expanded, a fill of memory of another kind) reads the
/// destination behind the copy, or a refresh brings another host copy of it
/// up to date ([`plan_with`], [`elsewhere`]). While such a copy is in the air a
/// submission that refreshes another host copy of its destination, or
/// reads it in a step that is not checked otherwise, waits for it
/// ([`copied_read`]); with the copy done on the CPU it was there at once.
///
/// What stage 2 does not see: code of ours that reads title memory away
/// from a submission's steps (the pass over textures picked by index, while
/// a list is recorded). With the CPU's copy such a read of the destination
/// found the bytes at once; now it finds them when the flight has landed.
/// The landing tells the guards (`crate::watch::landing`), so a texture
/// made from older bytes is made again. This is why stage 2 is its own.
pub(super) fn stage() -> u32 {
    static STAGE: OnceLock<u32> = OnceLock::new();
    *STAGE.get_or_init(|| match std::env::var("VICTORY_CARD_STEPS").ok().as_deref() {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    })
}

/// Whether a copy at its place in a list ([`place`]) is only in the way of
/// what is done on the card in front of the lists if that stands behind it in
/// them (`VICTORY_PLACED_ORDER=1`; off: wherever it stands), and a
/// submission where it does is cut behind the copy's list ([`cut_for`]). Off:
/// the case did not come up once in runs submit-1 to submit-3, so it has only
/// its tests behind it.
///
/// The fills of constant buffers read the title's ring (7,500 a frame in the
/// opening), and one copy of a few hundred bytes a frame writes into it at its
/// place in a list. The whole submission was refused for it, and stood 40 to
/// 60 ms until the flights had landed (run n19).
fn placed_order() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PLACED_ORDER") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLACED_ORDER"))
}

/// Whether a fill behind a copy at its place in a list that reads only bytes the copy writes is
/// done on the card out of the bytes the copy reads (`VICTORY_PLACED_READS=1`; off: the
/// submission is refused for it, [`BEHIND_PLACED`], and waits until the flights have landed).
///
/// In the boat cutscene of the opening this was the one reason submissions were refused for:
/// 0.2 to 0.5 of them a frame, each a wait of about 30 ms for the card, 9 to 14 ms of every
/// frame of the submitting thread (runs v2q and cloud4, 2026-11-27, RTX 4070 SUPER: 37.9 ms a
/// frame where the title asks for 33.3).
fn placed_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLACED_READS"))
}

/// Whether a fill behind a copy at its place in a list that reads only bytes
/// the copy writes is given them directly from the copy's destination host
/// copy on the card (`VICTORY_PLACED_FILLS=1`, which takes [`placed_order`]
/// with it; off by default: [`placed_reads`], or the wait for the flights,
/// as before; trustno1 PR #740).
///
/// Unlike [`placed_reads`], nothing is copied from the copy's source ahead
/// of the lists: the fill's own constant view slot is made to show the
/// destination host copy on the card, which the copy at its place writes
/// before the draws behind it read it (`place.rs`). No copy on the card for
/// it, and a copy whose source has no host copy on the card serves too.
/// Upstream's figures (RTX 3060 12 GB, Series X, 1440p): card-steps refusals
/// 0.8-1.0 to 0.00 a frame, the waits for flights 72 to 0.1 ms, median frame
/// 192.6 to 100.8 ms. Not measured here.
fn placed_fills() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLACED_FILLS"))
}

/// Fills of `does` that stand behind a copy at its place, read nothing but bytes it writes and
/// would have to be done on the card (flights write what the copy reads or writes, or what
/// the fill reads): they are made to read the same bytes where the copy takes them from.
/// Returns how many.
///
/// A fill done on the card is done in front of all the lists, the copy at its place in one:
/// the fill would read the destination as it was before the copy. What the copy puts there
/// is its source as the submission finds it (so the CPU does it too, when the submission
/// waits: [`place::Placed`] puts the source's bytes into title memory, the fill reads them
/// there), and that the card holds in front of the lists.
///
/// Left as it is, and refused as before: a fill that reads more than the copy wrote, one
/// whose memory cannot be given bytes on the card, and one with a buffer copy between the
/// copy at its place and itself that writes what either of them reads.
fn read_behind_placed(does: &mut [Does], written: &[(usize, usize)]) -> usize {
    let placed: Vec<(usize, (usize, usize), usize)> = does
        .iter()
        .enumerate()
        .filter_map(|(i, d)| match *d {
            Does::Placed { dst, src, len } => Some((i, (dst, dst + len), src)),
            _ => None,
        })
        .collect();
    if placed.is_empty() {
        return 0;
    }
    let mut moved = 0;
    for i in 0..does.len() {
        let Does::Fill { src, len, asked, to: true } = does[i] else {
            continue;
        };
        // From the fill back: each copy at its place whose bytes it reads (a copy may read
        // what one ahead of it wrote).
        let (mut at, mut before, mut waits) = (src, i, asked);
        let found = loop {
            let Some(&(p, to, from)) = placed.iter().rev().find(|&&(p, to, _)| p < before && meet(to, (at, at + len))) else {
                break before < i;
            };
            let copies = &does[p + 1..before];
            let between =
                |range: (usize, usize)| copies.iter().any(|d| matches!(*d, Does::Copy { dst, len: n, .. } if meet((dst, dst + n), range)));
            if at < to.0 || at + len > to.1 || between((at, at + len)) {
                break false;
            }
            waits |= touches(written, to.0, to.1) || touches(written, from, from + (to.1 - to.0));
            (at, before) = (from + (at - to.0), p);
            if between((at, at + len)) {
                break false;
            }
        };
        // (Nothing in the air writes any of it: title memory has the copy's bytes, the CPU's
        // fill reads them there.)
        if found && waits {
            does[i] = Does::Fill { src: at, len, asked: true, to: true };
            moved += 1;
        }
    }
    if moved > 0 {
        DONE[4].fetch_add(moved as u64, Ordering::Relaxed);
    }
    moved
}

/// Why a submission whose fills read where a copy at its place does ([`read_behind_placed`]) is
/// refused all the same.
const PLACED_READER: &str = "a step other than a fill done on the card reads what a copy at its place writes";

/// Whether a step reads the destination of a copy at its place whose source or destination
/// flights may write: title memory does not hold that copy's bytes until they have landed
/// (`place::Placed`), so a texture, expanded vertices, a buffer copy or a fill that reads them
/// there reads what was there before. Without [`read_behind_placed`] the fills behind the copy
/// had the submission refused, and it waited; with them out of the way nothing did.
/// Seen as one character's skin drawn as coloured noise for some seconds in the opening (runs
/// d1 and rel2b of 2026-11-27, not in v5q and v6q with the same switches).
fn placed_read_on_cpu(does: &[Does], written: &[(usize, usize)]) -> bool {
    does.iter().enumerate().any(|(p, d)| {
        let Does::Placed { dst, src, len } = *d else {
            return false;
        };
        if !touches(written, src, src + len) && !touches(written, dst, dst + len) {
            return false;
        }
        let to = (dst, dst + len);
        does.iter().enumerate().any(|(i, r)| match *r {
            Does::Read { from, to: end, .. } => meet((from, end), to),
            Does::Copy { src, len: n, .. } | Does::Fill { src, len: n, .. } => meet((src, src + n), to),
            Does::Placed { src, len: n, .. } => i != p && meet((src, src + n), to),
            _ => false,
        })
    })
}

/// Why [`plan_with`] refuses for [`place`].
const BEHIND_PLACED: &str = "a copy at its place in a list writes what it reads, or reads or writes what it writes";

/// The bytes of our buffer between reading and writing: what one submission
/// may do this way (each place read once, however many fills take it).
const BETWEEN: u64 = 4 << 20;

/// The most steps of a submission done this way.
const MOST: usize = 12288;

/// How a fill's bytes get where its list reads them, if the card brings
/// them.
#[derive(Clone)]
pub(super) enum FillTo {
    /// A descriptor slot that shows the fill's memory, and nothing else does
    /// (title heap, slot): it is made to show our buffer instead.
    Slot(usize, u32),
    /// A buffer the card can write, filled from the offset (its beginning,
    /// or a list's shared scratch: trustno1 PR #875).
    Buffer(ID3D12Resource, u64),
}

/// Title memory something in the air writes: the host copy it goes through
/// (`None`: none, the bytes reach title memory when the flight lands), from,
/// to, and whether it is the destination of a copy done here.
pub(super) struct Writer {
    shadow: Option<Arc<Shadow>>,
    from: usize,
    to: usize,
    copy: bool,
}

/// What `items` of the line write.
pub(super) fn writers(items: &[Late]) -> Vec<Writer> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Late::Run(flight) => {
                for (shadow, ranges) in &flight.back {
                    out.extend(ranges.iter().map(|&(from, to)| Writer {
                        shadow: Some(shadow.clone()),
                        from,
                        to,
                        copy: false,
                    }));
                }
                for &i in &flight.order {
                    for (_, at, shape) in &flight.lists[i].host().deferred().backs {
                        out.push(Writer {
                            shadow: None,
                            from: *at,
                            to: *at + shape.guest_bytes(),
                            copy: false,
                        });
                    }
                }
                // Texels copied back reach title memory only when the flight
                // lands (`texback::land`): until then no host copy holds
                // what goes there (trustno1 PR #876).
                out.extend(flight.texture_back_ranges.iter().map(|&(from, to)| Writer { shadow: None, from, to, copy: false }));
                out.extend(flight.own.iter().flat_map(Taken::copied));
            }
            Late::Write(at, _, bytes) => out.push(Writer {
                shadow: None,
                from: *at,
                to: *at + *bytes,
                copy: false,
            }),
            Late::Signal(..) => {}
        }
    }
    out
}

/// The destinations of copies done here that have not landed.
pub(super) fn copies(line: &Line) -> Vec<Writer> {
    if stage() < 2 {
        return Vec::new();
    }
    let flying = line.line.iter().filter_map(|l| match l {
        Late::Run(flight) => flight.own.as_ref(),
        _ => None,
    });
    let landing = line.landing.iter().filter(|w| w.copy).map(|w| Writer {
        shadow: w.shadow.clone(),
        ..*w
    });
    flying.flat_map(Taken::copied).chain(landing).collect()
}

/// Whether `runs` refresh another host copy of a destination in `copies`,
/// or read it in a step that flights are not waited for otherwise
/// (`Step::Host`): that reads title memory, where the copy is not yet.
pub(super) fn copied_read(copies: &[Writer], runs: &[&HostList]) -> bool {
    copied_reads(copies, runs, None).is_some()
}

/// Whether a copy done on the card that has not landed and is refreshed
/// through another host copy is brought there on the card
/// (`VICTORY_CARD_FORWARD=1`; off by default; VIctory-NVIDIA PR #1757): the
/// bytes are copied on the card from the host copy the copy wrote into the
/// other one, in the list in front of the submission ([`Forward`]), and the
/// submission does not wait for the copy's flight.
///
/// Why, upstream: such a refresh was the first reason submissions waited for
/// flights in play. Here the line "submissions refused steps on the card and
/// waited for flights, per frame, by why" names it ("a copy done on the card
/// is refreshed through another host copy"), and the line this adds counts
/// it with the switch off too.
///
/// Why that is what the CPU would have read after the wait. The other host
/// copy is brought up to date on the CPU while the submission is prepared,
/// from title memory, where the copy is not yet. Our list runs after the
/// copy's flight on the queue and before the submission's lists, and puts
/// the copy's bytes over it; after the landing title memory holds the same
/// bytes. Nothing is declared written there: what the CPU knows of the other
/// host copy is older than what it holds, and its next refresh after the
/// landing finds title memory changed and copies the same bytes, or finds
/// nothing and leaves them. A later submission that refreshes it before the
/// copy has landed gets the same done again. Not: a host copy in the card's
/// memory (its CPU side goes up apart from our list), title memory in place,
/// or a range shaders of a flight may be writing in the other host copy (the
/// old wait).
fn forward_on() -> bool {
    crate::asked_for!("VICTORY_CARD_FORWARD")
}

/// A copy of an earlier flight brought on the card from the host copy it
/// wrote into another that the submission refreshes ([`forward_on`]): title
/// memory `[at, end)`.
pub(super) struct Forward {
    from: Arc<Shadow>,
    to: Arc<Shadow>,
    at: usize,
    end: usize,
}

/// Why a submission is refused for a copy done on the card that it reads
/// before the copy has landed: by a refresh of another host copy, or by a
/// step that reads on the CPU.
const REFRESHED: &str = "a copy done on the card is refreshed through another host copy";
const READ_ON_CPU: &str = "a copy done on the card is read on the CPU by a step of ours (rectangle vertices, movie planes)";

/// [`copied_read`]: why, for the first such read. With `forwards` a refresh
/// that can be given the copy's bytes on the card ([`forward_on`]) is not
/// one, and is added to them.
fn copied_reads(copies: &[Writer], runs: &[&HostList], mut forwards: Option<&mut Vec<Forward>>) -> Option<&'static str> {
    if copies.is_empty() {
        return None;
    }
    for list in runs {
        for step in list.deferred().copies.iter() {
            match step {
                Step::Refresh(shadow, at, len) => {
                    for w in copies.iter().filter(|w| meet((w.from, w.to), (*at, *at + *len))) {
                        if w.shadow.as_ref().is_some_and(|s| Arc::ptr_eq(s, shadow)) {
                            continue;
                        }
                        let (start, size) = shadow.span();
                        let (from, to) = (w.from.max(*at).max(start as usize), w.to.min(*at + *len).min((start + size) as usize));
                        if let (Some(forwards), Some(copy)) = (forwards.as_deref_mut(), &w.shadow)
                            && (from >= to || (!shadow.carded() && !shadow.in_place() && !shadow.writes_pending_in(from, to)))
                        {
                            if from < to {
                                forwards.push(Forward { from: copy.clone(), to: shadow.clone(), at: from, end: to });
                            }
                            continue;
                        }
                        return Some(REFRESHED);
                    }
                }
                Step::Host(_, (from, to)) => {
                    if copies.iter().any(|w| meet((w.from, w.to), (*from, *to))) {
                        return Some(READ_ON_CPU);
                    }
                }
                Step::Plane((at, len), _) => {
                    if copies.iter().any(|w| meet((w.from, w.to), (*at, at.saturating_add(*len)))) {
                        return Some(READ_ON_CPU);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Since the last frame-rate line: submissions that read a copy done on the
/// card before it landed, by a refresh of another host copy and by a read on
/// the CPU (each waited); copies brought into another host copy
/// ([`forward_on`]), and their bytes.
static COPIED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What a step of a submission does to title memory, as the plan sees it.
/// `asked`: flights in the air stop it from being done on the CPU now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Does {
    Copy { dst: usize, src: usize, len: usize, asked: bool },
    /// `to`: its memory can be given the bytes on the card.
    Fill { src: usize, len: usize, asked: bool, to: bool },
    /// Another read on the CPU (a texture, vertices expanded).
    Read { from: usize, to: usize, asked: bool },
    /// A refresh of a host copy (named by its address). (Not made of the
    /// steps any more: `plan` passes it by, and [`elsewhere`] looks at the
    /// lists. The tests still give it.)
    #[cfg_attr(not(test), allow(dead_code))]
    Refresh { shadow: usize, from: usize, to: usize },
    /// A copy that its list does on the card ([`place`]).
    Placed { dst: usize, src: usize, len: usize },
    /// Anything, anywhere.
    Run,
}

fn meet(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// The bytes `d` reads and writes as a copy or a fill (empty ranges for
/// what it does not).
fn reads_writes(d: &Does) -> Option<((usize, usize), (usize, usize))> {
    match *d {
        Does::Copy { dst, src, len, .. } => Some(((src, src + len), (dst, dst + len))),
        Does::Fill { src, len, .. } => Some(((src, src + len), (0, 0))),
        _ => None,
    }
}

fn touched(ranges: &[(usize, usize)], r: (usize, usize)) -> bool {
    touches(ranges, r.0, r.1)
}

/// The steps of `does` (by place) to be done on the card, in order, each
/// with its level; or why not. All that are asked for, and every copy and
/// fill that is in the way of one that is done there: it writes what that
/// one reads or writes, or reads what it writes, whichever comes first. So
/// what is left on the CPU writes none of their bytes, and reads of them
/// only what a taken copy has not been told to write yet: bytes a step
/// ahead of it reads, in title memory as it is.
///
/// `behind`: for [`BEHIND_PLACED`], the copy at its place and the first step
/// behind it that is in its way.
///
/// Steps of a level are done together, every read before every write; a
/// step that writes what an earlier one reads or writes, or reads what it
/// writes, is of a higher level. Our list does them level by level.
///
/// (The steps' callers ask [`plan_with`], with or without fills served by
/// a copy at its place; this is it without, for the tests.)
#[cfg(test)]
fn plan(does: &[Does], stage: u32, by_order: bool, behind: &mut Option<(usize, usize)>) -> Result<Vec<(usize, u32)>, &'static str> {
    plan_with(does, stage, by_order, false, behind, &mut Vec::new())
}

/// [`plan`]; with `serve` ([`placed_fills`]) also the taken fills behind a
/// copy at its place that read only bytes it writes, as `(fill, copy)` in
/// `served`: such a fill is left out of what is done in front of the lists
/// and is in no copy's way. The copy is the last one ahead of the fill that
/// writes any of its bytes, and nothing else behind the copy reads its bytes
/// on the CPU. The caller leaves served fills to the CPU no more than taken
/// ones.
fn plan_with(
    does: &[Does],
    stage: u32,
    by_order: bool,
    serve: bool,
    behind: &mut Option<(usize, usize)>,
    served: &mut Vec<(usize, usize)>,
) -> Result<Vec<(usize, u32)>, &'static str> {
    let takes = |d: &Does| match *d {
        Does::Copy { .. } if stage < 2 => Err("a buffer copy (VICTORY_CARD_STEPS=2 does it on the card)"),
        Does::Fill { to: false, .. } => Err("a fill of memory the card cannot be given the bytes of"),
        _ => Ok(()),
    };
    let mut taken = vec![false; does.len()];
    let (mut read, mut written) = (Vec::new(), Vec::new());
    let mut more = Vec::new();
    // (Most submissions have no buffer copy, and no copy at its place: then
    // a fill puts nothing in another's way, and what fills read matters to
    // nothing below. trustno1 PR #1279.)
    let (mut has_copy, mut has_placed) = (false, false);
    for (i, d) in does.iter().enumerate() {
        match *d {
            Does::Run => return Err("a step of ours runs"),
            Does::Read { asked: true, .. } => return Err("a texture reads it"),
            Does::Copy { asked, .. } => {
                has_copy = true;
                if asked {
                    more.push(i);
                }
            }
            Does::Fill { asked: true, .. } => more.push(i),
            Does::Placed { .. } => has_placed = true,
            _ => {}
        }
    }
    let mut taken_count = 0usize;
    while !more.is_empty() {
        // (Joined once for the round: one by one the 2,800 fills of a frame
        // sorted the ranges each time, 16 ms of the submitting thread.)
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        for i in std::mem::take(&mut more) {
            takes(&does[i])?;
            if !taken[i] {
                taken[i] = true;
                taken_count += 1;
            }
            if let Some((r, w)) = reads_writes(&does[i]) {
                if w.0 < w.1 && meet(r, w) {
                    return Err("a copy onto itself");
                }
                // (What is read matters only to copies, which may write it,
                // and to copies at their place.)
                if has_copy || has_placed {
                    reads.push(r);
                }
                if w.0 < w.1 {
                    writes.push(w);
                }
            }
        }
        if !reads.is_empty() {
            join_ranges(&mut read, reads);
        }
        if !writes.is_empty() {
            join_ranges(&mut written, writes);
        }
        if taken_count > MOST {
            return Err("too many steps depend on it");
        }
        // Fills alone: nothing written, so none in the way of another.
        if !has_copy {
            break;
        }
        for (i, d) in does.iter().enumerate() {
            // A fill that cannot be taken is looked at below.
            if taken[i] || matches!(d, Does::Fill { to: false, .. }) {
                continue;
            }
            if let Some((r, w)) = reads_writes(d)
                && (touched(&written, r) || touched(&written, w) || touched(&read, w))
            {
                more.push(i);
            }
        }
    }
    // Fills served by a copy at its place ([`placed_fills`]).
    let mut given = vec![false; does.len()];
    if serve && has_placed {
        served_fills(does, &taken, served);
        for &(i, _) in served.iter() {
            given[i] = true;
        }
    }
    // A copy at its place in a list comes after what is done in front of all
    // of them: as it should after the steps ahead of it, but not after those
    // behind it that read or write its bytes.
    for (p, d) in does.iter().enumerate().filter(|_| has_placed) {
        if let Does::Placed { dst, src, len } = *d
            && (touched(&read, (dst, dst + len)) || touched(&written, (dst, dst + len)) || touched(&written, (src, src + len)))
        {
            let (to, from) = ((dst, dst + len), (src, src + len));
            let in_the_way = |i: usize| {
                !given[i]
                    && reads_writes(&does[i]).is_some_and(|(r, w)| meet(r, to) || w.0 < w.1 && (meet(w, to) || meet(w, from)))
            };
            let found = (p + 1..does.len()).find(|&i| taken[i] && in_the_way(i));
            *behind = found.map(|i| (p, i));
            if !by_order || found.is_some() {
                return Err(BEHIND_PLACED);
            }
        }
    }
    let order: Vec<usize> = (0..does.len()).filter(|&i| taken[i] && !given[i]).collect();
    // What stays on the CPU and reads what an earlier taken copy writes
    // would read it too early.
    // (Nothing taken writes title memory, if nothing was written: then
    // nothing stays behind it.)
    let mut behind: Vec<(usize, usize)> = Vec::new();
    for (i, d) in does.iter().enumerate().filter(|_| !written.is_empty()) {
        if taken[i] {
            if let Some((_, w)) = reads_writes(d)
                && w.0 < w.1
            {
                join_ranges(&mut behind, [w]);
            }
            continue;
        }
        match *d {
            Does::Read { from, to, .. } if touched(&behind, (from, to)) => {
                return Err("a texture or expanded vertices read what it writes");
            }
            Does::Fill { src, len, .. } if touched(&behind, (src, src + len)) => {
                return Err("a fill of memory the card cannot be given the bytes of reads what it writes");
            }
            _ => {}
        }
    }
    // Nothing taken writes title memory (fills alone): all of one level.
    if written.is_empty() {
        return Ok(order.into_iter().map(|i| (i, 0)).collect());
    }
    let mut out: Vec<(usize, u32)> = Vec::with_capacity(order.len());
    // The copies among them, which alone put others behind them or have to
    // stand behind others.
    let mut copies: Vec<usize> = Vec::new();
    for &i in &order {
        let Some((r, w)) = reads_writes(&does[i]) else {
            continue;
        };
        let writes = w.0 < w.1;
        let mut level = 0;
        // Behind what writes what this reads or writes, and, if this
        // writes, behind what reads it. (No box for the walk.)
        let ahead = if writes { 0..out.len() } else { 0..copies.len() };
        for k in ahead {
            let (j, at): (usize, u32) = out[if writes { k } else { copies[k] }];
            let Some((jr, jw)) = reads_writes(&does[j]) else {
                continue;
            };
            if at >= level && (meet(jw, r) || meet(jw, w) || meet(jr, w)) {
                level = at + 1;
            }
        }
        if writes {
            copies.push(out.len());
        }
        out.push((i, level));
    }
    Ok(out)
}

/// For [`plan_with`]: the fills of `does` that are `taken` and read only bytes
/// that the last copy at its place ahead of them writes, as `(fill, copy)`, in
/// `served`. Not by a copy whose bytes something behind it that stays on the
/// CPU reads (another copy at its place that may read from CPU memory among
/// them): that reads title memory, where the copy's bytes are only after the
/// flights have landed.
fn served_fills(does: &[Does], taken: &[bool], served: &mut Vec<(usize, usize)>) {
    // Each copy at its place: where it stands, what it writes, and whether it
    // can serve. (One or two a submission, against thousands of fills.)
    let placed: Vec<(usize, (usize, usize), bool)> = does
        .iter()
        .enumerate()
        .filter_map(|(p, d)| match *d {
            Does::Placed { dst, len, .. } => Some((p, (dst, dst + len))),
            _ => None,
        })
        .map(|(p, to)| {
            let read_on_cpu = does.iter().enumerate().skip(p + 1).any(|(i, d)| {
                !taken[i]
                    && match *d {
                        Does::Read { from, to: end, .. } => meet((from, end), to),
                        Does::Placed { src, len: n, .. } => meet((src, src + n), to),
                        _ => reads_writes(d).is_some_and(|(r, _)| meet(r, to)),
                    }
            });
            (p, to, !read_on_cpu)
        })
        .collect();
    if !placed.iter().any(|&(.., can)| can) {
        return;
    }
    for (i, d) in does.iter().enumerate() {
        let Does::Fill { src, len, .. } = *d else {
            continue;
        };
        let reads = (src, src + len);
        if !taken[i] || len == 0 {
            continue;
        }
        // The last copy at its place ahead of it that writes any of its
        // bytes; one that cannot serve leaves it where it was.
        let last = placed.iter().rev().find(|&&(p, to, _)| p < i && meet(to, reads));
        if let Some(&(p, to, true)) = last
            && to.0 <= reads.0
            && reads.1 <= to.1
        {
            served.push((i, p));
        }
    }
}

/// Whether one of `refreshes` (host copy by address, from, to) brings a
/// host copy other than `shadow` up to date in `[from, to)`.
fn elsewhere(refreshes: impl IntoIterator<Item = (usize, usize, usize)>, shadow: usize, from: usize, to: usize) -> bool {
    refreshes.into_iter().any(|(s, a, b)| s != shadow && meet((a, b), (from, to)))
}

/// [`elsewhere`] of the refreshes of `runs`, looked for in their steps when
/// a copy is done on the card: `does_of` no longer makes a note of each of
/// the tens of thousands of refreshes a submission has for it (trustno1
/// PR #1298).
fn elsewhere_in(runs: &[&HostList], shadow: usize, from: usize, to: usize) -> bool {
    runs.iter().any(|list| {
        let deferred = list.deferred();
        let refreshes = deferred.copies.iter().filter_map(|step| match step {
            Step::Refresh(s, at, len) => Some((Arc::as_ptr(s) as usize, *at, *at + *len)),
            _ => None,
        });
        elsewhere(refreshes, shadow, from, to)
    })
}

/// The host copy that holds `[from, to)` on the card once what `writers`
/// (in order of `from`) write is there: the one they all write it through,
/// or without any the one shaders would be given.
fn holder(writers: &[Writer], from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
    let mut found: Option<&Arc<Shadow>> = None;
    // (Those that begin before `to`, of which those that end after `from`.)
    let before = writers.partition_point(|w| w.from < to);
    for w in writers[..before].iter().filter(|w| w.to > from) {
        match (&w.shadow, found) {
            (None, _) => return Err("a read-back or a value behind a flight is written there"),
            (Some(s), Some(f)) if !Arc::ptr_eq(s, f) => return Err("flights write it through two host copies"),
            (Some(s), _) => found = Some(s),
        }
    }
    let shadow = match found {
        Some(s) => s.clone(),
        None => crate::shadow::find(from as u64, (to - from) as u64).ok_or("no host copy of it")?,
    };
    let (start, len) = shadow.span();
    if shadow.in_place() || (from as u64) < start || to as u64 > start + len {
        return Err("no host copy holds all of it");
    }
    Ok(shadow)
}

/// What the steps of `runs` do, and which step each is (its list's place in
/// `runs`, its place in the list). `written`: what flights may write.
fn does_of(written: &[(usize, usize)], runs: &[&HostList]) -> (Vec<Does>, Vec<(usize, usize)>) {
    let mut does = Vec::new();
    // Which step each is. One list's lock at a time: a submission may
    // name a list twice.
    let mut steps = Vec::new();
    for (n, list) in runs.iter().enumerate() {
        for (i, step) in list.deferred().copies.iter().enumerate() {
            does.push(match step {
                &Step::Copy(dst, src, len) => Does::Copy {
                    dst,
                    src,
                    len,
                    asked: copy_blocked(written, dst, src, len).is_some(),
                },
                Step::Fill(_, src, len, to) => Does::Fill {
                    src: *src,
                    len: *len,
                    asked: read_blocked(written, *src, *len),
                    to: to.is_some(),
                },
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    Does::Read {
                        from: at,
                        to: at + len,
                        asked: touches(written, at, at + len),
                    }
                }
                &Step::Plane((at, len), _) => Does::Read {
                    from: at,
                    to: at.saturating_add(len),
                    asked: touches(written, at, at.saturating_add(len)),
                },
                &Step::Host(_, (from, to)) if from < to => Does::Read { from, to, asked: false },
                Step::Run(_) => Does::Run,
                Step::Placed(p) => Does::Placed { dst: p.dst, src: p.src, len: p.len },
                // (A refresh is looked for in the lists when it matters:
                // [`elsewhere_in`].)
                Step::Refresh(..) | Step::GpuWrite(..) | Step::Host(..) => continue,
            });
            steps.push((n, i));
        }
    }
    (does, steps)
}

/// With flights in the air: before which of `runs` the submission is cut so
/// that what reads or writes the bytes of a copy at its place in an earlier
/// list ([`BEHIND_PLACED`]) is done on the card in front of a submission of
/// its own, behind that copy.
pub(super) fn cut_for(runs: &[&HostList]) -> Option<usize> {
    if stage() == 0 || !relay_exact() || !(placed_order() || placed_fills()) || runs.len() < 2 {
        return None;
    }
    // (Most submissions have none.)
    let first = runs.iter().position(|l| l.deferred().copies.iter().any(|s| matches!(s, Step::Placed(_))))?;
    if first + 1 == runs.len() {
        return None;
    }
    let written = line().blocking().clone();
    blocked_by(&written, runs, false)?;
    let (does, steps) = does_of(&written, runs);
    let mut behind = None;
    if plan_with(&does, stage(), true, placed_fills(), &mut behind, &mut Vec::new()) != Err(BEHIND_PLACED) {
        return None;
    }
    let (placed, reader) = behind?;
    // (The first place of the step's list in `runs`, as it was: a
    // submission may name a list twice.)
    let place = |i: usize| runs.iter().position(|l| std::ptr::eq(*l, runs[steps[i].0]));
    let cut = place(placed)? + 1;
    (place(reader)? >= cut).then_some(cut)
}

/// Whether every page of `[from, to)` can be read (through the kernel:
/// asking Windows walks the page tables, milliseconds in the title's heap).
/// `known`: pages that could be, of the same submission: its fills' places
/// lie eight to a page, and each was read whole to find out.
fn mapped(from: usize, to: usize, known: &mut HashMap<usize, ()>) -> bool {
    const PAGE: usize = 4096;
    (from / PAGE..to.div_ceil(PAGE)).all(|page| {
        known.contains_key(&page) || {
            let there = read_into((page * PAGE).max(from) as *const u8, &mut [0]);
            if there {
                known.insert(page, ());
            }
            there
        }
    })
}

/// A table by addresses and numbers of ours.
type HashMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<AddressHash>>;

/// Where the bytes of each of the `chosen` steps that is a fill go (`None`
/// for the others), in order; each run of them in one list under one look
/// at it (trustno1 PR #1279; one lock and one search of `runs` a fill, 2,800
/// a frame, before).
fn fill_tos(runs: &[&HostList], does: &[Does], steps: &[(usize, usize)], chosen: &[(usize, u32)]) -> Vec<Option<FillTo>> {
    let mut out = Vec::with_capacity(chosen.len());
    let mut at = 0;
    while at < chosen.len() {
        let list = steps[chosen[at].0].0;
        let end = at + chosen[at..].iter().take_while(|&&(i, _)| steps[i].0 == list).count();
        let these = &chosen[at..end];
        if these.iter().any(|&(i, _)| matches!(does[i], Does::Fill { .. })) {
            let deferred = runs[list].deferred();
            out.extend(these.iter().map(|&(i, _)| match (does[i], deferred.copies.get(steps[i].1)) {
                (Does::Fill { .. }, Some(Step::Fill(_, _, _, to))) => to.clone(),
                _ => None,
            }));
        } else {
            out.resize(out.len() + these.len(), None);
        }
        at = end;
    }
    out
}

/// A fill's slot made to show a copy at its place's bytes ([`placed_fills`]):
/// the slot (title heap, slot), the host copy the copy writes, and the card
/// address and bytes of the fill's part of it.
struct Shown {
    heap: usize,
    index: u32,
    shadow: Arc<Shadow>,
    gpu: u64,
    len: u32,
}

/// Since the last frame-rate line: fills shown a copy at its place's bytes.
static SERVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// For [`Host::take_steps`]: where each fill of `served` (fill, copy at its
/// place, by place in `does` and `steps`) is shown its bytes. Refused unless
/// every one can be: the fill has a slot of its own (not a buffer, which
/// our list would have to fill at the copy's place); flights in the air do
/// not hold the copy up (it would take a source on the CPU they may write:
/// [`place::Placed::waits`]); the card address is one a constant buffer view
/// may start at, and the view's bytes lie in the host copy's buffer.
fn show_placed(
    written: &[(usize, usize)],
    runs: &[&HostList],
    does: &[Does],
    steps: &[(usize, usize)],
    served: &[(usize, usize)],
) -> Result<Vec<Shown>, &'static str> {
    // A constant buffer view starts at a multiple of 256 bytes and covers a
    // multiple of 256 bytes (`descriptor/host.rs` `constant_bytes`).
    const ALIGN: u64 = 256;
    let mut shown = Vec::with_capacity(served.len());
    for &(i, p) in served {
        let Does::Fill { src, len, .. } = does[i] else {
            continue;
        };
        let slot = match runs[steps[i].0].deferred().copies.get(steps[i].1) {
            Some(Step::Fill(_, _, _, Some(FillTo::Slot(heap, index)))) => Some((*heap, *index)),
            _ => None,
        };
        let placed = match runs[steps[p].0].deferred().copies.get(steps[p].1) {
            Some(Step::Placed(placed)) => Some((placed.shadow.clone(), matches!(placed.waits(written), place::Waits::Yes))),
            _ => None,
        };
        let view = (len as u64).min(64 << 10).next_multiple_of(ALIGN);
        match (slot, placed) {
            (Some((heap, index)), Some((shadow, false)))
                if !shadow.in_place()
                    && shadow.gpu(src as u64).is_multiple_of(ALIGN)
                    && shadow.offset(src as u64) + view <= shadow.width() =>
            {
                let gpu = shadow.gpu(src as u64);
                shown.push(Shown { heap, index, shadow, gpu, len: len as u32 });
            }
            _ => return Err("a fill behind a copy at its place cannot be shown that copy's bytes"),
        }
    }
    Ok(shown)
}

/// The most bytes of title memory one copy into the buffer between takes when
/// places off 256 bytes are joined ([`aligned_places`]): a run that would be
/// longer starts another copy, so the gaps copied over stay a small part of
/// what a frame moves.
const SPAN_MOST: usize = 256 << 10;

/// Whether a fill's place that is not on 256 bytes is read in one copy with
/// the places near it whose addresses agree with its own in the low eight
/// bits (`VICTORY_CARD_STEPS_ALIGN=1`; off by default: a copy of its own for
/// each, as before; VIctory-NVIDIA PR #1449, commit 13899f30).
///
/// Why: the title's constant buffers lie in a ring, a multiple of 256 bytes
/// apart, from a base of its own choosing, and that base is not always on 256
/// bytes (the console needs 16). A copy command for each of them is what a
/// frame then records: upstream counted 2,357 copies of 1.3 KB for 7,609
/// fills in one run, command time and not bytes. Joined, they are one copy
/// per run, and the bytes land where they did: a place's offset from its
/// run's start is a multiple of 256, and a run starts on 256 bytes, so every
/// place of it does. What a slot shows is the same bytes as before; only the
/// number of copies and the bytes between that nothing reads change. A layout
/// that does not fit the buffer between joined is laid out again the old way.
///
/// What says whether it applies: the line "copies into the buffer between"
/// ([`log`]) against the fills of the line above it.
fn aligned_places() -> bool {
    crate::asked_for!("VICTORY_CARD_STEPS_ALIGN")
}

/// Since the last frame-rate line: copy commands that brought the bytes of
/// fills alone into the buffer between, and the fills among them whose place
/// is off 256 bytes (those [`aligned_places`] joins).
static READS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Of fills alone ([`Host::take_steps`]): their places in the buffer
/// between, after `end`, given so that what they read of one host copy is
/// read in as few copies as can be (trustno1 PR #1298): those that begin on
/// 256 bytes (a constant view's place may begin nowhere else) in runs, a
/// gap of at most 2 KiB between two taken in when all of its 4 KiB pages
/// were found mapped (`room`); the others each on its own, the same place
/// once, or with `align` ([`aligned_places`]) in runs of their own kind: those
/// whose addresses agree in the low eight bits, each run at most
/// [`SPAN_MOST`]. Each op's `at` is set; returns the reads (host copy, offset
/// in its buffer, place, bytes).
///
/// A fill's bytes are where they were: its place holds the host copy's
/// bytes from where it reads, as it did. What lies between in a run is read
/// too and read by nothing.
fn joined_reads(
    ops: &mut [Op],
    room: &HashMap<usize, ()>,
    end: &mut u64,
    align: bool,
) -> Result<Vec<(Arc<Shadow>, u64, u64, u64)>, &'static str> {
    const GAP: usize = 2048;
    const PAGE: usize = 4096;
    let mut reads = Vec::new();
    let mut give = |shadow: &Arc<Shadow>, from: usize, len: usize, end: &mut u64| -> Result<u64, &'static str> {
        if *end + len as u64 > BETWEEN {
            return Err("too much at once");
        }
        let at = *end;
        *end = (*end + len as u64).next_multiple_of(256);
        reads.push((shadow.clone(), shadow.offset(from as u64), at, len as u64));
        Ok(at)
    };
    // (Host copy, the address's low eight bits, from, bytes, op.)
    let mut aligned: Vec<(usize, usize, usize, usize, usize)> = Vec::with_capacity(ops.len());
    let mut alone: HashMap<(usize, usize, usize), u64> = HashMap::default();
    for k in 0..ops.len() {
        let (key, from, len) = (Arc::as_ptr(&ops[k].from.0) as usize, ops[k].from.1, ops[k].len);
        if align || from.is_multiple_of(256) {
            aligned.push((key, from % 256, from, len, k));
            continue;
        }
        ops[k].at = match alone.get(&(key, from, len)) {
            Some(&at) => at,
            None => {
                let at = give(&ops[k].from.0.clone(), from, len, end)?;
                alone.insert((key, from, len), at);
                at
            }
        };
    }
    aligned.sort_unstable();
    let mut k = 0;
    while k < aligned.len() {
        let (key, low, first, len, op) = aligned[k];
        let mut last = first + len;
        let mut m = k + 1;
        while m < aligned.len() && aligned[m].0 == key && aligned[m].1 == low {
            let next = aligned[m].2;
            let near = next <= last || (next - last <= GAP && (last / PAGE..next.div_ceil(PAGE)).all(|p| room.contains_key(&p)));
            // (Places on 256 bytes as they were: no most for their runs.)
            if !near || (low != 0 && last.max(next + aligned[m].3) - first > SPAN_MOST) {
                break;
            }
            last = last.max(next + aligned[m].3);
            m += 1;
        }
        let shadow = ops[op].from.0.clone();
        let at = give(&shadow, first, last - first, end)?;
        for &(_, _, from, _, op) in &aligned[k..m] {
            ops[op].at = at + (from - first) as u64;
        }
        k = m;
    }
    Ok(reads)
}

/// Whether the slots of the steps done on the card are written by the
/// submitting thread alone, however many (`VICTORY_CARD_SLOTS_ONE_THREAD=1`;
/// off by default: 256 or more go to eight parts on the threads kept for it).
///
/// From VIctory-NVIDIA PR #2005 (commit e73d8b56), closed upstream and not in
/// its main; why it was closed is not known here. Its author's bench: every
/// slot lets go of the buffer it showed before into the queue of what is let
/// go and holds the one it shows now, and on several threads the slots stood
/// in line for both: 1,200 us a frame on eight parts against 545 on one
/// thread with other builds running on the machine, and even (1.13 against
/// 1.16 ms for the whole planning) with the machine quiet. Ours lets go into
/// sixteen queues, not one, so the line may be shorter here. What decides:
/// "planning steps done on the card" in the preparing line.
fn slots_one_thread() -> bool {
    crate::asked_for!("VICTORY_CARD_SLOTS_ONE_THREAD")
}

/// A step done on the card.
struct Op {
    from: (Arc<Shadow>, usize),
    len: usize,
    /// Its place in the buffer between.
    at: u64,
    level: u32,
    to: To,
}

enum To {
    /// A host copy, and the title address.
    Copy(Arc<Shadow>, usize),
    /// A descriptor slot (title heap, slot).
    Slot(usize, u32),
    /// A buffer, at an offset.
    Buffer(ID3D12Resource, u64),
}

/// Records a level of what [`stage`] describes into `list` (open): `reads`
/// are copied into `between` (source, offset in it, offset in `between`,
/// bytes), then `writes` out of it (destination, offset in it, offset in
/// `between`, bytes). `between` is left readable as constants (and must be
/// so, unless this is the `first` level), the others in the common state,
/// as the submission's lists expect them.
fn record(
    first: bool,
    list: &ID3D12GraphicsCommandList,
    between: &ID3D12Resource,
    reads: &[(&ID3D12Resource, u64, u64, u64)],
    writes: &[(&ID3D12Resource, u64, u64, u64)],
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let (source, dest) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
    // (Each buffer once, in the order they come: found in a table, where
    // each was looked for among all before it.)
    let (mut seen_sources, mut seen_dests) = (HashMap::<usize, ()>::default(), HashMap::<usize, ()>::default());
    let mut sources: Vec<&ID3D12Resource> = Vec::new();
    let mut dests: Vec<&ID3D12Resource> = Vec::new();
    for &(buffer, ..) in reads {
        if seen_sources.insert(buffer.as_raw() as usize, ()).is_none() {
            sources.push(buffer);
        }
    }
    for &(buffer, ..) in writes {
        if seen_dests.insert(buffer.as_raw() as usize, ()).is_none() {
            dests.push(buffer);
        }
    }
    let both = |b: &ID3D12Resource| seen_dests.contains_key(&(b.as_raw() as usize));
    let constants = source | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    let mut barriers = vec![transition(between, dest, constants)];
    barriers.extend(sources.iter().map(|b| transition(b, source, if both(b) { dest } else { common })));
    let done: Vec<D3D12_RESOURCE_BARRIER> = dests.iter().map(|b| transition(b, dest, common)).collect();
    // SAFETY: an open list; live buffers, and the callers' ranges lie in
    // them. The buffers start in the common state (the list is the first of
    // its call) and are promoted by their first use.
    unsafe {
        if first {
            // What earlier lists' shaders wrote, first.
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(None),
                    }),
                },
            }]);
        } else {
            list.ResourceBarrier(&[transition(between, constants, dest)]);
        }
        for &(buffer, offset, at, len) in reads {
            list.CopyBufferRegion(between, at, buffer, offset, len);
        }
        list.ResourceBarrier(&barriers);
        for &(buffer, offset, at, len) in writes {
            list.CopyBufferRegion(buffer, offset, between, at, len);
        }
        if !done.is_empty() {
            list.ResourceBarrier(&done);
        }
    }
}

/// The list in front of a submission's, and its buffer ([`BETWEEN`] bytes).
struct Own {
    list: HostList,
    between: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded, and the list is touched by one
// thread at a time (the submitting one until it is sent, then the one that
// lands it, then nobody until it is taken out of `POOL`).
unsafe impl Send for Own {}

/// Those that have landed: closed, their steps dropped.
static POOL: Mutex<Vec<Own>> = Mutex::new(Vec::new());

/// Since the last frame-rate line: fills and copies done on the card, their
/// bytes, submissions that waited instead, refused by a check, and fills that read where a
/// copy at its place ahead of them takes its bytes from ([`read_behind_placed`]).
static DONE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Since the last frame-rate line: why submissions were refused and waited
/// (the check's own words), and how many for each. In every build: a refusal
/// costs a wait for flights, some thirty milliseconds, and the line said how
/// many there were but not why.
static REFUSED_WHY: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

/// What [`Host::card_steps`] took off a submission: the list that does it,
/// for the submission to run first, and the steps the CPU leaves out (their
/// list by address, their place in it).
pub(super) struct Taken {
    own: Own,
    steps: std::collections::HashSet<(usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    copied: Vec<(Arc<Shadow>, usize, usize)>,
    /// Copies of earlier flights it brought into other host copies
    /// ([`forward_on`]), held so that their host copies live as long as the
    /// list that copies them.
    _forwards: Vec<Forward>,
}

impl Taken {
    pub(super) fn list(&self) -> &HostList {
        &self.own.list
    }

    /// Whether step `i` of `list` is done by this.
    pub(super) fn takes(&self, list: &HostList, i: usize) -> bool {
        self.steps.contains(&(std::ptr::from_ref(list) as usize, i))
    }

    fn copied(&self) -> impl Iterator<Item = Writer> {
        self.copied.iter().map(|(shadow, from, to)| Writer {
            shadow: Some(shadow.clone()),
            from: *from,
            to: *to,
            copy: true,
        })
    }

    /// The submission has run and landed: the list and its buffer are free.
    pub(super) fn landed(self) {
        // The host copies its steps held go; its commands stay until the
        // next use resets it.
        drop(std::mem::take(&mut *self.own.list.deferred()));
        POOL.lock().unwrap_or_else(|e| e.into_inner()).push(self.own);
    }
}

impl Host {
    /// With flights in the air: if what keeps `runs` from being prepared
    /// now is reads of title memory that can all be done on the card
    /// ([`stage`]), the list that does them. `None` if nothing is in the
    /// way or the old wait is due. Under the submission lock.
    pub(super) fn card_steps(&self, runs: &[&HostList]) -> Option<Taken> {
        if stage() == 0 || !relay_exact() {
            return None;
        }
        let (written, copies) = {
            let line = line();
            if line.blocking().is_empty() {
                return None;
            }
            (line.blocking().clone(), copies(&line))
        };
        let blocked = blocked_by(&written, runs, false).is_some();
        let mut forwards = Vec::new();
        let seen = copied_reads(&copies, runs, forward_on().then_some(&mut forwards));
        if let Some(why) = seen {
            COPIED[usize::from(why == READ_ON_CPU)].fetch_add(1, Ordering::Relaxed);
        }
        // (Not stopped by the flights' writes: as before, the caller waits
        // for a copy that is read, unless it can be brought over on the card.)
        if !blocked && (seen.is_some() || forwards.is_empty()) {
            return None;
        }
        let taken = match seen {
            Some(why) => Err(why),
            None => self.take_steps(&written, runs, forwards),
        };
        match taken {
            Ok(taken) => taken,
            Err(why) => {
                DONE[3].fetch_add(1, Ordering::Relaxed);
                {
                    let mut all = REFUSED_WHY.lock().unwrap_or_else(|e| e.into_inner());
                    match all.iter_mut().find(|w| w.0 == why) {
                        Some(w) => w.1 += 1,
                        None => all.push((why, 1)),
                    }
                }
                #[cfg(feature = "diagnostics")]
                refused(why);
                None
            }
        }
    }

    fn take_steps(&self, written: &[(usize, usize)], runs: &[&HostList], forwards: Vec<Forward>) -> Result<Option<Taken>, &'static str> {
        let mut spent = crate::timeline::span("steps on the card: chosen");
        let (mut does, steps) = does_of(written, runs);
        let serve = placed_fills();
        let by_source = !serve && placed_reads() && read_behind_placed(&mut does, written) > 0;
        if by_source && placed_read_on_cpu(&does, written) {
            return Err(PLACED_READER);
        }
        let mut served = Vec::new();
        let chosen = plan_with(&does, stage(), placed_order() || by_source || serve, serve, &mut None, &mut served)?;
        if chosen.is_empty() && served.is_empty() && forwards.is_empty() {
            return Ok(None);
        }
        // The fills given a copy at its place's bytes: the slot, and where in
        // that copy's host copy on the card they are. Checked before anything
        // is recorded or written.
        let shown = show_placed(written, runs, &does, &steps, &served)?;
        spent.next("steps on the card: what holds their bytes");
        let mut writers = {
            let line = line();
            let mut all = writers(&line.line);
            all.extend(line.landing.iter().map(|w| Writer {
                shadow: w.shadow.clone(),
                ..*w
            }));
            all
        };
        // In order of where they begin ([`holder`]).
        writers.sort_unstable_by_key(|w| w.from);
        let fill_to = fill_tos(runs, &does, &steps, &chosen);
        let mut ops: Vec<Op> = Vec::with_capacity(chosen.len());
        // The places read (host copy, address, bytes, level): where in the
        // buffer between their bytes are.
        let mut places: HashMap<(usize, usize, usize, u32), u64> = HashMap::default();
        // Some 2,800 fills a frame, of a few hundred places: what holds each
        // is looked for once, as long as no copy is added to the writers.
        let mut held: HashMap<(usize, usize), Arc<Shadow>> = HashMap::default();
        let mut room = HashMap::default();
        let mut end = 0u64;
        // Fills alone, all of one level (most submissions): their places in
        // the buffer between are given below, joined ([`joined_reads`]).
        let fills_only = chosen.iter().all(|&(i, level)| level == 0 && !matches!(does[i], Does::Copy { .. }));
        for (&(i, level), fill_to) in chosen.iter().zip(fill_to) {
            let Some(((src, _), (dst, _))) = reads_writes(&does[i]) else {
                continue;
            };
            let (Does::Copy { len, .. } | Does::Fill { len, .. }) = does[i] else {
                continue;
            };
            if len == 0 {
                return Err("nothing to read");
            }
            let from = match held.get(&(src, len)) {
                Some(from) => from.clone(),
                None => {
                    let from = holder(&writers, src, src + len)?;
                    held.insert((src, len), from.clone());
                    from
                }
            };
            let place = (Arc::as_ptr(&from) as usize, src, len, level);
            let at = match places.get(&place) {
                Some(&at) => at,
                None if fills_only => {
                    if !mapped(src, src + len, &mut room) {
                        return Err("not all of what it reads is mapped");
                    }
                    // (Given below; noted so that each place is looked at once.)
                    places.insert(place, u64::MAX);
                    u64::MAX
                }
                None => {
                    if end + len as u64 > BETWEEN {
                        return Err("too much at once");
                    }
                    if !mapped(src, src + len, &mut room) {
                        return Err("not all of what it reads is mapped");
                    }
                    let at = end;
                    end = (end + len as u64).next_multiple_of(256);
                    places.insert(place, at);
                    at
                }
            };
            let to = match does[i] {
                Does::Copy { .. } => {
                    let to = holder(&writers, dst, dst + len)?;
                    if elsewhere_in(runs, Arc::as_ptr(&to) as usize, dst, dst + len) {
                        return Err("another host copy of what it writes is read");
                    }
                    if !mapped(dst, dst + len, &mut room) {
                        return Err("not all of what it writes is mapped");
                    }
                    // What the steps behind it read of it is in that host
                    // copy, or nowhere.
                    let at = writers.partition_point(|w| w.from <= dst);
                    writers.insert(
                        at,
                        Writer {
                            shadow: Some(to.clone()),
                            from: dst,
                            to: dst + len,
                            copy: true,
                        },
                    );
                    held.clear();
                    To::Copy(to, dst)
                }
                _ => match fill_to {
                    Some(FillTo::Slot(heap, index)) => To::Slot(heap, index),
                    Some(FillTo::Buffer(buffer, offset)) => To::Buffer(buffer, offset),
                    None => continue,
                },
            };
            ops.push(Op {
                from: (from, src),
                len,
                at,
                level,
                to,
            });
        }
        let joined = if fills_only {
            places.clear();
            let (align, start) = (aligned_places(), end);
            let reads = match joined_reads(&mut ops, &room, &mut end, align) {
                // (Joined, the gaps between places off 256 bytes took it past
                // the buffer between: as it was laid out before.)
                Err(_) if align => {
                    end = start;
                    joined_reads(&mut ops, &room, &mut end, false)?
                }
                reads => reads?,
            };
            READS[0].fetch_add(reads.len() as u64, Ordering::Relaxed);
            READS[1].fetch_add(ops.iter().filter(|op| !op.from.1.is_multiple_of(256)).count() as u64, Ordering::Relaxed);
            Some(reads)
        } else {
            None
        };
        // Copies of earlier flights brought into another host copy
        // ([`forward_on`]): their places in the buffer between.
        let mut forwarded = Vec::with_capacity(forwards.len());
        for f in &forwards {
            let len = (f.end - f.at) as u64;
            if end + len > BETWEEN {
                return Err("too much at once");
            }
            forwarded.push(end);
            end = (end + len).next_multiple_of(256);
        }
        // (Source, offset in it, place in the buffer between, bytes) and the
        // same for the destination: done with the first level, ahead of what
        // the submission's own copies write over them.
        let brought = |to: bool| {
            forwards.iter().zip(&forwarded).map(move |(f, &at)| {
                let shadow = if to { &f.to } else { &f.from };
                (&shadow.buffer, shadow.offset(f.at as u64), at, (f.end - f.at) as u64)
            })
        };
        spent.next("steps on the card: the list");
        let Some(own) = self.own_list() else {
            return Err("no host list or buffer for it");
        };
        // First every refresh, then the writes: the bytes compared with are
        // the title's. (One step for each host copy, over all that is read of
        // it: a flush brings a copy up to date from the first range asked for
        // to the last, whatever the steps.)
        let mut spans: ByCopy<(Arc<Shadow>, usize, usize)> = ByCopy::default();
        for op in &ops {
            let to = match &op.to {
                To::Copy(to, dst) => Some((to, *dst)),
                _ => None,
            };
            for (shadow, at) in std::iter::once((&op.from.0, op.from.1)).chain(to) {
                let span = spans.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| (shadow.clone(), at, at + op.len));
                (span.1, span.2) = (span.1.min(at), span.2.max(at + op.len));
            }
        }
        for (shadow, from, to) in spans.into_values() {
            shadow.refresh(&own.list, from as u64, (to - from) as u64);
        }
        let mut copied = Vec::new();
        for op in &ops {
            if let To::Copy(to, dst) = &op.to {
                to.gpu_writes(&own.list, *dst as u64, op.len as u64);
                copied.push((to.clone(), *dst, *dst + op.len));
            }
        }
        #[cfg(feature = "diagnostics")]
        own.list.note_op(|| {
            format!(
                "{} copies of title memory done on the card and {} brought into other host copies, {end} bytes (VICTORY_CARD_STEPS)",
                ops.len(),
                forwards.len()
            )
        });
        // (Nothing to record when every taken fill is shown a copy at its
        // place: our list goes to the card empty.)
        if let Some(joined) = joined.as_ref().filter(|_| !ops.is_empty() || !forwards.is_empty()) {
            // One level: the joined reads, then the fills into buffers.
            let reads: Vec<(&ID3D12Resource, u64, u64, u64)> =
                brought(false).chain(joined.iter().map(|(shadow, offset, at, len)| (&shadow.buffer, *offset, *at, *len))).collect();
            let writes: Vec<(&ID3D12Resource, u64, u64, u64)> = brought(true)
                .chain(ops.iter().filter_map(|op| match &op.to {
                    To::Buffer(buffer, offset) => Some((buffer, *offset, op.at, op.len as u64)),
                    _ => None,
                }))
                .collect();
            record(true, &own.list.list, &own.between, &reads, &writes);
        }
        let levels = if joined.is_some() || ops.is_empty() { 0 } else { ops.iter().map(|op| op.level).max().unwrap_or(0) + 1 };
        for level in 0..levels {
            let mut reads = Vec::new();
            let mut writes = Vec::new();
            if level == 0 {
                reads.extend(brought(false));
                writes.extend(brought(true));
            }
            for op in ops.iter().filter(|op| op.level == level) {
                let len = op.len as u64;
                let read = (&op.from.0.buffer, op.from.0.offset(op.from.1 as u64), op.at, len);
                // (Each place once.)
                if places.remove(&(Arc::as_ptr(&op.from.0) as usize, op.from.1, op.len, level)).is_some() {
                    reads.push(read);
                }
                match &op.to {
                    To::Copy(to, dst) => writes.push((&to.buffer, to.offset(*dst as u64), op.at, len)),
                    To::Buffer(buffer, offset) => writes.push((buffer, *offset, op.at, len)),
                    To::Slot(..) => {}
                }
            }
            record(level == 0, &own.list.list, &own.between, &reads, &writes);
        }
        own.list.close();
        // SAFETY: a live buffer.
        let gpu = unsafe { own.between.GetGPUVirtualAddress() };
        spent.next("steps on the card: the slots");
        // (11,000 slots a frame in a street, two descriptors each: on
        // several threads, a slot always on the same one, in the steps'
        // order.)
        let slots = ops.iter().filter(|op| matches!(op.to, To::Slot(..))).count();
        let parts = if slots == 0 { 0 } else if slots < 256 || slots_one_thread() { 1 } else { 8 };
        crate::land::each_under(parts, &|part| {
            for op in &ops {
                if let To::Slot(heap, index) = &op.to
                    && *index as usize / 4 % parts == part
                {
                    // (A heap that is gone: nothing can read the slot.)
                    crate::descriptor::constant_slot(*heap, *index, &own.between, gpu + op.at, op.len as u32);
                }
            }
        });
        for s in &shown {
            crate::descriptor::constant_slot(s.heap, s.index, &s.shadow.buffer, s.gpu, s.len);
        }
        SERVED.fetch_add(shown.len() as u64, Ordering::Relaxed);
        let copies = ops.iter().filter(|op| matches!(op.to, To::Copy(..))).count();
        DONE[0].fetch_add((ops.len() - copies) as u64, Ordering::Relaxed);
        DONE[1].fetch_add(copies as u64, Ordering::Relaxed);
        DONE[2].fetch_add(ops.iter().map(|op| op.len as u64).sum(), Ordering::Relaxed);
        COPIED[2].fetch_add(forwards.len() as u64, Ordering::Relaxed);
        COPIED[3].fetch_add(forwards.iter().map(|f| (f.end - f.at) as u64).sum(), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        noted(&ops);
        spent.end();
        Ok(Some(Taken {
            own,
            steps: chosen
                .iter()
                .map(|&(i, _)| i)
                .chain(served.iter().map(|&(i, _)| i))
                .map(|i| (std::ptr::from_ref::<HostList>(runs[steps[i].0]) as usize, steps[i].1))
                .collect(),
            copied,
            _forwards: forwards,
        }))
    }

    /// A list of ours open for recording, and its buffer.
    fn own_list(&self) -> Option<Own> {
        let pooled = POOL.lock().unwrap_or_else(|e| e.into_inner()).pop();
        if let Some(own) = pooled {
            own.list.reset();
            return Some(own);
        }
        let between = self.uav_buffer(BETWEEN)?;
        name(&between, || "copies of title memory on the card".into());
        let list = self.new_list().ok()?;
        Some(Own { list, between })
    }
}

/// Diagnostics: the copies and fills done on the card since the last
/// frame-rate line, by bytes, host copy read and host copy written (start
/// and length; zeros for a fill): how many, and the last title addresses.
#[cfg(feature = "diagnostics")]
type Noted = std::collections::HashMap<(usize, (u64, u64), (u64, u64)), (u64, usize, usize)>;
#[cfg(feature = "diagnostics")]
static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
fn noted(ops: &[Op]) {
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Default::default);
    for op in ops {
        let (to, dst) = match &op.to {
            To::Copy(to, dst) => (to.span(), *dst),
            To::Slot(..) | To::Buffer(..) => ((0, 0), 0),
        };
        let e = noted.entry((op.len, op.from.0.span(), to)).or_default();
        *e = (e.0 + 1, op.from.1, dst);
    }
}

/// For the frame-rate line.
pub(super) fn log(frames: f64) {
    if stage() == 0 {
        return;
    }
    let d: Vec<f64> = DONE.iter().map(|d| d.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "steps done on the card instead of waiting for flights, per frame (VICTORY_CARD_STEPS={}): {:.2} fills, {:.2} buffer \
         copies, {:.1} KB; {:.2} submissions refused and waited; {:.2} fills read where a copy at its place takes its bytes \
         from (VICTORY_PLACED_READS)",
        stage(),
        d[0],
        d[1],
        d[2] / 1024.0,
        d[3],
        d[4],
    );
    let reads: Vec<f64> = READS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "copies into the buffer between for submissions of fills alone, per frame: {:.2}, with {:.2} fills whose place is off \
         256 bytes (VICTORY_CARD_STEPS_ALIGN={}: 1 joins those into runs)",
        reads[0],
        reads[1],
        u8::from(aligned_places()),
    );
    let c: Vec<f64> = COPIED.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if stage() >= 2 {
        tracing::info!(
            "card steps, copies done on the card read before they landed, per frame (VICTORY_CARD_FORWARD={}): {:.2} submissions \
             waited for a refresh of another host copy, {:.2} for a read on the CPU; {:.2} brought into the other host copy on the \
             card, {:.1} KB",
            u8::from(forward_on()),
            c[0],
            c[1],
            c[2],
            c[3] / 1024.0,
        );
    }
    let served = SERVED.swap(0, Ordering::Relaxed) as f64 / frames;
    if placed_fills() {
        tracing::info!(
            "fills behind a copy at its place shown that copy's bytes on the card, per frame (VICTORY_PLACED_FILLS=1): {served:.2}"
        );
    }
    let mut why = std::mem::take(&mut *REFUSED_WHY.lock().unwrap_or_else(|e| e.into_inner()));
    if !why.is_empty() {
        why.sort_unstable_by_key(|w| std::cmp::Reverse(w.1));
        let text: Vec<String> = why.iter().take(6).map(|(why, n)| format!("{:.2} {why}", *n as f64 / frames)).collect();
        tracing::info!("submissions refused steps on the card and waited for flights, per frame, by why: {}", text.join("; "));
    }
    #[cfg(feature = "diagnostics")]
    {
        let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut noted: Vec<_> = noted.into_iter().collect();
        noted.sort_unstable_by_key(|(_, e)| std::cmp::Reverse(e.0));
        for ((len, from, to), (n, src, dst)) in noted.into_iter().take(5) {
            let n = n as f64 / frames;
            if to.1 == 0 {
                tracing::info!("done on the card, per frame: {n:.2} fills of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x})", from.0, from.1);
            } else {
                tracing::info!(
                    "done on the card, per frame: {n:.2} copies of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x}) \
                     to that of {:#x}+{:#x} (last {dst:#x})",
                    from.0,
                    from.1,
                    to.0,
                    to.1
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// trustno1 PR #876: a flight's texels copied back are written into
    /// title memory when it lands; until then a step that reads there is not
    /// served from a host copy, which holds the bytes from before. Bytes
    /// beside them still are.
    #[test]
    fn a_flights_texture_read_back_is_not_served_from_a_host_copy() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 64 << 10;
        // SAFETY: committed pages of the test's own, kept for the copy.
        let start = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(start, 0);
        crate::shadow::register(start, start as u64, LEN as u64);
        let shadow = crate::shadow::find(start as u64, 64).expect("a host copy");
        assert!(holder(&[], start + 256, start + 320).is_ok());
        let items = [Late::Run(Flight {
            number: 1,
            fence: 1,
            lists: Vec::new(),
            order: Vec::new(),
            card: None,
            back: vec![(shadow.clone(), vec![(start, start + 4096)])],
            own: None,
            texture_back_ranges: vec![(start + 256, start + 512)],
        })];
        let active = writers(&items);
        assert!(active.iter().any(|w| w.shadow.is_none() && (w.from, w.to) == (start + 256, start + 512) && !w.copy));
        assert_eq!(holder(&active, start + 300, start + 364).err(), Some("a read-back or a value behind a flight is written there"));
        assert!(holder(&active, start + 1024, start + 1088).is_ok());
    }

    /// `plan` as it was before trustno1 PR #1279's shortcuts, for the test
    /// below: the same answer for every submission.
    #[allow(clippy::type_complexity)]
    fn plan_before(does: &[Does], stage: u32, by_order: bool, behind: &mut Option<(usize, usize)>) -> Result<Vec<(usize, u32)>, &'static str> {
        let takes = |d: &Does| match *d {
            Does::Copy { .. } if stage < 2 => Err("a buffer copy (VICTORY_CARD_STEPS=2 does it on the card)"),
            Does::Fill { to: false, .. } => Err("a fill of memory the card cannot be given the bytes of"),
            _ => Ok(()),
        };
        let mut taken = vec![false; does.len()];
        let (mut read, mut written) = (Vec::new(), Vec::new());
        let mut more = Vec::new();
        for (i, d) in does.iter().enumerate() {
            match *d {
                Does::Run => return Err("a step of ours runs"),
                Does::Read { asked: true, .. } => return Err("a texture reads it"),
                Does::Copy { asked: true, .. } | Does::Fill { asked: true, .. } => more.push(i),
                _ => {}
            }
        }
        while !more.is_empty() {
            // (Joined once for the round: one by one the 2,800 fills of a frame
            // sorted the ranges each time, 16 ms of the submitting thread.)
            let (mut reads, mut writes) = (Vec::new(), Vec::new());
            for i in std::mem::take(&mut more) {
                takes(&does[i])?;
                taken[i] = true;
                if let Some((r, w)) = reads_writes(&does[i]) {
                    if w.0 < w.1 && meet(r, w) {
                        return Err("a copy onto itself");
                    }
                    reads.push(r);
                    writes.push(w);
                }
            }
            join_ranges(&mut read, reads);
            if writes.iter().any(|w| w.0 < w.1) {
                join_ranges(&mut written, writes);
            }
            if taken.iter().filter(|t| **t).count() > MOST {
                return Err("too many steps depend on it");
            }
            for (i, d) in does.iter().enumerate() {
                // A fill that cannot be taken is looked at below.
                if taken[i] || matches!(d, Does::Fill { to: false, .. }) {
                    continue;
                }
                if let Some((r, w)) = reads_writes(d)
                    && (touched(&written, r) || touched(&written, w) || touched(&read, w))
                {
                    more.push(i);
                }
            }
        }
        // A copy at its place in a list comes after what is done in front of all
        // of them: as it should after the steps ahead of it, but not after those
        // behind it that read or write its bytes.
        for (p, d) in does.iter().enumerate() {
            if let Does::Placed { dst, src, len } = *d
                && (touched(&read, (dst, dst + len)) || touched(&written, (dst, dst + len)) || touched(&written, (src, src + len)))
            {
                let (to, from) = ((dst, dst + len), (src, src + len));
                let in_the_way = |i: usize| {
                    reads_writes(&does[i]).is_some_and(|(r, w)| meet(r, to) || w.0 < w.1 && (meet(w, to) || meet(w, from)))
                };
                let found = (p + 1..does.len()).find(|&i| taken[i] && in_the_way(i));
                *behind = found.map(|i| (p, i));
                if !by_order || found.is_some() {
                    return Err(BEHIND_PLACED);
                }
            }
        }
        let order: Vec<usize> = (0..does.len()).filter(|&i| taken[i]).collect();
        // What stays on the CPU and reads what an earlier taken copy writes
        // would read it too early.
        let mut behind: Vec<(usize, usize)> = Vec::new();
        for (i, d) in does.iter().enumerate() {
            if taken[i] {
                if let Some((_, w)) = reads_writes(d)
                    && w.0 < w.1
                {
                    join_ranges(&mut behind, [w]);
                }
                continue;
            }
            match *d {
                Does::Read { from, to, .. } if touched(&behind, (from, to)) => {
                    return Err("a texture or expanded vertices read what it writes");
                }
                Does::Fill { src, len, .. } if touched(&behind, (src, src + len)) => {
                    return Err("a fill of memory the card cannot be given the bytes of reads what it writes");
                }
                _ => {}
            }
        }
        let mut out: Vec<(usize, u32)> = Vec::with_capacity(order.len());
        // The copies among them, which alone put others behind them or have to
        // stand behind others.
        let mut copies: Vec<usize> = Vec::new();
        for &i in &order {
            let Some((r, w)) = reads_writes(&does[i]) else {
                continue;
            };
            let writes = w.0 < w.1;
            let mut level = 0;
            // Behind what writes what this reads or writes, and, if this
            // writes, behind what reads it.
            let ahead: Box<dyn Iterator<Item = usize>> =
                if writes { Box::new(0..out.len()) } else { Box::new(copies.iter().copied()) };
            for k in ahead {
                let (j, at): (usize, u32) = out[k];
                let Some((jr, jw)) = reads_writes(&does[j]) else {
                    continue;
                };
                if at >= level && (meet(jw, r) || meet(jw, w) || meet(jr, w)) {
                    level = at + 1;
                }
            }
            if writes {
                copies.push(out.len());
            }
            out.push((i, level));
        }
        Ok(out)
    }

    /// trustno1 PR #1279: the planner with its shortcuts (fills alone, no
    /// copy at its place, nothing written) answers as it did, for random
    /// submissions of copies, fills, reads, copies at their place and runs,
    /// the place behind a copy at its place included.
    #[test]
    fn the_planner_answers_as_it_did() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) % n) as usize
        };
        let mut kinds = [0usize; 3];
        for round in 0..20_000 {
            let n = 1 + next(12);
            // Few copies in half the rounds, none in a quarter.
            let copies = round % 4 != 0;
            let does: Vec<Does> = (0..n)
                .map(|_| {
                    let (at, len) = (next(32) * 64, 64 * (1 + next(4)));
                    match next(if copies { 9 } else { 6 }) {
                        0 | 1 | 2 => Does::Fill { src: at, len, asked: next(2) == 0, to: next(8) != 0 },
                        3 => Does::Read { from: at, to: at + len, asked: next(6) == 0 },
                        4 => Does::Refresh { shadow: 1, from: at, to: at + len },
                        5 if next(4) == 0 => Does::Placed { dst: at, src: next(32) * 64, len },
                        5 => Does::Fill { src: at, len, asked: false, to: true },
                        6 if next(40) == 0 => Does::Run,
                        _ => Does::Copy { dst: at, src: next(32) * 64, len, asked: next(2) == 0 },
                    }
                })
                .collect();
            for stage in [1, 2] {
                for by_order in [false, true] {
                    let (mut a, mut b) = (None, None);
                    let now = plan(&does, stage, by_order, &mut a);
                    let before = plan_before(&does, stage, by_order, &mut b);
                    assert_eq!(now, before, "{does:?} stage {stage} by order {by_order}");
                    assert_eq!(a, b, "{does:?}");
                    kinds[match now { Ok(ref v) if v.is_empty() => 0, Ok(_) => 1, Err(_) => 2 }] += 1;
                }
            }
        }
        assert!(kinds.iter().all(|&k| k > 1000), "every answer is seen: {kinds:?}");
    }

    /// trustno1 PR #1279: fills alone keep their order, the limit and the
    /// refusal of one whose memory cannot be given the bytes; a fill behind
    /// a copy at its place is still found in its way with no buffer copy.
    #[test]
    fn fills_alone_and_behind_a_copy_at_its_place() {
        let does = [fill(100, 64, true), fill(200, 64, false), fill(300, 64, true)];
        assert_eq!(plan(&does, 2, true, &mut None), Ok(vec![(0, 0), (2, 0)]));
        assert!(plan(&[fill(100, 64, true), stuck(200, 64)], 2, true, &mut None).is_ok());
        assert!(plan(&[Does::Fill { src: 100, len: 64, asked: true, to: false }], 2, true, &mut None).is_err());
        let too_many: Vec<Does> = (0..=MOST).map(|i| fill(i * 64, 64, true)).collect();
        assert!(plan(&too_many, 2, true, &mut None).is_err());
        let does = [Does::Placed { dst: 1000, src: 2000, len: 128 }, fill(1050, 64, true)];
        let mut behind = None;
        assert_eq!(plan(&does, 2, true, &mut behind), Err(BEHIND_PLACED));
        assert_eq!(behind, Some((0, 1)));
    }

    /// trustno1 PR #1298: fills alone are given places so that each holds
    /// the host copy's bytes from where it reads, a constant view's on 256
    /// bytes; those of one copy close together are read in one, a gap taken
    /// in only over pages known mapped, the same place given once.
    #[test]
    fn fills_alone_read_in_runs_and_each_finds_its_bytes() {
        let mut room_a = [0u8; 16];
        let (a, b) = (
            Shadow::unbacked(0x10000, room_a.as_mut_ptr(), 0x10000, false),
            Shadow::unbacked(0x40000, room_a.as_mut_ptr(), 0x10000, false),
        );
        let op = |shadow: &Arc<Shadow>, from: usize, len: usize| Op {
            from: (shadow.clone(), from),
            len,
            at: u64::MAX,
            level: 0,
            to: To::Slot(1, 0),
        };
        let mut ops = vec![
            op(&a, 0x10000, 64),
            op(&a, 0x10100, 64),
            op(&a, 0x10100, 64),
            op(&a, 0x10123, 8),
            op(&a, 0x10123, 8),
            op(&a, 0x18000, 256),
            op(&b, 0x40000, 64),
            // Past a gap over a page not known mapped: on its own.
            op(&a, 0x11100, 64),
        ];
        let room: HashMap<usize, ()> = [(0x10, ())].into_iter().collect();
        let mut end = 512;
        let reads = joined_reads(&mut ops, &room, &mut end, false).expect("room enough");
        assert_eq!(reads.len(), 5, "{:?}", reads.iter().map(|r| (r.1, r.2, r.3)).collect::<Vec<_>>());
        for op in &ops {
            assert!(op.at >= 512 && op.at != u64::MAX);
            if op.from.1 % 256 == 0 {
                assert_eq!(op.at % 256, 0, "a constant view's place");
            }
            let holds = reads.iter().any(|(s, offset, at, len)| {
                Arc::ptr_eq(s, &op.from.0)
                    && *at <= op.at
                    && op.at + op.len as u64 <= at + len
                    && offset + (op.at - at) == op.from.0.offset(op.from.1 as u64)
            });
            assert!(holds, "the place of {:#x} holds its bytes", op.from.1);
        }
        assert_eq!(ops[1].at, ops[2].at);
        assert_eq!(ops[3].at, ops[4].at);
        assert_eq!(ops[1].at, ops[0].at + 0x100, "read with the one before it");
        // Too much for the buffer between: refused.
        let mut end = BETWEEN - 32;
        assert!(joined_reads(&mut ops, &room, &mut end, false).is_err());
    }

    /// VIctory-NVIDIA PR #1449 (13899f30): the title's ring of constant
    /// buffers off 256 bytes from a base of its own is one copy with
    /// `VICTORY_CARD_STEPS_ALIGN`, a copy for each without; every place still
    /// holds its bytes and lies on 256 bytes, places of another kind (other
    /// low eight bits) are runs of their own, and a run stops at the most.
    #[test]
    fn fills_off_256_bytes_of_one_ring_are_read_in_one_copy() {
        let mut room_a = [0u8; 16];
        let a = Shadow::unbacked(0x100000, room_a.as_mut_ptr(), 0x800000, false);
        let op = |from: usize, len: usize| Op { from: (a.clone(), from), len, at: u64::MAX, level: 0, to: To::Slot(1, 0) };
        let room: HashMap<usize, ()> = (0x100..0x900).map(|p| (p, ())).collect();
        let right = |ops: &[Op], reads: &[(Arc<Shadow>, u64, u64, u64)]| {
            for op in ops {
                assert_eq!(op.at % 256, 0, "a constant view's place, of {:#x}", op.from.1);
                let holds = reads.iter().any(|(_, offset, at, len)| {
                    *at <= op.at && op.at + op.len as u64 <= at + len && offset + (op.at - at) == a.offset(op.from.1 as u64)
                });
                assert!(holds, "the place of {:#x} holds its bytes", op.from.1);
            }
        };
        let ring = || -> Vec<Op> { (0..40).map(|n| op(0x101010 + n * 0x300, 0x290)).collect() };
        let (mut joined, mut apart) = (ring(), ring());
        let reads = joined_reads(&mut joined, &room, &mut 0, true).expect("room enough");
        assert_eq!(reads.len(), 1);
        right(&joined, &reads);
        let reads = joined_reads(&mut apart, &room, &mut 0, false).expect("room enough");
        assert_eq!(reads.len(), 40);
        right(&apart, &reads);
        // Two rings between one another, and places on 256 bytes: a run each.
        let mut mixed: Vec<Op> = (0..8)
            .flat_map(|n| [op(0x101010 + n * 0x300, 0x100), op(0x101120 + n * 0x300, 0x100), op(0x101200 + n * 0x300, 0x100)])
            .collect();
        let reads = joined_reads(&mut mixed, &room, &mut 0, true).expect("room enough");
        assert_eq!(reads.len(), 3, "{:?}", reads.iter().map(|r| (r.1, r.2, r.3)).collect::<Vec<_>>());
        right(&mixed, &reads);
        // A gap over a page not known mapped is not copied over.
        let mut far = vec![op(0x101010, 0x100), op(0x101310, 0x100)];
        let few: HashMap<usize, ()> = HashMap::default();
        assert_eq!(joined_reads(&mut far, &few, &mut 0, true).expect("room enough").len(), 2);
        // A run stops at the most.
        let mut long: Vec<Op> = (0..400).map(|n| op(0x101010 + n * 0x300, 0x290)).collect();
        let reads = joined_reads(&mut long, &room, &mut 0, true).expect("room enough");
        assert!(reads.len() > 1 && reads.iter().all(|r| r.3 as usize <= SPAN_MOST));
        right(&long, &reads);
        // What joining takes past the buffer between fits laid out the old
        // way (the caller lays it out again): small places 2 KiB apart.
        let sparse = || -> Vec<Op> { (0..2200).map(|n| op(0x101010 + n * 0x800, 16)).collect() };
        assert!(joined_reads(&mut sparse(), &room, &mut 0, true).is_err());
        let mut old = sparse();
        let reads = joined_reads(&mut old, &room, &mut 0, false).expect("room enough");
        right(&old, &reads);
    }

    /// With `VICTORY_PLACED_FILLS`: (what is done in front, fills served by a
    /// copy at its place), or why not.
    fn serving(does: &[Does]) -> Result<(Vec<(usize, u32)>, Vec<(usize, usize)>), &'static str> {
        let mut served = Vec::new();
        plan_with(does, 2, true, true, &mut None, &mut served).map(|chosen| (chosen, served))
    }

    /// trustno1 PR #740: a fill behind a copy at its place that reads only
    /// what the copy writes is given the copy's bytes and stands in nobody's
    /// way; anything else behind the copy that touches its bytes refuses as
    /// before.
    #[test]
    fn fills_behind_a_copy_at_its_place_are_shown_its_bytes() {
        let placed = Does::Placed { dst: 2000, src: 3000, len: 64 };
        // Inside it, at its ends, and twice.
        assert_eq!(serving(&[placed, fill(2032, 32, true)]), Ok((vec![], vec![(1, 0)])));
        assert_eq!(serving(&[placed, fill(2000, 64, true), fill(2000, 8, true)]), Ok((vec![], vec![(1, 0), (2, 0)])));
        // Beside it, the others are still done in front; ahead of it, it
        // reads what was there before.
        assert_eq!(serving(&[placed, fill(2000, 8, true), fill(5000, 8, true)]), Ok((vec![(2, 0)], vec![(1, 0)])));
        assert_eq!(serving(&[fill(2000, 8, true), placed]), Ok((vec![(0, 0)], vec![])));
        // Without the switch, refused as before.
        assert_eq!(plan(&[placed, fill(2032, 32, true)], 2, true, &mut None), Err(BEHIND_PLACED));
        // Past its end: part of it is not the copy's.
        assert_eq!(serving(&[placed, fill(2032, 64, true)]), Err(BEHIND_PLACED));
        // A later copy at its place over part of it decides, and does not
        // hold all of it.
        let over = Does::Placed { dst: 2040, src: 4000, len: 8 };
        assert_eq!(serving(&[placed, over, fill(2000, 64, true)]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, over, fill(2040, 8, true)]), Ok((vec![], vec![(2, 1)])));
        // Something behind it reads its bytes on the CPU: title memory, where
        // they are only once the flights have landed.
        assert_eq!(serving(&[placed, fill(2000, 8, true), Does::Read { from: 2010, to: 2012, asked: false }]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, fill(2000, 8, true), fill(2050, 4, false)]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, fill(2000, 8, true), Does::Placed { dst: 6000, src: 2010, len: 8 }]), Err(BEHIND_PLACED));
        // A copy behind it in its way still refuses.
        assert_eq!(serving(&[placed, fill(2000, 8, true), copy(2000, 5000, 8, true)]), Err(BEHIND_PLACED));
    }

    /// trustno1 PR #1279: `holder` over writers in order of where they
    /// begin finds what a look at every one found.
    #[test]
    fn the_holder_among_writers_in_order_finds_what_a_walk_found() {
        let w = |from: usize, to: usize| Writer { shadow: None, from, to, copy: false };
        let mut writers = vec![w(500, 600), w(100, 200), w(150, 400), w(900, 901)];
        writers.sort_unstable_by_key(|w| w.from);
        for (from, to) in [(0, 100), (0, 101), (199, 300), (400, 500), (600, 900), (899, 901), (901, 2000)] {
            let walk = writers.iter().any(|x| meet((x.from, x.to), (from, to)));
            let found = holder(&writers, from, to).err() == Some("a read-back or a value behind a flight is written there");
            assert_eq!(found, walk, "{from}..{to}");
        }
    }

    fn copy(dst: usize, src: usize, len: usize, asked: bool) -> Does {
        Does::Copy { dst, src, len, asked }
    }

    fn fill(src: usize, len: usize, asked: bool) -> Does {
        Does::Fill { src, len, asked, to: true }
    }

    fn stuck(src: usize, len: usize) -> Does {
        Does::Fill { src, len, asked: false, to: false }
    }

    /// What is done on the card, as (place, level), in stage 2.
    fn planned(does: &[Does]) -> Vec<(usize, u32)> {
        plan(does, 2, true, &mut None).unwrap()
    }

    /// Only what is asked for is taken, all of it, and a step that stands
    /// in none of their ways stays where it is.
    #[test]
    fn steps_apart_from_one_another_are_taken() {
        let does = [
            copy(1000, 5000, 100, false),
            fill(2000, 64, true),
            Does::Refresh { shadow: 1, from: 0, to: 9000 },
            copy(3000, 6000, 100, true),
            fill(1000, 64, false),
            Does::Read { from: 3100, to: 4000, asked: false },
            stuck(3100, 5),
        ];
        assert_eq!(planned(&does), [(1, 0), (3, 0)]);
        // Two fills of the same bytes.
        assert_eq!(plan(&[fill(0, 64, true), fill(32, 64, true)], 1, true, &mut None), Ok(vec![(0, 0), (1, 0)]));
        assert_eq!(plan(&[fill(0, 64, false)], 1, true, &mut None), Ok(vec![]));
        // Ends that touch are apart.
        let does = [
            copy(1000, 5000, 100, true),
            copy(900, 9000, 100, false),
            copy(1100, 9000, 5, false),
            copy(4900, 9000, 100, false),
        ];
        assert_eq!(planned(&does), [(0, 0)]);
    }

    /// What depends on a taken step, or it on it, is taken too, on the level
    /// the order of the steps asks for.
    #[test]
    fn steps_that_depend_on_one_another_are_taken_in_order() {
        let taken = copy(1000, 5000, 100, true);
        // Reads what it writes, behind and ahead of it.
        assert_eq!(planned(&[taken, fill(1099, 64, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[fill(1099, 64, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(7000, 1050, 10, false)]), [(0, 0), (1, 1)]);
        // Writes what it reads, and what it writes.
        assert_eq!(planned(&[copy(5099, 9000, 1, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(5099, 9000, 1, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(999, 9000, 2, false)]), [(0, 0), (1, 1)]);
        // The same list twice.
        assert_eq!(planned(&[taken, taken]), [(0, 0), (1, 1)]);
        // A chain, with steps apart from it in between, and two fills of one
        // copy on one level.
        let does = [
            copy(8000, 7000, 50, false),
            taken,
            copy(2000, 1010, 20, false),
            fill(90_000, 10, false),
            fill(2000, 20, false),
            fill(2010, 20, true),
            copy(1000, 2005, 5, false),
            fill(1000, 100, false),
        ];
        assert_eq!(planned(&does), [(1, 0), (2, 1), (4, 2), (5, 2), (6, 2), (7, 3)]);
        // A fill is in nobody's way.
        assert_eq!(planned(&[taken, fill(5000, 100, false)]), [(0, 0)]);
        // A copy ahead that a taken one only shares its source with.
        assert_eq!(planned(&[copy(7000, 5000, 10, false), taken]), [(1, 0)]);
    }

    /// A copy at its place in a list is in the way of what reads or writes its
    /// bytes behind it, not of what did ahead of it.
    #[test]
    fn copies_at_their_place_stand_in_the_way_of_what_is_behind_them() {
        let placed = Does::Placed { dst: 2000, src: 3000, len: 64 };
        let behind = |does: &[Does]| {
            let mut found = None;
            let refused = plan(does, 2, true, &mut found);
            assert!(refused.is_ok() || found.is_some() && refused == Err(BEHIND_PLACED));
            assert_eq!(plan(does, 2, false, &mut None).is_err(), does.len() > 1 && !matches!(does, [_, Does::Fill { src: 5000, .. }]));
            found
        };
        assert_eq!(behind(&[fill(2032, 64, true), placed]), None);
        assert_eq!(behind(&[placed, fill(2032, 64, true)]), Some((0, 1)));
        assert_eq!(behind(&[placed, fill(5000, 64, true)]), None);
        assert_eq!(behind(&[fill(2000, 8, true), placed, fill(2000, 8, true)]), Some((1, 2)));
        // One that writes what it copies from, and one that writes over it.
        assert_eq!(behind(&[copy(3000, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(3000, 5000, 8, true)]), Some((0, 1)));
        assert_eq!(behind(&[copy(2060, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(2060, 5000, 8, true)]), Some((0, 1)));
    }

    /// Whatever the steps, done level by level (in a level every read
    /// before every write) they read and leave what they read and leave one
    /// after the other, the CPU's steps ahead of all of them.
    #[test]
    fn levels_do_what_the_order_does() {
        let mut seed = 12345u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        let (mut done, mut refused) = (0, 0);
        for _ in 0..4000 {
            let does: Vec<Does> = (0..2 + random(9))
                .map(|_| {
                    let (at, other, len) = (random(60) as usize, random(60) as usize, 1 + random(8) as usize);
                    let asked = random(4) == 0;
                    match random(8) {
                        0..4 => copy(at, other, len, asked),
                        4..6 => fill(at, len, asked),
                        6 => stuck(at, len),
                        _ => Does::Read { from: at, to: at + len, asked: false },
                    }
                })
                .collect();
            let Ok(chosen) = plan(&does, 2, true, &mut None) else {
                refused += 1;
                continue;
            };
            done += 1;
            let start: Vec<u32> = (0..80).collect();
            // One after the other: what each reads, and what is left.
            let mut memory = start.clone();
            let mut wanted = Vec::new();
            for d in &does {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                wanted.push(memory[from..to].to_vec());
                if let Does::Copy { dst, src, len, .. } = *d {
                    memory.copy_within(src..src + len, dst);
                }
            }
            // The CPU's, then the card's.
            let mut cpu = start.clone();
            let taken = |i: usize| chosen.iter().any(|c| c.0 == i);
            for (i, d) in does.iter().enumerate().filter(|&(i, _)| !taken(i)) {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                assert_eq!(cpu[from..to], wanted[i][..], "step {i} of {does:?}");
                if let Does::Copy { dst, src, len, .. } = *d {
                    cpu.copy_within(src..src + len, dst);
                }
            }
            let mut card = cpu.clone();
            for level in 0..=chosen.iter().map(|c| c.1).max().unwrap_or(0) {
                let of: Vec<usize> = chosen.iter().filter(|c| c.1 == level).map(|c| c.0).collect();
                let before = card.clone();
                for i in of {
                    let ((from, to), (dst, _)) = reads_writes(&does[i]).unwrap();
                    assert_eq!(before[from..to], wanted[i][..], "step {i} of {does:?}: {chosen:?}");
                    if matches!(does[i], Does::Copy { .. }) {
                        card[dst..dst + to - from].copy_from_slice(&before[from..to]);
                    }
                }
            }
            assert_eq!(card, memory, "{does:?}: {chosen:?}");
        }
        assert!(done > 500 && refused > 100, "{done} {refused}");
    }

    /// What cannot be done on the card refuses the lot, where it stands in
    /// the way.
    #[test]
    fn a_fill_behind_a_copy_at_its_place_reads_where_the_copy_does() {
        let fill = |src| Does::Fill { src, len: 0x100, asked: true, to: true };
        let mut does = vec![
            fill(0x1000),
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
            fill(0x1180),
        ];
        // Ahead of the copy: as it was. Behind it and inside: from the source. Partly outside: as it was.
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[0], Does::Fill { src: 0x1000, .. }));
        assert!(matches!(does[2], Does::Fill { src: 0x9080, .. }));
        assert!(matches!(does[3], Does::Fill { src: 0x1180, .. }));
        // The one partly outside is still in the copy's way; without it nothing is.
        assert_eq!(plan(&does, 2, true, &mut None), Err(BEHIND_PLACED));
        does.pop();
        assert!(plan(&does, 2, true, &mut None).is_ok());
        // A buffer copy between them that writes what the fill reads: left alone.
        let mut does = vec![
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            Does::Copy { dst: 0x1040, src: 0x5000, len: 0x80, asked: false },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 0);
        // Nothing in the air writes any of it: the CPU's fill is right.
        let mut does = vec![Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 }, Does::Fill { src: 0x1080, len: 0x100, asked: false, to: true }];
        assert_eq!(read_behind_placed(&mut does, &[(0x4000, 0x5000)]), 0);
        // Two copies in a row: the bytes are followed back through both.
        let mut does = vec![
            Does::Placed { dst: 0x9000, src: 0x7000, len: 0x200 },
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[2], Does::Fill { src: 0x7080, .. }));
    }

    #[test]
    fn steps_in_the_way_are_refused() {
        let taken = copy(1000, 5000, 100, true);
        assert!(plan(&[taken, Does::Run], 2, true, &mut None).is_err());
        // A texture that itself waits for flights; a fill that cannot be
        // taken but waits.
        assert!(plan(&[taken, Does::Read { from: 1, to: 2, asked: true }], 2, true, &mut None).is_err());
        assert!(plan(&[Does::Fill { src: 1, len: 1, asked: true, to: false }], 2, true, &mut None).is_err());
        // Reads on the CPU of what it writes: behind it, not ahead of it.
        for read in [Does::Read { from: 900, to: 1001, asked: false }, stuck(1050, 3)] {
            assert!(plan(&[taken, read], 2, true, &mut None).is_err(), "{read:?} behind");
            assert_eq!(planned(&[read, taken]), [(1, 0)], "{read:?} ahead");
        }
        // Also of what is taken along.
        assert!(plan(&[taken, copy(3000, 1000, 10, false), stuck(3005, 1)], 2, true, &mut None).is_err());
        // Into itself, and copies without stage 2.
        assert!(plan(&[copy(1000, 1050, 100, true)], 2, true, &mut None).is_err());
        assert!(plan(&[taken], 1, true, &mut None).is_err());
        assert!(plan(&[fill(1000, 4, true), copy(1000, 5000, 100, false)], 1, true, &mut None).is_err());
    }

    #[test]
    fn a_refresh_of_another_host_copy_is_seen() {
        let refreshes = [(7, 100, 200)];
        assert!(!elsewhere(refreshes, 7, 100, 200));
        assert!(elsewhere(refreshes, 8, 199, 300));
        assert!(!elsewhere(refreshes, 8, 200, 300));
    }

    /// A value written behind a flight, or a read-back, is in no host copy
    /// before it lands.
    #[test]
    fn what_no_host_copy_holds_is_refused() {
        let writers = [Writer { shadow: None, from: 100, to: 108, copy: false }];
        assert!(holder(&writers, 104, 120).is_err());
    }

    /// Reads are all before writes, between two buffers and within one, and
    /// the buffers are usable in the lists that follow in the same call.
    #[test]
    fn the_card_copies_what_is_recorded() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let (a, a_data) = host.shared_buffer(1 << 16).unwrap();
        let (b, b_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: mappings of 64 KiB.
        let (a_bytes, b_bytes) =
            unsafe { (std::slice::from_raw_parts_mut(a_data, 1 << 16), std::slice::from_raw_parts_mut(b_data, 1 << 16)) };
        for (i, (x, y)) in a_bytes.iter_mut().zip(b_bytes.iter_mut()).enumerate() {
            (*x, *y) = (i as u8 ^ (i >> 8) as u8, 0xee);
        }
        let was = a_bytes.to_vec();
        let own = host.own_list().unwrap();
        // Within `a` (there and back), from `a` to `b`, and a read alone.
        record(
            true,
            &own.list.list,
            &own.between,
            &[(&a, 33, 0, 100), (&a, 2000, 256, 100), (&a, 5001, 512, 7), (&a, 9, 1024, 4)],
            &[(&a, 2000, 0, 100), (&a, 33, 256, 100), (&b, 77, 512, 7)],
        );
        // A level behind it, of what it wrote.
        record(false, &own.list.list, &own.between, &[(&b, 77, 2048, 7)], &[(&b, 1077, 2048, 7)]);
        own.list.close();
        // A list behind it that uses the buffers in other ways.
        let next = host.new_list().unwrap();
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: an open list; live buffers.
        unsafe {
            next.list.CopyBufferRegion(&out, 0, &own.between, 1024, 4);
            next.list.CopyBufferRegion(&b, 4096, &a, 33, 100);
        }
        next.close();
        host.execute(&[&own.list, &next]);
        // With the debug layer (`VICTORY_D3D12_DEBUG=1`, diagnostics).
        assert_eq!(host.log_messages(), None);
        assert_eq!(a_bytes[2000..2100], was[33..133]);
        assert_eq!(a_bytes[33..133], was[2000..2100]);
        assert_eq!(b_bytes[77..84], was[5001..5008]);
        assert_eq!(b_bytes[1077..1084], was[5001..5008]);
        assert_eq!(b_bytes[4096..4196], was[2000..2100]);
        // SAFETY: a mapping of 64 KiB.
        assert_eq!(unsafe { std::slice::from_raw_parts(out_data, 4) }, &was[9..13]);
        assert!(b_bytes[..77].iter().all(|&x| x == 0xee));
        a_bytes[2000..2100].copy_from_slice(&was[2000..2100]);
        a_bytes[33..133].copy_from_slice(&was[33..133]);
        assert_eq!(a_bytes, &was[..]);
        // As the landing does: its next use records anew.
        POOL.lock().unwrap().push(own);
        let own = host.own_list().unwrap();
        own.list.close();
    }

    /// VIctory-NVIDIA PR #1757: a submission that refreshes another host copy
    /// of what a copy done on the card wrote is stopped by it, or with
    /// `VICTORY_CARD_FORWARD` is given the copy's bytes there on the card: the
    /// part of the copy the refresh and the other host copy both hold. Not
    /// when the other host copy lives in the card's memory, and never for a
    /// refresh of the host copy the copy wrote.
    #[test]
    fn a_copy_on_the_card_is_brought_into_the_host_copy_a_submission_refreshes() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let mut room = [0u8; 16];
        let data = room.as_mut_ptr();
        let copy_of = |start: u64, card: bool| Shadow::unbacked(start, data, 0x10000, card);
        let (a, b, on_card) = (copy_of(0x7f10_0001_0000, false), copy_of(0x7f10_0001_8000, false), copy_of(0x7f10_0001_8000, true));
        let at = |o: usize| 0x7f10_0001_0000 + o;
        let copies = [Writer { shadow: Some(a.clone()), from: at(0x7000), to: at(0x9000), copy: true }];
        let list = host.new_list().unwrap();
        let with = |steps: Vec<Step>, forward: bool| {
            *list.deferred() = Default::default();
            list.deferred().copies.extend(steps);
            let mut forwards = Vec::new();
            let why = copied_reads(&copies, &[&list], forward.then_some(&mut forwards));
            assert_eq!(copied_read(&copies, &[&list]), copied_reads(&copies, &[&list], None).is_some());
            (why, forwards)
        };
        // The copy's own host copy, and a refresh beside the copy: nothing in the way.
        assert!(with(vec![Step::Refresh(a.clone(), at(0x7000), 0x2000)], false).0.is_none());
        assert!(with(vec![Step::Refresh(b.clone(), at(0xa000), 0x1000)], false).0.is_none());
        // Another host copy over part of it: stopped, or brought over.
        let other = || vec![Step::Refresh(b.clone(), at(0x6000), 0x4000)];
        assert_eq!(with(other(), false).0, Some(REFRESHED));
        let (why, forwards) = with(other(), true);
        assert_eq!(why, None);
        assert_eq!(forwards.len(), 1);
        let f = &forwards[0];
        assert!(Arc::ptr_eq(&f.from, &a) && Arc::ptr_eq(&f.to, &b));
        assert_eq!((f.at, f.end), (at(0x8000), at(0x9000)), "what the copy, the refresh and the other host copy all hold");
        // One in the card's memory is not given bytes this way.
        assert_eq!(with(vec![Step::Refresh(on_card.clone(), at(0x8000), 0x100)], true).0, Some(REFRESHED));
        *list.deferred() = Default::default();
        list.close();
        list.reset();
    }

    /// The whole way, in a process of its own with the relay on:
    /// `VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 cargo test -p victory-gpu --lib
    /// card_steps -- --ignored --test-threads=1`. A flight's list writes
    /// part of what the next submission's copy reads, the title wrote the
    /// rest; the copy is done on the card behind the flight, and a second
    /// one reads what the first wrote. Title memory ends as on the CPU.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 and a process of its own"]
    fn a_copy_behind_a_flight_reads_what_the_flight_wrote() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 4 << 20;
        // Without it (`TEST_UNWATCHED=1`) the title's bytes cannot be put in
        // under a flight's writes: the flights that declared them are waited
        // for.
        let write_watch = if std::env::var_os("TEST_UNWATCHED").is_some() { 0 } else { 0x20_0000 };
        let Some(host) = host() else {
            return;
        };
        assert!(relay_exact() && stage() == 2, "set VICTORY_RELAY=2 VICTORY_CARD_STEPS=2");
        // Two title buffers: in the first a copy within it, from it into the
        // second, and back.
        let (title, start) = {
            // SAFETY: memory of our own, never freed.
            let base = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | write_watch, PAGE_READWRITE) }.cast::<u8>();
            assert!(!base.is_null());
            // SAFETY: `LEN` bytes just committed.
            (unsafe { std::slice::from_raw_parts_mut(base, LEN) }, base as usize)
        };
        const HALF: usize = LEN / 2;
        crate::shadow::register(0x1111, start as u64, HALF as u64);
        crate::shadow::register(0x2222, (start + HALF) as u64, HALF as u64);
        let first = crate::shadow::find(start as u64, 64).unwrap();
        let (slow_from, slow_to) = (host.uav_buffer(64 << 20).unwrap(), host.uav_buffer(64 << 20).unwrap());
        let before = DONE[1].load(Ordering::Relaxed);
        let mut lists = Vec::new();
        for round in 0..8usize {
            // The title writes; then a "shader" of a flight writes 300 bytes
            // of what the copy reads, behind some work.
            let seed = |i: usize| (i * 7 + round * 13 + i / 251) as u8;
            for (i, b) in title[4000..6000].iter_mut().enumerate() {
                *b = seed(i);
            }
            let (upload, data) = host.upload_buffer(4096).unwrap();
            for i in 0..300 {
                // SAFETY: inside the mapping.
                unsafe { data.add(i).write(0x80 | (round * 31 + i) as u8) };
            }
            let a = host.new_list().unwrap();
            first.refresh(&a, start as u64, HALF as u64);
            first.gpu_writes(&a, start as u64, HALF as u64);
            // SAFETY: an open list; live buffers.
            unsafe {
                for _ in 0..24 {
                    a.list.CopyBufferRegion(&slow_to, 0, &slow_from, 0, 64 << 20);
                }
                a.list.CopyBufferRegion(&first.buffer, 4500, &upload, 0, 300);
                a.list
                    .ResourceBarrier(&[transition(&first.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
            a.close();
            host.execute_own(&a);
            // With the flight in the air, beside what it writes.
            for (i, b) in title[5300..5400].iter_mut().enumerate() {
                *b = seed(1300 + i) ^ 0x5c;
            }
            // Thousands of runs of bytes of its own.
            for b in title[1_700_000..1_708_000].iter_mut().step_by(2) {
                *b = 1 + round as u8;
            }
            // Into the second buffer, and within the first.
            let b = host.new_list().unwrap();
            b.defer_copy((start + HALF + 100) as *mut u8, (start + 4001) as *const u8, 1500);
            b.defer_copy((start + 900_001) as *mut u8, (start + 4400) as *const u8, 777);
            b.defer_copy((start + HALF + 10_000) as *mut u8, (start + 1_700_000) as *const u8, 8000);
            // What depends on them: a copy of the first copy, upload memory
            // filled from that, and the first one's bytes copied over.
            b.defer_copy((start + 1_500_000) as *mut u8, (start + HALF + 600) as *const u8, 700);
            let (staging, staged) = b.upload(host, 4096).unwrap();
            b.defer_fill_buffer(&staging, staged, (start + 1_500_100) as *const u8, 500);
            b.defer_copy((start + HALF + 300) as *mut u8, (start + 8000) as *const u8, 64);
            b.close();
            host.execute_own(&b);
            // What the first wrote, read by the next submission.
            let c = host.new_list().unwrap();
            c.defer_copy((start + 1_200_000) as *mut u8, (start + HALF + 100) as *const u8, 1500);
            c.close();
            let number = host.execute_own(&c);
            settle_now(WHY_SYNC);
            assert!(FINISHED.load(Ordering::Acquire) >= number);
            let wanted: Vec<u8> = (0..2000)
                .map(|i| match i {
                    500..800 => 0x80 | (round * 31 + i - 500) as u8,
                    1300..1400 => seed(i) ^ 0x5c,
                    _ => seed(i),
                })
                .collect();
            assert!(title[4000..6000] == wanted[..], "what the flight wrote, round {round}");
            // (The copy over the first one's bytes came last.)
            let mut over = wanted[1..1501].to_vec();
            over[200..264].fill(0);
            assert!(title[HALF + 100..HALF + 1600] == over[..], "the copy to the other buffer, round {round}");
            assert!(title[1_500_000..1_500_700] == wanted[501..1201], "the copy behind a copy, round {round}");
            // SAFETY: the mapping, which the flight wrote and has landed.
            let staged = unsafe { std::slice::from_raw_parts(staged, 500) };
            assert!(staged == &wanted[601..1101], "the fill behind it, round {round}");
            assert!(title[900_001..900_778] == wanted[400..1177], "the copy within the buffer, round {round}");
            assert!(title[1_200_000..1_201_500] == over[..], "the copy of the copy, round {round}");
            assert!(title[HALF..HALF + 100].iter().all(|&x| x == 0));
            assert!(title[HALF + 1600..HALF + 10_000].iter().all(|&x| x == 0));
            assert!(title[HALF + 18_000..].iter().all(|&x| x == 0));
            let runs = &title[HALF + 10_000..HALF + 18_000];
            assert!(runs.chunks(2).all(|b| b == [1 + round as u8, 0]), "the runs, round {round}");
            a.keep(&upload);
            lists.extend([a, b, c]);
        }
        assert_eq!(host.log_messages(), None);
        let done = DONE[1].load(Ordering::Relaxed) - before;
        eprintln!("{done} of 48 copies were done on the card, {} submissions waited", DONE[3].load(Ordering::Relaxed));
        eprintln!("settles for title memory under shader writes: {}", LATE_STATS[WHY_STALE].load(Ordering::Relaxed));
        assert!(done >= 20, "only {done} copies were done on the card");
    }
}
