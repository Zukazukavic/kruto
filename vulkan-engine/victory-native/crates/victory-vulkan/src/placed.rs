//! A placed allocation owns the physical ranges it captured. A driver that
//! rejects host imports can use the same queue and timeline with a staged buffer.
use super::{Buffer, Host, Unsupported};
use anyhow::{Context, Result, ensure};
use std::{fs::File, os::unix::fs::FileExt, rc::Rc, sync::Arc};

pub trait PageLease: Send + Sync {
    fn reusable(&self) -> bool;
}
impl PageLease for () {
    fn reusable(&self) -> bool {
        true
    }
}

#[derive(Clone)]
pub struct Backing {
    pub file: Arc<File>,
    pub runs: Arc<[(u64, usize)]>,
    /// Keeps pool slots from being punched or recycled through GPU completion.
    pub lease: Arc<dyn PageLease>,
}

impl Backing {
    pub fn size(&self) -> Result<usize> {
        self.runs.iter().try_fold(0usize, |n, r| {
            n.checked_add(r.1).context("backing too large")
        })
    }
    pub fn read(&self, data: &mut [u8]) -> Result<()> {
        ensure!(data.len() == self.size()?, "backing length");
        let mut at = 0;
        for &(off, n) in self.runs.iter() {
            self.file.read_exact_at(&mut data[at..at + n], off)?;
            at += n;
        }
        Ok(())
    }
    pub fn write(&self, data: &[u8]) -> Result<()> {
        ensure!(data.len() == self.size()?, "backing length");
        let mut at = 0;
        for &(off, n) in self.runs.iter() {
            self.file.write_all_at(&data[at..at + n], off)?;
            at += n;
        }
        Ok(())
    }
    /// Publish GPU modifications without overwriting independent CPU changes
    /// to untouched bytes of the same staged page.
    pub fn write_changes(&self, before: &[u8], after: &[u8]) -> Result<()> {
        ensure!(
            before.len() == after.len() && after.len() == self.size()?,
            "writeback length"
        );
        let mut base = 0;
        for &(off, n) in self.runs.iter() {
            let mut i = 0;
            while i < n {
                if before[base + i] == after[base + i] {
                    i += 1;
                    continue;
                }
                let first = i;
                i += 1;
                while i < n && before[base + i] != after[base + i] {
                    i += 1;
                }
                self.file
                    .write_all_at(&after[base + first..base + i], off + first as u64)?;
            }
            base += n;
        }
        Ok(())
    }
}

pub struct PlacedBuffer {
    pub buffer: Buffer,
    source: Backing,
    staged: bool,
}
impl PlacedBuffer {
    pub fn staged(&self) -> bool {
        self.staged
    }
    pub fn refresh(&self, host: &mut Host) -> Result<()> {
        if self.staged {
            let mut bytes = vec![0; self.buffer.size()];
            self.source.read(&mut bytes)?;
            host.write(&self.buffer, &bytes)?;
        }
        Ok(())
    }
    pub fn publish(&self, host: &mut Host) -> Result<()> {
        if self.staged {
            let mut bytes = vec![0; self.buffer.size()];
            host.read(&self.buffer, &mut bytes)?;
            self.source.write(&bytes)?;
        }
        Ok(())
    }
}

impl Host {
    /// # Safety
    /// The lease must protect the physical file ranges from reuse. The caller
    /// orders CPU accesses, refreshes staged inputs and publishes staged GPU writes.
    pub unsafe fn placed_buffer(&mut self, source: Backing) -> Result<PlacedBuffer> {
        let size = source.size()?;
        ensure!(size > 0, "empty placed range");
        let file_size = source.file.metadata()?.len();
        ensure!(
            source.runs.iter().all(|&(offset, n)| n != 0
                && offset
                    .checked_add(n as u64)
                    .is_some_and(|end| end <= file_size)),
            "placed range outside its file"
        );
        let mut imported = None;
        let mut reason = "fragmented-backing";
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })?;
        let alignment = self.capabilities().import_alignment.unwrap_or(page as u64);
        if let [(off, n)] = source.runs.as_ref() {
            reason = "unaligned-backing";
            if off.is_multiple_of(page as u64)
                && n.is_multiple_of(page)
                && (*n as u64).is_multiple_of(alignment)
            {
                match unsafe { self.try_import_file(&source.file, *off, *n) } {
                    Ok(b) => imported = Some(b),
                    Err(e) if e.is::<Unsupported>() => {
                        reason = e.downcast_ref::<Unsupported>().unwrap().0
                    }
                    Err(e)
                        if e.downcast_ref::<ash::vk::Result>()
                            .is_some_and(|r| *r != ash::vk::Result::ERROR_DEVICE_LOST) =>
                    {
                        reason = "host-import-driver-refusal";
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        let staged = imported.is_none();
        let mut buffer = match imported {
            Some(b) => b,
            None => {
                self.note_staging(reason);
                self.staging(size)?
            }
        };
        Rc::get_mut(&mut buffer.0).unwrap().lease = Some(source.lease.clone());
        let placed = PlacedBuffer {
            buffer,
            source,
            staged,
        };
        placed.refresh(self)?;
        Ok(placed)
    }
    pub fn staged_bytes(&mut self, bytes: &[u8]) -> Result<Buffer> {
        self.note_staging("cpu-backing");
        let buffer = self.staging(bytes.len())?;
        self.write(&buffer, bytes)?;
        Ok(buffer)
    }
    fn note_staging(&mut self, reason: &'static str) {
        self.staged_fallbacks += 1;
        let n = self.staged_reasons.entry(reason).or_default();
        if *n == 0 {
            eprintln!("VIctory Vulkan: staging placed memory: {reason}");
        }
        *n += 1;
    }
    pub fn staging_reasons(&self) -> &std::collections::BTreeMap<&'static str, u64> {
        &self.staged_reasons
    }
    pub fn staged_fallbacks(&self) -> u64 {
        self.staged_fallbacks
    }
}
