//! `nativ64-run --prepare` on the larp base, without title files: a folder with one SGD5 file
//! that holds a small console compute program (packed, and once more as it is) and a container
//! that does not translate goes through the prepare worker with a fixed target, into a
//! cache folder under a HOME of its own. The entry is then read the way larp-gpu reads it: by
//! `larp_pipeline::Cache::get_or_convert` under the converter's name and version, with a
//! converter that must not run, and decoded. A second prepare translates nothing.
//!
//! larp's tree ships no console containers (larp-shader's tests build none), so the program is
//! made here in the layout `larp_shader::native` documents: an `XDAT` entry with a zlib-packed
//! `FSSM` blob whose compute record holds `s_endpgm`.
//!
//! One test: the process environment (`HOME`, `NATIV64_D3D12`) is set once, before the crate
//! reads it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use larp_pipeline::{Cache, Converter};
use nativ64_larp::prepare;

fn u32le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

/// A zlib stream of stored deflate blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(0xffff).peekable();
    if chunks.peek().is_none() {
        out.extend([1, 0, 0, 0xff, 0xff]);
    }
    while let Some(c) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        out.extend((c.len() as u16).to_le_bytes());
        out.extend((!(c.len() as u16)).to_le_bytes());
        out.extend(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend(((b << 16) | a).to_be_bytes());
    out
}

/// The FSSM blob of one compute program of `code` words, `threads` lanes a group.
fn fssm_compute(code: &[u32], threads: u32) -> Vec<u8> {
    const ABSENT: u64 = 0xDEAD_BEEF_DEAD_BEEF;
    let record_at = 0x68u64;
    let stage_data = 0x40usize;
    let code_at = record_at + 0x54 + stage_data as u64;
    let mut payload = Vec::new();
    payload.extend(6u64.to_le_bytes());
    for _ in 0..12 {
        payload.extend(ABSENT.to_le_bytes());
    }
    // slot 0x60: compute
    payload[0x60..0x68].copy_from_slice(&record_at.to_le_bytes());
    let mut record = vec![0u8; 0x54];
    record[0..8].copy_from_slice(&code_at.to_le_bytes());
    record[8..16].copy_from_slice(&((code.len() * 4) as u64).to_le_bytes());
    // wave32
    record[0x14..0x18].copy_from_slice(&u32le(1 << 5));
    // 4 VGPRs, 8 SGPRs
    record[0x50..0x54].copy_from_slice(&u32le(4 | (8 << 20)));
    payload.extend(&record);
    let mut stage = vec![0u8; stage_data];
    stage[0x28..0x2c].copy_from_slice(&u32le(threads));
    stage[0x2c..0x30].copy_from_slice(&u32le(1));
    stage[0x30..0x34].copy_from_slice(&u32le(1));
    payload.extend(&stage);
    for w in code {
        payload.extend(u32le(*w));
    }
    let mut out = b"FSSM".to_vec();
    out.extend(u32le(0x101));
    out.extend((payload.len() as u64).to_le_bytes());
    out.extend(payload);
    out
}

/// A DXBC container of `parts` (no digest: the translator does not check it).
fn container(parts: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let header = 0x20 + 4 * parts.len();
    let mut body = Vec::new();
    let mut offsets = Vec::new();
    for (fourcc, data) in parts {
        offsets.push((header + body.len()) as u32);
        body.extend(*fourcc);
        body.extend(u32le(data.len() as u32));
        body.extend(data);
    }
    let mut out = b"DXBC".to_vec();
    out.extend([0u8; 16]);
    out.extend([1, 0, 0, 0]);
    out.extend(u32le((header + body.len()) as u32));
    out.extend(u32le(parts.len() as u32));
    for o in offsets {
        out.extend(u32le(o));
    }
    out.extend(body);
    out
}

/// A console compute program that ends at once: a `DXIL` part with an `XDAT` index whose one
/// native entry is the packed FSSM blob.
fn compute_container() -> Vec<u8> {
    // s_endpgm
    let fssm = fssm_compute(&[0xBF81_0000], 64);
    let mut blob = b"XBCH".to_vec();
    let packed = zlib_stored(&fssm);
    blob.extend(u32le(3));
    blob.extend((packed.len() as u64).to_le_bytes());
    blob.extend((fssm.len() as u64).to_le_bytes());
    blob.extend(packed);
    let mut dxil = vec![0u8; 0x18];
    dxil.extend(b"XDAT");
    dxil.extend(u32le(1));
    dxil.extend(u32le(0x24));
    let blob_at = (dxil.len() + 12) as u32;
    dxil.extend(u32le(0x0d));
    dxil.extend(u32le(blob_at));
    dxil.extend(u32le(blob.len() as u32));
    dxil.extend(blob);
    container(&[(b"DXIL", dxil)])
}

/// An SGD5 record of `data` (`larp_game::sgd5`'s layout, a raw deflate stream).
fn sgd5_record(name: &str, data: &[u8]) -> Vec<u8> {
    let zlib = zlib_stored(data);
    let deflate = &zlib[2..zlib.len() - 4];
    let n = 12 + deflate.len() as u32;
    let mut out = vec![(name.len() + 1) as u8];
    out.extend(name.as_bytes());
    out.push(0);
    out.push(0x3c);
    out.extend(u32le(n));
    out.extend(u32le(0x000D_DCE7));
    out.extend(u32le(n));
    out.extend(u32le(data.len() as u32));
    out.extend(deflate);
    out
}

/// A converter that must not run: the entry is read, never made.
struct MustNotRun(AtomicBool);

impl Converter for MustNotRun {
    fn id(&self) -> &'static str {
        prepare::ENTRY
    }
    fn version(&self) -> u32 {
        prepare::ENTRY_VERSION
    }
    fn convert(&self, _: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.0.store(true, Ordering::Relaxed);
        anyhow::bail!("the entry should be in the cache")
    }
}

fn stamp(dir: &Path) -> std::collections::HashMap<String, String> {
    std::fs::read_to_string(dir.join("prepare-stamp.txt"))
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
        .collect()
}

#[test]
fn prepare_translates_into_the_cache_a_run_reads() {
    let root = std::env::temp_dir().join(format!("nativ64-larp-prepare-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let game = root.join("game");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&game).unwrap();
    // SAFETY: the test's only thread sets the environment before anything reads it.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("NATIV64_D3D12", "larp");
        std::env::remove_var("LARP_GAME_DIR");
        std::env::remove_var("NATIV64_WINDOW_TITLE");
    }
    nativ64_larp::preinit();
    assert_eq!(std::env::var("NATIV64_WINDOW_TITLE").unwrap(), "nativ64 launcher 1.5.2");

    let good = compute_container();
    // A container whose program the translator refuses: no DXIL part.
    let bad = container(&[(b"STAT", vec![0u8; 16])]);
    let mut file = b"SGD5\0\0\0\0".to_vec();
    file.extend(sgd5_record("CS_test_0000_Wrapped", &good));
    file.extend(&bad);
    file.extend(&good);
    std::fs::write(game.join("shaders.bin"), &file).unwrap();
    // The DLL sorts first. Only the distinct PC shader in it is an expected skip:
    // the copy of `bad` cannot excuse the missing DXIL in shaders.bin.
    let mut dll = container(&[(b"STAT", vec![1u8; 16])]);
    dll.extend(&bad);
    std::fs::write(game.join("amd_fidelityfx_upscaler_xbox.dll"), dll).unwrap();
    std::fs::write(game.join("nothing.bin"), b"no shader here").unwrap();

    let options = |more: &[&str]| {
        let args = ["--jobs", "2"].iter().chain(more).map(|s| s.to_string()).collect::<Vec<_>>();
        prepare::parse(&args).unwrap()
    };
    let target = prepare::Card { vendor: 0x10de, device: 0x2b85, name: "RTX 5090".into() };
    let host = prepare::Host::of(&[target], None, None, None);
    let game_arg = game.to_str().unwrap();
    let unknown = prepare::Host::of(&[], None, None, None);
    assert_eq!(prepare::run_for_host(options(&[game_arg]), unknown), prepare::REFUSED);
    assert_eq!(prepare::run_for_host(options(&[game_arg]), host.clone()), prepare::DONE);
    let cache_dir = root.join("state/nativ64-launcher/larp-cache");
    assert_eq!(prepare::shaders_dir(), cache_dir.join("shaders"));
    let s = stamp(&cache_dir);
    // the packed record, the stored copy inside it (stored deflate keeps the bytes), the
    // refused container and the stored copy after it, plus two containers in the DLL
    assert_eq!(s["shaders_found"], "6", "{s:?}");
    assert_eq!(s["shaders_translated"], "1", "{s:?}");
    assert_eq!(s["shaders_there"], "0", "{s:?}");
    assert_eq!(s["shaders_failed"], "1", "{s:?}");
    assert_eq!(s["shaders_skipped"], "1", "{s:?}");
    assert_eq!(s["shaders_duplicates"], "3", "{s:?}");

    // Read back as larp-gpu does: same converter name and version, the same input.
    let cache = Cache::open(prepare::shaders_dir()).unwrap();
    let build = prepare::build_key();
    let input = prepare::entry_input(&build, &good);
    assert_eq!(input.len(), prepare::KEYED + good.len());
    let reader = MustNotRun(AtomicBool::new(false));
    let path = cache.get_or_convert(&reader, &input).unwrap();
    assert!(!reader.0.load(Ordering::Relaxed), "the entry was not in the cache");
    let shader = prepare::decode(&std::fs::read(&path).unwrap()).expect("the entry decodes");
    assert_eq!(shader.stage, larp_shader::HwStage::Cs);
    assert_eq!(&shader.dxil[..4], b"DXBC");
    // The same translation as larp-shader's own, encoded as larp-gpu encodes it.
    let direct = larp_shader::emit::translate(&good).unwrap();
    assert_eq!(shader, direct);
    assert_eq!(std::fs::read(&path).unwrap(), prepare::encode(&direct));
    assert_eq!(cache.path_for(&prepare::entry_key(&build, &good)), path);

    let failed = std::fs::read_to_string(cache_dir.join("prepare-failed.txt")).unwrap();
    assert_eq!(failed.lines().count(), 2, "{failed}");
    let index = std::fs::read_to_string(cache_dir.join("prepare-files.txt")).unwrap();
    assert!(index.lines().any(|l| l.starts_with("0 ") && l.ends_with("nothing.bin")), "{index}");
    assert!(index.lines().any(|l| l.starts_with("4 ") && l.ends_with("shaders.bin")), "{index}");

    // Again: nothing is translated, the failure is not tried again.
    assert_eq!(prepare::run_for_host(options(&[game_arg]), host.clone()), prepare::DONE);
    let s = stamp(&cache_dir);
    assert_eq!((s["shaders_translated"].as_str(), s["shaders_there"].as_str()), ("0", "1"), "{s:?}");
    assert_eq!(s["shaders_skipped"], "1", "{s:?}");
    assert_eq!((s["shaders_failed"].as_str(), s["shaders_failed_before"].as_str()), ("1", "1"), "{s:?}");

    // larp's statistics: the program and its outcome counted, the container without code too.
    assert_eq!(prepare::run_for_host(options(&["--report", game_arg]), host), prepare::DONE);

    std::fs::remove_dir_all(&root).unwrap();
}
