//! Subresource copies use texel coordinates even for block-compressed images.
//! Linear footprints retain their original row and slice pitches.
use super::{Buffer, Host, Image, Submission, formats::aspects, vk};
use anyhow::{Context, Result, ensure};
use std::sync::Arc;

pub(crate) fn overlap(a: &Image, b: &Image) -> bool {
    let a = &a.0;
    let b = &b.0;
    let intersects = |x, n, y, m| x < y + m && y < x + n;
    a.raw == b.raw
        && intersects(
            a.range.base_mip_level,
            a.range.level_count,
            b.range.base_mip_level,
            b.range.level_count,
        )
        && intersects(
            a.range.base_array_layer,
            a.range.layer_count,
            b.range.base_array_layer,
            b.range.layer_count,
        )
}
impl Image {
    /// D3D subresource order is mip, array slice, then plane.
    pub fn subresource(&self, index: u32) -> Result<Image> {
        let s = &self.0.storage;
        let levels = s.levels;
        let layers = s.layers;
        let plane = index / levels / layers;
        let aspect = aspects(crate::formats::format(s.dxgi).unwrap());
        let a = if aspect.contains(vk::ImageAspectFlags::DEPTH) {
            match plane {
                0 => vk::ImageAspectFlags::DEPTH,
                1 if aspect.contains(vk::ImageAspectFlags::STENCIL) => {
                    vk::ImageAspectFlags::STENCIL
                }
                _ => anyhow::bail!("invalid depth plane"),
            }
        } else {
            ensure!(plane == 0, "invalid color plane");
            vk::ImageAspectFlags::COLOR
        };
        let kind = match s.ty {
            vk::ImageType::TYPE_1D => vk::ImageViewType::TYPE_1D,
            vk::ImageType::TYPE_3D => vk::ImageViewType::TYPE_3D,
            _ => vk::ImageViewType::TYPE_2D,
        };
        self.view(super::ViewRange {
            format: s.dxgi,
            kind,
            aspect: a,
            first_mip: index % levels,
            mips: 1,
            first_layer: index / levels % layers,
            layers: 1,
        })
    }
}
fn layer(im: &Image) -> vk::ImageSubresourceLayers {
    let r = im.range();
    vk::ImageSubresourceLayers::default()
        .aspect_mask(r.aspect_mask)
        .mip_level(r.base_mip_level)
        .base_array_layer(r.base_array_layer)
        .layer_count(1)
}
fn offset(p: [u32; 3]) -> vk::Offset3D {
    vk::Offset3D {
        x: p[0] as i32,
        y: p[1] as i32,
        z: p[2] as i32,
    }
}
fn valid(im: &Image, start: [u32; 3], size: vk::Extent3D) -> Result<(u32, u32)> {
    let e = im.extent();
    let r = im.range();
    ensure!(
        r.level_count == 1 && r.layer_count == 1 && r.aspect_mask.as_raw().count_ones() == 1,
        "copy needs one subresource"
    );
    let f = victory_formats::texture::format(im.0.dxgi).context("unknown footprint format")?;
    for (i, (n, limit)) in [
        (size.width, e.width),
        (size.height, e.height),
        (size.depth, e.depth),
    ]
    .into_iter()
    .enumerate()
    {
        ensure!(
            n > 0 && start[i].checked_add(n).is_some_and(|end| end <= limit),
            "copy outside image"
        );
        if i < 2 {
            ensure!(
                start[i].is_multiple_of(f.block)
                    && (n.is_multiple_of(f.block) || start[i] + n == limit),
                "misaligned BC copy"
            );
        }
    }
    Ok((
        if r.aspect_mask == vk::ImageAspectFlags::STENCIL {
            1
        } else {
            f.bytes
        },
        f.block,
    ))
}

impl Host {
    pub fn copy_image(
        &mut self,
        src: &Image,
        from: [u32; 3],
        dst: &Image,
        to: [u32; 3],
        size: vk::Extent3D,
    ) -> Result<Submission> {
        let a = &src.0;
        let b = &dst.0;
        ensure!(
            Arc::ptr_eq(&self.device, &a.device) && Arc::ptr_eq(&self.device, &b.device),
            "foreign image"
        );
        ensure!(
            !overlap(src, dst)
                && src.range().aspect_mask == dst.range().aspect_mask
                && a.samples == b.samples
                && valid(src, from, size)? == valid(dst, to, size)?,
            "incompatible copy"
        );
        if a.format != b.format
            && (crate::texture_views::family(a.dxgi) != crate::texture_views::family(b.dxgi)
                || src.range().aspect_mask != vk::ImageAspectFlags::COLOR)
        {
            return Err(self.unsupported("copy-format-cast"));
        }
        let region = vk::ImageCopy::default()
            .src_subresource(layer(src))
            .src_offset(offset(from))
            .dst_subresource(layer(dst))
            .dst_offset(offset(to))
            .extent(size);
        self.record(vec![], vec![a.clone(), b.clone()], |api, cmd| unsafe {
            let resting = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            let read = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
            let write = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
            a.barrier(cmd, resting, read);
            b.barrier(cmd, resting, write);
            api.cmd_copy_image(cmd, a.raw, read, b.raw, write, &[region]);
            b.barrier(cmd, write, resting);
            a.barrier(cmd, read, resting);
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_footprint(
        &mut self,
        buffer: &Buffer,
        byte_offset: usize,
        pitch: u32,
        rows: u32,
        im: &Image,
        at: [u32; 3],
        size: vk::Extent3D,
        upload: bool,
    ) -> Result<Submission> {
        self.owns(buffer)?;
        let c = &im.0;
        ensure!(
            Arc::ptr_eq(&c.device, &self.device) && c.samples == vk::SampleCountFlags::TYPE_1,
            "incompatible footprint image"
        );
        let (unit, block) = valid(im, at, size)?;
        let row = size
            .width
            .div_ceil(block)
            .checked_mul(unit)
            .context("row overflow")?;
        let lines = u64::from(rows) * u64::from(size.depth - 1)
            + u64::from(size.height.div_ceil(block) - 1);
        let span = lines
            .checked_mul(u64::from(pitch))
            .and_then(|n| n.checked_add(u64::from(row)))
            .context("footprint overflow")?;
        let off = (buffer.offset() + byte_offset) as u64;
        ensure!(
            pitch >= row
                && rows >= size.height.div_ceil(block)
                && pitch.is_multiple_of(unit)
                && off.is_multiple_of(u64::from(unit))
                && byte_offset
                    .checked_add(usize::try_from(span)?)
                    .is_some_and(|end| end <= buffer.size()),
            "invalid linear copy footprint"
        );
        if c.range.aspect_mask != vk::ImageAspectFlags::COLOR {
            ensure!(off.is_multiple_of(4), "depth copy offset");
        }
        let region = vk::BufferImageCopy::default()
            .buffer_offset(off)
            .buffer_row_length(
                (pitch / unit)
                    .checked_mul(block)
                    .context("row texels overflow")?,
            )
            .buffer_image_height(rows.checked_mul(block).context("image rows overflow")?)
            .image_extent(size)
            .image_offset(offset(at))
            .image_subresource(layer(im));
        self.record(vec![buffer.clone()], vec![c.clone()], |api, cmd| unsafe {
            let rest = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            let transfer = if upload {
                vk::ImageLayout::TRANSFER_DST_OPTIMAL
            } else {
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL
            };
            c.barrier(cmd, rest, transfer);
            if upload {
                api.cmd_copy_buffer_to_image(cmd, buffer.0.raw, c.raw, transfer, &[region]);
            } else {
                api.cmd_copy_image_to_buffer(cmd, c.raw, transfer, buffer.0.raw, &[region]);
            }
            c.barrier(cmd, transfer, rest);
        })
    }
}
