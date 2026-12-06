//! Synthetic test data for the two-host client. The GFX10 position and color
//! export encodings follow VIctory's GPL-3.0-or-later victory-shader emit tests.
#![cfg(any(windows, victory_linux_d3d12))]
#[path = "../../victory-vulkan/tests/fixtures/container.rs"]
mod container;
use anyhow::{Result, ensure};
use victory_shader::{
    FourCC, HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource,
    native::{ComputeIo, StageIo, Usage, VsInput},
};
use windows::{
    Win32::Graphics::{Direct3D12::*, Dxgi::Common::*},
    core::PCSTR,
};
fn signature(rows: &[(&str, u32, u32)]) -> Vec<u8> {
    let mut bytes = [rows.len() as u32, 8]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    let mut names = Vec::new();
    for (i, &(name, semantic, system)) in rows.iter().enumerate() {
        bytes.extend(
            [
                0,
                (8 + 32 * rows.len() + names.len()) as u32,
                semantic,
                system,
                3,
                i as u32,
                15,
                0,
            ]
            .into_iter()
            .flat_map(u32::to_le_bytes),
        );
        names.extend_from_slice(name.as_bytes());
        names.push(0);
    }
    bytes.extend(names);
    bytes
}
pub fn graphics_shader(vertex: bool, mrt: bool) -> Result<Vec<u8>> {
    let (stage, io, words, inputs, outputs) = if vertex {
        (
            HwStage::Vs,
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
            signature(&[("POSITION", 0, 0)]),
            signature(&[("SV_Position", 0, 1)]),
        )
    } else {
        let mut words = vec![0x7E00_02F2, 0x7E02_0280, 0x7E04_02F0];
        let mut rows = vec![("SV_Target", 0, 64)];
        if mrt {
            words.extend([0xF800_000F, 0x0201_0100, 0xF800_181F, 0x0201_0001]);
            rows.push(("SV_Target", 1, 64));
        } else {
            words.extend([0xF800_180F, 0x0201_0100]);
        }
        words.push(0xBF81_0000);
        (
            HwStage::Ps,
            StageIo::Ps {
                inputs: vec![],
                input_addr: 0,
                db_shader_control: 0,
                patches: vec![],
            },
            words,
            signature(&[]),
            signature(&rows),
        )
    };
    let n = NativeProgram {
        stage,
        wave64: false,
        vgprs: 8,
        layout: vec![],
        used: vec![],
        io,
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    };
    container::shader(&n, &[(FourCC::ISG1, &inputs), (FourCC::OSG1, &outputs)])
}

#[derive(Clone)]
pub struct State {
    pub blend: D3D12_BLEND_DESC,
    pub raster: D3D12_RASTERIZER_DESC,
    pub depth: D3D12_DEPTH_STENCIL_DESC,
    pub sample_mask: u32,
    pub samples: u32,
    pub targets: u32,
    pub depth_format: DXGI_FORMAT,
    pub depth_bounds: Option<[f32; 2]>,
    pub strip_cut: u32,
    pub vertex_format: DXGI_FORMAT,
}
impl Default for State {
    fn default() -> Self {
        let blend = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_SRC_ALPHA,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            RenderTargetWriteMask: 15,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        Self {
            blend: D3D12_BLEND_DESC {
                IndependentBlendEnable: true.into(),
                RenderTarget: [blend; 8],
                ..Default::default()
            },
            raster: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: false.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                StencilEnable: false.into(),
                StencilReadMask: 255,
                StencilWriteMask: 255,
                FrontFace: keep,
                BackFace: keep,
            },
            sample_mask: u32::MAX,
            samples: 1,
            targets: 1,
            depth_format: DXGI_FORMAT_UNKNOWN,
            depth_bounds: None,
            strip_cut: 0,
            vertex_format: DXGI_FORMAT_R32G32B32A32_FLOAT,
        }
    }
}

pub struct Stream(pub Vec<u64>);
impl Stream {
    pub fn put<T: Copy>(&mut self, kind: u32, offset: usize, value: T) {
        let start = self.0.len();
        self.0
            .resize(start + (offset + size_of::<T>()).div_ceil(8), 0);
        unsafe {
            let p = self.0.as_mut_ptr().add(start).cast::<u8>();
            p.cast::<u32>().write(kind);
            p.add(offset).cast::<T>().write_unaligned(value);
        }
    }
}
#[repr(C)]
pub struct StreamDesc {
    pub len: usize,
    pub data: *const u64,
}

pub fn stream(
    s: &State,
    input: &D3D12_INPUT_ELEMENT_DESC,
    vs: &[u8],
    ps: &[u8],
    topology_type: u32,
) -> Stream {
    let mut stream = Stream(vec![]);
    for (kind, bytes) in [(1, vs), (2, ps)] {
        stream.put(
            kind,
            8,
            D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
        );
    }
    stream.put(8, 4, s.blend);
    stream.put(9, 4, s.sample_mask);
    stream.put(10, 4, s.raster);
    if s.depth_bounds.is_some() {
        let d = s.depth;
        stream.put(
            21,
            4,
            D3D12_DEPTH_STENCIL_DESC1 {
                DepthEnable: d.DepthEnable,
                DepthWriteMask: d.DepthWriteMask,
                DepthFunc: d.DepthFunc,
                StencilEnable: d.StencilEnable,
                StencilReadMask: d.StencilReadMask,
                StencilWriteMask: d.StencilWriteMask,
                FrontFace: d.FrontFace,
                BackFace: d.BackFace,
                DepthBoundsTestEnable: true.into(),
            },
        );
    } else {
        stream.put(11, 4, s.depth);
    }
    if s.strip_cut != 0 {
        stream.put(13, 4, s.strip_cut);
    }
    stream.put(
        12,
        8,
        D3D12_INPUT_LAYOUT_DESC {
            pInputElementDescs: input,
            NumElements: 1,
        },
    );
    stream.put(14, 4, topology_type);
    stream.put(
        15,
        4,
        D3D12_RT_FORMAT_ARRAY {
            // D3D12 wants the unknown format in the slots past the count.
            RTFormats: std::array::from_fn(|i| {
                if (i as u32) < s.targets {
                    DXGI_FORMAT_R8G8B8A8_UNORM
                } else {
                    DXGI_FORMAT_UNKNOWN
                }
            }),
            NumRenderTargets: s.targets,
        },
    );
    stream.put(16, 4, s.depth_format);
    stream.put(
        17,
        4,
        DXGI_SAMPLE_DESC {
            Count: s.samples,
            Quality: 0,
        },
    );
    stream
}

pub mod workload;

mod textured;
