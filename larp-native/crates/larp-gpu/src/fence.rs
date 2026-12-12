//! Fences: a 64-bit value, its exposed GPU address and pending completions.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Mutex, RwLock, mpsc};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::object::{self, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

pub(crate) const FENCE_IIDS: [Iid; 4] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    /// Titles also read it straight from memory, at the fence's GPU
    /// address.
    value: AtomicU64,
    flags: u32,
    waiters: Mutex<Vec<(u64, Completion)>>,
}

enum Completion {
    Event(usize),
    // Buffered: set can complete the call even from inside its own settle.
    Blocking(mpsc::Sender<()>),
}

// Only fences whose value address has been handed out. Hold a read lock while
// publishing an addressed write; final release removes the entry before freeing it.
static EXPOSED: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());

fn fence<'a>(this: This) -> &'a Fence {
    // SAFETY: called from fence methods only.
    unsafe { &*this.cast::<Fence>() }
}

pub(crate) extern "win64" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::debug!(initial, flags, "fence: made");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
    });
    object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out)
}

fn set_event(event: usize) {
    // SAFETY: the title passed an event handle.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
}

extern "win64" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}
extern "win64" fn release(this: This) -> u32 {
    object::release_boxed_held::<Fence, _>(this, || {
        let mut exposed = EXPOSED.write().unwrap_or_else(|e| e.into_inner());
        exposed.remove(&((&raw const fence(this).value) as usize));
        exposed
    })
}
/// An owned COM reference to a [`Fence`], keeping it alive while a queue holds
/// a wait or signal (or a deferred late signal) against it even if the title
/// releases its own reference first.
pub(crate) struct FenceRef(usize);

impl FenceRef {
    /// Retains an additional COM reference to `this` (a live [`Fence`]).
    pub(crate) fn retain(this: This) -> Self {
        object::add_ref(this);
        Self(this as usize)
    }

    pub(crate) fn as_this(&self) -> This {
        self.0 as This
    }

    pub(crate) fn addr(&self) -> usize {
        self.0
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        release(self.as_this());
    }
}
/// The title's call: the value.
extern "win64" fn completed(this: This) -> u64 {
    let _zone = larp_tracy::zone_fine!("fence: completed value");
    fence(this).value.load(Ordering::Acquire)
}
/// The value, for the layer's own looks.
pub(crate) fn value(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
impl Fence {
    /// Register before settling: settle may both reach and rewind the fence.
    fn wait_null_event_with(&self, value: u64, settle: impl FnOnce()) -> HRESULT {
        let mut waiters = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        if self.value.load(Ordering::Acquire) >= value {
            return S_OK;
        }
        let (ready, done) = mpsc::channel();
        waiters.push((value, Completion::Blocking(ready)));
        drop(waiters);
        settle();
        let waiting = std::time::Instant::now();
        loop {
            match done.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(()) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => crate::host::check_device("waiting for a title fence"),
                Err(mpsc::RecvTimeoutError::Disconnected) => panic!("live fence retains the sender until completion"),
            }
        }
        crate::wait_diag::record(waiting.elapsed(), crate::wait_diag::Site::new("title_fence", "title", Some(value)));
        S_OK
    }
}

extern "win64" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let _zone = larp_tracy::zone!("fence: SetEventOnCompletion");
    let fence = fence(this);
    if event.is_null() {
        return fence.wait_null_event_with(value, || {
            // With submissions sent to the card and not waited for
            // (`crate::host::late`) the signal may be behind them: settle
            // them without holding `fence.waiters` before blocking.
            if crate::host::late() {
                crate::host::settle_for_fence();
            }
        });
    }
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if fence.value.load(Ordering::Acquire) >= value {
        set_event(event as usize);
        return S_OK;
    }
    waiters.push((value, Completion::Event(event as usize)));
    #[cfg(feature = "diagnostics")]
    crate::copystat::fence_asked(event as usize);
    S_OK
}
/// Moves the fence to `value` and sets the events that waited for it.
pub(crate) fn set(this: This, value: u64) {
    publish(this, |_| value);
}

fn publish(this: This, update: impl FnOnce(&AtomicU64) -> u64) {
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    let value = update(&fence.value);
    fence.value.store(value, Ordering::SeqCst);
    title_wait::published();
    crate::framewaits::reached(this as usize, value);
    waiters.retain(|(wanted, completion)| {
        if *wanted > value {
            return true;
        }
        match completion {
            Completion::Event(event) => {
                set_event(*event);
                #[cfg(feature = "diagnostics")]
                crate::copystat::fence_set(*event);
            }
            Completion::Blocking(ready) => {
                let _ = ready.send(());
            }
        }
        false
    });
}

/// Bottom-of-pipe writes to an exposed fence word must publish completions
/// just like set, not race an unaligned memory store against the atomic value.
pub(crate) fn write_exposed(at: usize, bytes: usize, value: u64) -> bool {
    let base = at & !7;
    let offset = at - base;
    if !matches!(bytes, 4 | 8) || offset + bytes > 8 {
        return false;
    }
    let exposed = EXPOSED.read().unwrap_or_else(|e| e.into_inner());
    let Some(&this) = exposed.get(&base) else { return false };
    publish(this as This, |word| {
        if bytes == 8 {
            return value;
        }
        let shift = 8 * offset;
        let mask = u64::from(u32::MAX) << shift;
        (word.load(Ordering::Relaxed) & !mask) | ((value << shift) & mask)
    });
    true
}
pub(crate) extern "win64" fn signal(this: This, value: u64) -> HRESULT {
    set(this, value);
    // A queue may have waited for it: what it held runs now.
    crate::queue::release_held(false, crate::queue::Releaser::Fence);
    S_OK
}

extern "win64" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
extern "win64" fn gpu_address(this: This) -> u64 {
    let at = (&raw const fence(this).value) as usize;
    EXPOSED.write().unwrap_or_else(|e| e.into_inner()).insert(at, this as usize);
    at as u64
}

#[cfg(test)]
pub(crate) struct TestFence(pub(crate) This);

#[cfg(test)]
impl TestFence {
    pub(crate) fn new() -> Self {
        let mut f = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 0, 0, &FENCE_IIDS[0], &mut f), S_OK);
        Self(f)
    }

    #[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    pub(crate) fn address(&self) -> u64 { gpu_address(self.0) }
}

#[cfg(test)]
impl Drop for TestFence {
    fn drop(&mut self) { release(self.0); }
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    struct TestFence(This);
    // SAFETY: `Fence` synchronizes all mutable fields via atomics and `Mutex`.
    unsafe impl Send for TestFence {}
    unsafe impl Sync for TestFence {}

    impl TestFence {
        fn new(initial: u64) -> Self {
            let mut out: This = std::ptr::null();
            let hr = create(std::ptr::null(), initial, 0, &FENCE_IIDS[0], &mut out);
            assert_eq!(hr, S_OK);
            assert!(!out.is_null());
            Self(out)
        }

        fn ptr(&self) -> This {
            self.0
        }

        fn wait_until_blocked(&self, count: usize) {
            let fence = fence(self.0);
            let start = std::time::Instant::now();
            loop {
                let waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
                let blocked = waiters.iter().filter(|(_, c)| matches!(c, Completion::Blocking(_))).count();
                drop(waiters);
                if blocked == count {
                    return;
                }
                assert!(
                    start.elapsed() < HANG_GUARD,
                    "{blocked} waiters blocked after {HANG_GUARD:?}, wanted {count}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    impl Drop for TestFence {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    /// How long a waiter may take to return once its value is reached
    /// before the test calls it hung. This is not a latency assertion.
    const HANG_GUARD: Duration = Duration::from_secs(120);

    /// A thread blocked in `SetEventOnCompletion(target, NULL)`.
    struct Waiter {
        target: u64,
        returned: mpsc::Receiver<HRESULT>,
    }

    impl Waiter {
        fn spawn(f: &Arc<TestFence>, target: u64) -> Self {
            let f = Arc::clone(f);
            let (send, returned) = mpsc::channel();
            std::thread::spawn(move || {
                let hr = set_event_on_completion(f.ptr(), target, std::ptr::null_mut());
                let _ = send.send(hr);
            });
            Self { target, returned }
        }

        /// The call has not returned. Only meaningful once the waiter has
        /// blocked ([`TestFence::wait_until_blocked`]): before that it
        /// passes whatever the fence does. A fence that woke it early may
        /// not have returned yet; [`Self::short_while`] gives it the chance.
        fn assert_blocked(&self) {
            assert!(
                matches!(self.returned.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "the waiter for {} returned before the fence reached it",
                self.target
            );
        }

        /// The call returns S_OK; waits for it.
        fn assert_returns_ok(&self) {
            match self.returned.recv_timeout(HANG_GUARD) {
                Ok(hr) => assert_eq!(hr, S_OK),
                Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                    "the waiter for {} still blocked {HANG_GUARD:?} after the fence reached it",
                    self.target
                ),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("the waiter for {} panicked", self.target)
                }
            }
        }

        /// Time for a waiter woken too early to return, before
        /// [`Self::assert_blocked`]. A fence that wakes no one early never
        /// fails on it, however long a thread is held up.
        fn short_while() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn cpu_wait_does_not_attempt_host_creation() {
        // HOST is process-wide. Other tests may already have initialized it.
        if std::env::var_os("LARP_TEST_CPU_FENCE").is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--test-threads=1"])
                .env("LARP_TEST_CPU_FENCE", "1")
                .env_remove("LARP_GPU_TIMING")
                .output().unwrap();
            let output = String::from_utf8_lossy(&child.stdout);
            assert!(child.status.success() && output.contains("1 passed;"),
                "{output}{}", String::from_utf8_lossy(&child.stderr));
            return;
        }
        assert!(crate::host::late());
        assert!(!crate::host::host_attempted());
        let f = Arc::new(TestFence::new(0));
        let waiter = Waiter::spawn(&f, 5);
        f.wait_until_blocked(1);
        assert_eq!(signal(f.ptr(), 5), S_OK);
        waiter.assert_returns_ok();
        assert!(!crate::host::host_attempted());
    }

    #[test]
    fn null_event_returns_immediately_when_value_already_reached() {
        let f = TestFence::new(5);
        assert_eq!(set_event_on_completion(f.ptr(), 5, std::ptr::null_mut()), S_OK);
        assert_eq!(set_event_on_completion(f.ptr(), 3, std::ptr::null_mut()), S_OK);
    }

    #[test]
    fn null_event_blocks_until_set_reaches_target_value() {
        let f = Arc::new(TestFence::new(0));
        let waiter = Waiter::spawn(&f, 5);
        f.wait_until_blocked(1);

        // Intermediate value below target must not unblock the waiter.
        set(f.ptr(), 3);
        Waiter::short_while();
        waiter.assert_blocked();

        set(f.ptr(), 5);
        waiter.assert_returns_ok();
    }

    #[test]
    fn null_event_wakes_multiple_waiters_at_their_respective_thresholds() {
        let f = Arc::new(TestFence::new(0));
        let w3 = Waiter::spawn(&f, 3);
        let w5a = Waiter::spawn(&f, 5);
        let w5b = Waiter::spawn(&f, 5);
        f.wait_until_blocked(3);

        set(f.ptr(), 3);
        w3.assert_returns_ok();
        Waiter::short_while();
        w5a.assert_blocked();
        w5b.assert_blocked();

        set(f.ptr(), 5);
        w5a.assert_returns_ok();
        w5b.assert_returns_ok();
    }

    #[test]
    fn null_event_does_not_lose_signal_between_initial_check_and_wait() {
        // A settle can signal synchronously without deadlocking, and can
        // complete the registration before the thread starts receiving.
        let f = Arc::new(TestFence::new(0));
        let settle_calls = AtomicUsize::new(0);
        let ptr = f.ptr();
        let hr = fence(ptr).wait_null_event_with(7, || {
            settle_calls.fetch_add(1, Ordering::Relaxed);
            set(ptr, 7);
        });
        assert_eq!(hr, S_OK);
        assert_eq!(settle_calls.load(Ordering::Relaxed), 1);

        // Repeated concurrent check-to-wait stress rounds: signaller races
        // directly against the waiter entering `wait_null_event_with`.
        for round in 1..=64u64 {
            let target = 10 + round;
            let f_s = Arc::clone(&f);
            let signaller = std::thread::spawn(move || {
                set(f_s.ptr(), target);
            });
            let hr = fence(f.ptr()).wait_null_event_with(target, || {
                std::thread::yield_now();
            });
            assert_eq!(hr, S_OK);
            signaller.join().unwrap();
        }
    }

    #[test]
    fn registered_wait_survives_rewind_during_settle() {
        let f = Arc::new(TestFence::new(0));
        let worker = f.clone();
        let (done, result) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let ptr = worker.ptr();
            let hr = fence(ptr).wait_null_event_with(5, || {
                set(ptr, 5);
                set(ptr, 0);
            });
            let _ = done.send(hr);
        });
        assert_eq!(result.recv_timeout(Duration::from_secs(2)), Ok(S_OK));
        waiter.join().unwrap();
        assert_eq!(completed(f.ptr()), 0);
    }

    #[test]
    fn registered_wait_wakes_on_bottom_of_pipe_write() {
        use crate::queue::Written;
        let f = Arc::new(TestFence::new(0));
        let addr = gpu_address(f.ptr()) as *mut u8;
        let worker = f.clone();
        let (settle, settling) = std::sync::mpsc::channel();
        let (done, result) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let hr = fence(worker.ptr()).wait_null_event_with(1 << 32, || settle.send(()).unwrap());
            let _ = done.send(hr);
        });
        settling.recv_timeout(Duration::from_secs(2)).unwrap();
        Written::Value(9).write(addr, 8);
        assert_eq!(result.recv_timeout(Duration::from_millis(40)), Err(std::sync::mpsc::RecvTimeoutError::Timeout));
        // A later high-dword write reaches the fence, preserving the low word.
        Written::Value(1).write(addr.wrapping_add(4), 4);
        assert_eq!(result.recv_timeout(Duration::from_secs(2)), Ok(S_OK));
        waiter.join().unwrap();
        assert_eq!(completed(f.ptr()), (1 << 32) + 9);
        Written::Value(3).write(addr, 4);
        assert_eq!(completed(f.ptr()), (1 << 32) + 3);
    }

    #[test]
    fn non_null_event_registration_and_signal_behavior_unchanged() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = TestFence::new(1);
        // SAFETY: creating an unnamed manual-reset Win32 event.
        let ev_already = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let ev_later = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev_already.is_null() && !ev_later.is_null());

        assert_eq!(set_event_on_completion(f.ptr(), 1, ev_already), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_already, 0) }, WAIT_OBJECT_0);

        assert_eq!(set_event_on_completion(f.ptr(), 4, ev_later), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 0) }, WAIT_TIMEOUT);

        // A whole-word write to the exposed address completes the event too,
        // even if another write immediately rewinds the value.
        let at = gpu_address(f.ptr()) as *mut u8;
        crate::queue::Written::Value(4).write(at, 8);
        crate::queue::Written::Value(1).write(at, 8);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 1000) }, WAIT_OBJECT_0);

        unsafe {
            CloseHandle(ev_already);
            CloseHandle(ev_later);
        }
    }
}

/// A wake for threads that wait by reading a fence word in memory (the
/// title's own fence wait polls the word and sleeps in between): every
/// publish bumps one epoch and wakes its waiters.
pub mod title_wait {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::time::Duration;

    static EPOCH: AtomicU32 = AtomicU32::new(0);
    static WAITERS: AtomicU32 = AtomicU32::new(0);
    /// Waits that ended by a wake or a changed word, and by the bound.
    pub static WOKEN: AtomicU64 = AtomicU64::new(0);
    pub static TIMED_OUT: AtomicU64 = AtomicU64::new(0);

    /// After a fence word is stored: the epoch moves, then waiters wake.
    pub(crate) fn published() {
        EPOCH.fetch_add(1, Ordering::SeqCst);
        if WAITERS.load(Ordering::SeqCst) != 0 {
            // SAFETY: a futex wake on a static word.
            unsafe {
                libc::syscall(libc::SYS_futex, EPOCH.as_ptr(), libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG, i32::MAX);
            }
        }
    }

    /// Blocks until a fence is published, the 64-bit word at `word` no
    /// longer reads `seen`, or `bound` passes. A publish that stores the
    /// word after this read it moves the epoch after this loaded it, so
    /// the futex returns at once: no wake is lost. True unless the bound
    /// passed.
    ///
    /// # Safety
    /// `word` is readable and 8-byte aligned.
    pub unsafe fn wait_change(word: *const u64, seen: u64, bound: Duration) -> bool {
        WAITERS.fetch_add(1, Ordering::SeqCst);
        let epoch = EPOCH.load(Ordering::SeqCst);
        // SAFETY: the caller's word; read as an atomic like the fence's own.
        let now = unsafe { (*word.cast::<AtomicU64>()).load(Ordering::SeqCst) };
        let woken = if now != seen {
            true
        } else {
            let ts = libc::timespec {
                tv_sec: bound.as_secs() as libc::time_t,
                tv_nsec: bound.subsec_nanos() as libc::c_long,
            };
            // SAFETY: a futex wait on a static word with a relative timeout.
            let r = unsafe {
                libc::syscall(libc::SYS_futex, EPOCH.as_ptr(), libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG, epoch, &ts as *const libc::timespec)
            };
            !(r == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ETIMEDOUT))
        };
        WAITERS.fetch_sub(1, Ordering::SeqCst);
        if woken { &WOKEN } else { &TIMED_OUT }.fetch_add(1, Ordering::Relaxed);
        woken
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::sync::Mutex;

        /// The epoch is global: a publish in one test wakes the other's wait.
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

        #[test]
        fn a_changed_word_returns_at_once_and_a_quiet_one_times_out() {
            let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            let word = AtomicU64::new(5);
            assert!(unsafe { wait_change(word.as_ptr(), 4, Duration::from_secs(5)) });
            let began = std::time::Instant::now();
            assert!(!unsafe { wait_change(word.as_ptr(), 5, Duration::from_millis(5)) });
            assert!(began.elapsed() >= Duration::from_millis(4));
        }

        /// A publisher and a waiter race; the waiter must never sleep to
        /// the bound once the value it waits for is stored.
        #[test]
        fn no_wake_is_lost() {
            let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            let word = Arc::new(AtomicU64::new(0));
            let done = Arc::new(AtomicBool::new(false));
            let rounds = 20_000u64;
            let w = (word.clone(), done.clone());
            let waiter = std::thread::spawn(move || {
                let mut slow = 0;
                for target in 1..=rounds {
                    loop {
                        let seen = w.0.load(Ordering::SeqCst);
                        if seen >= target {
                            break;
                        }
                        if !unsafe { wait_change(w.0.as_ptr(), seen, Duration::from_secs(2)) } {
                            slow += 1;
                        }
                    }
                }
                w.1.store(true, Ordering::SeqCst);
                slow
            });
            for v in 1..=rounds {
                word.store(v, Ordering::SeqCst);
                published();
                if v % 64 == 0 {
                    std::thread::yield_now();
                }
            }
            assert_eq!(waiter.join().unwrap(), 0);
            assert!(done.load(Ordering::SeqCst));
        }
    }
}
