//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use crate::shadow::Shadow;

pub(super) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Whether the sends are taken out of the CPU sides beside the rest of the
/// submission's preparing, and how their list goes to the queue
/// (`VICTORY_CARD_BEFORE_FAST`, trustno1 PR #1375; off by default here,
/// on upstream).
///
/// - `0` (or unset): as before. The taking is done in `Host::card_before`,
///   and the list goes to the queue there, alone.
/// - `1`: the taking is begun there on threads of its own ([`begin`]) and
///   waited for at the end of the preparing ([`Ahead::taken`]), after the
///   compare's list, the heaps' records and the waiting slots; the list
///   goes to the queue then, still alone, right ahead of the submission's
///   lists ([`Ahead::send`]).
/// - `2`: as `1`, but the list is the first of the submission's own first
///   `ExecuteCommandLists` ([`Ahead::batched`]), as upstream has it: one
///   call fewer. vkd3d-proton moves the indirect patch work of every list
///   behind the last one with an `INDIRECT_ARGUMENT` barrier, or to the
///   start of the call if there is none: then ahead of this list, which
///   brings the title's bytes those lists may read.
///
/// With the relay the order of the queue ([`QUEUE_ORDER`]) is not held
/// from the taking to the list's sending: the send is numbered then, and
/// the order says it when the list is on the queue. A fetch sent meanwhile
/// is told the sends before it alone, which it did run behind.
/// (Off with `crate::host::upcheck`, whose looks are made with the list.)
/// (Off with hardware ray tracing, `VICTORY_NATIVE_RT=1`: the sidecar
/// builds from host copies a list part brought, right behind that part,
/// and a send taken out of the part's list has not been tried with it.)
pub(super) fn fast() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        fast_of(std::env::var("VICTORY_CARD_BEFORE_FAST").ok().as_deref(), crate::dxr::requested())
    })
}

/// [`fast`] for this value of `VICTORY_CARD_BEFORE_FAST` and of hardware
/// ray tracing.
fn fast_of(value: Option<&str>, native_rt: bool) -> u8 {
    let mode = match value.map(str::trim) {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    };
    if mode != 0 && native_rt {
        tracing::info!("VICTORY_CARD_BEFORE_FAST is off under VICTORY_NATIVE_RT=1: the sends stay in their lists");
        return 0;
    }
    mode
}

/// Threads of [`fast`]'s taking, beside the one that waits for it
/// (`VICTORY_SEND_THREADS`, 2; 1 to 8).
fn send_threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_SEND_THREADS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(2, |n| n.clamp(1, 8))
    })
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at % 4 == 0 && len % 4 == 0
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            name(&pso, || "victory: changed words sent to the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept (of the card's memory, with [`on_card`]).
fn kept() -> u64 {
    if on_card() { 256 << 20 } else { 768 << 20 }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    // By doubles, so that the next of about this size finds it: what
    // submissions send differs from frame to frame.
    let size = size.max(8 << 20).next_power_of_two();
    let mapped = if on_card() { host.mapped_card_buffer(size, false) } else { None };
    let (buffer, data) = match mapped {
        Some(made) => made,
        None => host.upload_buffer(size)?,
    };
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
    })
}

/// The submission has run.
pub(super) fn give_back(memory: Memory) {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(|m| m.size).sum::<u64>() > kept() {
        spare.remove(0);
    }
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides (with [`fast`]: of
/// beginning it and of waiting for it), and of those the microseconds
/// waited for it at the end of the preparing ([`Ahead::taken`]).
pub(super) static STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)]) -> Option<Own> {
    const INLINE_WORDS: usize = 2048;
    let began = std::time::Instant::now();
    pass(host)?;
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let is_short = |&(a, b): &(usize, usize)| short(a, b - a);
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    let mut total_moves = 0usize;
    let mut total_words = 0usize;
    let mut work: Vec<(usize, &[(usize, usize)], usize)> = Vec::new();
    for (_, ranges) in dirty {
        let mut long_count = 0usize;
        let mut words = 0usize;
        for &r in ranges.iter() {
            if is_short(&r) {
                words += (r.1 - r.0) / 4;
            } else {
                long_count += 1;
            }
        }
        let mut runs = if long_count > 0 { Vec::with_capacity(long_count) } else { Vec::new() };
        if long_count > 0 {
            for &r @ (a, b) in ranges.iter() {
                if !is_short(&r) {
                    runs.push((a, at, b - a));
                    at += ((b - a) as u64).next_multiple_of(16);
                }
            }
            total_moves += long_count;
        }
        copies.push(Copy { runs, pairs: (at, words as u32) });
        total_words += words;
        at += (words as u64 * 8).next_multiple_of(16);
    }
    if at == 0 {
        return None;
    }
    let memory = memory(host, at)?;
    let mut moves: Vec<(usize, usize, usize)> = if total_moves > 0 { Vec::with_capacity(total_moves) } else { Vec::new() };
    for ((shadow, ranges), copy) in dirty.iter().zip(&copies) {
        let from = shadow.card_data() as usize;
        for &(a, to, n) in &copy.runs {
            moves.push((from + a, memory.data + to as usize, n));
        }
        if copy.pairs.1 > 0 {
            // (80,000 runs of some words a frame: in pieces of work.)
            let mut to = memory.data + copy.pairs.0 as usize;
            if ranges.len() <= RUNS_AT_A_TIME {
                work.push((from, ranges.as_slice(), to));
            } else {
                for chunk in ranges.chunks(RUNS_AT_A_TIME) {
                    let words: usize = chunk.iter().filter(|r| is_short(r)).map(|r| (r.1 - r.0) / 4).sum();
                    if words > 0 {
                        work.push((from, chunk, to));
                        to += words * 8;
                    }
                }
            }
        }
    }
    let one = |i: usize| {
        let (from, ranges, to) = work[i];
        let mut to = to as *mut [u32; 2];
        for &r @ (a, b) in ranges {
            if !is_short(&r) {
                continue;
            }
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    if work.len() <= 1 || total_words < INLINE_WORDS {
        for i in 0..work.len() {
            one(i);
        }
    } else {
        crate::land::each_under(work.len(), &one);
    }
    STATS[0].fetch_add(moves.iter().map(|m| m.2 as u64).sum(), Ordering::Relaxed);
    STATS[1].fetch_add(moves.len() as u64, Ordering::Relaxed);
    STATS[2].fetch_add(total_words as u64, Ordering::Relaxed);
    crate::shadow::copy_all(moves);
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(Own { memory, copies })
}

/// Bytes of copies per piece of [`begin`]'s work.
const COPY_CHUNK: usize = 256 << 10;
/// Words of pairs per piece of [`begin`]'s work, about.
const SCATTER_WORDS_CHUNK: usize = 2048;
/// Below both, [`begin`] does the work itself: waking threads costs more.
const INLINE_COPY_BYTES: u64 = 32 << 10;
const INLINE_SCATTER_WORDS: u64 = 512;

/// A piece of [`begin`]'s work: copies `[start, end)` of `SendBatch::moves`,
/// or the pairs of the runs `[start, end)` of `SendBatch::scatters`, of the
/// CPU side at `from`, stored from `to` on.
enum SendChunk {
    Copies { start: usize, end: usize },
    Scatter { from: usize, to: usize, start: usize, end: usize },
}

/// [`begin`]'s work: copies (from, to, bytes), runs of pairs (offsets in
/// their copy), and the pieces they are cut in. The copies are held until
/// it is done.
struct SendBatch {
    _shadows: Vec<std::sync::Arc<Shadow>>,
    moves: Vec<(usize, usize, usize)>,
    scatters: Vec<(u32, u32)>,
    chunks: Vec<SendChunk>,
}

impl SendBatch {
    /// # Safety
    /// What `chunk` reads and writes is live memory, apart from whatever
    /// else is read or written meanwhile, until the batch is done.
    unsafe fn run_chunk(&self, chunk: &SendChunk) {
        match *chunk {
            SendChunk::Copies { start, end } => {
                for &(src, dst, len) in &self.moves[start..end] {
                    // SAFETY: the caller's.
                    unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len) };
                }
            }
            SendChunk::Scatter { from, to, start, end } => {
                let mut out = to as *mut [u32; 2];
                for &(a, b) in &self.scatters[start..end] {
                    for offset in (a..b).step_by(4) {
                        // SAFETY: the caller's; as in `take`.
                        unsafe {
                            let word = ((from + offset as usize) as *const u32).read_unaligned();
                            out.write([offset, word]);
                            out = out.add(1);
                        }
                    }
                }
            }
        }
    }

    /// Every piece on this thread.
    ///
    /// # Safety
    /// As [`Self::run_chunk`]'s, for every piece.
    unsafe fn run_inline(&self) {
        for chunk in &self.chunks {
            // SAFETY: the caller's.
            unsafe { self.run_chunk(chunk) };
        }
        flush_wc();
    }
}

/// What this core wrote to write-combined memory (the upload heap) is out
/// of its buffers before the work is said done.
#[inline]
fn flush_wc() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a fence, no memory access.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
}

/// A [`SendBatch`] being done: the next piece to take, the pieces not done,
/// and the word that all are.
struct SendJob {
    batch: SendBatch,
    next: std::sync::atomic::AtomicUsize,
    remaining: std::sync::atomic::AtomicUsize,
    done: (Mutex<bool>, std::sync::Condvar),
}

impl SendJob {
    fn new(batch: SendBatch) -> std::sync::Arc<Self> {
        let len = batch.chunks.len();
        std::sync::Arc::new(Self {
            batch,
            next: std::sync::atomic::AtomicUsize::new(0),
            remaining: std::sync::atomic::AtomicUsize::new(len),
            done: (Mutex::new(len == 0), std::sync::Condvar::new()),
        })
    }

    /// Takes pieces until none is left.
    fn help(&self) {
        let mut ran = 0usize;
        loop {
            let i = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(chunk) = self.batch.chunks.get(i) else {
                break;
            };
            // SAFETY: the pieces are apart; the CPU sides and the memory
            // are held until the [`Pending`] is finished.
            unsafe { self.batch.run_chunk(chunk) };
            ran += 1;
        }
        if ran > 0 {
            flush_wc();
            if self.remaining.fetch_sub(ran, Ordering::AcqRel) == ran {
                let mut done = self.done.0.lock().unwrap_or_else(|e| e.into_inner());
                *done = true;
                self.done.1.notify_all();
            }
        }
    }
}

/// [`fast`]'s threads: they wake for the latest job.
struct SendPool {
    state: Mutex<(u64, Option<std::sync::Arc<SendJob>>)>,
    woken: std::sync::Condvar,
}

fn send_pool() -> &'static SendPool {
    static POOL: OnceLock<&'static SendPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let pool: &'static SendPool = Box::leak(Box::new(SendPool {
            state: Mutex::new((0, None)),
            woken: std::sync::Condvar::new(),
        }));
        for i in 0..send_threads() {
            // (None made: the thread that waits does the work.)
            let _ = std::thread::Builder::new().name(format!("victory-send-{i}")).spawn(move || {
                let mut seen = 0u64;
                loop {
                    let job = {
                        let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
                        while state.0 == seen {
                            state = pool.woken.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                        seen = state.0;
                        state.1.clone()
                    };
                    if let Some(job) = job {
                        job.help();
                    }
                }
            });
        }
        pool
    })
}

/// Gives `batch` to [`fast`]'s threads.
fn dispatch_batch(batch: SendBatch) -> Pending {
    if batch.chunks.is_empty() {
        return Pending { job: None };
    }
    let n = batch.chunks.len();
    let job = SendJob::new(batch);
    let pool = send_pool();
    {
        let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 = state.0.wrapping_add(1);
        state.1 = Some(job.clone());
    }
    if n == 1 {
        pool.woken.notify_one();
    } else {
        pool.woken.notify_all();
    }
    Pending { job: Some(job) }
}

/// [`begin`]'s taking, under way. Finished (or dropped) before the CPU
/// sides it reads are written again and before its memory is read by the
/// card or let go.
pub(super) struct Pending {
    job: Option<std::sync::Arc<SendJob>>,
}

impl Pending {
    /// Helps, and waits until all of it is done.
    pub(super) fn finish(&mut self) {
        let Some(job) = self.job.take() else {
            return;
        };
        if job.remaining.load(Ordering::Acquire) == 0 {
            return;
        }
        job.help();
        for _ in 0..128 {
            if job.remaining.load(Ordering::Acquire) == 0 {
                return;
            }
            std::hint::spin_loop();
        }
        let mut done = job.done.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            done = job.done.1.wait(done).unwrap_or_else(|e| e.into_inner());
        }
        drop(done);
        // (Behind every thread's part.)
        let _ = job.remaining.load(Ordering::Acquire);
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.finish();
    }
}

/// [`take`], begun on [`fast`]'s threads: the same memory, laid out the
/// same way, and the same records, but the bytes are in it only when the
/// [`Pending`] is finished.
pub(super) fn begin(host: &Host, dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)]) -> Option<(Own, Pending)> {
    let began = std::time::Instant::now();
    pass(host)?;
    let is_short = |&(a, b): &(usize, usize)| short(a, b - a);
    // As in `take`: per copy its runs copied, then its pairs.
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    for (_, ranges) in dirty {
        let mut runs = Vec::new();
        let mut words = 0usize;
        for &r @ (a, b) in ranges.iter() {
            if is_short(&r) {
                words += (b - a) / 4;
            } else {
                runs.push((a, at, b - a));
                at += ((b - a) as u64).next_multiple_of(16);
            }
        }
        copies.push(Copy { runs, pairs: (at, words as u32) });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    if at == 0 {
        return None;
    }
    let memory = memory(host, at)?;
    let mut batch = SendBatch {
        _shadows: Vec::new(),
        moves: Vec::new(),
        scatters: Vec::new(),
        chunks: Vec::new(),
    };
    let (mut bytes, mut runs, mut words) = (0u64, 0u64, 0u64);
    // The piece of copies being filled: its first copy, its bytes.
    let (mut open, mut filled) = (0usize, 0usize);
    for ((shadow, ranges), copy) in dirty.iter().zip(&copies) {
        if copy.runs.is_empty() && copy.pairs.1 == 0 {
            continue;
        }
        batch._shadows.push(shadow.clone());
        let from = shadow.card_data() as usize;
        for &(a, to, n) in &copy.runs {
            runs += 1;
            bytes += n as u64;
            let (mut src, mut dst, mut left) = (from + a, memory.data + to as usize, n);
            while left > 0 {
                let part = left.min(COPY_CHUNK - filled);
                batch.moves.push((src, dst, part));
                (src, dst, left, filled) = (src + part, dst + part, left - part, filled + part);
                if filled == COPY_CHUNK {
                    batch.chunks.push(SendChunk::Copies { start: open, end: batch.moves.len() });
                    (open, filled) = (batch.moves.len(), 0);
                }
            }
        }
        if copy.pairs.1 > 0 {
            let mut to = memory.data + copy.pairs.0 as usize;
            let (mut first, mut n) = (batch.scatters.len(), 0usize);
            for &(a, b) in ranges.iter().filter(|r| is_short(r)) {
                batch.scatters.push((a as u32, b as u32));
                n += (b - a) / 4;
                if n >= SCATTER_WORDS_CHUNK {
                    batch.chunks.push(SendChunk::Scatter { from, to, start: first, end: batch.scatters.len() });
                    (to, first, words, n) = (to + n * 8, batch.scatters.len(), words + n as u64, 0);
                }
            }
            if first < batch.scatters.len() {
                batch.chunks.push(SendChunk::Scatter { from, to, start: first, end: batch.scatters.len() });
                words += n as u64;
            }
        }
    }
    if open < batch.moves.len() {
        batch.chunks.push(SendChunk::Copies { start: open, end: batch.moves.len() });
    }
    STATS[0].fetch_add(bytes, Ordering::Relaxed);
    STATS[1].fetch_add(runs, Ordering::Relaxed);
    STATS[2].fetch_add(words, Ordering::Relaxed);
    let pending = if bytes < INLINE_COPY_BYTES && words < INLINE_SCATTER_WORDS {
        // SAFETY: the ranges lie in the CPU sides and in the memory, apart.
        unsafe { batch.run_inline() };
        Pending { job: None }
    } else {
        dispatch_batch(batch)
    };
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some((Own { memory, copies }, pending))
}

/// With [`fast`] `2`, last in the sends' list: what it did is done, and
/// seen, before anything behind it starts. Lists in one `ExecuteCommandLists`
/// have no boundary between them, and the title's first list may write
/// what the sends write or the passes read (upstream has no barrier: on the
/// Radeon a shader's word was then lost under a send,
/// `upcheck::tests::declared_writes_beside_the_titles_own_stay`). A null
/// aliasing barrier is vkd3d-proton's full one; the next call's start was
/// that boundary before.
///
/// # Safety
/// An open list.
pub(super) unsafe fn all_done(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                pResourceBefore: std::mem::ManuallyDrop::new(None),
                pResourceAfter: std::mem::ManuallyDrop::new(None),
            }),
        },
    };
    // SAFETY: the caller's.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// The sends' number for a submission with [`fast`], with the relay: one
/// past every number given so far, whether the order of the queue says it
/// yet or not (`order`, what it says, held).
pub(super) fn number(order: u64) -> u64 {
    static GIVEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = order.max(GIVEN.load(Ordering::Relaxed)) + 1;
    GIVEN.store(n, Ordering::Relaxed);
    n
}

/// With [`fast`]: what `Host::card_before` leaves for the end of the
/// preparing: the taking under way, the list of the sends and hashes, and
/// the sends' number, which `order` (the order of the queue) is to say
/// when the list is on the queue. Dropped, it finishes the taking and puts
/// the list on the queue alone; the order says the number then, with or
/// without a list.
pub(super) struct Ahead {
    order: &'static Mutex<u64>,
    sent_as: u64,
    queue: ID3D12CommandQueue,
    pending: Option<Pending>,
    list: Option<ID3D12CommandList>,
}

impl Ahead {
    /// `sent_as`: 0 without the relay.
    pub(super) fn new(order: &'static Mutex<u64>, sent_as: u64, queue: &ID3D12CommandQueue) -> Ahead {
        Ahead {
            order,
            sent_as,
            queue: queue.clone(),
            pending: None,
            list: None,
        }
    }

    /// The taking under way.
    pub(super) fn taking(&mut self, pending: Pending) {
        self.pending = Some(pending);
    }

    /// The closed list that sends (and hashes again) what was taken.
    pub(super) fn list(&mut self, list: ID3D12CommandList) {
        self.list = Some(list);
    }

    /// Waits until what is taken is in the sends' memory: from here on its
    /// CPU sides may be written again.
    pub(super) fn taken(&mut self) {
        if let Some(mut pending) = self.pending.take() {
            let waiting = std::time::Instant::now();
            pending.finish();
            let us = waiting.elapsed().as_micros() as u64;
            STATS[3].fetch_add(us, Ordering::Relaxed);
            STATS[4].fetch_add(us, Ordering::Relaxed);
        }
    }

    /// `1`: the list goes to the queue alone, now; the order says the
    /// number with it.
    pub(super) fn send(self) {
        drop(self);
    }

    /// `2`: the list, to be the first of the submission's first
    /// `ExecuteCommandLists`, and the order to hold over that call.
    pub(super) fn batched(mut self) -> (Option<ID3D12CommandList>, Order) {
        self.taken();
        let list = self.list.take();
        let order = Order {
            order: self.order,
            sent_as: std::mem::take(&mut self.sent_as),
        };
        (list, order)
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.taken();
        let list = self.list.take();
        let mut order = (self.sent_as > 0).then(|| self.order.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(list) = list {
            // SAFETY: a closed list of ours; what it reads is held by its
            // plan and was filled above.
            unsafe { self.queue.ExecuteCommandLists(&[Some(list)]) };
        }
        if let Some(order) = order.as_mut() {
            **order = (**order).max(self.sent_as);
        }
    }
}

/// [`Ahead::batched`]'s number for the order of the queue: said when the
/// call that holds the list is made ([`Self::hold`]), or when dropped.
pub(super) struct Order {
    order: &'static Mutex<u64>,
    sent_as: u64,
}

impl Order {
    /// The order, saying the number, held until the guard is dropped:
    /// right behind the call that puts the list on the queue.
    pub(super) fn hold(mut self) -> Option<std::sync::MutexGuard<'static, u64>> {
        let sent_as = std::mem::take(&mut self.sent_as);
        (sent_as > 0).then(|| {
            let mut order = self.order.lock().unwrap_or_else(|e| e.into_inner());
            *order = (*order).max(sent_as);
            order
        })
    }
}

impl Drop for Order {
    fn drop(&mut self) {
        if self.sent_as > 0 {
            let mut order = self.order.lock().unwrap_or_else(|e| e.into_inner());
            *order = (*order).max(self.sent_as);
        }
    }
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)],
        looked: impl Fn(&Shadow) -> bool,
    ) {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, &self.memory.buffer, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            if copy.pairs.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            let hashed = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            if let Some(was) = state
                && hashed
                && (!copy.runs.is_empty() || copy.pairs.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.buffer.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
        }
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// The fast sends are what the switch says, and off under hardware ray
    /// tracing whatever it says.
    #[test]
    fn the_fast_sends_are_off_under_native_rt() {
        assert_eq!([fast_of(None, false), fast_of(Some("1"), false), fast_of(Some(" 2"), false), fast_of(Some("3"), false)], [0, 1, 2, 0]);
        assert_eq!([fast_of(None, true), fast_of(Some("1"), true), fast_of(Some("2"), true)], [0, 0, 0]);
    }

    // Upstream's (PR #1375), as they were.

    #[test]
    fn async_send_pool_copies_and_scatters_exact_bytes() {
        let len = (COPY_CHUNK * 3) + 1234;
        let src_a: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(37).wrapping_add(11) & 0xff) as u8).collect();
        let src_b: Vec<u8> = (0..8192usize).map(|i| (i.wrapping_mul(19).wrapping_add(7) & 0xff) as u8).collect();
        let mut dst = vec![0u8; len];

        // Pack multiple small moves in chunk 0, then single-move chunks and a partial tail.
        let mut moves = Vec::new();
        let mut chunks = Vec::new();
        let mut at = 0usize;
        for part in [300usize, 700, 1024] {
            moves.push((src_a.as_ptr() as usize + at, dst.as_mut_ptr() as usize + at, part));
            at += part;
        }
        chunks.push(SendChunk::Copies { start: 0, end: moves.len() });
        while at < len {
            let start = moves.len();
            let n = COPY_CHUNK.min(len - at);
            moves.push((src_a.as_ptr() as usize + at, dst.as_mut_ptr() as usize + at, n));
            chunks.push(SendChunk::Copies { start, end: moves.len() });
            at += n;
        }

        // Flatten scatter ranges from two distinct sources into one Vec and split across 3 chunks.
        let scatters = vec![(0u32, 64u32), (1024u32, 1088u32), (4096u32, 4112u32), (16u32, 48u32), (512u32, 576u32)];
        let words_of = |slice: &[(u32, u32)]| -> usize { slice.iter().map(|&(a, b)| ((b - a) / 4) as usize).sum() };
        let w0 = words_of(&scatters[0..2]);
        let w1 = words_of(&scatters[2..3]);
        let w2 = words_of(&scatters[3..5]);
        let mut pairs = vec![[0u32; 2]; w0 + w1 + w2];
        chunks.push(SendChunk::Scatter { from: src_a.as_ptr() as usize, to: pairs.as_mut_ptr() as usize, start: 0, end: 2 });
        chunks.push(SendChunk::Scatter { from: src_a.as_ptr() as usize, to: pairs.as_mut_ptr() as usize + w0 * 8, start: 2, end: 3 });
        chunks.push(SendChunk::Scatter {
            from: src_b.as_ptr() as usize,
            to: pairs.as_mut_ptr() as usize + (w0 + w1) * 8,
            start: 3,
            end: 5,
        });

        let mut pending = dispatch_batch(SendBatch { _shadows: Vec::new(), moves, scatters: scatters.clone(), chunks });
        pending.finish();
        assert_eq!(dst, src_a);

        let mut idx = 0usize;
        for &(a, b) in &scatters[0..3] {
            for off in (a..b).step_by(4) {
                let expected = u32::from_le_bytes(src_a[off as usize..off as usize + 4].try_into().unwrap());
                assert_eq!(pairs[idx], [off, expected]);
                idx += 1;
            }
        }
        for &(a, b) in &scatters[3..5] {
            for off in (a..b).step_by(4) {
                let expected = u32::from_le_bytes(src_b[off as usize..off as usize + 4].try_into().unwrap());
                assert_eq!(pairs[idx], [off, expected]);
                idx += 1;
            }
        }
        assert_eq!(idx, pairs.len());
    }

    #[test]
    fn pending_drop_completes_before_buffers_drop() {
        let len = COPY_CHUNK * 2;
        let src: Vec<u8> = (0..len).map(|i| (i ^ 0x5a) as u8).collect();
        let mut dst = vec![0u8; len];
        let moves = vec![
            (src.as_ptr() as usize, dst.as_mut_ptr() as usize, COPY_CHUNK),
            (src.as_ptr() as usize + COPY_CHUNK, dst.as_mut_ptr() as usize + COPY_CHUNK, COPY_CHUNK),
        ];
        let chunks = vec![SendChunk::Copies { start: 0, end: 1 }, SendChunk::Copies { start: 1, end: 2 }];
        {
            let _pending = dispatch_batch(SendBatch { _shadows: Vec::new(), moves, scatters: Vec::new(), chunks });
        }
        assert_eq!(dst, src);
    }

    #[test]
    fn flattened_batch_inline_and_empty_boundaries() {
        let mut empty = dispatch_batch(SendBatch { _shadows: Vec::new(), moves: Vec::new(), scatters: Vec::new(), chunks: Vec::new() });
        empty.finish();

        let src: Vec<u8> = (0..1024usize).map(|i| (i.wrapping_mul(29) & 0xff) as u8).collect();
        let mut dst = vec![0u8; 1024];
        let moves = vec![
            (src.as_ptr() as usize, dst.as_mut_ptr() as usize, 256),
            (src.as_ptr() as usize + 256, dst.as_mut_ptr() as usize + 256, 512),
            (src.as_ptr() as usize + 768, dst.as_mut_ptr() as usize + 768, 256),
        ];
        let scatters = vec![(0u32, 16u32), (128u32, 144u32), (512u32, 520u32)];
        let mut pairs = vec![[0u32; 2]; 10];
        let batch = SendBatch {
            _shadows: Vec::new(),
            moves,
            scatters: scatters.clone(),
            chunks: vec![
                SendChunk::Copies { start: 0, end: 2 },
                SendChunk::Copies { start: 2, end: 3 },
                SendChunk::Scatter { from: src.as_ptr() as usize, to: pairs.as_mut_ptr() as usize, start: 0, end: 1 },
                SendChunk::Scatter { from: src.as_ptr() as usize, to: pairs.as_mut_ptr() as usize + 4 * 8, start: 1, end: 3 },
            ],
        };
        // SAFETY: `src`, `dst`, and `pairs` are live and disjoint.
        unsafe { batch.run_inline() };
        assert_eq!(dst, src);

        let mut idx = 0usize;
        for (a, b) in scatters {
            for off in (a..b).step_by(4) {
                let expected = u32::from_le_bytes(src[off as usize..off as usize + 4].try_into().unwrap());
                assert_eq!(pairs[idx], [off, expected]);
                idx += 1;
            }
        }
        assert_eq!(idx, pairs.len());
    }

    // Ours: the overlapped taking against `take`, on the card.

    /// The card side's bytes before a send.
    const OLD: u8 = 0x5c;

    /// A test's copies in the card's memory: each with its CPU side and
    /// its card side mapped, and the ranges that go up.
    struct Copies {
        dirty: Vec<(Arc<Shadow>, crate::shadow::DirtyRanges)>,
        sides: Vec<(*mut u8, *mut u8, usize)>,
    }

    /// The CPU side's byte `i` of copy `c`, round `r`.
    fn byte(c: usize, i: usize, r: u8) -> u8 {
        (i.wrapping_mul(31) ^ (i >> 9) ^ (c << 5)) as u8 ^ r
    }

    /// `big`: runs past a piece of work's size, more runs of words than
    /// `take` does at a time, and pairs in several pieces; else few bytes,
    /// which `begin` takes on its own thread. Each with a copy that sends
    /// nothing (as one whose hashes are made whole).
    fn copies(host: &Host, big: bool) -> Option<Copies> {
        let mut plans: Vec<(usize, Vec<(usize, usize)>)> = Vec::new();
        if big {
            let mut ranges = vec![(0, COPY_CHUNK + 12_345), (COPY_CHUNK + 20_000, COPY_CHUNK + 20_001), (COPY_CHUNK + 20_003, COPY_CHUNK + 20_259)];
            ranges.extend((0..6000).map(|k| (1 << 20) + k * 64).map(|a| (a, a + 8 + 4 * (a / 64 % 3))));
            ranges.push((2 << 20, (2 << 20) + 256));
            ranges.push(((3 << 20) + 2, (3 << 20) + 6));
            plans.push((4 << 20, ranges));
            plans.push((1 << 20, Vec::new()));
            plans.push((64 << 10, (0..40).map(|k| (k * 1024, k * 1024 + 4)).chain([(50_000, 60_000)]).collect()));
        } else {
            plans.push((64 << 10, vec![(16, 32), (100, 200), (4096, 4096 + 256), (8000, 9000)]));
            plans.push((64 << 10, Vec::new()));
        }
        let mut out = Copies { dirty: Vec::new(), sides: Vec::new() };
        for (c, (len, ranges)) in plans.into_iter().enumerate() {
            let (card, on_card) = host.shared_buffer(len as u64)?;
            let (staging, data) = host.shared_buffer(len as u64)?;
            // (Title memory it stands for: never read here.)
            let title = 0x7e00_0000_0000u64 + ((c as u64) << 28);
            out.dirty.push((crate::shadow::card_copy_for_tests(card, staging, data, title, len as u64), Arc::new(ranges)));
            out.sides.push((data, on_card, len));
        }
        out.round(1);
        Some(out)
    }

    impl Copies {
        /// CPU sides of round `r`, card sides as before any send.
        fn round(&self, r: u8) {
            for (c, &(data, on_card, len)) in self.sides.iter().enumerate() {
                // SAFETY: mappings of `len` bytes, nothing on the card at them.
                unsafe {
                    for i in 0..len {
                        data.add(i).write(byte(c, i, r));
                    }
                    on_card.write_bytes(OLD, len);
                }
            }
        }

        /// The CPU sides written again where they are sent from, as a
        /// later refresh or a placed copy does once the sends are taken.
        fn written_again(&self) {
            for ((_, ranges), &(data, _, _)) in self.dirty.iter().zip(&self.sides) {
                for &(a, b) in ranges.iter() {
                    // SAFETY: inside the mapping.
                    unsafe { data.add(a).write_bytes(0xa5, b - a) };
                }
            }
        }

        /// What the card sides must hold after round `r`'s send.
        fn wanted(&self, r: u8) -> Vec<Vec<u8>> {
            self.dirty
                .iter()
                .zip(&self.sides)
                .enumerate()
                .map(|(c, ((_, ranges), &(_, _, len)))| {
                    let mut want = vec![OLD; len];
                    for &(a, b) in ranges.iter() {
                        (a..b).for_each(|i| want[i] = byte(c, i, r));
                    }
                    want
                })
                .collect()
        }

        /// What the card sides hold.
        fn card(&self) -> Vec<Vec<u8>> {
            // SAFETY: mappings of `len` bytes; the card is done with them.
            self.sides.iter().map(|&(_, on_card, len)| unsafe { std::slice::from_raw_parts(on_card, len) }.to_vec()).collect()
        }
    }

    /// The sends' list, as `Host::card_before` records it (the copies have
    /// no hashes: the passes behind are another matter), with [`fast`]'s
    /// `2` (`batched`) ending in [`all_done`].
    fn recorded(host: &Host, own: &Own, dirty: &[(Arc<Shadow>, crate::shadow::DirtyRanges)], batched: bool) -> (Prelude, ID3D12CommandList) {
        let prelude = host.make_prelude().expect("a host list");
        // SAFETY: a new list; live buffers.
        let list = unsafe {
            prelude.0.Reset().unwrap();
            prelude.1.Reset(&prelude.0, None).unwrap();
            own.record(host, &prelude.1, dirty, |_| false);
            if batched {
                all_done(&prelude.1);
            }
            prelude.1.Close().unwrap();
            prelude.1.cast::<ID3D12CommandList>().unwrap()
        };
        (prelude, list)
    }

    /// A fetch of the first copy's card side, as the relay's on the drawing
    /// queue: put on the queue under the order of the queue, which says the
    /// sends it ran behind. The list (to wait for before its bytes are read)
    /// and the order it saw.
    fn fetch(host: &Host, order: &Mutex<u64>, copies: &Copies, into: &ID3D12Resource) -> (Prelude, u64) {
        let prelude = host.make_prelude().expect("a host list");
        let len = copies.sides[0].2 as u64;
        // SAFETY: a new list; live buffers.
        unsafe {
            prelude.0.Reset().unwrap();
            prelude.1.Reset(&prelude.0, None).unwrap();
            prelude.1.CopyBufferRegion(into, 0, &copies.dirty[0].0.buffer, 0, len);
            prelude.1.Close().unwrap();
            let list = prelude.1.cast::<ID3D12CommandList>().unwrap();
            let order = order.lock().unwrap();
            host.queue.ExecuteCommandLists(&[Some(list)]);
            let after = *order;
            drop(order);
            (prelude, after)
        }
    }

    /// Until the card has done everything put on the queue so far.
    fn finished(host: &Host) {
        // SAFETY: a fence and an event of our own.
        unsafe {
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            host.queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            assert_eq!(WaitForSingleObject(event, 60_000), windows::Win32::Foundation::WAIT_OBJECT_0, "the card did not finish");
            let _ = windows::Win32::Foundation::CloseHandle(event);
        }
    }

    /// The first copy's bytes as a fetch found them.
    fn fetched(at: *mut u8, copies: &Copies) -> Vec<u8> {
        // SAFETY: a mapping of the copy's length; the card is done with it.
        unsafe { std::slice::from_raw_parts(at, copies.sides[0].2) }.to_vec()
    }

    /// `VICTORY_CARD_BEFORE_FAST` against `0`, on the same input: the card
    /// sides end with the same bytes, those of the CPU sides when the sends
    /// were taken (not those written after `Ahead::taken`); a fetch put on
    /// the queue while they are being taken is told the sends before them
    /// and runs ahead of them; one put there after the sends' list is told
    /// them and runs behind it; and so does a list behind it in the same
    /// call (`2`). A copy with nothing to send is left alone.
    #[test]
    fn overlapped_sends_reach_the_card_as_the_serial_ones() {
        let Some(host) = crate::host::host() else {
            return; // no host GPU
        };
        static ORDER: Mutex<u64> = Mutex::new(0);
        for big in [true, false] {
            let Some(copies) = copies(host, big) else {
                return;
            };
            let wanted = copies.wanted(1);
            let len = copies.sides[0].2 as u64;
            let (into, into_data) = host.shared_buffer(len).unwrap();

            // `0`: the order held from the taking to the list's sending.
            let serial = {
                let mut order = ORDER.lock().unwrap();
                *order += 1;
                let own = take(host, &copies.dirty).expect("sends");
                let (_list, list) = recorded(host, &own, &copies.dirty, false);
                // SAFETY: a closed list of ours; its memory is held.
                unsafe { host.queue.ExecuteCommandLists(&[Some(list)]) };
                drop(order);
                finished(host);
                give_back(own.memory());
                copies.card()
            };
            assert!(serial == wanted, "the serial sends (big: {big})");

            for mode in [1u8, 2, 0] {
                copies.round(1);
                let said = *ORDER.lock().unwrap();
                let sent_as = number(said);
                assert!(sent_as > said);
                let mut ahead = Ahead::new(&ORDER, sent_as, &host.queue);
                let (own, pending) = begin(host, &copies.dirty).expect("sends");
                ahead.taking(pending);
                let (_list, list) = recorded(host, &own, &copies.dirty, mode == 2);
                ahead.list(list);
                // A fetch while they are taken: ahead of them.
                let (_ahead_of, after) = fetch(host, &ORDER, &copies, &into);
                assert_eq!(after, said, "mode {mode}, big: {big}");
                ahead.taken();
                copies.written_again();
                let (_behind, after) = match mode {
                    1 => {
                        ahead.send();
                        fetch(host, &ORDER, &copies, &into)
                    }
                    2 => {
                        // The submission's first call: the sends' list, then
                        // one of its own that reads what they brought.
                        let (sends, order) = ahead.batched();
                        let title = host.make_prelude().unwrap();
                        // SAFETY: new lists; live buffers.
                        unsafe {
                            title.0.Reset().unwrap();
                            title.1.Reset(&title.0, None).unwrap();
                            title.1.CopyBufferRegion(&into, 0, &copies.dirty[0].0.buffer, 0, len);
                            title.1.Close().unwrap();
                            let held = order.hold();
                            host.queue.ExecuteCommandLists(&[sends, Some(title.1.cast().unwrap())]);
                            drop(held);
                        }
                        let after = *ORDER.lock().unwrap();
                        (title, after)
                    }
                    // Dropped, as an early way out of `card_before`: sent then.
                    _ => {
                        drop(ahead);
                        fetch(host, &ORDER, &copies, &into)
                    }
                };
                assert_eq!(after, sent_as, "mode {mode}, big: {big}");
                finished(host);
                assert!(fetched(into_data, &copies) == wanted[0], "what ran behind the sends' list, mode {mode} (big: {big})");
                give_back(own.memory());
                let card = copies.card();
                for (c, (got, want)) in card.iter().zip(&serial).enumerate() {
                    let first = got.iter().zip(want).position(|(a, b)| a != b);
                    assert!(first.is_none(), "copy {c}, mode {mode} (big: {big}): first difference at {first:?}");
                }
            }
            // The first fetch of each round ran ahead of the sends: what the
            // card side held before them. (Checked once: its bytes are in
            // `into` only until the next fetch.)
            copies.round(1);
            let sent_as = number(*ORDER.lock().unwrap());
            let mut ahead = Ahead::new(&ORDER, sent_as, &host.queue);
            let (own, pending) = begin(host, &copies.dirty).expect("sends");
            ahead.taking(pending);
            let (_list, list) = recorded(host, &own, &copies.dirty, false);
            ahead.list(list);
            let (_ahead_of, _) = fetch(host, &ORDER, &copies, &into);
            finished(host);
            assert!(fetched(into_data, &copies).iter().all(|&b| b == OLD), "a fetch put on the queue before the sends' list ran ahead of it");
            ahead.send();
            finished(host);
            give_back(own.memory());
        }
    }

    /// Without the relay (number 0) the order of the queue is not touched,
    /// and an `Order` never held says its number when dropped.
    #[test]
    fn the_order_says_only_numbered_sends() {
        let Some(host) = crate::host::host() else {
            return; // no host GPU
        };
        static ORDER: Mutex<u64> = Mutex::new(7);
        let ahead = Ahead::new(&ORDER, 0, &host.queue);
        ahead.send();
        assert_eq!(*ORDER.lock().unwrap(), 7);
        let (list, order) = Ahead::new(&ORDER, 0, &host.queue).batched();
        assert!(list.is_none());
        assert!(order.hold().is_none());
        assert_eq!(*ORDER.lock().unwrap(), 7);
        let n = number(*ORDER.lock().unwrap());
        assert!(n >= 8);
        let (_, order) = Ahead::new(&ORDER, n, &host.queue).batched();
        assert_eq!(*ORDER.lock().unwrap(), 7, "not before the call");
        drop(order);
        assert_eq!(*ORDER.lock().unwrap(), n);
        // Numbers given and not yet said are not given again.
        let m = number(*ORDER.lock().unwrap());
        assert!(m > n && number(*ORDER.lock().unwrap()) > m);
    }
}
