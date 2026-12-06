//! VIctory's XMA decoder behind nativ64's SHAPE XMA contexts, driven as the title drives them:
//! context array, input packets and output ring from the APU heap, enable through the HAL's
//! `SubmitCommand`, the ring filled by nativ64's decoding thread, read blocks handed back.
//!
//! Only silent frames can be built here (no XMA encoder exists and title assets stay out of
//! the tree): this checks the seam (framing, decoding without errors, ring blocks, the end of
//! the input), not how a real stream sounds.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nativ64::acphal::{
    AcpHalAllocateShapeContexts, AcpHalCreate, AcpHalReleaseShapeContexts, ApuAlloc, ApuFree,
};

const PACKET: usize = 2048;

/// `packets` packets of three silent mono frames each: 31-bit frames with a fixed layout of one
/// 512-sample subframe and no coefficients.
fn silent_stream(packets: usize) -> Vec<u8> {
    let mut data = vec![0xFFu8; packets * PACKET];
    let mut put = |at: usize, value: u32, width: usize| {
        for i in 0..width {
            let (p, bit) = (at + i, (value >> (width - 1 - i)) & 1);
            data[p / 8] = (data[p / 8] & !(0x80 >> (p % 8))) | ((bit as u8) << (7 - p % 8));
        }
    };
    for packet in 0..packets {
        let base = packet * PACKET * 8;
        put(base, 3 << 26, 32); // three frames start here, the first at bit 0
        for frame in 0..3 {
            let at = base + 32 + frame * 31;
            put(at, 31, 15);
            put(at + 15, 0b10, 2);
            put(at + 17, 0, 14);
        }
    }
    data
}

type Submit = unsafe extern "win64" fn(*mut c_void, u32, u64, u32, *const c_void, u32) -> i32;
type Connect = unsafe extern "win64" fn(*mut c_void, u32, u32) -> i32;
type Release = unsafe extern "win64" fn(*mut c_void);

#[test]
fn victory_decoder_fills_an_xma_ring_through_the_hal() {
    nativ64_victory::xma::install();
    unsafe {
        let mut req = [0u8; 96];
        req[16..20].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(AcpHalAllocateShapeContexts(req.as_mut_ptr()), 0);
        let array = usize::from_le_bytes(req[56..64].try_into().unwrap());
        let ctx = (array + 64) as *mut u32; // context 1
        let w = |k: usize| ctx.add(k).read_volatile();
        let set = |k: usize, v: u32| ctx.add(k).write_volatile(v);

        let stream = silent_stream(2);
        let (mut input, mut input_apu) = (null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), 0);
        std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast::<u8>(), stream.len());
        let (mut ring, mut ring_apu) = (null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ring, &mut ring_apu, 0x500, 0x100, 2), 0);
        ring.cast::<u8>().write_bytes(0x55, 0x500);

        // Two packets, input 0 valid, a ring of four blocks; writable, 48 kHz mono.
        set(0, 2 | 1 << 20 | 4 << 22);
        set(1, 1 << 31 | 3 << 27);
        set(5, input_apu);
        set(7, ring_apu);

        let mut hal = null_mut::<c_void>();
        assert_eq!(AcpHalCreate(&mut hal as *mut _ as *mut _), 0);
        let vt = *(hal as *const *const usize);
        let connect: Connect = std::mem::transmute(*vt);
        let submit: Submit = std::mem::transmute(*vt.add(2));
        let release: Release = std::mem::transmute(*vt.add(5));
        assert_eq!(connect(hal, 64, 64), 0);
        let frames_before = nativ64::audio_out::XMA_FRAMES.load(Ordering::Relaxed);
        let bad_before = nativ64::audio_out::XMA_BAD_FRAMES.load(Ordering::Relaxed);
        let cmd = |kind: u32, words: &[u32]| {
            assert_eq!(submit(hal, kind, 0, 0, words.as_ptr().cast(), 0), 0);
        };
        cmd(5, &[1]);

        // Full: four blocks of silence, the write block back on the read block, not writable.
        let until = Instant::now() + Duration::from_secs(2);
        while w(1) >> 31 == 1 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(w(1) >> 31, 0, "the ring filled");
        assert_eq!(w(0) >> 27, 0, "write block wrapped to the read block");
        let bytes = std::slice::from_raw_parts(ring.cast::<u8>(), 0x500);
        assert!(bytes[..0x400].iter().all(|&b| b == 0), "silence decoded");
        assert!(
            bytes[0x400..].iter().all(|&b| b == 0x55),
            "nothing past the ring"
        );

        // Hand the ring back until the input ends: six frames and the tail, 26 blocks.
        let mut taken = 4;
        while (w(2) >> 31) == 0 && Instant::now() < until {
            cmd(18, &[1, 4]);
            let t = Instant::now() + Duration::from_millis(200);
            while w(1) >> 31 == 1 && (w(2) >> 31) == 0 && Instant::now() < t {
                std::thread::sleep(Duration::from_millis(1));
            }
            if w(1) >> 31 == 0 {
                taken += 4;
            }
        }
        // Let the last pass write what is left after the end.
        std::thread::sleep(Duration::from_millis(20));
        let write = w(0) >> 27;
        let read = w(9) & 31;
        let partial = (write + 4 - read) % 4;
        assert_eq!(
            taken + partial,
            26,
            "6 x 512 samples + the 256-sample tail, in 128s"
        );
        assert_eq!((w(2) >> 26) & 31, 4, "error status: the input ran out");
        assert_eq!((w(0) >> 20) & 3, 0, "input used up");
        let frames = nativ64::audio_out::XMA_FRAMES.load(Ordering::Relaxed) - frames_before;
        assert_eq!(frames, 6);
        assert_eq!(
            nativ64::audio_out::XMA_BAD_FRAMES.load(Ordering::Relaxed),
            bad_before
        );

        cmd(7, &[1]);
        release(hal);
        ApuFree(input);
        ApuFree(ring);
        assert_eq!(AcpHalReleaseShapeContexts(), 0);
    }
}
