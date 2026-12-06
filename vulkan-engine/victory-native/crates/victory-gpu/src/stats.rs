//! The machine's load, looked at once a second on a thread of its own, for
//! the run's panel (`VICTORY_PANEL=1`, `host/panel.rs`, which on Linux
//! shows the card's load where Windows has the frame generation line) and a
//! log line every five seconds: how busy the
//! processors and the card are and how much memory is left, so that whoever
//! watches the picture sees which of them holds the frame.
//!
//! - Processors: the share of all logical processors that was busy, system
//!   wide (`GetSystemTimes`); the processor time of this process, in
//!   processors (`GetProcessTimes`: 5.2 means it kept 5.2 of them busy);
//!   and its busiest thread, in per cent of one processor
//!   (`GetThreadTimes`). A thread near 100 % with the card far from it is a
//!   frame held by that thread.
//! - The card: Windows' own counters (`\GPU Engine(*)\Utilization
//!   Percentage`, the ones the Task Manager shows), which name the process
//!   and the engine of every figure. For the whole card and for this
//!   process: the busiest engine's sum, as the Task Manager does it. They
//!   work for every maker of cards and load no library of the maker's.
//!   On Linux there are no such counters: NVIDIA's management library
//!   (NVML, the one `nvidia-smi` reads), loaded at run time, gives the
//!   card's figures and, where the driver keeps them, this process's. On
//!   another maker's card, or without the library, they are not known.
//! - Memory: this process's committed bytes and the PC's free physical
//!   memory. (The card's memory is asked of the host by the panel itself.)
//!
//! Nothing here touches the title or the card. On Linux the thread starts
//! with the host device (`VICTORY_STATS=0`: not, and the panel shows no card
//! load); nothing starts it on Windows (the VIctory-NVIDIA base dropped the
//! old corner box that did).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// One look.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Stats {
    /// Per cent of all logical processors busy, system wide.
    pub(crate) cpu_all: f32,
    /// This process's processor time, in processors.
    pub(crate) cores: f32,
    /// This process's busiest thread, in per cent of one processor.
    pub(crate) top_thread: f32,
    /// The card's busiest engine, per cent, all processes; none if the
    /// system's counters did not answer.
    pub(crate) gpu_all: Option<f32>,
    /// The same for this process alone (none also where the driver keeps
    /// no figures by process).
    pub(crate) gpu_ours: Option<f32>,
    /// This process's committed memory, MB.
    pub(crate) ram_ours_mb: u32,
    /// The PC's free physical memory, MB.
    pub(crate) ram_free_mb: u32,
}

/// The last look, and its number (1 for the first).
static NOW: Mutex<(u64, Option<Stats>)> = Mutex::new((0, None));

/// The last look and its number; none before the first.
pub(crate) fn now() -> Option<(u64, Stats)> {
    let now = NOW.lock().unwrap_or_else(|e| e.into_inner());
    now.1.map(|s| (now.0, s))
}

/// Starts the looks, once.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("VICTORY_STATS").is_some_and(|v| v == "0") {
            return;
        }
        let spawned = std::thread::Builder::new().name("victory-stats".into()).spawn(run);
        if let Err(e) = spawned {
            tracing::warn!(%e, "the load figures of the panel have no thread: the panel shows no card load");
        }
    });
}

/// A 100 ns count from the two halves Windows gives.
fn ticks(t: &windows_sys::Win32::Foundation::FILETIME) -> u64 {
    u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
}

/// System wide: (idle, busy and idle together), in 100 ns of processor time.
fn system_times() -> Option<(u64, u64)> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: three structures the call fills.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    // The kernel's time has the idle time in it.
    Some((ticks(&idle), ticks(&kernel) + ticks(&user)))
}

/// This process's processor time, in 100 ns.
fn process_time() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut t = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: our own process and four structures the call fills.
    if unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) } == 0 {
        return 0;
    }
    ticks(&t[2]) + ticks(&t[3])
}

/// The processor time of each thread of this process, in 100 ns, by thread
/// id. (The snapshot lists every thread of the system: a few thousand
/// entries, about a millisecond.)
fn thread_times() -> HashMap<u32, u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    let mut out = HashMap::new();
    // SAFETY: a snapshot handle of our own, closed below; sized structures
    // the calls fill; thread handles opened and closed here.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return out;
        }
        let pid = GetCurrentProcessId();
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    let mut t = [FILETIME::default(); 4];
                    let [created, exited, kernel, user] = &mut t;
                    if GetThreadTimes(thread, created, exited, kernel, user) != 0 {
                        out.insert(entry.th32ThreadID, ticks(&t[2]) + ticks(&t[3]));
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    out
}

/// This process's committed memory and the PC's free physical memory, MB.
fn memory() -> (u32, u32) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: our own process and sized structures.
    unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb);
        GlobalMemoryStatusEx(&mut m);
    }
    ((c.PagefileUsage >> 20) as u32, (m.ullAvailPhys >> 20) as u32)
}

/// One look at the card: each kind of engine and its per cent, for all
/// programs and for this process (none where the driver does not say).
#[derive(Debug, Default, PartialEq)]
struct Card {
    all: Vec<(String, f64)>,
    ours: Option<Vec<(String, f64)>>,
}

/// The busiest kind of engine's per cent, 100 at most.
fn top(kinds: &[(String, f64)]) -> f32 {
    kinds.iter().map(|k| k.1).fold(0.0, f64::max).min(100.0) as f32
}

/// Windows' counters of the card's engines: one figure for each process
/// and engine.
#[cfg(not(victory_linux_d3d12))]
struct Engines {
    query: windows_sys::Win32::System::Performance::PDH_HQUERY,
    counter: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    /// The answer's memory, kept from look to look (8-byte units: the
    /// items hold pointers and doubles).
    buffer: Vec<u64>,
}

/// One figure of [`Engines`]: the process, the engine's kind ("3D", "Copy",
/// "Compute_0", ...) and its per cent. (On Linux this and the two functions
/// after it serve only the tests.)
#[derive(Debug, PartialEq)]
#[cfg_attr(victory_linux_d3d12, allow(dead_code))]
struct Engine {
    pid: u32,
    kind: String,
    percent: f64,
}

/// What an instance name of the counters says: the process and the kind of
/// engine ("pid_1234_luid_0x0_0x1_phys_0_eng_3_engtype_3D").
#[cfg_attr(victory_linux_d3d12, allow(dead_code))]
fn parse_instance(name: &str) -> Option<(u32, &str)> {
    let rest = name.strip_prefix("pid_")?;
    let pid = rest.split('_').next()?.parse().ok()?;
    let kind = name.split("engtype_").nth(1)?;
    Some((pid, kind))
}

/// Every kind of engine's figures summed (the busiest kind is the card's
/// load, as the Task Manager has it). For the whole card (`pid` none) or
/// one process.
#[cfg_attr(victory_linux_d3d12, allow(dead_code))]
fn by_kind(engines: &[Engine], pid: Option<u32>) -> Vec<(String, f64)> {
    let mut by_kind: HashMap<&str, f64> = HashMap::new();
    for e in engines.iter().filter(|e| pid.is_none_or(|p| p == e.pid)) {
        *by_kind.entry(e.kind.as_str()).or_default() += e.percent;
    }
    by_kind.into_iter().map(|(k, p)| (k.to_owned(), p)).collect()
}

#[cfg(not(victory_linux_d3d12))]
impl Engines {
    fn open() -> Result<Engines, String> {
        use windows_sys::Win32::System::Performance::{PdhAddEnglishCounterW, PdhCollectQueryData, PdhOpenQueryW};
        let path: Vec<u16> = "\\GPU Engine(*)\\Utilization Percentage".encode_utf16().chain(std::iter::once(0)).collect();
        let (mut query, mut counter) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: plain calls with a terminated string and places for the
        // two handles, kept for the life of the process.
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0
                || PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0
            {
                return Err("the system's counters of the card's engines did not open".to_owned());
            }
            // The first collection has nothing to compare with: a figure
            // comes from the second on.
            PdhCollectQueryData(query);
        }
        Ok(Engines { query, counter, buffer: Vec::new() })
    }

    /// The card since the last call, for all programs and for process
    /// `pid`.
    fn look(&mut self, pid: u32) -> Option<Card> {
        let engines = self.engines()?;
        Some(Card { all: by_kind(&engines, None), ours: Some(by_kind(&engines, Some(pid))) })
    }

    /// The figures since the last call.
    fn engines(&mut self) -> Option<Vec<Engine>> {
        use windows_sys::Win32::System::Performance::{
            PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        };
        // SAFETY: our own handles; the buffer is as long as the size given,
        // and the items and the names they point at lie inside it until the
        // next call.
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let (mut bytes, mut count) = (0u32, 0u32);
            let status = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, std::ptr::null_mut());
            if status != PDH_MORE_DATA || bytes == 0 {
                return None;
            }
            // Instances come and go between the two calls: some room over.
            bytes += 16 << 10;
            self.buffer.resize((bytes as usize).div_ceil(8), 0);
            let items = self.buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, items) != 0 {
                return None;
            }
            let mut out = Vec::with_capacity(count as usize);
            for item in std::slice::from_raw_parts(items, count as usize) {
                if item.szName.is_null() || item.FmtValue.CStatus != 0 {
                    continue;
                }
                let len = (0..512).take_while(|&i| *item.szName.add(i) != 0).count();
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, len));
                if let Some((pid, kind)) = parse_instance(&name) {
                    out.push(Engine { pid, kind: kind.to_owned(), percent: item.FmtValue.Anonymous.doubleValue });
                }
            }
            Some(out)
        }
    }
}

#[cfg(victory_linux_d3d12)]
use nvml::Engines;

/// The card's figures on Linux, from NVIDIA's management library (NVML):
/// the share of time the card ran shader work (graphics or compute) and its
/// video engines, and the same by process where the driver keeps it. The
/// library is opened at run time through the Win32 shim's `LoadLibraryA`
/// (dlopen), so nothing links against it; a machine without it runs as
/// before, with the card's figures not known.
#[cfg(victory_linux_d3d12)]
mod nvml {
    use std::ffi::{CStr, c_char, c_void};

    use super::Card;

    type Device = *mut c_void;

    const SUCCESS: u32 = 0;
    const NOT_FOUND: u32 = 6;
    const INSUFFICIENT_SIZE: u32 = 7;

    /// NVML's main figure, in a word the log can show beside Windows'
    /// "VideoEncode" and "VideoDecode".
    const SHADERS: &str = "graphics and compute";

    /// One process's figures, as `nvmlDeviceGetProcessUtilization` gives
    /// them (`nvmlProcessUtilizationSample_t`), per cent.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub(super) struct Sample {
        pid: u32,
        /// When, in microseconds since 1970.
        time: u64,
        sm: u32,
        /// The memory controller's share: not an engine, not shown.
        #[allow(dead_code)]
        memory: u32,
        encoder: u32,
        decoder: u32,
    }

    /// Process `pid`'s kinds of engine at work in its newest sample; none
    /// if it has no sample (NVML leaves out the processes that were idle).
    fn ours_in(samples: &[Sample], pid: u32) -> Vec<(String, f64)> {
        let Some(s) = samples.iter().filter(|s| s.pid == pid).max_by_key(|s| s.time) else { return Vec::new() };
        [(SHADERS, s.sm), ("VideoEncode", s.encoder), ("VideoDecode", s.decoder)]
            .into_iter()
            .filter(|k| k.1 > 0)
            .map(|(k, p)| (k.to_owned(), f64::from(p)))
            .collect()
    }

    /// Which of NVML's cards, by name, the picture is drawn on: the one
    /// whose name holds `wanted` (vkd3d-proton's `VKD3D_FILTER_DEVICE_NAME`,
    /// which it matches the same way), or else the only one.
    fn pick(names: &[String], wanted: Option<&str>) -> Result<usize, String> {
        let fits: Vec<usize> = (0..names.len()).filter(|&i| wanted.is_none_or(|w| names[i].contains(w))).collect();
        match (fits.as_slice(), wanted) {
            ([i], _) => Ok(*i),
            ([], Some(w)) => Err(format!("no NVIDIA card's name holds {w:?} (VKD3D_FILTER_DEVICE_NAME); NVML has {names:?}")),
            ([], None) => Err("NVML has no card".to_owned()),
            (_, Some(w)) => Err(format!("several NVIDIA cards' names hold {w:?} ({names:?}); which one draws is not known")),
            (_, None) => Err(format!(
                "NVML has several cards ({names:?}) and VKD3D_FILTER_DEVICE_NAME does not say which one draws"
            )),
        }
    }

    pub(super) struct Engines {
        device: Device,
        utilization: unsafe extern "C" fn(Device, *mut [u32; 2]) -> u32,
        encoder: unsafe extern "C" fn(Device, *mut u32, *mut u32) -> u32,
        decoder: unsafe extern "C" fn(Device, *mut u32, *mut u32) -> u32,
        processes: unsafe extern "C" fn(Device, *mut Sample, *mut u32, u64) -> u32,
        error_string: Option<unsafe extern "C" fn(u32) -> *const c_char>,
        /// The newest sample's time seen: the next look asks for later ones.
        seen: u64,
        /// Room for the samples, kept from look to look.
        samples: Vec<Sample>,
        /// The calls whose failure the log has been told of.
        told: Vec<&'static str>,
    }

    /// NVML's words for `status`.
    fn describe(error_string: Option<unsafe extern "C" fn(u32) -> *const c_char>, status: u32) -> String {
        // SAFETY: NVML's own call; it answers with a static string.
        let text = error_string.map(|f| unsafe { f(status) }).filter(|p| !p.is_null());
        // SAFETY: a NUL-terminated static string of the library's.
        text.map_or_else(|| format!("error {status}"), |p| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }

    /// The library's function `name`, as the function type `F` (which
    /// must be the C prototype NVML declares for it).
    unsafe fn symbol<F: Copy>(library: windows_sys::Win32::Foundation::HMODULE, name: &CStr) -> Result<F, String> {
        // SAFETY: our library handle and a NUL-terminated name.
        let f = unsafe { windows_sys::Win32::System::LibraryLoader::GetProcAddress(library, name.as_ptr().cast()) };
        match f {
            // SAFETY: a function pointer as another function pointer type,
            // the one the caller vouches for.
            Some(f) => Ok(unsafe { std::mem::transmute_copy::<unsafe extern "system" fn() -> isize, F>(&f) }),
            None => Err(format!("NVIDIA's management library has no {}", name.to_string_lossy())),
        }
    }

    impl Engines {
        pub(super) fn open() -> Result<Engines, String> {
            // SAFETY: NVML's calls with the prototypes of its header
            // (nvml.h), places they fill and a name buffer of the size
            // given.
            unsafe {
                let library = windows_sys::Win32::System::LibraryLoader::LoadLibraryA(c"libnvidia-ml.so.1".as_ptr().cast());
                if library.is_null() {
                    return Err("NVIDIA's management library (libnvidia-ml.so.1) did not load".to_owned());
                }
                let error_string = symbol::<unsafe extern "C" fn(u32) -> *const c_char>(library, c"nvmlErrorString").ok();
                let failed = |what: &str, status: u32| format!("NVML's {what} failed ({})", describe(error_string, status));
                let init = symbol::<unsafe extern "C" fn() -> u32>(library, c"nvmlInit_v2")?;
                let status = init();
                if status != SUCCESS {
                    return Err(failed("nvmlInit_v2", status));
                }
                let get_count = symbol::<unsafe extern "C" fn(*mut u32) -> u32>(library, c"nvmlDeviceGetCount_v2")?;
                let by_index = symbol::<unsafe extern "C" fn(u32, *mut Device) -> u32>(library, c"nvmlDeviceGetHandleByIndex_v2")?;
                let get_name = symbol::<unsafe extern "C" fn(Device, *mut c_char, u32) -> u32>(library, c"nvmlDeviceGetName")?;
                let mut count = 0;
                let status = get_count(&mut count);
                if status != SUCCESS {
                    return Err(failed("nvmlDeviceGetCount_v2", status));
                }
                let (mut devices, mut names) = (Vec::new(), Vec::new());
                for i in 0..count {
                    let mut device = std::ptr::null_mut();
                    let mut name = [0 as c_char; 96];
                    // A card that does not answer still counts, so that it
                    // is not mistaken for the only one.
                    let named = by_index(i, &mut device) == SUCCESS && get_name(device, name.as_mut_ptr(), 96) == SUCCESS;
                    devices.push(device);
                    names.push(if named { CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned() } else { format!("card {i}, not named") });
                }
                let wanted = std::env::var("VKD3D_FILTER_DEVICE_NAME").ok().filter(|w| !w.is_empty());
                let i = pick(&names, wanted.as_deref())?;
                tracing::info!("the card's load figures come from NVML, its card {i} ({})", names[i]);
                Ok(Engines {
                    device: devices[i],
                    utilization: symbol(library, c"nvmlDeviceGetUtilizationRates")?,
                    encoder: symbol(library, c"nvmlDeviceGetEncoderUtilization")?,
                    decoder: symbol(library, c"nvmlDeviceGetDecoderUtilization")?,
                    processes: symbol(library, c"nvmlDeviceGetProcessUtilization")?,
                    error_string,
                    seen: 0,
                    samples: vec![Sample::default(); 64],
                    told: Vec::new(),
                })
            }
        }

        /// The card now (NVML's figures cover its last sampling period,
        /// up to a second), for all programs and for process `pid`.
        pub(super) fn look(&mut self, pid: u32) -> Option<Card> {
            let mut rates = [0u32; 2];
            let (mut encoder, mut decoder, mut period) = (0u32, 0u32, 0u32);
            // SAFETY: our device and places for the figures.
            let (status, encoder_known, decoder_known) = unsafe {
                (
                    (self.utilization)(self.device, &mut rates),
                    (self.encoder)(self.device, &mut encoder, &mut period) == SUCCESS,
                    (self.decoder)(self.device, &mut decoder, &mut period) == SUCCESS,
                )
            };
            if status != SUCCESS {
                self.tell("nvmlDeviceGetUtilizationRates", status);
                return None;
            }
            // The second rate is the memory's controller, not an engine.
            let mut all = vec![(SHADERS.to_owned(), f64::from(rates[0]))];
            if encoder_known {
                all.push(("VideoEncode".to_owned(), f64::from(encoder)));
            }
            if decoder_known {
                all.push(("VideoDecode".to_owned(), f64::from(decoder)));
            }
            Some(Card { all, ours: self.ours(pid) })
        }

        /// Process `pid`'s figures since the last look.
        fn ours(&mut self, pid: u32) -> Option<Vec<(String, f64)>> {
            let mut status = INSUFFICIENT_SIZE;
            for _ in 0..3 {
                let mut count = self.samples.len() as u32;
                // SAFETY: our device and room for `count` samples.
                status = unsafe { (self.processes)(self.device, self.samples.as_mut_ptr(), &mut count, self.seen) };
                match status {
                    SUCCESS => {
                        let samples = &self.samples[..(count as usize).min(self.samples.len())];
                        self.seen = samples.iter().map(|s| s.time).fold(self.seen, u64::max);
                        return Some(ours_in(samples, pid));
                    }
                    // No process was at work since the last look.
                    NOT_FOUND => return Some(Vec::new()),
                    // More processes than room: as many as it says, and
                    // some over.
                    INSUFFICIENT_SIZE => self.samples.resize(count as usize + 16, Sample::default()),
                    _ => break,
                }
            }
            self.tell("nvmlDeviceGetProcessUtilization", status);
            None
        }

        /// Says in the log, once for each call, why a figure is not known.
        fn tell(&mut self, what: &'static str, status: u32) {
            if !self.told.contains(&what) {
                self.told.push(what);
                tracing::info!(
                    "NVML's {what} failed ({}): its figures show as not known while it fails (said once)",
                    describe(self.error_string, status)
                );
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_card_is_the_one_the_filter_names_or_the_only_one() {
            let one = ["NVIDIA GeForce RTX 5090".to_owned()];
            assert_eq!(pick(&one, Some("RTX 5090")), Ok(0));
            assert_eq!(pick(&one, None), Ok(0));
            assert!(pick(&one, Some("RTX 4090")).is_err());
            assert!(pick(&[], None).is_err());
            let two = ["NVIDIA GeForce RTX 5090".to_owned(), "NVIDIA RTX A2000".to_owned()];
            assert_eq!(pick(&two, Some("A2000")), Ok(1));
            assert!(pick(&two, None).is_err());
            assert!(pick(&two, Some("NVIDIA")).is_err());
            // A card that gave no name is not taken for a match.
            assert!(pick(&["card 0, not named".to_owned(), "NVIDIA GeForce RTX 5090".to_owned()], None).is_err());
        }

        #[test]
        fn this_process_is_its_newest_sample() {
            let s = |pid, time, sm, encoder| Sample { pid, time, sm, encoder, ..Default::default() };
            let samples = [s(7, 10, 90, 0), s(8, 30, 50, 0), s(7, 20, 40, 5), s(9, 40, 99, 0)];
            assert_eq!(ours_in(&samples, 7), vec![(SHADERS.to_owned(), 40.0), ("VideoEncode".to_owned(), 5.0)]);
            // No sample: it was idle.
            assert_eq!(ours_in(&samples, 1), Vec::new());
            // The layout NVML writes.
            assert_eq!(size_of::<Sample>(), 32);
        }

        /// The live figures of this machine's card, a look a second for
        /// three seconds: `cargo --config linux-native.toml test -p
        /// victory-gpu nvml_answers -- --ignored --nocapture`. The process
        /// shown is this one (idle on the card), or `VICTORY_NVML_PID`.
        #[test]
        #[ignore = "needs an NVIDIA card and its driver"]
        fn nvml_answers() {
            let mut engines = Engines::open().expect("NVML opens");
            let pid = std::env::var("VICTORY_NVML_PID").ok().and_then(|p| p.parse().ok()).unwrap_or(std::process::id());
            for _ in 0..3 {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let card = engines.look(pid).expect("NVML answers");
                println!("all programs: {:?}; process {pid}: {:?}", card.all, card.ours);
                assert!(card.all.iter().all(|k| (0.0..=100.0).contains(&k.1)));
            }
        }
    }
}

/// The thread: a look a second, for as long as the process runs.
fn run() {
    let mut engines = match Engines::open() {
        Ok(engines) => Some(engines),
        Err(why) => {
            tracing::info!("{why}: the panel shows no card load");
            None
        }
    };
    let processors = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    // SAFETY: a plain call.
    let pid = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
    let mut last = (Instant::now(), system_times(), process_time(), thread_times());
    let mut looks = 0u64;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let now = (Instant::now(), system_times(), process_time(), thread_times());
        // 100 ns of wall time since the last look.
        let wall = (now.0 - last.0).as_secs_f64() * 1e7;
        if wall <= 0.0 {
            continue;
        }
        let cpu_all = match (last.1, now.1) {
            (Some((idle0, all0)), Some((idle1, all1))) if all1 > all0 => {
                100.0 * (1.0 - (idle1.saturating_sub(idle0)) as f64 / (all1 - all0) as f64)
            }
            _ => 0.0,
        };
        let cores = now.2.saturating_sub(last.2) as f64 / wall;
        let top_thread = now
            .3
            .iter()
            .map(|(id, &t)| t.saturating_sub(last.3.get(id).copied().unwrap_or(t)))
            .max()
            .unwrap_or(0) as f64
            / wall
            * 100.0;
        let looked = engines.as_mut().and_then(|e| e.look(pid));
        let all = looked.as_ref().map(|c| c.all.as_slice());
        let ours = looked.as_ref().and_then(|c| c.ours.as_deref());
        let (gpu_all, gpu_ours) = (all.map(top), ours.map(top));
        let (ram_ours_mb, ram_free_mb) = memory();
        let stats = Stats {
            cpu_all: cpu_all.clamp(0.0, 100.0) as f32,
            cores: cores.clamp(0.0, processors) as f32,
            top_thread: top_thread.clamp(0.0, 100.0) as f32,
            gpu_all,
            gpu_ours,
            ram_ours_mb,
            ram_free_mb,
        };
        looks += 1;
        *NOW.lock().unwrap_or_else(|e| e.into_inner()) = (looks, Some(stats));
        // In the log every fifth look, with the card's engines by kind: the
        // box has room for one figure only.
        if looks.is_multiple_of(5) {
            let kinds = |kinds: Option<&[(String, f64)]>| {
                let Some(kinds) = kinds else { return "not known".to_owned() };
                let mut kinds: Vec<&(String, f64)> = kinds.iter().filter(|(_, p)| *p >= 0.5).collect();
                kinds.sort_by(|a, b| b.1.total_cmp(&a.1));
                if kinds.is_empty() {
                    return "nothing at work".to_owned();
                }
                kinds.iter().map(|(k, p)| format!("{k} {p:.0} %")).collect::<Vec<_>>().join(", ")
            };
            tracing::info!(
                "the machine's load over the last second (the panel's figures): processors {:.0} % busy, all programs; this \
                 process kept {:.1} of {processors:.0} processors busy, its busiest thread {:.0} % of one; the card's engines, all \
                 programs: {}; this process's: {}; this process has {} MB committed, the PC {} MB of memory free",
                stats.cpu_all,
                stats.cores,
                stats.top_thread,
                kinds(all),
                kinds(ours),
                stats.ram_ours_mb,
                stats.ram_free_mb,
            );
        }
        last = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instance_name_says_the_process_and_the_engine() {
        assert_eq!(parse_instance("pid_1234_luid_0x00000000_0x0000E3B5_phys_0_eng_0_engtype_3D"), Some((1234, "3D")));
        assert_eq!(parse_instance("pid_8_luid_0x0_0x1_phys_0_eng_5_engtype_Compute_0"), Some((8, "Compute_0")));
        assert_eq!(parse_instance("_Total"), None);
        assert_eq!(parse_instance("pid_x_engtype_3D"), None);
    }

    #[test]
    fn the_cards_load_is_its_busiest_kind_of_engine() {
        let e = |pid, kind: &str, percent| Engine { pid, kind: kind.to_owned(), percent };
        let busiest = |engines: &[Engine], pid| top(&by_kind(engines, pid));
        let engines = [e(1, "3D", 30.0), e(2, "3D", 25.0), e(1, "Copy", 40.0), e(2, "VideoEncode", 70.0), e(1, "3D", 5.0)];
        // All programs: 3D 60, Copy 40, VideoEncode 70.
        assert_eq!(busiest(&engines, None), 70.0);
        // Process 1: 3D 35, Copy 40.
        assert_eq!(busiest(&engines, Some(1)), 40.0);
        assert_eq!(busiest(&engines, Some(9)), 0.0);
        // Sums over 100 (several engines of a kind) show as 100.
        assert_eq!(busiest(&[e(1, "3D", 80.0), e(1, "3D", 60.0)], None), 100.0);
    }

    /// The looks that need no card: they answer on any machine.
    #[test]
    fn the_processors_and_the_memory_answer() {
        let (idle, all) = system_times().expect("system times");
        assert!(all >= idle && all > 0);
        // Some work, so that this thread has time to show.
        let mut x = 0u64;
        for i in 0..20_000_000u64 {
            x = x.wrapping_mul(31).wrapping_add(i);
        }
        std::hint::black_box(x);
        assert!(process_time() > 0);
        let threads = thread_times();
        assert!(!threads.is_empty(), "this process has threads");
        let (ours, free) = memory();
        assert!(ours > 0 && free > 0);
    }
}
