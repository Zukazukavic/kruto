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
        done.recv().expect("live fence retains the sender until completion");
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
    fence.value.store(value, Ordering::Release);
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::{Duration, Instant};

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
    }

    impl Drop for TestFence {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    fn wait_until_true(flag: &AtomicBool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !flag.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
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
        let done = Arc::new(AtomicBool::new(false));
        let f_w = Arc::clone(&f);
        let done_w = Arc::clone(&done);

        let waiter = std::thread::spawn(move || {
            let hr = set_event_on_completion(f_w.ptr(), 5, std::ptr::null_mut());
            done_w.store(true, Ordering::Release);
            hr
        });

        // Intermediate value below target must not unblock the waiter.
        set(f.ptr(), 3);
        std::thread::sleep(Duration::from_millis(20));
        assert!(!done.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&done, Duration::from_secs(2)));
        assert_eq!(waiter.join().unwrap(), S_OK);
    }

    #[test]
    fn null_event_wakes_multiple_waiters_at_their_respective_thresholds() {
        let f = Arc::new(TestFence::new(0));
        let done_3 = Arc::new(AtomicBool::new(false));
        let done_5_a = Arc::new(AtomicBool::new(false));
        let done_5_b = Arc::new(AtomicBool::new(false));

        let spawn_waiter = |target: u64, flag: &Arc<AtomicBool>| {
            let f = Arc::clone(&f);
            let flag = Arc::clone(flag);
            std::thread::spawn(move || {
                let hr = set_event_on_completion(f.ptr(), target, std::ptr::null_mut());
                flag.store(true, Ordering::Release);
                hr
            })
        };

        let w3 = spawn_waiter(3, &done_3);
        let w5a = spawn_waiter(5, &done_5_a);
        let w5b = spawn_waiter(5, &done_5_b);

        set(f.ptr(), 3);
        assert!(wait_until_true(&done_3, Duration::from_secs(2)));
        std::thread::sleep(Duration::from_millis(20));
        assert!(!done_5_a.load(Ordering::Acquire));
        assert!(!done_5_b.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&done_5_a, Duration::from_secs(2)));
        assert!(wait_until_true(&done_5_b, Duration::from_secs(2)));
        assert_eq!(w3.join().unwrap(), S_OK);
        assert_eq!(w5a.join().unwrap(), S_OK);
        assert_eq!(w5b.join().unwrap(), S_OK);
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
