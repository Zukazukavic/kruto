//! Hold the world scale at the explicit `lod_scale` value (larp 58a733cb).
//! The title can replace it with either 1 or 0 after applying its settings.
//! Its separate metres global is never corrected here.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

static WANT: AtomicU32 = AtomicU32::new(0); // zero = title's own
static FRAME_AT: AtomicUsize = AtomicUsize::new(0);
static SAID: AtomicU8 = AtomicU8::new(0);

pub(super) fn want(value: Option<f64>) {
    WANT.store(value.map_or(0, |v| (v as f32).to_bits()), Relaxed);
}

fn correct(cell: &AtomicU32, wanted: u32) -> Option<u32> {
    let was = cell.load(Relaxed);
    if was == wanted {
        return None;
    }
    cell.store(wanted, Relaxed);
    Some(was)
}

fn say(said: &AtomicU8) -> bool {
    said.try_update(Relaxed, Relaxed, |n| (n < 16).then(|| n + 1))
        .is_ok()
}

fn once(at: usize) {
    let wanted = WANT.load(Relaxed);
    if wanted == 0 || at == 0 {
        return;
    }
    // SAFETY: with_world_lod selected this aligned 32-bit global from the
    // exact image's table. Both callers run only while the image is mapped.
    let cell = unsafe { AtomicU32::from_ptr(at as *mut u32) };
    if let Some(was) = correct(cell, wanted)
        && say(&SAID)
    {
        tracing::info!(
            "settings: object detail distance put back to {} (the title stored {})",
            f32::from_bits(wanted),
            f32::from_bits(was)
        );
    }
}

pub(super) fn frame() {
    once(FRAME_AT.load(Relaxed));
}

/// Run with the hold at the manager's per-frame condition, or poll every
/// 500 ms if only its apply was hooked. Never detach a thread that could
/// outlive the loader's mapped image, even on a failed or unwinding run.
///
/// # Safety
/// `base` must be the verified image from the last hook installation, mapped
/// and writable at the table's scale RVA for this call. Runs must not overlap.
pub unsafe fn with_world_lod<R>(base: usize, run: impl FnOnce() -> R) -> R {
    let place = super::state()
        .as_ref()
        .filter(|s| s.manager.is_some())
        .and_then(|s| Some((s.lod_scale?, s.live)));
    let Some((rva, live)) = place else {
        return run();
    };
    let at = base + rva;
    want(None); // the first apply publishes the requested value
    SAID.store(0, Relaxed);
    if live {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                FRAME_AT.store(0, Relaxed);
            }
        }
        FRAME_AT.store(at, Relaxed);
        let _clear = Clear;
        return run();
    }
    tracing::info!(
        "settings: no update condition hook; checking object detail distance every 500 ms"
    );
    std::thread::scope(|scope| {
        let (_stop, stopped) = mpsc::channel::<()>();
        let worker = std::thread::Builder::new()
            .name("nativ64-lod".into())
            .spawn_scoped(scope, move || {
                loop {
                    once(at);
                    if stopped.recv_timeout(Duration::from_millis(500))
                        != Err(RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            });
        if let Err(e) = worker {
            tracing::warn!("settings: cannot start LOD hold: {e}");
        }
        run() // dropping the sender wakes the worker before scope joins it
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_scales_are_not_written_and_only_sixteen_corrections_are_reported() {
        let cell = AtomicU32::new(1.0f32.to_bits());
        let two = 2.0f32.to_bits();
        assert_eq!(correct(&cell, two), Some(1.0f32.to_bits()));
        assert_eq!(correct(&cell, two), None);
        let said = AtomicU8::new(0);
        for _ in 0..16 {
            assert!(say(&said));
        }
        assert!(!say(&said));
        assert_eq!(said.load(Relaxed), 16);
    }
}
