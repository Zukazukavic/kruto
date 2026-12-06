//! larp's XG (this crate, nativ64-victory's copied over `larp_formats`) against nativ64-gpu's,
//! through the exports and the computer's table as the title calls them, on a spread of
//! texture descriptions. A copy of nativ64-victory's `tests/xg_compare.rs`.
//!
//! `xg_report` prints every difference, grouped by what differs, with examples
//! (`cargo test -p nativ64-larp --test xg_compare -- --nocapture`); with
//! `NATIV64_XG_REPORT=<file>` it also writes one line per difference there. It fails only if
//! an implementation does not read back its own copies. `xg_layouts_agree` (ignored) fails
//! while any difference is left.

use std::collections::BTreeMap;
use std::ffi::c_void;

use nativ64_gpu::xg_xs::LayoutOut;
use nativ64_larp::xg::{PackedMips, ResourceDesc, SubresourceTiling, S_OK};

type Suggest = unsafe extern "win64" fn(*const ResourceDesc, u32, *mut u32) -> i32;
type Create = unsafe extern "win64" fn(*const ResourceDesc, *mut *mut c_void) -> i32;
type Release = unsafe extern "win64" fn(*mut c_void) -> u32;
type GetLayout = unsafe extern "win64" fn(*mut c_void, *mut LayoutOut) -> i32;
type ElementOffset =
    unsafe extern "win64" fn(*mut c_void, u32, u32, u64, u32, u32, u32, *mut u32) -> u64;
type CopyInto =
    unsafe extern "win64" fn(*mut c_void, *mut u8, u32, u32, *const u8, u32, u32) -> i32;
type CopyFrom =
    unsafe extern "win64" fn(*mut c_void, *mut u8, u32, u32, u32, *const u8, u32, u32) -> i32;
type Tiling = unsafe extern "win64" fn(
    *mut c_void,
    *mut u32,
    *mut PackedMips,
    *mut [u32; 3],
    *mut u32,
    u32,
    *mut SubresourceTiling,
) -> i32;

/// One implementation's two exports.
struct Xg {
    suggest: Suggest,
    create: Create,
}

fn xg(name: &'static str, lookup: fn(&str, &str) -> Option<&'static nativ64::Export>) -> Xg {
    let get = |n| {
        lookup("xg_xs", n)
            .unwrap_or_else(|| panic!("{name}: no {n}"))
            .addr
    };
    // SAFETY: the exports have these signatures.
    unsafe {
        Xg {
            suggest: std::mem::transmute::<*const (), Suggest>(get("XGSuggestSwizzleMode")),
            create: std::mem::transmute::<*const (), Create>(get("XGCreateTextureComputer")),
        }
    }
}

/// A live computer and its table.
struct Computer(*mut c_void);

impl Computer {
    fn slot<T: Copy>(&self, i: usize) -> T {
        // SAFETY: a live computer starts with its table; T is the slot's type.
        unsafe {
            let table = *(self.0 as *const *const *const ());
            std::mem::transmute_copy(&*table.add(i))
        }
    }

    fn layout(&self) -> Box<LayoutOut> {
        // SAFETY: plain data, overwritten by the call.
        let mut l: Box<LayoutOut> = Box::new(unsafe { std::mem::zeroed() });
        let hr = unsafe { self.slot::<GetLayout>(2)(self.0, &mut *l) };
        assert_eq!(hr, S_OK);
        l
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        // SAFETY: we hold the one reference.
        unsafe { self.slot::<Release>(1)(self.0) };
    }
}

fn make(x: &Xg, d: &ResourceDesc) -> Result<Computer, i32> {
    let mut c = std::ptr::null_mut();
    // SAFETY: a description and room for the pointer.
    match unsafe { (x.create)(d, &mut c) } {
        S_OK => Ok(Computer(c)),
        hr => Err(hr),
    }
}

/// Differences, by kind (the field path without indices), with examples.
#[derive(Default)]
struct Report {
    kinds: BTreeMap<String, (usize, Vec<String>)>,
    lines: Vec<String>,
    compared: usize,
    both_refused: usize,
    /// Per (dimension, layout field): descriptions without and with differences.
    by_layout: BTreeMap<(u32, u32), (usize, usize)>,
}

impl Report {
    fn diff(&mut self, kind: &str, desc: &str, what: String) {
        let line = format!("{desc}: {what}");
        let e = self.kinds.entry(kind.to_string()).or_default();
        e.0 += 1;
        if e.1.len() < 6 {
            e.1.push(line.clone());
        }
        self.lines.push(line);
    }

    fn check<T: PartialEq + std::fmt::Debug>(
        &mut self,
        kind: &str,
        desc: &str,
        path: &str,
        v: T,
        n: T,
    ) {
        if v != n {
            self.diff(kind, desc, format!("{path}: larp {v:?}, nativ64 {n:?}"));
        }
    }
}

fn label(d: &ResourceDesc) -> String {
    format!(
        "dim{} {}x{}x{} mips{} fmt{} s{} layout{:#x} flags{:#x}",
        d.dimension,
        d.width,
        d.height,
        d.depth_or_array,
        d.mips,
        d.format,
        d.samples,
        d.layout,
        d.flags
    )
}

fn compare_layouts(r: &mut Report, at: &str, v: &LayoutOut, n: &LayoutOut) {
    r.check("size", at, "size", v.size, n.size);
    r.check("alignment", at, "alignment", v.alignment, n.alignment);
    r.check("mips", at, "mips", v.mips, n.mips);
    r.check("planes", at, "planes", v.planes, n.planes);
    r.check("dimension", at, "dimension", v.dimension, n.dimension);
    let planes = v.planes.max(n.planes).min(4) as usize;
    for k in 0..planes {
        let (a, b) = (&v.plane[k], &n.plane[k]);
        let p = |f: &str| format!("plane[{k}].{f}");
        macro_rules! plane_field {
            ($($f:ident),*) => {$(
                r.check(concat!("plane.", stringify!($f)), at, &p(stringify!($f)), a.$f, b.$f);
            )*};
        }
        plane_field!(
            usage,
            size,
            slice_size,
            offset,
            alignment,
            element_bytes,
            first_tail_mip,
            tail_mips
        );
        let mips = (v.mips.max(n.mips) as usize).min(15);
        for i in 0..mips {
            let (a, b) = (&a.mips[i], &b.mips[i]);
            let m = |f: &str| format!("plane[{k}].mips[{i}].{f}");
            macro_rules! mip_field {
                ($($f:ident),*) => {$(
                    r.check(concat!("mip.", stringify!($f)), at, &m(stringify!($f)), a.$f, b.$f);
                )*};
            }
            mip_field!(
                size,
                offset,
                slice_size,
                pitch_texels,
                pitch_bytes,
                alignment,
                padded,
                elements,
                texels,
                depth_or_array,
                samples,
                swizzle,
                bank_rotation,
                block_depth,
                in_tail,
                tail_position
            );
        }
    }
}

/// Element offsets at a few coordinates of every mip of plane 0.
fn compare_offsets(
    r: &mut Report,
    at: &str,
    cv: &Computer,
    cn: &Computer,
    l: &LayoutOut,
    slices: u32,
) {
    let (fv, fn_): (ElementOffset, ElementOffset) = (cv.slot(6), cn.slot(6));
    for mip in 0..l.mips.min(15) {
        let m = &l.plane[0].mips[mip as usize];
        let (w, h) = (m.elements[0].max(1), m.elements[1].max(1));
        let d = if l.dimension == 4 {
            m.depth_or_array.max(1)
        } else {
            slices
        };
        for (x, y, z) in [
            (0, 0, 0),
            (w - 1, h - 1, d - 1),
            (w / 2, h / 3, d / 2),
            (w - 1, 0, 0),
            (0, h - 1, 0),
        ] {
            let (mut bv, mut bn) = (9u32, 9u32);
            // SAFETY: live computers; the bit outputs are ours.
            let (ov, on) = unsafe {
                (
                    fv(cv.0, 0, mip, x.into(), y, z, 0, &mut bv),
                    fn_(cn.0, 0, mip, x.into(), y, z, 0, &mut bn),
                )
            };
            r.check(
                "element offset",
                at,
                &format!("offset(mip {mip}, {x}, {y}, {z})"),
                ov,
                on,
            );
        }
    }
}

/// `GetResourceTiling` from the start, room for 64 entries.
fn tiling(c: &Computer) -> (i32, u32, PackedMips, [u32; 3], u32, Vec<SubresourceTiling>) {
    let f: Tiling = c.slot(10);
    let (mut tiles, mut packed, mut shape, mut n) = (0, PackedMips::default(), [0; 3], 64);
    let mut out = vec![SubresourceTiling::default(); 64];
    // SAFETY: outputs with room; 64 entries.
    let hr = unsafe {
        f(
            c.0,
            &mut tiles,
            &mut packed,
            &mut shape,
            &mut n,
            0,
            out.as_mut_ptr(),
        )
    };
    out.truncate(if hr == S_OK { n as usize } else { 0 });
    (hr, tiles, packed, shape, n, out)
}

/// A buffer that ends where an inaccessible page begins (and starts on one): a copy that
/// writes or reads outside it faults at once, in the call that does it, instead of damaging
/// the heap. With `NATIV64_XG_TRACE` set, each call is named on stderr before it is made.
struct Guarded {
    map: *mut u8,
    map_len: usize,
    at: *mut u8,
    len: usize,
}

const PAGE: usize = 4096;

impl Guarded {
    fn new(len: usize, fill: u8) -> Guarded {
        let body = len.div_ceil(PAGE) * PAGE;
        let map_len = body + 2 * PAGE;
        // SAFETY: a fresh private mapping; its first and last pages made inaccessible.
        unsafe {
            let map = libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            ) as *mut u8;
            assert_ne!(map as *mut libc::c_void, libc::MAP_FAILED);
            libc::mprotect(map.cast(), PAGE, libc::PROT_NONE);
            libc::mprotect(map.add(PAGE + body).cast(), PAGE, libc::PROT_NONE);
            let at = map.add(PAGE + body - len);
            std::ptr::write_bytes(at, fill, len);
            Guarded {
                map,
                map_len,
                at,
                len,
            }
        }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: `len` bytes of our mapping.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        // SAFETY: our own mapping.
        unsafe { libc::munmap(self.map.cast(), self.map_len) };
    }
}

fn trace(what: impl FnOnce() -> String) {
    if std::env::var_os("NATIV64_XG_TRACE").is_some() {
        eprintln!("XG-TRACE {}", what());
    }
}

/// Copies a pattern into the mips of the first and last slice of plane 0 with both, compares
/// the tiled memory, and checks that each reads its own copy back and writes only inside the
/// buffers (the hard assertions).
fn compare_copies(
    r: &mut Report,
    at: &str,
    d: &ResourceDesc,
    cv: &Computer,
    cn: &Computer,
    lv: &LayoutOut,
    ln: &LayoutOut,
) -> Result<(), String> {
    let size = lv.size.max(ln.size) as usize;
    if size > 8 << 20 || lv.mips == 0 {
        return Ok(());
    }
    let (p, q) = (&lv.plane[0], &ln.plane[0]);
    let bpe = p.element_bytes.max(q.element_bytes);
    let three_d = d.dimension == 4;
    let slices = if three_d {
        1
    } else {
        u32::from(d.depth_or_array).max(1)
    };
    let tv = Guarded::new(size, 0);
    let tn = Guarded::new(size, 0);
    let impls: [(&str, &Computer, CopyInto, CopyFrom, &Guarded, &LayoutOut); 2] = [
        ("larp", cv, cv.slot(8), cv.slot(9), &tv, lv),
        ("nativ64", cn, cn.slot(8), cn.slot(9), &tn, ln),
    ];
    let ends = if slices > 1 {
        vec![0, slices - 1]
    } else {
        vec![0]
    };
    // Tiled memory is compared only when both took every copy.
    let mut both_copied = true;
    for slice in ends {
        for mip in 0..lv.mips.min(15) {
            // Rows, height and depth large enough for either layout's idea of the mip, plus
            // one more depth slice (filled with 0x55) that neither may touch.
            let (m, o) = (&p.mips[mip as usize], &q.mips[mip as usize]);
            let row = m.elements[0].max(o.elements[0]).max(1) * bpe;
            let height = m.elements[1].max(o.elements[1]).max(1);
            let depth = if three_d {
                m.depth_or_array.max(o.depth_or_array).max(1)
            } else {
                1
            };
            let plane_bytes = (row * height) as usize;
            let linear = plane_bytes * depth as usize;
            let data = Guarded::new(linear + plane_bytes, 0x55);
            // SAFETY: our buffer.
            let pattern = unsafe { std::slice::from_raw_parts_mut(data.at, linear) };
            for (i, b) in pattern.iter_mut().enumerate() {
                *b = (i as u32).wrapping_mul(2_654_435_761).rotate_right(13) as u8 | 1;
            }
            let sub = mip + slice * lv.mips;
            let mut hr = [0; 2];
            for (k, (name, c, into, from, t, own)) in impls.iter().enumerate() {
                // The linear bytes this subresource covers by the implementation's own layout.
                let om = &own.plane[0].mips[mip as usize];
                let own_depth = if three_d { om.depth_or_array.max(1) } else { 1 };
                let extent = (own_depth as usize - 1) * plane_bytes
                    + (om.elements[1].max(1) as usize - 1) * row as usize
                    + (om.elements[0] * own.plane[0].element_bytes) as usize;
                trace(|| {
                    format!("{at}: {name} copy into {sub} (row {row}, depth pitch {plane_bytes}, extent {extent}, tiled {size})")
                });
                // SAFETY: guarded buffers of the larger size; rows as computed above.
                hr[k] = unsafe { into(c.0, t.at, 0, sub, data.at, row, plane_bytes as u32) };
                if hr[k] != S_OK {
                    continue;
                }
                // Starts as the pattern, then 0xaa past it: a read back must give the pattern
                // inside the extent and leave the rest alone.
                let back = Guarded::new(linear + plane_bytes, 0xaa);
                // SAFETY: our buffers.
                unsafe { std::ptr::copy_nonoverlapping(data.at, back.at, linear) };
                trace(|| format!("{at}: {name} copy from {sub}"));
                // SAFETY: as above.
                let h = unsafe { from(c.0, back.at, 0, sub, 0, t.at, row, plane_bytes as u32) };
                let (b, d) = (back.bytes(), data.bytes());
                if h != S_OK || b[..extent] != d[..extent] {
                    return Err(format!(
                        "{at}: {name} does not read back subresource {sub} (hr {h:#x})"
                    ));
                }
                let past = (extent..linear + plane_bytes)
                    .filter(|&i| {
                        if i < linear {
                            b[i] != d[i]
                        } else {
                            b[i] != 0xaa
                        }
                    })
                    .count();
                if past > 0 {
                    r.diff(
                        &format!("{name} writes past the subresource it reports"),
                        at,
                        format!("CopyFromSubresource({sub}) changed {past} linear bytes past its reported extent of {extent} (depth {own_depth}, depth pitch {plane_bytes})"),
                    );
                }
            }
            both_copied &= hr == [S_OK, S_OK];
            let what = format!("copy into subresource {sub}");
            r.check(
                "copy result",
                at,
                &what,
                format!("{:#x}", hr[0]),
                format!("{:#x}", hr[1]),
            );
        }
    }
    let (a, b) = (tv.bytes(), tn.bytes());
    if both_copied && a != b {
        let first = a.iter().zip(b).position(|(x, y)| x != y).unwrap();
        let count = a.iter().zip(b).filter(|(x, y)| x != y).count();
        r.diff(
            "tiled bytes",
            at,
            format!("{count} of {size} tiled bytes differ, first at {first:#x}"),
        );
    }
    Ok(())
}

fn descriptions() -> Vec<ResourceDesc> {
    let base = ResourceDesc {
        dimension: 3,
        depth_or_array: 1,
        samples: 1,
        ..Default::default()
    };
    // DXGI: RGBA8, BGRA8, R8, RG8, R16, RGBA16F, RGBA32F, R32F, R11G11B10F, RGB10A2, BC1, BC3,
    // BC4, BC5, BC6H_UF16, BC7, D32F, D24S8, D32S8X24, D16
    let formats = [
        28, 87, 61, 49, 56, 10, 2, 41, 26, 24, 71, 77, 80, 83, 95, 98, 40, 45, 20, 55,
    ];
    let sizes = [
        (1, 1),
        (4, 4),
        (16, 16),
        (64, 64),
        (100, 50),
        (128, 4),
        (256, 256),
        (300, 200),
        (1024, 512),
        (1920, 1080),
        (3840, 2160),
    ];
    // what the title passes: 0 (library's pick), row major, and explicit modes
    let layouts = [
        0, 1, 0x100, 0x101, 0x102, 0x105, 0x106, 0x109, 0x10a, 0x111, 0x112, 0x115, 0x116, 0x118,
        0x119, 0x11a, 0x11b,
    ];
    let mut out = vec![];
    for &format in &formats {
        for &(w, h) in &sizes {
            for mips in [1, 0] {
                for &layout in &layouts {
                    out.push(ResourceDesc {
                        width: w,
                        height: h,
                        mips,
                        format,
                        layout,
                        ..base
                    });
                }
                // the library's pick for render targets, depth, UAVs
                for flags in [1, 2, 4, 5] {
                    out.push(ResourceDesc {
                        width: w,
                        height: h,
                        mips,
                        format,
                        flags,
                        ..base
                    });
                }
                // arrays (cubes are arrays of 6)
                for layout in [0, 0x105, 0x109, 0x11b] {
                    out.push(ResourceDesc {
                        width: w,
                        height: h,
                        mips,
                        format,
                        layout,
                        depth_or_array: 6,
                        ..base
                    });
                }
            }
        }
    }
    // single-mip targets with the layouts of targets (CMASK/HTILE territory)
    for (format, flags, layout) in [
        (28, 1, 0x11b),
        (10, 1, 0x11b),
        (40, 2, 0x118),
        (45, 2, 0x118),
        (20, 2, 0x118),
        (28, 5, 0x11b),
    ] {
        for &(w, h) in &sizes {
            out.push(ResourceDesc {
                width: w,
                height: h,
                mips: 1,
                format,
                flags,
                layout,
                ..base
            });
        }
    }
    // multisampled targets
    for (format, flags, layout) in [(28, 1, 0x11b), (40, 2, 0x118)] {
        for samples in [2, 4, 8] {
            out.push(ResourceDesc {
                width: 1920,
                height: 1080,
                mips: 1,
                format,
                flags,
                layout,
                samples,
                ..base
            });
        }
    }
    // volumes
    for &format in &[28, 61, 10, 71, 98] {
        for (w, h, d) in [(64, 64, 64), (32, 32, 8), (100, 60, 10), (16, 16, 128)] {
            for mips in [1, 0] {
                for layout in [
                    0, 1, 0x105, 0x106, 0x109, 0x10a, 0x115, 0x119, 0x11a, 0x118, 0x11b,
                ] {
                    out.push(ResourceDesc {
                        dimension: 4,
                        width: w,
                        height: h,
                        depth_or_array: d,
                        mips,
                        format,
                        layout,
                        ..base
                    });
                }
            }
        }
    }
    // lines
    for &format in &[28, 61, 2] {
        for w in [1, 256, 1000] {
            for layout in [0, 1] {
                out.push(ResourceDesc {
                    dimension: 2,
                    width: w,
                    height: 1,
                    mips: 0,
                    format,
                    layout,
                    ..base
                });
            }
        }
    }
    out
}

fn run() -> (Report, Vec<String>) {
    let v = xg("larp", nativ64_larp::lookup);
    let n = xg("nativ64", nativ64_gpu::lookup);
    let mut r = Report::default();
    let mut broken = vec![];
    for d in descriptions() {
        let at = label(&d);
        let before = r.lines.len();
        let (mut sv, mut sn) = (0u32, 0u32);
        // SAFETY: a description and room for the answer.
        unsafe {
            assert_eq!((v.suggest)(&d, 0, &mut sv), S_OK);
            assert_eq!((n.suggest)(&d, 0, &mut sn), S_OK);
        }
        if d.layout == 0 {
            r.check(
                "suggested mode",
                &at,
                "XGSuggestSwizzleMode",
                format!("{sv:#x}"),
                format!("{sn:#x}"),
            );
        }
        let (cv, cn) = match (make(&v, &d), make(&n, &d)) {
            (Ok(cv), Ok(cn)) => (cv, cn),
            (Err(_), Err(_)) => {
                r.both_refused += 1;
                continue;
            }
            (a, b) => {
                let show = |x: &Result<Computer, i32>| match x {
                    Ok(_) => "S_OK".to_string(),
                    Err(hr) => format!("{hr:#x}"),
                };
                r.diff(
                    "create result",
                    &at,
                    format!(
                        "XGCreateTextureComputer: larp {}, nativ64 {}",
                        show(&a),
                        show(&b)
                    ),
                );
                continue;
            }
        };
        r.compared += 1;
        let (lv, ln) = (cv.layout(), cn.layout());
        compare_layouts(&mut r, &at, &lv, &ln);
        let slices = if d.dimension == 4 {
            1
        } else {
            u32::from(d.depth_or_array).max(1)
        };
        compare_offsets(&mut r, &at, &cv, &cn, &lv, slices);
        let (tv, tn) = (tiling(&cv), tiling(&cn));
        r.check(
            "tiling result",
            &at,
            "GetResourceTiling hr",
            format!("{:#x}", tv.0),
            format!("{:#x}", tn.0),
        );
        if tv.0 == S_OK && tn.0 == S_OK {
            r.check("tiling tiles", &at, "tiles", tv.1, tn.1);
            r.check("tiling packed", &at, "packed mips", tv.2, tn.2);
            r.check("tiling shape", &at, "tile shape", tv.3, tn.3);
            r.check("tiling count", &at, "count", tv.4, tn.4);
            r.check("tiling entries", &at, "entries", &tv.5, &tn.5);
        }
        if let Err(e) = compare_copies(&mut r, &at, &d, &cv, &cn, &lv, &ln) {
            broken.push(e);
            break;
        }
        let e = r.by_layout.entry((d.dimension, d.layout)).or_default();
        if r.lines.len() == before {
            e.0 += 1;
        } else {
            e.1 += 1;
        }
    }
    (r, broken)
}

#[test]
fn xg_report() {
    let (r, broken) = run();
    println!(
        "XG comparison: {} descriptions both accept, {} both refuse, {} differences",
        r.compared,
        r.both_refused,
        r.lines.len()
    );
    println!("== descriptions that agree in every compared value, by dimension and layout field:");
    for ((dim, layout), (same, differ)) in &r.by_layout {
        println!("   dim {dim} layout {layout:#x}: {same} agree, {differ} differ");
    }
    for (kind, (count, examples)) in &r.kinds {
        println!("== {kind}: {count}");
        for e in examples {
            println!("   {e}");
        }
    }
    if let Some(path) = std::env::var_os("NATIV64_XG_REPORT") {
        std::fs::write(path, r.lines.join("\n") + "\n").unwrap();
    }
    assert!(broken.is_empty(), "{broken:#?}");
}

#[test]
#[ignore = "fails while the two XG implementations differ; see xg_report"]
fn xg_layouts_agree() {
    let (r, _) = run();
    assert!(r.lines.is_empty(), "{} differences", r.lines.len());
}
