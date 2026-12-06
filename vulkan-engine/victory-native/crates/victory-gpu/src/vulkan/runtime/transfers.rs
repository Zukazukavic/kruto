//! Resolve copied console locations to a single image subresource or a
//! pitched buffer window. Offsets into BC footprints are in texels.
use super::*;

enum Side {
    Image(Image),
    Linear(Buffer, Footprint),
}
impl Side {
    fn extent(&self) -> [u32; 3] {
        match self {
            Self::Image(im) => {
                let e = im.extent();
                [e.width, e.height, e.depth]
            }
            Self::Linear(_, f) => [f.width, f.height, f.depth],
        }
    }
}
impl Engine {
    fn copy_side(&mut self, loc: Location, write: bool, batch: &mut Batch) -> Result<Side> {
        match loc {
            Location::Sub(r, sub) => {
                let im = if write {
                    self.write_image(&r, batch)?
                } else {
                    self.texture(&r)?.0
                };
                Ok(Side::Image(im.subresource(sub)?))
            }
            Location::Linear(r, f) => Ok(Side::Linear(
                self.buffer(r.address + f.offset, f.span()?, write, batch)?,
                f,
            )),
        }
    }
    pub(super) fn copy_texture(
        &mut self,
        src: Location,
        dst: Location,
        to: [u32; 3],
        area: Option<[u32; 6]>,
        batch: &mut Batch,
    ) -> Result<()> {
        let src = self.copy_side(src, false, batch)?;
        let dst = self.copy_side(dst, true, batch)?;
        let extent = src.extent();
        let dest = dst.extent();
        let a = area.unwrap_or([0, 0, 0, extent[0], extent[1], extent[2]]);
        let mut dims = [0; 3];
        for i in 0..3 {
            ensure!(
                a[i] <= a[i + 3] && a[i + 3] <= extent[i],
                "source box outside subresource"
            );
            dims[i] = a[i + 3] - a[i];
            ensure!(
                to[i].checked_add(dims[i]).is_some_and(|e| e <= dest[i]),
                "destination box outside subresource"
            );
        }
        if dims.contains(&0) {
            return Ok(());
        }
        let size = vk::Extent3D {
            width: dims[0],
            height: dims[1],
            depth: dims[2],
        };
        let from = [a[0], a[1], a[2]];
        let footprint = |f: Footprint, at: [u32; 3], im: &Image| -> Result<(usize, u32)> {
            let depth = im.range().aspect_mask == vk::ImageAspectFlags::DEPTH;
            let stencil = im.range().aspect_mask == vk::ImageAspectFlags::STENCIL;
            let fmt =
                victory_formats::texture::format(f.format).context("unknown footprint format")?;
            let unit = if stencil { 1 } else { fmt.bytes };
            if !depth && !stencil {
                ensure!(
                    victory_vulkan::formats::format(f.format) == Some(im.format()),
                    "footprint format mismatch"
                );
            }
            ensure!(
                at[0].is_multiple_of(fmt.block) && at[1].is_multiple_of(fmt.block),
                "unaligned footprint coordinates"
            );
            let rows = f.height.div_ceil(fmt.block);
            let off = (u64::from(at[2]) * u64::from(rows) + u64::from(at[1] / fmt.block))
                * u64::from(f.pitch)
                + u64::from(at[0] / fmt.block) * u64::from(unit);
            Ok((usize::try_from(off)?, rows))
        };
        match (src, dst) {
            (Side::Image(a), Side::Image(b)) => {
                self.host.copy_image(&a, from, &b, to, size)?;
            }
            (Side::Linear(buf, f), Side::Image(im)) => {
                let (off, rows) = footprint(f, from, &im)?;
                self.host
                    .copy_footprint(&buf, off, f.pitch, rows, &im, to, size, true)?;
            }
            (Side::Image(im), Side::Linear(buf, f)) => {
                let (off, rows) = footprint(f, to, &im)?;
                self.host
                    .copy_footprint(&buf, off, f.pitch, rows, &im, from, size, false)?;
            }
            _ => bail!("texture-copy-between-linear-buffers"),
        }
        Ok(())
    }
    pub(super) fn copy_whole(
        &mut self,
        src: Arc<Info>,
        dst: Arc<Info>,
        batch: &mut Batch,
    ) -> Result<()> {
        let a = self.texture(&src)?.0;
        let b = self.write_image(&dst, batch)?;
        ensure!(
            a.extent() == b.extent()
                && a.range().layer_count == b.range().layer_count
                && a.range().level_count == b.range().level_count,
            "whole-image-shape"
        );
        let planes = if a
            .range()
            .aspect_mask
            .contains(vk::ImageAspectFlags::STENCIL)
        {
            2
        } else {
            1
        };
        for i in 0..a.range().level_count * a.range().layer_count * planes {
            let one = a.subresource(i)?;
            self.host
                .copy_image(&one, [0; 3], &b.subresource(i)?, [0; 3], one.extent())?;
        }
        Ok(())
    }
}
