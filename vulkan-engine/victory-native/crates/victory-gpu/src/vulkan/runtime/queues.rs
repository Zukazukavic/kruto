//! Logical console queues may wait on a different queue backed by the same
//! physical VkQueue. Waiting in vkQueueSubmit would deadlock the producer.
use super::*;
use crate::fence::FenceRef;
use std::sync::{
    LazyLock, Mutex,
    atomic::{AtomicBool, Ordering},
};
static WAKE: std::sync::Condvar = std::sync::Condvar::new();
static WAITS: LazyLock<Mutex<HashMap<usize, Vec<(u64, Weak<AtomicBool>)>>>> =
    LazyLock::new(Default::default);

pub(crate) fn notify(fence: usize, value: u64) {
    let mut waits = WAITS.lock().unwrap();
    if let Some(list) = waits.get_mut(&fence) {
        list.retain(|(target, weak)| {
            if let Some(flag) = weak.upgrade() {
                if *target <= value {
                    flag.store(true, Ordering::Release);
                    false
                } else {
                    true
                }
            } else {
                false
            }
        });
        if list.is_empty() {
            waits.remove(&fence);
        }
        WAKE.notify_all();
    }
}
pub(super) enum Op {
    FramePart(Arc<()>),
    MemoryWait(crate::list::ValueWait, capture::Memory),
    /// A wait for a memory value at a fence's value (`Command::FenceWait`).
    FenceWait(crate::list::ValueWait, Arc<FenceRef>),
    Wait {
        ready: Arc<AtomicBool>,
        _fence: FenceRef,
    },
    /// Commands, what they read and write, and the submission's frame token.
    Submit(Vec<Command>, capture::Capture, u64),
    Signal(FenceRef, u64),
    Present(
        Vec<Weak<()>>,
        Arc<Info>,
        Option<Arc<Info>>,
        capture::Capture,
        Output,
        mpsc::SyncSender<Result<()>>,
    ),
}

/// Takes the pipelines the worker has finished (all of them with `block`). A pipeline the
/// worker could not make (its translation or the driver refused it) is not an error of the
/// queue: it is counted by its reason (`pipeline/<reason>`, or the Vulkan leaf's own counter)
/// and left out of `ready`, and draws and dispatches with it are left out and counted when
/// they come (`Engine::draw`, `Engine::dispatch`). Before, the first such program poisoned
/// the queue for good.
fn compiled<T>(
    jobs: &mut HashMap<usize, (Weak<Plan>, victory_vulkan::PipelineJob<T>)>,
    ready: &mut HashMap<usize, (Weak<Plan>, T)>,
    block: bool,
) -> Result<bool> {
    let mut changed = false;
    for id in jobs.keys().copied().collect::<Vec<_>>() {
        let (owner, made) = if block {
            let (owner, job) = jobs.remove(&id).unwrap();
            (owner, job.wait())
        } else {
            let polled = jobs[&id].1.try_ready();
            if matches!(polled, Ok(None)) {
                continue;
            }
            let (owner, _) = jobs.remove(&id).unwrap();
            (owner, polled.map(Option::unwrap))
        };
        match made {
            Ok(pipeline) if owner.strong_count() > 0 => {
                ready.insert(id, (owner, pipeline));
            }
            Ok(_) => {}
            Err(e) => {
                let _site = crate::vulkan::diag::scope(|s| {
                    s.command = Some(crate::vulkan::diag::Command::Pipeline);
                    s.pipeline = owner.upgrade().map(|p| p.name());
                    s.queue = None;
                    s.token = 0;
                });
                crate::vulkan::report_error("pipeline", &e);
            }
        }
        changed = true;
    }
    Ok(changed)
}
impl Engine {
    pub(super) fn harvest(&mut self, block: bool) -> Result<()> {
        // Only explicit drain may wait on compilation. Execute freezes the
        // bindings first and leaves a not-yet-runnable batch on its own queue.
        self.dirty |= compiled(&mut self.raster_jobs, &mut self.raster, block)?;
        self.dirty |= compiled(&mut self.compute_jobs, &mut self.compute, block)?;
        Ok(())
    }
    pub(super) fn schedule(&mut self) -> Result<()> {
        if !healthy() {
            self.queues.clear();
            return Ok(());
        }
        // A blocked front stalls just that logical queue. Physical submissions
        // and writebacks then run in the order selected here.
        self.harvest(false)?;
        let queues = self.queues.keys().copied().collect::<Vec<_>>();
        for queue in queues {
            loop {
                let ops = self.queues.get_mut(&queue).unwrap();
                if matches!(ops.front(),Some(Op::Wait{ready,..}) if !ready.load(Ordering::Acquire))
                {
                    break;
                }
                if let Some(Op::Present(parts, ..)) = ops.front()
                    && parts.iter().any(|p| p.strong_count() != 0)
                {
                    break;
                }
                if let Some(Op::MemoryWait(wait, mem)) = ops.front() {
                    // A staged producer publishes its word on retirement. Reading
                    // imported memory before that point could race a device write.
                    if !self.pending.is_empty() {
                        break;
                    }
                    let value = match mem {
                        capture::Memory::File(b) => {
                            let mut word = [0; 8];
                            b.read(&mut word[..wait.place().1])?;
                            u64::from_le_bytes(word)
                        }
                        capture::Memory::Private { range, .. } => {
                            let value = range.read()?.context("retired-private-memory-wait")?;
                            let mut word = [0; 8];
                            word[..wait.place().1].copy_from_slice(&value);
                            u64::from_le_bytes(word)
                        }
                        capture::Memory::Cpu(_) => bail!("unleased-memory-wait"),
                    };
                    if !wait.holds_for(value) {
                        break;
                    }
                }
                // A fence's value is set when the submissions that write it retire
                // (`FenceUpdate`), so it is read as it is.
                if let Some(Op::FenceWait(wait, fence)) = ops.front() {
                    let (at, bytes) = wait.place();
                    if !wait.holds_for(crate::fence::value_at(fence.get(), at, bytes)) {
                        break;
                    }
                }
                if let Some(Op::Submit(cmds, ..)) = ops.front() {
                    let waiting = cmds.iter().any(|c| {
                        let state = match c {
                            Command::Draw(s, ..)
                            | Command::Dispatch(s, _)
                            | Command::Indirect { state: s, .. } => s,
                            _ => return false,
                        };
                        state.plan.as_ref().is_some_and(|p| {
                            let id = Arc::as_ptr(p) as usize;
                            self.raster_jobs.contains_key(&id)
                                || self.compute_jobs.contains_key(&id)
                        })
                    });
                    if waiting {
                        break;
                    }
                }
                let Some(op) = ops.pop_front() else { break };
                match op {
                    Op::FramePart(part) => drop(part),
                    Op::Wait { .. } | Op::MemoryWait(..) | Op::FenceWait(..) => {}
                    Op::Submit(cmds, captured, token) => {
                        let _site = crate::vulkan::diag::scope(|s| {
                            s.queue = Some(queue);
                            s.token = token;
                            s.command = None;
                            s.pipeline = None;
                        });
                        self.capture = Some(captured);
                        let result = self.submit(cmds);
                        self.capture = None;
                        result?;
                    }
                    Op::Signal(f, v) => {
                        let serial = self.host.marker()?;
                        self.pending.push_back(Pending {
                            serial,
                            pub_data: vec![],
                            writes: vec![],
                            fence: Some(FenceUpdate::Set(f, v)),
                        });
                    }
                    Op::Present(_, r, overlay, captured, window, ack) => {
                        let _site = crate::vulkan::diag::scope(|s| {
                            s.queue = Some(queue);
                            s.token = 0;
                            s.command = Some(crate::vulkan::diag::Command::Present);
                            s.pipeline = None;
                        });
                        self.capture = Some(captured);
                        let result = self.display_frame(&r, overlay.as_ref(), window);
                        self.capture = None;
                        let _ = ack.send(result);
                    }
                }
            }
        }
        self.queues.retain(|_, ops| !ops.is_empty());
        Ok(())
    }
    pub(super) fn enqueue(&mut self, id: u64, op: Op) -> Result<()> {
        self.queues.entry(id).or_default().push_back(op);
        self.schedule()
    }
}

pub(crate) fn submit(queue: u64, cmds: Vec<Command>, token: u64) -> Result<()> {
    call(move |e| {
        ensure!(healthy(), "queue refused work");
        let _site = crate::vulkan::diag::scope(|s| {
            s.queue = Some(queue);
            s.token = token;
            s.command = None;
            s.pipeline = None;
        });
        let mut items = Vec::new();
        let mut unwaited = Vec::new();
        let freeze = |e: &mut Engine, items: &mut Vec<Op>, cmds: &mut Vec<Command>| -> Result<()> {
            if !cmds.is_empty() {
                let frozen = capture::Capture::freeze(e, cmds)?;
                items.push(Op::Submit(std::mem::take(cmds), frozen, token));
            }
            Ok(())
        };
        for cmd in cmds {
            if let Command::FenceWait(wait, fence) = cmd {
                freeze(e, &mut items, &mut unwaited)?;
                items.push(Op::FenceWait(wait, fence));
            } else if let Command::Wait(wait) = cmd {
                freeze(e, &mut items, &mut unwaited)?;
                let _wait = crate::vulkan::diag::scope(|s| {
                    s.command = Some(crate::vulkan::diag::Command::MemoryWait)
                });
                let (at, size) = wait.place();
                let mem = capture::Capture::memory(at, size)
                    .and_then(|mem| {
                        ensure!(
                            !matches!(mem, capture::Memory::Cpu(_)),
                            "unleased-memory-wait"
                        );
                        Ok(mem)
                    })
                    .inspect_err(|e| crate::vulkan::diag::failed_here(e))?;
                items.push(Op::MemoryWait(wait, mem));
            } else {
                unwaited.push(cmd);
            }
        }
        freeze(e, &mut items, &mut unwaited)?;
        if token != 0 {
            e.frame_parts.retain(|_, parts| {
                parts.retain(|p| p.strong_count() > 0);
                !parts.is_empty()
            });
            let part = Arc::new(());
            e.frame_parts
                .entry(token)
                .or_default()
                .push(Arc::downgrade(&part));
            items.push(Op::FramePart(part));
        }
        e.queues.entry(queue).or_default().extend(items);
        e.schedule()
    })
}
pub(crate) fn signal(queue: u64, f: FenceRef, v: u64) -> Result<()> {
    call(move |e| e.enqueue(queue, Op::Signal(f, v)))
}
pub(crate) fn wait(queue: u64, f: FenceRef, v: u64) -> Result<()> {
    // Register at the API call. A fence may signal then decrease again
    // before the worker visits this item.
    let flag = Arc::new(AtomicBool::new(false));
    {
        let mut waits = WAITS.lock().unwrap();
        if crate::fence::completed(f.get()) >= v {
            flag.store(true, Ordering::Release);
        } else {
            waits
                .entry(f.get() as usize)
                .or_default()
                .push((v, Arc::downgrade(&flag)));
        }
    }
    call(move |e| {
        e.enqueue(
            queue,
            Op::Wait {
                ready: flag,
                _fence: f,
            },
        )
    })
}

pub(crate) fn wake_failed_waiters() {
    let _waits = WAITS.lock().unwrap();
    WAKE.notify_all();
}
pub(crate) fn wait_cpu(fence: crate::object::This, value: u64) -> bool {
    let mut waits = WAITS.lock().unwrap();
    if crate::fence::completed(fence) >= value {
        return healthy();
    }
    let flag = Arc::new(AtomicBool::new(false));
    waits
        .entry(fence as usize)
        .or_default()
        .push((value, Arc::downgrade(&flag)));
    while healthy() && !flag.load(Ordering::Acquire) {
        waits = WAKE.wait(waits).unwrap();
    }
    healthy()
}

#[cfg(feature = "compiler-probe")]
pub fn pending_presents() -> Result<usize> {
    call(|e| {
        Ok(e.queues
            .values()
            .flat_map(|q| q.iter())
            .filter(|op| matches!(op, Op::Present(..)))
            .count())
    })
}
