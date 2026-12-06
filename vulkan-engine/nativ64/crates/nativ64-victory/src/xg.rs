//! `xg_xs.dll`: the console's texture layout library, served from
//! `victory_formats::texture` so that textures are laid out the way `victory-gpu` reads them.
//!
//! Ported from VIctory's `crates/victory-hle/src/modules/xg.rs` (the fork at 9a9091d,
//! GPL-3.0-or-later). Changes: the exports are nativ64 `win32!` exports and every entry point
//! is `extern "win64"` (the title's ABI on Linux, where `"system"` is SysV); the computer's
//! table is a plain win64 vtable; `tracing` became `eprintln!` for the warnings and the debug
//! line per computer was dropped. The layouts are untouched.
//!
//! The title imports `XGCreateTextureComputer` and `XGSuggestSwizzleMode` and calls these
//! computer methods: Release (0x08), the layout (0x10), the element offset (0x30), copies
//! into (0x40) and out of (0x48) a subresource, and the 64 KiB tiling (0x50). The other slots
//! log and fail.

#![allow(non_snake_case)]

use std::sync::atomic::{AtomicU32, Ordering};

use victory_formats::texture::{Dimension, Error, Layout, Swizzle, Texture, TextureDesc};

pub type HRESULT = i32;
pub const S_OK: HRESULT = 0;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;

/// `D3D12_RESOURCE_DESC`, whose layout field carries `0x100 | swizzle mode` on the console
/// (1 row major, 0 "pick one").
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mips: u16,
    pub format: u32,
    pub samples: u32,
    pub quality: u32,
    pub layout: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<ResourceDesc>() == 0x38);

const SWIZZLED: u32 = 0x100;
const ROW_MAJOR: u32 = 1;
const ALLOW_RENDER_TARGET: u32 = 1;
const ALLOW_DEPTH_STENCIL: u32 = 2;
const TEXTURE_1D: u32 = 2;
const TEXTURE_3D: u32 = 4;

/// The mode the console's library picks for a description: linear for 1D, the XOR render and
/// depth modes for targets, else 4 KiB standard (`.ttpf` textures without a mode of their own
/// use it).
///
/// shortcut (VIctory's): the rule of the library's older optimal-mode function (any size, 2D,
/// 3D and cubes alike); `XGSuggestSwizzleMode` itself is newer than every copy they could
/// check.
fn suggested(desc: &ResourceDesc) -> Swizzle {
    if desc.dimension == TEXTURE_1D {
        Swizzle::LINEAR
    } else if desc.flags & ALLOW_DEPTH_STENCIL != 0 {
        Swizzle::SW_64KB_Z_X
    } else if desc.flags & ALLOW_RENDER_TARGET != 0 {
        Swizzle::SW_64KB_R_X
    } else {
        Swizzle::SW_4KB_S
    }
}

/// The swizzle mode a texture computer made for `desc` uses (`None` for a description it
/// refuses): what tests compare.
pub fn swizzle_of(desc: &ResourceDesc) -> Option<u32> {
    texture(desc).map(|t| t.planes[0].layout.desc.swizzle.0)
}

nativ64::win32! {
    module "xg_xs";

    // `(desc, flags, out layout)`; the title passes flags 0 and puts the result in the
    // description's layout field.
    Native fn XGSuggestSwizzleMode(desc: *const ResourceDesc, _flags: u32, out: *mut u32) -> i32 {
        match (desc.as_ref(), out.as_mut()) {
            (Some(desc), Some(out)) => {
                *out = SWIZZLED | suggested(desc).0;
                S_OK
            }
            _ => E_INVALIDARG,
        }
    }

    Native fn XGCreateTextureComputer(desc: *const ResourceDesc, out: *mut This) -> i32 {
        create(desc, out)
    }
}

#[repr(C)]
pub struct Computer {
    vtable: &'static Vtable,
    refs: AtomicU32,
    desc: ResourceDesc,
    mips: u32,
    texture: Texture,
}

pub type This = *mut Computer;

fn computer<'a>(this: This) -> &'a Computer {
    // SAFETY: called from computer methods only, on a live computer.
    unsafe { &*this }
}

/// # Safety
/// `desc` is null or a description; `out` is null or room for a pointer.
unsafe fn create(desc: *const ResourceDesc, out: *mut This) -> HRESULT {
    let (Some(&desc), false) = (desc.as_ref(), out.is_null()) else {
        return E_INVALIDARG;
    };
    let Some(texture) = texture(&desc) else {
        #[cfg(feature = "direct-vulkan")]
        if crate::host_choice() == Ok("vulkan") {
            return victory_gpu::vulkan::unsupported_export("xg-resource-description");
        }
        eprintln!("nativ64-victory: XGCreateTextureComputer: no texture layout for {desc:?}");
        return E_INVALIDARG;
    };
    let mips = texture.planes[0].layout.mips.len() as u32;
    let vtable = &VTABLE;
    #[cfg(feature = "direct-vulkan")]
    let vtable = if crate::host_choice() == Ok("vulkan") {
        crate::direct::setup();
        &direct::TABLE
    } else {
        vtable
    };
    let computer = Box::new(Computer {
        vtable,
        refs: AtomicU32::new(1),
        desc,
        mips,
        texture,
    });
    out.write(Box::into_raw(computer));
    S_OK
}

fn texture(desc: &ResourceDesc) -> Option<Texture> {
    let dimension = match desc.dimension {
        TEXTURE_1D => Dimension::Tex1d,
        3 => Dimension::Tex2d,
        TEXTURE_3D => Dimension::Tex3d,
        _ => return None,
    };
    let swizzle = match desc.layout {
        0 => suggested(desc),
        ROW_MAJOR => Swizzle::LINEAR,
        l if l & !0xff == SWIZZLED => Swizzle(l & 0xff),
        _ => return None,
    };
    let texture = Texture::new(&TextureDesc {
        dimension,
        width: u32::try_from(desc.width).ok()?,
        height: desc.height,
        depth_or_array: u32::from(desc.depth_or_array),
        mips: u32::from(desc.mips),
        format: desc.format,
        samples: desc.samples.max(1),
        swizzle,
    })
    .ok()?;
    // The layout struct has room for 15 mips.
    (texture.planes[0].layout.mips.len() <= MIPS).then_some(texture)
}

const MIPS: usize = 15;

/// One mip in the layout the title reads (offsets 0x00, 0x08, 0x10 and 0x1c are read by the
/// title; the rest follow the library's older public shape).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct MipOut {
    pub size: u64,
    pub offset: u64,
    pub slice_size: u64,
    pub pitch_texels: u32,
    pub pitch_bytes: u32,
    pub alignment: u32,
    /// Width, height in elements, depth or array size.
    pub padded: [u32; 3],
    pub elements: [u32; 2],
    pub texels: [u32; 2],
    pub depth_or_array: u32,
    pub samples: u32,
    pub swizzle: u32,
    pub bank_rotation: [u64; 2],
    pub slice_depth: u32,
    pub in_tail: u32,
    /// Where a tail mip starts in elements: x bits 0-10, y 11-21.
    pub tail_position: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PlaneOut {
    /// 1 data, 7 depth, 8 stencil (metadata planes are not made).
    pub usage: u32,
    pub size: u64,
    pub slice_size: u64,
    pub offset: u64,
    pub alignment: u64,
    pub element_bytes: u32,
    pub standard_mips: u32,
    pub tail_mips: u32,
    pub mips: [MipOut; MIPS],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LayoutOut {
    pub size: u64,
    pub alignment: u64,
    pub mips: u32,
    pub planes: u32,
    pub plane: [PlaneOut; 4],
    pub dimension: u32,
}
const _: () = assert!(size_of::<MipOut>() == 0x70);
const _: () = assert!(size_of::<PlaneOut>() == 0x6c8);
const _: () = assert!(size_of::<LayoutOut>() == 0x1b40);

/// The mode a tail mip is reported in: the 256-byte one of its kind (3 for the render kind,
/// which GFX10 lacks), the depth mode itself.
fn tail_swizzle(swizzle: Swizzle) -> u32 {
    match swizzle.0 {
        2 | 6 | 10 | 18 | 22 | 26 => Swizzle::SW_256B_D.0,
        23 | 27 => 3,
        24 => swizzle.0,
        _ => Swizzle::SW_256B_S.0,
    }
}

fn mip_out(desc: &ResourceDesc, l: &Layout, i: usize) -> MipOut {
    let m = &l.mips[i];
    let bpe = u64::from(l.desc.element_bytes);
    let block = l.desc.block;
    let three_d = desc.dimension == TEXTURE_3D;
    let array = u32::from(desc.depth_or_array).max(1);
    let mut out = MipOut {
        pitch_texels: m.pitch * block,
        pitch_bytes: m.pitch * l.desc.element_bytes,
        padded: [m.pitch, m.rows, if three_d { m.depth_pitch } else { array }],
        elements: [m.width, m.height],
        texels: [((desc.width >> i) as u32).max(1), (desc.height >> i).max(1)],
        depth_or_array: if three_d { m.depth } else { array },
        samples: l.desc.samples,
        slice_depth: l.block[2],
        ..MipOut::default()
    };
    let slice = u64::from(m.pitch) * u64::from(m.rows) * bpe;
    let depth = u64::from(if three_d { m.depth_pitch } else { 1 });
    match m.tail {
        None => {
            out.offset = m.offset;
            out.slice_size = slice * u64::from(l.desc.samples);
            out.size = out.slice_size * depth;
            out.alignment = l.alignment as u32;
            out.swizzle = l.desc.swizzle.0;
        }
        Some(t) => {
            out.in_tail = 1;
            out.alignment = 256;
            out.swizzle = tail_swizzle(l.desc.swizzle);
            if l.thick {
                // A 3D tail mip is placed by position, not by offset.
                out.slice_size = l.alignment / u64::from(l.block[2]);
                out.tail_position = t.x | t.y << 11;
            } else {
                out.offset = u64::from(t.offset);
                out.slice_size = slice;
            }
            out.size = out.slice_size * depth;
        }
    }
    out
}

extern "win64" fn add_ref(this: This) -> u32 {
    computer(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "win64" fn release(this: This) -> u32 {
    let left = computer(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: made by `Box::into_raw` in `create`; the last reference is gone.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

extern "win64" fn layout(this: This, out: *mut LayoutOut) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let c = computer(this);
    // SAFETY: the title passes room for the layout; every field is plain data, so zeroes are
    // a valid start.
    let out = unsafe {
        out.write_bytes(0, 1);
        &mut *out
    };
    out.size = c.texture.size;
    out.alignment = c.texture.alignment;
    out.mips = c.mips;
    out.planes = c.texture.planes.len() as u32;
    out.dimension = c.desc.dimension;
    // The library calls a depth plane "depth" only beside stencil or without mips.
    let depth =
        c.desc.flags & ALLOW_DEPTH_STENCIL != 0 && (c.texture.planes.len() > 1 || c.mips == 1);
    for (plane, p) in out.plane.iter_mut().zip(&c.texture.planes) {
        let l = &p.layout;
        plane.usage = match (p.stencil, depth) {
            (true, _) => 8,
            (false, true) => 7,
            (false, false) => 1,
        };
        plane.size = l.size;
        plane.slice_size = l.slice_size;
        plane.offset = p.offset;
        plane.alignment = l.alignment;
        plane.element_bytes = l.desc.element_bytes;
        plane.standard_mips = l.first_tail_mip;
        plane.tail_mips = c.mips - l.first_tail_mip;
        for (i, mip) in plane.mips.iter_mut().take(l.mips.len()).enumerate() {
            *mip = mip_out(&c.desc, l, i);
        }
    }
    S_OK
}

/// The plane, its mip and array slice for a subresource index, and the tiled bytes and the
/// linear bytes the copy touches.
struct CopyArgs<'a> {
    layout: &'a Layout,
    mip: u32,
    slice: u32,
    tiled: usize,
    linear: usize,
}

fn copy_args(
    c: &Computer,
    plane: u32,
    subresource: u32,
    row: u32,
    depth: u32,
) -> Option<CopyArgs<'_>> {
    let p = c.texture.planes.get(plane as usize)?;
    let l = &p.layout;
    let (mip, slice) = (subresource % c.mips, subresource / c.mips);
    let m = l.mips.get(mip as usize)?;
    let bytes = m.width as usize * l.desc.element_bytes as usize;
    let depths = l.subresource_depth(mip) as usize;
    let linear = (depths - 1) * depth as usize + (m.height as usize - 1) * row as usize + bytes;
    Some(CopyArgs {
        layout: l,
        mip,
        slice,
        tiled: (p.offset + l.size) as usize,
        linear,
    })
}

fn result(r: Result<(), Error>) -> HRESULT {
    match r {
        Ok(()) => S_OK,
        Err(Error::Unsupported) => E_NOTIMPL,
        Err(_) => E_INVALIDARG,
    }
}

/// `(tiled base, plane, subresource, linear, row pitch, depth pitch)`.
extern "win64" fn copy_into(
    this: This,
    tiled: *mut u8,
    plane: u32,
    subresource: u32,
    linear: *const u8,
    row: u32,
    depth: u32,
) -> HRESULT {
    let c = computer(this);
    let Some(a) = copy_args(c, plane, subresource, row, depth) else {
        return E_INVALIDARG;
    };
    if tiled.is_null() || linear.is_null() {
        return E_INVALIDARG;
    }
    let offset = c.texture.planes[plane as usize].offset as usize;
    // SAFETY: the title's memory holds the whole texture and its rows.
    let (tiled, linear) = unsafe {
        (
            std::slice::from_raw_parts_mut(tiled.add(offset), a.tiled - offset),
            std::slice::from_raw_parts(linear, a.linear),
        )
    };
    let r = a
        .layout
        .tile(tiled, a.mip, a.slice, linear, row as usize, depth as usize);
    if r.is_err() {
        eprintln!(
            "nativ64-victory: xg: copy into a texture failed ({r:?}, {:?}, subresource {subresource})",
            c.desc
        );
    }
    result(r)
}

/// `(linear, plane, subresource, sample, tiled base, row pitch, depth pitch)`.
#[allow(clippy::too_many_arguments)]
extern "win64" fn copy_from(
    this: This,
    linear: *mut u8,
    plane: u32,
    subresource: u32,
    _sample: u32,
    tiled: *const u8,
    row: u32,
    depth: u32,
) -> HRESULT {
    let c = computer(this);
    let Some(a) = copy_args(c, plane, subresource, row, depth) else {
        return E_INVALIDARG;
    };
    if tiled.is_null() || linear.is_null() {
        return E_INVALIDARG;
    }
    let offset = c.texture.planes[plane as usize].offset as usize;
    // SAFETY: the title's memory holds the whole texture and its rows.
    let (tiled, linear) = unsafe {
        (
            std::slice::from_raw_parts(tiled.add(offset), a.tiled - offset),
            std::slice::from_raw_parts_mut(linear, a.linear),
        )
    };
    let r = a
        .layout
        .detile(tiled, a.mip, a.slice, linear, row as usize, depth as usize);
    if r.is_err() {
        eprintln!(
            "nativ64-victory: xg: copy out of a texture failed ({r:?}, {:?}, subresource {subresource})",
            c.desc
        );
    }
    result(r)
}

/// `D3D12_PACKED_MIP_INFO`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PackedMips {
    pub standard: u8,
    pub packed: u8,
    pub tiles: u32,
    pub start: u32,
}

/// `D3D12_SUBRESOURCE_TILING`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubresourceTiling {
    pub width: u32,
    pub height: u16,
    pub depth: u16,
    pub start: u32,
}

const TILE: u64 = 64 << 10;

/// `(total tiles, packed mips, tile shape in texels, in: room / out: count, first,
/// subresource tilings)`, in 64 KiB tiles of plane 0, for 2D 64 KiB modes only (others fail,
/// as on the console). The mip tail is the packed part, tile 0 of each slice; tilings list
/// the standard mips of every slice in turn. With a tail the console's library lists two
/// slices at most and zeroes all but the first; so does this (the title reads slice 0 only).
extern "win64" fn tiling(
    this: This,
    tiles: *mut u32,
    packed: *mut PackedMips,
    shape: *mut [u32; 3],
    count: *mut u32,
    first: u32,
    out: *mut SubresourceTiling,
) -> HRESULT {
    let c = computer(this);
    let l = &c.texture.planes[0].layout;
    if l.alignment != TILE {
        return E_FAIL;
    }
    if l.thick {
        return E_NOTIMPL;
    }
    let standard = l.first_tail_mip;
    let tail = standard < c.mips;
    let tail_tiles = match standard {
        0 => l.slice_size / TILE,
        s if s < c.mips => l.mips[s as usize - 1].offset / TILE,
        _ => 0,
    };
    let block = l.desc.block;
    // SAFETY: each output is null or room for its value; `out` has room for `*count` entries.
    unsafe {
        if let Some(t) = tiles.as_mut() {
            *t = (l.size / TILE) as u32;
        }
        if let Some(p) = packed.as_mut() {
            *p = PackedMips {
                standard: standard as u8,
                packed: (c.mips - standard) as u8,
                tiles: tail_tiles as u32,
                start: 0,
            };
        }
        if let Some(s) = shape.as_mut() {
            *s = [l.block[0] * block, l.block[1] * block, l.block[2]];
        }
        if let Some(n) = count.as_mut() {
            let slices = if tail { l.slices.min(2) } else { l.slices };
            let wanted = (standard * slices).saturating_sub(first).min(*n);
            for i in 0..wanted {
                let (slice, mip) = ((first + i) / standard, (first + i) % standard);
                let m = &l.mips[mip as usize];
                let entry = if tail && slice > 0 {
                    SubresourceTiling::default()
                } else {
                    SubresourceTiling {
                        width: m.pitch / l.block[0],
                        height: (m.rows / l.block[1]) as u16,
                        depth: 1,
                        start: ((u64::from(slice) * l.slice_size + m.offset) / TILE) as u32,
                    }
                };
                out.add(i as usize).write(entry);
            }
            *n = wanted;
        }
    }
    S_OK
}

/// Slot 0x30 `(plane, mip, x, y, z or slice, sample, bit position)`: an element's byte offset
/// from the texture's start. The title reads texels of a 128x4 `4KB_S` texture on the CPU
/// through it; an error returned as an offset made it read wild memory. 0 if outside.
#[allow(clippy::too_many_arguments)]
extern "win64" fn element_offset(
    this: This,
    plane: u32,
    mip: u32,
    x: u64,
    y: u32,
    z: u32,
    _sample: u32,
    bit: *mut u32,
) -> u64 {
    if !bit.is_null() {
        // SAFETY: the caller passes room for the bit position or null.
        unsafe { bit.write(0) };
    }
    let Some(p) = computer(this).texture.planes.get(plane as usize) else {
        return 0;
    };
    let x = u32::try_from(x).unwrap_or(u32::MAX);
    match p.layout.offset(mip, x, y, z) {
        Ok(at) => p.offset + at,
        Err(e) => {
            eprintln!(
                "nativ64-victory: xg: texel outside its texture ({e:?}, mip {mip}, {x}, {y}, {z})"
            );
            0
        }
    }
}

/// Slots the title does not call: size, alignment, offsets, coordinates, view descriptor,
/// tiled-resource query.
extern "win64" fn unused(this: This) -> HRESULT {
    eprintln!(
        "nativ64-victory: xg: unimplemented texture computer method ({:?})",
        computer(this).desc
    );
    E_NOTIMPL
}

#[repr(C)]
struct Vtable([*const (); 13]);
// SAFETY: function addresses only.
unsafe impl Sync for Vtable {}

static VTABLE: Vtable = Vtable([
    add_ref as *const (),        // 0x00
    release as *const (),        // 0x08
    layout as *const (),         // 0x10
    unused as *const (),         // 0x18 size
    unused as *const (),         // 0x20 alignment
    unused as *const (),         // 0x28 mip offset
    element_offset as *const (), // 0x30
    unused as *const (),         // 0x38 element coordinate
    copy_into as *const (),      // 0x40
    copy_from as *const (),      // 0x48
    tiling as *const (),         // 0x50
    unused as *const (),         // 0x58 view descriptor
    unused as *const (),         // 0x60 tiled resource?
]);

/// Slot types, as the title calls them (also for tests).
pub mod slot {
    use super::*;
    pub type Release = unsafe extern "win64" fn(This) -> u32;
    pub type GetLayout = unsafe extern "win64" fn(This, *mut LayoutOut) -> HRESULT;
    pub type ElementOffset =
        unsafe extern "win64" fn(This, u32, u32, u64, u32, u32, u32, *mut u32) -> u64;
    pub type CopyInto =
        unsafe extern "win64" fn(This, *mut u8, u32, u32, *const u8, u32, u32) -> HRESULT;
    pub type CopyFrom =
        unsafe extern "win64" fn(This, *mut u8, u32, u32, u32, *const u8, u32, u32) -> HRESULT;
    pub type Tiling = unsafe extern "win64" fn(
        This,
        *mut u32,
        *mut PackedMips,
        *mut [u32; 3],
        *mut u32,
        u32,
        *mut SubresourceTiling,
    ) -> HRESULT;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(width: u64, height: u32, mips: u16, format: u32, layout: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            width,
            height,
            depth_or_array: 1,
            mips,
            format,
            samples: 1,
            layout,
            ..Default::default()
        }
    }

    /// Method `index` of a computer, as the title calls it (through the object's table).
    fn method<T: Copy>(c: This, index: usize) -> T {
        // SAFETY: the computer is live; T is the slot's function type.
        unsafe {
            let table = *(c as *const *const *const ());
            std::mem::transmute_copy(&*table.add(index))
        }
    }

    fn make(d: &ResourceDesc) -> This {
        let mut c = std::ptr::null_mut();
        assert_eq!(unsafe { XGCreateTextureComputer(d, &mut c) }, S_OK);
        c
    }

    /// Element offsets: linear rows of 1 KiB (128 elements), 0 outside.
    #[test]
    fn element_offsets_follow_the_layout() {
        let c = make(&desc(128, 4, 1, 11, 0x100));
        let offset: slot::ElementOffset = method(c, 6);
        let mut bit = 7;
        unsafe {
            assert_eq!(offset(c, 0, 0, 3, 1, 0, 0, &mut bit), (128 + 3) * 8);
            assert_eq!(bit, 0);
            assert_eq!(offset(c, 0, 0, 128, 0, 0, 0, std::ptr::null_mut()), 0);
            method::<slot::Release>(c, 1)(c);
        }
    }

    #[test]
    fn suggestions_follow_the_use() {
        let mut out = 0;
        let mut d = desc(256, 256, 1, 98, 0);
        unsafe {
            assert_eq!(XGSuggestSwizzleMode(&d, 0, &mut out), S_OK);
            assert_eq!(out, 0x105);
            d.flags = ALLOW_RENDER_TARGET;
            XGSuggestSwizzleMode(&d, 0, &mut out);
            assert_eq!(out, 0x11b);
            d.flags = ALLOW_DEPTH_STENCIL;
            XGSuggestSwizzleMode(&d, 0, &mut out);
            assert_eq!(out, 0x118);
            assert_eq!(
                XGSuggestSwizzleMode(std::ptr::null(), 0, &mut out),
                E_INVALIDARG
            );
        }
    }

    /// The title's calls: layout, then a copy in and out of each mip.
    #[test]
    fn layout_and_copies_through_the_object() {
        // 256x256 BC7, full chain, 64 KiB display mode.
        let c = make(&desc(256, 256, 0, 98, 0x10a));
        // SAFETY: plain data, filled by the call.
        let mut l: Box<LayoutOut> = Box::new(unsafe { std::mem::zeroed() });
        let get: slot::GetLayout = method(c, 2);
        assert_eq!(unsafe { get(c, &mut *l) }, S_OK);
        assert_eq!(
            (l.size, l.alignment, l.mips, l.planes),
            (131072, 65536, 9, 1)
        );
        let p = &l.plane[0];
        assert_eq!((p.standard_mips, p.tail_mips, p.element_bytes), (1, 8, 16));
        assert_eq!((p.mips[0].offset, p.mips[0].pitch_bytes), (65536, 1024));
        assert_eq!((p.mips[1].offset, p.mips[1].in_tail), (32768, 1));

        let (into, from): (slot::CopyInto, slot::CopyFrom) = (method(c, 8), method(c, 9));
        let mut tiled = vec![0u8; l.size as usize];
        for mip in 0..9u32 {
            let m = &p.mips[mip as usize];
            let row = m.elements[0] * 16;
            let rows: Vec<u8> = (0..row * m.elements[1]).map(|i| (i ^ mip) as u8).collect();
            unsafe {
                assert_eq!(
                    into(c, tiled.as_mut_ptr(), 0, mip, rows.as_ptr(), row, 0),
                    S_OK
                );
                let mut back = vec![0u8; rows.len()];
                assert_eq!(
                    from(c, back.as_mut_ptr(), 0, mip, 0, tiled.as_ptr(), row, 0),
                    S_OK
                );
                assert_eq!(back, rows, "mip {mip}");
            }
        }
        // 0x50: one tile for the tail, one for mip 0.
        let tiling: slot::Tiling = method(c, 10);
        let (mut tiles, mut shape, mut n) = (0, [0; 3], 4);
        let mut packed = PackedMips::default();
        let mut subs = [SubresourceTiling::default(); 4];
        unsafe {
            assert_eq!(
                tiling(
                    c,
                    &mut tiles,
                    &mut packed,
                    &mut shape,
                    &mut n,
                    0,
                    subs.as_mut_ptr()
                ),
                S_OK
            );
        }
        assert_eq!(
            (tiles, packed.standard, packed.packed, packed.tiles),
            (2, 1, 8, 1)
        );
        assert_eq!((shape, n, subs[0].start), ([256, 256, 1], 1, 1));
        assert_eq!(release(c), 0);

        // 4 KiB modes have no 64 KiB tiling.
        let null = std::ptr::null_mut::<u8>();
        let c = make(&desc(256, 256, 0, 98, 0x105));
        unsafe {
            assert_eq!(
                tiling(
                    c,
                    &mut tiles,
                    null.cast(),
                    null.cast(),
                    null.cast(),
                    0,
                    null.cast()
                ),
                E_FAIL
            );
        }
        assert_eq!(release(c), 0);
    }

    #[test]
    fn bad_descriptions_fail() {
        let mut c = std::ptr::null_mut();
        unsafe {
            let bad = desc(256, 256, 1, 0, 0x10a);
            assert_eq!(XGCreateTextureComputer(&bad, &mut c), E_INVALIDARG);
            let bad = desc(256, 256, 1, 28, 0x103);
            assert_eq!(XGCreateTextureComputer(&bad, &mut c), E_INVALIDARG);
            assert_eq!(
                XGCreateTextureComputer(std::ptr::null(), &mut c),
                E_INVALIDARG
            );
        }
        assert_eq!(EXPORTS.len(), 2);
    }
}

#[cfg(feature = "direct-vulkan")]
mod direct;
