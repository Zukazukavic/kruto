//! Resolve mutable guest mappings and table records while ExecuteCommandLists
//! still owns the call. A queue wait can delay execution on the physical queue.
use super::*;
use crate::pipeline::vulkan::TableRead;

#[derive(Clone)]
pub(super) enum Memory {
    File(Backing),
    Private {
        range: Arc<dyn PrivateBacking>,
        initial: Arc<[u8]>,
        base: usize,
    },
    Cpu(Arc<[u8]>),
}
impl Memory {
    pub(super) fn at_resource(r: &Info) -> Result<Self> {
        Capture::memory(r.address, r.size)
    }
    pub(super) fn read(&self) -> Result<Vec<u8>> {
        match self {
            Self::File(b) => {
                let mut data = vec![0; b.size()?];
                b.read(&mut data)?;
                Ok(data)
            }
            Self::Private { range, initial, .. } => {
                Ok(range.read()?.unwrap_or_else(|| initial.to_vec()))
            }
            Self::Cpu(bytes) => Ok(bytes.to_vec()),
        }
    }
    pub(super) fn key(&self) -> Result<Option<Key>> {
        Ok(match self {
            Self::File(b) => Some(super::key(b)?),
            Self::Private {
                range,
                initial,
                base,
            } => Some(Key {
                dev: u64::from(range.owned()),
                ino: range.id(),
                private: true,
                runs: vec![(*base as u64, initial.len())],
            }),
            Self::Cpu(_) => None,
        })
    }
    pub(super) fn write_changes(&self, before: &[u8], after: &[u8]) -> Result<bool> {
        match self {
            Self::File(b) => {
                b.write_changes(before, after)?;
                Ok(true)
            }
            Self::Private { range, .. } => range.merge(before, after),
            Self::Cpu(_) => bail!("unleased-output-address"),
        }
    }
    fn private(at: usize, len: usize) -> Result<Option<Self>> {
        let external = PRIVATE
            .get()
            .map(|track| track(at, len))
            .transpose()?
            .flatten();
        if let Some(range) = external.or_else(|| vulkan::owned_range(at, len)) {
            let initial = range
                .read()?
                .context("private allocation replaced during capture")?
                .into();
            return Ok(Some(Self::Private {
                range,
                initial,
                base: at,
            }));
        }
        Ok(None)
    }
}
#[derive(Default)]
pub(super) struct Capture {
    pub(super) loaded: std::collections::HashSet<ImageKey>,
    pub(super) access: Vec<Vec<(Representation, bool)>>,
    current: Vec<(Representation, bool)>,
    buffers: HashMap<(usize, usize), (Memory, usize)>,
    textures: HashMap<u64, Memory>,
    pub records: HashMap<u64, Arc<View>>,
    pub objects: HashMap<usize, Arc<Info>>,
    pub placed_images: HashMap<(usize, [u32; 14]), Arc<Info>>,
    pub roots: HashMap<(usize, bool), usize>,
}
impl Capture {
    pub(super) fn memory(at: usize, len: usize) -> Result<Memory> {
        if let Some(b) = pin(at, len)? {
            Ok(Memory::File(b))
        } else {
            if let Some(m) = Memory::private(at, len)? {
                return Ok(m);
            }
            Ok(Memory::Cpu(snapshot(at, len)?.into()))
        }
    }
    fn buffer(&mut self, at: usize, len: usize, write: bool) -> Result<()> {
        self.capture_buffer(at, len)?;
        if let Some(key) = self.buffers[&(at, len)].0.key()? {
            self.current.push((Representation::Buffer(key), write));
        }
        Ok(())
    }
    fn capture_buffer(&mut self, at: usize, len: usize) -> Result<()> {
        if self.buffers.contains_key(&(at, len)) {
            return Ok(());
        }
        ensure!(len != 0, "empty buffer");
        const PAGE: usize = 65536;
        let base = at & !(PAGE - 1);
        let offset = at - base;
        let aligned = offset
            .checked_add(len)
            .and_then(|n| n.checked_next_multiple_of(PAGE))
            .context("buffer too large")?;
        let memory = if let Some((m, 0)) = self.buffers.get(&(base, aligned)) {
            Some(m.clone())
        } else if let Some(b) = pin(base, aligned)? {
            Some(Memory::File(b))
        } else {
            Memory::private(base, aligned)?
        };
        let entry = if let Some(m) = memory {
            self.buffers
                .entry((base, aligned))
                .or_insert_with(|| (m.clone(), 0));
            (m, offset)
        } else {
            (Self::memory(at, len)?, 0)
        };
        self.buffers.insert((at, len), entry);
        Ok(())
    }
    /// Whether the whole 64 KiB page at `page` was captured for raw addresses
    /// ([`Capture::stage`]).
    pub(super) fn has_page(&self, page: usize) -> bool {
        self.buffers.contains_key(&(page, 65536))
    }
    pub(super) fn buffer_memory(&self, at: usize, len: usize) -> Result<(Memory, usize)> {
        self.buffers
            .get(&(at, len))
            .cloned()
            .context("buffer was not captured")
    }
    pub(super) fn image_memory(&self, r: &Info) -> Result<Memory> {
        self.textures
            .get(&r.id)
            .cloned()
            .context("image was not captured")
    }
    pub(super) fn image(&mut self, r: &Info, write: bool) -> Result<()> {
        if let std::collections::hash_map::Entry::Vacant(v) = self.textures.entry(r.id) {
            v.insert(Memory::at_resource(r)?);
        }
        self.current.push((
            Representation::Image(ImageKey::new(r, self.textures[&r.id].key()?)?),
            write,
        ));
        Ok(())
    }

    fn descriptor(&mut self, v: &View, kind: ResourceType) -> Result<()> {
        match v {
            // A null constant buffer view, or one of no bytes, reads no title memory (bind.rs,
            // `null_constants`).
            View::Constant(_, 0) if kind == ResourceType::Cbv => Ok(()),
            View::Constant(at, len) if kind == ResourceType::Cbv => {
                self.buffer(*at as usize, *len as usize, false)
            }
            View::Shader(p, d) | View::Unordered(p, 0, d) => {
                let r = vulkan::get(*p)?;
                self.objects.insert(*p, r.clone());
                if r.texture.is_some() {
                    self.image(&r, kind == ResourceType::Uav)
                } else {
                    let (off, len) = buffer_range(r.size, *d, kind == ResourceType::Uav)?;
                    self.buffer(r.address + off, len, kind == ResourceType::Uav)
                }
            }
            View::Placed(u, rd, vd) if rd[0] != 1 => {
                ensure!(!u && kind == ResourceType::Srv, "placed-storage-image");
                let at = (u64::from(vd[10]) | u64::from(vd[11]) << 32) as usize;
                let r = match self.placed_images.get(&(at, *rd)) {
                    Some(r) => r.clone(),
                    None => {
                        let r = vulkan::placed_description(rd, at)?;
                        self.placed_images.insert((at, *rd), r.clone());
                        r
                    }
                };
                self.image(&r, false)
            }
            View::Placed(u, rd, vd) => {
                let (at, len) = placed_view(*u, rd, vd)?;
                self.buffer(at, len, kind == ResourceType::Uav)
            }
            View::Sampler(_) | View::ConsoleSampler(_) => Ok(()),
            _ => bail!("unsupported-descriptor-or-counter"),
        }
    }
    fn stage(
        &mut self,
        s: &State,
        reads: &[TableRead],
        shader: &victory_shader::emit::HostShader,
        e: &mut Engine,
    ) -> Result<()> {
        let args = if shader.stage == victory_shader::HwStage::Cs {
            &s.cs
        } else {
            &s.gfx
        };
        if shader.stage == victory_shader::HwStage::Cs
            && let Some(Plan::Compute { raw, .. }) = s.plan.as_deref()
        {
            for op in raw.iter() {
                // A conditional access may name no page, or one that is not leased: it binds
                // none (`Access::needed`; the directory leaves it out the same way).
                let Some(page) = op.needed(args)? else { continue };
                if !self.buffers.contains_key(&(page, 65536)) {
                    let mem = if let Some(f) = pin(page, 65536)? {
                        Memory::File(f)
                    } else if let Some(m) = Memory::private(page, 65536)? {
                        m
                    } else if op.conditional {
                        continue;
                    } else {
                        bail!("unleased-raw-address")
                    };
                    self.buffers.insert((page, 65536), (mem, 0));
                }
                self.buffer(page, 65536, op.write)?;
            }
        }
        for (&slot, cbv, write) in shader
            .root_srvs
            .iter()
            .map(|s| (s, false, false))
            .chain(shader.root_cbvs.iter().map(|s| (s, true, false)))
            .chain(shader.root_uavs.iter().map(|s| (s, false, true)))
        {
            if super::address::system_slot(shader, slot) {
                continue;
            }
            let Some(Arg::Address(at)) = args.get(&slot) else {
                bail!("missing-root-srv")
            };
            let (r, off) = vulkan::buffer_at(*at)?;
            let len = if cbv {
                (r.size - off).min(e.host.uniform_limit()).min(65536)
            } else {
                r.size - off
            };
            self.roots.insert((*at, cbv), len);
            self.buffer(*at, len, write)?;
        }
        for r in reads {
            let sampler = r.kind == ResourceType::Sampler;
            let Some(Arg::Table(table)) = args.get(&r.slot) else {
                bail!("missing-descriptor-table");
            };
            let handle = s.heaps[usize::from(sampler)]
                .context("missing-descriptor-heap")?
                .handle(*table, r.byte_offset(args)?)?;
            let v = match self.records.get(&handle) {
                Some(v) => v.clone(),
                None => {
                    let v = e.mirror.get(handle, e.epoch)?;
                    self.records.insert(handle, v.clone());
                    v
                }
            };
            self.descriptor(&v, r.kind)?;
        }
        Ok(())
    }
    /// Captures what `cmds` read and write while ExecuteCommandLists owns the call. A draw,
    /// dispatch or indirect execution whose capture fails (a binding or view this host does not
    /// take, memory it cannot read, a root signature that does not match its pipeline) is left
    /// out of `cmds` and counted by its reason (`execute/<reason>`), and the submission goes on:
    /// the capture only reads, so nothing was changed for it. (The first such command failed
    /// the submission and poisoned the queue.) Any other command's failure fails the
    /// submission, as before.
    pub(super) fn freeze(e: &mut Engine, cmds: &mut Vec<Command>) -> Result<Self> {
        let mut c = Self::default();
        let mut transient = Vec::new();
        let mut kept = Vec::with_capacity(cmds.len());
        for cmd in std::mem::take(cmds) {
            let _site = cmd.scope();
            match Self::command(&mut c, e, &cmd, &mut transient) {
                Ok(()) => {
                    c.access.push(std::mem::take(&mut c.current));
                    kept.push(cmd);
                }
                Err(err)
                    if matches!(
                        cmd,
                        Command::Draw(..) | Command::Dispatch(..) | Command::Indirect { .. }
                    ) =>
                {
                    c.current.clear();
                    crate::vulkan::report_error("execute", &err);
                }
                Err(err) => {
                    crate::vulkan::diag::failed_here(&err);
                    return Err(err);
                }
            }
        }
        ensure!(transient.is_empty(), "multisample-write-needs-discard");
        *cmds = kept;
        Ok(c)
    }
    /// [`Capture::freeze`] for one command; what it reads and writes is left in `c.current`.
    fn command(
        c: &mut Self,
        e: &mut Engine,
        cmd: &Command,
        transient: &mut Vec<Representation>,
    ) -> Result<()> {
        {
            match cmd {
                Command::Draw(s, ..) => s
                    .plan
                    .as_ref()
                    .context("draw without PSO")?
                    .root_check(s.layouts[0].as_deref())?,
                Command::Dispatch(s, _) => s
                    .plan
                    .as_ref()
                    .context("dispatch without PSO")?
                    .root_check(s.layouts[1].as_deref())?,
                Command::Indirect { state, kind, .. } => state
                    .plan
                    .as_ref()
                    .context("indirect without PSO")?
                    .root_check(state.layouts[usize::from(*kind == 2)].as_deref())?,
                _ => {}
            }
            if let Command::Draw(s, ..)
            | Command::Indirect {
                state: s,
                kind: 0 | 1,
                ..
            } = cmd
            {
                let Some(Plan::Graphics {
                    vertex,
                    pixel,
                    vertex_reads,
                    pixel_reads,
                    ..
                }) = s.plan.as_deref()
                else {
                    bail!("draw-without-graphics-pso")
                };
                c.stage(s, vertex_reads, vertex, e)?;
                c.stage(s, pixel_reads, pixel, e)?;
            }
            match cmd {
                Command::Wait(_) | Command::FenceWait(..) => bail!("memory wait was not split"),
                // A fence's value is not title memory: nothing to capture.
                Command::FenceWrite { .. } => {}
                Command::WriteWord { at, bytes, .. } => c.buffer(*at, *bytes, true)?,
                Command::CopyAddress { dest, src, bytes } => {
                    c.buffer(*src, *bytes, false)?;
                    c.buffer(*dest, *bytes, true)?;
                }
                Command::Discard(r) => {
                    c.image(r, true)?;
                }
                Command::Barrier => {}
                Command::WholeCopy { src, dst } => {
                    c.image(src, false)?;
                    c.image(dst, true)?;
                }
                Command::TextureCopy { src, dst, .. } => {
                    for (l, w) in [(src, false), (dst, true)] {
                        match l {
                            Location::Sub(r, _) => c.image(r, w)?,
                            Location::Linear(r, f) => {
                                c.buffer(r.address + f.offset, f.span()?, w)?
                            }
                        }
                    }
                }
                Command::Copy {
                    dest,
                    src,
                    bytes,
                    dst_offset,
                    src_offset,
                } => {
                    ensure!(
                        src_offset
                            .checked_add(*bytes)
                            .is_some_and(|end| end <= src.size)
                            && dst_offset
                                .checked_add(*bytes)
                                .is_some_and(|end| end <= dest.size),
                        "copy exceeds resource"
                    );
                    c.buffer(src.address + src_offset, *bytes, false)?;
                    c.buffer(dest.address + dst_offset, *bytes, true)?;
                }
                Command::Resolve { dest, src, .. } => {
                    c.image(dest, true)?;
                    c.image(src, false)?;
                }
                Command::Clear(t, ..) | Command::ClearDepth(t, ..) => c.image(&t.res, true)?,
                Command::Draw(s, indexed, ..) => {
                    for stream in s.streams.values() {
                        c.buffer(stream.at, stream.size, false)?;
                    }
                    if *indexed {
                        let i = s.index.context("missing index buffer")?;
                        c.buffer(i.at, i.size, false)?;
                    }
                    for t in s.targets.iter().chain(&s.depth) {
                        c.image(&t.res, true)?;
                    }
                }
                Command::Indirect {
                    state: s,
                    kind,
                    stride,
                    max,
                    arguments,
                    offset,
                    counter,
                } => {
                    c.buffer(
                        arguments.address + offset,
                        indirect_size(*kind, *stride, *max),
                        false,
                    )?;
                    if let Some((r, at)) = counter {
                        c.buffer(r.address + at, 4, false)?;
                    }
                    if *kind == 2 {
                        let Some(Plan::Compute { shader, reads, .. }) = s.plan.as_deref() else {
                            bail!("indirect-dispatch-without-pso");
                        };
                        c.stage(s, reads, shader, e)?;
                    } else {
                        for stream in s.streams.values() {
                            c.buffer(stream.at, stream.size, false)?;
                        }
                        if *kind == 1 {
                            let i = s.index.context("missing-index-buffer")?;
                            c.buffer(i.at, i.size, false)?;
                        }
                        for t in s.targets.iter().chain(&s.depth) {
                            c.image(&t.res, true)?;
                        }
                    }
                }
                Command::Dispatch(s, _) => {
                    let Some(Plan::Compute { shader, reads, .. }) = s.plan.as_deref() else {
                        bail!("dispatch-without-compute-pso");
                    };
                    c.stage(s, reads, shader, e)?;
                }
            }
            for (i, (r, w)) in c.current.iter().enumerate() {
                ensure!(
                    !c.current[i + 1..]
                        .iter()
                        .any(|(other, dst)| (*w || *dst) && r.conflicts(other)),
                    "simultaneous overlapping writable representations"
                );
            }
            verify_transient(cmd, &c.current, transient)?;
        }
        Ok(())
    }
}
pub(super) fn buffer_range(
    size: usize,
    desc: Option<[u32; 10]>,
    uav: bool,
) -> Result<(usize, usize)> {
    let Some(d) = desc else { return Ok((0, size)) };
    ensure!(d[1] == 1, "non-buffer-dimension");
    let i = if uav { 2 } else { 4 };
    ensure!(d[i + 3] == 0 && d[8] & 1 != 0, "non-raw-buffer-view");
    let first = u64::from(d[i]) | u64::from(d[i + 1]) << 32;
    let off = usize::try_from(first.checked_mul(4).context("buffer offset overflow")?)?;
    let len = d[i + 2] as usize * 4;
    ensure!(
        off.checked_add(len).is_some_and(|n| n <= size),
        "buffer-view-range"
    );
    Ok((off, len))
}
pub(super) fn placed_view(
    uav: bool,
    resource: &[u32; 14],
    desc: &[u32; 16],
) -> Result<(usize, usize)> {
    ensure!(resource[0] == 1, "placed-image-descriptor");
    let size = u64::from(resource[4]) | u64::from(resource[5]) << 32;
    let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let d = desc[..10].try_into()?;
    let (off, len) = buffer_range(size as usize, Some(d), uav)?;
    Ok((
        usize::try_from(at)?
            .checked_add(off)
            .context("address overflow")?,
        len,
    ))
}

pub(super) fn indirect_size(kind: u32, stride: u32, max: u32) -> usize {
    (max.saturating_sub(1) as usize) * stride as usize
        + match kind {
            0 => 16,
            1 => 20,
            _ => 12,
        }
}

// Without sample-aware console byte equations an unresolved placed surface
// may only live between a full initialization and an explicit discard. Prove
// this for the whole submission before its first command reaches the GPU.
fn verify_transient(
    cmd: &Command,
    access: &[(Representation, bool)],
    live: &mut Vec<Representation>,
) -> Result<()> {
    for (rep, write) in access {
        ensure!(
            !live.iter().any(|r| r.conflicts(rep)),
            "unresolved-multisample-alias"
        );
        let Representation::Image(image) = rep else {
            continue;
        };
        if image.shape[6] == 1 {
            continue;
        }
        ensure!(
            image.backing.is_some() && image.shape[3] == 1 && image.shape[4] == 1,
            "multisample-placed-shape"
        );
        match cmd {
            Command::Discard(_) => live.retain(|r| r != rep),
            Command::Clear(t, _, rects) if rects.is_empty() && t.view.is_none() => {
                if !live.contains(rep) {
                    live.push(rep.clone());
                }
            }
            Command::ClearDepth(t, flags, _, _, rects)
                if rects.is_empty()
                    && t.view.is_none()
                    && *flags
                        == (if matches!(image.shape[5], 20 | 45) {
                            3
                        } else {
                            1
                        }) =>
            {
                if !live.contains(rep) {
                    live.push(rep.clone());
                }
            }
            Command::Draw(..) | Command::Indirect { kind: 0 | 1, .. } if *write => {
                ensure!(live.contains(rep), "multisample-load-needs-clear")
            }
            Command::Resolve { .. } if !*write => {
                ensure!(live.contains(rep), "multisample-load-needs-clear")
            }
            _ => bail!("unresolved-multisample-access"),
        }
    }
    Ok(())
}
