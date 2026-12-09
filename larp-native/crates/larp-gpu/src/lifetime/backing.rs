//! Metadata only: a pin accompanies a real owning edge; it is not itself a COM owner.
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, atomic::{AtomicU64, Ordering::Relaxed}};
use std::time::Instant;
use windows::core::Interface;
use crate::d3d12::ID3D12Resource;

#[derive(Clone, Copy)]
pub(crate) enum Owner { Producer, Slot, Single, Stage, Frame, Recording, Direct }
const CLASSES: usize = Owner::Direct as usize + 1;

#[derive(Default)]
struct Edges {
    class: [u32; CLASSES], since: Option<Instant>, released: Option<Instant>,
}

pub(crate) struct Backing {
    pub id: u64, pub block: usize, pub offset: u64, pub bytes: u64, pub block_bytes: u64,
    image: Mutex<std::sync::Weak<Image>>,
    edges: Mutex<Edges>,
    finalizers: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
}

impl Backing {
    fn new(block: usize, offset: u64, bytes: u64, block_bytes: u64) -> Arc<Self> {
        Arc::new(Self { id: incarnation(), block, offset, bytes, block_bytes,
            image: Mutex::default(), edges: Mutex::default(), finalizers: Mutex::default() })
    }
    pub(crate) fn pin(self: &Arc<Self>, class: Owner) -> Pin {
        let mut edges = self.edges.lock().unwrap();
        edges.class[class as usize] += 1;
        edges.since.get_or_insert_with(Instant::now);
        if matches!(class, Owner::Producer) { edges.released = None; }
        Pin(self.clone(), class)
    }
}

pub(crate) struct Pin(Arc<Backing>, Owner);
impl Pin {
    pub(crate) fn also(&self, class: Owner) -> Self { self.0.pin(class) }
}
impl Drop for Pin {
    fn drop(&mut self) {
        let mut edges = self.0.edges.lock().unwrap();
        edges.class[self.1 as usize] -= 1;
        if matches!(self.1, Owner::Producer) && edges.class[0] == 0 { edges.released = Some(Instant::now()); }
        if edges.class == [0; CLASSES] { edges.since = None; }
    }
}

fn incarnation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).expect("image incarnation exhausted")
}

/// The exact allocation, shared by wrappers and views. The resource's destruction
/// marker can reach only a Weak reference back here, never a COM reference.
pub(crate) struct Image<R = ID3D12Resource> {
    id: u64,
    pub(crate) texture: R,
}

impl Backing {
    fn image(&self, resource: &ID3D12Resource) -> Arc<Image> {
        let mut weak = self.image.lock().unwrap();
        weak.upgrade().unwrap_or_else(|| {
            let image = Arc::new(Image { id: self.id, texture: resource.clone() });
            *weak = Arc::downgrade(&image);
            image
        })
    }
}

impl Image {
    pub(crate) fn new(resource: ID3D12Resource) -> Arc<Self> {
        match get(&resource) {
            Some(b) => b.image(&resource),
            None => Arc::new(Self { id: incarnation(), texture: resource }),
        }
    }
}

/// A physical descriptor already has the writer's exact COM object. Only
/// image resources have backing metadata; buffer extents are independent.
pub(crate) struct ImageOwner(Pin, #[allow(dead_code)] Arc<Image>);
impl ImageOwner {
    pub(crate) fn known(resource: &ID3D12Resource, class: Owner) -> Option<Self> {
        let b = get(resource)?;
        Some(Self(b.pin(class), b.image(resource)))
    }
    pub(crate) fn also(&self, class: Owner) -> Pin { self.0.also(class) }
}

/// Direct commands on one host part (or one independent producer batch).
pub(crate) struct Images<R = ID3D12Resource>(HashMap<u64, (Option<Pin>, Arc<Image<R>>)>);
impl<R> Default for Images<R> { fn default() -> Self { Self(HashMap::new()) } }
impl<R> Images<R> {
    fn insert(&mut self, image: &Arc<Image<R>>, metadata: impl FnOnce() -> Option<Pin>) {
        self.0.entry(image.id).or_insert_with(|| (metadata(), image.clone()));
    }
}
#[cfg(test)]
impl<R> Image<R> {
    pub(crate) fn for_test(texture: R) -> Arc<Self> { Arc::new(Self { id: incarnation(), texture }) }
}
#[cfg(test)]
impl<R> Images<R> {
    pub(crate) fn record_test(&mut self, image: &Arc<Image<R>>) { self.insert(image, || None); }
}
impl Images {
    pub(crate) fn keep(&mut self, image: &Arc<Image>) {
        self.insert(image, || pin(&image.texture, Owner::Direct));
    }
}

type Index = Mutex<HashMap<usize, Arc<Backing>>>;
static LIVE: LazyLock<[Index; 64]> = LazyLock::new(|| std::array::from_fn(|_| Mutex::default()));
fn shard(host: usize) -> &'static Index { &LIVE[(host >> 4) % LIVE.len()] }

/// Must be called with the newly allocated resource, before publishing it.
pub(crate) fn allocate(texture: &ID3D12Resource, block: usize, offset: u64, bytes: u64, block_bytes: u64) {
    let host = texture.as_raw() as usize;
    let backing = Backing::new(block, offset, bytes, block_bytes);
    let dying = backing.clone();
    if crate::host::on_destroy(texture, move || {
        let mut index = shard(host).lock().unwrap();
        if index.get(&host).is_some_and(|b| b.id == dying.id) { index.remove(&host); }
        drop(index);
        debug_assert_eq!(dying.edges.lock().unwrap().class, [0; CLASSES]);
        let callbacks = std::mem::take(&mut *dying.finalizers.lock().unwrap());
        for callback in callbacks { callback(); }
    }) {
        shard(host).lock().unwrap().insert(host, backing);
    }
}

/// The borrowed resource, not its address, guards lookup against ABA.
pub(crate) fn get(texture: &ID3D12Resource) -> Option<Arc<Backing>> {
    let host = texture.as_raw() as usize;
    shard(host).lock().unwrap().get(&host).cloned()
}
pub(crate) fn pin(texture: &ID3D12Resource, class: Owner) -> Option<Pin> { Some(get(texture)?.pin(class)) }

/// Share the allocation's destruction marker with retiring charges and trace.
pub(crate) fn observe(texture: &ID3D12Resource, f: impl FnOnce() + Send + 'static) -> bool {
    if let Some(b) = get(texture) { b.finalizers.lock().unwrap().push(Box::new(f)); true }
    else { crate::host::on_destroy(texture, f) }
}

#[derive(Default)]
struct Census {
    count: u64, bytes: u64, released: u64, withdrawn_recording_bytes: u64, blocks: HashMap<usize,u64>, pieces: u64,
    class: [(u64,u64); CLASSES], oldest: Option<(Instant,u64)>, oldest_released: Option<(Instant,u64)>,
}
fn union(mut spans: Vec<(usize,u64,u64)>) -> u64 {
    spans.sort_unstable();
    let (mut prev, mut end, mut total) = (0,0,0);
    for (block,a,b) in spans {
        if prev != block { end = 0; prev = block; }
        total += b.saturating_sub(end.max(a)); end = end.max(b);
    }
    total
}
fn census(backings: impl Iterator<Item=Arc<Backing>>) -> Census {
    let mut c = Census::default();
    let (mut spans, mut released) = (Vec::new(), Vec::new());
    for b in backings {
        let e = b.edges.lock().unwrap();
        let Some(since) = e.since else { continue };
        c.count += 1;
        for (i,&n) in e.class.iter().enumerate() {
            if n > 0 { c.class[i].0 += u64::from(n); c.class[i].1 += b.bytes; }
        }
        c.oldest = c.oldest.min(Some((since,b.id))).or(Some((since,b.id)));
        let span = (b.block, b.offset, b.offset.saturating_add(b.bytes));
        if b.block == 0 { c.bytes += b.bytes; } else {
            spans.push(span); c.pieces += b.bytes; c.blocks.insert(b.block,b.block_bytes);
        }
        if let Some(t) = e.released {
            if [Owner::Direct, Owner::Recording, Owner::Single].iter().any(|c| e.class[*c as usize] != 0) {
                c.withdrawn_recording_bytes += b.bytes;
            }
            c.oldest_released = c.oldest_released.min(Some((t,b.id))).or(Some((t,b.id)));
            if b.block == 0 { c.released += b.bytes; } else { released.push(span); }
        }
    }
    c.bytes += union(spans); c.released += union(released); c
}
#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
pub(crate) fn withdrawn_for_test(b: Arc<Backing>) -> u64 {
    census(std::iter::once(b)).withdrawn_recording_bytes
}

pub(crate) fn line() {
    let c = census(LIVE.iter().flat_map(|shard| shard.lock().unwrap().values().cloned().collect::<Vec<_>>()));
    static PEAK: AtomicU64 = AtomicU64::new(0);
    static RELEASED_PEAK: AtomicU64 = AtomicU64::new(0);
    let age = |v: Option<(Instant,u64)>| v.map(|(t,id)| (id,t.elapsed().as_millis()));
    tracing::info!(pinned_resources=c.count, pinned_bytes=c.bytes, released_pinned_bytes=c.released,
        withdrawn_recording_image_bytes=c.withdrawn_recording_bytes,
        sampled_peak=PEAK.fetch_max(c.bytes,Relaxed).max(c.bytes), released_sampled_peak=RELEASED_PEAK.fetch_max(c.released,Relaxed).max(c.released),
        piece_bytes=c.pieces, resident_block_bytes=c.blocks.values().sum::<u64>(), oldest=?age(c.oldest), oldest_released=?age(c.oldest_released),
        edges_unique_bytes=?c.class, "texture owners (producer, slot, single, stage, frame, recording, direct)");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlapping_extents_and_multiple_edges_count_once_until_final_release() {
        let a = Backing::new(7,128,64,256);
        let title = a.pin(Owner::Producer);
        let wrapper = a.pin(Owner::Producer);
        let twin = Backing::new(7,160,64,256);
        assert_ne!(a.id, twin.id);
        let view = twin.pin(Owner::Slot);
        let pins = [a.pin(Owner::Slot), a.pin(Owner::Slot), a.pin(Owner::Recording), a.pin(Owner::Recording)];
        let sample = || census([a.clone(), twin.clone()].into_iter());
        drop(title);
        assert_eq!((sample().bytes,sample().released,sample().withdrawn_recording_bytes), (96,0,0));
        drop(wrapper);
        assert_eq!((sample().bytes,sample().released,sample().oldest.unwrap().1), (96,64,a.id));
        assert_eq!(sample().withdrawn_recording_bytes,64);
        let slot_only = a.pin(Owner::Slot);
        let private = a.pin(Owner::Single);
        drop(pins);
        assert_eq!(sample().withdrawn_recording_bytes,64);
        drop(private);
        assert_eq!(sample().withdrawn_recording_bytes,0);
        drop(slot_only);
        assert_eq!((sample().bytes,sample().released), (64,0));
        drop(view);
        assert_eq!(sample().count,0);
    }
}
