//! The vkx renderer's C ABI (`vkx-native/abi/include/vkx.h`). 0.1: the version and the
//! lifecycle. 0.2: the memory manager ([`memory`]). 0.3: VirtualQuery forwarding, the graphics
//! imports and the device ([`device`]). 0.4: the translation provider. 0.5: the storage bridge
//! ([`storage`]). 0.6: the observation hooks ([`patches`]). See the design notes for the phases
//! to a first frame.

use std::ffi::{CStr, c_char, c_void};
use std::sync::Mutex;

pub mod device;
pub mod memory;
pub mod patches;
pub mod prebuild;
pub mod settings;
pub mod trust;
pub mod storage;
pub mod watchdog;
pub mod window;

pub use memory::lookup;

/// The modules vkx answers once its memory manager is started: with vkx selected, their imports
/// come from vkx or stay unresolved, never from another renderer.
pub fn graphics_module(module: &str) -> bool {
    matches!(
        nativ64::normalize_module(module).as_str(),
        "xmem" | "d3d12_xs" | "xg_xs"
    )
}

static STARTUP: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Records that a start-up step ran, in order: the library's own steps (`memory`, `device`)
/// and the host's (the loader notes `image` when it maps a title image with vkx selected).
pub fn note(step: &'static str) {
    STARTUP.lock().unwrap_or_else(|e| e.into_inner()).push(step);
}

/// The start-up steps in the order they ran ([`note`]).
pub fn startup() -> Vec<&'static str> {
    STARTUP.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Tests that change the library's callbacks take this.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The ABI major this crate is written against; a library with another major is refused.
pub const ABI_MAJOR: u32 = 0;

/// `VkxHostCallbacks` of `vkx.h`.
#[repr(C)]
pub struct HostCallbacks {
    pub struct_size: u32,
    pub set_last_error: Option<unsafe extern "C" fn(code: u32)>,
    pub log_line: Option<unsafe extern "C" fn(line: *const c_char)>,
    /// 0.2: runs `fn(ctx)` on the calling thread with a TEB; 0 when it ran.
    pub adopt_thread: Option<
        unsafe extern "C" fn(f: unsafe extern "C" fn(ctx: *mut c_void), ctx: *mut c_void) -> i32,
    >,
    /// 0.2: text naming a title address, for loud stops.
    pub describe_address: Option<unsafe extern "C" fn(address: u64, buf: *mut c_char, len: usize)>,
    /// 0.12: maps and binds a DLL by nativ64's PE loader, each import offered to `resolve`
    /// first; its base (and size), or 0 with why.
    pub load_module: Option<
        unsafe extern "C" fn(
            path: *const c_char,
            resolve: Option<
                unsafe extern "C" fn(
                    ctx: *mut c_void,
                    module: *const c_char,
                    name: *const c_char,
                ) -> u64,
            >,
            ctx: *mut c_void,
            image_size: *mut u64,
            why: *mut c_char,
            why_len: usize,
        ) -> u64,
    >,
    /// 0.12: its TLS callbacks and DllMain(DLL_PROCESS_ATTACH) on a nativ64 thread; 0 when done.
    pub init_module:
        Option<unsafe extern "C" fn(base: u64, why: *mut c_char, why_len: usize) -> i32>,
    /// 0.12: one of its exports, or 0.
    pub module_export: Option<unsafe extern "C" fn(base: u64, name: *const c_char) -> u64>,
}

unsafe extern "C" {
    fn vkx_abi_version() -> u32;
    fn vkx_build_info() -> *const c_char;
    fn vkx_init(host: *const HostCallbacks) -> i32;
    fn vkx_shutdown();
}

/// The library's ABI version as (major, minor).
pub fn abi_version() -> (u32, u32) {
    // SAFETY: no arguments, no state.
    let v = unsafe { vkx_abi_version() };
    (v >> 16, v & 0xffff)
}

/// The library's build description.
pub fn build_info() -> String {
    // SAFETY: the library returns a static NUL-terminated string.
    unsafe { CStr::from_ptr(vkx_build_info()) }
        .to_string_lossy()
        .into_owned()
}

/// Gives the library its callbacks. Fails if the library's major differs or it refuses them.
pub fn init(host: &'static HostCallbacks) -> Result<(), String> {
    let (major, minor) = abi_version();
    if major != ABI_MAJOR {
        return Err(format!(
            "vkx ABI {major}.{minor}, this runner needs {ABI_MAJOR}.x"
        ));
    }
    // SAFETY: `host` lives for the process and has the layout of `VkxHostCallbacks`.
    match unsafe { vkx_init(host) } {
        0 => Ok(()),
        e => Err(format!("vkx_init failed ({e})")),
    }
}

/// Undoes [`init`].
pub fn shutdown() {
    // SAFETY: safe without a prior init.
    unsafe { vkx_shutdown() }
}

/// Runs test `name` of this binary alone in a child process (for state a process keeps: the
/// memory manager's windows, the selection). Returns the child's exit status and its stderr.
#[cfg(test)]
pub(crate) fn run_child(name: &str) -> (std::process::ExitStatus, String) {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            name,
            "--exact",
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("NATIV64_VKX_CHILD", name)
        .output()
        .unwrap();
    (
        out.status,
        String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout),
    )
}

/// Whether this process is the child [`run_child`] started for test `name`.
#[cfg(test)]
pub(crate) fn is_child(name: &str) -> bool {
    std::env::var("NATIV64_VKX_CHILD").is_ok_and(|n| n == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: &str = "tests::child_selection_order";
    const TAKEN: &str = "tests::child_window_in_use";

    /// In a fresh process: nothing answers before the memory manager starts, the device refuses
    /// to start before it, and starting it selects vkx for the three graphics modules.
    #[test]
    fn selection_order_in_a_fresh_process() {
        let (status, text) = run_child(ORDER);
        assert!(status.success(), "{text}");
        assert!(text.contains("child ran"), "{text}");
    }

    #[test]
    #[ignore = "runs in a child process"]
    fn child_selection_order() {
        if !is_child(ORDER) {
            return;
        }
        assert!(startup().is_empty());
        assert!(lookup("xmem.dll", "XMemAlloc").is_none());
        assert!(lookup("d3d12_xs.dll", "D3D12XboxCreateDevice").is_none());
        let e = device::start(&device::Config {
            window: device::Window::Headless,
            ..Default::default()
        });
        assert!(e.unwrap_err().contains("memory manager is not started"));
        memory::start(&memory::Config {
            title_budget: "stock".into(),
            trace_vm: false,
        })
        .unwrap();
        assert_eq!(startup(), ["memory"]);
        for (m, n) in [
            ("xmem.dll", "XMemAlloc"),
            ("d3d12_xs.dll", "D3D12XboxCreateDevice"),
            ("D3D12_XS", "D3D12SerializeVersionedRootSignature"),
            ("d3d12_xs.dll", "D3D12CreateRootSignatureDeserializer"),
            ("d3d12_xs.dll", "D3D12ConfigureVirtualMemoryX"),
            ("xg_xs.dll", "XGCreateTextureComputer"),
            ("XG_XS.dll", "XGSuggestSwizzleMode"),
        ] {
            assert!(lookup(m, n).is_some(), "{m}!{n}");
            assert!(graphics_module(m));
        }
        assert!(!graphics_module("kernel32.dll"));
        assert!(lookup("d3d12_xs.dll", "D3D12CreateDevice").is_none());
        assert!(!device::started());
        eprintln!("child ran");
    }

    /// The guard behind the start order: if anything mapped into a window before the memory
    /// manager starts, the start stops the process loudly instead of sharing the range.
    #[test]
    fn a_window_already_in_use_stops_the_start() {
        let (status, text) = run_child(TAKEN);
        assert!(!status.success(), "{text}");
        assert!(text.contains("mapped the low window"), "{text}");
        assert!(text.contains("claim_window"), "{text}");
        assert!(!text.contains("start returned"), "{text}");
    }

    #[test]
    #[ignore = "runs in a child process"]
    fn child_window_in_use() {
        if !is_child(TAKEN) {
            return;
        }
        // A page in the low window (3.5-4 GiB), as an early host allocation would land there.
        let at = 0xF000_0000usize;
        // SAFETY: an anonymous page at an address nothing else uses in this child.
        let p = unsafe {
            libc::mmap(
                at as *mut c_void,
                0x10000,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
                -1,
                0,
            )
        };
        assert_eq!(p as usize, at);
        eprintln!("mapped the low window at {at:#x}");
        let r = memory::start(&memory::Config {
            title_budget: "stock".into(),
            trace_vm: false,
        });
        eprintln!("start returned {r:?}");
    }
    use std::sync::atomic::{AtomicU32, Ordering};

    static LAST: AtomicU32 = AtomicU32::new(0);
    unsafe extern "C" fn set_last_error(code: u32) {
        LAST.store(code, Ordering::Relaxed);
    }
    static HOST: HostCallbacks = HostCallbacks {
        struct_size: size_of::<HostCallbacks>() as u32,
        set_last_error: Some(set_last_error),
        log_line: None,
        adopt_thread: None,
        describe_address: None,
        load_module: None,
        init_module: None,
        module_export: None,
    };

    #[test]
    fn version_and_lifecycle() {
        let _lock = crate::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(abi_version().0, ABI_MAJOR);
        assert!(abi_version().1 >= 28);
        assert_eq!(size_of::<patches::Switches>(), 104);
        assert_eq!(std::mem::offset_of!(patches::Switches, interface_plane), 96);
        assert_eq!(patches::Switches::default().interface_plane, 1);
        assert!(build_info().starts_with("vkx-native "), "{}", build_info());
        init(&HOST).unwrap();
        shutdown();
    }
}
