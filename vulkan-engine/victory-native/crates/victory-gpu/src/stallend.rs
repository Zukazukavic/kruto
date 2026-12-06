//! The end of a run whose card stopped: one wait writes the report, and
//! nothing ends the run before it is written.
//!
//! Several threads wait for the card (the relay, the side queue's copy, a
//! submission, a settle). In run 12 (`victory-world-SuHvf3`) the side
//! queue's wait and the relay's found the card lost at the same moment:
//! the relay's thread began the report (it sent the empty list that makes
//! vkd3d-proton see the loss, `crate::host::observe_loss`, and was to log
//! the breadcrumbs after), the side queue's thread found that done already,
//! went straight to [`crate::host::fail`] and ended the process 1 ms later:
//! no breadcrumbs, no fault report of vkd3d-proton.
//!
//! So the first wait to find the card lost claims the report
//! ([`Gate::claim`]); every failure on any other thread
//! (`crate::host::fail`) first waits until it is written ([`Gate::hold`]),
//! up to a bound, and the reporting thread marks it written
//! ([`Gate::done`]) right before it ends the run itself.

use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// How long a failure on another thread waits for the report: the empty
/// list's 6 s for the loss to be seen and 2 s for vkd3d-proton's report
/// (`crate::host::observe_loss`), the kernel's lines and the breadcrumbs'
/// file, with room to spare (the title's own watchdog is 30 s).
pub(crate) const BOUND: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// No wait has found the card lost.
    Idle,
    /// This thread writes the report.
    Reporting(std::thread::ThreadId),
    /// The report is written.
    Done,
}

/// Who writes the report of a lost card.
pub(crate) struct Gate {
    phase: Mutex<Phase>,
    moved: Condvar,
}

/// What [`Gate::claim`] gives.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    /// This thread writes the report (it is the first, or wrote it already).
    Report,
    /// Another thread writes it, or has.
    Wait,
}

/// What [`Gate::hold`] found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// No report is being written: nothing to wait for.
    Nothing,
    /// This thread writes the report.
    Reporter,
    /// Another thread wrote it; this one waited until then.
    Written,
    /// Another thread is still writing it after the bound.
    TimedOut,
}

impl Gate {
    pub(crate) const fn new() -> Gate {
        Gate { phase: Mutex::new(Phase::Idle), moved: Condvar::new() }
    }

    fn phase(&self) -> std::sync::MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A wait found the card lost: the first thread to ask writes the
    /// report.
    pub(crate) fn claim(&self) -> Claim {
        let me = std::thread::current().id();
        let mut phase = self.phase();
        match *phase {
            Phase::Idle => {
                *phase = Phase::Reporting(me);
                Claim::Report
            }
            Phase::Reporting(t) if t == me => Claim::Report,
            _ => Claim::Wait,
        }
    }

    /// Before a failure ends the run: while another thread writes the
    /// report, waits until it is written, up to `bound`.
    pub(crate) fn hold(&self, bound: Duration) -> Held {
        let me = std::thread::current().id();
        let began = std::time::Instant::now();
        let mut phase = self.phase();
        loop {
            match *phase {
                Phase::Idle => return Held::Nothing,
                Phase::Done => return Held::Written,
                Phase::Reporting(t) if t == me => return Held::Reporter,
                Phase::Reporting(_) => {}
            }
            let Some(left) = bound.checked_sub(began.elapsed()) else {
                return Held::TimedOut;
            };
            phase = self.moved.wait_timeout(phase, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// The report is written: failures held back go on.
    pub(crate) fn done(&self) {
        *self.phase() = Phase::Done;
        self.moved.notify_all();
    }

    /// Whether some thread is writing the report now.
    #[cfg(test)]
    pub(crate) fn reporting(&self) -> bool {
        matches!(*self.phase(), Phase::Reporting(_))
    }
}

/// The run's gate.
pub(crate) static GATE: Gate = Gate::new();

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, mpsc};

    #[test]
    fn the_first_to_claim_reports_and_others_wait() {
        let gate = Arc::new(Gate::new());
        assert_eq!(gate.hold(Duration::ZERO), Held::Nothing);
        assert_eq!(gate.claim(), Claim::Report);
        // The same thread again: still the reporter.
        assert_eq!(gate.claim(), Claim::Report);
        assert_eq!(gate.hold(Duration::ZERO), Held::Reporter);
        let other = Arc::clone(&gate);
        let claimed = std::thread::spawn(move || other.claim()).join().unwrap();
        assert_eq!(claimed, Claim::Wait);
        gate.done();
        let other = Arc::clone(&gate);
        let claimed = std::thread::spawn(move || other.claim()).join().unwrap();
        assert_eq!(claimed, Claim::Wait, "a report written is not written again");
    }

    /// As in run 12: one thread writes the report (slowly), another fails
    /// meanwhile. The other's failure goes on only after the report.
    #[test]
    fn a_failure_on_another_thread_waits_for_the_report() {
        let gate = Arc::new(Gate::new());
        let order = Arc::new(Mutex::new(Vec::new()));
        let (claimed_tx, claimed_rx) = mpsc::channel();
        let reporter = {
            let (gate, order) = (Arc::clone(&gate), Arc::clone(&order));
            std::thread::spawn(move || {
                assert_eq!(gate.claim(), Claim::Report);
                claimed_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(150));
                order.lock().unwrap().push("report written");
                gate.done();
            })
        };
        claimed_rx.recv().unwrap();
        assert_eq!(gate.claim(), Claim::Wait);
        assert!(gate.reporting());
        assert_eq!(gate.hold(Duration::from_secs(10)), Held::Written);
        order.lock().unwrap().push("run ended");
        reporter.join().unwrap();
        assert_eq!(*order.lock().unwrap(), ["report written", "run ended"]);
    }

    #[test]
    fn a_report_that_never_ends_holds_others_only_up_to_the_bound() {
        let gate = Arc::new(Gate::new());
        let other = Arc::clone(&gate);
        std::thread::spawn(move || assert_eq!(other.claim(), Claim::Report)).join().unwrap();
        let began = std::time::Instant::now();
        assert_eq!(gate.hold(Duration::from_millis(100)), Held::TimedOut);
        assert!(began.elapsed() >= Duration::from_millis(100));
    }
}
