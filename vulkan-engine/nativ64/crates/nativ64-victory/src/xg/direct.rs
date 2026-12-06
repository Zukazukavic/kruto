//! CPU-visible XG copies use the same equations and guest base as Vulkan uploads.
use super::*;
use victory_gpu::vulkan::unsupported_export as refuse;
use victory_vulkan::tiling::TitleLayout;

fn tiler(c: &Computer, base: usize) -> Result<TitleLayout, HRESULT> {
    let l = &c.texture.planes[0].layout.desc;
    let d = TextureDesc {
        dimension: l.dimension,
        width: l.width,
        height: l.height,
        depth_or_array: u32::from(c.desc.depth_or_array),
        mips: c.mips,
        format: c.desc.format,
        samples: l.samples,
        swizzle: l.swizzle,
    };
    TitleLayout::new(&d, base).map_err(|_| refuse("xg-tiled-equation"))
}
extern "win64" fn size(this: This) -> u64 {
    computer(this).texture.size
}
extern "win64" fn alignment(this: This) -> u64 {
    computer(this).texture.alignment
}
extern "win64" fn mip(this: This, plane: u32, level: u32) -> u64 {
    computer(this)
        .texture
        .planes
        .get(plane as usize)
        .and_then(|p| Some(p.offset + p.layout.mips.get(level as usize)?.offset))
        .unwrap_or(0)
}
extern "win64" fn element(
    this: This,
    plane: u32,
    mip: u32,
    x: u64,
    y: u32,
    z: u32,
    sample: u32,
    bit: *mut u32,
) -> u64 {
    if let Some(bit) = unsafe { bit.as_mut() } {
        *bit = 0;
    }
    if sample != 0 {
        refuse("xg-sample-offset");
        return 0;
    }
    let Ok(x) = u32::try_from(x) else {
        return 0;
    };
    tiler(computer(this), 0)
        .ok()
        .and_then(|l| l.element(plane as usize, mip, x, y, z).ok())
        .unwrap_or(0)
}
extern "win64" fn pack(
    this: This,
    tiled: *mut u8,
    plane: u32,
    sub: u32,
    linear: *const u8,
    row: u32,
    depth: u32,
) -> HRESULT {
    if linear.is_null() || tiled.is_null() {
        return E_INVALIDARG;
    }
    let c = computer(this);
    let Some(a) = copy_args(c, plane, sub, row, depth) else {
        return E_INVALIDARG;
    };
    let layout = match tiler(c, tiled as usize) {
        Ok(l) => l,
        Err(hr) => return hr,
    };
    let (dst, src) = unsafe {
        (
            std::slice::from_raw_parts_mut(tiled, a.tiled),
            std::slice::from_raw_parts(linear, a.linear),
        )
    };
    match layout.pack(
        plane as usize,
        a.mip,
        a.slice,
        dst,
        src,
        (row as usize, depth as usize),
    ) {
        Ok(()) => S_OK,
        Err(_) => E_INVALIDARG,
    }
}
extern "win64" fn unpack(
    this: This,
    linear: *mut u8,
    plane: u32,
    sub: u32,
    sample: u32,
    tiled: *const u8,
    row: u32,
    depth: u32,
) -> HRESULT {
    if sample != 0 {
        return refuse("xg-sample-copy");
    }
    if linear.is_null() || tiled.is_null() {
        return E_INVALIDARG;
    }
    let c = computer(this);
    let Some(a) = copy_args(c, plane, sub, row, depth) else {
        return E_INVALIDARG;
    };
    let layout = match tiler(c, tiled as usize) {
        Ok(l) => l,
        Err(hr) => return hr,
    };
    let (src, dst) = unsafe {
        (
            std::slice::from_raw_parts(tiled, a.tiled),
            std::slice::from_raw_parts_mut(linear, a.linear),
        )
    };
    match layout.unpack(
        plane as usize,
        a.mip,
        a.slice,
        src,
        dst,
        (row as usize, depth as usize),
    ) {
        Ok(()) => S_OK,
        Err(_) => E_INVALIDARG,
    }
}
extern "win64" fn tiles(
    this: This,
    t: *mut u32,
    p: *mut PackedMips,
    s: *mut [u32; 3],
    n: *mut u32,
    first: u32,
    out: *mut SubresourceTiling,
) -> HRESULT {
    let hr = tiling(this, t, p, s, n, first, out);
    if hr == E_NOTIMPL {
        refuse("xg-volume-tiling")
    } else {
        hr
    }
}
extern "win64" fn coordinates(_: This) -> HRESULT {
    refuse("xg-element-coordinates")
}
extern "win64" fn view(_: This) -> HRESULT {
    refuse("xg-view-description")
}
extern "win64" fn reserved(_: This) -> HRESULT {
    refuse("xg-slot-12")
}
pub(super) static TABLE: Vtable = Vtable([
    add_ref as _,
    release as _,
    layout as _,
    size as _,
    alignment as _,
    mip as _,
    element as _,
    coordinates as _,
    pack as _,
    unpack as _,
    tiles as _,
    view as _,
    reserved as _,
]);
