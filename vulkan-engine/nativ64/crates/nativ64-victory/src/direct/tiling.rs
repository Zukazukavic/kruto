//! Use nativ64-gpu's AMD addrlib equations for the selected console. The
//! resource offsets still have to agree with the layout returned by VIctory XG.
use anyhow::{ensure, Result};
use nativ64_gpu::{
    d3d12::resource::ResourceDesc,
    texture::{self, Config, Layout},
};
use victory_formats::texture::{Dimension, Texture, TextureDesc};
use victory_vulkan::tiling::XorCodec;

struct Codec {
    layout: Layout,
    address: (u64, Config),
}
pub(super) fn codec(d: &TextureDesc, base: usize, expected: &Texture) -> Result<Box<dyn XorCodec>> {
    let config = match victory_gpu::console::current() {
        victory_gpu::console::Console::SeriesX => texture::SERIES_X,
        victory_gpu::console::Console::SeriesS => texture::SERIES_S,
    };
    let desc = ResourceDesc {
        dimension: match d.dimension {
            Dimension::Tex1d => 2,
            Dimension::Tex2d => 3,
            Dimension::Tex3d => 4,
        },
        width: d.width.into(),
        height: d.height,
        depth_or_array_size: d.depth_or_array.try_into()?,
        mip_levels: d.mips.try_into()?,
        format: d.format,
        layout: 0x100 | d.swizzle.0,
        sample_count: d.samples,
        ..Default::default()
    };
    let layout = Layout::new(&desc).map_err(|e| anyhow::anyhow!("xor layout: {e:?}"))?;
    ensure!(
        layout.planes.len() == expected.planes.len(),
        "xor-plane-count"
    );
    for (a, b) in layout.planes.iter().zip(&expected.planes) {
        ensure!(
            a.offset == b.offset
                && a.size == b.layout.size
                && a.block == b.layout.block
                && a.slice_size == b.layout.slice_size
                && a.mips.len() == b.layout.mips.len(),
            "xor-layout-disagreement"
        );
        for (m, n) in a.mips.iter().zip(&b.layout.mips) {
            ensure!(
                m.offset == n.offset
                    && m.width == n.width
                    && m.height == n.height
                    && m.depth == n.depth
                    && m.pitch == n.pitch
                    && m.rows == n.rows,
                "xor-mip-disagreement"
            );
        }
    }
    Ok(Box::new(Codec {
        layout,
        address: (base as u64, config),
    }))
}
impl XorCodec for Codec {
    fn unpack(
        &self,
        plane: usize,
        sub: u32,
        tiled: &[u8],
        linear: &mut [u8],
        pitch: (usize, usize),
    ) -> Result<()> {
        texture::tile::detile_for(&self.layout, plane, sub, self.address, tiled, linear, pitch)
            .map_err(anyhow::Error::msg)?;
        Ok(())
    }
    fn pack(
        &self,
        plane: usize,
        sub: u32,
        tiled: &mut [u8],
        linear: &[u8],
        pitch: (usize, usize),
    ) -> Result<()> {
        texture::tile::tile_for(&self.layout, plane, sub, self.address, tiled, linear, pitch)
            .map_err(anyhow::Error::msg)?;
        Ok(())
    }
    fn offset(&self, plane: usize, mip: u32, x: u32, y: u32, slice: u32) -> Result<u64> {
        Ok(texture::Addresser::with_config(
            &self.layout,
            plane,
            mip as usize,
            self.address.0,
            self.address.1,
        )
        .map_err(anyhow::Error::msg)?
        .offset(x, y, slice))
    }
}
