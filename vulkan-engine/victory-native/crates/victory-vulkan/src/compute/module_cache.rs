//! A converted module carries its binding reflection. Immutable, content-addressed
//! files allow independent processes to publish different programs concurrently.
use super::Translation;
use anyhow::{Context, Result, ensure};
use blake3::Hash;
use std::{
    ffi::{CStr, OsStr, c_void},
    fs,
    io::{ErrorKind, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

unsafe extern "C" {
    fn dxil_spv_converter_run(converter: *mut c_void) -> i32;
}
fn converter_hash() -> Result<Hash> {
    // Identify the converter actually loaded by the linker. The ABI version
    // does not change on every compiler fix.
    let mut info = std::mem::MaybeUninit::uninit();
    ensure!(
        unsafe { libc::dladdr(dxil_spv_converter_run as *const c_void, info.as_mut_ptr()) } != 0,
        "cannot locate converter library"
    );
    let path = unsafe { info.assume_init().dli_fname };
    ensure!(!path.is_null(), "converter has no file name");
    let path = OsStr::from_bytes(unsafe { CStr::from_ptr(path) }.to_bytes());
    let mut h = blake3::Hasher::new();
    h.update_reader(fs::File::open(path)?)?;
    Ok(h.finalize())
}
pub(crate) struct Modules {
    dir: PathBuf,
    compiler: Hash,
    hits: AtomicU64,
    misses: AtomicU64,
    warned: AtomicBool,
}
impl Modules {
    pub(crate) fn open(dir: PathBuf) -> Result<Arc<Self>> {
        static CONVERTER: OnceLock<Result<Hash, String>> = OnceLock::new();
        let compiler = *CONVERTER
            .get_or_init(|| converter_hash().map_err(|e| e.to_string()))
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        fs::create_dir_all(&dir)?;
        Ok(Arc::new(Self {
            dir,
            compiler,
            hits: 0.into(),
            misses: 0.into(),
            warned: false.into(),
        }))
    }
    pub(super) fn key(&self, dxil: &[u8], words: u32, out: &Translation) -> Hash {
        let mut h = blake3::Hasher::new();
        h.update(b"victory-module-v1");
        h.update(self.compiler.as_bytes());
        h.update(blake3::hash(include_bytes!("../bridge.c")).as_bytes());
        h.update(&words.to_le_bytes());
        h.update(&[out.uniform, out.set]);
        h.update(dxil);
        h.finalize()
    }
    fn path(&self, key: Hash) -> PathBuf {
        self.dir.join(format!("{}.module", key.to_hex()))
    }
    fn warning(&self, e: &anyhow::Error) {
        if !self.warned.swap(true, Ordering::Relaxed) {
            eprintln!("VIctory Vulkan: module cache: {e}");
        }
    }
    pub(crate) fn stats(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }
    pub(super) fn load(&self, key: Hash, out: &mut Translation) -> Option<Vec<u32>> {
        let hit = match read(&self.path(key), key, out) {
            Ok(v) => v,
            Err(e) => {
                self.warning(&e);
                None
            }
        };
        if hit.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
        }
        hit
    }
    pub(super) fn save(&self, key: Hash, out: &Translation, spirv: &[u32]) {
        let put = || -> Result<()> {
            let mut data = Vec::with_capacity(572 + spirv.len() * 4);
            data.extend(key.as_bytes());
            data.extend(out.roots);
            data.extend(out.fixed_samplers);
            data.extend([out.textures, out.samplers, out.buffers, out.writes]);
            for n in [out.wave_min, out.wave_max, out.wave_preferred]
                .into_iter()
                .chain(out.local_size)
            {
                data.extend(n.to_le_bytes());
            }
            for w in spirv {
                data.extend(w.to_le_bytes());
            }
            let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
            file.write_all(blake3::hash(&data).as_bytes())?;
            file.write_all(&data)?;
            file.as_file().sync_all()?;
            file.persist(self.path(key))?;
            Ok(())
        };
        if let Err(e) = put() {
            self.warning(&e);
        }
    }
}
fn read(path: &Path, key: Hash, out: &mut Translation) -> Result<Option<Vec<u32>>> {
    let data = match fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let Some((digest, data)) = data.split_at_checked(32) else {
        return Ok(None);
    };
    const HEADER: usize = 32 + 256 + 256 + 4 + 24;
    if data.len() < HEADER + 20
        || !(data.len() - HEADER).is_multiple_of(4)
        || data[..32] != *key.as_bytes()
        || blake3::hash(data).as_bytes() != digest
    {
        return Ok(None);
    }
    let spirv = data[HEADER..]
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect::<Vec<_>>();
    if spirv[0] != 0x07230203 {
        return Ok(None);
    }
    out.roots.copy_from_slice(&data[32..288]);
    out.fixed_samplers.copy_from_slice(&data[288..544]);
    [out.textures, out.samplers, out.buffers, out.writes] =
        data[544..548].try_into().context("module flags")?;
    let mut words = data[548..HEADER]
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    out.wave_min = words.next().unwrap();
    out.wave_max = words.next().unwrap();
    out.wave_preferred = words.next().unwrap();
    out.local_size = std::array::from_fn(|_| words.next().unwrap());
    Ok(Some(spirv))
}
