//! Breadcrumbs of our own (`VICTORY_CRUMBS=1`, diagnostics builds): which
//! command of which host list the card stopped in.
//!
//! On the RTX 5090 (driver 620.73.04, native vkd3d-proton) a shader's page
//! fault stops the card's channel and nothing more: the host fence never
//! moves again, vkd3d-proton waits for it without end and never calls the
//! device removed, and device-removed data (DRED) is not kept by vkd3d-proton
//! at all. Runs `victory-world-{AWHftC,zrA8HJ,ac4TN0,xLJMAN}` ended so, and
//! their reports could only name the 13 pipelines of the four lists of the
//! submission that did not finish.
//!
//! So every host list writes two words of its own in one read-back buffer
//! the CPU keeps mapped, at each of its points: its start, before each
//! noted command (`HostList::note_op`: every draw, dispatch, copy and
//! resolve of the title), where its closing commands begin, and its end.
//! One word is written when the card's command processor reaches the point
//! (`D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN`, top of pipe), the other
//! when everything recorded before the point has finished
//! (`MARKER_OUT`, bottom of pipe). On vkd3d-proton both are
//! `vkCmdWriteBufferMarkerAMD`, which the NVIDIA driver has and which does
//! not end a render pass. A probe on this card (a dispatch reading freed
//! memory between two pairs of such markers, 2026-11-27) read the
//! bottom-of-pipe word at the marker just before the faulting dispatch and
//! the top-of-pipe word one past it, from the CPU, with the channel stopped
//! and no device loss reported: the command that faulted is the one after
//! the point the bottom-of-pipe word names.
//!
//! A word is `(recording << 20) | point`, the recording being the list's
//! count of resets (12 bits, never 0): a word left from an earlier run of
//! the same list is told apart from this one's.
//!
//! Around those (probes of play run 10, `victory-world-QKnxza`, whose card
//! stopped between one list's end and the next one's start):
//!
//! - Each list's prelude (`HostList::prelude`) has a pair of words of its
//!   own, written at its first and its last command: the report names, for
//!   the list the card did not get into, which of three stretches it
//!   stopped in ([`stretch`]): before the prelude, in it, or after it.
//! - [`mark`] writes a spare word first (top of pipe, one entry): vkd3d-proton
//!   then emits the image copies it holds back in a batch before the real
//!   pair, so a copy recorded before a point is before it on the card too.
//! - [`Book`]: what a list did around its noted commands (clears, its
//!   closing work, its prelude, its indirect arguments), kept cheaply and
//!   written to a file only on a stall ([`dump_text`], [`write_dump`]).
//! - [`made_texture`]: a line per host texture and twin made, with its size,
//!   format and the time on vkd3d-proton's clock, for its NEAR-FAULT lines.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

/// Lists with a pair of words; a list made past them shares a pair with an
/// earlier one (the report says when the recordings disagree). Preludes
/// have pairs of their own among them.
const SLOTS: u32 = 16384;

/// Bits of a word's point; the rest is the recording.
const POINT_BITS: u32 = 20;
const POINT_MASK: u32 = (1 << POINT_BITS) - 1;
const RECORDING_MASK: u32 = (1 << (32 - POINT_BITS)) - 1;

/// A prelude's points: its first command and its last.
pub(crate) const PRELUDE_START: u32 = 0;
pub(crate) const PRELUDE_END: u32 = 1;

/// Whether breadcrumbs are on: `VICTORY_CRUMBS=1` in a diagnostics build.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var_os("VICTORY_CRUMBS").is_some_and(|v| v != "0");
        let on = cfg!(feature = "diagnostics") && asked;
        if on {
            tracing::info!(
                "breadcrumbs on (VICTORY_CRUMBS): each host list writes where the card is in it, read when a wait for the card does not end"
            );
        } else if asked {
            tracing::warn!("VICTORY_CRUMBS is set, but this build has no diagnostics: no breadcrumbs");
        }
        on
    }) || (cfg!(feature = "diagnostics") && FORCED.load(Ordering::Relaxed))
}

/// Tests turn breadcrumbs on without the environment.
static FORCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(all(test, feature = "diagnostics"))]
pub(crate) fn force_on() {
    FORCED.store(true, Ordering::Relaxed);
}

/// The read-back buffer and where the CPU sees it.
struct Words {
    /// Kept alive (and mapped) for the run.
    _buffer: ID3D12Resource,
    va: u64,
    mapped: usize,
}

// SAFETY: a free-threaded D3D12 object and the address of its mapping,
// which lives as long as the buffer (never unmapped).
unsafe impl Send for Words {}
unsafe impl Sync for Words {}

fn words() -> Option<&'static Words> {
    static WORDS: OnceLock<Option<Words>> = OnceLock::new();
    WORDS
        .get_or_init(|| {
            let device = &crate::host::host()?.device;
            let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            // One more pair past the lists': the spare word [`mark`] writes
            // first.
            let bytes = u64::from(SLOTS + 1) * 8;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut buffer: Option<ID3D12Resource> = None;
            let mut mapped = std::ptr::null_mut();
            // SAFETY: plain object creation; a read-back buffer stays
            // mapped for as long as it lives, and the zeroing below is
            // done before any list names it.
            let made = unsafe {
                device
                    .CreateCommittedResource(
                        &readback,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut buffer,
                    )
                    .and_then(|()| {
                        let buffer = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                        buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut mapped))?;
                        std::ptr::write_bytes(mapped.cast::<u8>(), 0, bytes as usize);
                        Ok(buffer.GetGPUVirtualAddress())
                    })
            };
            match made {
                Ok(va) => Some(Words { _buffer: buffer?, va, mapped: mapped as usize }),
                Err(e) => {
                    tracing::warn!(error = %e, "no breadcrumbs: their read-back buffer was not made");
                    None
                }
            }
        })
        .as_ref()
}

/// A list's place in the buffer, for a list being made (`u32::MAX`: none,
/// breadcrumbs being off). Its prelude takes one too.
pub(crate) fn slot() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    if !on() || words().is_none() {
        return u32::MAX;
    }
    NEXT.fetch_add(1, Ordering::Relaxed) % SLOTS
}

/// The recording after `recording` (12 bits, never 0).
pub(crate) fn next_recording(recording: u32) -> u32 {
    match (recording + 1) & RECORDING_MASK {
        0 => 1,
        r => r,
    }
}

pub(crate) fn word(recording: u32, point: u32) -> u32 {
    ((recording & RECORDING_MASK) << POINT_BITS) | point.min(POINT_MASK)
}

/// Records, into the open `list`, the two words of point `point` of
/// recording `recording` at `slot`.
///
/// A spare word goes first, alone and top of pipe: in vkd3d-proton
/// (`d3d12_command_list_WriteBufferImmediate`) a marker outside a render
/// pass is emitted at once and the image copies held back in its batch
/// (`end_transfer_batch`) only after the call's last entry. With the spare
/// write those copies are emitted between it and the real pair, so the
/// pair's words come after them on the card. Inside a render pass nothing
/// is held back (a copy ends the pass first).
pub(crate) fn mark(list: &ID3D12GraphicsCommandList, slot: u32, recording: u32, point: u32) {
    use windows::core::Interface;
    if slot == u32::MAX {
        return;
    }
    let Some(words) = words() else { return };
    let Ok(list2) = list.cast::<ID3D12GraphicsCommandList2>() else {
        return;
    };
    let at = words.va + u64::from(slot) * 8;
    let value = word(recording, point);
    let spare = [D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: words.va + u64::from(SLOTS) * 8, Value: value }];
    let spare_mode = [D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN];
    // Bottom of pipe first: in vkd3d-proton a top-of-pipe write ends a
    // batch of other writes, and nothing here leaves one.
    let parameters = [
        D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at + 4, Value: value },
        D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at, Value: value },
    ];
    let modes = [D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN];
    // SAFETY: an open list; the buffer lives for the run and is only ever
    // in the copy-destination state the writes need.
    unsafe {
        list2.WriteBufferImmediate(1, spare.as_ptr(), Some(spare_mode.as_ptr()));
        list2.WriteBufferImmediate(2, parameters.as_ptr(), Some(modes.as_ptr()));
    }
}

/// The two words at `slot` as the card left them: (reached, finished).
pub(crate) fn read(slot: u32) -> Option<(u32, u32)> {
    if slot == u32::MAX {
        return None;
    }
    let words = words()?;
    let base = (words.mapped + slot as usize * 8) as *const u32;
    // SAFETY: inside the mapped buffer; the card writes it, so each word
    // is read as it is now.
    Some(unsafe { (base.read_volatile(), base.add(1).read_volatile()) })
}

/// Where the card is in one recording of a list with `notes` noted
/// commands, from its words. Points: 0 the list's start, `k + 1` before
/// noted command `k`, `notes + 1` its closing commands, `notes + 2` its end.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Place {
    /// The card has not reached the list's start in this recording.
    NotReached,
    /// The list ran to its end.
    Finished,
    /// The card reached point `reached` of the list; everything before
    /// point `finished` is done (`None`: not even what ran before the list,
    /// its prelude among it).
    Stopped { finished: Option<u32>, reached: u32 },
}

pub(crate) fn place(recording: u32, notes: usize, words: (u32, u32)) -> Place {
    place_at(recording, notes as u32 + 2, words)
}

/// [`place`] for a recording whose last point is `end`.
pub(crate) fn place_at(recording: u32, end: u32, (reached, finished): (u32, u32)) -> Place {
    let ours = |w: u32| (w >> POINT_BITS) == (recording & RECORDING_MASK) && recording != 0;
    if !ours(reached) {
        return Place::NotReached;
    }
    let finished = ours(finished).then_some(finished & POINT_MASK);
    if finished == Some(end) {
        return Place::Finished;
    }
    Place::Stopped { finished, reached: reached & POINT_MASK }
}

/// A list's prelude in the submission the report is about.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Prelude {
    /// Breadcrumbs off for it (no words).
    Unknown,
    /// The list had no prelude in its last submission.
    None,
    /// Where the card is in it (its points [`PRELUDE_START`], [`PRELUDE_END`]).
    At(Place),
}

/// A prelude's place from its recording (0: none recorded for the last
/// submission) and its words.
pub(crate) fn prelude(recording: u32, words: Option<(u32, u32)>) -> Prelude {
    match (recording, words) {
        (_, None) => Prelude::Unknown,
        (0, Some(_)) => Prelude::None,
        (r, Some(w)) => Prelude::At(place_at(r, PRELUDE_END, w)),
    }
}

/// A prelude's place, for a list's line.
pub(crate) fn prelude_text(p: Prelude) -> &'static str {
    match p {
        Prelude::Unknown => "its prelude: no breadcrumbs",
        Prelude::None => "no prelude",
        Prelude::At(Place::NotReached) => "its prelude: not begun",
        Prelude::At(Place::Finished) => "its prelude: finished",
        Prelude::At(Place::Stopped { finished: None, .. }) => {
            "its prelude: reached, but what ran before it has not finished"
        }
        Prelude::At(Place::Stopped { .. }) => "its prelude: STOPPED INSIDE IT",
    }
}

/// The name of point `point` of a list with `notes` noted commands.
fn point_name(point: u32, notes: usize) -> String {
    let n = notes as u32;
    match point {
        0 => "its start".into(),
        p if p <= n => format!("command {}", p - 1),
        p if p == n + 1 => "its closing commands".into(),
        _ => "its end".into(),
    }
}

/// The report of one list: where the card is, and with it stopped inside,
/// the commands that had begun and not finished (the first of them the one
/// that faulted when a page fault stopped the card), with their texts.
pub(crate) fn describe(label: &str, recording: u32, words: Option<(u32, u32)>, notes: &[String]) -> String {
    use std::fmt::Write;
    let Some(words) = words else {
        return format!("{label}: no breadcrumbs");
    };
    match place(recording, notes.len(), words) {
        Place::NotReached => format!(
            "{label} ({} commands): not begun (its words {:#x} {:#x}, recording {recording})",
            notes.len(),
            words.0,
            words.1
        ),
        Place::Finished => format!("{label} ({} commands): finished", notes.len()),
        Place::Stopped { finished, reached } => {
            let mut text = match finished {
                None => format!(
                    "{label} ({} commands): STOPPED BEFORE ITS START IS DONE: the card reached {}, but what ran before the list \
                     (its prelude, or an earlier list) has not finished",
                    notes.len(),
                    point_name(reached, notes.len())
                ),
                Some(f) => format!(
                    "{label} ({} commands): STOPPED: everything before {} finished, the card reached {}",
                    notes.len(),
                    point_name(f, notes.len()),
                    point_name(reached, notes.len())
                ),
            };
            // The unfinished commands: from the first not finished to the
            // last begun, at most 12 of them.
            let first = finished.map_or(0, |f| f.max(1) - 1) as usize;
            let last = (reached as usize).min(notes.len());
            if finished == Some(0) {
                let _ = write!(
                    text,
                    "; the first unfinished is the list's own work before its first noted command, or that command"
                );
            }
            if finished.is_some_and(|f| f as usize == notes.len() + 1) {
                let _ = write!(
                    text,
                    "; every noted command finished by this queue's bottom-of-pipe word: the stop is in its closing commands \
                     (texture copies back, depth twins, the indirect clamp's ends), or in card work no word of ours covers, \
                     which a fault there stops as well: lists of ours sent on their own (the sends to copies in the card's \
                     memory and their hash passes, the compare after the lists, the card's steps), other queues, \
                     vkd3d-proton's work between lists. A global barrier cannot fault"
                );
            }
            for (k, note) in notes.iter().enumerate().take(last.max(first + 1)).skip(first).take(12) {
                let tag = if Some(k as u32 + 1) == finished { "FIRST UNFINISHED" } else { "begun" };
                let _ = write!(text, "\n    {tag} command {k}: {}", note.chars().take(3000).collect::<String>());
            }
            text
        }
    }
}

/// Which stretch before list `i` the card stopped in, for a list it did
/// not get into (`list`: not reached, or reached with what ran before it
/// unfinished), list `i - 1` (if any) having finished: by the list's
/// prelude's words. The stretches are those our words do not cover:
///
/// 1. after list `i - 1`'s end words and before the prelude's first: what
///    vkd3d-proton records when list `i - 1` closes, after our end words
///    (`d3d12_command_list_Close` → `decay_tracked_state`: deferred clears,
///    depth layouts going back, pending subresource updates, late
///    barriers), and its own command buffers between two lists (the
///    indirect patches of later lists it moves forward, query resets,
///    render-pass fixups);
/// 2. inside the prelude: its transitions, twin copies and uploads;
/// 3. after the prelude's last words and before the list's start: the
///    prelude's own closing work in vkd3d-proton, and the list's init
///    commands and indirect patches, which run before its first command.
pub(crate) fn stretch(i: usize, prelude: Prelude, list: Place) -> String {
    let before = if i == 0 {
        "the work sent before the submission's first list".to_owned()
    } else {
        format!(
            "list {}'s closing work in vkd3d-proton after its end words (deferred clears, depth layouts, subresource \
             updates, late barriers) or vkd3d-proton's own command buffers between the lists (indirect patches moved \
             forward, query resets, render-pass fixups)",
            i - 1
        )
    };
    let after = format!(
        "after list {i}'s prelude and before list {i}'s start: the prelude's closing work in vkd3d-proton, list {i}'s \
         init commands and indirect patches"
    );
    let reached = matches!(list, Place::Stopped { .. });
    match prelude {
        Prelude::Unknown => format!(
            "list {i} did not get past its start, its prelude has no breadcrumbs: somewhere between {before} and list {i}'s \
             first command"
        ),
        Prelude::None => format!(
            "list {i} did not get past its start and had no prelude: the card stopped in {before}, or in list {i}'s init \
             commands and indirect patches{}",
            if reached { format!(" (it reached list {i}'s start, which waits for them)") } else { String::new() }
        ),
        Prelude::At(Place::NotReached) => format!("STRETCH 1, before list {i}'s prelude began: in {before}"),
        Prelude::At(Place::Stopped { finished: None, .. }) => format!(
            "STRETCH 1, before list {i}'s prelude: the card reached the prelude, but what ran before it has not finished: \
             {before}"
        ),
        Prelude::At(Place::Stopped { finished: Some(_), .. }) => format!(
            "STRETCH 2, inside list {i}'s prelude: its transitions, twin copies or uploads (the file of the stall lists them)"
        ),
        Prelude::At(Place::Finished) => format!("STRETCH 3, {after}"),
    }
}

/// What the places of a submission's lists, in the order they run, say
/// together: which list the card stopped in, or that it stopped between
/// two of them (and in which stretch, by the second's prelude) or after
/// the last. Returns the text and the first list not finished.
pub(crate) fn summary(places: &[Option<Place>], preludes: &[Prelude]) -> (String, Option<usize>) {
    let n = places.len();
    for (i, place) in places.iter().enumerate() {
        let prelude = preludes.get(i).copied().unwrap_or(Prelude::Unknown);
        match place {
            None => return (format!("list {i} of {n} has no breadcrumbs: nothing can be said from list {i} on"), Some(i)),
            Some(Place::Finished) => continue,
            Some(Place::Stopped { finished: Some(_), .. }) => {
                return (format!("the card stopped in list {i} of {n}, in the first unfinished command named above"), Some(i));
            }
            Some(p @ (Place::Stopped { finished: None, .. } | Place::NotReached)) => {
                let head = if i == 0 {
                    format!("the card stopped before list 0 of {n} began or finished its start")
                } else {
                    format!("list {} finished and list {i} of {n} did not get past its start", i - 1)
                };
                return (format!("{head}: {}", stretch(i, prelude, *p)), Some(i));
            }
        }
    }
    (
        format!(
            "all {n} lists finished: the card stopped after them, in what the submission sends behind them (the compare of \
             copies in the card's memory), or in the copy queue's work it waits for"
        ),
        None,
    )
}

/// Most entries of each kind a [`Book`] keeps (the rest are counted).
const BOOK_MOST: usize = 256;

/// What a list did around its noted commands, for the file of a stall
/// ([`dump_text`]). Kept only with breadcrumbs on; each entry is made when
/// its work is recorded, and the noted commands' own texts stay in the
/// list's notes.
#[derive(Default, Debug, Clone)]
pub(crate) struct Book {
    /// Clears of views since the last noted command (cleared at each).
    pub(crate) clears: Vec<String>,
    /// The work recorded when the list closes, in order.
    pub(crate) closing: Vec<String>,
    /// What the list's last prelude holds, in order.
    pub(crate) prelude: Vec<String>,
    /// Transitions to `INDIRECT_ARGUMENT` the list records, and the first
    /// few of them by what made them.
    pub(crate) indirect_barriers: u32,
    pub(crate) indirect_barrier_kinds: Vec<String>,
    /// Indirect executions with a count buffer, or a dispatch's with more
    /// than one record; each with whether an `INDIRECT_ARGUMENT` barrier
    /// came before it in the list (vkd3d-proton puts the patch work of
    /// those before the list's first such barrier into a command buffer it
    /// may move forward in the submission, `observes_indirect_argument_barrier`).
    pub(crate) indirect_many: Vec<(String, bool)>,
    /// Entries past [`BOOK_MOST`], not kept.
    pub(crate) dropped: u32,
    /// What each noted draw or dispatch read (`crate::stalldump`).
    #[cfg(feature = "diagnostics")]
    pub(crate) inputs: crate::stalldump::Kept,
}

impl Book {
    fn push(dropped: &mut u32, to: &mut Vec<String>, what: String) {
        if to.len() < BOOK_MOST {
            to.push(what);
        } else {
            *dropped += 1;
        }
    }

    pub(crate) fn clear(&mut self, what: String) {
        Self::push(&mut self.dropped, &mut self.clears, what);
    }

    pub(crate) fn closing(&mut self, what: String) {
        Self::push(&mut self.dropped, &mut self.closing, what);
    }

    pub(crate) fn prelude(&mut self, what: String) {
        Self::push(&mut self.dropped, &mut self.prelude, what);
    }

    pub(crate) fn indirect_barrier(&mut self, kind: &str) {
        self.indirect_barriers += 1;
        if self.indirect_barrier_kinds.len() < 8 && !self.indirect_barrier_kinds.iter().any(|k| k == kind) {
            self.indirect_barrier_kinds.push(kind.to_owned());
        }
    }

    pub(crate) fn indirect_many(&mut self, what: String) {
        let after_barrier = self.indirect_barriers > 0;
        if self.indirect_many.len() < BOOK_MOST {
            self.indirect_many.push((what, after_barrier));
        } else {
            self.dropped += 1;
        }
    }

    /// A noted command: the clears before it are its.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) fn noted(&mut self) {
        self.clears.clear();
    }

    /// A new recording.
    pub(crate) fn reset(&mut self) {
        let prelude = std::mem::take(&mut self.prelude);
        *self = Book { prelude, ..Book::default() };
    }
}

/// One list of a stalled submission, for [`dump_text`].
pub(crate) struct ListDump {
    /// Its line of the report (`describe`) and its prelude's.
    pub(crate) line: String,
    pub(crate) prelude: Prelude,
    pub(crate) notes: Vec<String>,
    pub(crate) book: Book,
}

/// The file of a stall: for the last list finished and the first one not
/// finished, every noted command, the clears after the last one, the
/// closing work and the prelude's contents; for every list, its
/// `INDIRECT_ARGUMENT` barriers and indirect executions with a count buffer
/// or many records.
pub(crate) fn dump_text(about: &str, lists: &[ListDump], first_unfinished: Option<usize>, summary: &str) -> String {
    use std::fmt::Write;
    let n = lists.len();
    let mut text = format!("{about}\n{summary}\n");
    let detailed: Vec<usize> = match first_unfinished {
        Some(0) => vec![0],
        Some(i) => vec![i - 1, i],
        None => (n.saturating_sub(1)..n).collect(),
    };
    for &i in &detailed {
        let Some(l) = lists.get(i) else { continue };
        let _ = write!(text, "\n=== list {i} of {n}: {}; {}\n", l.line.lines().next().unwrap_or(""), prelude_text(l.prelude));
        let _ = writeln!(text, "--- its prelude, in order ({} entries):", l.book.prelude.len());
        for p in &l.book.prelude {
            let _ = writeln!(text, "    {p}");
        }
        let _ = writeln!(text, "--- its noted commands ({}):", l.notes.len());
        for (k, note) in l.notes.iter().enumerate() {
            let _ = writeln!(text, "    command {k}: {note}");
        }
        let _ = writeln!(text, "--- clears after its last noted command ({}):", l.book.clears.len());
        for c in &l.book.clears {
            let _ = writeln!(text, "    {c}");
        }
        let _ = writeln!(text, "--- its closing work, in order ({}):", l.book.closing.len());
        for c in &l.book.closing {
            let _ = writeln!(text, "    {c}");
        }
        if l.book.dropped > 0 {
            let _ = writeln!(text, "--- ({} entries past {BOOK_MOST} of a kind not kept)", l.book.dropped);
        }
    }
    let _ = writeln!(text, "\n=== indirect arguments of every list (from list {} on: not finished)", first_unfinished.unwrap_or(n));
    let last_barrier = lists.iter().rposition(|l| l.book.indirect_barriers > 0);
    for (i, l) in lists.iter().enumerate() {
        let many: Vec<String> = l
            .book
            .indirect_many
            .iter()
            .map(|(w, after)| format!("{w}{}", if *after { "" } else { " [before the list's first INDIRECT_ARGUMENT barrier]" }))
            .collect();
        let _ = writeln!(
            text,
            "list {i}{}: {} INDIRECT_ARGUMENT barriers {:?}; indirect executions with a count buffer or many records: {}",
            if first_unfinished.is_some_and(|f| i >= f) { " (not finished)" } else { "" },
            l.book.indirect_barriers,
            l.book.indirect_barrier_kinds,
            if many.is_empty() { "none".to_owned() } else { many.join(" | ") }
        );
    }
    let _ = writeln!(
        text,
        "vkd3d-proton (ExecuteCommandLists) runs the movable indirect patch work of every list after the last list that \
         records an INDIRECT_ARGUMENT barrier right after that list: {}",
        match last_barrier {
            Some(k) => format!("after list {k}, before list {}'s prelude", k + 1),
            None => "no list here records one: at the start of the submission".to_owned(),
        }
    );
    text
}

/// Where the file of a stall goes: `VICTORY_CRUMBS_DIR`, or beside the
/// run's log (the file this process's standard error goes to), or the
/// temporary folder.
pub(crate) fn dump_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("VICTORY_CRUMBS_DIR") {
        return dir.into();
    }
    #[cfg(target_os = "linux")]
    if let Ok(log) = std::fs::read_link("/proc/self/fd/2")
        && log.is_file()
        && let Some(dir) = log.parent()
    {
        return dir.to_owned();
    }
    std::env::temp_dir()
}

/// Writes the file of the stall of the submission whose fence value is
/// `fence`, once per such value; the path written, or why not.
pub(crate) fn write_dump(fence: u64, text: impl FnOnce() -> String) -> Option<Result<std::path::PathBuf, String>> {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if LAST.swap(fence, Ordering::AcqRel) == fence {
        return None;
    }
    let path = dump_dir().join(format!("crumbs-stall-{}-{fence}.txt", std::process::id()));
    Some(std::fs::write(&path, text()).map(|()| path.clone()).map_err(|e| format!("{}: {e}", path.display())))
}

/// Seconds on `CLOCK_MONOTONIC_RAW`: the clock of vkd3d-proton's address
/// binding records (`vkd3d_get_current_time_ns`), which its NEAR-FAULT lines
/// print ("@ ... s").
pub(crate) fn raw_seconds() -> f64 {
    #[cfg(target_os = "linux")]
    {
        #[repr(C)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        unsafe extern "C" {
            fn clock_gettime(clock: i32, tp: *mut Timespec) -> i32;
        }
        const CLOCK_MONOTONIC_RAW: i32 = 4;
        let mut t = Timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: the C library's clock, into our own struct.
        if unsafe { clock_gettime(CLOCK_MONOTONIC_RAW, &mut t) } == 0 {
            return t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9;
        }
    }
    0.0
}

/// A texture's description, short.
pub(crate) fn texture_desc(d: &D3D12_RESOURCE_DESC) -> String {
    format!(
        "{}x{}x{} mips {} f{} dim {} flags {:#x} layout {} samples {}",
        d.Width,
        d.Height,
        d.DepthOrArraySize,
        d.MipLevels,
        d.Format.0,
        d.Dimension.0,
        d.Flags.0,
        d.Layout.0,
        d.SampleDesc.Count
    )
}

/// With breadcrumbs on: one line for a host texture or twin just made
/// (`kind`), with its object, size, format and the time on vkd3d-proton's
/// clock, and the texture named so (`SetName`): a diagnostic vkd3d-proton
/// that prints the memory a named image is bound to ("NAMED-VA", in
/// `prefix-diag2`) prints it for this one. `more`: what else to say.
pub(crate) fn made_texture(texture: &ID3D12Resource, kind: &str, more: impl FnOnce() -> String) {
    use windows::core::Interface;
    if !on() {
        return;
    }
    // SAFETY: a live texture; plain calls.
    let desc = unsafe { texture.GetDesc() };
    let object = texture.as_raw() as usize;
    let name = format!("{kind} {} @{object:#x}", texture_desc(&desc));
    // SAFETY: a plain call on a live object.
    let _ = unsafe { texture.SetName(&windows::core::HSTRING::from(name.as_str())) };
    tracing::info!(
        object = format_args!("{object:#x}"),
        desc = %texture_desc(&desc),
        raw_clock = format_args!("{:.6}", raw_seconds()),
        more = %more(),
        "breadcrumbs: a {kind} is made"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_carry_their_recording() {
        assert_eq!(word(3, 7), (3 << 20) | 7);
        assert_eq!(next_recording(RECORDING_MASK), 1);
        assert_eq!(next_recording(0), 1);
        assert_eq!(next_recording(5), 6);
    }

    #[test]
    fn a_finished_list_reads_finished() {
        // 4 commands: points 0..=6, the end 6.
        assert_eq!(place(9, 4, (word(9, 6), word(9, 6))), Place::Finished);
    }

    #[test]
    fn words_of_an_earlier_recording_are_not_this_ones() {
        assert_eq!(place(9, 4, (word(8, 6), word(8, 6))), Place::NotReached);
        // Zeroed memory: no list has written there.
        assert_eq!(place(1, 4, (0, 0)), Place::NotReached);
    }

    #[test]
    fn a_stopped_list_names_the_command_after_the_finished_point() {
        // As the probe on the card left them: finished at the point before
        // command 2, reached the point before command 3.
        let notes: Vec<String> = (0..5).map(|k| format!("dispatch {k}")).collect();
        let words = (word(4, 4), word(4, 3));
        assert_eq!(place(4, notes.len(), words), Place::Stopped { finished: Some(3), reached: 4 });
        let text = describe("list 1 of 4", 4, Some(words), &notes);
        assert!(text.contains("STOPPED"), "{text}");
        assert!(text.contains("FIRST UNFINISHED command 2: dispatch 2"), "{text}");
        assert!(text.contains("begun command 3: dispatch 3"), "{text}");
        assert!(!text.contains("command 1:"), "{text}");
        assert!(!text.contains("command 4:"), "{text}");
    }

    #[test]
    fn a_list_stopped_before_its_start_finished_points_before_it() {
        let notes = vec!["draw".to_string()];
        // The start was reached; its bottom-of-pipe word is an earlier
        // recording's: what ran before the list has not finished.
        let words = (word(2, 0), word(1, 3));
        assert_eq!(place(2, 1, words), Place::Stopped { finished: None, reached: 0 });
        let text = describe("list 0 of 2", 2, Some(words), &notes);
        assert!(text.contains("STOPPED BEFORE ITS START IS DONE"), "{text}");
    }

    #[test]
    fn the_summary_names_the_list_or_the_gap() {
        let stopped = Place::Stopped { finished: Some(2), reached: 3 };
        let unknown = [Prelude::Unknown; 3];
        let (text, first) = summary(&[Some(Place::Finished), Some(stopped), Some(Place::NotReached)], &unknown);
        assert!(text.contains("stopped in list 1 of 3"), "{text}");
        assert_eq!(first, Some(1));
        let (text, first) = summary(&[Some(Place::Finished), Some(Place::NotReached)], &unknown);
        assert!(text.contains("list 1 of 2 did not get past its start"), "{text}");
        assert_eq!(first, Some(1));
        let (text, first) = summary(&[Some(Place::Finished), Some(Place::Finished)], &unknown);
        assert!(text.contains("all 2 lists finished"), "{text}");
        assert_eq!(first, None);
    }

    /// Run 10's stop (list 19 finished, list 20 not begun), with each
    /// thing list 20's prelude's words can say.
    #[test]
    fn the_three_stretches_are_told_apart_by_the_prelude() {
        let places = [Some(Place::Finished), Some(Place::NotReached)];
        let with = |p: Prelude| summary(&places, &[Prelude::None, p]).0;
        // Not begun: before the prelude, after list 0's end.
        let text = with(Prelude::At(place_at(5, PRELUDE_END, (0, 0))));
        assert!(text.contains("STRETCH 1, before list 1's prelude began"), "{text}");
        assert!(text.contains("list 0's closing work in vkd3d-proton"), "{text}");
        // Reached, its start not done: still before it.
        let text = with(Prelude::At(place_at(5, PRELUDE_END, (word(5, PRELUDE_START), word(4, PRELUDE_END)))));
        assert!(text.contains("STRETCH 1"), "{text}");
        assert!(text.contains("what ran before it has not finished"), "{text}");
        // Its start done, its end not: inside.
        let words = (word(5, PRELUDE_END), word(5, PRELUDE_START));
        assert_eq!(place_at(5, PRELUDE_END, words), Place::Stopped { finished: Some(0), reached: 1 });
        let text = with(Prelude::At(place_at(5, PRELUDE_END, words)));
        assert!(text.contains("STRETCH 2, inside list 1's prelude"), "{text}");
        // Finished: between it and the list's start.
        let text = with(Prelude::At(place_at(5, PRELUDE_END, (word(5, PRELUDE_END), word(5, PRELUDE_END)))));
        assert!(text.contains("STRETCH 3, after list 1's prelude and before list 1's start"), "{text}");
        // No prelude at all: said so.
        let text = with(Prelude::None);
        assert!(text.contains("had no prelude"), "{text}");
        assert_eq!(prelude(0, Some((0, 0))), Prelude::None);
        assert_eq!(prelude(3, None), Prelude::Unknown);
        assert_eq!(prelude_text(Prelude::None), "no prelude");
    }

    #[test]
    fn a_list_stopped_in_its_closing_commands_says_so() {
        let notes = vec!["draw".to_string(), "draw".to_string()];
        // Points: 3 the closing commands, 4 the end.
        let words = (word(7, 3), word(7, 3));
        let text = describe("list 2 of 4", 7, Some(words), &notes);
        assert!(text.contains("closing commands"), "{text}");
        assert!(!text.contains("FIRST UNFINISHED command"), "{text}");
    }

    #[test]
    fn the_book_keeps_clears_since_the_last_note_and_is_bounded() {
        let mut book = Book::default();
        book.clear("clear a".into());
        book.noted();
        book.clear("clear b".into());
        assert_eq!(book.clears, ["clear b"]);
        for k in 0..BOOK_MOST + 3 {
            book.closing(format!("copy back {k}"));
        }
        assert_eq!(book.closing.len(), BOOK_MOST);
        assert_eq!(book.dropped, 3);
        book.indirect_many("dispatch with a count buffer".into());
        book.indirect_barrier("clamp");
        book.indirect_barrier("clamp");
        book.indirect_many("dispatch of 4 records".into());
        assert_eq!(book.indirect_barriers, 2);
        assert_eq!(book.indirect_barrier_kinds, ["clamp"]);
        assert!(!book.indirect_many[0].1);
        assert!(book.indirect_many[1].1);
        book.prelude("transition".into());
        book.reset();
        assert!(book.closing.is_empty() && book.clears.is_empty() && book.indirect_many.is_empty());
        assert_eq!(book.dropped, 0);
        // The prelude goes with the submission, not the recording.
        assert_eq!(book.prelude, ["transition"]);
    }

    #[test]
    fn the_file_of_a_stall_has_the_two_lists_in_full_and_every_lists_indirects() {
        let list = |k: usize, barriers: u32| {
            let mut book = Book::default();
            for _ in 0..barriers {
                book.indirect_barrier("clamp");
            }
            book.closing(format!("twin copy of list {k}"));
            book.prelude(format!("transition of list {k}"));
            book.clear(format!("clear of list {k}"));
            if k == 2 {
                book.indirect_many("dispatch with a count buffer, max 64".into());
            }
            ListDump {
                line: format!("list {k} of 3 (2 commands): ..."),
                prelude: if k == 1 { Prelude::None } else { Prelude::At(Place::NotReached) },
                notes: (0..300).map(|c| format!("draw {c} of list {k}")).collect(),
                book,
            }
        };
        let lists = [list(0, 1), list(1, 0), list(2, 0)];
        let text = dump_text("submission 7", &lists, Some(2), "list 1 finished and list 2 of 3 did not get past its start");
        // Every noted command of lists 1 and 2, none of list 0.
        assert!(text.contains("command 299: draw 299 of list 1"), "{text}");
        assert!(text.contains("command 0: draw 0 of list 2"), "{text}");
        assert!(!text.contains("draw 0 of list 0"), "{text}");
        assert!(text.contains("twin copy of list 1"), "{text}");
        assert!(text.contains("transition of list 2"), "{text}");
        assert!(text.contains("clear of list 2"), "{text}");
        assert!(text.contains("=== list 1 of 3"), "{text}");
        assert!(text.contains("no prelude"), "{text}");
        assert!(text.contains("list 2 (not finished): 0 INDIRECT_ARGUMENT barriers"), "{text}");
        assert!(text.contains("dispatch with a count buffer, max 64 [before the list's first INDIRECT_ARGUMENT barrier]"), "{text}");
        assert!(text.contains("list 0: 1 INDIRECT_ARGUMENT barriers [\"clamp\"]"), "{text}");
        assert!(text.contains("after list 0, before list 1's prelude"), "{text}");
    }
}
