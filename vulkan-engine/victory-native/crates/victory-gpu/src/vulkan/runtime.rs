//! One submission thread owns the Vulkan queue, allocator and timelines.
//! Console calls send owned records here. A submit returns after binding
//! its physical pages and encoding its commands, before GPU completion.
use super::{
    commands::*,
    diag::{self, Work},
    healthy,
};
use crate::{
    descriptor::View,
    pipeline::vulkan::Plan,
    resource::vulkan::{self, Info},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    os::unix::fs::MetadataExt,
    rc::Rc,
    sync::{Arc, OnceLock, Weak, mpsc},
    thread,
    time::Duration,
};
use victory_formats::texture::TextureDesc;
use victory_shader::ResourceType;
use victory_vulkan::{
    Backing, Buffer, Heaps, Host, Image, IndexedArgs, PlacedBuffer, RenderTarget, Root, Submission,
    VertexStream, ViewRange, vk,
};

static CACHE_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
pub fn use_cache(dir: std::path::PathBuf) -> bool {
    CACHE_DIR.set(dir).is_ok()
}
/// Stable identity of a VM-managed private allocation. None/false means
/// the old allocation was destroyed. Never publish through its reused VA.
pub trait PrivateBacking: Send + Sync {
    fn id(&self) -> u64;
    fn owned(&self) -> bool {
        false
    }
    fn read(&self) -> Result<Option<Vec<u8>>>;
    fn merge(&self, before: &[u8], after: &[u8]) -> Result<bool>;
}
type TrackPrivate = fn(usize, usize) -> Result<Option<Arc<dyn PrivateBacking>>>;
static PRIVATE: OnceLock<TrackPrivate> = OnceLock::new();
pub fn install_private(f: TrackPrivate) -> bool {
    PRIVATE.set(f).is_ok()
}
type Pin = fn(usize, usize) -> Result<Option<Backing>>;
static PIN: OnceLock<Pin> = OnceLock::new();
pub fn install_backing(pin: Pin) -> bool {
    PIN.set(pin).is_ok()
}
type Job = Box<dyn FnOnce(&mut Engine) + Send>;
static CHANNEL: OnceLock<Result<mpsc::Sender<Job>, String>> = OnceLock::new();
fn channel() -> Result<&'static mpsc::Sender<Job>> {
    CHANNEL
        .get_or_init(|| {
            let (send, recv) = mpsc::channel::<Job>();
            let (ready, result) = mpsc::sync_channel(1);
            thread::Builder::new()
                .name("victory-vulkan".into())
                .spawn(move || {
                    let host = match Host::open() {
                        Ok(Some(h)) => h,
                        Ok(None) => {
                            let _ = ready.send(Err("no matching Vulkan device".into()));
                            return;
                        }
                        Err(e) => {
                            let _ = ready.send(Err(e.to_string()));
                            return;
                        }
                    };
                    let caps = host.capabilities();
                    diag::device_started(caps.identity());
                    victory_shader::emit::set_host_max_wave(caps.subgroups.max);
                    victory_shader::emit::set_host_rdna(
                        caps.vendor_id == 0x1002
                            && caps.subgroups.min == 32
                            && caps.subgroups.max == 64,
                    );
                    let mut engine = Engine::new(host);
                    if let Some(dir) = CACHE_DIR.get() {
                        if let Err(e) = engine.host.use_module_cache(dir.join("modules")) {
                            eprintln!("VIctory Vulkan: module cache unavailable: {e}");
                        }
                        let file = dir.join(engine.host.cache_filename());
                        if let Err(e) = std::fs::create_dir_all(dir)
                            .map_err(anyhow::Error::from)
                            .and_then(|()| engine.host.load_cache(&file).map(|_| ()))
                        {
                            eprintln!("VIctory Vulkan: disk cache unavailable: {e}");
                        } else {
                            engine.cache_file = Some(file);
                        }
                    }
                    if ready.send(Ok(())).is_err() {
                        return;
                    }
                    loop {
                        {
                            let _in_driver = victory_vulkan::exit::in_driver();
                            if healthy()
                                && let Err(e) =
                                    engine.retire(false).and_then(|()| engine.schedule())
                            {
                                super::poison_error("queue", &e);
                                engine.queues.clear();
                            }
                        }
                        let job = if !healthy()
                            || engine.pending.is_empty()
                                && engine.queues.is_empty()
                                && engine.raster_jobs.is_empty()
                                && engine.compute_jobs.is_empty()
                                && engine.saving.is_none()
                        {
                            match recv.recv() {
                                Ok(j) => j,
                                Err(_) => break,
                            }
                        } else {
                            match recv.recv_timeout(Duration::from_millis(1)) {
                                Ok(j) => j,
                                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                                Err(_) => break,
                            }
                        };
                        let _in_driver = victory_vulkan::exit::in_driver();
                        job(&mut engine);
                    }
                })
                .map_err(|e| e.to_string())?;
            result.recv().map_err(|e| e.to_string())??;
            Ok(send)
        })
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))
}
pub(super) fn start() -> Result<()> {
    channel().map(|_| ())
}
fn call<T: Send + 'static>(f: impl FnOnce(&mut Engine) -> Result<T> + Send + 'static) -> Result<T> {
    let (send, recv) = mpsc::sync_channel(1);
    channel()?
        .send(Box::new(move |e| {
            let _ = send.send(f(e));
        }))
        .map_err(|_| anyhow::anyhow!("submission thread stopped"))?;
    recv.recv()?
}
pub fn finish() -> Result<()> {
    call(|e| {
        ensure!(healthy(), "queue refused work");
        loop {
            e.harvest(true)?;
            e.schedule()?;
            e.retire(true)?;
            if e.queues.is_empty() {
                break;
            }
            e.schedule()?;
            ensure!(
                !e.pending.is_empty() || e.queues.is_empty(),
                "outstanding unsignaled queue wait"
            );
        }
        ensure!(healthy(), "queue refused work");
        Ok(())
    })
}
pub fn read_target(resource: usize) -> Result<Vec<u8>> {
    let r = vulkan::get(resource)?;
    call(move |e| {
        e.retire(true)?;
        let im = e.texture(&r)?.0;
        e.host.read_color(&im)
    })
}
pub fn staging_reasons() -> Result<BTreeMap<&'static str, u64>> {
    call(|e| Ok(e.host.staging_reasons().clone()))
}
pub fn metrics() -> Result<(u64, BTreeMap<&'static str, u64>)> {
    call(|e| Ok((e.host.staged_fallbacks(), e.host.unsupported_counts())))
}
#[derive(Clone, Hash, Eq, PartialEq)]
struct Key {
    private: bool,
    dev: u64,
    ino: u64,
    runs: Vec<(u64, usize)>,
}
fn key(b: &Backing) -> Result<Key> {
    let m = b.file.metadata()?;
    Ok(Key {
        private: false,
        dev: m.dev(),
        ino: m.ino(),
        runs: b.runs.to_vec(),
    })
}
fn pin(at: usize, len: usize) -> Result<Option<Backing>> {
    match PIN.get() {
        Some(f) => f(at, len),
        None => Ok(None),
    }
}
fn snapshot(at: usize, len: usize) -> Result<Vec<u8>> {
    ensure!(
        at != 0 && len > 0 && at.checked_add(len).is_some(),
        "invalid memory range"
    );
    let mut bytes = vec![0; len];
    ensure!(
        crate::host::read_into(at as *const u8, &mut bytes),
        "unreadable title memory"
    );
    Ok(bytes)
}
struct ImageEntry {
    seen: u64,
    _backing: Option<capture::Memory>,
    image: Image,
    last: Vec<u8>,
}
#[derive(Clone, Hash, PartialEq, Eq)]
struct ImageKey {
    xor_base: usize,
    object: u64,
    backing: Option<Key>,
    shape: [u32; 8],
}
impl ImageKey {
    fn new(r: &Info, backing: Option<Key>) -> Result<Self> {
        let d = r.texture.context("expected texture")?;
        Ok(Self {
            xor_base: if d.swizzle.xor() {
                r.address & 0xffff
            } else {
                0
            },
            object: if backing.is_some() { 0 } else { r.id },
            backing,
            shape: [
                d.dimension as u32,
                d.width,
                d.height,
                d.depth_or_array,
                d.mips,
                d.format,
                d.samples,
                d.swizzle.0,
            ],
        })
    }
}
#[derive(Clone, PartialEq, Eq, Hash)]
enum Representation {
    Buffer(Key),
    Image(ImageKey),
}
impl Representation {
    fn key(&self) -> Option<&Key> {
        match self {
            Self::Buffer(k) => Some(k),
            Self::Image(i) => i.backing.as_ref(),
        }
    }
    fn conflicts(&self, other: &Self) -> bool {
        if self == other {
            return false;
        }
        let (Some(a), Some(b)) = (self.key(), other.key()) else {
            return false;
        };
        if a.private != b.private || (!a.private && (a.dev != b.dev || a.ino != b.ino)) {
            return false;
        }
        if let ([(x, n)], [(y, m)]) = (&a.runs[..], &b.runs[..]) {
            return *x < *y + *m as u64 && *y < *x + *n as u64;
        }
        let mut aa = a.runs.clone();
        let mut bb = b.runs.clone();
        aa.sort_unstable();
        bb.sort_unstable();
        let (mut i, mut j) = (0, 0);
        while i < aa.len() && j < bb.len() {
            let (x, n) = aa[i];
            let (y, m) = bb[j];
            if x + n as u64 <= y {
                i += 1;
            } else if y + m as u64 <= x {
                j += 1;
            } else {
                return true;
            }
        }
        false
    }
}

enum Publish {
    Buffer(Rc<Bound>, Buffer),
    Image {
        key: ImageKey,
        backing: capture::Memory,
        tiled: Vec<u8>,
        layout: Box<victory_vulkan::tiling::TitleLayout>,
        planes: Vec<(usize, u32, u32, Buffer)>,
    },
}
struct Pending {
    writes: Vec<Representation>,
    serial: Submission,
    pub_data: Vec<Publish>,
    fence: Option<FenceUpdate>,
}
/// What a retired submission does to a fence, after its writes are published.
enum FenceUpdate {
    /// A queue's Signal.
    Set(crate::fence::FenceRef, u64),
    /// A list's bottom-of-pipe write into the value: `bytes` of `value` at `at`.
    Write(Arc<crate::fence::FenceRef>, usize, u64, usize),
}
struct Bound {
    buf: Buffer,
    sink: Option<capture::Memory>,
    last_cpu: std::cell::RefCell<Vec<u8>>,
    in_flight: std::cell::Cell<u32>,
    _placed: Option<PlacedBuffer>,
}
#[derive(Default)]
struct Batch {
    written: Vec<Representation>,
    buffers: HashMap<Key, Rc<Bound>>,
    writes: HashMap<Key, Rc<Bound>>,
    targets: HashMap<ImageKey, (capture::Memory, Image, TextureDesc, Vec<u8>)>,
}
struct Engine {
    raw_index: Option<(Vec<usize>, Buffer)>,
    raw_sink: Option<Buffer>,
    raster_jobs: HashMap<usize, (Weak<Plan>, victory_vulkan::RasterJob)>,
    compute_jobs: HashMap<usize, (Weak<Plan>, victory_vulkan::ComputeJob)>,
    cache_file: Option<std::path::PathBuf>,
    saving: Option<std::thread::JoinHandle<Result<()>>>,
    dirty: bool,
    allocations: HashMap<Key, (u64, Rc<Bound>)>,
    epoch: u64,
    retired_outputs: u64,
    image_reads: u64,
    within_submit_reuses: u64,
    trim_after_retire: bool,
    mirror: crate::descriptor::vulkan::Mirror,
    samplers: HashMap<[u32; 27], (u64, victory_vulkan::Sampler)>,
    scratch: Option<Buffer>,
    /// Zeros for null constant buffer views (`bind::NULL_CONSTANT_BYTES`), made at the first.
    null_constants: Option<Buffer>,
    host: Host,
    images: HashMap<ImageKey, ImageEntry>,
    raster: HashMap<usize, (Weak<Plan>, victory_vulkan::RasterPipeline)>,
    compute: HashMap<usize, (Weak<Plan>, victory_vulkan::ComputePipeline)>,
    display: Option<victory_vulkan::WaylandOutput>,
    frame: Option<Image>,
    frames: u64,
    compositing: bool,
    frame_parts: HashMap<u64, Vec<Weak<()>>>,
    capture: Option<capture::Capture>,
    queues: BTreeMap<u64, VecDeque<queues::Op>>,
    pending: VecDeque<Pending>,
}

impl Engine {
    fn new(host: Host) -> Self {
        Self {
            raw_index: None,
            raw_sink: None,
            mirror: Default::default(),
            samplers: Default::default(),
            scratch: None,
            null_constants: None,
            allocations: Default::default(),
            epoch: 0,
            retired_outputs: 0,
            image_reads: 0,
            within_submit_reuses: 0,
            trim_after_retire: false,
            cache_file: None,
            saving: None,
            dirty: false,
            raster_jobs: Default::default(),
            compute_jobs: Default::default(),
            host,
            images: Default::default(),
            raster: Default::default(),
            compute: Default::default(),
            display: None,
            frame: None,
            frames: 0,
            compositing: false,
            frame_parts: HashMap::new(),
            capture: None,
            queues: Default::default(),
            pending: Default::default(),
        }
    }
    fn retire(&mut self, wait: bool) -> Result<()> {
        self.host.collect()?;
        while let Some(front) = self.pending.front() {
            if wait {
                self.host.wait(&front.serial)?;
            } else if !self.host.is_complete(&front.serial)? {
                break;
            }
            let p = self.pending.pop_front().unwrap();
            for output in p.pub_data {
                match output {
                    Publish::Buffer(bound, b) => {
                        let mut data = vec![0; b.size()];
                        self.host.read(&b, &mut data)?;
                        if !bound
                            .sink
                            .as_ref()
                            .unwrap()
                            .write_changes(&bound.last_cpu.borrow(), &data)?
                        {
                            self.retired_outputs += 1;
                        }
                        *bound.last_cpu.borrow_mut() = data;
                        bound.in_flight.set(bound.in_flight.get() - 1);
                    }
                    Publish::Image {
                        key,
                        backing,
                        mut tiled,
                        layout,
                        planes,
                    } => {
                        let before = self
                            .images
                            .get(&key)
                            .map(|im| im.last.clone())
                            .unwrap_or_else(|| tiled.clone());
                        for (plane, slice, mip, b) in planes {
                            let mut data = vec![0; b.size()];
                            self.host.read(&b, &mut data)?;
                            let l = &layout.texture.planes[plane].layout;
                            let m = l.mips[mip as usize];
                            let row = m.width as usize * l.desc.element_bytes as usize;
                            layout.pack(
                                plane,
                                mip,
                                slice,
                                &mut tiled,
                                &data,
                                (row, row * m.height as usize),
                            )?;
                        }
                        if !backing.write_changes(&before, &tiled)? {
                            self.retired_outputs += 1;
                        }
                        if let Some(im) = self.images.get_mut(&key) {
                            im.last = tiled;
                        }
                    }
                }
            }
            match p.fence {
                Some(FenceUpdate::Set(fence, v)) => crate::fence::set(fence.get(), v),
                Some(FenceUpdate::Write(fence, at, v, bytes)) => {
                    crate::fence::write_into(fence.get(), at, bytes, v)
                }
                None => {}
            }
        }
        if self.trim_after_retire && self.pending.is_empty() {
            self.trim_retired();
        }
        if self
            .saving
            .as_ref()
            .is_some_and(|j| wait || j.is_finished())
        {
            self.finish_cache();
        }
        if self.dirty && self.saving.is_none() && self.pending.is_empty() {
            if let Some(file) = self.cache_file.clone() {
                match self.host.save_cache_job(file) {
                    Ok(j) => self.saving = Some(j),
                    Err(e) => {
                        eprintln!("VIctory Vulkan: cache writer unavailable: {e}");
                        self.cache_file = None;
                    }
                }
            }
            self.dirty = false;
        }
        if wait {
            self.finish_cache();
        }
        Ok(())
    }
    fn trim_retired(&mut self) {
        self.allocations
            .retain(|_, (_, bound)| bound.in_flight.get() != 0 || bound.buf.reusable());
        self.images.retain(
            |_, im| !matches!(&im._backing,Some(capture::Memory::File(f)) if !f.lease.reusable()),
        );
        self.host.release_retired_sets();
        self.trim_after_retire = !self.pending.is_empty();
    }
    fn finish_cache(&mut self) {
        if let Some(job) = self.saving.take() {
            if let Err(e) = job
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("cache writer panicked")))
            {
                eprintln!("VIctory Vulkan: disk cache disabled for this run: {e}");
                self.cache_file = None;
            }
        }
    }
    fn buffer(&mut self, at: usize, len: usize, write: bool, batch: &mut Batch) -> Result<Buffer> {
        ensure!(len > 0, "empty buffer binding");
        let (mem, mut offset) = self
            .capture
            .as_ref()
            .context("buffer outside captured submission")?
            .buffer_memory(at, len)?;
        let Some(mut id) = mem.key()? else {
            ensure!(!write, "unleased-output-address");
            return self.host.staged_bytes(&mem.read()?);
        };
        if !self.allocations.contains_key(&id)
            && let [(at, n)] = id.runs.as_slice()
        {
            if let Some((known, delta)) = self.allocations.keys().find_map(|k| {
                let [(start, size)] = k.runs.as_slice() else {
                    return None;
                };
                let delta = at.checked_sub(*start)?;
                (k.private == id.private
                    && k.dev == id.dev
                    && k.ino == id.ino
                    && delta + *n as u64 <= *size as u64)
                    .then(|| (k.clone(), delta as usize))
            }) {
                id = known;
                offset += delta;
            }
        }
        if !batch.buffers.contains_key(&id) {
            let bound = if let Some((last, b)) = self.allocations.get_mut(&id) {
                *last = self.epoch;
                if let Some(sink) = &b.sink {
                    let cpu = sink.read()?;
                    if *b.last_cpu.borrow() != cpu {
                        ensure!(
                            b.in_flight.get() == 0,
                            "concurrent-cpu-and-staged-gpu-writes"
                        );
                        self.host.write(&b.buf, &cpu)?;
                        *b.last_cpu.borrow_mut() = cpu;
                    }
                }
                b.clone()
            } else {
                let placed = if let capture::Memory::File(b) = &mem {
                    Some(unsafe { self.host.placed_buffer(b.clone())? })
                } else {
                    None
                };
                let staged = placed.as_ref().is_none_or(PlacedBuffer::staged);
                let last_cpu = if staged { mem.read()? } else { vec![] };
                let buf = match &placed {
                    Some(p) => p.buffer.clone(),
                    None => self.host.staged_bytes(&last_cpu)?,
                };
                let b = Rc::new(Bound {
                    buf,
                    sink: staged.then_some(mem),
                    last_cpu: std::cell::RefCell::new(last_cpu),
                    in_flight: 0.into(),
                    _placed: placed,
                });
                self.allocations.insert(id.clone(), (self.epoch, b.clone()));
                b
            };
            batch.buffers.insert(id.clone(), bound);
        }
        let b = &batch.buffers[&id];
        if write && b.sink.is_some() {
            batch.writes.insert(id, b.clone());
        }
        b.buf.slice(offset, len)
    }
    fn texture(&mut self, r: &Arc<Info>) -> Result<(Image, Option<capture::Memory>, ImageKey)> {
        let desc = r.texture.context("expected texture")?;
        let mem = if let Some(c) = &self.capture {
            c.image_memory(r)?
        } else {
            capture::Memory::at_resource(r)?
        };
        let source = mem.key()?;
        let backing = source.is_some().then(|| mem.clone());
        let k = ImageKey::new(r, source)?;
        if let Some(c) = self.capture.as_mut()
            && !c.loaded.insert(k.clone())
            && let Some(im) = self.images.get(&k)
        {
            self.within_submit_reuses += 1;
            return Ok((im.image.clone(), backing, k));
        }
        let data = if desc.samples == 1 {
            self.image_reads += 1;
            mem.read()?
        } else {
            vec![]
        };
        if let Some(im) = self.images.get_mut(&k)
            && im.last == data
        {
            im.seen = self.epoch;
            return Ok((im.image.clone(), backing, k));
        }
        let image = if desc.samples == 1 {
            self.host.upload_texture_at(&desc, &data, r.address)?
        } else {
            self.host
                .attachment(desc.format, desc.width, desc.height, desc.samples)?
        };
        self.images.insert(
            k.clone(),
            ImageEntry {
                seen: self.epoch,
                _backing: backing.clone(),
                image: image.clone(),
                last: data,
            },
        );
        Ok((image, backing, k))
    }
    fn write_image(&mut self, res: &Arc<Info>, batch: &mut Batch) -> Result<Image> {
        let (image, backing, k) = self.texture(res)?;
        let d = res.texture.unwrap();
        // Capture verified the full clear and discard lifetime before queueing.
        if d.samples == 1 {
            let b = backing.context("unleased-render-target")?;
            batch
                .targets
                .entry(k.clone())
                .or_insert_with(|| (b, image.clone(), d, self.images[&k].last.clone()));
        }
        Ok(image)
    }
    fn target(&mut self, t: &Target, batch: &mut Batch) -> Result<Image> {
        let image = self.write_image(&t.res, batch)?;
        let d = t.res.texture.unwrap();
        let aspect = ::victory_vulkan::formats::aspect_mask(image.format());
        let ds = aspect.contains(vk::ImageAspectFlags::DEPTH);
        let (fmt, mip, layer, layers) = match t.view {
            None => (
                d.format,
                0,
                0,
                if d.dimension == victory_formats::texture::Dimension::Tex3d {
                    1
                } else {
                    d.depth_or_array
                },
            ),
            Some(v) => {
                let f = if v[0] == 0 { d.format } else { v[0] };
                if ds {
                    ensure!(v[2] == 0, "readonly-depth-view");
                }
                match (ds, v[1]) {
                    (false, 2 | 4) => (f, v[2], 0, 1),
                    (false, 3 | 5) => (f, v[2], v[3], v[4]),
                    (false, 6) => (f, 0, 0, 1),
                    (false, 7) => (f, 0, v[2], v[3]),
                    (true, 1 | 3) => (f, v[3], 0, 1),
                    (true, 2 | 4) => (f, v[3], v[4], v[5]),
                    (true, 5) => (f, 0, 0, 1),
                    (true, 6) => (f, 0, v[3], v[4]),
                    _ => bail!("target-view-shape"),
                }
            }
        };
        let kind = match (d.dimension, layers) {
            (victory_formats::texture::Dimension::Tex1d, 1) => vk::ImageViewType::TYPE_1D,
            (victory_formats::texture::Dimension::Tex1d, _) => vk::ImageViewType::TYPE_1D_ARRAY,
            (victory_formats::texture::Dimension::Tex2d, 1) => vk::ImageViewType::TYPE_2D,
            (victory_formats::texture::Dimension::Tex2d, _) => vk::ImageViewType::TYPE_2D_ARRAY,
            _ => bail!("3d-render-slice"),
        };
        image.view(ViewRange {
            format: fmt,
            kind,
            aspect,
            first_mip: mip,
            mips: 1,
            first_layer: layer,
            layers,
        })
    }

    fn submit(&mut self, cmds: Vec<Command>) -> Result<()> {
        self.epoch += 1;
        self.mirror.trim(self.epoch);
        self.samplers.retain(|_, (last, _)| self.epoch - *last <= 2);
        self.allocations
            .retain(|_, (last, b)| self.epoch - *last <= 2 || b.in_flight.get() > 0);
        self.images.retain(|k, im| {
            self.epoch - im.seen <= 2
                || self.pending.iter().any(|p| {
                    p.writes
                        .iter()
                        .any(|w| matches!(w,Representation::Image(i) if i==k))
                })
        });
        self.raster.retain(|_, (p, _)| p.strong_count() > 0);
        self.compute.retain(|_, (p, _)| p.strong_count() > 0);
        let mut batch = Batch::default();
        let access = std::mem::take(
            &mut self
                .capture
                .as_mut()
                .context("missing captured batch")?
                .access,
        );
        ensure!(
            access.len() == cmds.len(),
            "submission access records differ"
        );
        for (cmd, used) in cmds.into_iter().zip(access) {
            let conflict = |writes: &[Representation]| {
                writes
                    .iter()
                    .any(|w| used.iter().any(|(r, _)| w.conflicts(r)))
            };
            if conflict(&batch.written) {
                self.seal(std::mem::take(&mut batch))?;
            }
            if self.pending.iter().any(|p| conflict(&p.writes)) {
                self.retire(true)?;
                self.capture.as_mut().unwrap().loaded.clear();
            }
            for (rep, write) in &used {
                if *write && !batch.written.contains(rep) {
                    batch.written.push(rep.clone());
                }
            }

            let _site = cmd.scope();
            let encoded = self.encode(cmd, &mut batch);
            if let Err(e) = &encoded {
                diag::failed_here(e);
            }
            encoded?;
        }
        self.seal(batch)
    }
    /// Encodes one command of a submission into `batch`. Counts a draw or dispatch retained
    /// when it is encoded ([`diag`]).
    fn encode(&mut self, cmd: Command, batch: &mut Batch) -> Result<()> {
        match cmd {
            Command::TextureCopy { src, dst, to, area } => {
                self.copy_texture(src, dst, to, area, batch)?
            }
            Command::WholeCopy { src, dst } => self.copy_whole(src, dst, batch)?,
            Command::Wait(_) | Command::FenceWait(..) => bail!("memory wait was not split"),
            Command::FenceWrite {
                fence,
                at,
                value,
                bytes,
            } => {
                // After what came before it in the submission: that is sealed now, and the
                // value lands when it has run.
                self.seal(std::mem::take(batch))?;
                self.pending.back_mut().context("missing sealed batch")?.fence =
                    Some(FenceUpdate::Write(fence, at, value, bytes));
            }
            Command::WriteWord { at, value, bytes } => {
                let dst = self.buffer(at, bytes, true, batch)?;
                let upload = self.host.staging(bytes)?;
                self.host.write(&upload, &value.now().to_le_bytes()[..bytes])?;
                self.host.copy(&upload, &dst, bytes)?;
            }
            Command::CopyAddress { dest, src, bytes } => {
                let a = self.buffer(src, bytes, false, batch)?;
                let b = self.buffer(dest, bytes, true, batch)?;
                self.host.copy(&a, &b, bytes)?;
            }
            Command::Discard(r) => {
                let captured = self
                    .capture
                    .as_ref()
                    .context("discard outside submission")?
                    .image_memory(&r)?;
                let key = ImageKey::new(&r, captured.key()?)?;
                self.images.remove(&key);
                batch.targets.remove(&key);
            }
            Command::Barrier => {
                self.host.marker()?;
            }
            Command::Draw(s, indexed, first, count) => {
                if self.draw(&s, indexed, IndexedArgs::Direct { first, count }, batch)? {
                    diag::retained(Work::Draw);
                }
            }
            Command::Dispatch(s, groups) => {
                if self.dispatch(&s, groups, None, batch)? {
                    diag::retained(Work::Dispatch);
                }
            }
            Command::Clear(t, rgba, rects) => {
                let im = self.target(&t, batch)?;
                let extent = im.extent();
                if rects.is_empty() {
                    self.host.clear_color(
                        &im,
                        vk::Rect2D::default().extent(vk::Extent2D {
                            width: extent.width,
                            height: extent.height,
                        }),
                        rgba,
                    )?;
                } else {
                    for [x, y, r, b] in rects {
                        ensure!(r >= x && b >= y, "invalid clear rectangle");
                        self.host.clear_color(
                            &im,
                            vk::Rect2D {
                                offset: vk::Offset2D { x, y },
                                extent: vk::Extent2D {
                                    width: (r - x) as u32,
                                    height: (b - y) as u32,
                                },
                            },
                            rgba,
                        )?;
                    }
                }
            }
            Command::ClearDepth(t, flags, z, stencil, rects) => {
                let image = self.target(&t, batch)?;
                self.host.clear_depth(&image, flags, z, stencil, &rects)?;
            }
            Command::Indirect {
                state,
                kind,
                stride,
                max,
                arguments,
                offset,
                counter,
            } => {
                let b = self.buffer(
                    arguments.address + offset,
                    capture::indirect_size(kind, stride, max),
                    false,
                    batch,
                )?;
                let count = if let Some((c, at)) = counter {
                    let count = self.buffer(c.address + at, 4, false, batch)?;
                    let bytes = self.host.read_range(&count, 0, 4)?;
                    u32::from_le_bytes(bytes.try_into().unwrap()).min(max)
                } else {
                    max
                };
                // Retained unless one of its draws or dispatches was left out.
                let mut kept = true;
                for i in 0..count {
                    let off = u64::from(i) * u64::from(stride);
                    kept &= if kind == 2 {
                        self.dispatch(&state, [0; 3], Some((&b, off)), batch)?
                    } else {
                        self.draw(
                            &state,
                            kind == 1,
                            IndexedArgs::Indirect {
                                arguments: &b,
                                offset: off,
                            },
                            batch,
                        )?
                    };
                }
                if kept {
                    diag::retained(if kind == 2 { Work::Dispatch } else { Work::Draw });
                }
            }
            Command::Copy {
                dest,
                src,
                dst_offset,
                src_offset,
                bytes,
            } => {
                ensure!(
                    src.texture.is_none()
                        && dest.texture.is_none()
                        && src_offset.checked_add(bytes).is_some_and(|e| e <= src.size)
                        && dst_offset
                            .checked_add(bytes)
                            .is_some_and(|e| e <= dest.size),
                    "copy-buffer-range"
                );
                let a = self.buffer(src.address + src_offset, bytes, false, batch)?;
                let b = self.buffer(dest.address + dst_offset, bytes, true, batch)?;
                self.host.copy(&a, &b, bytes)?;
            }
            Command::Resolve {
                dest,
                src,
                format,
                src_sub,
                dst_sub,
            } => {
                let a = self.texture(&src)?.0.subresource(src_sub)?;
                let b = self.write_image(&dest, batch)?.subresource(dst_sub)?;
                ensure!(
                    victory_vulkan::formats::format(format) == Some(a.format()),
                    "resolve-format"
                );
                self.host.resolve_color(&a, &b)?;
            }
        }
        Ok(())
    }
    fn seal(&mut self, batch: Batch) -> Result<()> {
        let mut pub_data = vec![];
        for (_, bound) in batch.writes {
            let buf = &bound.buf;
            let out = self.host.staging(buf.size())?;
            self.host.copy(buf, &out, buf.size())?;
            bound.in_flight.set(bound.in_flight.get() + 1);
            pub_data.push(Publish::Buffer(bound, out));
        }
        for (key, (backing, image, desc, tiled)) in batch.targets {
            let layout = victory_vulkan::tiling::TitleLayout::new(&desc, key.xor_base)?;
            let tex = &layout.texture;
            let mut planes = vec![];
            for (i, p) in tex.planes.iter().enumerate() {
                let aspect = if p.stencil {
                    vk::ImageAspectFlags::STENCIL
                } else if tex.planes.len() > 1
                    || victory_vulkan::formats::aspect_mask(image.format())
                        .contains(vk::ImageAspectFlags::DEPTH)
                {
                    vk::ImageAspectFlags::DEPTH
                } else {
                    vk::ImageAspectFlags::COLOR
                };
                for layer in 0..image.range().layer_count {
                    for mip in 0..image.range().level_count {
                        planes.push((
                            i,
                            layer,
                            mip,
                            self.host.download_plane(&image, mip, layer, aspect)?,
                        ));
                    }
                }
            }
            pub_data.push(Publish::Image {
                key,
                backing,
                tiled,
                layout: Box::new(layout),
                planes,
            });
        }
        let serial = self.host.marker()?;
        self.pending.push_back(Pending {
            serial,
            writes: batch.written,
            pub_data,
            fence: None,
        });
        Ok(())
    }
    fn draw(
        &mut self,
        s: &State,
        indexed: bool,
        args: IndexedArgs<'_>,
        batch: &mut Batch,
    ) -> Result<bool> {
        let plan = s.plan.as_ref().context("draw-without-pipeline")?;
        let id = Arc::as_ptr(plan) as usize;
        // Its pipeline could not be made (`queues::compiled`): left out, counted.
        let Some((_, pipeline)) = self.raster.get(&id) else {
            crate::vulkan::refused("execute/graphics-pipeline-unavailable");
            return Ok(false);
        };
        let pipeline = pipeline.clone();
        let Plan::Graphics {
            vertex,
            pixel,
            vertex_reads,
            pixel_reads,
            ..
        } = plan.as_ref()
        else {
            bail!("compute-pso-on-draw")
        };
        let vs = self.stage_bind(s, vertex, vertex_reads, false, batch)?;
        let ps = self.stage_bind(s, pixel, pixel_reads, false, batch)?;
        ensure!(vs.compatible(&ps), "unaligned-cross-stage-alias");
        let vroot = vs.roots(&s.gfx)?;
        let proot = ps.roots(&s.gfx)?;
        let vertex_args = victory_vulkan::StageArgs {
            roots: &vroot,
            heaps: vs.heaps(),
        };
        let pixel_args = victory_vulkan::StageArgs {
            roots: &proot,
            heaps: ps.heaps(),
        };
        let mut vb = vec![];
        for (slot, v) in &s.streams {
            vb.push((*slot, *v, self.buffer(v.at, v.size, false, batch)?));
        }
        let streams = vb
            .iter()
            .map(|(slot, v, buf)| VertexStream {
                buffer: buf,
                slot: *slot,
                stride: v.stride,
                size: v.size as u64,
                offset: 0,
            })
            .collect::<Vec<_>>();
        let ib = if indexed {
            let i = s.index.context("missing-index-buffer")?;
            Some((self.buffer(i.at, i.size, false, batch)?, i.stride))
        } else {
            None
        };
        let images = s
            .targets
            .iter()
            .map(|t| self.target(t, batch))
            .collect::<Result<Vec<_>>>()?;
        let depth = s
            .depth
            .as_ref()
            .map(|t| self.target(t, batch))
            .transpose()?;
        let targets = images
            .iter()
            .map(|i| RenderTarget {
                image: i,
                resolve: None,
            })
            .collect::<Vec<_>>();
        unsafe {
            self.host.draw_bound_graphics(
                &pipeline,
                &targets,
                depth.as_ref(),
                &streams,
                ib.as_ref().map(|(b, f)| (b, 0, *f)),
                args,
                &s.dynamic,
                [Some(&vertex_args), Some(&pixel_args)],
            )?;
        }
        vs.finish(&mut self.host)?;
        ps.finish(&mut self.host)?;
        Ok(true)
    }
}

pub(crate) mod bind;

#[derive(Clone, Copy)]
pub enum Output {
    Offscreen(Option<(u32, u32)>),
    Wayland(victory_vulkan::WindowTarget),
}

/// The window backend serializes the lifetime of raw Wayland handles with
/// this call and detaches the output before the window or display is freed.
/// # Safety
/// A Wayland target must keep its display and surface alive until detach_output
/// returns. Its owner must serialize handle replacement with this call.
pub unsafe fn present_to(
    queue: u64,
    resource: usize,
    target: Output,
    overlay: Option<usize>,
    tokens: [u64; 2],
) -> Result<()> {
    let r = vulkan::get(resource)?;
    let overlay = overlay.map(vulkan::get).transpose()?;
    let (ack, done) = mpsc::sync_channel(1);
    call(move |e| {
        let mut captured = capture::Capture::default();
        captured.image(&r, false)?;
        if let Some(o) = &overlay {
            captured.image(o, false)?;
        }
        let parts = tokens
            .into_iter()
            .filter_map(|t| e.frame_parts.get(&t))
            .flatten()
            .cloned()
            .collect();
        e.enqueue(
            queue,
            queues::Op::Present(parts, r, overlay, captured, target, ack),
        )
    })?;
    done.recv()?
}
impl Engine {
    fn display_frame(
        &mut self,
        r: &Arc<Info>,
        overlay: Option<&Arc<Info>>,
        target: Output,
    ) -> Result<()> {
        ensure!(healthy(), "refused frame");
        let src = self.texture(r)?.0;
        let overlay = overlay.map(|o| self.texture(o).map(|v| v.0)).transpose()?;
        let source = src.extent();
        let (w, h) = match target {
            Output::Offscreen(size) => size.unwrap_or((source.width, source.height)),
            Output::Wayland(w) => (w.width, w.height),
        };
        if self.frame.as_ref().is_none_or(|im| {
            im.extent().width != w
                || im.extent().height != h
                || (overlay.is_some() && !self.compositing)
        }) {
            self.compositing = overlay.is_some();
            self.frame = Some(self.host.frame_image(w, h, self.compositing)?);
        }
        let frame = self.frame.as_ref().unwrap();
        if let Some(over) = overlay {
            self.host.compose_planes(&src, &over, frame)?;
        } else {
            self.host.compose_frame(&src, frame)?;
        }
        let rejected = self.host.unsupported_counts().values().sum::<u64>()
            + super::unsupported_counts().values().sum::<u64>();
        if let Some((width, height, bytes)) =
            crate::host::direct_panel(w, h, rejected, self.host.staged_fallbacks())
        {
            self.host.write_panel(frame, width, height, &bytes)?;
        }
        if let Output::Wayland(window) = target {
            if self.display.as_ref().is_none_or(|out| {
                out.target().surface != window.surface || out.target().display != window.display
            }) {
                self.display = None;
                let mut output = unsafe { self.host.wayland_output(window)? };
                if VERIFY_WSI.load(std::sync::atomic::Ordering::Relaxed) {
                    output.verify_copies();
                }
                self.display = Some(output);
            }
            self.display
                .as_mut()
                .unwrap()
                .present(&mut self.host, frame, window)?;
        } else {
            self.display = None;
        }
        self.frames += 1;
        diag::presented();
        Ok(())
    }
}
pub fn detach_output() -> Result<()> {
    call(|e| {
        e.display = None;
        Ok(())
    })
}
pub fn presented_frame() -> Result<(u64, u64, Vec<u8>)> {
    call(|e| {
        let frame = e.frame.as_ref().context("no composed frame")?;
        Ok((
            e.frames,
            e.display.as_ref().map_or(0, |o| o.recreations()),
            e.host.read_color(frame)?,
        ))
    })
}

pub(crate) fn prepare(plan: Arc<Plan>) -> Result<()> {
    call(move |e| {
        e.harvest(false)?;
        e.raster.retain(|_, (w, _)| w.strong_count() > 0);
        e.compute.retain(|_, (w, _)| w.strong_count() > 0);
        let weak = Arc::downgrade(&plan);
        let id = Arc::as_ptr(&plan) as usize;
        match &*plan {
            Plan::Graphics { .. } => {
                let job = plan.raster_job(&mut e.host)?;
                e.raster_jobs.insert(id, (weak, job));
            }
            Plan::Compute {
                shader, reads, raw, ..
            } => {
                let (_, [views, samplers]) = bind::table_layout(reads)?;
                let views = views
                    .max(1)
                    .checked_add(address::additional(raw)?)
                    .context("raw view limit")?;
                let job = e.host.prepare_compute(shader.clone(), views, samplers)?;
                e.compute_jobs.insert(id, (weak, job));
            }
        }
        Ok(())
    })
}

pub fn descriptor_metrics() -> Result<(u64, u64, u64)> {
    call(|e| {
        Ok((
            e.mirror.reads,
            e.mirror.decoded,
            e.host.descriptor_snapshots(),
        ))
    })
}

mod capture;
mod queues;
pub(crate) use queues::{notify, signal, submit, wait, wait_cpu};

mod transfers;

/// Called after the physical pool unlocks. In-flight submissions still hold
/// their memory even when it leaves all caches.
pub fn evict_retired_pages() {
    if let Some(Ok(send)) = CHANNEL.get() {
        let _ = send.send(Box::new(|e| {
            e.trim_retired();
            if let Err(err) = e.host.collect() {
                super::poison_error("retire", &err);
            }
        }));
    }
}

pub fn format_support(dxgi: u32) -> Result<victory_vulkan::FormatSupport> {
    call(move |e| Ok(e.host.format_support(dxgi)))
}

static VERIFY_WSI: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn verify_wayland_copies() {
    VERIFY_WSI.store(true, std::sync::atomic::Ordering::Relaxed);
}
pub fn wayland_pixels() -> Result<Option<Vec<u8>>> {
    call(|e| {
        Ok(e.display
            .as_ref()
            .and_then(|w| w.last_copy())
            .map(<[u8]>::to_vec))
    })
}

#[cfg(feature = "compiler-probe")]
pub fn hold_compiler() -> Result<mpsc::Sender<()>> {
    call(|e| e.host.hold_compiler())
}

pub(super) fn abort_submissions() {
    queues::wake_failed_waiters();
    if let Some(Ok(send)) = CHANNEL.get() {
        let _ = send.send(Box::new(|e| e.queues.clear()));
    }
}

pub fn module_cache_stats() -> Result<(u64, u64)> {
    call(|e| Ok(e.host.module_cache_stats()))
}

#[cfg(feature = "compiler-probe")]
pub use queues::pending_presents;

mod address;

pub fn image_metrics() -> Result<(u64, u64)> {
    call(|e| Ok((e.image_reads, e.within_submit_reuses)))
}

pub fn capabilities() -> Result<victory_vulkan::Capabilities> {
    call(|e| Ok(e.host.capabilities().clone()))
}
