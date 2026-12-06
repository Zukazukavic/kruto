//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content and by the translator
//! (the BLAKE3 of its sources) and its settings, so a changed translator
//! never serves an old translation. Entries go through
//! `victory-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use victory_pipeline::{Cache, Converter};
use victory_shader::emit::{HostShader, StaticSampler, TopLevelView, UserData};
use victory_shader::resource::RootIndexedView;
use victory_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "no shader cache"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What identifies a translation beside its container: the translator
/// (the BLAKE3 of its sources, `build.rs`), the settings it runs with, and
/// what it was told of the host. Not our executable: a rebuild of anything
/// else used to translate every shader again.
fn build() -> [u8; 32] {
    // The view heap's null slot differs by host GPU: a translation cached
    // without the clamp must not be served (`host_settings` below).
    crate::descriptor::host::probe_view_limit();
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    let fixed = FIXED.get_or_init(|| {
        let limit = victory_shader::emit::loop_limit();
        if limit != victory_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                "VICTORY_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut bytes = env!("VICTORY_TRANSLATOR").as_bytes().to_vec();
        bytes.extend_from_slice(&limit.to_le_bytes());
        // Which group barriers wait is part of the translation too.
        bytes.push(victory_shader::emit::group_sync());
        // So are the switches that pick the form of a wave64 program:
        // without them here a run with `VICTORY_WAVE_WIDE=0` was
        // served the translations an earlier run of the same
        // executable had cached with the switch unset.
        for name in [
            "VICTORY_WAVE_WIDE",
            "VICTORY_WAVE_DEEP_SKIPS",
            "VICTORY_WAVE_OWN_BITS",
            "VICTORY_WAVE_LOCAL",
            "VICTORY_F16_NEAREST",
            "VICTORY_FILTER_3D",
            "VICTORY_HELPER_OWN",
            "VICTORY_FIRSTLANE_OWN",
            "VICTORY_FIRST_HALF",
            "VICTORY_STRICT_JOINS",
            "VICTORY_MESH_OUTPUT_STRICT",
            "VICTORY_BVH_FENCES",
            "VICTORY_BVH_BOUNDS",
            "VICTORY_THREAD_TICKET",
            "VICTORY_CODE_TABLE_AFTER",
            "VICTORY_LDS_BOUNDS",
            "VICTORY_LDS_BOUNDS_EXEMPT",
            // The translator switches of check6960/main (fxceless f299fba, cd93552): not in
            // upstream's key, so a run with one of them changed was served the translations
            // cached without it.
            "VICTORY_LDS_START",
            "VICTORY_WAVE_LOOP_SKIPS",
            "VICTORY_MEMORY_NEAR",
            "VICTORY_WATER_TILE_SLOTS",
        ] {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(b'=');
            if let Some(value) = std::env::var_os(name) {
                bytes.extend_from_slice(value.as_encoded_bytes());
            }
            bytes.push(0);
        }
        // So is whether pixel programs keep the console's early depth test
        // (`VICTORY_EARLY_DEPTH=1`): only while it is on, so that the
        // translations cached without it are still served without it.
        if victory_shader::emit::early_depth() {
            tracing::info!(
                "VICTORY_EARLY_DEPTH=1: pixel programs whose console code tests depth before them get the host's early depth-stencil test"
            );
            bytes.extend_from_slice(b"VICTORY_EARLY_DEPTH=1");
            bytes.push(0);
        }
        // So is whether ray-tracing node tests all miss (`VICTORY_RAYS_MISS=1`
        // with the structure builder off, `VICTORY_BVH_BUILDER` not 1): only
        // while it is on, so that the translations cached without it (the
        // walk, whatever the builder's switch says) are still served without it.
        if victory_shader::emit::rays_miss() {
            tracing::info!(
                "VICTORY_RAYS_MISS=1 with the structure builder off: every ray-tracing node test of the title's programs finds nothing (box nodes no children, leaves a triangle miss)"
            );
            bytes.extend_from_slice(b"VICTORY_RAYS_MISS=1 VICTORY_BVH_BUILDER!=1");
            bytes.push(0);
        }
        // So is whether colour exports and float image stores are scrubbed
        // of NaN and infinity (`VICTORY_NAN_SCRUB=1`): only while it is on,
        // so that the translations cached without it are still served.
        if victory_shader::emit::nan_scrub() {
            tracing::info!("VICTORY_NAN_SCRUB=1: a NaN or an infinity a pixel program writes as a colour, or an image store as a float, becomes 0");
            bytes.extend_from_slice(b"VICTORY_NAN_SCRUB=1");
            bytes.push(0);
        }
        // So is the split-wave fallback (`VICTORY_WAVE_SPLIT=1`), only while
        // it is on.
        if victory_shader::emit::wave_split() {
            tracing::info!("VICTORY_WAVE_SPLIT=1: wave64 compute programs no other form gives 32-lane waves get the split-wave fallback");
            bytes.extend_from_slice(b"VICTORY_WAVE_SPLIT=1");
            bytes.push(0);
        }
        // So is the answer of a ray-tracing node test for an instance or a
        // procedural node (all ones with the structure builder on, upstream
        // PR #403): only while it is on, so that the translations cached
        // without the builder are still served without it.
        if victory_shader::emit::other_nodes_all_ones() {
            bytes.extend_from_slice(b"VICTORY_BVH_BUILDER=1 instance and procedural nodes answer all ones");
            bytes.push(0);
        }
        // So is whether the scan for whole-wave sections stops at an
        // unmatched saveexec (`VICTORY_WAVE_PAST_UNMATCHED=0`), while it does.
        if !victory_shader::emit::wave_past_unmatched() {
            tracing::info!(
                "VICTORY_WAVE_PAST_UNMATCHED=0: the scan for whole-wave sections stops at a saveexec of every lane whose restore is in a later block, as before"
            );
            bytes.extend_from_slice(b"VICTORY_WAVE_PAST_UNMATCHED=0");
            bytes.push(0);
        }
        // So are the translator's other switches that choose a program's form
        // (`victory_shader::emit::chosen_forms`), each only while it is set away
        // from its default.
        let chosen = victory_shader::emit::chosen_forms();
        if !chosen.is_empty() {
            tracing::info!(switches = %chosen.trim_end(), "translator switches away from their defaults: translations are cached apart");
            bytes.extend_from_slice(chosen.as_bytes());
            bytes.push(0);
        }
        // So is the proof of a waterfall by its shape (`VICTORY_WATERFALL_SHAPE=0`
        // turns it off): it was in no key (found by the test below). Only
        // while the variable is set, so that the translations cached with it
        // unset are still served.
        if let Some(value) = std::env::var_os("VICTORY_WATERFALL_SHAPE") {
            bytes.extend_from_slice(b"VICTORY_WATERFALL_SHAPE=");
            bytes.extend_from_slice(value.as_encoded_bytes());
            bytes.push(0);
        }
        // And which clean-up passes ran over the translated code.
        bytes.extend_from_slice(&victory_shader::emit::shader_opt().to_le_bytes());
        // So is hardware ray tracing (`VICTORY_NATIVE_RT=1`): only while it
        // is on, and last, so that every translation cached without it keeps
        // its key. (No translation differs with it yet: the lift of the
        // title's traversal loops is not ported. The key is ready for it.)
        append_native_rt_key(&mut bytes, victory_shader::emit::native_rt());
        bytes
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    for value in victory_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    *hash.finalize().as_bytes()
}

/// The key's piece for hardware ray tracing: nothing unless it is on.
/// (After foxhound PR #40, 47deda8, there from aleksesipenko/VIctory-RTX
/// 6bfcaee; the lift's own switches join it when the lift is ported.)
fn append_native_rt_key(bytes: &mut Vec<u8>, on: bool) {
    if on {
        bytes.extend_from_slice(b"VICTORY_NATIVE_RT=1\0");
    }
}

/// What tells one set of translations from another ([`build`]).
pub(crate) fn translation() -> [u8; 32] {
    build()
}

/// Puts the translation of `container` into the cache before any title asks
/// for it (`victory shaders`): whether it was there already, or why it does
/// not translate. The host is opened first, as a run does: what the card
/// can do decides the form of some programs.
pub fn precompile(container: &[u8]) -> Result<bool, String> {
    let _ = crate::host::host();
    let misses = MISSES.load(Ordering::Relaxed);
    host_shader(container)?;
    // (Counts other threads' misses too: the caller only adds them up.)
    Ok(MISSES.load(Ordering::Relaxed) == misses)
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    host_shader_as(container, false)
}

/// The translation of a pixel shader container for draws under the
/// console's sample mask (`victory_shader::emit::with_pixel_mask`), cached
/// apart from its plain one: the plain one's key is as it was.
pub(crate) fn host_shader_masked(container: &[u8]) -> Result<HostShader, String> {
    host_shader_as(container, true)
}

fn host_shader_as(container: &[u8], masked: bool) -> Result<HostShader, String> {
    // (The container's name as run logs give it, for the settings that name programs.)
    let translate = |c: &[u8]| {
        let hash = blake3::hash(c).to_hex();
        let run = || victory_shader::emit::with_program(&hash[..16], || {
            let out = victory_shader::emit::translate(c);
            // (The programs still held to their header's LDS size: the mesh ones, which
            // `VICTORY_LDS_MESH_FREE=1` would free; with diagnostics the others too, to find
            // face programs missing from the exempt list.)
            let (accesses, mesh) = (victory_shader::emit::lds_clamped(), victory_shader::emit::lds_clamped_mesh());
            if accesses > 0 && (mesh || cfg!(feature = "diagnostics")) {
                tracing::info!(shader = &hash[..16], accesses, mesh, "LDS bounds kept");
            }
            out
        });
        let out = if masked { victory_shader::emit::with_pixel_mask(run) } else { run() }.map_err(|e| e.to_string());
        // (A program in a form one of the translator's off-by-default switches gave it:
        // named, so that a preparation's log tells which programs each switch changed.)
        if let Some(form) = victory_shader::emit::switched_form() {
            tracing::info!(program = &hash[..16], form, "a wave64 compute program was translated in a form a switch chose");
        }
        // (A program split in two host waves whose shared-memory writes inside lane
        // branches no barrier orders: taken not to hit the same dword from both halves.
        // Named, so that a preparation's log lists the programs that rest on that.)
        let trusted = victory_shader::emit::lds_trusted();
        if trusted > 0 && out.is_ok() {
            tracing::info!(
                program = &hash[..16],
                regions = trusted,
                "a wave64 compute program runs as two host waves with shared-memory writes no barrier orders: taken not to meet"
            );
        }
        out
    };
    match CACHE.get() {
        Some(cache) => {
            let build = if masked {
                let mut key = blake3::Hasher::new();
                key.update(&build());
                key.update(b"pixel-mask");
                *key.finalize().as_bytes()
            } else {
                build()
            };
            cached(cache, &build, container, translate)
        }
        None => translate(container),
    }
}

/// The cache entry's converter: the build and the container in, the
/// encoded translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        "shader.dxil"
    }
    fn version(&self) -> u32 {
        // The build fingerprint in the input does the versioning.
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[32..]).map_err(anyhow::Error::msg)?;
        Ok(encode(&shader))
    }
}

fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = [&build[..], container].concat();
    let converter = Translate {
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        if let Some(shader) = std::fs::read(&path).ok().and_then(|b| decode(&b)) {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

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

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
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
    // The top levels of lifted traversals (hardware ray tracing): written
    // only where there are some, so that every other translation's bytes
    // are what they were.
    if !s.top_levels.is_empty() {
        word(&mut out, s.top_levels.len() as u32);
        for t in &s.top_levels {
            let (indexed, constant_slot, dword, shift) = match t.index {
                Some((slot, dword, shift)) => (1, u32::from(slot), dword, u32::from(shift)),
                None => (0, 0, 0, 0),
            };
            for value in [
                u32::from(t.slot),
                t.table_slot.map_or(u32::MAX, u32::from),
                t.byte_offset,
                indexed,
                constant_slot,
                dword,
                shift,
            ] {
                word(&mut out, value);
            }
        }
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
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
    let mut top_levels = Vec::new();
    if !r.0.is_empty() {
        let n = r.word()? as usize;
        // (a list that is there is not empty: `encode` writes none then)
        if n == 0 {
            return None;
        }
        for _ in 0..n {
            let slot = u8::try_from(r.word()?).ok()?;
            let table_slot = match r.word()? {
                u32::MAX => None,
                x => Some(u8::try_from(x).ok()?),
            };
            let byte_offset = r.word()?;
            let (indexed, constant_slot, dword, shift) = (r.word()?, r.word()?, r.word()?, r.word()?);
            let index = match indexed {
                0 => None,
                1 => Some((u8::try_from(constant_slot).ok()?, dword, u8::try_from(shift).ok().filter(|&s| s < 32)?)),
                _ => return None,
            };
            top_levels.push(TopLevelView { slot, table_slot, byte_offset, index });
        }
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
        top_levels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every switch the translator reads (`victory_shader::emit::SWITCHES`,
    /// gathered from its sources at build time) is named in the key's code
    /// above (in the list hashed by name and value, or in one of the pieces
    /// added while a switch is on), is in the key another way, or changes no
    /// translation. A new one that is none of these fails here instead of
    /// being served translations made without it (VIctory-NVIDIA PR #807;
    /// there against a list, here against this file's own text, so the list
    /// stays where it is).
    /// Without hardware ray tracing the key's bytes are what they were.
    #[test]
    fn the_key_without_native_rt_keeps_its_bytes() {
        let key = |on| {
            let mut bytes = b"existing key".to_vec();
            append_native_rt_key(&mut bytes, on);
            bytes
        };
        assert_eq!(key(false), b"existing key");
        assert_ne!(key(true), b"existing key");
    }

    #[test]
    fn every_switch_of_the_translator_is_in_the_key() {
        // `group_sync`, `host_settings` (`host_rdna`) and `shader_opt`, whose values are hashed.
        const ELSEWHERE: &[&str] = &["VICTORY_GROUP_SYNC", "VICTORY_RDNA_FLOAT", "VICTORY_SHADER_OPT"];
        // What it says or writes out beside a translation, the host its
        // tests run on, where its tools are, and its build's own names.
        const NOT_TRANSLATION: &[&str] = &[
            "VICTORY_WAVE_WHY",
            "VICTORY_DESC_WHY",
            "VICTORY_EMIT_DUMP",
            "VICTORY_FOLD_DUMP",
            "VICTORY_SHADER_CENSUS",
            "VICTORY_WARP",
            "VICTORY_D3D12_DEBUG",
            "VICTORY_DXIL",
            "VICTORY_PC_DXC",
            "VICTORY_CONSOLE_DXC",
            "VICTORY_DIFF_ONLY",
            "VICTORY_PROBE",
            "VICTORY_REF_VS",
            "VICTORY_REF_PS",
            "VICTORY_SHADER_SOURCE_HASH",
            "VICTORY_SHADER_SWITCHES",
        ];
        // The switches that choose a program's form, in the key through the text of
        // `victory_shader::emit::chosen_forms` while they are set away from their
        // defaults (the second import of upstream's pull requests, 2026-11-29).
        const CHOSEN_FORMS: &[&str] = &[
            "VICTORY_TRANSLATOR_NOT",
            "VICTORY_WAVE_WIDE_MORE",
            "VICTORY_SAFE_SINGLE_WAVE",
            "VICTORY_LDS_INIT_HOIST",
            "VICTORY_LDS_MESH_FREE",
            "VICTORY_WAVE_FOLDED",
            "VICTORY_WAVE_FOLDED_ONLY",
            "VICTORY_WAVE_FOLDED_SKIP",
            "VICTORY_WAVE_WIDE_FALLBACK",
            "VICTORY_WAVE_WIDE_FALLBACK_SKIP",
            // (foxhound PR #25 keys on the first two by name and value; here each joins the
            // key only while it is `1`, so the translations cached without it stay served)
            "VICTORY_LOOPS_WAVE",
            "VICTORY_LDS_FIRST_INIT",
            "VICTORY_WAVE_STALL_SKIPS",
            "VICTORY_LDS_LOOP_ATOMICS",
            // (the lift of the title's traversal loops, while `VICTORY_NATIVE_RT=1`)
            "VICTORY_NATIVE_RT_ANYHIT",
            "VICTORY_NATIVE_RT_TWO_PASS",
            "VICTORY_NATIVE_RT_FBT_TWOPASS",
            "VICTORY_NATIVE_RT_TLAS",
            "VICTORY_NATIVE_RT_FILTER",
        ];
        let source = include_str!("shader_cache.rs");
        let code = &source[..source.find("\n#[cfg(test)]").expect("the tests follow the code")];
        // (a name, not the beginning of a longer one)
        let named = |name: &str| {
            code.match_indices(name).any(|(at, _)| {
                !code[at + name.len()..].starts_with(|c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            })
        };
        let read: Vec<&str> = victory_shader::emit::SWITCHES.split(',').filter(|s| !s.is_empty()).collect();
        assert!(read.contains(&"VICTORY_WAVE_WIDE"), "the translator's switches are listed: {read:?}");
        let unkeyed: Vec<&str> = read
            .iter()
            .copied()
            .filter(|s| !named(s) && !ELSEWHERE.contains(s) && !NOT_TRANSLATION.contains(s) && !CHOSEN_FORMS.contains(s))
            .collect();
        assert!(unkeyed.is_empty(), "switches the translator reads that the shader cache's key leaves out: {unkeyed:?}");
        for name in ELSEWHERE {
            assert!(read.contains(name), "{name} is not read by the translator any more");
        }
    }

    fn shader() -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![1],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
            top_levels: Vec::new(),
        }
    }

    /// A translation with lifted traversals keeps its top levels through the
    /// cache, and one without them is stored in the bytes it always had.
    #[test]
    fn top_levels_come_back_and_cost_nothing_where_there_are_none() {
        let plain = shader();
        let mut lifted = shader();
        lifted.top_levels = vec![
            TopLevelView { slot: 251, table_slot: Some(1), byte_offset: 32, index: None },
            TopLevelView { slot: 250, table_slot: None, byte_offset: 0, index: Some((2, 3, 5)) },
        ];
        let (plain_bytes, lifted_bytes) = (encode(&plain), encode(&lifted));
        assert_eq!(decode(&plain_bytes), Some(plain));
        assert_eq!(decode(&lifted_bytes), Some(lifted));
        assert_eq!(lifted_bytes[..plain_bytes.len()], plain_bytes[..]);
        assert_eq!(lifted_bytes.len(), plain_bytes.len() + 4 + 2 * 7 * 4);
        // (a cut-off list is no translation)
        assert_eq!(decode(&lifted_bytes[..lifted_bytes.len() - 4]), None);
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        // Another build translates again.
        assert_eq!(cached(&cache, &[8; 32], container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        // A damaged entry is a miss, translated and stored again.
        for e in walk(dir.path()) {
            std::fs::write(e, b"VSH1 broken").unwrap();
        }
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        // Failures are not stored.
        let fail = |_: &[u8]| Err::<HostShader, _>("unsupported".to_owned());
        assert!(cached(&cache, &build, b"other", fail).is_err());
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&shader());
        assert_eq!(decode(&bytes), Some(shader()));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH0"), None);
    }
}
