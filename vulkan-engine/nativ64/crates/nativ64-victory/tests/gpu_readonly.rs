//! The console's GPU page protections reach victory-gpu (VIctory-NVIDIA PR #1014): XMem memory
//! asked for a read-only GPU protection is told `title_memory_gpu_readonly`, and every later
//! change that could make it writable (another protection from XMem or the title's
//! `VirtualAlloc`/`VirtualProtect`, a free, a decommit, a placeholder split) takes it out, so
//! that `VICTORY_GPU_RO_SKIP=1` never leaves out what shaders may write. Real mappings: the
//! title's placeholder flow of the 174 MiB heap (a read-only constant ring, then read-write
//! pools) on nativ64's allocation table.
//!
//! A separate test binary: the observer and the hooks are one per process.

use std::ffi::c_void;

use nativ64::api_ms_win_core_memory::{
    VirtualFree, VirtualProtect, MEM_DECOMMIT, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE,
};
use nativ64_gpu::xmem::XMemVirtualAlloc;
use victory_gpu::{title_memory_has_gpu_readonly as any_ro, title_memory_is_gpu_readonly as all_ro};

const MIB: usize = 1 << 20;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_REPLACE_PLACEHOLDER: u32 = 0x4000;
/// CPU read-write, GPU execute-read (the constant ring), GPU read-write (the pools), GPU
/// no-access (an empty placeholder), GPU read-only with GPU read-write (writable).
const RING: u32 = 0x8004;
const POOLS: u32 = 0x2004;
const EMPTY: u32 = 0x0801;
const BOTH: u32 = 0x3004;

fn xalloc(base: usize, size: usize, kind: u32, protect: u32) -> usize {
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    unsafe { XMemVirtualAlloc(base as *mut c_void, size, kind, 3, protect) as usize }
}

#[test]
fn read_only_gpu_protections_are_told_and_taken_back_by_every_change() {
    assert!(nativ64_victory::glue::observe_title_memory());
    let (ring, pools) = (27 * MIB, 37 * MIB);
    let total = ring + pools;

    // The title's flow: one reservation, split into two placeholders, each replaced with its
    // own protection.
    let base = xalloc(0, total, MEM_RESERVE, EMPTY);
    assert_ne!(base, 0);
    assert!(!any_ro(base, total), "GPU no-access is not read-only");
    // SAFETY: the title's own call on memory reserved above.
    assert_eq!(unsafe { VirtualFree(base, ring, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) }, 1);
    assert_eq!(xalloc(base, ring, MEM_RESERVE | MEM_REPLACE_PLACEHOLDER, RING), base);
    assert_eq!(xalloc(base + ring, pools, MEM_RESERVE | MEM_REPLACE_PLACEHOLDER, POOLS), base + ring);
    assert!(all_ro(base, ring), "the ring is told read-only");
    assert!(!any_ro(base + ring, pools), "the pools are not");
    // Committed with the same protection: still read-only; the bytes are usable.
    assert_eq!(xalloc(base, ring, MEM_COMMIT, RING), base);
    assert_eq!(xalloc(base + ring, pools, MEM_COMMIT, POOLS), base + ring);
    assert!(all_ro(base, ring));
    // SAFETY: committed read-write above.
    unsafe { (base as *mut u8).write(1) };

    // A commit of part of it with a writable GPU protection takes that part out (whole pages,
    // and only them), as does one that gives no GPU protection at all.
    assert_eq!(xalloc(base + MIB + 100, 10, MEM_COMMIT, BOTH), base + MIB + 100 & !0xfff);
    assert!(!any_ro(base + MIB, 4096), "a writable commit is told");
    assert!(all_ro(base, MIB) && all_ro(base + MIB + 4096, 4096), "only its page");
    assert_eq!(xalloc(base + 2 * MIB, 4096, MEM_COMMIT, 0x04), base + 2 * MIB);
    assert!(!any_ro(base + 2 * MIB, 4096), "no GPU bits: not read-only");

    // The title's VirtualProtect of a page (nativ64's protect hook): taken out.
    let mut old = 0;
    // SAFETY: committed memory of the test.
    assert_eq!(unsafe { VirtualProtect(base + 3 * MIB + 8, 1, 0x04, &mut old) }, 1);
    assert!(!any_ro(base + 3 * MIB, 4096), "a VirtualProtect is told");
    assert!(all_ro(base + 3 * MIB + 4096, MIB));
    // A refused one changes nothing.
    // SAFETY: as above.
    assert_eq!(unsafe { VirtualProtect(base + 4 * MIB, 4096, 0x1004, &mut old) }, 0);
    assert!(all_ro(base + 4 * MIB, 4096), "a refused VirtualProtect is not");

    // A decommit takes its range out; a commit read-only again puts it back.
    // SAFETY: the title's own call.
    assert_eq!(unsafe { VirtualFree(base + 5 * MIB, MIB, MEM_DECOMMIT) }, 1);
    assert!(!any_ro(base + 5 * MIB, MIB), "a decommit is told");
    assert_eq!(xalloc(base + 5 * MIB, MIB, MEM_COMMIT, RING), base + 5 * MIB);
    assert!(all_ro(base + 5 * MIB, MIB));

    // The release of the ring (no size: the whole allocation), and the address taken again by
    // writable memory: nothing of it is read-only.
    // SAFETY: the title's own call.
    assert_eq!(unsafe { VirtualFree(base, 0, MEM_RELEASE) }, 1);
    assert!(!any_ro(base, ring), "a release is told");
    let again = xalloc(base, ring, MEM_RESERVE | MEM_COMMIT, POOLS);
    assert_eq!(again, base);
    assert!(!any_ro(base, ring));
    // SAFETY: as above.
    unsafe {
        assert_eq!(VirtualFree(base, 0, MEM_RELEASE), 1);
        assert_eq!(VirtualFree(base + ring, 0, MEM_RELEASE), 1);
    }
}

#[test]
fn whole_pages_and_the_protections_that_count() {
    use nativ64_victory::glue::{gpu_readonly, page_aligned_range};
    assert_eq!(page_aligned_range(0, 0x1000), None);
    assert_eq!(page_aligned_range(0x1_0000, 0), None);
    assert_eq!(page_aligned_range(0x1_0000, 0x1000), Some((0x1_0000, 0x1000)));
    assert_eq!(page_aligned_range(0x1_0123, 1), Some((0x1_0000, 0x1000)));
    assert_eq!(page_aligned_range(0x1_0f00, 0x200), Some((0x1_0000, 0x2000)));
    assert_eq!(page_aligned_range(usize::MAX - 0x10, 0x100), None);
    for ro in [0x1004, 0x4004, 0x8004, 0x8002, 0x1002] {
        assert!(gpu_readonly(ro), "{ro:#x}");
    }
    for not in [0x04, 0x0801, 0x2004, 0x1_0004, 0x3004, 0x1_8004, 0x2404] {
        assert!(!gpu_readonly(not), "{not:#x}");
    }
}
