//! VIctory supplies the resource layout. The runtime can also supply the
//! console model's pipe and bank equation for single-sample XOR surfaces.
use anyhow::{Context, Result};
use std::sync::OnceLock;
use victory_formats::texture::{Texture, TextureDesc};

pub trait XorCodec: Send + Sync {
    fn unpack(
        &self,
        plane: usize,
        subresource: u32,
        tiled: &[u8],
        linear: &mut [u8],
        pitch: (usize, usize),
    ) -> Result<()>;
    fn pack(
        &self,
        plane: usize,
        subresource: u32,
        tiled: &mut [u8],
        linear: &[u8],
        pitch: (usize, usize),
    ) -> Result<()>;
    fn offset(&self, plane: usize, mip: u32, x: u32, y: u32, slice: u32) -> Result<u64>;
}
type Factory = fn(&TextureDesc, usize, &Texture) -> Result<Box<dyn XorCodec>>;
static FACTORY: OnceLock<Factory> = OnceLock::new();
pub fn install_xor_codec(make: Factory) -> bool {
    FACTORY.set(make).is_ok()
}

pub struct TitleLayout {
    pub texture: Texture,
    codec: Option<Box<dyn XorCodec>>,
}
impl TitleLayout {
    pub fn new(desc: &TextureDesc, base: usize) -> Result<Self> {
        let texture = Texture::new(desc).map_err(|e| anyhow::anyhow!("texture layout: {e:?}"))?;
        let codec = if texture.planes.iter().all(|p| p.layout.addressable()) {
            None
        } else {
            anyhow::ensure!(desc.samples == 1, "multisample-tiled-addressing");
            Some(FACTORY.get().context("xor-texture-equation")?(
                desc, base, &texture,
            )?)
        };
        Ok(Self { texture, codec })
    }
    pub fn offset(&self, plane: usize, mip: u32, slice: u32) -> Result<u64> {
        self.element(plane, mip, 0, 0, slice)
    }
    pub fn element(&self, plane: usize, mip: u32, x: u32, y: u32, slice: u32) -> Result<u64> {
        let p = self.texture.planes.get(plane).context("texture plane")?;
        let m = p.layout.mips.get(mip as usize).context("texture mip")?;
        let layers = if p.layout.desc.dimension == victory_formats::texture::Dimension::Tex3d {
            m.depth
        } else {
            p.layout.desc.depth
        };
        anyhow::ensure!(
            x < m.width && y < m.height && slice < layers,
            "texel coordinates"
        );
        if let Some(c) = &self.codec {
            return c.offset(plane, mip, x, y, slice);
        }
        let p = &self.texture.planes[plane];
        Ok(p.offset
            + p.layout
                .offset(mip, x, y, slice)
                .map_err(|e| anyhow::anyhow!("texture offset: {e:?}"))?)
    }
    pub fn pack(
        &self,
        plane: usize,
        mip: u32,
        slice: u32,
        tiled: &mut [u8],
        linear: &[u8],
        pitch: (usize, usize),
    ) -> Result<()> {
        let p = &self.texture.planes[plane];
        if let Some(c) = &self.codec {
            return c.pack(
                plane,
                slice * p.layout.desc.mips + mip,
                tiled,
                linear,
                pitch,
            );
        }
        p.layout
            .tile(
                tiled
                    .get_mut(p.offset as usize..)
                    .context("missing tiled plane")?,
                mip,
                slice,
                linear,
                pitch.0,
                pitch.1,
            )
            .map_err(|e| anyhow::anyhow!("tile: {e:?}"))
    }
    pub fn unpack(
        &self,
        plane: usize,
        mip: u32,
        slice: u32,
        tiled: &[u8],
        linear: &mut [u8],
        pitch: (usize, usize),
    ) -> Result<()> {
        let p = &self.texture.planes[plane];
        if let Some(c) = &self.codec {
            return c.unpack(
                plane,
                slice * p.layout.desc.mips + mip,
                tiled,
                linear,
                pitch,
            );
        }
        p.layout
            .detile(
                tiled
                    .get(p.offset as usize..)
                    .context("missing tiled plane")?,
                mip,
                slice,
                linear,
                pitch.0,
                pitch.1,
            )
            .map_err(|e| anyhow::anyhow!("detile: {e:?}"))
    }
}
