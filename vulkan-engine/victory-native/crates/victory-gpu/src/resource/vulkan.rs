//! The console object owns its usual backing. Vulkan captures the current
//! physical pages of a referenced range when the console queue accepts work.
use super::*;
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use victory_formats::texture::TextureDesc;

#[derive(Debug)]
pub(crate) struct Info {
    _owner: Option<Arc<owned::Owner>>,
    pub id: u64,
    pub address: usize,
    pub size: usize,
    pub texture: Option<TextureDesc>,
}
static LIVE: LazyLock<Mutex<HashMap<usize, Arc<Info>>>> = LazyLock::new(Default::default);
pub(crate) fn get(object: usize) -> Result<Arc<Info>> {
    LIVE.lock()
        .unwrap()
        .get(&object)
        .cloned()
        .context("unregistered-resource")
}
pub(crate) fn buffer_at(address: usize) -> Result<(Arc<Info>, usize)> {
    let live = LIVE.lock().unwrap();
    let r = live
        .values()
        .filter(|r| r.texture.is_none() && address >= r.address && address - r.address < r.size)
        .max_by_key(|r| r.id)
        .context("unregistered-buffer-address")?;
    Ok((r.clone(), address - r.address))
}
/// Hands out `r`, registered for capture. A resource this host cannot describe (a texture
/// layout it does not know, no address) is handed out all the same, as the reference host
/// hands it out, but not registered: it is counted as `resource/<reason>`, and a draw,
/// dispatch or copy that uses it fails its capture (`unregistered-resource`) and is left out or
/// refused there. (A failed creation stops the title at its own breakpoint.)
pub(super) fn register(mut r: Box<Resource>, iid: *const Iid, out: *mut This) -> HRESULT {
    let mut info = match describe(&r.desc, r.data() as usize) {
        Ok(info) => info,
        Err(e) => {
            crate::vulkan::refused(format!("resource/{e}"));
            return object::hand_out(RESOURCE, r, iid, &RESOURCE_IIDS, out);
        }
    };
    info._owner = owned::take(&mut r);
    LIVE.lock()
        .unwrap()
        .insert(std::ptr::from_ref(&*r) as usize, Arc::new(info));
    object::hand_out(RESOURCE, r, iid, &RESOURCE_IIDS, out)
}
pub(super) fn forget(r: &mut Resource) {
    let key = std::ptr::from_mut(r) as usize;
    let info = LIVE.lock().unwrap().remove(&key);
    crate::descriptor::forget(key);
    drop(info);
}

pub(crate) fn footprint(p: &PlacedFootprint) -> crate::vulkan::commands::Footprint {
    crate::vulkan::commands::Footprint {
        offset: p.offset as usize,
        format: p.format,
        width: p.width,
        height: p.height,
        depth: p.depth,
        pitch: p.row_pitch,
    }
}

// A typeless allocation needs a concrete Vulkan base format. The view still
// supplies the typed interpretation and must belong to the same format family.
fn typed_format(format: u32, flags: u32) -> u32 {
    match format {
        1 => 2,
        5 => 6,
        9 => 10,
        15 => 16,
        19 => 20,
        23 => 24,
        27 => 28,
        33 => 34,
        39 if flags & 2 != 0 => 40,
        39 => 41,
        44 => 45,
        48 => 49,
        53 if flags & 2 != 0 => 55,
        53 => 54,
        60 => 61,
        70 => 71,
        73 => 74,
        76 => 77,
        79 => 80,
        82 => 83,
        90 => 87,
        94 => 95,
        97 => 98,
        _ => format,
    }
}
fn describe(d: &ResourceDesc, address: usize) -> Result<Info> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let (texture, size) = if d.dimension == BUFFER {
        (None, d.width)
    } else {
        let Some(t) = texture_layout(d) else {
            anyhow::bail!("console-texture-layout");
        };
        let l = &t.planes[0].layout.desc;
        (
            Some(TextureDesc {
                dimension: l.dimension,
                width: l.width,
                height: l.height,
                depth_or_array: d.depth_or_array_size.into(),
                mips: l.mips,
                format: typed_format(d.format, d.flags),
                samples: l.samples,
                swizzle: l.swizzle,
            }),
            t.size,
        )
    };
    anyhow::ensure!(
        size != 0 && address != 0 && address.checked_add(usize::try_from(size)?).is_some(),
        "invalid resource span"
    );
    Ok(Info {
        _owner: None,
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        address,
        size: usize::try_from(size)?,
        texture,
    })
}
pub(crate) fn placed_description(raw: &[u32; 14], address: usize) -> Result<Arc<Info>> {
    // ResourceDesc contains only integer fields; these are the console's 56 bytes.
    let desc = unsafe { raw.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    Ok(Arc::new(describe(&desc, address)?))
}

pub(super) fn map(r: &Resource, sub: u32, out: *mut *mut u8) -> HRESULT {
    let offset = if r.desc.dimension == BUFFER {
        if sub != 0 {
            return E_INVALIDARG;
        }
        0
    } else {
        let Ok(info) = get(std::ptr::from_ref(r) as usize) else {
            return E_INVALIDARG;
        };
        let Some(desc) = info.texture else {
            return E_INVALIDARG;
        };
        let layout = match victory_vulkan::tiling::TitleLayout::new(&desc, info.address) {
            Ok(l) => l,
            Err(e) => return crate::vulkan::report_error("map", &e),
        };
        let levels = layout.texture.planes[0].layout.desc.mips;
        let layers = if r.desc.dimension == TEXTURE_3D {
            1
        } else {
            u32::from(r.desc.depth_or_array_size)
        };
        let plane = (sub / levels / layers) as usize;
        if plane >= layout.texture.planes.len() {
            return E_INVALIDARG;
        }
        match layout.offset(plane, sub % levels, (sub / levels) % layers) {
            Ok(off) => off,
            Err(e) => return crate::vulkan::report_error("map", &e),
        }
    };
    if !out.is_null() {
        unsafe {
            out.write(r.data().wrapping_add(offset as usize));
        }
    }
    S_OK
}

mod owned;
pub(crate) use owned::range as owned_range;
