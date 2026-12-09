//! Fixed legacy UI and native scene output for the reviewed 1.0.2.1 image.
//! Based on larp's native SDR profile. No virtual HUD or runtime resizing.
use nativ64::image_patch::{Patch, PatchSet, Patcher};

pub(crate) fn supports(size: (u32, u32)) -> bool {
    matches!(size, (3440, 1440) | (5120, 1440) | (2560, 1080))
}

const COPY: u32 = 0x01d7_0b98;
const PADDING: u32 = 0x055f_f285;
const STORE: [u8; 11] = [0xc5, 0xfc, 0x11, 0x86, 0x38, 6, 0, 0, 0xc5, 0xf8, 0x77];

fn jump(code: &mut Vec<u8>, start: u32, target: u32) {
    let next = start + code.len() as u32 + 5;
    code.push(0xe9);
    code.extend_from_slice(&(target as i32 - next as i32).to_le_bytes());
}

fn profile((w, h): (u32, u32), series_s: bool) -> PatchSet {
    // Replay the displaced final video-block store. Before the copy returns,
    // force the legacy flag and both dimension pairs in its destination.
    let mut code = STORE[..8].to_vec();
    code.extend_from_slice(&[0xc6, 0x86, 0x38, 6, 0, 0, 1]); // mov byte [rsi+638h], 1
    for (offset, x, y) in [(0x3c, 3840u32, 2160u32), (0x54, w, h)] {
        code.extend_from_slice(&[0x48, 0xb8]); // mov rax, width | height << 32
        code.extend_from_slice(&x.to_le_bytes());
        code.extend_from_slice(&y.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x89, 0x86, offset, 6, 0, 0]);
    }
    code.extend_from_slice(&STORE[8..]); // vzeroupper
    jump(&mut code, PADDING, COPY + STORE.len() as u32);
    let mut branch = Vec::new();
    jump(&mut branch, COPY, PADDING);
    branch.resize(STORE.len(), 0x90);

    let mode = |x: u32, y: u32| [x, y, 60, 1].map(u32::to_le_bytes).concat();
    let (pool, old) = if series_s {
        (0x0247_ad45, [0xb8, 0, 0, 0x20, 5])
    } else {
        (0x0247_ad4a, [0xb9, 0, 0, 0, 4])
    };
    let mut new = old;
    new[1..].copy_from_slice(&super::ui_pool_bytes_for(w, h).to_le_bytes());
    PatchSet {
        name: "native_output".into(),
        patches: vec![
            Patch::new("settings padding", PADDING, &[0xcc; 59], &code),
            Patch::new("settings copy", COPY, &STORE, &branch),
            Patch::new("SDR mode", 0x0615_c100, &mode(3840, 2160), &mode(w, h)),
            Patch::new(
                "temporal scale",
                0x028f_1e7e,
                &(2.0f32 / 3.0).to_le_bytes(),
                &1f32.to_le_bytes(),
            ),
            Patch::new("UI pool", pool, &old, &new),
        ],
    }
}

fn place(
    p: &mut Patcher,
    set: &PatchSet,
    entries: &[larp_game::hooks::Function],
) -> Result<(), String> {
    for entry in entries {
        let at = entry.rva;
        if set.patches.iter().any(|site| {
            let start = site.rva as usize;
            start < at + entry.entry.len() && at < start + site.expect.len()
        }) {
            return Err(format!(
                "upscaler entry overlaps native output at title+{at:#x}"
            ));
        }
        if p.bytes(at as u32, entry.entry.len()) != Some(entry.entry) {
            return Err(format!("unexpected upscaler entry at title+{at:#x}"));
        }
    }
    // Check the whole padding span, including the bytes after the return jump.
    p.apply(set)
        .map_err(|why| format!("native SDR profile refused: {why}"))
}

pub(super) fn install(
    p: &mut Patcher,
    size: (u32, u32),
    series_s: bool,
    reviewed: bool,
) -> Result<usize, String> {
    if !reviewed {
        return Err("source PE SHA-256 does not match 1.0.2.1".into());
    }
    if larp_core::NATIVE_OUTPUT.get().is_some() || larp_gpu::selected_present_size().is_some() {
        return Err("native output already committed".into());
    }
    let set = profile(size, series_s);
    let entries = if crate::imports::upscaler_wanted() {
        let mode = larp_game::hooks::hooks(super::table_key())
            .and_then(|h| h.upscaler_mode)
            .ok_or("no upscaler table for native output")?;
        vec![mode.pick, mode.render_size, mode.reset_sizes]
    } else {
        Vec::new()
    };
    place(p, &set, &entries)?;
    larp_core::NATIVE_OUTPUT
        .set(size)
        .map_err(|_| "native output already committed")?;
    if larp_gpu::hud_layout::use_fixed_layout() {
        eprintln!("nativ64-larp: ignoring LARP_EXPERIMENTAL_VIRTUAL_HUD=1 for the fixed-layout native output profile");
    }
    larp_gpu::set_present_size(size.0, size.1);
    Ok(set.patches.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_profile_is_checked_before_the_first_write() {
        let set = profile((2560, 1080), true);
        let len = set
            .patches
            .iter()
            .map(|p| p.rva as usize + p.expect.len())
            .max()
            .unwrap();
        let mut bytes = vec![0u8; len];
        for site in &set.patches {
            bytes[site.rva as usize..][..site.expect.len()].copy_from_slice(&site.expect);
        }
        for bad in &set.patches {
            let end = bad.rva as usize + bad.expect.len() - 1;
            bytes[end] ^= 1;
            let mut p = Patcher::new(bytes.as_mut_ptr(), len, &[]);
            assert!(place(&mut p, &set, &[]).is_err());
            bytes[end] ^= 1;
            for site in &set.patches {
                assert_eq!(
                    &bytes[site.rva as usize..][..site.expect.len()],
                    site.expect
                );
            }
        }
        let pick = larp_game::hooks::hooks(super::super::table_key())
            .unwrap()
            .upscaler_mode
            .unwrap()
            .pick;
        let overlap = larp_game::hooks::Function {
            rva: PADDING as usize + 58,
            ..pick
        };
        let mut p = Patcher::new(bytes.as_mut_ptr(), len, &[]);
        assert!(
            place(&mut p, &set, &[overlap])
                .unwrap_err()
                .contains("overlaps")
        );
        assert!(
            place(&mut p, &set, &[pick])
                .unwrap_err()
                .contains("unexpected upscaler entry")
        );
        for site in &set.patches {
            assert_eq!(
                p.bytes(site.rva, site.expect.len()),
                Some(site.expect.as_slice())
            );
        }
    }
}
