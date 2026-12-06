//! A log-only probe of the title's own texture code (`NATIV64_PROBE_TEXTURES=1`, off by
//! default): which textures the title makes over which memory, with how many mip levels, and
//! what it swizzles on the CPU. Nothing of the title's behaviour changes. The idea is from the
//! reading of `cyberclanker/victory-rhi`'s `docs/rhi-map.md` (`974deee`, sections 6.2, 7.3 and
//! 8.7; facts only, no code or bytes of that repository are here); every address below was
//! checked against title.exe 1.0.2.1 by disassembly on 2026-11-29.
//!
//! # What the title does there (image offsets)
//!
//! **+0x325090, the constructor of a streamed texture** (`.pdata`: +0x325090..+0x32526b;
//! `call`ed from +0x32506d in +0x325060, a derived class's constructor, and from +0x51e4358 in
//! +0x51e4180, a loop over a loaded resource's textures; no other direct branch reaches it).
//! `(texture, resource context)`. It calls a base constructor (+0x4ec5580), then compares the
//! bytes that were loaded, `([tex+0xc] & 0xfff) * [tex+8]`, with what the description at
//! `tex+0x38` needs (+0x979820) and, while they are too few, lowers the mip count:
//! `[tex+0x42]--`, one at a time, until they suffice or the count is below 2. Then it calls
//! the texture creation with `{0, 0, memory = [tex+0x18], bytes, 0, 0}`. One `ret`, at
//! +0x3251ee, reached only through +0x3251e3 (`mov rax, rsi ; add rsp, 78h ; pop rbx ; pop rbp
//! ; pop rdi ; pop rsi ; ret`), with the texture in `rsi` from +0x325098 on.
//!
//! **+0x193de10, the texture creation** (`.pdata`: ..+0x193e3d9; `call`ed from +0x325141 (the
//! constructor above), +0x34bffc (in +0x34beb0) and +0x131a288 (in +0x131a270, which sends
//! buffers to +0x4ec54f0 instead)). `(texture, init)`, `init` may be null; of `init` it reads
//! `+0` (a linear source), `+0x10` (memory given), `+0x18` (its bytes) and the dword `+0x20`
//! (non-zero: `[tex+0x20] = init.memory` and another path). `[tex+0x44] & 0x10` is the
//! pre-tiled path (+0x193df59): the resource is made over `[tex+0x18]`, which is `init.memory`
//! there, with no copy (device slot 0x428 of `[+0x75df048]`, `rdx` the address). Every other
//! texture that gets a resource over memory passes +0x193e278..+0x193e2d4: `r15` is its memory
//! (given, or from the allocator +0x2474690, or from `XMemVirtualAlloc`), `rdx` at +0x193e2b0
//! the address handed to device slot 0x428 (`r15`, moved by `[+0x9e1dad0] - [+0x9e1dac0]` when
//! it lies in that range), `rsi` the texture. A texture with `[tex+0x44] & 8` goes to device
//! slot 0x3f8 and has no memory of the title's. One path (+0x193e01a) keeps a texture on the
//! CPU alone, `[tex+0x18] = r15` and no resource: only its entry line, and its swizzle line if
//! it has a source, tell of it.
//!
//! **+0x16f7100, the CPU swizzle** (`.pdata`: ..+0x16f724f). `(memory, source, description,
//! layout)`: it makes an XG texture computer of `layout` and copies every mip of every slice
//! from `source` into `memory` (the computer's method +0x40). **On this build it is reached
//! from the texture creation only**: the `call` at +0x193df4b and, through the jump at
//! +0x16f70f0, the `call` at +0x193e26f. +0x979c40 and +0x3441f0, which the reading named as
//! its callers, are functions of their own that call `XGCreateTextureComputer` (+0x5f3ff40)
//! themselves (at +0x979c75 and +0x344235; a fourth at +0x5121a5e); they are not hooked here.
//! So this probe hears of texels swizzled when a texture is made, not of a later rewrite.
//!
//! The description at `tex+0x38`, as the code above reads it: width (word +0: +0x16f7280
//! makes the row length of it), height (word +2: the row count), depth or array size (word
//! +4), dimension (byte +6; 3 is a volume), format (byte +7, compared with DXGI's block
//! compressed ranges 70..84 and 94..99), mip count (byte +0xa), flags (byte +0xc, that is
//! `tex+0x44`).
//!
//! # What is a guess
//!
//! - That `[tex+0x18]` at the constructor's return is where the texels are. It is the memory
//!   the constructor hands to the creation; for a texture that is not pre-tiled the creation's
//!   own line (`resource placed`) is the one to trust.
//! - What the base constructor does: it hands the addresses of `tex+0x18`, `+0x28` and `+0x30`
//!   to two functions not read here, pointer fix-ups by the look of it. So `[tex+0x18]` is not
//!   logged at the constructor's entry, and the mip count logged there is the one the object
//!   came with.
//! - What the dimension byte's values other than 3 mean, and `usage` (`[tex+0xe]`) and `flags`
//!   (`[tex+0x10]`), which are logged raw.
//! - That no code reaches the middle of a hooked window through a table or a computed jump.
//!   Checked: no `call`, `jmp` or `jcc` with a 32-bit displacement anywhere in `.text` lands
//!   inside one, the short jumps of the three functions do not, and no relocation lies in one.
//! - That these are all the ways a texture is made (the creation's three callers are all the
//!   direct ones; a pointer to it was not searched for).
//!
//! # How it is hooked
//!
//! Five sites, each a patch set of its own, refused alone where its bytes differ. At each,
//! whole instructions (6 to 8 bytes, none of them relative to its place) become a `jmp` into
//! a code room after the image; the code there writes one record, runs the instructions it
//! displaced and jumps back. It calls nothing, keeps `rflags` and every register (`pushfq`,
//! four `push`, their `pop`, `popfq`), and writes the title's stack only below `rsp` (the
//! title is Win64 code: nothing lives there). No host code runs on a title thread. The loader
//! changes no instruction of the image before the patches (it gives each thread a real `gs`
//! base and leaves the TLS loads as they are), and no window holds such a load.
//!
//! The mip count at the constructor's return is read inside the constructor, at +0x3251e3:
//! every return passes there with the texture still in `rsi`, so nothing is wrapped, the
//! return address the callers pushed stays where it is, and the two instructions displaced
//! (`mov rax, rsi ; add rsp, 78h`) are run again in the room. The other way, a call of the
//! original from a stub at each call site, would put a return address of ours on the title's
//! stack. The count at entry is a record of its own at +0x325090; the reader pairs the two by
//! the texture's address (a texture is constructed by one thread at a time).
//!
//! A record is 16 words in a ring of [`SLOTS`] in a data room; its slot is claimed with `lock
//! xadd` on the ring's first word, so any number of title threads may write, and its first
//! word (the slot's number plus one, with the site's kind) is written last. [`Reader`] drains
//! the ring from a host thread ([`start`]) every 50 ms into one log line per record and a
//! summary line every 10 s; a writer that laps it costs records, which the summary counts.
//!
//! The lines name a texture's memory `address=0x…`, as the renderer's texture audit does
//! (`texture audit: …`, "a texture picked by index changed after its upload…", "textures
//! picked by index: a slot that waits", "a large texture's view was made in a host slot"), and
//! `at=` is the time of the call (Unix seconds), since a line is written up to 50 ms after it.
//! `scripts/session-2026-11-29/texprobe-join.py` joins the two.

use super::jump;
use nativ64::image_patch::{Patch, PatchSet, Patcher, Room};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Records the ring holds (a power of two).
pub const SLOTS: u64 = 8192;
/// A record's bytes: 16 words.
pub const RECORD: usize = 128;
/// Where the records start in the data room (its first word is the number of slots claimed).
pub const RECORDS_AT: usize = 0x1000;
/// The data room.
pub const RING_BYTES: usize = RECORDS_AT + SLOTS as usize * RECORD;
/// Room for the five stubs, 16-byte aligned each.
const CODE_ROOM: usize = 4096;

/// What a site records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Kind {
    /// +0x325090, its first instructions: the texture in `rcx`.
    CtorIn = 1,
    /// +0x3251e3, before the constructor's only `ret`: the texture in `rsi`.
    CtorOut = 2,
    /// +0x193de10, its first instructions: the texture in `rcx`, `init` in `rdx`.
    CreateIn = 3,
    /// +0x193e2b0: the texture in `rsi`, its memory in `r15`, the address for the device in `rdx`.
    CreatePlaced = 4,
    /// +0x16f7100, its first instructions: `(rcx, rdx, r8, r9)`.
    Swizzle = 5,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::CtorIn, Kind::CtorOut, Kind::CreateIn, Kind::CreatePlaced, Kind::Swizzle];

    fn of(n: u64) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| *k as u64 == n)
    }
}

/// A place to hook: the window checked (its offset in the image and its bytes), and the whole
/// instructions in it that become the jump (`at`, `len`).
pub struct Site {
    pub kind: Kind,
    pub name: &'static str,
    pub window: u32,
    pub at: usize,
    pub len: usize,
    pub bytes: &'static [u8],
}

pub const SITES: [Site; 5] = [
    // push rsi ; push rdi ; push rbp ; push rbx ; sub rsp, 78h | mov rsi, rcx ; call +0x4ec5580
    Site {
        kind: Kind::CtorIn,
        name: "texture probe: the streamed texture constructor's entry (NATIV64_PROBE_TEXTURES)",
        window: 0x32_5090,
        at: 0,
        len: 8,
        bytes: &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x78, 0x48, 0x89, 0xce, 0xe8, 0xe0, 0x04, 0xba, 0x04],
    },
    // mov rax, rsi ; add rsp, 78h | pop rbx ; pop rbp ; pop rdi ; pop rsi ; ret
    Site {
        kind: Kind::CtorOut,
        name: "texture probe: the streamed texture constructor's return (NATIV64_PROBE_TEXTURES)",
        window: 0x32_51e3,
        at: 0,
        len: 7,
        bytes: &[0x48, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x78, 0x5b, 0x5d, 0x5f, 0x5e, 0xc3],
    },
    // push r15 ; push r14 ; push r12 | push rsi ; push rdi ; push rbp ; push rbx ; sub rsp, 0E0h ;
    // movzx ebp, word [rcx+0Eh]
    Site {
        kind: Kind::CreateIn,
        name: "texture probe: the texture creation's entry (NATIV64_PROBE_TEXTURES)",
        window: 0x193_de10,
        at: 0,
        len: 6,
        bytes: &[
            0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xe0, 0x00, 0x00, 0x00, 0x0f, 0xb7, 0x69,
            0x0e,
        ],
    },
    // mov rdx, r15 | mov r10, [rcx] ; mov [rsp+30h], rax | lea rax, [rip+..]
    Site {
        kind: Kind::CreatePlaced,
        name: "texture probe: the texture creation, where it places a resource (NATIV64_PROBE_TEXTURES)",
        window: 0x193_e2ad,
        at: 3,
        len: 8,
        bytes: &[0x4c, 0x89, 0xfa, 0x4c, 0x8b, 0x11, 0x48, 0x89, 0x44, 0x24, 0x30, 0x48, 0x8d, 0x05, 0xd1, 0xc3, 0xab, 0x04],
    },
    // push r15 ; push r14 ; push r13 | push r12 ; push rsi ; push rdi ; push rbp ; push rbx ;
    // sub rsp, 88h ; vmovups ymm0, [r9]
    Site {
        kind: Kind::Swizzle,
        name: "texture probe: the CPU swizzle's entry (NATIV64_PROBE_TEXTURES)",
        window: 0x16f_7100,
        at: 0,
        len: 6,
        bytes: &[
            0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00, 0xc4,
            0xc1, 0x7c, 0x10, 0x01,
        ],
    },
];

// A record's words.
const W_SEQ: usize = 0;
const W_TSC: usize = 1;
/// The return address of the function the site is in.
const W_RET: usize = 2;
const W_TEX: usize = 3;
/// The texture's words copied: `[tex+8]`, `+0x10`, `+0x18`, `+0x20`, `+0x38`, `+0x40`.
const TEX_WORDS: [(i32, usize); 6] = [(0x08, 4), (0x10, 5), (0x18, 6), (0x20, 7), (0x38, W_DESC), (0x40, W_DESC + 1)];
const W_MEMORY: usize = 6;
const W_DESC: usize = 8;
/// The site's own words (see [`stub`]).
const W_A: usize = 10;

// Registers, as the instruction encoding numbers them.
const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RSP: u8 = 4;
const RSI: u8 = 6;
const RDI: u8 = 7;
const R8: u8 = 8;
const R9: u8 = 9;
const R15: u8 = 15;

/// The few instructions the stubs are made of.
#[derive(Default)]
struct Asm(Vec<u8>);

impl Asm {
    fn raw(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    /// The ModRM (and SIB) bytes of `[base + disp]` with `reg`; always with a displacement, so
    /// that `rbp` and `r13` need no case of their own.
    fn mem(&mut self, reg: u8, base: u8, disp: i32) {
        let short = i8::try_from(disp).ok();
        self.0.push(if short.is_some() { 0x40 } else { 0x80 } | (reg & 7) << 3 | (base & 7));
        if base & 7 == 4 {
            self.0.push(0x24);
        }
        match short {
            Some(d) => self.0.push(d as u8),
            None => self.raw(&disp.to_le_bytes()),
        }
    }

    fn rex(&mut self, wide: bool, reg: u8, base: u8) {
        let rex = 0x40 | u8::from(wide) << 3 | (reg >> 3) << 2 | (base >> 3);
        if rex != 0x40 {
            self.0.push(rex);
        }
    }

    /// `mov dst, [base + disp]`
    fn load(&mut self, dst: u8, base: u8, disp: i32) {
        self.rex(true, dst, base);
        self.0.push(0x8b);
        self.mem(dst, base, disp);
    }

    /// `mov dst (its low 32 bits, the rest zero), dword [base + disp]`
    fn load32(&mut self, dst: u8, base: u8, disp: i32) {
        self.rex(false, dst, base);
        self.0.push(0x8b);
        self.mem(dst, base, disp);
    }

    /// `movzx dst, byte or word [base + disp]`
    fn load_zx(&mut self, dst: u8, base: u8, disp: i32, bytes: u8) {
        self.rex(false, dst, base);
        self.raw(&[0x0f, if bytes == 1 { 0xb6 } else { 0xb7 }]);
        self.mem(dst, base, disp);
    }

    /// `mov [base + disp], src`
    fn store(&mut self, base: u8, disp: i32, src: u8) {
        self.rex(true, src, base);
        self.0.push(0x89);
        self.mem(src, base, disp);
    }

    /// `mov dst, src`
    fn mov(&mut self, dst: u8, src: u8) {
        self.rex(true, src, dst);
        self.raw(&[0x89, 0xc0 | (src & 7) << 3 | (dst & 7)]);
    }

    /// `mov dst, value` (64 bits)
    fn imm64(&mut self, dst: u8, value: u64) {
        self.raw(&[0x48 | dst >> 3, 0xb8 | (dst & 7)]);
        self.raw(&value.to_le_bytes());
    }
}

fn word(k: usize) -> i32 {
    (k * 8) as i32
}

// The stub's own stack, after `pushfq ; push rax ; push rcx ; push rdx ; push rdi`.
const S_RDX: i32 = 0x08;
const S_RCX: i32 = 0x10;
/// The title's `[rsp]` at the site.
const S_TOP: i32 = 0x28;

/// The texture in `rcx`: its address and [`TEX_WORDS`] into the record (`rdx` is used).
fn texture(a: &mut Asm) {
    a.store(RDI, word(W_TEX), RCX);
    for (offset, k) in TEX_WORDS {
        a.load(RDX, RCX, offset);
        a.store(RDI, word(k), RDX);
    }
}

/// The code at `to` for `site`, whose replaced instructions are at `at` (both absolute): one
/// record into the ring at `ring`, the instructions displaced, back to `at + site.len`.
///
/// What a record holds besides its number, the time stamp counter, the return address and (not
/// the swizzle) the texture's words: [`Kind::CreateIn`] `init`, `init.source`, `init.memory`,
/// `init.bytes`, `init`'s dword +0x20 (zeros for no `init`); [`Kind::CreatePlaced`] the memory
/// (`r15`) and the address for the device (`rdx`); [`Kind::Swizzle`] memory, source, the
/// description's address, the layout's, and of the description its first 8 bytes and bytes 8
/// to 10 (what the function reads of it).
pub fn stub(site: &Site, at: u64, to: u64, ring: u64) -> Option<Vec<u8>> {
    let mut a = Asm::default();
    a.raw(&[0x9c, 0x50, 0x51, 0x52, 0x57]); // pushfq ; push rax ; push rcx ; push rdx ; push rdi
    a.raw(&[0x0f, 0x31]); // rdtsc
    a.raw(&[0x48, 0xc1, 0xe2, 0x20, 0x48, 0x09, 0xc2]); // shl rdx, 32 ; or rdx, rax
    a.raw(&[0xb8, 1, 0, 0, 0]); // mov eax, 1
    a.imm64(RCX, ring);
    a.raw(&[0xf0, 0x48, 0x0f, 0xc1, 0x01]); // lock xadd [rcx], rax: the slot claimed
    a.raw(&[0x48, 0x89, 0xc7]); // mov rdi, rax
    a.raw(&[0x81, 0xe7]); // and edi, SLOTS - 1
    a.raw(&((SLOTS - 1) as u32).to_le_bytes());
    a.raw(&[0x48, 0xc1, 0xe7, 0x07]); // shl rdi, 7: RECORD bytes each
    a.raw(&[0x48, 0x8d, 0xbc, 0x39]); // lea rdi, [rcx + rdi + RECORDS_AT]
    a.raw(&(RECORDS_AT as u32).to_le_bytes());
    a.store(RDI, word(W_TSC), RDX);
    a.raw(&[0x48, 0xff, 0xc0]); // inc rax
    a.imm64(RDX, (site.kind as u64) << 56);
    a.raw(&[0x48, 0x09, 0xd0]); // or rax, rdx: the record's first word, written last
    match site.kind {
        Kind::CtorIn => {
            a.load(RCX, RSP, S_RCX);
            texture(&mut a);
            a.load(RDX, RSP, S_TOP);
            a.store(RDI, word(W_RET), RDX);
        }
        Kind::CtorOut => {
            a.mov(RCX, RSI);
            texture(&mut a);
            // above the frame (78h) and the four registers the prologue pushed
            a.load(RDX, RSP, S_TOP + 0x78 + 0x20);
            a.store(RDI, word(W_RET), RDX);
        }
        Kind::CreateIn => {
            a.load(RCX, RSP, S_RCX);
            texture(&mut a);
            a.load(RDX, RSP, S_TOP);
            a.store(RDI, word(W_RET), RDX);
            a.load(RCX, RSP, S_RDX); // init
            a.store(RDI, word(W_A), RCX);
            a.raw(&[0x31, 0xd2]); // xor edx, edx
            for k in 1..5 {
                a.store(RDI, word(W_A + k), RDX);
            }
            let mut given = Asm::default();
            given.load(RDX, RCX, 0);
            given.store(RDI, word(W_A + 1), RDX);
            given.load(RDX, RCX, 0x10);
            given.store(RDI, word(W_A + 2), RDX);
            given.load(RDX, RCX, 0x18);
            given.store(RDI, word(W_A + 3), RDX);
            given.load32(RDX, RCX, 0x20);
            given.store(RDI, word(W_A + 4), RDX);
            a.raw(&[0x48, 0x85, 0xc9]); // test rcx, rcx
            a.raw(&[0x74, u8::try_from(given.0.len()).ok()?]); // jz past the reads of init
            a.raw(&given.0);
        }
        Kind::CreatePlaced => {
            a.mov(RCX, RSI);
            texture(&mut a);
            // above the frame (0E0h) and the seven registers the prologue pushed
            a.load(RDX, RSP, S_TOP + 0xe0 + 0x38);
            a.store(RDI, word(W_RET), RDX);
            a.store(RDI, word(W_A), R15);
            a.load(RDX, RSP, S_RDX);
            a.store(RDI, word(W_A + 1), RDX);
        }
        Kind::Swizzle => {
            a.load(RDX, RSP, S_TOP);
            a.store(RDI, word(W_RET), RDX);
            a.load(RCX, RSP, S_RCX);
            a.store(RDI, word(W_A), RCX);
            a.load(RCX, RSP, S_RDX);
            a.store(RDI, word(W_A + 1), RCX);
            a.store(RDI, word(W_A + 2), R8);
            a.store(RDI, word(W_A + 3), R9);
            // The description: only the bytes the function itself reads (0 to 7, 8 to 10).
            a.load(RDX, R8, 0);
            a.store(RDI, word(W_DESC), RDX);
            a.load_zx(RCX, R8, 8, 2);
            a.load_zx(RDX, R8, 0xa, 1);
            a.raw(&[0xc1, 0xe2, 0x10, 0x09, 0xd1]); // shl edx, 16 ; or ecx, edx
            a.store(RDI, word(W_DESC + 1), RCX);
        }
    }
    a.store(RDI, word(W_SEQ), RAX);
    a.raw(&[0x5f, 0x5a, 0x59, 0x58, 0x9d]); // pop rdi ; pop rdx ; pop rcx ; pop rax ; popfq
    a.raw(&site.bytes[site.at..site.at + site.len]);
    let end = to + a.0.len() as u64;
    a.raw(&jump(end, at + site.len as u64)?);
    Some(a.0)
}

/// A site's patch and the code it jumps to.
pub struct Hook {
    pub kind: Kind,
    pub set: PatchSet,
    pub to: u64,
    pub code: Vec<u8>,
}

/// The five hooks for an image at `base`, its code room at `room` and its ring at `ring`.
pub fn hooks(base: u64, room: u64, ring: u64) -> Vec<Hook> {
    let mut out = Vec::new();
    let mut used = 0u64;
    for site in &SITES {
        let at = base + u64::from(site.window) + site.at as u64;
        let to = room + used;
        let Some(code) = stub(site, at, to, ring) else { continue };
        let Some(jmp) = jump(at, to) else { continue };
        used += (code.len() as u64).next_multiple_of(16);
        let mut write = vec![0x90; site.len];
        write[..5].copy_from_slice(&jmp);
        out.push(Hook {
            kind: site.kind,
            set: PatchSet {
                name: site.name.into(),
                patches: vec![Patch { name: "its instructions".into(), rva: site.window, expect: site.bytes.to_vec(), offset: site.at, write }],
            },
            to,
            code,
        });
    }
    debug_assert!(used <= CODE_ROOM as u64);
    out
}

/// Hooks the sites whose bytes are the title's. The reader of the ring, if any site was hooked
/// (the caller drains it, or hands it to [`start`]).
pub fn apply(patcher: &mut Patcher) -> Option<Reader> {
    let base = patcher.base();
    let ring = patcher.room("texture probe records", RING_BYTES, Room::Data)?;
    let room = patcher.room("texture probe code", CODE_ROOM, Room::Code)?;
    let mut hooked = Vec::new();
    for h in hooks(base, room, ring) {
        // The code first: a set that is refused leaves it unreached.
        if patcher.fill(h.to, &h.code) && patcher.apply(&h.set).is_ok() {
            hooked.push(h.kind);
        }
    }
    eprintln!(
        "nativ64-victory: texture probe (NATIV64_PROBE_TEXTURES=1): {} of {} sites hooked, log only; lines \"nativ64-victory: texture probe: ...\" follow in the run's log",
        hooked.len(),
        SITES.len()
    );
    (!hooked.is_empty()).then(|| Reader::new(ring, base, patcher.size() as u64, hooked))
}

/// How often the ring is drained, and how often the summary line is written.
const DRAIN_EVERY: Duration = Duration::from_millis(50);
const SUMMARY_EVERY: Duration = Duration::from_secs(10);

/// Drains `reader` into the log for as long as the process lives.
///
/// The thread is a plain host thread, not one of `process::spawn_guest`: it reads our own data
/// room and writes log lines, and never calls or returns into title code. The room lives as
/// long as the image, which the runner keeps until the process ends.
pub fn start(mut reader: Reader) {
    let spawned = std::thread::Builder::new().name("nativ64-texprobe".into()).spawn(move || {
        let clock = Clock::new();
        let mut last = Instant::now();
        loop {
            std::thread::sleep(DRAIN_EVERY);
            let mut when = clock.reading();
            for line in reader.drain(&mut when) {
                tracing::info!("nativ64-victory: {line}");
            }
            if last.elapsed() >= SUMMARY_EVERY {
                last = Instant::now();
                tracing::info!("nativ64-victory: {}", reader.summary());
            }
        }
    });
    if let Err(e) = spawned {
        eprintln!("nativ64-victory: texture probe: no thread to read its records ({e}): nothing will be logged");
    }
}

fn tsc() -> u64 {
    // SAFETY: `rdtsc` reads a counter.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// The time stamp counter against the wall clock, to give a record the time of its call.
struct Clock {
    tsc: u64,
    us: u64,
}

impl Clock {
    fn new() -> Clock {
        Clock { tsc: tsc(), us: Clock::unix_us() }
    }

    fn unix_us() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
    }

    /// A record's counter to Unix microseconds, measured back from now at the rate seen since
    /// the reader started.
    fn reading(&self) -> impl FnMut(u64) -> u64 {
        let (now, us) = (tsc(), Clock::unix_us());
        let rate = us.saturating_sub(self.us) as f64 / now.saturating_sub(self.tsc).max(1) as f64;
        move |at| us.saturating_sub((now.saturating_sub(at) as f64 * rate) as u64)
    }
}

/// A texture's description as the title keeps it at `tex+0x38` (two words of a record).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Desc {
    pub width: u16,
    pub height: u16,
    pub depth: u16,
    pub dimension: u8,
    pub format: u8,
    pub levels: u8,
    /// `tex+0x44`: bit 4 pre-tiled.
    pub flags: u8,
}

impl Desc {
    fn of(a: u64, b: u64) -> Desc {
        Desc {
            width: a as u16,
            height: (a >> 16) as u16,
            depth: (a >> 32) as u16,
            dimension: (a >> 48) as u8,
            format: (a >> 56) as u8,
            levels: (b >> 16) as u8,
            flags: (b >> 32) as u8,
        }
    }
}

impl std::fmt::Display for Desc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "width={} height={} depth={} dimension={} format={} levels={}",
            self.width, self.height, self.depth, self.dimension, self.format, self.levels
        )
    }
}

/// Drains for which the record at the tail may stay unfinished (a thread stopped between its
/// claim and its last store) before it is given up as lost: 2 s.
const PATIENCE: u32 = 40;
/// Constructor entries kept for their return.
const ENTERED: usize = 4096;

/// The reader of the ring: one consumer, any thread.
pub struct Reader {
    ring: u64,
    base: u64,
    size: u64,
    hooked: Vec<Kind>,
    tail: u64,
    stuck: u32,
    /// The texture's mip count at its constructor's entry, by its address.
    entered: HashMap<u64, u8>,
    /// Records read, by kind and return address.
    calls: BTreeMap<(Kind, u64), u64>,
    /// Constructor returns with fewer levels than at entry, and the levels fewer in all.
    lowered: [u64; 2],
    /// Constructor returns whose entry was not read.
    unpaired: u64,
    lost: u64,
}

impl Reader {
    /// The ring at `ring` ([`RING_BYTES`] bytes that outlive the reader) of an image of `size`
    /// bytes at `base` with the sites `hooked`.
    pub fn new(ring: u64, base: u64, size: u64, hooked: Vec<Kind>) -> Reader {
        Reader {
            ring,
            base,
            size,
            hooked,
            tail: 0,
            stuck: 0,
            entered: HashMap::new(),
            calls: BTreeMap::new(),
            lowered: [0; 2],
            unpaired: 0,
            lost: 0,
        }
    }

    pub fn hooked(&self) -> &[Kind] {
        &self.hooked
    }

    /// Records lost so far (the writers lapped the reader, or a record was never finished).
    pub fn lost(&self) -> u64 {
        self.lost
    }

    fn head(&self) -> u64 {
        // SAFETY: the room's first word, which the stubs change with `lock xadd` only.
        unsafe { AtomicU64::from_ptr(self.ring as *mut u64) }.load(Ordering::Acquire)
    }

    fn record(&self, n: u64) -> [u64; RECORD / 8] {
        let at = (self.ring as usize + RECORDS_AT + (n & (SLOTS - 1)) as usize * RECORD) as *const u64;
        // SAFETY: inside the room; title threads may be writing it, which the caller checks for.
        std::array::from_fn(|k| unsafe { at.add(k).read_volatile() })
    }

    /// The lines of the records written since the last call, oldest first. `when` turns a
    /// record's time stamp counter into Unix microseconds.
    pub fn drain(&mut self, when: &mut dyn FnMut(u64) -> u64) -> Vec<String> {
        let mut lines = Vec::new();
        let head = self.head();
        if head - self.tail > SLOTS {
            self.lost += head - self.tail - SLOTS;
            self.tail = head - SLOTS;
            self.stuck = 0;
        }
        while self.tail < head {
            let r = self.record(self.tail);
            let seq = r[W_SEQ] & ((1 << 56) - 1);
            if seq != self.tail + 1 {
                // An older number: its writer has claimed the slot and not finished. A newer
                // one: a writer came round to it since `head` was read.
                if seq > self.tail + 1 {
                    self.lost += 1;
                    self.tail += 1;
                    continue;
                }
                self.stuck += 1;
                if self.stuck < PATIENCE {
                    break;
                }
                self.lost += 1;
                self.tail += 1;
                self.stuck = 0;
                continue;
            }
            self.stuck = 0;
            // A slot is claimed before it is written: with none claimed a round later, the
            // copy above is whole.
            if self.head() - self.tail > SLOTS {
                self.lost += 1;
                self.tail += 1;
                continue;
            }
            self.tail += 1;
            if let Some(kind) = Kind::of(r[W_SEQ] >> 56) {
                let us = when(r[W_TSC]);
                lines.push(self.line(kind, &r, us));
            }
        }
        lines
    }

    /// An address of the image as `image+0x…`.
    fn place(&self, address: u64) -> String {
        match address.checked_sub(self.base) {
            Some(offset) if offset < self.size => format!("image+{offset:#x}"),
            _ => format!("{address:#x}"),
        }
    }

    fn line(&mut self, kind: Kind, r: &[u64; RECORD / 8], us: u64) -> String {
        *self.calls.entry((kind, r[W_RET])).or_default() += 1;
        let head = format!("seq={} at={}.{:06} site={}", r[W_SEQ] & ((1 << 56) - 1), us / 1_000_000, us % 1_000_000, self.place(r[W_RET]));
        let desc = Desc::of(r[W_DESC], r[W_DESC + 1]);
        let texture = r[W_TEX];
        // what the texture holds of its memory: `[tex+8]` units of `[tex+0xc] & 0xfff` bytes
        let loaded = (r[4] & 0xffff_ffff) * (r[4] >> 32 & 0xfff);
        let (usage, flags) = (r[4] >> 48, r[5] & 0xffff);
        let pretiled = u8::from(desc.flags & 0x10 != 0);
        match kind {
            Kind::CtorIn => {
                if self.entered.len() >= ENTERED {
                    self.unpaired += self.entered.len() as u64;
                    self.entered.clear();
                }
                self.entered.insert(texture, desc.levels);
                format!(
                    "texture probe: streamed texture constructor entered (image+0x325090): {head} texture={texture:#x} {desc} pretiled={pretiled} loaded_bytes={loaded}"
                )
            }
            Kind::CtorOut => {
                let before = self.entered.remove(&texture);
                let levels_in = match before {
                    Some(n) => {
                        if n > desc.levels {
                            self.lowered[0] += 1;
                            self.lowered[1] += u64::from(n - desc.levels);
                        }
                        format!("levels_in={n} lowered={}", i32::from(n) - i32::from(desc.levels))
                    }
                    None => {
                        self.unpaired += 1;
                        "levels_in=? lowered=?".into()
                    }
                };
                format!(
                    "texture probe: streamed texture made (image+0x325090, at its return): {head} texture={texture:#x} address={:#x} bytes={loaded} {desc} {levels_in} pretiled={pretiled} resource={:#x}",
                    r[W_MEMORY], r[7]
                )
            }
            Kind::CreateIn => {
                let init = if r[W_A] == 0 {
                    "init=none".to_string()
                } else {
                    format!("given={:#x} given_bytes={} source={:#x} adopt={}", r[W_A + 2], r[W_A + 3], r[W_A + 1], r[W_A + 4] & 0xffff_ffff)
                };
                format!(
                    "texture probe: texture creation called (image+0x193de10): {head} texture={texture:#x} {init} {desc} pretiled={pretiled} usage={usage:#x} flags={flags:#x}"
                )
            }
            Kind::CreatePlaced => format!(
                "texture probe: texture creation places a resource (image+0x193e2b0): {head} texture={texture:#x} address={:#x} cpu={:#x} {desc} pretiled={pretiled} usage={usage:#x} flags={flags:#x}",
                r[W_A + 1],
                r[W_A]
            ),
            Kind::Swizzle => format!(
                "texture probe: texels swizzled on the CPU (image+0x16f7100): {head} address={:#x} source={:#x} description={:#x} layout={:#x} {desc}",
                r[W_A],
                r[W_A + 1],
                r[W_A + 2],
                r[W_A + 3]
            ),
        }
    }

    /// The line every 10 s: calls per site since the start, and what was lost.
    pub fn summary(&self) -> String {
        let of = |kind: Kind| -> (u64, String) {
            let sites: Vec<String> = self.calls.iter().filter(|((k, _), _)| *k == kind).map(|((_, ret), n)| format!("{} {n}", self.place(*ret))).collect();
            let total = self.calls.iter().filter(|((k, _), _)| *k == kind).map(|(_, n)| n).sum();
            (total, if sites.is_empty() { "-".into() } else { sites.join(", ") })
        };
        let [ctor_in, ctor_out, create, placed, swizzle] = Kind::ALL.map(of);
        let not: Vec<&str> = SITES.iter().filter(|s| !self.hooked.contains(&s.kind)).map(|s| s.name).collect();
        format!(
            "texture probe (NATIV64_PROBE_TEXTURES=1), since the start: streamed texture constructor entered {} (from {}), returned {} \
             ({} with fewer levels than at entry, {} levels fewer in all, {} without their entry); texture creation called {} (from {}); \
             resources placed over memory {}; CPU swizzles {} (from {}); {} records lost (the ring of {SLOTS} wrapped); sites not hooked: {}",
            ctor_in.0,
            ctor_in.1,
            ctor_out.0,
            self.lowered[0],
            self.lowered[1],
            self.unpaired,
            create.0,
            create.1,
            placed.0,
            swizzle.0,
            swizzle.1,
            self.lost,
            if not.is_empty() { "none".into() } else { not.join("; ") },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_instructions_are_encoded_as_meant() {
        let enc = |f: &dyn Fn(&mut Asm)| {
            let mut a = Asm::default();
            f(&mut a);
            a.0
        };
        assert_eq!(enc(&|a| a.load(RCX, RSP, 0x10)), [0x48, 0x8b, 0x4c, 0x24, 0x10]); // mov rcx, [rsp+10h]
        assert_eq!(enc(&|a| a.load(RDX, RSP, 0x140)), [0x48, 0x8b, 0x94, 0x24, 0x40, 0x01, 0, 0]); // mov rdx, [rsp+140h]
        assert_eq!(enc(&|a| a.load(RDX, RCX, 0x38)), [0x48, 0x8b, 0x51, 0x38]); // mov rdx, [rcx+38h]
        assert_eq!(enc(&|a| a.load(RDX, RCX, 0)), [0x48, 0x8b, 0x51, 0x00]); // mov rdx, [rcx+0]
        assert_eq!(enc(&|a| a.load(RDX, R8, 0)), [0x49, 0x8b, 0x50, 0x00]); // mov rdx, [r8+0]
        assert_eq!(enc(&|a| a.load32(RDX, RCX, 0x20)), [0x8b, 0x51, 0x20]); // mov edx, [rcx+20h]
        assert_eq!(enc(&|a| a.load_zx(RCX, R8, 8, 2)), [0x41, 0x0f, 0xb7, 0x48, 0x08]); // movzx ecx, word [r8+8]
        assert_eq!(enc(&|a| a.load_zx(RDX, R8, 0xa, 1)), [0x41, 0x0f, 0xb6, 0x50, 0x0a]); // movzx edx, byte [r8+0Ah]
        assert_eq!(enc(&|a| a.store(RDI, 0x18, RCX)), [0x48, 0x89, 0x4f, 0x18]); // mov [rdi+18h], rcx
        assert_eq!(enc(&|a| a.store(RDI, 0x50, R15)), [0x4c, 0x89, 0x7f, 0x50]); // mov [rdi+50h], r15
        assert_eq!(enc(&|a| a.store(RDI, 0x60, R8)), [0x4c, 0x89, 0x47, 0x60]); // mov [rdi+60h], r8
        assert_eq!(enc(&|a| a.store(RDI, 0x68, R9)), [0x4c, 0x89, 0x4f, 0x68]); // mov [rdi+68h], r9
        assert_eq!(enc(&|a| a.mov(RCX, RSI)), [0x48, 0x89, 0xf1]); // mov rcx, rsi
        assert_eq!(enc(&|a| a.imm64(RCX, 0x1122_3344_5566_7788)), [0x48, 0xb9, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]);
        assert_eq!(enc(&|a| a.imm64(RDX, 5 << 56)), [0x48, 0xba, 0, 0, 0, 0, 0, 0, 0, 5]);
    }

    #[test]
    fn every_window_replaces_whole_instructions_it_can_run_elsewhere() {
        // The instructions displaced, by their bytes: none has a displacement from its own
        // place, and the patch is 5 bytes of jump and no-ops for the rest.
        let displaced: [&[u8]; 5] = [
            &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x78],   // push rsi ; push rdi ; push rbp ; push rbx ; sub rsp, 78h
            &[0x48, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x78],         // mov rax, rsi ; add rsp, 78h
            &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54],               // push r15 ; push r14 ; push r12
            &[0x4c, 0x8b, 0x11, 0x48, 0x89, 0x44, 0x24, 0x30],   // mov r10, [rcx] ; mov [rsp+30h], rax
            &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],               // push r15 ; push r14 ; push r13
        ];
        let (base, room) = (0x1_4000_0000u64, 0x1_4b10_0000u64);
        let hooks = hooks(base, room, 0x7777_0000);
        assert_eq!(hooks.len(), 5);
        for ((site, h), displaced) in SITES.iter().zip(&hooks).zip(displaced) {
            assert_eq!(&site.bytes[site.at..site.at + site.len], displaced, "{}", site.name);
            assert_eq!(h.kind, site.kind);
            let p = &h.set.patches[0];
            assert_eq!((p.rva, p.offset, p.write.len()), (site.window, site.at, site.len));
            assert!(p.write[5..].iter().all(|&b| b == 0x90));
            // the jump reaches its code, the code ends with the jump back past the window's part
            let at = base + u64::from(site.window) + site.at as u64;
            let rel = i32::from_le_bytes(p.write[1..5].try_into().unwrap());
            assert_eq!((at + 5).wrapping_add_signed(i64::from(rel)), h.to);
            assert!(h.to >= room && h.to + h.code.len() as u64 <= room + CODE_ROOM as u64 && h.to % 16 == 0);
            let n = h.code.len();
            assert_eq!(h.code[n - 5], 0xe9);
            let back = i32::from_le_bytes(h.code[n - 4..].try_into().unwrap());
            assert_eq!((h.to + n as u64).wrapping_add_signed(i64::from(back)), at + site.len as u64);
            assert_eq!(&h.code[n - 5 - site.len..n - 5], displaced);
        }
        // the sets are one per site, each under its own name
        let names: std::collections::BTreeSet<&str> = hooks.iter().map(|h| h.set.name.as_str()).collect();
        assert_eq!(names.len(), 5);
    }

    /// Fresh memory of the test's, readable, writable and executable.
    fn rwx(len: usize) -> *mut u8 {
        let p = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
        };
        assert_ne!(p, libc::MAP_FAILED);
        p.cast()
    }

    /// What a run of a site's instructions leaves: the 16 registers (`rsp` as its distance from
    /// where it was), the flags, and 16 words of the stack, from 4 below where `rsp` was.
    #[derive(Debug, PartialEq, Eq)]
    struct Left {
        registers: [u64; 16],
        flags: u64,
        stack: [u64; 16],
    }

    const PAGE: usize = 0x2_0000;
    const CELLS: usize = 0x4000;
    const STUBS: usize = 0x8000;
    /// The word the harness fills the stack with from `rsp` up, plus its index.
    const FILL: u64 = 0x5ac0_0000_0000_0000;

    /// Runs `site`'s displaced instructions in a page of the test's with every register and
    /// the flags as given (`registers[4]`, `rsp`, is the harness's own), as the title has them
    /// (`ring` none) or replaced by the jump to the stub that writes into `ring`.
    fn run(site: &Site, ring: Option<u64>, registers: &[u64; 16], flags: u64) -> Left {
        let page = rwx(PAGE) as u64;
        let cell = |k: usize| page + (CELLS + 8 * k) as u64;
        // cells: 0 the harness's rsp, 1 the registers given, 2.. what is left
        const OUT: usize = 2;
        let mut c: Vec<u8> = Vec::new();
        // mov [rip+..], reg / mov reg, [rip+..]
        let rip = |c: &mut Vec<u8>, load: bool, reg: u8, to: u64| {
            c.extend([0x48 | (reg >> 3) << 2, if load { 0x8b } else { 0x89 }, 0x05 | (reg & 7) << 3]);
            let rel = to as i64 - (page + c.len() as u64 + 4) as i64;
            c.extend(i32::try_from(rel).unwrap().to_le_bytes());
        };
        c.extend([0x53, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57]); // the Win64 callee-saved
        rip(&mut c, false, RSP, cell(0));
        rip(&mut c, false, RCX, cell(1));
        c.extend([0x48, 0x81, 0xec, 0x00, 0x04, 0x00, 0x00]); // sub rsp, 400h
        // the stack from rsp up: FILL + index, 64 words
        c.extend([0x48, 0x89, 0xe7]); // mov rdi, rsp
        c.extend([0x48, 0xb8]);
        c.extend(FILL.to_le_bytes()); // mov rax, FILL
        c.extend([0xb9, 0x40, 0, 0, 0]); // mov ecx, 64
        let again = c.len();
        c.extend([0x48, 0x89, 0x07, 0x48, 0xff, 0xc0, 0x48, 0x83, 0xc7, 0x08, 0xff, 0xc9]); // mov [rdi], rax ; inc rax ; add rdi, 8 ; dec ecx
        c.extend([0x75, (again as i64 - (c.len() as i64 + 2)) as u8]); // jnz again
        rip(&mut c, true, RAX, cell(1));
        c.extend([0xff, 0xb0, 0x80, 0, 0, 0, 0x9d]); // push qword [rax+80h] ; popfq
        for reg in (1..16u8).filter(|&r| r != RSP) {
            let mut a = Asm::default();
            a.load(reg, RAX, i32::from(reg) * 8);
            c.extend(a.0);
        }
        c.extend([0x48, 0x8b, 0x40, 0x00]); // mov rax, [rax]
        let at = page + c.len() as u64;
        let displaced = &site.bytes[site.at..site.at + site.len];
        match ring {
            None => c.extend(displaced),
            Some(ring) => {
                let to = page + STUBS as u64;
                let code = stub(site, at, to, ring).unwrap();
                unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), to as *mut u8, code.len()) };
                let mut write = vec![0x90u8; site.len];
                write[..5].copy_from_slice(&jump(at, to).unwrap());
                c.extend(write);
            }
        }
        for reg in 0..16u8 {
            rip(&mut c, false, reg, cell(OUT + reg as usize));
        }
        c.extend([0x9c, 0x58]); // pushfq ; pop rax
        rip(&mut c, false, RAX, cell(OUT + 16));
        rip(&mut c, true, RAX, cell(0));
        c.extend([0x48, 0x2d, 0x00, 0x04, 0x00, 0x00]); // sub rax, 400h: rsp as the instructions found it
        for k in 0..16 {
            let mut a = Asm::default();
            a.load(RCX, RAX, (k - 4) * 8);
            c.extend(a.0);
            rip(&mut c, false, RCX, cell(OUT + 17 + k as usize));
        }
        rip(&mut c, true, RSP, cell(0));
        c.extend([0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5f, 0x5e, 0x5d, 0x5b, 0xc3]);
        assert!(c.len() < CELLS);
        let mut given = [0u64; 17];
        given[..16].copy_from_slice(registers);
        given[16] = flags;
        let left = unsafe {
            std::ptr::copy_nonoverlapping(c.as_ptr(), page as *mut u8, c.len());
            let f = std::mem::transmute::<u64, unsafe extern "win64" fn(*const u64)>(page);
            f(given.as_ptr());
            let cells = std::slice::from_raw_parts(cell(0) as *const u64, OUT + 33);
            let mut registers: [u64; 16] = cells[OUT..OUT + 16].try_into().unwrap();
            // rsp: against where the instructions found it
            registers[RSP as usize] = registers[RSP as usize].wrapping_sub(cells[0] - 0x400);
            let left = Left { registers, flags: cells[OUT + 16], stack: cells[OUT + 17..OUT + 33].try_into().unwrap() };
            libc::munmap(page as *mut _, PAGE);
            left
        };
        left
    }

    /// The words of the stack that are the title's after a site's instructions: those from where
    /// `rsp` was, and below it the `pushed` words the instructions pushed. What lies further down
    /// is free in Win64 code (the stub's own pushes went there).
    fn live(mut left: Left, pushed: usize) -> Left {
        left.stack[..4 - pushed].fill(0);
        left
    }

    /// A ring of the test's (zeroed, as a data room is).
    fn ring() -> u64 {
        let p = unsafe { libc::mmap(std::ptr::null_mut(), RING_BYTES, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
        assert_ne!(p, libc::MAP_FAILED);
        p as u64
    }

    /// A texture object as the title's code reads it: 1024x512, format 77, 9 levels, pre-tiled,
    /// 300 units of 1024 bytes at `memory`.
    #[repr(C, align(8))]
    struct Texture([u8; 0x50]);

    fn fake_texture(memory: u64, levels: u8, flags: u8) -> Box<Texture> {
        let mut t = Box::new(Texture([0; 0x50]));
        t.0[0x08..0x0c].copy_from_slice(&300u32.to_le_bytes());
        t.0[0x0c..0x0e].copy_from_slice(&0x1400u16.to_le_bytes());
        t.0[0x0e..0x10].copy_from_slice(&0x0109u16.to_le_bytes());
        t.0[0x10..0x12].copy_from_slice(&0x0990u16.to_le_bytes());
        t.0[0x18..0x20].copy_from_slice(&memory.to_le_bytes());
        t.0[0x20..0x28].copy_from_slice(&0xdead_0000u64.to_le_bytes());
        t.0[0x38..0x3a].copy_from_slice(&1024u16.to_le_bytes());
        t.0[0x3a..0x3c].copy_from_slice(&512u16.to_le_bytes());
        t.0[0x3c..0x3e].copy_from_slice(&1u16.to_le_bytes());
        t.0[0x3e] = 1;
        t.0[0x3f] = 77;
        t.0[0x42] = levels;
        t.0[0x44] = flags;
        t
    }

    /// Distinct values for every register, none of them a likely address.
    fn registers() -> [u64; 16] {
        std::array::from_fn(|k| 0x1111_0000_0000_0000 * (k as u64 % 15 + 1) + k as u64)
    }

    fn lines(reader: &mut Reader) -> Vec<String> {
        reader.drain(&mut |tsc| tsc / 1000)
    }

    /// Each site's instructions run as the title has them and hooked: the registers, the flags
    /// and the stack from `rsp` up are the same after, whatever the flags were, and the record
    /// says what the site had in its registers.
    #[test]
    fn a_hooked_site_leaves_the_title_as_it_was_and_records_its_call() {
        let ring = ring();
        let mut reader = Reader::new(ring, 0x1_4000_0000, 0x0b00_0000, Kind::ALL.to_vec());
        let memory = 0x2_3456_7000u64;
        let tex = fake_texture(memory, 7, 0x10);
        let tex_at = tex.0.as_ptr() as u64;
        #[repr(C)]
        struct Init {
            source: u64,
            unused: u64,
            memory: u64,
            bytes: u64,
            adopt: u32,
            last: u8,
        }
        let init = Init { source: 0x7000_1000, unused: 0, memory, bytes: 307_200, adopt: 0, last: 0 };
        let anywhere = [0x4242_4242_4242_4242u64; 2];
        let mut said = Vec::new();
        for site in &SITES {
            let mut r = registers();
            match site.kind {
                Kind::CtorIn => r[RCX as usize] = tex_at,
                Kind::CtorOut => r[RSI as usize] = tex_at,
                Kind::CreateIn => {
                    r[RCX as usize] = tex_at;
                    r[RDX as usize] = &raw const init as u64;
                }
                Kind::CreatePlaced => {
                    r[RSI as usize] = tex_at;
                    r[RCX as usize] = anywhere.as_ptr() as u64; // mov r10, [rcx]
                    r[R15 as usize] = 0x9_0000_2000;
                    r[RDX as usize] = 0x40_0000_2000;
                }
                Kind::Swizzle => {
                    r[RCX as usize] = 0x9_0000_4000;
                    r[RDX as usize] = 0x7000_2000;
                    r[R8 as usize] = tex_at + 0x38;
                    r[R9 as usize] = 0x7000_3000;
                }
            }
            let (moved, pushed) = [(-0x98i64, 4), (0x78, 0), (-0x18, 3), (0, 0), (-0x18, 3)][site.kind as usize - 1];
            for flags in [0x202u64, 0xad7] {
                let plain = live(run(site, None, &r, flags), pushed);
                let hooked = live(run(site, Some(ring), &r, flags), pushed);
                assert_eq!(plain, hooked, "{} with flags {flags:#x}", site.name);
                // and the instructions did run: the pushes moved rsp, the constructor's return freed its frame
                assert_eq!(plain.registers[RSP as usize] as i64, moved, "{}", site.name);
                // the stack above is as it was, but for the word the placing site itself stores
                let mut above: [u64; 12] = std::array::from_fn(|k| FILL + k as u64);
                if site.kind == Kind::CreatePlaced {
                    above[6] = r[RAX as usize]; // mov [rsp+30h], rax
                }
                assert_eq!(plain.stack[4..], above, "{}", site.name);
            }
            let got = lines(&mut reader);
            assert_eq!(got.len(), 2, "{}: {got:?}", site.name);
            said.push(got[0].clone());
        }
        assert_eq!(reader.lost(), 0);
        let has = |line: &str, parts: &[&str]| parts.iter().for_each(|p| assert!(line.contains(p), "{p} in {line}"));
        let shape = "width=1024 height=512 depth=1 dimension=1 format=77 levels=7";
        // the return address: the word at the title's [rsp] (the harness's FILL), or above the frame
        has(&said[0], &["streamed texture constructor entered", &format!("texture={tex_at:#x}"), shape, "pretiled=1", "loaded_bytes=307200", &format!("site={FILL:#x} ")]);
        has(&said[1], &["streamed texture made", &format!("texture={tex_at:#x}"), "address=0x234567000 ", "bytes=307200", shape, "levels_in=7 lowered=0", "resource=0xdead0000", &format!("site={:#x} ", FILL + 0x98 / 8)]);
        has(&said[2], &["texture creation called", &format!("texture={tex_at:#x}"), "given=0x234567000 given_bytes=307200 source=0x70001000 adopt=0", shape, "usage=0x109 flags=0x990", &format!("site={FILL:#x} ")]);
        has(&said[3], &["places a resource", &format!("texture={tex_at:#x}"), "address=0x4000002000 cpu=0x900002000", shape, &format!("site={:#x} ", FILL + 0x118 / 8)]);
        has(&said[4], &["texels swizzled on the CPU", "address=0x900004000 source=0x70002000", &format!("description={:#x}", tex_at + 0x38), "layout=0x70003000", shape, &format!("site={FILL:#x} ")]);
        // a creation without init: nothing of it is read
        let mut r = registers();
        r[RCX as usize] = tex_at;
        r[RDX as usize] = 0;
        assert_eq!(live(run(&SITES[2], None, &r, 0x202), 3), live(run(&SITES[2], Some(ring), &r, 0x202), 3));
        has(&lines(&mut reader)[0], &["texture creation called", "init=none"]);
        let summary = reader.summary();
        has(&summary, &["constructor entered 2 (from", "returned 2 (0 with fewer levels", "1 without their entry", "texture creation called 3", "resources placed over memory 2", "CPU swizzles 2", "0 records lost", "sites not hooked: none"]);
        unsafe { libc::munmap(ring as *mut _, RING_BYTES) };
    }

    /// The constructor's two records paired: the count at entry beside the count at return.
    #[test]
    fn a_lowered_mip_count_is_said() {
        let ring = ring();
        let base = 0x1_4000_0000u64;
        let mut reader = Reader::new(ring, base, 0x0b00_0000, vec![Kind::CtorIn, Kind::CtorOut]);
        let mut tex = fake_texture(0x2_0000_0000, 10, 0x10);
        let mut r = registers();
        r[RCX as usize] = tex.0.as_ptr() as u64;
        r[RSI as usize] = tex.0.as_ptr() as u64;
        run(&SITES[0], Some(ring), &r, 0x202);
        tex.0[0x42] = 7; // what the title's loop does
        run(&SITES[1], Some(ring), &r, 0x202);
        // a return whose entry was never read
        let other = fake_texture(0x3_0000_0000, 4, 0);
        r[RSI as usize] = other.0.as_ptr() as u64;
        run(&SITES[1], Some(ring), &r, 0x202);
        let got = lines(&mut reader);
        assert_eq!(got.len(), 3);
        assert!(got[0].contains("levels=10") && got[0].contains("seq=1 "), "{}", got[0]);
        assert!(got[1].contains("levels=7 levels_in=10 lowered=3"), "{}", got[1]);
        assert!(got[2].contains("levels=4 levels_in=? lowered=?") && got[2].contains("pretiled=0"), "{}", got[2]);
        let summary = reader.summary();
        assert!(summary.contains("returned 2 (1 with fewer levels than at entry, 3 levels fewer in all, 1 without their entry)"), "{summary}");
        assert!(summary.contains("sites not hooked: texture probe: the texture creation's entry"), "{summary}");
        unsafe { libc::munmap(ring as *mut _, RING_BYTES) };
    }

    /// A record as a stub leaves it, written by hand.
    fn put(ring: u64, n: u64, kind: Kind, finished: bool) {
        let at = (ring as usize + RECORDS_AT + (n & (SLOTS - 1)) as usize * RECORD) as *mut u64;
        unsafe {
            at.add(W_TSC).write(n * 1000);
            at.add(W_RET).write(0x1_4000_0000 + 0x193_df50);
            at.add(W_A).write(0x9_0000_0000 + n * 0x1000);
            if finished {
                at.write((kind as u64) << 56 | (n + 1));
            }
            (ring as *mut u64).write(n + 1);
        }
    }

    #[test]
    fn the_reader_waits_for_an_unfinished_record_and_counts_what_a_lap_costs() {
        let ring = ring();
        let mut reader = Reader::new(ring, 0x1_4000_0000, 0x0b00_0000, Kind::ALL.to_vec());
        assert!(lines(&mut reader).is_empty());
        put(ring, 0, Kind::Swizzle, true);
        put(ring, 1, Kind::Swizzle, false);
        put(ring, 2, Kind::Swizzle, true);
        // the second is claimed and not finished: the first alone, then nothing
        let got = lines(&mut reader);
        assert_eq!(got.len(), 1);
        assert!(got[0].contains("seq=1 at=0.000000 site=image+0x193df50 address=0x900000000"), "{}", got[0]);
        assert!(lines(&mut reader).is_empty());
        // finished: both follow, in order
        put(ring, 1, Kind::Swizzle, true);
        unsafe { (ring as *mut u64).write(3) };
        let got = lines(&mut reader);
        assert_eq!(got.len(), 2);
        assert!(got[0].contains("seq=2 ") && got[1].contains("seq=3 "));
        // never finished: given up after PATIENCE drains, the rest follows
        put(ring, 3, Kind::Swizzle, false);
        put(ring, 4, Kind::Swizzle, true);
        for _ in 0..PATIENCE - 1 {
            assert!(lines(&mut reader).is_empty());
        }
        let got = lines(&mut reader);
        assert_eq!((got.len(), reader.lost()), (1, 1));
        assert!(got[0].contains("seq=5 "));
        // the writers go round the ring one and a half times before the next drain: the last
        // SLOTS records are read, the others counted
        for n in 5..5 + SLOTS + SLOTS / 2 {
            put(ring, n, Kind::Swizzle, true);
        }
        let got = lines(&mut reader);
        assert_eq!(got.len() as u64, SLOTS);
        assert_eq!(reader.lost(), 1 + SLOTS / 2);
        assert!(got[0].contains(&format!("seq={} ", 5 + SLOTS / 2 + 1)), "{}", got[0]);
        assert!(reader.summary().contains(&format!("{} records lost", 1 + SLOTS / 2)));
        unsafe { libc::munmap(ring as *mut _, RING_BYTES) };
    }

    /// Four threads through one hooked site at once: every call has its record, none twice.
    #[test]
    fn several_threads_write_the_ring_at_once() {
        let ring = ring();
        let tex = fake_texture(0x2_0000_0000, 5, 0);
        let tex_at = tex.0.as_ptr() as u64;
        const EACH: u64 = 400;
        std::thread::scope(|s| {
            for t in 0..4u64 {
                s.spawn(move || {
                    for k in 0..EACH {
                        let mut r = registers();
                        r[RCX as usize] = 0x9_0000_0000 + (t << 24) + (k << 4);
                        r[R8 as usize] = tex_at + 0x38;
                        run(&SITES[4], Some(ring), &r, 0x202);
                    }
                });
            }
        });
        let mut reader = Reader::new(ring, 0x1_4000_0000, 0x0b00_0000, vec![Kind::Swizzle]);
        let got = lines(&mut reader);
        assert_eq!(got.len() as u64, 4 * EACH);
        let memories: std::collections::BTreeSet<&str> = got.iter().map(|l| l.split(" address=").nth(1).unwrap().split(' ').next().unwrap()).collect();
        assert_eq!(memories.len() as u64, 4 * EACH);
        assert_eq!(reader.lost(), 0);
        unsafe { libc::munmap(ring as *mut _, RING_BYTES) };
    }
}
