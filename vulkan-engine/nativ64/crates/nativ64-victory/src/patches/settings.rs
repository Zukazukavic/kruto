//! The title's graphics settings object, written to the log (`NATIV64_VICTORY_SETTINGS_DUMP=1`)
//! and single fields of it set (`NATIV64_VICTORY_SETTINGS_SET=<offset>:<type>=<value>,...`).
//! A diagnostic: the object differs between the console profiles, and a lighter profile at
//! the Series X output size would take work off the title itself. Both switches are off by
//! default; with both unset nothing is read, nothing is written and no thread is started.
//!
//! Ported from foxhound (readmet3xt-lab, GPL-3.0-or-later) commit `4349ab5`:
//! `crates/victory-loader/src/frame_rate.rs` (`settings_snapshot`, from line 154) and
//! `apps/victory/src/run.rs` (`settings_dump`). Its names are `VICTORY_SETTINGS_DUMP=<file>`
//! and `VICTORY_SETTINGS_SET=<offset>:<hex>`; ours differ because their values do (the log in
//! place of a file, a type per field), under the glue's own prefix.
//!
//! Where the object is (title.exe 1.0.2.1, image offsets; the code was read in
//! the executable, the pointers are filled when the title runs):
//! - The getter +0x504c1c0 reads the pointer at [`ROOT`] (uninitialised data in the file),
//!   takes the object at +8 of it and calls that object's method at vtable slot [`SLOT`]. It
//!   compares the method with [`METHOD`] (`lea rax, [rcx+0x848]; ret`) and adds 0x450.
//! - +0x848 of that object is the settings collection, 0x6f8 bytes: the title's store of new
//!   settings (+0x1d70c40) keeps a copy of it in 0x6f8 bytes of stack, copies the new one over
//!   it (+0x1d70750) and hands object + [`OFFSET`] (0x848 + 0x450) to +0x22434a0, which applies
//!   the graphics settings. So the graphics settings are the collection's last
//!   [`OBJECT_BYTES`] (0x6f8 - 0x450), with the vtable [`CLASS`] at their start.
//! - foxhound dumps 0x400 bytes ([`WINDOW_BYTES`]). The 0x158 bytes past the object belong to
//!   whatever follows the collection in the outer object: dumped, marked `data=0`, never set.
//! - [`PLAIN`] lists what the title's own copy (+0x1d70750) copies as plain bytes. The gaps
//!   are the vtables of nested parts, one member copied by a function (+0x218), and padding.
//! - [`CODE`] holds the getter, the method and the store's hand-over. The image must hold
//!   these bytes, or nothing is looked for (another build).
//!
//! When: the title stores its settings while it starts and again whenever they change, and
//! each store overwrites the whole object. A host thread of ours (it calls no title code and
//! reads through the kernel, so an unmapped address is refused, not a fault) looks at the
//! object every [`Watcher::interval`]. A dump is written once the object exists and has stood
//! still for [`SETTLE`], and again after each change, [`MAX_DUMPS`] times at most.
//!
//! The dump's lines (read back by `scripts/session-2026-11-29/settings-diff.py`):
//! ```text
//! nativ64-victory: settings dump begin n=1 console=Series-X at=0x1e3f0c98 class=image+0x655b9b0 object=0x2a8 window=0x400 seconds=12 hash=0x0123456789abcdef
//! nativ64-victory: settings dump word n=1 off=0x210 size=4 data=1 hex=1e000000 int=30 float=-
//! nativ64-victory: settings dump end n=1 words=256
//! ```
//! `hex` is the word's bytes in memory order, `int` the same as a signed number, `float` the
//! same as a float where that is a plausible one, `data` whether [`PLAIN`] covers any of it.
//! A later dump adds `was=<hex>` to each word that changed.
//!
//! The set: `<offset hex>:<u8|u16|u32|u64|i32|f32>=<value>` (integers decimal or `0x`). An
//! entry is refused unless it lies in one range of [`PLAIN`]. The existing hold
//! (`nativ64::image_patch::Hold`) takes places in the image only and this object is on the
//! title's heap, so the same thread holds the fields: it writes each whenever it holds
//! something else, and says so with the old and the new value. The title applies its settings
//! right after the store that overwrites them, so a field its apply function alone reads sees
//! the title's value first; only fields read while the title runs follow a set.

use nativ64::console::Model;
use nativ64::image_patch::Patcher;
use std::sync::OnceLock;
use std::time::Duration;

/// The pointer the getter reads (+0x504c1c0: `mov rax, [rip+...]`).
pub const ROOT: u32 = 0x0aad_3ce0;
/// The vtable slot of the method that answers the collection, and that method.
pub const SLOT: u64 = 0x48;
pub const METHOD: u32 = 0x0507_3a10;
/// The graphics settings in the object the root names: the collection at +0x848, they at
/// +0x450 of it.
pub const OFFSET: u64 = 0x848 + 0x450;
/// The graphics settings' length: the collection's 0x6f8 bytes less 0x450.
pub const OBJECT_BYTES: usize = 0x6f8 - 0x450;
/// What a dump covers, as foxhound's does.
pub const WINDOW_BYTES: usize = 0x400;
/// The vtable the title's store puts at the start of a copy of the graphics settings
/// (+0x1d711b9). Not required of the object found: the dump's header names what is there.
pub const CLASS: u32 = 0x0655_b9b0;
/// The title's code the places above are read from, compared before anything is looked for
/// (each is position independent, so the mapped image holds the file's bytes): the getter,
/// the method, and the store's hand-over of object + 0xc98 to the function that applies the
/// graphics settings. Another build is left alone.
pub const CODE: [(u32, &[u8]); 3] = [
    (
        0x0504_c1c0,
        &[
            0x48, 0x83, 0xec, 0x28, // sub rsp, 0x28
            0x48, 0x8b, 0x05, 0x15, 0x7b, 0xa8, 0x05, // mov rax, [ROOT]
            0x48, 0x8d, 0x15, 0x3e, 0x78, 0x02, 0x00, // lea rdx, [METHOD]
            0x48, 0x8b, 0x48, 0x08, // mov rcx, [rax+8]
            0x48, 0x8b, 0x01, // mov rax, [rcx]
            0x48, 0x8b, 0x40, 0x48, // mov rax, [rax+0x48]
            0x48, 0x39, 0xd0, 0x75, 0x10, // cmp rax, rdx; jne
            0xe8, 0x29, 0x78, 0x02, 0x00, // call METHOD
            0x48, 0x05, 0x50, 0x04, 0x00, 0x00, // add rax, 0x450
            0x48, 0x83, 0xc4, 0x28, 0xc3, // add rsp, 0x28; ret
            0xff, 0xd0, 0xeb, 0xf1, // call rax; jmp to the add
        ],
    ),
    (METHOD, &[0x48, 0x8d, 0x81, 0x48, 0x08, 0x00, 0x00, 0xc3]), // lea rax, [rcx+0x848]; ret
    (
        0x01d7_138b,
        &[
            0x48, 0x81, 0xc6, 0x98, 0x0c, 0x00, 0x00, // add rsi, 0xc98
            0x89, 0xda, 0x48, 0x89, 0xf1, // mov edx, ebx; mov rcx, rsi
            0xe8, 0x04, 0x21, 0x4d, 0x00, // call +0x22434a0
        ],
    ),
];

/// Whether `bytes` (an image's bytes at an offset, `None` outside it) holds [`CODE`].
pub fn code_is_the_titles<'a>(bytes: impl Fn(u32, usize) -> Option<&'a [u8]>) -> bool {
    CODE.iter().all(|&(at, code)| bytes(at, code.len()) == Some(code))
}

/// What the title's copy of a collection copies as plain bytes, as ranges of the object.
pub const PLAIN: [(usize, usize); 17] = [
    (0x008, 0x00c),
    (0x018, 0x01c),
    (0x020, 0x090),
    (0x098, 0x09c),
    (0x0a0, 0x1d4),
    (0x1e0, 0x1e4),
    (0x1e8, 0x218),
    (0x230, 0x234),
    (0x238, 0x248),
    (0x250, 0x254),
    (0x258, 0x268),
    (0x268, 0x269),
    (0x278, 0x27c),
    (0x280, 0x288),
    (0x290, 0x294),
    (0x298, 0x29c),
    (0x2a0, 0x2a4),
];

/// How long the object must stand still before it is dumped, and the longest a dump waits
/// for that.
pub const SETTLE: Duration = Duration::from_secs(2);
pub const SETTLE_AT_MOST: Duration = Duration::from_secs(10);
/// The most dumps of one run.
pub const MAX_DUMPS: u32 = 6;

const SAY: &str = "nativ64-victory: settings";

/// A field's type in `NATIV64_VICTORY_SETTINGS_SET`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    U8,
    U16,
    U32,
    U64,
    I32,
    F32,
}

impl Kind {
    pub const NAMES: &'static str = "u8, u16, u32, u64, i32, f32";

    pub fn named(name: &str) -> Option<Kind> {
        Some(match name {
            "u8" => Kind::U8,
            "u16" => Kind::U16,
            "u32" => Kind::U32,
            "u64" => Kind::U64,
            "i32" => Kind::I32,
            "f32" => Kind::F32,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::U8 => "u8",
            Kind::U16 => "u16",
            Kind::U32 => "u32",
            Kind::U64 => "u64",
            Kind::I32 => "i32",
            Kind::F32 => "f32",
        }
    }

    pub fn bytes(self) -> usize {
        match self {
            Kind::U8 => 1,
            Kind::U16 => 2,
            Kind::U32 | Kind::I32 | Kind::F32 => 4,
            Kind::U64 => 8,
        }
    }

    /// `value` as this type's bytes: integers decimal or `0x` hexadecimal, a float finite.
    pub fn encode(self, value: &str) -> Option<Vec<u8>> {
        let value = value.trim();
        match self {
            Kind::F32 => value.parse::<f32>().ok().filter(|f| f.is_finite()).map(|f| f.to_le_bytes().to_vec()),
            Kind::I32 => match value.strip_prefix("0x") {
                Some(hex) => u32::from_str_radix(hex, 16).ok().map(|v| v.to_le_bytes().to_vec()),
                None => value.parse::<i32>().ok().map(|v| v.to_le_bytes().to_vec()),
            },
            _ => {
                let v = match value.strip_prefix("0x") {
                    Some(hex) => u64::from_str_radix(hex, 16).ok()?,
                    None => value.parse::<u64>().ok()?,
                };
                let n = self.bytes();
                (n == 8 || v >> (n * 8) == 0).then(|| v.to_le_bytes()[..n].to_vec())
            }
        }
    }

    /// `bytes` (this type's length) as a value of this type.
    pub fn show(self, bytes: &[u8]) -> String {
        let mut w = [0u8; 8];
        w[..bytes.len().min(8)].copy_from_slice(&bytes[..bytes.len().min(8)]);
        let v = u64::from_le_bytes(w);
        match self {
            Kind::F32 => format!("{}", f32::from_bits(v as u32)),
            Kind::I32 => format!("{}", v as u32 as i32),
            _ => format!("{v}"),
        }
    }
}

/// One field to set: `value` at `offset` of the object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Set {
    pub offset: usize,
    pub kind: Kind,
    pub value: Vec<u8>,
}

/// Whether `[offset, offset + len)` lies in one range of [`PLAIN`].
pub fn plain(offset: usize, len: usize) -> bool {
    offset.checked_add(len).is_some_and(|end| PLAIN.iter().any(|&(a, b)| offset >= a && end <= b))
}

/// `NATIV64_VICTORY_SETTINGS_SET`'s list. The entries taken, and those refused with why.
pub fn parse_sets(text: &str) -> (Vec<Set>, Vec<String>) {
    let (mut sets, mut bad): (Vec<Set>, Vec<String>) = (Vec::new(), Vec::new());
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match one_set(part, &sets) {
            Ok(s) => sets.push(s),
            Err(why) => bad.push(format!("{part}: {why}")),
        }
    }
    (sets, bad)
}

fn one_set(part: &str, taken: &[Set]) -> Result<Set, String> {
    let shape = || "not offset:type=value".to_string();
    let (place, value) = part.split_once('=').ok_or_else(shape)?;
    let (offset, kind) = place.split_once(':').ok_or_else(shape)?;
    let offset = usize::from_str_radix(offset.trim().trim_start_matches("0x"), 16).map_err(|_| shape())?;
    let kind = Kind::named(kind.trim()).ok_or_else(|| format!("no such type ({})", Kind::NAMES))?;
    let value = kind.encode(value).ok_or_else(|| format!("not a value of {}", kind.name()))?;
    let end = offset.checked_add(value.len()).filter(|&e| e <= OBJECT_BYTES);
    let Some(end) = end else {
        return Err(format!("outside the settings object ({OBJECT_BYTES:#x} bytes)"));
    };
    if !plain(offset, value.len()) {
        return Err("not plain data of the settings (a pointer or padding the title's own copy skips)".into());
    }
    if taken.iter().any(|t| offset < t.offset + t.value.len() && t.offset < end) {
        return Err("overlaps an earlier entry".into());
    }
    Ok(Set { offset, kind, value })
}

/// What the two switches ask for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub dump: bool,
    pub sets: Vec<Set>,
    /// Said at the start: entries of the set that were refused, and why.
    pub notes: Vec<String>,
}

impl Asked {
    /// The process's switches, read once from the environment.
    pub fn get() -> &'static Asked {
        static ASKED: OnceLock<Asked> = OnceLock::new();
        ASKED.get_or_init(|| Asked::from(&|name| std::env::var(name).ok()))
    }

    /// The switches `var` gives (a variable's value, `None` when unset).
    pub fn from(var: &dyn Fn(&str) -> Option<String>) -> Asked {
        let dump = var("NATIV64_VICTORY_SETTINGS_DUMP").is_some_and(|v| v.trim() == "1");
        let (sets, bad) = var("NATIV64_VICTORY_SETTINGS_SET").map_or_else(Default::default, |v| parse_sets(&v));
        let notes = bad.into_iter().map(|b| format!("NATIV64_VICTORY_SETTINGS_SET: {b}: left out")).collect();
        Asked { dump, sets, notes }
    }

    /// Whether anything is asked.
    pub fn any(&self) -> bool {
        self.dump || !self.sets.is_empty()
    }
}

/// Up to `out.len()` bytes of this process at `at`, read by the kernel: the count it could
/// read from the start (memory that is not mapped is an error there, not a fault here).
pub fn read_at(at: u64, out: &mut [u8]) -> usize {
    // A page at a time: the count is then the bytes up to the first page that is not there,
    // whatever the kernel does with a read that crosses into one.
    let mut done = 0;
    while done < out.len() {
        let Some(from) = at.checked_add(done as u64) else { break };
        let len = (out.len() - done).min(4096 - (from & 4095) as usize);
        let local = libc::iovec { iov_base: out[done..].as_mut_ptr().cast(), iov_len: len };
        let remote = libc::iovec { iov_base: from as *mut libc::c_void, iov_len: len };
        // SAFETY: the kernel writes at most `len` bytes into `out[done..]`, which holds as
        // many, and checks `from` itself.
        let n = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
        if usize::try_from(n).ok() != Some(len) {
            break;
        }
        done += len;
    }
    done
}

/// `bytes` written at `at` of this process by the kernel; the errno where it would not
/// (memory that is not mapped or not writable).
pub fn write_at(at: u64, bytes: &[u8]) -> Result<(), i32> {
    let local = libc::iovec { iov_base: bytes.as_ptr() as *mut libc::c_void, iov_len: bytes.len() };
    let remote = libc::iovec { iov_base: at as *mut libc::c_void, iov_len: bytes.len() };
    // SAFETY: the kernel reads `bytes` and checks `at` itself.
    let n = unsafe { libc::process_vm_writev(libc::getpid(), &local, 1, &remote, 1, 0) };
    if usize::try_from(n).is_ok_and(|n| n == bytes.len()) {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}

fn word_at(at: u64) -> Option<u64> {
    let mut w = [0u8; 8];
    (read_at(at, &mut w) == 8).then(|| u64::from_le_bytes(w))
}

/// Why the object was not found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// The image is too small to hold the places: another title.
    OtherImage,
    /// The title has not stored the root pointer, or the object in it, yet.
    NotYet(&'static str),
    /// A pointer of the chain names memory that is not mapped.
    Unreadable(&'static str),
    /// The object's method is not the expected one (another build): what is there.
    OtherMethod(u64),
}

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Missing::OtherImage => f.write_str("the image is smaller than the places looked at"),
            Missing::NotYet(what) => write!(f, "{what} is still zero"),
            Missing::Unreadable(what) => write!(f, "{what} is not readable"),
            Missing::OtherMethod(m) => write!(f, "the object's method is {m:#x}, not image+{METHOD:#x} (another build?)"),
        }
    }
}

/// The settings as they are now: their address and [`WINDOW_BYTES`] bytes from it (fewer,
/// never under [`OBJECT_BYTES`], where the memory after the object ends).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub at: u64,
    pub bytes: Vec<u8>,
}

/// Follows the title's getter from the image at `base` (`size` bytes). Every read goes through
/// [`read_at`].
pub fn snapshot(base: u64, size: usize) -> Result<Snapshot, Missing> {
    if ROOT as usize + 8 > size || METHOD as usize >= size {
        return Err(Missing::OtherImage);
    }
    let root = word_at(base + u64::from(ROOT)).ok_or(Missing::Unreadable("the root pointer"))?;
    if root == 0 {
        return Err(Missing::NotYet("the root pointer"));
    }
    let object = word_at(root.wrapping_add(8)).ok_or(Missing::Unreadable("the root"))?;
    if object == 0 {
        return Err(Missing::NotYet("the root's object"));
    }
    let vtable = word_at(object).ok_or(Missing::Unreadable("the object"))?;
    if vtable == 0 {
        return Err(Missing::NotYet("the object's vtable"));
    }
    let method = word_at(vtable.wrapping_add(SLOT)).ok_or(Missing::Unreadable("the object's vtable"))?;
    if method != base + u64::from(METHOD) {
        return Err(Missing::OtherMethod(method));
    }
    let at = object.wrapping_add(OFFSET);
    let mut bytes = vec![0u8; WINDOW_BYTES];
    let got = read_at(at, &mut bytes);
    if got < OBJECT_BYTES {
        return Err(Missing::Unreadable("the settings"));
    }
    bytes.truncate(got & !3);
    Ok(Snapshot { at, bytes })
}

/// FNV-1a, 64 bits.
pub fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// A float worth printing: finite, not zero, between 1e-5 and 1e8 in size.
fn plausible(f: f32) -> bool {
    f.is_finite() && (1e-5..=1e8).contains(&f.abs())
}

/// What a dump's first line says besides the bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header<'a> {
    pub n: u32,
    /// The console's name; its spaces are written as `-`.
    pub console: &'a str,
    pub at: u64,
    /// The image, to name the object's vtable by its offset in it.
    pub image: (u64, usize),
    pub seconds: u64,
}

/// One dump of `bytes` (the settings from their start) as lines; `before`, the last dump's
/// bytes, marks the words that changed. See the module doc for the format.
pub fn dump_lines(h: &Header, bytes: &[u8], before: Option<&[u8]>) -> Vec<String> {
    let n = h.n;
    let class = bytes.get(..8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap_or([0; 8])));
    let class = match class.checked_sub(h.image.0) {
        Some(o) if o < h.image.1 as u64 => format!("image+{o:#x}"),
        _ => format!("{class:#x}"),
    };
    let object = bytes.len().min(OBJECT_BYTES);
    let mut lines = vec![format!(
        "{SAY} dump begin n={n} console={} at={:#x} class={class} object={OBJECT_BYTES:#x} window={:#x} seconds={} hash={:#018x}",
        h.console.replace(' ', "-"),
        h.at,
        bytes.len(),
        h.seconds,
        hash(&bytes[..object]),
    )];
    let mut words = 0;
    for (i, w) in bytes.chunks_exact(4).enumerate() {
        let off = i * 4;
        let bits = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        let float = f32::from_bits(bits);
        let data = PLAIN.iter().any(|&(a, b)| off < b && a < off + 4);
        let mut line = format!(
            "{SAY} dump word n={n} off={off:#05x} size=4 data={} hex={:02x}{:02x}{:02x}{:02x} int={} float={}",
            u8::from(data),
            w[0],
            w[1],
            w[2],
            w[3],
            bits as i32,
            if plausible(float) { format!("{float}") } else { "-".into() },
        );
        if let Some(old) = before.and_then(|b| b.get(off..off + 4)).filter(|old| *old != w) {
            line.push_str(&format!(" was={:02x}{:02x}{:02x}{:02x}", old[0], old[1], old[2], old[3]));
        }
        lines.push(line);
        words += 1;
    }
    lines.push(format!("{SAY} dump end n={n} words={words}"));
    lines
}

/// The thread's state: what it has dumped and written so far. [`Watcher::step`] is one look
/// at the object.
pub struct Watcher {
    asked: Asked,
    console: &'static str,
    base: u64,
    size: usize,
    dumps: u32,
    dumped: Option<Vec<u8>>,
    seen: Option<u64>,
    changed_at: Duration,
    waiting_since: Option<Duration>,
    limit_said: bool,
    missing_said: Option<Missing>,
    found_said: bool,
    /// Per field of the set: the writes made, and whether a refusal was said.
    writes: Vec<u64>,
    refused: Vec<bool>,
}

impl Watcher {
    pub fn new(asked: Asked, model: Model, base: u64, size: usize) -> Watcher {
        let fields = asked.sets.len();
        Watcher {
            asked,
            console: model.name(),
            base,
            size,
            dumps: 0,
            dumped: None,
            seen: None,
            changed_at: Duration::ZERO,
            waiting_since: None,
            limit_said: false,
            missing_said: None,
            found_said: false,
            writes: vec![0; fields],
            refused: vec![false; fields],
        }
    }

    /// The wait before the next look, `now` after the start. With fields to set: 2 ms in the
    /// first minute, so that they are written within milliseconds of the title's first store
    /// (foxhound's cadence), then the hold's 100 ms. Without: half a second.
    pub fn interval(&self, now: Duration) -> Duration {
        if self.asked.sets.is_empty() {
            Duration::from_millis(500)
        } else if now < Duration::from_secs(60) {
            Duration::from_millis(2)
        } else {
            Duration::from_millis(100)
        }
    }

    /// One look at the object, `now` after the start: the lines to log.
    pub fn step(&mut self, now: Duration) -> Vec<String> {
        let mut lines = Vec::new();
        let mut snap = match snapshot(self.base, self.size) {
            Ok(s) => s,
            Err(why) => {
                // Said once half a minute in, and again when the reason changes.
                if now >= Duration::from_secs(30) && self.missing_said != Some(why) {
                    self.missing_said = Some(why);
                    lines.push(format!("{SAY}: not found {} s in: {why}", now.as_secs()));
                }
                return lines;
            }
        };
        if !self.found_said {
            self.found_said = true;
            lines.push(format!("{SAY}: the object is at {:#x}, found {} ms in", snap.at, now.as_millis()));
        }
        for (i, set) in self.asked.sets.iter().enumerate() {
            let place = set.offset..set.offset + set.value.len();
            // (`parse_sets` takes no field outside the object, and the snapshot holds all of it.)
            if snap.bytes.get(place.clone()).is_none_or(|there| there == &set.value[..]) {
                continue;
            }
            let (off, kind) = (set.offset, set.kind.name());
            match write_at(snap.at + set.offset as u64, &set.value) {
                Ok(()) => {
                    self.writes[i] += 1;
                    let count = self.writes[i];
                    // Each of the first four writes, then every doubling: a field the title
                    // rewrites every frame must not fill the log.
                    if count <= 4 || count.is_power_of_two() {
                        lines.push(format!(
                            "{SAY} set off={off:#05x} type={kind} old={} new={} write={count}",
                            set.kind.show(&snap.bytes[place.clone()]),
                            set.kind.show(&set.value),
                        ));
                    }
                    snap.bytes[place].copy_from_slice(&set.value);
                }
                Err(errno) if !self.refused[i] => {
                    self.refused[i] = true;
                    lines.push(format!("{SAY} set off={off:#05x} type={kind} refused: the kernel would not write there (errno {errno})"));
                }
                Err(_) => {}
            }
        }
        if !self.asked.dump {
            return lines;
        }
        let now_hash = hash(&snap.bytes[..OBJECT_BYTES]);
        if self.seen != Some(now_hash) {
            self.seen = Some(now_hash);
            self.changed_at = now;
            self.waiting_since.get_or_insert(now);
        }
        let Some(since) = self.waiting_since else { return lines };
        if now.saturating_sub(self.changed_at) < SETTLE && now.saturating_sub(since) < SETTLE_AT_MOST {
            return lines;
        }
        self.waiting_since = None;
        if self.dumps >= MAX_DUMPS {
            if !self.limit_said {
                self.limit_said = true;
                lines.push(format!("{SAY}: changed again {} s in; {MAX_DUMPS} dumps written, no more", now.as_secs()));
            }
            return lines;
        }
        self.dumps += 1;
        let header = Header { n: self.dumps, console: self.console, at: snap.at, image: (self.base, self.size), seconds: now.as_secs() };
        lines.extend(dump_lines(&header, &snap.bytes, self.dumped.as_deref()));
        self.dumped = Some(snap.bytes);
        lines
    }
}

/// For the loader's provider: starts the thread if `asked` asks for anything and the image
/// holds [`CODE`], and says whether it did. `patcher` gives the image's place and bytes;
/// nothing of the image is changed.
pub fn provide(asked: &Asked, model: Model, patcher: &Patcher) -> bool {
    for note in &asked.notes {
        eprintln!("nativ64-victory: {note}");
    }
    if !asked.any() {
        return false;
    }
    if !code_is_the_titles(|at, len| patcher.bytes(at, len)) {
        eprintln!("{SAY}: the title's code that names the object is not the expected one (another build): nothing looked for, nothing set");
        return false;
    }
    eprintln!(
        "{SAY}: dump {}, {} field(s) to set; the object is looked for through image+{ROOT:#x}",
        if asked.dump { "on" } else { "off" },
        asked.sets.len()
    );
    let mut watcher = Watcher::new(asked.clone(), model, patcher.base(), patcher.size());
    std::thread::Builder::new()
        .name("nativ64-settings".into())
        .spawn(move || {
            use std::io::Write;
            let start = std::time::Instant::now();
            loop {
                let now = start.elapsed();
                let lines = watcher.step(now);
                if !lines.is_empty() {
                    // One write, so that a dump's lines stay together in the log.
                    let mut text = lines.join("\n");
                    text.push('\n');
                    let _ = std::io::stderr().lock().write_all(text.as_bytes());
                }
                std::thread::sleep(watcher.interval(now));
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_list(list: &[(&str, &str)]) -> Asked {
        let list: Vec<(String, String)> = list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        Asked::from(&move |name| list.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()))
    }

    #[test]
    fn nothing_is_asked_without_a_switch() {
        let none = from_list(&[]);
        assert_eq!(none, Asked::default());
        assert!(!none.any());
        let off = from_list(&[("NATIV64_VICTORY_SETTINGS_DUMP", "0"), ("NATIV64_VICTORY_SETTINGS_SET", " , ")]);
        assert!(!off.any() && off.notes.is_empty(), "{off:?}");
        assert!(from_list(&[("NATIV64_VICTORY_SETTINGS_DUMP", "1")]).any());
        // an entry that is refused asks for nothing, and is said
        let bad = from_list(&[("NATIV64_VICTORY_SETTINGS_SET", "0:u32=1")]);
        assert!(!bad.any());
        assert_eq!(bad.notes.len(), 1);
    }

    #[test]
    fn the_set_is_read() {
        let (sets, bad) = parse_sets("1f4:u32=1, 0x44:f32=0.8,1e8:u8=0x1 , 210:i32=-1,280:u64=0x100000000");
        assert_eq!(bad, Vec::<String>::new());
        let got: Vec<(usize, Kind, &[u8])> = sets.iter().map(|s| (s.offset, s.kind, s.value.as_slice())).collect();
        assert_eq!(
            got,
            [
                (0x1f4, Kind::U32, &[1, 0, 0, 0][..]),
                (0x44, Kind::F32, &0.8f32.to_le_bytes()[..]),
                (0x1e8, Kind::U8, &[1][..]),
                (0x210, Kind::I32, &[0xff; 4][..]),
                (0x280, Kind::U64, &[0, 0, 0, 0, 1, 0, 0, 0][..]),
            ]
        );
        assert_eq!(Kind::F32.show(&sets[1].value), "0.8");
        assert_eq!(Kind::I32.show(&sets[3].value), "-1");
        assert_eq!(Kind::U64.show(&sets[4].value), "4294967296");
    }

    #[test]
    fn what_is_not_a_field_of_the_object_is_refused() {
        let why = |entry: &str| {
            let (sets, bad) = parse_sets(entry);
            assert!(sets.is_empty(), "{entry}");
            bad[0].split_once(": ").unwrap().1.to_string()
        };
        // outside the object: at its end, in the window after it, far away
        assert!(why("2a8:u32=1").starts_with("outside the settings object"));
        assert!(why("2a4:u64=1").starts_with("outside the settings object"));
        assert!(why("3fc:u32=1").starts_with("outside the settings object"));
        assert!(why("ffffffffffffffff:u8=1").starts_with("outside the settings object"));
        // inside it, but a vtable, the member copied by a function, padding
        for entry in ["0:u64=0", "10:u32=1", "218:u32=1", "1d4:u32=1", "269:u8=1", "8:u64=1", "214:u64=1"] {
            assert!(why(entry).starts_with("not plain data"), "{entry}");
        }
        // malformed
        assert_eq!(why("1f4=1"), "not offset:type=value");
        assert_eq!(why("1f4:u32"), "not offset:type=value");
        assert_eq!(why("xyz:u32=1"), "not offset:type=value");
        assert!(why("1f4:u24=1").starts_with("no such type"));
        assert_eq!(why("1f4:u8=256"), "not a value of u8");
        assert_eq!(why("1f4:u32=-1"), "not a value of u32");
        assert_eq!(why("1f4:f32=inf"), "not a value of f32");
        assert_eq!(why("1f4:u32=one"), "not a value of u32");
        // the second of two that overlap
        let (sets, bad) = parse_sets("1f4:u32=1,1f6:u16=2,1f8:u32=3");
        assert_eq!(sets.len(), 2);
        assert_eq!(bad, ["1f6:u16=2: overlaps an earlier entry"]);
    }

    /// The ranges are in order, apart, inside the object, and hold the fields the title's
    /// apply function reads (+0x22434a0: the frame rate at +0x210, the output size).
    #[test]
    fn the_plain_ranges_are_the_copys() {
        assert_eq!(OBJECT_BYTES, 0x2a8);
        assert_eq!(OFFSET, 0xc98);
        assert!(PLAIN.windows(2).all(|w| w[0].1 <= w[1].0));
        assert!(PLAIN.iter().all(|&(a, b)| a < b && b <= OBJECT_BYTES));
        for field in [0x44, 0x1f4, 0x1f8, 0x204, 0x208, 0x210] {
            assert!(plain(field, 4), "{field:#x}");
        }
        assert!(plain(0x1e8, 1) && plain(0x20c, 1) && plain(0x268, 1));
        assert!(!plain(0, 8) && !plain(0x268, 4) && !plain(usize::MAX, 4));
    }

    /// The places are the ones the checked code names: the getter's two displacements, its
    /// slot and its 0x450, the method's 0x848, the store's 0xc98.
    #[test]
    fn the_places_are_the_checked_codes() {
        let (getter, code) = CODE[0];
        let rel = |at: usize| i32::from_le_bytes(code[at..at + 4].try_into().unwrap());
        assert_eq!((getter + 11).wrapping_add_signed(rel(7)), ROOT);
        assert_eq!((getter + 18).wrapping_add_signed(rel(14)), METHOD);
        assert_eq!((getter + 39).wrapping_add_signed(rel(35)), METHOD);
        assert_eq!(u64::from(code[28]), SLOT);
        assert_eq!(CODE[1].0, METHOD);
        assert_eq!(u64::from(rel(41) as u32) + u64::from(u32::from_le_bytes(CODE[1].1[3..7].try_into().unwrap())), OFFSET);
        assert_eq!(u64::from(u32::from_le_bytes(CODE[2].1[3..7].try_into().unwrap())), OFFSET);
        // an image of zeros, or one too small, is not the title
        assert!(!code_is_the_titles(|_, len| Some(&[0u8; 64][..len])));
        assert!(!code_is_the_titles(|_, _| None));
        assert!(code_is_the_titles(|at, len| CODE.iter().find(|c| c.0 == at).map(|c| &c.1[..len])));
    }

    #[test]
    fn floats_are_printed_where_plausible() {
        assert!(plausible(0.8) && plausible(1.0) && plausible(-2560.0));
        assert!(!plausible(0.0) && !plausible(f32::from_bits(30)) && !plausible(f32::NAN) && !plausible(3e38));
    }
}
