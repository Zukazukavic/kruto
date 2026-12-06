//! The console binds arguments by slot. The serialized RTS0 parameters
//! constrain the type, size and visibility of each shader use.
use super::*;
use crate::pipeline::vulkan::TableRead;
use anyhow::{Context, Result, bail, ensure};
use std::sync::Arc;
use victory_shader::{Container, FourCC, HwStage, ResourceType, RootType, emit::HostShader};

pub(crate) struct Layout {
    pub key: [u8; 32],
    slots: Vec<(u32, Param)>,
}
enum Param {
    Table(Vec<(u32, u32, u32)>),
    Constants(u32),
    Descriptor(u32),
}
impl Layout {
    pub fn parse(blob: &[u8]) -> Result<Arc<Self>> {
        let c = Container::parse(blob)?;
        let data = c.part(FourCC::RTS0).context("missing RTS0")?.data;
        let w = |off: usize| -> Result<u32> {
            Ok(u32::from_le_bytes(
                data.get(off..off + 4)
                    .context("truncated RTS0")?
                    .try_into()?,
            ))
        };
        let version = w(0)?;
        ensure!((1..=3).contains(&version), "root-version");
        let count = w(4)? as usize;
        let params = w(8)? as usize;
        ensure!(count <= 64, "root-parameter-count");
        let ns = w(12)? as usize;
        let samplers = w(16)? as usize;
        ensure!(
            samplers
                .checked_add(ns * if version == 3 { 56 } else { 52 })
                .is_some_and(|n| n <= data.len()),
            "truncated static samplers"
        );
        // The console compiler embeds the static sampler words in the program.
        // The direct backend creates immutable VkSamplers from those words.
        for i in 0..ns {
            if version == 3 {
                ensure!(w(samplers + 56 * i + 52)? == 0, "static-sampler-flags");
            }
        }
        let mut slots = Vec::with_capacity(count);
        for i in 0..count {
            let off = params + 12 * i;
            let kind = w(off)?;
            let vis = w(off + 4)?;
            let body = w(off + 8)? as usize;
            let param = match kind {
                0 => {
                    let n = w(body)? as usize;
                    let at = w(body + 4)? as usize;
                    let stride = if version == 1 { 20 } else { 24 };
                    ensure!(
                        at.checked_add(n * stride)
                            .is_some_and(|end| end <= data.len()),
                        "truncated descriptor ranges"
                    );
                    let mut ranges = vec![];
                    let mut next = Some(0u32);
                    for j in 0..n {
                        let p = at + j * stride;
                        let ty = w(p)?;
                        let count = w(p + 4)?;
                        let raw = w(p + stride - 4)?;
                        ensure!(ty <= 3 && count != 0, "descriptor range kind or count");
                        let first = if raw == u32::MAX {
                            next.context("append after unbounded range")?
                        } else {
                            raw
                        };
                        next = first.checked_add(count);
                        ranges.push((ty, first, count));
                    }
                    Param::Table(ranges)
                }
                1 => Param::Constants(w(body + 8)?),
                2..=4 => {
                    w(body + if version == 1 { 4 } else { 8 })?;
                    Param::Descriptor(kind)
                }
                _ => bail!("root-parameter-kind"),
            };
            slots.push((vis, param));
        }
        Ok(Arc::new(Self {
            key: *blake3::hash(data).as_bytes(),
            slots,
        }))
    }

    pub(crate) fn set_slot(&self, slot: u32, kind: u32, end: u32) -> Result<()> {
        let (_, p) = self
            .slots
            .get(slot as usize)
            .context("root-parameter-index")?;
        ensure!(
            match p {
                Param::Table(_) => kind == 0,
                Param::Constants(n) => kind == 1 && end <= *n,
                Param::Descriptor(k) => kind == *k,
            },
            "root-parameter-type-or-range"
        );
        Ok(())
    }
    pub(crate) fn span(&self, r: &TableRead) -> Result<(u32, u32)> {
        let Some((_, Param::Table(ranges))) = self.slots.get(r.slot as usize) else {
            bail!("dynamic root is not a table")
        };
        let kind = match r.kind {
            ResourceType::Srv => 0,
            ResourceType::Uav => 1,
            ResourceType::Cbv => 2,
            ResourceType::Sampler => 3,
            _ => bail!("unknown range type"),
        };
        let index = r.offset / if kind == 3 { 16 } else { 32 };
        let &(_, base, n) = ranges
            .iter()
            .find(|&&(k, base, n)| k == kind && index >= base && index - base < n)
            .context("descriptor outside root table")?;
        ensure!(n != u32::MAX, "unbounded-dynamic-descriptor-range");
        Ok((
            base,
            base.checked_add(n).context("descriptor range overflow")?,
        ))
    }
    pub fn check(&self, stage: &HostShader, reads: &[TableRead]) -> Result<()> {
        let slot = |i: u8| -> Result<&Param> {
            let (v, p) = self.slots.get(i as usize).context("missing root slot")?;
            ensure!(
                *v == 0 || matches!((stage.stage, *v), (HwStage::Vs, 1) | (HwStage::Ps, 5)),
                "root-slot-visibility"
            );
            Ok(p)
        };
        for u in &stage.user_data {
            if matches!(
                u.root,
                RootType::Other(
                    victory_shader::emit::USER_DISPATCH_THREADS_X
                        | victory_shader::emit::USER_MEMORY_BASE
                )
            ) {
                continue;
            }
            match (u.root, slot(u.slot)?) {
                (RootType::Constants, Param::Constants(n)) if u.dword < *n => {}
                (RootType::Table, Param::Table(_)) => {}
                (RootType::Other(victory_shader::emit::USER_VIEW_BIAS), Param::Descriptor(_)) => {}
                _ => bail!("root-argument-layout"),
            }
        }
        for (&i, kind) in stage
            .root_srvs
            .iter()
            .map(|i| (i, 3))
            .chain(stage.root_cbvs.iter().map(|i| (i, 2)))
            .chain(stage.root_uavs.iter().map(|i| (i, 4)))
        {
            if stage
                .user_data
                .iter()
                .any(|u| u.root == RootType::Other(victory_shader::emit::USER_MEMORY_BASE))
                && matches!(
                    (kind, i),
                    (3, victory_shader::emit::SLOT_MEMORY) | (4, victory_shader::emit::SLOT_FAULTS)
                )
            {
                continue;
            }
            ensure!(
                matches!(slot(i)?,Param::Descriptor(k) if *k==kind),
                "root-descriptor-layout"
            );
        }
        for r in reads {
            let kind = match r.kind {
                ResourceType::Srv => 0,
                ResourceType::Uav => 1,
                ResourceType::Cbv => 2,
                ResourceType::Sampler => 3,
                _ => bail!("unknown range type"),
            };
            let index = r.offset / if kind == 3 { 16 } else { 32 };
            ensure!(
                matches!(slot(r.slot)?,Param::Table(ranges) if ranges.iter().any(|&(k,base,n)|k==kind && index>=base && index-base<n)),
                "descriptor outside declared root table"
            );
        }
        Ok(())
    }
}
/// The caller holds a console root object. Its decoded layout survives COM release.
pub(crate) fn layout(this: This) -> Option<Arc<Layout>> {
    if this.is_null() {
        return None;
    }
    unsafe { &*this.cast::<RootSignature>() }.direct.clone()
}
