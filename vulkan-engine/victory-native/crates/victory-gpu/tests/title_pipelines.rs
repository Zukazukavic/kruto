//! The title's own pipelines on the direct host, from the pipeline book a reference-host run
//! keeps (`VICTORY_PIPELINE_BOOK=1`). The title's code stays out of git: the book is read from
//! `VICTORY_TITLE_PIPELINES` (the folder with `known-shaders.bin` and `known-pipelines.bin`,
//! normally `~/.local/state/nativ64-launcher/victory-cache/pipelines`), and every case skips
//! without it.
//!
//! Cases:
//! - `structure_builder_left_out`: compute pipeline `eaaf3a4f6c87b080`, the program that ended
//!   title run 5 (2026-12-06): `pipeline/raw-address-control-flow` failed its creation and the
//!   title threw. It is a stage of the console's ray-tracing structure builder (its root
//!   parameters spilled to memory). Planned, it is left out as `structure-builder-off`; created
//!   on a device through the PSO stream, the title gets a pipeline (S_OK, not null), and a
//!   dispatch with it is left out and counted.
//! - census (`VICTORY_CENSUS=1`): every pipeline in the book through the planner. Prints the
//!   counts per reason, all and those `early-pipelines.txt` lists (drawn with in earlier runs),
//!   and the pipelines per reason; with `VICTORY_CENSUS_OUT=<file>`, one line per pipeline
//!   (`key used kind rooted verdict names`). `VICTORY_CENSUS_JOBS` threads (default 8),
//!   `VICTORY_CENSUS_WAVE` the host's widest wave (default 32, the RTX 5090's).
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::ptr;
use victory_gpu::{device, object::Object, pipeline::census};

type Obj = *const Object;
unsafe fn method<T: Copy>(object: Obj, slot: usize) -> T {
    let table = unsafe { object.cast::<*const usize>().read() };
    unsafe { std::mem::transmute_copy(&*table.add(slot)) }
}
const IUNKNOWN: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];

fn counted(name: &str) -> u64 {
    victory_gpu::vulkan::unsupported_counts().get(name).copied().unwrap_or_default()
}

/// The pipeline stream of a compute program: root signature (subobject 0), compute shader (6).
fn stream(root: Obj, code: &[u8]) -> Vec<u64> {
    vec![0, root as u64, 6, code.as_ptr() as u64, code.len() as u64]
}

fn builder(dir: &std::path::Path) -> Result<bool> {
    let Some((stage, code)) = census::shader(dir, "eaaf3a4f6c87b080") else {
        println!("SKIP title_pipelines_structure_builder_left_out: eaaf3a4f6c87b080 not in the book");
        return Ok(false);
    };
    ensure!(stage == "compute", "stage {stage}");
    let planned = census::compute(&code);
    ensure!(planned.rooted, "the container carries its root signature");
    ensure!(
        planned.verdict.as_ref().err().map(String::as_str) == Some("structure-builder-off"),
        "verdict {:?}",
        planned.verdict
    );

    let mut dev = ptr::null();
    let hr = unsafe {
        victory_gpu::vulkan::create_device(ptr::null(), &device::CHECKED_VERSION, &device::IID, &mut dev)
    };
    if hr != 0 {
        println!("SKIP title_pipelines_structure_builder_left_out (device part): no device ({hr:#x})");
        return Ok(true);
    }
    let dev: Obj = dev.cast();
    unsafe {
        let mut root: Obj = ptr::null();
        let create_root: extern "win64" fn(Obj, u32, *const u8, usize, *const [u8; 16], *mut Obj) -> i32 =
            method(dev, 16);
        let hr = create_root(dev, 0, code.as_ptr(), code.len(), &IUNKNOWN, &mut root);
        ensure!(hr == 0 && !root.is_null(), "root signature {hr:#x}");
        let before = [counted("pipeline/structure-builder-off"), counted("list/dispatch-without-pipeline")];
        let s = stream(root, &code);
        let desc = [s.len() * 8, s.as_ptr() as usize];
        let mut pso: Obj = ptr::null();
        let create: extern "win64" fn(Obj, *const [usize; 2], *const [u8; 16], *mut Obj) -> i32 = method(dev, 86);
        let hr = create(dev, &desc, &IUNKNOWN, &mut pso);
        ensure!(hr == 0 && !pso.is_null(), "pipeline creation {hr:#x}, {pso:?}");
        ensure!(counted("pipeline/structure-builder-off") == before[0] + 1, "not counted as left out");

        let mut allocator: Obj = ptr::null();
        let create_allocator: extern "win64" fn(Obj, u32, *const [u8; 16], *mut Obj) -> i32 = method(dev, 9);
        ensure!(create_allocator(dev, 0, &IUNKNOWN, &mut allocator) == 0, "allocator");
        let mut list: Obj = ptr::null();
        let create_list: extern "win64" fn(Obj, u32, u32, Obj, Obj, *const [u8; 16], *mut Obj) -> i32 =
            method(dev, 12);
        ensure!(create_list(dev, 0, 0, allocator, pso, &IUNKNOWN, &mut list) == 0, "list");
        let dispatch: extern "win64" fn(Obj, u32, u32, u32) = method(list, 14);
        dispatch(list, 1, 1, 1);
        ensure!(
            counted("list/dispatch-without-pipeline") == before[1] + 1,
            "the dispatch was not left out and counted"
        );
        let close: extern "win64" fn(Obj) -> i32 = method(list, 9);
        ensure!(close(list) == 0, "close");
        ensure!(victory_gpu::vulkan::healthy(), "the queue stopped");
    }
    Ok(true)
}

fn run_census(dir: &std::path::Path) -> Result<()> {
    let wave = std::env::var("VICTORY_CENSUS_WAVE").ok().and_then(|v| v.parse().ok()).unwrap_or(32);
    victory_shader::emit::set_host_max_wave(wave);
    victory_shader::emit::set_host_rdna(false);
    let jobs = std::env::var("VICTORY_CENSUS_JOBS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
    let used = census::used(dir);
    let began = std::time::Instant::now();
    let all = census::run(dir, jobs, &|n, total| eprintln!("census {n}/{total}"))?;
    let mut reasons: BTreeMap<String, [usize; 4]> = BTreeMap::new();
    let mut examples: BTreeMap<String, Vec<&census::Pipeline>> = BTreeMap::new();
    let (mut planned, mut planned_used, mut used_found) = (0, 0, 0);
    for p in &all {
        let is_used = used.contains(&p.key);
        used_found += usize::from(is_used);
        match &p.verdict {
            Ok(()) => {
                planned += 1;
                planned_used += usize::from(is_used);
            }
            Err(why) => {
                let r = reasons.entry(why.clone()).or_default();
                r[0] += 1;
                r[1] += usize::from(is_used);
                r[2] += usize::from(p.compute);
                r[3] += usize::from(p.compute && is_used);
                examples.entry(why.clone()).or_default().push(p);
            }
        }
    }
    println!(
        "census: {} pipelines ({} listed as drawn with, {} of them in the book), {:.0} s, wave {wave}",
        all.len(),
        used.len(),
        used_found,
        began.elapsed().as_secs_f64()
    );
    println!("census: planned {planned} (drawn with: {planned_used})");
    println!("census: unrooted {}", all.iter().filter(|p| !p.rooted).count());
    let mut order: Vec<_> = reasons.iter().collect();
    order.sort_by_key(|(_, n)| std::cmp::Reverse((n[1], n[0])));
    println!("census: reason | all | drawn with | compute | compute drawn with");
    for (why, n) in &order {
        println!("census: {why} | {} | {} | {} | {}", n[0], n[1], n[2], n[3]);
    }
    for (why, _) in &order {
        let list = &examples[*why];
        let mut shown: Vec<&&census::Pipeline> = list.iter().filter(|p| used.contains(&p.key)).collect();
        shown.extend(list.iter().filter(|p| !used.contains(&p.key)));
        for p in shown.iter().take(12) {
            println!(
                "census-example: {why} {} {} {}",
                if used.contains(&p.key) { "drawn" } else { "-" },
                p.key,
                p.names
            );
        }
    }
    if let Some(out) = std::env::var_os("VICTORY_CENSUS_OUT") {
        let mut text = String::new();
        for p in &all {
            text.push_str(&format!(
                "{} {} {} {} {} {}\n",
                p.key,
                if used.contains(&p.key) { "drawn" } else { "-" },
                if p.compute { "compute" } else { "graphics" },
                if p.rooted { "rooted" } else { "unrooted" },
                match &p.verdict {
                    Ok(()) => "planned".to_owned(),
                    Err(e) => e.replace(' ', "_"),
                },
                p.names
            ));
        }
        std::fs::write(&out, text).context("VICTORY_CENSUS_OUT")?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let Some(dir) = std::env::var_os("VICTORY_TITLE_PIPELINES").map(std::path::PathBuf::from) else {
        println!("SKIP title_pipelines: VICTORY_TITLE_PIPELINES is not set");
        return Ok(());
    };
    if std::env::var_os("VICTORY_CENSUS").is_some_and(|v| v == "1") {
        return run_census(&dir);
    }
    match builder(&dir) {
        Ok(true) => println!("PASS title_pipelines_structure_builder_left_out"),
        Ok(false) => {}
        Err(e) => {
            eprintln!("FAIL title_pipelines_structure_builder_left_out: {e:#}");
            std::process::exit(1);
        }
    }
    Ok(())
}
