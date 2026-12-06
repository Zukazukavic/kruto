//! Fixed-function pixel probes enter the same console PSO, list, queue and
//! resource vtables as the loader. Readback uses a real pitched texture copy.
use super::*;

pub struct Geometry<'a> {
    pub topology_type: u32,
    pub topology: u32,
    pub count: u32,
    pub stride: u32,
    pub vertices: &'a [u8],
    pub indices: Option<(u32, &'a [u8])>,
}

pub(super) fn committed(dev: Object, d: &D3D12_RESOURCE_DESC) -> Result<Com> {
    let props = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    made(|o| {
        method!(dev,27,*const D3D12_HEAP_PROPERTIES,u32,*const D3D12_RESOURCE_DESC,u32,*const c_void,*const Guid,*mut Object=>i32)(
            dev,
            &props,
            0,
            d,
            0,
            ptr::null(),
            &IUNK,
            o,
        )
    })
}
pub(super) fn buffer(dev: Object, len: usize) -> Result<Com> {
    committed(
        dev,
        &D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: len as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        },
    )
}
pub(super) fn attachment(dev: Object, fmt: DXGI_FORMAT, samples: u32, depth: bool) -> Result<Com> {
    committed(
        dev,
        &D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 16,
            Height: 16,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: samples,
                Quality: 0,
            },
            Layout: if samples == 1 {
                D3D12_TEXTURE_LAYOUT_ROW_MAJOR
            } else {
                D3D12_TEXTURE_LAYOUT_UNKNOWN
            },
            Flags: if depth {
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
            } else {
                D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
            },
            ..Default::default()
        },
    )
}
pub(super) fn map(r: &Com) -> Result<*mut u8> {
    let mut out = ptr::null_mut();
    succeeded(method!(r.0,8,u32,*const c_void,*mut *mut u8=>i32)(
        r.0,
        0,
        ptr::null(),
        &mut out,
    ))?;
    ensure!(!out.is_null(), "no CPU address for test resource");
    Ok(out)
}
pub(super) fn upload(dev: Object, source: &[u8]) -> Result<Com> {
    let b = buffer(dev, source.len())?;
    unsafe {
        ptr::copy_nonoverlapping(source.as_ptr(), map(&b)?, source.len());
    }
    method!(b.0,9,u32,*const c_void=>())(b.0, 0, ptr::null());
    Ok(b)
}
pub(super) fn pso(dev: Object, state: &State, ty: u32) -> Result<Com> {
    let vs = graphics_shader(true, false)?;
    let ps = graphics_shader(false, state.targets > 1)?;
    let input = D3D12_INPUT_ELEMENT_DESC {
        SemanticName: PCSTR(c"POSITION".as_ptr().cast()),
        Format: state.vertex_format,
        ..Default::default()
    };
    let stream = stream(state, &input, &vs, &ps, ty);
    let d = StreamDesc {
        len: stream.0.len() * 8,
        data: stream.0.as_ptr(),
    };
    made(|o| method!(dev,86,*const StreamDesc,*const Guid,*mut Object=>i32)(dev, &d, &IUNK, o))
}
pub(super) fn heap(dev: Object, kind: u32, n: u32) -> Result<(Com, u64)> {
    let d = PlacedHeap {
        desc: [kind, n, 0, 1],
        at: 0,
        size: 0,
    };
    let h = made(|o| {
        method!(dev,14,*const PlacedHeap,*const Guid,*mut Object=>i32)(dev, &d, &IUNK, o)
    })?;
    let start = method!(h.0,9,=>u64)(h.0);
    Ok((h, start))
}
/// # Safety
/// The device must implement the base console ABI. All draw indices must
/// refer to supplied vertices or the PSO's active primitive restart index.
pub unsafe fn render(
    dev: Object,
    state: &State,
    first: Option<&State>,
    geom: Geometry<'_>,
) -> Result<Vec<Vec<u8>>> {
    let target_format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let make = |samples| {
        (0..state.targets)
            .map(|_| attachment(dev, target_format, samples, false))
            .collect::<Result<Vec<_>>>()
    };
    let colors = make(state.samples)?;
    let resolved = if state.samples != 1 {
        make(1)?
    } else {
        Vec::new()
    };
    let depth = (state.depth_format != DXGI_FORMAT_UNKNOWN)
        .then(|| attachment(dev, state.depth_format, state.samples, true))
        .transpose()?;
    let (rtvs, start) = heap(dev, 2, state.targets)?;
    let step = method!(dev,15,u32=>u32)(dev, 2);
    let targets = colors
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let h = start + i as u64 * u64::from(step);
            method!(dev,20,Object,*const c_void,u64=>())(dev, c.0, ptr::null(), h);
            h
        })
        .collect::<Vec<_>>();
    let dsv = if let Some(d) = &depth {
        let (heap, h) = heap(dev, 3, 1)?;
        method!(dev,21,Object,*const c_void,u64=>())(dev, d.0, ptr::null(), h);
        Some((heap, h))
    } else {
        None
    };
    let vb = upload(dev, geom.vertices)?;
    let ib = geom
        .indices
        .map(|(format, bytes)| upload(dev, bytes).map(|b| (b, format, bytes.len())))
        .transpose()?;
    let alloc = made(|o| method!(dev,9,u32,*const Guid,*mut Object=>i32)(dev, 0, &IUNK, o))?;
    let list = made(|o| {
        method!(dev,12,u32,u32,Object,Object,*const Guid,*mut Object=>i32)(
            dev,
            0,
            0,
            alloc.0,
            ptr::null(),
            &IUNK,
            o,
        )
    })?;
    let l = list.0;
    for &h in &targets {
        method!(l,52,u64,*const [f32;4],u32,*const c_void=>())(l, h, &[0.; 4], 0, ptr::null());
    }
    if let Some((_, h)) = dsv.as_ref() {
        let flags = if matches!(state.depth_format.0, 20 | 45) {
            3
        } else {
            1
        };
        method!(l,51,u64,u32,f32,u8,u32,*const c_void=>())(l, *h, flags, 1., 0, 0, ptr::null());
    }
    let depth_handle = dsv
        .as_ref()
        .map(|(_, h)| h as *const u64)
        .unwrap_or(ptr::null());
    method!(l,50,u32,*const u64,i32,*const u64=>())(
        l,
        state.targets,
        targets.as_ptr(),
        0,
        depth_handle,
    );
    method!(l,20,u32=>())(l, geom.topology);
    method!(l,21,u32,*const [f32;6]=>())(l, 1, &[0., 0., 16., 16., 0., 1.]);
    method!(l,22,u32,*const [i32;4]=>())(l, 1, &[0, 0, 16, 16]);
    let vertex = Vertex {
        at: method!(vb.0,11,=>u64)(vb.0),
        size: u32::try_from(geom.vertices.len())?,
        stride: geom.stride,
    };
    method!(l,48,u32,u32,*const Vertex=>())(l, 0, 1, &vertex);
    if let Some((b, format, size)) = &ib {
        let index = Vertex {
            at: method!(b.0,11,=>u64)(b.0),
            size: u32::try_from(*size)?,
            stride: *format,
        };
        method!(l,47,*const Vertex=>())(l, &index);
    }
    let mut pipelines = Vec::new();
    for recipe in first.into_iter().chain([state]) {
        let p = pso(dev, recipe, geom.topology_type)?;
        method!(l,25,Object=>())(l, p.0);
        method!(l,24,u32=>())(l, 1);
        if let Some([min, max]) = recipe.depth_bounds {
            method!(l,68,f32,f32=>())(l, min, max);
        }
        if ib.is_some() {
            method!(l,13,u32,u32,u32,i32,u32=>())(l, geom.count, 1, 0, 0, 0);
        } else {
            method!(l,12,u32,u32,u32,u32=>())(l, geom.count, 1, 0, 0);
        }
        pipelines.push(p);
    }
    let mut readback = Vec::new();
    for (i, c) in colors.iter().enumerate() {
        let src = if let Some(r) = resolved.get(i) {
            method!(l,19,Object,u32,Object,u32,u32=>())(l, r.0, 0, c.0, 0, 28);
            method!(l,55,Object,*const c_void=>())(l, c.0, ptr::null());
            r
        } else {
            c
        };
        let dst = buffer(dev, 16 * 256)?;
        let dest = CopyLocation {
            resource: dst.0,
            kind: 1,
            data: LinearFootprint {
                offset: 0,
                format: 28,
                width: 16,
                height: 16,
                depth: 1,
                pitch: 256,
            },
        };
        let source = CopyLocation {
            resource: src.0,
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
        method!(l,16,*const CopyLocation,u32,u32,u32,*const CopyLocation,*const [u32;6]=>())(
            l,
            &dest,
            0,
            0,
            0,
            &source,
            ptr::null(),
        );
        readback.push(dst);
    }
    if state.samples != 1
        && let Some(z) = &depth
    {
        method!(l,55,Object,*const c_void=>())(l, z.0, ptr::null());
    }
    succeeded(method!(l,9,=>i32)(l))?;
    let queue = made(|o| {
        method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, o)
    })?;
    let fence =
        made(|o| method!(dev,36,u64,u32,*const Guid,*mut Object=>i32)(dev, 0, 0, &IUNK, o))?;
    method!(queue.0,10,u32,*const Object=>())(queue.0, 1, &l);
    succeeded(method!(queue.0,14,Object,u64=>i32)(queue.0, fence.0, 1))?;
    fence_wait(fence.0, 1)?;
    drop(rtvs);
    readback
        .iter()
        .map(|b| {
            let p = map(b)?;
            let rows = unsafe { std::slice::from_raw_parts(p, 16 * 256) }.chunks_exact(256);
            Ok(rows.flat_map(|r| r[..64].iter().copied()).collect())
        })
        .collect()
}

/// # Safety
/// The base console device and its allocator must be available for the probe.
pub unsafe fn compare_frames(dev: Object) -> Result<Vec<u8>> {
    let verts = [-1., -1., 0.5, 1., -1., 3., 0.5, 1., 3., -1., 0.5, 1.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect::<Vec<_>>();
    let mut result = Vec::new();
    let mut frame = |state: &State, expected: &[[u8; 4]]| -> Result<()> {
        let data = unsafe {
            render(
                dev,
                state,
                None,
                Geometry {
                    topology_type: 3,
                    topology: 4,
                    count: 3,
                    stride: 16,
                    vertices: &verts,
                    indices: None,
                },
            )?
        };
        ensure!(data.len() == expected.len());
        for (pixels, want) in data.iter().zip(expected) {
            ensure!(
                pixels.len() == 16 * 16 * 4
                    && pixels
                        .chunks_exact(4)
                        .all(|v| v.iter().zip(want).all(|(&a, &b)| a.abs_diff(b) <= 1)),
                "console raster readback differs from {want:?}"
            );
            result.extend(pixels);
        }
        Ok(())
    };
    let mut mrt = State {
        targets: 2,
        ..Default::default()
    };
    frame(&mrt, &[[255, 0, 0, 128], [0, 255, 0, 128]])?;
    mrt.blend.RenderTarget[1].BlendEnable = true.into();
    frame(&mrt, &[[255, 0, 0, 128], [0, 128, 0, 128]])?;
    let mut z = State {
        depth_format: DXGI_FORMAT_D32_FLOAT,
        ..Default::default()
    };
    z.depth.DepthEnable = true.into();
    frame(&z, &[[255, 0, 0, 128]])?;
    z.depth.DepthFunc = D3D12_COMPARISON_FUNC_GREATER;
    frame(&z, &[[0; 4]])?;
    Ok(result)
}
