//! Write watching (`MEM_WRITE_WATCH`, `GetWriteWatch`, `ResetWriteWatch`)
//! on userfaultfd's asynchronous write protection: a watched range is
//! registered for write-protect faults that the kernel resolves itself
//! (`UFFD_FEATURE_WP_ASYNC`), marking the page written, and
//! `PAGEMAP_SCAN` reports the written pages and protects them again in one
//! call, as `GetWriteWatch` with `WRITE_WATCH_FLAG_RESET` does. Writes by
//! the kernel on the process's behalf (`process_vm_writev`, `read`) count.
//!
//! Needs Linux 6.7 (`PAGEMAP_SCAN`); unprivileged processes get
//! userfaultfd with `UFFD_USER_MODE_ONLY`, which asynchronous
//! write-protection does not need more than.

use std::sync::OnceLock;

const UFFD_USER_MODE_ONLY: i32 = 1;
const UFFD_API: u64 = 0xAA;
const UFFD_FEATURE_WP_UNPOPULATED: u64 = 1 << 13;
const UFFD_FEATURE_WP_ASYNC: u64 = 1 << 15;
const UFFDIO_API: libc::c_ulong = 0xC018_AA3F;
const UFFDIO_REGISTER: libc::c_ulong = 0xC020_AA00;
const UFFDIO_UNREGISTER: libc::c_ulong = 0x8010_AA01;
const UFFDIO_WRITEPROTECT: libc::c_ulong = 0xC018_AA06;
const UFFDIO_REGISTER_MODE_WP: u64 = 1 << 1;
const UFFDIO_WRITEPROTECT_MODE_WP: u64 = 1;

const PAGEMAP_SCAN: libc::c_ulong = 0xC060_6610;
const PM_SCAN_WP_MATCHING: u64 = 1 << 0;
const PM_SCAN_CHECK_WPASYNC: u64 = 1 << 1;
const PAGE_IS_WRITTEN: u64 = 1 << 1;

const PAGE: usize = 4096;

#[repr(C)]
struct UffdioApi {
    api: u64,
    features: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioRange {
    start: u64,
    len: u64,
}

#[repr(C)]
struct UffdioRegister {
    range: UffdioRange,
    mode: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioWriteprotect {
    range: UffdioRange,
    mode: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PageRegion {
    start: u64,
    end: u64,
    categories: u64,
}

#[repr(C)]
struct PmScanArg {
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

/// The userfaultfd and `/proc/self/pagemap` descriptors, or `None` (said
/// once) where the kernel offers neither.
fn fds() -> Option<(i32, i32)> {
    static FDS: OnceLock<Option<(i32, i32)>> = OnceLock::new();
    *FDS.get_or_init(|| {
        // SAFETY: plain system calls on descriptors of our own.
        unsafe {
            let uffd = libc::syscall(libc::SYS_userfaultfd, libc::O_CLOEXEC | libc::O_NONBLOCK | UFFD_USER_MODE_ONLY) as i32;
            if uffd < 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), "win32-linux: no userfaultfd; write watching fails");
                return None;
            }
            let mut api = UffdioApi { api: UFFD_API, features: UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_UNPOPULATED, ioctls: 0 };
            if libc::ioctl(uffd, UFFDIO_API, &mut api) != 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), "win32-linux: userfaultfd without asynchronous write protection; write watching fails");
                libc::close(uffd);
                return None;
            }
            let pagemap = libc::open(c"/proc/self/pagemap".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            if pagemap < 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), "win32-linux: no /proc/self/pagemap; write watching fails");
                libc::close(uffd);
                return None;
            }
            Some((uffd, pagemap))
        }
    })
}

/// Watches writes to `[start, start + len)` (page-aligned, mapped
/// anonymous or shared memory) from now on: every page counts as unwritten.
/// For a host process whose title memory is not made by `VirtualAlloc`
/// with `MEM_WRITE_WATCH` here.
pub fn register(start: usize, len: usize) -> bool {
    let Some((uffd, _)) = fds() else { return false };
    let mut reg = UffdioRegister { range: UffdioRange { start: start as u64, len: len as u64 }, mode: UFFDIO_REGISTER_MODE_WP, ioctls: 0 };
    // SAFETY: our userfaultfd; the kernel checks the range.
    if unsafe { libc::ioctl(uffd, UFFDIO_REGISTER, &mut reg) } != 0 {
        tracing::warn!(start = format_args!("{start:#x}"), len, error = %std::io::Error::last_os_error(), "win32-linux: write watching could not be set up");
        return false;
    }
    protect(start, len)
}

/// Stops watching `[start, start + len)`.
pub fn unregister(start: usize, len: usize) {
    if let Some((uffd, _)) = fds() {
        let mut range = UffdioRange { start: start as u64, len: len as u64 };
        // SAFETY: as in `register`.
        unsafe { libc::ioctl(uffd, UFFDIO_UNREGISTER, &mut range) };
    }
}

/// Marks every page of the range unwritten (`ResetWriteWatch`).
pub fn protect(start: usize, len: usize) -> bool {
    let Some((uffd, _)) = fds() else { return false };
    let mut wp = UffdioWriteprotect { range: UffdioRange { start: start as u64, len: len as u64 }, mode: UFFDIO_WRITEPROTECT_MODE_WP };
    // SAFETY: as in `register`.
    unsafe { libc::ioctl(uffd, UFFDIO_WRITEPROTECT, &mut wp) == 0 }
}

// Totals on this thread. A renderer samples the difference around its
// GetWriteWatch call: alias walks count too, unrelated callers do not.
#[cfg(feature = "diagnostics")]
thread_local! { static SCANS: std::cell::Cell<[u64; 8]> = const { std::cell::Cell::new([0; 8]) }; }

/// scan calls, PAGEMAP_SCANs, continuations, refused calls, calls whose marks
/// were all restored, reset 4 KiB parts (including subsequently restored marks),
/// UFFDIO_WRITEPROTECT restore calls, and bytes walked by successful ioctls.
#[cfg(feature = "diagnostics")]
pub fn scan_counts() -> [u64; 8] {
    SCANS.get()
}

#[cfg(feature = "diagnostics")]
fn count(i: usize, n: u64) {
    let mut s = SCANS.get();
    s[i] += n;
    SCANS.set(s);
}

/// The written pages of `[start, end)`, at most `max`, into `out`; with
/// `reset` those reported count as unwritten again. `None` if the range is
/// not watched or the kernel cannot answer; then nothing is reset and `out`
/// is as it was.
///
/// The kernel refuses a range with a mapping in it that is not watched
/// (`PM_SCAN_CHECK_WPASYNC`) only when its walk comes to that mapping, after
/// protecting again the written pages of those before it: a refused asking
/// with `reset` took their marks, and the asking that followed it (the same
/// range by halves, as victory-gpu asks) heard "nothing written" there. The
/// pages it took are made written again here (they are in its answer), as a
/// refused `GetWriteWatch` on Windows resets nothing.
pub fn scan(start: usize, end: usize, reset: bool, max: usize, out: &mut Vec<usize>) -> Option<()> {
    #[cfg(feature = "diagnostics")]
    count(0, 1);
    let Some((uffd, pagemap)) = fds() else {
        #[cfg(feature = "diagnostics")]
        count(3, 1);
        return None;
    };
    let before = out.len();
    let mut regions = [PageRegion::default(); 64];
    let mut at = start as u64;
    while at < end as u64 && out.len() < max {
        let mut arg = PmScanArg {
            size: size_of::<PmScanArg>() as u64,
            flags: PM_SCAN_CHECK_WPASYNC | if reset { PM_SCAN_WP_MATCHING } else { 0 },
            start: at,
            end: end as u64,
            walk_end: 0,
            vec: regions.as_mut_ptr() as u64,
            vec_len: regions.len() as u64,
            max_pages: (max - out.len()) as u64,
            category_inverted: 0,
            category_mask: PAGE_IS_WRITTEN,
            category_anyof_mask: 0,
            return_mask: PAGE_IS_WRITTEN,
        };
        if reset {
            // (A refusal does not say how many regions it wrote.)
            regions.fill(PageRegion::default());
        }
        // SAFETY: the argument and its vector are ours; the kernel checks
        // the range.
        let n = unsafe { libc::ioctl(pagemap, PAGEMAP_SCAN, &mut arg) };
        #[cfg(feature = "diagnostics")]
        {
            count(1, 1);
            count(2, u64::from(at != start as u64));
        }
        if n < 0 {
            #[cfg(feature = "diagnostics")]
            count(3, 1);
            if reset {
                let taken = regions.iter().filter(|r| r.end > r.start).map(|r| (r.start as usize, r.end as usize));
                let earlier = out[before..].iter().map(|&p| (p, p + PAGE));
                #[cfg(feature = "diagnostics")]
                let mut restored = (0, true);
                #[cfg(feature = "diagnostics")]
                count(5, taken.clone().map(|(a, b)| ((b - a) / PAGE) as u64).sum());
                for (from, to) in taken.chain(earlier) {
                    unprotect(
                        uffd,
                        from,
                        to - from,
                        #[cfg(feature = "diagnostics")]
                        &mut restored,
                    );
                }
                #[cfg(feature = "diagnostics")]
                {
                    count(4, u64::from(restored.0 != 0 && restored.1));
                    count(6, restored.0);
                }
            }
            out.truncate(before);
            return None;
        }
        #[cfg(feature = "diagnostics")]
        let old = out.len();
        for r in &regions[..n as usize] {
            let mut p = r.start as usize;
            while p < r.end as usize && out.len() < max {
                out.push(p);
                p += PAGE;
            }
        }
        #[cfg(feature = "diagnostics")]
        if reset {
            count(5, (out.len() - old) as u64);
        }
        #[cfg(feature = "diagnostics")]
        count(7, arg.walk_end.min(end as u64).saturating_sub(at));
        if arg.walk_end <= at {
            break;
        }
        at = arg.walk_end;
    }
    Some(())
}

/// Makes `[start, start + len)` count as written (lifts the write protection).
fn unprotect(uffd: i32, start: usize, len: usize, #[cfg(feature = "diagnostics")] restored: &mut (u64, bool)) {
    let mut wp = UffdioWriteprotect { range: UffdioRange { start: start as u64, len: len as u64 }, mode: 0 };
    // SAFETY: our userfaultfd; the kernel checks the range.
    let _result = unsafe { libc::ioctl(uffd, UFFDIO_WRITEPROTECT, &mut wp) };
    #[cfg(feature = "diagnostics")]
    {
        restored.0 += 1;
        restored.1 &= _result == 0;
    }
}
