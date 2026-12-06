//! The shader's existing page-table ABI. Entries use compact buffer indices.
//! The immutable directory contains only the pages proved at Execute. Separate
//! descriptor snapshots retain the physical binding for each submission.
use super::*;
use crate::pipeline::vulkan::address::Access;
use victory_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES, SLOT_FAULTS, SLOT_MEMORY};

pub(super) fn additional(raw: &[Access]) -> Result<u32> {
    if raw.is_empty() {
        Ok(0)
    } else {
        Ok(u32::try_from(raw.len())?
            .checked_add(1)
            .context("raw page count")?)
    }
}
pub(super) struct Directory {
    base: u32,
    index: Buffer,
    faults: Buffer,
}
impl Directory {
    pub(super) fn bind<'a>(&'a self, roots: &mut BTreeMap<u8, Root<'a>>) {
        roots.insert(SLOT_MEMORY, Root::Directory(&self.index, self.base));
        roots.insert(SLOT_FAULTS, Root::Buffer(&self.faults));
    }
    pub(super) fn check(&self, h: &mut Host) -> Result<()> {
        let mut data = vec![0; self.faults.size()];
        h.read(&self.faults, &mut data)?;
        ensure!(data.iter().all(|&b| b == 255), "unresolved-shader-address");
        Ok(())
    }
}
pub(super) fn system_slot(shader: &victory_shader::emit::HostShader, slot: u8) -> bool {
    matches!(slot, SLOT_MEMORY | SLOT_FAULTS)
        && shader
            .user_data
            .iter()
            .any(|u| u.root == RootType::Other(victory_shader::emit::USER_MEMORY_BASE))
}
impl Engine {
    pub(super) fn directory(
        &mut self,
        raw: &[Access],
        args: &BTreeMap<u8, Arg>,
        base: u32,
        views: &mut [Option<Buffer>],
        batch: &mut Batch,
    ) -> Result<Option<Directory>> {
        if raw.is_empty() {
            return Ok(None);
        }
        let mut pages = BTreeMap::<usize, bool>::new();
        for op in raw {
            // What the capture bound (`Capture::stage`): a conditional access may bind none.
            let Some(page) = op.needed(args)? else { continue };
            if op.conditional && !self.capture.as_ref().is_some_and(|c| c.has_page(page)) {
                continue;
            }
            *pages.entry(page).or_default() |= op.write;
        }
        let addresses: Vec<_> = pages.keys().copied().collect();
        if self
            .raw_index
            .as_ref()
            .is_none_or(|(old, _)| *old != addresses)
        {
            let mut entries = vec![0u8; MEMORY_PAGES as usize * 8];
            for (i, at) in addresses.iter().enumerate() {
                let first = (at >> 16) * 8;
                entries[first..first + 4].copy_from_slice(&(1 + i as u32).to_le_bytes());
            }
            let index = self.host.staging(entries.len())?;
            self.host.write(&index, &entries)?;
            self.raw_index = Some((addresses, index));
        }
        if self.raw_sink.is_none() {
            let b = self.host.staging(65536)?;
            self.host.write(&b, &vec![0; 65536])?;
            self.raw_sink = Some(b);
        }
        views[base as usize] = self.raw_sink.clone();
        for (i, (at, write)) in pages.into_iter().enumerate() {
            views[base as usize + i + 1] = Some(self.buffer(at, 65536, write, batch)?);
        }
        // Missing page zero must also be distinguishable from no fault.
        let poison = vec![255u8; MEMORY_FAULTS as usize * 4];
        let faults = self.host.staging(poison.len())?;
        self.host.write(&faults, &poison)?;
        Ok(Some(Directory {
            base,
            index: self.raw_index.as_ref().unwrap().1.clone(),
            faults,
        }))
    }
}
use victory_shader::RootType;
