use super::{Device, Host, Submission};
use anyhow::{Result, ensure};
use ash::vk;
use std::rc::Rc;
use victory_formats::texture::{Dimension, TextureDesc};

#[derive(Clone)]
pub struct Image(pub(super) Rc<Color>);
pub(super) struct Color {
    pub(super) device: std::sync::Arc<Device>,
    pub(super) raw: vk::Image,
    pub(super) storage: Rc<crate::texture_views::Storage>,
    pub(super) range: vk::ImageSubresourceRange,
    pub(super) kind: vk::ImageViewType,
    pub(super) mapping: u32,
    pub(super) view: vk::ImageView,
    pub(super) extent: vk::Extent3D,
    pub(super) format: vk::Format,
    pub(super) samples: vk::SampleCountFlags,
    pub(super) dxgi: u32,
}
impl Drop for Color {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_image_view(self.view, None);
        }
    }
}

fn subresource() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1)
}

impl Color {
    fn storage_format(&self) -> vk::Format {
        crate::formats::format(self.storage.dxgi).unwrap()
    }
    pub(super) fn barrier(
        &self,
        command: vk::CommandBuffer,
        old: vk::ImageLayout,
        new: vk::ImageLayout,
    ) {
        let access = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
        let barrier = vk::ImageMemoryBarrier::default()
            .image(self.raw)
            .subresource_range(
                self.range
                    .aspect_mask(crate::formats::aspects(self.storage_format())),
            )
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .old_layout(old)
            .new_layout(new)
            .src_access_mask(if old == vk::ImageLayout::UNDEFINED {
                vk::AccessFlags::empty()
            } else {
                access
            })
            .dst_access_mask(access);
        unsafe {
            self.device.raw.cmd_pipeline_barrier(
                command,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
    }
}

impl Host {
    /// Materialize one selected console subresource as a sampleable 2D image.
    pub fn upload_color(
        &mut self,
        desc: &TextureDesc,
        mip: u32,
        slice: u32,
        tiled: &[u8],
    ) -> Result<Image> {
        ensure!(
            desc.dimension == Dimension::Tex2d,
            "upload_color expects a 2D resource"
        );
        self.upload_texture(desc, tiled)?.view(crate::ViewRange {
            format: desc.format,
            kind: vk::ImageViewType::TYPE_2D,
            aspect: vk::ImageAspectFlags::COLOR,
            first_mip: mip,
            mips: 1,
            first_layer: slice,
            layers: 1,
        })
    }

    /// Allocate persistent render storage. Later passes load what earlier passes stored.
    pub fn attachment(
        &mut self,
        dxgi: u32,
        width: u32,
        height: u32,
        samples: u32,
    ) -> Result<Image> {
        self.make_attachment(dxgi, width, height, samples, vk::ImageUsageFlags::empty())
    }
    pub fn frame_image(&mut self, width: u32, height: u32, overlay: bool) -> Result<Image> {
        self.make_attachment(
            28,
            width,
            height,
            1,
            if overlay {
                vk::ImageUsageFlags::STORAGE
            } else {
                vk::ImageUsageFlags::empty()
            },
        )
    }
    fn make_attachment(
        &mut self,
        dxgi: u32,
        width: u32,
        height: u32,
        samples: u32,
        extra: vk::ImageUsageFlags,
    ) -> Result<Image> {
        ensure!(
            width != 0 && height != 0 && [1, 2, 4, 8, 16, 32].contains(&samples),
            "invalid attachment size or samples"
        );
        let Some(f) = crate::formats::format(dxgi) else {
            return Err(self.unsupported("attachment-format"));
        };
        let aspect = crate::formats::aspects(f);
        let usage = if aspect == vk::ImageAspectFlags::COLOR {
            vk::ImageUsageFlags::COLOR_ATTACHMENT
        } else {
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
        };
        let color = self
            .allocate_texture(
                dxgi,
                vk::ImageType::TYPE_2D,
                vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                },
                1,
                1,
                vk::SampleCountFlags::from_raw(samples),
                extra
                    | usage
                    | vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::TRANSFER_DST,
            )?
            .0;
        self.record(vec![], vec![color.clone()], |api, cmd| unsafe {
            color.barrier(
                cmd,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            );
            let range = [subresource().aspect_mask(aspect)];
            if aspect == vk::ImageAspectFlags::COLOR {
                api.cmd_clear_color_image(
                    cmd,
                    color.raw,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &vk::ClearColorValue { uint32: [0; 4] },
                    &range,
                );
            } else {
                api.cmd_clear_depth_stencil_image(
                    cmd,
                    color.raw,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &vk::ClearDepthStencilValue {
                        depth: 1.,
                        stencil: 0,
                    },
                    &range,
                );
            }
            color.barrier(
                cmd,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
        })?;
        Ok(Image(color))
    }

    pub fn read_color(&mut self, image: &Image) -> Result<Vec<u8>> {
        self.read_plane(image, 0, 0, vk::ImageAspectFlags::COLOR)
    }

    /// Clear one render rectangle. Pixels outside it retain their contents.
    pub fn clear_color(
        &mut self,
        image: &Image,
        rect: vk::Rect2D,
        rgba: [f32; 4],
    ) -> Result<Submission> {
        if !self.caps.dynamic_rendering {
            return Err(self.unsupported("dynamic-rendering"));
        }
        let color = &image.0;
        ensure!(
            std::sync::Arc::ptr_eq(&color.device, &self.device),
            "image belongs to another host"
        );
        ensure!(
            color
                .storage
                .usage
                .contains(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                && color.range.aspect_mask == vk::ImageAspectFlags::COLOR
                && color.range.level_count == 1,
            "invalid color attachment view"
        );
        ensure!(
            rect.offset.x >= 0
                && rect.offset.y >= 0
                && rect.extent.width > 0
                && rect.extent.height > 0
                && rect.extent.width <= color.extent.width.saturating_sub(rect.offset.x as u32)
                && rect.extent.height <= color.extent.height.saturating_sub(rect.offset.y as u32),
            "invalid clear rectangle"
        );
        self.record(Vec::new(), vec![color.clone()], |api, command| unsafe {
            color.barrier(
                command,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            );
            let attachment = [vk::RenderingAttachmentInfo::default()
                .image_view(color.view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue {
                    color: clear_value(image.0.dxgi, rgba),
                })];
            api.cmd_begin_rendering(
                command,
                &vk::RenderingInfo::default()
                    .render_area(rect)
                    .layer_count(color.range.layer_count)
                    .color_attachments(&attachment),
            );
            api.cmd_end_rendering(command);
            color.barrier(
                command,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
        })
    }
}

impl Image {
    pub fn format(&self) -> vk::Format {
        self.0.format
    }
}

#[derive(Clone)]
pub struct Sampler(pub(super) std::sync::Arc<Filter>);
pub(super) struct Filter {
    pub(super) linear: bool,
    pub(super) reduction: bool,
    pub(super) device: std::sync::Arc<Device>,
    pub(super) raw: vk::Sampler,
}
impl Drop for Filter {
    fn drop(&mut self) {
        unsafe { self.device.raw.destroy_sampler(self.raw, None) };
    }
}

impl Host {
    /// The console CreateSamplerX description, after the frontend resolves a
    /// 16-byte sampler record. Field indices match victory-gpu's sampler.rs.
    pub fn sampler(&mut self, w: &[u32; 27]) -> Result<Sampler> {
        if w[0] != 0
            || w[4] != 0
            || w[12] != 0
            || w[14..16] != [0; 2]
            || w[21..].iter().any(|&n| n != 0)
        {
            return Err(self.unsupported("console-sampler-tuning"));
        }
        ensure!(
            w[1] <= 3 && w[2] <= 3 && w[3] <= 2 && w[5] <= 2,
            "invalid console filter"
        );
        let anisotropic = w[1] >= 2 || w[2] >= 2;
        let filter = if anisotropic {
            0x55
        } else {
            (w[1] & 1) << 2 | (w[2] & 1) << 4 | u32::from(w[3] == 2)
        };
        let reduction = match w[5] {
            1 => 2,
            2 => 3,
            _ => u32::from((2..=7).contains(&w[16])),
        };
        let lod = f32::from_bits(w[9]);
        let max = if w[3] == 0 {
            lod
        } else {
            f32::from_bits(w[10]).max(lod)
        };
        let words = [
            filter | reduction << 7,
            w[6],
            w[7],
            w[8],
            w[11],
            w[13],
            w[16],
            w[17],
            w[18],
            w[19],
            w[20],
            lod.to_bits(),
            max.to_bits(),
        ];
        self.standard_sampler(&words)
    }

    /// D3D12 sampler fields in their original order (floats as IEEE words).
    pub fn standard_sampler(&mut self, w: &[u32; 13]) -> Result<Sampler> {
        self.compiler().standard_sampler(w)
    }
}
impl super::Compiler {
    pub fn standard_sampler(&mut self, w: &[u32; 13]) -> Result<Sampler> {
        let filter = w[0];
        let reduction = (filter >> 7) & 3;
        let anisotropic = filter & 0x40 != 0;
        ensure!(filter & !0x1d5 == 0, "invalid sampler filter bits");
        if anisotropic && !self.caps.anisotropy {
            return Err(self.unsupported("sampler-anisotropy"));
        }
        if reduction >= 2 && !self.caps.minmax {
            return Err(self.unsupported("sampler-reduction"));
        }
        if anisotropic && reduction >= 2 {
            return Err(self.unsupported("anisotropic-reduction"));
        }
        ensure!(
            !anisotropic || filter & 0x54 == 0x54,
            "invalid anisotropic filter"
        );
        let linear = |bit| {
            if filter & bit != 0 {
                vk::Filter::LINEAR
            } else {
                vk::Filter::NEAREST
            }
        };
        let mut addr = [vk::SamplerAddressMode::CLAMP_TO_EDGE; 3];
        for (mode, &n) in addr.iter_mut().zip(&w[1..4]) {
            *mode = match n {
                1 => vk::SamplerAddressMode::REPEAT,
                2 => vk::SamplerAddressMode::MIRRORED_REPEAT,
                3 => vk::SamplerAddressMode::CLAMP_TO_EDGE,
                4 => vk::SamplerAddressMode::CLAMP_TO_BORDER,
                5 if self.caps.mirror_once => vk::SamplerAddressMode::MIRROR_CLAMP_TO_EDGE,
                _ => return Err(self.unsupported("sampler-address")),
            };
        }
        let border = if !addr.contains(&vk::SamplerAddressMode::CLAMP_TO_BORDER) {
            vk::BorderColor::FLOAT_TRANSPARENT_BLACK
        } else {
            let b = [w[7], w[8], w[9], w[10]].map(f32::from_bits);
            if b == [0.; 4] {
                vk::BorderColor::FLOAT_TRANSPARENT_BLACK
            } else if b == [0., 0., 0., 1.] {
                vk::BorderColor::FLOAT_OPAQUE_BLACK
            } else if b == [1.; 4] {
                vk::BorderColor::FLOAT_OPAQUE_WHITE
            } else {
                return Err(self.unsupported("custom-border-color"));
            }
        };
        let min = f32::from_bits(w[11]);
        let max = f32::from_bits(w[12]);
        let bias = f32::from_bits(w[4]);
        ensure!(
            min.is_finite()
                && max.is_finite()
                && min <= max
                && bias.abs() <= self.device.props.limits.max_sampler_lod_bias,
            "invalid sampler LOD"
        );
        if anisotropic
            && (w[5] == 0 || w[5] as f32 > self.device.props.limits.max_sampler_anisotropy)
        {
            return Err(self.unsupported("sampler-anisotropy-limit"));
        }
        if reduction == 1 {
            ensure!((1..=8).contains(&w[6]), "invalid comparison function");
        }
        let mut mode =
            vk::SamplerReductionModeCreateInfo::default().reduction_mode(if reduction == 2 {
                vk::SamplerReductionMode::MIN
            } else {
                vk::SamplerReductionMode::MAX
            });
        let mut info = vk::SamplerCreateInfo::default()
            .mag_filter(linear(4))
            .min_filter(linear(16))
            .mipmap_mode(if filter & 1 != 0 {
                vk::SamplerMipmapMode::LINEAR
            } else {
                vk::SamplerMipmapMode::NEAREST
            })
            .address_mode_u(addr[0])
            .address_mode_v(addr[1])
            .address_mode_w(addr[2])
            .border_color(border)
            .mip_lod_bias(bias)
            .min_lod(min)
            .max_lod(max)
            .anisotropy_enable(anisotropic)
            .max_anisotropy(if anisotropic { w[5] as f32 } else { 1. })
            .compare_enable(reduction == 1)
            .compare_op(if reduction == 1 {
                vk::CompareOp::from_raw(w[6] as i32 - 1)
            } else {
                vk::CompareOp::NEVER
            });
        if reduction >= 2 {
            info = info.push_next(&mut mode);
        }
        let raw = unsafe { self.device.raw.create_sampler(&info, None)? };
        Ok(Sampler(std::sync::Arc::new(Filter {
            linear: filter & 0x15 != 0,
            reduction: reduction >= 2,
            device: self.device.clone(),
            raw,
        })))
    }
}

impl Host {
    pub fn clear_depth(
        &mut self,
        image: &Image,
        flags: u32,
        depth: f32,
        stencil: u8,
        rects: &[[i32; 4]],
    ) -> Result<Submission> {
        let c = &image.0;
        ensure!(
            std::sync::Arc::ptr_eq(&self.device, &c.device),
            "foreign depth attachment"
        );
        if !self.caps.dynamic_rendering {
            return Err(self.unsupported("dynamic-rendering"));
        }
        ensure!(
            (1..=3).contains(&flags) && (flags & 1 == 0 || (0. ..=1.).contains(&depth)),
            "invalid depth clear"
        );
        let mut aspect = vk::ImageAspectFlags::empty();
        if flags & 1 != 0 {
            aspect |= vk::ImageAspectFlags::DEPTH;
        }
        if flags & 2 != 0 {
            aspect |= vk::ImageAspectFlags::STENCIL;
        }
        ensure!(
            c.storage
                .usage
                .contains(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT)
                && c.range.aspect_mask.contains(aspect)
                && c.range.level_count == 1,
            "invalid depth/stencil view"
        );
        let full = vk::Rect2D::default().extent(vk::Extent2D {
            width: c.extent.width,
            height: c.extent.height,
        });
        let mut clear = Vec::new();
        if rects.is_empty() {
            clear.push(
                vk::ClearRect::default()
                    .rect(full)
                    .layer_count(c.range.layer_count),
            );
        }
        for &[x, y, r, b] in rects {
            ensure!(
                x >= 0
                    && y >= 0
                    && r >= x
                    && b >= y
                    && r <= c.extent.width as i32
                    && b <= c.extent.height as i32,
                "clear rectangle outside image"
            );
            if x != r && y != b {
                clear.push(
                    vk::ClearRect::default()
                        .rect(vk::Rect2D {
                            offset: vk::Offset2D { x, y },
                            extent: vk::Extent2D {
                                width: (r - x) as u32,
                                height: (b - y) as u32,
                            },
                        })
                        .layer_count(c.range.layer_count),
                );
            }
        }
        self.record(vec![], vec![c.clone()], |api, cmd| unsafe {
            let sample = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            let ds = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
            c.barrier(cmd, sample, ds);
            let attach = vk::RenderingAttachmentInfo::default()
                .image_view(c.view)
                .image_layout(ds)
                .load_op(vk::AttachmentLoadOp::LOAD)
                .store_op(vk::AttachmentStoreOp::STORE);
            let mut pass = vk::RenderingInfo::default()
                .render_area(full)
                .layer_count(c.range.layer_count);
            if c.range.aspect_mask.contains(vk::ImageAspectFlags::DEPTH) {
                pass = pass.depth_attachment(&attach);
            }
            if c.range.aspect_mask.contains(vk::ImageAspectFlags::STENCIL) {
                pass = pass.stencil_attachment(&attach);
            }
            api.cmd_begin_rendering(cmd, &pass);
            if !clear.is_empty() {
                api.cmd_clear_attachments(
                    cmd,
                    &[vk::ClearAttachment::default()
                        .aspect_mask(aspect)
                        .clear_value(vk::ClearValue {
                            depth_stencil: vk::ClearDepthStencilValue {
                                depth,
                                stencil: u32::from(stencil),
                            },
                        })],
                    &clear,
                );
            }
            api.cmd_end_rendering(cmd);
            c.barrier(cmd, ds, sample);
        })
    }
}

fn clear_value(dxgi: u32, rgba: [f32; 4]) -> vk::ClearColorValue {
    use crate::formats::{Numeric, numeric};
    match numeric(dxgi) {
        Numeric::Float => vk::ClearColorValue { float32: rgba },
        Numeric::Uint => {
            let mut words = rgba.map(|v| match dxgi {
                30 | 50 | 62 => (v as u8).into(),
                12 | 36 | 57 => (v as u16).into(),
                _ => v as u32,
            });
            if dxgi == 25 {
                for w in &mut words[..3] {
                    *w = (*w).min(1023);
                }
                words[3] = words[3].min(3);
            }
            vk::ClearColorValue { uint32: words }
        }
        Numeric::Sint => vk::ClearColorValue {
            int32: rgba.map(|v| match dxgi {
                32 | 52 | 64 => i32::from(v as i8),
                14 | 38 | 59 => i32::from(v as i16),
                _ => v as i32,
            }),
        },
    }
}
