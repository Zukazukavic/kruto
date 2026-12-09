//! Last-chance cleanup of a window allocated by native DXGI. Exit can be
//! initiated by an embedder hook, including on a thread holding renderer locks.
use super::*;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

pub(super) type FallbackWindow = Arc<win32_linux::dxgi::OwnedWindow>;

pub(super) fn window(width: u32, height: u32) -> windows::core::Result<FallbackWindow> {
    let window = win32_linux::dxgi::create_window(width, height, "larp").ok_or(windows::Win32::Foundation::E_NOTIMPL)?;
    if !register() { return Err(windows::Win32::Foundation::E_FAIL.into()); }
    Ok(Arc::new(window))
}

static WORKER: OnceLock<Option<thread::Thread>> = OnceLock::new();
static DEADLINE: OnceLock<Instant> = OnceLock::new();
static DONE: AtomicBool = AtomicBool::new(false);
const BUDGET: Duration = Duration::from_millis(100);

unsafe extern "C" { fn atexit(callback: extern "C" fn()) -> i32; }

fn register() -> bool {
    WORKER.get_or_init(|| {
        // Even Release and the window destructor call into the provider (the
        // latter joins its Wayland thread). Never run either on the CRT thread.
        let worker = thread::Builder::new().name("larp-window-exit".into()).spawn(|| {
            let deadline = loop {
                if let Some(&time) = DEADLINE.get() { break time; }
                thread::park();
            };
            if let Some(host) = host_if_initialized() { close_fallback(host, deadline); }
            DONE.store(true, Ordering::Release);
        }).ok()?;
        if unsafe { atexit(shutdown_fallback) } != 0 {
            let _ = DEADLINE.set(Instant::now());
            worker.thread().unpark();
            return None;
        }
        Some(worker.thread().clone())
    }).is_some()
}

extern "C" fn shutdown_fallback() {
    let Some(host) = host_if_initialized() else { return };
    let Some(Some(worker)) = WORKER.get() else { return };
    {
        let Ok(_presenter) = host.presenter.try_lock() else { return };
        let Ok(creation) = host.creation.try_lock() else { return };
        if creation.owned.is_none() { return; }
    }
    let deadline = Instant::now() + BUDGET;
    if DEADLINE.set(deadline).is_err() { return; }
    worker.unpark();
    while !DONE.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
}

fn close_fallback(host: &Host, deadline: Instant) {
    let Ok(output) = crate::queue::OUTPUT_ORDER.try_lock() else { return };
    if output.as_ref().is_some_and(|done| !done.load(Ordering::Acquire)) { return; }
    let Ok(mut presenter) = host.presenter.try_lock() else { return };
    let Ok(mut creation) = host.creation.try_lock() else { return };
    if creation.owned.is_none() || Instant::now() >= deadline { return; }
    creation.shutdown(&mut presenter, || {
        // No new display submission while we hold presenter. Plain flights
        // must already have landed; don't wait on submitted or the relay.
        if !LINE.try_lock().is_ok_and(|line| line.line.is_empty() && !line.settling) { return false; }
        // We cannot prove a proxy's private work has completed here.
        if crate::slfg::live() || !crate::dlssfg::finish_output(host, deadline) || Instant::now() >= deadline { return false; }
        SHOWN_IN.store(0, Ordering::Release);
        true
    });
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
mod tests;
