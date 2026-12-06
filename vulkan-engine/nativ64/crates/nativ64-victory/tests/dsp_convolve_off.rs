//! `VICTORY_DSP_CONVOLVE=0`: the convolution is not handed to nativ64, so a mono 1024-frame
//! stream is activated and its commands complete as before, with zeros in the output. (The
//! way back for the calls themselves, `NATIV64_DSP=0`, is nativ64's `tests/dsp_off.rs`.)
//!
//! A separate test binary: the switch is read once per process.

use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;

use nativ64::chad::{
    Command, Description, XDspActivate, XDspConnectWithMaximumStreamLimit, XDspDeactivate,
    XDspDisconnect, XDspSubmitCommand,
};

#[test]
fn with_the_convolution_off_the_stream_answers_with_silence() {
    // (Before anything reads it; edition 2021: no other thread reads the environment.)
    std::env::set_var("VICTORY_DSP_CONVOLVE", "0");
    std::env::remove_var("NATIV64_DSP");
    nativ64_victory::dsp::install();
    unsafe {
        let mut dsp = null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(0x1000, 0x10_0000, 24, 0x80, 1, &mut dsp),
            0
        );
        let response = nativ64_victory::dsp::layout(&[0.0, 0.0, 0.5]);
        let description = Description {
            kind: 1,
            options: 0,
            frames: 0x400,
            channels: 1,
            response_floats: response.len() as u32,
            response: response.as_ptr(),
        };
        let (mut status, mut stream) = (null(), null_mut());
        assert_eq!(XDspActivate(dsp, &description, &mut status, &mut stream), 0);
        let input = vec![0.5f32; 0x400];
        let mut output = vec![1f32; 0x400];
        let command = Command {
            scale: [1.0, 1.0],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0u32;
        assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), 0);
        assert_eq!(ticket, 1);
        assert_eq!((*status).completed.load(Ordering::Acquire), 1);
        assert!(output.iter().all(|&s| s == 0.0));
        let c = nativ64::chad::counters();
        assert_eq!((c.computed, c.silent), (0, 1));
        assert_eq!(XDspDeactivate(stream), 0);
        assert_eq!(XDspDisconnect(dsp), 0);
    }
}
