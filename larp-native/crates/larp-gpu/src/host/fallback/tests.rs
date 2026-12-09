use super::*;
use crate::host::chain::Offscreen;
use std::process::Command;
use std::sync::Weak;
use std::sync::atomic::AtomicUsize;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM as FORMAT;

const MODE: &str = "LARP_TEST_FALLBACK_EXIT_CHILD";
static EXITING: AtomicBool = AtomicBool::new(false);
static DESTROYS: AtomicUsize = AtomicUsize::new(0);
static SCREEN: OnceLock<Weak<Offscreen>> = OnceLock::new();

unsafe extern "C" fn destroy(_: *mut std::ffi::c_void) { DESTROYS.fetch_add(1, Ordering::Relaxed); }

extern "C" fn observe() {
    // Registered first: sample *after* the real exit callback, before the
    // driver's own CRT handlers encounter our deliberately gated queue.
    unsafe extern "C" { fn _exit(status: i32) -> !; }
    if !EXITING.load(Ordering::Acquire) { unsafe { _exit(1) } }
    let windows = DESTROYS.load(Ordering::Acquire);
    let chains = SCREEN.get().unwrap().strong_count();
    unsafe { _exit((20 + 4 * windows + chains) as i32) }
}

fn child(mode: &str) -> ! {
    let gpu = crate::gputest::gpu();
    let host = gpu.host;
    let screen = Offscreen::install(host, 1, 1, FORMAT);
    assert!(SCREEN.set(Arc::downgrade(&screen)).is_ok());
    // The test provider only counts destroys. Never pass its handle to DXGI.
    let owner = unsafe { win32_linux::dxgi::OwnedWindow::from_raw(1, destroy) };
    host.creation.lock().unwrap().owned = Some(Arc::new(owner));
    assert_eq!(unsafe { atexit(observe) }, 0);
    assert!(register());
    match mode {
        "lock" => {
            let (tx, rx) = std::sync::mpsc::channel();
            thread::spawn(move || {
                let _present = host.presenter.lock().unwrap();
                tx.send(()).unwrap();
                loop { thread::park(); }
            });
            rx.recv().unwrap();
        }
        "fence" => {
            let gate = wait_test_support::QueueGate::new(host, crate::queues::GRAPHICS, Duration::from_secs(60));
            crate::dlssfg::park_gated_output(host, crate::host::chain::Offscreen::installed_chain(host), FORMAT);
            assert!(!crate::dlssfg::finish_output(host, Instant::now() + Duration::from_millis(20)));
            assert!(gate.is_closed());
            std::mem::forget(gate); // keep the queue stalled past exit
        }
        "caption" => caption_during_replacement(host, &screen),
        "relay" => LINE.lock().unwrap().settling = true,
        "ready" => (),
        _ => unreachable!(),
    }
    drop(screen);
    EXITING.store(true, Ordering::Release);
    std::process::exit(0);
}

// A slow embedder is inside SetWindowTextW while the output is removed.
fn caption_during_replacement(host: &Host, screen: &Offscreen) {
    static ENTERED: AtomicUsize = AtomicUsize::new(0);
    static RETURN: AtomicBool = AtomicBool::new(false);
    fn set_title(hwnd: usize, _: &str) -> bool {
        let unlocked = host_if_initialized().unwrap().presenter.try_lock().is_ok();
        ENTERED.store(if hwnd == 1 && unlocked { 1 } else { 2 }, Ordering::Release);
        while !RETURN.load(Ordering::Acquire) { thread::yield_now(); }
        true
    }
    let hooks = Box::leak(Box::new(win32_linux::hooks::Hooks { set_window_text: Some(set_title), ..Default::default() }));
    assert!(win32_linux::hooks::install(hooks));
    {
        let mut slot = host.presenter.lock().unwrap();
        let p = slot.as_mut().unwrap();
        p.hwnd = HWND(1 as _);
        p.meter.native_fallback = host.creation.lock().unwrap().owned.clone();
        p.meter.since -= Duration::from_secs(2);
    }
    use crate::queue::split_tests::{PresentQueue, Target};
    assert_eq!(PresentQueue::new().present(&Target::of(FORMAT)), 0);
    while ENTERED.load(Ordering::Acquire) == 0 { thread::yield_now(); }
    assert_eq!(ENTERED.load(Ordering::Acquire), 1);
    screen.uninstall(host);
    host.creation.lock().unwrap().owned = None;
    assert_eq!(DESTROYS.load(Ordering::Acquire), 0, "caption still uses the window");
    RETURN.store(true, Ordering::Release);
    while DESTROYS.load(Ordering::Acquire) == 0 { thread::yield_now(); }
}

#[test]
#[ignore = "requires the D3D12 device and graphics queue"]
fn device_exit_retains_busy_outputs_and_releases_an_idle_one() {
    if let Ok(mode) = std::env::var(MODE) { child(&mode); }
    let test = thread::current().name().unwrap().to_owned();
    // Exit status encodes both the exact destroy count and the remaining
    // chain references (host, plus the generator's parked clone for fence).
    for (mode, expected) in [("ready", 24), ("lock", 21), ("fence", 22), ("relay", 21), ("caption", 24)] {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.env(MODE, mode).args(["--exact", &test, "--ignored", "--nocapture"]);
        if let Some(mut log) = std::env::var_os("VKD3D_LOG_FILE") {
            log.push(format!(".exit-{mode}"));
            cmd.env("VKD3D_LOG_FILE", log);
        }
        let mut child = cmd.spawn().unwrap();
        let watchdog = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(expected), "{mode}: incomplete or premature teardown");
                break;
            }
            if Instant::now() >= watchdog {
                let _ = child.kill();
                child.wait().unwrap();
                panic!("{mode}: exit watchdog expired");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}
