//! `xapu.dll`: the console's audio decoder queue (see `docs/audio.md`).
//!
//! A title connects once, gets a block of memory for its packets and output, queues per-stream
//! commands (activate, deactivate, process, notify, reset) and dequeues one result per command.
//! Every command completes when it is queued, so its result is ready at once and results come
//! in command order. A process command decodes its Opus packet with the host's libopus
//! (`opus.rs`) into the command's output: float32, interleaved, or one channel after the other
//! when the connection asked for deinterleaved output; frames from `first_frame` on, at most
//! `frames` of them and as many as the output holds. Without libopus it writes silence of the
//! length asked for, as before (one log line says so).

use crate::com::{E_INVALIDARG, HRESULT, S_OK};
use crate::handles::{self, Handle};
use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard};

pub const E_OUTOFMEMORY: HRESULT = 0x8007_000Eu32 as i32;
pub const XAPU_QUEUE_FULL: HRESULT = 0x8AC8_1000u32 as i32;
/// `XApuDequeueResult` with nothing to return, which titles poll for.
pub const XAPU_NO_RESULTS: HRESULT = 0x8AC8_1001u32 as i32;
pub const XAPU_INVALID_COMMAND: HRESULT = 0x8AC8_1002u32 as i32;
pub const XAPU_INVALID_STREAM: HRESULT = 0x8AC8_1003u32 as i32;
/// A packet libopus refuses (VI's code).
pub const XAPU_BAD_PACKET: HRESULT = 0x8AC8_1008u32 as i32;

pub const ACTIVATE: u32 = 1;
pub const DEACTIVATE: u32 = 2;
pub const PROCESS: u32 = 3;
pub const NOTIFY: u32 = 4;
pub const RESET: u32 = 5;

/// Command option: signal the connection's event when the result is ready.
pub const OPT_SIGNAL: u32 = 1;
/// Connect options: deinterleaved output (VI), create the result event.
pub const CONNECT_DEINTERLEAVED: u32 = 4;
pub const CONNECT_EVENT: u32 = 8;
/// Result state bits: output ready, more input wanted.
pub const STATE_READY: u32 = 1;
pub const STATE_WANT_INPUT: u32 = 2;

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ConnectInput {
    pub process: u32,
    pub streams: u32,
    pub commands_per_stream: u32,
    pub data_bytes: u32,
    pub frames_per_output: u32,
    pub options: u32,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ConnectOutput {
    pub data: *mut c_void,
    pub ready: usize,
}

/// What every command starts with and its result echoes: 24 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct CommandId {
    pub kind: u32,
    pub stream: u32,
    pub sequence: u32,
    pub options: u32,
    pub context: u64,
}

/// Activate: the id, then `channels` (1 or 2) at +24.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct Activate {
    pub id: CommandId,
    pub channels: u32,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct Process {
    pub id: CommandId,
    pub ramp: f32,
    pub pitch: f32,
    pub first_frame: u32,
    pub frames: u32,
    pub input_bytes: u32,
    pub input: *mut c_void,
    pub output_bytes: u32,
    pub output: *mut c_void,
}

/// 80 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct XApuResult {
    pub id: CommandId,
    pub state: u32,
    pub state_data: u64,
    pub time: u64,
    pub error: HRESULT,
    pub frames: u32,
    pub output_bytes: u32,
    pub output: *mut c_void,
    pub pitch: f32,
    pub input_bytes: u32,
    pub input: *mut c_void,
}

struct Stream {
    channels: u32,
    active: bool,
    queued: u32,
    /// Made at activation; `None` without libopus.
    decoder: Option<crate::opus::Decoder>,
}

struct State {
    streams: Vec<Stream>,
    results: VecDeque<XApuResult>,
    enqueued: u32,
    dequeued: u32,
}

pub struct Connection {
    data: *mut u8,
    layout: Option<Layout>,
    event: Handle,
    options: u32,
    per_stream: u32,
    frames_per_output: u32,
    state: Mutex<State>,
}

fn state(c: &Connection) -> MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Silence for `frames` of `channels` float32 samples; the frame count the result reports.
/// Used when libopus is missing.
unsafe fn silence(c: &Connection, s: &Stream, p: &Process, r: &mut XApuResult) {
    let channels = s.channels.max(1);
    let asked = if p.frames != 0 {
        p.frames
    } else {
        c.frames_per_output
    };
    let asked = if asked != 0 { asked } else { 960 };
    let frames = asked.min(p.output_bytes / (channels * 4));
    let bytes = frames * channels * 4;
    if !p.output.is_null() && bytes != 0 {
        std::ptr::write_bytes(p.output.cast::<u8>(), 0, bytes as usize);
    }
    r.state = STATE_READY | STATE_WANT_INPUT;
    r.frames = frames;
    r.output_bytes = bytes;
}

/// Decodes the command's packet into its output and fills the result's counts.
unsafe fn process(c: &Connection, n: usize, s: &mut Stream, p: &Process, r: &mut XApuResult) {
    use std::sync::atomic::Ordering::Relaxed;
    r.output = p.output;
    r.pitch = p.pitch;
    r.input_bytes = p.input_bytes;
    r.input = p.input;
    let Some(dec) = s.decoder.as_mut() else {
        silence(c, s, p, r);
        return;
    };
    if p.input.is_null() || p.input_bytes == 0 || p.output.is_null() {
        r.error = E_INVALIDARG;
        return;
    }
    let channels = dec.channels();
    let packet = std::slice::from_raw_parts(p.input.cast::<u8>(), p.input_bytes as usize);
    let mut pcm = vec![0f32; crate::opus::MAX_FRAMES * channels];
    let decoded = match dec.decode(packet, &mut pcm) {
        Ok(d) => d,
        Err(e) => {
            r.error = XAPU_BAD_PACKET;
            r.state = STATE_WANT_INPUT;
            crate::audio_out::OPUS_ERRORS.fetch_add(1, Relaxed);
            note_bad_packet(n, e, p.input_bytes);
            return;
        }
    };
    crate::audio_out::OPUS_PACKETS.fetch_add(1, Relaxed);
    let first = (p.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(p.frames as usize)
        .min(p.output_bytes as usize / (4 * channels));
    note_first_process(n, channels, p, decoded, frames);
    let kept = &pcm[first * channels..(first + frames) * channels];
    // The output may be unaligned: written as bytes.
    let out = std::slice::from_raw_parts_mut(p.output.cast::<u8>(), frames * channels * 4);
    if c.options & CONNECT_DEINTERLEAVED != 0 && channels == 2 {
        let (left, right) = out.split_at_mut(frames * 4);
        for (i, f) in kept.chunks_exact(2).enumerate() {
            left[i * 4..i * 4 + 4].copy_from_slice(&f[0].to_le_bytes());
            right[i * 4..i * 4 + 4].copy_from_slice(&f[1].to_le_bytes());
        }
    } else {
        for (d, v) in out.chunks_exact_mut(4).zip(kept) {
            d.copy_from_slice(&v.to_le_bytes());
        }
    }
    if crate::audio_out::peak(kept) > 0.0 {
        crate::audio_out::first_sound(crate::audio_out::Producer::Opus, || {
            format!("Opus (xapu stream {n}, {channels} channel(s), {frames} frames)")
        });
    }
    r.state = STATE_READY | STATE_WANT_INPUT;
    r.frames = frames as u32;
    r.output_bytes = (frames * channels * 4) as u32;
}

/// The first process command's fields, once: what the title asks for, to check the choices in
/// `docs/audio.md` (a `frames` of 0 keeps nothing).
fn note_first_process(n: usize, channels: usize, p: &Process, decoded: usize, kept: usize) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        eprintln!(
            "nativ64: audio: opus: first process: stream {n}, {channels} channel(s), first_frame \
             {}, frames {}, input {} bytes, output {} bytes, decoded {decoded}, kept {kept}",
            { p.first_frame },
            { p.frames },
            { p.input_bytes },
            { p.output_bytes }
        );
    });
}

fn note_bad_packet(n: usize, e: i32, bytes: u32) {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
        eprintln!(
            "nativ64: audio: opus: stream {n}: packet of {bytes} bytes refused (libopus {e})"
        );
    }
}

/// A decoder for `channels`, or `None` (logged once) without libopus.
fn new_decoder(channels: u32) -> Option<crate::opus::Decoder> {
    match crate::opus::Decoder::new(channels as usize) {
        Ok(d) => Some(d),
        Err(e) => {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                eprintln!("nativ64: audio: opus: no decoder ({e}); process commands write silence")
            });
            None
        }
    }
}

win32! {
    module "xapu";
    // (&input, &output, &handle)
    Native fn XApuConnect(input: *const ConnectInput, output: *mut ConnectOutput,
                          handle: *mut *mut Connection) -> HRESULT {
        if input.is_null() || output.is_null() || handle.is_null() {
            return E_INVALIDARG;
        }
        let i = input.read_unaligned();
        if !(1..=500).contains(&{ i.streams }) {
            return E_INVALIDARG;
        }
        let (data, layout) = if i.data_bytes != 0 {
            let Ok(layout) = Layout::from_size_align(i.data_bytes as usize, 0x1_0000) else {
                return E_INVALIDARG;
            };
            let p = std::alloc::alloc_zeroed(layout);
            if p.is_null() {
                return E_OUTOFMEMORY;
            }
            (p, Some(layout))
        } else {
            (std::ptr::null_mut(), None)
        };
        let event = if i.options & CONNECT_EVENT != 0 {
            handles::create_event(None, false, false)
        } else {
            0
        };
        let streams = (0..i.streams)
            .map(|_| Stream { channels: 2, active: false, queued: 0, decoder: None })
            .collect();
        let c = Box::new(Connection {
            data,
            layout,
            event,
            options: i.options,
            per_stream: i.commands_per_stream,
            frames_per_output: i.frames_per_output,
            state: Mutex::new(State {
                streams,
                results: VecDeque::new(),
                enqueued: 0,
                dequeued: 0,
            }),
        });
        output.write_unaligned(ConnectOutput { data: data.cast(), ready: event });
        handle.write(Box::into_raw(c));
        S_OK
    }
    Native fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
        if handle.is_null() {
            return E_INVALIDARG;
        }
        let c = Box::from_raw(handle);
        if c.event != 0 {
            handles::close_handle(c.event);
        }
        if let Some(layout) = c.layout {
            std::alloc::dealloc(c.data, layout);
        }
        S_OK
    }
    // (handle, &command, &total): `total` receives the number of commands queued so far.
    Native fn XApuEnqueueCommand(handle: *mut Connection, command: *const CommandId,
                                 total: *mut u32) -> HRESULT {
        if handle.is_null() || command.is_null() {
            return E_INVALIDARG;
        }
        let c = &*handle;
        let id = command.read_unaligned();
        let mut st = state(c);
        let n = id.stream as usize;
        if n >= st.streams.len() {
            return XAPU_INVALID_STREAM;
        }
        if !(ACTIVATE..=RESET).contains(&{ id.kind }) {
            return XAPU_INVALID_COMMAND;
        }
        if c.per_stream != 0 && st.streams[n].queued >= c.per_stream {
            return XAPU_QUEUE_FULL;
        }
        let mut r = XApuResult {
            id,
            state: 0,
            state_data: 0,
            time: 0,
            error: S_OK,
            frames: 0,
            output_bytes: 0,
            output: std::ptr::null_mut(),
            pitch: 1.0,
            input_bytes: 0,
            input: std::ptr::null_mut(),
        };
        match id.kind {
            ACTIVATE => {
                let channels = command.cast::<Activate>().read_unaligned().channels;
                if (1..=2).contains(&channels) {
                    st.streams[n].channels = channels;
                    st.streams[n].active = true;
                    st.streams[n].decoder = new_decoder(channels);
                } else {
                    r.error = E_INVALIDARG;
                }
            }
            DEACTIVATE => {
                st.streams[n].active = false;
                st.streams[n].decoder = None;
            }
            RESET => {
                if st.streams[n].decoder.is_some() {
                    st.streams[n].decoder = new_decoder(st.streams[n].channels);
                }
            }
            PROCESS => {
                if st.streams[n].active {
                    let p = command.cast::<Process>().read_unaligned();
                    process(c, n, &mut st.streams[n], &p, &mut r);
                } else {
                    r.error = XAPU_INVALID_STREAM;
                }
            }
            _ => {}
        }
        st.streams[n].queued += 1;
        st.enqueued = st.enqueued.wrapping_add(1);
        st.results.push_back(r);
        if !total.is_null() {
            total.write(st.enqueued);
        }
        if id.options & OPT_SIGNAL != 0 && c.event != 0 {
            handles::set_event(c.event);
        }
        S_OK
    }
    // (handle, &result): `XAPU_NO_RESULTS` when the queue is empty.
    Native fn XApuDequeueResult(handle: *mut Connection, out: *mut XApuResult) -> HRESULT {
        if handle.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        let mut st = state(&*handle);
        let Some(r) = st.results.pop_front() else {
            return XAPU_NO_RESULTS;
        };
        let n = r.id.stream as usize;
        st.streams[n].queued -= 1;
        st.dequeued = st.dequeued.wrapping_add(1);
        out.write_unaligned(r);
        S_OK
    }
    // (handle, &total) -> results waiting; `total` receives the results dequeued so far.
    Native fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
        if handle.is_null() {
            return 0;
        }
        let st = state(&*handle);
        if !total.is_null() {
            total.write(st.dequeued);
        }
        st.results.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup;
    use std::ptr::{null, null_mut};

    unsafe fn connect(
        streams: u32,
        per_stream: u32,
        options: u32,
    ) -> (*mut Connection, ConnectOutput) {
        let input = ConnectInput {
            process: 1,
            streams,
            commands_per_stream: per_stream,
            data_bytes: 0x10000,
            frames_per_output: 960,
            options,
        };
        let mut out = ConnectOutput {
            data: null_mut(),
            ready: 0,
        };
        let mut h = null_mut();
        assert_eq!(XApuConnect(&input, &mut out, &mut h), S_OK);
        (h, out)
    }

    fn id(kind: u32, stream: u32, options: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 0,
            options,
            context: 0,
        }
    }

    unsafe fn dequeue(h: *mut Connection) -> Result<XApuResult, HRESULT> {
        let mut r = std::mem::MaybeUninit::<XApuResult>::zeroed();
        match XApuDequeueResult(h, r.as_mut_ptr()) {
            S_OK => Ok(r.assume_init()),
            e => Err(e),
        }
    }

    #[test]
    fn exports_resolve_by_file_name() {
        for n in [
            "XApuConnect",
            "XApuDequeueResult",
            "XApuDisconnect",
            "XApuEnqueueCommand",
            "XApuGetResultCount",
        ] {
            assert!(lookup("xapu.dll", n).is_some(), "{n}");
        }
    }

    #[test]
    fn connect_checks_arguments_and_returns_memory() {
        unsafe {
            let input = ConnectInput {
                process: 1,
                streams: 0,
                commands_per_stream: 4,
                data_bytes: 0,
                frames_per_output: 0,
                options: 0,
            };
            let mut out = ConnectOutput {
                data: null_mut(),
                ready: 0,
            };
            let mut h = null_mut();
            assert_eq!(XApuConnect(null(), &mut out, &mut h), E_INVALIDARG);
            assert_eq!(XApuConnect(&input, null_mut(), &mut h), E_INVALIDARG);
            assert_eq!(XApuConnect(&input, &mut out, null_mut()), E_INVALIDARG);
            assert_eq!(XApuConnect(&input, &mut out, &mut h), E_INVALIDARG);
            let (h, out) = connect(2, 4, CONNECT_EVENT);
            assert!(!{ out.data }.is_null());
            assert_eq!({ out.data } as usize % 0x1_0000, 0);
            assert_ne!({ out.ready }, 0);
            assert_eq!(XApuDisconnect(h), S_OK);
            assert_eq!(XApuDisconnect(null_mut()), E_INVALIDARG);
        }
    }

    #[test]
    fn no_results_error_and_counts() {
        unsafe {
            let (h, _) = connect(1, 4, 0);
            assert_eq!(dequeue(h).err(), Some(XAPU_NO_RESULTS));
            assert_eq!(XApuGetResultCount(h, null_mut()), 0);
            assert_eq!(XApuGetResultCount(null_mut(), null_mut()), 0);
            assert_eq!(XApuDequeueResult(null_mut(), null_mut()), E_INVALIDARG);
            let mut total = 99;
            for expect in 1..=2 {
                assert_eq!(XApuEnqueueCommand(h, &id(NOTIFY, 0, 0), &mut total), S_OK);
                assert_eq!(total, expect);
            }
            let mut dequeued = 99;
            assert_eq!(XApuGetResultCount(h, &mut dequeued), 2);
            assert_eq!(dequeued, 0);
            let r = dequeue(h).unwrap();
            assert_eq!({ r.id.kind }, NOTIFY);
            assert_eq!({ r.error }, S_OK);
            assert_eq!(XApuGetResultCount(h, &mut dequeued), 1);
            assert_eq!(dequeued, 1);
            assert!(dequeue(h).is_ok());
            assert_eq!(dequeue(h).err(), Some(XAPU_NO_RESULTS));
            assert_eq!(XApuDisconnect(h), S_OK);
        }
    }

    #[test]
    fn commands_are_checked() {
        unsafe {
            let (h, _) = connect(2, 2, 0);
            assert_eq!(
                XApuEnqueueCommand(null_mut(), &id(NOTIFY, 0, 0), null_mut()),
                E_INVALIDARG
            );
            assert_eq!(XApuEnqueueCommand(h, null(), null_mut()), E_INVALIDARG);
            assert_eq!(
                XApuEnqueueCommand(h, &id(NOTIFY, 2, 0), null_mut()),
                XAPU_INVALID_STREAM
            );
            assert_eq!(
                XApuEnqueueCommand(h, &id(77, 0, 0), null_mut()),
                XAPU_INVALID_COMMAND
            );
            // the queue of a stream is full until a result is dequeued
            assert_eq!(XApuEnqueueCommand(h, &id(NOTIFY, 1, 0), null_mut()), S_OK);
            assert_eq!(XApuEnqueueCommand(h, &id(RESET, 1, 0), null_mut()), S_OK);
            assert_eq!(
                XApuEnqueueCommand(h, &id(NOTIFY, 1, 0), null_mut()),
                XAPU_QUEUE_FULL
            );
            assert_eq!(XApuEnqueueCommand(h, &id(NOTIFY, 0, 0), null_mut()), S_OK);
            assert!(dequeue(h).is_ok());
            assert_eq!(XApuEnqueueCommand(h, &id(NOTIFY, 1, 0), null_mut()), S_OK);
            // a bad channel count is reported in the result
            let bad = Activate {
                id: id(ACTIVATE, 0, 0),
                channels: 3,
            };
            assert_eq!(XApuEnqueueCommand(h, &bad.id, null_mut()), S_OK);
            while let Ok(r) = dequeue(h) {
                if { r.id.kind } == ACTIVATE {
                    assert_eq!({ r.error }, E_INVALIDARG);
                }
            }
            assert_eq!(XApuDisconnect(h), S_OK);
        }
    }

    /// The host's libopus encoder, for test packets.
    struct Encoder {
        st: *mut c_void,
        encode: unsafe extern "C" fn(*mut c_void, *const f32, i32, *mut u8, i32) -> i32,
        destroy: unsafe extern "C" fn(*mut c_void),
    }

    impl Encoder {
        fn new(channels: i32) -> Encoder {
            use crate::hostlib::Lib;
            let l = Lib::open(&["libopus.so.0"]).expect("libopus");
            let f = || -> Result<Encoder, String> {
                let create: unsafe extern "C" fn(i32, i32, i32, *mut i32) -> *mut c_void =
                    crate::hostlib::host_fn!(l, "opus_encoder_create");
                let mut err = 0;
                // SAFETY: 48 kHz, OPUS_APPLICATION_AUDIO.
                let st = unsafe { create(48_000, channels, 2049, &mut err) };
                assert!(!st.is_null() && err == 0);
                Ok(Encoder {
                    st,
                    encode: crate::hostlib::host_fn!(l, "opus_encode_float"),
                    destroy: crate::hostlib::host_fn!(l, "opus_encoder_destroy"),
                })
            };
            f().unwrap()
        }

        fn packet(&mut self, pcm: &[f32], frames: i32) -> Vec<u8> {
            let mut out = vec![0u8; 4000];
            // SAFETY: `pcm` holds `frames` frames; `out` has room for 4000 bytes.
            let n = unsafe { (self.encode)(self.st, pcm.as_ptr(), frames, out.as_mut_ptr(), 4000) };
            assert!(n > 0, "encode {n}");
            out.truncate(n as usize);
            out
        }
    }

    impl Drop for Encoder {
        fn drop(&mut self) {
            // SAFETY: made by opus_encoder_create.
            unsafe { (self.destroy)(self.st) }
        }
    }

    /// Packets of 20 ms: `hz[c]` on channel `c`, `count` of them.
    fn tone_packets(hz: &[f32], count: usize) -> Vec<Vec<u8>> {
        let ch = hz.len();
        let mut enc = Encoder::new(ch as i32);
        (0..count)
            .map(|k| {
                let pcm: Vec<f32> = (0..960 * ch)
                    .map(|i| {
                        let t = (k * 960 + i / ch) as f32 / 48_000.0;
                        0.5 * (std::f32::consts::TAU * hz[i % ch] * t).sin()
                    })
                    .collect();
                enc.packet(&pcm, 960)
            })
            .collect()
    }

    /// Frequency of `x` from its upward zero crossings.
    fn frequency(x: &[f32]) -> f32 {
        let ups: Vec<usize> = (1..x.len())
            .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
            .collect();
        let span = (ups[ups.len() - 1] - ups[0]) as f32;
        (ups.len() - 1) as f32 * 48_000.0 / span
    }

    /// A process command for `packet` (copied into the connection memory at `at`).
    unsafe fn process_cmd(
        base: *mut u8,
        at: usize,
        packet: &[u8],
        stream: u32,
        first_frame: u32,
        frames: u32,
        output: *mut u8,
        output_bytes: u32,
    ) -> Process {
        std::ptr::copy_nonoverlapping(packet.as_ptr(), base.add(at), packet.len());
        Process {
            id: id(PROCESS, stream, 0),
            ramp: 0.0,
            pitch: 1.0,
            first_frame,
            frames,
            input_bytes: packet.len() as u32,
            input: base.add(at).cast(),
            output_bytes,
            output: output.cast(),
        }
    }

    unsafe fn activate(h: *mut Connection, stream: u32, channels: u32) {
        let act = Activate {
            id: id(ACTIVATE, stream, 0),
            channels,
        };
        assert_eq!(XApuEnqueueCommand(h, &act.id, null_mut()), S_OK);
        assert_eq!({ dequeue(h).unwrap().error }, S_OK);
    }

    #[test]
    fn process_decodes_opus_like_the_reference_decoder() {
        unsafe {
            let packets = tone_packets(&[440.0, 660.0], 50);
            let (h, out) = connect(1, 8, CONNECT_EVENT);
            let base = out.data.cast::<u8>();
            // not active yet
            let mut buf = vec![0u8; 960 * 8];
            let p = process_cmd(base, 0, &packets[0], 0, 0, 960, buf.as_mut_ptr(), 960 * 8);
            assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
            assert_eq!({ dequeue(h).unwrap().error }, XAPU_INVALID_STREAM);
            activate(h, 0, 2);
            let mut reference = crate::opus::Decoder::new(2).unwrap();
            let mut ours = Vec::new();
            let mut theirs = Vec::new();
            for (k, pk) in packets.iter().enumerate() {
                let mut p = process_cmd(base, 0, pk, 0, 0, 960, buf.as_mut_ptr(), 960 * 8);
                p.id.options = OPT_SIGNAL;
                assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
                assert_eq!(handles::wait(&[out.ready], false, 0), 0, "event signalled");
                let r = dequeue(h).unwrap();
                assert_eq!({ r.error }, S_OK, "packet {k}");
                assert_eq!({ r.state }, STATE_READY | STATE_WANT_INPUT);
                assert_eq!(({ r.frames }, { r.output_bytes }), (960, 960 * 8));
                assert_eq!({ r.output }, buf.as_mut_ptr().cast());
                assert_eq!({ r.input }, base.cast());
                assert_eq!({ r.input_bytes }, pk.len() as u32);
                ours.extend(
                    buf.chunks_exact(4)
                        .map(|b| f32::from_le_bytes(b.try_into().unwrap())),
                );
                let mut pcm = vec![0f32; crate::opus::MAX_FRAMES * 2];
                let n = reference.decode(pk, &mut pcm).unwrap();
                assert_eq!(n, 960);
                theirs.extend_from_slice(&pcm[..1920]);
            }
            assert_eq!(
                ours, theirs,
                "the same samples as libopus decoding the packets"
            );
            // And it is the tone: 440 Hz left, 660 Hz right, at about the level encoded.
            let left: Vec<f32> = ours.iter().step_by(2).copied().collect();
            let right: Vec<f32> = ours.iter().skip(1).step_by(2).copied().collect();
            assert!((frequency(&left[4800..]) - 440.0).abs() < 2.0);
            assert!((frequency(&right[4800..]) - 660.0).abs() < 2.0);
            let p = crate::audio_out::peak(&left[4800..]);
            assert!((0.4..0.6).contains(&p), "peak {p}");
            assert_eq!(XApuDisconnect(h), S_OK);
        }
    }

    #[test]
    fn process_keeps_frames_from_first_frame_within_the_output() {
        unsafe {
            let packets = tone_packets(&[440.0, 660.0], 3);
            let mut whole = Vec::new();
            let mut d = crate::opus::Decoder::new(2).unwrap();
            for pk in &packets {
                let mut pcm = vec![0f32; crate::opus::MAX_FRAMES * 2];
                let n = d.decode(pk, &mut pcm).unwrap();
                whole.push(pcm[..n * 2].to_vec());
            }
            for options in [0, CONNECT_DEINTERLEAVED] {
                let (h, out) = connect(1, 8, options);
                let base = out.data.cast::<u8>();
                activate(h, 0, 2);
                let mut buf = vec![0xAAu8; 0x4000];
                // packet 0: frames 100.. of it, at most 300, to an unaligned address
                let o = buf.as_mut_ptr().add(1);
                let p = process_cmd(base, 0, &packets[0], 0, 100, 300, o, 0x2000);
                assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
                let r = dequeue(h).unwrap();
                assert_eq!(({ r.frames }, { r.output_bytes }), (300, 2400));
                let got: Vec<f32> = buf[1..2401]
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                    .collect();
                let want = &whole[0][200..800];
                if options == 0 {
                    assert_eq!(got, want);
                } else {
                    let l: Vec<f32> = want.iter().step_by(2).copied().collect();
                    let r: Vec<f32> = want.iter().skip(1).step_by(2).copied().collect();
                    assert_eq!(&got[..300], &l[..]);
                    assert_eq!(&got[300..], &r[..]);
                }
                assert_eq!(buf[2401], 0xAA, "nothing past the frames kept");
                // packet 1: an output of 100 frames limits it; a first_frame past the end
                // keeps nothing
                let p = process_cmd(base, 0, &packets[1], 0, 0, 960, buf.as_mut_ptr(), 800);
                assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
                assert_eq!({ dequeue(h).unwrap().frames }, 100);
                let p = process_cmd(base, 0, &packets[2], 0, 5000, 960, buf.as_mut_ptr(), 800);
                assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
                let r = dequeue(h).unwrap();
                assert_eq!(
                    ({ r.error }, { r.frames }, { r.output_bytes }),
                    (S_OK, 0, 0)
                );
                assert_eq!(XApuDisconnect(h), S_OK);
            }
        }
    }

    #[test]
    fn reset_restarts_the_decoder_and_bad_packets_are_reported() {
        unsafe {
            let packets = tone_packets(&[300.0], 4);
            let (h, out) = connect(2, 8, 0);
            let base = out.data.cast::<u8>();
            activate(h, 1, 1);
            let mut buf = vec![0u8; 960 * 4];
            for pk in &packets[..2] {
                let p = process_cmd(base, 0, pk, 1, 0, 960, buf.as_mut_ptr(), 960 * 4);
                assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
                assert_eq!({ dequeue(h).unwrap().frames }, 960);
            }
            assert_eq!(XApuEnqueueCommand(h, &id(RESET, 1, 0), null_mut()), S_OK);
            dequeue(h).unwrap();
            let p = process_cmd(base, 0, &packets[2], 1, 0, 960, buf.as_mut_ptr(), 960 * 4);
            assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
            dequeue(h).unwrap();
            // a fresh decoder given packet 2 first decodes the same
            let mut fresh = crate::opus::Decoder::new(1).unwrap();
            let mut pcm = vec![0f32; crate::opus::MAX_FRAMES];
            assert_eq!(fresh.decode(&packets[2], &mut pcm).unwrap(), 960);
            let got: Vec<f32> = buf
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                .collect();
            assert_eq!(got, &pcm[..960]);
            // code 3 with a frame count of 0 is not a packet
            let p = process_cmd(base, 0, &[0x03, 0x00], 1, 0, 960, buf.as_mut_ptr(), 960 * 4);
            assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
            let r = dequeue(h).unwrap();
            assert_eq!(({ r.error }, { r.frames }), (XAPU_BAD_PACKET, 0));
            // no input at all
            let mut p = process_cmd(base, 0, &packets[3], 1, 0, 960, buf.as_mut_ptr(), 960 * 4);
            p.input_bytes = 0;
            assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
            assert_eq!({ dequeue(h).unwrap().error }, E_INVALIDARG);
            // a deactivated stream refuses process again
            assert_eq!(
                XApuEnqueueCommand(h, &id(DEACTIVATE, 1, 0), null_mut()),
                S_OK
            );
            dequeue(h).unwrap();
            let p = process_cmd(base, 0, &packets[3], 1, 0, 960, buf.as_mut_ptr(), 960 * 4);
            assert_eq!(XApuEnqueueCommand(h, &p.id, null_mut()), S_OK);
            assert_eq!({ dequeue(h).unwrap().error }, XAPU_INVALID_STREAM);
            assert_eq!(XApuDisconnect(h), S_OK);
        }
    }
}
