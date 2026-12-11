//! When an upscaler's history must restart although the title did not ask:
//! after a pause between dispatches (a loading screen, a menu that stopped
//! the scene) the history shows a scene that is gone, and a dispatch whose
//! jitter equals the last one's means the title's jitter sequence stalled,
//! so the history would accumulate the same samples. Shared by the DLSS and
//! FSR paths, one record per upscaler context.
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Longer than this between two dispatches of one context restarts it.
pub(crate) const GAP: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Why {
    Gap,
    FrozenJitter,
}

#[derive(Clone, Copy)]
struct Last {
    jitter: [f32; 2],
    at: Instant,
}

static LAST: Mutex<Option<HashMap<usize, Last>>> = Mutex::new(None);

/// The rule for a dispatch after `last`, if one applies.
fn rule(last: Option<Last>, jitter: [f32; 2], now: Instant) -> Option<Why> {
    let last = last?;
    if now.saturating_duration_since(last.at) > GAP {
        return Some(Why::Gap);
    }
    (jitter != [0.0, 0.0] && jitter == last.jitter).then_some(Why::FrozenJitter)
}

/// Whether the dispatch of context `key` with `jitter` must restart the
/// history, and records it. Said the first few times.
pub(crate) fn restart(key: usize, jitter: [f32; 2]) -> bool {
    let now = Instant::now();
    let why = {
        let mut map = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let map = map.get_or_insert_with(HashMap::new);
        let why = rule(map.get(&key).copied(), jitter, now);
        map.insert(key, Last { jitter, at: now });
        why
    };
    if let Some(why) = why {
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
            tracing::info!(?why, "upscaler: history restarted (said 5 times at most)");
        }
    }
    why.is_some()
}

/// A context is gone: its record too.
pub(crate) fn forget(key: usize) {
    if let Some(map) = LAST.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        map.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        let t = Instant::now();
        let last = Some(Last { jitter: [0.25, -0.25], at: t });
        assert_eq!(rule(None, [0.1, 0.1], t), None);
        assert_eq!(rule(last, [0.1, 0.2], t + Duration::from_millis(16)), None);
        assert_eq!(rule(last, [0.1, 0.2], t + Duration::from_millis(300)), Some(Why::Gap));
        assert_eq!(rule(last, [0.25, -0.25], t + Duration::from_millis(16)), Some(Why::FrozenJitter));
        // No jitter at all is a mode, not a stall.
        let still = Some(Last { jitter: [0.0, 0.0], at: t });
        assert_eq!(rule(still, [0.0, 0.0], t + Duration::from_millis(16)), None);
    }
}
