//! Events as eventfds: native vkd3d-proton signals the HANDLE given to
//! `ID3D12Fence::SetEventOnCompletion` by writing to it as a descriptor.

use std::ffi::c_void;

use crate::handles::{self, Object};
use crate::{BOOL, ERROR_INVALID_HANDLE, ERROR_NOT_SUPPORTED, FALSE, HANDLE, TRUE, errno_error, fail};

pub const WAIT_OBJECT_0: u32 = 0;
pub const WAIT_TIMEOUT: u32 = 0x102;
pub const WAIT_FAILED: u32 = 0xFFFF_FFFF;
pub const INFINITE: u32 = 0xFFFF_FFFF;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateEventW(
    _attributes: *const c_void,
    manual: BOOL,
    initial: BOOL,
    name: *const u16,
) -> HANDLE {
    if !name.is_null() {
        crate::unsupported!("CreateEventW with a name");
        return std::ptr::null_mut();
    }
    // SAFETY: a plain system call. Non-blocking: a waiter that lost the
    // race for an auto-reset event's signal polls again.
    let fd = unsafe { libc::eventfd(u32::from(initial != 0), libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return fail(errno_error(), std::ptr::null_mut());
    }
    handles::insert_fd(fd, Object::Event { manual: manual != 0 })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateEventA(attributes: *const c_void, manual: BOOL, initial: BOOL, name: *const u8) -> HANDLE {
    if !name.is_null() {
        crate::unsupported!("CreateEventA with a name");
        return std::ptr::null_mut();
    }
    // SAFETY: as `CreateEventW`, unnamed.
    unsafe { CreateEventW(attributes, manual, initial, std::ptr::null()) }
}

fn event(h: HANDLE) -> Option<bool> {
    match handles::get(h) {
        Some(Object::Event { manual }) => Some(manual),
        _ => None,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn SetEvent(h: HANDLE) -> BOOL {
    if !handles::is_ours(h) && !h.is_null() {
        // The title's event, from the host's handle table.
        return match crate::hooks::get().set_foreign_event {
            Some(f) => {
                if f(h as usize) {
                    TRUE
                } else {
                    FALSE
                }
            }
            None => {
                crate::unsupported!("SetEvent on a handle of the host's (no set_foreign_event hook)");
                fail(ERROR_INVALID_HANDLE, FALSE)
            }
        };
    }
    if event(h).is_none() {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    }
    let one = 1u64;
    // SAFETY: an eventfd of ours; 8 bytes.
    let n = unsafe { libc::write(handles::fd(h), (&raw const one).cast(), 8) };
    // EAGAIN: the counter is full, the event is set already.
    if n == 8 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN) { TRUE } else { fail(errno_error(), FALSE) }
}

#[unsafe(no_mangle)]
pub extern "system" fn ResetEvent(h: HANDLE) -> BOOL {
    if event(h).is_none() {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    }
    let mut v = 0u64;
    // SAFETY: a non-blocking eventfd of ours; EAGAIN means already reset.
    unsafe { libc::read(handles::fd(h), (&raw mut v).cast(), 8) };
    TRUE
}

/// Waits for an event: polls it, and for an auto-reset event takes the
/// signal (another waiter may take it first; then it polls again).
#[unsafe(no_mangle)]
pub extern "system" fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32 {
    let Some(manual) = event(h) else {
        if handles::get(h).is_some() || h as isize == handles::CURRENT_THREAD || h as isize == handles::CURRENT_PROCESS {
            crate::unsupported!("WaitForSingleObject on anything but an event");
            return WAIT_FAILED;
        }
        return fail(ERROR_INVALID_HANDLE, WAIT_FAILED);
    };
    let fd = handles::fd(h);
    let deadline = (ms != INFINITE).then(|| std::time::Instant::now() + std::time::Duration::from_millis(ms.into()));
    loop {
        let timeout = match deadline {
            None => -1,
            Some(d) => d.saturating_duration_since(std::time::Instant::now()).as_millis().min(i32::MAX as u128) as i32,
        };
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd of ours.
        let n = unsafe { libc::poll(&mut p, 1, timeout) };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return fail(errno_error(), WAIT_FAILED);
        }
        if n == 0 {
            return WAIT_TIMEOUT;
        }
        if manual {
            return WAIT_OBJECT_0;
        }
        let mut v = 0u64;
        // SAFETY: a non-blocking eventfd of ours.
        if unsafe { libc::read(fd, (&raw mut v).cast(), 8) } == 8 {
            return WAIT_OBJECT_0;
        }
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return WAIT_TIMEOUT;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn WaitForSingleObjectEx(h: HANDLE, ms: u32, _alertable: BOOL) -> u32 {
    WaitForSingleObject(h, ms)
}

/// `SetWaitableTimer`: no waitable timers here.
#[unsafe(no_mangle)]
pub extern "system" fn SetWaitableTimer(
    _timer: HANDLE,
    _due: *const i64,
    _period: i32,
    _routine: *const c_void,
    _arg: *const c_void,
    _resume: BOOL,
) -> BOOL {
    crate::unsupported!("SetWaitableTimer");
    fail(ERROR_NOT_SUPPORTED, FALSE)
}

// Waits on an address (`WaitOnAddress`, `WakeByAddressAll`,
// `WakeByAddressSingle`), on futexes. A wake bumps a word of a table of 64
// (picked by the address) and wakes its waiters; a wait reads that word
// before it compares the value, so a wake between the compare and the
// futex wait is not lost. Waiters of other addresses that share a word wake
// too, which `WaitOnAddress` allows (its callers look at the value again).

static WAKES: [std::sync::atomic::AtomicU32; 64] = [const { std::sync::atomic::AtomicU32::new(0) }; 64];

fn wake_word(at: *const c_void) -> &'static std::sync::atomic::AtomicU32 {
    let a = at as usize;
    &WAKES[(a >> 3 ^ a >> 9) % WAKES.len()]
}

fn futex_wake(word: &std::sync::atomic::AtomicU32, n: i32) {
    // SAFETY: a futex wake on a word of ours.
    unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG, n) };
}

/// Waits while the `size` bytes (1, 2, 4 or 8) at `at` equal those at
/// `compare`, until a wake for `at` or `ms` milliseconds: TRUE at once if
/// they differ or after a wake, FALSE (ERROR_TIMEOUT) at the timeout.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn WaitOnAddress(at: *const c_void, compare: *const c_void, size: usize, ms: u32) -> BOOL {
    use std::sync::atomic::Ordering;
    const ERROR_TIMEOUT: u32 = 1460;
    if at.is_null() || compare.is_null() || !matches!(size, 1 | 2 | 4 | 8) {
        return fail(crate::ERROR_INVALID_PARAMETER, FALSE);
    }
    let word = wake_word(at);
    let seen = word.load(Ordering::Acquire);
    // SAFETY: the caller's `size` bytes at each address.
    let same = (0..size).all(|i| unsafe {
        std::ptr::read_volatile(at.cast::<u8>().add(i)) == std::ptr::read_volatile(compare.cast::<u8>().add(i))
    });
    if !same {
        return TRUE;
    }
    let timeout = (ms != INFINITE).then(|| libc::timespec {
        tv_sec: i64::from(ms / 1000),
        tv_nsec: i64::from(ms % 1000) * 1_000_000,
    });
    // SAFETY: a futex wait on a word of ours, with a relative timeout.
    let r = unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
            seen,
            timeout.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec),
        )
    };
    if r != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ETIMEDOUT) {
        return fail(ERROR_TIMEOUT, FALSE);
    }
    TRUE
}

#[unsafe(no_mangle)]
pub extern "system" fn WakeByAddressAll(at: *const c_void) {
    let word = wake_word(at);
    word.fetch_add(1, std::sync::atomic::Ordering::Release);
    futex_wake(word, i32::MAX);
}

/// Wakes the waiters of the word `at` shares (all of them: one of another
/// address must not take the only wake).
#[unsafe(no_mangle)]
pub extern "system" fn WakeByAddressSingle(at: *const c_void) {
    WakeByAddressAll(at);
}

#[unsafe(no_mangle)]
pub extern "system" fn Sleep(ms: u32) {
    if ms == 0 {
        std::thread::yield_now();
    } else {
        std::thread::sleep(std::time::Duration::from_millis(u64::from(ms)));
    }
}
