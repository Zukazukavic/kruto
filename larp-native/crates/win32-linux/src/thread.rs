//! Threads of this process: ids, times, affinity, and the thread snapshot.

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Diagnostics::ToolHelp::THREADENTRY32;
use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;

use crate::handles::{self, Object};
use crate::{BOOL, ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, FALSE, HANDLE, TRUE, errno_error, fail};

#[unsafe(no_mangle)]
pub extern "system" fn GetCurrentProcess() -> HANDLE {
    handles::CURRENT_PROCESS as HANDLE
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCurrentThread() -> HANDLE {
    handles::CURRENT_THREAD as HANDLE
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCurrentProcessId() -> u32 {
    // SAFETY: a plain system call.
    unsafe { libc::getpid() as u32 }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCurrentThreadId() -> u32 {
    // SAFETY: a plain system call.
    unsafe { libc::gettid() as u32 }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCurrentProcessorNumber() -> u32 {
    // SAFETY: a plain query.
    unsafe { libc::sched_getcpu().max(0) as u32 }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetThreadId(h: HANDLE) -> u32 {
    handles::thread_id(h).map_or_else(|| fail(ERROR_INVALID_HANDLE, 0), |t| t as u32)
}

/// A handle to thread `tid` of this process (other processes' threads are
/// not opened).
#[unsafe(no_mangle)]
pub extern "system" fn OpenThread(_access: u32, _inherit: BOOL, tid: u32) -> HANDLE {
    if !std::path::Path::new(&format!("/proc/self/task/{tid}")).exists() {
        return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
    }
    handles::insert(Object::Thread { tid: tid as i32 })
}

/// The thread's name (its `comm`, which `pthread_setname_np` and Rust's
/// thread names set; at most 15 bytes), as a NUL-terminated UTF-16 string
/// for [`crate::memory::LocalFree`]. `E_INVALIDARG` for a handle that is no
/// thread of ours.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetThreadDescription(h: HANDLE, out: *mut *mut u16) -> i32 {
    if out.is_null() {
        return crate::E_INVALIDARG;
    }
    // SAFETY: the caller's out pointer.
    unsafe { *out = std::ptr::null_mut() };
    let Some(tid) = handles::thread_id(h) else {
        return crate::E_INVALIDARG;
    };
    let name = std::fs::read_to_string(format!("/proc/self/task/{tid}/comm")).unwrap_or_default();
    let wide: Vec<u16> = name.trim_end_matches('\n').encode_utf16().chain([0]).collect();
    // SAFETY: a plain allocation, filled below and freed by `LocalFree`.
    let text = unsafe { libc::malloc(wide.len() * 2) }.cast::<u16>();
    if text.is_null() {
        return crate::E_OUTOFMEMORY;
    }
    // SAFETY: `text` holds `wide.len()` units; the caller's out pointer.
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), text, wide.len());
        *out = text;
    }
    0
}

/// Fields of `/proc/self/task/<tid>/stat` after the command: utime (index
/// 11), stime (12), starttime (19).
fn task_stat(tid: i32) -> Option<Vec<u64>> {
    let text = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")).ok()?;
    let rest = &text[text.rfind(')')? + 2..];
    Some(rest.split_whitespace().map(|x| x.parse().unwrap_or(0)).collect())
}

/// The system's boot time, in seconds since the Unix epoch.
fn boot_time() -> u64 {
    let text = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    text.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok()).unwrap_or(0)
}

/// FILETIME of a start time in clock ticks since boot.
fn start_filetime(ticks: u64) -> u64 {
    let hz = crate::system::ticks_per_second();
    crate::filetime_of_unix(boot_time() + ticks / hz, (ticks % hz) * 1_000_000_000 / hz)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetThreadTimes(
    h: HANDLE,
    created: *mut FILETIME,
    exited: *mut FILETIME,
    kernel: *mut FILETIME,
    user: *mut FILETIME,
) -> BOOL {
    let Some(tid) = handles::thread_id(h) else {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    };
    let Some(s) = task_stat(tid) else {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    };
    let to = |t: u64| t * 10_000_000 / crate::system::ticks_per_second();
    // SAFETY: the caller's out pointers.
    unsafe {
        crate::put_filetime(created, start_filetime(s.get(19).copied().unwrap_or(0)));
        crate::put_filetime(exited, 0);
        crate::put_filetime(kernel, to(s.get(12).copied().unwrap_or(0)));
        crate::put_filetime(user, to(s.get(11).copied().unwrap_or(0)));
    }
    TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetProcessTimes(
    process: HANDLE,
    created: *mut FILETIME,
    exited: *mut FILETIME,
    kernel: *mut FILETIME,
    user: *mut FILETIME,
) -> BOOL {
    if !handles::is_current_process(process) {
        crate::unsupported!("GetProcessTimes of another process");
        return FALSE;
    }
    // SAFETY: plain data the call fills in.
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let tv = |t: libc::timeval| t.tv_sec as u64 * 10_000_000 + t.tv_usec as u64 * 10;
    // SAFETY: a plain system call.
    let start = task_stat(unsafe { libc::getpid() }).and_then(|s| s.get(19).copied()).unwrap_or(0);
    // SAFETY: the caller's out pointers.
    unsafe {
        crate::put_filetime(created, start_filetime(start));
        crate::put_filetime(exited, 0);
        crate::put_filetime(kernel, tv(u.ru_stime));
        crate::put_filetime(user, tv(u.ru_utime));
    }
    TRUE
}

fn affinity_of(tid: i32) -> Option<u64> {
    // SAFETY: plain data the call fills in.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: our set, its size.
    if unsafe { libc::sched_getaffinity(tid, size_of::<libc::cpu_set_t>(), &mut set) } != 0 {
        return None;
    }
    // SAFETY: reads of our set.
    Some((0..64).filter(|&i| unsafe { libc::CPU_ISSET(i, &set) }).fold(0u64, |m, i| m | 1 << i))
}

fn set_affinity(tid: i32, mask: u64) -> bool {
    // SAFETY: plain data.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    for i in 0..64 {
        if mask & 1 << i != 0 {
            // SAFETY: a write to our set.
            unsafe { libc::CPU_SET(i, &mut set) };
        }
    }
    // SAFETY: our set, its size.
    unsafe { libc::sched_setaffinity(tid, size_of::<libc::cpu_set_t>(), &set) == 0 }
}

/// All logical processors online, as a mask.
fn all_processors() -> u64 {
    let n = crate::system::processors();
    if n >= 64 { u64::MAX } else { (1u64 << n) - 1 }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetThreadGroupAffinity(h: HANDLE, out: *mut GROUP_AFFINITY) -> BOOL {
    let Some(tid) = handles::thread_id(h) else {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    };
    let Some(mask) = affinity_of(tid) else {
        return fail(errno_error(), FALSE);
    };
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    // SAFETY: the caller's out pointer.
    unsafe { *out = GROUP_AFFINITY { Mask: mask as usize, Group: 0, Reserved: [0; 3] } };
    TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetThreadGroupAffinity(h: HANDLE, new: *const GROUP_AFFINITY, previous: *mut GROUP_AFFINITY) -> BOOL {
    let Some(tid) = handles::thread_id(h) else {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    };
    // SAFETY: the caller's structure.
    let Some(new) = (unsafe { new.as_ref() }) else {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    };
    if new.Group != 0 {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    let old = affinity_of(tid);
    if !set_affinity(tid, new.Mask as u64) {
        return fail(errno_error(), FALSE);
    }
    if !previous.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *previous = GROUP_AFFINITY { Mask: old.unwrap_or(0) as usize, Group: 0, Reserved: [0; 3] } };
    }
    TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetThreadAffinityMask(h: HANDLE, mask: usize) -> usize {
    let Some(tid) = handles::thread_id(h) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    let old = affinity_of(tid).unwrap_or(0) as usize;
    if set_affinity(tid, mask as u64) { old } else { fail(errno_error(), 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetProcessAffinityMask(process: HANDLE, mask: *mut usize, system: *mut usize) -> BOOL {
    if !handles::is_current_process(process) {
        crate::unsupported!("GetProcessAffinityMask of another process");
        return FALSE;
    }
    let Some(m) = affinity_of(0) else {
        return fail(errno_error(), FALSE);
    };
    // SAFETY: the caller's out pointers.
    unsafe {
        if !mask.is_null() {
            *mask = m as usize;
        }
        if !system.is_null() {
            *system = all_processors() as usize;
        }
    }
    TRUE
}

/// `SetThreadSelectedCpuSets` as an affinity: Linux has no soft
/// preference, so the thread runs on the sets' processors only. No sets:
/// all processors.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetThreadSelectedCpuSets(h: HANDLE, ids: *const u32, count: u32) -> BOOL {
    let Some(tid) = handles::thread_id(h) else {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    };
    let mut mask = 0u64;
    for i in 0..count as usize {
        // SAFETY: the caller's `count` ids.
        let id = unsafe { *ids.add(i) };
        let cpu = id.wrapping_sub(crate::system::CPU_SET_BASE);
        if cpu >= 64 {
            return fail(ERROR_INVALID_PARAMETER, FALSE);
        }
        mask |= 1 << cpu;
    }
    if count == 0 {
        mask = all_processors();
    }
    if set_affinity(tid, mask) { TRUE } else { fail(errno_error(), FALSE) }
}

/// Says once that a thread's nice value was refused. A lower nice value (a
/// higher priority, and also the way back up from "below normal" to
/// "normal") needs `CAP_SYS_NICE` or an `RLIMIT_NICE` that allows it
/// (`ulimit -e`: the lowest value is 20 minus the limit). Without either,
/// every thread the layer asks to run above normal (the submitting thread,
/// the threads it shares its work with) runs at the value it was made with.
fn priority_refused(tid: i32, nice: i32, error: &std::io::Error) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain system calls into our own structure.
        let (now, limit) = unsafe {
            let mut limit: libc::rlimit = std::mem::zeroed();
            libc::getrlimit(libc::RLIMIT_NICE, &mut limit);
            (libc::getpriority(libc::PRIO_PROCESS, tid as u32), limit.rlim_cur)
        };
        let lowest = 20i64.saturating_sub(limit.min(40) as i64);
        tracing::warn!(
            "win32-linux: SetThreadPriority could not give thread {tid} the nice value {nice} ({error}); it stays at {now}. The \
             lowest value this process may set is {lowest} (RLIMIT_NICE {limit}, no CAP_SYS_NICE): threads asked to run above \
             normal run as they were made. A limits.d line `<user> - nice -11` or `ulimit -e 31` before the launch allows it \
             (said once)"
        );
    });
}

/// `SetThreadPriority` as the thread's nice value; raising it needs a
/// privilege an ordinary process lacks, and then the call fails
/// ([`priority_refused`] says so once).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetThreadPriority(h: HANDLE, priority: i32) -> BOOL {
    let Some(tid) = handles::thread_id(h) else {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    };
    let nice = match priority {
        15 => -10,
        2 => -5,
        1 => -2,
        0 => 0,
        -1 => 2,
        -2 => 5,
        -15 => 19,
        _ => return fail(ERROR_INVALID_PARAMETER, FALSE),
    };
    // SAFETY: a plain system call.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as u32, nice) } != 0 {
        let (code, error) = (errno_error(), std::io::Error::last_os_error());
        if matches!(error.raw_os_error(), Some(libc::EACCES | libc::EPERM)) {
            priority_refused(tid, nice, &error);
        }
        fail(code, FALSE)
    } else {
        TRUE
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateToolhelp32Snapshot(flags: u32, _process: u32) -> HANDLE {
    const TH32CS_SNAPTHREAD: u32 = 4;
    if flags & TH32CS_SNAPTHREAD == 0 {
        crate::unsupported!("CreateToolhelp32Snapshot of anything but threads");
        return -1isize as HANDLE;
    }
    // This process's threads only (callers filter by owner).
    let threads: Vec<u32> = std::fs::read_dir("/proc/self/task")
        .map(|d| d.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect())
        .unwrap_or_default();
    handles::insert(Object::Snapshot { threads, next: 0 })
}

unsafe fn thread_entry(h: HANDLE, out: *mut THREADENTRY32, restart: bool) -> BOOL {
    // SAFETY: the caller's sized structure.
    if out.is_null() || (unsafe { (*out).dwSize } as usize) < size_of::<THREADENTRY32>() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    let next = handles::with(h, |o| match o {
        Object::Snapshot { threads, next } => {
            if restart {
                *next = 0;
            }
            let t = threads.get(*next).copied();
            *next += 1;
            Some(t)
        }
        _ => None,
    });
    match next.flatten() {
        None => fail(ERROR_INVALID_HANDLE, FALSE),
        Some(None) => fail(ERROR_NO_MORE_FILES, FALSE),
        Some(Some(tid)) => {
            // SAFETY: as above.
            unsafe {
                let e = &mut *out;
                e.cntUsage = 0;
                e.th32ThreadID = tid;
                e.th32OwnerProcessID = libc::getpid() as u32;
                e.tpBasePri = 8;
                e.tpDeltaPri = 0;
                e.dwFlags = 0;
            }
            TRUE
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Thread32First(h: HANDLE, out: *mut THREADENTRY32) -> BOOL {
    // SAFETY: as `thread_entry`.
    unsafe { thread_entry(h, out, true) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Thread32Next(h: HANDLE, out: *mut THREADENTRY32) -> BOOL {
    // SAFETY: as `thread_entry`.
    unsafe { thread_entry(h, out, false) }
}

/// `SwitchToThread`.
#[unsafe(no_mangle)]
pub extern "system" fn SwitchToThread() -> BOOL {
    // SAFETY: a plain system call.
    unsafe { libc::sched_yield() };
    TRUE
}
