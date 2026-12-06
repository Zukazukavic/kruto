//! Optimal Vulkan images own all mips and layers. Individual typed views
//! share that storage, including views surviving their parent handle.
use crate::{
    Device, Host, Image,
    formats::{aspects, format},
    image::Color,
};
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::{rc::Rc, sync::Arc};
use victory_formats::texture::{Dimension, TextureDesc};

pub(super) struct Storage {
    views: std::cell::RefCell<std::collections::HashMap<(ViewRange, u32), std::rc::Weak<Color>>>,
    pub device: Arc<Device>,
    pub raw: vk::Image,
    memory: vk::DeviceMemory,
    pub dxgi: u32,
    pub extent: vk::Extent3D,
    pub levels: u32,
    pub layers: u32,
    pub samples: vk::SampleCountFlags,
    pub ty: vk::ImageType,
    pub cube: bool,
    pub cube_arrays: bool,
    pub usage: vk::ImageUsageFlags,
}
impl Drop for Storage {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_image(self.raw, None);
            self.device.raw.free_memory(self.memory, None);
        }
    }
}

pub(crate) fn family(n: u32) -> u32 {
    match n {
        1..=4 => 1,
        5..=8 => 5,
        9..=14 => 9,
        15..=18 => 15,
        23..=25 => 23,
        33..=38 => 33,
        41..=43 => 39,
        48..=52 => 48,
        54 | 56..=59 => 53,
        61..=64 => 60,
        27..=32 => 27,
        70..=72 => 70,
        73..=75 => 73,
        76..=78 => 76,
        79..=81 => 79,
        82..=84 => 82,
        87 | 90 | 91 => 90,
        94..=96 => 94,
        97..=99 => 97,
        _ => n,
    }
}
pub(super) fn image_flags(dxgi: u32, cube: bool) -> vk::ImageCreateFlags {
    let mut flags = vk::ImageCreateFlags::empty();
    if family(dxgi) != dxgi || matches!(dxgi, 27 | 70 | 73 | 76 | 79 | 82 | 90 | 94 | 97) {
        flags |= vk::ImageCreateFlags::MUTABLE_FORMAT;
    }
    if cube {
        flags |= vk::ImageCreateFlags::CUBE_COMPATIBLE;
    }
    flags
}
fn extent(s: vk::Extent3D, mip: u32) -> vk::Extent3D {
    vk::Extent3D {
        width: (s.width >> mip).max(1),
        height: (s.height >> mip).max(1),
        depth: (s.depth >> mip).max(1),
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub struct ViewRange {
    pub format: u32,
    pub kind: vk::ImageViewType,
    pub aspect: vk::ImageAspectFlags,
    pub first_mip: u32,
    pub mips: u32,
    pub first_layer: u32,
    pub layers: u32,
}
impl Storage {
    fn view(self: &Rc<Self>, r: ViewRange, mapping: u32) -> Result<Image> {
        if let Some(view) = self
            .views
            .borrow()
            .get(&(r, mapping))
            .and_then(std::rc::Weak::upgrade)
        {
            return Ok(Image(view));
        }
        let depth_view = match (self.dxgi, r.format, r.aspect) {
            (40, 41, vk::ImageAspectFlags::DEPTH)
            | (55, 56, vk::ImageAspectFlags::DEPTH)
            | (45, 46, vk::ImageAspectFlags::DEPTH)
            | (45, 47, vk::ImageAspectFlags::STENCIL)
            | (20, 21, vk::ImageAspectFlags::DEPTH)
            | (20, 22, vk::ImageAspectFlags::STENCIL) => true,
            _ => false,
        };
        let f = format(if depth_view { self.dxgi } else { r.format })
            .context("unsupported typed view format")?;
        ensure!(
            (depth_view || family(r.format) == family(self.dxgi))
                && !r.aspect.is_empty()
                && aspects(f).contains(r.aspect),
            "incompatible view format/aspect"
        );
        ensure!(
            r.mips > 0
                && r.layers > 0
                && r.first_mip
                    .checked_add(r.mips)
                    .is_some_and(|end| end <= self.levels)
                && r.first_layer
                    .checked_add(r.layers)
                    .is_some_and(|end| end <= self.layers),
            "view outside image"
        );
        let valid = match r.kind {
            vk::ImageViewType::TYPE_2D => self.ty == vk::ImageType::TYPE_2D && r.layers == 1,
            vk::ImageViewType::TYPE_2D_ARRAY => self.ty == vk::ImageType::TYPE_2D,
            vk::ImageViewType::TYPE_1D => self.ty == vk::ImageType::TYPE_1D && r.layers == 1,
            vk::ImageViewType::TYPE_1D_ARRAY => self.ty == vk::ImageType::TYPE_1D,
            vk::ImageViewType::CUBE => self.cube && r.layers == 6,
            vk::ImageViewType::CUBE_ARRAY => {
                self.cube && self.cube_arrays && r.layers.is_multiple_of(6)
            }
            vk::ImageViewType::TYPE_3D => self.ty == vk::ImageType::TYPE_3D,
            _ => false,
        };
        ensure!(valid, "view dimension incompatible with image");
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(r.aspect)
            .base_mip_level(r.first_mip)
            .level_count(r.mips)
            .base_array_layer(r.first_layer)
            .layer_count(r.layers);
        let component = |shift: u32| -> Result<vk::ComponentSwizzle> {
            let code: u32 = (mapping >> shift) & 7;
            Ok(match code {
                0 => vk::ComponentSwizzle::R,
                1 => vk::ComponentSwizzle::G,
                2 => vk::ComponentSwizzle::B,
                3 => vk::ComponentSwizzle::A,
                4 => vk::ComponentSwizzle::ZERO,
                5 => vk::ComponentSwizzle::ONE,
                _ => anyhow::bail!("unknown component swizzle"),
            })
        };
        ensure!(
            mapping & !0x1fff == 0 && mapping & 0x1000 != 0,
            "invalid component mapping"
        );
        let components = if mapping == 5768 {
            vk::ComponentMapping::default()
        } else {
            vk::ComponentMapping {
                r: component(0)?,
                g: component(3)?,
                b: component(6)?,
                a: component(9)?,
            }
        };
        let info = vk::ImageViewCreateInfo::default()
            .image(self.raw)
            .format(f)
            .view_type(r.kind)
            .components(components)
            .subresource_range(range);
        let view = unsafe { self.device.raw.create_image_view(&info, None)? };
        let color = Rc::new(Color {
            device: self.device.clone(),
            storage: self.clone(),
            raw: self.raw,
            view,
            range,
            kind: r.kind,
            mapping,
            extent: extent(self.extent, r.first_mip),
            format: f,
            samples: self.samples,
            dxgi: if depth_view { self.dxgi } else { r.format },
        });
        let mut views = self.views.borrow_mut();
        views.retain(|_, v| v.strong_count() > 0);
        views.insert((r, mapping), Rc::downgrade(&color));
        Ok(Image(color))
    }
}
impl Image {
    pub fn view(&self, r: ViewRange) -> Result<Image> {
        self.view_swizzled(r, 5768)
    }
    pub fn view_swizzled(&self, r: ViewRange, mapping: u32) -> Result<Image> {
        let mapping = if mapping == 0 { 5768 } else { mapping };
        let a = self.0.range;
        if mapping == self.0.mapping
            && r.format == self.0.dxgi
            && self.0.kind == r.kind
            && r.aspect == a.aspect_mask
            && r.first_layer == a.base_array_layer
            && r.layers == a.layer_count
            && r.first_mip == a.base_mip_level
            && r.mips == a.level_count
        {
            return Ok(self.clone());
        }
        self.0.storage.view(r, mapping)
    }
    pub fn range(&self) -> vk::ImageSubresourceRange {
        self.0.range
    }
    pub fn extent(&self) -> vk::Extent3D {
        self.0.extent
    }
    pub fn kind(&self) -> vk::ImageViewType {
        self.0.kind
    }
}

impl Host {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn allocate_texture(
        &mut self,
        dxgi: u32,
        ty: vk::ImageType,
        ext: vk::Extent3D,
        levels: u32,
        layers: u32,
        samples: vk::SampleCountFlags,
        usage: vk::ImageUsageFlags,
    ) -> Result<Image> {
        let Some(f) = format(dxgi) else {
            return Err(self.unsupported("image-format"));
        };
        let cube = ty == vk::ImageType::TYPE_2D
            && ext.width == ext.height
            && layers >= 6
            && samples == vk::SampleCountFlags::TYPE_1;
        let flags = image_flags(dxgi, cube);
        let device = self.device.clone();
        let api = &device.raw;
        let limits = match unsafe {
            device
                .instance
                .raw
                .get_physical_device_image_format_properties(
                    device.physical,
                    f,
                    ty,
                    vk::ImageTiling::OPTIMAL,
                    usage,
                    flags,
                )
        } {
            Ok(v) => v,
            Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED) => {
                return Err(self.unsupported("image-format-usage"));
            }
            Err(e) => return Err(e.into()),
        };
        ensure!(
            ext.width > 0
                && ext.height > 0
                && ext.depth > 0
                && ext.width <= limits.max_extent.width
                && ext.height <= limits.max_extent.height
                && ext.depth <= limits.max_extent.depth
                && layers > 0
                && layers <= limits.max_array_layers
                && levels > 0
                && levels <= limits.max_mip_levels
                && levels <= 32 - ext.width.max(ext.height).max(ext.depth).leading_zeros(),
            "invalid image extent"
        );
        if !limits.sample_counts.contains(samples) {
            return Err(self.unsupported("attachment-sample-count"));
        }
        let info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(ty)
            .format(f)
            .extent(ext)
            .mip_levels(levels)
            .array_layers(layers)
            .samples(samples)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let mut storage = Storage {
            views: Default::default(),
            device: device.clone(),
            raw: unsafe { api.create_image(&info, None)? },
            memory: vk::DeviceMemory::null(),
            dxgi,
            extent: ext,
            levels,
            layers,
            samples,
            ty,
            cube,
            cube_arrays: self.caps.cube_arrays,
            usage,
        };
        unsafe {
            let req = api.get_image_memory_requirements(storage.raw);
            let i = device.memory.memory_types[..device.memory.memory_type_count as usize]
                .iter()
                .enumerate()
                .find(|(i, t)| {
                    req.memory_type_bits & (1 << i) != 0
                        && t.property_flags
                            .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                })
                .context("no image memory")?
                .0;
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(storage.raw);
            storage.memory = api.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(i as u32)
                    .push_next(&mut dedicated),
                None,
            )?;
            api.bind_image_memory(storage.raw, storage.memory, 0)?;
        }
        let kind = match ty {
            vk::ImageType::TYPE_1D if layers == 1 => vk::ImageViewType::TYPE_1D,
            vk::ImageType::TYPE_1D => vk::ImageViewType::TYPE_1D_ARRAY,
            vk::ImageType::TYPE_3D => vk::ImageViewType::TYPE_3D,
            _ if layers == 1 => vk::ImageViewType::TYPE_2D,
            _ => vk::ImageViewType::TYPE_2D_ARRAY,
        };
        Rc::new(storage).view(
            ViewRange {
                format: dxgi,
                kind,
                aspect: aspects(f),
                first_mip: 0,
                mips: levels,
                first_layer: 0,
                layers,
            },
            5768,
        )
    }

    /// Detile each plane, mip and slice using the same format library as XG.
    pub fn upload_texture(&mut self, d: &TextureDesc, tiled: &[u8]) -> Result<Image> {
        self.upload_texture_at(d, tiled, 0)
    }
    pub fn upload_texture_at(
        &mut self,
        d: &TextureDesc,
        tiled: &[u8],
        base: usize,
    ) -> Result<Image> {
        if d.samples != 1 {
            return Err(self.unsupported("multisample-tiled-upload"));
        }
        let Some(f) = format(d.format) else {
            return Err(self.unsupported("image-format"));
        };
        let tiler = crate::tiling::TitleLayout::new(d, base)?;
        let layout = &tiler.texture;
        let tx = match d.dimension {
            Dimension::Tex1d => vk::ImageType::TYPE_1D,
            Dimension::Tex2d => vk::ImageType::TYPE_2D,
            Dimension::Tex3d => vk::ImageType::TYPE_3D,
        };
        let (depth, layers) = if d.dimension == Dimension::Tex3d {
            (d.depth_or_array, 1)
        } else {
            (1, d.depth_or_array)
        };
        let ext = vk::Extent3D {
            width: d.width,
            height: d.height,
            depth,
        };
        let levels = layout.planes[0].layout.mips.len() as u32;
        let props = unsafe {
            self.device
                .instance
                .raw
                .get_physical_device_format_properties(self.device.physical, f)
        }
        .optimal_tiling_features;
        let mut usage = vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST;
        if props.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT) {
            usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
        }
        if props.contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT) {
            usage |= vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT;
        }
        let image = self.allocate_texture(
            d.format,
            tx,
            ext,
            levels,
            layers,
            vk::SampleCountFlags::TYPE_1,
            usage,
        )?;
        let mut data = Vec::new();
        let mut regions = Vec::new();
        for (index, plane) in layout.planes.iter().enumerate() {
            let l = &plane.layout;
            let aspect = if plane.stencil {
                vk::ImageAspectFlags::STENCIL
            } else if aspects(f).contains(vk::ImageAspectFlags::DEPTH) {
                vk::ImageAspectFlags::DEPTH
            } else {
                vk::ImageAspectFlags::COLOR
            };
            for slice in 0..layers {
                for (mip, level) in l.mips.iter().enumerate() {
                    let row = level.width as usize * l.desc.element_bytes as usize;
                    let pitch = row * level.height as usize;
                    let start = data.len().next_multiple_of(16);
                    let size = pitch
                        .checked_mul(level.depth as usize)
                        .context("mip too large")?;
                    data.resize(start.checked_add(size).context("texture too large")?, 0u8);
                    tiler.unpack(
                        index,
                        mip as u32,
                        slice,
                        tiled,
                        &mut data[start..],
                        (row, pitch),
                    )?;
                    regions.push(
                        vk::BufferImageCopy::default()
                            .buffer_offset(start as u64)
                            .image_extent(extent(ext, mip as u32))
                            .image_subresource(
                                vk::ImageSubresourceLayers::default()
                                    .aspect_mask(aspect)
                                    .mip_level(mip as u32)
                                    .base_array_layer(slice)
                                    .layer_count(1),
                            ),
                    );
                }
            }
        }
        let upload = self.staging(data.len())?;
        self.write(&upload, &data)?;
        self.record(
            vec![upload.clone()],
            vec![image.0.clone()],
            |api, cmd| unsafe {
                image.0.barrier(
                    cmd,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                );
                api.cmd_copy_buffer_to_image(
                    cmd,
                    upload.0.raw,
                    image.0.raw,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &regions,
                );
                image.0.barrier(
                    cmd,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                );
            },
        )?;
        Ok(image)
    }

    pub fn read_plane(
        &mut self,
        image: &Image,
        mip: u32,
        layer: u32,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Vec<u8>> {
        let out = self.download_plane(image, mip, layer, aspect)?;
        let mut bytes = vec![0; out.size()];
        self.read(&out, &mut bytes)?;
        Ok(bytes)
    }
    pub fn download_plane(
        &mut self,
        image: &Image,
        mip: u32,
        layer: u32,
        aspect: vk::ImageAspectFlags,
    ) -> Result<crate::Buffer> {
        let c = &image.0;
        let r = c.range;
        ensure!(
            Arc::ptr_eq(&self.device, &c.device)
                && mip < r.level_count
                && layer < r.layer_count
                && r.aspect_mask.contains(aspect)
                && aspect.as_raw().count_ones() == 1
                && c.samples == vk::SampleCountFlags::TYPE_1,
            "invalid readback plane"
        );
        let level = r.base_mip_level + mip;
        let layer = r.base_array_layer + layer;
        let ext = extent(c.storage.extent, level);
        let fmt = victory_formats::texture::format(c.dxgi).context("invalid format")?;
        let bytes = if aspect == vk::ImageAspectFlags::STENCIL {
            1
        } else {
            fmt.bytes as usize
        };
        let len = ext.width.div_ceil(fmt.block) as usize
            * ext.height.div_ceil(fmt.block) as usize
            * ext.depth as usize
            * bytes;
        let out = self.staging(len)?;
        let region = vk::BufferImageCopy::default()
            .image_extent(ext)
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(aspect)
                    .mip_level(level)
                    .base_array_layer(layer)
                    .layer_count(1),
            );
        self.record(vec![out.clone()], vec![c.clone()], |api, cmd| unsafe {
            c.barrier(
                cmd,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            );
            api.cmd_copy_image_to_buffer(
                cmd,
                c.raw,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                out.0.raw,
                &[region],
            );
            c.barrier(
                cmd,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
        })?;
        Ok(out)
    }
}

impl Host {
    pub fn resolve_color(&mut self, src: &Image, dst: &Image) -> Result<crate::Submission> {
        let (a, b) = (&src.0, &dst.0);
        ensure!(
            Arc::ptr_eq(&a.device, &self.device)
                && Arc::ptr_eq(&b.device, &self.device)
                && a.extent == b.extent
                && a.format == b.format
                && a.samples != vk::SampleCountFlags::TYPE_1
                && b.samples == vk::SampleCountFlags::TYPE_1
                && a.range.aspect_mask == vk::ImageAspectFlags::COLOR
                && b.range.aspect_mask == a.range.aspect_mask
                && a.range.layer_count == 1
                && b.range.layer_count == 1,
            "incompatible resolve"
        );
        let layer = |r: vk::ImageSubresourceRange| {
            vk::ImageSubresourceLayers::default()
                .aspect_mask(r.aspect_mask)
                .mip_level(r.base_mip_level)
                .base_array_layer(r.base_array_layer)
                .layer_count(1)
        };
        let region = vk::ImageResolve::default()
            .src_subresource(layer(a.range))
            .dst_subresource(layer(b.range))
            .extent(a.extent);
        self.record(vec![], vec![a.clone(), b.clone()], |api, cmd| unsafe {
            let sample = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            let read = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
            let write = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
            a.barrier(cmd, sample, read);
            b.barrier(cmd, sample, write);
            api.cmd_resolve_image(cmd, a.raw, read, b.raw, write, &[region]);
            a.barrier(cmd, read, sample);
            b.barrier(cmd, write, sample);
        })
    }
}
