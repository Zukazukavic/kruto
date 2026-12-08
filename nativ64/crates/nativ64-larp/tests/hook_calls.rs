//! Placed hooks called through the image, as the title calls them (seam spec WP11, WP12; the
//! pattern of the earlier integration's `tests/patches.rs`, texture probe): on an image shaped as the
//! title's build, the entries of a few sets are written with code after them that ends the
//! function (their prologues undone), the sets' own install functions place them, and the
//! test calls the site.
//!
//! - first_person and rain_height_range: the call reaches the hook, which does what it is for
//!   (holds the view mode, copies the height range), and the hook's saved original runs the
//!   displaced bytes and the code after them, and returns.
//! - reflex, global_tables: the call goes through the hook to the original and returns its
//!   answer (the hooks do nothing visible here: no device, no frame).
//! - stream_band_choice: a replacement, called with the title's arguments, answers the band.
//! - The four detours whose displaced bytes hold a RIP-relative operand (spec 1.1: reflex's
//!   `post_frame_token`, the upscaler's `pick`, `view_pool_free`, heap_events' `flip`): the copy
//!   is aimed at the global the title's instruction reads, and called, it reads that global.
//!
//! Not driven this way, since their hooks go into the renderer's state, which a test has not
//! got: bvh_builder (`larp_gpu::bvh`, host ray tracing makes a device), capacities
//! (`wcdemand` commits the heap's pages), streamed_final, wcheap_final and video_planes
//! (larp-gpu's registries of final ranges and texture events, fed from the pager's windows),
//! descriptor_tables (`tablefill`), render_phases_create (waits for the host pipelines),
//! view_pool_free (`slotfree` holds the slot and calls the original only once no list in flight
//! names it), settings (writes the title's settings block from the settings file), heap_events
//! (with the feed on, each hook reads the frame heaps' globals and feeds larp-gpu's heap), the
//! upscaler (`dlss`), and the replacements of pieces, stream_pager, mips and copyback (the
//! renderer's allocator, handles and readback blocks).
//!
//! The sets keep state set once per process, so this file loads one image, shared by its tests.

mod common;

use common::{Config, HASH, Site};
use nativ64::image_patch::{Patch, PatchSet, Provider};
use nativ64_larp::{hooks, loader};
use std::sync::OnceLock;

/// The sets placed here.
const SETS: [&str; 9] =
    ["range_allocator", "reflex", "global_tables", "upscaler", "view_pool_free", "stream_band_choice", "first_person", "rain_height_range", "heap_events"];

/// Two cells of ours in the image's last page (`.data`): a count the first-person accessor
/// adds to, and the view mode it hands out.
const COUNT: u32 = 0x0B06_C000;
const MODE: u32 = 0x0B06_C010;

fn table() -> &'static larp_game::hooks::Hooks {
    larp_game::hooks::hooks(HASH).unwrap()
}

fn sites() -> Vec<Site> {
    common::sites(&Config { range_allocator: true, upscaler: true, ..Config::this_build() }).into_iter().filter(|s| SETS.contains(&s.set)).collect()
}

fn site(set: &str, name: &str) -> Site {
    sites().into_iter().find(|s| s.set == set && s.name == name).unwrap()
}

/// The image offset a RIP-relative operand of `f` reads: its displacement at `at`, from the
/// end of its instruction at `end`.
fn aimed(f: &larp_game::hooks::Function, at: usize, end: usize) -> u32 {
    let disp = i32::from_le_bytes(f.entry[at..at + 4].try_into().unwrap());
    (f.rva as i64 + end as i64 + i64::from(disp)) as u32
}

fn rel32(from_end: u32, to: u32) -> [u8; 4] {
    (to as i32).wrapping_sub(from_end as i32).to_le_bytes()
}

/// Code after the entries, so that each function placed here returns when its original runs,
/// and the rest of the functions the hooks call into.
fn tails() -> PatchSet {
    let h = table();
    let mut code: Vec<(u32, Vec<u8>)> = Vec::new();
    let after = |f: &larp_game::hooks::Function| (f.rva + f.entry.len()) as u32;
    // Range allocator: lock/unlock increment/decrement the depth at the guest object.
    // After slot_ensure's displaced prologue, return (depth << 32) + this + size + slot[1].
    let object = 0x76B_8E70;
    code.push((0x4B40, vec![0xff, 0x01, 0xc3]));
    code.push((0x4D9_DAB0, vec![0xff, 0x09, 0xc3]));
    let body = after(&hooks::range_allocator::SLOT_ENSURE);
    let mut tail = vec![0x8b, 0x05];
    tail.extend(rel32(body + 6, object));
    tail.extend([0x48, 0xc1, 0xe0, 32, 0x48, 0x01, 0xc8, 0x48, 0x01, 0xd0, 0x48, 0x01, 0xe8,
                 0x48, 0x83, 0xc4, 0x28, 0x5b, 0x5d, 0x5f, 0x5e, 0xc3]);
    code.push((body, tail));
    // Only the real cmp/jcc decides: fall through -> 1, reject target -> 0.
    let next = hooks::range_allocator::FREE_NODE.rva as u32 + 9;
    code.push((next, vec![0xb8, 1, 0, 0, 0, 0xc3]));
    code.push((next + 10, vec![0x31, 0xc0, 0xc3]));
    code.push((0x908_F030, 1022u16.to_le_bytes().to_vec()));
    // reflex: push rsi; sub rsp, 30h | mov rax, rcx; add rsp, 30h; pop rsi; ret
    code.push((after(h.ingame_tick.as_ref().unwrap()), vec![0x48, 0x89, 0xc8, 0x48, 0x83, 0xc4, 0x30, 0x5e, 0xc3]));
    // sub rsp, 58h; mov rax, [global] | add rsp, 58h; ret
    code.push((after(h.post_frame_token.as_ref().unwrap()), vec![0x48, 0x83, 0xc4, 0x58, 0xc3]));
    // global_tables: four pushes | mov rax, rcx; add rax, rdx; pop r12; pop r13; pop r14; pop r15; ret
    for f in &h.global_tables.as_ref().unwrap().binds {
        code.push((after(f), vec![0x48, 0x89, 0xc8, 0x48, 0x01, 0xd0, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x41, 0x5f, 0xc3]));
    }
    // upscaler pick: sub rsp, 28h; cmp byte [caps], 0 | return 6 (or 7 for nonzero caps)
    code.push((after(&h.upscaler_mode.as_ref().unwrap().pick), vec![0x0f, 0x95, 0xc0, 0x0f, 0xb6, 0xc0, 0x83, 0xc0, 6, 0x48, 0x83, 0xc4, 0x28, 0xc3]));
    // Render-size original: write width/height, return a distinct sentinel; undo its pushes.
    code.push((after(&h.upscaler_mode.as_ref().unwrap().render_size), vec![
        0xc7, 0x02, 23, 0, 0, 0, 0x41, 0xc7, 0x00, 47, 0, 0, 0,
        0xb8, 81, 0, 0, 0, 0x5b, 0x5f, 0x5e, 0x41, 0x5e, 0xc3,
    ]));
    // view_pool_free: mov rax, rcx; sub rax, [pool base] | ret
    code.push((after(h.view_pool_free.as_ref().unwrap()), vec![0xc3]));
    // heap_events flip: movzx eax, byte [global] | ret
    code.push((after(&h.heap_events.as_ref().unwrap().flip), vec![0xc3]));
    // first_person: push r15, r14, rsi, rdi, rbx | lea rax, [rcx + rdx]; add rax, r8; add rax, r9;
    // pop rbx, rdi, rsi, r14, r15; ret
    let fp = h.first_person.as_ref().unwrap();
    code.push((
        after(&fp.select),
        vec![0x48, 0x8d, 0x04, 0x11, 0x4c, 0x01, 0xc0, 0x4c, 0x01, 0xc8, 0x5b, 0x5f, 0x5e, 0x41, 0x5e, 0x41, 0x5f, 0xc3],
    ));
    // its view state's accessor: lock inc dword [COUNT]; lea rax, [MODE - view_mode_at]; ret
    let acc = fp.view_state as u32;
    let mut a = vec![0xf0, 0xff, 0x05];
    a.extend(rel32(acc + 7, COUNT));
    a.extend([0x48, 0x8d, 0x05]);
    a.extend(rel32(acc + 14, MODE - fp.view_mode_at as u32));
    a.push(0xc3);
    code.push((acc, a));
    // rain: push rsi, rdi; sub rsp, 38h | mov eax, 77h; add rsp, 38h; pop rdi; pop rsi; ret
    let r = h.rain_height_range.as_ref().unwrap();
    code.push((after(&r.prepare), vec![0xb8, 0x77, 0, 0, 0, 0x48, 0x83, 0xc4, 0x38, 0x5f, 0x5e, 0xc3]));
    // the height map build's two reads, as one function around the two calls (left as the
    // table's): sub rsp, 28h | call | mov ecx, [rax + range_at]; mov [rsp+20h], ecx; nop... |
    // call | mov eax, [rax + range_at + 4]; shl rax, 32; mov ecx, [rsp+20h]; or rax, rcx;
    // add rsp, 28h; ret
    let (first, second) = (r.reads[0].rva as u32, r.reads[1].rva as u32);
    let gap = second - (first + 5);
    assert!(gap >= 10, "{gap}");
    code.push((first - 4, vec![0x48, 0x83, 0xec, 0x28]));
    let mut mid = vec![0x8b, 0x88];
    mid.extend((r.range_at as u32).to_le_bytes());
    mid.extend([0x89, 0x4c, 0x24, 0x20]);
    mid.resize(gap as usize, 0x90);
    code.push((first + 5, mid));
    let mut end = vec![0x8b, 0x80];
    end.extend((r.range_at as u32 + 4).to_le_bytes());
    end.extend([0x48, 0xc1, 0xe0, 0x20, 0x8b, 0x4c, 0x24, 0x20, 0x48, 0x09, 0xc8, 0x48, 0x83, 0xc4, 0x28, 0xc3]);
    code.push((second + 5, end));
    PatchSet {
        name: "tails".into(),
        patches: code.into_iter().map(|(rva, c)| Patch::new(format!("tail at +{rva:#x}"), rva, &vec![0; c.len()], &c)).collect(),
    }
}

/// The image every test here calls into, loaded once: base and size.
fn image() -> (u64, usize) {
    static IMAGE: OnceLock<(u64, usize)> = OnceLock::new();
    *IMAGE.get_or_init(|| {
        let seeds = common::seeds(&sites());
        let img = common::load(
            &common::title_shaped(),
            Provider::new(move |p| {
                p.apply(&seeds).unwrap();
                p.apply(&tails()).unwrap();
                let base = p.base() as usize;
                loader::take_tally();
                loader::with_patcher(p, || {
                    unsafe { hooks::range_allocator::place(base) };
                    hooks::reflex(HASH, base);
                    hooks::global_tables(HASH, base);
                    assert!(hooks::upscaler_mode(base, table().upscaler_mode.as_ref().unwrap()));
                    hooks::view_pool_free(HASH, base);
                    hooks::stream_band_choice(HASH, base);
                    hooks::first_person(HASH, base);
                    hooks::rain_height_range(HASH, base);
                    hooks::heap_events::heap_events(HASH, base);
                });
                let t = loader::take_tally();
                assert_eq!((t.detours, t.replaced, t.patches, t.refused), (1 + 2 + 2 + 3 + 1 + 1 + 1 + 17 + usize::from(cfg!(feature = "diagnostics")), 1, 3, 0));
            }),
        );
        let (base, size) = (img.base(), img.size());
        for s in sites() {
            common::check_placed(base, size, &s);
        }
        // the image stays mapped for the process: its code rooms are called after this
        std::mem::forget(img);
        (base, size)
    })
}

fn at<T>(rva: u32) -> *mut T {
    (image().0 + u64::from(rva)) as *mut T
}

/// The function at `rva` of the image.
unsafe fn function<F: Copy>(rva: usize) -> F {
    let at = image().0 + rva as u64;
    unsafe { std::mem::transmute_copy(&at) }
}

/// The copy that runs the function at `site` as it was.
unsafe fn copy<F: Copy>(site: &Site) -> F {
    let (base, size) = image();
    let copy = common::check_placed(base, size, site).unwrap();
    unsafe { std::mem::transmute_copy(&copy) }
}

#[test]
fn first_person_detour_reaches_the_hook_and_the_original() {
    use nativ64_larp::hle::firstperson;
    let select = table().first_person.as_ref().unwrap().select;
    type Select = extern "win64" fn(u64, u64, u64, u64) -> u64;
    let f: Select = unsafe { function(select.rva) };
    let (count, mode) = (at::<u32>(COUNT), at::<u32>(MODE));
    unsafe { mode.write_volatile(1) };
    // off: the hook asks the title's accessor and leaves the mode; the selector as it was
    // runs with every argument register as the caller left it
    firstperson::set(false);
    assert_eq!(f(1, 20, 300, 4000), 4321);
    assert_eq!(unsafe { (count.read_volatile(), mode.read_volatile()) }, (1, 1));
    // on: the mode is held at first person, then given back
    firstperson::set(true);
    assert_eq!(f(5, 6, 7, 8), 26);
    assert_eq!(unsafe { (count.read_volatile(), mode.read_volatile()) }, (2, 2));
    firstperson::set(false);
    assert_eq!(f(0, 0, 0, 9), 9);
    assert_eq!(unsafe { (count.read_volatile(), mode.read_volatile()) }, (3, 1));
}

#[test]
fn rain_height_range_reaches_its_hooks_from_the_detour_and_both_calls() {
    let r = table().rain_height_range.as_ref().unwrap();
    let prepare: extern "win64" fn(usize) -> u64 = unsafe { function(r.prepare.rva) };
    let reads: extern "win64" fn() -> u64 = unsafe { function(r.reads[0].rva - 4) };
    // before a prepare the copy is empty: both calls reach the hook, not the title's function
    assert_eq!(reads(), 0);
    let mut phase = vec![0u8; r.range_at + 8];
    phase[r.range_at..r.range_at + 4].copy_from_slice(&0x1111u32.to_le_bytes());
    phase[r.range_at + 4..].copy_from_slice(&0x2222u32.to_le_bytes());
    // the prepare as it was (its answer), then the hook's copy of the phase's range
    assert_eq!(prepare(phase.as_ptr() as usize), 0x77);
    assert_eq!(reads(), 0x2222 << 32 | 0x1111);
    // the phase's own range moves on: the reads keep the copy until the next prepare
    phase[r.range_at..r.range_at + 4].copy_from_slice(&0x3333u32.to_le_bytes());
    assert_eq!(reads(), 0x2222 << 32 | 0x1111);
    assert_eq!(prepare(phase.as_ptr() as usize), 0x77);
    assert_eq!(reads(), 0x2222 << 32 | 0x3333);
}

#[test]
fn reflex_detours_run_the_original_through_the_hook() {
    let h = table();
    let tick: extern "win64" fn(u64) -> u64 = unsafe { function(h.ingame_tick.as_ref().unwrap().rva) };
    assert_eq!(tick(0xabcd), 0xabcd);
    let post = h.post_frame_token.as_ref().unwrap();
    let posted: extern "win64" fn(u64) -> u64 = unsafe { function(post.rva) };
    let global = at::<u64>(aimed(post, 7, 11));
    for value in [0x5555_6666_7777_8888u64, 3] {
        unsafe { global.write_volatile(value) };
        // a token of another frame: the hook passes it on
        assert_eq!(posted(1), value);
    }
}

/// reflex's `frame_post_frame_token`: `mov rax, [rip + g_frame_index]` in its displaced bytes.
#[test]
fn post_frame_token_copy_reads_the_frame_index() {
    let post = table().post_frame_token.as_ref().unwrap();
    let original: extern "win64" fn() -> u64 = unsafe { copy(&site("reflex", "frame_post_frame_token")) };
    let global = at::<u64>(aimed(post, 7, 11));
    for value in [42u64, 0x0123_4567_89ab_cdef] {
        unsafe { global.write_volatile(value) };
        assert_eq!(original(), value);
    }
}

/// The upscaler's `frame_upscaler_pick_mode`: `cmp byte [rip + caps], 0` (an immediate after the
/// displacement), placed by `hooks::upscaler_mode`, only used on an opt-in run.
#[test]
fn upscaler_pick_copy_reads_the_caps_byte() {
    let pick = &table().upscaler_mode.as_ref().unwrap().pick;
    let original: extern "win64" fn() -> u8 = unsafe { copy(&site("upscaler", "frame_upscaler_pick_mode")) };
    let caps = at::<u8>(aimed(pick, 6, 11));
    let observed: extern "win64" fn() -> u32 = unsafe { function(pick.rva) };
    for (value, set) in [(0u8, 6), (0x40, 7), (0, 6)] {
        unsafe { caps.write_volatile(value) };
        assert_eq!(original(), set);
        assert_eq!(observed(), u32::from(set));
    }
}

/// A later detour may fail after render_size has gone in. Until arming, preserve both
/// output parameters *and* the original's return value, even on a native FidelityFX pick.
#[test]
fn unarmed_size_detour_returns_the_titles_size_and_result() {
    let mode = table().upscaler_mode.as_ref().unwrap();
    let size: extern "win64" fn(usize, *mut i32, *mut i32, i32, i32) -> i32 = unsafe { function(mode.render_size.rva) };
    let (mut w, mut h) = (0, 0);
    assert_eq!(size(0, &mut w, &mut h, 3840, 2160), 81);
    assert_eq!((w, h), (23, 47));
}

/// `desc_view_pool_free`: `sub rax, [rip + the pool's base]`.
#[test]
fn view_pool_free_copy_reads_the_pools_base() {
    let f = table().view_pool_free.as_ref().unwrap();
    let original: extern "win64" fn(u64) -> u64 = unsafe { copy(&site("view_pool_free", "desc_view_pool_free")) };
    let pool = at::<u64>(aimed(f, 6, 10));
    unsafe { pool.write_volatile(0x1000) };
    assert_eq!(original(0x1234), 0x234);
    unsafe { pool.write_volatile(0x34) };
    assert_eq!(original(0x1234), 0x1200);
}

/// heap_events' `frameheap_flip`: `movzx eax, byte [rip + global]`.
#[test]
fn frameheap_flip_copy_reads_its_byte() {
    let f = &table().heap_events.as_ref().unwrap().flip;
    let original: extern "win64" fn() -> u64 = unsafe { copy(&site("heap_events", "frameheap_flip")) };
    let byte = at::<u8>(aimed(f, 3, 7));
    for value in [0x5au8, 0xa5, 0] {
        unsafe { byte.write_volatile(value) };
        assert_eq!(original(), u64::from(value));
    }
}

#[test]
fn global_table_binds_run_the_original_through_the_hook() {
    let g = table().global_tables.as_ref().unwrap();
    let written = at::<u8>(g.written as u32);
    for f in &g.binds {
        let bind: extern "win64" fn(u64, u64) -> u64 = unsafe { function(f.rva) };
        // block 3's table not written this frame: the hook takes its lock around the original;
        // written: the original alone; a block past the count: the original alone
        unsafe { written.add(3).write_volatile(0) };
        assert_eq!(bind(0x1000, 3), 0x1003);
        unsafe { written.add(3).write_volatile(1) };
        assert_eq!(bind(0x2000, 3), 0x2003);
        assert_eq!(bind(0x3000, g.blocks as u64 + 1), 0x3000 + g.blocks as u64 + 1);
    }
}

#[test]
fn stream_band_replacement_answers_the_band() {
    let f = table().stream_band.as_ref().unwrap();
    let band: extern "win64" fn(f32, *const f32, u32, f32) -> u32 = unsafe { function(f.rva) };
    let thresholds = [1.0f32, 4.0, 16.0];
    // the finest band near, one less past each threshold (distance squared times the scale)
    assert_eq!(band(0.5, thresholds.as_ptr(), 3, 1.0), 3);
    assert_eq!(band(2.0, thresholds.as_ptr(), 3, 1.0), 2);
    assert_eq!(band(2.0, thresholds.as_ptr(), 3, 4.0), 1);
    assert_eq!(band(100.0, thresholds.as_ptr(), 3, 1.0), 0);
    // no thresholds: the finest, and the pointer is not read
    assert_eq!(band(100.0, std::ptr::null(), 0, 1.0), 3);
}

#[test]
fn slot_ensure_holds_the_guest_lock_until_the_original_returns() {
    let ensure: extern "win64" fn(usize, u32, *const u32) -> usize =
        unsafe { function(hooks::range_allocator::SLOT_ENSURE.rva) };
    let slot = [0, 123];
    let this = 0x2_0000_0011; // a pointer-sized argument, not interchangeable with u32 size
    assert_eq!(ensure(this, 91, slot.as_ptr()), (1usize << 32) + this + 91 + 123);
    assert_eq!(unsafe { at::<u32>(0x76B_8E70).read() }, 0);
}

#[test]
fn free_node_check_rejects_both_heads_and_unsigned_sentinels() {
    let check: extern "win64" fn(u16) -> u32 = unsafe { function(hooks::range_allocator::FREE_NODE.rva) };
    for i in [0, 1, 1021, 1022, 1023, 1024, 0x8000, 0xffff] {
        assert_eq!(check(i), u32::from(i < 1022), "index {i:#06x}");
    }
}
