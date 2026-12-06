//! Virtual memory: `VirtualAlloc` and friends on mmap/mprotect/madvise,
//! sections on memfds, placeholders as `PROT_NONE` reservations, and
//! `VirtualQuery` on the kernel's own map (`PROCMAP_QUERY`, Linux 6.11;
//! `/proc/self/maps` before that).
//!
//! What this crate allocated is kept in a table (base, size, kind), which
//! gives `VirtualQuery` its allocation bases and `VirtualFree` and
//! `UnmapViewOfFile` their sizes. Memory the host process mapped itself is
//! answered from the kernel's map alone. Linux has no "reserved but not
//! committed" state: a `PROT_NONE` mapping is reported `MEM_RESERVE`, so
//! committed `PAGE_NOACCESS` memory reads as reserved, except pages made so
//! by `VirtualProtect` here, which are kept in a set of their own.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS};

use crate::handles::{self, Object};
use crate::{
    BOOL, ERROR_ACCESS_DENIED, ERROR_FILE_INVALID, ERROR_INVALID_ADDRESS, ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER,
    ERROR_NOT_LOCKED, ERROR_PARTIAL_COPY, FALSE, HANDLE, TRUE, errno_error, fail,
};

pub const PAGE: usize = 4096;
/// Windows' allocation granularity: allocations and views start on it.
pub const GRANULARITY: usize = 64 << 10;

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_REPLACE_PLACEHOLDER: u32 = 0x4000;
const MEM_RESERVE_PLACEHOLDER: u32 = 0x40000;
const MEM_RESET: u32 = 0x80000;
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const MEM_TOP_DOWN: u32 = 0x10_0000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;
const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;
const MEM_PRESERVE_PLACEHOLDER: u32 = 0x2;
const MEM_FREE: u32 = 0x10000;
const MEM_PRIVATE: u32 = 0x20000;
const MEM_MAPPED: u32 = 0x40000;
const MEM_IMAGE: u32 = 0x100_0000;

const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_WRITECOPY: u32 = 0x08;
const PAGE_EXECUTE: u32 = 0x10;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
const PAGE_GUARD: u32 = 0x100;
/// `PAGE_NOCACHE` and `PAGE_WRITECOMBINE`: no meaning for host memory here.
const PAGE_CACHING: u32 = 0x200 | 0x400;

const SEC_IMAGE: u32 = 0x100_0000;
const SEC_RESERVE: u32 = 0x400_0000;
const SEC_LARGE_PAGES: u32 = 0x8000_0000;

const FILE_MAP_COPY: u32 = 0x1;
const FILE_MAP_WRITE: u32 = 0x2;
const FILE_MAP_EXECUTE: u32 = 0x20;

/// The `PROT_*` bits of a `PAGE_*` protection; `None` for one this crate
/// cannot give (guard pages).
pub fn prot_of(protect: u32) -> Option<i32> {
    if protect & PAGE_GUARD != 0 {
        return None;
    }
    Some(match protect & !PAGE_CACHING {
        PAGE_NOACCESS => libc::PROT_NONE,
        PAGE_READONLY => libc::PROT_READ,
        PAGE_READWRITE | PAGE_WRITECOPY => libc::PROT_READ | libc::PROT_WRITE,
        PAGE_EXECUTE => libc::PROT_EXEC,
        PAGE_EXECUTE_READ => libc::PROT_READ | libc::PROT_EXEC,
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
        _ => return None,
    })
}

/// The `PAGE_*` protection of `PROT_*`-like bits (read 1, write 2, exec 4).
pub fn protect_of(read: bool, write: bool, exec: bool) -> u32 {
    match (read, write, exec) {
        (false, false, false) => PAGE_NOACCESS,
        (_, true, false) => PAGE_READWRITE,
        (true, false, false) => PAGE_READONLY,
        (false, false, true) => PAGE_EXECUTE,
        (true, false, true) => PAGE_EXECUTE_READ,
        (_, true, true) => PAGE_EXECUTE_READWRITE,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `VirtualAlloc`'s private memory.
    Private { watched: bool },
    /// A placeholder reservation (`MEM_RESERVE_PLACEHOLDER`).
    Placeholder,
    /// A view of a section.
    View,
}

#[derive(Debug, Clone, Copy)]
struct Alloc {
    size: usize,
    kind: Kind,
    protect: u32,
    /// A view's section handle and offset (to note commits in a
    /// `SEC_RESERVE` section).
    section: Option<(usize, u64)>,
}

static ALLOCS: Mutex<BTreeMap<usize, Alloc>> = Mutex::new(BTreeMap::new());

fn allocs() -> std::sync::MutexGuard<'static, BTreeMap<usize, Alloc>> {
    ALLOCS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The allocation of ours holding `at`: its base and record.
fn holding(at: usize) -> Option<(usize, Alloc)> {
    let g = allocs();
    let (&base, &a) = g.range(..=at).next_back()?;
    (at < base + a.size).then_some((base, a))
}

fn round_up(n: usize, to: usize) -> usize {
    n.div_ceil(to) * to
}

/// Maps `len` bytes (a multiple of the page) at a 64 KiB boundary:
/// `PROT_NONE`, private anonymous, reserving no swap. At `at` exactly when
/// it is not null (failing if anything is there).
unsafe fn reserve(at: usize, len: usize) -> Option<usize> {
    // SAFETY (the whole function): fresh mappings of our own; MAP_FIXED
    // only over what the larger mapping just took.
    unsafe {
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
        if at != 0 {
            let p = libc::mmap(at as *mut c_void, len, libc::PROT_NONE, flags | libc::MAP_FIXED_NOREPLACE, -1, 0);
            if p == libc::MAP_FAILED {
                return None;
            }
            if p as usize != at {
                libc::munmap(p, len);
                return None;
            }
            return Some(at);
        }
        let p = libc::mmap(std::ptr::null_mut(), len + GRANULARITY, libc::PROT_NONE, flags, -1, 0);
        if p == libc::MAP_FAILED {
            return None;
        }
        let p = p as usize;
        let aligned = round_up(p, GRANULARITY);
        if aligned > p {
            libc::munmap(p as *mut c_void, aligned - p);
        }
        let tail = p + len + GRANULARITY - (aligned + len);
        if tail > 0 {
            libc::munmap((aligned + len) as *mut c_void, tail);
        }
        Some(aligned)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn VirtualAlloc(at: *const c_void, size: usize, kind: u32, protect: u32) -> *mut c_void {
    if size == 0 {
        return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
    }
    // Pages of memory the host manages are committed by the host, whatever
    // the protection.
    if kind & (MEM_COMMIT | MEM_RESERVE | MEM_RESET) == MEM_COMMIT
        && !at.is_null()
        && let Some(f) = crate::hooks::get().virtual_commit
        && let Some(answer) = f(at as usize, size, protect)
    {
        return match answer {
            Ok(()) => (at as usize / PAGE * PAGE) as *mut c_void,
            Err(code) => fail(code, std::ptr::null_mut()),
        };
    }
    let Some(prot) = prot_of(protect) else {
        crate::unsupported!("VirtualAlloc with guard pages");
        return std::ptr::null_mut();
    };
    if kind & MEM_RESET != 0 {
        // The pages' contents may go; they stay committed.
        let start = at as usize / PAGE * PAGE;
        let end = round_up(at as usize + size, PAGE);
        // SAFETY: the caller's committed pages.
        unsafe { libc::madvise(start as *mut c_void, end - start, libc::MADV_FREE) };
        return at as *mut c_void;
    }
    if kind & MEM_RESERVE != 0 {
        let len = round_up(size, PAGE);
        let want = at as usize / GRANULARITY * GRANULARITY;
        // SAFETY: a fresh mapping.
        let Some(base) = (unsafe { reserve(want, len) }) else {
            return fail(if want != 0 { ERROR_INVALID_ADDRESS } else { errno_error() }, std::ptr::null_mut());
        };
        let watched = kind & MEM_WRITE_WATCH != 0;
        if watched && !crate::writewatch::register(base, len) {
            // SAFETY: the mapping just made.
            unsafe { libc::munmap(base as *mut c_void, len) };
            return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
        }
        // SAFETY: our own mapping.
        if kind & MEM_COMMIT != 0 && unsafe { libc::mprotect(base as *mut c_void, len, prot) } != 0 {
            let e = errno_error();
            // SAFETY: as above.
            unsafe { libc::munmap(base as *mut c_void, len) };
            return fail(e, std::ptr::null_mut());
        }
        no_access(base, base + len, false);
        allocs().insert(base, Alloc { size: len, kind: Kind::Private { watched }, protect, section: None });
        return base as *mut c_void;
    }
    if kind & MEM_COMMIT != 0 {
        if at.is_null() {
            return fail(ERROR_INVALID_ADDRESS, std::ptr::null_mut());
        }
        let start = at as usize / PAGE * PAGE;
        let end = round_up(at as usize + size, PAGE);
        // SAFETY: the caller's reservation; the kernel checks it is mapped.
        if unsafe { libc::mprotect(start as *mut c_void, end - start, prot) } != 0 {
            return fail(ERROR_INVALID_ADDRESS, std::ptr::null_mut());
        }
        no_access(start, end, protect & 0xFF == PAGE_NOACCESS);
        // Pages of a reserved section's view: committed in the section.
        if let Some((b, Alloc { section: Some((h, offset)), .. })) = holding(start) {
            let (s, e) = (offset + (start - b) as u64, offset + (end - b) as u64);
            handles::with(h as HANDLE, |o| {
                if let Object::Mapping { reserve: true, committed, .. } = o {
                    committed.push((s, e));
                }
            });
        }
        return start as *mut c_void;
    }
    fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut())
}

/// `MEM_ADDRESS_REQUIREMENTS`'s bounds `(lowest start, highest end, alignment)`
/// if those are the only extended parameters given (type 1).
unsafe fn address_requirements(parameters: *mut c_void, count: u32) -> Option<(usize, usize, usize)> {
    // MEM_EXTENDED_PARAMETER: a type in the low 8 bits of a word, then a
    // pointer (16 bytes); MEM_ADDRESS_REQUIREMENTS: three words.
    let mut found = None;
    for i in 0..count as usize {
        // SAFETY: the caller's parameters.
        let (kind, pointer) = unsafe {
            let p = parameters.cast::<u64>().add(2 * i);
            (p.read() & 0xff, p.add(1).read() as usize)
        };
        match kind {
            0 => {}
            1 if pointer != 0 => {
                // SAFETY: the structure the parameter points at.
                let r = unsafe { std::slice::from_raw_parts(pointer as *const usize, 3) };
                let high = if r[1] == 0 { usize::MAX } else { r[1] };
                found = Some((r[0], high, r[2]));
            }
            _ => return None,
        }
    }
    found
}

/// The first stretch of `len` bytes no mapping of the process holds that lies
/// within `(lowest, highest end, alignment)` (`/proc/self/maps`), at the
/// allocation granularity at least; with `top_down` (`MEM_TOP_DOWN`) the
/// highest such stretch instead.
fn free_stretch(bounds: (usize, usize, usize), len: usize, top_down: bool) -> Option<usize> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    let mut taken: Vec<(usize, usize)> = maps
        .lines()
        .filter_map(|l| {
            let (a, b) = l.split_whitespace().next()?.split_once('-')?;
            Some((usize::from_str_radix(a, 16).ok()?, usize::from_str_radix(b, 16).ok()?))
        })
        .collect();
    taken.sort_unstable();
    if top_down { stretch_from_top(&taken, bounds, len) } else { stretch_from_bottom(&taken, bounds, len) }
}

/// [`free_stretch`] from the top: the highest `len` bytes, aligned, between
/// the sorted mappings `taken` within `(low, high, align)`.
fn stretch_from_top(taken: &[(usize, usize)], (low, high, align): (usize, usize, usize), len: usize) -> Option<usize> {
    let align = align.max(GRANULARITY);
    let low = round_up(low.max(GRANULARITY), align);
    // The free stretches, highest first: from the end of each mapping (or `low`) to the
    // start of the next one (or past `high`).
    let mut end = high.checked_add(1)?;
    for &(start, stop) in taken.iter().rev() {
        if start >= end {
            continue;
        }
        let from = stop.max(low);
        if let Some(at) = end.checked_sub(len).map(|a| a / align * align)
            && at >= from
        {
            return Some(at);
        }
        if stop <= low {
            return None;
        }
        end = end.min(start);
    }
    end.checked_sub(len).map(|a| a / align * align).filter(|&at| at >= low)
}

fn stretch_from_bottom(taken: &[(usize, usize)], (low, high, align): (usize, usize, usize), len: usize) -> Option<usize> {
    let align = align.max(GRANULARITY);
    let mut at = round_up(low.max(GRANULARITY), align);
    for &(start, end) in taken {
        if end <= at {
            continue;
        }
        if start >= at.checked_add(len)? {
            break;
        }
        at = round_up(end, align);
    }
    (at.checked_add(len)? - 1 <= high).then_some(at)
}

/// `VirtualAlloc2`: placeholders, and private memory in place of one;
/// of the extended parameters, address bounds (NUMA nodes and the rest
/// are not taken).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn VirtualAlloc2(
    process: HANDLE,
    at: *const c_void,
    size: usize,
    kind: u32,
    protect: u32,
    parameters: *mut c_void,
    count: u32,
) -> *mut c_void {
    if !process.is_null() && !handles::is_current_process(process) {
        crate::unsupported!("VirtualAlloc2 in another process");
        return std::ptr::null_mut();
    }
    if !parameters.is_null() && count != 0 {
        // Address bounds alone (`MemExtendedParameterAddressRequirements`):
        // the first free stretch inside them, then as if it was asked for.
        // SAFETY: the caller's `count` parameters.
        let Some(bounds) = (unsafe { address_requirements(parameters, count) }) else {
            crate::unsupported!("VirtualAlloc2's extended parameters other than address bounds");
            return std::ptr::null_mut();
        };
        if !at.is_null() {
            return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
        }
        let len = round_up(size, GRANULARITY);
        // Another thread may map the stretch first: a few looks.
        for _ in 0..8 {
            let Some(found) = free_stretch(bounds, len, kind & MEM_TOP_DOWN != 0) else { break };
            // SAFETY: as the caller's call, at that address.
            let p = unsafe { VirtualAlloc2(process, found as *const c_void, size, kind, protect, std::ptr::null_mut(), 0) };
            if !p.is_null() {
                return p;
            }
        }
        return fail(crate::ERROR_NOT_ENOUGH_MEMORY, std::ptr::null_mut());
    }
    if kind & MEM_RESERVE_PLACEHOLDER != 0 {
        if kind & MEM_RESERVE == 0 || protect != PAGE_NOACCESS || size == 0 {
            return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
        }
        let len = round_up(size, GRANULARITY);
        // SAFETY: a fresh mapping.
        let Some(base) = (unsafe { reserve(at as usize, len) }) else {
            return fail(ERROR_INVALID_ADDRESS, std::ptr::null_mut());
        };
        allocs().insert(base, Alloc { size: len, kind: Kind::Placeholder, protect: PAGE_NOACCESS, section: None });
        return base as *mut c_void;
    }
    if kind & MEM_REPLACE_PLACEHOLDER != 0 {
        let base = at as usize;
        let Some(prot) = prot_of(protect) else {
            return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
        };
        let mut g = allocs();
        match g.get(&base) {
            Some(a) if a.kind == Kind::Placeholder && a.size == size => {}
            _ => return fail(ERROR_INVALID_ADDRESS, std::ptr::null_mut()),
        }
        let commit = kind & MEM_COMMIT != 0;
        // SAFETY: over our placeholder, exactly.
        let p = unsafe {
            libc::mmap(
                base as *mut c_void,
                size,
                if commit { prot } else { libc::PROT_NONE },
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return fail(errno_error(), std::ptr::null_mut());
        }
        let watched = kind & MEM_WRITE_WATCH != 0 && crate::writewatch::register(base, size);
        g.insert(base, Alloc { size, kind: Kind::Private { watched }, protect, section: None });
        return base as *mut c_void;
    }
    // SAFETY: as `VirtualAlloc`.
    unsafe { VirtualAlloc(at, size, kind, protect) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn VirtualFree(at: *mut c_void, size: usize, kind: u32) -> BOOL {
    let base = at as usize;
    if kind & MEM_DECOMMIT != 0 {
        // Pages of memory the host manages are decommitted by the host.
        if let Some(f) = crate::hooks::get().virtual_decommit
            && let Some(answer) = f(base, size)
        {
            return match answer {
                Ok(()) => TRUE,
                Err(code) => fail(code, FALSE),
            };
        }
        if size == 0 {
            let Some((b, a)) = holding(base) else {
                return fail(ERROR_INVALID_ADDRESS, FALSE);
            };
            // SAFETY: our own allocation.
            return unsafe { decommit(b, a.size) };
        }
        let start = base / PAGE * PAGE;
        let end = round_up(base + size, PAGE);
        // SAFETY: the caller's pages.
        return unsafe { decommit(start, end - start) };
    }
    if kind & MEM_RELEASE == 0 {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    if kind & MEM_PRESERVE_PLACEHOLDER != 0 {
        // Splits a placeholder: `[base, base + size)`, anywhere in it,
        // becomes one of its own. Linux mappings need no splitting; only
        // the table does.
        let Some((b, a)) = holding(base) else {
            return fail(ERROR_INVALID_ADDRESS, FALSE);
        };
        let end = base.wrapping_add(size);
        if a.kind != Kind::Placeholder || size == 0 || end > b + a.size || !base.is_multiple_of(GRANULARITY) || !size.is_multiple_of(GRANULARITY) {
            return fail(ERROR_INVALID_PARAMETER, FALSE);
        }
        let mut g = allocs();
        if base > b {
            g.insert(b, Alloc { size: base - b, ..a });
        }
        g.insert(base, Alloc { size, ..a });
        if end < b + a.size {
            g.insert(end, Alloc { size: b + a.size - end, ..a });
        }
        return TRUE;
    }
    let mut g = allocs();
    let Some(&a) = g.get(&base) else {
        return fail(ERROR_INVALID_ADDRESS, FALSE);
    };
    if kind & MEM_COALESCE_PLACEHOLDERS != 0 {
        // Joins the placeholders of `[base, base + size)` into one.
        if a.kind != Kind::Placeholder {
            return fail(ERROR_INVALID_PARAMETER, FALSE);
        }
        let mut end = base + a.size;
        while end < base + size {
            match g.get(&end) {
                Some(&b) if b.kind == Kind::Placeholder => {
                    g.remove(&end);
                    end += b.size;
                }
                _ => return fail(ERROR_INVALID_PARAMETER, FALSE),
            }
        }
        g.insert(base, Alloc { size: end - base, ..a });
        return TRUE;
    }
    if size != 0 || a.kind == Kind::View {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    g.remove(&base);
    drop(g);
    if let Kind::Private { watched: true } = a.kind {
        crate::writewatch::unregister(base, a.size);
    }
    // SAFETY: our own allocation, released whole.
    unsafe { libc::munmap(at, a.size) };
    no_access(base, base + a.size, false);
    TRUE
}

/// Drops the pages' contents and makes them inaccessible, keeping the
/// mapping (and any write watching of it).
unsafe fn decommit(start: usize, len: usize) -> BOOL {
    // SAFETY: the caller's pages.
    unsafe {
        if libc::mprotect(start as *mut c_void, len, libc::PROT_NONE) != 0 {
            return fail(ERROR_INVALID_ADDRESS, FALSE);
        }
        libc::madvise(start as *mut c_void, len, libc::MADV_DONTNEED);
    }
    no_access(start, start + len, false);
    TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn VirtualProtect(at: *const c_void, size: usize, protect: u32, old: *mut u32) -> BOOL {
    if let Some(f) = crate::hooks::get().virtual_protect
        && let Some(answer) = f(at as usize, size, protect)
    {
        return match answer {
            Ok(before) => {
                if !old.is_null() {
                    // SAFETY: the caller's out pointer.
                    unsafe { *old = before };
                }
                TRUE
            }
            Err(e) => fail(e, FALSE),
        };
    }
    let Some(prot) = prot_of(protect) else {
        crate::unsupported!("VirtualProtect to guard pages");
        return FALSE;
    };
    if old.is_null() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    let start = at as usize / PAGE * PAGE;
    let end = round_up(at as usize + size.max(1), PAGE);
    // As on Windows, every page of the range must be committed (here: not
    // PROT_NONE, which is how reserved pages are mapped).
    let Some(before) = query(start).filter(|q| q.state == MEM_COMMIT) else {
        return fail(ERROR_INVALID_ADDRESS, FALSE);
    };
    let mut at = start + before.size;
    while at < end {
        match query(at) {
            Some(r) if r.state == MEM_COMMIT => at += r.size,
            _ => return fail(ERROR_INVALID_ADDRESS, FALSE),
        }
    }
    // SAFETY: the caller's pages; the kernel checks them.
    if unsafe { libc::mprotect(start as *mut c_void, end - start, prot) } != 0 {
        return fail(errno_error(), FALSE);
    }
    no_access(start, end, protect & 0xFF == PAGE_NOACCESS);
    // SAFETY: the caller's out pointer.
    unsafe { *old = before.protect };
    TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn VirtualProtectEx(process: HANDLE, at: *const c_void, size: usize, protect: u32, old: *mut u32) -> BOOL {
    if !handles::is_current_process(process) {
        crate::unsupported!("VirtualProtectEx in another process");
        return FALSE;
    }
    // SAFETY: as `VirtualProtect`.
    unsafe { VirtualProtect(at, size, protect, old) }
}

/// The kernel's mapping holding `at` or the next above it.
#[derive(Debug, Clone, Copy)]
struct Vma {
    start: usize,
    end: usize,
    read: bool,
    write: bool,
    exec: bool,
    shared: bool,
    file: bool,
}

#[repr(C)]
#[derive(Default)]
struct ProcmapQuery {
    size: u64,
    query_flags: u64,
    query_addr: u64,
    vma_start: u64,
    vma_end: u64,
    vma_flags: u64,
    vma_page_size: u64,
    vma_offset: u64,
    inode: u64,
    dev_major: u32,
    dev_minor: u32,
    vma_name_size: u32,
    build_id_size: u32,
    vma_name_addr: u64,
    build_id_addr: u64,
}

const PROCMAP_QUERY: libc::c_ulong = 0xC068_6611;
const PROCMAP_QUERY_COVERING_OR_NEXT_VMA: u64 = 0x10;

/// `/proc/self/maps`, opened once (before any signal handler needs it:
/// [`prepare`]); -2 where `PROCMAP_QUERY` is not there.
static MAPS: AtomicI32 = AtomicI32::new(-1);

/// Opens what `VirtualQuery` reads, so that a signal handler's first query
/// does not.
pub fn prepare() {
    if MAPS.load(Ordering::Acquire) == -1 {
        // SAFETY: a plain open.
        let fd = unsafe { libc::open(c"/proc/self/maps".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if MAPS.compare_exchange(-1, if fd < 0 { -2 } else { fd }, Ordering::AcqRel, Ordering::Acquire).is_err() && fd >= 0 {
            // SAFETY: ours, unneeded.
            unsafe { libc::close(fd) };
        }
    }
}

fn vma(at: usize) -> Option<Vma> {
    prepare();
    let fd = MAPS.load(Ordering::Acquire);
    if fd >= 0 {
        let mut q = ProcmapQuery {
            size: size_of::<ProcmapQuery>() as u64,
            query_flags: PROCMAP_QUERY_COVERING_OR_NEXT_VMA,
            query_addr: at as u64,
            ..Default::default()
        };
        // SAFETY: our query structure.
        let r = unsafe { libc::ioctl(fd, PROCMAP_QUERY, &mut q) };
        if r == 0 {
            return Some(Vma {
                start: q.vma_start as usize,
                end: q.vma_end as usize,
                read: q.vma_flags & 1 != 0,
                write: q.vma_flags & 2 != 0,
                exec: q.vma_flags & 4 != 0,
                shared: q.vma_flags & 8 != 0,
                file: q.inode != 0,
            });
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            return None;
        }
    }
    vma_from_text(at)
}

/// [`vma`] from the text of `/proc/self/maps` (older kernels).
fn vma_from_text(at: usize) -> Option<Vma> {
    let text = std::fs::read_to_string("/proc/self/maps").ok()?;
    for line in text.lines() {
        let mut f = line.split_whitespace();
        let range = f.next()?;
        let perms = f.next()?.as_bytes();
        let (_, _, inode) = (f.next(), f.next(), f.next().unwrap_or("0"));
        let (s, e) = range.split_once('-')?;
        let (s, e) = (usize::from_str_radix(s, 16).ok()?, usize::from_str_radix(e, 16).ok()?);
        if e > at {
            return Some(Vma {
                start: s,
                end: e,
                read: perms[0] == b'r',
                write: perms[1] == b'w',
                exec: perms[2] == b'x',
                shared: perms[3] == b's',
                file: inode != "0",
            });
        }
    }
    None
}

/// What `VirtualQuery` answers for `at`.
#[derive(Debug, Clone, Copy)]
pub struct Region {
    pub base: usize,
    pub size: usize,
    pub allocation_base: usize,
    pub allocation_protect: u32,
    pub state: u32,
    pub protect: u32,
    pub kind: u32,
}

/// The highest address a program may use, as Windows on x64 says it.
pub const MAX_ADDRESS: usize = 0x7FFF_FFFE_FFFF;

/// Pages made inaccessible by [`VirtualProtect`]`(PAGE_NOACCESS)` here, by page number: they
/// stay committed, as on Windows, though the kernel's mapping shows them `PROT_NONE` as it shows
/// reserved pages ([`query`] tells them apart by this). Any other protection, a commit, a
/// decommit, a release or a new reservation over them takes them out.
static NO_ACCESS: Mutex<std::collections::BTreeSet<usize>> = Mutex::new(std::collections::BTreeSet::new());
/// Whether [`NO_ACCESS`] holds any page (no lock for most questions).
static ANY_NO_ACCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `[start, end)` (whole pages) is made inaccessible, committed (`on`), or is not any more.
fn no_access(start: usize, end: usize, on: bool) {
    if !on && !ANY_NO_ACCESS.load(Ordering::Acquire) {
        return;
    }
    let mut set = NO_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if on {
        set.extend(first..last);
    } else {
        let gone: Vec<usize> = set.range(first..last).copied().collect();
        for page in gone {
            set.remove(&page);
        }
    }
    ANY_NO_ACCESS.store(!set.is_empty(), Ordering::Release);
}

/// Of `[page, end)` (`page` a page's start, inside one `PROT_NONE` mapping): whether `page` is
/// committed and inaccessible ([`NO_ACCESS`]), and where the run of pages alike ends.
fn no_access_run(page: usize, end: usize) -> (bool, usize) {
    if !ANY_NO_ACCESS.load(Ordering::Acquire) {
        return (false, end);
    }
    let set = NO_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
    let first = page / PAGE;
    if set.contains(&first) {
        let mut next = first + 1;
        while next * PAGE < end && set.contains(&next) {
            next += 1;
        }
        (true, (next * PAGE).min(end))
    } else {
        let next = set.range(first..).next().map_or(end, |&p| p * PAGE);
        (false, next.min(end))
    }
}

pub fn query(at: usize) -> Option<Region> {
    if at > MAX_ADDRESS {
        return None;
    }
    let page = at / PAGE * PAGE;
    let ours = holding(page);
    let Some(v) = vma(page) else {
        return Some(Region {
            base: page,
            size: MAX_ADDRESS + 1 - page,
            allocation_base: 0,
            allocation_protect: 0,
            state: MEM_FREE,
            protect: PAGE_NOACCESS,
            kind: 0,
        });
    };
    if v.start > page {
        // A hole below the next mapping.
        return Some(Region {
            base: page,
            size: v.start - page,
            allocation_base: 0,
            allocation_protect: 0,
            state: MEM_FREE,
            protect: PAGE_NOACCESS,
            kind: 0,
        });
    }
    let mut end = v.end;
    let (allocation_base, allocation_protect, kind) = match ours {
        Some((b, a)) => {
            end = end.min(b + a.size);
            let kind = match a.kind {
                Kind::View => MEM_MAPPED,
                _ => MEM_PRIVATE,
            };
            (b, a.protect, kind)
        }
        None => {
            let kind = if v.shared {
                MEM_MAPPED
            } else if v.file {
                if v.exec { MEM_IMAGE } else { MEM_MAPPED }
            } else {
                MEM_PRIVATE
            };
            (v.start, protect_of(v.read, v.write, v.exec), kind)
        }
    };
    let none = !(v.read || v.write || v.exec);
    // Inaccessible pages made so by `VirtualProtect` are committed ([`NO_ACCESS`]).
    let (inaccessible, run_end) = if none { no_access_run(page, end) } else { (false, end) };
    Some(Region {
        base: page,
        size: run_end - page,
        allocation_base,
        allocation_protect,
        state: if none && !inaccessible { MEM_RESERVE } else { MEM_COMMIT },
        protect: if inaccessible {
            PAGE_NOACCESS
        } else if none {
            0
        } else {
            protect_of(v.read, v.write, v.exec)
        },
        kind,
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn VirtualQuery(at: *const c_void, out: *mut MEMORY_BASIC_INFORMATION, len: usize) -> usize {
    if out.is_null() || len < size_of::<MEMORY_BASIC_INFORMATION>() {
        return fail(crate::ERROR_INSUFFICIENT_BUFFER, 0);
    }
    if let Some(f) = crate::hooks::get().virtual_query
        && let Some(info) = f(at as usize)
    {
        // SAFETY: the caller's sized out pointer.
        unsafe { *out = info };
        return size_of::<MEMORY_BASIC_INFORMATION>();
    }
    let Some(r) = query(at as usize) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    // SAFETY: the caller's sized out pointer.
    unsafe {
        *out = MEMORY_BASIC_INFORMATION {
            BaseAddress: r.base as *mut c_void,
            AllocationBase: r.allocation_base as *mut c_void,
            AllocationProtect: r.allocation_protect,
            PartitionId: 0,
            RegionSize: r.size,
            State: r.state,
            Protect: r.protect,
            Type: r.kind,
        };
    }
    size_of::<MEMORY_BASIC_INFORMATION>()
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn VirtualQueryEx(process: HANDLE, at: *const c_void, out: *mut MEMORY_BASIC_INFORMATION, len: usize) -> usize {
    if !handles::is_current_process(process) {
        crate::unsupported!("VirtualQueryEx in another process");
        return 0;
    }
    // SAFETY: as `VirtualQuery`.
    unsafe { VirtualQuery(at, out, len) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn VirtualLock(at: *const c_void, size: usize) -> BOOL {
    // SAFETY: the kernel checks the range.
    if unsafe { libc::mlock(at, size) } == 0 { TRUE } else { fail(errno_error(), FALSE) }
}

/// Unlocks the pages; pages that were not locked are let go from memory
/// (Windows takes them out of the working set) and the call fails with
/// `ERROR_NOT_LOCKED`, as there.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn VirtualUnlock(at: *const c_void, size: usize) -> BOOL {
    let start = at as usize / PAGE * PAGE;
    let end = round_up(at as usize + size, PAGE);
    // SAFETY: the kernel checks the range.
    unsafe {
        libc::munlock(start as *const c_void, end - start);
        libc::madvise(start as *mut c_void, end - start, libc::MADV_PAGEOUT);
    }
    fail(ERROR_NOT_LOCKED, FALSE)
}

// ---------------------------------------------------------------------
// Sections and views.
// ---------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateFileMappingW(
    file: HANDLE,
    _attributes: *const c_void,
    protect: u32,
    high: u32,
    low: u32,
    name: *const u16,
) -> HANDLE {
    if !name.is_null() {
        crate::unsupported!("CreateFileMappingW with a name");
        return std::ptr::null_mut();
    }
    if protect & (SEC_IMAGE | SEC_LARGE_PAGES) != 0 {
        crate::unsupported!("CreateFileMappingW of an image or large pages");
        return std::ptr::null_mut();
    }
    let size = (u64::from(high) << 32) | u64::from(low);
    let writable = matches!(protect & 0xFF, PAGE_READWRITE | PAGE_EXECUTE_READWRITE);
    // SEC_COMMIT and SEC_RESERVE alike: a memfd's pages come on first touch.
    if file as isize == -1 {
        if size == 0 {
            return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
        }
        // SAFETY: plain system calls on a descriptor of our own.
        unsafe {
            let fd = libc::memfd_create(c"win32-section".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return fail(errno_error(), std::ptr::null_mut());
            }
            if libc::ftruncate(fd, size as i64) != 0 {
                let e = errno_error();
                libc::close(fd);
                return fail(e, std::ptr::null_mut());
            }
            let reserve = protect & SEC_RESERVE != 0;
            return handles::insert_fd(fd, Object::Mapping { size, reserve, committed: Vec::new() });
        }
    }
    // A file: its descriptor ([`crate::file_handle`]).
    let fd = file as isize as i32;
    // SAFETY: plain system calls; the duplicate is ours.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut st) != 0 {
            return fail(ERROR_INVALID_HANDLE, std::ptr::null_mut());
        }
        let len = st.st_size as u64;
        if size == 0 && len == 0 {
            return fail(ERROR_FILE_INVALID, std::ptr::null_mut());
        }
        if size > len {
            if !writable {
                return fail(ERROR_ACCESS_DENIED, std::ptr::null_mut());
            }
            if libc::ftruncate(fd, size as i64) != 0 {
                return fail(errno_error(), std::ptr::null_mut());
            }
        }
        let dup = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
        if dup < 0 {
            return fail(errno_error(), std::ptr::null_mut());
        }
        handles::insert_fd(dup, Object::Mapping { size: size.max(len), reserve: false, committed: Vec::new() })
    }
}

fn mapping_size(h: HANDLE) -> Option<u64> {
    match handles::get(h) {
        Some(Object::Mapping { size, .. }) => Some(size),
        _ => None,
    }
}

/// For a `SEC_RESERVE` section: its committed offset ranges.
fn reserved_section(h: HANDLE) -> Option<Vec<(u64, u64)>> {
    match handles::get(h) {
        Some(Object::Mapping { reserve: true, committed, .. }) => Some(committed),
        _ => None,
    }
}

/// Maps `len` bytes of section `h` from `offset` at `at` (0: anywhere on a
/// 64 KiB boundary; else exactly there, over what is there when `over`).
unsafe fn map_view(h: HANDLE, at: usize, offset: u64, len: usize, prot: i32, private: bool, over: bool) -> Option<usize> {
    let size = mapping_size(h)?;
    if offset >= size || !offset.is_multiple_of(GRANULARITY as u64) {
        return fail(ERROR_INVALID_PARAMETER, None);
    }
    let len = if len == 0 { (size - offset) as usize } else { len };
    let span = round_up(len, PAGE);
    let fd = handles::fd(h);
    let share = if private { libc::MAP_PRIVATE } else { libc::MAP_SHARED };
    // SAFETY: fresh mappings, MAP_FIXED only over our own reservation or
    // the caller's placeholder.
    unsafe {
        let base = if at == 0 {
            reserve(0, span)?
        } else if over {
            at
        } else {
            reserve(at, span)?
        };
        let reserved = reserved_section(h);
        let first = if reserved.is_some() { libc::PROT_NONE } else { prot };
        let p = libc::mmap(base as *mut c_void, span, first, share | libc::MAP_FIXED, fd, offset as i64);
        if p == libc::MAP_FAILED {
            let e = errno_error();
            if !over {
                libc::munmap(base as *mut c_void, span);
            }
            return fail(e, None);
        }
        // A reserved section's view: only its committed pages are there.
        for (s, e) in reserved.unwrap_or_default() {
            let (s, e) = (s.max(offset), e.min(offset + span as u64));
            if s < e {
                libc::mprotect((base + (s - offset) as usize) as *mut c_void, (e - s) as usize, prot);
            }
        }
        Some(base)
    }
}

fn view_prot(access: u32) -> (i32, bool) {
    let mut prot = libc::PROT_READ;
    if access & (FILE_MAP_WRITE | FILE_MAP_COPY) != 0 {
        prot |= libc::PROT_WRITE;
    }
    if access & FILE_MAP_EXECUTE != 0 {
        prot |= libc::PROT_EXEC;
    }
    (prot, access & FILE_MAP_COPY != 0 && access & FILE_MAP_WRITE == 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn MapViewOfFile(h: HANDLE, access: u32, high: u32, low: u32, len: usize) -> MEMORY_MAPPED_VIEW_ADDRESS {
    // SAFETY: as `MapViewOfFileEx`, anywhere.
    unsafe { MapViewOfFileEx(h, access, high, low, len, std::ptr::null()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn MapViewOfFileEx(
    h: HANDLE,
    access: u32,
    high: u32,
    low: u32,
    len: usize,
    at: *const c_void,
) -> MEMORY_MAPPED_VIEW_ADDRESS {
    let (prot, private) = view_prot(access);
    let offset = (u64::from(high) << 32) | u64::from(low);
    let Some(size) = mapping_size(h) else {
        return fail(ERROR_INVALID_HANDLE, MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() });
    };
    // SAFETY: see `map_view`.
    let Some(base) = (unsafe { map_view(h, at as usize, offset, len, prot, private, false) }) else {
        return MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() };
    };
    let span = round_up(if len == 0 { (size - offset) as usize } else { len }, PAGE);
    let protect = protect_of(true, prot & libc::PROT_WRITE != 0, prot & libc::PROT_EXEC != 0);
    allocs().insert(base, Alloc { size: span, kind: Kind::View, protect, section: Some((h as usize, offset)) });
    MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut c_void }
}

/// `MapViewOfFile3`: a view anywhere, at an address, or in place of a
/// placeholder of exactly its size (`MEM_REPLACE_PLACEHOLDER`).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn MapViewOfFile3(
    h: HANDLE,
    process: HANDLE,
    at: *const c_void,
    offset: u64,
    len: usize,
    kind: u32,
    protect: u32,
    parameters: *mut c_void,
    count: u32,
) -> MEMORY_MAPPED_VIEW_ADDRESS {
    let null = MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() };
    if !process.is_null() && !handles::is_current_process(process) {
        crate::unsupported!("MapViewOfFile3 in another process");
        return null;
    }
    if !parameters.is_null() && count != 0 {
        crate::unsupported!("MapViewOfFile3's extended parameters");
        return null;
    }
    let Some(prot) = prot_of(protect) else {
        return fail(ERROR_INVALID_PARAMETER, null);
    };
    let Some(size) = mapping_size(h) else {
        return fail(ERROR_INVALID_HANDLE, null);
    };
    let span = round_up(if len == 0 { size.saturating_sub(offset) as usize } else { len }, PAGE);
    let replace = kind & MEM_REPLACE_PLACEHOLDER != 0;
    let mut g = allocs();
    if replace {
        match g.get(&(at as usize)) {
            Some(a) if a.kind == Kind::Placeholder && a.size == span => {}
            _ => return fail(ERROR_INVALID_ADDRESS, null),
        }
    }
    let private = protect & 0xFF == PAGE_WRITECOPY || protect & 0xFF == PAGE_EXECUTE_WRITECOPY;
    // SAFETY: see `map_view`; a placeholder is replaced exactly.
    let Some(base) = (unsafe { map_view(h, at as usize, offset, span, prot, private, replace) }) else {
        return null;
    };
    g.insert(base, Alloc { size: span, kind: Kind::View, protect, section: Some((h as usize, offset)) });
    MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn UnmapViewOfFile(at: MEMORY_MAPPED_VIEW_ADDRESS) -> BOOL {
    // SAFETY: as `UnmapViewOfFile2`.
    unsafe { UnmapViewOfFile2(handles::CURRENT_PROCESS as HANDLE, at, 0) }
}

/// `UnmapViewOfFile2`; with `MEM_PRESERVE_PLACEHOLDER` the view's range
/// becomes a placeholder again.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn UnmapViewOfFile2(process: HANDLE, at: MEMORY_MAPPED_VIEW_ADDRESS, flags: u32) -> BOOL {
    if !handles::is_current_process(process) {
        crate::unsupported!("UnmapViewOfFile2 in another process");
        return FALSE;
    }
    let base = at.Value as usize;
    let mut g = allocs();
    let Some(&a) = g.get(&base).filter(|a| a.kind == Kind::View) else {
        return fail(ERROR_INVALID_ADDRESS, FALSE);
    };
    if flags & MEM_PRESERVE_PLACEHOLDER != 0 {
        // SAFETY: over our own view, exactly.
        let p = unsafe {
            libc::mmap(
                at.Value,
                a.size,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return fail(errno_error(), FALSE);
        }
        g.insert(base, Alloc { size: a.size, kind: Kind::Placeholder, protect: PAGE_NOACCESS, section: None });
        return TRUE;
    }
    g.remove(&base);
    // SAFETY: our own view, whole.
    unsafe { libc::munmap(at.Value, a.size) };
    TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FlushViewOfFile(at: *const c_void, len: usize) -> BOOL {
    let start = at as usize / PAGE * PAGE;
    let end = round_up(at as usize + len.max(1), PAGE);
    // SAFETY: the kernel checks the range.
    if unsafe { libc::msync(start as *mut c_void, end - start, libc::MS_ASYNC) } == 0 { TRUE } else { fail(errno_error(), FALSE) }
}

// ---------------------------------------------------------------------
// Write watching.
// ---------------------------------------------------------------------

const WRITE_WATCH_FLAG_RESET: u32 = 1;

/// `GetWriteWatch`: 0 on success, as Windows answers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetWriteWatch(
    flags: u32,
    at: *const c_void,
    size: usize,
    addresses: *mut *mut c_void,
    count: *mut usize,
    granularity: *mut u32,
) -> u32 {
    if let Some(f) = crate::hooks::get().get_write_watch
        // SAFETY: the caller's arguments, as Win32 takes them.
        && let Some(answer) = unsafe { f(flags, at, size, addresses, count, granularity) }
    {
        return answer;
    }
    if count.is_null() || (addresses.is_null() && flags & WRITE_WATCH_FLAG_RESET == 0) {
        return fail(ERROR_INVALID_PARAMETER, u32::MAX);
    }
    let start = at as usize / PAGE * PAGE;
    let end = round_up(at as usize + size, PAGE);
    // SAFETY: the caller's count.
    let max = if addresses.is_null() { 0 } else { unsafe { *count } };
    let mut found = Vec::new();
    if crate::writewatch::scan(start, end, flags & WRITE_WATCH_FLAG_RESET != 0, max.max(usize::from(addresses.is_null())), &mut found).is_none() {
        return fail(ERROR_INVALID_PARAMETER, u32::MAX);
    }
    // SAFETY: the caller's buffers, `max` entries.
    unsafe {
        if !addresses.is_null() {
            for (i, &p) in found.iter().take(max).enumerate() {
                *addresses.add(i) = p as *mut c_void;
            }
            *count = found.len().min(max);
        } else {
            *count = 0;
        }
        if !granularity.is_null() {
            *granularity = PAGE as u32;
        }
    }
    0
}

/// `ResetWriteWatch`: 0 on success.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ResetWriteWatch(at: *const c_void, size: usize) -> u32 {
    if let Some(f) = crate::hooks::get().reset_write_watch
        && let Some(answer) = f(at as usize, size)
    {
        return answer;
    }
    let start = at as usize / PAGE * PAGE;
    let end = round_up(at as usize + size, PAGE);
    if crate::writewatch::protect(start, end - start) { 0 } else { fail(ERROR_INVALID_PARAMETER, u32::MAX) }
}

// ---------------------------------------------------------------------
// Copies that the kernel checks, and what it says of pages.
// ---------------------------------------------------------------------

/// Copies `len` bytes in this process with the kernel's checks: the bytes
/// copied (fewer where a page was missing or, writing, not writable).
unsafe fn kernel_copy(to: *mut c_void, from: *const c_void, len: usize, write: bool) -> usize {
    let local = libc::iovec { iov_base: if write { from as *mut c_void } else { to }, iov_len: len };
    let remote = libc::iovec { iov_base: if write { to } else { from as *mut c_void }, iov_len: len };
    // SAFETY: our own process; the kernel checks the remote side, the
    // caller vouches for the local one.
    let n = unsafe {
        if write {
            libc::process_vm_writev(libc::getpid(), &local, 1, &remote, 1, 0)
        } else {
            libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0)
        }
    };
    n.max(0) as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ReadProcessMemory(process: HANDLE, from: *const c_void, to: *mut c_void, len: usize, done: *mut usize) -> BOOL {
    if !handles::is_current_process(process) {
        crate::unsupported!("ReadProcessMemory of another process");
        return FALSE;
    }
    // SAFETY: see `kernel_copy`.
    let n = unsafe { kernel_copy(to, from, len, false) };
    if !done.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *done = n };
    }
    if n == len { TRUE } else { fail(ERROR_PARTIAL_COPY, FALSE) }
}

/// Writes like `NtWriteVirtualMemory`: no protection is changed, so a
/// read-only page fails the write (as `WriteProcessMemory` fails one).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn WriteProcessMemory(process: HANDLE, to: *const c_void, from: *const c_void, len: usize, done: *mut usize) -> BOOL {
    if !handles::is_current_process(process) {
        crate::unsupported!("WriteProcessMemory of another process");
        return FALSE;
    }
    // SAFETY: see `kernel_copy`.
    let n = unsafe { kernel_copy(to as *mut c_void, from, len, true) };
    if !done.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *done = n };
    }
    if n == len { TRUE } else { fail(ERROR_PARTIAL_COPY, FALSE) }
}

const STATUS_SUCCESS: i32 = 0;
const STATUS_PARTIAL_COPY: i32 = 0x8000_000D_u32 as i32;
const STATUS_ACCESS_VIOLATION: i32 = 0xC000_0005_u32 as i32;
const STATUS_INVALID_PARAMETER: i32 = 0xC000_000D_u32 as i32;
const STATUS_NOT_IMPLEMENTED: i32 = 0xC000_0002_u32 as i32;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn NtWriteVirtualMemory(
    process: HANDLE,
    to: *mut c_void,
    from: *const c_void,
    len: usize,
    done: *mut usize,
) -> i32 {
    if !handles::is_current_process(process) {
        crate::unsupported!("NtWriteVirtualMemory of another process");
        return STATUS_NOT_IMPLEMENTED;
    }
    // SAFETY: see `kernel_copy`.
    let n = unsafe { kernel_copy(to, from, len, true) };
    if !done.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *done = n };
    }
    match n {
        _ if n == len => STATUS_SUCCESS,
        0 => STATUS_ACCESS_VIOLATION,
        _ => STATUS_PARTIAL_COPY,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn NtReadVirtualMemory(
    process: HANDLE,
    from: *const c_void,
    to: *mut c_void,
    len: usize,
    done: *mut usize,
) -> i32 {
    if !handles::is_current_process(process) {
        crate::unsupported!("NtReadVirtualMemory of another process");
        return STATUS_NOT_IMPLEMENTED;
    }
    // SAFETY: see `kernel_copy`.
    let n = unsafe { kernel_copy(to, from, len, false) };
    if !done.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *done = n };
    }
    match n {
        _ if n == len => STATUS_SUCCESS,
        0 => STATUS_ACCESS_VIOLATION,
        _ => STATUS_PARTIAL_COPY,
    }
}

/// `NtQueryVirtualMemory`: `MemoryBasicInformation` (0) and
/// `MemoryRegionInformationEx` (7), the latter with only the placeholder
/// kind known (placeholders made here).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn NtQueryVirtualMemory(
    process: HANDLE,
    at: *const c_void,
    class: u32,
    out: *mut c_void,
    len: usize,
    returned: *mut usize,
) -> i32 {
    if !handles::is_current_process(process) {
        crate::unsupported!("NtQueryVirtualMemory of another process");
        return STATUS_NOT_IMPLEMENTED;
    }
    match class {
        0 => {
            // SAFETY: as `VirtualQuery`.
            let n = unsafe { VirtualQuery(at, out.cast(), len) };
            if !returned.is_null() {
                // SAFETY: the caller's out pointer.
                unsafe { *returned = n };
            }
            if n == 0 { STATUS_INVALID_PARAMETER } else { STATUS_SUCCESS }
        }
        3 | 7 => {
            #[repr(C)]
            struct RegionInformation {
                allocation_base: usize,
                allocation_protect: u32,
                region_type: u32,
                region_size: usize,
                commit_size: usize,
                partition_id: usize,
                node_preference: usize,
            }
            if len < 32 || out.is_null() {
                return STATUS_INVALID_PARAMETER;
            }
            let Some(r) = query(at as usize).filter(|r| r.state != MEM_FREE) else {
                return STATUS_INVALID_PARAMETER;
            };
            let placeholder = holding(at as usize).is_some_and(|(_, a)| a.kind == Kind::Placeholder);
            let (size, kind) = match holding(at as usize) {
                Some((b, a)) => (a.size - (r.allocation_base - b), a.kind),
                None => (r.size, Kind::Private { watched: false }),
            };
            let region_type = if class == 7 {
                // Private 1, mapped 2 (bits), placeholder bit 8.
                (if kind == Kind::View { 2 } else { 1 }) | if placeholder { 1 << 8 } else { 0 }
            } else {
                u32::from(placeholder) << 3
            };
            let info = RegionInformation {
                allocation_base: r.allocation_base,
                allocation_protect: r.allocation_protect,
                region_type,
                region_size: size,
                commit_size: if r.state == MEM_COMMIT { r.size } else { 0 },
                partition_id: 0,
                node_preference: 0,
            };
            let n = len.min(size_of::<RegionInformation>());
            // SAFETY: the caller's buffer of `len` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping((&raw const info).cast::<u8>(), out.cast::<u8>(), n);
                if !returned.is_null() {
                    *returned = n;
                }
            }
            STATUS_SUCCESS
        }
        _ => {
            crate::unsupported!(format!("NtQueryVirtualMemory class {class}"));
            STATUS_NOT_IMPLEMENTED
        }
    }
}

/// `K32QueryWorkingSetEx`: for each page, whether it is in memory
/// (`mincore`), its protection and whether it is shared.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn K32QueryWorkingSetEx(process: HANDLE, entries: *mut c_void, cb: u32) -> BOOL {
    use windows_sys::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION;
    if !handles::is_current_process(process) {
        crate::unsupported!("K32QueryWorkingSetEx of another process");
        return FALSE;
    }
    let n = cb as usize / size_of::<PSAPI_WORKING_SET_EX_INFORMATION>();
    let entries = entries.cast::<PSAPI_WORKING_SET_EX_INFORMATION>();
    for i in 0..n {
        // SAFETY: the caller's `n` entries.
        let e = unsafe { &mut *entries.add(i) };
        let page = e.VirtualAddress as usize / PAGE * PAGE;
        let mut resident = 0u8;
        // SAFETY: one page's byte; the kernel checks the address.
        let mapped = unsafe { libc::mincore(page as *mut c_void, PAGE, &mut resident) } == 0;
        let mut flags = 0usize;
        if mapped
            && resident & 1 != 0
            && let Some(r) = query(page)
            && r.state == MEM_COMMIT
        {
            flags |= 1;
            flags |= (r.protect as usize & 0x7FF) << 4;
            if r.kind == MEM_MAPPED {
                flags |= 1 << 15;
            }
        }
        e.VirtualAttributes.Flags = flags;
    }
    TRUE
}

// ---------------------------------------------------------------------
// The process heap.
// ---------------------------------------------------------------------

const HEAP_ZERO_MEMORY: u32 = 0x8;

#[unsafe(no_mangle)]
pub extern "system" fn GetProcessHeap() -> HANDLE {
    // Any value but null: the heap is the C library's.
    1usize as HANDLE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn HeapAlloc(_heap: HANDLE, flags: u32, bytes: usize) -> *mut c_void {
    // SAFETY: plain allocations.
    unsafe { if flags & HEAP_ZERO_MEMORY != 0 { libc::calloc(1, bytes.max(1)) } else { libc::malloc(bytes.max(1)) } }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn HeapFree(_heap: HANDLE, _flags: u32, at: *const c_void) -> BOOL {
    // SAFETY: memory from `HeapAlloc`.
    unsafe { libc::free(at as *mut c_void) };
    TRUE
}

/// Memory a Win32 function handed out for the caller to free
/// (`GetThreadDescription`'s string): `malloc`'s, as `HeapAlloc`'s.
/// Null on success, as Win32's.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn LocalFree(at: *mut c_void) -> *mut c_void {
    // SAFETY: memory from this crate's `malloc`.
    unsafe { libc::free(at) };
    std::ptr::null_mut()
}

/// The pages' contents may go, the range stays committed (larp-gpu's
/// `streamed.rs` gives back loaded textures' pages): `MADV_DONTNEED`, which
/// is what Wine does. Private memory reads as zeros afterwards; a shared
/// mapping (a memfd section) keeps its contents, only this mapping's pages
/// go. 0 on success, else a Win32 error.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DiscardVirtualMemory(at: *mut c_void, size: usize) -> u32 {
    if size == 0 || at.is_null() {
        return crate::ERROR_INVALID_PARAMETER;
    }
    let start = at as usize / PAGE * PAGE;
    let end = round_up(at as usize + size, PAGE);
    // SAFETY: the caller's committed pages.
    if unsafe { libc::madvise(start as *mut c_void, end - start, libc::MADV_DONTNEED) } == 0 {
        0
    } else {
        crate::errno_error()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn HeapReAlloc(_heap: HANDLE, _flags: u32, at: *const c_void, bytes: usize) -> *mut c_void {
    // SAFETY: memory from `HeapAlloc`.
    unsafe { libc::realloc(at as *mut c_void, bytes.max(1)) }
}

#[cfg(test)]
mod stretch_tests {
    use super::{GRANULARITY, stretch_from_bottom, stretch_from_top};

    /// `MEM_TOP_DOWN` takes the highest free stretch inside the bounds, aligned; without it
    /// the lowest. (victory-gpu's upload pool asks for its 32 pieces top-down in [4 GiB, 2^37),
    /// so that they stay out of the way of what fills the window from below.)
    #[test]
    fn a_top_down_stretch_is_the_highest_free_one() {
        let g = GRANULARITY;
        let bounds = (16 * g, 64 * g - 1, g);
        let taken = [(0, 20 * g), (30 * g, 40 * g), (62 * g, 70 * g)];
        assert_eq!(stretch_from_top(&taken, bounds, 4 * g), Some(58 * g));
        assert_eq!(stretch_from_bottom(&taken, bounds, 4 * g), Some(20 * g));
        // too large for the stretch at the top: the one below it
        assert_eq!(stretch_from_top(&taken, bounds, 21 * g), Some(41 * g));
        assert_eq!(stretch_from_top(&taken, bounds, 23 * g), None);
        // aligned down inside the stretch
        assert_eq!(stretch_from_top(&taken, (16 * g, 64 * g - 1, 8 * g), 4 * g), Some(56 * g));
        // nothing mapped: right under the end
        assert_eq!(stretch_from_top(&[], bounds, 4 * g), Some(60 * g));
        // a mapping across the top of the bounds
        assert_eq!(stretch_from_top(&[(50 * g, 100 * g)], bounds, 4 * g), Some(46 * g));
    }
}
