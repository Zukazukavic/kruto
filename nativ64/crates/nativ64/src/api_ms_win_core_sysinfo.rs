use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::api_ms_win_core_profile::monotonic_ns;

/// 100 ns intervals between 1601-01-01 and 1970-01-01.
const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;

/// The current UTC time as a FILETIME value (100 ns intervals since 1601).
fn filetime_now() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    UNIX_EPOCH_AS_FILETIME + ts.tv_sec as u64 * 10_000_000 + ts.tv_nsec as u64 / 100
}

/// Writes a FILETIME (two little-endian DWORDs, 4-byte aligned) through `out`.
unsafe fn store_filetime(out: *mut u32, t: u64) {
    out.write_unaligned(t as u32);
    out.add(1).write_unaligned((t >> 32) as u32);
}

/// Writes the current time as a SYSTEMTIME (eight little-endian WORDs), in UTC or local time.
unsafe fn store_systemtime(out: *mut u16, local: bool) {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts);
    let mut tm: libc::tm = std::mem::zeroed();
    if local {
        libc::localtime_r(&ts.tv_sec, &mut tm);
    } else {
        libc::gmtime_r(&ts.tv_sec, &mut tm);
    }
    let f = [
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_wday,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec.min(59),
        (ts.tv_nsec / 1_000_000) as i32,
    ];
    for (i, v) in f.iter().enumerate() {
        out.add(i).write_unaligned(*v as u16);
    }
}

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_INVALID_PARAMETER: u32 = 87;
/// `SYSTEM_LOGICAL_PROCESSOR_INFORMATION`: mask, relationship, 16 bytes of union.
const LPI_SIZE: usize = 32;
const RELATION_PROCESSOR_CORE: u32 = 0;
const RELATION_PROCESSOR_PACKAGE: u32 = 3;

/// The logical processors this process may run on, as a mask (at most 64: one processor group).
fn processor_mask() -> u64 {
    // SAFETY: a zeroed cpu_set_t is valid, and the call fills it.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut set) } == 0;
    let mut mask = 0u64;
    if ok {
        for i in 0..64 {
            // SAFETY: `i` is below CPU_SETSIZE.
            if unsafe { libc::CPU_ISSET(i, &set) } {
                mask |= 1 << i;
            }
        }
    }
    if mask == 0 {
        1
    } else {
        mask
    }
}

/// The console's title processors: 7 cores, of two logical processors each with SMT.
const CONSOLE_CORES: usize = 7;

/// `NATIV64_CONSOLE_CPUS=1`: `GetLogicalProcessorInformation` describes the console's title
/// processors (SMT as the title's config sets it, off when it says nothing) instead of one core
/// per host processor. `None`: off; `Some(smt)`: on (read once).
fn console_cpus() -> Option<bool> {
    // The config is found through the title's image (and read once): not before it is known.
    if crate::process::main_module().is_none() {
        return None;
    }
    static ON: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var("NATIV64_CONSOLE_CPUS").is_ok_and(|v| v.trim() == "1") {
            return None;
        }
        let smt = crate::xgame::title_config().smt_enabled.unwrap_or(false);
        Some(smt)
    })
}

/// The core masks of the console's layout over the host processors in `host`: the lowest
/// 7 (or 14 with SMT, two to a core) of them, fewer when the host has fewer.
fn console_cores(host: u64, smt: bool) -> Vec<u64> {
    let per_core = if smt { 2 } else { 1 };
    let bits: Vec<u32> = (0..64)
        .filter(|b| host >> b & 1 != 0)
        .take(CONSOLE_CORES * per_core)
        .collect();
    bits.chunks(per_core)
        .map(|c| c.iter().fold(0u64, |m, b| m | 1 << b))
        .collect()
}

/// The most host processors the title can be told about. It builds its all-processors mask
/// as `~(0xffffffff << n)` in 32 bits, which is 0 at n = 32.
const TITLE_CPU_MAX: usize = 31;

/// The count reported by default for a host with `host` usable processors: all but one,
/// which stays free for the desktop and the host's own threads, at most [`TITLE_CPU_MAX`].
/// A cap of 16 (the console's 14 to 16 hardware threads) cost about a fifth of the frame
/// rate at 1440p on a 32-thread host (runs DPezJv and CiEOlC, 25.6 vs 31.7 fps median).
fn default_cpu_limit(host: usize) -> usize {
    host.saturating_sub(1).clamp(1, TITLE_CPU_MAX)
}

/// `NATIV64_CPU_LIMIT=n` overrides [`default_cpu_limit`] (clamped to 1..=31; read once).
fn host_cpu_limit(host: usize) -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("NATIV64_CPU_LIMIT")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(default_cpu_limit(host), |n| n.clamp(1, TITLE_CPU_MAX))
    })
}

/// One single-processor core per host processor in `host`, the lowest `limit` of them.
fn host_cores(host: u64, limit: usize) -> Vec<u64> {
    (0..64)
        .filter(|b| host >> b & 1 != 0)
        .take(limit)
        .map(|b| 1u64 << b)
        .collect()
}

/// The cores reported: one per logical processor (no SMT siblings), at most
/// [`host_cpu_limit`], or the console's layout with `NATIV64_CONSOLE_CPUS=1`.
fn reported_cores() -> Vec<u64> {
    let mask = processor_mask();
    match console_cpus() {
        None => {
            let cores = host_cores(mask, host_cpu_limit(mask.count_ones() as usize));
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if mask.count_ones() as usize > cores.len()
                && !SAID.swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                eprintln!(
                    "nativ64: GetLogicalProcessorInformation reports {} of the host's {} \
                     processors (NATIV64_CPU_LIMIT changes it)",
                    cores.len(),
                    mask.count_ones()
                );
            }
            cores
        }
        Some(smt) => {
            let cores = console_cores(mask, smt);
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                eprintln!(
                    "nativ64: NATIV64_CONSOLE_CPUS=1: GetLogicalProcessorInformation reports the \
                     console's {} cores, SMT {} ({} logical processors), masks {:x?}",
                    cores.len(),
                    if smt { "on" } else { "off" },
                    cores.iter().map(|c| c.count_ones()).sum::<u32>(),
                    cores
                );
            }
            cores
        }
    }
}

/// One core entry per reported core (its SMT flag set when it has two logical processors),
/// then one package entry.
unsafe fn logical_processor_information(buffer: *mut u8, length: *mut u32) -> i32 {
    if length.is_null() {
        set_last_error(87);
        return 0;
    }
    let cores = reported_cores();
    let mask = cores.iter().fold(0u64, |m, c| m | c);
    let entries = cores.len() + 1;
    let need = entries * LPI_SIZE;
    if (length.read_unaligned() as usize) < need || buffer.is_null() {
        length.write_unaligned(need as u32);
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    let mut out = buffer;
    let mut put = |mask: u64, relation: u32| {
        std::ptr::write_bytes(out, 0, LPI_SIZE);
        (out as *mut u64).write_unaligned(mask);
        (out.add(8) as *mut u32).write_unaligned(relation);
        if relation == RELATION_PROCESSOR_CORE && mask.count_ones() > 1 {
            // The core's flags (in the union at +16): its processors share the core.
            out.add(16).write(1);
        }
        out = out.add(LPI_SIZE);
    };
    for &core in &cores {
        put(core, RELATION_PROCESSOR_CORE);
    }
    put(mask, RELATION_PROCESSOR_PACKAGE);
    length.write_unaligned(need as u32);
    1
}

win32! {
    module "api-ms-win-core-sysinfo" => "kernel32";
    Native fn GetLogicalProcessorInformation(buffer: *mut u8, length: *mut u32) -> i32 {
        logical_processor_information(buffer, length)
    }
    Native fn GetSystemTimeAsFileTime(out: *mut u32) {
        store_filetime(out, filetime_now());
    }
    // The clock already has nanosecond resolution, so the precise variant is the same.
    Native fn GetSystemTimePreciseAsFileTime(out: *mut u32) {
        store_filetime(out, filetime_now());
    }
    Native fn GetSystemTime(out: *mut u16) {
        store_systemtime(out, false);
    }
    Native fn GetLocalTime(out: *mut u16) {
        store_systemtime(out, true);
    }
    // MEMORYSTATUSEX (64 bytes): the host's RAM and swap; virtual space is the user half (128 TiB).
    Native fn GlobalMemoryStatusEx(out: *mut u8) -> i32 {
        if out.is_null() || (out as *const u32).read_unaligned() != 64 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let mut si: libc::sysinfo = std::mem::zeroed();
        libc::sysinfo(&mut si);
        let unit = si.mem_unit.max(1) as u64;
        let (total, avail) = (si.totalram as u64 * unit, si.freeram as u64 * unit);
        let (swap, swap_free) = (si.totalswap as u64 * unit, si.freeswap as u64 * unit);
        let virt = 0x7FFF_FFFE_FFFFu64;
        let load = (100 - (avail * 100).checked_div(total).unwrap_or(100)) as u32;
        let f = [total, avail, total + swap, avail + swap_free, virt, virt, 0];
        out.add(4).cast::<u32>().write_unaligned(load);
        for (i, v) in f.iter().enumerate() {
            out.add(8 + 8 * i).cast::<u64>().write_unaligned(*v);
        }
        1
    }
    Native fn GetTickCount() -> u32 {
        (monotonic_ns() / 1_000_000) as u32
    }
    Native fn GetTickCount64() -> u64 {
        monotonic_ns() / 1_000_000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_cores_never_reach_32() {
        for n in [1u32, 8, 16, 24, 32, 64] {
            let host = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
            let cores = host_cores(host, default_cpu_limit(n as usize));
            assert_eq!(cores.len(), (n as usize - 1).clamp(1, 31), "{n} host processors");
            assert!(cores.iter().all(|c| c.count_ones() == 1 && host & c == *c));
            // The title's mask over the reported count is never 0.
            assert_ne!(!(0xffff_ffffu32.checked_shl(cores.len() as u32).unwrap_or(0)), 0);
        }
        // A sparse affinity keeps the lowest allowed processors.
        assert_eq!(host_cores(0b1010_1010, 2), vec![0b10, 0b1000]);
        assert_eq!(host_cores(u64::MAX, 31).len(), 31);
    }

    #[test]
    fn global_memory_status() {
        let mut b = [0u8; 64];
        unsafe {
            assert_eq!(GlobalMemoryStatusEx(b.as_mut_ptr()), 0);
            assert_eq!(GlobalMemoryStatusEx(std::ptr::null_mut()), 0);
            b[0] = 64;
            assert_eq!(GlobalMemoryStatusEx(b.as_mut_ptr()), 1);
        }
        let total = u64::from_le_bytes(b[8..16].try_into().unwrap());
        let avail = u64::from_le_bytes(b[16..24].try_into().unwrap());
        assert!(total > 0 && avail <= total);
        assert!(b[4] <= 100);
    }

    #[test]
    fn systemtime_is_current_and_well_formed() {
        let mut utc = [0u16; 8];
        let mut local = [0u16; 8];
        unsafe {
            GetSystemTime(utc.as_mut_ptr());
            GetLocalTime(local.as_mut_ptr());
        }
        let year = 1970
            + std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                / 31_556_952;
        for t in [utc, local] {
            assert!((t[0] as u64).abs_diff(year) <= 1, "{t:?}");
            assert!((1..=12).contains(&t[1]) && t[2] <= 6 && (1..=31).contains(&t[3]));
            assert!(t[4] < 24 && t[5] < 60 && t[6] < 60 && t[7] < 1000);
        }
    }

    #[test]
    fn filetime_is_current_utc() {
        for f in [
            GetSystemTimeAsFileTime as unsafe extern "win64" fn(*mut u32),
            GetSystemTimePreciseAsFileTime,
        ] {
            let mut ft = [0u32; 2];
            unsafe { f(ft.as_mut_ptr()) };
            let v = ft[0] as u64 | (ft[1] as u64) << 32;
            let unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64
                / 100;
            let expect = UNIX_EPOCH_AS_FILETIME + unix;
            assert!(expect.abs_diff(v) < 10_000_000, "{v} vs {expect}");
        }
    }

    #[test]
    fn filetime_advances() {
        let mut a = [0u32; 2];
        let mut b = [0u32; 2];
        unsafe {
            GetSystemTimePreciseAsFileTime(a.as_mut_ptr());
            std::thread::sleep(std::time::Duration::from_millis(20));
            GetSystemTimePreciseAsFileTime(b.as_mut_ptr());
        }
        let (a, b) = (
            a[0] as u64 | (a[1] as u64) << 32,
            b[0] as u64 | (b[1] as u64) << 32,
        );
        assert!(b - a >= 150_000);
    }

    #[test]
    fn ticks() {
        unsafe {
            let a = GetTickCount64();
            std::thread::sleep(std::time::Duration::from_millis(30));
            let b = GetTickCount64();
            assert!(b - a >= 25);
            assert!(GetTickCount().abs_diff(b as u32) < 1000);
        }
    }

    #[test]
    fn the_console_layout_takes_the_lowest_host_processors() {
        assert_eq!(
            console_cores(u64::MAX, false),
            (0..7).map(|b| 1u64 << b).collect::<Vec<_>>()
        );
        let smt = console_cores(u64::MAX, true);
        assert_eq!(smt.len(), 7);
        assert_eq!(smt[0], 0b11);
        assert_eq!(smt[6], 0b11 << 12);
        // A host restricted to processors 8-15 and 24-31.
        let host = 0xff00_ff00u64;
        assert_eq!(console_cores(host, true)[4], 1 << 24 | 1 << 25);
        assert_eq!(console_cores(0b101, true), vec![0b101]);
        assert_eq!(console_cores(0b101, false), vec![0b1, 0b100]);
    }

    #[test]
    fn logical_processors() {
        unsafe {
            let mut len = 0u32;
            assert_eq!(
                GetLogicalProcessorInformation(std::ptr::null_mut(), &mut len),
                0
            );
            assert_eq!(crate::api_ms_win_core_errorhandling::GetLastError(), 122);
            assert!(len >= 64 && len.is_multiple_of(32));
            let mut buf = vec![0u8; len as usize];
            assert_eq!(
                GetLogicalProcessorInformation(buf.as_mut_ptr(), &mut len),
                1
            );
            let last = &buf[len as usize - 32..];
            assert_eq!(u32::from_le_bytes(last[8..12].try_into().unwrap()), 3);
            let all = u64::from_le_bytes(last[..8].try_into().unwrap());
            assert_eq!(all.count_ones() as usize, len as usize / 32 - 1);
            assert_eq!(
                GetLogicalProcessorInformation(buf.as_mut_ptr(), std::ptr::null_mut()),
                0
            );
        }
    }
}
