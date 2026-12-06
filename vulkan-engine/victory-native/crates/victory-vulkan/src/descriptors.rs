//! Console records can be copied with ordinary stores. The frontend supplies
//! readable bytes and resolves VIctory's record tokens under its registry lock.
use anyhow::{Context, Result, ensure};

pub type ViewHeap<T> = DescriptorHeap<T, 32>;
pub type SamplerHeap<T> = DescriptorHeap<T, 16>;

struct Slot<T, const N: usize> {
    record: [u8; N],
    binding: T,
    generation: u64,
    epoch: u64,
}

pub struct DescriptorHeap<T, const N: usize> {
    slots: Vec<Option<Slot<T, N>>>,
}

impl<T, const N: usize> DescriptorHeap<T, N> {
    pub fn new(count: usize) -> Self {
        Self {
            slots: std::iter::repeat_with(|| None).take(count).collect(),
        }
    }

    /// Compare just the consumed range. A remap of backing memory or a change
    /// to the record registry must advance epoch even if bytes at the VA agree.
    /// A failed read must be reported by the caller before using the snapshot.
    pub fn sync(
        &mut self,
        first: usize,
        records: &[[u8; N]],
        epoch: u64,
        mut resolve: impl FnMut(&[u8; N]) -> Result<T>,
    ) -> Result<()> {
        let end = first
            .checked_add(records.len())
            .context("descriptor range overflow")?;
        ensure!(end <= self.slots.len(), "descriptor range outside heap");
        let mut changed = Vec::new();
        for (i, record) in (first..end).zip(records) {
            let old = self.slots[i].as_ref();
            if old.is_some_and(|s| s.record == *record && s.epoch == epoch) {
                continue;
            }
            let generation = old
                .map_or(0, |s| s.generation)
                .checked_add(1)
                .context("descriptor generation exhausted")?;
            changed.push((
                i,
                Slot {
                    record: *record,
                    binding: resolve(record)?,
                    generation,
                    epoch,
                },
            ));
        }
        for (i, slot) in changed {
            self.slots[i] = Some(slot);
        }
        Ok(())
    }

    pub fn get(&self, slot: usize) -> Option<(&T, u64)> {
        self.slots
            .get(slot)?
            .as_ref()
            .map(|s| (&s.binding, s.generation))
    }
}
