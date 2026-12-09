//! Title memory by address, for translated shaders that read and write
//! through raw 40-bit addresses (`larp_shader::emit::SLOT_MEMORY`: the
//! title's programs that walk the console's ray-tracing structures, the
//! only ones whose translations do; the structures lie in plain title
//! memory, in no buffer object, and nothing builds them).
//!
//! The copies are the ones every other access uses ([`crate::shadow`]: a
//! title buffer's copy, or the 4 MiB window of memory outside buffers), so
//! a root view and a raw address reach the same host bytes. This module
//! keeps what a shader needs to find them:
//!
//! - the **directory**: per 64 KiB page of title address space the number
//!   of the copy that holds the page (0: none) and the page's byte offset
//!   in it; each published image is immutable;
//! - per view heap a run of slots with a raw unordered access view of each
//!   numbered copy (slot 0 of the run: a null view, for pages without a
//!   copy);
//! - the **faults**: the page numbers shaders found empty, read back here
//!   once a frame, so the copies exist from the next frame on. A pointer a
//!   shader takes out of memory cannot be known before it runs; the
//!   addresses a dispatch is given as root views are made ready before it.
//!
//! **A page that is not there when a shader touches it is a lost access**:
//! the read gives 0, the store is dropped, and the fault note only helps
//! the next frame. So before a dispatch the host makes ready everything it
//! can see the dispatch name: the whole copy around each root view, around
//! each pair of root constants that is a title address and around each
//! root constant that is one in 256-byte units, and the 4 MiB after each
//! (a structure may cross a window's end).
//!
//! shortcut: a copy that is numbered is kept until nothing named it for
//! [`IDLE_FRAMES`] frames, and there are at most [`COPIES`] of them (4 MiB
//! windows mostly: 4 GiB at most). Every list of such a shader brings up
//! to date the numbered copies something named in the last [`IDLE_FRAMES`]
//! frames and, if it can store by address, declares them written (the
//! bytes are compared on the CPU afterwards, as for any unordered access
//! view): a dirty-page mask written by the shader would bound both.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use larp_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES};
use crate::d3d12::*;

use crate::askwhy::{Ask, Who};
use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

/// Copies that can be numbered (the run of heap slots is one longer). A
/// listed frame of the opening cutscene names about 50 windows.
const COPIES: u32 = 1023;
type CopyNumber = u16;
const _: () = assert!(COPIES <= CopyNumber::MAX as u32);
/// A window of memory outside buffers (`shadow.rs`).
const CELL: u64 = 4 << 20;
/// A directory page.
const PAGE: u64 = 1 << 16;
/// A buffer of pieces (`crate::pieces`) is numbered in sections of this
/// size (a large one is one section): a raw view reaches 2^27 dwords at
/// most, and a directory offset is 32 bits.
const SECTION: u64 = crate::pieces::LARGE;

struct Memory {
    // CPU authoring image; published buffers are never patched in place.
    directory: Directory<(ID3D12Resource, u64)>,
    faults: (ID3D12Resource, *mut u32, u64),
    /// Copy `n` is `copies[n - 1]`; None: a number given back
    /// ([`Memory::give_back`]), free for the next copy.
    copies: Vec<Option<Numbered>>,
    piece_numbers: std::collections::BTreeSet<usize>,
    withdrawals: u64,
    by_view: HashMap<ViewKey, CopyNumber>,
    /// Zero-based copy indices given back, free.
    free: Vec<CopyNumber>,
    /// Numbers handed out so far: each hand-out's id (`Numbered::id`).
    handed: u64,
    /// Per host view heap (by address): the first slot of its run, the
    /// hand-out whose view each slot shows (0: the null view), and
    /// `handed` when the run was last brought up to date.
    heaps: HashMap<u64, std::sync::Weak<HeapRun>>,
    /// The frame the faults were last read in.
    frame: u64,
    /// The frame now, for `Numbered::used`.
    now: u64,
    /// Pages asked for this frame that are not the title's memory.
    refused: std::collections::HashSet<u64>,
}

/// A numbered copy.
struct Numbered {
    piece: Option<PieceSection>,
    shadow: Arc<Shadow>,
    /// Which hand-out of its number this is (unique over the run).
    id: u64,
    /// The last frame something named one of its pages (a root view, a
    /// constant, a fault).
    used: std::cell::Cell<u64>,
    /// The directory pages that show it.
    pages: Vec<u32>,
    /// Of a buffer of pieces: the section numbered, as its offset in the
    /// copy and its bytes; the directory's offsets and the
    /// raw view are the section's.
    section: Option<(u64, u64)>,
}

enum PieceSection {
    Full(std::sync::Weak<crate::pieces::Extent>),
    // The allocator snapshots every overlapping child and prevents new allocations
    // in the exposed gaps. No strong page reference in the authoring table.
    Edge(Arc<[u64]>),
}

#[derive(Hash, PartialEq, Eq)]
enum ViewOwner {
    Ordinary,
    // Numbered's Weak keeps the Arc allocation identity unique until removal.
    Full(usize),
    Edge(Arc<[u64]>),
}

#[derive(Hash, PartialEq, Eq)]
struct ViewKey {
    parent: usize,
    offset: u64,
    bytes: u64,
    owner: ViewOwner,
}

fn view_key(shadow: &Arc<Shadow>, section: Option<(u64, u64)>, piece: Option<&PieceSection>) -> ViewKey {
    let (offset, bytes) = section.unwrap_or_else(|| (0, shadow.span().1));
    let owner = match piece {
        None => ViewOwner::Ordinary,
        Some(PieceSection::Full(e)) => ViewOwner::Full(e.as_ptr() as usize),
        Some(PieceSection::Edge(ids)) => ViewOwner::Edge(ids.clone()),
    };
    ViewKey { parent: Arc::as_ptr(shadow) as usize, offset, bytes, owner }
}

/// Interior pages of one child share one descriptor and one lease. Edge
/// pages need a separate reservation covering all siblings and gaps.
fn page_section(piece: (u64, u64), parent: u64, page: u64) -> Option<(u64, u64)> {
    let (start, len) = piece;
    let section = parent + page.checked_sub(parent)? / SECTION * SECTION;
    let begin = start.max(section).checked_next_multiple_of(PAGE)?;
    let end = start.checked_add(len)?.min(section.checked_add(SECTION)?) / PAGE * PAGE;
    (begin <= page && page.checked_add(PAGE)? <= end).then(|| (begin - parent, end - begin))
}

impl Numbered {
    /// The title memory the number stands for: the copy's, or its section's.
    fn span(&self) -> (u64, u64) {
        let (start, len) = self.shadow.span();
        self.section.map_or((start, len), |(at, n)| (start + at, n))
    }

    fn key(&self) -> ViewKey {
        view_key(&self.shadow, self.section, self.piece.as_ref())
    }
}

struct Directory<T> {
    pages: Vec<[u32; 2]>,
    published: Option<T>,
}
impl<T> Directory<T> {
    fn set(&mut self, page: usize, entry: [u32; 2]) {
        if self.pages[page] != entry {
            self.pages[page] = entry;
            self.published = None;
        }
    }
    fn image(&mut self, upload: impl FnOnce(&[[u32; 2]]) -> Option<T>) -> Option<&T> {
        if self.published.is_none() { self.published = upload(&self.pages); }
        self.published.as_ref()
    }
}

struct HeapRun {
    arena: Arc<HostHeap>,
    base: u32,
    count: u32,
    handed: u64,
    // The ranges as well as the COM buffers must outlive the recording.
    _copies: Vec<Arc<Shadow>>,
    _extents: Vec<Arc<crate::pieces::Extent>>,
    _edges: Vec<Arc<crate::pieces::DirectoryPage>>,
}
impl Drop for HeapRun {
    fn drop(&mut self) { self.arena.release(self.base, self.count); }
}

fn upload_directory(pages: &[[u32; 2]]) -> Option<(ID3D12Resource, u64)> {
    let host = host()?;
    let bytes = size_of_val(pages);
    let (buffer, data) = host.card_mapped_buffer(crate::hostmem::Pool::Bind, bytes as u64)
        .or_else(|| host.shared_buffer(crate::hostmem::Pool::Bind, bytes as u64))?;
    // SAFETY: fresh mapping of exactly this extent. Neither the backing nor
    // its GPU-visible words are reused when a later recording changes a page.
    unsafe { std::ptr::copy_nonoverlapping(pages.as_ptr().cast::<u8>(), data, bytes); }
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    #[cfg(feature = "diagnostics")]
    DIRECTORY_ON_CARD.store(if crate::host::heap_kind(&buffer).contains("PC memory") { 1 } else { 2 }, std::sync::atomic::Ordering::Relaxed);
    crate::host::name(&buffer, || "title memory by address: immutable directory".into());
    // SAFETY: live buffer retained by the image and by the recording before issue.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    Some((buffer, gpu))
}

/// A number is given back only if nothing named its copy for this many
/// frames: lists recorded since have run by then, and none of those after
/// reaches the copy through the directory (they find the page empty, note
/// a fault, and it gets a number again).
const IDLE_FRAMES: u64 = 8;

/// Per frame: numbers given back, pages left without a copy for want of a
/// number (diagnostics).
static SHADER_MISS_NOTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static GIVEN_BACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NO_NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Copies let go because only this table still held them
/// ([`Memory::orphans`]), since the start, and their bytes.
static ORPHANS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a numbered copy is let go: only this table holds it (`holders`,
/// the strong count of its `Arc`, is 1) and nothing named it for
/// [`IDLE_FRAMES`] frames. Every table that hands a copy out holds it (a
/// title buffer's entry, the windows', the pieces', the fed heap), and so
/// does every list that reads or writes it until its reset: held by none,
/// its title buffer was released or replaced, no ask finds it again and
/// nothing brings it up to date. Its pages are emptied as for any number
/// given back, so a shader that still reaches one notes a fault and the
/// page gets the copy that answers for the memory now.
fn orphaned(holders: usize, used: u64, now: u64) -> bool {
    holders == 1 && used + IDLE_FRAMES <= now
}

/// Whether [`Memory::orphans`] runs: `LARP_MEMORY_ORPHANS=1`, off unless
/// set. A shader that reaches such a copy's pages after it is let go reads
/// zeros for a frame where it read the copy's last contents, which no run
/// in the world has been checked for yet (#468).
fn orphans_let_go() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_MEMORY_ORPHANS").is_some_and(|v| v == "1"))
}

/// What [`Memory::orphans`] gave, let go when dropped: declared before the
/// table's guard, so with its lock let go, and once no submission running
/// now may still read them (`crate::host::retire`).
struct LetGo(Vec<Arc<Shadow>>);

impl Drop for LetGo {
    fn drop(&mut self) {
        for shadow in self.0.drain(..) {
            crate::host::retire(shadow);
        }
    }
}

/// For the memory line (`crate::shadow::memory_line`): the copies numbered
/// now and their bytes, of them those nothing named in the last
/// [`IDLE_FRAMES`] frames and their bytes, and [`ORPHANS`].
pub(crate) fn held() -> [u64; 6] {
    use std::sync::atomic::Ordering::Relaxed;
    let mut out = [0u64; 6];
    if let Some(m) = memory().as_ref() {
        let now = crate::frame::current();
        for c in m.copies.iter().flatten() {
            let (_, len) = c.span();
            out[0] += 1;
            out[1] += len;
            if c.used.get() + IDLE_FRAMES <= now {
                out[2] += 1;
                out[3] += len;
            }
        }
    }
    out[4] = ORPHANS[0].load(Relaxed);
    out[5] = ORPHANS[1].load(Relaxed);
    out
}

/// Per frame, what the lists of shaders that read title memory by address
/// asked of the refreshes ([`ready`]): lists that looked over the numbered
/// copies, then copies and bytes brought up to date, and left out as idle.
static WHOLE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
const W_LISTS: usize = 0;
const W_REFRESHED: usize = 1;
const W_IDLE: usize = 3;

// SAFETY: the mappings are of buffers the struct owns; all access is under
// the mutex.
unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// What a draw binds.
pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    /// The view heap slot of the null view; copy `n`'s view is `n` further.
    pub(crate) base: u32,
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let make = |dwords: u64, what: &str| {
            let (buffer, data) = host.shared_buffer(crate::hostmem::Pool::Bind, dwords * 4)?;
            crate::host::name(&buffer, || format!("title memory by address: {what}"));
            // SAFETY: a fresh mapping of at least that many bytes.
            unsafe { std::ptr::write_bytes(data, 0, (dwords * 4) as usize) };
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            Some((buffer, data.cast::<u32>(), gpu))
        };
        tracing::debug!("title memory by address: a shader reads or writes through raw addresses");
        // The faults: in the PC's memory. Shaders store to them only for a
        // page that has no copy, and the host reads them once a frame (16
        // KiB; from the card's write-combined memory that is a read over the
        // bus).
        let fault_dwords = u64::from(MEMORY_FAULTS);
        let faults = make(fault_dwords, "faults")?;
        Some(Memory {
            directory: Directory { pages: vec![[0, 0]; MEMORY_PAGES as usize], published: None },
            faults,
            copies: Vec::new(),
            piece_numbers: Default::default(),
            withdrawals: 0,
            by_view: HashMap::new(),
            free: Vec::new(),
            handed: 0,
            heaps: HashMap::new(),
            frame: u64::MAX,
            now: crate::frame::current(),
            refused: Default::default(),
        })
    }

    /// Gives the page of `address` its copy, if it has none and the memory
    /// is the title's; why not, if it has none after. A page that has one is
    /// noted used this frame.
    fn map(&mut self, address: u64) -> Result<(), &'static str> {
        let page = address / PAGE;
        // The last entry stays empty: addresses past the directory read it.
        if page >= u64::from(MEMORY_PAGES) - 1 {
            return Err("past the directory");
        }
        let n = self.copy_number(page);
        if n != 0 {
            if let Some(Some(c)) = self.copies.get(usize::from(n) - 1) {
                c_used(c, self.now);
            }
            return Ok(());
        }
        let start = page * PAGE;
        // A shader's pointer, or a constant taken for an address, may be
        // anything: only memory the title has.
        if self.refused.contains(&page) {
            return Err("not the title's memory");
        }
        // A piece's address is no memory of the process's (`crate::pieces`).
        if !crate::pieces::holds(start, PAGE) && !crate::texture::committed(start as *const u8, PAGE as usize) {
            self.refused.insert(page);
            return Err("not the title's memory");
        }
        // The copy a root view at that address would get; a buffer that
        // ends inside the page is passed over for what holds all of it.
        let whole = |s: &Arc<Shadow>| s.offset_in(start).is_some_and(|_| s.left(start) >= PAGE);
        let Some(shadow) = crate::shadow::find(start, 1)
            .filter(whole)
            .or_else(|| crate::shadow::find(start, PAGE).filter(whole))
        else {
            return Err("no copy holds the page");
        };
        // SAFETY: a live buffer.
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return Err("its copy cannot be written by shaders");
        }
        let (section, piece) = if !crate::pieces::holds(start, PAGE) { (None, None) }
        else if let Some(Some(e)) = crate::pieces::range_lease(start, PAGE) {
            let (at, len) = page_section(e.interval(), shadow.span().0, start).ok_or("invalid piece section")?;
            if !e.covers(&shadow.buffer, at, len) || !e.number() { return Err("unavailable piece section"); }
            (Some((at, len)), Some(PieceSection::Full(Arc::downgrade(&e))))
        } else {
            let guard = crate::pieces::directory_page(start, &shadow.buffer).ok_or("no live child in page")?;
            (Some((start - shadow.span().0, PAGE)), Some(PieceSection::Edge(guard.incarnations().collect())))
        };
        let key = view_key(&shadow, section, piece.as_ref());
        let n = match self.by_view.get(&key) {
            Some(&n) => usize::from(n),
            None => {
                let Some(n) = self.number() else {
                    NO_NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            COPIES,
                            "title memory by address: no number left for another copy (none given back: every \
                             numbered copy was named in the last frames); its pages read zeros"
                        )
                    });
                    return Err("no number left for another copy");
                };
                self.handed += 1;
                self.by_view.insert(
                    key,
                    CopyNumber::try_from(n).expect("copy index is bounded by COPIES"),
                );
                // Every page the copy holds whole, not only the one asked
                // for: a structure is more than 64 KiB.
                // shortcut: a page of a title buffer inside this one that
                // has a copy of its own is given this copy too.
                let mut pages = Vec::new();
                let (first, len) = {
                    let (first, len) = shadow.span();
                    section.map_or((first, len), |(at, n)| (first + at, n))
                };
                let mut at = first.next_multiple_of(PAGE);
                while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                    if self.copy_number(at / PAGE) == 0 && (piece.is_some() || !crate::pieces::holds(at, PAGE)) {
                        self.fill(
                            at / PAGE,
                            CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES"),
                            (at - first) as u32,
                        );
                        pages.push((at / PAGE) as u32);
                    }
                    at += PAGE;
                }
                if piece.is_some() { self.piece_numbers.insert(n); }
                self.copies[n] = Some(Numbered {
                    piece,
                    shadow: shadow.clone(),
                    id: self.handed,
                    used: std::cell::Cell::new(self.now),
                    pages,
                    section,
                });
                n
            }
        };
        let offset = shadow.offset_in(start).unwrap_or(0) - section.map_or(0, |s| s.0);
        if self.copy_number(page) == 0 {
            self.fill(
                page,
                CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES"),
                offset as u32,
            );
            if let Some(Some(c)) = self.copies.get_mut(n) {
                c.pages.push(page as u32);
            }
        }
        if let Some(Some(c)) = self.copies.get(n) {
            c_used(c, self.now);
        }
        Ok(())
    }

    /// Copy number for a directory page (0: no copy).
    fn copy_number(&self, page: u64) -> CopyNumber {
        self.directory.pages[page as usize][0] as CopyNumber
    }

    fn fill(&mut self, page: u64, n: CopyNumber, offset: u32) {
        self.directory.set(page as usize, [u32::from(n), offset]);
    }

    fn empty(&mut self, page: u64) { self.directory.set(page as usize, [0; 2]); }

    /// A free number (index into `copies`, whose entry is then None): a
    /// new one while there are, else one given back, else the one whose
    /// copy was named longest ago, if that was [`IDLE_FRAMES`] or more ago.
    fn number(&mut self) -> Option<usize> {
        if let Some(n) = self.free.pop() {
            return Some(usize::from(n));
        }
        if self.copies.len() < COPIES as usize {
            self.copies.push(None);
            return Some(self.copies.len() - 1);
        }
        let n = self
            .copies
            .iter()
            .enumerate()
            .filter_map(|(n, c)| c.as_ref().map(|c| (n, c)))
            .filter(|(_, c)| c.used.get() + IDLE_FRAMES <= self.now)
            .min_by_key(|(_, c)| c.used.get())
            .map(|(n, _)| n)?;
        self.give_back(n);
        self.free.pop().map(usize::from)
    }

    /// Takes number `n` (an index) from its copy: the directory pages that
    /// show it are emptied (a shader that reaches one notes a fault), the
    /// view heaps' slots show the next copy given the number when they are
    /// next brought up to date, and the copy is let go by its other holders
    /// in their time.
    fn give_back(&mut self, n: usize) {
        drop(self.take_back(n));
    }

    /// [`Memory::give_back`], with the copy that had the number.
    fn take_back(&mut self, n: usize) -> Option<Numbered> {
        let c = self.copies.get_mut(n).and_then(Option::take)?;
        let number = CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES");
        for &page in &c.pages {
            if self.copy_number(u64::from(page)) == number {
                self.empty(u64::from(page));
            }
        }
        self.piece_numbers.remove(&n);
        self.by_view.remove(&c.key());
        self.free
            .push(CopyNumber::try_from(n).expect("copy index is bounded by COPIES"));
        GIVEN_BACK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(c)
    }

    /// Takes the numbers from the copies only this table still holds
    /// ([`orphaned`]) and gives the copies to the caller, who lets them go
    /// with the table's lock let go. A number was given back only for
    /// another copy once all [`COPIES`] were out: until then the copy of a
    /// buffer the title released long ago stayed here, with its host
    /// buffers, and no other holder was left to free it.
    fn orphans(&mut self) -> Vec<Arc<Shadow>> {
        let now = self.now;
        let numbers: Vec<usize> = self
            .copies
            .iter()
            .enumerate()
            .filter_map(|(n, c)| c.as_ref().map(|c| (n, c)))
            .filter(|(_, c)| orphaned(Arc::strong_count(&c.shadow), c.used.get(), now))
            .map(|(n, _)| n)
            .collect();
        let gone: Vec<Arc<Shadow>> = numbers.into_iter().filter_map(|n| self.take_back(n)).map(|c| c.shadow).collect();
        if !gone.is_empty() {
            // No number was handed out, but the view heaps' slots of these
            // show the null view from their next look on (`ready`): a slot
            // keeps the buffer it views.
            self.handed += 1;
            ORPHANS[0].fetch_add(gone.len() as u64, std::sync::atomic::Ordering::Relaxed);
            ORPHANS[1].fetch_add(gone.iter().map(|s| s.span().1).sum::<u64>(), std::sync::atomic::Ordering::Relaxed);
        }
        gone
    }

    /// Authoring records are weak; a published run, not the directory cache,
    /// owns its children. Only revisit piece numbers after a withdrawal.
    fn withdraw(&mut self) {
        let epoch = crate::pieces::withdrawals();
        if self.withdrawals == epoch { return; }
        self.withdrawals = epoch;
        let mut stale = Vec::new();
        let mut remap = Vec::new();
        for &n in &self.piece_numbers {
            let c = self.copies[n].as_ref().unwrap();
            match c.piece.as_ref().unwrap() {
                PieceSection::Full(e) if e.upgrade().is_some_and(|e| e.published()) => continue,
                PieceSection::Edge(ids) => {
                    let page = c.span().0;
                    if let Some(guard) = crate::pieces::directory_page(page, &c.shadow.buffer) {
                        if guard.incarnations().eq(ids.iter().copied()) { continue; }
                        // The page still has data. Resolve its new layout, not
                        // merely the fact that *some* child occupies it.
                        remap.push(page);
                    }
                }
                _ => (),
            }
            stale.push(n);
        }
        if !stale.is_empty() { self.handed += 1; }
        for n in stale { self.give_back(n); }
        for page in remap { let _ = self.map(page); }
    }

    /// The pages shaders found empty since the last frame: each gets its
    /// copy now.
    fn take_faults(&mut self) {
        let mut pages = Vec::new();
        for i in 1..MEMORY_FAULTS as usize {
            // SAFETY: inside the faults' mapping; the GPU may be writing, a
            // number missed now is written again next frame.
            let at = unsafe { self.faults.1.add(i) };
            // SAFETY: as above.
            let page = unsafe { at.read_volatile() };
            if page != 0 {
                pages.push(page);
                // SAFETY: as above.
                unsafe { at.write_volatile(0) };
            }
        }
        if !pages.is_empty() {
            // Hashed notes coalesce accesses. Never count map/name prefetch attempts here.
            SHADER_MISS_NOTES.fetch_add(pages.len() as u64, std::sync::atomic::Ordering::Relaxed);
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 50 {
                tracing::warn!(
                    pages = pages.len(),
                    first = format_args!("{:#x}", u64::from(pages[0]) * PAGE),
                    "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); the copies are made now"
                );
            }
        }
        for page in pages {
            let _ = self.map(u64::from(page) * PAGE);
        }
    }

    /// What a dispatch names: the copy around `address` and the 4 MiB
    /// after it.
    fn name(&mut self, address: u64) {
        let _ = self.map(address);
        let _ = self.map((address & !(CELL - 1)) + CELL);
    }
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
pub(crate) fn test_shader_miss_notes() -> u64 {
    memory().as_mut().unwrap().take_faults();
    SHADER_MISS_NOTES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Notes copy `c` named in frame `now`.
fn c_used(c: &Numbered, now: u64) {
    c.used.set(c.used.get().max(now));
}

fn memory() -> std::sync::MutexGuard<'static, Option<Memory>> {
    MEMORY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Drops the per-heap run record when a title descriptor heap's `HostHeap`
/// is destroyed (`crate::descriptor::Heap::drop`). Rare enough that the
/// lock is fine even when `MEMORY` was never made.
pub(crate) fn forget_heap(host: &HostHeap) {
    let gone = memory()
        .as_mut()
        .and_then(|m| m.heaps.remove(&host.generation()));
    drop(gone);
}

/// Where the directory is (diagnostics): 0 not made yet, 1 the PC's
/// memory, 2 the card's.
#[cfg(feature = "diagnostics")]
static DIRECTORY_ON_CARD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether the directory of title memory by address is in the PC's memory
/// (diagnostics; `None` before it is made).
#[cfg(feature = "diagnostics")]
pub(crate) fn directory_in_pc() -> Option<bool> {
    match DIRECTORY_ON_CARD.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// What a program that reads title memory by address may reach, for the
/// timing run's report on the slowest programs (diagnostics): the heaps of
/// the directory and the fault notes, and the numbered copies by
/// placement (how many, MB), with those named this frame apart.
#[cfg(feature = "diagnostics")]
pub(crate) fn where_text() -> String {
    let guard = memory();
    let Some(m) = guard.as_ref() else {
        return "directory not made yet".into();
    };
    let mut by: Vec<(&'static str, u64, u64, u64, u64)> = Vec::new();
    for c in m.copies.iter().flatten() {
        let (_, len) = c.span();
        let now = c.used.get() == m.now;
        let place = c.shadow.placement();
        match by.iter_mut().find(|b| b.0 == place) {
            Some(b) => {
                b.1 += 1;
                b.2 += len;
                b.3 += u64::from(now);
                b.4 += if now { len } else { 0 };
            }
            None => by.push((place, 1, len, u64::from(now), if now { len } else { 0 })),
        }
    }
    let copies: Vec<String> = by
        .iter()
        .map(|(p, n, len, n_now, len_now)| {
            format!("{p} {n} ({:.1} MB; named this frame {n_now}, {:.1} MB)", *len as f64 / 1e6, *len_now as f64 / 1e6)
        })
        .collect();
    format!(
        "directory {}, fault notes {}, numbered copies by placement: {}",
        m.directory.published.as_ref().map_or_else(|| "unpublished".into(), |(r, _)| crate::host::heap_kind(r)),
        crate::host::heap_kind(&m.faults.0),
        copies.join(", ")
    )
}

/// Copies numbered now, of them named in the last [`IDLE_FRAMES`] frames,
/// how many can be, and since the last call: numbers given back, pages
/// left without a copy for want of a number (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn numbered() -> (usize, usize, u32, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let (now, recent) = memory().as_ref().map_or((0, 0), |m| {
        let now = crate::frame::current();
        let live = m.copies.iter().flatten();
        (live.clone().count(), live.filter(|c| c.used.get() + IDLE_FRAMES > now).count())
    });
    (now, recent, COPIES, GIVEN_BACK.swap(0, Relaxed), NO_NUMBER.swap(0, Relaxed))
}

/// The report's line of title memory by address (diagnostics): the numbered copies and what
/// the lists of shaders that read it asked of the refreshes ([`WHOLE`]) since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    if memory().is_none() {
        return;
    }
    let (copies, recent, cap, given_back, no_number) = numbered();
    let w: [u64; 5] = std::array::from_fn(|i| WHOLE[i].swap(0, Relaxed));
    let per = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / frames / (1 << 20) as f64;
    tracing::debug!(
        "  title memory by address: numbered copies {copies} of {cap}, {recent} of them named in the last \
         {IDLE_FRAMES} frames; per frame {:.1} numbers given back, {:.1} pages left without a copy for want of a \
         number, {:.1} shader-reported miss notes, {:.1} lists looked over the numbered copies and brought {:.0} copies up to date ({:.1} MB), left \
         out {:.0} named by none in the last {IDLE_FRAMES} frames ({:.1} MB)",
        per(given_back),
        per(no_number),
        per(SHADER_MISS_NOTES.swap(0, Relaxed)),
        per(w[W_LISTS]),
        per(w[W_REFRESHED]),
        mb(w[W_REFRESHED + 1]),
        per(w[W_IDLE]),
        mb(w[W_IDLE + 1]),
    );
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name gets its copies (`addresses`: its root views;
/// `constants`: its root constants, see the module), every numbered copy
/// has its view in `heap`'s run and is brought up to date when `list` is
/// submitted (and, with `writes`, copied back after). None if the host
/// cannot hold it; the draw is then dropped.
pub(crate) fn ready(
    list: &HostList,
    heap: &Arc<HostHeap>,
    addresses: &[u64],
    constants: &[u32],
    writes: bool,
) -> Option<Ready> {
    // Declared before the table's guard: dropped after it.
    let mut let_go = LetGo(Vec::new());
    let mut guard = memory();
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    m.now = frame;
    m.withdraw();
    if m.frame != frame {
        m.frame = frame;
        m.refused.clear();
        m.take_faults();
        if orphans_let_go() {
            let_go.0.extend(m.orphans());
        }
    }
    for &address in addresses {
        m.name(address);
    }
    // A title address in two constants (low dword, then bits 32 to 39), or
    // in one in 256-byte units. A constant that only looks like one names
    // memory nothing reads; one that is not the title's memory is refused.
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0xFF).contains(&high)
            && c >= 0x1_0000
        {
            m.name(u64::from(c) | u64::from(high) << 32);
        }
        if c >= 0x0100_0000 {
            m.name(u64::from(c) << 8);
        }
    }
    // Both roots are captured under the authoring lock. An earlier recording
    // can still run after a page is cleared or a number is handed out again.
    let (image, directory) = m.directory.image(upload_directory)?;
    let directory = *directory;
    list.keep(image);
    let key = heap.generation();
    let run = match m.heaps.get(&key).and_then(std::sync::Weak::upgrade).filter(|r| r.handed == m.handed) {
        Some(run) => run,
        None => {
            let mut extents = Vec::new();
            let mut edges = Vec::new();
            for &n in &m.piece_numbers {
                let c = m.copies[n].as_mut()?;
                match c.piece.as_ref()? {
                    PieceSection::Full(e) => extents.push(e.upgrade().filter(|e| e.published())?),
                    PieceSection::Edge(ids) => {
                        let guard = crate::pieces::directory_page(c.span().0, &c.shadow.buffer)?;
                        // The previous run can retire and a sibling can be added
                        // to a gap without any withdrawal. Same one-page view,
                        // different leases: start a new hand-out in this slot.
                        if !guard.incarnations().eq(ids.iter().copied()) {
                            m.by_view.remove(&c.key());
                            c.piece = Some(PieceSection::Edge(guard.incarnations().collect()));
                            m.by_view.insert(c.key(), n as CopyNumber);
                            m.handed += 1;
                            c.id = m.handed;
                        }
                        edges.push(guard);
                    }
                }
            }
            let count = 1 + m.copies.len() as u32;
            let base = heap.dynamic(count)?;
            let run = HeapRun { arena: heap.clone(), base, count, handed: m.handed, _extents: extents, _edges: edges,
                _copies: m.copies.iter().flatten().map(|c| c.shadow.clone()).collect() };
            if !heap.null_raw_uav_at(base) { return None; }
            for (n, c) in m.copies.iter().enumerate() {
                let slot = base + 1 + n as u32;
                let wrote = match c {
                    Some(c) => heap.raw_uav_at(slot, &c.shadow.buffer, c.section.map_or(0, |s| s.0), c.span().1),
                    None => heap.null_raw_uav_at(slot),
                };
                if !wrote { return None; }
            }
            let run = Arc::new(run);
            m.heaps.insert(key, Arc::downgrade(&run));
            run
        }
    };
    let base = run.base;
    if list.first(Arc::as_ptr(&run) as usize) { list.hold(Box::new(run)); }
    const READ: usize = usize::MAX - 0x6d;
    let first_read = list.first_use(READ);
    // Each copy once per list, whichever list numbered it. The title records
    // its lists on several threads, so a copy can be numbered by another list
    // (or by the frame's fault notes) after this list's first dispatch: this
    // list's shaders reach it through the directory all the same, and a copy
    // it has not brought up to date, or not declared written, would be read
    // as it stands and its stores never looked for. Keyed by hand-out (a
    // number given back and handed out again is another copy), and looked
    // over only when numbers were handed out since the list last looked.
    // Keys: bits 63 and 62 set, then the kind in bits 61..59, apart from
    // textures' and the others'.
    //
    // Not every numbered copy: not one nothing named in the last
    // [`IDLE_FRAMES`] frames (by a root view, a constant or a fault). Before,
    // every list with such a shader brought all of them up to date: the 1,023
    // copies of one run, over 4 GB a list, most of the 31 GB a frame asked of
    // the refreshes.
    // shortcut: a shader that reaches a page of an idle copy through a
    // pointer it read (no root view, no constant, no fault: the page has its
    // copy) reads it as it stands; the copy is brought up to date again once
    // something names it.
    let key = |kind: usize, value: u64| 3 << 62 | kind << 59 | (value as usize & ((1 << 59) - 1));
    let looks = [(0, 2, true), (1, 3, writes)];
    let now = m.now;
    for (epoch, each, wanted) in looks {
        if !wanted || !list.first_use(key(epoch, m.handed)) {
            continue;
        }
        let count = |w: usize, bytes: u64| {
            WHOLE[w].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            WHOLE[w + 1].fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        };
        if each == 2 {
            WHOLE[W_LISTS].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        for c in m.copies.iter().flatten() {
            if !list.first_use(key(each, c.id)) {
                continue;
            }
            let (start, len) = c.span();
            if c.used.get() + IDLE_FRAMES <= now {
                if each == 2 {
                    count(W_IDLE, len);
                }
                continue;
            }
            if each == 2 {
                count(W_REFRESHED, len);
                c.shadow.refresh(list, start, len, Ask::sizeless(Who::RtWhole));
            } else if c.shadow.uploaded() {
                // A buffer object the title made for the CPU to write and the
                // GPU to read: that a program storing by address could reach
                // its copy through the directory is not a write of it
                // (counted).
                crate::bufobj::directory_declared();
            } else {
                c.shadow.gpu_writes(list, start, len);
            }
        }
    }
    if first_read {
        list.keep(&m.faults.0);
    }
    Some(Ready { directory, faults: m.faults.2, base })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_numbers_do_not_alias_a_new_span_or_child_generation() {
        let key = |bytes, owner| ViewKey { parent: 1, offset: 0, bytes, owner };
        let numbers = HashMap::from([
            (key(PAGE, ViewOwner::Edge(Arc::from([5, 3]))), 1),
            (key(PAGE, ViewOwner::Full(7)), 2),
            (key(2 * PAGE, ViewOwner::Full(7)), 3),
        ]);
        assert_eq!(numbers.get(&key(PAGE, ViewOwner::Edge(Arc::from([5, 3])))), Some(&1));
        assert_eq!(numbers.get(&key(PAGE, ViewOwner::Edge(Arc::from([6, 3])))), None);
        assert_eq!(numbers.get(&key(PAGE, ViewOwner::Full(8))), None);
        assert_eq!(numbers.get(&key(PAGE, ViewOwner::Full(7))), Some(&2));
        assert_eq!(numbers.get(&key(2 * PAGE, ViewOwner::Full(7))), Some(&3));
    }

    #[test]
    fn interior_sections_stop_before_pages_that_need_shared_ownership() {
        let parent = 2 * SECTION;
        let child = (parent + 256, 3 * PAGE);
        assert_eq!(page_section(child, parent, parent), None);
        assert_eq!(page_section(child, parent, parent + PAGE), Some((PAGE, 2 * PAGE)));
        assert_eq!(page_section(child, parent, parent + 3 * PAGE), None);
        assert_eq!(page_section((parent + SECTION - PAGE, 2 * PAGE), parent, parent + SECTION), Some((SECTION, PAGE)));
    }

    #[test]
    fn a_replayed_directory_keeps_both_the_number_and_offset_it_published() {
        let mut d = Directory { pages: vec![[0, 0]], published: None };
        d.set(0, [1, 64]);
        let old = d.image(|p| Some(Arc::<[[u32; 2]]>::from(p))).unwrap().clone();
        d.set(0, [1, 64]);
        assert!(Arc::ptr_eq(&old, d.image(|_| panic!("unchanged mapping republished")).unwrap()));
        d.set(0, [1, 128]); // same number, different page offset
        assert!(d.image(|_| None).is_none()); // allocation failure is not a cache hit
        assert_eq!(&**d.image(|p| Some(Arc::from(p))).unwrap(), &[[1, 128]][..]);
        d.set(0, [0, 0]);
        assert_eq!(&*old, &[[1, 64]]);
    }

    /// A numbered copy another holder still has (the table that hands it
    /// out, a list that reads it) keeps its number however long ago it was
    /// named: its pages stay as shaders reach them.
    #[test]
    fn a_numbered_copy_another_holder_has_keeps_its_number() {
        for holders in [2, 3, 64] {
            assert!(!orphaned(holders, 0, 0), "{holders} holders, named this frame");
            assert!(!orphaned(holders, 0, IDLE_FRAMES), "{holders} holders, idle");
            assert!(!orphaned(holders, 0, u64::from(u32::MAX)), "{holders} holders, idle for a run");
        }
    }

    /// One only the table holds goes once nothing named it for
    /// [`IDLE_FRAMES`] frames, and not a frame earlier: the lists recorded
    /// while it was named have run by then.
    #[test]
    fn a_numbered_copy_only_the_table_holds_goes_once_idle() {
        let used = 100;
        for now in used..used + IDLE_FRAMES {
            assert!(!orphaned(1, used, now), "named in frame {used}, asked in frame {now}");
        }
        assert!(orphaned(1, used, used + IDLE_FRAMES));
        assert!(orphaned(1, used, used + 10 * IDLE_FRAMES));
        // Named in a frame after the one asked about (another thread moved
        // the frame on): not idle.
        assert!(!orphaned(1, used, used - 1));
    }
}
