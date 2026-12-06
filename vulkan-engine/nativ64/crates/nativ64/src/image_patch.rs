//! Changes to the main image's bytes in memory, after it is mapped, relocated and bound and
//! before any of its code (or a package DLL's) runs. The file on disk is never touched.
//!
//! Nothing here knows what is changed or why. The loader (`nativ64-loader`, its
//! `LoadOptions::patches`) calls a [`Provider`] once with a [`Patcher`] for the main image, and
//! the provider asks for what it wants. Without a provider, or with one that asks for nothing, no byte of
//! the image changes, no memory is mapped and no thread is started.
//!
//! What a provider can ask for:
//! - [`Patcher::apply`]: a [`PatchSet`], all or nothing. Each [`Patch`] names a place in the
//!   image, the bytes expected there and the bytes to write over part of them. If any patch of
//!   the set finds other bytes (or lies outside the image), nothing of the set is written. The
//!   pages are made writable for the write and get their section's protection back.
//! - [`Patcher::room`]: zeroed memory placed after the image, within reach of a 32-bit
//!   displacement from any byte of it, for code a patch jumps to ([`Room::Code`], made
//!   read-and-execute once the provider returns) or data the image's code is pointed at
//!   ([`Room::Data`], read-write). It lives as long as the image.
//! - [`Patcher::hold`]: a value written into the image's writable data again and again while
//!   the image runs (from the loader's `run_main` on), for data the title itself keeps
//!   changing. Only places inside a writable section are taken.
//!
//! Every patch applied or refused and every hold taken or refused is logged once by name
//! (`nativ64: image patch ...`).

use std::sync::Arc;
use std::time::Duration;

/// Bytes `expect` at image offset `rva`; `write` goes over them at `offset` (so the check may
/// cover more than what is written, for example the instruction after a changed one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub name: String,
    pub rva: u32,
    pub expect: Vec<u8>,
    pub offset: usize,
    pub write: Vec<u8>,
}

impl Patch {
    /// A patch that writes `write` at `rva` over the same number of bytes `expect`.
    pub fn new(name: impl Into<String>, rva: u32, expect: &[u8], write: &[u8]) -> Patch {
        Patch {
            name: name.into(),
            rva,
            expect: expect.to_vec(),
            offset: 0,
            write: write.to_vec(),
        }
    }
}

/// Patches applied together or not at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatchSet {
    pub name: String,
    pub patches: Vec<Patch>,
}

/// What a room of [`Patcher::room`] holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Room {
    /// Code: writable until the provider returns, then read and execute only.
    Code,
    /// Data: read-write for as long as the image lives.
    Data,
}

/// Why a patch or a set was not applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Its place (or its write) lies outside the image.
    Outside,
    /// The bytes there are not the ones expected.
    Differs,
    /// It is well formed and matches, but another patch of its set was refused.
    WithItsSet,
    /// The protection could not be changed (errno).
    Protect(i32),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Outside => f.write_str("outside the image"),
            Refused::Differs => f.write_str("the bytes there are not the ones expected"),
            Refused::WithItsSet => f.write_str("another patch of its set was refused"),
            Refused::Protect(e) => write!(f, "mprotect failed (errno {e})"),
        }
    }
}

/// A provider: called once per load of the main image (see the module doc).
#[derive(Clone)]
pub struct Provider(pub Arc<dyn Fn(&mut Patcher) + Send + Sync>);

impl Provider {
    pub fn new(f: impl Fn(&mut Patcher) + Send + Sync + 'static) -> Provider {
        Provider(Arc::new(f))
    }
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Provider")
    }
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// A protection the loader gave a range of the image (offsets in it) when it mapped it, in the
/// order given (a later range wins, as `mprotect` did).
#[derive(Clone, Copy, Debug)]
pub struct Prot {
    pub start: usize,
    pub len: usize,
    pub prot: i32,
}

/// A mapping owned by the image (rooms), unmapped with it.
pub struct Mapping {
    at: *mut u8,
    len: usize,
}

// SAFETY: plain memory owned by the image.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.at.cast(), self.len) };
    }
}

/// A value held in the image's data ([`Patcher::hold`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    pub name: String,
    pub rva: u32,
    pub value: Vec<u8>,
}

/// What a provider gets: read access to the image, and the requests above.
pub struct Patcher<'a> {
    base: *mut u8,
    size: usize,
    prots: &'a [Prot],
    rooms: Vec<(Mapping, Room)>,
    holds: Vec<Hold>,
    every: Duration,
    /// Patches applied, by name (for tests and the caller's summary).
    applied: Vec<String>,
}

/// How far past the image a room is looked for: rooms are placed one after another from the
/// first page after the image, at the first free place. As far as a 32-bit displacement
/// reaches (the loop checks the reach itself): other mappings may sit right after the image
/// (in the tests, other images loaded beside this one filled a 256 MiB limit).
const ROOM_SEARCH: usize = 1 << 31;

impl<'a> Patcher<'a> {
    /// For the loader: the image mapped at `base`, `size` bytes, with the protections `prots`.
    pub fn new(base: *mut u8, size: usize, prots: &'a [Prot]) -> Patcher<'a> {
        Patcher {
            base,
            size,
            prots,
            rooms: Vec::new(),
            holds: Vec::new(),
            every: Duration::from_millis(100),
            applied: Vec::new(),
        }
    }

    pub fn base(&self) -> u64 {
        self.base as u64
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// `len` bytes of the image at `rva`, as they are now.
    pub fn bytes(&self, rva: u32, len: usize) -> Option<&[u8]> {
        let end = (rva as usize).checked_add(len)?;
        (end <= self.size)
            .then(|| unsafe { std::slice::from_raw_parts(self.base.add(rva as usize), len) })
    }

    /// The protection of the image's page holding `rva` (`PROT_*`), as the loader set it.
    pub fn protection(&self, rva: u32) -> i32 {
        page_prot(self.prots, rva as usize)
    }

    /// Applies `set`, all or nothing; logs each patch once. `Ok` when all of it was written.
    pub fn apply(&mut self, set: &PatchSet) -> Result<(), Refused> {
        let checks: Vec<Result<(), Refused>> = set.patches.iter().map(|p| self.check(p)).collect();
        let first_bad = checks.iter().find_map(|c| c.clone().err());
        if let Some(why) = first_bad {
            for (p, c) in set.patches.iter().zip(&checks) {
                let reason = c.clone().err().unwrap_or(Refused::WithItsSet);
                eprintln!(
                    "nativ64: image patch {}: {} at image+{:#x} refused: {reason}",
                    set.name, p.name, p.rva
                );
            }
            return Err(why);
        }
        for p in &set.patches {
            let at = p.rva as usize + p.offset;
            if let Err(e) = self.write(at, &p.write) {
                // Only mprotect can fail here, and then on the first write of the set, as every
                // page of an image can be made writable or none can: nothing is half written
                // in practice. Said for each patch not written.
                eprintln!(
                    "nativ64: image patch {}: {} at image+{:#x} refused: {e}",
                    set.name, p.name, p.rva
                );
                return Err(e);
            }
        }
        for p in &set.patches {
            eprintln!(
                "nativ64: image patch {}: {} at image+{:#x} applied ({} bytes)",
                set.name,
                p.name,
                p.rva as usize + p.offset,
                p.write.len()
            );
            self.applied.push(p.name.clone());
        }
        Ok(())
    }

    fn check(&self, p: &Patch) -> Result<(), Refused> {
        if p.offset.checked_add(p.write.len()).is_none_or(|end| end > p.expect.len()) {
            return Err(Refused::Outside);
        }
        let there = self.bytes(p.rva, p.expect.len()).ok_or(Refused::Outside)?;
        if there != p.expect.as_slice() {
            return Err(Refused::Differs);
        }
        Ok(())
    }

    /// Writes `bytes` at image offset `at`: the pages writable for it, then their protection back.
    fn write(&mut self, at: usize, bytes: &[u8]) -> Result<(), Refused> {
        if bytes.is_empty() {
            return Ok(());
        }
        let first = at & !4095;
        let end = (at + bytes.len()).div_ceil(4096) * 4096;
        for page in (first..end).step_by(4096) {
            let p = unsafe { self.base.add(page) };
            let prot = page_prot(self.prots, page);
            if unsafe { libc::mprotect(p.cast(), 4096, prot | libc::PROT_READ | libc::PROT_WRITE) } != 0 {
                return Err(Refused::Protect(errno()));
            }
        }
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.base.add(at), bytes.len()) };
        for page in (first..end).step_by(4096) {
            let p = unsafe { self.base.add(page) };
            if unsafe { libc::mprotect(p.cast(), 4096, page_prot(self.prots, page)) } != 0 {
                return Err(Refused::Protect(errno()));
            }
        }
        Ok(())
    }

    /// Zeroed memory of at least `len` bytes after the image, within reach of a 32-bit
    /// displacement from any byte of it; its address. `None` if no such memory could be mapped.
    pub fn room(&mut self, name: &str, len: usize, kind: Room) -> Option<u64> {
        let len = len.max(1).div_ceil(4096) * 4096;
        let image_end = self.base as usize + self.size;
        let mut at = self
            .rooms
            .iter()
            .map(|(m, _)| m.at as usize + m.len)
            .max()
            .unwrap_or(image_end)
            .div_ceil(1 << 16)
            * (1 << 16);
        // Reach: from the image's first byte to the room's last, below 2 GiB.
        while at + len - (self.base as usize) < (1usize << 31) && at < image_end + ROOM_SEARCH {
            let p = unsafe {
                libc::mmap(
                    at as *mut libc::c_void,
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
                    -1,
                    0,
                )
            };
            if p != libc::MAP_FAILED && p as usize == at {
                eprintln!(
                    "nativ64: image patch room {name}: {len} bytes at image+{:#x} ({})",
                    at - self.base as usize,
                    if kind == Room::Code { "code" } else { "data" }
                );
                self.rooms.push((Mapping { at: p.cast(), len }, kind));
                return Some(at as u64);
            }
            if p != libc::MAP_FAILED {
                unsafe { libc::munmap(p, len) };
            }
            at += 1 << 16;
        }
        eprintln!("nativ64: image patch room {name}: no room for {len} bytes within reach of the image");
        None
    }

    /// Writes `bytes` into a room of this patcher at `addr`; false if they do not lie in one.
    /// (A code room is written before the provider returns; it is not writable afterwards.)
    pub fn fill(&mut self, addr: u64, bytes: &[u8]) -> bool {
        let a = addr as usize;
        let inside = self
            .rooms
            .iter()
            .any(|(m, _)| a >= m.at as usize && a + bytes.len() <= m.at as usize + m.len);
        if inside {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), a as *mut u8, bytes.len()) };
        }
        inside
    }

    /// Writes `hold.value` at image offset `hold.rva` every [`Patcher::hold_every`] while the
    /// image runs. Refused (false, logged) unless the place lies in a writable section.
    pub fn hold(&mut self, hold: Hold) -> bool {
        let end = (hold.rva as usize).checked_add(hold.value.len());
        let writable = !hold.value.is_empty()
            && end.is_some_and(|e| e <= self.size)
            && (hold.rva as usize..end.unwrap_or(0))
                .all(|b| page_prot(self.prots, b) & libc::PROT_WRITE != 0);
        if !writable {
            eprintln!(
                "nativ64: image hold {} at image+{:#x} refused: not in the image's writable data",
                hold.name, hold.rva
            );
            return false;
        }
        eprintln!(
            "nativ64: image hold {} at image+{:#x}: {} bytes held while the title runs",
            hold.name,
            hold.rva,
            hold.value.len()
        );
        self.holds.push(hold);
        true
    }

    /// How often the holds are written (default 100 ms).
    pub fn hold_every(&mut self, every: Duration) {
        self.every = every;
    }

    /// The names of the patches applied so far.
    pub fn applied(&self) -> &[String] {
        &self.applied
    }

    /// For the loader, once the provider returned: code rooms become read-and-execute. What the
    /// image keeps (until it is unmapped); on error, the errno of `mprotect`.
    pub fn finish(self) -> Result<Patched, i32> {
        for (m, kind) in &self.rooms {
            if *kind == Room::Code
                && unsafe { libc::mprotect(m.at.cast(), m.len, libc::PROT_READ | libc::PROT_EXEC) } != 0
            {
                return Err(errno());
            }
        }
        Ok(Patched {
            rooms: self.rooms.into_iter().map(|(m, _)| m).collect(),
            holds: self.holds,
            every: self.every,
        })
    }
}

/// What patching left with the image: drop it with the image (its rooms are unmapped then).
#[derive(Default)]
pub struct Patched {
    /// Kept for their `Drop`.
    #[allow(dead_code)]
    rooms: Vec<Mapping>,
    holds: Vec<Hold>,
    every: Duration,
}

impl Patched {
    /// For the loader, when the image starts to run: writes the holds from a host thread of its
    /// own (it calls no title code). `base`: the image's address.
    pub fn start_holds(&self, base: u64) {
        if self.holds.is_empty() {
            return;
        }
        let holds = self.holds.clone();
        let every = self.every;
        let _ = std::thread::Builder::new()
            .name("nativ64-hold".into())
            .spawn(move || loop {
                for h in &holds {
                    let at = (base + u64::from(h.rva)) as *mut u8;
                    for (k, b) in h.value.iter().enumerate() {
                        // SAFETY: inside the image's writable data (checked by `hold`); the
                        // title reads the bytes as it did.
                        unsafe { std::ptr::write_volatile(at.add(k), *b) };
                    }
                }
                std::thread::sleep(every);
            });
    }
}

/// The protection the loader gave the page holding image offset `at`.
fn page_prot(prots: &[Prot], at: usize) -> i32 {
    prots
        .iter()
        .rev()
        .find(|p| at >= p.start && at < p.start + p.len)
        .map_or(libc::PROT_READ, |p| p.prot)
}
