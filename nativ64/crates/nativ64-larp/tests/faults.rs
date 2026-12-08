//! The fault handler order of a `larp` run (see `glue`'s module text; a copy of
//! the earlier integration's test): nativ64's handlers first, then `glue::install` puts the win32-linux
//! shim's on top. Each case runs in a child process (the outcomes end processes) and checks:
//! - `guarded`: a write from guest code to a page a vectored handler guards (as larp-gpu's
//!   write guards do) is resumed by that handler, and a write from host code too;
//! - `guest`: a guest fault nobody handles goes on to nativ64's SEH dispatch (its report says
//!   "fatal exception", not "fatal SIGSEGV");
//! - `host`: a host fault nobody handles reaches nativ64's fatal report.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use nativ64_loader::{Image, LoadOptions};
use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS;

const IMAGE_BASE: u64 = 0x1_4200_0000;
const TEXT_RVA: usize = 0x1000;
const TEXT_RAW: usize = 0x200;
const TEXT_RAW_SIZE: usize = 0x200;

fn put(b: &mut [u8], o: usize, v: &[u8]) {
    b[o..o + v.len()].copy_from_slice(v);
}

/// A PE32+ whose entry point is `code` (tests/exec.rs's layout, no relocations needed).
fn pe(code: &[u8]) -> Vec<u8> {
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
    put(&mut f, TEXT_RAW, code);
    f
}

/// `mov rax, at; mov byte [rax], 1; mov eax, 7; ret`.
fn write_byte_code(at: u64) -> Vec<u8> {
    let mut c = vec![0x48, 0xB8];
    c.extend_from_slice(&at.to_le_bytes());
    c.extend_from_slice(&[0xC6, 0x00, 0x01, 0xB8, 7, 0, 0, 0, 0xC3]);
    c
}

static GUARDED: AtomicUsize = AtomicUsize::new(0);
static RESUMED: AtomicUsize = AtomicUsize::new(0);

/// As larp-gpu's write guards: a write to the guarded page opens it and resumes.
unsafe extern "system" fn guard(p: *mut EXCEPTION_POINTERS) -> i32 {
    let page = GUARDED.load(Ordering::SeqCst);
    let rec = unsafe { &*(*p).ExceptionRecord };
    let at = rec.ExceptionInformation[1];
    if page != 0 && (page..page + 4096).contains(&at) && rec.ExceptionInformation[0] == 1 {
        unsafe {
            libc::mprotect(
                page as *mut c_void,
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
            )
        };
        RESUMED.fetch_add(1, Ordering::SeqCst);
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    0
}

/// What the parent runs in each child: nativ64-run's order (load, nativ64's fault handlers,
/// then the glue).
fn child(mode: &str) {
    let page = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    } as usize;
    let target = match mode {
        "guarded" => page as u64,
        _ => 0x10, // unmapped
    };
    let img = Image::load(&pe(&write_byte_code(target)), &LoadOptions::default()).unwrap();
    nativ64_loader::fault::install(img.base(), img.size());
    nativ64_larp::glue::install();
    unsafe { win32_linux::exception::AddVectoredExceptionHandler(1, Some(guard)) };
    GUARDED.store(page, Ordering::SeqCst);
    match mode {
        "host" => unsafe { (0x10 as *mut u8).write_volatile(1) },
        "guarded" => {
            assert_eq!(img.run_main().unwrap(), 7);
            assert_eq!(unsafe { (page as *const u8).read() }, 1);
            // and from host code, on the page guarded again
            unsafe { libc::mprotect(page as *mut c_void, 4096, libc::PROT_READ) };
            unsafe { (page as *mut u8).add(8).write_volatile(2) };
            assert_eq!(RESUMED.load(Ordering::SeqCst), 2);
            println!("GUARDED-OK");
        }
        _ => {
            img.run_main().unwrap();
        }
    }
    std::process::exit(0);
}

fn run_child(mode: &str) -> (i32, String) {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "fault_order", "--nocapture", "--test-threads=1"])
        .env("FAULT_CHILD", mode)
        .env("LARP_LOG", "off")
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    (out.status.code().unwrap_or(-1), text)
}

#[test]
fn fault_order() {
    if let Ok(mode) = std::env::var("FAULT_CHILD") {
        child(&mode);
    }
    let (code, text) = run_child("guarded");
    assert!(
        code == 0 && text.contains("GUARDED-OK"),
        "guarded: exit {code}\n{text}"
    );
    let (code, text) = run_child("guest");
    assert_eq!(code, 139, "guest: {text}");
    assert!(
        text.contains("nativ64: fatal exception 0xc0000005"),
        "guest: {text}"
    );
    let (code, text) = run_child("host");
    assert_eq!(code, 139, "host: {text}");
    assert!(text.contains("nativ64: fatal SIGSEGV"), "host: {text}");
}
