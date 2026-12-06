//! What the renderer did in each of the last frames, for the flash watch: a
//! flash's frame is printed beside its neighbours', so that what it did
//! otherwise stands out.
//!
//! A frame's record is what the counters the renderer keeps anyway moved by
//! between the present before and its own, read where its picture is sent
//! (on the submitting thread, [`take`]): about a hundred loads, no lock that
//! anybody waits at. Three things are noted with more than a number, each
//! where it happens and only while frames are watched: the slots that showed
//! the neutral texture in place of one not uploaded yet (the first
//! [`DETAILS`] of a frame: slot, the texture's address, size and format;
//! words stored without a lock), and the pipelines bound for the first time
//! and the reasons draws were dropped (the first [`TEXTS`]: both are places
//! that write a line or take a lock already).
//!
//! What a frame is here: what was prepared and sent between two presents on
//! the submitting thread. Counters the title's recording threads move
//! (draws dropped, first binds, the texture pass of a list translated at
//! the call) may belong to the frame after: read the neighbours too. A frame
//! that was left out (no free buffer) has no record, and the next one's
//! covers both.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Frames whose records are kept.
pub(super) const KEPT: usize = 8;
/// Slots given the neutral texture noted of a frame, at most.
const DETAILS: usize = 6;
/// First binds, and reasons of drops, noted of a frame, at most.
const TEXTS: usize = 4;

/// What is counted, in the order of [`counts`].
const NAMES: [&str; COUNTS] = [
    "ms since the present before",
    "draws run",
    "dispatches run",
    "draws and dispatches dropped for want of a host pipeline",
    "pipelines bound for the first time",
    "slots given the neutral texture (VICTORY_SHOW_AFTER)",
    "slots held back for a texture made a moment ago (VICTORY_SHOW_NEW_LATER)",
    "slots made null as another texture was written to them",
    "slots that kept showing their old texture meanwhile",
    "slots made null as their memory was another's",
    "texture uploads recorded",
    "texture uploads left out as unchanged",
    "textures picked by index brought up to date",
    "textures picked by index changed after their upload",
    "textures the audit found different from title memory",
    "texture passes run ahead of a decoration bake",
    "submissions begun",
    "submissions sent ahead",
    "settles of the submissions in the air",
    "ms settles waited for the card",
    "landings",
    "written-down lists held back (VICTORY_THIN)",
];
const COUNTS: usize = 22;
/// The place of the milliseconds: a time, not a counter.
const MS: usize = 0;
/// Counters in microseconds, printed as milliseconds.
const MICROSECONDS: [usize; 1] = [19];

/// The counters as they stand (some go back to 0 with the frame-rate line).
fn counts() -> [u64; COUNTS] {
    let slots = crate::descriptor::host::pop_causes();
    let [sent, settles, settle_us, landings] = crate::host::flash_counts();
    [
        crate::host::now_ms(),
        crate::draw::drawn(),
        crate::draw::dispatched(),
        crate::draw::dropped_now(),
        FIRST_BINDS.load(Relaxed),
        slots[2],
        crate::descriptor::host::NEW_LATER.load(Relaxed),
        slots[0],
        slots[1],
        slots[3],
        crate::copystat::peek(crate::copystat::C::TexUploads),
        crate::copystat::peek(crate::copystat::C::TexSkipped),
        crate::draw::HEAP_TEXTURES.load(Relaxed),
        crate::draw::HEAP_TEXTURES_RECHECKED[1].load(Relaxed),
        crate::audit::differs(),
        crate::draw::EARLY_TEXTURE_PASSES[1].load(Relaxed),
        crate::host::submissions().0,
        sent,
        settles,
        settle_us,
        landings,
        crate::list::thin::held_back(),
    ]
}

/// A slot that was given the neutral texture: which, and the texture it is
/// to show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Neutral {
    slot: u32,
    /// Where the title placed the texture; of a texture object, the object.
    address: u64,
    placed: bool,
    width: u32,
    height: u32,
    format: u32,
}

/// A frame's record.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Record {
    pub(super) frame: u64,
    counts: [u64; COUNTS],
    /// Slots given the neutral texture, and the first of them.
    neutral_all: u64,
    neutral: Vec<Neutral>,
    /// First binds and drops noted, and the first of each.
    noted: [u64; 2],
    binds: Vec<String>,
    drops: Vec<String>,
}

/// Pipelines bound for the first time, since the start.
static FIRST_BINDS: AtomicU64 = AtomicU64::new(0);
/// Since the last record: slots given the neutral texture, and the first of
/// them as three words each ([`Neutral`]).
static NEUTRAL_NOTED: AtomicU64 = AtomicU64::new(0);
static NEUTRAL: [[AtomicU64; 3]; DETAILS] = [const { [const { AtomicU64::new(0) }; 3] }; DETAILS];
/// Since the last record: first binds and drops noted, and the first of
/// them.
static TEXTS_NOTED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static NOTED: Mutex<[Vec<String>; 2]> = Mutex::new([Vec::new(), Vec::new()]);

/// Slot `slot` shows the neutral texture until the texture of `view` is
/// uploaded.
pub(super) fn neutral(slot: u32, view: &crate::descriptor::View) {
    use crate::descriptor::View;
    let (address, placed, width, height, format) = match view {
        View::Placed(_, resource, desc) => (u64::from(desc[10]) | u64::from(desc[11]) << 32, true, resource[4], resource[6], resource[8]),
        View::Shader(resource, _) => (*resource as u64, false, 0, 0, 0),
        _ => return,
    };
    let n = NEUTRAL_NOTED.fetch_add(1, Relaxed) as usize;
    if let Some(words) = NEUTRAL.get(n) {
        words[0].store(address, Relaxed);
        words[1].store(u64::from(slot) | u64::from(format & 0xffff) << 32 | u64::from(placed) << 63, Relaxed);
        words[2].store(u64::from(width) | u64::from(height) << 32, Relaxed);
    }
}

fn text(which: usize, what: impl FnOnce() -> String) {
    if (TEXTS_NOTED[which].fetch_add(1, Relaxed) as usize) < TEXTS {
        let what: String = what().chars().take(200).collect();
        NOTED.lock().unwrap_or_else(|e| e.into_inner())[which].push(what);
    }
}

/// A pipeline with the shaders `shaders` says was bound for the first time
/// (`noting`: while frames are watched).
pub(super) fn first_bind(noting: bool, shaders: impl FnOnce() -> String) {
    FIRST_BINDS.fetch_add(1, Relaxed);
    if noting {
        text(0, shaders);
    }
}

/// A draw or dispatch was dropped for `why`.
pub(super) fn dropped(why: &str) {
    text(1, || why.to_owned());
}

/// The counters as they stood at the record before.
static BEFORE: Mutex<Option<[u64; COUNTS]>> = Mutex::new(None);

/// The record of `frame`: what moved since the record before (nothing, for
/// the first).
pub(super) fn take(frame: u64) -> Record {
    let now = counts();
    let before = BEFORE.lock().unwrap_or_else(|e| e.into_inner()).replace(now).unwrap_or(now);
    let mut record = Record { frame, counts: moved(&before, &now), ..Default::default() };
    record.neutral_all = NEUTRAL_NOTED.swap(0, Relaxed);
    record.neutral = NEUTRAL[..(record.neutral_all as usize).min(DETAILS)]
        .iter()
        .map(|words| {
            let [address, slot, size] = [0, 1, 2].map(|i| words[i].load(Relaxed));
            Neutral {
                slot: slot as u32,
                address,
                placed: slot >> 63 != 0,
                width: size as u32,
                height: (size >> 32) as u32,
                format: (slot >> 32) as u32 & 0xffff,
            }
        })
        .collect();
    if TEXTS_NOTED.iter().any(|n| n.load(Relaxed) > 0) {
        let mut texts = NOTED.lock().unwrap_or_else(|e| e.into_inner());
        record.noted = [0, 1].map(|i| TEXTS_NOTED[i].swap(0, Relaxed));
        let [binds, drops] = std::mem::take(&mut *texts);
        (record.binds, record.drops) = (binds, drops);
    }
    record
}

/// How far each counter moved from `before` to `now`. One that went back
/// to 0 in between (the frame-rate line takes some) counts from there.
fn moved(before: &[u64; COUNTS], now: &[u64; COUNTS]) -> [u64; COUNTS] {
    std::array::from_fn(|i| if now[i] >= before[i] { now[i] - before[i] } else { now[i] })
}

/// Whether the flash's values of a counter are otherwise than `others`, the
/// values of the frames around it: beyond their highest or below their
/// lowest by more than they differ among themselves, and by more than an
/// eighth.
fn stands_out(flash: &[u64], others: &[u64]) -> bool {
    let (Some(&low), Some(&high)) = (others.iter().min(), others.iter().max()) else {
        return false;
    };
    let room = (high - low).max(high / 8);
    flash.iter().any(|&v| v > high + room || v + room < low)
}

/// The lines of the flash that began in frame `first` and lasted `frames`,
/// its block at the pixels `at` (left, top, right, bottom): the records of
/// up to three frames before it, its own and those after, counter by
/// counter, and then what was noted of each.
pub(super) fn lines(records: &VecDeque<Record>, first: u64, frames: u64, at: [u32; 4]) -> Vec<String> {
    let flash = first..first + frames;
    let shown: Vec<&Record> = records.iter().filter(|r| r.frame + 3 >= first && r.frame <= flash.end).collect();
    if !shown.iter().any(|r| flash.contains(&r.frame)) {
        return vec![format!("flash watch: frame {first}: no record of what the renderer did in it was kept")];
    }
    let title: Vec<String> =
        shown.iter().map(|r| if flash.contains(&r.frame) { format!("[{}]", r.frame) } else { r.frame.to_string() }).collect();
    let (mut out, mut same, mut none) = (Vec::new(), Vec::new(), Vec::new());
    for (i, name) in NAMES.iter().enumerate() {
        let value = |r: &Record| if MICROSECONDS.contains(&i) { r.counts[i] / 1000 } else { r.counts[i] };
        let inside: Vec<u64> = shown.iter().filter(|r| flash.contains(&r.frame)).map(|r| value(r)).collect();
        let outside: Vec<u64> = shown.iter().filter(|r| !flash.contains(&r.frame)).map(|r| value(r)).collect();
        if inside.iter().chain(&outside).all(|&v| v == 0) {
            none.push(*name);
            continue;
        }
        let values: Vec<String> =
            shown.iter().map(|r| if flash.contains(&r.frame) { format!("[{}]", value(r)) } else { value(r).to_string() }).collect();
        let text = format!("{name} {}", values.join(" "));
        if i != MS && stands_out(&inside, &outside) { out.push(text) } else { same.push(text) }
    }
    let list = |texts: Vec<String>| if texts.is_empty() { "nothing".to_owned() } else { texts.join("; ") };
    let mut lines = vec![format!(
        "flash watch: what the renderer did in frames {} (the flash in brackets, its block at pixels x {}..{}, y {}..{}; each \
         frame from the present before it to its own, as the submitting thread saw it): otherwise in the flash than around it: \
         {}; as around it: {}; 0 in all of them: {}",
        title.join(" "),
        at[0],
        at[2],
        at[1],
        at[3],
        list(out),
        list(same),
        if none.is_empty() { "nothing".to_owned() } else { none.join(", ") },
    )];
    for r in shown {
        let which = if flash.contains(&r.frame) { "the flash's frame" } else { "frame" };
        if !r.neutral.is_empty() {
            let slots: Vec<String> = r
                .neutral
                .iter()
                .map(|n| match n.placed {
                    true => format!("slot {} for the texture at {:#x}, {}x{} format {}", n.slot, n.address, n.width, n.height, n.format),
                    false => format!("slot {} for the texture object {:#x}", n.slot, n.address),
                })
                .collect();
            lines.push(format!(
                "flash watch: {which} {}: the first {} of the {} slots given the neutral texture: {}",
                r.frame,
                slots.len(),
                r.neutral_all.max(slots.len() as u64),
                slots.join("; ")
            ));
        }
        for (texts, what, all) in [
            (&r.binds, "pipelines bound for the first time", r.noted[0]),
            (&r.drops, "draws and dispatches dropped", r.noted[1]),
        ] {
            if !texts.is_empty() {
                lines.push(format!(
                    "flash watch: {which} {}: the first {} of the {} {what}: {}",
                    r.frame,
                    texts.len(),
                    all.max(texts.len() as u64),
                    texts.join("; ")
                ));
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(frame: u64, set: &[(usize, u64)]) -> Record {
        let mut counts = [0; COUNTS];
        (counts[MS], counts[1], counts[16]) = (16, 4000 + frame % 3, 12);
        for &(i, v) in set {
            counts[i] = v;
        }
        Record { frame, counts, ..Default::default() }
    }

    #[test]
    fn every_counter_has_a_name() {
        assert_eq!(counts().len(), NAMES.len());
        assert!(NAMES[5].contains("neutral") && NAMES[4].contains("first time") && NAMES[3].contains("dropped"));
        assert!(NAMES[MICROSECONDS[0]].starts_with("ms "));
    }

    #[test]
    fn counters_move_and_start_again_after_the_line_took_them() {
        let mut before = [5; COUNTS];
        let mut now = [9; COUNTS];
        (before[3], now[3]) = (700, 2);
        let moved = moved(&before, &now);
        assert_eq!((moved[0], moved[3]), (4, 2));
    }

    #[test]
    fn what_the_flash_did_otherwise_stands_out() {
        // Nothing around it, something in it.
        assert!(stands_out(&[12], &[0, 0, 0, 0]));
        // Draws as every frame's.
        assert!(!stands_out(&[4013], &[4010, 4012, 4011]));
        // Ten times the uploads, and none where there always are some.
        assert!(stands_out(&[41], &[3, 2, 2, 3]) && stands_out(&[0], &[30, 34, 31]));
        // One frame of a flash of two is enough; no neighbours, no saying.
        assert!(stands_out(&[3, 60], &[3, 2]) && !stands_out(&[60], &[]));
    }

    #[test]
    fn a_flash_is_printed_beside_its_neighbours() {
        let mut records: VecDeque<Record> = (1654..=1661).map(|f| record(f, &[(19, 2500)])).collect();
        // The flash's frame: 12 slots given the neutral texture, 41 uploads
        // where there are 2 or 3, a first bind; the frame before it dropped
        // draws.
        for r in records.iter_mut() {
            r.counts[10] = 2 + r.frame % 2;
        }
        let flash = &mut records[6];
        assert_eq!(flash.frame, 1660);
        (flash.counts[5], flash.counts[10], flash.counts[4]) = (12, 41, 1);
        (flash.neutral_all, flash.noted) = (12, [1, 0]);
        flash.neutral = vec![
            Neutral { slot: 5123, address: 0x7f12_3400_0000, placed: true, width: 1024, height: 512, format: 77 },
            Neutral { slot: 77, address: 0x1_8000_2000, placed: false, width: 0, height: 0, format: 0 },
        ];
        flash.binds = vec!["vertex 1a2b, pixel 3c4d".to_owned()];
        (records[5].counts[3], records[5].drops) = (9, vec!["[vertex 9f9f, pixel 0101]: host pipeline being made".to_owned()]);
        records[5].noted = [0, 9];
        let lines = lines(&records, 1660, 1, [1120, 560, 1440, 880]);
        assert_eq!(
            lines,
            [
                "flash watch: what the renderer did in frames 1657 1658 1659 [1660] 1661 (the flash in brackets, its block at \
                 pixels x 1120..1440, y 560..880; each frame from the present before it to its own, as the submitting thread saw \
                 it): otherwise in the flash than around it: pipelines \
                 bound for the first time 0 0 0 [1] 0; slots given the neutral texture (VICTORY_SHOW_AFTER) 0 0 0 [12] 0; texture \
                 uploads recorded 3 2 3 [41] 3; as around it: ms since the present before 16 16 16 [16] 16; draws run 4001 4002 \
                 4000 [4001] 4002; draws and dispatches dropped for want of a host pipeline 0 0 9 [0] 0; submissions begun 12 12 \
                 12 [12] 12; ms settles waited for the card 2 2 2 [2] 2; 0 in all of them: dispatches run, slots held back for a \
                 texture made a moment ago (VICTORY_SHOW_NEW_LATER), slots made null as another texture was written to them, \
                 slots that kept showing their old texture meanwhile, slots made null as their memory was another's, texture \
                 uploads left out as unchanged, textures picked by index brought up to date, textures picked by index changed \
                 after their upload, textures the audit found different from title memory, texture passes run ahead of a \
                 decoration bake, submissions sent ahead, settles of the submissions in the air, landings, written-down lists \
                 held back (VICTORY_THIN)",
                "flash watch: frame 1659: the first 1 of the 9 draws and dispatches dropped: [vertex 9f9f, pixel 0101]: host \
                 pipeline being made",
                "flash watch: the flash's frame 1660: the first 2 of the 12 slots given the neutral texture: slot 5123 for the \
                 texture at 0x7f1234000000, 1024x512 format 77; slot 77 for the texture object 0x180002000",
                "flash watch: the flash's frame 1660: the first 1 of the 1 pipelines bound for the first time: vertex 1a2b, pixel \
                 3c4d",
            ]
        );
        // A flash of two frames, at the end of what is kept; one whose
        // records are gone.
        let two = lines_of(&records, 1660, 2);
        assert!(two.starts_with("flash watch: what the renderer did in frames 1657 1658 1659 [1660] [1661] (the flash"), "{two}");
        assert_eq!(lines_of(&records, 1700, 1), "flash watch: frame 1700: no record of what the renderer did in it was kept");
    }

    fn lines_of(records: &VecDeque<Record>, first: u64, frames: u64) -> String {
        lines(records, first, frames, [0, 0, 2560, 1440]).remove(0)
    }

    /// What is noted where it happens comes out with the next record, the
    /// first of each only, and the record after has none of it.
    #[test]
    fn what_is_noted_goes_into_the_next_record() {
        use crate::descriptor::View;
        let _ = take(1);
        let mut resource = [0u32; 14];
        (resource[4], resource[6], resource[8]) = (2048, 1024, 98);
        let mut desc = [0u32; 16];
        (desc[10], desc[11]) = (0x3400_0000, 0x7f12);
        for slot in 0..DETAILS as u32 + 3 {
            neutral(100 + slot, &View::Placed(false, resource, desc));
        }
        neutral(7, &View::Sampler([0; 13]));
        for n in 0..TEXTS + 2 {
            first_bind(true, || format!("pixel {n}"));
            dropped(&format!("skipped shader {n}"));
        }
        first_bind(false, || unreachable!("nothing is noted while no frame is watched"));
        let record = take(2);
        assert_eq!(record.frame, 2);
        assert_eq!(record.neutral.len(), DETAILS);
        assert_eq!(
            record.neutral[0],
            Neutral { slot: 100, address: 0x7f12_3400_0000, placed: true, width: 2048, height: 1024, format: 98 }
        );
        assert_eq!(record.neutral[DETAILS - 1].slot, 100 + DETAILS as u32 - 1);
        assert_eq!(record.binds, ["pixel 0", "pixel 1", "pixel 2", "pixel 3"]);
        assert_eq!((record.drops.len(), record.neutral_all, record.noted), (TEXTS, DETAILS as u64 + 3, [TEXTS as u64 + 2; 2]));
        assert_eq!(record.counts[4], TEXTS as u64 + 3);
        let after = take(3);
        assert!(after.neutral.is_empty() && after.binds.is_empty() && after.drops.is_empty());
        assert_eq!(after.counts[4], 0);
    }
}
