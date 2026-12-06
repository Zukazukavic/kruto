//! The shared console origin clock mints tokens. A present waits for
//! previously accepted submissions carrying its token on every logical queue.
use super::object::{HRESULT, This};
use std::sync::atomic::{AtomicBool, Ordering};
static ORIGIN: AtomicBool = AtomicBool::new(false);

pub(super) extern "win64" fn interval(
    this: This,
    display: This,
    length: u32,
    period: u32,
    flags: u32,
) -> HRESULT {
    // The title passes its display, period and flags (first title run on the direct Vulkan
    // host, 2026-12-06). The reference host's clock logs them and keeps the length alone; so
    // does this one.
    crate::frame::set_interval(this, display, length, period, flags)
}
pub(super) extern "win64" fn schedule(
    _: This,
    kind: u32,
    offset: u32,
    list: *const u8,
    flags: u32,
) -> HRESULT {
    // Other event kinds, offsets, lists and flags (first title run on this host, 2026-12-06)
    // are taken as on the reference host, which answers every schedule with S_OK; only the
    // origin event (kind 0) starts the token clock.
    if kind == 0 {
        ORIGIN.store(true, Ordering::Release);
    } else {
        tracing::debug!(kind, offset, flags, list = !list.is_null(), "frame schedule");
    }
    crate::object::S_OK
}
pub(super) extern "win64" fn wait(
    this: This,
    kind: u32,
    timeout: u32,
    list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    // Other event kinds, lists and flags, and a wait before the origin event was scheduled, are
    // taken as on the reference host, whose clock answers them all (refused here before
    // 2026-12-06). Tokens count the origin event's frames on both hosts.
    if kind != 0 || !list.is_null() || flags & !2 != 0 || !ORIGIN.load(Ordering::Acquire) {
        tracing::debug!(kind, flags, list = !list.is_null(), "frame wait");
    }
    crate::frame::wait(this, kind, timeout, list, flags, token)
}
