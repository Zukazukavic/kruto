//! Fences: a 64-bit value and the events waiting for it. Nothing runs on a
//! GPU yet, so only signals (the title's, later our queues') move one.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::object::{self, E_NOTIMPL, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

pub(crate) const FENCE_IIDS: [Iid; 5] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    // ID3D12Fence1.
    guid(
        0x433685fe,
        0xe22b,
        0x4ca0,
        [0xa8, 0xdb, 0xb5, 0xb4, 0xf4, 0xdd, 0x0e, 0x4a],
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
    /// Events to set once the value reaches theirs (handles as integers).
    waiters: Mutex<Vec<(u64, usize)>>,
}

/// Live fences by the address of their value, which titles also write
/// through a list's bottom-of-pipe writes ([`written`]; VIctory-NVIDIA PR
/// #906).
static LIVE: Mutex<std::collections::BTreeMap<usize, usize>> = Mutex::new(std::collections::BTreeMap::new());

impl Drop for Fence {
    fn drop(&mut self) {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).remove(&((&raw const self.value) as usize));
    }
}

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
    // The title creates fences with flags (first title run on the direct Vulkan host,
    // 2026-12-06); the reference host takes them as given and so does that host: its fences are
    // its own timelines, not shared ones.
    tracing::debug!(initial, flags, "fence");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
    });
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).insert((&raw const fence.value) as usize, &raw const *fence as usize);
    object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out)
}

fn set_event(event: usize) {
    #[cfg(host_d3d12)]
    // SAFETY: the title passed an event handle.
    unsafe {
        windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void)
    };
    #[cfg(not(host_d3d12))]
    let _ = event;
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
    object::release_boxed::<Fence>(this)
}

/// A reference of ours to a fence, let go when this is dropped: for what
/// keeps a fence to look at or set later (a queue's held wait or signal,
/// `crate::queue`), which the title may release meanwhile. Holding its bare
/// address, a fence the title released was read or set after it was freed
/// (kelvaroq, GPL-3.0, `queue.rs`).
pub(crate) struct FenceRef(usize);

impl FenceRef {
    /// A reference more to `this`, a live fence of ours.
    pub(crate) fn new(this: This) -> Self {
        object::add_ref(this);
        FenceRef(this as usize)
    }

    /// The fence.
    pub(crate) fn get(&self) -> This {
        self.0 as This
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        release(self.0 as This);
    }
}
pub(crate) extern "win64" fn completed(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
/// The title's `GetCompletedValue`.
extern "win64" fn completed_called(this: This) -> u64 {
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    if crate::vulkan::active() && !crate::vulkan::healthy() {
        return u64::MAX;
    }
    let value = completed(this);
    #[cfg(all(host_d3d12, feature = "diagnostics"))]
    crate::timeline::polled(this as usize, value);
    value
}
extern "win64" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    if event.is_null() && crate::vulkan::active() {
        return if crate::vulkan::runtime::wait_cpu(this, value) {
            S_OK
        } else {
            E_NOTIMPL
        };
    }
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if fence.value.load(Ordering::Acquire) >= value {
        if !event.is_null() {
            set_event(event as usize);
        }
        return S_OK;
    }
    #[cfg(all(host_d3d12, feature = "diagnostics"))]
    crate::timeline::told("an event asked for", this as usize, value);
    if event.is_null() && blocks() {
        drop(waiters);
        block_until(fence, value);
        return S_OK;
    }
    if event.is_null() {
        // With submissions sent to the card and not waited for
        // (`crate::host::late`) the signal may be behind them: they are
        // settled, which sets it.
        #[cfg(host_d3d12)]
        if crate::host::late() {
            drop(waiters);
            crate::queue::before_sync();
            crate::host::settle_for_fence();
            if fence.value.load(Ordering::Acquire) >= value {
                return S_OK;
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
            loop {
                let current = fence.value.load(Ordering::Acquire);
                if current >= value {
                    return S_OK;
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    break;
                }
                let ms = (deadline - now).as_millis().min(10) as u32;
                // SAFETY: wait on the atomic u64 until woken by WakeByAddressAll or timeout.
                unsafe {
                    windows_sys::Win32::System::Threading::WaitOnAddress(
                        (&raw const fence.value).cast(),
                        (&raw const current).cast(),
                        size_of::<u64>(),
                        ms.max(1),
                    );
                }
                crate::queue::release_held(false);
            }
            if fence.value.load(Ordering::Acquire) >= value {
                return S_OK;
            }
            tracing::warn!(value, "blocking fence wait timed out");
            return E_NOTIMPL;
        }
        // shortcut: a null event means "block until reached"; nothing can
        // reach it while no GPU work runs, so fail instead of hanging.
        tracing::warn!(value, "blocking fence wait not implemented");
        return E_NOTIMPL;
    }
    waiters.push((value, event as usize));
    S_OK
}
/// Whether a null event blocks until the value is reached ([`block_until`];
/// `VICTORY_FENCE_BLOCK=0`: as before VIctory-NVIDIA PR #905, the call gives
/// up after a quarter of a second with flights in the air, at once without,
/// and fails).
fn blocks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FENCE_BLOCK").is_none_or(|v| v != "0"))
}

/// After this long a blocking wait says so in the log, once, and runs what
/// queues still hold as a present would: the thread blocked here cannot
/// present.
const BLOCKED_LONG: std::time::Duration = std::time::Duration::from_secs(2);

/// A null event: the call "will not return until the specified fence
/// value(s) have been reached" (`ID3D12Fence::SetEventOnCompletion`). It
/// waits in slices, and between them sends on and settles what may set the
/// value: submissions sent to the card and not waited for
/// (`crate::host::late`), and what queues hold behind a wait.
fn block_until(fence: &Fence, value: u64) {
    let start = std::time::Instant::now();
    let mut said = false;
    loop {
        #[cfg(host_d3d12)]
        if crate::host::late() {
            crate::queue::before_sync();
            crate::host::settle_for_fence();
        }
        let current = fence.value.load(Ordering::Acquire);
        if current >= value {
            return;
        }
        #[cfg(host_d3d12)]
        // SAFETY: waits on the fence's value until a write wakes it
        // (`WakeByAddressAll`) or 10 ms pass.
        unsafe {
            windows_sys::Win32::System::Threading::WaitOnAddress(
                (&raw const fence.value).cast(),
                (&raw const current).cast(),
                size_of::<u64>(),
                10,
            );
        }
        #[cfg(not(host_d3d12))]
        std::thread::sleep(std::time::Duration::from_millis(1));
        if fence.value.load(Ordering::Acquire) >= value {
            return;
        }
        #[cfg(host_d3d12)]
        crate::queue::release_held(false);
        if !said && start.elapsed() >= BLOCKED_LONG {
            said = true;
            tracing::warn!(
                value,
                now = fence.value.load(Ordering::Acquire),
                "a blocking fence wait has not been met for two seconds: what queues hold runs, and the wait goes on \
                 (VICTORY_FENCE_BLOCK=0: such a wait gives up and fails, as before)"
            );
            #[cfg(host_d3d12)]
            crate::queue::release_forced();
        }
    }
}

/// Moves the fence to `value` and sets the events that waited for it.
pub(crate) fn set(this: This, value: u64) {
    let fence = fence(this);
    #[cfg(all(host_d3d12, feature = "diagnostics"))]
    crate::timeline::told("a fence set", this as usize, value);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    fence.value.store(value, Ordering::Release);
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    if crate::vulkan::active() {
        crate::vulkan::runtime::notify(this as usize, value);
    }
    waiters.retain(|&(wanted, event)| {
        let reached = wanted <= value;
        if reached {
            set_event(event);
        }
        !reached
    });
    drop(waiters);
    #[cfg(host_d3d12)]
    // SAFETY: wake any guest thread polling/blocking via WaitOnAddress on the fence's GPU VA.
    unsafe {
        windows_sys::Win32::System::Threading::WakeByAddressAll((&raw const fence.value).cast());
    }
}
/// A list's bottom-of-pipe write of `bytes` at `at` has landed
/// (`crate::queue::Written::write`). If it went into a fence's value (the
/// console hands out its address), the events waiting for what the fence
/// holds now are set, as a signal sets them. Before, such an event stayed
/// unset until a signal came.
pub(crate) fn written(at: usize, bytes: usize) {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((&start, &fence)) = live.range(..at.saturating_add(bytes)).next_back() else {
        return;
    };
    if start + size_of::<u64>() <= at {
        return;
    }
    // SAFETY: a live fence: one being dropped is taken off the list first,
    // under the lock held here.
    let fence = unsafe { &*(fence as *const Fence) };
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    let value = fence.value.load(Ordering::Acquire);
    waiters.retain(|&(wanted, event)| {
        let reached = wanted <= value;
        if reached {
            set_event(event);
        }
        !reached
    });
}
/// The live fence whose value `[at, at + bytes)` meets, with a reference of ours: for the
/// direct Vulkan host, whose lists write or wait on such an address in queue order
/// ([`write_into`], [`value_at`]) instead of through title memory, which a fence's value is
/// not. `None` for any other address, and for a fence being released.
#[cfg(all(host_d3d12, feature = "direct-vulkan"))]
pub(crate) fn at_value(at: usize, bytes: usize) -> Option<FenceRef> {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (&start, &fence) = live.range(..at.saturating_add(bytes)).next_back()?;
    // A fence being dropped is taken off the list under this lock; between its count reaching
    // 0 and that, it is not taken.
    // (`then`, not `then_some`: a reference made and dropped for nothing would release one.)
    (start + size_of::<u64>() > at && object::add_ref_alive(fence as This)).then(|| FenceRef(fence))
}

/// The direct Vulkan host's bottom-of-pipe write of `bytes` (4 or 8) of `value` at `at`, which
/// meets fence `this`'s value ([`at_value`]), has landed: the work recorded before it has
/// run. The bytes that fall in the value are stored, and what waits for the value it holds
/// now is woken as a signal wakes it ([`set`]): the queue waits and blocking waits of that
/// host, the events, and threads polling the address. (The reference host writes the bytes
/// into memory and calls [`written`].)
#[cfg(all(host_d3d12, feature = "direct-vulkan"))]
pub(crate) fn write_into(this: This, at: usize, bytes: usize, value: u64) {
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    let start = (&raw const fence.value) as usize;
    let mut now = fence.value.load(Ordering::Acquire).to_le_bytes();
    for (i, byte) in value.to_le_bytes().into_iter().take(bytes).enumerate() {
        if let Some(k) = (at + i).checked_sub(start).filter(|&k| k < now.len()) {
            now[k] = byte;
        }
    }
    let value = u64::from_le_bytes(now);
    fence.value.store(value, Ordering::Release);
    crate::vulkan::runtime::notify(this as usize, value);
    waiters.retain(|&(wanted, event)| {
        let reached = wanted <= value;
        if reached {
            set_event(event);
        }
        !reached
    });
    drop(waiters);
    // SAFETY: wakes any guest thread waiting on the fence's GPU VA (`WaitOnAddress`).
    unsafe {
        windows_sys::Win32::System::Threading::WakeByAddressAll((&raw const fence.value).cast());
    }
}

/// The low `bytes` bytes (4 or 8) at `at` in fence `this`'s value, as a list's wait for a
/// memory value reads them on the direct Vulkan host ([`at_value`]); bytes past the value
/// read as zeros.
#[cfg(all(host_d3d12, feature = "direct-vulkan"))]
pub(crate) fn value_at(this: This, at: usize, bytes: usize) -> u64 {
    let fence = fence(this);
    let start = (&raw const fence.value) as usize;
    let now = fence.value.load(Ordering::Acquire).to_le_bytes();
    let mut out = [0u8; 8];
    for (i, byte) in out.iter_mut().enumerate().take(bytes) {
        if let Some(k) = (at + i).checked_sub(start).filter(|&k| k < now.len()) {
            *byte = now[k];
        }
    }
    u64::from_le_bytes(out)
}
pub(crate) extern "win64" fn signal(this: This, value: u64) -> HRESULT {
    let _called = crate::timeline::span("a fence set");
    set(this, value);
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    if crate::vulkan::active() {
        return S_OK;
    }
    // A queue may have waited for it: what it held runs now.
    #[cfg(host_d3d12)]
    crate::queue::release_held(false);
    S_OK
}

extern "win64" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
extern "win64" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed_called as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    #[cfg(host_d3d12)]
    #[test]
    fn signals_set_waiting_events() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let mut f = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 1, 0, &FENCE_IIDS[0], &mut f), S_OK);
        assert_eq!(slot::<extern "win64" fn(This) -> u64>(f, 0x40)(f), 1);
        // SAFETY: plain auto-reset event.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        let wait = slot::<extern "win64" fn(This, u64, *mut c_void) -> HRESULT>(f, 0x48);
        let signal = slot::<extern "win64" fn(This, u64) -> HRESULT>(f, 0x50);
        assert_eq!(wait(f, 5, event), S_OK);
        // SAFETY: a valid event.
        assert_ne!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        assert_eq!(signal(f, 5), S_OK);
        // SAFETY: as above.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        assert_eq!(wait(f, 5, event), S_OK, "already reached");
        // SAFETY: as above.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        // The title reads the value at the fence's address.
        let at = slot::<extern "win64" fn(This) -> u64>(f, 0x60)(f);
        // SAFETY: the fence's value.
        assert_eq!(unsafe { *(at as *const u64) }, 5);
        // SAFETY: ours.
        unsafe { CloseHandle(event) };
        assert_eq!(slot::<extern "win64" fn(This) -> u32>(f, 0x10)(f), 0);
    }

    /// VIctory-NVIDIA PR #905: a null event blocks until the value is
    /// reached, however long that takes, by a signal from another thread or
    /// by a write at the fence's address; it neither fails nor gives up.
    #[test]
    fn a_null_event_blocks_until_the_value_is_reached() {
        type Wait = extern "win64" fn(This, u64, *mut c_void) -> HRESULT;
        type Signal = extern "win64" fn(This, u64) -> HRESULT;
        let mut f = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 0, 0, &FENCE_IIDS[0], &mut f), S_OK);
        let wait = slot::<Wait>(f, 0x48);
        let address = f as usize;
        let late = std::time::Duration::from_millis(400);

        let signaller = std::thread::spawn(move || {
            std::thread::sleep(late);
            let f = address as This;
            slot::<Signal>(f, 0x50)(f, 3)
        });
        let start = std::time::Instant::now();
        assert_eq!(wait(f, 3, std::ptr::null_mut()), S_OK);
        assert!(start.elapsed() >= late, "returned before the signal");
        assert_eq!(completed(f), 3);
        assert_eq!(signaller.join().unwrap(), S_OK);

        // A list's bottom-of-pipe write at the fence's GPU address.
        let at = slot::<extern "win64" fn(This) -> u64>(f, 0x60)(f) as usize;
        let writer = std::thread::spawn(move || {
            std::thread::sleep(late);
            crate::queue::Written::Value(7).write(at as *mut u8, 8);
        });
        let start = std::time::Instant::now();
        assert_eq!(wait(f, 7, std::ptr::null_mut()), S_OK);
        assert!(start.elapsed() >= late, "returned before the write");
        assert_eq!(completed(f), 7);
        writer.join().unwrap();
        assert_eq!(slot::<extern "win64" fn(This) -> u32>(f, 0x10)(f), 0);
    }

    /// VIctory-NVIDIA PR #906: a list's bottom-of-pipe write at the fence's
    /// GPU address sets the events waiting for the value it writes, as a
    /// signal does.
    #[cfg(host_d3d12)]
    #[test]
    fn a_write_at_the_fence_address_sets_waiting_events() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let mut f = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 0, 0, &FENCE_IIDS[0], &mut f), S_OK);
        let wait = slot::<extern "win64" fn(This, u64, *mut c_void) -> HRESULT>(f, 0x48);
        let at = slot::<extern "win64" fn(This) -> u64>(f, 0x60)(f) as *mut u8;
        // SAFETY: plain auto-reset events.
        let events = [(); 2].map(|()| unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) });
        assert!(events.iter().all(|e| !e.is_null()));
        assert_eq!(wait(f, 5, events[0]), S_OK);
        assert_eq!(wait(f, 9, events[1]), S_OK);
        // SAFETY (below): valid events.
        let set = |e| unsafe { WaitForSingleObject(e, 0) } == WAIT_OBJECT_0;

        crate::queue::Written::Value(5).write(at, 8);
        assert_eq!(completed(f), 5);
        assert!(set(events[0]), "the event for 5 is set");
        assert!(!set(events[1]), "the event for 9 is not");
        // Four bytes, the low half of the value.
        crate::queue::Written::Value(9).write(at, 4);
        assert_eq!(completed(f), 9);
        assert!(set(events[1]), "the event for 9 is set");

        for e in events {
            // SAFETY: ours.
            unsafe { CloseHandle(e) };
        }
        assert_eq!(slot::<extern "win64" fn(This) -> u32>(f, 0x10)(f), 0);
    }

    /// The direct Vulkan host's bottom-of-pipe writes into a fence's value: found by address,
    /// stored by halves or whole, and the events waiting for what the value holds then are
    /// set, as a signal sets them.
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    #[test]
    fn a_direct_hosts_write_into_the_value_lands_and_sets_waiting_events() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let mut f = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 0, 0, &FENCE_IIDS[0], &mut f), S_OK);
        let at = slot::<extern "win64" fn(This) -> u64>(f, 0x60)(f) as usize;
        let found = at_value(at, 8).expect("the value's address");
        assert_eq!(found.get(), f);
        assert!(at_value(at + 4, 4).is_some_and(|r| r.get() == f), "its high half");
        assert!(at_value(at + 8, 4).is_none_or(|r| r.get() != f), "past the value");
        // SAFETY: plain auto-reset events.
        let events = [(); 2].map(|()| unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) });
        let wait = slot::<extern "win64" fn(This, u64, *mut c_void) -> HRESULT>(f, 0x48);
        assert_eq!(wait(f, 5, events[0]), S_OK);
        assert_eq!(wait(f, 1 << 32, events[1]), S_OK);
        // SAFETY (below): valid events.
        let set = |e| unsafe { WaitForSingleObject(e, 0) } == WAIT_OBJECT_0;

        write_into(f, at, 8, 5);
        assert_eq!(completed(f), 5);
        assert!(set(events[0]) && !set(events[1]));
        // Four bytes, the high half of the value.
        write_into(f, at + 4, 4, 1);
        assert_eq!(completed(f), 1 << 32 | 5);
        assert!(set(events[1]));
        assert_eq!(value_at(f, at, 4), 5);
        assert_eq!(value_at(f, at + 4, 4), 1);
        assert_eq!(value_at(f, at, 8), 1 << 32 | 5);

        for e in events {
            // SAFETY: ours.
            unsafe { CloseHandle(e) };
        }
        drop(found);
        assert_eq!(slot::<extern "win64" fn(This) -> u32>(f, 0x10)(f), 0);
    }

    #[test]
    fn fence1_interface_is_created_and_queried() {
        const FENCE1_IID: Iid = guid(
            0x433685fe,
            0xe22b,
            0x4ca0,
            [0xa8, 0xdb, 0xb5, 0xb4, 0xf4, 0xdd, 0x0e, 0x4a],
        );
        type Query = extern "win64" fn(This, *const Iid, *mut This) -> HRESULT;
        type Flags = extern "win64" fn(This) -> u32;
        type Release = extern "win64" fn(This) -> u32;

        // Direct creation as ID3D12Fence1, and GetCreationFlags at slot 0x58.
        let mut f1 = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 3, 0x5, &FENCE1_IID, &mut f1), S_OK);
        assert!(!f1.is_null());
        assert_eq!(slot::<Flags>(f1, 0x58)(f1), 0x5);
        assert_eq!(slot::<Release>(f1, 0x10)(f1), 0);

        // QueryInterface from ID3D12Fence to ID3D12Fence1 returns the same object.
        let mut f = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), 0, 0x2, &FENCE_IIDS[0], &mut f),
            S_OK
        );
        let mut queried = std::ptr::null();
        assert_eq!(slot::<Query>(f, 0x00)(f, &FENCE1_IID, &mut queried), S_OK);
        assert_eq!(queried, f);
        assert_eq!(slot::<Flags>(queried, 0x58)(queried), 0x2);
        assert_eq!(slot::<Release>(queried, 0x10)(queried), 1);
        assert_eq!(slot::<Release>(f, 0x10)(f), 0);
    }
}
