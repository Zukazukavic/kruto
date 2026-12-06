//! Synthetic console streams. CreatePipelineState at the console's vtable
//! slot 86 owns and parses the caller's stream before its storage is dropped.
use anyhow::{Result, ensure};
use std::ptr;
use victory_gpu::{device, object::Object};
use victory_vulkan::{Capabilities, FormatSupport};
use victory_vulkan_client::{
    State,
    workload::raster::{Geometry, render},
};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
type Obj = *const Object;
struct TestedDevice {
    raw: Obj,
    caps: Capabilities,
    formats: Vec<FormatSupport>,
}
impl TestedDevice {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn format_support(&self, dxgi: u32) -> FormatSupport {
        self.formats.get(dxgi as usize).copied().unwrap_or_default()
    }
}
unsafe fn method<T: Copy>(object: Obj, slot: usize) -> T {
    let table = unsafe { object.cast::<*const usize>().read() };
    unsafe { std::mem::transmute_copy(&*table.add(slot)) }
}
fn pixels(host: &mut TestedDevice, state: &State) -> Result<Vec<Vec<u8>>> {
    passes(host, state, None)
}
fn passes(host: &mut TestedDevice, state: &State, before: Option<&State>) -> Result<Vec<Vec<u8>>> {
    let positions = [-1., -1., 0.5, 1., -1., 3., 0.5, 1., 3., -1., 0.5, 1.];
    let (stride, data) = if state.vertex_format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        (
            8,
            [
                0xbc00u16, 0xbc00, 0x3800, 0x3c00, 0xbc00, 0x4200, 0x3800, 0x3c00, 0x4200, 0xbc00,
                0x3800, 0x3c00,
            ]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
        )
    } else {
        (
            16,
            positions.into_iter().flat_map(f32::to_le_bytes).collect(),
        )
    };
    geometry(host, state, 3, 4, 3, stride, &data, before)
}
#[allow(clippy::too_many_arguments)]
fn geometry(
    host: &mut TestedDevice,
    state: &State,
    ty: u32,
    topology: u32,
    count: u32,
    stride: u32,
    data: &[u8],
    before: Option<&State>,
) -> Result<Vec<Vec<u8>>> {
    let dev = host.raw;
    unsafe {
        render(
            dev.cast(),
            state,
            before,
            Geometry {
                topology_type: ty,
                topology,
                count,
                stride,
                vertices: data,
                indices: None,
            },
        )
    }
}
#[derive(Clone, Copy, Debug)]
enum Case {
    WriteMask,
    DepthCompare,
    DepthWrite,
    DepthBounds,
    StencilCompare,
    StencilReplace,
    StencilWriteMask,
    MsaaResolve,
    IndependentBlend,
    TargetMask,
    LogicOp,
    Cull,
    Conservative,
    Fill,
    HalfVertices,
    TriangleFan,
    Quads,
    QuadStrip,
    LineLoop,
    Rectangles,
    VertexFormatBits,
    FormatQuery,
    VertexType,
    StripRestart,
    TypedVertex(u32),
    FenceValueWrites,
    TitleMethods,
}
use Case::*;
const CASES: &[(&str, Case)] = &[
    ("write_mask", WriteMask),
    ("depth_compare", DepthCompare),
    ("depth_write", DepthWrite),
    ("depth_bounds", DepthBounds),
    ("stencil_compare", StencilCompare),
    ("stencil_replace", StencilReplace),
    ("stencil_write_mask", StencilWriteMask),
    ("msaa_resolve", MsaaResolve),
    ("independent_blend", IndependentBlend),
    ("target_mask", TargetMask),
    ("logic_op", LogicOp),
    ("cull", Cull),
    ("conservative", Conservative),
    ("fill", Fill),
    ("half_vertices", HalfVertices),
    ("triangle_fan", TriangleFan),
    ("quads", Quads),
    ("quad_strip", QuadStrip),
    ("line_loop", LineLoop),
    ("rectangles", Rectangles),
    ("vertex_format_bits", VertexFormatBits),
    ("format_query", FormatQuery),
    ("vertex_type_refusal", VertexType),
    ("strip_restart", StripRestart),
    ("vertex_rgb32f", TypedVertex(6)),
    ("vertex_rg32f", TypedVertex(16)),
    ("vertex_r32f", TypedVertex(41)),
    ("vertex_rg16f", TypedVertex(34)),
    ("vertex_r16f", TypedVertex(54)),
    ("vertex_rgba16_unorm", TypedVertex(11)),
    ("vertex_rg16_unorm", TypedVertex(35)),
    ("vertex_r16_unorm", TypedVertex(56)),
    ("vertex_rgba16_snorm", TypedVertex(13)),
    ("vertex_rg16_snorm", TypedVertex(37)),
    ("vertex_r16_snorm", TypedVertex(58)),
    ("vertex_rg8_unorm", TypedVertex(49)),
    ("vertex_r8_unorm", TypedVertex(61)),
    ("vertex_rg8_snorm", TypedVertex(51)),
    ("vertex_r8_snorm", TypedVertex(63)),
    ("vertex_bgra8_unorm", TypedVertex(87)),
    ("vertex_rgb10a2_unorm", TypedVertex(24)),
    // Last: a failure here may poison the queue.
    ("fence_value_writes", FenceValueWrites),
    ("title_methods", TitleMethods),
];
fn supported(case: Case, h: &TestedDevice) -> bool {
    if matches!(case, FormatQuery | FenceValueWrites | TitleMethods) {
        return true;
    }
    h.capabilities().dynamic_rendering
        && h.format_support(28).color
        && h.format_support(2).vertex
        && match case {
            DepthBounds => h.capabilities().depth_bounds && h.format_support(40).depth,
            DepthCompare | DepthWrite => h.format_support(40).depth,
            StencilCompare | StencilReplace | StencilWriteMask => h.format_support(45).depth,
            IndependentBlend | TargetMask => {
                h.capabilities().independent_blend && h.format_support(28).blend
            }
            LogicOp => h.capabilities().logic_op,
            Fill => h.capabilities().non_solid,
            Conservative => h.capabilities().conservative,
            TypedVertex(f) => h.format_support(f).vertex,
            HalfVertices => h.format_support(10).vertex,
            VertexFormatBits => h.format_support(28).vertex && h.format_support(31).vertex,
            MsaaResolve => h.format_support(28).samples & 4 != 0,
            Rectangles => h.capabilities().geometry,
            _ => true,
        }
}
fn main() -> Result<()> {
    let mut dev = ptr::null();
    let hr = unsafe {
        victory_gpu::vulkan::create_device(
            ptr::null(),
            &device::CHECKED_VERSION,
            &device::IID,
            &mut dev,
        )
    };
    let mut host = if hr == 0 {
        Some(TestedDevice {
            raw: dev,
            caps: victory_gpu::vulkan::runtime::capabilities()?,
            formats: (0..=115)
                .map(victory_gpu::vulkan::runtime::format_support)
                .collect::<Result<Vec<_>>>()?,
        })
    } else {
        ensure!(
            victory_gpu::vulkan::unsupported_counts()
                .contains_key("device/no matching Vulkan device"),
            "failed to create console device: {hr:#x}"
        );
        None
    };
    let (mut passed, mut failed, mut skipped) = (0, 0, 0);
    for &(name, case) in CASES {
        let Some(h) = host.as_mut() else {
            println!("SKIP console_stream_{name}: no matching device");
            skipped += 1;
            continue;
        };
        if !supported(case, h) {
            println!(
                "SKIP console_stream_{name}: requested format, sample count or pipeline feature unavailable"
            );
            skipped += 1;
            continue;
        }
        match run(h, case) {
            Ok(()) => {
                println!("PASS console_stream_{name}");
                passed += 1;
            }
            Err(e) => {
                eprintln!("FAIL console_stream_{name}: {e:#}");
                failed += 1;
            }
        }
    }
    println!("Console stream tests: {passed} passed, {failed} failed, {skipped} skipped");
    ensure!(failed == 0, "one or more stream tests failed");
    Ok(())
}
fn check(p: &[u8], rgba: [u8; 4]) -> Result<()> {
    let v = &p[4 * (8 * 16 + 7)..][..4];
    ensure!(
        v.iter().zip(rgba).all(|(&a, b)| a.abs_diff(b) <= 1),
        "center {v:?}, expected {rgba:?}"
    );
    Ok(())
}
const RED: [u8; 4] = [255, 0, 0, 128];
fn run(h: &mut TestedDevice, case: Case) -> Result<()> {
    let dev = h.raw;
    let mut s = State::default();
    match case {
        TypedVertex(f) => typed_vertex(h, f)?,
        FenceValueWrites => fence_value_writes(h)?,
        TitleMethods => title_methods(h)?,
        StripRestart => strip_restart(h)?,
        VertexType => {
            check(&pixels(h, &s)?[0], RED)?;
            let before = victory_gpu::vulkan::unsupported_counts()
                .get("pipeline/vertex-component-type")
                .copied()
                .unwrap_or_default();
            s.vertex_format = DXGI_FORMAT_R32G32B32A32_UINT;
            // The pipeline is handed out without a plan (a failed creation stops the title)
            // and its draw is left out: nothing red.
            let drawn = pixels(h, &s);
            ensure!(
                drawn.as_ref().map_or(true, |p| check(&p[0], RED).is_err())
                    && victory_gpu::vulkan::unsupported_counts()
                        .get("pipeline/vertex-component-type")
                        == Some(&(before + 1)),
                "integer input was supplied to a float vertex shader"
            );
        }
        FormatQuery => {
            let get: extern "win64" fn(Obj, u32, *mut u32, u32) -> i32 = unsafe { method(dev, 13) };
            for (fmt, want) in [(28, true), (0xffff, false)] {
                let mut data = [fmt, 0, 0];
                ensure!(get(dev, 3, data.as_mut_ptr(), 12) == 0);
                ensure!((data[1] & D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 as u32 != 0) == want);
            }
            for n in [1, 3, 4] {
                let mut data = [28, n, 0, u32::MAX];
                ensure!(get(dev, 4, data.as_mut_ptr(), 16) == 0);
                ensure!(
                    data[3]
                        == u32::from(n.is_power_of_two() && h.format_support(28).samples & n != 0)
                );
            }
        }
        WriteMask => {
            check(&pixels(h, &s)?[0], RED)?;
            s.blend.RenderTarget[0].RenderTargetWriteMask = 1;
            check(&pixels(h, &s)?[0], [255, 0, 0, 0])?;
        }
        DepthBounds => {
            s.depth_format = DXGI_FORMAT_D32_FLOAT;
            // The attachment is initialized to 1. The bounds compare the
            // stored depth, independently of the incoming fragment depth.
            s.depth_bounds = Some([0.75, 1.]);
            check(&pixels(h, &s)?[0], RED)?;
            s.depth_bounds = Some([0., 0.75]);
            check(&pixels(h, &s)?[0], [0; 4])?;
        }
        DepthCompare | DepthWrite => {
            s.depth_format = DXGI_FORMAT_D32_FLOAT;
            s.depth.DepthEnable = true.into();
            if matches!(case, DepthCompare) {
                check(&pixels(h, &s)?[0], RED)?;
                s.depth.DepthFunc = D3D12_COMPARISON_FUNC_GREATER;
                check(&pixels(h, &s)?[0], [0; 4])?;
            } else {
                let mut first = s.clone();
                first.blend.RenderTarget[0].RenderTargetWriteMask = 0;
                check(&passes(h, &s, Some(&first))?[0], [0; 4])?;
                first.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
                check(&passes(h, &s, Some(&first))?[0], RED)?;
            }
        }
        StencilCompare | StencilReplace | StencilWriteMask => {
            s.depth_format = DXGI_FORMAT_D24_UNORM_S8_UINT;
            s.depth.StencilEnable = true.into();
            if matches!(case, StencilCompare) {
                check(&pixels(h, &s)?[0], RED)?;
                s.depth.FrontFace.StencilFunc = D3D12_COMPARISON_FUNC_NEVER;
                s.depth.BackFace = s.depth.FrontFace;
                check(&pixels(h, &s)?[0], [0; 4])?;
            } else {
                let mut first = s.clone();
                first.blend.RenderTarget[0].RenderTargetWriteMask = 0;
                first.depth.FrontFace.StencilPassOp = D3D12_STENCIL_OP_REPLACE;
                first.depth.BackFace = first.depth.FrontFace;
                s.depth.FrontFace.StencilFunc = D3D12_COMPARISON_FUNC_EQUAL;
                s.depth.BackFace = s.depth.FrontFace;
                check(&passes(h, &s, Some(&first))?[0], RED)?;
                if matches!(case, StencilReplace) {
                    first.depth.FrontFace.StencilPassOp = D3D12_STENCIL_OP_KEEP;
                    first.depth.BackFace = first.depth.FrontFace;
                } else {
                    first.depth.StencilWriteMask = 0;
                }
                check(&passes(h, &s, Some(&first))?[0], [0; 4])?;
            }
        }
        MsaaResolve => {
            s.sample_mask = 1;
            check(&pixels(h, &s)?[0], RED)?;
            s.samples = 4;
            check(&pixels(h, &s)?[0], [64, 0, 0, 32])?;
        }
        IndependentBlend | TargetMask => {
            s.targets = 2;
            let p = pixels(h, &s)?;
            check(&p[0], RED)?;
            check(&p[1], [0, 255, 0, 128])?;
            let want = if matches!(case, IndependentBlend) {
                s.blend.RenderTarget[1].BlendEnable = true.into();
                [0, 128, 0, 128]
            } else {
                s.blend.RenderTarget[1].RenderTargetWriteMask = 8;
                [0, 0, 0, 128]
            };
            let p = pixels(h, &s)?;
            check(&p[0], RED)?;
            check(&p[1], want)?;
        }
        LogicOp => {
            s.blend.RenderTarget[0].LogicOpEnable = true.into();
            s.blend.RenderTarget[0].LogicOp = D3D12_LOGIC_OP_COPY;
            check(&pixels(h, &s)?[0], RED)?;
            s.blend.RenderTarget[0].LogicOp = D3D12_LOGIC_OP_COPY_INVERTED;
            check(&pixels(h, &s)?[0], [0, 255, 255, 127])?;
        }
        Cull => {
            s.raster.CullMode = D3D12_CULL_MODE_BACK;
            let a = pixels(h, &s)?;
            s.raster.FrontCounterClockwise = true.into();
            let b = pixels(h, &s)?;
            let mut red = [a[0][4 * (8 * 16 + 7)], b[0][4 * (8 * 16 + 7)]];
            red.sort();
            ensure!(red == [0, 255]);
        }
        Conservative => {
            // A triangle inside the pixel `check` reads (column 7, row 8 of 16: x and y from
            // -0.125 to 0) that misses its centre: drawn only with conservative rasterization.
            s.raster.CullMode = D3D12_CULL_MODE_NONE;
            let tiny = [-0.12f32, -0.01, 0.5, 1., -0.08, -0.01, 0.5, 1., -0.12, -0.05, 0.5, 1.];
            let data: Vec<u8> = tiny.into_iter().flat_map(f32::to_le_bytes).collect();
            check(&geometry(h, &s, 3, 4, 3, 16, &data, None)?[0], [0; 4])?;
            s.raster.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON;
            check(&geometry(h, &s, 3, 4, 3, 16, &data, None)?[0], RED)?;
        }
        Fill => {
            s.raster.FillMode = D3D12_FILL_MODE_WIREFRAME;
            check(&pixels(h, &s)?[0], [0; 4])?;
            s.raster.FillMode = D3D12_FILL_MODE_SOLID;
            check(&pixels(h, &s)?[0], RED)?;
        }
        HalfVertices => {
            s.vertex_format = DXGI_FORMAT_R16G16B16A16_FLOAT;
            check(&pixels(h, &s)?[0], RED)?;
            let point = [0; 24];
            check(&geometry(h, &s, 3, 4, 3, 8, &point, None)?[0], [0; 4])?;
        }
        VertexFormatBits => {
            let raw = [16, 16, 64, 255, 16, 240, 64, 255, 240, 16, 64, 255];
            s.vertex_format = DXGI_FORMAT_R8G8B8A8_UNORM;
            let a = geometry(h, &s, 3, 4, 3, 4, &raw, None)?.remove(0);
            s.vertex_format = DXGI_FORMAT_R8G8B8A8_SNORM;
            let b = geometry(h, &s, 3, 4, 3, 4, &raw, None)?.remove(0);
            ensure!(a.chunks_exact(4).any(|p| p[0] == 255) && b.iter().all(|&v| v == 0));
        }
        TriangleFan | Quads | QuadStrip | LineLoop | Rectangles => primitive(h, case)?,
    }
    Ok(())
}
fn primitive(h: &mut TestedDevice, case: Case) -> Result<()> {
    let state = State::default();
    let vertices = [
        [-0.75f32, 0.75],
        [-0.75, -0.75],
        [0.75, -0.75],
        [0.75, 0.75],
        [0.95, 0.75],
        [0.95, -0.75],
    ];
    let mut render = |ty, top, indices: &[usize]| {
        let data = indices
            .iter()
            .flat_map(|&i| [vertices[i][0], vertices[i][1], 0.5, 1.])
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        Ok::<_, anyhow::Error>(
            geometry(h, &state, ty, top, indices.len() as u32, 16, &data, None)?.remove(0),
        )
    };
    let quad = render(3, 4, &[0, 1, 2, 0, 2, 3])?;
    let tri = render(3, 4, &[0, 1, 2])?;
    ensure!(tri != quad);
    match case {
        TriangleFan => ensure!(render(3, 6, &[0, 1, 2, 3])? == quad),
        Quads => ensure!(render(32, 19, &[0, 1, 2, 3])? == quad),
        QuadStrip => {
            let actual = render(32, 20, &[0, 1, 3, 2, 4, 5])?;
            ensure!(
                actual == render(3, 4, &[0, 1, 2, 0, 2, 3, 3, 2, 5, 3, 5, 4])? && actual != quad
            );
        }
        LineLoop => {
            let closed = render(2, 18, &[0, 1, 2, 3])?;
            ensure!(
                closed == render(2, 2, &[0, 1, 1, 2, 2, 3, 3, 0])?
                    && closed != render(2, 3, &[0, 1, 2, 3])?
            );
        }
        Rectangles => ensure!(render(19, 17, &[0, 1, 2])? == quad),
        _ => unreachable!(),
    }
    Ok(())
}

fn typed_vertex(h: &mut TestedDevice, format: u32) -> Result<()> {
    let count = match format {
        41 | 54 | 56 | 58 | 61 | 63 => 1,
        16 | 34 | 35 | 37 | 49 | 51 => 2,
        6 => 3,
        _ => 4,
    };
    let points = [
        [0.125f32, 0.125, 0.5, 1.],
        [0.875, 0.125, 0.5, 1.],
        [0.125, 0.875, 0.5, 1.],
    ];
    let mut floats = Vec::new();
    let mut encoded = Vec::new();
    let (ty, top, n) = if count == 1 { (2, 2, 2) } else { (3, 4, 3) };
    for v in &points[..n] {
        let mut decoded = [0., 0., 0., 1.];
        let mut vertex = Vec::new();
        for i in 0..count {
            let f = v[i];
            decoded[i] = match format {
                6 | 16 | 41 => {
                    vertex.extend(f.to_le_bytes());
                    f
                }
                34 | 54 => {
                    let bits = match f {
                        0.125 => 0x3000u16,
                        0.875 => 0x3b00,
                        0.5 => 0x3800,
                        1. => 0x3c00,
                        _ => unreachable!(),
                    };
                    vertex.extend(bits.to_le_bytes());
                    f
                }
                11 | 35 | 56 => {
                    let x = (f * 65535.).round() as u16;
                    vertex.extend(x.to_le_bytes());
                    x as f32 / 65535.
                }
                13 | 37 | 58 => {
                    let x = ((f * 2. - 1.) * 32767.).round() as i16;
                    vertex.extend(x.to_le_bytes());
                    x as f32 / 32767.
                }
                51 | 63 => {
                    let x = ((f * 2. - 1.) * 127.).round() as i8;
                    vertex.push(x as u8);
                    f32::from(x) / 127.
                }
                49 | 61 | 87 => {
                    let x = (f * 255.).round() as u8;
                    vertex.push(x);
                    f32::from(x) / 255.
                }
                24 => {
                    let limit = if i == 3 { 3. } else { 1023. };
                    (f * limit).round() / limit
                }
                _ => unreachable!(),
            };
        }
        if format == 87 {
            vertex.swap(0, 2);
        }
        if format == 24 {
            let pack = |i: usize| (v[i] * 1023.).round() as u32;
            vertex.extend((pack(0) | (pack(1) << 10) | (pack(2) << 20) | (3 << 30)).to_le_bytes());
        }
        floats.extend(decoded.into_iter().flat_map(f32::to_le_bytes));
        encoded.extend(vertex);
    }
    let reference = State::default();
    let expected = geometry(h, &reference, ty, top, n as u32, 16, &floats, None)?.remove(0);
    let s = State {
        vertex_format: DXGI_FORMAT(format as i32),
        ..State::default()
    };
    let stride = encoded.len() / n;
    let render = |h: &mut TestedDevice, data: &[u8]| {
        geometry(h, &s, ty, top, n as u32, stride as u32, data, None)
    };
    let a = render(h, &encoded)?.remove(0);
    ensure!(
        a == expected && a.chunks_exact(4).any(|p| p[0] == 255),
        "vertex format {format} disagrees with float reference"
    );
    encoded.copy_within((n - 1) * stride.., 0);
    ensure!(
        a != render(h, &encoded)?.remove(0),
        "changed {format} vertex produced the same pixels"
    );
    Ok(())
}
fn strip_restart(h: &mut TestedDevice) -> Result<()> {
    let vertices = [
        [-0.95f32, -0.8],
        [-0.95, 0.8],
        [-0.45, 0.4],
        [0.45, -0.8],
        [0.45, 0.8],
        [0.95, 0.4],
    ];
    let mut bytes = vec![0u8; 65536 * 16];
    for (i, p) in vertices.iter().chain([[0.0, 0.8]].iter()).enumerate() {
        let i = if i == 6 { 65535 } else { i };
        let xyz = [p[0], p[1], 0.5, 1.];
        for (j, v) in xyz.into_iter().enumerate() {
            bytes[16 * i + j * 4..16 * i + j * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    let dev = h.raw;
    let draw = |cut: u32, top: u32, format: u32, indices: &[u32]| -> Result<Vec<u8>> {
        let data: Vec<u8> = if format == 57 {
            indices
                .iter()
                .flat_map(|&i| (i as u16).to_le_bytes())
                .collect()
        } else {
            indices.iter().flat_map(|i| i.to_le_bytes()).collect()
        };
        let state = State {
            strip_cut: cut,
            ..Default::default()
        };
        Ok(unsafe {
            render(
                dev.cast(),
                &state,
                None,
                Geometry {
                    topology_type: 3,
                    topology: top,
                    count: indices.len() as u32,
                    stride: 16,
                    vertices: &bytes,
                    indices: Some((format, &data)),
                },
            )?
        }
        .remove(0))
    };
    let reference = draw(0, 4, 57, &[0, 1, 2, 3, 4, 5])?;
    let stream = [0, 1, 2, 65535, 3, 4, 5];
    ensure!(draw(1, 5, 57, &stream)? == reference && draw(0, 5, 57, &stream)? != reference);
    ensure!(draw(2, 5, 42, &[0, 1, 2, u32::MAX, 3, 4, 5])? == reference);
    Ok(())
}

/// Bottom-of-pipe writes into a fence's value, whose address the console hands out (fence
/// method 12): each lands once the work recorded before it has run, and what waits for the
/// fence wakes then, as on the reference host (VIctory-NVIDIA PR #906). One queue waits for the
/// fence (queue Wait), a list on it waits for the memory value at the fence's address (WaitX),
/// and the CPU blocks on fences (SetEventOnCompletion without an event); the writes come from a
/// list on another queue, 64 bits and then the high 32.
fn fence_value_writes(h: &mut TestedDevice) -> Result<()> {
    use std::ffi::c_void;
    // IUnknown, which every object answers for.
    const IUNKNOWN: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];
    let iid = IUNKNOWN.as_ptr().cast::<c_void>();
    let dev = h.raw;
    let made = |hr: i32, o: Obj| -> Result<Obj> {
        ensure!(hr >= 0 && !o.is_null(), "console creation failed {hr:#x}");
        Ok(o)
    };
    let mut o = ptr::null();
    unsafe {
        type Fence = extern "win64" fn(Obj, u64, u32, *const c_void, *mut Obj) -> i32;
        type Queue = extern "win64" fn(Obj, *const [u32; 4], *const c_void, *mut Obj) -> i32;
        type Allocator = extern "win64" fn(Obj, u32, *const c_void, *mut Obj) -> i32;
        type List = extern "win64" fn(Obj, u32, u32, Obj, Obj, *const c_void, *mut Obj) -> i32;
        let fence = |o: &mut Obj| made(method::<Fence>(dev, 36)(dev, 0, 0, iid, o), *o);
        let (a, b, c) = (fence(&mut o)?, fence(&mut o)?, fence(&mut o)?);
        let queue = |o: &mut Obj| made(method::<Queue>(dev, 8)(dev, &[0; 4], iid, o), *o);
        let (q1, q2) = (queue(&mut o)?, queue(&mut o)?);
        let alloc = made(method::<Allocator>(dev, 9)(dev, 0, iid, &mut o), o)?;
        let list = |o: &mut Obj| made(method::<List>(dev, 12)(dev, 0, 0, alloc, ptr::null(), iid, o), *o);
        let address = |f: Obj| method::<extern "win64" fn(Obj) -> u64>(f, 12)(f);
        let completed = |f: Obj| method::<extern "win64" fn(Obj) -> u64>(f, 8)(f);
        let write64 = |l: Obj, at: u64, v: u64| method::<extern "win64" fn(Obj, u64, u64, u32, u32)>(l, 70)(l, at, v, 0, 0);
        let write32 = |l: Obj, at: u64, v: u32| method::<extern "win64" fn(Obj, u64, u32, u32, u32)>(l, 69)(l, at, v, 0, 0);
        let wait64 = |l: Obj, at: u64, reference: u64| {
            // D3D12_COMPARISON_FUNC_GREATER_EQUAL: the value against the reference.
            method::<extern "win64" fn(Obj, u64, u32, u64)>(l, 72)(l, at, 7, reference)
        };
        let close = |l: Obj| -> Result<()> {
            ensure!(method::<extern "win64" fn(Obj) -> i32>(l, 9)(l) >= 0, "close failed");
            Ok(())
        };
        let execute = |q: Obj, l: Obj| method::<extern "win64" fn(Obj, u32, *const Obj)>(q, 10)(q, 1, &l);
        let queue_wait = |q: Obj, f: Obj, v: u64| -> Result<()> {
            ensure!(method::<extern "win64" fn(Obj, Obj, u64) -> i32>(q, 15)(q, f, v) >= 0, "queue wait failed");
            Ok(())
        };
        // q2: after the fence's 5, b's 1; after the memory at a's value holds 9 or more, c's 1.
        queue_wait(q2, a, 5)?;
        let after_signal = list(&mut o)?;
        write64(after_signal, address(b), 1);
        close(after_signal)?;
        execute(q2, after_signal);
        let after_memory = list(&mut o)?;
        wait64(after_memory, address(a), 9);
        write64(after_memory, address(c), 1);
        close(after_memory)?;
        execute(q2, after_memory);
        ensure!(completed(b) == 0 && completed(c) == 0, "q2 ran ahead of its waits");
        // q1: a's value from a list, 64 bits, then the high half.
        let writer = list(&mut o)?;
        write64(writer, address(a), 5);
        write64(writer, address(a), 9);
        write32(writer, address(a) + 4, 2);
        close(writer)?;
        execute(q1, writer);
        // Blocking waits (null event), on a thread of their own so a missed wake fails the
        // case instead of hanging it.
        let (send, done) = std::sync::mpsc::channel();
        let fences = [(c as usize, 1u64), (b as usize, 1), (a as usize, 2 << 32 | 9)];
        std::thread::spawn(move || {
            for (f, v) in fences {
                let f = f as Obj;
                let wait = method::<extern "win64" fn(Obj, u64, *mut c_void) -> i32>(f, 9);
                let _ = send.send(wait(f, v, ptr::null_mut()));
            }
        });
        for _ in fences {
            let hr = done
                .recv_timeout(std::time::Duration::from_secs(60))
                .map_err(|_| anyhow::anyhow!("a fence written by a list never woke its waiter"))?;
            ensure!(hr >= 0, "blocking fence wait returned {hr:#x}");
        }
        ensure!(
            completed(a) == 2 << 32 | 9 && completed(b) == 1 && completed(c) == 1,
            "fence values {:#x} {:#x} {:#x}",
            completed(a),
            completed(b),
            completed(c)
        );
        ensure!(victory_gpu::vulkan::healthy(), "the queue was poisoned");
        let release = |x: Obj| method::<extern "win64" fn(Obj) -> u32>(x, 2)(x);
        for x in [writer, after_memory, after_signal, alloc, q1, q2, a, b, c] {
            release(x);
        }
    }
    Ok(())
}

/// Device, queue and list methods the reference host installs and the title calls, which the
/// direct host's tables refused by poisoning the queue: they answer as on the reference host,
/// or are counted and left out, and the queue stays healthy. Query results and timestamps reach
/// a buffer in order.
fn title_methods(h: &mut TestedDevice) -> Result<()> {
    use std::ffi::c_void;
    const IUNKNOWN: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];
    let iid = IUNKNOWN.as_ptr().cast::<c_void>();
    let dev = h.raw;
    let counted = |name: &str| {
        victory_gpu::vulkan::unsupported_counts()
            .get(name)
            .copied()
            .unwrap_or_default()
    };
    let before = ["device-pipeline-0x218", "list/mesh-dispatch", "list/dispatch-in-threads"].map(counted);
    let made = |hr: i32, o: Obj| -> Result<Obj> {
        ensure!(hr >= 0 && !o.is_null(), "console creation failed {hr:#x}");
        Ok(o)
    };
    let mut o = ptr::null();
    unsafe {
        // Device: a query heap, the two unknown pipeline methods, the debug filter, a page
        // pool, frame statistics.
        let heap_desc = [2u32, 4, 0];
        let queries = made(
            method::<extern "win64" fn(Obj, *const [u32; 3], *const c_void, *mut Obj) -> i32>(dev, 39)(
                dev, &heap_desc, iid, &mut o,
            ),
            o,
        )?;
        for slot in [57, 67] {
            let mut p = 1 as Obj;
            let hr = method::<extern "win64" fn(Obj, *const u8, *const c_void, *mut Obj) -> i32>(dev, slot)(
                dev,
                ptr::null(),
                iid,
                &mut p,
            );
            ensure!(hr < 0 && p.is_null(), "device slot {slot}: {hr:#x}");
        }
        ensure!(method::<extern "win64" fn(Obj) -> i32>(dev, 69)(dev) == 0);
        // Feature queries 0 (options) and 1 (architecture), as the reference host answers them.
        let feature = method::<extern "win64" fn(Obj, u32, *mut u32, u32) -> i32>(dev, 13);
        let mut options = [0u32; 16];
        ensure!(feature(dev, 0, options.as_mut_ptr(), 64) == 0 && options[4] == 3, "options {options:?}");
        let mut architecture = [0u32; 4];
        ensure!(feature(dev, 1, architecture.as_mut_ptr(), 16) == 0 && architecture[2] == 1);
        let mut pool = 0usize;
        ensure!(method::<extern "win64" fn(Obj, u64, u32, *mut usize) -> i32>(dev, 74)(dev, 0x7000_0000, 4, &mut pool) == 0);
        ensure!(method::<extern "win64" fn(Obj, usize) -> i32>(dev, 75)(dev, pool) == 0);
        let mut stats = 9u32;
        ensure!(
            method::<extern "win64" fn(Obj, u64, u32, *mut u32, *mut u8) -> i32>(dev, 81)(dev, 0, 0, &mut stats, ptr::null_mut()) == 0
                && stats == 0
        );
        // Taken as on the reference host since 2026-12-06 (a failed creation stops the title):
        // a multisample query with flags, and a queue with a priority, flags and a node mask.
        let mut samples = [28u32, 1, 1, u32::MAX];
        ensure!(feature(dev, 4, samples.as_mut_ptr(), 16) == 0 && samples[3] == 1, "sample query with flags");
        made(
            method::<extern "win64" fn(Obj, *const [u32; 4], *const c_void, *mut Obj) -> i32>(dev, 8)(dev, &[2, 100, 1, 1], iid, &mut o),
            o,
        )?;
        // Queue: markers, the timestamp frequency, a Signal with sync settings.
        let q = made(
            method::<extern "win64" fn(Obj, *const [u32; 4], *const c_void, *mut Obj) -> i32>(dev, 8)(dev, &[0; 4], iid, &mut o),
            o,
        )?;
        for slot in [11, 12, 13] {
            method::<extern "win64" fn(Obj, u32, *const c_void, u32)>(q, slot)(q, 0, ptr::null(), 0);
        }
        let mut frequency = 0u64;
        ensure!(method::<extern "win64" fn(Obj, *mut u64) -> i32>(q, 16)(q, &mut frequency) == 0 && frequency > 0);
        let fence = made(
            method::<extern "win64" fn(Obj, u64, u32, *const c_void, *mut Obj) -> i32>(dev, 36)(dev, 0, 0, iid, &mut o),
            o,
        )?;
        let fence_wait = |v: u64| {
            ensure!(method::<extern "win64" fn(Obj, u64, *mut c_void) -> i32>(fence, 9)(fence, v, ptr::null_mut()) >= 0);
            Ok::<(), anyhow::Error>(())
        };
        ensure!(method::<extern "win64" fn(Obj, Obj, u64, *const u8, *const u8) -> i32>(q, 32)(q, fence, 1, ptr::null(), ptr::null()) >= 0);
        fence_wait(1)?;
        // A buffer for the results.
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        type Committed = extern "win64" fn(Obj, *const D3D12_HEAP_PROPERTIES, u32, *const D3D12_RESOURCE_DESC, u32, *const c_void, *const c_void, *mut Obj) -> i32;
        let buffer = made(method::<Committed>(dev, 27)(dev, &props, 0, &desc, 0, ptr::null(), iid, &mut o), o)?;
        let address = method::<extern "win64" fn(Obj) -> u64>(buffer, 11)(buffer);
        // The list.
        let alloc = made(method::<extern "win64" fn(Obj, u32, *const c_void, *mut Obj) -> i32>(dev, 9)(dev, 0, iid, &mut o), o)?;
        let l = made(
            method::<extern "win64" fn(Obj, u32, u32, Obj, Obj, *const c_void, *mut Obj) -> i32>(dev, 12)(dev, 0, 0, alloc, ptr::null(), iid, &mut o),
            o,
        )?;
        let mark = method::<extern "win64" fn(Obj, Obj, u32, u32)>(l, 28);
        mark(l, queries, 2, 0);
        method::<extern "win64" fn(Obj, Obj, u32, u32)>(l, 29)(l, queries, 2, 1);
        let resolve = method::<extern "win64" fn(Obj, Obj, u32, u32, u32, Obj, u64)>(l, 30);
        resolve(l, queries, 2, 0, 2, buffer, 0);
        // A split barrier, its two halves; pipeline syncs at the top and bottom of the pipe.
        let mut split: [D3D12_RESOURCE_BARRIER; 2] = Default::default();
        split[0].Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        split[0].Flags = D3D12_RESOURCE_BARRIER_FLAG_BEGIN_ONLY;
        split[1].Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        split[1].Flags = D3D12_RESOURCE_BARRIER_FLAG_END_ONLY;
        let barrier = method::<extern "win64" fn(Obj, u32, *const D3D12_RESOURCE_BARRIER) -> u32>(l, 26);
        ensure!(barrier(l, 1, &split[0]) == 0 && barrier(l, 1, &split[1]) == 0, "barrier actions");
        for slot in [129, 130] {
            method::<extern "win64" fn(Obj, u32, u32, u64, u64)>(l, slot)(l, 0, 0, 0, 0);
        }
        resolve(l, queries, 0, 0, 1, buffer, 16);
        // A GPU timestamp written at the bottom of the pipe, with a flush.
        method::<extern "win64" fn(Obj, u64, u64, u32, u32)>(l, 70)(l, address + 24, 0, 3, 1);
        // Hints: depth order, shading rate, DriverHintX.
        method::<extern "win64" fn(Obj, u32)>(l, 73)(l, 1);
        method::<extern "win64" fn(Obj, u32, *const u32)>(l, 124)(l, 0, ptr::null());
        ensure!(method::<extern "win64" fn(Obj, u64, u64) -> u64>(l, 99)(l, 1, 1) == 0);
        // Left out and counted: a mesh dispatch, a dispatch counted in threads.
        method::<extern "win64" fn(Obj, u32, u32, u32)>(l, 127)(l, 1, 1, 1);
        method::<extern "win64" fn(Obj, u32, u32, u32, u32)>(l, 78)(l, 64, 1, 1, 0x20);
        ensure!(method::<extern "win64" fn(Obj) -> i32>(l, 9)(l) >= 0, "close failed");
        method::<extern "win64" fn(Obj, u32, *const Obj)>(q, 10)(q, 1, &l);
        ensure!(method::<extern "win64" fn(Obj, Obj, u64) -> i32>(q, 14)(q, fence, 2) >= 0);
        fence_wait(2)?;
        let mut mapped: *mut u8 = ptr::null_mut();
        ensure!(method::<extern "win64" fn(Obj, u32, *const c_void, *mut *mut u8) -> i32>(buffer, 8)(buffer, 0, ptr::null(), &mut mapped) >= 0 && !mapped.is_null());
        let word = |i: usize| (mapped.add(8 * i) as *const u64).read_unaligned();
        let (first, second, occlusion, last) = (word(0), word(1), word(2), word(3));
        ensure!(
            first > 0 && first <= second && second <= last && occlusion == 1 << 20,
            "timestamps {first} {second} {last}, occlusion {occlusion}"
        );
        ensure!(victory_gpu::vulkan::healthy(), "the queue was poisoned");
        let after = ["device-pipeline-0x218", "list/mesh-dispatch", "list/dispatch-in-threads"].map(counted);
        ensure!(after.iter().zip(before).all(|(a, b)| *a > b), "counted: {before:?} -> {after:?}");
        let release = |x: Obj| method::<extern "win64" fn(Obj) -> u32>(x, 2)(x);
        for x in [l, alloc, buffer, fence, q, queries] {
            release(x);
        }
    }
    Ok(())
}
