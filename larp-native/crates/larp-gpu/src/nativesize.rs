//! Target sizes under native render. With the title's TAA2 scale patched to
//! 1.0 (nativ64's `LARP_NATIVE_RENDER=1`, or a wide output's native
//! profile), the title draws its scene at the output size. Above 2560x1440
//! that picture smears and ghosts (issue #3, and our own 3840x2160 and
//! 3440x1440 runs); at 2560x1440 and below it does not. One explanation,
//! not shown yet, is a target the title still sizes for the stock render:
//! 2/3 of the output, or 2/3 of its own 3840x2160 display mode (2560x1440,
//! the largest native size that stays clean), or half, a quarter or an
//! eighth of either.
//!
//! When the host arms this check ([`arm`]) for an output above 2560x1440,
//! each title texture made as a render, depth or unordered-access target at
//! one of those sizes is logged once per size, format, flags and the title
//! code that asked for it (the first return address inside the title's
//! image). A run with no such line rules that out for textures, not for
//! buffers sized by pixel count (a buffer has no width and height).
//!
//! Off (not armed), each target creation costs one load of [`ARMED`].

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// The output size (`width << 32 | height`), 0 when not armed.
static ARMED: AtomicU64 = AtomicU64::new(0);
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static IMAGE_LEN: AtomicUsize = AtomicUsize::new(0);
/// Targets made at exactly the output size since armed (says the native
/// render really runs at that size).
static AT_OUTPUT: AtomicU64 = AtomicU64::new(0);
/// The most distinct kinds told in a run.
const MOST_TOLD: usize = 64;
static TOLD: Mutex<Option<HashSet<Kind>>> = Mutex::new(None);

/// The largest native size that renders clean, and 2/3 of the title's own
/// 3840x2160 display mode.
const CLEAN_W: u32 = 2560;
const CLEAN_H: u32 = 1440;
const DISPLAY_MODE: (u32, u32) = (3840, 2160);
const D3D12_RESOURCE_DIMENSION_TEXTURE2D: u32 = 3;

/// Arms the check for a native render at `output_w` x `output_h` (the
/// host's call once the TAA2 scale patch is placed), with the title image
/// at `[image_base, image_base + image_len)` for the caller's address. An
/// output at or below 2560x1440 leaves it off.
pub fn arm(output_w: u32, output_h: u32, image_base: usize, image_len: usize) -> bool {
    if !wants(output_w, output_h) {
        return false;
    }
    IMAGE_BASE.store(image_base, Relaxed);
    IMAGE_LEN.store(image_len, Relaxed);
    ARMED.store((u64::from(output_w) << 32) | u64::from(output_h), Relaxed);
    tracing::info!(
        "larp: native render: target size check on at {output_w}x{output_h}: title targets made at a stock render size (2/3 of the output or of 3840x2160, or a half, quarter or eighth of one) are logged once per kind"
    );
    true
}

/// The output size the check is armed for, if it is.
pub fn armed() -> Option<(u32, u32)> {
    let a = ARMED.load(Relaxed);
    (a != 0).then_some(((a >> 32) as u32, a as u32))
}

fn wants(output_w: u32, output_h: u32) -> bool {
    output_w > CLEAN_W || output_h > CLEAN_H
}

/// A target's size against the stock render sizes of `output`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stock {
    /// 2/3 of the output (true) or of the title's 3840x2160 mode (false).
    pub of_output: bool,
    /// The division: 0 the size itself, 1 half, 2 a quarter, 3 an eighth.
    pub shift: u32,
}

fn two_thirds(n: u32) -> u32 {
    (n * 2 + 1) / 3
}

/// Within one of `want` (the title rounds either way).
fn near(got: u64, want: u32) -> bool {
    got.abs_diff(u64::from(want)) <= 1
}

/// Whether a `width` x `height` target is one of the stock render sizes of
/// `output` and not also one of its native sizes.
pub(crate) fn stock_size(output: (u32, u32), width: u64, height: u32) -> Option<Stock> {
    let (w, h) = output;
    for shift in 0..4 {
        if near(width, w >> shift) && near(u64::from(height), h >> shift) {
            return None; // a native size: the output, or a division of it
        }
    }
    for (of_output, base) in [
        (true, (two_thirds(w), two_thirds(h))),
        (
            false,
            (two_thirds(DISPLAY_MODE.0), two_thirds(DISPLAY_MODE.1)),
        ),
    ] {
        for shift in 0..4 {
            if near(width, base.0 >> shift) && near(u64::from(height), base.1 >> shift) {
                return Some(Stock { of_output, shift });
            }
        }
    }
    None
}

/// The first address of `frames` inside `[base, base + len)`, as an offset.
pub(crate) fn title_offset(frames: &[usize], base: usize, len: usize) -> Option<usize> {
    frames
        .iter()
        .find(|&&f| base != 0 && f >= base && f - base < len)
        .map(|&f| f - base)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Kind {
    width: u64,
    height: u32,
    format: u32,
    flags: u32,
    caller: Option<usize>,
}

/// Records `kind`; true when it is new and within [`MOST_TOLD`] (to be
/// logged). The first kind past the limit is said once.
fn first_of(kind: Kind) -> bool {
    let mut g = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let set = g.get_or_insert_with(HashSet::new);
    if set.len() > MOST_TOLD || set.contains(&kind) {
        return false;
    }
    set.insert(kind);
    if set.len() > MOST_TOLD {
        tracing::warn!(
            "larp: native render: more stock-sized target kinds than {MOST_TOLD}: no more are logged"
        );
        return false;
    }
    true
}

/// The stack's return addresses (the title's own frames end the walk:
/// it has no unwind tables of ours, but its first address is recorded).
fn frames() -> Vec<usize> {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut f = [std::ptr::null_mut(); 48];
    // SAFETY: room for 48 frames, no hash.
    let n = unsafe {
        RtlCaptureStackBackTrace(0, f.len() as u32, f.as_mut_ptr(), std::ptr::null_mut())
    };
    f[..usize::from(n)].iter().map(|&p| p as usize).collect()
}

fn flag_names(flags: u32) -> String {
    let names: Vec<&str> = [(0x1, "rt"), (0x2, "ds"), (0x4, "uav")]
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|&(_, n)| n)
        .collect();
    names.join(",")
}

/// A title texture was made with `flags` (render, depth or unordered
/// access target); `crate::resource` calls this for every such creation.
#[inline]
pub(crate) fn target_made(
    dimension: u32,
    width: u64,
    height: u32,
    format: u32,
    flags: u32,
    mips: u16,
    layers: u16,
) {
    let armed = ARMED.load(Relaxed);
    if armed == 0 || dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
        return;
    }
    let output = ((armed >> 32) as u32, armed as u32);
    if width == u64::from(output.0) && height == output.1 {
        AT_OUTPUT.fetch_add(1, Relaxed);
        return;
    }
    let Some(stock) = stock_size(output, width, height) else {
        return;
    };
    let caller = title_offset(&frames(), IMAGE_BASE.load(Relaxed), IMAGE_LEN.load(Relaxed));
    if !first_of(Kind {
        width,
        height,
        format,
        flags,
        caller,
    }) {
        return;
    }
    let base = if stock.of_output {
        format!("2/3 of the {}x{} output", output.0, output.1)
    } else {
        "2/3 of the title's 3840x2160 mode".to_owned()
    };
    let part = ["", ", halved", ", quartered", ", an eighth"][stock.shift as usize];
    let at = caller.map_or_else(
        || "no title code on the stack".to_owned(),
        |o| format!("title+{o:#x}"),
    );
    tracing::warn!(
        "larp: native render: title target {width}x{height} ({base}{part}) format {format} {} mips {mips} layers {layers}, made by {at}; {} targets at the output size so far",
        flag_names(flags),
        AT_OUTPUT.load(Relaxed)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_outputs_above_the_clean_size_arm() {
        assert!(!wants(1920, 1080));
        assert!(!wants(2560, 1440));
        assert!(wants(3840, 2160));
        assert!(wants(3440, 1440));
        assert!(wants(5120, 1440));
        assert!(!arm(2560, 1440, 0x1000, 0x1000));
        assert_eq!(armed(), None, "a clean size leaves it off");
    }

    #[test]
    fn stock_sizes_at_4k() {
        let out = (3840, 2160);
        assert_eq!(
            stock_size(out, 2560, 1440),
            Some(Stock {
                of_output: true,
                shift: 0
            })
        );
        assert_eq!(
            stock_size(out, 1280, 720),
            Some(Stock {
                of_output: true,
                shift: 1
            })
        );
        assert_eq!(
            stock_size(out, 640, 360),
            Some(Stock {
                of_output: true,
                shift: 2
            })
        );
        assert_eq!(
            stock_size(out, 320, 180),
            Some(Stock {
                of_output: true,
                shift: 3
            })
        );
        // The title's rounding either way.
        assert_eq!(
            stock_size(out, 2559, 1441),
            Some(Stock {
                of_output: true,
                shift: 0
            })
        );
        // Native sizes and others are not.
        for (w, h) in [
            (3840, 2160),
            (1920, 1080),
            (960, 540),
            (480, 270),
            (3839, 2160),
            (2048, 2048),
            (2560, 1080),
            (160, 90),
        ] {
            assert_eq!(stock_size(out, w, h), None, "{w}x{h}");
        }
    }

    #[test]
    fn stock_sizes_at_wide_outputs() {
        // 3440x1440: 2/3 is 2293x960; the title's own mode gives 2560x1440.
        let out = (3440, 1440);
        assert_eq!(
            stock_size(out, 2293, 960),
            Some(Stock {
                of_output: true,
                shift: 0
            })
        );
        assert_eq!(
            stock_size(out, 2294, 960),
            Some(Stock {
                of_output: true,
                shift: 0
            })
        );
        assert_eq!(
            stock_size(out, 2560, 1440),
            Some(Stock {
                of_output: false,
                shift: 0
            })
        );
        assert_eq!(
            stock_size(out, 1280, 720),
            Some(Stock {
                of_output: false,
                shift: 1
            })
        );
        assert_eq!(stock_size(out, 3440, 1440), None);
        assert_eq!(stock_size(out, 1720, 720), None);
        // 5120x1440: 2/3 is 3413x960.
        assert_eq!(
            stock_size((5120, 1440), 3413, 960),
            Some(Stock {
                of_output: true,
                shift: 0
            })
        );
    }

    #[test]
    fn the_caller_is_the_first_frame_in_the_title() {
        let base = 0x1_4000_0000;
        let frames = [
            0x5555_0000_1000,
            0x5555_0000_2000,
            base + 0x1d8_f2a3,
            base + 0x40,
        ];
        assert_eq!(title_offset(&frames, base, 0x800_0000), Some(0x1d8_f2a3));
        assert_eq!(title_offset(&frames[..2], base, 0x800_0000), None);
        assert_eq!(
            title_offset(&[base + 0x800_0000], base, 0x800_0000),
            None,
            "one past the end"
        );
        assert_eq!(title_offset(&frames, 0, 0x800_0000), None, "no image known");
    }

    /// The walk records the return address in code with no unwind tables of
    /// ours (the title's image): a stub in a fresh page calls back into us.
    #[cfg(larp_linux_d3d12)]
    #[test]
    fn the_walk_reaches_the_code_that_called_us() {
        static FOUND: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        extern "win64" fn callback() {
            *FOUND.lock().unwrap() = frames();
        }
        // sub rsp, 0x28; call rcx; add rsp, 0x28; ret
        const STUB: [u8; 11] = [
            0x48, 0x83, 0xec, 0x28, 0xff, 0xd1, 0x48, 0x83, 0xc4, 0x28, 0xc3,
        ];
        const LEN: usize = 0x1000;
        // SAFETY: a private anonymous page of our own, made executable after the stub is in.
        let page = unsafe {
            let p = libc::mmap(
                std::ptr::null_mut(),
                LEN,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            std::ptr::copy_nonoverlapping(STUB.as_ptr(), p.cast::<u8>(), STUB.len());
            assert_eq!(libc::mprotect(p, LEN, libc::PROT_READ | libc::PROT_EXEC), 0);
            p as usize
        };
        // SAFETY: the stub takes the callback in rcx (the Microsoft x64 convention) and returns.
        unsafe {
            let stub: extern "win64" fn(extern "win64" fn()) = std::mem::transmute(page);
            stub(callback);
        }
        let found = FOUND.lock().unwrap().clone();
        // SAFETY: the page mapped above.
        unsafe { libc::munmap(page as *mut libc::c_void, LEN) };
        assert_eq!(
            title_offset(&found, page, LEN),
            Some(6),
            "the address after `call rcx`: {found:x?}"
        );
    }

    #[test]
    fn each_kind_is_told_once_up_to_the_limit() {
        *TOLD.lock().unwrap() = None;
        let k = |w| Kind {
            width: w,
            height: 1440,
            format: 10,
            flags: 4,
            caller: Some(0x10),
        };
        assert!(first_of(k(2560)));
        assert!(!first_of(k(2560)), "the same kind again");
        assert!(
            first_of(Kind {
                caller: Some(0x20),
                ..k(2560)
            }),
            "another caller is another kind"
        );
        for w in 0..(MOST_TOLD as u64 - 2) {
            assert!(first_of(k(10_000 + w)));
        }
        assert!(!first_of(k(99_999)), "past the limit");
        assert!(!first_of(k(99_998)), "and stays quiet");
        *TOLD.lock().unwrap() = None;
    }

    #[test]
    fn flags_read_as_target_kinds() {
        assert_eq!(flag_names(0x1), "rt");
        assert_eq!(flag_names(0x5), "rt,uav");
        assert_eq!(flag_names(0x2), "ds");
    }
}
