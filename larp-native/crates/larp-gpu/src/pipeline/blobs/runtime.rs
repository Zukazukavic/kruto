//! Native blob compatibility. The vkd3d cache header alone doesn't distinguish
//! locally patched builds. Identify the objects the ELF loader actually loaded,
//! but only those in the graphics stack, not unrelated preloads.
use object::{LittleEndian as LE, elf, read::elf::NoteIterator};
use std::{
    ffi::CStr,
    fs::File,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
};

fn content_id(file: File) -> Option<Vec<u8>> {
    let mut h = blake3::Hasher::new();
    h.update_reader(file).ok()?;
    Some([b"content:".as_slice(), h.finalize().as_bytes()].concat())
}

/// The loader pins these segments during dl_iterate_phdr. Read a note only
/// if it lies wholly inside a readable, file-backed LOAD segment.
unsafe fn build_id(base: u64, ph: &[libc::Elf64_Phdr]) -> Option<Option<Vec<u8>>> {
    for note in ph
        .iter()
        .filter(|p| p.p_type == libc::PT_NOTE && p.p_filesz > 0)
    {
        let end = note.p_vaddr.checked_add(note.p_filesz)?;
        if !ph.iter().any(|p| {
            p.p_type == libc::PT_LOAD
                && p.p_flags & libc::PF_R != 0
                && p.p_vaddr <= note.p_vaddr
                && p.p_vaddr
                    .checked_add(p.p_filesz)
                    .is_some_and(|last| end <= last)
        }) {
            continue;
        }
        let ptr = base.checked_add(note.p_vaddr)? as *const u8;
        let bytes =
            unsafe { std::slice::from_raw_parts(ptr, usize::try_from(note.p_filesz).ok()?) };
        for n in NoteIterator::<elf::FileHeader64<LE>>::new(LE, note.p_align, bytes).ok()? {
            let n = n.ok()?;
            if n.n_type(LE) == elf::NT_GNU_BUILD_ID
                && n.name() == elf::ELF_NOTE_GNU
                && !n.desc().is_empty()
            {
                return Some(Some([b"build-id:".as_slice(), n.desc()].concat()));
            }
        }
    }
    Some(None)
}

/// (Device, inode, pathname) in the kernel's VMA namespace.
fn mapping(maps: &str, address: usize) -> Option<(u64, u64, &str)> {
    for line in maps.lines() {
        let mut rest = line;
        let mut field = || {
            let (f, tail) = rest.trim_start().split_once(char::is_whitespace)?;
            rest = tail;
            Some(f)
        };
        let (lo, hi) = field()?.split_once('-')?;
        if !(usize::from_str_radix(lo, 16).ok()?..usize::from_str_radix(hi, 16).ok()?)
            .contains(&address)
        {
            continue;
        }
        field()?;
        field()?; // permissions and offset
        let (major, minor) = field()?.split_once(':')?;
        let dev = libc::makedev(
            u32::from_str_radix(major, 16).ok()?,
            u32::from_str_radix(minor, 16).ok()?,
        );
        return Some((dev, field()?.parse().ok()?, rest.trim_start()));
    }
    None
}

/// Hash only the inode the loader mapped, not a replacement at the same path.
fn mapped_file(maps: &str, address: usize) -> Option<File> {
    let (dev, ino, path) = mapping(maps, address)?;
    if ino == 0 || path.ends_with(" (deleted)") {
        return None;
    }
    let file = File::open(path).ok()?;
    let stat = file.metadata().ok()?;
    if stat.ino() != ino {
        return None;
    }
    if stat.dev() != dev {
        // Btrfs stat reports a subvolume device, maps the filesystem device.
        // Compare both VMAs in a single maps snapshot instead. The pathname
        // must also match (different subvolumes can have the same inode).
        // SAFETY: private one-byte mapping, never accessed, unmapped below.
        let probe = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                1,
                libc::PROT_NONE,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if probe == libc::MAP_FAILED {
            return None;
        }
        let same = std::fs::read_to_string("/proc/self/maps").is_ok_and(|now| {
            let expected = Some((dev, ino, path));
            mapping(&now, address) == expected && mapping(&now, probe as usize) == expected
        });
        unsafe {
            libc::munmap(probe, 1);
        }
        if !same {
            return None;
        }
    }
    Some(file)
}

// Collected under the loader lock. The slow content hash can then run
// without the lock, without resolving the address or pathname again.
enum Pinned {
    BuildId(Vec<u8>),
    Inode(File),
}

impl Pinned {
    fn capture(id: Option<Vec<u8>>, fallback: impl FnOnce() -> Option<File>) -> Option<Self> {
        match id {
            Some(id) => Some(Self::BuildId(id)),
            None => fallback().map(Self::Inode),
        }
    }

    fn identity(self) -> Option<Vec<u8>> {
        match self {
            Self::BuildId(id) => Some(id),
            Self::Inode(file) => content_id(file),
        }
    }
}

const LARP: &[u8] = b":larp-runtime";
const ICD: &[u8] = b":vulkan-icd";

fn graphics_name(name: &[u8], owns_runtime: bool, is_icd: impl FnOnce() -> bool) -> Option<&[u8]> {
    if owns_runtime {
        Some(LARP) // Also covers larp statically linked into the executable.
    } else if name.starts_with(b"libvkd3d-") || name.starts_with(b"libdxil-spirv") {
        Some(name)
    } else if is_icd() {
        Some(ICD)
    } else {
        None
    }
}

fn scope(header: &[u8], driver: u32, mut objects: Vec<(Vec<u8>, Vec<u8>)>) -> Option<String> {
    if driver == 0
        || !objects
            .iter()
            .any(|(n, _)| n.starts_with(b"libvkd3d-proton-d3d12core.so"))
        || ![LARP, ICD]
            .iter()
            .all(|role| objects.iter().any(|(n, _)| n == role))
    {
        return None;
    }
    objects.sort_unstable();
    let mut hash = blake3::Hasher::new();
    for part in [
        b"native-blob-runtime-v2".as_slice(),
        header,
        &driver.to_le_bytes(),
    ]
    .into_iter()
    .chain(
        objects
            .iter()
            .flat_map(|(name, id)| [name.as_slice(), id.as_slice()]),
    ) {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    Some(hash.finalize().to_hex().to_string())
}

pub(super) fn identify(header: &[u8]) -> Option<String> {
    let driver = crate::vk_interop::driver_version(&crate::host::host()?.device)?;
    type Loaded = Vec<(Vec<u8>, Pinned)>;
    unsafe extern "C" fn each(
        info: *mut libc::dl_phdr_info,
        _: usize,
        ctx: *mut libc::c_void,
    ) -> i32 {
        // SAFETY: the loader holds the object and its program headers alive
        // for the callback. ctx points to the caller's exclusively held Vec.
        let (info, objects) = unsafe { (&*info, &mut *ctx.cast::<Loaded>()) };
        if info.dlpi_name.is_null() || info.dlpi_phdr.is_null() {
            return 1;
        }
        let name = unsafe { CStr::from_ptr(info.dlpi_name) }.to_bytes();
        if info.dlpi_addr == unsafe { libc::getauxval(libc::AT_SYSINFO_EHDR) } {
            return 0;
        }
        let ph = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum.into()) };
        let contains = |addr: usize| {
            (addr as u64)
                .checked_sub(info.dlpi_addr)
                .is_some_and(|offset| {
                    ph.iter().any(|p| {
                        p.p_type == libc::PT_LOAD
                            && offset.checked_sub(p.p_vaddr).is_some_and(|o| o < p.p_memsz)
                    })
                })
        };
        let basename = name.rsplit(|&b| b == b'/').next().unwrap_or(name);
        let Some(key) = graphics_name(basename, contains(identify as *const () as usize), || {
            if name.is_empty() {
                return false;
            }
            // Identify ICDs by their loader entry point, not vendor-specific
            // filenames. NOLOAD never loads an absent library; dlsym can
            // return a dependency's definition, so check the owning segment.
            unsafe {
                let handle = libc::dlopen(info.dlpi_name, libc::RTLD_NOLOAD | libc::RTLD_LAZY);
                if handle.is_null() {
                    return false;
                }
                let entry = libc::dlsym(handle, c"vk_icdGetInstanceProcAddr".as_ptr());
                libc::dlclose(handle);
                !entry.is_null() && contains(entry as usize)
            }
        }) else {
            return 0;
        };
        let Some(segment) = ph
            .iter()
            .find(|p| p.p_type == libc::PT_LOAD && p.p_filesz > 0)
        else {
            return 1;
        };
        let Some(address) = info.dlpi_addr.checked_add(segment.p_vaddr) else {
            return 1;
        };
        let Some(id) = (unsafe { build_id(info.dlpi_addr, ph) }) else {
            return 1;
        };
        let Some(pinned) = Pinned::capture(id, || {
            mapped_file(
                &std::fs::read_to_string("/proc/self/maps").ok()?,
                address as usize,
            )
        }) else {
            return 1;
        };
        objects.push((key.to_vec(), pinned));
        0
    }
    let mut loaded = Loaded::new();
    // SAFETY: synchronous enumeration; no addresses are dereferenced afterwards.
    if unsafe { libc::dl_iterate_phdr(Some(each), (&raw mut loaded).cast()) } != 0 {
        return None;
    }
    let ids = loaded
        .into_iter()
        .map(|(name, pinned)| Some((name, pinned.identity()?)))
        .collect::<Option<Vec<_>>>()?;
    scope(header, driver, ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_fallback_rejects_replacement_at_the_mapped_path() {
        let path = std::env::temp_dir().join(format!("runtime-no-id-{}", std::process::id()));
        std::fs::write(&path, b"first compiler").unwrap();
        let meta = path.metadata().unwrap();
        let maps = format!(
            "1000-2000 r--p 00000000 {:x}:{:x} {} {}",
            libc::major(meta.dev()),
            libc::minor(meta.dev()),
            meta.ino(),
            path.display()
        );
        let pinned = Pinned::capture(None, || mapped_file(&maps, 0x1000)).unwrap();
        let first = content_id(File::open(&path).unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"other compiler").unwrap();
        assert_eq!(pinned.identity().unwrap(), first);
        assert!(mapped_file(&maps, 0x1000).is_none());
        assert_ne!(first, content_id(File::open(&path).unwrap()).unwrap());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn matching_probe_headers_do_not_mask_compiler_or_driver_changes() {
        let mut libs = vec![
            (b"libvkd3d-proton-d3d12core.so".to_vec(), vec![1]),
            (b"libdxil-spirv.so".to_vec(), vec![2]),
            (LARP.to_vec(), vec![3]),
            (ICD.to_vec(), vec![4]),
        ];
        let first = scope(b"same cached header", 1, libs.clone()).unwrap();
        assert_ne!(
            Some(&first),
            scope(b"same cached header", 2, libs.clone()).as_ref()
        );
        for i in 0..libs.len() {
            libs[i].1[0] += 1;
            assert_ne!(
                Some(&first),
                scope(b"same cached header", 1, libs.clone()).as_ref()
            );
            libs[i].1[0] -= 1;
        }
        assert_eq!(graphics_name(b"libaudio.so", false, || false), None);
        assert_eq!(graphics_name(b"libvendor.so", false, || true), Some(ICD));
        assert_eq!(graphics_name(b"", true, || false), Some(LARP));
        assert!(scope(b"header", 1, libs[..3].to_vec()).is_none());
        let mut reordered = libs.clone();
        reordered.reverse();
        assert_eq!(Some(first), scope(b"same cached header", 1, reordered));
        assert_eq!(scope(b"header", 0, libs.clone()), None);
        assert_eq!(scope(b"header", 1, libs[1..].to_vec()), None);
    }
}
