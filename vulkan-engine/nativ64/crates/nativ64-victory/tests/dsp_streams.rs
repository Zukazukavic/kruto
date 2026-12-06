//! VIctory's convolution behind nativ64's `XDsp` calls, driven as the title drives them:
//! connect, activate a stream with a response in the coprocessor's layout, submit one command
//! per block, read the status block. The output is compared with the convolution by its
//! definition (O(n*m)) on short inputs.
//!
//! The responses are built here from time-domain samples (`nativ64_victory::dsp::layout`); the
//! title's own stay out of the tree. How the result sounds in the title's mix is untested.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;

use nativ64::chad::{
    Command, Description, Status, XDspActivate, XDspConnectWithMaximumStreamLimit, XDspDeactivate,
    XDspDisconnect, XDspSubmitCommand,
};
use nativ64_victory::dsp::{gain, layout};

const S_OK: i32 = 0;
const B: usize = 1024;

/// `out[n] = sum of input[m] * ir[n - m]`.
fn direct(input: &[f32], ir: &[f32]) -> Vec<f32> {
    (0..input.len())
        .map(|n| {
            (0..=n)
                .filter(|&m| n - m < ir.len())
                .map(|m| input[m] as f64 * ir[n - m] as f64)
                .sum::<f64>() as f32
        })
        .collect()
}

unsafe fn connect() -> *mut c_void {
    nativ64_victory::dsp::install();
    let mut dsp = null_mut();
    assert_eq!(
        XDspConnectWithMaximumStreamLimit(0x1000, 0x10_0000, 24, 0x80, 1, &mut dsp),
        S_OK
    );
    dsp
}

unsafe fn activate(dsp: *mut c_void, d: &Description) -> (*const Status, *mut c_void) {
    let (mut status, mut stream) = (null(), null_mut());
    assert_eq!(XDspActivate(dsp, d, &mut status, &mut stream), S_OK);
    (status, stream)
}

unsafe fn completed(status: *const Status) -> (u32, i32) {
    (
        (*status).completed.load(Ordering::Acquire),
        (*status).result.load(Ordering::Acquire),
    )
}

#[test]
fn a_mono_convolution_matches_the_definition_through_the_calls() {
    unsafe {
        let dsp = connect();
        let ir: Vec<f32> = (0..1700)
            .map(|i| ((i * 37 % 101) as f32 - 50.0) / 400.0 * (-(i as f32) / 600.0).exp())
            .collect();
        let response = layout(&ir);
        let (status, stream) = activate(
            dsp,
            &Description {
                kind: 1,
                options: 0,
                frames: 0x400,
                channels: 1,
                response_floats: response.len() as u32,
                response: response.as_ptr(),
            },
        );
        let blocks = 6;
        let input: Vec<f32> = (0..B * blocks)
            .map(|i| ((i * 13 % 29) as f32 - 14.0) / 20.0)
            .collect();
        let want = direct(&input, &ir);
        // The last block fades out: its scale goes from 1 to 0.
        let mut output = vec![0f32; B];
        for b in 0..blocks {
            let fade = b == blocks - 1;
            let command = Command {
                scale: [1.0, if fade { 0.0 } else { 1.0 }],
                input: input[b * B..].as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
            assert_eq!(ticket, b as u32 + 1);
            assert_eq!(completed(status), (ticket, S_OK));
            for n in 0..B {
                let scale = if fade { 1.0 - n as f32 / B as f32 } else { 1.0 };
                let w = want[b * B + n] * gain() * scale;
                assert!(
                    (output[n] - w).abs() < 4e-3,
                    "block {b}, sample {n}: {} vs {w}",
                    output[n]
                );
            }
        }
        let c = nativ64::chad::counters();
        assert!(c.computed >= blocks as u64);
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}

/// The stream of the source's own test: a response of one sample, 0.5, two samples late.
#[test]
fn a_delayed_sample_response_delays_and_scales() {
    unsafe {
        let dsp = connect();
        let response = layout(&[0.0, 0.0, 0.5]);
        let (status, stream) = activate(
            dsp,
            &Description {
                kind: 1,
                options: 0,
                frames: 0x400,
                channels: 1,
                response_floats: response.len() as u32,
                response: response.as_ptr(),
            },
        );
        let input: Vec<f32> = (0..0x400).map(|i| (i % 7) as f32 / 7.0).collect();
        let mut output = vec![0f32; 0x400];
        let command = Command {
            scale: [1.0, 1.0],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0;
        assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
        assert_eq!(completed(status), (1, S_OK));
        for n in 2..0x400 {
            let want = input[n - 2] * 0.5 * gain();
            assert!(
                (output[n] - want).abs() < 1e-4,
                "sample {n}: {} vs {want}",
                output[n]
            );
        }
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}

/// What is not computed still completes, with zeros: stereo and 512-frame convolutions,
/// other kinds, and a response that is not in the layout.
#[test]
fn streams_that_are_not_computed_answer_with_silence() {
    unsafe {
        let dsp = connect();
        let response = layout(&[0.5, 0.25]);
        let mono = Description {
            kind: 1,
            options: 0,
            frames: 0x400,
            channels: 1,
            response_floats: response.len() as u32,
            response: response.as_ptr(),
        };
        let silent = [
            Description {
                options: 2,
                channels: 2,
                ..mono
            },
            Description {
                frames: 0x200,
                ..mono
            },
            Description {
                kind: 2,
                response_floats: 0,
                response: null(),
                ..mono
            },
            Description {
                response_floats: 100,
                ..mono
            },
            Description {
                response_floats: 0,
                response: null(),
                ..mono
            },
        ];
        for d in silent {
            let (status, stream) = activate(dsp, &d);
            let samples = (d.frames * d.channels) as usize;
            let input = vec![0.5f32; samples];
            let mut output = vec![1f32; samples];
            let command = Command {
                scale: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0;
            assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
            assert_eq!(completed(status), (ticket, S_OK));
            assert!(output.iter().all(|&s| s == 0.0));
            assert_eq!(XDspDeactivate(stream), S_OK);
        }
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}
