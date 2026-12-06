//! What larp-gpu's frame threads call first (`glue::frame_thread`, given to
//! `larp_gpu::on_frame_thread`): a thread of the renderer's own gets a TEB of its own, as a title
//! thread has, through nativ64's thread hooks. Among those threads are `larp-value-wait` and
//! `larp-late-wait`, which reach the title's `desc_view_pool_free` through `slotfree::send`. A
//! plain Rust thread started from a title thread keeps that thread's `gs` base: title code on it
//! would run on the other thread's TEB.
//!
//! One test in this binary: it loads an image and runs its entry, which installs the hooks.

use nativ64_loader::{Image, LoadOptions};

const IMAGE_BASE: u64 = 0x1_4300_0000;
const TEXT_RVA: usize = 0x1000;
const TEXT_RAW: usize = 0x200;
const TEXT_RAW_SIZE: usize = 0x200;
/// `NT_TIB.Self` and `ClientId.UniqueThread` in a TEB.
const TEB_SELF: usize = 0x30;
const TEB_THREAD_ID: usize = 0x48;

fn put(b: &mut [u8], o: usize, v: &[u8]) {
    b[o..o + v.len()].copy_from_slice(v);
}

/// A PE32+ whose entry point is `mov eax, 7; ret` (`tests/faults.rs`'s layout).
fn pe() -> Vec<u8> {
    let mut f = vec![0u8; TEXT_RAW + TEXT_RAW_SIZE];
    f[..2].copy_from_slice(b"MZ");
    put(&mut f, 0x3c, &0x80u32.to_le_bytes());
    let nt = 0x80;
    put(&mut f, nt, b"PE\0\0");
    let fh = nt + 4;
    put(&mut f, fh, &0x8664u16.to_le_bytes());
    put(&mut f, fh + 2, &1u16.to_le_bytes());
    put(&mut f, fh + 16, &240u16.to_le_bytes());
    put(&mut f, fh + 18, &0x22u16.to_le_bytes());
    let opt = fh + 20;
    put(&mut f, opt, &0x20bu16.to_le_bytes());
    put(&mut f, opt + 16, &(TEXT_RVA as u32).to_le_bytes());
    put(&mut f, opt + 24, &IMAGE_BASE.to_le_bytes());
    put(&mut f, opt + 32, &0x1000u32.to_le_bytes());
    put(&mut f, opt + 36, &0x200u32.to_le_bytes());
    put(&mut f, opt + 56, &0x2000u32.to_le_bytes());
    put(&mut f, opt + 60, &0x200u32.to_le_bytes());
    put(&mut f, opt + 108, &16u32.to_le_bytes());
    let sh = opt + 240;
    put(&mut f, sh, b".text");
    put(&mut f, sh + 8, &0x1000u32.to_le_bytes());
    put(&mut f, sh + 12, &(TEXT_RVA as u32).to_le_bytes());
    put(&mut f, sh + 16, &(TEXT_RAW_SIZE as u32).to_le_bytes());
    put(&mut f, sh + 20, &(TEXT_RAW as u32).to_le_bytes());
    put(&mut f, sh + 36, &0xE000_0020u32.to_le_bytes());
    put(&mut f, TEXT_RAW, &[0xB8, 7, 0, 0, 0, 0xC3]);
    f
}

/// This thread's `gs` base.
fn gs_base() -> usize {
    const ARCH_GET_GS: libc::c_int = 0x1004;
    let mut at = 0usize;
    // SAFETY: arch_prctl writes the base into `at`.
    assert_eq!(unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_GET_GS, &mut at) }, 0);
    at
}

/// The word at `offset` of the TEB at `teb`.
fn teb_word(teb: usize, offset: usize) -> usize {
    // SAFETY: a TEB nativ64 made, mapped for the thread's life.
    unsafe { ((teb + offset) as *const usize).read() }
}

#[test]
fn a_frame_thread_gets_a_teb_of_its_own() {
    // Before the image's entry: no thread hooks, nothing happens.
    nativ64_larp::glue::frame_thread();
    let img = Image::load(&pe(), &LoadOptions::default()).unwrap();
    assert_eq!(img.run_main().unwrap(), 7);
    let frame_thread = || {
        std::thread::spawn(|| {
            let before = gs_base();
            nativ64_larp::glue::frame_thread();
            // SAFETY: plain gettid.
            (before, gs_base(), unsafe { libc::syscall(libc::SYS_gettid) } as usize)
        })
        .join()
        .unwrap()
    };
    let (before, first, tid) = frame_thread();
    eprintln!("gs base of a new thread: {before:#x} before frame_thread, {first:#x} after");
    assert!(first != 0 && first != before, "the frame thread has no TEB of its own");
    assert_eq!(teb_word(first, TEB_SELF), first);
    assert_eq!(teb_word(first, TEB_THREAD_ID), tid);
    // Each its own (the first's is kept: attach only).
    let (_, second, tid) = frame_thread();
    assert!(second != 0 && second != first);
    assert_eq!(teb_word(second, TEB_THREAD_ID), tid);
}
