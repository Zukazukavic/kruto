//! Write watching of pool pages shown at two or more addresses on a second userfaultfd
//! ("split"), behind `NATIV64_VICTORY_ALIAS_SPLIT=1`. Off by default: [`crate::aliases`]
//! answers as before then, and nothing here runs.
//!
//! The kernel's asynchronous watch marks the page table of the address written through, so
//! [`crate::aliases`] answers a question about a range that shows such pages by asking the
//! kernel about every other view of them too, under one mutex: some 30 runs of other views a
//! question, 43,000 `PAGEMAP_SCAN` calls and 55-58 ms of the submitting thread a frame in the
//! world. Here every view of such a page is registered instead on a second userfaultfd, in
//! synchronous write-protect mode with `UFFD_FEATURE_SIGBUS` (user-mode only, as the shim's):
//! the first write through any view raises SIGBUS at its address; [`on_sigbus`] marks that
//! 4 KiB part written at every view of the page (a mark per view, so that each view is asked
//! and reset on its own, as `aliases`' `owed` did), lifts the protection of that 4 KiB page at
//! that view only, and returns. A question reads and clears the marks of its range and
//! protects again, at every view of their pages, the parts it was told ([`take`]). Nothing
//! asks the kernel about other views. Pages shown once stay on the shim's asynchronous watch,
//! asked with `PAGEMAP_SCAN` over the asked range only, without a lock.
//!
//! What the kernel does (Linux 7.3, probed in `scratchpad/ww-split/probe4.c` and `probe6.c`)
//! and what follows from it:
//! - A mapping has one userfaultfd context: registering memory of the other one fails with
//!   EBUSY, unregistering it through the other one with EINVAL. Every call here names runs of
//!   one context only, cut by the table below ([`async_runs`], [`forget`]).
//! - `UFFDIO_WRITEPROTECT` does not look at the context: a span reaching into the asynchronous
//!   watch's memory takes its marks. Spans here are 4 KiB parts open at a view noted here,
//!   joined only where they touch ([`protect_runs`]); a move protects exactly what it
//!   registered.
//! - `PAGEMAP_SCAN` refuses a synchronous mapping with `PM_SCAN_CHECK_WPASYNC` and skips it
//!   without. A question over both kinds first walks the range once without resetting, for
//!   whatever is not on the asynchronous watch, which must be pages noted here (else the
//!   question is refused, as the shim refuses memory it does not watch:
//!   [`unwatched_is_ours`]); then once with reset and without the check ([`scan`]).
//! - The context is user-mode only, so the kernel's own writes into a protected page (`read`,
//!   `pread`, `MADV_POPULATE_WRITE`, a raw `getrandom`) fail with EFAULT, or with a short count
//!   when the page is not the first, instead of faulting. Kernel writes announced through
//!   `nativ64::kernel_write` open their pages first and keep them open until they are done
//!   ([`kernel_will_write`], [`kernel_wrote`]); writes through the pool file and new views are
//!   marks here ([`mark`]), not touches.
//!
//! Views change at run time. A page that gains its second view ([`share`], from `viewed`)
//! moves with all its views off the asynchronous watch: its entries are made first, marked
//! written whole at every view (the asynchronous marks go with the unregistering, and a write
//! between a harvest and the unregistering would be lost; today's touch of the new view makes
//! the whole page written at every view anyway), then the range is unregistered there,
//! registered here and protected, all under the locks of its pages. A page shown once again
//! stays here. A view that shows something else ([`forget`], from `changed`) is unregistered
//! here (a no-op where the mapping was replaced) and its entry cleared after, so a write that
//! faults always finds its entry. A pool page that cannot move (a refused registration, or
//! more than [`crate::aliases::MANY_VIEWS`] views) is refused at every view, as
//! `NATIV64_VICTORY_ALIAS_WATCH=0` refuses it.
//!
//! Checks kept (`NATIV64_VICTORY_ALIAS_SPLIT_CHECK=2`, the default): the walk for unwatched
//! memory is the kernel's word, and its verdict that every 64 KiB page of a range is on one of
//! the two watches is kept ([`verified`]) until something that could change that reaches the
//! page's 2 MiB region. Every such change bumps a generation of its regions ([`bump`]) after
//! it is made and before the call that made it returns; a verdict is tagged with the
//! generation read before its walk, and holds while no region of it was bumped past that. So a
//! question that uses one overlaps any change it misses, and may be ordered before it, as a
//! walk racing that change would be. The ways memory in title ranges stops being watched (or
//! starts being on neither watch), and what bumps for each:
//! - nativ64's memory table makes or removes a mapping (a new allocation's reservation, in a
//!   gap of an asked range too; `VirtualFree` decommit or placeholder, which puts fresh
//!   unregistered pages in place, the title's kernel32 calls included; a release): its map hook
//!   ([`mapping_changed`], `nativ64::api_ms_win_core_memory::set_map_hook`).
//! - XMem maps, aliases, unmaps or frees physical pages (its own `mmap`s, outside the table):
//!   the page observer's `remapped`, whose registration with the shim's watch bumps after it,
//!   failed or not (`glue::watch`); `allocated` likewise.
//! - The glue unregisters (`freeing`), or this module moves pages between the watches
//!   ([`share`], its failure path included) or lets them go ([`forget`]).
//!
//! Commits and protection changes (`mprotect`) keep a mapping's registration. Writes, faults
//! and questions change no registration and bump nothing. Not seen: a mapping made at an
//! address of an asked range by code outside nativ64's table (the kernel places those at the
//! top of the address space, far above the title's, which the table places below 2^46).
//!
//! The fault handler runs in a signal handler on any thread (the title's, the renderer's,
//! nativ64's own host code): it allocates nothing, takes no std lock, keeps errno, and reads
//! only the table below, which is made in normal context and never freed. Its striped spin
//! locks ([`lock`]) are also taken by questions, moves and kernel-write openings; none of
//! those writes title memory while holding one (they touch this table and make ioctls only),
//! and nothing in the process sends signals of its own, so no thread can fault into a stripe
//! it holds itself. The kernel never waits on a stripe, so a holder blocked in an ioctl on
//! the mmap lock cannot wait on a thread that spins (a faulting thread holds no mmap lock by
//! the time its SIGBUS runs). Several stripes are taken in ascending order only.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};

const PAGE: usize = 64 << 10;
const KPAGE: usize = 4096;
const ALL: u16 = 0xFFFF;

const UFFD_USER_MODE_ONLY: i32 = 1;
const UFFD_API: u64 = 0xAA;
const UFFD_FEATURE_SIGBUS: u64 = 1 << 7;
const UFFD_FEATURE_WP_HUGETLBFS_SHMEM: u64 = 1 << 12;
const UFFDIO_API: libc::c_ulong = 0xC018_AA3F;
const UFFDIO_REGISTER: libc::c_ulong = 0xC020_AA00;
const UFFDIO_UNREGISTER: libc::c_ulong = 0x8010_AA01;
const UFFDIO_WRITEPROTECT: libc::c_ulong = 0xC018_AA06;
const UFFDIO_REGISTER_MODE_WP: u64 = 1 << 1;
const UFFDIO_WRITEPROTECT_MODE_WP: u64 = 1;
const PAGEMAP_SCAN: libc::c_ulong = 0xC060_6610;
const PM_SCAN_WP_MATCHING: u64 = 1 << 0;
const PAGE_IS_WPALLOWED: u64 = 1 << 0;
const PAGE_IS_WRITTEN: u64 = 1 << 1;
const BUS_ADRERR: i32 = 2;

#[repr(C)]
struct UffdRange {
    start: u64,
    len: u64,
}

#[repr(C)]
struct UffdRegister {
    range: UffdRange,
    mode: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdWriteProtect {
    range: UffdRange,
    mode: u64,
}

#[repr(C)]
struct UffdApi {
    api: u64,
    features: u64,
    ioctls: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Region {
    start: u64,
    end: u64,
    categories: u64,
}

#[repr(C)]
struct ScanArg {
    size: u64,
    flags: u64,
    start: u64,
    end: u64,
    walk_end: u64,
    vec: u64,
    vec_len: u64,
    max_pages: u64,
    category_inverted: u64,
    category_mask: u64,
    category_anyof_mask: u64,
    return_mask: u64,
}

/// Whether pages shown at several addresses are watched here (`NATIV64_VICTORY_ALIAS_SPLIT=1`,
/// and `NATIV64_VICTORY_ALIAS_WATCH` not 0, which refuses them). Read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("NATIV64_VICTORY_ALIAS_SPLIT").is_some_and(|v| v == "1") && crate::aliases::on()
    })
}

/// How a question over pages of both watches makes sure that nothing in its range is on
/// neither (it is refused then, as the shim refuses memory it does not watch),
/// `NATIV64_VICTORY_ALIAS_SPLIT_CHECK`:
/// - `1`: a walk of the range at every question ([`unwatched_is_ours`]). The walk goes through
///   the page tables of the synchronous mappings in it (the kernel has no category for them as
///   a whole): in the C model's layout through the glue (`tests/split.rs`,
///   `question_costs_per_frame`) it is 8 ms of 15 a frame.
/// - `2` (unset, or any other value): the same walk, its verdict kept per 64 KiB page until a
///   change of mappings or registrations reaches the page's 2 MiB region ([`verified`], the
///   module text's "Checks kept").
/// - `0`: no check: memory nobody watches (a registration that failed, a decommit that lost its
///   registration) in such a range reads as unwritten instead of being refused.
///
/// Read once.
fn check_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("NATIV64_VICTORY_ALIAS_SPLIT_CHECK").as_deref() {
        Ok("0") => 0,
        Ok("1") => 1,
        _ => 2,
    })
}

// ---- the table the fault handler reads ----

/// A 64 KiB page of address space.
#[repr(C)]
struct Entry {
    /// The pool page (slot + 1) it shows while it is on the synchronous watch; 0 otherwise.
    slot: AtomicU32,
    /// The next view of the same pool page on the synchronous watch (address >> 16; 0: none).
    next: AtomicU32,
    /// 4 KiB parts written (through any view of the pool page) and not yet told to a question
    /// with reset about this address.
    marks: AtomicU16,
    /// Parts not protected at this address: a write there does not fault.
    open: AtomicU16,
    /// Parts held open for kernel writes under way, `pins` of them.
    pinned: AtomicU16,
    pins: AtomicU16,
    /// Nonzero: a question that shows this page is refused (its pool page could not go on the
    /// synchronous watch, or has too many views).
    refused: AtomicU16,
    _pad: u16,
}

/// Entries a chunk holds: 4 GiB of address space.
const CHUNK: usize = 1 << 16;
/// Chunks: user space up to 2^47.
static TOP: [AtomicPtr<Entry>; 1 << 15] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 1 << 15];
/// Whether any entry was ever made (questions skip the table until then).
static MADE: AtomicBool = AtomicBool::new(false);

/// The entry of the 64 KiB page at `at`, if its chunk exists.
fn entry(at: usize) -> Option<&'static Entry> {
    let c = TOP.get(at >> 32)?.load(Acquire);
    // SAFETY: chunks are never freed and hold CHUNK entries.
    (!c.is_null()).then(|| unsafe { &*c.add(at >> 16 & (CHUNK - 1)) })
}

/// The entry of `at`, its chunk made if needed (normal context only).
fn made(at: usize) -> Option<&'static Entry> {
    if let Some(e) = entry(at) {
        return Some(e);
    }
    let slot = TOP.get(at >> 32)?;
    static MAKING: Mutex<()> = Mutex::new(());
    let _g = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    if slot.load(Acquire).is_null() {
        // SAFETY: fresh anonymous memory of our own, zero (every entry empty), never freed.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                CHUNK * size_of::<Entry>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return None;
        }
        slot.store(p.cast(), Release);
        MADE.store(true, Release);
    }
    entry(at)
}

/// The first view on the synchronous watch of each pool page (address >> 16; 0: none), and
/// whether each pool page is refused (a bit each): made once by [`init`].
static HEADS: AtomicPtr<AtomicU32> = AtomicPtr::new(std::ptr::null_mut());
static REFUSED: AtomicPtr<AtomicU64> = AtomicPtr::new(std::ptr::null_mut());
static SLOTS: AtomicUsize = AtomicUsize::new(0);

fn head(slot1: u32) -> Option<&'static AtomicU32> {
    let s = (slot1 as usize).checked_sub(1)?;
    if s >= SLOTS.load(Acquire) {
        return None;
    }
    // SAFETY: made by `init` with SLOTS entries before SLOTS was stored; never freed.
    Some(unsafe { &*HEADS.load(Acquire).add(s) })
}

fn refused_bit(slot1: u32) -> Option<(&'static AtomicU64, u64)> {
    let s = (slot1 as usize).checked_sub(1)?;
    if s >= SLOTS.load(Acquire) {
        return None;
    }
    // SAFETY: as in `head`, SLOTS bits.
    Some((unsafe { &*REFUSED.load(Acquire).add(s / 64) }, 1 << (s % 64)))
}

/// Most views of one pool page a walk of its list goes through (more is a broken list).
const MAX_LIST: usize = 1024;

/// `f` on every view of `slot1` on the synchronous watch. The caller holds its stripe.
fn each_view(slot1: u32, mut f: impl FnMut(usize, &'static Entry)) {
    let Some(h) = head(slot1) else { return };
    let mut n = h.load(Relaxed);
    for _ in 0..MAX_LIST {
        if n == 0 {
            return;
        }
        let at = (n as usize) << 16;
        let Some(v) = entry(at) else { return };
        f(at, v);
        n = v.next.load(Relaxed);
    }
}

/// Takes `at` out of the list of `slot1`. The caller holds its stripe.
fn unlink(slot1: u32, at: usize) {
    let Some(h) = head(slot1) else { return };
    let me = (at >> 16) as u32;
    let Some(e) = entry(at) else { return };
    if h.load(Relaxed) == me {
        h.store(e.next.load(Relaxed), Relaxed);
        return;
    }
    let mut n = h.load(Relaxed);
    for _ in 0..MAX_LIST {
        if n == 0 {
            return;
        }
        let Some(v) = entry((n as usize) << 16) else { return };
        if v.next.load(Relaxed) == me {
            v.next.store(e.next.load(Relaxed), Relaxed);
            return;
        }
        n = v.next.load(Relaxed);
    }
}

// ---- stripes ----

const STRIPES: usize = 1 << 14;
static STRIPE: [AtomicBool; STRIPES] = [const { AtomicBool::new(false) }; STRIPES];

fn stripe(slot1: u32) -> usize {
    slot1 as usize & (STRIPES - 1)
}

/// A spin lock the fault handler can take (see the module text).
fn lock(s: usize) {
    let mut spins = 0u32;
    while STRIPE[s].swap(true, Acquire) {
        while STRIPE[s].load(Relaxed) {
            spins += 1;
            if spins < 200 {
                std::hint::spin_loop();
            } else {
                // SAFETY: a plain system call (async-signal-safe).
                unsafe { libc::sched_yield() };
                spins = 0;
            }
        }
    }
}

fn unlock(s: usize) {
    STRIPE[s].store(false, Release);
}

/// Takes `stripes` (sorted, without repeats) in order.
fn lock_all(stripes: &[usize]) {
    for &s in stripes {
        lock(s);
    }
}

fn unlock_all(stripes: &[usize]) {
    for &s in stripes.iter().rev() {
        unlock(s);
    }
}

// ---- the kernel ----

/// The synchronous userfaultfd (-1 until [`init`]) and our `/proc/self/pagemap`.
static SYNC: AtomicI32 = AtomicI32::new(-1);
static PAGEMAP: AtomicI32 = AtomicI32::new(-1);

/// `UFFDIO_WRITEPROTECT` of `[at, at + len)` through the synchronous context: true on success.
/// Async-signal-safe.
fn writeprotect(at: usize, len: usize, protect: bool) -> bool {
    let fd = SYNC.load(Relaxed);
    let mut wp = UffdWriteProtect {
        range: UffdRange { start: at as u64, len: len as u64 },
        mode: if protect { UFFDIO_WRITEPROTECT_MODE_WP } else { 0 },
    };
    // SAFETY: our userfaultfd; the kernel checks the range.
    let ok = fd >= 0 && unsafe { libc::ioctl(fd, UFFDIO_WRITEPROTECT, &mut wp) } == 0;
    STATS[if protect { PROTECTS } else { UNPROTECTS }].fetch_add(1, Relaxed);
    ok
}

fn register(at: usize, len: usize) -> bool {
    let mut r = UffdRegister {
        range: UffdRange { start: at as u64, len: len as u64 },
        mode: UFFDIO_REGISTER_MODE_WP,
        ioctls: 0,
    };
    // SAFETY: as in `writeprotect`.
    unsafe { libc::ioctl(SYNC.load(Relaxed), UFFDIO_REGISTER, &mut r) == 0 }
}

fn unregister(at: usize, len: usize) {
    let mut r = UffdRange { start: at as u64, len: len as u64 };
    // SAFETY: as in `writeprotect`. (Memory on no context is left alone without an error.)
    unsafe { libc::ioctl(SYNC.load(Relaxed), UFFDIO_UNREGISTER, &mut r) };
}

/// The synchronous context, our pagemap descriptor, the pool's tables and the fault handler,
/// once; false (and nothing here works) if the kernel or the pool is not there.
fn init() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let Some((_, bytes)) = nativ64_gpu::xmem::pool_file() else {
            tracing::warn!("nativ64-victory: split write watch: no pool; pages shown twice are refused");
            return false;
        };
        let slots = (bytes as usize).div_ceil(PAGE);
        // SAFETY: plain system calls on descriptors of our own.
        unsafe {
            let fd = libc::syscall(libc::SYS_userfaultfd, libc::O_CLOEXEC | libc::O_NONBLOCK | UFFD_USER_MODE_ONLY) as i32;
            if fd < 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), "nativ64-victory: split write watch: no second userfaultfd; pages shown twice are refused");
                return false;
            }
            let mut api = UffdApi { api: UFFD_API, features: UFFD_FEATURE_SIGBUS | UFFD_FEATURE_WP_HUGETLBFS_SHMEM, ioctls: 0 };
            if libc::ioctl(fd, UFFDIO_API, &mut api) != 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), "nativ64-victory: split write watch: userfaultfd without SIGBUS write protection of shared memory; pages shown twice are refused");
                libc::close(fd);
                return false;
            }
            let pagemap = libc::open(c"/proc/self/pagemap".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            if pagemap < 0 {
                libc::close(fd);
                return false;
            }
            let heads: &'static mut [AtomicU32] = Box::leak((0..slots).map(|_| AtomicU32::new(0)).collect());
            let refused: &'static mut [AtomicU64] = Box::leak((0..slots.div_ceil(64)).map(|_| AtomicU64::new(0)).collect());
            HEADS.store(heads.as_mut_ptr(), Release);
            REFUSED.store(refused.as_mut_ptr(), Release);
            SLOTS.store(slots, Release);
            PAGEMAP.store(pagemap, Release);
            SYNC.store(fd, Release);
        }
        arm();
        hook_mappings();
        tracing::info!(
            "nativ64-victory: split write watch on (NATIV64_VICTORY_ALIAS_SPLIT=1): pool pages shown at two or more \
             addresses are watched through a second userfaultfd, faults as SIGBUS"
        );
        true
    })
}

// ---- the fault handler ----

/// The SIGBUS action in place before ours.
static mut PREVIOUS: std::mem::MaybeUninit<libc::sigaction> = std::mem::MaybeUninit::uninit();
static ARMED: Once = Once::new();

/// Puts [`on_sigbus`] in front of the SIGBUS action in place (the shim's, over nativ64's), once.
/// `glue::install` calls it after the shim's handlers are in place; [`init`] too.
pub(crate) fn arm() {
    if !on() {
        return;
    }
    ARMED.call_once(|| {
        // SAFETY: PREVIOUS is written here once, before our action can run.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_sigbus as *const () as usize;
            // As the shim's: on the faulting thread's own stack, SIGBUS held while it runs.
            action.sa_flags = libc::SA_SIGINFO;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(libc::SIGBUS, &action, (&raw mut PREVIOUS).cast());
        }
    });
}

thread_local! {
    /// The last page this thread faulted on without an entry, and how often in a row.
    static STRAY: Cell<(usize, u32)> = const { Cell::new((0, 0)) };
}

/// A write fault on the synchronous watch: noted, its page opened, true. Anything else
/// (another kind of SIGBUS, a read, memory never noted here) is false and goes on as before.
///
/// # Safety
/// The kernel's signal frame.
unsafe fn take_fault(info: *mut libc::siginfo_t, uc: *mut c_void) -> bool {
    if info.is_null() || uc.is_null() || SYNC.load(Relaxed) < 0 {
        return false;
    }
    // SAFETY: the kernel's frame.
    let (info, uc) = unsafe { (&*info, &*uc.cast::<libc::ucontext_t>()) };
    if info.si_code != BUS_ADRERR || uc.uc_mcontext.gregs[libc::REG_ERR as usize] & 2 == 0 {
        return false;
    }
    // SAFETY: a memory fault's address.
    let at = unsafe { info.si_addr() } as usize;
    let Some(e) = entry(at) else { return false };
    let page = at & !(KPAGE - 1);
    let slot = e.slot.load(Acquire);
    if slot != 0 {
        let s = stripe(slot);
        lock(s);
        if e.slot.load(Relaxed) == slot {
            let bit = 1u16 << (at % PAGE / KPAGE);
            each_view(slot, |_, v| {
                v.marks.fetch_or(bit, Relaxed);
            });
            e.open.fetch_or(bit, Relaxed);
            let opened = writeprotect(page, KPAGE, false);
            unlock(s);
            STATS[FAULTS].fetch_add(1, Relaxed);
            if opened {
                STRAY.with(|r| r.set((0, 0)));
                return true;
            }
        } else {
            unlock(s);
        }
    }
    // No entry (a view being let go, its mapping unregistered after the fault): lift a
    // protection left behind and try again; the same page again and again is not ours.
    let n = STRAY.with(|r| {
        let (p, n) = r.get();
        let n = if p == page { n + 1 } else { 1 };
        r.set((page, n));
        n
    });
    if n > 64 {
        return false;
    }
    writeprotect(page, KPAGE, false);
    STATS[STRAY_FAULTS].fetch_add(1, Relaxed);
    true
}

extern "C" fn on_sigbus(sig: i32, info: *mut libc::siginfo_t, uc: *mut c_void) {
    // SAFETY: errno of this thread, kept for the code the fault interrupted.
    let errno = unsafe { *libc::__errno_location() };
    // SAFETY: the kernel's signal frame.
    let taken = unsafe { take_fault(info, uc) };
    // SAFETY: as above.
    unsafe { *libc::__errno_location() = errno };
    if taken {
        return;
    }
    // As the shim chains: to the action that was in place.
    // SAFETY: written once by `arm` before this action was set.
    let previous = unsafe { (&raw const PREVIOUS).cast::<libc::sigaction>().read() };
    let h = previous.sa_sigaction;
    if h == libc::SIG_DFL || h == libc::SIG_IGN {
        // SAFETY: plain system calls; the fault happens again on return and kills.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = libc::SIG_DFL;
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
        return;
    }
    // SAFETY: the action that was in place, called as it asked to be.
    unsafe {
        if previous.sa_flags & libc::SA_SIGINFO != 0 {
            let f: extern "C" fn(i32, *mut libc::siginfo_t, *mut c_void) = std::mem::transmute(h);
            f(sig, info, uc);
        } else {
            let f: extern "C" fn(i32) = std::mem::transmute(h);
            f(sig);
        }
    }
}

// ---- questions ----

/// A 64 KiB page of an asked range on the synchronous watch.
#[derive(Clone, Copy)]
pub(crate) struct Page {
    at: usize,
    slot: u32,
    /// Its 4 KiB parts inside the asked range.
    parts: u16,
}

/// The 4 KiB parts of the 64 KiB page at `at` that `[start, end)` reaches into.
fn parts_in(at: usize, start: usize, end: usize) -> u16 {
    let lo = start.saturating_sub(at) / KPAGE;
    let hi = end.saturating_sub(at).div_ceil(KPAGE).min(16);
    if hi <= lo {
        return 0;
    }
    let bits = |n: usize| if n >= 16 { ALL } else { (1u16 << n) - 1 };
    bits(hi) & !bits(lo)
}

/// The pages of `[start, end)` on the synchronous watch, in address order, into `out`; true if
/// one there is refused. No lock.
pub(crate) fn pages_in(start: usize, end: usize, out: &mut Vec<Page>) -> bool {
    out.clear();
    if !MADE.load(Acquire) {
        return false;
    }
    let mut at = start & !(PAGE - 1);
    while at < end {
        let Some(e) = entry(at) else {
            // No chunk: on to the next 4 GiB.
            at = (at | ((CHUNK * PAGE) - 1)).saturating_add(1);
            continue;
        };
        if e.refused.load(Relaxed) != 0 {
            return true;
        }
        let slot = e.slot.load(Acquire);
        if slot != 0 {
            out.push(Page { at, slot, parts: parts_in(at, start, end) });
        }
        at += PAGE;
    }
    false
}

/// Whether everything in `[start, end)` that is not on the asynchronous watch is one of
/// `pages` (else the range holds memory nobody watches, and its question is refused, as the
/// shim's check refuses it). One walk, nothing reset.
fn unwatched_is_ours(start: usize, end: usize, pages: &[Page]) -> bool {
    walk_unwatched(start, end, |p| pages.binary_search_by_key(&p, |q| q.at).is_ok())
}

/// Walks `[start, end)` for memory not on the asynchronous watch: `ours` of each 64 KiB page
/// of it; false at the first page it refuses (or if the kernel failed). One walk, nothing reset.
fn walk_unwatched(start: usize, end: usize, mut ours: impl FnMut(usize) -> bool) -> bool {
    STATS[WALKS].fetch_add(1, Relaxed);
    let pagemap = PAGEMAP.load(Relaxed);
    let mut regions = [Region::default(); 64];
    let mut at = start as u64;
    while at < end as u64 {
        let mut arg = ScanArg {
            size: size_of::<ScanArg>() as u64,
            flags: 0,
            start: at,
            end: end as u64,
            walk_end: 0,
            vec: regions.as_mut_ptr() as u64,
            vec_len: regions.len() as u64,
            max_pages: 0,
            // Pages whose mapping is not on the asynchronous watch.
            category_inverted: PAGE_IS_WPALLOWED,
            category_mask: PAGE_IS_WPALLOWED,
            category_anyof_mask: 0,
            return_mask: PAGE_IS_WPALLOWED,
        };
        // SAFETY: our descriptor, argument and vector.
        let n = unsafe { libc::ioctl(pagemap, PAGEMAP_SCAN, &mut arg) };
        STATS[KERNEL_CALLS].fetch_add(1, Relaxed);
        if n < 0 {
            return false;
        }
        for r in &regions[..n as usize] {
            let mut p = r.start as usize & !(PAGE - 1);
            while p < r.end as usize {
                if !ours(p) {
                    return false;
                }
                p += PAGE;
            }
        }
        if arg.walk_end <= at {
            break;
        }
        at = arg.walk_end;
    }
    true
}

/// The written pages of `[start, end)` on the asynchronous watch, in order, into `out`, with
/// `reset` made unwritten again; the synchronous watch's and unwatched mappings are skipped.
/// False if the kernel failed (what it had reset is made written again).
fn scan(start: usize, end: usize, reset: bool, out: &mut Vec<usize>) -> bool {
    let pagemap = PAGEMAP.load(Relaxed);
    let before = out.len();
    let mut regions = [Region::default(); 64];
    let mut at = start as u64;
    while at < end as u64 {
        let mut arg = ScanArg {
            size: size_of::<ScanArg>() as u64,
            flags: if reset { PM_SCAN_WP_MATCHING } else { 0 },
            start: at,
            end: end as u64,
            walk_end: 0,
            vec: regions.as_mut_ptr() as u64,
            vec_len: regions.len() as u64,
            max_pages: 0,
            category_inverted: 0,
            category_mask: PAGE_IS_WRITTEN,
            category_anyof_mask: 0,
            return_mask: PAGE_IS_WRITTEN,
        };
        if reset {
            regions.fill(Region::default());
        }
        // SAFETY: our descriptor, argument and vector.
        let n = unsafe { libc::ioctl(pagemap, PAGEMAP_SCAN, &mut arg) };
        STATS[KERNEL_CALLS].fetch_add(1, Relaxed);
        if n < 0 {
            if reset {
                // As the shim does: what it took is written again (a page at a time, inside
                // the asynchronous watch's own runs).
                let taken: Vec<usize> = regions
                    .iter()
                    .filter(|r| r.end > r.start)
                    .flat_map(|r| (r.start as usize..r.end as usize).step_by(KPAGE))
                    .chain(out[before..].iter().copied())
                    .collect();
                for p in taken {
                    writeprotect(p, KPAGE, false);
                }
            }
            out.truncate(before);
            return false;
        }
        for r in &regions[..n as usize] {
            out.extend((r.start as usize..r.end as usize).step_by(KPAGE));
        }
        if arg.walk_end <= at {
            break;
        }
        at = arg.walk_end;
    }
    true
}

/// Protects again `runs` (address, length) through the synchronous context, sorted, joining
/// only runs that touch: every byte of them is open at a view noted here, so no span reaches
/// memory of the asynchronous watch. The caller holds the stripes of their pages.
fn protect_runs(runs: &mut Vec<(usize, usize)>) {
    runs.sort_unstable();
    let mut i = 0;
    while i < runs.len() {
        let (a, mut e) = runs[i];
        let mut j = i + 1;
        while j < runs.len() && runs[j].0 == e {
            e = runs[j].1;
            j += 1;
        }
        writeprotect(a, e - a, true);
        i = j;
    }
    runs.clear();
}

/// Adds the runs of `parts` of the page at `at` to `runs` as (start, end).
fn push_runs(runs: &mut Vec<(usize, usize)>, at: usize, mut parts: u16) {
    while parts != 0 {
        let a = parts.trailing_zeros() as usize;
        let e = a + (parts >> a).trailing_ones() as usize;
        runs.push((at + a * KPAGE, at + e * KPAGE));
        parts &= !(if e >= 16 { ALL } else { (1u16 << e) - 1 });
    }
}

/// The marks of `pages` (their parts in the asked range), as (page, parts) into `told`; with
/// `reset` taken from the books and, at every view of their pool pages, the parts told
/// protected again (a later write through any view faults and marks them again). A page whose
/// marks appear after the first look is left for the next question: the write is newer than
/// this one.
fn take(pages: &[Page], reset: bool, told: &mut Vec<(usize, u16)>) {
    if !reset {
        for p in pages {
            if let Some(e) = entry(p.at).filter(|e| e.slot.load(Relaxed) == p.slot) {
                let got = e.marks.load(Relaxed) & p.parts;
                if got != 0 {
                    told.push((p.at, got));
                }
            }
        }
        return;
    }
    let mut stripes: Vec<usize> = pages
        .iter()
        .filter(|p| entry(p.at).is_some_and(|e| e.marks.load(Relaxed) & p.parts != 0))
        .map(|p| stripe(p.slot))
        .collect();
    if stripes.is_empty() {
        return;
    }
    stripes.sort_unstable();
    stripes.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    lock_all(&stripes);
    for p in pages {
        if stripes.binary_search(&stripe(p.slot)).is_err() {
            continue;
        }
        let Some(e) = entry(p.at) else { continue };
        if e.slot.load(Relaxed) != p.slot {
            // Changed meanwhile: its marks went with it.
            continue;
        }
        let got = e.marks.fetch_and(!p.parts, Relaxed) & p.parts;
        if got == 0 {
            continue;
        }
        told.push((p.at, got));
        each_view(p.slot, |at, v| {
            let close = v.open.load(Relaxed) & got & !v.pinned.load(Relaxed);
            if close != 0 {
                v.open.fetch_and(!close, Relaxed);
                push_runs(&mut runs, at, close);
            }
        });
    }
    protect_runs(&mut runs);
    unlock_all(&stripes);
}

/// The answer to a question about `[start, end)` (4 KiB aligned) that shows `pages`: the
/// written 4 KiB pages in address order, at most `max`, those told reset with `reset`; `None`
/// if it is refused (memory nobody watches in it, or the kernel failed).
pub(crate) fn answer(start: usize, end: usize, reset: bool, max: usize, pages: &[Page]) -> Option<Vec<usize>> {
    let watched = match check_mode() {
        0 => true,
        1 => unwatched_is_ours(start, end, pages),
        _ => verified(start, end),
    };
    if !watched {
        return None;
    }
    let mut found = Vec::new();
    if !scan(start, end, reset, &mut found) {
        return None;
    }
    let mut marks = Vec::new();
    take(pages, reset, &mut marks);
    let mut from_marks = 0u64;
    let mut told = Vec::with_capacity(found.len() + marks.len() * 4);
    let mut f = found.iter().copied().peekable();
    for &(at, parts) in &marks {
        let mut left = parts;
        while left != 0 {
            let k = left.trailing_zeros() as usize;
            left &= left - 1;
            let p = at + k * KPAGE;
            while let Some(q) = f.next_if(|&q| q < p) {
                told.push(q);
            }
            told.push(p);
            from_marks += 1;
        }
    }
    told.extend(f);
    // (A page noted here whose move is under way may still answer through the kernel too.)
    told.dedup();
    if told.len() > max {
        // Room for `max` only: the rest is told to a later question.
        for &p in &told[max..] {
            let at = p & !(PAGE - 1);
            let bit = 1u16 << (p % PAGE / KPAGE);
            let mark = marks.binary_search_by_key(&at, |m| m.0).is_ok_and(|i| marks[i].1 & bit != 0);
            if !reset {
                continue;
            }
            if mark {
                if let Some(e) = entry(at) {
                    e.marks.fetch_or(bit, Relaxed);
                }
                from_marks -= 1;
            } else {
                // A page of the asynchronous watch: written again (one page, inside its run).
                writeprotect(p, KPAGE, false);
            }
        }
        told.truncate(max);
    }
    STATS[TOLD_FROM_MARKS].fetch_add(from_marks, Relaxed);
    Some(told)
}

/// `ResetWriteWatch` of `[start, end)` (4 KiB aligned): `None` if it shows no page noted here
/// (the shim's as before); else the marks are taken, their parts protected again at every view,
/// and the asynchronous watch's runs reset through the shim.
pub(crate) fn reset_write_watch(start: usize, end: usize) -> Option<bool> {
    let mut pages = Vec::new();
    let refused = pages_in(start, end, &mut pages);
    if pages.is_empty() && !refused {
        return None;
    }
    // (A refused page may be either kind: all of them, by what the table says.)
    let mut all = Vec::new();
    let mut at = start & !(PAGE - 1);
    while at < end {
        if let Some(e) = entry(at) {
            let slot = e.slot.load(Acquire);
            if slot != 0 {
                all.push(Page { at, slot, parts: parts_in(at, start, end) });
            }
        }
        at += PAGE;
    }
    take(&all, true, &mut Vec::new());
    let mut ok = true;
    for (a, e) in async_runs(start, end) {
        ok &= win32_linux::writewatch::protect(a, e - a);
    }
    Some(ok)
}

/// `[start, end)` (4 KiB aligned) without the 64 KiB pages on the synchronous watch, as runs:
/// what the asynchronous watch may register, protect and touch.
pub(crate) fn async_runs(start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    if !MADE.load(Acquire) {
        if start < end {
            runs.push((start, end));
        }
        return runs;
    }
    let mut at = start;
    while at < end {
        let page = at & !(PAGE - 1);
        let next = (page + PAGE).min(end);
        let sync = entry(page).is_some_and(|e| e.slot.load(Acquire) != 0);
        if !sync {
            match runs.last_mut() {
                Some((_, e)) if *e == at => *e = next,
                _ => runs.push((at, next)),
            }
        }
        at = next;
    }
    runs
}

/// Writes no page table of a view saw (through the pool file, or a fresh view's bytes) into
/// `[start, end)`: marks of the pages on the synchronous watch (this address only: such writes
/// are told for every view of their pages). Returns how many 4 KiB pages were marked.
pub(crate) fn mark(start: usize, end: usize) -> u64 {
    if !MADE.load(Acquire) {
        return 0;
    }
    let mut n = 0;
    let mut at = start & !(PAGE - 1);
    while at < end {
        if let Some(e) = entry(at).filter(|e| e.slot.load(Acquire) != 0) {
            let parts = parts_in(at, start, end);
            e.marks.fetch_or(parts, Relaxed);
            n += u64::from(parts.count_ones());
        }
        at += PAGE;
    }
    STATS[MARKED].fetch_add(n, Relaxed);
    n
}

// ---- checks kept ----

/// The 2 MiB regions changes and verdicts are kept by (a shift of addresses).
const REGION_SHIFT: u32 = 21;
/// Generation slots, regions hashed into them (two regions sharing one only bump each other).
const GENS: usize = 1 << 16;
/// A change over more regions than this bumps all of them at once.
const MOST_REGIONS: usize = 4096;
static GEN: AtomicU64 = AtomicU64::new(0);
static ALL_GEN: AtomicU64 = AtomicU64::new(0);
static REGION_GEN: [AtomicU64; GENS] = [const { AtomicU64::new(0) }; GENS];

fn gen_slot(region: usize) -> &'static AtomicU64 {
    &REGION_GEN[(region as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize >> (64 - 16)]
}

/// Mappings or registrations of `[at, at + len)` changed (were just changed): verdicts of
/// [`verified`] there no longer hold.
fn bump(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let g = GEN.fetch_add(1, SeqCst) + 1;
    let (first, last) = (at >> REGION_SHIFT, (at + (len - 1)) >> REGION_SHIFT);
    if last - first >= MOST_REGIONS {
        ALL_GEN.fetch_max(g, SeqCst);
        return;
    }
    for r in first..=last {
        gen_slot(r).fetch_max(g, SeqCst);
    }
}

/// nativ64's memory table made or removed mappings over `[at, at + len)` (its map hook).
pub(crate) fn mapping_changed(at: usize, len: usize) {
    bump(at, len);
}

/// The glue registered or unregistered `[at, at + len)` with the shim's watch.
pub(crate) fn registration_changed(at: usize, len: usize) {
    if on() {
        bump(at, len);
    }
}

/// Puts [`mapping_changed`] in as nativ64's map hook (once; before the first verdict, which
/// needs a page on the synchronous watch, which needs [`init`]).
pub(crate) fn hook_mappings() {
    static ONCE: Once = Once::new();
    if on() {
        ONCE.call_once(|| nativ64::api_ms_win_core_memory::set_map_hook(Some(mapping_changed)));
    }
}

thread_local! {
    /// This thread's verdicts: by 2 MiB region, the generation read before the walk and its
    /// 64 KiB pages found on one of the two watches.
    static VERDICTS: std::cell::RefCell<std::collections::HashMap<usize, (u64, u32)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The 64 KiB pages of region `r` in `[first, last)` (64 KiB aligned), as bits.
fn region_mask(r: usize, first: usize, last: usize) -> u32 {
    let (a, e) = ((r << REGION_SHIFT).max(first), ((r + 1) << REGION_SHIFT).min(last));
    let (lo, hi) = ((a >> 16) & 31, (((e - 1) >> 16) & 31) + 1);
    let bits = |n: usize| if n >= 32 { u32::MAX } else { (1u32 << n) - 1 };
    bits(hi) & !bits(lo)
}

/// Whether nothing in `[start, end)` is on neither watch: kept verdicts if they cover it and
/// still hold (a walk saved), else [`walk_unwatched`] against the table, whose verdict is kept.
fn verified(start: usize, end: usize) -> bool {
    let (first, last) = (start & !(PAGE - 1), end.next_multiple_of(PAGE));
    if first >= last {
        return true;
    }
    let (r0, r1) = (first >> REGION_SHIFT, (last - 1) >> REGION_SHIFT);
    let held = VERDICTS.with(|v| {
        let v = v.borrow();
        let all = ALL_GEN.load(SeqCst);
        (r0..=r1).all(|r| {
            v.get(&r).is_some_and(|&(g, mask)| {
                let need = region_mask(r, first, last);
                mask & need == need && g >= all && g >= gen_slot(r).load(SeqCst)
            })
        })
    });
    if held {
        STATS[WALKS_SAVED].fetch_add(1, Relaxed);
        return true;
    }
    let g0 = GEN.load(SeqCst);
    if !walk_unwatched(first, last, is_sync) {
        return false;
    }
    VERDICTS.with(|v| {
        let mut v = v.borrow_mut();
        if v.len() > 1 << 16 {
            v.clear();
        }
        let all = ALL_GEN.load(SeqCst);
        for r in r0..=r1 {
            let mask = region_mask(r, first, last);
            let e = v.entry(r).or_insert((g0, 0));
            // A verdict still holding joins this one (it is older: it keeps its generation).
            if e.0 >= all && e.0 >= gen_slot(r).load(SeqCst) && e.0 <= g0 {
                e.1 |= mask;
            } else {
                *e = (g0, mask);
            }
        }
    });
    true
}

// ---- views changing ----

/// Kernel writes under way: their range and the pages opened for them.
struct KernelWrite {
    at: usize,
    end: usize,
    pinned: Vec<usize>,
}

fn kernel_writes() -> MutexGuard<'static, Vec<KernelWrite>> {
    static KW: Mutex<Vec<KernelWrite>> = Mutex::new(Vec::new());
    KW.lock().unwrap_or_else(|e| e.into_inner())
}

/// Opens (marks written at every view, unprotects, holds open) the parts of `[at, end)` of the
/// page `p` at `page`, for a kernel write: how many 4 KiB pages it unprotected. The caller
/// holds its stripe.
fn pin(p: &'static Entry, page: usize, slot: u32, at: usize, end: usize) -> u64 {
    let parts = parts_in(page, at, end);
    each_view(slot, |_, v| {
        v.marks.fetch_or(parts, Relaxed);
    });
    let opening = parts & !p.open.load(Relaxed);
    p.open.fetch_or(parts, Relaxed);
    p.pinned.fetch_or(parts, Relaxed);
    p.pins.fetch_add(1, Relaxed);
    let mut runs = Vec::new();
    push_runs(&mut runs, page, opening);
    for (a, e) in runs {
        writeprotect(a, e - a, false);
    }
    u64::from(opening.count_ones())
}

/// The kernel is about to write `[at, at + len)` for the title (`nativ64::kernel_write`): the
/// pages of it on the synchronous watch are marked written at every view, opened, and held open
/// until [`kernel_wrote`] (a question does not protect them again meanwhile, nor a move).
pub(crate) fn kernel_will_write(at: usize, len: usize) {
    if !on() {
        return;
    }
    let end = at.saturating_add(len);
    let mut kw = kernel_writes();
    let mut pinned = Vec::new();
    let mut opened = 0;
    if MADE.load(Acquire) {
        let mut page = at & !(PAGE - 1);
        while page < end {
            if let Some(e) = entry(page) {
                let slot = e.slot.load(Acquire);
                if slot != 0 {
                    lock(stripe(slot));
                    if e.slot.load(Relaxed) == slot {
                        opened += pin(e, page, slot, at, end);
                        pinned.push(page);
                    }
                    unlock(stripe(slot));
                }
            }
            page += PAGE;
        }
    }
    kw.push(KernelWrite { at, end, pinned });
    STATS[KERNEL_WRITES].fetch_add(1, Relaxed);
    STATS[KERNEL_OPENED].fetch_add(opened, Relaxed);
}

/// The kernel write of `[at, at + len)` is over: its pages are marked written at every view
/// again (it wrote after the marks of [`kernel_will_write`]) and let go.
pub(crate) fn kernel_wrote(at: usize, len: usize) {
    if !on() {
        return;
    }
    let end = at.saturating_add(len);
    let mut kw = kernel_writes();
    let Some(i) = kw.iter().position(|w| w.at == at && w.end == end) else { return };
    let w = kw.swap_remove(i);
    for page in w.pinned {
        let Some(e) = entry(page) else { continue };
        let slot = e.slot.load(Acquire);
        if slot == 0 {
            continue;
        }
        lock(stripe(slot));
        if e.slot.load(Relaxed) == slot && e.pins.load(Relaxed) > 0 {
            // Everything held open, by this write or another under way: written meanwhile
            // without a fault.
            let parts = e.pinned.load(Relaxed) | parts_in(page, w.at, w.end);
            each_view(slot, |_, v| {
                v.marks.fetch_or(parts, Relaxed);
            });
            if e.pins.fetch_sub(1, Relaxed) == 1 {
                e.pinned.store(0, Relaxed);
            }
        }
        unlock(stripe(slot));
    }
}

/// Whether the page is on the synchronous watch.
pub(crate) fn is_sync(at: usize) -> bool {
    entry(at & !(PAGE - 1)).is_some_and(|e| e.slot.load(Acquire) != 0)
}

/// Refuses `slot1` at every view of it (`views`) from now on, until it has none.
fn refuse_slot(slot1: u32, views: &[usize]) {
    if let Some((w, bit)) = refused_bit(slot1) {
        if w.fetch_or(bit, Relaxed) & bit == 0 {
            STATS[REFUSED_SLOTS].fetch_add(1, Relaxed);
        }
    }
    for &v in views {
        if let Some(e) = made(v) {
            e.refused.store(1, Relaxed);
        }
    }
}

fn is_refused(slot1: u32) -> bool {
    refused_bit(slot1).is_some_and(|(w, bit)| w.load(Relaxed) & bit != 0)
}

/// `slot1` has no view left: it is no longer refused.
pub(crate) fn slot_gone(slot1: u32) {
    if let Some((w, bit)) = refused_bit(slot1) {
        w.fetch_and(!bit, Relaxed);
    }
}

/// Pool pages now shown at two or more addresses (from `viewed`, under `aliases`' lock):
/// `slots` (slot + 1, every view of it), of which the views `moves` (address, slot + 1;
/// sorted) are not on the synchronous watch yet. They go on it, every view of these pages
/// marked written whole.
pub(crate) fn share(moves: &[(usize, u32)], slots: &[(u32, Vec<usize>)]) {
    let ok = init();
    let mut go: Vec<(usize, u32)> = Vec::with_capacity(moves.len());
    let mut stop: Vec<u32> = Vec::new();
    for (slot, views) in slots {
        if !ok || is_refused(*slot) || views.len() > crate::aliases::MANY_VIEWS {
            refuse_slot(*slot, views);
            stop.push(*slot);
        }
    }
    for &(at, slot) in moves {
        if stop.contains(&slot) {
            continue;
        }
        if made(at).is_none() {
            let views = slots.iter().find(|s| s.0 == slot).map(|s| s.1.clone()).unwrap_or_default();
            refuse_slot(slot, &views);
            stop.push(slot);
            continue;
        }
        go.push((at, slot));
    }
    go.retain(|m| !stop.contains(&m.1));
    if go.is_empty() {
        return;
    }
    let mut kw = kernel_writes();
    let mut i = 0;
    while i < go.len() {
        let mut j = i + 1;
        while j < go.len() && go[j].0 == go[j - 1].0 + PAGE {
            j += 1;
        }
        let run = &go[i..j];
        i = j;
        let (a, e) = (run[0].0, run[run.len() - 1].0 + PAGE);
        let mut stripes: Vec<usize> = run.iter().map(|m| stripe(m.1)).collect();
        stripes.sort_unstable();
        stripes.dedup();
        lock_all(&stripes);
        let mut held = false;
        for &(at, slot) in run {
            let Some(en) = entry(at) else { continue };
            let Some(h) = head(slot) else { continue };
            en.marks.store(ALL, Relaxed);
            en.open.store(0, Relaxed);
            en.pinned.store(0, Relaxed);
            en.pins.store(0, Relaxed);
            en.refused.store(0, Relaxed);
            en.next.store(h.load(Relaxed), Relaxed);
            h.store((at >> 16) as u32, Relaxed);
            en.slot.store(slot, Release);
        }
        // What the touch of a new view did: the whole page written at every view.
        let mut seen: Vec<u32> = run.iter().map(|m| m.1).collect();
        seen.sort_unstable();
        seen.dedup();
        for &slot in &seen {
            each_view(slot, |_, v| {
                v.marks.store(ALL, Relaxed);
            });
        }
        // Kernel writes under way into these pages keep their parts open.
        for w in kw.iter_mut().filter(|w| w.at < e && a < w.end) {
            for &(at, slot) in run {
                if at < w.end && w.at < at + PAGE {
                    if let Some(en) = entry(at) {
                        pin(en, at, slot, w.at, w.end);
                        w.pinned.push(at);
                        held = true;
                    }
                }
            }
        }
        win32_linux::writewatch::unregister(a, e - a);
        if !register(a, e - a) {
            let error = std::io::Error::last_os_error();
            for &(at, slot) in run {
                unlink(slot, at);
                if let Some(en) = entry(at) {
                    en.slot.store(0, Release);
                    en.marks.store(0, Relaxed);
                    en.open.store(0, Relaxed);
                    en.pinned.store(0, Relaxed);
                    en.pins.store(0, Relaxed);
                }
            }
            unlock_all(&stripes);
            // Back on the asynchronous watch, and refused at every view.
            win32_linux::writewatch::register(a, e - a);
            STATS[MOVE_FAILED].fetch_add(run.len() as u64, Relaxed);
            static SAID: Once = Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    start = format_args!("{a:#x}"),
                    len = e - a,
                    %error,
                    "nativ64-victory: split write watch: a view could not go on the second userfaultfd; its pages are refused (said once)"
                );
            });
            for &slot in &seen {
                let views = slots.iter().find(|s| s.0 == slot).map(|s| s.1.clone()).unwrap_or_default();
                refuse_slot(slot, &views);
            }
            bump(a, e - a);
            continue;
        }
        if held {
            let mut runs = Vec::new();
            for &(at, _) in run {
                if let Some(en) = entry(at) {
                    push_runs(&mut runs, at, !en.open.load(Relaxed));
                }
            }
            protect_runs(&mut runs);
        } else {
            writeprotect(a, e - a, true);
        }
        unlock_all(&stripes);
        bump(a, e - a);
        STATS[MOVED].fetch_add(run.len() as u64, Relaxed);
    }
}

/// `[at, at + len)` shows other memory now, or is let go (from `changed`, under `aliases`'
/// lock): its pages leave the synchronous watch (unregistered first, a no-op where the mapping
/// was replaced, so that a fault always finds its entry) and their entries are cleared.
pub(crate) fn forget(at: usize, len: usize) {
    if !MADE.load(Acquire) {
        return;
    }
    let end = at.saturating_add(len);
    let mut sync: Vec<(usize, u32)> = Vec::new();
    let mut page = at & !(PAGE - 1);
    while page < end {
        if let Some(e) = entry(page) {
            let slot = e.slot.load(Acquire);
            if slot != 0 {
                sync.push((page, slot));
            }
            e.refused.store(0, Relaxed);
        }
        page += PAGE;
    }
    if sync.is_empty() {
        return;
    }
    let mut i = 0;
    while i < sync.len() {
        let mut j = i + 1;
        while j < sync.len() && sync[j].0 == sync[j - 1].0 + PAGE {
            j += 1;
        }
        unregister(sync[i].0, sync[j - 1].0 + PAGE - sync[i].0);
        i = j;
    }
    for (page, slot) in sync {
        lock(stripe(slot));
        unlink(slot, page);
        if let Some(e) = entry(page) {
            e.slot.store(0, Release);
            e.next.store(0, Relaxed);
            e.marks.store(0, Relaxed);
            e.open.store(0, Relaxed);
            e.pinned.store(0, Relaxed);
            e.pins.store(0, Relaxed);
        }
        unlock(stripe(slot));
    }
    bump(at, len);
}

/// With `VICTORY_REFRESH_CHECK=1`: what the synchronous watch holds for the page at `at`.
pub(crate) fn facts(at: usize) -> String {
    match entry(at & !(PAGE - 1)) {
        Some(e) if e.slot.load(Relaxed) != 0 => format!(
            "on the split watch: marks {:#06x}, open {:#06x}, held open {:#06x}{}",
            e.marks.load(Relaxed),
            e.open.load(Relaxed),
            e.pinned.load(Relaxed),
            if e.refused.load(Relaxed) != 0 { ", refused" } else { "" }
        ),
        Some(e) if e.refused.load(Relaxed) != 0 => "refused by the split watch".to_owned(),
        _ => "not on the split watch".to_owned(),
    }
}

// ---- stats ----

const FAULTS: usize = 0;
const STRAY_FAULTS: usize = 1;
const PROTECTS: usize = 2;
const UNPROTECTS: usize = 3;
const MOVED: usize = 4;
const MOVE_FAILED: usize = 5;
const REFUSED_SLOTS: usize = 6;
const KERNEL_WRITES: usize = 7;
const KERNEL_OPENED: usize = 8;
const TOLD_FROM_MARKS: usize = 9;
const KERNEL_CALLS: usize = 10;
const MARKED: usize = 11;
const MARKS_NS: usize = 12;
const ALONE_NS: usize = 13;
const WALKS: usize = 14;
const WALKS_SAVED: usize = 15;
static STATS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

/// A question took `since` (`marks`: one that showed pages noted here).
pub(crate) fn timed(marks: bool, since: std::time::Instant) {
    STATS[if marks { MARKS_NS } else { ALONE_NS }].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
}

/// The process's mappings (lines of `/proc/self/maps`), read at most once a minute.
fn vmas() -> u64 {
    static LAST: Mutex<Option<(std::time::Instant, u64)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((when, n)) = *last {
        if when.elapsed().as_secs() < 60 {
            return n;
        }
    }
    let n = std::fs::read("/proc/self/maps").map_or(0, |b| b.iter().filter(|&&c| c == b'\n').count() as u64);
    *last = Some((std::time::Instant::now(), n));
    n
}

/// The glue's write-watch line with the switch on; `answered`, `alone`, `refused` are
/// `aliases`' counts.
pub(crate) fn line(answered: u64, alone: u64, refused: u64) -> String {
    let s = |i: usize| STATS[i].load(Relaxed);
    format!(
        "write-watch questions since the start (NATIV64_VICTORY_ALIAS_WATCH=1, NATIV64_VICTORY_ALIAS_SPLIT=1, \
         NATIV64_VICTORY_ALIAS_SPLIT_CHECK={}): {answered} \
         answered from the marks of pages shown at several addresses ({} pages of 4 KiB told from marks, {} kernel \
         calls, {:.1} ms), {alone} by the kernel alone ({:.1} ms), {refused} refused; split watch: {} write faults \
         taken ({} stray), {} protect and {} unprotect calls, {} pages of 64 KiB moved to it ({} failed, {} pool pages \
         refused), {} pages of 4 KiB marked by page writes and views, {} kernel writes ({} pages of 4 KiB opened \
         for them); {} walks for unwatched memory ({} saved by kept checks); {} mappings",
        check_mode(),
        s(TOLD_FROM_MARKS),
        s(KERNEL_CALLS),
        s(MARKS_NS) as f64 / 1e6,
        s(ALONE_NS) as f64 / 1e6,
        s(FAULTS),
        s(STRAY_FAULTS),
        s(PROTECTS),
        s(UNPROTECTS),
        s(MOVED),
        s(MOVE_FAILED),
        s(REFUSED_SLOTS),
        s(MARKED),
        s(KERNEL_WRITES),
        s(KERNEL_OPENED),
        s(WALKS),
        s(WALKS_SAVED),
        vmas(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_of_a_page_in_a_range() {
        let at = 0x10_0000;
        assert_eq!(parts_in(at, at, at + PAGE), ALL);
        assert_eq!(parts_in(at, at + KPAGE, at + 3 * KPAGE), 0b110);
        assert_eq!(parts_in(at, at - PAGE, at + 1), 1);
        assert_eq!(parts_in(at, at + 15 * KPAGE, at + 2 * PAGE), 1 << 15);
        assert_eq!(parts_in(at, at + PAGE, at + 2 * PAGE), 0);
        assert_eq!(parts_in(at, at - PAGE, at), 0);
        let mut runs = Vec::new();
        push_runs(&mut runs, at, 0b1011_0000_0000_0111);
        assert_eq!(
            runs,
            vec![(at, at + 3 * KPAGE), (at + 12 * KPAGE, at + 14 * KPAGE), (at + 15 * KPAGE, at + 16 * KPAGE)]
        );
        runs.clear();
        push_runs(&mut runs, at, ALL);
        assert_eq!(runs, vec![(at, at + PAGE)]);
    }
}
