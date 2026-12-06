//! Inspect CPU-visible dispatch state before replay touches a selected batch. The
//! serial selects an observation; the copied bytes identify the stage across runs.
use super::{
    bindless::buffer_view, compute::view_index_at, draw::pipeline_data, rootblock::RootArgs,
};
use crate::d3d12::{command::Command, descriptor::view_at};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};

struct Config {
    serials: BTreeSet<u64>,
    dir: PathBuf,
}
static CONFIG: LazyLock<Option<Config>> = LazyLock::new(|| {
    let raw = std::env::var_os("NATIV64_CAPTURE_BEFORE_CS")?;
    let serials = raw.to_str().and_then(|v| {
        v.split(',')
            .map(str::parse)
            .collect::<Result<BTreeSet<u64>, _>>()
            .ok()
    });
    let dir = std::env::var_os("NATIV64_CAPTURE_DIR").filter(|d| !d.is_empty());
    match (serials, dir) {
        (Some(serials), Some(dir)) => Some(Config {
            serials,
            dir: dir.into(),
        }),
        _ => {
            eprintln!("capture requires decimal pipeline serials and a new NATIV64_CAPTURE_DIR");
            std::process::exit(2)
        }
    }
});

pub(super) fn before_replay(lists: &[Vec<Command>]) {
    let Some(cfg) = CONFIG.as_ref() else { return };
    match capture(lists, Some(&cfg.serials), &cfg.dir) {
        Ok(false) => (),
        Ok(true) => {
            eprintln!("nativ64-gpu: capture complete; selected batch NOT submitted");
            std::process::exit(0)
        }
        Err(e) => {
            eprintln!("nativ64-gpu: capture failed: {e}; selected batch NOT submitted");
            std::process::exit(2)
        }
    }
}

/// After a failed submission: every direct compute dispatch of its lists, into the new
/// directory `NATIV64_FAILED_SUBMIT_DIR` (nothing without it). The lists are the ones that
/// were recorded, so `(list, command)` matches the failed-submission trail.
pub(super) fn after_failure(lists: &[Vec<Command>]) {
    let Some(dir) = std::env::var_os("NATIV64_FAILED_SUBMIT_DIR").filter(|d| !d.is_empty()) else {
        return;
    };
    match capture(lists, None, Path::new(&dir)) {
        Ok(found) => {
            eprintln!("nativ64-gpu: failed submission captured (compute dispatches: {found})")
        }
        Err(e) => eprintln!("nativ64-gpu: failed submission not captured: {e}"),
    }
}

/// `serials`: None captures every compute dispatch.
fn capture(
    lists: &[Vec<Command>],
    serials: Option<&BTreeSet<u64>>,
    dir: &Path,
) -> io::Result<bool> {
    let mut log = None;
    let mut copied = BTreeSet::new();
    for (li, list) in lists.iter().enumerate() {
        let mut pipe = 0;
        let mut start = 0;
        for (ci, c) in list.iter().enumerate() {
            match c {
                Command::ClearState { pipeline } => {
                    pipe = *pipeline;
                    start = ci + 1;
                }
                Command::SetPipeline { pipeline } => pipe = *pipeline,
                Command::Dispatch { x, y, z, .. } if pipe != 0 => {
                    // SAFETY: same queue-owned pipeline reference used by try_dispatch.
                    let Some(pd) = (unsafe { pipeline_data(pipe) }) else {
                        continue;
                    };
                    if serials.is_some_and(|s| !s.contains(&pd.serial)) || pd.graphics.is_some() {
                        continue;
                    }
                    if log.is_none() {
                        fs::DirBuilder::new().mode(0o700).create(dir)?;
                        log = Some(fs::File::create_new(dir.join("dispatches.txt"))?);
                    }
                    let out = log.as_mut().unwrap();
                    let stage = pd
                        .stages
                        .iter()
                        .find(|s| s.name == "compute")
                        .ok_or_else(|| io::Error::other("missing compute stage"))?;
                    let key = crate::shader::fnv1a64(&stage.bytes);
                    if copied.insert(pd.serial) {
                        fs::File::create_new(dir.join(format!("{}-{key:016x}.dxbc", pd.serial)))?
                            .write_all(&stage.bytes)?;
                    }
                    writeln!(
                        out,
                        "list={li} command={ci} serial={} fnv={key:016x} bytes={} groups=[{x},{y},{z}]",
                        pd.serial,
                        stage.bytes.len()
                    )?;
                    let mut args = RootArgs::compute();
                    for prior in &list[start..ci] {
                        args.apply(prior);
                    }
                    writeln!(
                        out,
                        "  CPU root views={:x?} tables={:x?} constants={:x?}",
                        args.views, args.tables, args.constants
                    )?;
                    let shader = crate::shader::parse(&stage.bytes);
                    let Some(rec) = shader.as_ref().ok().and_then(|s| s.record()) else {
                        writeln!(out, "  no native reflection")?;
                        continue;
                    };
                    for u in rec.used.iter().filter(|u| u.root_type == 3) {
                        let off = u64::from(u.table_offset) * 4;
                        let idx = args
                            .tables
                            .get(&u32::from(u.root_slot))
                            .and_then(|a| a.checked_add(off))
                            .and_then(view_index_at);
                        let view = idx.and_then(view_at);
                        let range = view.as_ref().and_then(buffer_view);
                        writeln!(
                            out,
                            "  kind={} slot={} +{off} registry={idx:?} CPU_buffer(format,base,bytes,stride)={range:x?}",
                            u.kind, u.root_slot
                        )?;
                    }
                }
                _ => (),
            }
        }
    }
    Ok(log.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d12::pipeline::{PIPELINE_IIDS, PipelineData, create_compute};
    #[test]
    fn captures_only_matching_dispatches_before_replay() {
        let blob = b"synthetic-stage";
        let mut desc = [0u8; 24];
        desc[8..16].copy_from_slice(&(blob.as_ptr() as u64).to_le_bytes());
        desc[16..].copy_from_slice(&(blob.len() as u64).to_le_bytes());
        let mut obj = std::ptr::null_mut();
        // SAFETY: the local description owns valid bytes through pipeline creation.
        assert_eq!(
            unsafe {
                create_compute(
                    std::ptr::null_mut(),
                    desc.as_ptr(),
                    &PIPELINE_IIDS[0],
                    &mut obj,
                )
            },
            0
        );
        let pipe = obj as usize;
        let serial = unsafe { pipeline_data(pipe).unwrap() }.serial;
        let go = || Command::Dispatch {
            x: 7,
            y: 2,
            z: 1,
            flags: 0,
        };
        let lists = vec![
            vec![
                Command::SetPipeline { pipeline: pipe },
                Command::RootTable {
                    compute: true,
                    slot: 2,
                    handle: 42,
                },
                go(),
                Command::ClearState { pipeline: pipe },
                go(),
            ],
            vec![go()],
        ];
        let dir =
            std::env::temp_dir().join(format!("nativ64-cs-test-{}-{serial}", std::process::id()));
        assert!(!capture(&lists, Some(&BTreeSet::new()), &dir).unwrap());
        let ids = BTreeSet::from([serial]);
        assert!(capture(&lists, Some(&ids), &dir).unwrap());
        let log = fs::read_to_string(dir.join("dispatches.txt")).unwrap();
        assert_eq!(log.matches("groups=[7,2,1]").count(), 2);
        assert!(
            log.contains("tables={2: 2a} constants={}") && log.contains("tables={} constants={}")
        );
        let name = format!("{serial}-{:016x}.dxbc", crate::shader::fnv1a64(blob));
        assert_eq!(fs::read(dir.join(name)).unwrap(), blob);
        assert_eq!(
            capture(&lists, Some(&ids), &dir).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::remove_dir_all(&dir).unwrap();
        // no selection: the failed-submission capture takes every compute dispatch
        assert!(capture(&lists, None, &dir).unwrap());
        let all = fs::read_to_string(dir.join("dispatches.txt")).unwrap();
        assert_eq!(all.matches("groups=[7,2,1]").count(), 2);
        fs::remove_dir_all(dir).unwrap();
        unsafe {
            crate::xobj::XObject::<PipelineData>::release(obj);
        }
    }
}
