//! Resolve a bounded table range through VIctory's descriptor registry.
//! The shader analysis has proved each referenced heap offset constant.
use super::*;

use victory_vulkan::Sampler;

/// The largest constant buffer view (4096 vectors of 16 bytes): a null view's zeros cover
/// any read a bound view could make.
const NULL_CONSTANT_BYTES: usize = 65536;

enum Binding {
    Buffer(Buffer),
    Image(Image),
    Sampler(Sampler),
}
impl Engine {
    fn sampler(&mut self, words: [u32; 27]) -> Result<Sampler> {
        if let Some((last, s)) = self.samplers.get_mut(&words) {
            *last = self.epoch;
            return Ok(s.clone());
        }
        let s = self.host.sampler(&words)?;
        self.samplers.insert(words, (self.epoch, s.clone()));
        Ok(s)
    }
    /// What a null constant buffer view reads: zeros. D3D12's `CreateConstantBufferView`
    /// without a description makes one, and the descriptor registry records it as
    /// `View::Constant(0, 0)` (descriptor.rs, `create_cbv`). A view of no bytes at any address
    /// reads the same: there is nothing of title memory to capture for it.
    fn null_constants(&mut self) -> Result<Buffer> {
        if let Some(b) = &self.null_constants {
            return Ok(b.clone());
        }
        let b = self.host.staging(NULL_CONSTANT_BYTES)?;
        self.host.write(&b, &vec![0; NULL_CONSTANT_BYTES])?;
        self.null_constants = Some(b.clone());
        Ok(b)
    }
    fn view_binding(&mut self, v: View, kind: ResourceType, batch: &mut Batch) -> Result<Binding> {
        let (res, d, uav) = match v {
            View::Constant(_, 0) if kind == ResourceType::Cbv => {
                return Ok(Binding::Buffer(self.null_constants()?));
            }
            View::Constant(at, n) if kind == ResourceType::Cbv => {
                return Ok(Binding::Buffer(self.buffer(
                    at as usize,
                    n as usize,
                    false,
                    batch,
                )?));
            }
            View::Shader(p, d) if kind == ResourceType::Srv => (
                self.capture
                    .as_ref()
                    .and_then(|c| c.objects.get(&p))
                    .cloned()
                    .context("missing captured resource")?,
                d,
                false,
            ),
            View::Unordered(p, 0, d) if kind == ResourceType::Uav => (
                self.capture
                    .as_ref()
                    .and_then(|c| c.objects.get(&p))
                    .cloned()
                    .context("missing captured resource")?,
                d,
                true,
            ),
            View::ConsoleSampler(w) if kind == ResourceType::Sampler => {
                return Ok(Binding::Sampler(self.sampler(w)?));
            }
            View::Sampler(w) if kind == ResourceType::Sampler => {
                return Ok(Binding::Sampler(self.host.standard_sampler(&w)?));
            }
            View::Placed(false, r, v) if r[0] != 1 && kind == ResourceType::Srv => {
                let at = (u64::from(v[10]) | u64::from(v[11]) << 32) as usize;
                let im = self
                    .capture
                    .as_ref()
                    .and_then(|c| c.placed_images.get(&(at, r)))
                    .cloned()
                    .context("missing placed image")?;
                (im, Some(v[..10].try_into().unwrap()), false)
            }
            View::Placed(writable, resource, desc)
                if (writable && kind == ResourceType::Uav)
                    || (!writable && kind == ResourceType::Srv) =>
            {
                let (at, len) = capture::placed_view(writable, &resource, &desc)?;
                return Ok(Binding::Buffer(self.buffer(at, len, writable, batch)?));
            }
            _ => bail!("descriptor-kind-or-counter"),
        };
        if let Some(tex) = res.texture {
            ensure!(!uav, "storage-image-binding");
            let image = self.texture(&res)?.0;
            if let Some(v) = d {
                let (kind, mip, count, layer, layers, plane, clamp) = match v[1] {
                    2 => (vk::ImageViewType::TYPE_1D, v[4], v[5], 0, 1, 0, v[6]),
                    3 => (
                        vk::ImageViewType::TYPE_1D_ARRAY,
                        v[4],
                        v[5],
                        v[6],
                        v[7],
                        0,
                        v[8],
                    ),
                    4 => (vk::ImageViewType::TYPE_2D, v[4], v[5], 0, 1, v[6], v[7]),
                    5 => (
                        vk::ImageViewType::TYPE_2D_ARRAY,
                        v[4],
                        v[5],
                        v[6],
                        v[7],
                        v[8],
                        v[9],
                    ),
                    8 => (vk::ImageViewType::TYPE_3D, v[4], v[5], 0, 1, 0, v[6]),
                    9 => (vk::ImageViewType::CUBE, v[4], v[5], 0, 6, 0, v[6]),
                    10 => (
                        vk::ImageViewType::CUBE_ARRAY,
                        v[4],
                        v[5],
                        v[6],
                        v[7].checked_mul(6).context("cube view size")?,
                        0,
                        v[8],
                    ),
                    _ => bail!("image-srv-dimension"),
                };
                ensure!(clamp == 0 && plane <= 1, "image-lod-or-plane");
                let aspect = if plane == 1 {
                    vk::ImageAspectFlags::STENCIL
                } else if victory_vulkan::formats::aspect_mask(image.format())
                    .contains(vk::ImageAspectFlags::DEPTH)
                {
                    vk::ImageAspectFlags::DEPTH
                } else {
                    vk::ImageAspectFlags::COLOR
                };
                return Ok(Binding::Image(image.view_swizzled(
                    ViewRange {
                        format: if v[0] == 0 { tex.format } else { v[0] },
                        kind,
                        aspect,
                        first_mip: mip,
                        mips: if count == u32::MAX {
                            image
                                .range()
                                .level_count
                                .checked_sub(mip)
                                .context("mip range")?
                        } else {
                            count
                        },
                        first_layer: layer,
                        layers,
                    },
                    v[2],
                )?));
            }
            return Ok(Binding::Image(image));
        }
        let (off, len) = capture::buffer_range(res.size, d, uav)?;
        Ok(Binding::Buffer(self.buffer(
            res.address + off,
            len,
            uav,
            batch,
        )?))
    }
    pub(super) fn stage_bind(
        &mut self,
        s: &State,
        shader: &victory_shader::emit::HostShader,
        reads: &[crate::pipeline::vulkan::TableRead],
        compute: bool,
        batch: &mut Batch,
    ) -> Result<BoundStage> {
        let (bases, mut sizes) = table_layout(reads)?;
        if compute {
            sizes[0] = sizes[0].max(1);
        }
        let base = sizes[0];
        let raw = match (compute, s.plan.as_deref()) {
            (true, Some(Plan::Compute { raw, .. })) => raw.as_ref(),
            _ => &[],
        };
        sizes[0] = base
            .checked_add(super::address::additional(raw)?)
            .context("raw view limit")?;
        let args = if compute { &s.cs } else { &s.gfx };
        ensure!(
            sizes[0] <= self.host.max_storage_slots() && sizes[1] <= self.host.max_sampler_slots(),
            "descriptor-table-device-limit"
        );
        let mut windows = Vec::new();
        let mut bs = vec![None; sizes[0] as usize];
        let mut ims = vec![None; sizes[0] as usize];
        let mut samps = vec![None; sizes[1] as usize];
        for r in reads {
            let sampler = r.kind == ResourceType::Sampler;
            let Some(Arg::Table(table)) = args.get(&r.slot) else {
                bail!("missing-descriptor-table");
            };
            let heap = s.heaps[usize::from(sampler)].context("missing-descriptor-heap")?;
            let offset = r.byte_offset(args)?;
            let h = heap.handle(*table, offset)?;
            let v = self
                .capture
                .as_ref()
                .and_then(|c| c.records.get(&h))
                .cloned()
                .context("missing captured descriptor")?;
            let slot = (bases[&(sampler, r.slot)] + offset / heap.step) as usize;
            match self.view_binding((*v).clone(), r.kind, batch)? {
                Binding::Buffer(b) => {
                    bs[slot] = Some(aligned(
                        &mut self.host,
                        &mut windows,
                        b,
                        false,
                        r.kind == ResourceType::Uav,
                    )?)
                }
                Binding::Image(im) => ims[slot] = Some(im),
                Binding::Sampler(s) => samps[slot] = Some(s),
            }
        }
        let directory = self.directory(raw, args, base, &mut bs, batch)?;
        let mut rb = BTreeMap::new();
        for (slot, cbv, write) in shader
            .root_srvs
            .iter()
            .map(|s| (s, false, false))
            .chain(shader.root_cbvs.iter().map(|s| (s, true, false)))
            .chain(shader.root_uavs.iter().map(|s| (s, false, true)))
        {
            if super::address::system_slot(shader, *slot) {
                continue;
            }
            let Some(Arg::Address(at)) = args.get(slot) else {
                bail!("missing-root-srv");
            };
            let len = *self
                .capture
                .as_ref()
                .and_then(|c| c.roots.get(&(*at, cbv)))
                .context("missing captured root")?;
            let buf = self.buffer(*at, len, write, batch)?;
            rb.insert(
                *slot,
                aligned(&mut self.host, &mut windows, buf, cbv, write)?,
            );
        }
        // The shader can only reach the statically resolved slots above.
        // Vulkan requires every entry of these ordinary descriptor sets initialized.
        if self.scratch.is_none() {
            self.scratch = Some(self.host.staging(4)?);
        }
        let scratch = self.scratch.as_ref().unwrap().clone();
        let buffers = bs
            .into_iter()
            .map(|b| b.unwrap_or_else(|| scratch.clone()))
            .collect::<Vec<_>>();
        let complete = |v: Vec<Option<Image>>| {
            let first = v.iter().flatten().next().cloned();
            if let Some(f) = first {
                v.into_iter()
                    .map(|o| o.unwrap_or_else(|| f.clone()))
                    .collect()
            } else {
                Vec::new()
            }
        };
        let images = complete(ims);
        let first = samps.iter().flatten().next().cloned();
        let samplers = if let Some(f) = first {
            samps
                .into_iter()
                .map(|v| v.unwrap_or_else(|| f.clone()))
                .collect()
        } else {
            Vec::new()
        };
        Ok(BoundStage {
            directory,
            bases,
            rb,
            buffers,
            images,
            samplers,
            windows,
        })
    }
    pub(super) fn dispatch(
        &mut self,
        s: &State,
        groups: [u32; 3],
        indirect: Option<(&Buffer, u64)>,
        batch: &mut Batch,
    ) -> Result<bool> {
        let plan = s.plan.as_ref().context("dispatch-without-pipeline")?;
        let Plan::Compute { shader, reads, .. } = plan.as_ref() else {
            bail!("graphics-pso-on-dispatch");
        };
        let id = Arc::as_ptr(plan) as usize;
        // Its pipeline could not be made (`queues::compiled`): left out, counted.
        if !self.compute.contains_key(&id) {
            crate::vulkan::refused("execute/compute-pipeline-unavailable");
            return Ok(false);
        }
        let bound = self.stage_bind(s, shader, reads, true, batch)?;
        let roots = bound.roots(&s.cs)?;
        let pipeline = &self
            .compute
            .get(&id)
            .context("compute pipeline unavailable")?
            .1;
        let shape = indirect.map_or(
            victory_vulkan::DispatchSize::Groups(groups),
            |(buffer, offset)| victory_vulkan::DispatchSize::Indirect(buffer, offset),
        );
        unsafe {
            self.host
                .dispatch_size(pipeline, &roots, &bound.heaps(), shape)?;
        }
        if let Some(d) = &bound.directory {
            d.check(&mut self.host)?;
        }
        bound.finish(&mut self.host)?;
        Ok(true)
    }
}

pub(crate) fn table_layout(
    reads: &[crate::pipeline::vulkan::TableRead],
) -> Result<(BTreeMap<(bool, u8), u32>, [u32; 2])> {
    let mut spans = BTreeMap::<(bool, u8), u32>::new();
    for r in reads {
        let sampler = r.kind == ResourceType::Sampler;
        let stride = if sampler { 16 } else { 32 };
        ensure!(r.offset % stride == 0, "unaligned-descriptor-read");
        let size = r.end;
        let count = spans.entry((sampler, r.slot)).or_default();
        *count = (*count).max(size);
    }
    let mut sizes = [0; 2];
    let mut bases = BTreeMap::new();
    for ((sampler, slot), span) in spans {
        let n = &mut sizes[usize::from(sampler)];
        let base = *n;
        *n = u32::checked_add(*n, span).context("table overflow")?;
        bases.insert((sampler, slot), base);
    }

    Ok((bases, sizes))
}

pub(super) struct BoundStage {
    directory: Option<super::address::Directory>,
    windows: Vec<Window>,
    bases: BTreeMap<(bool, u8), u32>,
    rb: BTreeMap<u8, Buffer>,
    buffers: Vec<Buffer>,
    images: Vec<Image>,
    samplers: Vec<Sampler>,
}
impl BoundStage {
    pub(super) fn finish(&self, host: &mut Host) -> Result<()> {
        for w in &self.windows {
            if w.write && !w.original.same_range(&w.bound) {
                host.copy(&w.bound, &w.original, w.bound.size())?;
            }
        }
        Ok(())
    }
    pub(super) fn compatible(&self, other: &Self) -> bool {
        self.windows.iter().all(|w| {
            other.windows.iter().all(|v| {
                !w.original.overlaps(&v.original)
                    || (!w.write && !v.write)
                    || (w.original.same_range(&w.bound) && v.original.same_range(&v.bound))
            })
        })
    }

    pub(super) fn heaps(&self) -> Heaps<'_> {
        Heaps {
            buffers: &self.buffers,
            images: &self.images,
            samplers: &self.samplers,
        }
    }
    pub(super) fn roots<'a>(
        &'a self,
        args: &'a BTreeMap<u8, Arg>,
    ) -> Result<BTreeMap<u8, Root<'a>>> {
        let mut roots = BTreeMap::new();
        for (slot, arg) in args {
            match arg {
                Arg::Constants(c) => {
                    roots.insert(*slot, Root::Constants(c));
                }
                Arg::Table(_) => {
                    if let Some(&base) = self.bases.get(&(false, *slot)) {
                        ensure!(!self.bases.contains_key(&(true, *slot)), "mixed-heap-table");
                        roots.insert(*slot, Root::Table(base * 32));
                    } else if let Some(&base) = self.bases.get(&(true, *slot)) {
                        roots.insert(*slot, Root::SamplerTable(base * 16));
                    }
                }
                Arg::Address(_) => {
                    if let Some(b) = self.rb.get(slot) {
                        roots.insert(*slot, Root::Buffer(b));
                    }
                }
            }
        }
        if let Some(d) = &self.directory {
            d.bind(&mut roots);
        }
        Ok(roots)
    }
}

struct Window {
    original: Buffer,
    bound: Buffer,
    write: bool,
}
fn aligned(
    host: &mut Host,
    windows: &mut Vec<Window>,
    b: Buffer,
    cbv: bool,
    write: bool,
) -> Result<Buffer> {
    let alignment = if cbv {
        host.uniform_alignment()
    } else {
        host.storage_offset_alignment()
    };
    let needs = !b.offset().is_multiple_of(alignment);
    for w in windows.iter_mut() {
        if w.original.same_range(&b) && w.bound.offset().is_multiple_of(alignment) {
            w.write |= write;
            return Ok(w.bound.clone());
        }
        ensure!(
            !b.overlaps(&w.original)
                || (!write && !w.write)
                || (!needs && w.original.same_range(&w.bound)),
            "overlapping-unaligned-shader-views"
        );
    }
    let bound = if needs {
        let window = host.device_buffer(b.size())?;
        host.copy(&b, &window, b.size())?;
        window
    } else {
        b.clone()
    };
    windows.push(Window {
        original: b,
        bound: bound.clone(),
        write,
    });
    Ok(bound)
}
