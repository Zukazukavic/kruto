//! What the system and the process are: processors, memory, clocks.

use std::ffi::c_void;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{MEMORYSTATUSEX, SYSTEM_CPU_SET_INFORMATION, SYSTEM_INFO};

use crate::{BOOL, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, FALSE, HANDLE, TRUE, fail, handles, put_filetime};

/// The kernel's clock ticks a second (`/proc` times are in them).
pub fn ticks_per_second() -> u64 {
    // SAFETY: a plain query.
    (unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).max(1) as u64
}

/// Logical processors online.
pub fn processors() -> usize {
    // SAFETY: a plain query.
    (unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }).max(1) as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetSystemInfo(out: *mut SYSTEM_INFO) {
    if out.is_null() {
        return;
    }
    let n = processors();
    // SAFETY: the caller's out pointer; all-zero is a valid SYSTEM_INFO.
    unsafe {
        let mut info: SYSTEM_INFO = std::mem::zeroed();
        info.Anonymous.Anonymous.wProcessorArchitecture = 9; // AMD64
        info.dwPageSize = crate::memory::PAGE as u32;
        info.lpMinimumApplicationAddress = 0x10000 as *mut c_void;
        info.lpMaximumApplicationAddress = crate::memory::MAX_ADDRESS as *mut c_void;
        info.dwActiveProcessorMask = if n >= 64 { usize::MAX } else { (1usize << n) - 1 };
        info.dwNumberOfProcessors = n as u32;
        info.dwProcessorType = 8664;
        info.dwAllocationGranularity = crate::memory::GRANULARITY as u32;
        info.wProcessorLevel = 6;
        *out = info;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetNativeSystemInfo(out: *mut SYSTEM_INFO) {
    // SAFETY: as `GetSystemInfo`.
    unsafe { GetSystemInfo(out) }
}

/// `/proc/meminfo`'s values, in bytes, by name.
fn meminfo() -> std::collections::HashMap<String, u64> {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            let kb: u64 = v.split_whitespace().next()?.parse().ok()?;
            Some((k.to_owned(), kb * 1024))
        })
        .collect()
}

/// `/proc/self/status`'s values in bytes (kB lines) by name.
fn status() -> std::collections::HashMap<String, u64> {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            let mut f = v.split_whitespace();
            let n: u64 = f.next()?.parse().ok()?;
            Some((k.to_owned(), if f.next() == Some("kB") { n * 1024 } else { n }))
        })
        .collect()
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GlobalMemoryStatusEx(out: *mut MEMORYSTATUSEX) -> BOOL {
    // SAFETY: the caller's sized structure.
    if out.is_null() || unsafe { (*out).dwLength } as usize != size_of::<MEMORYSTATUSEX>() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    let m = meminfo();
    let total = m.get("MemTotal").copied().unwrap_or(0);
    let avail = m.get("MemAvailable").copied().unwrap_or(0);
    let limit = m.get("CommitLimit").copied().unwrap_or(total);
    let committed = m.get("Committed_AS").copied().unwrap_or(0);
    // SAFETY: as above.
    unsafe {
        let o = &mut *out;
        o.dwMemoryLoad = (avail * 100).checked_div(total).map_or(0, |free| (100 - free) as u32);
        o.ullTotalPhys = total;
        o.ullAvailPhys = avail;
        o.ullTotalPageFile = limit.max(total);
        o.ullAvailPageFile = limit.max(total).saturating_sub(committed);
        o.ullTotalVirtual = crate::memory::MAX_ADDRESS as u64 + 1 - 0x10000;
        o.ullAvailVirtual = o.ullTotalVirtual;
        o.ullAvailExtendedVirtual = 0;
    }
    TRUE
}

/// `K32GetProcessMemoryInfo`: the working set is the resident set, the
/// "page file usage" (private commit) the private data mapped (`VmData`).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn K32GetProcessMemoryInfo(process: HANDLE, out: *mut PROCESS_MEMORY_COUNTERS, cb: u32) -> BOOL {
    if !handles::is_current_process(process) {
        crate::unsupported!("K32GetProcessMemoryInfo of another process");
        return FALSE;
    }
    if out.is_null() || (cb as usize) < size_of::<PROCESS_MEMORY_COUNTERS>() {
        return fail(ERROR_INSUFFICIENT_BUFFER, FALSE);
    }
    let s = status();
    // SAFETY: plain data the call fills in.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let v = |k: &str| s.get(k).copied().unwrap_or(0) as usize;
    // SAFETY: the caller's structure of `cb` bytes.
    unsafe {
        let o = &mut *out;
        o.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        o.PageFaultCount = (usage.ru_minflt + usage.ru_majflt) as u32;
        o.PeakWorkingSetSize = v("VmHWM");
        o.WorkingSetSize = v("VmRSS");
        o.QuotaPeakPagedPoolUsage = 0;
        o.QuotaPagedPoolUsage = 0;
        o.QuotaPeakNonPagedPoolUsage = 0;
        o.QuotaNonPagedPoolUsage = 0;
        o.PagefileUsage = v("VmData");
        o.PeakPagefileUsage = v("VmPeak").max(v("VmData"));
        // PROCESS_MEMORY_COUNTERS_EX: PrivateUsage after the base fields.
        if cb as usize >= size_of::<PROCESS_MEMORY_COUNTERS>() + size_of::<usize>() {
            o.cb = (size_of::<PROCESS_MEMORY_COUNTERS>() + size_of::<usize>()) as u32;
            *(out.add(1) as *mut usize) = v("VmData");
        }
    }
    TRUE
}

/// `K32GetPerformanceInfo` from `/proc/meminfo`, `/proc/loadavg` and the
/// process's descriptors.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn K32GetPerformanceInfo(out: *mut PERFORMANCE_INFORMATION, cb: u32) -> BOOL {
    if out.is_null() || (cb as usize) < size_of::<PERFORMANCE_INFORMATION>() {
        return fail(ERROR_INSUFFICIENT_BUFFER, FALSE);
    }
    let m = meminfo();
    let page = crate::memory::PAGE as u64;
    let p = |k: &str| (m.get(k).copied().unwrap_or(0) / page) as usize;
    let handles = std::fs::read_dir("/proc/self/fd").map(|d| d.count()).unwrap_or(0) as u32;
    let threads = std::fs::read_dir("/proc/self/task").map(|d| d.count()).unwrap_or(0) as u32;
    let processes = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|l| l.split_whitespace().nth(3)?.split_once('/')?.1.parse::<u32>().ok())
        .unwrap_or(0);
    // SAFETY: the caller's sized structure.
    unsafe {
        let o = &mut *out;
        o.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
        o.CommitTotal = p("Committed_AS");
        o.CommitLimit = p("CommitLimit");
        o.CommitPeak = p("Committed_AS");
        o.PhysicalTotal = p("MemTotal");
        o.PhysicalAvailable = p("MemAvailable");
        o.SystemCache = p("Cached");
        o.KernelTotal = p("Slab") + p("KernelStack") + p("PageTables");
        o.KernelPaged = p("SReclaimable");
        o.KernelNonpaged = p("SUnreclaim");
        o.PageSize = page as usize;
        o.HandleCount = handles;
        o.ProcessCount = processes;
        o.ThreadCount = threads;
    }
    TRUE
}

/// The performance counter: 100 ns units of the monotonic clock (10 MHz,
/// what Windows reports on current machines).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn QueryPerformanceCounter(out: *mut i64) -> BOOL {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a plain query; the caller's out pointer.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t);
        if !out.is_null() {
            *out = t.tv_sec * 10_000_000 + t.tv_nsec / 100;
        }
    }
    TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn QueryPerformanceFrequency(out: *mut i64) -> BOOL {
    if !out.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *out = 10_000_000 };
    }
    TRUE
}

#[unsafe(no_mangle)]
pub extern "system" fn GetTickCount64() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a plain query.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000
}

/// `GetSystemTimes` from `/proc/stat`: idle, kernel (with idle, as
/// Windows counts it) and user time of all processors.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetSystemTimes(idle: *mut FILETIME, kernel: *mut FILETIME, user: *mut FILETIME) -> BOOL {
    let text = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let Some(line) = text.lines().find(|l| l.starts_with("cpu ")) else {
        return fail(crate::ERROR_INVALID_FUNCTION, FALSE);
    };
    let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    let get = |i: usize| v.get(i).copied().unwrap_or(0);
    let to = |t: u64| t * 10_000_000 / ticks_per_second();
    let (u, nice, sys, id, iowait, irq, softirq) = (get(0), get(1), get(2), get(3), get(4), get(5), get(6));
    // SAFETY: the caller's out pointers.
    unsafe {
        put_filetime(idle, to(id + iowait));
        put_filetime(kernel, to(sys + irq + softirq + id + iowait));
        put_filetime(user, to(u + nice));
    }
    TRUE
}

/// The efficiency class of each logical processor: on a hybrid Intel
/// processor 0 for the efficient cores and 1 for the others; 0 for all
/// where the cores are alike.
fn efficiency_classes(n: usize) -> Vec<u8> {
    let mut classes = vec![0u8; n];
    let list = |path: &str| -> Vec<usize> {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.trim()
            .split(',')
            .filter(|s| !s.is_empty())
            .flat_map(|r| match r.split_once('-') {
                Some((a, b)) => (a.parse().unwrap_or(0)..=b.parse().unwrap_or(0)).collect::<Vec<_>>(),
                None => r.parse().map(|x| vec![x]).unwrap_or_default(),
            })
            .collect()
    };
    let big = list("/sys/devices/cpu_core/cpus");
    if !big.is_empty() && !list("/sys/devices/cpu_atom/cpus").is_empty() {
        for c in big {
            if c < n {
                classes[c] = 1;
            }
        }
    }
    classes
}

/// The id of logical processor `i`'s CPU set, as Windows numbers them.
pub const CPU_SET_BASE: u32 = 0x100;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetSystemCpuSetInformation(
    out: *mut SYSTEM_CPU_SET_INFORMATION,
    len: u32,
    returned: *mut u32,
    _process: HANDLE,
    _flags: u32,
) -> BOOL {
    let n = processors().min(64);
    let record = size_of::<SYSTEM_CPU_SET_INFORMATION>();
    let need = (n * record) as u32;
    if !returned.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *returned = need };
    }
    if out.is_null() || len < need {
        return fail(ERROR_INSUFFICIENT_BUFFER, FALSE);
    }
    let classes = efficiency_classes(n);
    for (i, &class) in classes.iter().enumerate() {
        // SAFETY: room for `n` records, checked above.
        unsafe {
            let mut r: SYSTEM_CPU_SET_INFORMATION = std::mem::zeroed();
            r.Size = record as u32;
            r.Type = 0; // CpuSetInformation
            let s = &mut r.Anonymous.CpuSet;
            s.Id = CPU_SET_BASE + i as u32;
            s.Group = 0;
            s.LogicalProcessorIndex = i as u8;
            s.CoreIndex = i as u8;
            s.EfficiencyClass = class;
            *out.add(i) = r;
        }
    }
    TRUE
}

/// Windows trims the process's working set; Linux has no such call for a
/// process's own pages: nothing is done (a measurement test calls it).
#[unsafe(no_mangle)]
pub extern "system" fn K32EmptyWorkingSet(_process: HANDLE) -> BOOL {
    TRUE
}
