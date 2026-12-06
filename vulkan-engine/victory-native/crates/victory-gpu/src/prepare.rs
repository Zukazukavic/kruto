//! The renderer's part of a prepare: the shaders and host pipelines of the
//! pipeline book (`pipeline::known`, written by runs with
//! `VICTORY_PIPELINE_BOOK=1`) made into the caches a run reads, with no
//! title loaded. The Linux counterpart of the fork's `victory shaders` and
//! `victory warm` (apps/victory, built on Windows only); nativ64-victory's
//! `prepare` is the program (`nativ64-run --prepare`).
//!
//! The process that calls this must be the play binary itself, opened on the
//! card and the vkd3d-proton of a run: the translation key
//! (`shader_cache::build`) is this crate's build and settings and what the
//! host tells the translator ([`open_host`] opens it as a run does), and the
//! driver's cache and vkd3d-proton's are kept by program.

use std::path::{Path, PathBuf};

/// A container of the book, by its place in `known-shaders.bin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BookShader {
    /// Its stage as the book numbers them (`known::STAGES`).
    pub stage: u8,
    /// The container's BLAKE3.
    pub hash: [u8; 32],
    at: u64,
    len: u32,
}

impl BookShader {
    /// The name logs give the shader: the first 16 hex digits of its hash.
    pub fn name(&self) -> String {
        self.hash[..8].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The container, read from the book (`file`: [`book_file`], opened).
    pub fn read(&self, file: &std::fs::File) -> std::io::Result<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        let mut bytes = vec![0; self.len as usize];
        file.read_exact_at(&mut bytes, self.at)?;
        Ok(bytes)
    }
}

/// The book's file of shader containers in the pipeline folder `dir`.
pub fn book_file(dir: &Path) -> PathBuf {
    dir.join("known-shaders.bin")
}

/// Every container of the book in `dir`, in the book's order (a torn end is
/// not read).
pub fn book_shaders(dir: &Path) -> Vec<BookShader> {
    let mut out = Vec::new();
    crate::pipeline::known::walk_shaders(dir, |stage, hash, at, len| out.push(BookShader { stage, hash, at, len }));
    out
}

/// Opens the host device as a run does (`crate::host::host`): the adapter's
/// name, or why there is none.
pub fn open_host() -> Result<String, String> {
    let host = crate::host::host().ok_or("no host Direct3D 12 device")?;
    let name = host.adapter_name();
    if !name.is_empty() {
        return Ok(name);
    }
    // SAFETY: a plain query.
    let luid = unsafe { host.device.GetAdapterLuid() };
    Ok(format!("adapter LUID {:#x}:{:#x}", luid.HighPart, luid.LowPart))
}

/// The first 16 hex digits of the translation key runs file their
/// translations under (`shader_cache::translation`), once [`open_host`] has
/// opened the host.
pub fn translation_key() -> String {
    crate::shader_cache::translation()[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether the shader cache in `dir` holds a translation of `container`
/// under the key this process translates with (once [`open_host`] has
/// opened the host): the entry `shader_cache`'s lookup finds first (its
/// converter `shader.dxil`, version 1, the key and then the container in).
/// A prepare asks this first so that what is there is counted as there, and
/// neither read nor translated again. (`a_prepared_shader_is_found_by_the_runs_lookup`
/// keeps the two in step.)
pub fn in_cache(dir: &Path, container: &[u8]) -> bool {
    struct Entry;
    impl victory_pipeline::Converter for Entry {
        fn id(&self) -> &'static str {
            "shader.dxil"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, _: &[u8]) -> anyhow::Result<Vec<u8>> {
            anyhow::bail!("only looked up")
        }
    }
    let input = [&crate::shader_cache::translation()[..], container].concat();
    let key = victory_pipeline::CacheKey::new(&Entry, &input);
    let hex = key.to_hex();
    dir.join(&hex[..2]).join(&hex[2..]).is_file()
}

/// Puts the translation of `container` into the shader cache unless it is
/// there (`shader_cache::precompile`, the play path's own lookup); why not,
/// if it does not translate. A translator panic is an answer too.
pub fn translate(container: &[u8]) -> Result<(), String> {
    match std::panic::catch_unwind(|| crate::shader_cache::precompile(container)) {
        Ok(done) => done.map(drop),
        Err(panic) => Err(format!(
            "the translator panicked: {}",
            panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default()
        )),
    }
}

/// Shaders found in the shader cache and translated into it since the start,
/// by every caller ([`translate`] and the pipelines' own).
pub fn shader_counts() -> (u64, u64) {
    crate::shader_cache::counts()
}

#[cfg(test)]
mod tests {
    use super::*;
    use victory_shader::FourCC;

    /// A console compute container as the AMD upscaler's are made (an
    /// `ACCC` part of `FSPX` form, `victory_shader::native::fspx_program`):
    /// 64 threads in waves of 32, one instruction (`s_endpgm`).
    pub(crate) fn compute_container(salt: u32) -> Vec<u8> {
        let mut packet = vec![0u8; 0x1c];
        packet[0x0c..0x0e].copy_from_slice(&64u16.to_le_bytes());
        packet[0x0e..0x10].copy_from_slice(&1u16.to_le_bytes());
        packet[0x10..0x12].copy_from_slice(&1u16.to_le_bytes());
        packet[0x12..0x14].copy_from_slice(&(1u16 << 4).to_le_bytes());
        let code = 0xBF81_0000u32.to_le_bytes().to_vec();
        let mut meta = Vec::new();
        for w in [0x403u32, 0, 1] {
            meta.extend(w.to_le_bytes());
        }
        meta.extend(u64::from(salt).to_le_bytes());
        meta.extend([0x40, 0, 0, 0]);
        let mut hash = [0u8; 32];
        hash[0] = 0x43;
        meta.extend(hash);
        let size = meta.len() as u32 - 0x14;
        meta[4..8].copy_from_slice(&size.to_le_bytes());
        let entries = [(0u32, &packet), (6, &code), (7, &meta)];
        let mut fspx = Vec::new();
        fspx.extend(b"FSPX");
        fspx.extend(1u32.to_le_bytes());
        fspx.extend((entries.len() as u32).to_le_bytes());
        fspx.extend(0u32.to_le_bytes());
        let mut offset = 0x10 + 16 * entries.len() as u32;
        for (kind, data) in entries {
            for w in [kind, offset, data.len() as u32, 0] {
                fspx.extend(w.to_le_bytes());
            }
            offset += data.len() as u32;
        }
        for (_, data) in entries {
            fspx.extend(data.iter());
        }
        let total = fspx.len() as u32;
        fspx[12..16].copy_from_slice(&total.to_le_bytes());
        // The container around it (`victory_shader::dxbc`'s layout: header, part offsets,
        // parts; its own builder is for that crate's tests only).
        let total = 32 + 4 + 8 + fspx.len();
        let mut out = b"DXBC".to_vec();
        out.extend([0; 16]);
        out.extend(1u16.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend((total as u32).to_le_bytes());
        out.extend(1u32.to_le_bytes());
        out.extend(36u32.to_le_bytes());
        out.extend(FourCC::ACCC.0);
        out.extend((fspx.len() as u32).to_le_bytes());
        out.extend(fspx);
        out
    }

    fn files(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(files(&p));
            } else if !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".tmp")) {
                out.push(p);
            }
        }
        out
    }

    /// A container translated by the prepare is found again by the run's
    /// lookup (`shader_cache::host_shader`, what a title pipeline's shader
    /// asks): no second translation is stored, and it is the same shader.
    #[test]
    fn a_prepared_shader_is_found_by_the_runs_lookup() {
        // (The cache folder is the process's from now on: kept, not removed,
        // as another test may translate into it later.)
        let dir = std::env::temp_dir().join("victory-prepare-test-cache");
        let _ = std::fs::remove_dir_all(&dir);
        crate::shader_cache::use_shader_cache(dir.clone());
        let container = compute_container(std::process::id());
        let direct = victory_shader::emit::translate(&container).expect("the synthetic stage translates");
        assert!(!in_cache(&dir, &container));
        assert_eq!(translate(&container), Ok(()));
        assert!(in_cache(&dir, &container), "found where the run's lookup put it");
        assert!(!in_cache(&dir, &compute_container(std::process::id() + 1)));
        let mine: Vec<PathBuf> = files(&dir);
        assert!(!mine.is_empty(), "an entry in the cache");
        let before = std::fs::metadata(&mine[0]).and_then(|m| m.modified()).ok();
        let found = crate::shader_cache::host_shader(&container).expect("found");
        assert_eq!(found.dxil, direct.dxil);
        assert_eq!(files(&dir).len(), mine.len(), "nothing translated again");
        assert_eq!(std::fs::metadata(&mine[0]).and_then(|m| m.modified()).ok(), before);
        // Again: there.
        assert_eq!(translate(&container), Ok(()));
        assert_eq!(files(&dir).len(), mine.len());
        // One that does not translate says why, and is not stored.
        let broken = b"DXBC and nothing".to_vec();
        assert!(translate(&broken).is_err());
        assert_eq!(files(&dir).len(), mine.len());
    }

    /// A book of one compute pipeline, made on the host (the integrated
    /// Radeon under the suite's environment) as the prepare's pipeline step
    /// makes them (`known::make_while`); a stop before it leaves it.
    #[test]
    fn a_tiny_book_makes_its_pipeline_on_the_host() {
        let Ok(adapter) = open_host() else {
            eprintln!("no host device: not tried");
            return;
        };
        eprintln!("host: {adapter}");
        let dir = std::env::temp_dir().join(format!("victory-prepare-pipelines-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = compute_container(7);
        let hash = *blake3::hash(&c).as_bytes();
        let mut shaders = vec![5u8];
        shaders.extend(hash);
        shaders.extend((c.len() as u32).to_le_bytes());
        shaders.extend(&c);
        std::fs::write(book_file(&dir), &shaders).unwrap();
        let mut entry = vec![0xab; 16];
        entry.push(1);
        entry.push(5);
        entry.extend(hash);
        entry.push(0);
        let mut pipelines = (entry.len() as u32).to_le_bytes().to_vec();
        pipelines.extend(&entry);
        std::fs::write(dir.join("known-pipelines.bin"), &pipelines).unwrap();
        assert_eq!(crate::pipeline::known::keys(&dir), ["ab".repeat(16)]);
        let mut seen = Vec::new();
        crate::pipeline::known::make_while(&dir, &[0], || false, |n, came| seen.push((n, came.map(|c| c.1))));
        assert!(seen.is_empty(), "stopped before it");
        crate::pipeline::known::make_while(&dir, &[0], || true, |n, came| seen.push((n, came.map(|c| c.1))));
        assert_eq!(seen, [(0, None), (0, Some(true))]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_book_is_read_by_place_and_a_torn_end_is_left() {
        let dir = std::env::temp_dir().join(format!("victory-prepare-book-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = Vec::new();
        let containers = [compute_container(1), compute_container(2)];
        for (stage, c) in [(5u8, &containers[0]), (1, &containers[1])] {
            bytes.push(stage);
            bytes.extend(blake3::hash(c).as_bytes());
            bytes.extend((c.len() as u32).to_le_bytes());
            bytes.extend(c);
        }
        bytes.extend([5, 1, 2, 3]);
        std::fs::write(book_file(&dir), &bytes).unwrap();
        let book = book_shaders(&dir);
        assert_eq!(book.len(), 2);
        let file = std::fs::File::open(book_file(&dir)).unwrap();
        for (shader, c) in book.iter().zip(&containers) {
            assert_eq!(&shader.read(&file).unwrap(), c);
            assert_eq!(shader.name(), blake3::hash(c).to_hex()[..16]);
        }
        assert_eq!((book[0].stage, book[1].stage), (5, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
