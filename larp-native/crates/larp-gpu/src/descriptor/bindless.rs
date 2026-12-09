//! Landing 1: a recording can own a map, but no command or shader consumes it yet.
//! Legacy shaders still address the old title partition. Never put experimental
//! generations there until *all* those consumers switch atomically.
#![allow(dead_code)] // Capture and write producers arrive with the shader ABI.
mod arena;
mod physical;
#[cfg(test)]
pub(crate) mod tests;
mod writer;
pub(crate) use arena::{Arena, serial};
use arena::{Block, HEADER, INVALID};
use physical::{Generation, Pool};
#[allow(unused_imports)]
pub(crate) use physical::{Recipe, Shape, Target};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

const PAGE: usize = 256;
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Views,
    Samplers,
}
impl Kind {
    fn width(self) -> usize {
        if self == Self::Views { 4 } else { 1 }
    }
}
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum Error {
    Budget,
    SlotBudget {
        live: u32,
        quarantined: u32,
        available: u32,
    },
    Exhausted,
    Range,
    Recipe,
    Stale,
}
pub(crate) type Result<T> = std::result::Result<T, Error>;

fn configuration(flag: Option<&str>, bytes: Option<&str>) -> Result<Option<u32>> {
    if flag != Some("1") {
        return Ok(None);
    }
    let bytes = bytes
        .map(|s| s.parse().map_err(|_| Error::Budget))
        .transpose()?
        .unwrap_or(64 << 20);
    Ok(Some(bytes))
}
fn budget() -> Result<Option<u32>> {
    static CONFIG: OnceLock<Result<Option<u32>>> = OnceLock::new();
    *CONFIG.get_or_init(|| {
        configuration(
            std::env::var("LARP_BINDLESS_MAP").ok().as_deref(),
            std::env::var("LARP_BINDLESS_MAP_BYTES").ok().as_deref(),
        )
    })
}

struct Leaf {
    block: Block, // field drop order: return bytes before releasing selected generations
    epoch: u64,
    slots: Box<[Option<Arc<Generation>>; PAGE]>,
    occupied: usize,
}
impl Leaf {
    fn fork(mut block: Block, epoch: u64, old: Option<&Self>, kind: Kind) -> Self {
        let slots = old
            .map(|l| l.slots.clone())
            .unwrap_or_else(|| Box::new(std::array::from_fn(|_| None)));
        let mut words = [0; PAGE * 4];
        let width = kind.width();
        for (i, g) in slots.iter().enumerate() {
            let entry = g.as_ref().map_or([INVALID, 0, 0, 0], |g| g.entry());
            words[i * width..(i + 1) * width].copy_from_slice(&entry[..width]);
        }
        block.write(0, &words[..PAGE * width]);
        Self {
            block,
            epoch,
            slots,
            occupied: old.map_or(0, |l| l.occupied),
        }
    }
}
struct Root {
    dir: Block, // directory, leaves, then (even for an empty root) physical arena
    pages: Vec<Option<Arc<Leaf>>>,
    pool: Arc<Pool>,
    guest: u32,
    heap: u64,
    serial: u64,
}
impl Root {
    fn upload(&mut self) {
        self.dir.write(
            0,
            &[
                self.guest,
                self.pool.begin,
                self.pool.end,
                0,
                self.pool.begin,
            ],
        );
        let null = Arena::null(self.pool.kind);
        let directory: Vec<_> = self
            .pages
            .iter()
            .map(|p| p.as_ref().map_or(null, |p| p.block.offset()))
            .collect();
        self.dir.write(HEADER, &directory);
    }
    fn get(&self, index: u32) -> Option<&Arc<Generation>> {
        self.pages[index as usize / PAGE].as_ref()?.slots[index as usize % PAGE].as_ref()
    }
}
/// Taken before resolving a late remake. A capture does not invalidate this
/// stamp, but a write/copy/free (including a change back to null) does.
#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) struct Stamp {
    heap: u64,
    revision: u64,
}
struct Current {
    revision: u64,
    root: Arc<Root>,
    frozen: bool,
    receipt: Weak<Capture>,
}
pub(crate) struct Map {
    pool: Arc<Pool>,
    count: u32,
    heap: u64,
    /// A capture never takes this gate. A copy sees one consistent source;
    /// disjoint and same-slot writers build on the last committed directory.
    writer: Mutex<()>,
    current: Mutex<Current>,
}
impl Map {
    pub(crate) fn configured(heap: u64, count: u32, kind: Kind) -> Result<Option<Self>> {
        let Some(bytes) = budget()? else {
            return Ok(None);
        };
        let host = crate::host::host().ok_or(Error::Budget)?;
        // The host device is a singleton. Probe only on the opt-in path and
        // never allocate even the arena on a backend without receipts.
        static WRITER: OnceLock<Result<Option<writer::Writer>>> = OnceLock::new();
        let Some(writer) = WRITER
            .get_or_init(|| {
                let writer = writer::Writer::query(&host.device)?;
                if writer.is_none() {
                    tracing::warn!(
                        "bindless map disabled: backend lacks checked descriptor writes"
                    );
                }
                Ok(writer)
            })
            .clone()?
        else {
            return Ok(None);
        };
        let arena = host
            .bindless_arena
            .get_or_init(|| Arena::gpu(host, bytes))
            .as_ref()
            .map_err(|e| *e)?
            .clone();
        let end = match kind {
            Kind::Samplers => 2048,
            Kind::Views => count
                .max(PAGE as u32)
                .saturating_add(physical::VIEW_NULLS.len() as u32)
                .min(super::host::title_end(super::host::PORTABLE_VIEWS)),
        };
        let slots = physical::DeviceSlots::create(&host.device, writer, kind, end)?;
        let pool = Pool::new(arena, kind, end, slots)?;
        Self::new(heap, count, pool).map(Some)
    }
    fn new(heap: u64, count: u32, pool: Arc<Pool>) -> Result<Self> {
        let pages = count.div_ceil(PAGE as u32);
        let dir = pool.arena.reserve(HEADER as u32 + pages, false)?;
        let mut root = Root {
            dir,
            pages: vec![None; pages as usize],
            pool: pool.clone(),
            guest: count,
            heap,
            serial: serial(&pool.arena.serials)?,
        };
        root.upload();
        arena::finish_writes();
        Ok(Self {
            pool,
            heap,
            count,
            writer: Mutex::new(()),
            current: Mutex::new(Current {
                root: Arc::new(root),
                revision: 0,
                frozen: false,
                receipt: Weak::new(),
            }),
        })
    }
    pub(crate) fn capture(&self) -> Arc<Capture> {
        let mut c = self.current.lock().unwrap();
        if let Some(p) = c.receipt.upgrade() {
            return p;
        }
        // Finish write-combined upload writes before publishing a GPU-readable offset.
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        c.frozen = true;
        self.pool.arena.pin(c.root.serial);
        let p = Arc::new(Capture(c.root.clone()));
        c.receipt = Arc::downgrade(&p);
        p
    }
    pub(crate) fn stamp(&self) -> Stamp {
        Stamp {
            heap: self.heap,
            revision: self.current.lock().unwrap().revision,
        }
    }
    pub(crate) fn write(&self, index: u32, r: Recipe) -> Result<()> {
        self.write_if(None, index, r)
    }
    pub(crate) fn write_if(&self, expected: Option<Stamp>, index: u32, r: Recipe) -> Result<()> {
        if index >= self.count {
            return Err(Error::Range);
        }
        let _writer = self.writer.lock().unwrap();
        let c = self.current.lock().unwrap();
        if expected.is_some_and(|s| s.heap != self.heap || s.revision != c.revision) {
            return Err(Error::Stale);
        }
        if c.root.get(index).is_some_and(|g| g.same(&r)) {
            return Ok(());
        }
        drop(c);
        let g = self.pool.make(r)?;
        self.publish(&[(index, Some(g))])
    }
    pub(crate) fn clear(&self, heap: u64, index: u32) -> Result<()> {
        if heap != self.heap {
            return Err(Error::Stale);
        }
        if index >= self.count {
            return Err(Error::Range);
        }
        let _writer = self.writer.lock().unwrap();
        let mut c = self.current.lock().unwrap();
        if c.root.get(index).is_none() {
            // No GPU bytes change, but a guest push ends this slot's lifetime.
            // A remake resolved before the push must not pass write_if later.
            c.revision = c.revision.checked_add(1).ok_or(Error::Exhausted)?;
            return Ok(());
        }
        drop(c);
        self.publish(&[(index, None)])
    }
    /// Overlap-safe logical copy; the immutable physical descriptor is shared.
    pub(crate) fn copy_within(&self, src: u32, dest: u32, n: u32) -> Result<()> {
        if src > self.count || dest > self.count || n > self.count - src || n > self.count - dest {
            return Err(Error::Range);
        }
        let _writer = self.writer.lock().unwrap();
        let c = self.current.lock().unwrap();
        let updates: Vec<_> = (0..n)
            .filter_map(|i| {
                let g = c.root.get(src + i);
                (g.map(Arc::as_ptr) != c.root.get(dest + i).map(Arc::as_ptr))
                    .then(|| (dest + i, g.cloned()))
            })
            .collect();
        drop(c);
        if updates.is_empty() {
            Ok(())
        } else {
            self.publish(&updates)
        }
    }
    /// Cross-heap copies use a pinned source snapshot; never copy a physical
    /// index into the wrong descriptor heap or nest two heap locks.
    pub(crate) fn copy_from(&self, source: &Capture, src: u32, dest: u32, n: u32) -> Result<()> {
        let r = &source.0;
        if r.pool.kind != self.pool.kind || !Arc::ptr_eq(&r.pool.arena, &self.pool.arena) {
            return Err(Error::Recipe);
        }
        if src > r.guest || dest > self.count || n > r.guest - src || n > self.count - dest {
            return Err(Error::Range);
        }
        let _writer = self.writer.lock().unwrap();
        let mut updates = Vec::new();
        for i in 0..n {
            let source = r.get(src + i);
            let c = self.current.lock().unwrap();
            match (c.root.get(dest + i), source) {
                (Some(a), Some(b)) if a.same(&b.recipe) => continue,
                (None, None) => continue,
                _ => (),
            }
            drop(c);
            let next = match source {
                Some(g) if Arc::ptr_eq(&r.pool, &self.pool) => Some(g.clone()),
                Some(g) => Some(self.pool.make(g.recipe.clone())?),
                None => None,
            };
            updates.push((dest + i, next));
        }
        if updates.is_empty() {
            Ok(())
        } else {
            self.publish(&updates)
        }
    }
    /// Caller holds only the writer gate. Capture can freeze a root while
    /// admission is in progress, so re-check under the publication lock.
    /// After the first mutation below nothing can fail.
    fn publish(&self, updates: &[(u32, Option<Arc<Generation>>)]) -> Result<()> {
        let mut dir = None;
        let mut blocks = BTreeMap::new();
        let width = self.pool.kind.width();
        let mut c = loop {
            let c = self.current.lock().unwrap();
            if c.frozen && dir.is_none() {
                let size = HEADER + c.root.pages.len();
                drop(c);
                dir = Some((
                    serial(&self.pool.arena.serials)?,
                    self.pool.arena.reserve(size as u32, false)?,
                ));
                continue;
            }
            let epoch = dir.as_ref().map_or(c.root.serial, |d| d.0);
            let needed: Vec<_> = updates
                .iter()
                .map(|(i, _)| *i as usize / PAGE)
                .filter(|p| {
                    !blocks.contains_key(p)
                        && !c.root.pages[*p].as_ref().is_some_and(|l| l.epoch == epoch)
                })
                .collect();
            if needed.is_empty() {
                break c;
            }
            drop(c);
            for page in needed {
                if let std::collections::btree_map::Entry::Vacant(e) = blocks.entry(page) {
                    e.insert(self.pool.arena.reserve((PAGE * width) as u32, true)?);
                }
            }
        };
        let revision = c.revision.checked_add(1).ok_or(Error::Exhausted)?;
        let mut prior = None;
        if let Some((id, block)) = dir {
            let mut r = Root {
                dir: block,
                pages: c.root.pages.clone(),
                pool: self.pool.clone(),
                guest: self.count,
                heap: self.heap,
                serial: id,
            };
            r.upload();
            prior = Some(std::mem::replace(&mut c.root, Arc::new(r)));
            c.frozen = false;
            c.receipt = Weak::new();
        }
        let r = Arc::get_mut(&mut c.root).expect("draft never escaped");
        let mut retired_leaves = Vec::new();
        for (page, block) in blocks {
            let leaf = Leaf::fork(block, r.serial, r.pages[page].as_deref(), self.pool.kind);
            r.dir.write(HEADER + page, &[leaf.block.offset()]);
            retired_leaves.extend(r.pages[page].replace(Arc::new(leaf)));
        }
        let mut retired = Vec::new();
        for (i, next) in updates {
            let (page, slot) = (*i as usize / PAGE, *i as usize % PAGE);
            let leaf = Arc::get_mut(r.pages[page].as_mut().unwrap()).expect("private epoch leaf");
            leaf.occupied -= usize::from(leaf.slots[slot].is_some());
            leaf.occupied += usize::from(next.is_some());
            retired.extend(std::mem::replace(&mut leaf.slots[slot], next.clone()));
            let entry = next.as_ref().map_or([INVALID, 0, 0, 0], |g| g.entry());
            leaf.block.write(slot * width, &entry[..width]);
        }
        for (i, _) in updates {
            let page = *i as usize / PAGE;
            if r.pages[page].as_ref().is_some_and(|l| l.occupied == 0) {
                r.dir.write(HEADER + page, &[Arena::null(self.pool.kind)]);
                retired_leaves.extend(r.pages[page].take());
            }
        }
        c.revision = revision;
        arena::finish_writes();
        drop(c);
        drop(prior);
        drop(retired_leaves);
        drop(retired);
        Ok(())
    }
}
/// One receipt per captured epoch. A recording keeps it until abandoned;
/// each execution clones it before enqueue and releases only on completion.
pub(crate) struct Capture(Arc<Root>);
impl Capture {
    pub(crate) fn identity(&self) -> (u64, u64) {
        (self.0.heap, self.0.serial)
    }
    pub(crate) fn binding(&self) -> (u64, u32) {
        (self.0.dir.arena.gpu_address(), self.0.dir.offset())
    }
    pub(crate) fn execution(self: &Arc<Self>) -> Arc<Self> {
        self.clone()
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.0.dir.arena.unpin(self.0.serial);
    }
}
