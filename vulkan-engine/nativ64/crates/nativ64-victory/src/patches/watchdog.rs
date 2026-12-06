//! `VICTORY_WATCHDOG=0`: the title's hang detector never raises its report. It hides real
//! hangs: for diagnosis (a run that must reach a place despite a stall of ours) and slow runs.
//!
//! What the title does (image offsets, from the disassembly; no upstream source). +0x2215a20
//! starts a thread at +0x2215a60 that, once a second (a 1,000 ms sleep):
//! - while bit 0 of +0x71b6330 is set (the title's suspend event 0x24 sets it, resume 0x25
//!   clears it, +0x22159c0), starts its count again and checks nothing;
//! - if +0x71b6334 is non-zero, compares the time stamps of a table of 64 groups (+0x6844a20)
//!   with a threshold and reports a stamp past it (`jae` at +0x2215bdc);
//! - else counts 30 passes in which the heartbeat (+0x71b6338, written from the performance
//!   counter by +0x22159f0) did not move, and reports at the 30th (`je` at +0x2215c70; the
//!   second copy of the loop, taken when +0x71b62f0 is set at the start, at +0x2215d84).
//! The report calls the hook +0x22161f0 registered (+0x23cf620, which logs a message and
//! writes to address 0 at +0x23cf683), then writes to address 0 itself (+0x2215c35, or
//! +0x2215da9 in the second copy): the `0xc0000005` at `image+0x23cf683` / `+0x2215c35` our
//! runs show.
//!
//! The patch removes the three report decisions (each a 2-byte conditional jump) and nothing
//! else: the thread still sleeps, counts, pauses, and stops when the title's shutdown
//! (+0x22161b0: pause off, stop bit +0x71b6340 on, then a wait for the thread) asks it to.
//! Forcing the pause instead would leave the thread looping past that wait.

use nativ64::image_patch::{Patch, PatchSet};

const SITES: [(&str, u32, [u8; 6], usize); 3] = [
    // vucomiss xmm8, xmm7 ; jae report
    ("a thread's time stamp past the threshold", 0x0221_5bd8, [0xc5, 0x78, 0x2e, 0xc7, 0x73, 0x2e], 4),
    // dec ebp ; je report ; mov ebx, ebp
    ("30 s without a heartbeat", 0x0221_5c6e, [0xff, 0xcd, 0x74, 0x04, 0x89, 0xeb], 2),
    // dec ebp ; je report ; mov eax, ebp (the second copy of the loop)
    ("30 s without a heartbeat (second loop)", 0x0221_5d82, [0xff, 0xcd, 0x74, 0x04, 0x89, 0xe8], 2),
];

pub fn off() -> PatchSet {
    PatchSet {
        name: "the title's hang report (VICTORY_WATCHDOG=0)".into(),
        patches: SITES
            .iter()
            .map(|(name, rva, stock, at)| Patch {
                name: (*name).into(),
                rva: *rva,
                expect: stock.to_vec(),
                offset: *at,
                write: vec![0x66, 0x90], // xchg ax, ax: two bytes of nothing
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn each_site_loses_its_conditional_jump_only() {
        for p in super::off().patches {
            assert!(matches!(p.expect[p.offset], 0x73 | 0x74), "{}", p.name);
            assert_eq!(p.write.len(), 2);
            assert_eq!(p.offset + 2, p.expect.len() - if p.expect[0] == 0xc5 { 0 } else { 2 });
        }
    }
}
