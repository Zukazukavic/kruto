//! Guest fence words can go backwards. Queue serials cannot. Keep their
//! association until the device signals, including when the guest only polls
//! its mapped word and makes no more host calls.
use super::{Device, Host, Submission};
use anyhow::{Result, ensure};
use ash::vk;
use std::{
    collections::VecDeque,
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

struct Signal {
    serial: u64,
    word: Arc<AtomicU64>,
    value: u64,
}

#[derive(Default)]
struct State {
    pending: VecDeque<Signal>,
    stop: bool,
    failure: Option<vk::Result>,
}

impl State {
    fn publish(&mut self, completed: u64) {
        while self.pending.front().is_some_and(|s| s.serial <= completed) {
            let s = self.pending.pop_front().unwrap();
            s.word.store(s.value, Ordering::Release);
        }
    }
}

pub(super) struct Signals {
    shared: Arc<(Mutex<State>, Condvar)>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Signals {
    pub(super) fn new(device: Arc<Device>, timeline: vk::Semaphore) -> Result<Self> {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let work = shared.clone();
        let thread = thread::Builder::new()
            .name("victory-vk-fences".into())
            .spawn(move || {
                let (lock, wake) = &*work;
                let mut state = lock.lock().unwrap();
                loop {
                    if state.stop {
                        return;
                    }
                    let Some(signal) = state.pending.front() else {
                        state = wake.wait(state).unwrap();
                        continue;
                    };
                    let serial = signal.serial;
                    drop(state);
                    let semaphores = [timeline];
                    let values = [serial];
                    let wait = vk::SemaphoreWaitInfo::default()
                        .semaphores(&semaphores)
                        .values(&values);
                    let result = unsafe { device.raw.wait_semaphores(&wait, u64::MAX) };
                    state = lock.lock().unwrap();
                    match result {
                        Ok(()) => state.publish(serial),
                        Err(e) => {
                            state.failure = Some(e);
                            return;
                        }
                    }
                }
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    pub(super) fn arm(&self, serial: u64, word: Arc<AtomicU64>, value: u64) -> Result<()> {
        let mut state = self.shared.0.lock().unwrap();
        if let Some(e) = state.failure {
            return Err(e.into());
        }
        state.pending.push_back(Signal {
            serial,
            word,
            value,
        });
        self.shared.1.notify_one();
        Ok(())
    }

    pub(super) fn publish(&self, completed: u64) {
        self.shared.0.lock().unwrap().publish(completed);
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap().stop = true;
        self.shared.1.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct GateSemaphore {
    device: Arc<Device>,
    raw: vk::Semaphore,
}
impl Drop for GateSemaphore {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_semaphore(self.raw, None);
        }
    }
}

/// Pauses this queue at the point where the hold was acquired until release.
/// Dropping the guard releases the hold as well.
pub struct QueueHold {
    gate: Rc<GateSemaphore>,
    released: bool,
}
impl QueueHold {
    pub fn release(mut self) -> Result<()> {
        self.signal()
    }
    fn signal(&mut self) -> Result<()> {
        if !self.released {
            unsafe {
                self.gate.device.raw.signal_semaphore(
                    &vk::SemaphoreSignalInfo::default()
                        .semaphore(self.gate.raw)
                        .value(1),
                )?;
            }
            self.released = true;
        }
        Ok(())
    }
}
impl Drop for QueueHold {
    fn drop(&mut self) {
        if let Err(e) = self.signal() {
            eprintln!("VIctory Vulkan: releasing queue hold: {e}");
        }
    }
}

impl Host {
    /// The caller must release outstanding holds before waiting on later work
    /// or destroying the host.
    pub fn hold_queue(&mut self) -> Result<QueueHold> {
        let mut ty =
            vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        let raw = unsafe {
            self.device
                .raw
                .create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut ty), None)?
        };
        let gate = Rc::new(GateSemaphore {
            device: self.device.clone(),
            raw,
        });
        let values = [1];
        let mut timeline =
            vk::TimelineSemaphoreSubmitInfo::default().wait_semaphore_values(&values);
        let semaphores = [raw];
        let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
        let info = vk::SubmitInfo::default()
            .wait_semaphores(&semaphores)
            .wait_dst_stage_mask(&stages)
            .push_next(&mut timeline);
        let mut hold = QueueHold {
            gate: gate.clone(),
            released: false,
        };
        unsafe {
            self.device
                .raw
                .queue_submit(self.queue, &[info], vk::Fence::null())?;
        }
        // Keep the waited semaphore alive past the queue's consuming wait.
        if let Err(e) = self.record(Vec::new(), vec![gate], |_, _| {}) {
            hold.signal()?;
            unsafe {
                self.device.raw.queue_wait_idle(self.queue)?;
            }
            return Err(e);
        }
        Ok(hold)
    }

    pub fn is_complete(&self, submission: &Submission) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&submission.device, &self.device),
            "submission belongs to another host"
        );
        Ok(
            unsafe { self.device.raw.get_semaphore_counter_value(self.timeline)? }
                >= submission.serial,
        )
    }
}
