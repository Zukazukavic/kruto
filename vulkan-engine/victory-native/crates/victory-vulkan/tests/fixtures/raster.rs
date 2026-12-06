//! The position and color export encodings follow the GPL VIctory synthetic
//! shaders in victory-shader/src/emit/mod.rs. All vertices and indices are generated here.
use anyhow::{Result, ensure};
use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
use victory_shader::{
    Container, FourCC, HwStage, NativeProgram, emit, io, ir,
    native::{StageIo, Usage, VsInput},
    resource, structure,
};
use victory_vulkan::{Host, IndexedArgs, RasterRecipe};

fn signature(name: &str, system: u32) -> Vec<u8> {
    // DXBC ISG1/OSG1, one float4 at register zero.
    let mut bytes = [1u32, 8, 0, 40, 0, system, 3, 0, 15, 0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(0);
    bytes
}

/// A DXBC container of `parts` with a zero digest and version 1.0. The
/// translator's `Container` keeps the bytes it was parsed from, so the
/// fixture writes them and parses them back.
fn dxbc(parts: &[(FourCC, &[u8])]) -> Vec<u8> {
    let mut out = vec![0; 32 + parts.len() * 4];
    out[..4].copy_from_slice(b"DXBC");
    out[20..22].copy_from_slice(&1u16.to_le_bytes());
    out[28..32].copy_from_slice(&(parts.len() as u32).to_le_bytes());
    for (i, (cc, data)) in parts.iter().enumerate() {
        let offset = out.len() as u32;
        out[32 + 4 * i..][..4].copy_from_slice(&offset.to_le_bytes());
        out.extend(cc.0);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(*data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    let len = out.len() as u32;
    out[24..28].copy_from_slice(&len.to_le_bytes());
    out
}

fn stage(stage: HwStage, color_export: u32) -> Result<emit::HostShader> {
    let input = signature("POSITION", 0);
    let (io, words, output) = match stage {
        HwStage::Vs => (
            StageIo::Vs {
                inputs: vec![VsInput {
                    usage: Usage::Generic,
                    row: 0,
                    mask: 15,
                    vgpr: 4,
                }],
                outputs: vec![],
            },
            vec![0xF800_08CF, 0x0706_0504, 0xBF81_0000],
            signature("SV_Position", 1),
        ),
        HwStage::Ps => (
            StageIo::Ps {
                inputs: vec![],
                input_addr: 0,
                db_shader_control: 0,
                patches: vec![],
            },
            vec![
                0x7E00_02F2,
                0x7E02_0280,
                0x7E04_02F0,
                0xF800_180F,
                color_export,
                0xBF81_0000,
            ],
            signature("SV_Target", 64),
        ),
        _ => unreachable!(),
    };
    let mut parts = vec![(FourCC::OSG1, output.as_slice())];
    if stage == HwStage::Vs {
        parts.push((FourCC::ISG1, input.as_slice()));
    }
    let bytes = dxbc(&parts);
    let container = Container::parse(&bytes)?;
    let native = NativeProgram {
        stage,
        wave64: false,
        vgprs: 8,
        layout: vec![],
        used: vec![],
        io,
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    };
    let p = ir::build(&native.code, false, 8)?;
    Ok(emit::emit(
        &container,
        &native,
        &p,
        &structure::structure(&p)?,
        &io::raise(&p, &native)?,
        &resource::track(&p, &[], stage, None)?,
    )?)
}

fn recipe() -> RasterRecipe {
    RasterRecipe {
        target_dxgi: 28,
        vertex_dxgi: 2,
        stride: 16,
        attribute_offset: 0,
        write_mask: 15,
        cull_mode: 1,
        front_ccw: false,
        src_alpha_blend: false,
        depth: false,
        stencil: false,
        samples: 1,
        topology_type: 3,
    }
}

pub fn indexed_draw_changes_half_the_target(host: &mut Host) -> Result<Option<String>> {
    if !host.capabilities().dynamic_rendering || !host.capabilities().vulkan_memory_model {
        return Ok(Some(
            "dynamic rendering or shader memory model unavailable".into(),
        ));
    }
    let vs = stage(HwStage::Vs, 0)?;
    let ps = stage(HwStage::Ps, 0x0201_0100)?;
    let recipe = recipe();
    let mut vertices = Vec::new();
    for (left, right) in [(-1., 0.), (0., 1.)] {
        for (x, y) in [(left, -1.), (left, 1.), (right, 1.), (right, -1.)] {
            vertices.extend([x, y, 0.5, 1.].into_iter().flat_map(f32::to_le_bytes));
        }
    }
    let vb = host.staging(vertices.len())?;
    host.write(&vb, &vertices)?;
    let indices = [0u32, 1, 2, 2, 3, 0, 4, 5, 6, 6, 7, 4]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    let ib = host.staging(indices.len())?;
    host.write(&ib, &indices)?;
    let desc = TextureDesc {
        dimension: Dimension::Tex2d,
        width: 16,
        height: 8,
        depth_or_array: 1,
        mips: 1,
        format: 28,
        samples: 1,
        swizzle: Swizzle::LINEAR,
    };
    let layout = Texture::new(&desc).unwrap().planes.remove(0).layout;
    let background = [0, 0, 255, 73];
    let linear = background.repeat(128);
    let mut tiled = vec![0; layout.size as usize];
    layout.tile(&mut tiled, 0, 0, &linear, 64, 512).unwrap();
    for (blend, first, indirect) in [
        (false, 0u32, false),
        (false, 6, false),
        (true, 0, false),
        (true, 6, true),
        (true, 0, true),
    ] {
        let image = host.upload_color(&desc, 0, 0, &tiled)?;
        let stages = host.translate_raster(&vs, &ps)?;
        super::compute::validate(stages.vertex())?;
        super::compute::validate(stages.pixel())?;
        let state = RasterRecipe {
            src_alpha_blend: blend,
            write_mask: if blend { 5 } else { 15 },
            ..recipe
        };
        let job = unsafe { host.raster_pipeline(state, stages)? };
        let pipeline = job.wait()?;
        let args = host.staging(24)?;
        let draw = if indirect {
            let words = [u32::MAX, 6, 1, first, 0, 0];
            host.write(
                &args,
                &words
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect::<Vec<_>>(),
            )?;
            IndexedArgs::Indirect {
                arguments: &args,
                offset: 4,
            }
        } else {
            IndexedArgs::Direct { first, count: 6 }
        };
        unsafe {
            host.draw_indexed(&pipeline, &image, &vb, &ib, draw)?;
        }
        drop(args);
        drop(pipeline);
        let pixels = host.read_color(&image)?;
        for (i, pixel) in pixels.chunks_exact(4).enumerate() {
            let selected = (i % 16 < 8) == (first == 0);
            let (expect, tolerance) = if !selected {
                (background, 0)
            } else if blend {
                ([128, 0, 127, 73], 1)
            } else {
                ([255, 0, 0, 128], 1)
            };
            ensure!(
                pixel
                    .iter()
                    .zip(expect)
                    .all(|(&a, b)| a.abs_diff(b) <= tolerance),
                "pixel {i}, indices {first}, blend {blend}: {pixel:?}, expected {expect:?}"
            );
        }
    }
    Ok(None)
}

fn draw_sample(
    host: &mut Host,
    compare: impl Fn(&emit::HostShader, &emit::HostShader, &[f32], &[u8]) -> Result<()>,
) -> Result<Option<String>> {
    use std::collections::BTreeMap;
    use victory_vulkan::{Heaps, Root};
    let caps = host.capabilities();
    if !(caps.dynamic_rendering
        && caps.storage_array
        && caps.sampled_array
        && caps.vulkan_memory_model)
    {
        return Ok(Some(
            "dynamic rendering or shader capabilities unavailable".into(),
        ));
    }
    let positions = [-1., -1., 0.5, 1., -1., 3., 0.5, 1., 3., -1., 0.5, 1.];
    let vb = host.staging(48)?;
    host.write(
        &vb,
        &positions
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>(),
    )?;
    let ib = host.staging(12)?;
    host.write(
        &ib,
        &[0u32, 1, 2]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>(),
    )?;
    let desc = TextureDesc {
        dimension: Dimension::Tex2d,
        width: 8,
        height: 8,
        depth_or_array: 1,
        mips: 1,
        format: 28,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    };
    let size = Texture::new(&desc).unwrap().size as usize;
    let target = host.upload_color(&desc, 0, 0, &vec![0; size])?;
    let mut words = [0; 27];
    words[6..9].fill(3);
    let sampler = host.sampler(&words)?;
    let cs = super::compute::emit_fixture(&super::sample::sample_shader())?;
    let compiled = host.translate_compute(&cs)?;
    super::compute::validate(compiled.spirv())?;
    let sample = unsafe { host.compute_pipeline(compiled, 2, 1)? };
    let vs = stage(HwStage::Vs, 0)?;
    let dummy = host.staging(16)?;
    for (export, rgb) in [(0x0201_0100, [255, 0, 0]), (0x0201_0001, [0, 255, 0])] {
        let ps = stage(HwStage::Ps, export)?;
        let stages = host.translate_raster(&vs, &ps)?;
        super::compute::validate(stages.vertex())?;
        super::compute::validate(stages.pixel())?;
        let pipeline = unsafe { host.raster_pipeline(recipe(), stages)? }.wait()?;
        let out = host.staging(16)?;
        let heaps = Heaps {
            buffers: &[dummy.clone(), out.clone()],
            images: &[target.clone(), target.clone()],
            samplers: std::slice::from_ref(&sampler),
        };
        let roots = BTreeMap::from([(0, Root::Table(0)), (1, Root::SamplerTable(0))]);
        unsafe {
            host.draw_indexed(
                &pipeline,
                &target,
                &vb,
                &ib,
                IndexedArgs::Direct { first: 0, count: 3 },
            )?;
            host.dispatch(&sample, &roots, &heaps, [1, 1, 1])?;
        }
        let mut sampled = [0; 16];
        host.read(&out, &mut sampled)?;
        let values: Vec<_> = sampled
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        let pixels = host.read_color(&target)?;
        for pixel in pixels.chunks_exact(4) {
            ensure!(
                pixel[..3] == rgb && pixel[3].abs_diff(128) <= 1,
                "draw returned {pixel:?}, expected {rgb:?}"
            );
        }
        for (i, &v) in values.iter().enumerate() {
            ensure!(
                (255. * v - f32::from(pixels[i])).abs() < 0.01,
                "dependent sample {values:?}, source {:?}",
                &pixels[..4]
            );
        }
        compare(&vs, &ps, &positions, &pixels)?;
    }
    Ok(None)
}

pub fn draw_then_sample(host: &mut Host) -> Result<Option<String>> {
    draw_sample(host, |_, _, _, _| Ok(()))
}

#[cfg(feature = "compare")]
pub fn raster_matches_d3d12(host: &mut Host) -> Result<Option<String>> {
    use crate::reference::{Draw, Reference};
    let reference = match Reference::new(false) {
        Ok(reference) => reference,
        Err(e) => return Ok(Some(format!("reference D3D12 device unavailable: {e}"))),
    };
    draw_sample(host, |vs, ps, vertices, rgba8| {
        let (root, pso) = reference.pipeline(vs, ps).map_err(anyhow::Error::msg)?;
        let data = reference
            .draw(
                &root,
                &pso,
                &Draw {
                    roots: vec![],
                    textures: &[],
                    samplers: &[],
                    vertices,
                    stride: 16,
                    size: (8, 8),
                    mesh_groups: 0,
                },
            )
            .map_err(anyhow::Error::msg)?;
        ensure!(data.len() * 4 == rgba8.len());
        for (pixel, reference) in rgba8.chunks_exact(4).zip(data) {
            for (&v, f) in pixel.iter().zip(reference) {
                ensure!(
                    f.is_finite() && (f * 255. - f32::from(v)).abs() <= 1.,
                    "RGBA32F reference {f}, UNORM8 direct {v}"
                );
            }
        }
        Ok(())
    })
}
