//! A run_own is not a flight. Only later compute flights need an extra
//! landing dependency: graphics completions already follow it in queue order.
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::Instant;

use super::Late;
use crate::queues::GRAPHICS;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_RUNOWN_FENCE").is_some_and(|v| v == "1"))
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
struct Counts {
    executions: u64,
    submit_waits: u64,
    submit_ns: u64,
    landings_deferred: u64,
    landing_ns: u64,
    max_wait_ns: u64,
}

fn counts() -> MutexGuard<'static, Counts> {
    static COUNTS: OnceLock<Mutex<Counts>> = OnceLock::new();
    COUNTS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub(super) fn executed() {
    counts().executions += 1;
}

pub(super) fn lock<T>(submitted: &crate::release_scope::Mutex<T, { crate::release_scope::SUBMIT }>) -> Option<crate::release_scope::Guard<'_, T, { crate::release_scope::SUBMIT }>> {
    if !enabled() {
        return None;
    }
    Some(match submitted.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let start = Instant::now();
            counts().submit_waits += 1;
            let guard = submitted.lock().unwrap_or_else(|e| e.into_inner());
            let ns = start.elapsed().as_nanos() as u64;
            let mut c = counts();
            c.submit_ns += ns;
            c.max_wait_ns = c.max_wait_ns.max(ns);
            guard
        }
    })
}

pub(super) fn report() {
    if !enabled() {
        return;
    }
    static LAST: OnceLock<Mutex<Counts>> = OnceLock::new();
    let c = *counts();
    let last = LAST.get_or_init(Mutex::default);
    if std::mem::replace(&mut *last.lock().unwrap_or_else(|e| e.into_inner()), c) != c {
        tracing::info!(
            executions = c.executions,
            submit_waits = c.submit_waits,
            submit_wait_ns = c.submit_ns,
            compute_landings_deferred = c.landings_deferred,
            landing_wait_ns = c.landing_ns,
            max_wait_ns = c.max_wait_ns,
            "run_own fence since start"
        );
    }
}

pub(super) struct Dependency {
    mark: u64,
    deferred_since: Option<Instant>,
}

impl Dependency {
    pub(super) fn new(mark: u64) -> Self {
        Self {
            mark,
            deferred_since: None,
        }
    }

    // Called only for an otherwise landable flight. Count it once even if
    // another flight shares its mark, or the relay wakes and checks again.
    fn blocked(&mut self, graphics: u64) -> bool {
        if self.mark > graphics {
            self.deferred_since.get_or_insert_with(|| {
                counts().landings_deferred += 1;
                Instant::now()
            });
            true
        } else {
            if let Some(start) = self.deferred_since.take() {
                let ns = start.elapsed().as_nanos() as u64;
                let mut c = counts();
                c.landing_ns += ns;
                c.max_wait_ns = c.max_wait_ns.max(ns);
            }
            false
        }
    }
}

/// The prefix the relay may land (including following writes and signals),
/// or the fence to sleep on if the head is blocked. Look through the old
/// landable prefix so batched flights deferred by one mark count separately.
pub(super) fn landable(
    items: &mut [Late],
    completed: impl FnOnce() -> [u64; 2],
) -> Result<usize, (usize, u64)> {
    // Keep the baseline relay scan and fence sampling order for the A/B.
    let fences: Vec<_> = items
        .iter()
        .map(|item| match item {
            Late::Run(f) => Some((f.queue, f.fence)),
            _ => None,
        })
        .collect();
    let completed = completed();
    let n = super::landable(&fences, completed);
    if n == 0
        && let Some(Some(wait)) = fences.first()
    {
        return Err(*wait);
    }
    if !enabled() {
        return Ok(n);
    }
    let mut blocked = None;
    for (i, item) in items[..n].iter_mut().enumerate() {
        if let Late::Run(f) = item
            && f.runown.blocked(completed[GRAPHICS])
        {
            blocked.get_or_insert((i, f.runown.mark));
        }
    }
    match blocked {
        Some((0, mark)) => Err((GRAPHICS, mark)),
        Some((i, _)) => Ok(i),
        None => Ok(n),
    }
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "requires two D3D12 queues; run with and without LARP_RUNOWN_FENCE=1"]
fn device_run_own_between_compute_flights_orders_only_the_later_landing() {
    use super::{finished, retire, settle_for_fence, started, wait_test_support::QueueGate};
    use crate::queues::COMPUTE;
    use std::{sync::Arc, thread, time::Duration};
    use crate::d3d12::*;

    fn until(what: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !ready() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::yield_now();
        }
    }

    let on = std::env::var_os("LARP_RUNOWN_FENCE").is_some_and(|v| v == "1");
    let gpu = crate::gputest::gpu();
    let host = gpu.host;
    settle_for_fence();
    let initial = *counts();
    let (a, b) = (crate::list::TestList::new(), crate::list::TestList::new());
    a.close();
    b.close();
    let send = |list: &crate::list::TestList| {
        let (lists, order) = crate::list::detach(&[list.0]);
        assert_eq!(order.len(), 1);
        host.execute_late(lists, order, COMPUTE, [0; 2], &mut Default::default());
        started()
    };
    let own = host.new_list().unwrap();
    own.close();
    let caller: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    let watchdog = Duration::from_secs(25);
    let compute_gate = QueueGate::new(host, COMPUTE, watchdog);
    let earlier = send(&a);
    assert!(finished() < earlier);
    let graphics_gate = QueueGate::new(host, GRAPHICS, watchdog);
    let own_list = &own.list;
    thread::scope(|s| {
        let submitted = host.submitted.lock().unwrap();
        let runner = s.spawn(|| host.run_own(own_list, &caller, 1).unwrap());
        if on {
            until("run_own to contend for submitted", || {
                counts().submit_waits > initial.submit_waits
            });
            assert!(!runner.is_finished());
        } else {
            until("run_own to bypass submitted", || runner.is_finished());
        }
        drop(submitted);
        runner.join().unwrap();
    });
    let later = send(&b);
    assert!(later > earlier);
    let object = Arc::new(());
    let live = Arc::downgrade(&object);
    retire(object); // stamped `later`, not the caller's graphics fence
    assert!(compute_gate.is_closed());
    drop(compute_gate);
    until("the earlier flight to land", || finished() >= earlier);
    if on {
        until(
            "the later flight to finish compute but wait for graphics",
            || counts().landings_deferred > initial.landings_deferred,
        );
        assert!(finished() < later);
        assert!(live.upgrade().is_some());
    } else {
        until("the later flight to be buried", || live.upgrade().is_none());
        assert_eq!(finished(), later);
    }
    assert_eq!(unsafe { caller.GetCompletedValue() }, 0);
    assert!(graphics_gate.is_closed());
    drop(graphics_gate);
    until("run_own completion", || unsafe {
        caller.GetCompletedValue() >= 1
    });
    until("retirement", || live.upgrade().is_none());
    settle_for_fence();
    let c = *counts();
    if on {
        assert_eq!(c.executions - initial.executions, 1);
        assert_eq!(c.submit_waits - initial.submit_waits, 1);
        assert_eq!(c.landings_deferred - initial.landings_deferred, 1);
        assert!(c.submit_ns > initial.submit_ns && c.landing_ns > initial.landing_ns);
        assert_eq!(
            c.max_wait_ns,
            initial
                .max_wait_ns
                .max(c.submit_ns - initial.submit_ns)
                .max(c.landing_ns - initial.landing_ns)
        );
    } else {
        assert_eq!(c, initial);
    }
    crate::gputest::check("run_own compute landing order");
}
