//! Offline: what the direct Vulkan host makes of every pipeline the title is known to create.
//!
//! Reads the pipeline book a reference-host run keeps (`VICTORY_PIPELINE_BOOK=1`:
//! `known-shaders.bin` and `known-pipelines.bin`, [`super::super::known`]) and puts each
//! pipeline through [`plan_for`], the planner [`create`] uses, without a device: the
//! translation, the descriptor and raw-address proofs and the graphics state. A pipeline the
//! planner refuses is one the title gets without a plan, and whose draws or dispatches are left
//! out.
//!
//! What it cannot see, and how it stands in for it:
//! - the root signature: the book does not keep it. The title's containers carry their root
//!   signature (`RTS0`), and the census plans against that one (the compute program's, else the
//!   vertex program's, else the pixel program's). A pipeline whose containers carry none is
//!   planned without one ([`Rooted::Unknown`]): what depends on it is not checked;
//! - the stream: the book keeps the stages and the graphics state, not the subobjects, so
//!   stream refusals (`pipeline-stream-*`, `pipeline-subobject-<n>`) are not seen;
//! - formats: the book keeps the reference host's PC formats, where this host reads the
//!   console's;
//! - the Vulkan side (dxil-spirv conversion, the driver's pipeline): made on the pipeline worker
//!   after creation; a failure there leaves the draws out at execution
//!   (`execute/*-pipeline-unavailable`), and is not part of this census.
use super::*;
use std::collections::HashSet;
use std::path::Path;

/// One pipeline of the book.
pub struct Pipeline {
    /// Its key, 32 hex digits, as `early-pipelines.txt` lists it.
    pub key: String,
    /// Its shaders, `<stage>:<hash>` joined by `+`.
    pub names: String,
    pub compute: bool,
    /// Whether the root signature it was planned against came from one of its containers.
    pub rooted: bool,
    /// `Ok`, or why it is left out (the reason [`plan_for`] gives, or `root/<reason>` when its
    /// root signature would be refused at creation).
    pub verdict: Result<(), String>,
}

/// Every pipeline in the book in `dir`, planned on `jobs` threads; `progress` is told how many
/// are done, of how many, now and then.
pub fn run(dir: &Path, jobs: usize, progress: &(dyn Fn(usize, usize) + Sync)) -> anyhow::Result<Vec<Pipeline>> {
    let shaders = std::fs::read(dir.join("known-shaders.bin")).context("known-shaders.bin")?;
    let mut places = HashMap::new();
    super::super::known::walk_shaders(dir, |_, hash, at, len| {
        places.insert(hash, (at as usize, len as usize));
    });
    let mut entries = Vec::new();
    super::super::known::walk_pipelines(dir, |_, bytes| entries.push(bytes.to_vec()));
    let total = entries.len();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(Vec::with_capacity(total));
    std::thread::scope(|scope| {
        for _ in 0..jobs.max(1) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(entry) = entries.get(i) else { break };
                    let mut read = |hash: &[u8; 32]| {
                        let &(at, len) = places.get(hash)?;
                        shaders.get(at..at + len).map(<[u8]>::to_vec)
                    };
                    let key: String = entry.iter().take(16).map(|b| format!("{b:02x}")).collect();
                    let one = match super::super::known::parse(entry, &mut read) {
                        Some((shaders, g)) => verdict(key, &shaders, g.map(|g| *g)),
                        None => Pipeline {
                            key,
                            names: String::new(),
                            compute: false,
                            rooted: false,
                            verdict: Err("unreadable-book-entry".into()),
                        },
                    };
                    out.lock().unwrap_or_else(|e| e.into_inner()).push((i, one));
                    let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    if n % 1000 == 0 {
                        progress(n, total);
                    }
                }
            });
        }
    });
    let mut out = out.into_inner().unwrap_or_else(|e| e.into_inner());
    out.sort_by_key(|(i, _)| *i);
    Ok(out.into_iter().map(|(_, p)| p).collect())
}

/// One pipeline through [`plan_for`], as [`create`] would plan it.
fn verdict(key: String, shaders: &[Arc<Shader>], g: Option<GraphicsState>) -> Pipeline {
    let compute = g.is_none();
    // What a stream with these stages would have said (`Stream::check`).
    let mut seen = 1u32;
    for s in shaders {
        seen |= match s.stage {
            "vertex" => 1 << 1,
            "pixel" => 1 << 2,
            "domain" => 1 << 3,
            "hull" => 1 << 4,
            "geometry" => 1 << 5,
            "compute" => 1 << 6,
            "amplification" => 1 << 23,
            "mesh" => 1 << 24,
            _ => 0,
        };
    }
    let names = names(shaders).to_string();
    let carrier = ["compute", "vertex", "pixel"]
        .iter()
        .find_map(|stage| {
            shaders.iter().find(|s| s.stage == *stage).filter(|s| {
                Container::parse(&s.container).is_ok_and(|c| c.part(FourCC::RTS0).is_some())
            })
        });
    let layout = match carrier.map(|s| crate::root::vulkan::Layout::parse(&s.container)) {
        Some(Err(e)) => {
            return Pipeline { key, names, compute, rooted: true, verdict: Err(format!("root/{e}")) };
        }
        Some(Ok(layout)) => Some(layout),
        None => None,
    };
    let root = match &layout {
        Some(l) => Rooted::Given(Some(l)),
        None => Rooted::Unknown,
    };
    let verdict = plan_for(shaders, g.unwrap_or_default(), seen, root).map(drop);
    Pipeline { key, names, compute, rooted: layout.is_some(), verdict }
}

/// The keys listed in `early-pipelines.txt` in `dir`: the pipelines earlier runs drew with.
pub fn used(dir: &Path) -> HashSet<String> {
    std::fs::read_to_string(dir.join("early-pipelines.txt"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The container in the book in `dir` whose hash begins with `hash` (16 hex digits, as the logs
/// name shaders), with its stage.
pub fn shader(dir: &Path, hash: &str) -> Option<(&'static str, Vec<u8>)> {
    const STAGES: [&str; 8] = ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];
    let mut found = None;
    super::super::known::walk_shaders(dir, |stage, full, at, len| {
        if found.is_none() && blake3::Hash::from_bytes(full).to_hex().starts_with(hash) {
            found = Some((stage, at, len));
        }
    });
    let (stage, at, len) = found?;
    let mut file = std::fs::File::open(dir.join("known-shaders.bin")).ok()?;
    let mut bytes = vec![0; len as usize];
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(at)).ok()?;
    std::io::Read::read_exact(&mut file, &mut bytes).ok()?;
    Some((STAGES.get(usize::from(stage))?, bytes))
}

/// [`plan_for`]'s verdict on a compute pipeline of `container` alone, planned against the root
/// signature the container carries (as [`run`] plans it).
pub fn compute(container: &[u8]) -> Pipeline {
    verdict(String::new(), &[super::super::shader("compute", container)], None)
}
