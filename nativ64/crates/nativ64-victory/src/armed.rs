//! The ranges [`crate::glue`] registers for write watching ("armed"), and the answer to a
//! `GetWriteWatch` about them that the kernel cannot give.
//!
//! victory-gpu reads a refused question in two ways. Its host copies take the range as not
//! watched and copy it whole, which is safe. Its watch of a placed descriptor heap
//! (`watch::Tracked::take`, renderer tree) takes a refusal as "no page changed": the
//! descriptors the title wrote since are never read again, and the textures they name stay
//! what the heap showed before (block noise, textures that never arrive). A question can fail
//! about memory that was watched when the heap's watch began: a page shown at more than
//! `aliases::MANY_VIEWS` addresses since, a view of its pages that is not watched, a mapping
//! the registration does not cover (a decommit, a mapping made by something else), or the
//! kernel refusing the walk (`PAGEMAP_SCAN`'s errno).
//!
//! So a failed question about a range that lies wholly in armed ranges is asked again by halves
//! down to 64 KiB, and a piece the kernel still refuses is answered "written", every committed
//! readable 4 KiB page of it (what is not committed cannot be read, and a later commit is told
//! by `crate::aliases::fresh`); a refused walk of another view of its pages makes all of that
//! view's pages written at every view; a page shown at too many places is written at the
//! address asked about. Counted, with the first few failures said and kept for the glue's line
//! ([`line`]). A question about memory the glue never armed (memory of
//! the title's own `VirtualAlloc`, a run of victory-gpu's across two reservations, which it
//! then asks by halves) is refused as before. `NATIV64_VICTORY_FAILED_ASK=refuse` refuses every
//! failed question, as before.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, RwLock};

const KPAGE: usize = 4096;

/// Whether a failed question about armed memory is answered "written" (on unless
/// `NATIV64_VICTORY_FAILED_ASK=refuse`). Read once.
pub(crate) fn as_written() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_VICTORY_FAILED_ASK").is_none_or(|v| v != "refuse"))
}

/// Armed ranges, start → end, disjoint and not touching (joined when they do).
fn armed() -> &'static RwLock<BTreeMap<usize, usize>> {
    static A: OnceLock<RwLock<BTreeMap<usize, usize>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

/// `[at, at + len)` is registered for write watching from now on (whether the kernel took the
/// registration or not: the glue meant it watched).
pub(crate) fn arm(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let (mut start, mut end) = (at & !(KPAGE - 1), at.saturating_add(len).next_multiple_of(KPAGE));
    if covers(start, end) {
        return;
    }
    let mut a = armed().write().unwrap_or_else(|e| e.into_inner());
    // Every range that overlaps or touches `[start, end)` is joined to it.
    let joined: Vec<(usize, usize)> = a
        .range(..=end)
        .rev()
        .take_while(|&(_, &e)| e >= start)
        .map(|(&s, &e)| (s, e))
        .collect();
    for (s, e) in joined {
        a.remove(&s);
        start = start.min(s);
        end = end.max(e);
    }
    a.insert(start, end);
}

/// `[at, at + len)` is no longer watched by the glue (released).
pub(crate) fn disarm(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let (start, end) = (at & !(KPAGE - 1), at.saturating_add(len).next_multiple_of(KPAGE));
    let mut a = armed().write().unwrap_or_else(|e| e.into_inner());
    let cut: Vec<(usize, usize)> = a
        .range(..end)
        .rev()
        .take_while(|&(_, &e)| e > start)
        .map(|(&s, &e)| (s, e))
        .collect();
    for (s, e) in cut {
        a.remove(&s);
        if s < start {
            a.insert(s, start);
        }
        if e > end {
            a.insert(end, e);
        }
    }
}

/// Whether all of `[start, end)` lies in one armed range.
pub(crate) fn covers(start: usize, end: usize) -> bool {
    let a = armed().read().unwrap_or_else(|e| e.into_inner());
    a.range(..=start).next_back().is_some_and(|(_, &e)| e >= end && end > start)
}

/// Whether some of `[start, end)` is armed.
pub(crate) fn touches(start: usize, end: usize) -> bool {
    let a = armed().read().unwrap_or_else(|e| e.into_inner());
    a.range(..end).next_back().is_some_and(|(_, &e)| e > start)
}

/// Why a question failed, for [`line`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum Failure {
    /// The kernel refused the walk of the range itself (errno).
    Kernel(i32),
    /// The walk of another view of its pages failed (errno).
    OtherView(i32),
    /// A page of it is shown at too many addresses.
    ManyViews,
    /// The split watch could not answer (`NATIV64_VICTORY_ALIAS_SPLIT=1`).
    Split(i32),
}

/// Since the start: failed walks of watched memory (a question's, or another view's of its
/// pages); 4 KiB pages told written for them; failed questions refused (not watched, or the
/// switch); 64 KiB pages shown at too many places told written in place.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The first failures: range, why.
static FIRST: Mutex<Vec<(usize, usize, Failure)>> = Mutex::new(Vec::new());
const FIRST_KEPT: usize = 8;

/// The errno of the call that just failed.
pub(crate) fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// A walk of `[start, end)`, watched memory, failed (`why`): it is answered as written, in
/// part or whole. Counted, and the first few kept and said.
pub(crate) fn note_failure(start: usize, end: usize, why: Failure) {
    COUNTS[0].fetch_add(1, Relaxed);
    let mut first = FIRST.lock().unwrap_or_else(|e| e.into_inner());
    if first.len() < FIRST_KEPT {
        first.push((start, end, why));
        drop(first);
        tracing::warn!(
            "nativ64-victory: a write-watch walk of watched memory {start:#x}..{end:#x} failed ({why:?}): \
             what it does not answer is told written (NATIV64_VICTORY_FAILED_ASK=refuse refuses it)"
        );
    }
}

/// `n` 4 KiB pages were told written for failed walks.
pub(crate) fn written(n: usize) {
    COUNTS[1].fetch_add(n as u64, Relaxed);
}

/// A failed question was refused.
pub(crate) fn refused() {
    COUNTS[2].fetch_add(1, Relaxed);
}

/// `n` 64 KiB pages shown at too many places were told written in place of a refusal.
pub(crate) fn many(n: usize) {
    if n != 0 {
        COUNTS[3].fetch_add(n as u64, Relaxed);
    }
}

/// The 4 KiB pages of `[start, end)` that are committed and readable in nativ64's allocation
/// table, at most `max`.
pub(crate) fn readable_pages(start: usize, end: usize, max: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = start & !(KPAGE - 1);
    while at < end && out.len() < max {
        let Some(i) = nativ64::api_ms_win_core_memory::query_table_until(at, end) else {
            // Not in the table: as far as the next allocation (or the end of a host mapping).
            match nativ64::api_ms_win_core_memory::query_until(at, end) {
                Ok(i) if i.size != 0 => at = at.saturating_add(i.size.next_multiple_of(KPAGE)),
                _ => at += KPAGE,
            }
            continue;
        };
        let run_end = (i.base + i.size).min(end);
        let readable = i.state == 0x1000 && !matches!(i.protect & 0xff, 0 | 0x01 | 0x10);
        if readable {
            let mut p = at;
            while p < run_end && out.len() < max {
                out.push(p);
                p += KPAGE;
            }
        }
        at = run_end.max(at + KPAGE);
    }
    out
}

/// For the glue's line: what became of failed questions.
pub(crate) fn line() -> String {
    let c = |i: usize| COUNTS[i].load(Relaxed);
    let first = FIRST.lock().unwrap_or_else(|e| e.into_inner());
    let first: Vec<String> = first
        .iter()
        .map(|&(s, e, why)| {
            let why = match why {
                Failure::Kernel(n) => format!("the kernel, errno {n}"),
                Failure::OtherView(n) => format!("another view, errno {n}"),
                Failure::ManyViews => "too many views".to_owned(),
                Failure::Split(n) => format!("the split watch, errno {n}"),
            };
            format!("{s:#x}..{e:#x} ({why})")
        })
        .collect();
    format!(
        "failed write-watch walks since the start (NATIV64_VICTORY_FAILED_ASK={}): {} of watched memory answered \
         as written where they failed ({} pages of 4 KiB), {} questions refused, {} pages of 64 KiB shown at too many \
         places told written; first: [{}]",
        if as_written() { "written" } else { "refuse" },
        c(0),
        c(1),
        c(2),
        c(3),
        first.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn armed_ranges_join_and_cut() {
        // (Addresses no other test arms: high in the address space, in this binary.)
        let b = 0x7000_0000_0000usize;
        arm(b, 0x2000);
        arm(b + 0x4000, 0x1000);
        assert!(covers(b, b + 0x2000) && !covers(b, b + 0x5000));
        arm(b + 0x2000, 0x2000);
        assert!(covers(b, b + 0x5000), "touching ranges are joined");
        assert!(touches(b + 0x4fff, b + 0x9000) && !touches(b + 0x5000, b + 0x9000));
        disarm(b + 0x1000, 0x1000);
        assert!(covers(b, b + 0x1000) && covers(b + 0x2000, b + 0x5000) && !covers(b, b + 0x3000));
        disarm(b, 0x10000);
        assert!(!touches(b, b + 0x10000));
    }
}
