use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use super::*;

thread_local! {
    pub(crate) static DEVICE_LOST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static FAIL_EVENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static FAIL_OWN_SIGNAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) struct QueueGate(ID3D12Fence, Sender<()>);

impl QueueGate {
    pub(crate) fn new(host: &Host, queue: usize, timeout: Duration) -> Self {
        let fence: ID3D12Fence =
            unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        unsafe { host.queues[queue].Wait(&fence, 1) }.unwrap();
        let (cancel, stopped) = channel();
        let watchdog_fence = fence.clone();
        // Keep a synchronous submission from hanging the suite if it
        // incorrectly waits for this queue before the test can resume it.
        std::thread::spawn(move || {
            if stopped.recv_timeout(timeout).is_err() {
                let _ = unsafe { watchdog_fence.Signal(1) };
            }
        });
        Self(fence, cancel)
    }

    pub(crate) fn is_closed(&self) -> bool {
        unsafe { self.0.GetCompletedValue() == 0 }
    }
}

impl Drop for QueueGate {
    fn drop(&mut self) {
        let result = unsafe { self.0.Signal(1) };
        let _ = self.1.send(());
        if !std::thread::panicking() {
            result.expect("release the host queue gate");
        }
    }
}

#[derive(Debug)]
pub(crate) struct QueueState {
    pub signalled: u64,
    pub completed: u64,
    pub waited_for_other: u64,
}

pub(crate) fn queue_state(host: &Host, queue: usize) -> QueueState {
    QueueState {
        signalled: host.signalled[queue].load(Ordering::Acquire),
        completed: unsafe { host.fences[queue].GetCompletedValue() },
        waited_for_other: host.waited.lock().unwrap_or_else(|e| e.into_inner())[queue],
    }
}

pub(crate) fn adapter_name(host: &Host) -> String {
    let adapter = host
        .adapter
        .as_ref()
        .expect("identify the test's D3D12 adapter");
    let description = unsafe { adapter.GetDesc1() }.expect("describe the test's D3D12 adapter");
    String::from_utf16_lossy(&description.Description)
        .trim_end_matches('\0')
        .to_owned()
}

#[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs the card: inject a failed event wait into a synchronous submission"]
fn device_failed_wait_does_not_publish_finished() {
    // Isolate the fatal path: the child must stop without unwinding and releasing GPU objects.
    const CHILD: &str = "TEST_SYNCHRONOUS_WAIT_FAILURE";
    if std::env::var_os(CHILD).is_some() {
        let gpu = crate::gputest::gpu();
        let list = gpu.host.new_list().unwrap();
        list.close();
        on_failure(|message| {
            assert!(message.contains("waiting for the fence event failed") && message.contains("submission of 1 lists failed"));
            assert_eq!(finished(), 0);
            assert_eq!(started(), 1);
            std::process::exit(42);
        });
        FAIL_EVENT.set(true);
        gpu.host.execute(&[&list]);
        panic!("a failed wait returned");
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", std::thread::current().name().unwrap()])
        .env(CHILD, "1").output().unwrap();
    assert_eq!(child.status.code(), Some(42), "{}{}", String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
}

#[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs the card: inject translated VK_ERROR_DEVICE_LOST during a fence wait"]
fn device_lost_stops_a_submission_without_fence_progress() {
    const CHILD: &str = "TEST_GPU_LOST_DURING_WAIT";
    if std::env::var_os(CHILD).is_some() {
        let gpu = crate::gputest::gpu();
        let list = gpu.host.new_list().unwrap();
        list.close();
        on_failure(|message| {
            assert!(message.contains("host GPU device removed while waiting for the card") && message.contains("submission of 1 lists failed"), "{message}");
            assert_eq!(finished(), 0);
            std::process::exit(42);
        });
        // Bound the negative control if a wait loops without checking loss.
        std::thread::spawn(|| { std::thread::sleep(Duration::from_secs(10)); std::process::exit(43); });
        DEVICE_LOST.set(true);
        gpu.host.execute(&[&list]);
        panic!("continued after device loss");
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", std::thread::current().name().unwrap()])
        .env(CHILD, "1").output().unwrap();
    assert_eq!(child.status.code(), Some(42), "{}", String::from_utf8_lossy(&child.stderr));
}

#[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs the card: distinguish output failure from device removal"]
fn device_lost_stops_present_but_not_an_output_drop() {
    const CHILD: &str = "TEST_GPU_LOST_DURING_PRESENT";
    if std::env::var_os(CHILD).is_some() {
        let _gpu = crate::gputest::gpu();
        presented(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE);
        on_failure(|message| {
            assert!(message.contains("host GPU device removed: swap chain Present"), "{message}");
            std::process::exit(42);
        });
        presented(DXGI_ERROR_DEVICE_REMOVED);
        panic!("continued after device loss");
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", std::thread::current().name().unwrap()])
        .env(CHILD, "1").output().unwrap();
    assert_eq!(child.status.code(), Some(42), "{}", String::from_utf8_lossy(&child.stderr));
}
