//! The frame rate the title is told (`VICTORY_TITLE_FPS`), from VIctory-NVIDIA
//! `crates/victory-loader/src/frame_rate.rs` (main), with PR #269 (JARVIX: the rate follows our
//! clock's `VICTORY_FRAME_INTERVAL_US` too) and the frame-rate part of PR #65 (VI Personal: with
//! no cap of ours the title is told 59, not its "no limit").
//!
//! What the title does (image offsets): its graphics settings hold a frame rate (+0x210 of the
//! settings object, 30 on Series X). Two functions that apply the settings, +0x1e0fb30 and
//! +0x22434a0, make a frame time of it, `1e6 / clamp(rate)` (0 and 1000 or more are 1000, "no
//! limit"), stored at +0x98f84ac; +0x247ab10 makes the frame interval it asks the device for
//! (`SetFrameIntervalX`) of it, and +0x120530 is a limiter of its own on the performance
//! counter. Its simulation steps at least `1 / rate` a frame (+0x2241fd0 reads the same
//! setting), so at 30 every frame shorter than 33.3 ms still moves game time 33.3 ms. A
//! per-frame scale (+0x234490) is 0.5 from 60 up, which is why "no limit" (1000) runs half
//! speed at real frame rates below 60: #65 tells it 59 instead.
//!
//! Here the two loads of the setting (`mov eax, [reg+0x210]`) become `mov eax, rate; nop`, and
//! +0x2241fd0's `cmp dword [rax+0x210], 0` becomes `mov eax, rate; jmp` to its `vcvtsi2ss`.
//! The setting itself is left as it is. Our frame clock (`victory-gpu`'s `frame`,
//! `VICTORY_FRAME_INTERVAL_MS` / `_US`, the F1 menu's cap) is not changed by this.

use nativ64::image_patch::{Patch, PatchSet};

/// `VICTORY_TITLE_FPS`: a rate from 1 to 1000; `clock`, the rate of our clock's interval
/// (`VICTORY_FRAME_INTERVAL_MS`, else `VICTORY_FRAME_INTERVAL_US`; without either, or with no
/// wait of ours, 59); `off` or empty, nothing. `var` reads the other variables.
pub fn asked(value: &str, var: &dyn Fn(&str) -> Option<String>) -> Result<Option<u32>, String> {
    match value.trim() {
        "" | "off" => Ok(None),
        "clock" => Ok(Some(clock_rate(var))),
        n => match n.parse::<u32>() {
            Ok(r) if (1..=1000).contains(&r) => Ok(Some(r)),
            _ => Err("expected a frame rate from 1 to 1000, `clock` or `off`; the title's own rate kept".into()),
        },
    }
}

/// #65's "no limit" rate: real speed from 15 to 59 frames a second.
pub const NO_CAP_RATE: u32 = 59;

/// The rate for our clock's interval: `1000 / ms` rounded (16.667 → 60), 59 for none.
pub fn clock_rate(var: &dyn Fn(&str) -> Option<String>) -> u32 {
    let ms = var("VICTORY_FRAME_INTERVAL_MS")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|ms| ms.is_finite() && (0.0..=1000.0).contains(ms))
        .or_else(|| {
            var("VICTORY_FRAME_INTERVAL_US")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|us| (1_000..=1_000_000).contains(us))
                .map(|us| us as f64 / 1000.0)
        });
    match ms {
        // No wait of ours (MS 0), or the launcher's no-cap 1000 us: the title's limiter must
        // not hold frames, and its "no limit" would halve a per-frame scale.
        Some(ms) if ms > 1.0 => ((1000.0 / ms).round() as u32).clamp(1, 1000),
        _ => NO_CAP_RATE,
    }
}

/// The frame time the title derives from a rate, in microseconds, as its code does
/// (single-precision division, truncated).
pub fn title_frame_us(rate: u32) -> u32 {
    let clamped = if rate == 0 || rate >= 1000 { 1000 } else { rate };
    (1_000_000.0_f32 / clamped as f32) as u32
}

/// The interval the title then asks for, in microseconds, on a 60 Hz display (or 120 Hz).
pub fn title_interval_us(rate: u32, display_120: bool) -> u32 {
    const TABLE: [[u32; 5]; 2] = [[16667, 16667, 33333, 50000, 66667], [8333, 8333, 16667, 25000, 33333]];
    let fps = (1_000_000.0_f32 / title_frame_us(rate) as f32) as u32 & 0xffff;
    let display = if display_120 { 120 } else { 60 };
    let index = if fps <= display { (display / fps.max(1)).min(4) } else { 1 };
    TABLE[usize::from(display_120)][index as usize]
}

/// The three reads: where, and the bytes checked there (the read and the instruction after it).
const LOADS: [(u32, [u8; 11]); 2] = [
    // +0x1e0fb30: mov eax, [rdi+0x210] ; mov edx, 1000
    (0x01e0_fc62, [0x8b, 0x87, 0x10, 0x02, 0, 0, 0xba, 0xe8, 0x03, 0, 0]),
    // +0x22434a0: mov eax, [rsi+0x210] ; mov edx, 1000
    (0x0224_359a, [0x8b, 0x86, 0x10, 0x02, 0, 0, 0xba, 0xe8, 0x03, 0, 0]),
];
/// +0x2241fd0: cmp dword [rax+0x210], 0 ; je ; call ; mov eax, [rax+0x210] ; vcvtsi2ss xmm0, xmm0, rax
const SIM_RATE: u32 = 0x0224_1fdb;
const STOCK_SIM_RATE: [u8; 25] = [
    0x83, 0xb8, 0x10, 0x02, 0, 0, 0, 0x74, 0x12, 0xe8, 0xc7, 0xa1, 0xe0, 0x02, 0x8b, 0x80, 0x10, 0x02, 0, 0, 0xc4, 0xe1, 0xfa,
    0x2a, 0xc0,
];

/// The set that tells the title `rate` (1 to 1000).
pub fn title_rate(rate: u32) -> PatchSet {
    let r = rate.to_le_bytes();
    let mut patches: Vec<Patch> = LOADS
        .iter()
        .map(|(rva, stock)| Patch {
            name: format!("frame rate setting read at +{rva:#x}"),
            rva: *rva,
            expect: stock.to_vec(),
            offset: 0,
            write: vec![0xb8, r[0], r[1], r[2], r[3], 0x90], // mov eax, rate ; nop
        })
        .collect();
    // mov eax, rate ; jmp +13 (to the vcvtsi2ss, 20 bytes on)
    patches.push(Patch {
        name: "simulation's shortest step".into(),
        rva: SIM_RATE,
        expect: STOCK_SIM_RATE.to_vec(),
        offset: 0,
        write: vec![0xb8, r[0], r[1], r[2], r[3], 0xeb, 0x0d],
    });
    PatchSet { name: format!("the title's frame rate {rate} (VICTORY_TITLE_FPS)"), patches }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |n| list.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string())
    }

    #[test]
    fn rates_asked_for() {
        let none = vars(&[]);
        assert_eq!(asked("off", &none), Ok(None));
        assert_eq!(asked("60", &none), Ok(Some(60)));
        assert!(asked("0", &none).is_err() && asked("1001", &none).is_err() && asked("fast", &none).is_err());
        assert_eq!(asked("clock", &none), Ok(Some(NO_CAP_RATE)));
        assert_eq!(asked("clock", &vars(&[("VICTORY_FRAME_INTERVAL_MS", "16.667")])), Ok(Some(60)));
        assert_eq!(asked("clock", &vars(&[("VICTORY_FRAME_INTERVAL_MS", "8.333")])), Ok(Some(120)));
        assert_eq!(asked("clock", &vars(&[("VICTORY_FRAME_INTERVAL_MS", "0")])), Ok(Some(NO_CAP_RATE)));
        // #269: the microsecond clock counts too; its 1000 is the launcher's no cap
        assert_eq!(asked("clock", &vars(&[("VICTORY_FRAME_INTERVAL_US", "33333")])), Ok(Some(30)));
        assert_eq!(asked("clock", &vars(&[("VICTORY_FRAME_INTERVAL_US", "1000")])), Ok(Some(NO_CAP_RATE)));
        // MS first
        assert_eq!(
            asked("clock", &vars(&[("VICTORY_FRAME_INTERVAL_MS", "25"), ("VICTORY_FRAME_INTERVAL_US", "16667")])),
            Ok(Some(40))
        );
    }

    /// Upstream's tests of the title's own arithmetic.
    #[test]
    fn the_titles_intervals() {
        assert_eq!(title_frame_us(30), 33333);
        assert_eq!(title_frame_us(60), 16666);
        assert_eq!(title_frame_us(0), 1000);
        assert_eq!(title_interval_us(30, false), 33333);
        assert_eq!(title_interval_us(40, true), 25000);
        assert_eq!(title_interval_us(59, false), 16667);
        assert_eq!(title_interval_us(120, true), 8333);
        assert_eq!(title_interval_us(20, false), 50000);
    }

    #[test]
    fn the_replacements_load_the_rate() {
        let set = title_rate(59);
        assert_eq!(set.patches[0].write, [0xb8, 59, 0, 0, 0, 0x90]);
        let sim = &set.patches[2];
        assert_eq!(sim.write.len() + usize::from(sim.write[6]), 20, "the jump lands on the title's vcvtsi2ss");
        assert_eq!(sim.expect[20..], [0xc4, 0xe1, 0xfa, 0x2a, 0xc0]);
    }
}
