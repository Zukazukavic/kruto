//! The size the title draws its scene at, the size of its output, and its upscaler.
//!
//! What the stock image does (title.exe 1.0.2.1): on Series X it presents
//! 3840x2160 and draws the scene at 2/3 of it (2560x1440), which its own temporal pass scales
//! up (renderer 6); on Series S it presents 1920x1080 from a 1280x720 scene through its
//! FidelityFX path (renderer 7: `amd_fidelityfx_loader_xbox.dll`, FSR 4).
//!
//! The choices here, each a set of patches checked whole:
//! - A 2560x1440 output on Series X ([`output_1440p`]; `VICTORY_NATIVE_1440P`,
//!   `VICTORY_RENDER_1080P`, `VICTORY_RENDER_720P`): the title's own settings get what Series
//!   S's preset gives them (the legacy interface flag, the legacy interface size 3840x2160)
//!   with a 2560x1440 output, written by a cave in its int3 padding each time the settings are
//!   stored; its interface memory pool grows to hold the legacy surfaces; the temporal pass's
//!   scene scale becomes the scene's share of 2560. The display mode the title is offered
//!   stays 3840x2160, as on Series S. From VIctory-NVIDIA `apps/victory/src/native_1440p.rs`
//!   (DexNom's fork), as PR #541 (Remorc-e) changed it, and PR #134 (beamdotdev) for 720p.
//! - The full-size scene on Series X ([`native_scene`], `VICTORY_NATIVE_4K`): the temporal
//!   pass's scale 1, and the two budgets the image holds for a 2560x1440 scene made bigger:
//!   the render-target heap ([`rt_heap`]) and the scene pool ([`scene_pool`], whose per-unit
//!   array moves to a room of ours after the image). From PR #1274 (fox-5090).
//! - The title's own temporal pass on Series S ([`temporal_renderer`],
//!   `VICTORY_RENDERER_TEMPORAL`): the renderer choice made to answer 6. From PR #1299.
//!
//! None of these needs DLSS, Streamline or FSR libraries of the host.

use super::{jump, rel32, Switches};
use nativ64::console::Model;
use nativ64::image_patch::{Patch, PatchSet, Patcher, Room};

pub const WIDTH: u32 = 2560;
pub const HEIGHT: u32 = 1440;

/// The scene choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    /// A 2560x1440 output, the scene at `(w, h)` (2560x1440, 1920x1080 or 1280x720).
    Out1440(u32, u32),
    /// The 3840x2160 output, the scene at 3840x2160.
    Native4k,
}

impl Scene {
    /// What the switches ask for: the smallest 1440p scene asked for, else the full-size one.
    pub fn asked(on: &dyn Fn(&str) -> bool) -> Option<Scene> {
        if on("VICTORY_RENDER_720P") {
            Some(Scene::Out1440(1280, 720))
        } else if on("VICTORY_RENDER_1080P") {
            Some(Scene::Out1440(1920, 1080))
        } else if on("VICTORY_NATIVE_1440P") {
            Some(Scene::Out1440(WIDTH, HEIGHT))
        } else if on("VICTORY_NATIVE_4K") {
            Some(Scene::Native4k)
        } else {
            None
        }
    }

    pub fn is_1440p(self) -> bool {
        matches!(self, Scene::Out1440(..))
    }
}

/// Asks for `choice` on `model` (Series X only).
pub fn apply(choice: Scene, switches: &Switches, model: Model, patcher: &mut Patcher) {
    if model != Model::SeriesX {
        eprintln!("nativ64-victory: the scene's size ({choice:?}) is known for Series X only: not patched on {}", model.name());
        return;
    }
    match choice {
        Scene::Out1440(w, _) => {
            let Some(set) = output_1440p(w) else { return };
            if patcher.apply(&set).is_ok() {
                eprintln!("nativ64-victory: a 2560x1440 output, the scene at {choice:?} (the interface laid out as on Series S)");
            }
        }
        Scene::Native4k => {
            let heap = switches.rt_heap_mb.unwrap_or(NATIVE_4K_RT_HEAP_MB);
            let pool = switches.scene_pool_mb.unwrap_or(NATIVE_4K_SCENE_POOL_MB);
            // The budgets first: a full-size scene without them stops at the title's
            // out-of-memory break (+0x2219650).
            let (Some(heap_set), Some(units)) = (rt_heap(heap), pool_units(pool)) else {
                eprintln!("nativ64-victory: VICTORY_NATIVE_4K: heap {heap} MB or pool {pool} MB not more than stock: not patched");
                return;
            };
            if patcher.apply(&heap_set).is_err() {
                return;
            }
            let Some(room) = patcher.room("scene pool units", units as usize * 8 + 0x1000, Room::Data) else {
                return;
            };
            let Some(pool_set) = scene_pool(units, patcher.base(), room) else { return };
            if patcher.apply(&pool_set).is_err() {
                return;
            }
            if patcher.apply(&native_scene()).is_ok() {
                eprintln!("nativ64-victory: the full-size 3840x2160 scene, render-target heap {heap} MB, scene pool {pool} MB");
            }
        }
    }
}

/// The temporal pass's scene scale: `mov dword [rcx+0x90], 2/3` (in +0x28f1e70).
const TEMPORAL_SCALE: u32 = 0x028f_1e78;
const STOCK_TEMPORAL_SCALE: [u8; 10] = [0xc7, 0x81, 0x90, 0, 0, 0, 0xab, 0xaa, 0x2a, 0x3f];

fn temporal_scale(scale: f32) -> Patch {
    Patch {
        name: format!("temporal pass scene scale {scale}"),
        rva: TEMPORAL_SCALE,
        expect: STOCK_TEMPORAL_SCALE.to_vec(),
        offset: 6,
        write: scale.to_le_bytes().to_vec(),
    }
}

/// The Series X SDR display mode in the title's data (3840x2160 at 60): checked, not changed.
const SDR_MODE: u32 = 0x0615_c100;
const STOCK_SDR_MODE: [u8; 16] = [0, 0x0f, 0, 0, 0x70, 0x08, 0, 0, 0x3c, 0, 0, 0, 1, 0, 0, 0];
/// The interface memory pool's size in the interface setup (+0x247ad10): `mov ecx, 0x4000000`,
/// the Series X value (Series S 0x5200000, picked by a `cmovne` on the title's Series S check).
const UI_POOL: u32 = 0x0247_ad4a;
const STOCK_UI_POOL: [u8; 5] = [0xb9, 0, 0, 0, 4];
/// The settings collection's copy (+0x1d70750), which every store of the settings goes
/// through: its last store of the video block and the `vzeroupper` after it. The video
/// settings start at +0x450 of the collection: the legacy interface flag at +0x638 (a byte),
/// the legacy interface size at +0x63c/+0x640, the output size at +0x654/+0x658.
const SETTINGS_COPY: u32 = 0x01d7_0b98;
const STOCK_SETTINGS_COPY: [u8; 11] = [0xc5, 0xfc, 0x11, 0x86, 0x38, 0x06, 0, 0, 0xc5, 0xf8, 0x77];
/// int3 padding between two functions (59 bytes up to the next one at +0x55ff2c0).
const SETTINGS_CAVE: u32 = 0x055f_f285;
const SETTINGS_CAVE_LEN: usize = 59;
const LEGACY_UI: (u32, u32) = (3840, 2160);

/// Bytes of one 64 KiB-aligned, 64 KiB-tiled RGBA8 interface surface.
fn ui_surface_bytes(width: u32, height: u32) -> Option<u64> {
    use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
    let texture = Texture::new(&TextureDesc {
        dimension: Dimension::Tex2d,
        width,
        height,
        depth_or_array: 1,
        mips: 1,
        format: 28,
        samples: 1,
        swizzle: Swizzle::SW_64KB_D_X,
    })
    .ok()?;
    Some(texture.size.next_multiple_of(64 * 1024))
}

/// The interface pool with the legacy flag set: two 3840x2160 legacy surfaces and two
/// 2560x1440 targets, rounded to 2 MiB (the title asserts that no more than 0x1fffff of it is
/// left over, +0x247af25; the stock 64 MiB had no room for the legacy surfaces).
pub fn ui_pool_bytes() -> Option<u32> {
    let all = ui_surface_bytes(LEGACY_UI.0, LEGACY_UI.1)? * 2 + ui_surface_bytes(WIDTH, HEIGHT)? * 2;
    u32::try_from(all.next_multiple_of(2 << 20)).ok()
}

/// The cave: the copy's store (as `vmovdqu`, the same store), the three settings as Series S
/// has them with a 2560x1440 output, `vzeroupper`, and the jump back after the patched site.
pub fn settings_cave() -> Option<Vec<u8>> {
    let pair = |w: u32, h: u32| (u64::from(h) << 32 | u64::from(w)).to_le_bytes();
    let mut cave = Vec::with_capacity(SETTINGS_CAVE_LEN);
    cave.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]); // vmovdqu [rsi+0x638], ymm0
    cave.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 0x01]); // mov byte [rsi+0x638], 1
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, legacy size
    cave.extend_from_slice(&pair(LEGACY_UI.0, LEGACY_UI.1));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]); // mov [rsi+0x63c], rax
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, output size
    cave.extend_from_slice(&pair(WIDTH, HEIGHT));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]); // mov [rsi+0x654], rax
    cave.extend_from_slice(&[0xc5, 0xf8, 0x77]); // vzeroupper
    let back = jump(u64::from(SETTINGS_CAVE) + cave.len() as u64, u64::from(SETTINGS_COPY) + STOCK_SETTINGS_COPY.len() as u64)?;
    cave.extend_from_slice(&back);
    (cave.len() <= SETTINGS_CAVE_LEN).then_some(cave)
}

/// `jmp cave` and `nop`s over the copy's last store.
fn settings_jump() -> Option<Vec<u8>> {
    let mut site = vec![0x90; STOCK_SETTINGS_COPY.len()];
    site[..5].copy_from_slice(&jump(u64::from(SETTINGS_COPY), u64::from(SETTINGS_CAVE))?);
    Some(site)
}

/// The 2560x1440 output with the scene `scene_width` wide (2560, 1920 or 1280).
pub fn output_1440p(scene_width: u32) -> Option<PatchSet> {
    let pool = ui_pool_bytes()?;
    let mut pool_write = vec![0xb9];
    pool_write.extend(pool.to_le_bytes());
    let cave = settings_cave()?;
    Some(PatchSet {
        name: "1440p output".into(),
        patches: vec![
            Patch { name: "Series X SDR mode (checked)".into(), rva: SDR_MODE, expect: STOCK_SDR_MODE.to_vec(), offset: 0, write: vec![] },
            Patch::new("interface pool size", UI_POOL, &STOCK_UI_POOL, &pool_write),
            Patch {
                name: "settings cave".into(),
                rva: SETTINGS_CAVE,
                expect: vec![0xcc; SETTINGS_CAVE_LEN],
                offset: 0,
                write: cave,
            },
            Patch::new("settings copy into the cave", SETTINGS_COPY, &STOCK_SETTINGS_COPY, &settings_jump()?),
            temporal_scale(scene_width as f32 / WIDTH as f32),
        ],
    })
}

/// The full-size scene: the temporal pass's scale 1 (its own pass still resolves the picture).
pub fn native_scene() -> PatchSet {
    PatchSet { name: "full-size scene".into(), patches: vec![temporal_scale(1.0)] }
}

/// The title's heap tables in its read-only data (+0x6186250: 0x50 bytes each, a total and
/// then nine sizes); the second is the Series X's. Its total, and heap 2 (render targets).
const SERIES_X_TOTAL: u32 = 0x0618_6250 + 0x50;
const RT_HEAP: u32 = SERIES_X_TOTAL + 8 + 2 * 8;
const STOCK_TOTAL: u64 = 13_312 << 20;
const STOCK_RT_HEAP: u64 = 2_199 << 20;
/// What upstream ran on an RTX 5090 (6,000 MB still ran out; 12,000 upset the allocator).
pub const NATIVE_4K_RT_HEAP_MB: u64 = 8_000;
pub const NATIVE_4K_SCENE_POOL_MB: u32 = 1_600;

/// Heap 2 `mb` long and the total grown by as much (more than stock, at most 24 GB).
pub fn rt_heap(mb: u64) -> Option<PatchSet> {
    let bytes = mb.checked_mul(1 << 20).filter(|&b| b > STOCK_RT_HEAP && mb <= 24 * 1024)?;
    Some(PatchSet {
        name: "render-target heap".into(),
        patches: vec![
            Patch::new("heap 2 size", RT_HEAP, &STOCK_RT_HEAP.to_le_bytes(), &bytes.to_le_bytes()),
            Patch::new("heap total", SERIES_X_TOTAL, &STOCK_TOTAL.to_le_bytes(), &(STOCK_TOTAL + bytes - STOCK_RT_HEAP).to_le_bytes()),
        ],
    })
}

/// The two loads of the scene pool's unit count (+0x1d488a0): `mov eax, <Series S>; mov esi,
/// <Series X>`, units of 64 KiB (0x2c60, 710 MB, on Series X).
const SCENE_POOL_UNITS: u32 = 0x01d4_88ac;
const STOCK_SCENE_POOL: [u8; 10] = [0xb8, 0x90, 0x12, 0, 0, 0xbe, 0x60, 0x2c, 0, 0];
const STOCK_UNITS: u32 = 0x2c60;
/// The only four places that take the per-unit array's address (+0x75eaee0, sized for the
/// stock count), each `lea reg, [rip+disp]`: the pool's allocation and check (three) and its
/// reservation.
const UNIT_ARRAY_LEAS: [(u32, [u8; 7]); 4] = [
    (0x0247_3fa1, [0x4c, 0x8d, 0x1d, 0x38, 0x6f, 0x17, 0x05]),
    (0x0247_4079, [0x4c, 0x8d, 0x1d, 0x60, 0x6e, 0x17, 0x05]),
    (0x0247_40ec, [0x4c, 0x8d, 0x1d, 0xed, 0x6d, 0x17, 0x05]),
    (0x05eb_278d, [0x4c, 0x8d, 0x05, 0x4c, 0x87, 0x73, 0x01]),
];

/// The pool's count of 64 KiB units for `mb` (more than stock, under 4,096 MB).
pub fn pool_units(mb: u32) -> Option<u32> {
    let units = mb.checked_mul(16)?;
    (units > STOCK_UNITS && units <= 0xffff).then_some(units)
}

/// The pool `units` long, its array at `room` (absolute; the image at `base`).
pub fn scene_pool(units: u32, base: u64, room: u64) -> Option<PatchSet> {
    let mut patches = vec![Patch {
        name: "scene pool units".into(),
        rva: SCENE_POOL_UNITS,
        expect: STOCK_SCENE_POOL.to_vec(),
        offset: 6,
        write: units.to_le_bytes().to_vec(),
    }];
    for (rva, stock) in UNIT_ARRAY_LEAS {
        patches.push(Patch {
            name: format!("scene pool array address at +{rva:#x}"),
            rva,
            expect: stock.to_vec(),
            offset: 3,
            write: rel32(base + u64::from(rva) + 7, room)?.to_vec(),
        });
    }
    Some(PatchSet { name: "scene pool".into(), patches })
}

/// The renderer choice (+0x7e93f0): `mov eax, 6; cmovne eax, ecx` (6 the title's temporal
/// pass; on Series S, whose FidelityFX capability is always reported, ecx is 7) becomes
/// `mov eax, 6` every time. Its per-frame copy (+0x5400190) answers what this one chose.
const RENDERER_SELECTION: u32 = 0x007e_9421;
const STOCK_RENDERER_SELECTION: [u8; 8] = [0xb8, 6, 0, 0, 0, 0x0f, 0x45, 0xc1];

pub fn temporal_renderer() -> PatchSet {
    PatchSet {
        name: "the title's own temporal pass".into(),
        patches: vec![Patch::new("renderer choice", RENDERER_SELECTION, &STOCK_RENDERER_SELECTION, &[0xb8, 6, 0, 0, 0, 0x90, 0x90, 0x90])],
    }
}

/// Every set this module can make, for the test against the title's bytes (rooms at `room`).
pub fn all_sets(base: u64, room: u64) -> Vec<PatchSet> {
    let mut sets: Vec<PatchSet> = [WIDTH, 1920, 1280].iter().filter_map(|&w| output_1440p(w)).collect();
    sets.push(native_scene());
    sets.extend(rt_heap(NATIVE_4K_RT_HEAP_MB));
    sets.extend(pool_units(NATIVE_4K_SCENE_POOL_MB).and_then(|u| scene_pool(u, base, room)));
    sets.push(temporal_renderer());
    sets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_scene_asked_for_wins() {
        let asked = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
            Scene::asked(&move |n| names.iter().any(|x| x == n))
        };
        assert_eq!(asked(&[]), None);
        assert_eq!(asked(&["VICTORY_NATIVE_1440P"]), Some(Scene::Out1440(2560, 1440)));
        assert_eq!(asked(&["VICTORY_NATIVE_1440P", "VICTORY_RENDER_1080P"]), Some(Scene::Out1440(1920, 1080)));
        assert_eq!(asked(&["VICTORY_RENDER_1080P", "VICTORY_RENDER_720P"]), Some(Scene::Out1440(1280, 720)));
        assert_eq!(asked(&["VICTORY_NATIVE_4K"]), Some(Scene::Native4k));
        assert_eq!(asked(&["VICTORY_NATIVE_4K", "VICTORY_NATIVE_1440P"]), Some(Scene::Out1440(2560, 1440)));
    }

    /// Upstream's own checks (PRs #541, #134): the pool, the cave's way back, each scene's
    /// scale giving its width back and keeping the output's shape.
    #[test]
    fn the_1440p_output_is_upstreams() {
        assert_eq!(ui_pool_bytes(), Some(0x05e0_0000));
        let cave = settings_cave().unwrap();
        let back = i32::from_le_bytes(cave[cave.len() - 4..].try_into().unwrap());
        assert_eq!((SETTINGS_CAVE + cave.len() as u32).wrapping_add_signed(back), SETTINGS_COPY + 11);
        let site = settings_jump().unwrap();
        let to = i32::from_le_bytes(site[1..5].try_into().unwrap());
        assert_eq!((SETTINGS_COPY + 5).wrapping_add_signed(to), SETTINGS_CAVE);
        for (w, h) in [(2560u32, 1440u32), (1920, 1080), (1280, 720)] {
            assert_eq!(w * HEIGHT, h * WIDTH);
            let scale = w as f32 / WIDTH as f32;
            assert_eq!(((WIDTH as f32 * scale) as u32, (HEIGHT as f32 * scale) as u32), (w, h));
            let set = output_1440p(w).unwrap();
            let s = set.patches.iter().find(|p| p.rva == TEMPORAL_SCALE).unwrap();
            assert_eq!(s.write, scale.to_le_bytes());
            assert_eq!(set.patches.iter().find(|p| p.rva == UI_POOL).unwrap().write, [0xb9, 0, 0, 0xe0, 0x05]);
        }
        assert_eq!(STOCK_TEMPORAL_SCALE[6..], (2.0f32 / 3.0).to_le_bytes());
    }

    #[test]
    fn the_full_size_scene_grows_both_budgets() {
        let heap = rt_heap(8_000).unwrap();
        assert_eq!(heap.patches[0].write, (8_000u64 << 20).to_le_bytes());
        assert_eq!(u64::from_le_bytes(heap.patches[1].write.clone().try_into().unwrap()), STOCK_TOTAL + (8_000 << 20) - STOCK_RT_HEAP);
        assert!(rt_heap(2_199).is_none() && rt_heap(30_000).is_none());
        assert_eq!(pool_units(1_600), Some(25_600));
        assert!(pool_units(710).is_none() && pool_units(5_000).is_none());
        let base = 0x1_4000_0000u64;
        let room = base + 0xb100000;
        let pool = scene_pool(25_600, base, room).unwrap();
        for p in &pool.patches[1..] {
            let disp = i32::from_le_bytes(p.write.clone().try_into().unwrap());
            assert_eq!((base + u64::from(p.rva) + 7).wrapping_add_signed(i64::from(disp)), room);
        }
        assert_eq!(native_scene().patches[0].write, 1.0f32.to_le_bytes());
    }
}
