//! Host elapsed time, not GPU timestamps. Charge work on completion. Take one
//! window per title present and fold those windows into the periodic headline.
use std::fmt;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicI64, AtomicU64, Ordering::Relaxed},
};
use std::time::{Duration, Instant};

// The last local-segment sample, not the policy target (which has a reserve).
// Never ask the budget controller for a new look while holding a renderer lock.
static HEADROOM: AtomicI64 = AtomicI64::new(i64::MIN);
pub(crate) fn local_budget(budget: u64, used: u64) {
    HEADROOM.store(headroom(budget, used), Relaxed);
}
fn headroom(budget: u64, used: u64) -> i64 {
    (i128::from(budget) - i128::from(used)).clamp(i128::from(i64::MIN + 1), i128::from(i64::MAX))
        as i64
}

#[derive(Clone, Copy)]
pub(crate) struct Site {
    reason: &'static str,
    queue: &'static str,
    fence: Option<u64>,
}

impl Site {
    pub(crate) fn new(reason: &'static str, queue: &'static str, fence: Option<u64>) -> Self {
        Self {
            reason,
            queue,
            fence,
        }
    }
    pub(crate) fn gpu(reason: &'static str, queue: usize, fence: u64) -> Self {
        Self::new(reason, crate::queues::name(queue), Some(fence))
    }
    pub(crate) fn host(reason: &'static str) -> Self {
        Self::new(reason, "none", None)
    }
}

#[derive(Clone, Copy)]
struct Wait {
    ns: u64,
    site: Site,
    frame: u64,
    headroom: i64,
}

impl fmt::Display for Wait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Site {
            reason,
            queue,
            fence,
        } = self.site;
        write!(
            f,
            "wait_us={} reason={reason} queue={queue} fence=",
            self.ns / 1000
        )?;
        match fence {
            Some(n) => write!(f, "{n}"),
            None => f.write_str("none"),
        }?;
        write!(f, " frame={} local_headroom_bytes=", self.frame)?;
        match self.headroom {
            i64::MIN => f.write_str("unknown"),
            n => write!(f, "{n}"),
        }
    }
}

// These are attribution classes, not additive stages. In particular a
// submitter can wait for a landing concurrently with the relay's fence wait.
#[derive(Clone, Copy)]
pub(crate) enum Class {
    Headline,
    Relay,
    Other,
}
const CLASSES: [Class; 3] = [Class::Headline, Class::Relay, Class::Other];
impl Class {
    fn name(self) -> &'static str {
        match self {
            Self::Headline => "headline",
            Self::Relay => "relay",
            Self::Other => "other",
        }
    }
    pub(crate) fn record(self, elapsed: Duration, site: Site) {
        finish(self, elapsed, site, false);
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Window {
    longest: [Option<Wait>; CLASSES.len()],
    fallbacks: u64,
    fallback_ns: u64,
}
impl Window {
    fn consider(&mut self, class: Class, wait: Wait) {
        let best = &mut self.longest[class as usize];
        if best.is_none_or(|was| wait.ns > was.ns) {
            *best = Some(wait);
        }
    }
    pub(crate) fn merge(&mut self, other: Self) {
        for (class, best) in CLASSES.into_iter().zip(other.longest) {
            if let Some(wait) = best {
                self.consider(class, wait);
            }
        }
        self.fallbacks += other.fallbacks;
        self.fallback_ns += other.fallback_ns;
    }
}
impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (class, best) in CLASSES.into_iter().zip(self.longest) {
            write!(f, "{}_longest_", class.name())?;
            match best {
                Some(wait) => write!(f, "{wait} ")?,
                None => f.write_str("wait_us=none ")?,
            }
        }
        write!(
            f,
            "reaper_fallbacks={} reaper_fallback_us={}",
            self.fallbacks,
            self.fallback_ns / 1000
        )
    }
}

// Each class gets its own warning cooldown across frames. Reserve admission
// before querying DXGI; never hold the meter or cooldown lock across the call.
#[derive(Default)]
struct Warnings(Mutex<[Option<Instant>; CLASSES.len()]>);
impl Warnings {
    fn admit(&self, class: Class, now: Instant) -> bool {
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let at = &mut last[class as usize];
        if at.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
            return false;
        }
        *at = Some(now);
        true
    }
    fn sample(
        &self,
        class: Class,
        ns: u64,
        limit: u64,
        now: impl FnOnce() -> Instant,
        query: impl FnOnce() -> i64,
    ) -> (bool, i64) {
        if ns > limit && self.admit(class, now()) {
            (true, query())
        } else {
            (false, HEADROOM.load(Relaxed))
        }
    }
}
static WARNINGS: Warnings = Warnings(Mutex::new([None; CLASSES.len()]));
static WINDOW: Mutex<Window> = Mutex::new(Window {
    longest: [None; CLASSES.len()],
    fallbacks: 0,
    fallback_ns: 0,
});
// A longer worker wait must not set the early-out floor for a submitter.
static FLOOR: [AtomicU64; CLASSES.len()] = [const { AtomicU64::new(0) }; CLASSES.len()];
fn threshold_ns() -> u64 {
    static NS: OnceLock<u64> = OnceLock::new();
    *NS.get_or_init(|| {
        std::env::var("LARP_LONG_WAIT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(250)
            .saturating_mul(1_000_000)
    })
}

pub(crate) fn take() -> Window {
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    for floor in &FLOOR {
        floor.store(0, Relaxed);
    }
    std::mem::take(&mut *window)
}

#[inline]
pub(crate) fn record(elapsed: Duration, site: Site) {
    Class::Other.record(elapsed, site);
}

fn finish(class: Class, elapsed: Duration, site: Site, fallback: bool) {
    let ns = elapsed.as_nanos() as u64;
    let floor = &FLOOR[class as usize];
    if !fallback && ns < floor.load(Relaxed) {
        return;
    }
    let limit = threshold_ns();
    let frame = crate::frame::current();
    let (log, headroom) = WARNINGS.sample(class, ns, limit, Instant::now, || {
        crate::host::host_if_initialized()
            .and_then(|h| h.local_video_memory())
            .map_or(i64::MIN, |m| headroom(m.Budget, m.CurrentUsage))
    });
    let wait = Wait {
        ns,
        site,
        frame,
        headroom,
    };
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    window.consider(class, wait);
    if fallback {
        window.fallbacks += 1;
        window.fallback_ns += ns;
    }
    floor.store(
        window.longest[class as usize].unwrap().ns.min(limit),
        Relaxed,
    );
    let (fallbacks, fallback_us) = (window.fallbacks, window.fallback_ns / 1000);
    drop(window);
    if log {
        tracing::warn!(
            "long graphics wait: class={} {wait} reaper_fallbacks={fallbacks} reaper_fallback_us={fallback_us}",
            class.name()
        );
    }
}

pub(crate) fn released(elapsed: Duration, fallback: bool, watermark: Option<u64>) {
    let reason = if fallback {
        "reaper_fallback"
    } else {
        "inline_release"
    };
    let queue = if watermark.is_some() {
        "submission"
    } else {
        "none"
    };
    finish(
        Class::Other,
        elapsed,
        Site::new(reason, queue, watermark),
        fallback,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wait(ns: u64, frame: u64) -> Wait {
        Wait {
            ns,
            frame,
            site: Site::gpu("relay_fence", crate::queues::COMPUTE, 42),
            headroom: -3,
        }
    }
    #[test]
    fn longest_keeps_its_context_and_frames_roll_up_once() {
        let mut frame = Window::default();
        frame.consider(Class::Relay, wait(2200, 7));
        frame.consider(Class::Relay, wait(700, 8));
        frame.fallbacks = 1;
        frame.fallback_ns = 700;
        let mut period = std::mem::take(&mut frame);
        frame.consider(Class::Relay, wait(800, 9));
        frame.fallbacks = 1;
        frame.fallback_ns = 800;
        period.merge(std::mem::take(&mut frame));
        assert_eq!(
            period.to_string(),
            "headline_longest_wait_us=none relay_longest_wait_us=2 reason=relay_fence queue=compute fence=42 frame=7 local_headroom_bytes=-3 other_longest_wait_us=none reaper_fallbacks=2 reaper_fallback_us=1"
        );
        assert!(frame.longest.iter().all(Option::is_none));
    }
    #[test]
    fn limit_is_strict_and_suppression_never_queries_dxgi() {
        let w = Warnings::default();
        let t = Instant::now();
        assert!(
            !w.sample(Class::Other, 10, 10, || panic!("clock"), || panic!("query"))
                .0
        );
        assert_eq!(w.sample(Class::Other, 11, 10, || t, || 23), (true, 23));
        assert!(
            !w.sample(
                Class::Other,
                20,
                10,
                || t + Duration::from_millis(999),
                || panic!("query")
            )
            .0
        );
        assert!(
            w.sample(Class::Other, 12, 10, || t + Duration::from_secs(1), || 24)
                .0
        );
    }
    #[test]
    fn a_relay_warning_cannot_suppress_the_settle_it_wakes() {
        let w = Warnings::default();
        let t = Instant::now();
        assert!(w.admit(Class::Relay, t));
        assert!(w.admit(Class::Headline, t));
        assert!(!w.admit(Class::Headline, t));
    }
}
