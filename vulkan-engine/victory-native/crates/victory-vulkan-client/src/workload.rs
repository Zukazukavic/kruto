//! Synthetic client of the console COM interfaces. Both subprocesses execute
//! these calls. Sampling and store encodings are adapted from VIctory's
//! GPL-3.0-or-later cube_lod_tests and filter3d_tests. All inputs are generated.
use super::*;
use std::{
    ffi::c_void,
    ptr,
    time::{Duration, Instant},
};
pub type Object = *const c_void;
type Guid = [u8; 16];
const IUNK: Guid = [0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];
pub const PAGE: usize = 65536;
pub const PAGES: usize = 12;

#[repr(transparent)]
struct Com(Object);
impl Drop for Com {
    fn drop(&mut self) {
        let release: extern "win64" fn(Object) -> u32 = unsafe { slot(self.0, 2) };
        release(self.0);
    }
}
unsafe fn slot<T: Copy>(o: Object, i: usize) -> T {
    unsafe { std::mem::transmute_copy(&*o.cast::<*const usize>().read().add(i)) }
}
fn made(f: impl FnOnce(*mut Object) -> i32) -> Result<Com> {
    let mut out = ptr::null();
    let hr = f(&mut out);
    ensure!(hr >= 0 && !out.is_null(), "console creation failed {hr:#x}");
    Ok(Com(out))
}
fn succeeded(hr: i32) -> Result<()> {
    ensure!(hr >= 0, "console call returned {hr:#x}");
    Ok(())
}
macro_rules! method {($o:expr,$n:expr,$($ty:ty),* => $r:ty)=>{{let f:extern "win64" fn(Object,$($ty),*)->$r=unsafe{slot($o,$n)};f}}}
pub mod address;
pub mod diag;
pub mod frame;
pub mod heap;
pub mod memory_order;
pub mod raster;
pub mod root_dispatch;
pub mod views;
fn sample() -> Result<Vec<u8>> {
    sample_points(
        1,
        &[&[0.25, 0.25], &[0.75, 0.25], &[0.25, 0.75], &[0.75, 0.75]],
    )
}
fn sample_points(dim: u32, points: &[&[f32]]) -> Result<Vec<u8>> {
    let mut words = vec![
        0xBE81_0380,
        0xBE83_0380,
        0xF40C_0400,
        0xFA00_0000,
        0xF408_0300,
        0xFA00_0020,
        0xF408_0601,
        0xFA00_0000,
    ];
    for (index, coords) in points.iter().enumerate() {
        let i = index as u32;
        for (reg, &v) in coords.iter().enumerate() {
            words.extend([0x7e0002ff | ((reg as u32) << 17), v.to_bits()]);
        }
        words.extend([0xf0000f00 | (dim << 3) | (0x27 << 18), 0x00c40a00]);
        for c in 0..4 {
            words.extend([
                0xE070_0000 | (i * 16 + 4 * c),
                0x8003_0000 | ((10 + c) << 8),
            ]);
        }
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
    container::compute(&NativeProgram {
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
    })
}
#[repr(C)]
struct PlacedHeap {
    desc: [u32; 4],
    at: u64,
    size: u64,
}
#[repr(C)]
struct Vertex {
    at: u64,
    size: u32,
    stride: u32,
}
#[repr(C)]
struct Plane {
    token: u64,
    count: u32,
    resources: *const Object,
    source_rects: usize,
    destination: usize,
    color_space: u32,
    options: [u32; 7],
}
fn fence_wait(f: Object, value: u64) -> Result<()> {
    let get: extern "win64" fn(Object) -> u64 = unsafe { slot(f, 8) };
    let until = Instant::now() + Duration::from_secs(20);
    while get(f) < value {
        ensure!(
            Instant::now() < until,
            "timed out waiting for console fence {value}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

pub type Serialize = extern "win64" fn(*const c_void, u32, *mut Object, *mut Object) -> i32;
#[derive(Clone, Copy)]
enum RootSpec {
    Graphics,
    Sample,
    Indexed,
}
fn root_signature(dev: Object, serialize: Serialize, spec: RootSpec) -> Result<Com> {
    let indexed = matches!(spec, RootSpec::Indexed);
    let range = |kind, slot| D3D12_DESCRIPTOR_RANGE {
        RangeType: kind,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: slot,
    };
    let mut views = [
        range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0),
        range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, if indexed { 2 } else { 1 }),
    ];
    if indexed {
        views[0].NumDescriptors = 2;
    }
    let sampler = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER, 0)];
    let table = |ranges: &[D3D12_DESCRIPTOR_RANGE]| D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: ranges.len() as u32,
                pDescriptorRanges: ranges.as_ptr(),
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let constants = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: 3,
                Num32BitValues: 2,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let params = match spec {
        RootSpec::Graphics => vec![table(&views), table(&sampler), constants],
        RootSpec::Sample => vec![table(&views), table(&sampler)],
        RootSpec::Indexed => vec![table(&views), constants],
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        ..Default::default()
    };
    let blob = made(|out| serialize((&raw const desc).cast(), 1, out, ptr::null_mut()))?;
    let data = method!(blob.0,3,=>*const u8)(blob.0);
    let size = method!(blob.0,4,=>usize)(blob.0);
    made(|out| {
        method!(dev,16,u32,*const u8,usize,*const Guid,*mut Object=>i32)(
            dev, 0, data, size, &IUNK, out,
        )
    })
}
#[repr(C)]
struct IndirectDesc {
    stride: u32,
    count: u32,
    args: *const [u32; 4],
    nodes: u32,
}
fn indirect_signature(dev: Object, kind: u32, stride: u32) -> Result<Com> {
    let arg = [kind, 0, 0, 0];
    let desc = IndirectDesc {
        stride,
        count: 1,
        args: &arg,
        nodes: 0,
    };
    made(|out| {
        method!(dev,41,*const IndirectDesc,Object,*const Guid,*mut Object=>i32)(
            dev,
            &desc,
            ptr::null(),
            &IUNK,
            out,
        )
    })
}
pub struct Options {
    pub held: bool,
    pub fragmented: bool,
    pub present: bool,
    pub indirect: bool,
    pub alias: bool,
    pub private: bool,
    pub refusals: bool,
    pub quarter_alpha: bool,
    pub device11: bool,
    pub frame_token: bool,
    pub msaa: bool,
    pub keep_samples: bool,
}
#[repr(C)]
struct LinearFootprint {
    offset: u64,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    pitch: u32,
}
#[repr(C)]
struct CopyLocation {
    resource: Object,
    kind: u32,
    data: LinearFootprint,
}
pub trait Observer {
    fn submitted(&mut self) -> Result<()> {
        Ok(())
    }
    /// Rebind the output VA in the held-queue case. Return the stable CPU alias
    /// at which the original GPU result must appear.
    fn remap_output(&mut self) -> Result<usize>;
    fn presented(&mut self, _frame: usize) -> Result<()> {
        Ok(())
    }
}

/// # Safety
/// The device must implement the console 2.4 interface. Base names PAGES live,
/// contiguous CPU virtual pages; the caller retains them and their old alias.
pub unsafe fn run(
    dev: Object,
    base: usize,
    serialize: Serialize,
    options: Options,
    observer: &mut dyn Observer,
) -> Result<Vec<u8>> {
    let Options {
        held,
        fragmented,
        present,
        indirect,
        alias,
        private,
        refusals,
        quarter_alpha,
        device11,
        frame_token,
        msaa,
        keep_samples,
    } = options;
    let shift = if device11 { 2 } else { 0 };
    let alpha = if quarter_alpha { 0.25f32 } else { 0.5 };
    let color_byte: u8 = if msaa { 64 } else { 255 };
    let coverage = (alpha * 255. / if msaa { 4. } else { 1. }).round() as u8;
    ensure!(!dev.is_null() && base != 0);
    let addr = |page: usize| base + page * PAGE;
    let create = method!(dev,133,u64,*const D3D12_RESOURCE_DESC,u32,*const c_void,*const Guid,*mut Object=>i32);
    let resource = |page, texture, flags| {
        let d = D3D12_RESOURCE_DESC {
            Dimension: if texture {
                D3D12_RESOURCE_DIMENSION_TEXTURE2D
            } else {
                D3D12_RESOURCE_DIMENSION_BUFFER
            },
            Width: if texture {
                2
            } else if fragmented && page == 3 {
                (2 * PAGE) as u64
            } else {
                PAGE as u64
            },
            Height: if texture { 2 } else { 1 },
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: if texture {
                DXGI_FORMAT_R8G8B8A8_UNORM
            } else {
                DXGI_FORMAT_UNKNOWN
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT(1),
            Flags: D3D12_RESOURCE_FLAGS(flags),
            ..Default::default()
        };
        made(|out| create(dev, addr(page) as u64, &d, 0, ptr::null(), &IUNK, out))
    };
    let vb = resource(0, false, 0)?;
    let rt = resource(1, true, 1)?;
    let ms = if msaa {
        let d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 2,
            Height: 2,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 4,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        Some(made(|o| {
            create(dev, addr(11) as u64, &d, 0, ptr::null(), &IUNK, o)
        })?)
    } else {
        None
    };
    let alias_page = if private { 1 } else { 10 };
    let alias_buffer = if alias {
        Some(resource(alias_page, false, 0)?)
    } else {
        None
    };
    let blue = resource(2, true, 0)?;
    let output = resource(3, false, 4)?;
    let pattern = resource(5, false, 0)?;
    let destination = resource(6, false, 0)?;
    let vertices = [-1., -1., 0.5f32, 1., -1., 3., 0.5, 1., 3., -1., 0.5, 1.];
    unsafe {
        ptr::copy_nonoverlapping(vertices.as_ptr(), addr(0) as *mut f32, vertices.len());
        for px in std::slice::from_raw_parts_mut(addr(2) as *mut u8, PAGE).chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 255, 255]);
        }
        ptr::write_bytes(addr(3) as *mut u8, 0xcd, PAGE);
    }
    let heap = |kind, count, at, step| {
        let h = PlacedHeap {
            desc: [kind, count, if kind < 2 { 1 } else { 0 }, 0],
            at: at as u64,
            size: u64::from(count) * step,
        };
        made(|out| {
            method!(dev,14,*const PlacedHeap,*const Guid,*mut Object=>i32)(dev, &h, &IUNK, out)
        })
    };
    let view_slot = addr(7) as u64;
    let sampler_slot = view_slot + 4096;
    let rtv = view_slot + 8192;
    let views = heap(0, 6, view_slot as usize, 32)?;
    let samplers = heap(1, 1, sampler_slot as usize, 16)?;
    let _rtvs = heap(2, if msaa { 2 } else { 1 }, rtv as usize, 128)?;
    let color_view = if let Some(ms) = &ms {
        method!(dev,20,Object,*const [u32;6],u64=>())(dev, ms.0, ptr::null(), rtv + 128);
        rtv + 128
    } else {
        rtv
    };
    method!(dev,20,Object,*const [u32;6],u64=>())(dev, rt.0, ptr::null(), rtv);
    let srv = method!(dev,18,Object,*const [u32;10],u64=>());
    let mut view = [0; 10];
    view[..3].copy_from_slice(&[28, 4, 5768]);
    view[5] = 1;
    if alias {
        let rd = [3u32, 0, 0, 0, 2, 0, 2, 0x10001, 28, 1, 0, 1, 1, 0];
        let mut placed = [0u32; 16];
        placed[..10].copy_from_slice(&view);
        placed[2] = 0x1000 | 2 | (1 << 3) | (3 << 9); // blue, green, red, alpha
        let address = addr(alias_page) as u64;
        placed[10] = address as u32;
        placed[11] = (address >> 32) as u32;
        method!(dev,70,*const [u32;14],*const [u32;16],u64=>())(dev, &rd, &placed, view_slot);
    } else {
        srv(dev, rt.0, &view, view_slot);
    }
    srv(dev, blue.0, &view, view_slot + 64);
    let mut raw = [0; 10];
    raw[0] = 39;
    raw[1] = 1;
    raw[4] = ((if fragmented { 2 } else { 1 }) * PAGE / 4) as u32;
    raw[8] = 1;
    method!(dev,19,Object,Object,*const [u32;10],u64=>())(
        dev,
        output.0,
        ptr::null(),
        &raw,
        view_slot + 32,
    );
    let mut sampler = [0; 27];
    sampler[6..9].fill(3);
    method!(dev,61,*const [u32;27],u64=>())(dev, &sampler, sampler_slot);

    let make_pso = |s: &Stream| {
        made(|out| {
            method!(dev,86,*const StreamDesc,*const Guid,*mut Object=>i32)(
                dev,
                &StreamDesc {
                    len: 8 * s.0.len(),
                    data: s.0.as_ptr(),
                },
                &IUNK,
                out,
            )
        })
    };
    let (vs, ps) = crate::textured::shaders()?;
    let input = D3D12_INPUT_ELEMENT_DESC {
        SemanticName: PCSTR(c"POSITION".as_ptr().cast()),
        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
        ..Default::default()
    };
    // Two raw SRVs in the same table. Only the index constant changes between dispatches.
    let mut int_view = [0; 10];
    int_view[0] = 39;
    int_view[1] = 1;
    int_view[2] = 5768;
    int_view[6] = 1;
    int_view[8] = 1;
    srv(dev, pattern.0, &int_view, view_slot + 96);
    int_view[4] = 1;
    srv(dev, pattern.0, &int_view, view_slot + 128);
    let mut int_out = raw;
    int_out[2] = 0;
    int_out[4] = 1;
    method!(dev,19,Object,Object,*const [u32;10],u64=>())(
        dev,
        destination.0,
        ptr::null(),
        &int_out,
        view_slot + 160,
    );
    let int_root = root_signature(dev, serialize, RootSpec::Indexed)?;
    let ints = integer_shader()?;
    let mut int_stream = Stream(vec![]);
    int_stream.put(0, 8, int_root.0);
    int_stream.put(
        6,
        8,
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: ints.as_ptr().cast(),
            BytecodeLength: ints.len(),
        },
    );
    let int_pipeline = make_pso(&int_stream)?;
    let nonces = [0x97be321fu32, 0x97be321fu32.rotate_left(9)];
    unsafe {
        ptr::copy_nonoverlapping(nonces.as_ptr(), addr(5) as *mut u32, 2);
    }
    let gr = root_signature(dev, serialize, RootSpec::Graphics)?;
    let cr = root_signature(dev, serialize, RootSpec::Sample)?;
    let graphics_stream = |state: &State| {
        let mut s = stream(state, &input, &vs, &ps, 3);
        s.put(0, 8, gr.0);
        s
    };
    let mut mask = State::default();
    if msaa {
        mask.samples = 4;
        mask.sample_mask = 1;
    }
    let graphics = make_pso(&graphics_stream(&mask))?;
    mask.blend.RenderTarget[0].RenderTargetWriteMask = 8;
    let alpha_only = make_pso(&graphics_stream(&mask))?;
    let cs = sample()?;
    let mut stream = Stream(vec![]);
    stream.put(
        6,
        8,
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: cs.as_ptr().cast(),
            BytecodeLength: cs.len(),
        },
    );
    stream.put(0, 8, cr.0);
    let compute = make_pso(&stream)?;
    let indirect_args = resource(8, false, 0)?;
    let indirect_count = resource(9, false, 0)?;
    let draw_signature = if indirect {
        Some(indirect_signature(dev, 0, 16)?)
    } else {
        None
    };
    let dispatch_signature = if indirect {
        Some(indirect_signature(dev, 2, 12)?)
    } else {
        None
    };
    if indirect {
        unsafe {
            ptr::copy_nonoverlapping([3u32, 1, 0, 0, 1, 1, 1].as_ptr(), addr(8) as *mut u32, 7);
            (addr(9) as *mut u32).write(1);
        }
    }
    let q = made(|out| {
        method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, out)
    })?;
    let producer = if held {
        Some(made(|out| {
            method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, out)
        })?)
    } else {
        None
    };
    let allocator =
        made(|out| method!(dev,9,u32,*const Guid,*mut Object=>i32)(dev, 0, &IUNK, out))?;
    let make_fence =
        || made(|out| method!(dev,36,u64,u32,*const Guid,*mut Object=>i32)(dev, 0, 0, &IUNK, out));
    let fence = make_fence()?;
    let gate = make_fence()?;
    let make_list = || {
        made(|out| {
            method!(dev,12,u32,u32,Object,Object,*const Guid,*mut Object=>i32)(
                dev,
                0,
                0,
                allocator.0,
                ptr::null(),
                &IUNK,
                out,
            )
        })
    };
    let mut result = Vec::new();
    if frame_token {
        frame::schedule(dev)?;
    }
    for frame in 0..2usize {
        let token = if frame_token { frame::origin(dev)? } else { 0 };
        let list = make_list()?;
        let l = list.0;
        let color = [0., 0., 0., 0.];
        method!(l,52,u64,*const [f32;4],u32,*const c_void=>())(
            l,
            color_view,
            &color,
            0,
            ptr::null(),
        );
        method!(l,34,Object=>())(l, gr.0);
        method!(l,32,u32,*const Object=>())(l, 2, [views.0, samplers.0].as_ptr());
        let gt = method!(l,36,u32,u64=>());
        gt(l, 0, view_slot + 64);
        gt(l, 1, sampler_slot);
        let constants = [1.0f32.to_bits(), alpha.to_bits()];
        method!(l,40,u32,u32,*const u32,u32=>())(l, 2, 2, constants.as_ptr(), 0);
        let set = method!(l,25,Object=>());
        set(l, if frame == 0 { graphics.0 } else { alpha_only.0 });
        method!(l,50,u32,*const u64,i32,*const u64=>())(l, 1, &color_view, 0, ptr::null());
        method!(l,21,u32,*const [f32;6]=>())(l, 1, &[0., 0., 2., 2., 0., 1.]);
        method!(l,22,u32,*const [i32;4]=>())(l, 1, &[0, 0, 2, 2]);
        method!(l,20,u32=>())(l, 4);
        let at = method!(vb.0,11,=>u64)(vb.0);
        method!(l,48,u32,u32,*const Vertex=>())(
            l,
            0,
            1,
            &Vertex {
                at,
                size: 48,
                stride: 16,
            },
        );
        let execute = method!(l,59+shift,Object,u32,Object,u64,Object,u64=>());
        if let Some(sig) = &draw_signature {
            execute(l, sig.0, 1, indirect_args.0, 0, indirect_count.0, 0);
        } else {
            method!(l,12,u32,u32,u32,u32=>())(l, 3, 1, 0, 0);
        }
        if let Some(ms) = &ms {
            method!(l,19,Object,u32,Object,u32,u32=>())(l, rt.0, 0, ms.0, 0, 28);
            if !keep_samples {
                method!(l,55,Object,*const c_void=>())(l, ms.0, ptr::null());
            }
        }
        method!(l,33,Object=>())(l, cr.0);
        unsafe {
            ptr::write_bytes((addr(6) + 512) as *mut u8, 0x39, 264);
        }
        let src = CopyLocation {
            resource: rt.0,
            kind: 0,
            data: LinearFootprint {
                offset: 0,
                format: 0,
                width: 0,
                height: 0,
                depth: 0,
                pitch: 0,
            },
        };
        let dst = CopyLocation {
            resource: destination.0,
            kind: 1,
            data: LinearFootprint {
                offset: 512,
                format: 28,
                width: 2,
                height: 2,
                depth: 1,
                pitch: 256,
            },
        };
        let part = [0, 0, 0, 1, 1, 1];
        method!(l,16,*const CopyLocation,u32,u32,u32,*const CopyLocation,*const [u32;6]=>())(
            l,
            &dst,
            frame as u32,
            frame as u32,
            0,
            &src,
            if frame == 0 { ptr::null() } else { &part },
        );
        set(l, compute.0);
        method!(l,32,u32,*const Object=>())(l, 2, [views.0, samplers.0].as_ptr());
        let table = method!(l,35,u32,u64=>());
        table(l, 0, view_slot);
        table(l, 1, sampler_slot);
        if let Some(sig) = &dispatch_signature {
            execute(l, sig.0, 1, indirect_args.0, 16, indirect_count.0, 0);
        } else {
            method!(l,14,u32,u32,u32=>())(l, 1, 1, 1);
        }
        let nonce = nonces[frame];
        set(l, int_pipeline.0);
        method!(l,33,Object=>())(l, int_root.0);
        table(l, 0, view_slot + 96);
        method!(l,37,u32,u32,u32=>())(l, 1, frame as u32, 0);
        method!(l,14,u32,u32,u32=>())(l, 1, 1, 1);
        method!(l,15,Object,u64,Object,u64,u64=>())(
            l,
            destination.0,
            128,
            pattern.0,
            4 * frame as u64,
            4,
        );
        if let Some(b) = &alias_buffer {
            method!(l,15,Object,u64,Object,u64,u64=>())(l, destination.0, 1024, b.0, 0, 4);
        }
        succeeded(method!(l,9,=>i32)(l))?;
        if held && frame == 0 {
            succeeded(method!(q.0,15+shift,Object,u64=>i32)(q.0, gate.0, 1))?;
        }
        if frame_token {
            method!(q.0,33+shift,u32,*const Object,u64,u32=>())(q.0, 1, &l, token, 0);
        } else {
            method!(q.0,10,u32,*const Object=>())(q.0, 1, &l);
        }
        observer.submitted()?;
        let mut cpu_output = addr(3);
        if held && frame == 0 {
            unsafe {
                ptr::copy_nonoverlapping((view_slot + 64) as *const u8, view_slot as *mut u8, 32);
            }
            // Always release the queue, including when the test remap fails.
            let remapped = observer.remap_output();
            let producer = producer.as_ref().unwrap().0;
            succeeded(method!(producer,14+shift,Object,u64=>i32)(
                producer, gate.0, 1,
            ))?;
            // A wait reached by another queue stays reached even if the fence rewinds.
            succeeded(method!(producer,14+shift,Object,u64=>i32)(
                producer, gate.0, 0,
            ))?;
            cpu_output = remapped?;
        }
        succeeded(method!(q.0,14+shift,Object,u64=>i32)(
            q.0,
            fence.0,
            frame as u64 + 1,
        ))?;
        fence_wait(fence.0, frame as u64 + 1)?;
        let got = unsafe { (addr(6) as *const u32).read() };
        ensure!(got == nonce, "integer output {got:#x}, expected {nonce:#x}");
        ensure!(
            unsafe { ((addr(6) + 128) as *const u32).read() } == got,
            "integer dispatch and copy differ"
        );
        result.extend(got.to_le_bytes());
        let values = unsafe { std::slice::from_raw_parts(cpu_output as *const f32, 16) };
        for pixel in values.chunks_exact(4) {
            let expected = if frame == 0 && alias {
                [
                    0.,
                    0.,
                    f32::from(color_byte) / 255.,
                    f32::from(coverage) / 255.,
                ]
            } else if frame == 0 {
                [
                    f32::from(color_byte) / 255.,
                    0.,
                    0.,
                    f32::from(coverage) / 255.,
                ]
            } else {
                [0., 0., 1., 1.]
            };
            for (&v, want) in pixel.iter().zip(expected) {
                ensure!(
                    // One step of an 8-bit target, with room for the two roundings to f32.
                    v.is_finite() && (v - want).abs() <= 1.5 / 255.,
                    "frame {frame} sampled {pixel:?}, expected {expected:?}"
                );
                result.push((v * 255.).round() as u8);
            }
        }
        if alias {
            let first = unsafe { std::slice::from_raw_parts((addr(6) + 1024) as *const u8, 4) };
            let want = if frame == 0 {
                [color_byte, 0, 0, coverage]
            } else {
                [0, 0, 0, coverage]
            };
            ensure!(
                first.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 1),
                "image/buffer alias {first:?} vs {want:?}"
            );
        }
        for y in 0..2 {
            for x in 0..2 {
                let bytes = unsafe {
                    std::slice::from_raw_parts((addr(6) + 512 + y * 256 + x * 4) as *const u8, 4)
                };
                let want = if frame == 0 {
                    [color_byte, 0, 0, coverage]
                } else if x == 1 && y == 1 {
                    [0, 0, 0, coverage]
                } else {
                    [0x39; 4]
                };
                ensure!(
                    bytes.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 1),
                    "frame {frame} footprint ({x},{y}): {bytes:?} vs {want:?}"
                );
                result.extend_from_slice(bytes);
            }
        }
        if held && frame == 0 {
            ensure!(
                unsafe { (addr(3) as *const u32).read() } == 0xcdcdcdcd,
                "old submission wrote the replacement page"
            );
        }
        if !held && frame == 0 {
            unsafe {
                ptr::copy_nonoverlapping((view_slot + 64) as *const u8, view_slot as *mut u8, 32);
            }
        }
        if present {
            let plane = Plane {
                token,
                count: 1,
                resources: &rt.0,
                source_rects: 0,
                destination: 0,
                color_space: 0,
                options: [0; 7],
            };
            succeeded(method!(q.0,30+shift,u32,*const Plane,*const c_void=>i32)(
                q.0,
                1,
                &plane,
                ptr::null(),
            ))?;
            observer.presented(frame)?;
            if frame == 0 && refusals {
                let mut bad = Stream(vec![]);
                bad.put(105, 4, 0u32);
                // The pipeline is handed out without a plan (left out, counted as
                // `pipeline-subobject-105`), as the reference host hands out every pipeline:
                // a failed creation stops the title.
                for _ in 0..2 {
                    ensure!(
                        make_pso(&bad).is_ok(),
                        "a pipeline with an unknown subobject was not handed out"
                    );
                }
            }
        }
    }
    if refusals {
        // This valid console operation is outside the supported viewport count.
        let list = make_list()?;
        let two = [[0., 0., 2., 2., 0., 1.]; 2];
        method!(list.0,21,u32,*const [f32;6]=>())(list.0, 2, two.as_ptr());
        let plane = Plane {
            token: 0,
            count: 1,
            resources: &rt.0,
            source_rects: 0,
            destination: 0,
            color_space: 0,
            options: [0; 7],
        };
        let hr =
            method!(q.0,30+shift,u32,*const Plane,*const c_void=>i32)(q.0, 1, &plane, ptr::null());
        ensure!(
            hr < 0,
            "presented a frame after refusing a void list method"
        );
    }
    Ok(result)
}

fn integer_shader() -> Result<Vec<u8>> {
    let words = [
        0xbe810380u32,
        0x8f068504, // s1=0, s6=s4<<5
        0xf4080200,
        0x0c000000, // load SRV from table + s6
        0xf4080300,
        0xfa000040, // UAV at table + 64
        0xf4200404,
        0xfa000000, // s16 = first dword of selected SRV
        0x7e020210,
        0xe0700000,
        0x80030100,
        0xbf810000,
    ];
    let param = |root, user_data, slot| RootParam {
        root,
        user_data,
        slot,
        sgprs: 1,
        base_register: 0,
        table_offset_dwords: 0,
    };
    let used = |kind, off| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: off,
        lower_bound: 0,
        stride: 4,
        dwords: 4,
        user_data: 0,
        slot: 0,
    };
    container::compute(&NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 4,
        layout: vec![
            param(RootType::Table, 0, 0),
            param(RootType::Constants, 4, 1),
        ],
        used: vec![used(ResourceType::Srv, 0), used(ResourceType::Uav, 16)],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [1; 3],
        }),
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    })
}
