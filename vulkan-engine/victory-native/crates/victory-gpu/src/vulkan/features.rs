use super::{healthy, object, refused, runtime};
use crate::object::{HRESULT, This};
use std::ffi::c_void;
use windows::Win32::Graphics::Direct3D12::*;

pub(super) extern "win64" fn removed(_: This) -> HRESULT {
    if healthy() {
        object::S_OK
    } else {
        0x887a0005u32 as HRESULT
    }
}

pub(super) extern "win64" fn query(this: This, kind: u32, data: *mut c_void, len: u32) -> HRESULT {
    let size = match kind {
        // The options (an RDNA 2 console's), the architecture (one node, unified memory) and
        // the feature levels: the console's answers, which the reference host gives without a
        // device of its own.
        0..=2 => return crate::device::check_feature_support(this, kind, data, len),
        3 => 12,
        4 => 16,
        _ => return refused(format!("device-feature-{kind}")),
    };
    if data.is_null() || len != size {
        return object::E_INVALIDARG;
    }
    // Both console structures consist entirely of 32-bit words.
    let q = unsafe { std::slice::from_raw_parts_mut(data.cast::<u32>(), (size / 4) as usize) };
    let f = match runtime::format_support(q[0]) {
        Ok(f) => f,
        Err(e) => {
            // The Vulkan worker could not answer (it has stopped): answered as the reference
            // host answers every format (all uses, one quality level for 1, 2, 4 and 8
            // samples), and counted. (An unknown format is answered by the worker: no uses.)
            refused(format!("device-format/{e}"));
            if kind == 4 {
                q[3] = u32::from(matches!(q[1], 1 | 2 | 4 | 8));
            } else {
                q[1] = 0x7fff_ffff;
                q[2] = 0xffff;
            }
            return object::S_OK;
        }
    };
    if kind == 4 {
        // The flags (tiled resources) are ignored, as on the reference host.
        q[3] = u32::from(q[1].is_power_of_two() && f.samples & q[1] != 0);
    } else {
        let mut flags = 0;
        for (on, bit) in [
            (f.vertex, D3D12_FORMAT_SUPPORT1_IA_VERTEX_BUFFER),
            (f.texture_2d, D3D12_FORMAT_SUPPORT1_TEXTURE2D),
            (f.sampled, D3D12_FORMAT_SUPPORT1_SHADER_LOAD),
            (f.filtered, D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE),
            (f.color, D3D12_FORMAT_SUPPORT1_RENDER_TARGET),
            (f.blend, D3D12_FORMAT_SUPPORT1_BLENDABLE),
            (f.depth, D3D12_FORMAT_SUPPORT1_DEPTH_STENCIL),
        ] {
            if on {
                flags |= bit.0 as u32;
            }
        }
        q[1] = flags;
        q[2] = 0;
    }
    object::S_OK
}
