//! The title's fence wait sleeps on a futex that larp's fence publish wakes,
//! instead of yielding (`Sleep(0)`) or sleeping a whole millisecond
//! (`Sleep(1)`) between reads of the fence word.
//!
//! The wait function at RVA 0x4fb0ad0 keeps the fence word's address in rdi
//! and the 56-bit target in rsi. Its first loop reads the word under
//! MONITORX/MWAITX and, while the target is not reached, calls a thunk to
//! `Sleep(0)` at RVA 0x4fb0c22; with the plain comparison (no callback in
//! r14, the default predicate in r12) rdx then holds the word minus the
//! target. Its second loop calls `Sleep(1)` at RVA 0x4fb0d8e after the
//! watchdog call, which leaves no copy of the word in a register. Both calls
//! go through a thunk that runs [`waiting_yield`] or [`waiting_sleep`]
//! first; the title's loop, its checks and its watchdog stay as they were.
//!
//! A wait ends at the next fence publish, when the word changed, or at its
//! bound. The `Sleep(1)` site then sleeps `Sleep(0)`, so it never waits
//! longer than before. `NATIV64_FENCE_WAIT=0` leaves both calls alone.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use larp_gpu::fence::title_wait;
use nativ64::image_patch::{PatchSet, Patcher, Regs};

/// The `Sleep(0)` call in the first loop and the thunk it calls.
const YIELD_SITE: u32 = 0x04fb_0c22;
const YIELD_THUNK: u32 = 0x04fb_0e90;
/// The `Sleep(1)` call in the second loop and the thunk it calls.
const SLEEP_SITE: u32 = 0x04fb_0d8e;
const SLEEP_THUNK: u32 = 0x0092_eca0;
/// The wait's default predicate: r12 holds it when the comparison is the
/// plain "word reached target" one.
const PLAIN_PREDICATE: u32 = 0x0010_a330;

/// The `Sleep(0)` site waits at most this long: the title's own MWAITX
/// wakes on any store to the word, and a store that does not go through
/// larp's publish must not wait much longer than that.
const YIELD_BOUND: Duration = Duration::from_micros(500);
/// The `Sleep(1)` site waits at most the millisecond it slept before.
const SLEEP_BOUND: Duration = Duration::from_millis(1);

static PLAIN: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
/// A line of counts every this many waits.
const WAITS_PER_LINE: u64 = 1 << 15;

fn on(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

/// Places both redirections in the image `p` patches.
pub(super) fn install(p: &mut Patcher, reviewed: bool) -> Result<usize, String> {
    if !reviewed {
        return Err("source PE SHA-256 does not match 1.0.2.1".into());
    }
    if !on(std::env::var("NATIV64_FENCE_WAIT").ok().as_deref()) {
        return Err("NATIV64_FENCE_WAIT=0".into());
    }
    PLAIN.store(p.base() as u64 + u64::from(PLAIN_PREDICATE), Ordering::Relaxed);
    let patches = [
        p.redirect_call("fence wait yield", YIELD_SITE, YIELD_THUNK, yield_stub),
        p.redirect_call("fence wait sleep", SLEEP_SITE, SLEEP_THUNK, sleep_stub),
    ];
    let patches: Vec<_> = patches.into_iter().collect::<Option<_>>().ok_or("no room for the thunks")?;
    let n = patches.len();
    p.apply(&PatchSet {
        name: "fence_wait".into(),
        patches,
    })
    .map_err(|why| why.to_string())?;
    Ok(n)
}

fn counted() {
    let n = WAITS.fetch_add(1, Ordering::Relaxed) + 1;
    if n % WAITS_PER_LINE == 0 {
        tracing::info!(
            "fence wait: {n} waits, {} woken, {} at the bound",
            title_wait::WOKEN.load(Ordering::Relaxed),
            title_wait::TIMED_OUT.load(Ordering::Relaxed)
        );
    }
}

/// The word the first loop last read, when its comparison was the plain one.
fn yield_seen(regs: &Regs, target: u64, r12: u64, r14: u64, plain: u64) -> Option<u64> {
    (r14 == 0 && r12 == plain).then(|| regs.rdx.wrapping_add(target))
}

/// Before the `Sleep(0)` thunk: with the plain comparison, wait for the
/// word to move from the value the loop just read.
unsafe extern "win64" fn waiting_yield(regs: *mut Regs, word: u64, target: u64, r12: u64, r14: u64) {
    // SAFETY: the thunk's saved registers.
    let regs = unsafe { &*regs };
    let Some(seen) = yield_seen(regs, target, r12, r14, PLAIN.load(Ordering::Relaxed)) else {
        return;
    };
    // SAFETY: the word the title's loop reads, 8-byte aligned.
    unsafe { title_wait::wait_change(word as *const u64, seen, YIELD_BOUND) };
    counted();
}

/// Before the `Sleep(1)` thunk: wait for the word to move from what it
/// reads now, then let the thunk sleep 0 ms.
unsafe extern "win64" fn waiting_sleep(regs: *mut Regs, word: u64, _target: u64, _r12: u64, _r14: u64) {
    // SAFETY: the word the title's loop reads, 8-byte aligned.
    let seen = unsafe { (*(word as *const AtomicU64)).load(Ordering::SeqCst) };
    // SAFETY: as above.
    unsafe { title_wait::wait_change(word as *const u64, seen, SLEEP_BOUND) };
    // SAFETY: the thunk's saved registers; rcx is Sleep's argument.
    unsafe { (*regs).rcx = 0 };
    counted();
}

/// The [`Before`](nativ64::image_patch::Before) routines: rcx is the saved
/// registers; rdi, rsi, r12 and r14 still hold the title's values. They go
/// to the routine as its second to fifth arguments.
#[unsafe(naked)]
unsafe extern "win64" fn yield_stub(_: *mut Regs) {
    core::arch::naked_asm!(
        "sub rsp, 0x28",
        "mov [rsp + 0x20], r14",
        "mov rdx, rdi",
        "mov r8, rsi",
        "mov r9, r12",
        "call {f}",
        "add rsp, 0x28",
        "ret",
        f = sym waiting_yield,
    )
}

#[unsafe(naked)]
unsafe extern "win64" fn sleep_stub(_: *mut Regs) {
    core::arch::naked_asm!(
        "sub rsp, 0x28",
        "mov [rsp + 0x20], r14",
        "mov rdx, rdi",
        "mov r8, rsi",
        "mov r9, r12",
        "call {f}",
        "add rsp, 0x28",
        "ret",
        f = sym waiting_sleep,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_unless_zero() {
        assert!(on(None));
        assert!(on(Some("1")));
        assert!(!on(Some("0")));
        assert!(!on(Some(" 0 ")));
    }

    #[test]
    fn yield_site_knows_the_word_only_with_the_plain_comparison() {
        let regs = Regs {
            rdx: 0u64.wrapping_sub(3),
            ..Regs::default()
        };
        // rdx = word - target: the loop read target - 3.
        assert_eq!(yield_seen(&regs, 100, 0x5000, 0, 0x5000), Some(97));
        assert_eq!(yield_seen(&regs, 100, 0x6000, 0, 0x5000), None);
        assert_eq!(yield_seen(&regs, 100, 0x5000, 0x1234, 0x5000), None);
    }

    /// The bytes the redirections expect at the two sites in the title's
    /// executable (`NATIV64_TITLE_EXE`, else the workspace's copy): `call`
    /// of each thunk.
    #[test]
    #[ignore = "reads the title's executable: cargo test -- --ignored"]
    fn sites_call_their_thunks() {
        let path = std::env::var_os("NATIV64_TITLE_EXE").filter(|p| !p.is_empty()).unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../title.exe").into()
        });
        let data = std::fs::read(path).expect("the title's executable");
        let pe = nativ64_loader::Pe::parse(&data).unwrap();
        let at = |rva: u32| -> &[u8] {
            let s = pe.sections.iter().find(|s| rva >= s.virtual_address && rva + 5 <= s.virtual_address + s.raw_size).unwrap();
            let o = (s.raw_offset + rva - s.virtual_address) as usize;
            &data[o..o + 5]
        };
        let base = 0x1_4000_0000u64;
        for (site, thunk) in [(YIELD_SITE, YIELD_THUNK), (SLEEP_SITE, SLEEP_THUNK)] {
            assert!(nativ64::image_patch::is_call_to(at(site), base + u64::from(site), base + u64::from(thunk)), "{site:#x}");
        }
    }
}
