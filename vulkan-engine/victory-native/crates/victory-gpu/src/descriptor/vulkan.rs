//! A mirror of only consumed slots. The three record words fit both heap
//! strides. A table-backed record also needs a live registry generation.
use super::{KIND_SHIFT, VIEW_TAG, View, view_at, views_read};
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, sync::Arc};
#[derive(Default)]
pub(crate) struct Mirror {
    slots: HashMap<u64, Slot>,
    pub reads: u64,
    pub decoded: u64,
}
struct Slot {
    words: [u32; 3],
    view: Arc<View>,
    last: u64,
    generation: u64,
}
impl Mirror {
    pub fn trim(&mut self, batch: u64) {
        self.slots.retain(|_, v| batch - v.last <= 2);
    }
    pub fn get(&mut self, handle: u64, batch: u64) -> Result<Arc<View>> {
        self.reads += 1;
        let mut record = [0; 12];
        ensure!(
            crate::host::read_into(handle as *const u8, &mut record),
            "unreadable descriptor record"
        );
        let words = std::array::from_fn(|i| {
            u32::from_ne_bytes(record[4 * i..4 * i + 4].try_into().unwrap())
        });
        ensure!(words[0] == VIEW_TAG, "empty or invalid descriptor");
        let mut generation = 1;
        if let Some(slot) = self.slots.get_mut(&handle) {
            if slot.words == words {
                if words[2] >> KIND_SHIFT == 0 {
                    ensure!(
                        views_read()
                            .list
                            .get(words[1] as usize)
                            .is_some_and(|v| v.1 == words[2]),
                        "stale registry generation"
                    );
                }
                slot.last = batch;
                return Ok(slot.view.clone());
            }
            generation = slot
                .generation
                .checked_add(1)
                .context("slot generation exhausted")?;
        }
        let view = Arc::new(view_at(words[1], words[2]).context("stale descriptor record")?);
        self.decoded += 1;
        self.slots.insert(
            handle,
            Slot {
                words,
                view: view.clone(),
                last: batch,
                generation,
            },
        );
        Ok(view)
    }
}

pub(crate) fn target(handle: u64, depth: bool) -> Option<(usize, Option<[u32; 6]>)> {
    let mut data = [0u8; std::mem::size_of::<super::RtvRecord>()];
    if handle == 0 || !crate::host::read_into(handle as *const u8, &mut data) {
        return None;
    }
    let r = unsafe { data.as_ptr().cast::<super::RtvRecord>().read_unaligned() };
    (r.tag
        == if depth {
            super::DSV_TAG
        } else {
            super::RTV_TAG
        })
    .then_some((r.resource as usize, (r.described != 0).then_some(r.desc)))
}
