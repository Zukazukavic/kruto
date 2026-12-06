//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    direct_stage: OnceLock<Result<vulkan::ShaderStage, String>>,
    /// Its part in the stand-in for the indirect light.
    #[cfg(host_d3d12)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// A pixel program's part in a mirror's view ([`crate::mirror`]).
    #[cfg(host_d3d12)]
    pub(crate) mirror: Option<crate::mirror::Part>,
    #[cfg(host_d3d12)]
    translated: OnceLock<Option<Translated>>,
    /// A pixel shader translated for draws under the console's sample mask
    /// ([`Shader::masked`]).
    #[cfg(host_d3d12)]
    masked: bool,
    #[cfg(host_d3d12)]
    masked_twin: OnceLock<Arc<Shader>>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table and the pipeline library keep in memory:
/// containers and their bytes, translations and their bytes, the bytes of
/// the library's file (kept whole while the library lives) and what its
/// last save wrote.
#[cfg(host_d3d12)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// The shared container for `bytes`.
pub(crate) fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: bytes.to_vec(),
                #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
                direct_stage: OnceLock::new(),
                #[cfg(host_d3d12)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(host_d3d12)]
                mirror: (stage == "pixel").then(|| crate::mirror::part_of(bytes)).flatten(),
                #[cfg(host_d3d12)]
                translated: OnceLock::new(),
                #[cfg(host_d3d12)]
                masked: false,
                #[cfg(host_d3d12)]
                masked_twin: OnceLock::new(),
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
#[cfg(host_d3d12)]
pub(crate) struct Translated {
    pub(crate) host: victory_shader::emit::HostShader,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    /// Whether the shader's code can store to buffer memory ([`classify_stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`classify_stores`]).
    pub(crate) stores_by_address: bool,
    /// Whether it can store anywhere a later command may read, textures
    /// included ([`classify_stores`]).
    pub(crate) writes: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
}

#[cfg(host_d3d12)]
impl Shader {
    /// This pixel shader as translated for draws under the console's sample
    /// mask (`victory_shader::emit::with_pixel_mask`): another shader to
    /// pipelines and the pipeline library (its hash ends in "-mask"). The
    /// twin keeps its part in a mirror's view: the same program.
    pub(crate) fn masked(&self) -> Arc<Shader> {
        self.masked_twin
            .get_or_init(|| {
                Arc::new(Shader {
                    stage: self.stage,
                    hash: format!("{}-mask", self.hash),
                    container: self.container.clone(),
                    #[cfg(feature = "direct-vulkan")]
                    direct_stage: OnceLock::new(),
                    ambient: None,
                    mirror: self.mirror,
                    translated: OnceLock::new(),
                    masked: true,
                    masked_twin: OnceLock::new(),
                })
            })
            .clone()
    }

    /// The container as the title gave it (`crate::stalldump`).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn container(&self) -> &[u8] {
        &self.container
    }

    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let done = translate_as(&self.container, self.masked);
                // `VICTORY_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                if let Ok(t) = &done {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader translated"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader does not translate; its pipelines' draws are dropped"
                    ),
                }
                done.ok()
            })
            .as_ref()
    }
}

#[cfg(host_d3d12)]
impl Shader {
    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<victory_shader::NativeProgram>> {
        use victory_shader::{Container, FourCC};
        let c = Container::parse(&self.container).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        victory_shader::native_programs(part.data).ok()
    }
}

#[cfg(host_d3d12)]
pub(crate) fn translate(container: &[u8]) -> Result<Translated, String> {
    translate_as(container, false)
}

/// [`translate`]; `masked`: a pixel shader's, for draws under the console's
/// sample mask ([`Shader::masked`]).
#[cfg(host_d3d12)]
fn translate_as(container: &[u8], masked: bool) -> Result<Translated, String> {
    use victory_shader::{Container, FourCC, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = if masked {
        crate::shader_cache::host_shader_masked(container)?
    } else {
        crate::shader_cache::host_shader(container)?
    };
    #[cfg(host_d3d12)]
    samplers::know(&host.static_samplers);
    // (One decoding of each program for the three: upstream #1096.)
    let (stores, stores_by_address, writes) = if programs.is_empty() {
        (true, true, true)
    } else {
        programs.iter().fold((false, false, false), |(s, a, w), program| {
            let (stores, by_address, image) = classify_stores(program);
            (s || stores, a || by_address, w || stores || image)
        })
    };
    let threads = programs.iter().find_map(|p| match &p.io {
        victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views);
    Ok(Translated {
        host,
        threads,
        used,
        tables,
        stores,
        stores_by_address,
        writes,
        picks: Default::default(),
    })
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline (a stage "still being made" would be a
/// dropped stage). The first builder dispatch queues them all for the
/// pipeline workers and waits for them within a budget per frame
/// ([`builder_wait`]), holding no lock; if they are not all made by then the
/// builder is off for that frame (all of it, to the frame's end) and is looked
/// at again in the next. While one cannot be made the builder
/// is off; it is looked at again when the title creates another. A stage
/// that could not be bound stops the stages after it for the rest of that
/// frame and the next ([`builder_rests`]); it turned the builder off for the
/// rest of the run at first.
///
/// shortcut: and only with `VICTORY_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(host_d3d12)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// One could not be made, of so many (0: none).
    off: usize,
    /// No stage runs before this frame.
    rests: u64,
    /// The frame the programs were waited for in, and when its wait ends: one
    /// deadline for all the threads that dispatch in it.
    waited: Option<(u64, std::time::Instant)>,
    /// The builder was not whole at the end of this frame's wait: off for all
    /// of the frame, even if the last program is made a moment later (a frame
    /// whose first stages were dropped must not run its last ones).
    declined: Option<u64>,
}

#[cfg(host_d3d12)]
impl Builder {
    const fn new() -> Self {
        Builder { pipelines: Vec::new(), whole: false, off: 0, rests: 0, waited: None, declined: None }
    }
}

#[cfg(host_d3d12)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder::new());

/// How the first dispatch of the structure builder gets its programs.
#[cfg(host_d3d12)]
enum BuilderWait {
    /// Made by the dispatching thread, one after the other, with the builder's
    /// lock held (the old behaviour).
    OnTheSpot,
    /// Queued for the workers; waited for at most this long per frame.
    Budget(std::time::Duration),
}

/// `VICTORY_BVH_BUILDER_WAIT_MS` (default 2000; 0: queue and answer "off"
/// without waiting) is the wait per title frame for the 53 programs of the
/// structure builder, all threads together. `VICTORY_BVH_BUILDER_ON_THE_SPOT=1`
/// restores the old behaviour. Read only with `VICTORY_BVH_BUILDER=1`
/// ([`builder_runs`] returns before it otherwise).
///
/// On by default with the builder, against the rule that a risky change
/// starts off: the old behaviour is what ends the run. On a cold pipeline
/// cache the first dispatch made the 53 programs on the title's recording
/// thread, one after the other and holding the builder's lock (up to 0.4 s of
/// translation and 3.4 s of the driver's compile each); the title's recording
/// threads stood still for ~30 s and its watchdog (30 s without the end of a
/// frame) aborted the process. The new behaviour changes nothing once the
/// programs are made (a warm cache, or a run after one that listed them as
/// used), and before that it costs the builder some frames off, which it was
/// off for anyway. (Upstream PR #1046, 360f7702.)
#[cfg(host_d3d12)]
fn builder_wait() -> &'static BuilderWait {
    static WAIT: OnceLock<BuilderWait> = OnceLock::new();
    WAIT.get_or_init(|| {
        if std::env::var_os("VICTORY_BVH_BUILDER_ON_THE_SPOT").is_some_and(|v| v == "1") {
            return BuilderWait::OnTheSpot;
        }
        let millis = std::env::var("VICTORY_BVH_BUILDER_WAIT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(2000);
        BuilderWait::Budget(std::time::Duration::from_millis(millis))
    })
}

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(host_d3d12)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use victory_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| victory_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(victory_shader::spill::is_spilled))
}

/// `VICTORY_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(host_d3d12)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(host_d3d12)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(host_d3d12)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// `VICTORY_BVH_BUILDER=1`.
#[cfg(host_d3d12)]
pub(crate) fn builder_allowed() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1"))
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(host_d3d12)]
pub(crate) fn builder_runs() -> bool {
    if !builder_allowed() {
        return false;
    }
    match builder_wait() {
        BuilderWait::OnTheSpot => builder_runs_on_the_spot(),
        BuilderWait::Budget(budget) => builder_check(&BUILDER, crate::frame::current(), *budget),
    }
}

/// [`builder_runs`] with the programs queued for the workers and waited for
/// within `budget` of frame `frame`; `state` is not held while waiting.
#[cfg(host_d3d12)]
fn builder_check(state: &Mutex<Builder>, frame: u64, budget: std::time::Duration) -> bool {
    let (pipelines, deadline) = {
        let mut b = state.lock().unwrap_or_else(|e| e.into_inner());
        if b.off == b.pipelines.len() || frame < b.rests || b.declined == Some(frame) {
            return false;
        }
        if b.whole {
            return true;
        }
        let deadline = match b.waited {
            Some((f, d)) if f == frame => d,
            _ => {
                let d = std::time::Instant::now() + budget;
                b.waited = Some((frame, d));
                d
            }
        };
        (b.pipelines.clone(), deadline)
    };
    let settled = make::settle(&pipelines, deadline);
    let mut b = state.lock().unwrap_or_else(|e| e.into_inner());
    // A program the title created while we waited was not waited for.
    let covered = b.pipelines.len() == pipelines.len();
    match settled {
        make::Settled::Missing(missing) => {
            // (As the old behaviour: off until the title creates another.)
            b.off = pipelines.len();
            let which: Vec<String> = missing.iter().map(|p| make::hashes(p)).collect();
            tracing::warn!(
                missing = which.len(),
                of = pipelines.len(),
                which = ?which,
                "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
            );
            false
        }
        make::Settled::Unfinished(n) => {
            b.declined = Some(frame);
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let said = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if said < 20 || said.is_power_of_two() {
                tracing::info!(
                    frame,
                    unfinished = n,
                    of = pipelines.len(),
                    budget_ms = budget.as_millis() as u64,
                    "the ray-tracing structure builder is off for this frame: its programs are still being made"
                );
            }
            false
        }
        make::Settled::Whole if !covered || b.declined == Some(frame) => {
            b.declined = Some(frame);
            false
        }
        make::Settled::Whole => {
            b.off = 0;
            if !b.whole {
                tracing::info!(
                    pipelines = pipelines.len(),
                    "the ray-tracing structure builder runs: all of its programs have host pipelines"
                );
            }
            b.whole = true;
            true
        }
    }
}

/// The old [`builder_runs`]: makes every program on this thread, holding
/// the builder's lock (`VICTORY_BVH_BUILDER_ON_THE_SPOT=1`).
#[cfg(host_d3d12)]
fn builder_runs_on_the_spot() -> bool {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return true;
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

/// What a console program can store to, from one decoding of its code:
/// buffer memory, memory through raw addresses, textures.
///
/// Buffer memory: it has a buffer, typed-buffer, scalar-memory, flat or
/// global store or atomic, or code that is not all known (an instruction of
/// those kinds outside our table, an indirect jump, code that does not
/// decode). Stores to textures (image instructions) and to the program's
/// own scratch memory do not count: neither reaches a buffer's host copy.
/// After upstream #413, which leaves scalar-memory stores out and counts
/// image stores.
///
/// Through raw addresses (`crate::memory`): a flat or global store or
/// atomic, or code that does not decode. The programs that only walk
/// ray-tracing structures do not, whatever they store through views.
///
/// Textures: an image store or atomic, or code that does not decode: with
/// the first, whether a later command may read what it wrote
/// (`crate::draw::quiet_waits`).
#[cfg(host_d3d12)]
fn classify_stores(program: &victory_shader::NativeProgram) -> (bool, bool, bool) {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return (true, true, true);
    };
    let (mut stores, mut by_address, mut image) = (false, false, false);
    for i in code.iter() {
        let name = i.name();
        let writes = || name.is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"));
        match i.encoding {
            Encoding::Flat | Encoding::Global if writes() => (stores, by_address) = (true, true),
            Encoding::Mubuf | Encoding::Mtbuf | Encoding::Smem if writes() => stores = true,
            Encoding::Sop1 if name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")) => stores = true,
            Encoding::Mimg if name.is_none_or(|n| n.contains("store") || n.contains("atomic")) => image = true,
            _ => {}
        }
        if stores && by_address && image {
            break;
        }
    }
    (stores, by_address, image)
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// Whether one of its containers is a program of the title's decoration
    /// bake, once asked ([`bakes`]).
    #[cfg(host_d3d12)]
    bake: OnceLock<bool>,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(host_d3d12)]
    host: Arc<make::Pending>,
    /// The host pipeline with its pixel shader translated for the console's
    /// sample mask, made on the first draw under one ([`host_pipeline_masked`]);
    /// `None` without a pixel shader.
    #[cfg(host_d3d12)]
    masked: OnceLock<Option<Arc<make::Pending>>>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(host_d3d12)]
    builder: bool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "first bind");
    }
    #[cfg(all(host_d3d12, feature = "diagnostics"))]
    crate::flash::first_bind(|| p.shaders.iter().map(|s| format!("{} {}", s.stage, s.hash)).collect::<Vec<_>>().join(", "));
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(host_d3d12)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// Whether one of the containers of the title pipeline `this` is a program
/// of the title's decoration bake (`crate::draw::bake_shader`; false for
/// none bound). Known at the bind, before any host pipeline is made, and
/// looked up once a pipeline: written-down lists ask at every bind
/// (`crate::list::thin`, `VICTORY_THIN_BAKE`). VIctory-NVIDIA PR #620.
#[cfg(host_d3d12)]
pub(crate) fn bakes(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let p = pipeline(this);
    *p.bake.get_or_init(|| p.shaders.iter().any(|s| crate::draw::bake_shader(s)))
}

/// The host pipeline of a title pipeline for a draw under the console's
/// sample mask: its pixel shader discards the pixels the mask leaves out
/// (`victory_shader::emit::with_pixel_mask`). `None` while it is being made
/// (its first use starts that) or when there is none; the draw then takes
/// [`host_pipeline`]. VIctory-NVIDIA PR #1407.
#[cfg(host_d3d12)]
pub(crate) fn host_pipeline_masked<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    let masked = p
        .masked
        .get_or_init(|| {
            let ps = p.shaders.iter().position(|s| s.stage == "pixel")?;
            let mut shaders = p.shaders.clone();
            shaders[ps] = shaders[ps].masked();
            let graphics = p.host.graphics.as_deref().map(|g| Box::new(g.clone()));
            MASKED_PIPELINES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(Arc::new(make::Pending::new(shaders, graphics)))
        })
        .as_ref()?;
    make::made_or_start(masked)
}

/// Title pipelines that were given a twin for draws under a sample mask
/// ([`host_pipeline_masked`]), since the start.
#[cfg(host_d3d12)]
pub(crate) static MASKED_PIPELINES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Host pipelines queued and not made yet.
#[cfg(host_d3d12)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Draws and dispatches asked of pipelines left out on purpose since the last
/// call (ray-tracing passes without the structure builder).
#[cfg(host_d3d12)]
pub(crate) fn take_left_out() -> u64 {
    make::take_left_out()
}

/// Draws and dispatches whose wait was skipped on repeat frames after
/// exhausting an earlier frame's wait budget while still compiling.
#[cfg(host_d3d12)]
pub(crate) fn take_skipped_repeat() -> u64 {
    make::take_skipped_repeat()
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(host_d3d12, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(all(host_d3d12, feature = "diagnostics"))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "VICTORY_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

#[cfg(all(host_d3d12, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("VICTORY_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    p.shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

#[cfg(all(host_d3d12, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

/// The shaders of a title pipeline and why its host pipeline is missing, if
/// it is, for a log line (which pipelines' indirect calls drop; 507KAZ's
/// fork, 4df922c).
#[cfg(all(host_d3d12, feature = "diagnostics"))]
pub(crate) fn describe(this: This) -> String {
    if this.is_null() {
        return "no pipeline set".to_owned();
    }
    let p = pipeline(this);
    let shaders: Vec<String> = p.shaders.iter().map(|s| format!("{} {}", s.stage, s.hash)).collect();
    let why = skipped_shader(p)
        .map(|hash| format!("skipped shader {hash}"))
        .or_else(|| make::missing(&p.host))
        .unwrap_or_else(|| "host pipeline made".to_owned());
    format!("[{}]: {why}", shaders.join(", "))
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(host_d3d12, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(host_d3d12, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    crate::flash::dropped(&why);
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(host_d3d12, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(host_d3d12)] graphics: Option<Box<host::GraphicsState>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    #[cfg(host_d3d12)]
    let host = Arc::new(make::Pending::new(shaders.clone(), graphics));
    #[cfg(host_d3d12)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(host_d3d12)]
    make::early(&host);
    #[cfg(host_d3d12)]
    let builder = of_builder(&shaders);
    #[cfg(host_d3d12)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(host_d3d12)]
        host,
        #[cfg(host_d3d12)]
        masked: OnceLock::new(),
        #[cfg(host_d3d12)]
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
        #[cfg(host_d3d12)]
        bake: OnceLock::new(),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "win64" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        #[cfg(host_d3d12)]
        None,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "win64" fn create_compute(
    _device: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    if crate::vulkan::is_device(_device) {
        return vulkan::create(
            copy("compute", &desc.stage).into_iter().collect(),
            host::GraphicsState::default(),
            1 << 6,
            desc.root,
            None,
            iid,
            out,
        );
    }
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(host_d3d12)]
        None,
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description. The direct Vulkan host ignores them too
/// (it refused them before 2026-12-06; a failed creation stops the title).
pub(crate) extern "win64" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

#[cfg(all(host_d3d12, feature = "direct-vulkan"))]
pub(crate) mod vulkan;
/// The direct Vulkan host's planner over the title's pipeline book, offline.
#[cfg(all(host_d3d12, feature = "direct-vulkan"))]
pub use vulkan::census;

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "win64" fn create_stream(
    _device: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    let mut direct = crate::vulkan::is_device(_device).then(vulkan::Stream::default);
    let mut shaders = Vec::new();
    #[cfg(host_d3d12)]
    let mut graphics = host::GraphicsState::default();
    let mut at = 0;
    while desc.size.saturating_sub(at) >= 8 {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
            if let Some(vk) = &mut direct {
                vk.unknown(kind);
            }
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if at.checked_add(size).is_none_or(|end| end > desc.size) {
            #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
            if let Some(vk) = &mut direct {
                vk.truncated();
            }
            tracing::warn!(
                kind,
                at,
                size,
                stream = desc.size,
                "truncated pipeline subobject; the rest is ignored"
            );
            break;
        }
        #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
        if let Some(vk) = &mut direct {
            // SAFETY: a whole subobject of this kind lies at `at` (checked above).
            unsafe { vk.check(kind, desc.stream.add(at)) };
        }
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8, inside the
            // stream (checked above); the stream need not be aligned.
            let code = unsafe { desc.stream.add(at + 8).cast::<Bytecode>().read_unaligned() };
            shaders.extend(copy(stage, &code));
        }
        #[cfg(host_d3d12)]
        // SAFETY: a whole subobject of this kind lies at `at`.
        unsafe {
            #[cfg(feature = "direct-vulkan")]
            if direct.is_some() {
                graphics.read_formats(kind, desc.stream.add(at), |f| f, |f| f);
            } else {
                graphics.read(kind, desc.stream.add(at));
            }
            #[cfg(not(feature = "direct-vulkan"))]
            graphics.read(kind, desc.stream.add(at))
        };
        at += size;
    }
    #[cfg(all(host_d3d12, feature = "direct-vulkan"))]
    if let Some(vk) = direct {
        // Bytes after the last whole subobject (fewer than 8) are ignored, as on the reference
        // host.
        return vulkan::create(shaders, graphics, vk.seen, vk.root, vk.why, iid, out);
    }
    hand_out(
        shaders,
        #[cfg(host_d3d12)]
        Some(Box::new(graphics)),
        iid,
        out,
    )
}

extern "win64" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "win64" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(host_d3d12)]
pub(crate) mod host;
#[cfg(host_d3d12)]
pub mod known;
#[cfg(host_d3d12)]
mod library;
#[cfg(host_d3d12)]
mod make;
#[cfg(host_d3d12)]
pub(crate) mod samplers;

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(host_d3d12)]
pub(crate) fn trim_library() {
    library::trim();
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(host_d3d12)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(host_d3d12)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    samplers::use_folder(dir.clone());
    library::use_pipeline_cache(dir);
}

/// Saves the pipeline cache now if anything was added (at the end of a run).
#[cfg(host_d3d12)]
pub fn save_pipeline_cache() {
    library::save(true);
}

/// A shader of `stage` whose container is `bytes` and nothing more, never
/// translated (tests of what is told from a container's names).
#[cfg(all(test, host_d3d12))]
pub(crate) fn test_container(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    Arc::new(Shader {
        stage,
        hash: "1122334455667788".to_owned(),
        container: bytes.to_vec(),
        #[cfg(feature = "direct-vulkan")]
        direct_stage: OnceLock::new(),
        ambient: None,
        mirror: None,
        translated: OnceLock::from(None),
        masked: false,
        masked_twin: OnceLock::new(),
    })
}

/// A shader whose translation is given, with no console container (tests
/// and benchmarks that need host pipelines without the title's shaders).
#[cfg(all(test, host_d3d12))]
pub(crate) fn test_shader(stage: &'static str, hash: &str, translated: Translated) -> Arc<Shader> {
    let shader = Shader {
        stage,
        hash: hash.to_owned(),
        container: Vec::new(),
        #[cfg(feature = "direct-vulkan")]
        direct_stage: OnceLock::new(),
        ambient: None,
        mirror: None,
        translated: OnceLock::new(),
        masked: false,
        masked_twin: OnceLock::new(),
    };
    let _ = shader.translated.set(Some(translated));
    Arc::new(shader)
}

/// A title pipeline of `shaders` whose host pipeline is made now (`None`
/// if the host refuses it). It is never released.
#[cfg(all(test, host_d3d12))]
pub(crate) fn test_pipeline(shaders: Vec<Arc<Shader>>, graphics: Option<Box<host::GraphicsState>>) -> Option<This> {
    let host = Arc::new(make::Pending::new(shaders.clone(), graphics));
    if !make::now(&host) {
        return None;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host,
        masked: OnceLock::new(),
        builder: false,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
        bake: OnceLock::new(),
    });
    Some(Box::into_raw(pipeline).cast_const().cast())
}

#[cfg(test)]
mod tests {
    #[cfg(all(host_d3d12, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    #[cfg(host_d3d12)]
    fn builder_of(pipelines: Vec<Arc<make::Pending>>) -> Arc<Mutex<Builder>> {
        let mut b = Builder::new();
        b.pipelines = pipelines;
        Arc::new(Mutex::new(b))
    }

    /// A builder program still being made: the dispatch is off when the budget ends, without
    /// the builder's lock held meanwhile, and stays off for the rest of that frame even if the
    /// program is made a moment later; no stage of a frame runs after one was dropped.
    #[cfg(host_d3d12)]
    #[test]
    fn builder_off_at_the_end_of_the_budget_and_no_lock_held_while_waiting() {
        use std::time::{Duration, Instant};
        let p = make::stuck("builder-wait-test");
        let state = builder_of(vec![p.clone()]);
        let budget = Duration::from_millis(400);
        let started = Instant::now();
        let asking = {
            let state = state.clone();
            std::thread::spawn(move || builder_check(&state, 10, budget))
        };
        std::thread::sleep(Duration::from_millis(100));
        // The waiting thread does not hold the builder's lock (a title thread that creates a
        // pipeline, or a stage that rests, would stand behind it).
        assert!(state.try_lock().is_ok());
        assert!(!asking.join().unwrap());
        assert!(started.elapsed() >= budget);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(state.lock().unwrap().declined, Some(10));
        // Made a moment late: still off for frame 10, answered at once.
        make::finish(&p);
        let again = Instant::now();
        assert!(!builder_check(&state, 10, budget));
        assert!(again.elapsed() < Duration::from_millis(100));
    }

    /// One deadline per frame for all the threads, and no wait at all for a budget of zero.
    #[cfg(host_d3d12)]
    #[test]
    fn builder_budget_is_one_per_frame() {
        use std::time::{Duration, Instant};
        let state = builder_of(vec![make::stuck("builder-budget-test")]);
        let started = Instant::now();
        assert!(!builder_check(&state, 20, Duration::ZERO));
        assert!(started.elapsed() < Duration::from_millis(500));
        // The next frame is looked at again, with its own deadline.
        assert_eq!(state.lock().unwrap().declined, Some(20));
        assert!(!builder_check(&state, 21, Duration::from_millis(150)));
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert_eq!(state.lock().unwrap().declined, Some(21));
        assert_eq!(state.lock().unwrap().waited.map(|w| w.0), Some(21));
    }

    /// A program that cannot be made turns the builder off until the title creates another.
    #[cfg(host_d3d12)]
    #[test]
    fn builder_with_a_missing_program_is_off_without_waiting_for_the_rest() {
        use std::time::{Duration, Instant};
        let stuck = make::stuck("builder-missing-test");
        let gone = make::stuck("builder-missing-test-2");
        make::finish(&gone);
        let state = builder_of(vec![stuck, gone]);
        let started = Instant::now();
        assert!(!builder_check(&state, 30, Duration::from_secs(30)));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(state.lock().unwrap().off, 2);
        assert!(!builder_check(&state, 31, Duration::from_secs(30)));
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "win64" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout the title builds (title+0x86f090): root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(host_d3d12)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;
    use crate::object::{S_OK, slot};

    struct PipelineGuard(This);
    impl PipelineGuard {
        fn release_now(&mut self) -> u32 {
            let ptr = std::mem::replace(&mut self.0, std::ptr::null());
            if ptr.is_null() {
                0
            } else {
                slot::<extern "win64" fn(This) -> u32>(ptr, 0x10)(ptr)
            }
        }
    }
    impl Drop for PipelineGuard {
        fn drop(&mut self) {
            let _ = self.release_now();
        }
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    #[test]
    fn unaligned_stream_yields_its_shaders() {
        let vs = [1u8, 2, 3, 4];
        let mut backing = [0u64; 5];
        // SAFETY: the bytes of the array above.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(backing.as_mut_ptr().cast::<u8>(), size_of_val(&backing))
        };
        let stream = &mut bytes[1..25];
        assert_ne!(stream.as_ptr() as usize % 8, 0);
        stream[0..4].copy_from_slice(&1u32.to_le_bytes());
        stream[8..16].copy_from_slice(&(vs.as_ptr() as usize).to_le_bytes());
        stream[16..24].copy_from_slice(&vs.len().to_le_bytes());
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut raw = std::ptr::null();
        assert_eq!(
            create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut raw),
            S_OK
        );
        let mut p = PipelineGuard(raw);
        assert_eq!(shaders(p.0), [("vertex", vs.to_vec())]);
        assert_eq!(p.release_now(), 0);
    }

    #[test]
    fn truncated_shader_subobject_does_not_read_past_stream() {
        let mut stream = [0u8; 16];
        stream[0..4].copy_from_slice(&1u32.to_le_bytes());
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut raw = std::ptr::null();
        assert_eq!(
            create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut raw),
            S_OK
        );
        let mut p = PipelineGuard(raw);
        assert!(shaders(p.0).is_empty());
        assert_eq!(p.release_now(), 0);
    }
}
