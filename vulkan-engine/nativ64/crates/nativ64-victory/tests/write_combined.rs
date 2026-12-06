//! XMem memory the title asks for write-combined (protection bit 0x400) is told to victory-gpu,
//! and forgotten there when the title frees or decommits it (`glue::observe_title_memory`), as
//! victory-hle tells it on Windows: victory-gpu's `VICTORY_WC_NO_BACK` and `VICTORY_WC_BAR`
//! act only on memory told so.
//!
//! A separate test binary: the observer and the free hook are one per process.

use std::ffi::c_void;

use nativ64::api_ms_win_core_memory::{VirtualFree, MEM_DECOMMIT, MEM_RELEASE};
use nativ64_gpu::xmem::XMemVirtualAlloc;
use victory_gpu::title_memory_is_write_combined as told_write_combined;

const MIB: usize = 1 << 20;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
/// The title's GPU memory, write-combined, and the same without the bit.
const WRITE_COMBINED: u32 = 0x2404;
const GPU_READ_WRITE: u32 = 0x2004;

fn alloc(size: usize, kind: u32, protect: u32) -> usize {
    // SAFETY: XMem's VirtualAlloc with plain arguments.
    let at = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), size, kind, 3, protect) } as usize;
    assert_ne!(at, 0);
    at
}

#[test]
fn write_combined_memory_is_told_at_its_allocation_and_forgotten_at_its_free() {
    assert!(nativ64_victory::glue::observe_title_memory());

    // Committed at once, and reserved then committed in parts (the title's 2.2 and 3.2 GB).
    let a = alloc(4 * MIB, MEM_RESERVE | MEM_COMMIT, WRITE_COMBINED);
    let b = alloc(8 * MIB, MEM_RESERVE, WRITE_COMBINED);
    let plain = alloc(4 * MIB, MEM_RESERVE | MEM_COMMIT, GPU_READ_WRITE);
    assert!(told_write_combined(a, 4 * MIB), "an allocation with 0x400 is told");
    assert!(told_write_combined(b, 8 * MIB));
    assert!(!told_write_combined(a, 4 * MIB + 1), "only what was asked");
    assert!(!told_write_combined(plain, 4096), "nor memory without the bit");

    // The title's release: forgotten, before the address can be another allocation's.
    // SAFETY: the title's own call on memory allocated above.
    assert_eq!(unsafe { VirtualFree(a, 0, MEM_RELEASE) }, 1);
    assert!(!told_write_combined(a, 4096), "a release is told");

    // A decommit of part of it: the region goes (victory-gpu forgets a region the range
    // touches).
    // SAFETY: as above.
    unsafe {
        assert_eq!(XMemVirtualAlloc(b as *mut c_void, MIB, MEM_COMMIT, 3, WRITE_COMBINED), b as *mut c_void);
        assert!(told_write_combined(b, 8 * MIB));
        assert_eq!(VirtualFree(b, MIB, MEM_DECOMMIT), 1);
    }
    assert!(!told_write_combined(b + 4 * MIB, 4096), "a decommit is told");
    // SAFETY: as above.
    unsafe {
        assert_eq!(VirtualFree(b, 0, MEM_RELEASE), 1);
        assert_eq!(VirtualFree(plain, 0, MEM_RELEASE), 1);
    }
}
