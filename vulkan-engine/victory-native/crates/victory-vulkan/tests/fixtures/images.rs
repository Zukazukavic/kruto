use anyhow::{Result, ensure};
use ash::vk;
use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
use victory_vulkan::Host;

pub fn detiled_mip_survives_attachment_clear(host: &mut Host) -> Result<Option<String>> {
    if !host.capabilities().dynamic_rendering {
        return Ok(Some("dynamic rendering unavailable".into()));
    }
    let desc = TextureDesc {
        dimension: Dimension::Tex2d,
        width: 137,
        height: 93,
        depth_or_array: 2,
        mips: 3,
        format: 28,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    };
    let layout = Texture::new(&desc).unwrap().planes.remove(0).layout;
    let mut tiled = vec![0xe7; layout.size as usize];
    let mut levels = Vec::new();
    for slice in 0..2 {
        for mip in 0..3 {
            let level = layout.mips[mip];
            let row = level.width as usize * 4;
            let size = row * level.height as usize;
            let data: Vec<_> = (0..size)
                .map(|i| ((i / row * 53 + i % row * 17 + mip * 29 + slice * 37) % 251) as u8)
                .collect();
            layout
                .tile(&mut tiled, mip as u32, slice as u32, &data, row, size)
                .unwrap();
            levels.push(data);
        }
    }
    for (mip, slice) in [(0, 0), (1, 1), (2, 0)] {
        let image = host.upload_color(&desc, mip, slice, &tiled)?;
        let mut expect = levels[(slice * 3 + mip) as usize].clone();
        ensure!(
            host.read_color(&image)? == expect,
            "tiled mip or array slice differed"
        );
        let rect = vk::Rect2D {
            offset: vk::Offset2D { x: 3, y: 2 },
            extent: vk::Extent2D {
                width: 14,
                height: 7,
            },
        };
        for rgba in [[1., 0., 1., 1.], [0., 1., 0., 1.]] {
            host.clear_color(&image, rect, rgba)?;
            let color = rgba.map(|v| (v * 255.) as u8);
            for y in 2..9 {
                for x in 3..17 {
                    let i = 4 * (y * layout.mips[mip as usize].width as usize + x);
                    expect[i..i + 4].copy_from_slice(&color);
                }
            }
            ensure!(
                host.read_color(&image)? == expect,
                "clear changed the wrong pixels"
            );
        }
    }
    Ok(None)
}
