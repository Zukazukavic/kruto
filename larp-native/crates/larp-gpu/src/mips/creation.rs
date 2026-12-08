//! Counters cover actual mip texture allocator calls, not cached lookups.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use crate::texevents::Maker;

/// Allocate on the issue/completion thread by default, rather than at drain.
fn offsubmit(value: Option<&std::ffi::OsStr>) -> bool {
    value != Some(std::ffi::OsStr::new("0"))
}

#[test]
fn offsubmit_is_the_default_and_zero_restores_drain_creation() {
    assert!(offsubmit(None));
    assert!(offsubmit(Some("1".as_ref())));
    assert!(!offsubmit(Some("0".as_ref())));
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| offsubmit(std::env::var_os("LARP_MIP_OFFSUBMIT").as_deref()))
}

static CREATED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static FAILED: AtomicU64 = AtomicU64::new(0);
static SUBMIT_US: AtomicU64 = AtomicU64::new(0);
static IO_TO_VISIBLE_US: AtomicU64 = AtomicU64::new(0);
static VISIBLE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn measure<T>(by: Maker, allocate: impl FnOnce() -> Option<T>) -> Option<T> {
    let start = matches!(by, Maker::Drain).then(Instant::now);
    #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    let allocate = || {
        if matches!(by, Maker::Thread)
            && let Some(allow) = super::landing_tests::AT_CREATE.take()
        {
            // Fail rather than deadlocking the race tests if creation moves back under MIPS.
            assert!(!matches!(
                super::MIPS.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            if !allow() {
                return None;
            }
        }
        allocate()
    };
    let result = allocate();
    if let Some(start) = start {
        SUBMIT_US.fetch_add(start.elapsed().as_micros() as u64, Relaxed);
    }
    if result.is_some() {
        CREATED[by as usize].fetch_add(1, Relaxed);
    } else {
        FAILED.fetch_add(1, Relaxed);
    }
    result
}

/// Registry visibility: the drain promoted a fully populated replacement
/// after sending its copies. Not a fence wait or a first-pixel timestamp.
pub(crate) fn visible(last_io: Instant) {
    IO_TO_VISIBLE_US.fetch_add(last_io.elapsed().as_micros() as u64, Relaxed);
    VISIBLE.fetch_add(1, Relaxed);
}

pub(crate) fn submit_counts() -> [u64; 2] {
    [SUBMIT_US.load(Relaxed), CREATED[Maker::Drain as usize].load(Relaxed)]
}

/// Cumulative, including in non-diagnostics builds. Do not mix slot-demand
/// allocations (which have no thread affinity) into either A/B bucket.
/// Submit time measures the drain initializer, not waits on the cell. Failures
/// count attempts, even if a retry succeeds. Compare IO time *and* sample
/// count: only the last successful landing to registry promotion is measured.
pub(super) fn line() {
    let [off, submit, slot] = CREATED.each_ref().map(|n| n.load(Relaxed));
    let failed = FAILED.load(Relaxed);
    let visible = VISIBLE.load(Relaxed);
    // Normal builds cap logs at INFO. Emit once per active meter interval,
    // not every frame or for an idle handle queue.
    static REPORTED: AtomicU64 = AtomicU64::new(0);
    let events = off + submit + slot + failed + visible;
    if REPORTED.swap(events, Relaxed) == events {
        return;
    }
    tracing::info!(
        mip_created_submit = submit,
        mip_created_offsubmit = off,
        mip_created_slot = slot,
        mip_create_failed = failed,
        mip_create_submit_us = SUBMIT_US.load(Relaxed),
        mip_io_to_visible_us = IO_TO_VISIBLE_US.load(Relaxed),
        mip_io_to_visible_samples = visible,
        "mip texture creation since start"
    );
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
pub(super) fn test_counts() -> [u64; 4] {
    [
        CREATED[Maker::Thread as usize].load(Relaxed),
        CREATED[Maker::Drain as usize].load(Relaxed),
        FAILED.load(Relaxed),
        VISIBLE.load(Relaxed),
    ]
}
