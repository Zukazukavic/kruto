//! Optional present-to-present activity. Durations are charged on completion:
//! concurrent threads' totals can exceed wall time. Inline pipeline time
//! includes its shader initializers. Never reset the periodic meter's counters.
use std::sync::{
    Once,
    atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
};
use std::time::Instant;

static ON: AtomicBool = AtomicBool::new(false);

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

pub(crate) struct Sample {
    counts: [u64; N],
    mip: [u64; 2],
    idle: Option<u64>,
}

impl Sample {
    pub(crate) fn now() -> Self {
        Self {
            counts: TOTAL.each_ref().map(|n| n.load(Relaxed)),
            mip: crate::mips::creation::submit_counts(),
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
        format!(
            "slow frame detail: submit_prepare_us={} mip_create_submit_us={} mip_created_submit={} gpu_busy_est_us={} present_us={} frame_wait_us={} full_buffer_pass_initial={} full_buffer_pass_change_overflow={} full_buffer_pass_release_overflow={} mips_lock_wait_us={} mips_lock_hold_us={} inline_shader_init_us={} inline_shader_inits={} inline_pipeline_us={} inline_pipelines={}",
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
            d(Pipelines)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            counts: [n; N],
            mip: [n; 2],
            idle,
        };
        let line = sample(7000, Some(112)).line(&sample(5000, Some(12)), 500);
        for field in [
            "submit_prepare_us",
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
        ] {
            assert!(line.contains(&format!("{field}=2000")), "{field}: {line}");
        }
        assert!(line.contains("mips_lock_wait_us=2 mips_lock_hold_us=2"));
        assert!(line.contains("gpu_busy_est_us=400"));
        assert!(
            sample(0, None)
                .line(&sample(0, None), 500)
                .contains("gpu_busy_est_us=unknown")
        );
    }
}
