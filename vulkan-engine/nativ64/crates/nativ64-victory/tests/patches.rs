//! The title patches (`nativ64_victory::patches`) through the loader's hook, on synthetic
//! images: nothing changes without a switch, nothing changes where the title's bytes are not,
//! and every table applies where only its expected bytes are. Then, `#[ignore]`d, every
//! expected byte against the title's own executable.

use nativ64::console::Model;
use nativ64::image_patch::{Patch, PatchSet, Provider};
use nativ64_loader::{Image, LoadOptions, Pe};
use nativ64_victory::patches::{self, provide, scene::Scene, Switches};

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// A PE32+ of `size` bytes in memory, all of it zero: `.text` (read, execute) up to `rdata`,
/// `.rdata` (read) up to `data`, `.data` (read, write) after. No raw data: the mapping is
/// anonymous and costs nothing past the pages written.
fn build(size: u32, rdata: u32, data: u32) -> Vec<u8> {
    // the headers, then .data's only raw bytes: an empty relocation block (images of tests that
    // run together cannot all sit at the preferred base)
    let mut f = vec![0u8; 0x600];
    put32(&mut f, 0x400, data);
    put32(&mut f, 0x404, 8);
    f[..2].copy_from_slice(b"MZ");
    put32(&mut f, 0x3c, 0x80);
    let nt = 0x80;
    f[nt..nt + 4].copy_from_slice(b"PE\0\0");
    let fh = nt + 4;
    put16(&mut f, fh, 0x8664);
    put16(&mut f, fh + 2, 3);
    put16(&mut f, fh + 16, 240);
    put16(&mut f, fh + 18, 0x22);
    let opt = fh + 20;
    put16(&mut f, opt, 0x20b);
    put32(&mut f, opt + 16, 0);
    put64(&mut f, opt + 24, 0x1_6000_0000);
    put32(&mut f, opt + 32, 0x1000);
    put32(&mut f, opt + 36, 0x200);
    put32(&mut f, opt + 56, size);
    put32(&mut f, opt + 60, 0x400);
    put32(&mut f, opt + 108, 16);
    put32(&mut f, opt + 112 + 5 * 8, data);
    put32(&mut f, opt + 112 + 5 * 8 + 4, 8);
    let mut sh = opt + 240;
    for (name, at, end, flags) in [
        (&b".text"[..], 0x1000, rdata, 0x6000_0020u32),
        (b".rdata", rdata, data, 0x4000_0040),
        (b".data", data, size, 0xC000_0040),
    ] {
        f[sh..sh + name.len()].copy_from_slice(name);
        put32(&mut f, sh + 8, end - at);
        put32(&mut f, sh + 12, at);
        put32(&mut f, sh + 36, flags);
        if at == data {
            put32(&mut f, sh + 16, 0x200);
            put32(&mut f, sh + 20, 0x400);
        }
        sh += 40;
    }
    f
}

/// Big enough for every place of the tables (the highest, +0x75eaee0, is the scene pool's old
/// array, never written).
fn title_shaped() -> Vec<u8> {
    build(0x0780_0000, 0x05f4_1000, 0x067e_2000)
}

fn load(f: &[u8], provider: Provider) -> Image {
    Image::load(f, &LoadOptions { patches: Some(provider), ..LoadOptions::default() }).unwrap()
}

fn every_switch() -> Switches {
    Switches {
        scene: Some(Scene::Out1440(1280, 720)),
        temporal: true,
        title_fps: Some(60),
        own: vec![Patch::new("own", 0x1000, &[0x48], &[0x90])],
        watchdog_off: true,
        ..Switches::default()
    }
}

/// The places of `sets`, as (offset, length), to compare images there.
fn places(sets: &[PatchSet]) -> Vec<(u32, usize)> {
    sets.iter().flat_map(|s| s.patches.iter().map(|p| (p.rva, p.expect.len()))).collect()
}

fn bytes(img: &Image, places: &[(u32, usize)]) -> Vec<Vec<u8>> {
    places.iter().map(|&(rva, len)| img.bytes_at(rva, len).unwrap().to_vec()).collect()
}

#[test]
fn without_a_switch_nothing_changes() {
    let f = title_shaped();
    let every = patches::every_set(0, 0);
    for model in [Model::SeriesX, Model::SeriesS] {
        let img = load(&f, Provider::new(move |p| provide(&Switches::default(), model, p)));
        assert!(bytes(&img, &places(&every)).iter().all(|b| b.iter().all(|&x| x == 0)));
    }
    // the tiny image too, every byte of it, against a load with no provider at all
    let small = build(0x4000, 0x2000, 0x3000);
    let img = load(&small, Provider::new(|p| provide(&Switches::default(), Model::SeriesX, p)));
    let plain = Image::load(&small, &LoadOptions::default()).unwrap();
    assert_eq!(img.bytes_at(0, 0x4000).unwrap(), plain.bytes_at(0, 0x4000).unwrap());
}

/// The settings diagnostic (`patches::settings`) with its two switches unset: no thread, and
/// the image as a load without a provider leaves it. Nor is one started where the image is
/// not the title's.
#[test]
fn without_a_settings_switch_nothing_is_started() {
    use patches::settings::{self, Asked};
    let unset = Asked::from(&|_| None);
    assert_eq!(unset, Asked::default());
    let small = build(0x4000, 0x2000, 0x3000);
    let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let said = started.clone();
    let img = load(&small, Provider::new(move |p| {
        provide(&Switches::default(), Model::SeriesX, p);
        said.store(settings::provide(&unset, Model::SeriesX, p), std::sync::atomic::Ordering::SeqCst);
    }));
    assert!(!started.load(std::sync::atomic::Ordering::SeqCst));
    let plain = Image::load(&small, &LoadOptions::default()).unwrap();
    assert_eq!(img.bytes_at(0, 0x4000).unwrap(), plain.bytes_at(0, 0x4000).unwrap());
    // asked of an image that does not hold the title's code: refused, no thread either
    let asked = Asked::from(&|name| (name == "NATIV64_VICTORY_SETTINGS_DUMP").then(|| "1".to_string()));
    assert!(asked.any());
    for f in [small, title_shaped()] {
        let (asked, said) = (asked.clone(), started.clone());
        said.store(true, std::sync::atomic::Ordering::SeqCst);
        let _img = load(&f, Provider::new(move |p| {
            said.store(settings::provide(&asked, Model::SeriesX, p), std::sync::atomic::Ordering::SeqCst);
        }));
        assert!(!started.load(std::sync::atomic::Ordering::SeqCst));
    }
}

#[test]
fn where_the_titles_bytes_are_not_nothing_changes() {
    // every switch on, an image of zeros: each set is refused whole
    let f = title_shaped();
    let img = load(&f, Provider::new(|p| provide(&every_switch(), Model::SeriesX, p)));
    let every = patches::every_set(0, 0);
    assert!(bytes(&img, &places(&every)).iter().all(|b| b.iter().all(|&x| x == 0)));
    // the full-size scene's budgets: refused before any room is asked for
    let four_k = Switches { scene: Some(Scene::Native4k), ..Switches::default() };
    let img = load(&f, Provider::new(move |p| {
        provide(&four_k, Model::SeriesX, p);
        assert!(p.applied().is_empty());
    }));
    assert!(bytes(&img, &places(&every)).iter().all(|b| b.iter().all(|&x| x == 0)));
}

/// A provider that first writes each table's expected bytes into the image of zeros (a set
/// that expects zeros), then runs `provide` with `switches`.
fn seeded(switches: Switches, model: Model) -> Provider {
    Provider::new(move |p| {
        // each place once (the three 1440p scenes share theirs)
        let mut seeds: Vec<Patch> = Vec::new();
        for t in patches::every_set(p.base(), p.base()).iter().flat_map(|s| s.patches.clone()) {
            if !seeds.iter().any(|s| s.rva == t.rva) {
                seeds.push(Patch::new(format!("seed {}", t.name), t.rva, &vec![0; t.expect.len()], &t.expect));
            }
        }
        p.apply(&PatchSet { name: "seed".into(), patches: seeds }).unwrap();
        provide(&switches, model, p);
    })
}

#[test]
fn every_table_applies_where_only_its_expected_bytes_are() {
    let f = title_shaped();
    let img = load(&f, seeded(every_switch(), Model::SeriesX));
    // 1280x720 under 1440p: the scale 0.5, the settings copy jumps to the cave
    assert_eq!(img.bytes_at(0x028f_1e78 + 6, 4).unwrap(), 0.5f32.to_le_bytes());
    assert_eq!(img.bytes_at(0x01d7_0b98, 1).unwrap(), [0xe9]);
    assert_eq!(img.bytes_at(0x055f_f285, 8).unwrap(), [0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]);
    assert_eq!(img.bytes_at(0x0247_ad4a, 5).unwrap(), [0xb9, 0, 0, 0xe0, 0x05]);
    // the renderer choice, the frame rate, the watchdog's three jumps
    assert_eq!(img.bytes_at(0x007e_9421, 8).unwrap(), [0xb8, 6, 0, 0, 0, 0x90, 0x90, 0x90]);
    assert_eq!(img.bytes_at(0x01e0_fc62, 6).unwrap(), [0xb8, 60, 0, 0, 0, 0x90]);
    assert_eq!(img.bytes_at(0x0224_1fdb, 7).unwrap(), [0xb8, 60, 0, 0, 0, 0xeb, 0x0d]);
    for at in [0x0221_5bdc, 0x0221_5c70, 0x0221_5d84] {
        assert_eq!(img.bytes_at(at, 2).unwrap(), [0x66, 0x90]);
    }
    // the own patch found zeros, not its 0x48: refused
    assert_eq!(img.bytes_at(0x1000, 1).unwrap(), [0]);

    // the full-size scene: both budgets, the pool's array in a room after the image
    let four_k = Switches { scene: Some(Scene::Native4k), ..Switches::default() };
    let img = load(&f, seeded(four_k, Model::SeriesX));
    assert_eq!(img.bytes_at(0x0618_62b8, 8).unwrap(), (8_000u64 << 20).to_le_bytes());
    assert_eq!(img.bytes_at(0x028f_1e78 + 6, 4).unwrap(), 1.0f32.to_le_bytes());
    assert_eq!(img.bytes_at(0x01d4_88ac + 6, 4).unwrap(), (1_600u32 * 16).to_le_bytes());
    let mut arrays = Vec::new();
    for at in [0x0247_3fa1u32, 0x0247_4079, 0x0247_40ec, 0x05eb_278d] {
        let disp = i32::from_le_bytes(img.bytes_at(at + 3, 4).unwrap().try_into().unwrap());
        arrays.push((img.base() + u64::from(at) + 7).wrapping_add_signed(i64::from(disp)));
    }
    assert!(arrays.windows(2).all(|w| w[0] == w[1]));
    let array = arrays[0];
    assert!(array >= img.base() + img.size() as u64, "after the image");
    // zeroed and writable, as big as the units
    unsafe {
        let p = array as *mut u64;
        assert_eq!(p.add(25_599).read(), 0);
        p.add(25_599).write(7);
    }

    // renderer port 2: the six stores and the three copier hooks jump into one code room after
    // the image, which is not writable once patching is done
    let port = Switches { descriptors: true, copies: true, ..Switches::default() };
    let img = load(&f, seeded(port, Model::SeriesX));
    let windows = patches::descriptors::SITES.iter().map(|s| (s.window, s.store)).chain([
        (0x4d9_f37d, 9),
        (0x4d9_f540, 12),
        (patches::descriptors::COPY_128.window, patches::descriptors::COPY_128.store),
    ]);
    for (window, at) in windows {
        let at = window + at as u32;
        let op = img.bytes_at(at, 5).unwrap();
        assert!(matches!(op[0], 0xe9 | 0xe8), "+{at:#x}");
        let to = (img.base() + u64::from(at) + 5).wrapping_add_signed(i64::from(i32::from_le_bytes(op[1..5].try_into().unwrap())));
        assert!(to >= img.base() + img.size() as u64 && to - img.base() < 1 << 31, "+{at:#x}");
    }

    // a scene choice on Series S is not taken; the renderer choice is
    let img = load(&f, seeded(every_switch(), Model::SeriesS));
    assert_eq!(img.bytes_at(0x028f_1e78 + 6, 4).unwrap(), (2.0f32 / 3.0).to_le_bytes());
    assert_eq!(img.bytes_at(0x007e_9421, 8).unwrap(), [0xb8, 6, 0, 0, 0, 0x90, 0x90, 0x90]);
}

/// The texture probe\x27s windows written into an image of zeros (as [\x60seeded\x60] does), \x60other\x60
/// with its last byte changed; \x60tails\x60: after the swizzle\x27s and the creation\x27s windows, the
/// rest of a function that returns (their prologues undone).
fn probe_seeds(other: Option<usize>, tails: bool) -> PatchSet {
    use patches::texprobe::SITES;
    let mut seeds: Vec<Patch> = Vec::new();
    for (k, site) in SITES.iter().enumerate() {
        let mut bytes = site.bytes.to_vec();
        if other == Some(k) {
            *bytes.last_mut().unwrap() ^= 0xff;
        }
        seeds.push(Patch::new(format!("seed {k}"), site.window, &vec![0; bytes.len()], &bytes));
    }
    if tails {
        // vzeroupper ; add rsp, 88h ; pop rbx ; pop rbp ; pop rdi ; pop rsi ; pop r12 ; pop r13 ; pop r14 ; pop r15 ; ret
        let swizzle = [0xc5, 0xf8, 0x77, 0x48, 0x81, 0xc4, 0x88, 0, 0, 0, 0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x41, 0x5f, 0xc3];
        // add rsp, 0E0h ; pop rbx ; pop rbp ; pop rdi ; pop rsi ; pop r12 ; pop r14 ; pop r15 ; ret
        let create = [0x48, 0x81, 0xc4, 0xe0, 0, 0, 0, 0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5e, 0x41, 0x5f, 0xc3];
        for (site, tail) in [(&SITES[4], &swizzle[..]), (&SITES[2], &create[..])] {
            seeds.push(Patch::new("seed tail", site.window + site.bytes.len() as u32, &vec![0; tail.len()], tail));
        }
    }
    PatchSet { name: "seed".into(), patches: seeds }
}

/// \x60NATIV64_PROBE_TEXTURES=1\x60: five sites, each a set of its own, refused alone where its bytes
/// differ; a hooked function called as the title would call it runs as before and leaves its
/// record.
#[test]
fn the_texture_probe_hooks_each_site_alone_and_records_a_call() {
    use patches::texprobe::{self, Kind, SITES};
    use std::sync::{Arc, Mutex};
    let f = title_shaped();
    let probe = Switches { probe_textures: true, ..Switches::default() };
    let windows: Vec<(u32, usize)> = SITES.iter().map(|s| (s.window, s.bytes.len())).collect();
    // an image of zeros: every site refused, no byte changed
    let asked = probe.clone();
    let img = load(&f, Provider::new(move |p| {
        provide(&asked, Model::SeriesX, p);
        assert!(p.applied().is_empty());
    }));
    assert!(bytes(&img, &windows).iter().all(|b| b.iter().all(|&x| x == 0)));
    // where a site is hooked: a jump to code after the image over whole instructions, the
    // rest of its window as it was
    let hooked = |img: &Image, k: usize| {
        let site = &SITES[k];
        let window = img.bytes_at(site.window, site.bytes.len()).unwrap();
        let (before, rest) = window.split_at(site.at);
        let (op, after) = rest.split_at(site.len);
        assert_eq!((before, after), (&site.bytes[..site.at], &site.bytes[site.at + site.len..]), "{}", site.name);
        assert_eq!(op[0], 0xe9, "{}", site.name);
        assert!(op[5..].iter().all(|&b| b == 0x90));
        let at = img.base() + u64::from(site.window) + site.at as u64;
        let to = (at + 5).wrapping_add_signed(i64::from(i32::from_le_bytes(op[1..5].try_into().unwrap())));
        assert!(to >= img.base() + img.size() as u64 && to - img.base() < 1 << 31, "{}", site.name);
    };
    // through the switch: all five
    let asked = probe.clone();
    let img = load(&f, Provider::new(move |p| {
        p.apply(&probe_seeds(None, false)).unwrap();
        provide(&asked, Model::SeriesX, p);
        assert_eq!(p.applied().len(), SITES.len() * 2);
    }));
    (0..SITES.len()).for_each(|k| hooked(&img, k));
    // one site with another byte: it alone is refused and left as it is
    for other in 0..SITES.len() {
        let img = load(&f, Provider::new(move |p| {
            p.apply(&probe_seeds(Some(other), false)).unwrap();
            let reader = texprobe::apply(p).unwrap();
            let expected: Vec<Kind> = SITES.iter().enumerate().filter(|(k, _)| *k != other).map(|(_, s)| s.kind).collect();
            assert_eq!(reader.hooked(), expected);
        }));
        for k in 0..SITES.len() {
            if k == other {
                let site = &SITES[k];
                let mut left = site.bytes.to_vec();
                *left.last_mut().unwrap() ^= 0xff;
                assert_eq!(img.bytes_at(site.window, left.len()).unwrap(), left);
            } else {
                hooked(&img, k);
            }
        }
    }
    // The swizzle and the creation called in the image, as the title calls them: they return
    // (the stack is as their prologues left it), and the reader has a line of each.
    let slot: Arc<Mutex<Option<texprobe::Reader>>> = Arc::default();
    let out = slot.clone();
    let img = load(&f, Provider::new(move |p| {
        p.apply(&probe_seeds(None, true)).unwrap();
        *out.lock().unwrap() = texprobe::apply(p);
    }));
    let mut reader = slot.lock().unwrap().take().unwrap();
    assert!(reader.drain(&mut |t| t).is_empty());
    // a texture as the title\x27s code reads it: 256x128, format 71, 9 levels at +0x42
    let mut tex = [0u64; 10];
    tex[1] = 64 | 0x400 << 32;
    tex[3] = 0x2_0000_0000;
    tex[7] = 256 | 128 << 16 | 1 << 32 | 71 << 56;
    tex[8] = 9 << 16;
    let tex_at = tex.as_ptr() as u64;
    let init = [0x7000_0000u64, 0, 0x2_0000_0000, 65_536, 0];
    let layout = [0u8; 64];
    type F = unsafe extern "win64" fn(u64, u64, u64, u64);
    unsafe {
        let swizzle = std::mem::transmute::<u64, F>(img.base() + u64::from(SITES[4].window));
        swizzle(0x9_0000_0000, 0x7000_0000, tex_at + 0x38, layout.as_ptr() as u64);
        let create = std::mem::transmute::<u64, F>(img.base() + u64::from(SITES[2].window));
        create(tex_at, init.as_ptr() as u64, 0, 0);
    }
    let lines = reader.drain(&mut |t| t);
    assert_eq!(lines.len(), 2, "{lines:?}");
    let shape = "width=256 height=128 depth=1 dimension=0 format=71 levels=9";
    assert!(lines[0].contains("texels swizzled on the CPU") && lines[0].contains("address=0x900000000 source=0x70000000") && lines[0].contains(shape), "{}", lines[0]);
    assert!(
        lines[1].contains("texture creation called")
            && lines[1].contains(&format!("texture={tex_at:#x} given=0x200000000 given_bytes=65536 source=0x70000000 adopt=0"))
            && lines[1].contains(shape),
        "{}",
        lines[1]
    );
    assert_eq!(reader.lost(), 0);
    drop(img);
}

/// The title's executable: `NATIV64_TITLE_EXE`, else where this machine keeps it.
fn title_exe() -> Option<Vec<u8>> {
    let path = std::env::var_os("NATIV64_TITLE_EXE")
        .unwrap_or_else(|| "/path/to/game/title.exe".into());
    std::fs::read(path).ok()
}

/// Every expected byte of every table against the title's executable (version 1.0.2.1), and
/// only that: nothing is written, nothing of the file is kept. Passes without the file.
#[test]
#[ignore = "reads the title's executable: cargo test -- --ignored"]
fn every_expected_byte_is_the_titles() {
    let Some(data) = title_exe() else {
        eprintln!("no title executable: nothing compared");
        return;
    };
    let pe = Pe::parse(&data).unwrap();
    let at = |rva: u32, len: usize| -> Option<&[u8]> {
        let s = pe.sections.iter().find(|s| rva >= s.virtual_address && rva + len as u32 <= s.virtual_address + s.raw_size)?;
        let o = (s.raw_offset + rva - s.virtual_address) as usize;
        data.get(o..o + len)
    };
    let mut compared = 0;
    for set in patches::every_set(pe.image_base, pe.image_base + u64::from(pe.size_of_image)) {
        for p in &set.patches {
            assert_eq!(at(p.rva, p.expect.len()), Some(p.expect.as_slice()), "{}: {} at +{:#x}", set.name, p.name, p.rva);
            compared += 1;
        }
    }
    assert!(compared >= 20, "{compared}");
}
