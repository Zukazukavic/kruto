//! Typed SRV and subresource probes through VIctory's ordinary console device and list vtables.
use super::*;
use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};

struct Probe {
    format: u32,
    view_format: u32,
    view_dimension: u32,
    dimension: Dimension,
    layers: u32,
    shader_dimension: u32,
    coordinates: &'static [f32],
}
impl Probe {
    fn for_name(name: &str) -> Result<Self> {
        let mut p = Self {
            format: 28,
            view_format: 28,
            view_dimension: 4,
            dimension: Dimension::Tex2d,
            layers: 1,
            shader_dimension: 1,
            coordinates: &[0.25, 0.25],
        };
        match name {
            "wrong-image-type" => p.view_format = 30,
            "cpu-edit" => {}
            "xor" => {
                p.coordinates = &[0., 0.];
            }
            "half" | "rgb10" | "rgb11" | "bc1" | "bc2" | "bc3" | "bc4" | "bc5" | "bc6h" | "bc7"
            | "depth" | "d16" | "d24s8" | "d32s8" => {
                (p.format, p.view_format) = match name {
                    "half" => (10, 10),
                    "rgb10" => (24, 24),
                    "rgb11" => (26, 26),
                    "bc1" => (71, 71),
                    "bc2" => (74, 74),
                    "bc3" => (77, 77),
                    "bc4" => (80, 80),
                    "bc5" => (83, 83),
                    "bc6h" => (95, 95),
                    "bc7" => (98, 98),
                    "d16" => (55, 56),
                    "d24s8" => (45, 46),
                    "d32s8" => (20, 21),
                    _ => (40, 41),
                };
            }
            "array" => {
                p.layers = 4;
                p.view_dimension = 5;
                p.shader_dimension = 5;
                p.coordinates = &[0.25, 0.25, 0.];
            }
            "cube" => {
                p.layers = 6;
                p.view_dimension = 9;
                p.shader_dimension = 3;
                p.coordinates = &[1.5, 1.5, 0.];
            }
            "volume" => {
                p.layers = 4;
                p.view_dimension = 8;
                p.shader_dimension = 2;
                p.dimension = Dimension::Tex3d;
                p.coordinates = &[0.25, 0.25, 0.875];
            }
            _ => anyhow::bail!("unknown image probe {name}"),
        }
        Ok(p)
    }
    fn storage(&self) -> Result<Vec<u8>> {
        let td = TextureDesc {
            dimension: self.dimension,
            width: 8,
            height: 8,
            depth_or_array: self.layers,
            mips: 2,
            format: self.format,
            samples: 1,
            swizzle: Swizzle::SW_4KB_S,
        };
        let t = Texture::new(&td).map_err(|e| anyhow::anyhow!("generated image layout: {e:?}"))?;
        let mut bytes = vec![0; t.size as usize];
        let plane = &t.planes[0];
        let l = &plane.layout;
        let slices = if self.dimension == Dimension::Tex3d {
            1
        } else {
            self.layers
        };
        for layer in 0..slices {
            for (m, level) in l.mips.iter().enumerate() {
                let mut linear = Vec::new();
                for z in 0..level.depth {
                    let element = match self.format {
                        26 => (((if m == 0 { 14 } else { 16 }) << 6) | (15 << 17) | (13u32 << 27))
                            .to_le_bytes()
                            .to_vec(),
                        55 => (if m == 0 { 13107u16 } else { 52428 })
                            .to_le_bytes()
                            .to_vec(),
                        20 => (if m == 0 { 0.25f32 } else { 0.75 }).to_le_bytes().to_vec(),
                        45 => (if m == 0 { 0x00333333u32 } else { 0x00cccccc })
                            .to_le_bytes()
                            .to_vec(),
                        74 | 77 | 80 | 83 | 95 | 98 => compressed_block(self.format, m != 0),
                        10 => [
                            if m == 0 { 0x3800u16 } else { 0x3400 },
                            0xbc00,
                            0x4000,
                            0x3c00,
                        ]
                        .into_iter()
                        .flat_map(u16::to_le_bytes)
                        .collect(),
                        24 => (0xc0000000u32 | if m == 0 { 310 } else { 817 })
                            .to_le_bytes()
                            .to_vec(),
                        71 => [if m == 0 { 0xf800u16 } else { 0x07e0 }, 0, 0, 0]
                            .into_iter()
                            .flat_map(u16::to_le_bytes)
                            .collect(),
                        40 => (if m == 0 { 0.25f32 } else { 0.75 }).to_le_bytes().to_vec(),
                        _ => vec![(16 * layer + 3 * m as u32 + 17 * z) as u8, 32, 0, 255],
                    };
                    for _ in 0..level.width * level.height {
                        linear.extend_from_slice(&element);
                    }
                }
                let pitch = level.width as usize * l.desc.element_bytes as usize;
                l.tile(
                    &mut bytes[plane.offset as usize..],
                    m as u32,
                    layer,
                    &linear,
                    pitch,
                    pitch * level.height as usize,
                )
                .map_err(|e| anyhow::anyhow!("tile test image: {e:?}"))?;
            }
        }
        Ok(bytes)
    }
    fn expected(&self, pass: u32) -> [f32; 4] {
        match self.format {
            10 => [if pass == 0 { 0.5 } else { 0.25 }, -1., 2., 1.],
            24 => [(if pass == 0 { 310. } else { 817. }) / 1023., 0., 0., 1.],
            71 => {
                if pass == 0 {
                    [1., 0., 0., 1.]
                } else {
                    [0., 1., 0., 1.]
                }
            }
            26 => [if pass == 0 { 0.5 } else { 2. }, 1., 0.25, 1.],
            55 | 45 => [if pass == 0 { 0.2 } else { 0.8 }, 0., 0., 1.],
            74 => [1., 0., 0., if pass == 0 { 4. / 15. } else { 12. / 15. }],
            77 => [1., 0., 0., if pass == 0 { 64. / 255. } else { 192. / 255. }],
            80 => [if pass == 0 { 64. / 255. } else { 192. / 255. }, 0., 0., 1.],
            83 => [
                64. / 255.,
                if pass == 0 { 64. / 255. } else { 192. / 255. },
                0.,
                1.,
            ],
            95 => [if pass == 0 { 0. } else { 65504. }, 0., 0., 1.],
            98 => [
                if pass == 0 { 64. / 255. } else { 248. / 255. },
                32. / 255.,
                14. / 255.,
                254. / 255.,
            ],
            40 | 20 => [if pass == 0 { 0.25 } else { 0.75 }, 0., 0., 1.],
            _ => {
                let n = match self.view_dimension {
                    5 => 16 * pass,
                    8 => 3 * pass + 17 * (if pass == 0 { 3 } else { 1 }),
                    _ => 3 * pass,
                };
                [n as f32 / 255., 32. / 255., 0., 1.]
            }
        }
    }
}

/// # Safety
/// `dev` must be a live console device. `base` contains PAGES writable console pages.
pub unsafe fn run(
    dev: Object,
    base: usize,
    serialize: Serialize,
    name: &str,
    series_s: bool,
) -> Result<Option<Vec<u8>>> {
    let p = Probe::for_name(name)?;
    let mut features = [p.format, 0, 0];
    succeeded(method!(dev,13,u32,*mut u32,u32=>i32)(
        dev,
        3,
        features.as_mut_ptr(),
        12,
    ))?;
    if features[1] & D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 as u32 == 0 {
        return Ok(None);
    }
    let xor = name == "xor";
    // On 64K_R_X the element at (0,0) has no coordinate bits. Its
    // byte offset is the pipe/bank part of the guest VA (addrlib).
    let address = if xor { base + 0x1100 } else { base };
    let x_offset = address & 0x9f00;
    let s_offset = address & 0xe700;
    let expected_at = address + if series_s { s_offset } else { x_offset };
    let control_at = address + if series_s { x_offset } else { s_offset };
    let initial = [171u8, 49, 113, 255];
    let poison = [11u8, 97, 193, 255];
    if xor {
        ensure!(expected_at != control_at);
        unsafe {
            ptr::write_bytes(address as *mut u8, 0x42, PAGE);
            ptr::copy_nonoverlapping(initial.as_ptr(), expected_at as *mut u8, 4);
            ptr::copy_nonoverlapping(poison.as_ptr(), control_at as *mut u8, 4);
        }
    } else {
        let packed = p.storage()?;
        ensure!(packed.len() <= 6 * PAGE, "test image exceeds allocation");
        unsafe {
            ptr::copy_nonoverlapping(packed.as_ptr(), address as *mut u8, packed.len());
        }
    }
    let output = (base + 8 * PAGE) as u64;
    let views = (base + 7 * PAGE) as u64;
    let sampler = views + 2048;
    let create = method!(dev,133,u64,*const D3D12_RESOURCE_DESC,u32,*const c_void,*const Guid,*mut Object=>i32);
    let shape = D3D12_RESOURCE_DESC {
        Dimension: if p.dimension == Dimension::Tex3d {
            D3D12_RESOURCE_DIMENSION_TEXTURE3D
        } else {
            D3D12_RESOURCE_DIMENSION_TEXTURE2D
        },
        Width: if xor { 128 } else { 8 },
        Height: if xor { 128 } else { 8 },
        DepthOrArraySize: p.layers as u16,
        MipLevels: if xor { 1 } else { 2 },
        Format: DXGI_FORMAT(p.format as i32),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT((0x100 | if xor { 27 } else { Swizzle::SW_4KB_S.0 }) as i32),
        Flags: D3D12_RESOURCE_FLAGS(if matches!(p.format, 20 | 40 | 45 | 55) {
            2
        } else {
            i32::from(xor)
        }),
        ..Default::default()
    };
    let texture = made(|o| create(dev, address as u64, &shape, 0, ptr::null(), &IUNK, o))?;
    let buffer = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: PAGE as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: shape.SampleDesc,
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let out = made(|o| create(dev, output, &buffer, 0, ptr::null(), &IUNK, o))?;
    let heap = |kind, count, at, step| {
        made(|o| {
            method!(dev,14,*const PlacedHeap,*const Guid,*mut Object=>i32)(
                dev,
                &PlacedHeap {
                    desc: [kind, count, 1, 0],
                    at,
                    size: u64::from(count) * step,
                },
                &IUNK,
                o,
            )
        })
    };
    let vh = heap(0, 2, views, 32)?;
    let sh = heap(1, 1, sampler, 16)?;
    let mut uav = [0; 10];
    uav[0] = 39;
    uav[1] = 1;
    uav[4] = 4;
    uav[8] = 1;
    method!(dev,19,Object,Object,*const [u32;10],u64=>())(
        dev,
        out.0,
        ptr::null(),
        &uav,
        views + 32,
    );
    let mut sw = [0; 27];
    sw[6..9].fill(3);
    method!(dev,61,*const [u32;27],u64=>())(dev, &sw, sampler);
    let rtv = views + 4096;
    let _targets = if xor {
        let h = PlacedHeap {
            desc: [2, 1, 0, 0],
            at: rtv,
            size: 128,
        };
        let heap = made(|o| {
            method!(dev,14,*const PlacedHeap,*const Guid,*mut Object=>i32)(dev, &h, &IUNK, o)
        })?;
        method!(dev,20,Object,*const [u32;6],u64=>())(dev, texture.0, ptr::null(), rtv);
        Some(heap)
    } else {
        None
    };
    let root = root_signature(dev, serialize, RootSpec::Sample)?;
    let shader = sample_points(p.shader_dimension, &[p.coordinates])?;
    let mut stream = Stream(vec![]);
    stream.put(0, 8, root.0);
    stream.put(
        6,
        8,
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: shader.as_ptr().cast(),
            BytecodeLength: shader.len(),
        },
    );
    let pipeline = made(|o| {
        method!(dev,86,*const StreamDesc,*const Guid,*mut Object=>i32)(
            dev,
            &StreamDesc {
                len: stream.0.len() * 8,
                data: stream.0.as_ptr(),
            },
            &IUNK,
            o,
        )
    })?;
    let q = made(|o| {
        method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, o)
    })?;
    let a = made(|o| method!(dev,9,u32,*const Guid,*mut Object=>i32)(dev, 0, &IUNK, o))?;
    let fence =
        made(|o| method!(dev,36,u64,u32,*const Guid,*mut Object=>i32)(dev, 0, 0, &IUNK, o))?;
    let mut result = Vec::new();
    for pass in 0..2 {
        let mut view = [0; 10];
        view[..3].copy_from_slice(&[p.view_format, p.view_dimension, 5768]);
        view[4] = if xor { 0 } else { pass };
        view[5] = 1;
        if name == "cpu-edit" {
            view[4] = 0;
            if pass == 1 {
                // A storage worker can write title bytes without a descriptor or resource call.
                let len = p.storage()?.len();
                let dst = unsafe { std::slice::from_raw_parts_mut(address as *mut u8, len) };
                for pixel in dst.chunks_exact_mut(4) {
                    pixel.copy_from_slice(&[127, 43, 189, 255]);
                }
            }
        }
        if p.view_dimension == 5 {
            view[4] = 0;
            view[6] = pass;
            view[7] = 1;
        }
        method!(dev,18,Object,*const [u32;10],u64=>())(dev, texture.0, &view, views);
        let list = made(|o| {
            method!(dev,12,u32,u32,Object,Object,*const Guid,*mut Object=>i32)(
                dev, 0, 0, a.0, pipeline.0, &IUNK, o,
            )
        })?;
        let l = list.0;
        if xor && pass == 1 {
            method!(l,52,u64,*const [f32;4],u32,*const [i32;4]=>())(
                l,
                rtv,
                &[0., 1., 0., 1.],
                1,
                &[0, 0, 1, 1],
            );
        }
        method!(l,33,Object=>())(l, root.0);
        method!(l,32,u32,*const Object=>())(l, 2, [vh.0, sh.0].as_ptr());
        let bind = method!(l,35,u32,u64=>());
        bind(l, 0, views);
        bind(l, 1, sampler);
        unsafe {
            ptr::write_bytes(output as *mut u8, 0x7f, 16);
        }
        method!(l,14,u32,u32,u32=>())(l, 1, 1, 1);
        succeeded(method!(l,9,=>i32)(l))?;
        method!(q.0,10,u32,*const Object=>())(q.0, 1, &l);
        succeeded(method!(q.0,14,Object,u64=>i32)(
            q.0,
            fence.0,
            1 + u64::from(pass),
        ))?;
        fence_wait(fence.0, 1 + u64::from(pass))?;
        let rgba = unsafe { std::slice::from_raw_parts(output as *const f32, 4) };
        let expected = if xor {
            let want = if pass == 0 { initial } else { [0, 255, 0, 255] };
            ensure!(
                unsafe { std::slice::from_raw_parts(expected_at as *const u8, 4) } == want
                    && unsafe { std::slice::from_raw_parts(control_at as *const u8, 4) } == poison,
                "XOR render writeback missed the addressed texel"
            );
            want.map(|b| f32::from(b) / 255.)
        } else if name == "cpu-edit" && pass == 1 {
            [127. / 255., 43. / 255., 189. / 255., 1.]
        } else {
            p.expected(pass)
        };
        ensure!(
            rgba.iter()
                .zip(expected)
                .all(|(&v, w)| (v - w).abs() < 0.00001),
            "console image {name}, pass {pass}: {rgba:?}, expected {expected:?}"
        );
        for v in rgba {
            result.extend(v.to_le_bytes());
        }
    }
    Ok(Some(result))
}

// Constant endpoint blocks. BC6H mode 11 endpoint order and BC7 mode 6
// follow the field layouts in VIctory's GPL victory-formats/bcpack.rs.
fn compressed_block(format: u32, second: bool) -> Vec<u8> {
    let alpha = if second { 192 } else { 64 };
    let bc4 = |v| [v, 0, 0, 0, 0, 0, 0, 0];
    let red565 = [0, 0xf8, 0, 0, 0, 0, 0, 0];
    match format {
        74 => [[if second { 0xcc } else { 0x44 }; 8], red565].concat(),
        77 => [bc4(alpha), red565].concat(),
        80 => bc4(alpha).to_vec(),
        83 => [bc4(64), bc4(alpha)].concat(),
        95 => {
            let r = if second { 1023u128 } else { 0 };
            (3 | r << 5 | r << 35).to_le_bytes().to_vec()
        }
        98 => {
            let mut bits = 1u128 << 6;
            let mut at = 7;
            for c in [if second { 124u8 } else { 32 }, 16, 7, 127] {
                for _ in 0..2 {
                    bits |= u128::from(c) << at;
                    at += 7;
                }
            }
            bits.to_le_bytes().to_vec()
        }
        _ => unreachable!(),
    }
}
