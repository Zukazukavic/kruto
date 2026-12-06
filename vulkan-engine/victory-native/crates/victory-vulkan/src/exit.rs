//! Keeps the process's exit out of the driver while a host thread is in it.
//!
//! The host lives for the whole process, so nothing drops it. A Vulkan driver may tear
//! itself down from an exit handler (NVIDIA's does), and a thread that is still compiling
//! a pipeline or submitting then faults inside the driver. Host threads hold this lock for
//! reading around each piece of work. The exit handler takes it for writing and keeps it:
//! it waits for the work in hand, and no thread enters the driver after it.
use std::sync::{Once, RwLock, RwLockReadGuard};

static IN_DRIVER: RwLock<()> = RwLock::new(());

/// Hold the result while calling into the driver from a host thread. Do not nest it.
pub fn in_driver() -> RwLockReadGuard<'static, ()> {
    static REGISTERED: Once = Once::new();
    // Registered after the driver's library is loaded, so this handler runs before its own.
    REGISTERED.call_once(|| unsafe {
        libc::atexit(stop);
    });
    IN_DRIVER.read().unwrap_or_else(|e| e.into_inner())
}

extern "C" fn stop() {
    std::mem::forget(IN_DRIVER.write().unwrap_or_else(|e| e.into_inner()));
}

/// Runs `f` when the process exits normally (libc `atexit`). Handlers run in the reverse order
/// of their registration.
pub fn at_exit(f: extern "C" fn()) {
    unsafe {
        libc::atexit(f);
    }
}
