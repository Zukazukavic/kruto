//! One mapped upload allocation, suballocated in dwords. No growth/relocation.
use super::{Error, Kind, PAGE, Result};
use crate::host::Host;
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use crate::d3d12::ID3D12Resource;

pub(super) const HEADER: usize = 5; // guest count, physical begin/end, null begin/count
const VIEW_NULL: u32 = HEADER as u32;
const SAMPLER_NULL: u32 = VIEW_NULL + PAGE as u32 * 4;
pub(super) const PERMANENT: u32 = SAMPLER_NULL + PAGE as u32;
pub(super) const INVALID: u32 = u32::MAX;

// WC upload writes must be drained by their *writer*: capture can be on a
// different core. The publication mutex then orders the new root/serial.
pub(super) fn finish_writes() {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn serial(counter: &AtomicU64) -> Result<u64> {
    counter
        .fetch_update(Relaxed, Relaxed, |n| n.checked_add(1))
        .map(|n| n + 1)
        .map_err(|_| Error::Exhausted)
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stats {
    pub roots: usize,
    pub leaves: usize,
    pub generations: usize,
    pub bytes: u32,
    pub oldest_pinned: Option<u64>,
}
struct Space {
    free: BTreeMap<u32, u32>, // offset -> contiguous dwords
    pinned: BTreeMap<u64, usize>,
    stats: Stats,
}
enum Storage {
    Gpu {
        resource: ID3D12Resource,
        address: usize,
    },
    #[cfg(test)]
    Cpu(Mutex<Box<[u32]>>),
}
impl Drop for Storage {
    fn drop(&mut self) {
        #[allow(irrefutable_let_patterns)]
        if let Storage::Gpu { resource, .. } = self {
            // SAFETY: every page lease is gone and this owns the whole mapping.
            unsafe { resource.Unmap(0, None) };
        }
    }
}
pub(crate) struct Arena {
    storage: Storage,
    space: Mutex<Space>,
    pub(super) serials: AtomicU64,
}
impl Arena {
    pub(crate) fn gpu(host: &Host, bytes: u32) -> Result<Arc<Self>> {
        Self::validate(bytes)?;
        let (resource, ptr) = host
            .upload_buffer(crate::hostmem::Pool::Bind, bytes.into())
            .ok_or(Error::Budget)?;
        Self::new(
            Storage::Gpu {
                resource,
                address: ptr as usize,
            },
            bytes,
        )
    }
    #[cfg(test)]
    pub(super) fn cpu(bytes: u32) -> Arc<Self> {
        Self::new(
            Storage::Cpu(Mutex::new(vec![0; (bytes / 4) as usize].into())),
            bytes,
        )
        .unwrap()
    }
    fn validate(bytes: u32) -> Result<()> {
        if bytes % 4 != 0 || bytes / 4 <= PERMANENT {
            Err(Error::Budget)
        } else {
            Ok(())
        }
    }
    fn new(storage: Storage, bytes: u32) -> Result<Arc<Self>> {
        Self::validate(bytes)?;
        let arena = Arc::new(Self {
            storage,
            serials: 0.into(),
            space: Mutex::new(Space {
                free: [(PERMANENT, bytes / 4 - PERMANENT)].into(),
                pinned: BTreeMap::new(),
                stats: Stats {
                    leaves: 2,
                    bytes: PERMANENT * 4,
                    ..Stats::default()
                },
            }),
        });
        // Offset zero is the empty header. Lookup must test count before loading a directory word.
        arena.write(0, &[0; HEADER]);
        arena.write(VIEW_NULL, [[INVALID, 0, 0, 0]; PAGE].as_flattened());
        arena.write(SAMPLER_NULL, &[INVALID; PAGE]);
        finish_writes();
        Ok(arena)
    }
    #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    pub(super) fn test_resource(&self) -> &ID3D12Resource {
        match &self.storage {
            Storage::Gpu { resource, .. } => resource,
            _ => panic!("GPU test only"),
        }
    }
    pub(crate) fn gpu_address(&self) -> u64 {
        match &self.storage {
            // SAFETY: live, non-relocating upload resource.
            Storage::Gpu { resource, .. } => unsafe { resource.GetGPUVirtualAddress() },
            #[cfg(test)]
            Storage::Cpu(_) => 0,
        }
    }
    fn write(&self, at: u32, words: &[u32]) {
        match &self.storage {
            Storage::Gpu { address, .. } => {
                // SAFETY: only called on the private permanent prefix at init, or through
                // a mutable allocation with an extent check. Allocations never overlap.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        words.as_ptr(),
                        (*address as *mut u32).add(at as usize),
                        words.len(),
                    )
                };
            }
            #[cfg(test)]
            Storage::Cpu(data) => {
                data.lock().unwrap()[at as usize..][..words.len()].copy_from_slice(words)
            }
        }
    }
    #[cfg(test)]
    pub(super) fn word(&self, byte: u32) -> u32 {
        match &self.storage {
            Storage::Cpu(data) => data.lock().unwrap()[(byte / 4) as usize],
            _ => panic!("CPU oracle only"),
        }
    }
    pub(super) fn reserve(self: &Arc<Self>, words: u32, leaf: bool) -> Result<Block> {
        let mut s = self.space.lock().unwrap();
        let (&start, &len) = s
            .free
            .iter()
            .find(|&(_, &len)| len >= words)
            .ok_or(Error::Budget)?;
        s.free.remove(&start);
        if len > words {
            s.free.insert(start + words, len - words);
        }
        if leaf {
            s.stats.leaves += 1;
        } else {
            s.stats.roots += 1;
        }
        s.stats.bytes += words * 4;
        Ok(Block {
            arena: self.clone(),
            start,
            words,
            leaf,
        })
    }
    pub(super) fn pin(&self, serial: u64) {
        *self.space.lock().unwrap().pinned.entry(serial).or_default() += 1;
    }
    pub(super) fn unpin(&self, serial: u64) {
        let mut s = self.space.lock().unwrap();
        let n = s.pinned.get_mut(&serial).unwrap();
        *n -= 1;
        if *n == 0 {
            s.pinned.remove(&serial);
        }
    }
    pub(super) fn generation(&self, add: bool) {
        let mut s = self.space.lock().unwrap();
        if add {
            s.stats.generations += 1;
        } else {
            s.stats.generations -= 1;
        }
    }
    pub(crate) fn stats(&self) -> Stats {
        let s = self.space.lock().unwrap();
        Stats {
            oldest_pinned: s.pinned.keys().next().copied(),
            ..s.stats
        }
    }
    pub(super) fn null(kind: Kind) -> u32 {
        4 * match kind {
            Kind::Views => VIEW_NULL,
            Kind::Samplers => SAMPLER_NULL,
        }
    }
}

pub(super) struct Block {
    pub arena: Arc<Arena>,
    start: u32,
    words: u32,
    leaf: bool,
}
impl Block {
    pub fn offset(&self) -> u32 {
        self.start * 4
    }
    pub fn write(&mut self, at: usize, words: &[u32]) {
        assert!(at <= self.words as usize && words.len() <= self.words as usize - at);
        self.arena.write(self.start + at as u32, words);
    }
}
impl Drop for Block {
    fn drop(&mut self) {
        let mut s = self.arena.space.lock().unwrap();
        s.stats.bytes -= self.words * 4;
        if self.leaf {
            s.stats.leaves -= 1;
        } else {
            s.stats.roots -= 1;
        }
        let (mut start, mut len) = (self.start, self.words);
        if let Some(after) = s.free.remove(&(start + len)) {
            len += after;
        }
        if let Some((&p, &n)) = s.free.range(..start).next_back()
            && p + n == start
        {
            s.free.remove(&p);
            start = p;
            len += n;
        }
        s.free.insert(start, len);
    }
}
