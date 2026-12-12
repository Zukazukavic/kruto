//! Optional present-to-present activity. Durations are charged on completion:
//! concurrent threads' totals can exceed wall time. Inline pipeline time
//! includes its shader initializers. Never reset the periodic meter's counters.
use std::sync::{
    Once, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
};
use std::time::Instant;

static ON: AtomicBool = AtomicBool::new(false);

/// Positive milliseconds, including fractional frame budgets. Ignore invalid
/// values rather than accidentally logging every present.
fn parse_threshold(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse::<f64>().ok())
        .map(|ms| (ms * 1000.0).round())
        .filter(|us| (1.0..=u32::MAX as f64).contains(us))
        .map_or(45_000, |us| us as u32)
}

pub(crate) fn threshold_us() -> u32 {
    static US: OnceLock<u32> = OnceLock::new();
    *US.get_or_init(|| parse_threshold(std::env::var("LARP_SLOW_FRAME_MS").ok().as_deref()))
}

pub(crate) fn configure() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        ON.store(
            std::env::var_os("LARP_SLOW_FRAME_DETAIL").is_some_and(|v| v == "1"),
            Relaxed,
        )
    });
}

#[inline]
pub(crate) fn enabled() -> bool {
    ON.load(Relaxed)
}

#[derive(Clone, Copy)]
pub(crate) enum Field {
    Submit,
    Present,
    FrameWait,
    Initial,
    Changes,
    Releases,
    MipsWait,
    MipsHold,
    Shader,
    Shaders,
    Pipeline,
    Pipelines,
}
use Field::*;
const N: usize = Pipelines as usize + 1;
static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

pub(crate) fn add(field: Field, value: u64) {
    TOTAL[field as usize].fetch_add(value, Relaxed);
}

pub(crate) fn full_pass(initial: bool, changes_lost: bool, releases_lost: bool) {
    if enabled() {
        if initial {
            add(Initial, 1);
        } else {
            // Both logs may have wrapped on the same pass.
            if changes_lost {
                add(Changes, 1);
            }
            if releases_lost {
                add(Releases, 1);
            }
        }
    }
}

pub(crate) fn time<T>(field: Field, f: impl FnOnce() -> T) -> T {
    timed(enabled(), Instant::now, |us| add(field, us), f)
}

#[inline]
fn timed<T>(
    on: bool,
    clock: impl Fn() -> Instant,
    record: impl FnOnce(u64),
    f: impl FnOnce() -> T,
) -> T {
    if !on {
        return f();
    }
    let t = clock();
    let result = f();
    record((clock() - t).as_micros() as u64);
    result
}

// A stage can be nested (the four texture stages are inside TextureSend).
// Both reporters snapshot these lifetime totals; neither owns or resets them.
#[derive(Clone, Copy)]
pub(crate) enum Stage {
    AskOnce, Deferred, Prelude, Flush, Snapshots, TextureSend, MipSend, TextureDrain,
    DueLinger, OpenUses, SmallSend, CardBefore,
}
const STAGES: usize = Stage::CardBefore as usize + 1;
const LABELS: [&str; STAGES] = ["ask_once", "run_deferred", "prelude", "flush", "snapshots",
    "texture_send", "mip_send", "texture_drain", "due_linger", "open_uses", "small_send", "card_before"];
static STAGE_NS: [AtomicU64; STAGES] = [const { AtomicU64::new(0) }; STAGES];

pub(crate) struct Timer(Stage, Option<Instant>);
impl Stage {
    pub(crate) fn start(self, enabled: bool) -> Timer {
        Timer(self, enabled.then(Instant::now))
    }

    pub(crate) fn record(self, duration: std::time::Duration) {
        STAGE_NS[self as usize].fetch_add(duration.as_nanos() as u64, Relaxed);
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(t) = self.1 {
            self.0.record(t.elapsed());
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Stages([u64; STAGES]);
impl Stages {
    pub(crate) fn now() -> Self {
        Self(STAGE_NS.each_ref().map(|n| n.load(Relaxed)))
    }
    pub(crate) fn line(self, previous: Self, frames: u64) -> String {
        use std::fmt::Write;
        let mut line = String::new();
        for (i, label) in LABELS.iter().enumerate() {
            let us = (self.0[i] - previous.0[i]) / frames / 1000;
            write!(line, " {label}_us={us}").unwrap();
        }
        line
    }
}

pub(crate) struct Sample {
    release: crate::host::release_batches::Detail,
    reaper: crate::host::reaper_meter::Sample,
    stages: Stages,
    counts: [u64; N],
    mip: [u64; 2],
    pipelines: [u64; 4],
    waits: Option<[u64; 3]>,
    writer: crate::pipeline::Pressure,
    idle: Option<u64>,
}

impl Sample {
    pub(crate) fn now() -> Self {
        Self {
            release: crate::host::release_batches::Detail::now(),
            reaper: crate::host::reaper_meter::Sample::now(),
            stages: Stages::now(),
            counts: TOTAL.each_ref().map(|n| n.load(Relaxed)),
            mip: crate::mips::creation::submit_counts(),
            pipelines: crate::pipeline::host_counts(),
            waits: crate::pipeline::wait_totals(),
            writer: crate::pipeline::pressure(),
            idle: crate::host::detail_gpu_idle(),
        }
    }

    pub(crate) fn line(&self, before: &Self, interval_us: u64) -> String {
        let d = |f: Field| self.counts[f as usize] - before.counts[f as usize];
        let gpu = self.idle.zip(before.idle).map_or_else(
            || "unknown".to_owned(),
            |(idle, was)| {
                interval_us
                    .saturating_sub(idle.saturating_sub(was))
                    .to_string()
            },
        );
        let [compiled, loaded, making, waiting] = self.pipelines;
        let waits = match (self.waits, before.waits) {
            (Some([count, ns, misses]), Some([c, n, m])) => format!(
                "pso_waits={} pso_wait_us={} pso_budget_misses={}", count - c, (ns - n) / 1000, misses - m
            ),
            _ => "pso_wait_diag=off".to_owned(),
        };
        let activity = format!(
            "pso_compiled={} pso_loaded={} pso_making={making} pso_waiting={waiting} {waits} \
             blob_queue_bytes={} blob_queue_waits={} blob_queue_drops={}",
            compiled - before.pipelines[0], loaded - before.pipelines[1],
            self.writer.bytes, self.writer.waits - before.writer.waits, self.writer.drops - before.writer.drops,
        );
        format!(
            "slow frame detail: submit_prepare_us={} mip_create_submit_us={} mip_created_submit={} gpu_busy_est_us={} present_us={} frame_wait_us={} full_buffer_pass_initial={} full_buffer_pass_change_overflow={} full_buffer_pass_release_overflow={} mips_lock_wait_us={} mips_lock_hold_us={} inline_shader_init_us={} inline_shader_inits={} inline_pipeline_us={} inline_pipelines={} {activity}{} {} {}",
            d(Submit),
            self.mip[0] - before.mip[0],
            self.mip[1] - before.mip[1],
            gpu,
            d(Present),
            d(FrameWait),
            d(Initial),
            d(Changes),
            d(Releases),
            d(MipsWait) / 1000,
            d(MipsHold) / 1000,
            d(Shader),
            d(Shaders),
            d(Pipeline),
            d(Pipelines),
            self.stages.line(before.stages, 1),
            self.reaper.line(before.reaper),
            self.release.line(&before.release),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn threshold_defaults_and_fractional_milliseconds() {
        assert_eq!(parse_threshold(None), 45_000);
        assert_eq!(parse_threshold(Some(" 16.67 ")), 16_670);
        for bad in ["", "oops", "NaN", "inf", "-1", "0", "1e30"] {
            assert_eq!(parse_threshold(Some(bad)), 45_000);
        }
    }

    #[test]
    fn off_neither_reads_a_clock_nor_records() {
        assert_eq!(
            timed(false, || panic!("clock"), |_| panic!("record"), || 7),
            7
        );
    }
    #[test]
    fn detail_reports_interval_deltas_not_totals() {
        let sample = |n, idle| Sample {
            release: Default::default(),
            reaper: Default::default(),
            stages: Stages([n * 1000; STAGES]),
            counts: [n; N],
            mip: [n; 2],
            pipelines: [n; 4],
            waits: Some([n, n * 1000, n]),
            writer: crate::pipeline::Pressure { bytes: n, waits: n, drops: n },
            idle,
        };
        let line = sample(7000, Some(112)).line(&sample(5000, Some(12)), 500);
        for field in [
            "submit_prepare_us",
            "texture_drain_us",
            "mip_send_us",
            "due_linger_us",
            "card_before_us",
            "mip_create_submit_us",
            "mip_created_submit",
            "present_us",
            "frame_wait_us",
            "full_buffer_pass_initial",
            "full_buffer_pass_change_overflow",
            "full_buffer_pass_release_overflow",
            "inline_shader_init_us",
            "inline_shader_inits",
            "inline_pipeline_us",
            "inline_pipelines",
            "pso_compiled", "pso_loaded", "pso_waits", "pso_wait_us", "pso_budget_misses",
            "blob_queue_waits", "blob_queue_drops",
        ] {
            assert!(line.contains(&format!("{field}=2000")), "{field}: {line}");
        }
        assert!(line.contains("mips_lock_wait_us=2 mips_lock_hold_us=2"));
        assert!(line.contains("gpu_busy_est_us=400"));
        assert!(line.contains("pso_making=7000 pso_waiting=7000"));
        assert!(line.contains("blob_queue_bytes=7000"));
        assert!(
            sample(0, None)
                .line(&sample(0, None), 500)
                .contains("gpu_busy_est_us=unknown")
        );
    }
}
