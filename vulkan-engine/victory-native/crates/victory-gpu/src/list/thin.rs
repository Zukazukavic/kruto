//! List calls that only write down their arguments (`VICTORY_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads.
const CHUNK: usize = 1024;

/// Whether list calls are only written down (`VICTORY_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    // Never with the direct Vulkan host, which records lists through its own table and has no
    // submission line: asking for the reference host would poison its queue
    // (`reference-device-request`). No caller reaches here with that host; the device's
    // creation says the switch is ignored (`vulkan::create_device`).
    #[cfg(feature = "direct-vulkan")]
    if crate::vulkan::active() {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN").is_some_and(|v| v == "1"))
}

/// How a list that binds a pipeline of the title's decoration bake is
/// translated (`VICTORY_THIN_BAKE`; 0 when unset here, 2 in the source): 0,
/// by our threads like any other, as before; 1, at the title's calls from
/// that bind on, until it binds another pipeline, once what was written of
/// the list before is translated; 2, as 1, and once all that any list
/// handed over before is translated as well.
///
/// Why: the pass ahead of a bake draw (`crate::draw` `State::early_textures`)
/// brings up to date every texture slot due at that moment, and a slot that
/// is not due any more was taken by a list recorded, and so submitted,
/// before. That holds when each call is translated at the call. Translated
/// later and several lists at a time, a list recorded after the bake's (and
/// submitted after it) could take a slot first: the bake then sampled a
/// texture whose upload had not run, and what it baked stayed for the whole
/// scene (the source: blocks of coloured noise baked into clothes in the
/// opening of a new game). A frame has a handful of bake draws.
///
/// What is ours and not the source's:
/// - The waits at the binds of one recording end after [`bake_wait_most`]
///   in all; the source waits without a limit. When the list's own words are
///   not translated by then its calls stay written down, as with 0; when
///   only other lists are late its calls are translated at the call all the
///   same. Both are counted as given up ([`BAKE`]).
/// - The gate ([`gate`]): the bake's own recording is not held back while
///   its thread waits for it (as in [`Recording::wait`]), and nothing holds
///   back a call translated at the call. Another recording that is held
///   back is not waited for: nothing of it is translated meanwhile, so it
///   takes no slot ahead of the bake.
/// - While it translates, the title's thread does not wait for the line of
///   submissions (`crate::queue::no_drain_while`), as a thread of ours does
///   not: that wait is for lists our threads translate, and they may stand
///   at a lock this thread holds.
/// - A pipeline is one of the bake's by its programs' hashes, looked up once
///   (`crate::pipeline::bakes`). The bakes `State::is_bake_draw` finds by
///   their targets alone are not known at the bind and are translated as
///   before; the line counts them.
///
/// From VIctory-NVIDIA PR #620 (commit 1586707f) by kp, there from
/// VI-BR-PORT c354528; the same code is in foxhound 7c53527.
fn in_order() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_THIN_BAKE").as_deref().map(str::trim) {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

/// The longest the title's thread waits at the binds of one recording, in
/// all ([`in_order`]; `VICTORY_THIN_BAKE_WAIT_MS`, 500 when unset, 1 to
/// 10,000). A thread of ours can stand for longer than a frame (the pass
/// ahead of another bake has `VICTORY_BAKE_TEXTURES_MS`), and the title ends
/// itself when a thread of its own does not move.
fn bake_wait_most() -> std::time::Duration {
    static MS: OnceLock<u64> = OnceLock::new();
    std::time::Duration::from_millis(*MS.get_or_init(|| {
        std::env::var("VICTORY_THIN_BAKE_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(500u64).clamp(1, 10_000)
    }))
}

/// Whether a draw with `pipeline` bound is translated at the call
/// ([`in_order`]).
fn bakes(pipeline: This) -> bool {
    #[cfg(not(test))]
    let bakes = |p| crate::draw::bake_pipeline(p);
    // (The tests have no pipelines.)
    #[cfg(test)]
    let bakes = |p| {
        let _ = crate::draw::bake_pipeline;
        p == bake_tests::PIPELINE
    };
    !pipeline.is_null() && bakes(pipeline)
}

/// A draw of the title's bake is translated (`crate::draw`
/// `State::early_textures`): counted for the line by who translates it
/// ([`BAKE`]).
pub(crate) fn bake_drawn() {
    if in_order() > 0 {
        BAKE[if HERE.get() { 7 } else { 8 }].fetch_add(1, Relaxed);
    }
}

thread_local! {
    /// This thread translates a call it wrote down just now
    /// ([`Front::run_here`]).
    static HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What a bind of a pipeline came to ([`Front::bound_as`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Bind {
    /// Not a bind that begins a bake: nothing was waited for.
    Nothing,
    /// A bake's: all that was due before it was translated already.
    AtOnce,
    /// A bake's: the thread waited until all that was due was translated.
    Waited,
    /// A bake's: the wait reached its limit ([`bake_wait_most`]).
    GaveUp,
}

/// What a wait for a recording came to ([`Recording::caught_up`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Caught {
    /// It was translated that far already.
    Already,
    Waited,
    /// Not by the time given.
    Late,
    /// It is held back ([`gate`]): left alone.
    Aside,
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
    /// Where in `words` the call [`Self::put`] wrote last begins.
    last: Option<usize>,
    /// Calls are translated here, at the call ([`in_order`]).
    here: bool,
    /// The microseconds the binds of this recording have waited
    /// ([`bake_wait_most`]).
    bake_waited: u64,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        self.words.clear();
        self.last = None;
        self.here = false;
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        self.recording = Some(Arc::new(Recording::new(kind)));
        self.closed = false;
        self.submitted = false;
        self.bake_waited = 0;
        if in_order() >= 2
            && let Some(recording) = &self.recording
        {
            enlist(recording);
        }
        self.bound(pipeline);
        self.put(RESET, &[pipeline as u64]);
    }

    /// A pipeline is bound: whether one of the bake's ([`in_order`]).
    #[inline]
    fn bound(&mut self, pipeline: This) {
        let level = in_order();
        if level != 0 {
            self.bound_as(level, bakes(pipeline), bake_wait_most());
        }
    }

    /// [`Self::bound`] at `level` of a pipeline that `bakes` or does not,
    /// with `most` to wait in all for this recording. From a bake's pipeline
    /// on calls are translated at the call, once what is due before is
    /// translated; from another one on they are written down again.
    fn bound_as(&mut self, level: u8, bakes: bool, most: std::time::Duration) -> Bind {
        if level == 0 || bakes == self.here || self.closed {
            return Bind::Nothing;
        }
        if !bakes {
            self.here = false;
            return Bind::Nothing;
        }
        let Some(recording) = self.recording.clone() else { return Bind::Nothing };
        self.hand_over();
        let began = std::time::Instant::now();
        let until = began + most.saturating_sub(std::time::Duration::from_micros(self.bake_waited));
        // Its own words first: until they are translated nothing of it can
        // be translated here, whatever the others do.
        let own = recording.caught_up(until, true);
        let (mut waited, mut late, mut aside) = (own == Caught::Waited, own == Caught::Late, 0);
        if level >= 2 && !late {
            let live: Vec<Arc<Recording>> = held(&LIVE).iter().filter_map(std::sync::Weak::upgrade).collect();
            for other in live.iter().filter(|r| !Arc::ptr_eq(r, &recording)) {
                match other.caught_up(until, false) {
                    Caught::Already => {}
                    Caught::Waited => waited = true,
                    Caught::Late => late = true,
                    Caught::Aside => aside += 1,
                }
            }
        }
        self.here = own != Caught::Late;
        let us = began.elapsed().as_micros() as u64;
        self.bake_waited += us;
        BAKE[0].fetch_add(1, Relaxed);
        BAKE[1].fetch_add(u64::from(waited || late), Relaxed);
        BAKE[2].fetch_add(us, Relaxed);
        BAKE[3].fetch_add(u64::from(late), Relaxed);
        BAKE[4].fetch_add(aside, Relaxed);
        BAKE_LONGEST.fetch_max(us, Relaxed);
        match (late, waited) {
            (true, _) => Bind::GaveUp,
            (false, true) => Bind::Waited,
            (false, false) => Bind::AtOnce,
        }
    }

    /// Translates what was written just now, here ([`Self::here`]): as a
    /// thread of ours would, which does not wait for the line of
    /// submissions either.
    fn run_here(&mut self) {
        let Some(recording) = &self.recording else { return };
        let words = std::mem::take(&mut self.words);
        self.last = None;
        let began = std::time::Instant::now();
        HERE.set(true);
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::queue::no_drain_while(|| recording.translate_one(words));
        }));
        HERE.set(false);
        if run.is_err() {
            crate::host::fail(format_args!("a call of a bake's list translated at the title's call panicked"));
        }
        BAKE[5].fetch_add(1, Relaxed);
        BAKE[6].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        // (Diagnostics builds count the repeats without the switch.)
        if (cfg!(feature = "diagnostics") || coalesce()) && repeats(&self.words, self.last, op, args) {
            REPEATS.fetch_add(1, Relaxed);
            if coalesce() {
                return;
            }
        }
        self.last = Some(self.words.len());
        write(&mut self.words, op, args);
        if self.here {
            self.run_here();
        } else if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.last = None;
        write_with(&mut self.words, op, args, blobs);
        if self.here {
            self.run_here();
        } else if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = held(&WORDS).pop().unwrap_or_else(|| Vec::with_capacity(CHUNK + 256));
        let words = std::mem::replace(&mut self.words, fresh);
        self.last = None;
        CHUNKS.fetch_add(1, Relaxed);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            inner.handed += 1;
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if schedule {
            held(&READY).push_back(recording.clone());
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// A call written into a stream: its op and number of words, then its
/// arguments.
#[inline]
fn write(words: &mut Vec<u64>, op: u64, args: &[u64]) {
    words.push(op | (args.len() as u64) << 16);
    words.extend_from_slice(args);
}

/// [`write`] of some words and then the bytes of some things, each padded
/// to whole words.
fn write_with(words: &mut Vec<u64>, op: u64, args: &[u64], blobs: &[&[u8]]) {
    let at = words.len();
    words.push(0);
    words.extend_from_slice(args);
    for blob in blobs {
        let from = words.len();
        words.resize(from + blob.len().div_ceil(8), 0);
        // SAFETY: the words just made hold the bytes; plain data.
        unsafe { std::ptr::copy_nonoverlapping(blob.as_ptr(), words.as_mut_ptr().add(from).cast(), blob.len()) };
    }
    let len = (words.len() - at - 1) as u64;
    words[at] = op | len << 16;
}

/// Streams' memory to use again.
static WORDS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());
/// Recordings with words to translate.
static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
static WORK: Condvar = Condvar::new();
/// The recordings begun, for [`Front::bound_as`] at 2 (some are gone).
static LIVE: Mutex<Vec<std::sync::Weak<Recording>>> = Mutex::new(Vec::new());
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Since the last line of the log, of the binds of a bake's pipeline
/// ([`in_order`]): how many; those that waited; the microseconds they took;
/// those whose wait was given up; recordings not waited for because they
/// were held back. Calls translated at the call, and the microseconds that
/// took. Draws of the bake translated at the call, and by threads of ours.
static BAKE: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
/// The longest of those binds since the last line, in microseconds.
static BAKE_LONGEST: AtomicU64 = AtomicU64::new(0);
/// Recordings held back ([`gate`]), the oldest first, and how many: they are
/// among neither [`READY`] nor the threads, and stay `scheduled`.
static PARKED: Mutex<Vec<Arc<Recording>>> = Mutex::new(Vec::new());
static PARKED_N: AtomicU64 = AtomicU64::new(0);
/// Submitted recordings not translated to their end.
static PENDING: AtomicU64 = AtomicU64::new(0);
/// Since the last line of the log: recordings held back, and the
/// microseconds they were.
static HELD_BACK: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Recordings held back since the last line of the log (for
/// `crate::flash`'s records).
#[cfg(feature = "diagnostics")]
pub(crate) fn held_back() -> u64 {
    HELD_BACK[0].load(Relaxed)
}
/// A submitted recording is held back no longer than this, whatever the
/// slots: the line of submissions may stand at it.
const HELD_BACK_MOST_US: u64 = 250_000;

/// Whether translation leaves the last dynamic descriptor slots to the lists
/// that are sent first (on; `VICTORY_THIN_GATE=0`: every list takes what it
/// finds, as before).
///
/// Why: a draw takes its tables' slots when it is translated, and gives them
/// back when its list has run on the card. Translation runs ahead of the
/// sending: the lists of the frame the title records now are translated
/// while those of the frame before stand in the line of submissions. Run 413
/// (9,000 to 11,500 draws a frame, ray tracing on): a frame takes 115,000 to
/// 140,000 of the 262,144 slots, and whenever draws found none (15 of 106
/// seconds; 15 to 340 draws a frame dropped), 247,000 to 256,000 were held by
/// lists not taken for sending yet and 0 to 400 by lists on the card: two
/// frames translated, none of them flying. The lists that are sent next
/// could not have their slots, so nothing flew and nothing came back.
///
/// What changes: a recording waits, between two streams of its words, while
/// slots are short, unless it is of the lists sent next: submitted, with no
/// present before it in the line ([`gated`]). The title's threads wait for
/// nothing new: their calls are written down as before. A recording held back
/// is taken up again when its turn has come or slots came back (looked at
/// once a millisecond).
///
/// Nothing can wait for good: the line stands only at recordings that were
/// submitted; those before the oldest present in it are never held back, so
/// that present goes, and the ones behind it are then the first. Slots come
/// back as flights land, which needs none of the recordings held back. And a
/// submitted recording is held back [`HELD_BACK_MOST_US`] at most, and not at
/// all once a caller waits for it ([`Recording::wait`]).
fn gate() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_GATE").is_none_or(|v| v != "0"))
}

/// Whether a recording is held back: `first`, it is of the lists sent next;
/// `free` of `all` dynamic descriptor slots are free; `pending`, submitted
/// lists are not translated yet. The others leave those a quarter of the
/// slots, and five eighths while any of them is still translated (a frame
/// took up to 140,000 of 262,144 at 11,500 draws, run 413).
fn gated(first: bool, free: u32, all: u32, pending: bool) -> bool {
    if first || all == 0 {
        return false;
    }
    free < all / 4 || (pending && free < all / 8 * 5)
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
    /// The title submitted it, when [`Recording::frame`] presents had been
    /// put in the line of submissions.
    submitted: AtomicBool,
    frame: AtomicU64,
    /// A caller waits for it ([`Recording::wait`]).
    wanted: AtomicBool,
    /// When it was first held back, in microseconds (0: it is not).
    parked: AtomicU64,
    /// The thread that records it waits for it at a bake's bind
    /// ([`Recording::caught_up`]).
    bake_waits: AtomicBool,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// Counted in [`PENDING`].
    pending: bool,
    /// Streams handed over, and of them translated (in order).
    handed: u64,
    translated: u64,
    /// Threads waiting in [`Recording::caught_up`].
    waiters: u32,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            submitted: AtomicBool::new(false),
            frame: AtomicU64::new(0),
            wanted: AtomicBool::new(false),
            parked: AtomicU64::new(0),
            bake_waits: AtomicBool::new(false),
        }
    }

    /// The title submitted it.
    fn submit(&self) {
        let mut inner = held(&self.inner);
        self.frame.store(crate::queue::presents().0, Release);
        self.submitted.store(true, Release);
        if !self.done() && !inner.pending {
            inner.pending = true;
            PENDING.fetch_add(1, Relaxed);
        }
    }

    /// Whether it leaves the dynamic descriptor slots to others for now
    /// ([`gate`]). Asks no lock.
    fn held_back(&self) -> bool {
        if !gate() || self.abandoned.load(Acquire) || self.wanted.load(Acquire) || self.bake_waits.load(Acquire) {
            return false;
        }
        let submitted = self.submitted.load(Acquire);
        let first = submitted && crate::queue::presents().1 >= self.frame.load(Acquire);
        let (free, all) = crate::descriptor::host::dynamic_room();
        if !gated(first, free, all, PENDING.load(Relaxed) > 0) {
            return false;
        }
        let since = self.parked.load(Relaxed);
        !(submitted && since != 0 && crate::host::now_us().saturating_sub(since) > HELD_BACK_MOST_US)
    }

    /// Held back: put aside until [`unparked`] takes it up again.
    fn park(self: &Arc<Self>) {
        if self.parked.load(Relaxed) == 0 {
            self.parked.store(crate::host::now_us().max(1), Relaxed);
            HELD_BACK[0].fetch_add(1, Relaxed);
        }
        let mut parked = held(&PARKED);
        parked.push(self.clone());
        PARKED_N.store(parked.len() as u64, Relaxed);
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Waits until it is translated.
    pub(crate) fn wait(&self) {
        // (Not held back while someone waits.)
        self.wanted.store(true, Release);
        moved();
        let mut inner = held(&self.inner);
        while !self.done() {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// Translates what there is, or puts itself aside if it is held back
    /// ([`gate`]): between two streams, never inside one.
    fn run(self: &Arc<Self>) {
        loop {
            let (chunk, back) = {
                let mut inner = held(&self.inner);
                if !inner.chunks.is_empty() && self.held_back() {
                    drop(inner);
                    self.park();
                    return;
                }
                let Some(chunk) = inner.chunks.pop_front() else {
                    inner.scheduled = false;
                    return;
                };
                let since = self.parked.swap(0, Relaxed);
                if since != 0 {
                    HELD_BACK[1].fetch_add(crate::host::now_us().saturating_sub(since), Relaxed);
                }
                if inner.back == 0 {
                    inner.back = back_for(self.kind) as usize;
                }
                (chunk, inner.back as This)
            };
            let closed = self.translate_on(back, &chunk);
            self.translated(chunk, closed, true);
        }
    }

    /// Waits until all that was handed over of it by now is translated,
    /// `until` then at most. `own`: for the thread that records it, and it
    /// is not held back meanwhile ([`gate`]); for another it is left alone
    /// while it is held back.
    fn caught_up(&self, until: std::time::Instant, own: bool) -> Caught {
        let mut inner = held(&self.inner);
        let target = inner.handed;
        if inner.translated >= target {
            return Caught::Already;
        }
        if own {
            self.bake_waits.store(true, Release);
        }
        inner.waiters += 1;
        let caught = loop {
            if inner.translated >= target {
                break Caught::Waited;
            }
            if own {
                moved();
            } else if self.parked.load(Relaxed) != 0 {
                break Caught::Aside;
            }
            let now = std::time::Instant::now();
            if now >= until {
                break Caught::Late;
            }
            // (Looked at every millisecond: a recording is put aside
            // without a word to this thread.)
            let nap = (until - now).min(std::time::Duration::from_millis(1));
            inner = self.moved.wait_timeout(inner, nap).unwrap_or_else(|e| e.into_inner()).0;
        };
        inner.waiters -= 1;
        if own {
            self.bake_waits.store(false, Release);
        }
        caught
    }

    /// Translates `words` here: nothing of it is handed over nor being
    /// translated elsewhere ([`Front::here`]).
    fn translate_one(&self, words: Vec<u64>) {
        let back = {
            let mut inner = held(&self.inner);
            if inner.back == 0 {
                inner.back = back_for(self.kind) as usize;
            }
            inner.back as This
        };
        let closed = self.translate_on(back, &words);
        self.translated(words, closed, false);
    }

    /// [`translate`] of a stream, counted; whether it closed the list.
    fn translate_on(&self, back: This, stream: &[u64]) -> bool {
        let began = std::time::Instant::now();
        #[cfg(not(test))]
        let (calls, closed) = translate(back, stream, || self.abandoned.load(Acquire));
        // (The tests have no lists to translate on.)
        #[cfg(test)]
        let (calls, closed) = bake_tests::translate(back, stream);
        STATS[0].fetch_add(calls, Relaxed);
        STATS[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        closed
    }

    /// A stream is translated (`handed`: one that was handed over).
    fn translated(&self, chunk: Vec<u64>, closed: bool, handed: bool) {
        let mut inner = held(&self.inner);
        inner.kept.push(chunk);
        if handed {
            inner.translated += 1;
            if inner.waiters > 0 {
                self.moved.notify_all();
            }
        }
        if closed {
            inner.closed = true;
            if std::mem::take(&mut inner.pending) {
                PENDING.fetch_sub(1, Relaxed);
            }
            let kept = std::mem::take(&mut inner.kept);
            self.done.store(true, Release);
            self.moved.notify_all();
            drop(inner);
            give_back(kept);
            STATS[2].fetch_add(1, Relaxed);
            crate::queue::line_moved();
        }
    }
}

/// Makes a recording known to the binds of a bake's pipeline in other lists
/// ([`in_order`] at 2).
fn enlist(recording: &Arc<Recording>) {
    let mut live = held(&LIVE);
    if live.len() >= 256 && live.len().is_power_of_two() {
        live.retain(|r| r.strong_count() > 0);
    }
    live.push(Arc::downgrade(recording));
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        if std::mem::take(&mut inner.pending) {
            PENDING.fetch_sub(1, Relaxed);
        }
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            held(&BACKS).push(inner.back);
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    let mut words = held(&WORDS);
    for mut s in streams {
        if words.len() < 1024 && s.capacity() <= 16 * CHUNK {
            s.clear();
            words.push(s);
        }
    }
}

/// [`back_list`] for a recording (in the tests: none).
fn back_for(kind: u32) -> This {
    if cfg!(test) { std::ptr::null() } else { back_list(kind) }
}

/// A list of ours, closed.
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    let list: This = Box::into_raw(super::boxed(kind, std::ptr::null(), false)).cast_const().cast();
    super::close(list);
    list
}

fn start() {
    let threads = std::env::var("VICTORY_THIN_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8usize).clamp(1, 32);
    for i in 0..threads {
        let worker = move || {
            crate::cores::keep_many_on_fast_cores("victory-list");
            crate::queue::no_drain_here();
            loop {
                // What was held back and is no longer, first: it is older.
                let recording = loop {
                    if let Some(r) = unparked() {
                        break r;
                    }
                    let mut ready = held(&READY);
                    if let Some(r) = ready.pop_front() {
                        break r;
                    }
                    if PARKED_N.load(Relaxed) > 0 {
                        // (Looked at again: slots come back and presents go
                        // without a word to this thread.)
                        drop(WORK.wait_timeout(ready, std::time::Duration::from_millis(1)).unwrap_or_else(|e| e.into_inner()));
                    } else {
                        drop(WORK.wait(ready).unwrap_or_else(|e| e.into_inner()));
                    }
                };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recording.run())).is_err() {
                    crate::host::fail(format_args!("a thread that translates lists panicked"));
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("victory-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "a thread less to translate lists");
        }
    }
    tracing::info!(threads, "list calls are written down and translated by threads of ours (VICTORY_THIN=1)");
}

/// The first recording held back that is not any more ([`gate`]), taken out.
fn unparked() -> Option<Arc<Recording>> {
    if PARKED_N.load(Relaxed) == 0 {
        return None;
    }
    let mut parked = held(&PARKED);
    let at = parked.iter().position(|r| !r.held_back())?;
    let recording = parked.remove(at);
    PARKED_N.store(parked.len() as u64, Relaxed);
    Some(recording)
}

/// Something a recording was held back for may have changed (a present has
/// gone, a list was submitted or is waited for): the threads look.
pub(crate) fn moved() {
    if PARKED_N.load(Relaxed) > 0 {
        WORK.notify_all();
    }
}

/// The recordings of submitted lists, in order (one that was not begun is left
/// out).
pub(crate) fn submitted(lists: &[This]) -> Arc<[Arc<Recording>]> {
    let recordings: Arc<[Arc<Recording>]> = lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            front.close();
            front.submitted = true;
            let recording = front.recording.clone()?;
            recording.submit();
            Some(recording)
        })
        .collect();
    moved();
    recordings
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "list calls translated by threads of ours per frame (VICTORY_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}; state calls written again right after themselves {:.0} (VICTORY_THIN_COALESCE=1 leaves them out: now {}; counted in diagnostics builds or with the switch)",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3],
        REPEATS.swap(0, Relaxed) as f64 / frames,
        if coalesce() { "on" } else { "off" }
    );
    let h: Vec<f64> = HELD_BACK.iter().map(|h| h.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "lists whose translation was held back for dynamic descriptor slots, per frame (VICTORY_THIN_GATE=0: none are): \
         {:.1}, {:.1} ms in all; held back now {}, submitted lists not translated yet {}",
        h[0],
        h[1] / 1000.0,
        PARKED_N.load(Relaxed),
        PENDING.load(Relaxed),
    );
    if in_order() > 0 {
        let b: Vec<u64> = BAKE.iter().map(|b| b.swap(0, Relaxed)).collect();
        tracing::info!(
            "bake pipelines bound in written-down lists since the last line (VICTORY_THIN_BAKE={}): {} binds, {} of them \
             waited, {:.2} ms at the binds in all, the longest {:.2} ms; waits given up {} (at most {} ms a list, \
             VICTORY_THIN_BAKE_WAIT_MS); lists held back and not waited for {}; calls translated at the title's call {} \
             in {:.2} ms; bake draws translated at the call {}, by threads of ours {}",
            in_order(),
            b[0],
            b[1],
            b[2] as f64 / 1000.0,
            BAKE_LONGEST.swap(0, Relaxed) as f64 / 1000.0,
            b[3],
            bake_wait_most().as_millis(),
            b[4],
            b[5],
            b[6] as f64 / 1000.0,
            b[7],
            b[8],
        );
    }
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// Whether a state call written again right after itself is left out of the
/// stream (`VICTORY_THIN_COALESCE=1`, off by default).
fn coalesce() -> bool {
    crate::asked_for!("VICTORY_THIN_COALESCE")
}

/// Calls that were repeats since the last line of the log.
static REPEATS: AtomicU64 = AtomicU64::new(0);

/// Whether the call `op` with `args` is the one that begins at `last` in
/// `words` once more, with nothing written since, and run twice in a row it
/// does what it does run once: true of the plain ops up to `SET_PIPELINE`
/// (root arguments, the pipeline, topology, stencil reference, depth
/// bounds). Draws, dispatches, copies, writes and waits behind them do their
/// work each time and are never left out.
fn repeats(words: &[u64], last: Option<usize>, op: u64, args: &[u64]) -> bool {
    op <= Plain::SET_PIPELINE as u64
        && last.is_some_and(|at| {
            words.len() == at + 1 + args.len()
                && words[at] == op | (args.len() as u64) << 16
                && words[at + 1..] == *args
        })
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "win64" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    COMPUTE_TABLE compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE put_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE put_copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X put_copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE put_resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u64);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64);
    SYNC sync = super::sync, (flags: u32, control: u32, address: u64, size: u64);
    SAMPLE_MASK sample_mask = super::sample_mask_x, (mask: u64);
}

// Copies and resolves into a texture are noted at the title's call
// (`crate::texture::copy_asked`, VIctory-NVIDIA PR #1394): lists are
// translated several at a time, and one that samples the texture must not be
// filled from title memory because it was translated before the list that
// copies into it.
extern "win64" fn copy_resource(this: This, dst: This, src: This) {
    crate::texture::copy_asked(dst);
    put_copy_resource(this, dst, src);
}
extern "win64" fn copy_resource_x(this: This, dst: This, src: This, flags: u32) {
    crate::texture::copy_asked(dst);
    put_copy_resource_x(this, dst, src, flags);
}
extern "win64" fn resolve(this: This, dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32) {
    crate::texture::copy_asked(dst);
    put_resolve(this, dst, dst_sub, src, src_sub, format);
}

/// Notes the texture a copy writes at `dst`, if a texture is written there:
/// not a placed footprint, which is a buffer's.
fn note_copy_into(dst: &CopyLocation) {
    const FOOTPRINT: u32 = 1;
    if dst.kind != FOOTPRINT {
        crate::texture::copy_asked(dst.resource);
    }
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
/// Work of ours (`super::external`), boxed.
const EXTERNAL: u64 = after(17);
/// A captured batch of the title's structure builder (`crate::dxr`,
/// hardware ray tracing, `VICTORY_NATIVE_RT=1`), boxed.
const DXR: u64 = after(18);

/// Writes down a builder batch at this place of a title list's stream
/// ([`super::queue_dxr`]); gives it back if the list is not written down.
/// (From foxhound PR #40, 47deda8. aleksesipenko/VIctory-RTX 32a6462 keeps
/// such batches beside the stream; here they are one more op of it.)
pub(super) fn put_dxr(this: This, batch: crate::dxr::Captured) -> Result<(), crate::dxr::Captured> {
    if !wanted() || !on() {
        return Err(batch);
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return Err(batch);
    }
    front.put(DXR, &[Box::into_raw(Box::new(batch)) as u64]);
    Ok(())
}

/// Writes down work of ours at this place of a title list's stream
/// ([`super::external`]); gives it back if the list is not written down.
pub(super) fn put_external(this: This, work: super::External) -> Result<(), super::External> {
    if !wanted() || !on() {
        return Err(work);
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return Err(work);
    }
    front.put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);
    Ok(())
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

// A bind is looked at before it is written down: one of a bake's pipeline
// is the first call translated at the title's call, another one after it
// the first written down again ([`in_order`], VIctory-NVIDIA PR #620).
extern "win64" fn set_pipeline(this: This, pipeline: This) {
    front(this).bound(pipeline);
    put_pipeline(this, pipeline);
}
extern "win64" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "win64" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "win64" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
extern "win64" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "win64" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
extern "win64" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    // What the groups say is read here: they are the title's for the call
    // alone (`VICTORY_GROUP_WAITS`).
    let writes = super::groups_read(count, groups);
    front(this).put(BARRIER_GROUPS, &[u64::from(count), writes.word()]);
}
extern "win64" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "win64" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "win64" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "win64" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "win64" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "win64" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "win64" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "win64" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "win64" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views of 128 bytes.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "win64" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "win64" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    // (Neither plane named: no clear, VIctory-NVIDIA PR #2395.)
    if handle == 0 || clears_no_plane(flags, crate::import3::on_cached!("depth-clear")) {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "win64" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    // SAFETY: the title passes the location; checked for null above.
    note_copy_into(unsafe { &*dst });
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "win64" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

/// Calls that only bind or set state: the card runs nothing for them, so a
/// full wait after them waits for no more than one before them
/// (`super::wait_share`).
fn binds_only(op: u64) -> bool {
    [
        Plain::TOPOLOGY as u64,
        Plain::STENCIL_REF as u64,
        Plain::DEPTH_BOUNDS as u64,
        Plain::SAMPLE_MASK as u64,
        Plain::COMPUTE_TABLE as u64,
        Plain::GRAPHICS_TABLE as u64,
        Plain::COMPUTE_CONSTANT as u64,
        Plain::GRAPHICS_CONSTANT as u64,
        Plain::COMPUTE_VIEW as u64,
        Plain::GRAPHICS_VIEW as u64,
        Plain::SET_PIPELINE as u64,
        VIEWPORTS,
        SCISSORS,
        BLEND_FACTOR,
        HEAPS,
        COMPUTE_CONSTANTS,
        GRAPHICS_CONSTANTS,
        INDEX_BUFFER,
        VERTEX_BUFFERS,
    ]
    .contains(&op)
}

/// The calls that may record a full wait, and nothing else on the card.
fn waits(op: u64) -> bool {
    op == BARRIER || op == BARRIER_GROUPS || op == Plain::SYNC as u64
}

/// Ends `super::LAST_WAIT` when a stream is done, also if it unwinds.
struct LastWait;

impl Drop for LastWait {
    fn drop(&mut self) {
        super::LAST_WAIT.set(None);
    }
}

/// Makes the calls of a stream on `list`: how many, and whether the last one
/// closed it. Once `left` says so only what must not be lost is done.
fn translate(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = left();
    // Waits right after waits (`super::wait_share`; diagnostics builds
    // count them without the switch).
    let share = cfg!(feature = "diagnostics") || super::wait_share();
    let _last = share.then(|| {
        super::LAST_WAIT.set(Some(0));
        LastWait
    });
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            continue;
        }
        if op == EXTERNAL {
            // SAFETY: made by `put_external`, named once.
            let work = *unsafe { Box::from_raw(w[0] as *mut super::External) };
            if share {
                super::LAST_WAIT.set(Some(0));
            }
            // (A recording let go of drops it unrun.)
            if !skip {
                super::run_external(list, work);
            }
            continue;
        }
        if op == DXR {
            // SAFETY: made by `put_dxr`, named once.
            let batch = *unsafe { Box::from_raw(w[0] as *mut crate::dxr::Captured) };
            if share {
                super::LAST_WAIT.set(Some(0));
            }
            if skip {
                crate::dxr::unrecorded(batch.count(), "thin recording let go");
            } else {
                super::dxr_boundary(list, batch);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        if share && !binds_only(op) && !waits(op) {
            super::LAST_WAIT.set(Some(0));
        }
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                super::barrier_groups_as(list, n as u32, super::GroupWrites::unword(w.get(1).copied().unwrap_or(0)));
            }
            VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
            HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed)
}

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = sample_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 50] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_view as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

#[cfg(test)]
mod bench;

#[cfg(test)]
mod repeat_tests {
    use super::{CLOSE, Plain, repeats};

    /// A stream holding one call, and where it begins (behind another word).
    fn written(op: u64, args: &[u64]) -> (Vec<u64>, Option<usize>) {
        let mut words = vec![7, op | (args.len() as u64) << 16];
        words.extend_from_slice(args);
        (words, Some(1))
    }

    fn after(first: (u64, &[u64]), op: u64, args: &[u64]) -> bool {
        let (words, last) = written(first.0, first.1);
        repeats(&words, last, op, args)
    }

    #[test]
    fn a_state_call_written_again_is_a_repeat() {
        let pipeline = Plain::SET_PIPELINE as u64;
        let table = Plain::GRAPHICS_TABLE as u64;
        assert!(after((pipeline, &[0x1000]), pipeline, &[0x1000]));
        assert!(after((table, &[2, 0x5000]), table, &[2, 0x5000]));
    }

    #[test]
    fn another_call_or_other_words_are_not() {
        let table = Plain::GRAPHICS_TABLE as u64;
        assert!(!after((table, &[2, 0x5000]), table, &[2, 0x5008]));
        assert!(!after((table, &[2, 0x5000]), Plain::COMPUTE_TABLE as u64, &[2, 0x5000]));
        // The words that end a call are not taken for a call: a draw whose
        // base vertex is 4 and first instance 0 (TOPOLOGY's number), then
        // topology 4.
        let draw = Plain::DRAW_INDEXED as u64;
        assert!(!after((draw, &[36, 1, 0, 4, 0]), Plain::TOPOLOGY as u64, &[4]));
        // A constant at the offset that is CLOSE's number, then the close.
        assert!(!after((Plain::COMPUTE_CONSTANT as u64, &[0, 7, CLOSE]), CLOSE, &[]));
    }

    #[test]
    fn work_is_done_each_time() {
        for op in [Plain::DRAW, Plain::DISPATCH, Plain::COPY_RESOURCE, Plain::WRITE32, Plain::SYNC] {
            let op = op as u64;
            assert!(!after((op, &[1, 1, 1]), op, &[1, 1, 1]));
        }
        assert!(!after((CLOSE, &[]), CLOSE, &[]));
    }

    #[test]
    fn nothing_may_be_written_between() {
        let table = Plain::GRAPHICS_TABLE as u64;
        let (mut words, last) = written(table, &[2, 0x5000]);
        words.push(0);
        assert!(!repeats(&words, last, table, &[2, 0x5000]));
        assert!(!repeats(&words, None, table, &[2, 0x5000]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Of the calls a stream holds, only those that leave the card idle
    /// count as bindings, and waits are told apart from them.
    #[test]
    fn bindings_record_no_work() {
        let work = [
            Plain::DRAW as u64,
            Plain::DRAW_INDEXED as u64,
            Plain::DISPATCH as u64,
            Plain::DISPATCH_X as u64,
            Plain::DISPATCH_MESH as u64,
            Plain::DISPATCH_MESH_X as u64,
            Plain::COPY_BUFFER as u64,
            Plain::COPY_RESOURCE as u64,
            Plain::COPY_RESOURCE_X as u64,
            Plain::COPY_MEMORY as u64,
            Plain::RESOLVE as u64,
            Plain::RESOLVE_QUERIES as u64,
            Plain::EXECUTE_INDIRECT as u64,
            Plain::WRITE32 as u64,
            Plain::WRITE64 as u64,
            Plain::WAIT_VALUE as u64,
            Plain::WAIT_VALUE64 as u64,
            RESET,
            CLOSE,
            UPLOAD,
            TARGETS,
            CLEAR_RTV,
            CLEAR_DSV,
            COPY_TEXTURE,
            EXTERNAL,
            DXR,
        ];
        for op in work {
            assert!(!binds_only(op) && !waits(op), "op {op}");
        }
        for op in [BARRIER, BARRIER_GROUPS, Plain::SYNC as u64] {
            assert!(waits(op) && !binds_only(op), "op {op}");
        }
        let named = (0..=DXR).filter(|&op| binds_only(op) || waits(op) || work.contains(&op)).count();
        assert_eq!(named as u64, DXR + 1, "a call is in no list");
    }

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 28, 29, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    /// Who is held back for the dynamic descriptor slots, and who never is.
    #[test]
    fn the_gate_holds_back_all_but_the_lists_sent_next() {
        let all = 262_144;
        // The lists sent next: never, whatever is free.
        assert!(!gated(true, 0, all, true));
        // No heap has given a slot yet: nobody.
        assert!(!gated(false, u32::MAX, 0, true));
        // The others: under a quarter free, always.
        assert!(gated(false, all / 4 - 1, all, false));
        assert!(!gated(false, all / 4, all, false));
        // While submitted lists are still translated: under five eighths.
        assert!(gated(false, all / 8 * 5 - 1, all, true));
        assert!(!gated(false, all / 8 * 5, all, true));
        // A frame of 140,000 slots fits in what is left to the first lists.
        assert!(all / 8 * 5 >= 140_000);
    }

    /// A recording held back is put aside once, stays scheduled, and is
    /// taken up again by [`unparked`] when it is waited for.
    #[test]
    fn a_recording_put_aside_is_taken_up_again() {
        let r = Arc::new(Recording::new(0));
        held(&r.inner).scheduled = true;
        r.park();
        assert!(r.parked.load(Relaxed) != 0);
        // Whatever the slots say, one that is waited for is not held back.
        r.wanted.store(true, Release);
        assert!(!r.held_back());
        let mut mine = 0;
        while let Some(taken) = unparked() {
            mine += usize::from(Arc::ptr_eq(&taken, &r));
        }
        assert_eq!(mine, 1);
        assert!(held(&r.inner).scheduled);
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// Work of ours written down in a stream is taken out of it once: run
    /// on the list the stream is translated on, or dropped unrun when the
    /// recording was let go of (or there is no host list).
    #[test]
    fn external_work_is_taken_out_once() {
        use std::sync::atomic::AtomicUsize;
        struct Counted(Arc<AtomicUsize>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.fetch_add(1, Relaxed);
            }
        }
        let dropped = Arc::new(AtomicUsize::new(0));
        let ran = Arc::new(AtomicUsize::new(0));
        let make = || -> super::super::External {
            let guard = Counted(dropped.clone());
            let ran = ran.clone();
            Box::new(move |_| {
                let _kept = &guard;
                ran.fetch_add(1, Relaxed);
                true
            })
        };
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        f.put(Plain::TOPOLOGY as u64, &[4]);
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        let s = std::mem::take(&mut f.words);
        let (calls, closed) = translate(std::ptr::null(), &s, || true);
        assert_eq!((calls, closed), (3, false));
        assert_eq!((ran.load(Relaxed), dropped.load(Relaxed)), (0, 2));
        // Not let go of, but without a host list behind it: dropped unrun.
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        let s = std::mem::take(&mut f.words);
        assert_eq!(translate(std::ptr::null(), &s, || false), (1, false));
        assert_eq!((ran.load(Relaxed), dropped.load(Relaxed)), (0, 3));
        f.recording = None;
    }

    /// A builder batch written down in a stream (hardware ray tracing) is
    /// taken out of it once and counted as unrecorded when the recording
    /// was let go of, or when there is no list to cut.
    #[test]
    fn a_builder_batch_is_taken_out_once() {
        let before = crate::dxr::unrecorded_count();
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(DXR, &[Box::into_raw(Box::new(crate::dxr::Captured::copy(0x2000, 0x1000, 1))) as u64]);
        f.put(Plain::TOPOLOGY as u64, &[4]);
        let s = std::mem::take(&mut f.words);
        assert_eq!(translate(std::ptr::null(), &s, || true), (2, false));
        f.put(DXR, &[Box::into_raw(Box::new(crate::dxr::Captured::copy(0x2000, 0x1000, 1))) as u64]);
        let s = std::mem::take(&mut f.words);
        assert_eq!(translate(std::ptr::null(), &s, || false), (1, false));
        // (other tests may count theirs meanwhile)
        assert!(crate::dxr::unrecorded_count() >= before + 2);
        f.recording = None;
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        slot[1] = 99;
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }
}

/// `VICTORY_THIN_BAKE` ([`in_order`]), with no host: the streams go to
/// [`bake_tests::translate`], which notes who translated which call.
#[cfg(test)]
mod bake_tests {
    use super::*;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    /// The pipeline the tests take for one of the bake's.
    pub(super) const PIPELINE: This = 0x1000 as This;

    /// Longer than any of these tests may take: a wait that lasts as long
    /// was a wait.
    const LONG: Duration = Duration::from_secs(30);

    /// What the tests' translation saw: each call's op and first word, and
    /// whether the thread that wrote it down translated it.
    static LOG: Mutex<Vec<(u64, u64, bool)>> = Mutex::new(Vec::new());
    /// One of these tests at a time: they share [`READY`], [`LIVE`] and
    /// [`LOG`].
    static ONE: Mutex<()> = Mutex::new(());
    thread_local! { static TITLE: Cell<bool> = const { Cell::new(false) }; }

    /// [`super::translate`] in these tests: no list is made, the calls are
    /// written into [`LOG`].
    pub(super) fn translate(_list: This, stream: &[u64]) -> (u64, bool) {
        let (mut i, mut calls, mut closed) = (0, 0, false);
        while i < stream.len() {
            let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
            let w = &stream[i + 1..i + 1 + len];
            i += 1 + len;
            calls += 1;
            closed |= op == CLOSE;
            held(&LOG).push((op, w.first().copied().unwrap_or(0), TITLE.get()));
        }
        (calls, closed)
    }

    /// The test's turn: this thread is the title's, and nothing is left of
    /// the tests before.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        let one = held(&ONE);
        TITLE.set(true);
        held(&READY).clear();
        held(&LIVE).clear();
        held(&LOG).clear();
        one
    }

    /// A list that records, as [`Front::begin`] leaves it, known to the
    /// other lists' binds and never held back (whatever other tests do to
    /// the descriptor slots).
    fn begun() -> Front {
        let mut f = Front::default();
        f.begin(0, std::ptr::null());
        let r = f.recording.as_ref().unwrap();
        r.wanted.store(true, Release);
        enlist(r);
        f
    }

    fn recording(f: &Front) -> Arc<Recording> {
        f.recording.clone().unwrap()
    }

    /// Translates what `f` handed over, as a thread of ours.
    fn run_of(f: &Front) {
        let r = recording(f);
        held(&READY).retain(|other| !Arc::ptr_eq(other, &r));
        TITLE.set(false);
        r.run();
        TITLE.set(true);
    }

    /// The calls translated so far that are `op`: their first words and who
    /// translated them.
    fn seen(op: u64) -> Vec<(u64, bool)> {
        held(&LOG).iter().filter(|c| c.0 == op).map(|c| (c.1, c.2)).collect()
    }

    /// A thread of ours for a test: it takes what is ready from the moment
    /// `go` says so (and from then on), until it is dropped.
    struct Worker(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);

    impl Worker {
        fn start(go: impl Fn() -> bool + Send + 'static) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let thread = {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut going = false;
                    while !stop.load(Acquire) {
                        going = going || go();
                        let next = if going { held(&READY).pop_front() } else { None };
                        match next {
                            Some(r) => r.run(),
                            None => std::thread::sleep(Duration::from_millis(1)),
                        }
                    }
                })
            };
            Worker(stop, Some(thread))
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            self.0.store(true, Release);
            if let Some(thread) = self.1.take() {
                let _ = thread.join();
            }
        }
    }

    const TOPOLOGY: u64 = Plain::TOPOLOGY as u64;
    const DRAW: u64 = Plain::DRAW as u64;

    /// With the switch on, a list that binds a pipeline of the bake waits
    /// for what it and (at 2) the other lists handed over before, which
    /// was not translated yet; its calls are translated at the call from
    /// there on, and written down again once it binds another pipeline.
    /// The other lists are written down throughout.
    #[test]
    fn a_bake_waits_for_what_came_before_and_is_translated_at_the_call() {
        let _one = alone();
        let (mut a, mut b) = (begun(), begun());
        let (ra, rb) = (recording(&a), recording(&b));
        // Our thread translates nothing until a thread waits for it.
        let _worker = Worker::start(move || held(&ra.inner).waiters > 0 || held(&rb.inner).waiters > 0);
        b.put(TOPOLOGY, &[1]);
        b.hand_over();
        a.put(TOPOLOGY, &[2]);
        assert!(held(&LOG).is_empty());
        assert_eq!(a.bound_as(2, true, LONG), Bind::Waited);
        assert!(a.here);
        {
            let mut before = seen(TOPOLOGY);
            before.sort();
            assert_eq!(before, [(1, false), (2, false)]);
        }
        // The bake's draw: translated when the title makes the call, by its
        // thread.
        a.put(DRAW, &[3, 1, 0, 0]);
        assert_eq!(seen(DRAW), [(3, true)]);
        assert!(a.words.is_empty());
        // Another list meanwhile, and the bake's after another pipeline.
        b.put(TOPOLOGY, &[4]);
        assert_eq!(a.bound_as(2, false, LONG), Bind::Nothing);
        assert!(!a.here);
        a.put(TOPOLOGY, &[5]);
        assert_eq!(seen(TOPOLOGY).len(), 2);
        a.close();
        b.close();
        recording(&a).wait();
        recording(&b).wait();
        let all = seen(TOPOLOGY);
        assert_eq!(all.len(), 4);
        assert!(all.contains(&(4, false)) && all.contains(&(5, false)));
    }

    /// With the switch off a bind of the bake's pipeline waits for nothing
    /// and its draw is written down like any other, whatever is still to
    /// translate. Unset is off.
    #[test]
    fn with_the_switch_off_a_bake_waits_for_nothing() {
        let _one = alone();
        let mut a = begun();
        a.put(TOPOLOGY, &[1]);
        // (No thread of ours runs: a wait would last LONG.)
        a.hand_over();
        let began = Instant::now();
        assert_eq!(a.bound_as(0, true, LONG), Bind::Nothing);
        if std::env::var_os("VICTORY_THIN_BAKE").is_none() {
            assert_eq!(in_order(), 0);
            a.bound(PIPELINE);
        }
        assert!(!a.here);
        a.put(DRAW, &[3, 1, 0, 0]);
        assert!(began.elapsed() < LONG / 3);
        assert_eq!(a.words.len(), 5);
        assert!(held(&LOG).is_empty());
        assert_eq!(held(&recording(&a).inner).waiters, 0);
        run_of(&a);
    }

    /// A draw with another pipeline bound never waits, at 1 or at 2,
    /// whatever is still to translate.
    #[test]
    fn a_draw_that_is_not_the_bakes_never_waits() {
        let _one = alone();
        let (mut a, mut b) = (begun(), begun());
        a.put(TOPOLOGY, &[1]);
        a.hand_over();
        b.put(TOPOLOGY, &[2]);
        b.hand_over();
        // (No thread of ours runs: a wait would last LONG.)
        let began = Instant::now();
        for level in [1, 2] {
            assert_eq!(a.bound_as(level, false, LONG), Bind::Nothing);
            a.put(DRAW, &[3, 1, 0, 0]);
        }
        assert!(began.elapsed() < LONG / 3);
        assert!(!a.here);
        assert_eq!(a.words.len(), 10);
        assert!(held(&LOG).is_empty());
        run_of(&a);
        run_of(&b);
    }

    /// The wait gives up at its limit: the list's calls stay written down,
    /// and its later binds do not wait again, though they still find what
    /// was translated meanwhile.
    #[test]
    fn a_wait_gives_up_at_its_limit() {
        let _one = alone();
        let limit = Duration::from_millis(200);
        let mut a = begun();
        a.put(TOPOLOGY, &[1]);
        // No thread of ours runs: what the bind hands over is not translated.
        let began = Instant::now();
        assert_eq!(a.bound_as(1, true, limit), Bind::GaveUp);
        let took = began.elapsed();
        assert!(took >= limit && took < LONG / 3, "{took:?}");
        assert!(!a.here);
        a.put(DRAW, &[3, 1, 0, 0]);
        assert_eq!(a.words.len(), 5);
        assert!(held(&LOG).is_empty());
        // The limit is the recording's: nothing is left of it.
        let began = Instant::now();
        assert_eq!(a.bound_as(1, true, limit), Bind::GaveUp);
        assert!(began.elapsed() < limit, "{:?}", began.elapsed());
        assert!(!a.here);
        run_of(&a);
        assert_eq!(seen(DRAW), [(3, false)]);
        assert_eq!(a.bound_as(1, true, limit), Bind::AtOnce);
        assert!(a.here);
        // A new recording has its own.
        a.begin(0, std::ptr::null());
        assert_eq!((a.here, a.bake_waited), (false, 0));
    }

    /// What 1 and 2 are: at 1 only the list's own words are waited for; at
    /// 2 the other lists' too, and when only those are late the bake's
    /// calls are translated at the call all the same.
    #[test]
    fn other_lists_are_waited_for_at_two_only() {
        let _one = alone();
        let limit = Duration::from_millis(100);
        let (mut a, mut b, mut c) = (begun(), begun(), begun());
        a.hand_over();
        run_of(&a);
        c.hand_over();
        run_of(&c);
        // Not translated, and no thread of ours runs.
        b.put(TOPOLOGY, &[1]);
        b.hand_over();
        assert_eq!(c.bound_as(1, true, LONG), Bind::AtOnce);
        assert!(c.here);
        let began = Instant::now();
        assert_eq!(a.bound_as(2, true, limit), Bind::GaveUp);
        assert!(began.elapsed() >= limit);
        assert!(a.here);
        a.put(DRAW, &[7, 1, 0, 0]);
        assert_eq!(seen(DRAW), [(7, true)]);
        assert!(seen(TOPOLOGY).is_empty());
        run_of(&b);
    }

    /// A list the gate holds back is not waited for by another list's bake.
    #[test]
    fn a_list_held_back_is_not_waited_for() {
        let _one = alone();
        let (mut a, mut b) = (begun(), begun());
        a.hand_over();
        run_of(&a);
        b.put(TOPOLOGY, &[1]);
        b.hand_over();
        // As `Recording::park` leaves it.
        recording(&b).parked.store(1, Relaxed);
        let aside = BAKE[4].load(Relaxed);
        let began = Instant::now();
        assert_eq!(a.bound_as(2, true, LONG), Bind::AtOnce);
        assert!(began.elapsed() < LONG / 3);
        assert!(a.here);
        assert_eq!(BAKE[4].load(Relaxed) - aside, 1);
        assert!(seen(TOPOLOGY).is_empty());
        run_of(&b);
    }

    /// The bake's own list is not held back while its thread waits for it,
    /// and may be again after.
    #[test]
    fn the_bakes_own_list_is_not_held_back_while_its_thread_waits() {
        let _one = alone();
        let mut a = begun();
        let r = recording(&a);
        r.wanted.store(false, Release);
        a.put(TOPOLOGY, &[1]);
        a.hand_over();
        let waiter = {
            let r = r.clone();
            std::thread::spawn(move || r.caught_up(Instant::now() + LONG, true))
        };
        let began = Instant::now();
        while !r.bake_waits.load(Acquire) {
            assert!(began.elapsed() < LONG / 3);
            std::thread::yield_now();
        }
        assert!(!r.held_back());
        r.wanted.store(true, Release);
        run_of(&a);
        assert_eq!(waiter.join().unwrap(), Caught::Waited);
        assert!(!r.bake_waits.load(Acquire));
        assert_eq!(held(&r.inner).waiters, 0);
    }

    /// A list closed while its calls are translated at the call is
    /// translated to its end there: a submission finds it done.
    #[test]
    fn a_list_closed_at_the_call_is_done_there() {
        let _one = alone();
        let mut a = begun();
        a.hand_over();
        run_of(&a);
        assert_eq!(a.bound_as(1, true, LONG), Bind::AtOnce);
        a.put(DRAW, &[3, 1, 0, 0]);
        a.close();
        let r = recording(&a);
        assert!(r.done());
        let calls: Vec<(u64, bool)> = held(&LOG).iter().map(|c| (c.0, c.2)).collect();
        assert_eq!(calls, [(RESET, false), (DRAW, true), (CLOSE, true)]);
        r.submit();
        assert!(!held(&r.inner).pending);
        r.wait();
    }
}
