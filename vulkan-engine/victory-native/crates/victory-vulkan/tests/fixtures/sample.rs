//! GFX10 table loads and the sample/store sequence are adapted from VIctory's
//! GPL-3.0-or-later cube_lod_tests and filter3d_tests. The image and sampler
//! records here use a synthetic registry to exercise out-of-band byte copies.
use anyhow::{Result, ensure};
use ash::vk;
use std::collections::BTreeMap;
use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
use victory_shader::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource,
    native::{ComputeIo, StageIo},
};
use victory_vulkan::{
    Heaps, Host, Root,
    descriptors::{SamplerHeap, ViewHeap},
};

pub(super) fn sample_shader() -> NativeProgram {
    let mut words = vec![
        0xBE81_0380,
        0xBE83_0380, // high halves of view and sampler table
        0xF40C_0400,
        0xFA00_0000, // s[16:23] = image
        0xF408_0300,
        0xFA00_0020, // s[12:15] = output
        0xF408_0601,
        0xFA00_0000, // s[24:27] = sampler
        0x7E00_02FF,
        1.25f32.to_bits(),
        0x7E02_02FF,
        0.25f32.to_bits(),
        0xF000_0F08 | (0x27 << 18),
        0x00C4_0A00, // image_sample_lz 2D, rgba
    ];
    for ch in 0..4 {
        words.extend([0xE070_0000 | (4 * ch), 0x8003_0000 | ((10 + ch) << 8)]);
    }
    words.push(0xBF81_0000);
    let table = |slot, user_data| RootParam {
        root: RootType::Table,
        table_offset_dwords: 0,
        sgprs: 1,
        base_register: 0,
        user_data,
        slot,
    };
    let used = |kind, at, dwords, user_data, slot| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: at,
        lower_bound: 0,
        stride: 0,
        dwords,
        user_data,
        slot,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 16,
        layout: vec![table(0, 0), table(1, 2)],
        used: vec![
            used(ResourceType::Srv, 0, 8, 0, 0),
            used(ResourceType::Uav, 8, 4, 0, 0),
            used(ResourceType::Sampler, 0, 4, 2, 1),
        ],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 3 << 1,
            threads: [1, 1, 1],
        }),
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    }
}

pub fn sample_after_clear_and_copied_descriptors(host: &mut Host) -> Result<Option<String>> {
    let caps = host.capabilities();
    if !(caps.dynamic_rendering
        && caps.storage_array
        && caps.sampled_array
        && caps.vulkan_memory_model)
    {
        return Ok(Some(
            "dynamic rendering, shader memory model or descriptor indexing unavailable".into(),
        ));
    }
    let desc = TextureDesc {
        dimension: Dimension::Tex2d,
        width: 2,
        height: 2,
        depth_or_array: 1,
        mips: 1,
        format: 28,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    };
    let layout = Texture::new(&desc).unwrap().planes.remove(0).layout;
    let mut texture = |left: [u8; 4], right: [u8; 4]| -> Result<_> {
        let mut tiled = vec![0; layout.size as usize];
        layout
            .tile(
                &mut tiled,
                0,
                0,
                &[left, right, [0; 4], [0; 4]].concat(),
                8,
                16,
            )
            .unwrap();
        host.upload_color(&desc, 0, 0, &tiled)
    };
    let a = texture([255, 0, 0, 255], [0, 255, 0, 255])?;
    let b = texture([255, 255, 0, 255], [0, 0, 0, 255])?;
    let make_sampler = |address| {
        let mut words = [0; 27];
        words[6..9].copy_from_slice(&[address, 3, 3]);
        words
    };
    let clamp = host.sampler(&make_sampler(3))?;
    let repeat = host.sampler(&make_sampler(1))?;
    let shader = super::compute::emit_fixture(&sample_shader())?;
    let compiled = host.translate_compute(&shader)?;
    super::compute::validate(compiled.spirv())?;
    let pipeline = unsafe { host.compute_pipeline(compiled, 2, 1)? };
    let mut views = ViewHeap::new(1);
    let mut samplers = SamplerHeap::new(1);
    let mut view_record = [[0u8; 32]];
    let mut sampler_record = [[0u8; 16]];
    let red = [1u32, 0, 0, 1];
    let green = [0, 1, 0, 1];
    let blue = [0, 0, 1, 1];
    let yellow = [1, 1, 0, 1];
    let mut outputs = Vec::new();
    let unused = host.staging(16)?;
    let mut decoded = (0, 0);
    // Submit without draining between the clear, record changes and dispatches.
    for (i, (image_id, sampler_id, want)) in
        [(0, 0, green), (0, 0, blue), (0, 1, red), (1, 1, yellow)]
            .into_iter()
            .enumerate()
    {
        if i == 1 {
            host.clear_color(
                &a,
                vk::Rect2D {
                    offset: vk::Offset2D { x: 1, y: 0 },
                    extent: vk::Extent2D {
                        width: 1,
                        height: 1,
                    },
                },
                [0., 0., 1., 1.],
            )?;
        }
        view_record[0][4] = image_id;
        sampler_record[0][4] = sampler_id;
        views.sync(0, &view_record, 1, |r| {
            decoded.0 += 1;
            Ok([&a, &b][r[4] as usize].clone())
        })?;
        samplers.sync(0, &sampler_record, 1, |r| {
            decoded.1 += 1;
            Ok([&clamp, &repeat][r[4] as usize].clone())
        })?;
        let output = host.staging(16)?;
        let image = views.get(0).unwrap().0.clone();
        let heaps = Heaps {
            buffers: &[unused.clone(), output.clone()],
            images: &[image, b.clone()],
            samplers: std::slice::from_ref(samplers.get(0).unwrap().0),
        };
        let roots = BTreeMap::from([(0, Root::Table(0)), (1, Root::SamplerTable(0))]);
        unsafe {
            host.dispatch(&pipeline, &roots, &heaps, [1, 1, 1])?;
        }
        outputs.push((output, want));
    }
    ensure!(decoded == (2, 2) && views.get(0).unwrap().1 == 2 && samplers.get(0).unwrap().1 == 2);
    for (output, want) in outputs {
        let mut bytes = [0; 16];
        host.read(&output, &mut bytes)?;
        let actual: Vec<_> = bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        ensure!(
            actual == want.map(|x| x as f32),
            "sample {actual:?}, expected {want:?}"
        );
    }
    let rejected = views.sync(0, &view_record, 2, |_| {
        anyhow::bail!("unreadable remapped record")
    });
    ensure!(rejected.is_err() && views.get(0).unwrap().1 == 2);
    views.sync(0, &view_record, 2, |_| Ok(b.clone()))?;
    ensure!(views.get(0).unwrap().1 == 3);
    Ok(None)
}
