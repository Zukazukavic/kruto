use anyhow::{Result, ensure};
use ash::vk::{ImageAspectFlags as A, ImageViewType as V};
use std::collections::BTreeMap;
use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
use victory_vulkan::{Heaps, Host, Image, Root, ViewRange};

fn desc(format: u32) -> TextureDesc {
    TextureDesc {
        dimension: Dimension::Tex2d,
        width: 8,
        height: 8,
        depth_or_array: 1,
        mips: 1,
        format,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    }
}
fn tiled(
    d: TextureDesc,
    mut element: impl FnMut(usize, u32, u32, usize, usize) -> Vec<u8>,
) -> Result<Vec<u8>> {
    let t = Texture::new(&d).map_err(|e| anyhow::anyhow!("layout: {e:?}"))?;
    let mut tiled = vec![0; t.size as usize];
    let layers = if d.dimension == Dimension::Tex3d {
        1
    } else {
        d.depth_or_array
    };
    for (i, plane) in t.planes.iter().enumerate() {
        let l = &plane.layout;
        let bytes = l.desc.element_bytes as usize;
        for layer in 0..layers {
            for (m, level) in l.mips.iter().enumerate() {
                let mut data = vec![];
                for z in 0..level.depth as usize {
                    for j in 0..level.width as usize * level.height as usize {
                        let e = element(i, layer, m as u32, z, j);
                        ensure!(e.len() == bytes);
                        data.extend(e);
                    }
                }
                let row = level.width as usize * bytes;
                l.tile(
                    &mut tiled[plane.offset as usize..],
                    m as u32,
                    layer,
                    &data,
                    row,
                    row * level.height as usize,
                )
                .map_err(|e| anyhow::anyhow!("tile: {e:?}"))?;
            }
        }
    }
    Ok(tiled)
}
fn sample(host: &mut Host, image: &Image, dim: u32, coords: &[f32]) -> Result<[f32; 4]> {
    let mut n = super::sample::sample_shader();
    let mut input = vec![];
    for (i, v) in coords.iter().enumerate() {
        input.extend([0x7E00_02FF | (i as u32) << 17, v.to_bits()]);
    }
    input.extend([0xF000_0F00 | (dim << 3) | (0x27 << 18), 0x00C4_0A00]);
    // Replace the two coordinate moves and the MIMG instruction.
    n.code
        .splice(32..56, input.into_iter().flat_map(u32::to_le_bytes));
    let shader = super::compute::emit_fixture(&n)?;
    let module = host.translate_compute(&shader)?;
    super::compute::validate(module.spirv())?;
    let pipeline = unsafe { host.compute_job(module, 2, 1)? }.wait()?;
    let out = host.staging(16)?;
    let scratch = host.staging(4)?;
    let mut words = [0; 27];
    words[6..9].fill(3);
    let samp = host.sampler(&words)?;
    let heaps = Heaps {
        buffers: &[scratch, out.clone()],
        images: &[image.clone(), image.clone()],
        samplers: &[samp],
    };
    let args = BTreeMap::from([(0, Root::Table(0)), (1, Root::SamplerTable(0))]);
    unsafe {
        host.dispatch(&pipeline, &args, &heaps, [1; 3])?;
    }
    let mut bytes = [0; 16];
    host.read(&out, &mut bytes)?;
    Ok(std::array::from_fn(|i| {
        f32::from_le_bytes(bytes[4 * i..][..4].try_into().unwrap())
    }))
}
fn close(value: [f32; 4], expected: [f32; 4], eps: f32) -> Result<()> {
    ensure!(
        value
            .iter()
            .zip(expected)
            .all(|(&x, y)| (x - y).abs() <= eps),
        "{value:?} vs {expected:?}"
    );
    Ok(())
}
fn unavailable(h: &Host) -> Option<String> {
    (!(h.capabilities().sampled_array
        && h.capabilities().storage_array
        && h.capabilities().vulkan_memory_model))
        .then(|| "sampled shader capabilities unavailable".into())
}

pub fn float_packed_and_srgb_views(h: &mut Host) -> Result<Option<String>> {
    if let Some(s) = unavailable(h) {
        return Ok(Some(s));
    }
    let d = desc(10);
    let half = h.upload_texture(
        &d,
        &tiled(d, |_, _, _, _, _| {
            [0x3800u16, 0xbc00, 0x4000, 0x3c00]
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect()
        })?,
    )?;
    close(sample(h, &half, 1, &[0.25, 0.25])?, [0.5, -1., 2., 1.], 0.)?;
    for red in [0, 511u32] {
        let d = desc(24);
        let image = h.upload_texture(
            &d,
            &tiled(d, |_, _, _, _, _| {
                (red | 1023 << 10 | 2 << 30).to_le_bytes().to_vec()
            })?,
        )?;
        close(
            sample(h, &image, 1, &[0.25, 0.25])?,
            [red as f32 / 1023., 1., 0., 2. / 3.],
            0.00001,
        )?;
    }
    let d = desc(28);
    let im = h.upload_texture(&d, &tiled(d, |_, _, _, _, _| vec![128, 128, 128, 255])?)?;
    let srgb = im.view(ViewRange {
        format: 29,
        kind: V::TYPE_2D,
        aspect: A::COLOR,
        first_mip: 0,
        mips: 1,
        first_layer: 0,
        layers: 1,
    })?;
    close(
        sample(h, &im, 1, &[0., 0.])?,
        [128. / 255., 128. / 255., 128. / 255., 1.],
        0.00001,
    )?;
    close(
        sample(h, &srgb, 1, &[0., 0.])?,
        [0.21586, 0.21586, 0.21586, 1.],
        0.001,
    )?;
    Ok(None)
}
pub fn compressed_formats(h: &mut Host) -> Result<Option<String>> {
    if !h.capabilities().bc {
        return Ok(Some("BC compression unavailable".into()));
    }
    if let Some(s) = unavailable(h) {
        return Ok(Some(s));
    }
    for (dxgi, n) in [
        (71, 8),
        (74, 16),
        (77, 16),
        (80, 8),
        (83, 16),
        (95, 16),
        (98, 16),
    ] {
        let d = desc(dxgi);
        let block = |i: usize| {
            (0..n)
                .map(|b| (47 * i + 13 * b + dxgi as usize) as u8)
                .collect::<Vec<_>>()
        };
        let im = h.upload_texture(&d, &tiled(d, |_, _, _, _, j| block(j))?)?;
        ensure!(
            h.read_color(&im)? == (0..4).flat_map(block).collect::<Vec<_>>(),
            "BC block mismatch, DXGI {dxgi}"
        );
    }
    for (endpoint, rgb) in [(0xf800u16, [1., 0., 0., 1.]), (0x07e0, [0., 1., 0., 1.])] {
        let d = desc(71);
        let im = h.upload_texture(
            &d,
            &tiled(d, |_, _, _, _, _| {
                [endpoint, 0, 0, 0]
                    .into_iter()
                    .flat_map(u16::to_le_bytes)
                    .collect()
            })?,
        )?;
        close(sample(h, &im, 1, &[0.5, 0.5])?, rgb, 0.)?;
    }
    Ok(None)
}
pub fn ranged_cube_array_and_volume(h: &mut Host) -> Result<Option<String>> {
    if let Some(s) = unavailable(h) {
        return Ok(Some(s));
    }
    let d = TextureDesc {
        depth_or_array: 12,
        mips: 3,
        ..desc(28)
    };
    let im = h.upload_texture(
        &d,
        &tiled(d, |_, layer, mip, _, _| {
            vec![(10 * layer + mip) as u8, 0, 0, 255]
        })?,
    )?;
    for (layer, mip) in [(0, 1), (6, 1), (6, 2)] {
        let cube = im.view(ViewRange {
            format: 28,
            kind: V::CUBE,
            aspect: A::COLOR,
            first_mip: mip,
            mips: 1,
            first_layer: layer,
            layers: 6,
        })?;
        close(
            sample(h, &cube, 3, &[1.5, 1.5, 0.])?,
            [(10 * layer + mip) as f32 / 255., 0., 0., 1.],
            0.00001,
        )?;
    }
    let array = im.view(ViewRange {
        format: 28,
        kind: V::TYPE_2D_ARRAY,
        aspect: A::COLOR,
        first_mip: 1,
        mips: 1,
        first_layer: 4,
        layers: 3,
    })?;
    for layer in [0u32, 2] {
        close(
            sample(h, &array, 5, &[0.25, 0.25, layer as f32])?,
            [((4 + layer) * 10 + 1) as f32 / 255., 0., 0., 1.],
            0.00001,
        )?;
    }
    let d = TextureDesc {
        dimension: Dimension::Tex3d,
        depth_or_array: 4,
        mips: 2,
        ..desc(28)
    };
    let volume = h.upload_texture(
        &d,
        &tiled(d, |_, _, mip, z, _| {
            vec![0, (30 * z + mip as usize) as u8, 0, 255]
        })?,
    )?;
    for (z, want) in [(0.125, 0.), (0.875, 90.)] {
        close(
            sample(h, &volume, 2, &[0.25, 0.25, z])?,
            [0., want / 255., 0., 1.],
            0.00001,
        )?;
    }
    Ok(None)
}
pub fn depth_stencil_plane_views(h: &mut Host) -> Result<Option<String>> {
    if let Some(s) = unavailable(h) {
        return Ok(Some(s));
    }
    for number in [0.25f32, 0.75] {
        let d = desc(40);
        let im = h.upload_texture(
            &d,
            &tiled(d, |_, _, _, _, _| number.to_le_bytes().to_vec())?,
        )?;
        let view = im.view(ViewRange {
            format: 41,
            kind: V::TYPE_2D,
            aspect: A::DEPTH,
            first_mip: 0,
            mips: 1,
            first_layer: 0,
            layers: 1,
        })?;
        let actual = sample(h, &view, 1, &[0.25, 0.25])?;
        ensure!(
            (actual[0] - number).abs() < 0.00001,
            "depth sample {actual:?}"
        );
    }
    // AMD's drivers have no 24-bit depth with stencil. The host refuses the format there
    // (`image-format-usage`); it has no substitute through 32-bit float depth yet.
    if !h.format_support(45).texture_2d {
        return Ok(Some(
            "the device has no D24_UNORM_S8_UINT (the 32-bit float depth half passed)".into(),
        ));
    }
    let d = desc(45);
    let im = h.upload_texture(
        &d,
        &tiled(d, |p, _, _, _, j| {
            if p == 0 {
                (0x0055ac00u32 + j as u32).to_le_bytes().to_vec()
            } else {
                vec![(j as u8) ^ 0x71]
            }
        })?,
    )?;
    let depth = h.read_plane(&im, 0, 0, A::DEPTH)?;
    let stencil = h.read_plane(&im, 0, 0, A::STENCIL)?;
    for (i, b) in depth.chunks_exact(4).enumerate() {
        ensure!(u32::from_le_bytes(b.try_into().unwrap()) & 0xffffff == 0x55ac00 + i as u32);
    }
    ensure!(stencil == (0..64u8).map(|x| x ^ 0x71).collect::<Vec<_>>());
    Ok(None)
}

// The immediate sampler encoding comes from VIctory's GPL filter3d_tests.
pub fn immediate_sampler_address_is_immutable(h: &mut Host) -> Result<Option<String>> {
    if let Some(reason) = unavailable(h) {
        return Ok(Some(reason));
    }
    let d = TextureDesc {
        width: 2,
        height: 2,
        ..desc(28)
    };
    let im = h.upload_texture(
        &d,
        &tiled(d, |_, _, _, _, i| {
            if i % 2 == 0 {
                vec![255, 0, 0, 255]
            } else {
                vec![0, 255, 0, 255]
            }
        })?,
    )?;
    let out = h.staging(16)?;
    let scratch = h.staging(4)?;
    for (mode, want) in [(0u32, [1., 0., 0., 1.]), (2, [0., 1., 0., 1.])] {
        let mut n = super::sample::sample_shader();
        n.layout.truncate(1);
        n.used
            .retain(|u| u.kind != victory_shader::ResourceType::Sampler);
        let desc = [0x90 | mode, 0, 0x10000000, 0];
        let mut mov = vec![];
        for (i, word) in desc.into_iter().enumerate() {
            mov.extend([0xbe8003ff | ((24 + i as u32) << 16), word]);
        }
        n.code
            .splice(24..32, mov.into_iter().flat_map(u32::to_le_bytes));
        let shader = super::compute::emit_fixture(&n)?;
        ensure!(shader.static_samplers.len() == 1);
        let m = h.translate_compute(&shader)?;
        super::compute::validate(m.spirv())?;
        let p = unsafe { h.compute_job(m, 2, 0)? }.wait()?;
        unsafe {
            h.dispatch(
                &p,
                &BTreeMap::from([(0, Root::Table(0))]),
                &Heaps {
                    buffers: &[scratch.clone(), out.clone()],
                    images: &[im.clone(), im.clone()],
                    samplers: &[],
                },
                [1; 3],
            )?;
        }
        let mut bytes = [0; 16];
        h.read(&out, &mut bytes)?;
        let values =
            std::array::from_fn(|i| f32::from_le_bytes(bytes[4 * i..][..4].try_into().unwrap()));
        close(values, want, 0.)?;
    }
    Ok(None)
}
