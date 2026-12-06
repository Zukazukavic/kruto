use super::{Device, Host};
use std::sync::{Arc, Mutex};
pub(super) struct Cache {
    pub handle: Mutex<vk::PipelineCache>,
    device: Arc<Device>,
}
impl Cache {
    pub(super) fn new(device: Arc<Device>) -> Result<Arc<Self>> {
        let raw = unsafe {
            device
                .raw
                .create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None)?
        };
        Ok(Arc::new(Self {
            handle: Mutex::new(raw),
            device,
        }))
    }
}
impl Drop for Cache {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_pipeline_cache(
                *self.handle.get_mut().unwrap_or_else(|e| e.into_inner()),
                None,
            );
        }
    }
}
use anyhow::Result;
use ash::vk;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

/// All writers of a target use the same stable lock inode. Locking the
/// replaced cache inode would let a new writer race a waiter on the old one.
fn writer_lock(file: &Path) -> Result<fs::File> {
    use std::os::fd::AsRawFd;
    let mut name = file
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("cache needs a filename"))?
        .to_os_string();
    name.push(".lock");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(file.with_file_name(name))?;
    loop {
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } == 0 {
            break;
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
    Ok(lock)
}

fn compatible(props: &vk::PhysicalDeviceProperties, data: &[u8]) -> bool {
    data.len() >= 32
        && data[..4] == 32u32.to_le_bytes()
        && data[4..8] == 1u32.to_le_bytes()
        && data[8..12] == props.vendor_id.to_le_bytes()
        && data[12..16] == props.device_id.to_le_bytes()
        && data[16..32] == props.pipeline_cache_uuid
}
fn contents(file: &Path) -> Result<Option<Vec<u8>>> {
    let bytes = match fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let Some((digest, data)) = bytes.split_at_checked(32) else {
        return Ok(None);
    };
    Ok((digest == blake3::hash(data).as_bytes()).then(|| data.to_vec()))
}
impl Cache {
    fn merge(&self, into: vk::PipelineCache, data: &[u8]) -> Result<()> {
        unsafe {
            let raw = &self.device.raw;
            let tmp = raw.create_pipeline_cache(
                &vk::PipelineCacheCreateInfo::default().initial_data(data),
                None,
            )?;
            let result = raw.merge_pipeline_caches(into, &[tmp]);
            raw.destroy_pipeline_cache(tmp, None);
            result?;
        }
        Ok(())
    }
    pub(super) fn save(&self, file: &Path) -> Result<()> {
        let _lock = writer_lock(file)?;
        let cache = self.handle.lock().unwrap();
        if let Some(existing) = contents(file)? {
            if !compatible(&self.device.props, &existing) {
                anyhow::bail!("existing cache belongs to another device");
            }
            self.merge(*cache, &existing)?;
        }
        let data = unsafe { self.device.raw.get_pipeline_cache_data(*cache)? };
        drop(cache);
        let mut temp = tempfile::NamedTempFile::new_in(
            file.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        temp.write_all(blake3::hash(&data).as_bytes())?;
        temp.write_all(&data)?;
        temp.as_file().sync_all()?;
        temp.persist(file)?;
        Ok(())
    }
}

pub(super) fn save(host: &Host, file: &Path) -> Result<()> {
    host.cache.save(file)
}
pub(super) fn load(host: &mut Host, file: &Path) -> Result<bool> {
    let Some(data) = contents(file)? else {
        return Ok(false);
    };
    if !compatible(&host.device.props, &data) {
        return Ok(false);
    }
    let cache = host.cache.handle.lock().unwrap();
    host.cache.merge(*cache, &data)?;
    Ok(true)
}
