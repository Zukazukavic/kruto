//! Only release-only owners enter this queue. Eligibility (fence checks, slot
//! removal and ordered retirement) is decided by the caller, never by Drop.
use std::cell::Cell;
use std::ops::{Deref, DerefMut};
use std::sync::{self, LockResult, PoisonError, TryLockError, TryLockResult};
use windows::core::IUnknown;

pub(crate) const GATE: usize = 0;
pub(crate) const SUBMIT: usize = 1;
pub(crate) const LOOKUP: usize = 2;

thread_local! {
    static DEPTH: Cell<usize> = const { Cell::new(0) };
    #[cfg(test)]
    static KINDS: Cell<[usize; 3]> = const { Cell::new([0; 3]) };
    // No TLS destructor. Even a guard entered by another TLS destructor
    // can use these cells. The outermost guard owns the allocation; take it
    // out before dropping anything (a destructor can re-enter a guard).
    static PENDING: Cell<*mut Vec<Pending>> = const { Cell::new(std::ptr::null_mut()) };
}

enum Release {
    Com(IUnknown),
    Owner(Box<dyn std::any::Any>),
}

// A destructor can acquire a new guard and leave it alive on this thread.
// Recheck at *each* item's drop, even when unwinding the remaining iterator.
struct Pending(Option<Release>);
impl Drop for Pending {
    fn drop(&mut self) {
        let owner = self.0.take().unwrap();
        if locked() { queue(owner); } else { owner.now(); }
    }
}

impl Release {
    fn now(self) {
        debug_assert!(!locked());
        match self {
            Self::Com(com) => drop_com(com),
            Self::Owner(owner) => drop(owner),
        }
    }
}

#[inline]
pub(crate) fn locked() -> bool {
    DEPTH.get() != 0
}
#[cfg(test)]
pub(crate) fn holds(kind: usize) -> bool {
    KINDS.get()[kind] != 0
}

#[cold]
fn queue(owner: Release) {
    let mut list = PENDING.get();
    if list.is_null() {
        list = Box::into_raw(Box::new(Vec::new()));
        PENDING.set(list);
    }
    // SAFETY: private to this thread, no callbacks during push.
    unsafe { (*list).push(Pending(Some(owner))) };
}

// Single call site for the native Release, including unregistered objects.
// A racing refcount is not a lock witness: check *every* such release.
#[inline]
fn drop_com(owner: IUnknown) {
    #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    crate::gputest::witness("COM Release");
    drop(owner);
}

pub(crate) fn com(owner: IUnknown) {
    if locked() {
        queue(Release::Com(owner));
    } else {
        drop_com(owner);
    }
}

pub(crate) fn release<T: 'static>(owner: T) {
    if locked() {
        queue(Release::Owner(Box::new(owner)));
    } else {
        drop(owner);
    }
}

struct Scope<const K: usize>;
impl<const K: usize> Scope<K> {
    fn enter() -> Self {
        DEPTH.set(DEPTH.get() + 1);
        #[cfg(test)]
        KINDS.update(|mut a| {
            a[K] += 1;
            a
        });
        Self
    }
}
impl<const K: usize> Drop for Scope<K> {
    fn drop(&mut self) {
        #[cfg(test)]
        KINDS.update(|mut a| {
            a[K] -= 1;
            a
        });
        let depth = DEPTH.get() - 1;
        DEPTH.set(depth);
        if depth == 0 {
            let list = PENDING.replace(std::ptr::null_mut());
            if !list.is_null() {
                // SAFETY: sole owner, detached above before reentrant Drops.
                for item in *unsafe { Box::from_raw(list) } {
                    drop(item);
                }
            }
        }
    }
}

/// The raw mutex is deliberately inaccessible. Even a recovered poisoned
/// guard carries its scope. Field drop order unlocks before draining.
pub(crate) struct Mutex<T, const K: usize = LOOKUP>(sync::Mutex<T>);
pub(crate) struct Guard<'a, T, const K: usize = LOOKUP>(sync::MutexGuard<'a, T>, Scope<K>);
impl<T, const K: usize> Deref for Guard<'_, T, K> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T, const K: usize> DerefMut for Guard<'_, T, K> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
impl<T: Default, const K: usize> Default for Mutex<T, K> {
    fn default() -> Self {
        Self::new(T::default())
    }
}
impl<T, const K: usize> Mutex<T, K> {
    pub(crate) const fn new(value: T) -> Self {
        Self(sync::Mutex::new(value))
    }
    pub(crate) fn lock(&self) -> LockResult<Guard<'_, T, K>> {
        self.0
            .lock()
            .map(|g| Guard(g, Scope::enter()))
            .map_err(|e| PoisonError::new(Guard(e.into_inner(), Scope::enter())))
    }
    pub(crate) fn try_lock(&self) -> TryLockResult<Guard<'_, T, K>> {
        self.0
            .try_lock()
            .map(|g| Guard(g, Scope::enter()))
            .map_err(|e| match e {
                TryLockError::WouldBlock => TryLockError::WouldBlock,
                TryLockError::Poisoned(e) => {
                    TryLockError::Poisoned(PoisonError::new(Guard(e.into_inner(), Scope::enter())))
                }
            })
    }
}

/// Aggregate with release-only drop glue, such as a complete host recording
/// (its scratch, leases and list interfaces). Methods which reset or publish
/// the recording still operate on the live value in place.
pub(crate) struct Owner<T: 'static>(Option<T>);
impl<T> From<T> for Owner<T> {
    fn from(value: T) -> Self {
        Self(Some(value))
    }
}
impl<T> Owner<T> {
    /// Install drop protection before the first fallible native allocation.
    pub(crate) fn try_init<E>(value: T, init: impl FnOnce(&mut T) -> Result<(), E>) -> Result<Self, E> {
        let mut owner = Self::from(value);
        init(owner.0.as_mut().unwrap())?;
        Ok(owner)
    }
}
impl<T> Deref for Owner<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_ref().unwrap()
    }
}
impl<T> Drop for Owner<T> {
    fn drop(&mut self) {
        if locked() {
            release(self.0.take().unwrap());
        }
    }
}

#[test]
fn drain_only_after_last_unlock_even_if_a_destructor_reenters() {
    use std::rc::Rc;
    struct Probe<F: FnOnce()>(Option<F>);
    impl<F: FnOnce()> Drop for Probe<F> {
        fn drop(&mut self) {
            self.0.take().unwrap()();
        }
    }
    let completed = Rc::new(Cell::new(0));
    let gate = Rc::new(Mutex::<_, GATE>::new(()));
    let submit = Mutex::<_, SUBMIT>::new(());
    let a = gate.lock().unwrap();
    let b = submit.try_lock().unwrap();
    let count = completed.clone();
    let again = gate.clone();
    release(Probe(Some(move || {
        assert!(!locked());
        let _turn = again.try_lock().unwrap();
        let count = count.clone();
        release(Probe(Some(move || {
            assert!(!locked());
            count.set(1);
        })));
    })));
    drop(a);
    assert_eq!(completed.get(), 0);
    drop(b);
    assert_eq!(completed.get(), 1);
}

#[test]
fn a_tls_destructor_can_enqueue_and_drain_during_thread_exit() {
    use std::sync::mpsc::{Sender, channel};
    struct Probe(Sender<bool>);
    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.send(locked()).unwrap();
        }
    }
    struct Exit(Option<Probe>);
    impl Drop for Exit {
        fn drop(&mut self) {
            let lock = Mutex::<_, LOOKUP>::new(());
            let _guard = lock.lock().unwrap();
            release(self.0.take().unwrap());
        }
    }
    thread_local! { static EXIT: Cell<Option<Exit>> = const { Cell::new(None) }; }
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        EXIT.set(Some(Exit(Some(Probe(tx)))));
        let mutex = Mutex::<_, SUBMIT>::new(());
        let _guard = mutex.lock().unwrap();
        release(0u8); // initialize TLS after EXIT
    })
    .join()
    .unwrap();
    assert!(!rx.try_recv().unwrap());
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "requires the device"]
#[should_panic(expected = "GPU release under a protected lock")]
fn device_witness_rejects_unscoped_release_without_a_private_marker() {
    use crate::d3d12::{D3D12_FENCE_FLAG_NONE, ID3D12Fence};
    use windows::core::Interface;
    let gpu = crate::gputest::gpu();
    // SAFETY: a new fence. Transfer its sole reference to the real Release
    // boundary, bypassing deferral to exercise the witness, not the scheduler.
    let raw = unsafe {
        let fence: ID3D12Fence = gpu.device().CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        IUnknown::from_raw(fence.into_raw())
    };
    let submit = Mutex::<_, SUBMIT>::new(());
    let _submitted = submit.lock().unwrap();
    drop_com(raw);
}

#[test]
fn a_reentrant_guard_can_own_the_rest_of_the_batch_until_thread_exit() {
    static LOOKUP_LOCK: Mutex<()> = Mutex::new(());
    thread_local! { static HELD: Cell<Option<Guard<'static, ()>>> = const { Cell::new(None) }; }
    struct Reenter;
    impl Drop for Reenter {
        fn drop(&mut self) { HELD.set(Some(LOOKUP_LOCK.lock().unwrap())); }
    }
    struct Report(std::sync::mpsc::Sender<bool>);
    impl Drop for Report {
        fn drop(&mut self) { let _ = self.0.send(locked()); }
    }

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let gate = Mutex::<_, GATE>::new(());
        let _turn = gate.lock().unwrap();
        release(Reenter);
        release(Report(tx));
        // Unlock starts the drain. The first owner extends a lookup guard's
        // lifetime into TLS teardown; that guard must inherit the second.
    }).join().unwrap();
    assert!(!rx.try_recv().unwrap());
}
