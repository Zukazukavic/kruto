//! `nativ64-run --prepare` on the larp base (`NATIV64_D3D12=larp`): every shader container in
//! the title's package translated ahead of the run into the shader cache a run opens
//! (`larp_gpu::shader_cache::use_shader_cache(<cache>/shaders)`, [`shaders_dir`]), so that the
//! run takes each translation from there instead of making it while it plays.
//!
//! ```text
//! nativ64-run --prepare [--pipelines used|all|none] [--jobs N] [--report] [--list] [PATH...]
//! ```
//!
//! The command line is the one nativ64-victory's prepare had (removed with the old base's
//! Direct3D 12 engine on 2026-12-06), whose lines and stamp the launcher reads.
//! What it reads: `PATH`s (files or folders), else `LARP_GAME_DIR`, else the current folder
//! (the launcher starts it in the game folder). A folder with the package's layout file
//! (`layout*.xml`, its `FileGroup` entries) is read as the files the layout lists; any other
//! folder is walked whole, as larp's `translate` does. Files over 2 GiB are not read (larp's
//! limit); the shaders are in `shaders.rpf`, the executable and two DLLs. In each file it finds
//! the SGD5 records and the containers stored as they are ([`translate::sources`]).
//!
//! What it writes, under `larp-cache/` only: the cache entries in `shaders/`, made as larp-gpu
//! makes them (`larp_gpu::shader_cache`, whose `build`, `cached`, `encode` and `decode` are
//! copied here: the run must find them under the same key); `prepare-failed.txt` (the entries
//! that did not translate, by key, so that a later prepare of the same translator does not try
//! them again); `prepare-files.txt` (files that held no shader, by size and time, so that a
//! later prepare does not read them again); `prepare-stamp.txt` and `prepare.lock` as
//! nativ64-victory's prepare kept them.
//!
//! No device, no window, no title code: the translation (`larp_shader::emit::translate`) is
//! file work. What a run learns from its card before it translates (the widest wave, an AMD
//! card, the view heap's size, `larp-gpu` `host.rs` and `descriptor/host.rs`) is part of the
//! cache key; here it is taken from the card's PCI vendor ([`Host::assume`]). An AMD RDNA 2
//! card cannot be told apart without a device: on one, the run's key differs and it translates
//! what it uses itself.
//!
//! Left out of larp's step: the host pipelines (`--pipelines` makes none here: a pipeline needs
//! the card, and larp keeps made pipelines in its own pipeline cache at the run's end) and the
//! DXIL validator check (`--validate`, Windows' `dxil.dll`). `--report` adds larp's per-program
//! statistics (`larp translate`, [`translate`]); it translates every program a second time.
//!
//! Output on standard output, every line beginning `prepare: ` (the forms of nativ64-victory's
//! removed prepare where they are the same):
//!
//! ```text
//! prepare: begin base=larp pipelines=<asked> jobs=<n> report=<yes|no>
//! prepare: host <card> key=<16 hex>
//! prepare: note <text>
//! prepare: step shaders total=<containers found>
//! prepare: shaders <done>/<total> translated=<n> there=<n> failed=<n> duplicates=<n> unreadable=<n>
//! prepare: failed shader <16 hex> <why>
//! prepare: reason <n> <why>
//! prepare: report <a line of larp's statistics>
//! prepare: end <done|stopped|failed> seconds=<n> shaders_translated=<n> shaders_there=<n> shaders_failed=<n> pipelines_made=0 pipelines_there=0 pipelines_failed=0 found=<n> duplicates=<n> unreadable=<n> failed_before=<n> replaced=<n> replaced_without_translation=<n>[ why=<text>]
//! prepare: refused <why>
//! ```
//!
//! Exit codes as nativ64-victory's removed prepare had: [`DONE`], [`FAILED`], [`STOPPED`], [`REFUSED`], [`USAGE`].
//!
//! Copied code (GPL-3.0-or-later): [`translate`] is larp's `apps/larp/src/translate.rs` and
//! part of `shader.rs`; [`build_key`], [`translate_into`], [`encode`] and [`decode`] are
//! larp-gpu's `shader_cache.rs`; the lock, the play-run test and the stamp were
//! nativ64-victory's `prepare.rs` (removed on 2026-12-06; in git history).

mod translate;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use larp_pipeline::{Cache, CacheKey, Converter};
use larp_shader::emit::{HostShader, StaticSampler, UserData};
use larp_shader::resource::RootIndexedView;
use larp_shader::{Container, FourCC, HwStage, RootType, ShaderError};

pub use translate::MAX_FILE;

/// Everything asked was done or was there.
pub const DONE: u8 = 0;
/// The prepare could not be done (no cache folder, no replacement shaders).
pub const FAILED: u8 = 3;
/// Stopped by a signal or by a play run that started.
pub const STOPPED: u8 = 4;
/// Not started: a play run or another prepare is up.
pub const REFUSED: u8 = 5;
/// A wrong option, or not the renderer's environment.
pub const USAGE: u8 = 64;

const USAGE_TEXT: &str =
    "usage: nativ64-run --prepare [--pipelines used|all|none] [--jobs N] [--report] [--list] [PATH...]";

/// Progress lines at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// The shader cache's folder: the one [`crate::d3d12::setup`] gives larp-gpu.
pub fn shaders_dir() -> PathBuf {
    crate::cache_dir().join("shaders")
}

/// `Some(exit code)` when the arguments after the program's name ask for a prepare; `None`
/// otherwise. Called first thing in `main`, after [`crate::preinit`].
pub fn from_args(args: &[String]) -> Option<u8> {
    match args.first().map(String::as_str) {
        Some("--prepare") => Some(run(&args[1..])),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// As asked; no pipeline is made on this base.
    pub pipelines: String,
    pub jobs: usize,
    /// larp's statistics too (`larp translate`).
    pub report: bool,
    /// With the statistics, one line per program.
    pub list: bool,
    pub paths: Vec<PathBuf>,
}

/// Every logical processor, as larp's `translate` (the prepare runs at nice 10).
pub fn default_jobs() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}

pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options { pipelines: "used".into(), jobs: default_jobs(), report: false, list: false, paths: Vec::new() };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if !a.starts_with("--") {
            o.paths.push(a.into());
            continue;
        }
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (a.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next().cloned()).ok_or(format!("{name} needs a value"));
        match name {
            "--pipelines" => {
                let v = value()?;
                if !matches!(v.as_str(), "used" | "all" | "none") {
                    return Err(format!("--pipelines {v}: one of used, all, none"));
                }
                o.pipelines = v;
            }
            "--jobs" => {
                let v = value()?;
                o.jobs = v.parse().ok().filter(|&n| n > 0).ok_or(format!("--jobs {v}: a number above 0"))?;
            }
            "--report" => o.report = true,
            "--list" => {
                o.report = true;
                o.list = true;
            }
            _ => return Err(format!("{a}: not an option of --prepare")),
        }
    }
    Ok(o)
}

// The host's part of the translation

/// What a run's device tells the translator before the first translation, as this prepare
/// assumes it. Each value is part of the cache key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// The card's PCI vendor, when the run's card is known (one card, or the one
    /// `VKD3D_FILTER_DEVICE_NAME` names, which `preinit` sets from `NATIV64_GPU`).
    pub vendor: Option<u16>,
    /// The card's name in `pci.ids`.
    pub name: String,
    /// An AMD card (`larp-gpu` `host.rs`: `VendorId == 0x1002`).
    pub amd: bool,
    /// The wave width shaders are translated for (`host.rs`: 32 on every card whose narrowest
    /// wave is 32 or less, which is every card vkd3d-proton runs on; `LARP_HOST_MAX_WAVE=64`
    /// or `LARP_HOST_WAVE=64` where the card runs waves of 64, AMD).
    pub wave: u32,
    /// Views in a host view heap (`descriptor/host.rs`: 1,000,000 on every card;
    /// `LARP_VIEW_HEAP=uncapped` 2^21 where the card takes it, AMD).
    pub views: u32,
}

const PORTABLE_VIEWS: u32 = 1_000_000;
const UNCAPPED_VIEWS: u32 = 1 << 21;
const AMD: u16 = 0x1002;

/// A render node's card: its PCI vendor and its name (`pci.ids`: vendor, then device).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub vendor: u16,
    pub name: String,
}

impl Host {
    /// From the machine's cards and the run's variables.
    pub fn assume() -> Host {
        Host::of(
            &cards(),
            std::env::var("VKD3D_FILTER_DEVICE_NAME").ok().as_deref().filter(|f| !f.is_empty()),
            // (`LARP_HOST_WAVE` is its other name, as larp-gpu's host.rs takes it)
            std::env::var("LARP_HOST_MAX_WAVE").or_else(|_| std::env::var("LARP_HOST_WAVE")).ok().as_deref(),
            std::env::var("LARP_VIEW_HEAP").ok().as_deref(),
        )
    }

    /// `filter`: vkd3d-proton's, a part of the card's name (its Vulkan name; the `pci.ids` name
    /// holds the model as well).
    pub fn of(cards: &[Card], filter: Option<&str>, max_wave: Option<&str>, view_heap: Option<&str>) -> Host {
        let chosen: Vec<&Card> = cards.iter().filter(|c| filter.is_none_or(|f| c.name.contains(f))).collect();
        let card = chosen.first().filter(|c| chosen.iter().all(|d| d.vendor == c.vendor));
        let vendor = card.map(|c| c.vendor);
        let name = match (card, chosen.len()) {
            (Some(c), 1) => c.name.clone(),
            _ => String::new(),
        };
        let amd = vendor == Some(AMD);
        let wave = match max_wave.and_then(|v| v.trim().parse::<u32>().ok()) {
            Some(64) if amd => 64,
            _ => 32,
        };
        let uncapped = view_heap.is_some_and(|v| v.trim().eq_ignore_ascii_case("uncapped"));
        let views = if uncapped && amd { UNCAPPED_VIEWS } else { PORTABLE_VIEWS };
        Host { vendor, name, amd, wave, views }
    }

    /// Gives the translator these settings, as larp-gpu does when it makes its device and its
    /// first view heap. Not an RDNA 2 card (that needs a device to tell).
    pub fn apply(&self) {
        larp_shader::emit::set_host_amd(self.amd);
        larp_shader::emit::set_host_rdna2(false);
        larp_shader::emit::set_host_max_wave(self.wave);
        larp_gpu::descriptor::translate_as_host(self.views - 1);
    }

    pub fn describe(&self) -> String {
        let who = match self.vendor {
            _ if !self.name.is_empty() => self.name.clone(),
            Some(0x10de) => "NVIDIA".to_owned(),
            Some(AMD) => "AMD".to_owned(),
            Some(0x8086) => "Intel".to_owned(),
            Some(v) => format!("vendor {v:#06x}"),
            None => "card unknown".to_owned(),
        };
        format!("{who} waves={} views={}", self.wave, self.views)
    }
}

/// The cards of `/sys/class/drm/renderD*`, named from `pci.ids`.
fn cards() -> Vec<Card> {
    let ids = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids", "/usr/share/pci.ids"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let hex = |path: &Path| {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        u16::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
    };
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else { return out };
    let mut nodes: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    nodes.sort();
    for node in nodes.iter().filter(|n| n.file_name().is_some_and(|f| f.to_string_lossy().starts_with("renderD"))) {
        let (Some(vendor), Some(device)) = (hex(&node.join("device/vendor")), hex(&node.join("device/device"))) else {
            continue;
        };
        out.push(Card { vendor, name: pci_name(&ids, vendor, device) });
    }
    out
}

/// `<vendor name> <device name>` from `pci.ids` text (empty parts when not listed).
pub fn pci_name(ids: &str, vendor: u16, device: u16) -> String {
    let (v, d) = (format!("{vendor:04x}  "), format!("\t{device:04x}  "));
    let mut lines = ids.lines().skip_while(|l| !l.starts_with(&v));
    let Some(vendor_line) = lines.next() else { return String::new() };
    let device_name = lines
        .take_while(|l| l.starts_with('\t') || l.starts_with('#'))
        .find_map(|l| l.strip_prefix(&d))
        .unwrap_or("");
    format!("{} {device_name}", &vendor_line[v.len()..]).trim().to_owned()
}

// The cache entry, as larp-gpu's `shader_cache.rs` makes and reads it

/// larp-gpu's `shader_cache.rs`, which its key hashes as part of the translator.
const LARP_GPU_SHADER_CACHE: &str = include_str!("../../../../larp-native/crates/larp-gpu/src/shader_cache.rs");
/// larp-gpu's package version (`build.rs`), also in its key.
const LARP_GPU_VERSION: &str = env!("NATIV64_LARP_GPU_VERSION");

/// The converter's name and version: the translation, not its quad mask variant.
pub const ENTRY: &str = "shader.dxil";
pub const ENTRY_VERSION: u32 = 2;
/// The key's bytes before the container: the build, the host wave mode, the diagnostics mark
/// and the rules.
pub const KEYED: usize = 32 + 1 + 1 + 32;

/// larp-gpu's `shader_cache::build`: the translator's sources, the entries' encoding, the
/// package version and the translation settings, after [`Host::apply`].
pub fn build_key() -> [u8; 32] {
    let limit = larp_shader::emit::loop_limit();
    let mut hash = blake3::Hasher::new();
    for source in larp_shader::sources().iter().copied().chain([LARP_GPU_SHADER_CACHE]) {
        hash.update(&(source.len() as u64).to_le_bytes());
        hash.update(source.as_bytes());
    }
    hash.update(LARP_GPU_VERSION.as_bytes());
    hash.update(&limit.to_le_bytes());
    hash.update(&larp_shader::emit::view_heap_limit().to_le_bytes());
    hash.update(&larp_shader::emit::view_title_limit().to_le_bytes());
    hash.update(&[
        u8::from(larp_shader::emit::host_uses_wave32()),
        u8::from(larp_shader::emit::bvh_fences_enabled()),
        u8::from(larp_shader::emit::heap_first_lane_enabled()),
        u8::from(larp_shader::emit::loop_exit()),
        u8::from(larp_shader::emit::join_edges()),
    ]);
    for program in larp_shader::emit::heap_nonuniform_programs() {
        hash.update(&program.to_le_bytes());
    }
    for name in larp_shader::SWITCHES {
        hash.update(name.as_bytes());
        hash.update(b"=");
        if let Some(value) = std::env::var_os(name) {
            hash.update(value.as_encoded_bytes());
        }
        hash.update(&[0]);
    }
    if let Some(value) = larp_shader::emit::no_live_quads_key() {
        hash.update(b"LARP_NO_LIVE_QUADS=");
        hash.update(value.as_bytes());
        hash.update(&[0]);
    }
    hash.update(&larp_shader::emit::shader_opt().to_le_bytes());
    *hash.finalize().as_bytes()
}

/// The converter's input for `container`: [`KEYED`] bytes, then the container.
pub fn entry_input(build: &[u8; 32], container: &[u8]) -> Vec<u8> {
    let wave32 = larp_shader::emit::host_uses_wave32();
    let diagnostics = larp_shader::emit::differs_by_diagnostics(container);
    let rules = larp_shader::emit::rules_for(container);
    [&build[..], &[u8::from(wave32)], &[u8::from(diagnostics)], &rules[..], container].concat()
}

/// The cache entry's converter. `ran` tells a miss from a hit; `why` keeps the translator's
/// reason when it refuses.
struct Translate {
    ran: AtomicBool,
    why: Mutex<Option<(String, String)>>,
}

impl Converter for Translate {
    fn id(&self) -> &'static str {
        ENTRY
    }
    fn version(&self) -> u32 {
        ENTRY_VERSION
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        match larp_shader::emit::translate(&input[KEYED..]) {
            Ok(shader) => Ok(encode(&shader)),
            Err(e) => {
                let message = e.to_string();
                *lock(&self.why) = Some((reason(&e), message.clone()));
                Err(anyhow::Error::msg(message))
            }
        }
    }
}

/// A translator's error without its place in the code, so that failures group.
pub fn reason(e: &ShaderError) -> String {
    match e {
        ShaderError::Unsupported { what, .. } => format!("unsupported: {what}"),
        ShaderError::Isa { reason, .. } => format!("code: {reason}"),
        e => e.to_string(),
    }
}

/// What became of one container.
#[derive(Debug)]
pub enum Outcome {
    /// Translated now and written.
    Translated(HostShader),
    /// Its entry was there and reads back.
    There(HostShader),
    /// It does not translate: the grouped reason and the translator's message.
    Failed(String, String),
}

/// The entry's key for `container` (the file it is written to, `Cache::path_for`).
pub fn entry_key(build: &[u8; 32], container: &[u8]) -> CacheKey {
    let probe = Translate { ran: AtomicBool::new(false), why: Mutex::new(None) };
    CacheKey::new(&probe, &entry_input(build, container))
}

/// larp-gpu's `shader_cache::cached` for the translation: the entry from the cache, or the
/// translation written there; an entry that does not read back is removed and made again.
pub fn translate_into(cache: &Cache, build: &[u8; 32], container: &[u8]) -> Outcome {
    let input = entry_input(build, container);
    let converter = Translate { ran: AtomicBool::new(false), why: Mutex::new(None) };
    for _ in 0..2 {
        let path = match cache.get_or_convert(&converter, &input) {
            Ok(p) => p,
            Err(e) => {
                let (why, message) =
                    lock(&converter.why).take().unwrap_or_else(|| (format!("cache: {e:#}"), format!("{e:#}")));
                return Outcome::Failed(why, message);
            }
        };
        if let Some(shader) = std::fs::read(&path).ok().and_then(|b| decode(&b)) {
            return if converter.ran.load(Ordering::Relaxed) { Outcome::Translated(shader) } else { Outcome::There(shader) };
        }
        let _ = std::fs::remove_file(&path);
    }
    Outcome::Failed("cache: the entry does not read back".into(), "the entry written does not read back".into())
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] =
    [HwStage::Ls, HwStage::Hs, HwStage::Es, HwStage::Gs, HwStage::Vs, HwStage::Ps, HwStage::Ms, HwStage::Cs];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// larp-gpu's entry encoding: little-endian words and length-prefixed lists.
pub fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    out
}

/// larp-gpu's entry decoding; `None` for an entry it would not take.
pub fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
    })
}

// The title's files

/// The files of `paths`: a file as it is; a folder with a package layout as the files the
/// layout lists (those that exist), with the layout's name; any other folder walked whole.
pub fn title_files(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut files = Vec::new();
    let mut layouts = Vec::new();
    for root in paths {
        if root.is_file() {
            files.push(root.clone());
        } else if let Some((layout, listed)) = layout_files(root) {
            layouts.push(layout);
            files.extend(listed);
        } else {
            walk(root, &mut files);
        }
    }
    let mut seen = HashSet::new();
    files.retain(|f| seen.insert(f.clone()));
    (files, layouts)
}

/// Every regular file under `dir`, in name order (links are not followed).
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            walk(&e.path(), out);
        } else if kind.is_file() {
            out.push(e.path());
        }
    }
}

/// The package layout in `dir` (`layout*.xml` with `FileGroup` entries) and the files it lists
/// that exist there.
fn layout_files(dir: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
    let mut names: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
    names.sort();
    for path in names {
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if !(name.starts_with("layout") && name.ends_with(".xml")) || !path.is_file() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let listed = layout_entries(&text, dir);
        if !listed.is_empty() {
            return Some((path, listed));
        }
    }
    None
}

/// The files a layout's `<FileGroup DestinationPath=".." Include=".."/>` entries name under
/// `dir` (an `Include` with `*` or `?` matches names in its folder).
pub fn layout_entries(text: &str, dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for tag in text.split("<FileGroup").skip(1) {
        let tag = tag.split('>').next().unwrap_or("");
        let (Some(dest), Some(include)) = (attribute(tag, "DestinationPath"), attribute(tag, "Include")) else {
            continue;
        };
        let folder = dest.replace('\\', "/");
        let folder = dir.join(folder.trim_matches('/'));
        if include.contains(['*', '?']) {
            let Ok(entries) = std::fs::read_dir(&folder) else { continue };
            let mut matched: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter(|e| wildcard(&include.to_ascii_lowercase(), &e.file_name().to_string_lossy().to_ascii_lowercase()))
                .map(|e| e.path())
                .collect();
            matched.sort();
            out.extend(matched);
        } else {
            let file = folder.join(include.replace('\\', "/"));
            if file.is_file() {
                out.push(file);
            }
        }
    }
    out
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let at = tag.find(&format!("{name}=\""))? + name.len() + 2;
    tag[at..].split('"').next()
}

/// `*` any run of characters, `?` one.
fn wildcard(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < n.len() {
        if i < p.len() && (p[i] == '?' || p[i] == n[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(s) = star {
            i = s + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

/// A file's size and modification time (ns), as `prepare-files.txt` keeps them.
fn stamp_of(path: &Path) -> Option<(u64, i128)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec())))
}

/// `prepare-files.txt`: `<containers> <size> <mtime ns> <path>` lines.
fn read_index(path: &Path) -> HashMap<PathBuf, (usize, u64, i128)> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut w = l.splitn(4, ' ');
            let n = w.next()?.parse().ok()?;
            let size = w.next()?.parse().ok()?;
            let time = w.next()?.parse().ok()?;
            Some((PathBuf::from(w.next()?), (n, size, time)))
        })
        .collect()
}

// Play runs, the lock, the stamp (as nativ64-victory's removed prepare had them)

/// Whether `cmdline` (NUL-separated, as /proc gives it) is a play run's: a `nativ64-run` with
/// `--timeout`.
pub fn is_play_cmdline(cmdline: &[u8]) -> bool {
    let mut words = cmdline.split(|&b| b == 0).filter(|w| !w.is_empty());
    let Some(program) = words.next() else { return false };
    let name = program.rsplit(|&b| b == b'/').next().unwrap_or(program);
    name == b"nativ64-run" && words.any(|w| w == b"--timeout")
}

/// The pid of a play run that is up, if one is.
pub fn play_run() -> Option<u32> {
    let me = std::process::id();
    for e in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if pid != me && std::fs::read(e.path().join("cmdline")).is_ok_and(|c| is_play_cmdline(&c)) {
            return Some(pid);
        }
    }
    None
}

/// Holds `prepare.lock` for as long as it lives (an exclusive `flock`).
struct Lock(#[allow(dead_code)] std::fs::File);

fn take_lock(path: &Path) -> Result<Lock, String> {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // SAFETY: a plain call on a file we hold open.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let pid = std::fs::read_to_string(path).unwrap_or_default();
        return Err(format!("another prepare is running (pid {})", pid.trim()));
    }
    let _ = file.set_len(0);
    let _ = (&file).write_all(format!("{}\n", std::process::id()).as_bytes());
    Ok(Lock(file))
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).inspect_err(|_| drop(std::fs::remove_file(&tmp)))
}

// Stopping

/// Why the prepare stops (0: it does not).
static STOP: AtomicU8 = AtomicU8::new(0);
const BY_SIGNAL: u8 = 1;
const BY_PLAY: u8 = 2;

fn stop_asked() -> bool {
    STOP.load(Ordering::Relaxed) != 0
}

fn stop_why() -> &'static str {
    match STOP.load(Ordering::Relaxed) {
        BY_SIGNAL => "asked to stop",
        BY_PLAY => "a play run started",
        _ => "",
    }
}

extern "C" fn on_signal(_: libc::c_int) {
    // An atomic store: safe in a signal handler.
    let _ = STOP.compare_exchange(0, BY_SIGNAL, Ordering::Relaxed, Ordering::Relaxed);
}

fn catch_signals() {
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: a handler that stores one atomic.
        unsafe { libc::signal(sig, on_signal as *const () as libc::sighandler_t) };
    }
}

// The prepare

/// What the prepare did so far.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts {
    pub found: usize,
    pub translated: usize,
    pub there: usize,
    pub failed: usize,
    /// Of `failed`: listed in `prepare-failed.txt` by an earlier prepare, not tried again.
    pub failed_before: usize,
    /// The same container again (in another record or file).
    pub duplicates: usize,
    /// Found by its magic but no container: a corrupt record or bytes that only look like one.
    pub unreadable: usize,
    /// Of `translated` and `there`: programs larp replaces with its own code in a run.
    pub replaced: usize,
    /// Of `failed`: programs a run replaces although they do not translate.
    pub replaced_without: usize,
    /// Reason → containers it stopped (`failed` and `unreadable`).
    pub reasons: BTreeMap<String, usize>,
}

impl Counts {
    fn done(&self) -> usize {
        self.translated + self.there + self.failed + self.duplicates + self.unreadable
    }

    fn line(&self) -> String {
        format!(
            "shaders {}/{} translated={} there={} failed={} duplicates={} unreadable={}",
            self.done(),
            self.found,
            self.translated,
            self.there,
            self.failed,
            self.duplicates,
            self.unreadable
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Done,
    Stopped,
    Failed,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Done => "done",
            Status::Stopped => "stopped",
            Status::Failed => "failed",
        }
    }

    fn code(self) -> u8 {
        match self {
            Status::Done => DONE,
            Status::Stopped => STOPPED,
            Status::Failed => FAILED,
        }
    }
}

fn end_line(status: Status, seconds: f64, c: &Counts, why: Option<&str>) -> String {
    let mut line = format!(
        "end {} seconds={seconds:.0} shaders_translated={} shaders_there={} shaders_failed={} pipelines_made=0 \
         pipelines_there=0 pipelines_failed=0 found={} duplicates={} unreadable={} failed_before={} replaced={} \
         replaced_without_translation={}",
        status.name(),
        c.translated,
        c.there,
        c.failed,
        c.found,
        c.duplicates,
        c.unreadable,
        c.failed_before,
        c.replaced,
        c.replaced_without
    );
    if let Some(why) = why {
        line.push_str(" why=");
        line.push_str(&one_line(why));
    }
    line
}

/// Text on one line (a reason from the translator may hold line breaks).
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Prints `prepare: ` lines; progress lines at most [`PROGRESS_EVERY`].
struct Out {
    last: Option<Instant>,
}

impl Out {
    fn line(&mut self, text: &str) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "prepare: {text}");
        let _ = out.flush();
    }

    fn progress(&mut self, text: &str, force: bool) {
        if force || self.last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            self.last = Some(Instant::now());
            self.line(text);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The shared state of the workers.
struct Work<'a> {
    cache: &'a Cache,
    build: &'a [u8; 32],
    report: bool,
    list: bool,
    /// Full BLAKE3 of every container seen.
    seen: Mutex<HashSet<blake3::Hash>>,
    /// The code's BLAKE3, for the statistics' own duplicates (larp's `translate`).
    seen_code: Mutex<HashSet<blake3::Hash>>,
    /// Keys of entries that did not translate before (with this translator: the key holds it).
    failed_before: HashMap<String, String>,
    /// Entries that did not translate now: `<key> <name> <why>`.
    failed_now: Mutex<Vec<String>>,
    counts: Mutex<Counts>,
    tally: Mutex<translate::Tally>,
    out: Mutex<Out>,
}

impl Work<'_> {
    fn count(&self, f: impl FnOnce(&mut Counts)) {
        let line = {
            let mut c = lock(&self.counts);
            f(&mut c);
            c.line()
        };
        lock(&self.out).progress(&line, false);
    }

    /// `why` groups the failures; `detail` is the translator's message for the line.
    fn fail(&self, name: &str, why: &str, detail: &str, before: bool) {
        lock(&self.out).line(&format!("failed shader {name} {}", one_line(detail)));
        self.count(|c| {
            c.failed += 1;
            c.failed_before += usize::from(before);
            *c.reasons.entry(one_line(why)).or_default() += 1;
        });
    }

    fn unreadable(&self, why: &str) {
        self.count(|c| {
            c.unreadable += 1;
            *c.reasons.entry(format!("not a shader: {why}")).or_default() += 1;
        });
    }

    /// One container found in `path`.
    fn one(&self, source: &translate::Source, path: &Path) {
        let Some(bytes) = source.bytes() else {
            return self.unreadable("corrupt record");
        };
        let Ok(container) = Container::parse(&bytes) else {
            return self.unreadable("not a DXBC container");
        };
        if !lock(&self.seen).insert(blake3::hash(&bytes)) {
            return self.count(|c| c.duplicates += 1);
        }
        // The name a run's log gives the program (`hash=`), and what replacements are named by.
        let name = blake3::hash(&bytes).to_hex()[..16].to_owned();
        if self.report {
            let mut t = translate::Tally::new(self.list);
            translate::translate(source, path, &self.seen_code, &mut t);
            lock(&self.tally).merge(t);
        }
        let key = entry_key(self.build, &bytes).to_hex();
        if let Some(why) = self.failed_before.get(&key) {
            if !self.report && self.replace_without(&name, &container) {
                self.count(|c| c.replaced_without += 1);
            }
            return self.fail(&name, why, why, true);
        }
        match translate_into(self.cache, self.build, &bytes) {
            Outcome::Translated(shader) => {
                let replaced = !self.report && self.replace(&name, shader);
                self.count(|c| {
                    c.translated += 1;
                    c.replaced += usize::from(replaced);
                });
            }
            Outcome::There(shader) => {
                let replaced = !self.report && self.replace(&name, shader);
                self.count(|c| {
                    c.there += 1;
                    c.replaced += usize::from(replaced);
                });
            }
            Outcome::Failed(why, message) => {
                lock(&self.failed_now).push(format!("{key} {name} {}", one_line(&why)));
                if !self.report && self.replace_without(&name, &container) {
                    self.count(|c| c.replaced_without += 1);
                }
                self.fail(&name, &why, &message, false);
            }
        }
    }

    /// Whether a run puts larp's own code in place of this translation (`shader_replace`).
    fn replace(&self, name: &str, mut shader: HostShader) -> bool {
        larp_gpu::shader_replace::stage_name(shader.stage)
            .is_some_and(|stage| larp_gpu::shader_replace::apply(name, stage, &mut shader).is_some())
    }

    /// Whether a run replaces this program, which does not translate, with an interface made from
    /// its layout (larp-gpu's `pipeline::untranslated`).
    fn replace_without(&self, name: &str, container: &Container) -> bool {
        use larp_gpu::shader_replace as replace;
        let native = container
            .part(FourCC::DXIL)
            .and_then(|p| larp_shader::native_programs(p.data).ok())
            .and_then(|ps| ps.into_iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs)));
        let Some(native) = native else { return false };
        let Some(stage) = replace::stage_name(native.stage) else { return false };
        match replace::without_translation(name, stage, &native) {
            Some(mut shader) => replace::apply(name, stage, &mut shader).is_some(),
            None => {
                replace::untranslated(name, stage);
                false
            }
        }
    }

    /// The containers of one file on `jobs` threads. A thread whose translation panics ends (its
    /// thread-local translator state goes with it); the container it held is counted as failed
    /// and another thread takes its place.
    fn file(&self, path: &Path, data: &[u8], jobs: usize) {
        let items = translate::sources(data);
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..jobs.min(items.len()) {
                s.spawn(|| {
                    let holding = AtomicUsize::new(usize::MAX);
                    loop {
                        let ended = std::thread::scope(|inner| {
                            inner
                                .spawn(|| {
                                    while !stop_asked() {
                                        let n = next.fetch_add(1, Ordering::Relaxed);
                                        let Some(item) = items.get(n) else { return };
                                        holding.store(n, Ordering::Relaxed);
                                        self.one(item, path);
                                        holding.store(usize::MAX, Ordering::Relaxed);
                                    }
                                })
                                .join()
                        });
                        let Err(payload) = ended else { return };
                        let n = holding.swap(usize::MAX, Ordering::Relaxed);
                        let what = payload
                            .downcast_ref::<&str>()
                            .map(|s| s.to_string())
                            .or_else(|| payload.downcast_ref::<String>().cloned())
                            .unwrap_or_default();
                        let name = items
                            .get(n)
                            .and_then(|i| i.bytes())
                            .map_or_else(|| format!("#{n}"), |b| blake3::hash(&b).to_hex()[..16].to_owned());
                        let why = format!("the translator panicked: {what}");
                        self.fail(&name, &why, &why, false);
                    }
                });
            }
        });
    }
}

fn run(args: &[String]) -> u8 {
    let mut out = Out { last: None };
    let options = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("nativ64-run: {e}\n{USAGE_TEXT}");
            return USAGE;
        }
    };
    if !crate::selected() {
        out.line(&format!("refused {}={} is not set: start it with a run's environment", crate::SWITCH, crate::SWITCH_VALUE));
        return USAGE;
    }
    let cache_dir = crate::cache_dir();
    if let Err(e) = std::fs::create_dir_all(shaders_dir()) {
        out.line(&format!("refused no cache folder: {e}"));
        return FAILED;
    }
    let _lock = match take_lock(&cache_dir.join("prepare.lock")) {
        Ok(l) => l,
        Err(why) => {
            out.line(&format!("refused {why}"));
            return REFUSED;
        }
    };
    if let Some(pid) = play_run() {
        out.line(&format!("refused a play run is up (pid {pid}): prepare once it has ended"));
        return REFUSED;
    }
    catch_signals();
    // Below the desktop and a run's priority.
    // SAFETY: a plain call.
    unsafe { libc::nice(10) };
    let began = Instant::now();
    out.line(&format!(
        "begin base=larp pipelines={} jobs={} report={}",
        options.pipelines,
        options.jobs,
        if options.report { "yes" } else { "no" }
    ));
    let mut counts = Counts::default();
    let finish = |out: &mut Out, status: Status, c: &Counts, why: Option<&str>| {
        out.line(&end_line(status, began.elapsed().as_secs_f64(), c, why));
        status.code()
    };
    // As a run: the replacement shaders' folder first (a run ends when it cannot be read).
    if let Err(e) = larp_gpu::shader_replace::open() {
        return finish(&mut out, Status::Failed, &counts, Some(&e));
    }
    let cache = match Cache::open(shaders_dir()) {
        Ok(c) => c,
        Err(e) => return finish(&mut out, Status::Failed, &counts, Some(&format!("the shader cache: {e:#}"))),
    };
    let host = Host::assume();
    host.apply();
    let build = build_key();
    let key: String = build[..8].iter().map(|b| format!("{b:02x}")).collect();
    out.line(&format!("host {} key={key}", host.describe()));
    if host.amd {
        out.line("note an AMD card: if it is an RDNA 2 card, the run keys its translations apart and makes them itself");
    }
    if options.pipelines != "none" {
        out.line(&format!(
            "note no pipelines on the larp base (--pipelines {}): a pipeline needs the card; a run keeps those it makes",
            options.pipelines
        ));
    }
    // The files.
    let paths = if !options.paths.is_empty() {
        options.paths.clone()
    } else if let Some(dir) = std::env::var_os("LARP_GAME_DIR").filter(|d| !d.is_empty()) {
        vec![PathBuf::from(dir)]
    } else {
        vec![std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))]
    };
    let (files, layouts) = title_files(&paths);
    for l in &layouts {
        out.line(&format!("note the files the package layout {} lists", l.display()));
    }
    let index_path = cache_dir.join("prepare-files.txt");
    let index = read_index(&index_path);
    let mut new_index: Vec<String> = Vec::new();
    let (mut with, mut large, mut known_empty, mut read) = (Vec::new(), 0usize, 0usize, 0usize);
    for f in &files {
        if stop_asked() {
            break;
        }
        let Some((size, time)) = stamp_of(f) else { continue };
        if size > MAX_FILE {
            large += 1;
            continue;
        }
        if index.get(f).is_some_and(|&(n, s, t)| n == 0 && s == size && t == time) {
            known_empty += 1;
            new_index.push(format!("0 {size} {time} {}", f.display()));
            continue;
        }
        let Ok(data) = std::fs::read(f) else { continue };
        read += 1;
        let n = translate::sources(&data).len();
        new_index.push(format!("{n} {size} {time} {}", f.display()));
        if n > 0 {
            with.push((f.clone(), n));
        }
    }
    counts.found = with.iter().map(|w| w.1).sum();
    out.line(&format!(
        "note {} files: {read} read, {known_empty} known to hold no shader, {large} over 2 GiB not read; \
         containers found in {}",
        files.len(),
        with.len()
    ));
    if stop_asked() {
        return finish(&mut out, Status::Stopped, &counts, Some(stop_why()));
    }
    new_index.sort();
    let _ = write_atomic(&index_path, &(new_index.join("\n") + "\n"));
    out.line(&format!("step shaders total={}", counts.found));
    let failed_path = cache_dir.join("prepare-failed.txt");
    let failed_before: HashMap<String, String> = std::fs::read_to_string(&failed_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut w = l.splitn(3, ' ');
            Some((w.next()?.to_owned(), { w.next()?; w.next()?.to_owned() }))
        })
        .collect();
    let work = Work {
        cache: &cache,
        build: &build,
        report: options.report,
        list: options.list,
        seen: Mutex::new(HashSet::new()),
        seen_code: Mutex::new(HashSet::new()),
        failed_before,
        failed_now: Mutex::new(Vec::new()),
        counts: Mutex::new(counts),
        tally: Mutex::new(translate::Tally::new(options.list)),
        out: Mutex::new(Out { last: None }),
    };
    let watching = AtomicBool::new(true);
    std::thread::scope(|s| {
        s.spawn(|| {
            while watching.load(Ordering::Relaxed) {
                if play_run().is_some() {
                    let _ = STOP.compare_exchange(0, BY_PLAY, Ordering::Relaxed, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        for (path, _) in &with {
            if stop_asked() {
                break;
            }
            match std::fs::read(path) {
                Ok(data) => work.file(path, &data, options.jobs),
                Err(e) => lock(&work.out).line(&format!("note {} not read: {e}", path.display())),
            }
        }
        watching.store(false, Ordering::Relaxed);
    });
    let counts = work.counts.into_inner().unwrap_or_else(|e| e.into_inner());
    let failed_now = work.failed_now.into_inner().unwrap_or_else(|e| e.into_inner());
    let tally = work.tally.into_inner().unwrap_or_else(|e| e.into_inner());
    out.progress(&counts.line(), true);
    // The failed list: what was listed (and not tried again) and what failed now.
    if !failed_now.is_empty() {
        let mut text = std::fs::read_to_string(&failed_path).unwrap_or_default();
        for l in &failed_now {
            text.push_str(l);
            text.push('\n');
        }
        if let Err(e) = write_atomic(&failed_path, &text) {
            out.line(&format!("note {} not written: {e}", failed_path.display()));
        }
    }
    let mut reasons: Vec<_> = counts.reasons.iter().collect();
    reasons.sort_by_key(|(why, n)| (std::cmp::Reverse(**n), (*why).clone()));
    for (why, n) in reasons {
        out.line(&format!("reason {n} {why}"));
    }
    if options.report {
        for l in translate::lines(tally) {
            out.line(&format!("report {l}"));
        }
    }
    if stop_asked() {
        return finish(&mut out, Status::Stopped, &counts, Some(stop_why()));
    }
    let binary = std::env::current_exe().unwrap_or_default();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (size, mtime) = std::fs::metadata(&binary).map_or((0, 0), |m| {
        use std::os::unix::fs::MetadataExt;
        (m.len(), m.mtime())
    });
    let stamp = format!(
        "# nativ64-run --prepare: the last prepare that did all it was asked\n\
         base=larp\nbinary={}\nbinary_size={size}\nbinary_mtime={mtime}\nkey={key}\nhost={}\npipelines={}\n\
         shaders_found={}\nshaders_translated={}\nshaders_there={}\nshaders_failed={}\nshaders_failed_before={}\n\
         shaders_duplicates={}\nshaders_unreadable={}\nshaders_replaced={}\nshaders_replaced_without_translation={}\n\
         pipelines_made=0\npipelines_there=0\npipelines_failed=0\nseconds={:.0}\nfinished={now}\n",
        binary.display(),
        host.describe(),
        options.pipelines,
        counts.found,
        counts.translated,
        counts.there,
        counts.failed,
        counts.failed_before,
        counts.duplicates,
        counts.unreadable,
        counts.replaced,
        counts.replaced_without,
        began.elapsed().as_secs_f64(),
    );
    if let Err(e) = write_atomic(&cache_dir.join("prepare-stamp.txt"), &stamp) {
        out.line(&format!("note the stamp was not written: {e}"));
    }
    finish(&mut out, Status::Done, &counts, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options() {
        let a = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        let o = parse(&a("--pipelines used")).unwrap();
        assert_eq!((o.pipelines.as_str(), o.report, o.list, o.paths.len()), ("used", false, false, 0));
        let o = parse(&a("--pipelines=none --jobs 3 --list /a b")).unwrap();
        assert_eq!((o.jobs, o.report, o.list), (3, true, true));
        assert_eq!(o.paths, [PathBuf::from("/a"), PathBuf::from("b")]);
        assert!(parse(&a("--pipelines some")).is_err());
        assert!(parse(&a("--jobs 0")).is_err());
        assert!(parse(&a("--validate")).is_err());
    }

    #[test]
    fn host_from_the_cards() {
        let nv = Card { vendor: 0x10de, name: "NVIDIA Corporation GB202 [GeForce RTX 5090]".into() };
        let amd = Card { vendor: AMD, name: "Advanced Micro Devices, Inc. [AMD/ATI] Navi 48 [Radeon RX 9070/9070 XT/9070 GRE]".into() };
        let h = Host::of(std::slice::from_ref(&nv), None, None, None);
        assert_eq!((h.vendor, h.amd, h.wave, h.views), (Some(0x10de), false, 32, PORTABLE_VIEWS));
        // NVIDIA runs no waves of 64 and caps its heap: both variables change nothing
        assert_eq!(Host::of(std::slice::from_ref(&nv), None, Some("64"), Some("uncapped")), h);
        // two cards: the run's is the one vkd3d-proton's filter names
        let both = [amd.clone(), nv.clone()];
        assert_eq!(Host::of(&both, Some("RTX 5090"), Some("64"), None), h);
        let a = Host::of(&both, Some("RX 9070"), Some("64"), Some("Uncapped"));
        assert_eq!((a.amd, a.wave, a.views), (true, 64, UNCAPPED_VIEWS));
        assert_eq!(Host::of(&both, Some("Radeon"), None, None).wave, 32);
        // no filter: not known which card the run takes, none of AMD's forms
        let u = Host::of(&both, None, Some("64"), None);
        assert_eq!((u.vendor, u.amd, u.wave, u.views), (None, false, 32, PORTABLE_VIEWS));
        assert!(u.describe().starts_with("card unknown "));
        let ids = "# c\n10de  NVIDIA Corporation\n\t2b84  GB202 [x]\n\t2b85  GB202 [GeForce RTX 5090]\n\t\t1043 8945  sub\n10df  Other\n";
        assert_eq!(pci_name(ids, 0x10de, 0x2b85), "NVIDIA Corporation GB202 [GeForce RTX 5090]");
        assert_eq!(pci_name(ids, 0x10de, 0x1111), "NVIDIA Corporation");
        assert_eq!(pci_name(ids, 0x1234, 0x2b85), "");
    }

    #[test]
    fn layout_lists_files() {
        let dir = std::env::temp_dir().join(format!("nativ64-larp-layout-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("data/a")).unwrap();
        for f in ["x.exe", "data/a/one.ttpf", "data/a/two.ttpf", "data/a/skip.bin"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let text = r#"<Package><Chunk Id="1">
            <FileGroup SourcePath=".\" DestinationPath="\" Include="x.exe" />
            <FileGroup SourcePath=".\" DestinationPath="\" Include="missing.dll" />
            <FileGroup SourcePath=".\x\" DestinationPath="\data\a\" Include="*.ttpf" />
            </Chunk></Package>"#;
        let files = layout_entries(text, &dir);
        assert_eq!(files, [dir.join("x.exe"), dir.join("data/a/one.ttpf"), dir.join("data/a/two.ttpf")]);
        std::fs::write(dir.join("layout_test_xs.xml"), text).unwrap();
        let (all, layouts) = title_files(std::slice::from_ref(&dir));
        assert_eq!((all.len(), layouts.len()), (3, 1));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(wildcard("a*c?", "abxcd") && !wildcard("a*c", "abd") && wildcard("*", ""));
    }

    #[test]
    fn play_cmdline() {
        assert!(is_play_cmdline(b"/x/release/nativ64-run\0--timeout\0300\0game.exe\0"));
        assert!(!is_play_cmdline(b"/x/release/nativ64-run\0--prepare\0"));
        assert!(!is_play_cmdline(b"nativ64-runner\0--timeout\0"));
    }

    /// The key and the encoding are copies of larp-gpu's `shader_cache.rs`: when that file
    /// changes, `build_key`, `entry_input`, `translate_into`, `encode` and `decode` must be
    /// compared with it again, and this digest updated.
    #[test]
    fn larp_gpu_shader_cache_is_the_one_copied() {
        assert_eq!(
            blake3::hash(LARP_GPU_SHADER_CACHE.as_bytes()).to_hex()[..16].to_owned(),
            "2234ecc48f78816d",
            "larp-gpu's shader_cache.rs changed: check the copies in prepare.rs against it"
        );
    }
}
