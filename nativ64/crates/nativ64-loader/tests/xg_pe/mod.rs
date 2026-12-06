//! A tiny PE32+ that imports `XGCreateTextureComputer` and `XGSuggestSwizzleMode` from
//! `xg_xs.dll`, for the `victory` switch tests (the layout of `loader.rs`'s image).

const IMAGE_BASE: u64 = 0x1_4000_0000;
pub const TEXT_RVA: usize = 0x1000;
const TEXT_RAW: usize = 0x200;
const TEXT_RAW_SIZE: usize = 0x400;
const TEXT_VSIZE: usize = 0x800;
const IMPORT_DIR: usize = 0x100;
const ILT: usize = 0x140;
pub const IAT: usize = 0x160;
const NAME1: usize = 0x180;
const NAME2: usize = 0x1a0;
const DLL: usize = 0x1c0;

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

pub fn build() -> Vec<u8> {
    let mut f = vec![0u8; TEXT_RAW + TEXT_RAW_SIZE];
    f[..2].copy_from_slice(b"MZ");
    put32(&mut f, 0x3c, 0x80);
    let nt = 0x80;
    f[nt..nt + 4].copy_from_slice(b"PE\0\0");
    let fh = nt + 4;
    put16(&mut f, fh, 0x8664);
    put16(&mut f, fh + 2, 1);
    put16(&mut f, fh + 16, 240);
    put16(&mut f, fh + 18, 0x22);
    let opt = fh + 20;
    put16(&mut f, opt, 0x20b);
    put32(&mut f, opt + 16, TEXT_RVA as u32);
    put64(&mut f, opt + 24, IMAGE_BASE);
    put32(&mut f, opt + 32, 0x1000);
    put32(&mut f, opt + 36, 0x200);
    put32(&mut f, opt + 56, 0x2000);
    put32(&mut f, opt + 60, 0x200);
    put32(&mut f, opt + 108, 16);
    put32(&mut f, opt + 112 + 8, (TEXT_RVA + IMPORT_DIR) as u32);
    put32(&mut f, opt + 112 + 8 + 4, 40);
    let sh = opt + 240;
    f[sh..sh + 5].copy_from_slice(b".text");
    put32(&mut f, sh + 8, TEXT_VSIZE as u32);
    put32(&mut f, sh + 12, TEXT_RVA as u32);
    put32(&mut f, sh + 16, TEXT_RAW_SIZE as u32);
    put32(&mut f, sh + 20, TEXT_RAW as u32);
    put32(&mut f, sh + 36, 0xE000_0020);
    let t = &mut f[TEXT_RAW..];
    t[0] = 0xC3;
    put32(t, IMPORT_DIR, (TEXT_RVA + ILT) as u32);
    put32(t, IMPORT_DIR + 12, (TEXT_RVA + DLL) as u32);
    put32(t, IMPORT_DIR + 16, (TEXT_RVA + IAT) as u32);
    for (i, at) in [NAME1, NAME2].into_iter().enumerate() {
        put64(t, ILT + 8 * i, (TEXT_RVA + at) as u64);
        put64(t, IAT + 8 * i, (TEXT_RVA + at) as u64);
    }
    t[NAME1 + 2..NAME1 + 2 + 23].copy_from_slice(b"XGCreateTextureComputer");
    t[NAME2 + 2..NAME2 + 2 + 20].copy_from_slice(b"XGSuggestSwizzleMode");
    t[DLL..DLL + 9].copy_from_slice(b"xg_xs.dll");
    f
}

/// The two bound import addresses.
pub fn bound(img: &nativ64_loader::Image) -> [u64; 2] {
    [0, 8].map(|k| {
        u64::from_le_bytes(
            img.bytes_at((TEXT_RVA + IAT + k) as u32, 8)
                .unwrap()
                .try_into()
                .unwrap(),
        )
    })
}
