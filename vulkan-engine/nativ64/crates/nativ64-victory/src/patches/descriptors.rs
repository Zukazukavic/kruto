//! Renderer port #2 (`VICTORY_PORT_DESCRIPTORS=1`; the renderer's half is `victory-gpu`'s
//! `port_descriptors`): the title's own code that copies descriptor records into its
//! shader-visible view heap tells the renderer which slots it wrote, so the renderer no longer
//! asks the write watch for that heap and reads its written pages whole at every sync.
//!
//! What the title does (title.exe 1.0.2.1): each draw's and each dispatch's
//! descriptor tables are allocated from its frame allocator (+0x4d9f400; its memory is the
//! placed shader-visible view heap) and filled by two functions, +0x4d9efd0 (graphics) and
//! +0x4eec8e0 (compute), three loops each, one record at a time: `and r, 7FE0h` (the slot's
//! byte offset in the table), `vmovups ymm0, [record]`, `vmovups [table + r], ymm0`. A search
//! of all of `.text` for that shape found these six stores and no other (Project-507).
//!
//! Each store becomes a jump to code of ours in a code room after the image that does the
//! store, then, if the address lies in the heap the renderer names in its marks, sets the
//! slot's byte and its 4 KiB chunk's byte, and jumps back. The flags are clobbered: at every
//! site the next instructions are a `movzx` and a `cmp`, which set them before any use (part of
//! the bytes checked). Every register is put back.
//!
//! `VICTORY_PORT_COPIES=1` (with the above) also hooks the frame allocator's two table copiers:
//! their calls of the title's `memcpy` go to the renderer's `title_copy` (which copies with the
//! title's own and marks every slot written), and the 128-byte copy's last two stores to a stub
//! that marks its four slots.
//!
//! From Project-507 (507kaz, GPL-3.0-or-later), `crates/victory-loader/src/descriptor_sites.rs`
//! at `4aeb6d0`, there applied by the Windows launcher; here a set per site through nativ64's
//! image patch hook, each refused alone where its bytes differ.

use super::jump;
use nativ64::image_patch::{Patch, PatchSet, Patcher, Room};

/// A store of the title's to hook: the window's offset in the image, the store's offset in the
/// window and its length, and the window's bytes (checked whole).
pub struct Site {
    pub window: u32,
    pub store: usize,
    pub len: usize,
    pub bytes: &'static [u8],
}

/// The six record stores of the table fillers.
pub const SITES: [Site; 6] = [
    // +0x4d9efd0, loop 1: [rcx+rsi]
    Site { window: 0x4d9f04f, store: 10, len: 5, bytes: &[0x81, 0xe1, 0xe0, 0x7f, 0x00, 0x00, 0xc5, 0xfc, 0x10, 0x00, 0xc5, 0xfc, 0x11, 0x04, 0x31, 0x0f, 0xb6, 0x47, 0x0b, 0x39, 0xc5] },
    // loop 2: [rcx+rsi]
    Site { window: 0x4d9f10d, store: 10, len: 5, bytes: &[0x81, 0xe1, 0xe0, 0x7f, 0x00, 0x00, 0xc5, 0xfc, 0x10, 0x00, 0xc5, 0xfc, 0x11, 0x04, 0x31, 0x0f, 0xb6, 0x47, 0x0f, 0x41, 0x39, 0xc5] },
    // loop 3: [r9+rsi]
    Site { window: 0x4d9f19c, store: 12, len: 6, bytes: &[0x41, 0x81, 0xe1, 0xe0, 0x7f, 0x00, 0x00, 0xc4, 0xc1, 0x7c, 0x10, 0x02, 0xc4, 0xc1, 0x7c, 0x11, 0x04, 0x31, 0x44, 0x0f, 0xb6, 0x4f, 0x0d, 0x44, 0x39, 0xc8] },
    // +0x4eec8e0, loop 1: [r9+r8]
    Site { window: 0x4eec95d, store: 11, len: 6, bytes: &[0x41, 0x81, 0xe1, 0xe0, 0x7f, 0x00, 0x00, 0xc5, 0xfc, 0x10, 0x00, 0xc4, 0x81, 0x7c, 0x11, 0x04, 0x01, 0x0f, 0xb6, 0x42, 0x0b, 0x39, 0xc5] },
    // loop 2: [rdi+r8]
    Site { window: 0x4eeca08, store: 10, len: 6, bytes: &[0x81, 0xe7, 0xe0, 0x7f, 0x00, 0x00, 0xc5, 0xfc, 0x10, 0x06, 0xc4, 0xa1, 0x7c, 0x11, 0x04, 0x07, 0x0f, 0xb6, 0x72, 0x0d, 0x39, 0xf0] },
    // loop 3: [r10+r8]
    Site { window: 0x4eeca82, store: 11, len: 6, bytes: &[0x41, 0x81, 0xe2, 0xe0, 0x7f, 0x00, 0x00, 0xc5, 0xfc, 0x10, 0x00, 0xc4, 0x81, 0x7c, 0x11, 0x04, 0x02, 0x0f, 0xb6, 0x42, 0x0f, 0x41, 0x39, 0xc6] },
];

/// `lea rax, [base+index]` for a `vmovups [base+index], ymm0` (VEX, ModRM 04h with a SIB byte,
/// no displacement, the stack pointer not its base): `None` for another form.
pub fn lea_of(store: &[u8]) -> Option<[u8; 4]> {
    let (x, b, op_at) = match *store.first()? {
        0xc5 => (false, false, 2),
        0xc4 => {
            let p = *store.get(1)?;
            if p & 0x1f != 1 {
                return None;
            }
            (p & 0x40 == 0, p & 0x20 == 0, 3)
        }
        _ => return None,
    };
    let (op, modrm, sib) = (*store.get(op_at)?, *store.get(op_at + 1)?, *store.get(op_at + 2)?);
    if op != 0x11 || modrm != 0x04 || store.len() != op_at + 3 {
        return None;
    }
    // No base (mode 0, base 101), or the stack pointer as base, or rsp as index (none).
    if sib & 7 == 5 || (sib & 7 == 4 && !b) || (sib >> 3 & 7 == 4 && !x) {
        return None;
    }
    Some([0x48 | u8::from(x) << 1 | u8::from(b), 0x8d, 0x04, sib])
}

/// The code at `to` for the store `store` at `at` (absolute): the store, the marks, back to
/// `at + store.len()`. `marks`: the renderer's cells (start, length, slots, chunks).
pub fn stub(store: &[u8], at: u64, to: u64, marks: u64) -> Option<Vec<u8>> {
    let lea = lea_of(store)?;
    let mut out = store.to_vec();
    out.push(0x50); // push rax
    out.extend(lea); // lea rax, [base+index]
    out.extend([0x52, 0x51]); // push rdx ; push rcx
    out.extend([0x48, 0xba]); // mov rdx, marks
    out.extend(marks.to_le_bytes());
    out.extend([0x48, 0x2b, 0x02]); // sub rax, [rdx]
    out.extend([0x48, 0x3b, 0x42, 0x08]); // cmp rax, [rdx+8]
    out.extend([0x73, 0x18]); // jae past the marks
    out.extend([0x48, 0xc1, 0xe8, 0x05]); // shr rax, 5: the slot
    out.extend([0x48, 0x8b, 0x4a, 0x10]); // mov rcx, [rdx+16]
    out.extend([0xc6, 0x04, 0x01, 0x01]); // mov byte [rcx+rax], 1
    out.extend([0x48, 0xc1, 0xe8, 0x07]); // shr rax, 7: the chunk
    out.extend([0x48, 0x8b, 0x4a, 0x18]); // mov rcx, [rdx+24]
    out.extend([0xc6, 0x04, 0x01, 0x01]); // mov byte [rcx+rax], 1
    out.extend([0x59, 0x5a, 0x58]); // pop rcx ; pop rdx ; pop rax
    out.extend(jump(to + out.len() as u64, at + store.len() as u64)?);
    Some(out)
}

/// The title's own `memcpy` (image offset).
pub const TITLE_MEMCPY: u32 = 0x5f4_0560;

/// The other writers of records into the heap, which the six stores do not cover: the frame
/// allocator's two copiers, +0x4d9f200 (a table of exactly 128 bytes: four `vmovups` stores of
/// `ymm3..ymm0` to `[rbx+60h..rbx]`, else `memcpy(rbx, r12, r14)`) and +0x4d9f540
/// (`memcpy(rax, r15, rbx)`). A call: the window's offset, the `call rel32`'s offset in it, the
/// bytes (the call's own five included: its target is [`TITLE_MEMCPY`]).
pub struct CallSite {
    pub window: u32,
    pub call: usize,
    pub bytes: &'static [u8],
}

pub const COPY_CALLS: [CallSite; 2] = [
    // +0x4d9f200, tables of another size: mov rcx, rbx ; mov rdx, r12 ; mov r8, r14 ; call memcpy
    CallSite { window: 0x4d9_f37d, call: 9, bytes: &[0x48, 0x89, 0xd9, 0x4c, 0x89, 0xe2, 0x4d, 0x89, 0xf0, 0xe8, 0xd5, 0x11, 0x1a, 0x01] },
    // +0x4d9f540: mov rcx, rax ; mov rdx, r15 ; mov r8, rbx ; mov r14, rax ; call memcpy
    CallSite {
        window: 0x4d9_f540,
        call: 12,
        bytes: &[0x48, 0x89, 0xc1, 0x4c, 0x89, 0xfa, 0x49, 0x89, 0xd8, 0x49, 0x89, 0xc6, 0xe8, 0x0f, 0x10, 0x1a, 0x01],
    },
];

/// The 128-byte table copy of +0x4d9f200: the window (its four stores, then `mov rcx, r15 ;
/// mov rdx, rsi ; mov r8, rbx ; xor r9d, r9d`, which sets the flags before any use), and where
/// its last two stores (9 bytes) are replaced by a jump. Not the `mov rcx, r15` after them: the
/// `memcpy` path for other sizes jumps back to it (Project-507's run pop-3 stopped there).
pub const COPY_128: Site = Site {
    window: 0x4d9_f25f,
    store: 10,
    len: 9,
    bytes: &[
        0xc5, 0xfc, 0x11, 0x5b, 0x60, 0xc5, 0xfc, 0x11, 0x53, 0x40, 0xc5, 0xfc, 0x11, 0x4b, 0x20, 0xc5, 0xfc, 0x11, 0x03, 0x4c, 0x89,
        0xf9, 0x48, 0x89, 0xf2, 0x49, 0x89, 0xd8, 0x45, 0x31, 0xc9,
    ],
};

/// The code at `to` for [`COPY_128`] at `at` (its 9 bytes replaced): the last two stores, the
/// four slots of `[rbx..rbx+128)` marked if they lie in the heap, back to the `mov rcx, r15`.
pub fn copy_128_stub(at: u64, to: u64, marks: u64, len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0xc5, 0xfc, 0x11, 0x4b, 0x20]; // vmovups [rbx+20h], ymm1
    out.extend([0xc5, 0xfc, 0x11, 0x03]); // vmovups [rbx], ymm0
    out.extend([0x50, 0x52, 0x51]); // push rax ; push rdx ; push rcx
    out.extend([0x48, 0x89, 0xd8]); // mov rax, rbx
    out.extend([0x48, 0xba]); // mov rdx, marks
    out.extend(marks.to_le_bytes());
    out.extend([0x48, 0x2b, 0x02]); // sub rax, [rdx]
    out.extend([0x48, 0x3b, 0x42, 0x08]); // cmp rax, [rdx+8]
    let skip_a = out.len();
    out.extend([0x73, 0x00]); // jae past the marks
    out.extend([0x48, 0x8d, 0x88, 0x80, 0x00, 0x00, 0x00]); // lea rcx, [rax+80h]
    out.extend([0x48, 0x3b, 0x4a, 0x08]); // cmp rcx, [rdx+8]
    let skip_b = out.len();
    out.extend([0x77, 0x00]); // ja past the marks
    out.extend([0x48, 0xc1, 0xe8, 0x05]); // shr rax, 5: the first slot
    out.extend([0x48, 0x8b, 0x4a, 0x10]); // mov rcx, [rdx+16]
    out.extend([0xc7, 0x04, 0x01, 0x01, 0x01, 0x01, 0x01]); // mov dword [rcx+rax], 01010101h: four slots
    out.extend([0x48, 0x8b, 0x4a, 0x18]); // mov rcx, [rdx+24]
    out.extend([0x48, 0x89, 0xc2]); // mov rdx, rax
    out.extend([0x48, 0xc1, 0xea, 0x07]); // shr rdx, 7: the first slot's chunk
    out.extend([0xc6, 0x04, 0x11, 0x01]); // mov byte [rcx+rdx], 1
    out.extend([0x48, 0x83, 0xc0, 0x03]); // add rax, 3
    out.extend([0x48, 0xc1, 0xe8, 0x07]); // shr rax, 7: the last slot's chunk
    out.extend([0xc6, 0x04, 0x01, 0x01]); // mov byte [rcx+rax], 1
    let past = out.len();
    out[skip_a + 1] = u8::try_from(past - (skip_a + 2)).ok()?;
    out[skip_b + 1] = u8::try_from(past - (skip_b + 2)).ok()?;
    out.extend([0x59, 0x5a, 0x58]); // pop rcx ; pop rdx ; pop rax
    out.extend(jump(to + out.len() as u64, at + len as u64)?);
    Some(out)
}

/// A patch and the code it jumps to: (the set, where the code goes, the code).
pub struct Hook {
    pub set: PatchSet,
    pub to: u64,
    pub code: Vec<u8>,
}

/// Room for the stubs: six stores and three copier hooks, 16-byte aligned each.
const ROOM: usize = 4096;

fn site_hook(name: String, site: &Site, base: u64, to: u64, code: Vec<u8>) -> Option<Hook> {
    let at = base + u64::from(site.window) + site.store as u64;
    let mut write = vec![0x90; site.len];
    write[..5].copy_from_slice(&jump(at, to)?);
    Some(Hook {
        set: PatchSet {
            name,
            patches: vec![Patch { name: "the store".into(), rva: site.window, expect: site.bytes.to_vec(), offset: site.store, write }],
        },
        to,
        code,
    })
}

/// The hooks of the six stores and (with `copies`) the copiers, for an image at `base` with
/// its code room at `room`; `marks` the renderer's cells, `hook` its `title_copy`.
pub fn hooks(base: u64, room: u64, marks: u64, hook: u64, copies: bool) -> Vec<Hook> {
    let mut out = Vec::new();
    let mut used = 0u64;
    let mut place = |len: usize| {
        let to = room + used;
        used += (len as u64).next_multiple_of(16);
        to
    };
    for (k, site) in SITES.iter().enumerate() {
        let at = base + u64::from(site.window) + site.store as u64;
        let store = &site.bytes[site.store..site.store + site.len];
        let Some(len) = stub(store, at, room, marks).map(|c| c.len()) else { continue };
        let to = place(len);
        if let Some(h) = stub(store, at, to, marks).and_then(|c| site_hook(format!("descriptor record store {} (port 2)", k + 1), site, base, to, c)) {
            out.push(h);
        }
    }
    if !copies {
        return out;
    }
    for (k, site) in COPY_CALLS.iter().enumerate() {
        let at = base + u64::from(site.window) + site.call as u64;
        let mut code = vec![0x48, 0xb8]; // mov rax, hook
        code.extend(hook.to_le_bytes());
        code.extend([0xff, 0xe0]); // jmp rax
        let to = place(code.len());
        let Some(mut call) = jump(at, to) else { continue };
        call[0] = 0xe8; // call, not jmp
        out.push(Hook {
            set: PatchSet {
                name: format!("descriptor table copier {} (port 2, VICTORY_PORT_COPIES)", k + 1),
                patches: vec![Patch { name: "its memcpy call".into(), rva: site.window, expect: site.bytes.to_vec(), offset: site.call, write: call.to_vec() }],
            },
            to,
            code,
        });
    }
    let at = base + u64::from(COPY_128.window) + COPY_128.store as u64;
    if let Some(len) = copy_128_stub(at, room, marks, COPY_128.len).map(|c| c.len()) {
        let to = place(len);
        if let Some(h) = copy_128_stub(at, to, marks, COPY_128.len)
            .and_then(|c| site_hook("descriptor table copy of 128 bytes (port 2, VICTORY_PORT_COPIES)".into(), &COPY_128, base, to, c))
        {
            out.push(h);
        }
    }
    out
}

/// Hooks the stores (and with `copies` the copiers) and tells the renderer how many stores were
/// patched; without a code room or a store, the renderer's port stays off.
pub fn apply(copies: bool, patcher: &mut Patcher) {
    let base = patcher.base();
    let Some(room) = patcher.room("descriptor stores (port 2)", ROOM, Room::Code) else { return };
    let marks = victory_gpu::port_descriptors::marks_address() as u64;
    let hook = victory_gpu::port_descriptors::title_copy_hook((base + u64::from(TITLE_MEMCPY)) as usize) as u64;
    let mut stores = 0;
    for (k, h) in hooks(base, room, marks, hook, copies).into_iter().enumerate() {
        // The code first: a set that is refused leaves it unreached.
        if !patcher.fill(h.to, &h.code) {
            continue;
        }
        if patcher.apply(&h.set).is_ok() && k < SITES.len() {
            stores += 1;
        }
    }
    victory_gpu::port_descriptors::hooked(base as usize, patcher.size(), stores);
    eprintln!("nativ64-victory: renderer port 2: {stores} of the title's {} descriptor record stores tell their slots", SITES.len());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sites_lea_their_stores_address() {
        let leas: Vec<[u8; 4]> = SITES.iter().map(|s| lea_of(&s.bytes[s.store..s.store + s.len]).unwrap()).collect();
        assert_eq!(leas[0], [0x48, 0x8d, 0x04, 0x31]); // lea rax, [rcx+rsi]
        assert_eq!(leas[1], [0x48, 0x8d, 0x04, 0x31]);
        assert_eq!(leas[2], [0x49, 0x8d, 0x04, 0x31]); // [r9+rsi]
        assert_eq!(leas[3], [0x4b, 0x8d, 0x04, 0x01]); // [r9+r8]
        assert_eq!(leas[4], [0x4a, 0x8d, 0x04, 0x07]); // [rdi+r8]
        assert_eq!(leas[5], [0x4b, 0x8d, 0x04, 0x02]); // [r10+r8]
        // Each window: the store follows the record's load and is followed by a movzx and the
        // cmp that sets the flags.
        for s in &SITES {
            let after = &s.bytes[s.store + s.len..];
            let movzx = if after[0] == 0x0f { 0 } else { 1 };
            assert_eq!(&after[movzx..movzx + 2], &[0x0f, 0xb6]);
            assert_eq!(after[after.len() - 2], 0x39, "cmp");
        }
        // A store with a displacement, of the stack, of another kind: not taken.
        assert!(lea_of(&[0xc5, 0xfc, 0x11, 0x44, 0x31, 0x08]).is_none());
        assert!(lea_of(&[0xc5, 0xfc, 0x11, 0x04, 0x24]).is_none());
        assert!(lea_of(&[0xc5, 0xfc, 0x10, 0x04, 0x31]).is_none());
    }

    /// The marks the renderer keeps, for a test.
    #[repr(C)]
    struct Marks {
        start: u64,
        len: u64,
        slots: *mut u8,
        chunks: *mut u8,
    }

    /// Fresh read-write-execute memory of the test's.
    fn rwx(len: usize) -> *mut u8 {
        let p = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
        };
        assert_ne!(p, libc::MAP_FAILED);
        p.cast()
    }

    /// Each site's window in code of a test's, twice, one copy hooked, both run: the record is
    /// stored as before, the registers the window leaves are the same, and the slot and its
    /// chunk are marked when the table is in the heap, not otherwise. (Project-507's test.)
    #[test]
    fn a_hooked_site_stores_and_marks_its_slot() {
        // mov to, from (64 bits)
        let mov = |to: u8, from: u8| [0x48 | (from >> 3) << 2 | (to >> 3), 0x89, 0xc0 | (from & 7) << 3 | (to & 7)];
        for site in &SITES {
            let store = &site.bytes[site.store..site.store + site.len];
            let lea = lea_of(store).unwrap();
            let base = lea[3] & 7 | (lea[0] & 1) << 3;
            let index = lea[3] >> 3 & 7 | (lea[0] & 2) << 2;
            let load_at = site.store - if site.bytes[site.store - 5] == 0xc4 { 5 } else { 4 };
            let load = &site.bytes[load_at..site.store];
            let load_reg = if load[0] == 0xc4 { load[4] & 7 | 8 } else { load[3] & 7 };
            // fn(offset: rcx, table: rdx, record: r8, scratch: r9) -> rax: the store's address
            // as the window leaves its registers.
            let mut code: Vec<u8> = vec![0x56, 0x57, 0x53]; // push rsi ; push rdi ; push rbx
            code.extend(mov(11, 1)); // r11 = offset
            code.extend(mov(3, 2)); // rbx = table
            code.extend(mov(6, 8)); // rsi = record
            for scratch in [7, 10, 2] {
                code.extend(mov(scratch, 9)); // rdi, r10, rdx: what the movzx reads
            }
            let rex = usize::from(site.bytes[0] == 0x41);
            let offset = site.bytes[rex + 1] & 7 | if rex == 1 { 8 } else { 0 };
            assert!(offset == base || offset == index);
            let table = if offset == base { index } else { base };
            code.extend(mov(load_reg, 6));
            code.extend(mov(table, 3));
            code.extend(mov(offset, 11));
            let at = code.len();
            code.extend(site.bytes);
            code.extend(lea); // lea rax, [base+index]
            code.extend([0x5b, 0x5f, 0x5e]); // pop rbx ; pop rdi ; pop rsi
            code.extend([0xc5, 0xf8, 0x77, 0xc3]); // vzeroupper ; ret
            type F = unsafe extern "win64" fn(u64, *mut u8, *const u8, *mut u8) -> u64;
            let place = rwx(0x10000) as u64;
            let (plain, hooked, room) = (place + 0x100, place + 0x1100, place + 0x8000);
            unsafe {
                std::ptr::copy_nonoverlapping(code.as_ptr(), plain as *mut u8, code.len());
                std::ptr::copy_nonoverlapping(code.as_ptr(), hooked as *mut u8, code.len());
            }
            let heap = rwx(0x10000);
            let scratch = [0u8; 64];
            let (mut slots, mut chunks) = (vec![0u8; 0x8000 / 32], vec![0u8; 0x8000 / 32 / 128]);
            let marks = Box::new(Marks { start: heap as u64 + 0x2000, len: 0x8000, slots: slots.as_mut_ptr(), chunks: chunks.as_mut_ptr() });
            // the hook, as `apply` writes it: the window at `hooked + at`
            let window_at = hooked + at as u64;
            let store_at = window_at + site.store as u64;
            let body = stub(store, store_at, room, &raw const *marks as u64).unwrap();
            let mut write = vec![0x90u8; site.len];
            write[..5].copy_from_slice(&jump(store_at, room).unwrap());
            unsafe {
                std::ptr::copy_nonoverlapping(body.as_ptr(), room as *mut u8, body.len());
                std::ptr::copy_nonoverlapping(write.as_ptr(), store_at as *mut u8, write.len());
            }
            let (plain, hooked) = unsafe { (std::mem::transmute::<u64, F>(plain), std::mem::transmute::<u64, F>(hooked)) };
            let record: [u8; 32] = std::array::from_fn(|k| k as u8 ^ 0x5a);
            unsafe {
                // In the heap: slot 0x40 + 3 of its start.
                let table = heap.add(0x2000 + 0x40 * 32);
                let first = plain(0x60 | 0x8000_0000, table.add(0x4000), record.as_ptr(), scratch.as_ptr().cast_mut());
                let second = hooked(0x60 | 0x8000_0000, table, record.as_ptr(), scratch.as_ptr().cast_mut());
                assert_eq!(first.wrapping_sub(0x4000), second, "the registers the window leaves");
                assert_eq!(std::slice::from_raw_parts(table.add(0x60), 32), &record);
                assert_eq!(std::slice::from_raw_parts(table.add(0x4060), 32), &record);
                let slot = 0x40 + 3;
                assert_eq!(slots[slot], 1);
                assert_eq!(slots.iter().filter(|&&b| b != 0).count(), 1);
                assert_eq!(chunks[slot / 128], 1);
                // Before the heap: stored, not marked.
                slots.fill(0);
                chunks.fill(0);
                let below = heap.add(0x1000);
                hooked(0x20, below, record.as_ptr(), scratch.as_ptr().cast_mut());
                assert_eq!(std::slice::from_raw_parts(below.add(0x20), 32), &record);
                assert!(slots.iter().chain(&chunks).all(|&b| b == 0));
                libc::munmap(place as *mut _, 0x10000);
                libc::munmap(heap.cast(), 0x10000);
            }
            drop(marks);
        }
    }

    #[test]
    fn every_hook_jumps_to_its_code_and_its_code_back() {
        let (base, room) = (0x1_4000_0000u64, 0x1_4b10_0000u64);
        let hooks = hooks(base, room, 0x7777_0000, 0x8888_0000, true);
        assert_eq!(hooks.len(), 9);
        for h in &hooks {
            let p = &h.set.patches[0];
            let at = base + u64::from(p.rva) + p.offset as u64;
            let rel = i32::from_le_bytes(p.write[1..5].try_into().unwrap());
            assert_eq!((at + 5).wrapping_add_signed(i64::from(rel)), h.to, "{}", h.set.name);
            assert!(h.to >= room && h.to + h.code.len() as u64 <= room + ROOM as u64);
            assert_eq!(h.to % 16, 0);
        }
        // a store's code ends with the jump back after the store
        let h = &hooks[0];
        let back = i32::from_le_bytes(h.code[h.code.len() - 4..].try_into().unwrap());
        let site = &SITES[0];
        assert_eq!((h.to + h.code.len() as u64).wrapping_add_signed(i64::from(back)), base + u64::from(site.window) + (site.store + site.len) as u64);
        assert_eq!(hooks.iter().filter(|h| h.set.name.contains("COPIES")).count(), 3);
        assert_eq!(super::hooks(base, room, 0, 0, false).len(), 6);
    }
}
