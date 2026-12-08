//! XG export and vtable probes. The fixture records both the old renderer's answers
//! and the cases where larp differed. Agreement with either is allowed for those fields.

use std::collections::BTreeMap;
use std::ffi::c_void;

use nativ64_larp::xg::LayoutOut;
use nativ64_larp::xg::{PackedMips, ResourceDesc, S_OK, SubresourceTiling};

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
/// the heap.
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

// The two implementations sometimes disagree about extents. Keep the original probe
// coordinates and the larger copy buffers so both measurements use identical inputs.
struct Probes {
    planes: usize,
    layout_mips: usize,
    size: usize,
    // Per mip: width, height, depth for offsets; row bytes, rows, depth for copies.
    mips: Vec<[u32; 6]>,
}

type Answers = BTreeMap<String, String>;

fn measure(c: &Computer, d: &ResourceDesc, l: &LayoutOut, p: &Probes, out: &mut Answers) {
    macro_rules! fields {
        ($prefix:expr, $obj:expr, $($f:ident),+) => {$(
            out.insert(format!("{}{}", $prefix, stringify!($f)), format!("{:?}", $obj.$f));
        )+};
    }
    fields!("", l, size, alignment, mips, planes, dimension);
    for k in 0..p.planes {
        let plane = &l.plane[k];
        fields!(
            format!("p{k}."),
            plane,
            usage,
            size,
            slice_size,
            offset,
            alignment,
            element_bytes,
            standard_mips,
            tail_mips
        );
        for i in 0..p.layout_mips {
            fields!(
                format!("p{k}m{i}."),
                plane.mips[i],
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
                slice_depth,
                in_tail,
                tail_position
            );
        }
    }
    let offset: ElementOffset = c.slot(6);
    for (mip, &[w, h, zs, ..]) in p.mips.iter().enumerate() {
        for (x, y, z) in [
            (0, 0, 0),
            (w - 1, h - 1, zs - 1),
            (w / 2, h / 3, zs / 2),
            (w - 1, 0, 0),
            (0, h - 1, 0),
        ] {
            let mut bit = 9;
            let v = unsafe { offset(c.0, 0, mip as u32, x.into(), y, z, 0, &mut bit) };
            out.insert(format!("offset({mip},{x},{y},{z})"), v.to_string());
        }
    }
    let (hr, tiles, packed, shape, count, entries) = tiling(c);
    out.insert(
        "tiling".into(),
        format!("{hr} {tiles} {packed:?} {shape:?} {count} {entries:?}"),
    );
    if p.size > 8 << 20 || p.mips.is_empty() {
        return;
    }
    assert!(l.size <= p.size as u64, "layout exceeds fixture buffer");
    let tiled = Guarded::new(p.size, 0);
    let into: CopyInto = c.slot(8);
    let from: CopyFrom = c.slot(9);
    let three_d = d.dimension == 4;
    let last = if three_d {
        0
    } else {
        d.depth_or_array.saturating_sub(1) as u32
    };
    for slice in std::iter::once(0).chain((last != 0).then_some(last)) {
        for (i, &[_, _, _, row, h, depth]) in p.mips.iter().enumerate() {
            let pitch = row * h;
            let len = (pitch * depth) as usize;
            let m = &l.plane[0].mips[i];
            let own_depth = if three_d { m.depth_or_array.max(1) } else { 1 };
            assert!(
                m.elements[0] * l.plane[0].element_bytes <= row
                    && m.elements[1] <= h
                    && own_depth <= depth
            );
            let extent = ((own_depth - 1) * pitch
                + (m.elements[1].max(1) - 1) * row
                + m.elements[0] * l.plane[0].element_bytes) as usize;
            let data = Guarded::new(len + pitch as usize, 0x55);
            let pattern = unsafe { std::slice::from_raw_parts_mut(data.at, len) };
            for (j, b) in pattern.iter_mut().enumerate() {
                *b = (j as u32).wrapping_mul(2_654_435_761).rotate_right(13) as u8 | 1;
            }
            let sub = i as u32 + slice * p.mips.len() as u32;
            let hr = unsafe { into(c.0, tiled.at, 0, sub, data.at, row, pitch) };
            let mut answer = hr.to_string();
            if hr == S_OK {
                let back = Guarded::new(len + pitch as usize, 0xaa);
                unsafe { std::ptr::copy_nonoverlapping(data.at, back.at, len) };
                assert_eq!(
                    unsafe { from(c.0, back.at, 0, sub, 0, tiled.at, row, pitch) },
                    S_OK
                );
                assert!(
                    back.bytes()[..extent] == data.bytes()[..extent],
                    "{} sub {sub}",
                    label(d)
                );
                let past = (extent..back.len)
                    .filter(|&j| back.bytes()[j] != if j < len { data.bytes()[j] } else { 0xaa })
                    .count();
                answer.push_str(&format!(" changed-past-extent={past}"));
            }
            out.insert(format!("copy{sub}"), answer);
        }
    }
    out.insert(
        "tiled.blake3".into(),
        blake3::hash(tiled.bytes()).to_string(),
    );
}

fn open(x: &Xg, d: &ResourceDesc, out: &mut Answers) -> Option<Computer> {
    let mut mode = 0;
    assert_eq!(unsafe { (x.suggest)(d, 0, &mut mode) }, S_OK);
    if d.layout == 0 {
        out.insert("suggest".into(), mode.to_string());
    }
    let c = make(x, d);
    out.insert(
        "create".into(),
        c.as_ref().err().copied().unwrap_or(S_OK).to_string(),
    );
    c.ok()
}
#[test]
fn xg_report() {
    let file = include_bytes!("fixtures/xg-dd4436c.zlib");
    let start = file.windows(2).position(|s| s == b"\n\n").unwrap() + 2;
    let records = miniz_oxide::inflate::decompress_to_vec_zlib(&file[start..]).unwrap();
    let mut lines = std::str::from_utf8(&records).unwrap().lines().peekable();
    let x = xg("larp", nativ64_larp::lookup);
    let mut compared = 0;
    let cases = descriptions();
    for d in &cases {
        let at = label(d);
        assert_eq!(lines.next().unwrap(), format!("case {at}"));
        let mut actual = Answers::new();
        let computer = open(&x, d, &mut actual);
        if let Some(probe) = lines.next_if(|l| l.starts_with("probe ")) {
            let nums: Vec<usize> = probe[6..]
                .split_whitespace()
                .map(|n| n.parse().unwrap())
                .collect();
            let mips = nums[3..]
                .chunks(6)
                .map(|s| <[usize; 6]>::try_from(s).unwrap().map(|i| i as u32))
                .collect();
            let p = Probes {
                planes: nums[0],
                layout_mips: nums[1],
                size: nums[2],
                mips,
            };
            let c = computer.expect(&at);
            measure(&c, d, &c.layout(), &p, &mut actual);
            compared += 1;
        }
        while let Some(row) = lines.next_if(|l| !l.starts_with("case ")) {
            let mut fields = row.split('\t');
            let key = fields.next().unwrap();
            let reference = fields.next().unwrap();
            let known = fields.next().map(|tag| {
                assert_eq!(tag, "expected-difference");
                fields.next().unwrap()
            });
            let value = actual
                .remove(key)
                .unwrap_or_else(|| panic!("{at}: missing {key}"));
            assert!(
                value == reference || Some(value.as_str()) == known,
                "{at}: {key} = {value}, reference {reference}, known difference {known:?}"
            );
        }
        assert!(actual.is_empty(), "{at}: extra answers {actual:?}");
    }
    assert!(lines.next().is_none());
    println!("{} descriptions, {compared} paired computers", cases.len());
}
