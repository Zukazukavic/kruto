//! SHAPE's XMA decoder, as the title sees it: enabled XMA contexts are decoded on a thread of
//! ours into their output rings, the way the processor does. The bitstream decoder itself is
//! not here: it is a hook ([`set_codec`]) that a build may fill. Without one, contexts are left
//! alone as before (their rings are never written: XMA voices stay silent).
//!
//! An XMA context is 16 words in the context array (`AcpHalAllocateShapeContexts`, kind 4).
//! The fields used, as VIctory documents them (facts only; see `docs/audio.md`):
//!
//! | word | bits | field |
//! |------|------|-------|
//! | 0 | 0-11 | input 0 size in 2 KiB packets |
//! | 0 | 12-19 | loops left (255: forever) |
//! | 0 | 20-21 | which inputs are valid |
//! | 0 | 22-26 | output ring size in 256-byte blocks |
//! | 0 | 27-31 | write block (ours) |
//! | 1 | 0-11 | input 1 size |
//! | 1 | 12-13 | subframes of the loop's last frame kept, minus one |
//! | 1 | 17-19 | subframes skipped at the loop's start |
//! | 1 | 24-26 | subframes skipped at the stream's start |
//! | 1 | 27-28 | sample rate: 24, 32, 44.1, 48 kHz |
//! | 1 | 29 | stereo |
//! | 1 | 31 | output writable (cleared by us when the ring is full) |
//! | 2 | 0-25 | read position in bits; 26-30 error status; 31 error |
//! | 3 | 0-25 | loop start in bits |
//! | 4 | 0-25 | loop end in bits; 31 current input |
//! | 5, 6 | | device addresses of inputs 0 and 1 |
//! | 7 | | device address of the output ring |
//! | 9 | 0-4 | read block (the title's, moved by command 18) |
//!
//! The ring holds 16-bit PCM, channels interleaved. Commands (HAL `SubmitCommand`, data words):
//! 5 enable context `w0`, 6 enable every context set in the bit mask `w0..`, 7 and 8 disable
//! likewise, 18 advance context `w0`'s read block by `w1`.
//!
//! Shortcut: a context decodes from a cold decoder when enabled; the overlap buffer (word 8)
//! that titles carry between consecutive contexts of one voice is not used.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock};
use std::time::Duration;

pub const PACKET_BYTES: usize = 2048;
/// Samples per channel in a subframe, the unit of skips and loop ends.
pub const SUBFRAME: usize = 128;
const BLOCK_BYTES: usize = 256;
/// 16-bit samples in one ring block (all channels).
const BLOCK_SAMPLES: usize = BLOCK_BYTES / 2;
const RATES: [u32; 4] = [24_000, 32_000, 44_100, 48_000];
/// Error status: the input ran out.
const INPUT_ENDED: u32 = 4;
/// Frames decoded per block at most before a voice yields (a voice whose frames decode to
/// nothing cannot hold the pass).
const STEPS_PER_BLOCK: usize = 8;

pub const CMD_ENABLE: u32 = 5;
pub const CMD_ENABLE_MASK: u32 = 6;
pub const CMD_DISABLE: u32 = 7;
pub const CMD_DISABLE_MASK: u32 = 8;
pub const CMD_ADVANCE_READ: u32 = 18;

// ------------------------------------------------------------------ the hook

/// One frame's bits, gathered out of its packets.
pub struct Frame {
    /// From the frame's length field on, most significant bit first.
    pub data: Vec<u8>,
    pub bits: usize,
    /// Bit offset in the input where it starts, and where the next frame starts (`None` when
    /// the input has no further frame).
    pub start: usize,
    pub next: Option<usize>,
}

/// An XMA frame decoder for one context.
pub trait Decoder: Send {
    /// Appends the frame's samples (interleaved); false if the frame did not decode (whatever
    /// it appended stands).
    fn decode(&mut self, frame: &Frame, out: &mut Vec<i16>) -> bool;
    /// Appends what the overlap still holds and forgets it.
    fn flush(&mut self, out: &mut Vec<i16>);
}

/// The XMA bitstream: packet framing and frame decoding.
pub trait Codec: Sync {
    /// The bit, counted from the packet's payload (after its 32-bit header), where the first
    /// frame starting in the packet at the beginning of `input` begins.
    fn first_frame_bit(&self, input: &[u8]) -> Option<usize>;
    /// The frame starting at bit `at` of `input` (whole packets of one stream).
    fn read_frame(&self, input: &[u8], at: usize) -> Option<Frame>;
    fn decoder(&self, channels: usize, rate: u32) -> Box<dyn Decoder>;
}

static CODEC: OnceLock<&'static dyn Codec> = OnceLock::new();

/// Installs the XMA decoder; false if one was installed already.
pub fn set_codec(c: &'static dyn Codec) -> bool {
    CODEC.set(c).is_ok()
}

fn codec() -> Option<&'static dyn Codec> {
    CODEC.get().copied()
}

// ------------------------------------------------------------------ contexts

/// The words of one context in title memory, read and written as the hardware does (volatile;
/// the title touches them at the same time).
#[derive(Clone, Copy)]
struct Ctx(*mut u32);

impl Ctx {
    fn word(self, w: usize) -> u32 {
        // SAFETY: one of the 16 words of a context in the live context array.
        unsafe { self.0.add(w).read_volatile() }
    }
    fn set_word(self, w: usize, v: u32) {
        // SAFETY: as above.
        unsafe { self.0.add(w).write_volatile(v) }
    }
    fn bits(self, w: usize, lo: u32, n: u32) -> u32 {
        (self.word(w) >> lo) & ((1u32 << n) - 1)
    }
    fn set_bits(self, w: usize, lo: u32, n: u32, v: u32) {
        let mask = ((1u32 << n) - 1) << lo;
        self.set_word(w, (self.word(w) & !mask) | ((v << lo) & mask));
    }

    fn channels(self) -> usize {
        1 + self.bits(1, 29, 1) as usize
    }
    fn rate(self) -> u32 {
        RATES[self.bits(1, 27, 2) as usize]
    }
    fn ring_blocks(self) -> u32 {
        self.bits(0, 22, 5)
    }
    fn writable(self) -> bool {
        self.bits(1, 31, 1) == 1
    }
    fn set_writable(self, on: bool) {
        self.set_bits(1, 31, 1, on as u32)
    }
    fn write_block(self) -> u32 {
        self.bits(0, 27, 5)
    }
    fn set_write_block(self, b: u32) {
        self.set_bits(0, 27, 5, b)
    }
    fn read_block(self) -> u32 {
        self.bits(9, 0, 5)
    }
    fn set_read_block(self, b: u32) {
        self.set_bits(9, 0, 5, b)
    }
    fn valid_inputs(self) -> u32 {
        self.bits(0, 20, 2)
    }
    fn drop_input(self, i: u32) {
        self.set_bits(0, 20 + i, 1, 0)
    }
    fn current_input(self) -> u32 {
        self.bits(4, 31, 1)
    }
    fn set_current_input(self, i: u32) {
        self.set_bits(4, 31, 1, i)
    }
    /// Device address (packet aligned) and size in packets of input `i`.
    fn input(self, i: u32) -> (u32, u32) {
        match i {
            0 => (self.word(5) & !0x7FF, self.bits(0, 0, 12)),
            _ => (self.word(6) & !0x7FF, self.bits(1, 0, 12)),
        }
    }
    fn read_bit(self) -> usize {
        self.bits(2, 0, 26) as usize
    }
    fn set_read_bit(self, b: usize) {
        self.set_bits(2, 0, 26, b as u32)
    }
    fn error_status(self) -> u32 {
        self.bits(2, 26, 5)
    }
    fn clear_error(self) {
        self.set_bits(2, 26, 6, 0)
    }
    fn set_ended(self) {
        self.set_bits(2, 26, 5, INPUT_ENDED);
        self.set_bits(2, 31, 1, 1);
    }
    fn loops_left(self) -> u32 {
        self.bits(0, 12, 8)
    }
    fn set_loops_left(self, n: u32) {
        self.set_bits(0, 12, 8, n)
    }
    fn loop_start(self) -> usize {
        self.bits(3, 0, 26) as usize
    }
    fn loop_end(self) -> usize {
        self.bits(4, 0, 26) as usize
    }
    fn loop_end_subframes(self) -> usize {
        self.bits(1, 12, 2) as usize + 1
    }
    fn loop_skip_subframes(self) -> usize {
        self.bits(1, 17, 3) as usize
    }
    fn start_skip_subframes(self) -> usize {
        self.bits(1, 24, 3) as usize
    }
}

/// An enabled context's decoding state.
struct Voice {
    decoder: Option<Box<dyn Decoder>>,
    /// Decoded samples not yet in the ring (interleaved).
    pending: VecDeque<i16>,
    /// Samples per channel still to drop from the front of the next frames.
    skip: usize,
    /// The inputs ran out and the tail was flushed; waiting for a new input.
    ended: bool,
}

struct Contexts {
    /// Host address of the context array, and one slot per context (each its own lock, so a
    /// command for one voice never waits for another to decode).
    array: usize,
    voices: Vec<Mutex<Option<Voice>>>,
}

static CONTEXTS: RwLock<Contexts> = RwLock::new(Contexts {
    array: 0,
    voices: Vec::new(),
});

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The XMA context array changed: `count` contexts at host address `array` (0 when released).
pub fn set_array(array: usize, count: u32) {
    let mut c = CONTEXTS.write().unwrap_or_else(|e| e.into_inner());
    c.array = array;
    c.voices = (0..count).map(|_| Mutex::new(None)).collect();
    crate::audio_out::XMA_VOICES.store(0, Ordering::Relaxed);
}

impl Contexts {
    fn ctx(&self, i: u32) -> Option<Ctx> {
        ((i as usize) < self.voices.len() && self.array != 0)
            .then(|| Ctx((self.array + i as usize * 64) as *mut u32))
    }

    fn enable(&self, i: u32) {
        let Some(c) = self.ctx(i) else { return };
        let mut v = lock(&self.voices[i as usize]);
        c.clear_error();
        if v.is_none() {
            crate::audio_out::XMA_VOICES.fetch_add(1, Ordering::Relaxed);
        }
        *v = Some(Voice {
            decoder: None,
            pending: VecDeque::new(),
            skip: c.start_skip_subframes() * SUBFRAME,
            ended: false,
        });
    }

    fn disable(&self, i: u32) {
        if self.ctx(i).is_some() && lock(&self.voices[i as usize]).take().is_some() {
            crate::audio_out::XMA_VOICES.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn advance_read(&self, i: u32, blocks: u32) {
        let Some(c) = self.ctx(i) else { return };
        // The decoder thread writes the same words: under the voice's lock.
        let _v = lock(&self.voices[i as usize]);
        let size = c.ring_blocks().max(1);
        c.set_read_block((c.read_block() % size + blocks % size) % size);
        if blocks > 0 {
            c.set_writable(true);
        }
    }

    /// Fills every enabled context's ring as far as it has room.
    fn pump(&self, codec: &dyn Codec) {
        for i in 0..self.voices.len() as u32 {
            let Some(c) = self.ctx(i) else { continue };
            if let Some(v) = lock(&self.voices[i as usize]).as_mut() {
                fill(codec, i, c, v);
            }
        }
    }
}

/// Writes whole blocks into the ring until it is full or the input has nothing more. A short
/// last block (the stream's end) is padded with silence.
fn fill(codec: &dyn Codec, index: u32, c: Ctx, v: &mut Voice) {
    let size = c.ring_blocks();
    if size == 0 {
        return;
    }
    while c.writable() {
        let mut steps = 0;
        while v.pending.len() < BLOCK_SAMPLES && steps < STEPS_PER_BLOCK && step(codec, c, v) {
            steps += 1;
        }
        let have = v.pending.len();
        if have == 0 || (have < BLOCK_SAMPLES && !v.ended) {
            return;
        }
        let block = c.write_block() % size;
        let at = c.word(7).wrapping_add(block * BLOCK_BYTES as u32);
        let Some(out) = crate::acphal::device_bytes(at, BLOCK_BYTES) else {
            return;
        };
        let mut loud = false;
        for k in 0..BLOCK_SAMPLES {
            let s = v.pending.pop_front().unwrap_or(0);
            loud |= s != 0;
            // SAFETY: `out` holds BLOCK_BYTES bytes of the ring.
            unsafe {
                out.add(k * 2)
                    .cast::<[u8; 2]>()
                    .write_unaligned(s.to_le_bytes())
            };
        }
        if loud {
            crate::audio_out::first_sound(crate::audio_out::Producer::Xma, || {
                format!(
                    "XMA (context {index}, {} channel(s), {} Hz)",
                    c.channels(),
                    c.rate()
                )
            });
        }
        let next = (block + 1) % size;
        c.set_write_block(next);
        if next == c.read_block() % size {
            c.set_writable(false);
        }
    }
}

/// Decodes the next frame into `v.pending`; false when there is nothing to decode.
fn step(codec: &dyn Codec, c: Ctx, v: &mut Voice) -> bool {
    let valid = c.valid_inputs();
    if v.ended {
        // The title may hand over another input while the context stays enabled.
        if valid == 0 {
            return false;
        }
        v.ended = false;
        if c.error_status() == INPUT_ENDED {
            c.clear_error();
        }
    }
    let mut cur = c.current_input();
    if valid & (1 << cur) == 0 {
        if valid & (1 << (cur ^ 1)) == 0 {
            // Both inputs used up: the overlap's tail, then nothing.
            if let Some(d) = v.decoder.as_mut() {
                let mut tail = Vec::new();
                d.flush(&mut tail);
                v.pending.extend(tail);
            }
            v.ended = true;
            c.set_ended();
            return !v.pending.is_empty();
        }
        cur ^= 1;
        c.set_current_input(cur);
        c.set_read_bit(0);
    }
    let (address, packets) = c.input(cur);
    let Some(input) = crate::acphal::device_bytes(address, packets as usize * PACKET_BYTES) else {
        c.drop_input(cur);
        return true;
    };
    // SAFETY: `device_bytes` checked that one heap region holds all of it.
    let input = unsafe { std::slice::from_raw_parts(input, packets as usize * PACKET_BYTES) };
    let mut at = c.read_bit();
    if at < 32 {
        at = 32 + codec.first_frame_bit(input).unwrap_or(0);
    }
    let Some(frame) = codec.read_frame(input, at) else {
        c.drop_input(cur);
        return true;
    };
    let channels = c.channels();
    let decoder = v
        .decoder
        .get_or_insert_with(|| codec.decoder(channels, c.rate()));
    let mut pcm = Vec::with_capacity(512 * channels);
    crate::audio_out::XMA_FRAMES.fetch_add(1, Ordering::Relaxed);
    if !decoder.decode(&frame, &mut pcm) {
        crate::audio_out::XMA_BAD_FRAMES.fetch_add(1, Ordering::Relaxed);
    }
    let mut next = frame.next;
    // The loop's last frame: the frame that starts at the loop end, or that contains it.
    let end = c.loop_end();
    let last_of_loop = end != 0
        && (frame.start == end || (frame.start < end && frame.next.is_none_or(|n| end < n)));
    let loops = c.loops_left();
    let looping = loops > 0 && last_of_loop;
    if looping {
        pcm.truncate(c.loop_end_subframes() * SUBFRAME * channels);
        next = Some(c.loop_start());
        if loops != 255 {
            c.set_loops_left(loops - 1);
        }
    }
    // What is left to skip belongs to this frame (the stream's first, or a loop's first).
    let drop = (v.skip * channels).min(pcm.len());
    v.skip -= drop / channels;
    v.pending.extend(&pcm[drop..]);
    if looping {
        // The loop start's skip applies to the frame decoded next.
        v.skip = c.loop_skip_subframes() * SUBFRAME;
    }
    match next {
        Some(n) if n != 0 => c.set_read_bit(n),
        _ => {
            c.drop_input(cur);
            c.set_read_bit(0);
        }
    }
    true
}

/// Starts the decoding thread on first use and has it run a pass now.
fn wake() {
    static THREAD: OnceLock<Option<std::thread::Thread>> = OnceLock::new();
    let t = THREAD.get_or_init(|| {
        std::thread::Builder::new()
            .name("nativ64 XMA".into())
            .spawn(|| loop {
                if let Some(codec) = codec() {
                    CONTEXTS
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .pump(codec);
                }
                // A block lasts 2.7 ms of 48 kHz mono.
                std::thread::park_timeout(Duration::from_millis(2));
            })
            .ok()
            .map(|h| h.thread().clone())
    });
    if let Some(t) = t {
        t.unpark();
    }
}

/// Runs an XMA command of the HAL; false for a command that is not one (or when no codec is
/// installed, so the contexts stay the title's alone). `word(k)` is the command's k-th data
/// word.
pub fn command(cmd: u32, word: impl Fn(usize) -> Option<u32>) -> bool {
    if codec().is_none() {
        return false;
    }
    let c = CONTEXTS.read().unwrap_or_else(|e| e.into_inner());
    match cmd {
        CMD_ENABLE => c.enable(word(0).unwrap_or(u32::MAX)),
        CMD_DISABLE => c.disable(word(0).unwrap_or(u32::MAX)),
        CMD_ENABLE_MASK | CMD_DISABLE_MASK => {
            for i in 0..c.voices.len() as u32 {
                if word(i as usize / 32).unwrap_or(0) >> (i % 32) & 1 == 1 {
                    if cmd == CMD_ENABLE_MASK {
                        c.enable(i)
                    } else {
                        c.disable(i)
                    }
                }
            }
        }
        CMD_ADVANCE_READ => c.advance_read(word(0).unwrap_or(u32::MAX), word(1).unwrap_or(0)),
        _ => return false,
    }
    drop(c);
    if cmd != CMD_DISABLE && cmd != CMD_DISABLE_MASK {
        wake();
    }
    true
}

/// One decoding pass on the caller's thread (tests).
#[cfg(test)]
pub(crate) fn pump_now() {
    if let Some(codec) = codec() {
        CONTEXTS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .pump(codec);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acphal::{
        AcpHalAllocateShapeContexts, AcpHalReleaseShapeContexts, ApuAlloc, ApuFree,
    };
    use crate::com::S_OK;
    use std::ffi::c_void;
    use std::ptr::null_mut;

    /// A stand-in bitstream: every packet holds four 64-bit frames after its header; a frame's
    /// first byte is its marker (0 ends the stream). Frame `m` decodes to 512 samples per
    /// channel valued `m * 1000 + subframe * 10 + channel`; a flush gives one subframe of -1.
    struct Fake;
    const FRAME_BITS: usize = 64;
    const PACKET_BITS: usize = PACKET_BYTES * 8;

    impl Fake {
        fn marker(input: &[u8], at: usize) -> u8 {
            input.get(at / 8).copied().unwrap_or(0)
        }
    }

    impl Codec for Fake {
        fn first_frame_bit(&self, _input: &[u8]) -> Option<usize> {
            Some(0)
        }
        fn read_frame(&self, input: &[u8], at: usize) -> Option<Frame> {
            let m = Fake::marker(input, at);
            if m == 0 {
                return None;
            }
            let j = (at % PACKET_BITS - 32) / FRAME_BITS;
            let next = if j < 3 {
                at + FRAME_BITS
            } else {
                (at / PACKET_BITS + 1) * PACKET_BITS + 32
            };
            Some(Frame {
                data: vec![m],
                bits: FRAME_BITS,
                start: at,
                next: (Fake::marker(input, next) != 0).then_some(next),
            })
        }
        fn decoder(&self, channels: usize, _rate: u32) -> Box<dyn Decoder> {
            Box::new(FakeDecoder {
                channels,
                dirty: false,
            })
        }
    }

    struct FakeDecoder {
        channels: usize,
        dirty: bool,
    }

    impl Decoder for FakeDecoder {
        fn decode(&mut self, f: &Frame, out: &mut Vec<i16>) -> bool {
            for i in 0..512 {
                for c in 0..self.channels {
                    out.push(f.data[0] as i16 * 1000 + (i / SUBFRAME) as i16 * 10 + c as i16);
                }
            }
            self.dirty = true;
            true
        }
        fn flush(&mut self, out: &mut Vec<i16>) {
            if std::mem::take(&mut self.dirty) {
                out.extend(std::iter::repeat_n(-1i16, SUBFRAME * self.channels));
            }
        }
    }

    static FAKE: Fake = Fake;

    /// A context array of 4, input buffers and a ring, under the heap's test lock.
    struct Rig {
        _guard: MutexGuard<'static, ()>,
        ctx: Ctx,
        inputs: [(*mut c_void, u32); 2],
        ring: (*mut c_void, u32),
        blocks: u32,
    }

    impl Rig {
        /// `frames[k]`: the markers of input `k`, four to a packet.
        fn new(frames: [&[u8]; 2], blocks: u32) -> Rig {
            let guard = crate::acphal::tests::serial();
            let _ = set_codec(&FAKE);
            let mut req = [0u8; 96];
            req[16..20].copy_from_slice(&4u32.to_le_bytes());
            // SAFETY: test calls of the title-facing functions with valid arguments.
            unsafe {
                assert_eq!(AcpHalAllocateShapeContexts(req.as_mut_ptr()), S_OK);
                let array = usize::from_le_bytes(req[56..64].try_into().unwrap());
                let ctx = Ctx((array + 64) as *mut u32);
                let mut inputs = [(null_mut(), 0u32); 2];
                for (k, f) in frames.iter().enumerate() {
                    let (mut va, mut apu) = (null_mut(), 0);
                    assert_eq!(
                        ApuAlloc(&mut va, &mut apu, 4 * PACKET_BYTES as u32, 0x800, 0),
                        S_OK
                    );
                    for (i, &m) in f.iter().enumerate() {
                        let bit = (i / 4) * PACKET_BITS + 32 + (i % 4) * FRAME_BITS;
                        *va.cast::<u8>().add(bit / 8) = m;
                    }
                    inputs[k] = (va, apu);
                }
                let (mut va, mut apu) = (null_mut(), 0);
                assert_eq!(
                    ApuAlloc(&mut va, &mut apu, blocks * 256 + 256, 0x100, 0),
                    S_OK
                );
                va.cast::<u8>()
                    .write_bytes(0x55, (blocks * 256 + 256) as usize);
                let packets = |f: &[u8]| f.len().div_ceil(4) as u32;
                ctx.set_word(0, packets(frames[0]) | blocks << 22);
                ctx.set_word(1, packets(frames[1]) | 3 << 27 | 1 << 31);
                ctx.set_word(5, inputs[0].1);
                ctx.set_word(6, inputs[1].1);
                ctx.set_word(7, apu);
                Rig {
                    _guard: guard,
                    ctx,
                    inputs,
                    ring: (va, apu),
                    blocks,
                }
            }
        }

        fn submit(&self, cmd: u32, words: &[u32]) {
            assert!(command(cmd, |k| words.get(k).copied()));
        }

        /// The ring's samples, block by block.
        fn ring(&self) -> Vec<i16> {
            // SAFETY: the ring and its guard block.
            let b = unsafe {
                std::slice::from_raw_parts(
                    self.ring.0.cast::<u8>(),
                    (self.blocks * 256 + 256) as usize,
                )
            };
            b.chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect()
        }

        /// Plays the title: enable, then take the whole ring each time it is full, until the
        /// input has ended; everything taken, in order.
        fn drain(&self) -> Vec<i16> {
            self.submit(CMD_ENABLE, &[1]);
            let mut got = Vec::new();
            let per = (self.blocks * 128) as usize;
            for _ in 0..100 {
                pump_now();
                let w = self.ctx.write_block();
                let r = self.ctx.read_block();
                let n = if self.ctx.writable() {
                    (w + self.blocks - r) % self.blocks
                } else {
                    self.blocks
                };
                let ring = self.ring();
                for b in 0..n {
                    let at = ((r + b) % self.blocks) as usize * 128;
                    got.extend_from_slice(&ring[at..at + 128]);
                }
                assert_eq!(ring[per], 0x5555, "nothing past the ring");
                self.submit(CMD_ADVANCE_READ, &[1, n]);
                if self.ctx.error_status() == INPUT_ENDED && n == 0 {
                    break;
                }
            }
            got
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            assert!(command(CMD_DISABLE, |_| Some(1)));
            // SAFETY: allocated in `new`.
            unsafe {
                for (va, _) in self.inputs {
                    ApuFree(va);
                }
                ApuFree(self.ring.0);
                AcpHalReleaseShapeContexts();
            }
        }
    }

    /// The expected samples of frame `m`, subframes `from..to`, `ch` channels.
    fn frame(m: i16, from: usize, to: usize, ch: usize) -> Vec<i16> {
        (from * SUBFRAME..to * SUBFRAME)
            .flat_map(|i| (0..ch).map(move |c| m * 1000 + (i / SUBFRAME) as i16 * 10 + c as i16))
            .collect()
    }

    fn tail(ch: usize) -> Vec<i16> {
        vec![-1; SUBFRAME * ch]
    }

    #[test]
    fn a_stream_fills_the_ring_in_order_then_ends() {
        let rig = Rig::new([&[1, 2, 3, 4, 5], &[]], 4);
        rig.ctx.set_word(0, rig.ctx.word(0) | 1 << 20);
        let got = rig.drain();
        let mut want: Vec<i16> = (1..=5).flat_map(|m| frame(m, 0, 4, 1)).collect();
        want.extend(tail(1));
        want.resize(want.len().next_multiple_of(128), 0);
        assert_eq!(got, want);
        assert_eq!(rig.ctx.valid_inputs(), 0, "input used up");
        assert_eq!(rig.ctx.bits(2, 31, 1), 1, "error bit");
    }

    #[test]
    fn start_skip_and_a_loop_cut_their_frames() {
        let rig = Rig::new([&[1, 2, 3, 4], &[]], 4);
        let c = rig.ctx;
        // One loop from frame 2 to frame 3: frame 3 keeps two subframes, frame 2 again skips
        // one; the stream's start skips three subframes of frame 1.
        c.set_word(0, c.word(0) | 1 << 20 | 1 << 12);
        c.set_word(1, c.word(1) | 1 << 12 | 1 << 17 | 3 << 24);
        c.set_word(3, (32 + FRAME_BITS) as u32);
        c.set_word(4, (32 + 2 * FRAME_BITS) as u32);
        let got = rig.drain();
        let mut want = frame(1, 3, 4, 1);
        want.extend(frame(2, 0, 4, 1));
        want.extend(frame(3, 0, 2, 1));
        want.extend(frame(2, 1, 4, 1));
        want.extend(frame(3, 0, 4, 1));
        want.extend(frame(4, 0, 4, 1));
        want.extend(tail(1));
        want.resize(want.len().next_multiple_of(128), 0);
        assert_eq!(got, want);
        assert_eq!(c.loops_left(), 0);
    }

    #[test]
    fn stereo_runs_from_input_0_into_input_1() {
        let rig = Rig::new([&[1, 2, 3, 4, 5, 6], &[7, 8]], 6);
        let c = rig.ctx;
        c.set_word(0, c.word(0) | 3 << 20);
        c.set_word(1, c.word(1) | 1 << 29 | 1 << 24);
        let got = rig.drain();
        let mut want = frame(1, 1, 4, 2);
        want.extend((2..=8).flat_map(|m| frame(m, 0, 4, 2)));
        want.extend(tail(2));
        want.resize(want.len().next_multiple_of(128), 0);
        assert_eq!(got, want);
        assert_eq!(c.current_input(), 1);
    }

    #[test]
    fn read_and_write_blocks_wrap_on_the_ring() {
        let rig = Rig::new([&[1, 2, 3, 4], &[]], 4);
        let c = rig.ctx;
        // Write block 6 on a ring of 4 is block 2; read block 1: blocks 2, 3, 0 are filled.
        c.set_word(0, c.word(0) | 1 << 20 | 6 << 27);
        c.set_word(9, 1);
        rig.submit(CMD_ENABLE_MASK, &[0b10]);
        pump_now();
        assert_eq!((c.write_block(), c.writable()), (1, false));
        let ring = rig.ring();
        assert_eq!(&ring[256..384], &frame(1, 0, 1, 1)[..]);
        assert_eq!(&ring[384..512], &frame(1, 1, 2, 1)[..]);
        assert_eq!(&ring[0..128], &frame(1, 2, 3, 1)[..]);
        assert!(
            ring[128..256].iter().all(|&s| s == 0x5555),
            "block 1 is the title's"
        );
        // A count near u32::MAX wraps like any other: 1 + (2^32 - 1) on 4 blocks is 0.
        rig.submit(CMD_ADVANCE_READ, &[1, u32::MAX]);
        assert_eq!(c.read_block(), (1 + u32::MAX % 4) % 4);
        assert!(c.writable());
        rig.submit(CMD_DISABLE_MASK, &[0b10]);
        assert_eq!(crate::audio_out::XMA_VOICES.load(Ordering::Relaxed), 0);
    }
}
