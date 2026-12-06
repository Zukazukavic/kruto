//! Vectored exception handlers on SIGSEGV and SIGBUS, and stack traces.
//!
//! A fault becomes an `EXCEPTION_RECORD` (access violation for SIGSEGV,
//! in-page error for SIGBUS; `ExceptionInformation[0]` 0 read, 1 write,
//! 8 execute, `[1]` the address) and a `CONTEXT` holding the general
//! registers, the instruction pointer, the flags and the x87/SSE state
//! (`FltSave`, the FXSAVE image the kernel saved), and the AVX upper halves
//! through `GetXStateFeaturesMask` and `LocateXStateFeature` while the
//! handlers run. The handlers run in the order Windows runs them; one answering
//! `EXCEPTION_CONTINUE_EXECUTION` resumes the thread with the context's
//! registers (general, flags, x87 and SSE). Otherwise the fault goes to the handler that was installed
//! before ours (Rust's stack-overflow handler, or the host's), or to the
//! default action.
//!
//! A host process with its own SIGSEGV handler can install it after the
//! first `AddVectoredExceptionHandler` and call [`dispatch`] from it.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_POINTERS, EXCEPTION_RECORD};

pub type Handler = unsafe extern "system" fn(*mut EXCEPTION_POINTERS) -> i32;

const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;
const EXCEPTION_ACCESS_VIOLATION: i32 = 0xC000_0005_u32 as i32;
const EXCEPTION_IN_PAGE_ERROR: i32 = 0xC000_0006_u32 as i32;
const STATUS_IN_PAGE_IO_ERROR: usize = 0xC000_009C;
/// CONTEXT_AMD64 | CONTROL | INTEGER | SEGMENTS.
const CONTEXT_FLAGS: u32 = 0x0010_0000 | 0x1 | 0x2 | 0x4;
/// CONTEXT_AMD64 | FLOATING_POINT, with the FXSAVE image there.
const CONTEXT_FLOATING_POINT: u32 = 0x0010_0000 | 0x8;
/// The FXSAVE image's bytes up to the XMM registers' end (the rest is
/// reserved; the kernel keeps its own words there).
const FXSAVE_STATE: usize = 416;
/// The kernel's mark, in an FXSAVE image's reserved bytes (at 464), that an
/// XSAVE area follows it (`FP_XSTATE_MAGIC1`).
const FP_XSTATE_MAGIC1: u32 = 0x4650_5853;

std::thread_local! {
    /// While this thread's handlers run: the CONTEXT made for them and the
    /// kernel's FPU/XSAVE area of the fault it is made from.
    static XSTATE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

/// The kernel's XSAVE area behind `context`, if it is the one the handlers
/// of this thread were given and the kernel saved one: its address.
fn xsave_of(context: *const CONTEXT) -> Option<usize> {
    let (ours, area) = XSTATE.with(std::cell::Cell::get);
    if ours == 0 || ours != context as usize || area == 0 {
        return None;
    }
    // SAFETY: the kernel's FXSAVE image of the fault being handled.
    let magic = unsafe { ((area + 464) as *const u32).read_unaligned() };
    (magic == FP_XSTATE_MAGIC1).then_some(area)
}

/// The features whose state the XSAVE area behind `context` holds (its
/// header's XSTATE_BV): FALSE without one.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetXStateFeaturesMask(context: *const CONTEXT, mask: *mut u64) -> i32 {
    let Some(area) = xsave_of(context) else { return 0 };
    if !mask.is_null() {
        // SAFETY: the XSAVE header follows the FXSAVE image; the caller's out pointer.
        unsafe { *mask = ((area + 512) as *const u64).read_unaligned() };
    }
    1
}

/// Where feature `id` lies in the XSAVE area behind `context` (0 and 1: the
/// FXSAVE image; 2: the AVX upper halves, at the offset the processor
/// gives, in the kernel's standard, uncompacted, layout) and its length.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn LocateXStateFeature(context: *const CONTEXT, id: u32, len: *mut u32) -> *mut c_void {
    let Some(area) = xsave_of(context) else { return std::ptr::null_mut() };
    let (at, n) = match id {
        0 | 1 => (area, 512),
        2 => {
            let leaf = std::arch::x86_64::__cpuid_count(0xd, 2);
            if leaf.eax == 0 {
                return std::ptr::null_mut();
            }
            (area + leaf.ebx as usize, leaf.eax)
        }
        _ => return std::ptr::null_mut(),
    };
    if !len.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *len = n };
    }
    at as *mut c_void
}

/// The handlers, first to run first: a list replaced whole on each change
/// (old lists are leaked, so a signal handler reading one never sees it
/// freed).
static HANDLERS: AtomicPtr<Vec<(usize, Handler)>> = AtomicPtr::new(std::ptr::null_mut());
static CHANGE: Mutex<usize> = Mutex::new(0);
/// The actions in place before ours, for SIGSEGV and SIGBUS.
static mut PREVIOUS: [std::mem::MaybeUninit<libc::sigaction>; 2] = [std::mem::MaybeUninit::uninit(); 2];
static INSTALL: std::sync::Once = std::sync::Once::new();

fn install() {
    INSTALL.call_once(|| {
        crate::memory::prepare();
        // SAFETY: written once, here, before our action can run.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as *const () as usize;
            // On the faulting thread's own stack, as Windows runs them: the
            // alternate stack Rust gives its threads is a few KiB, too
            // small for a CONTEXT and the handlers. (A stack overflow then
            // ends the process without Rust's message.)
            action.sa_flags = libc::SA_SIGINFO;
            libc::sigemptyset(&mut action.sa_mask);
            for (i, sig) in [libc::SIGSEGV, libc::SIGBUS].into_iter().enumerate() {
                let previous = (&raw mut PREVIOUS[i]).cast::<libc::sigaction>();
                libc::sigaction(sig, &action, previous);
            }
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn AddVectoredExceptionHandler(first: u32, handler: Option<Handler>) -> *mut c_void {
    let Some(handler) = handler else {
        return std::ptr::null_mut();
    };
    if let Some(f) = crate::hooks::get().add_vectored_exception_handler {
        return f(first, handler);
    }
    let mut next = CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    *next += 1;
    let id = *next;
    let old = HANDLERS.load(Ordering::Acquire);
    // SAFETY: lists stored here are never freed.
    let mut list = unsafe { old.as_ref() }.cloned().unwrap_or_default();
    if first != 0 {
        list.insert(0, (id, handler));
    } else {
        list.push((id, handler));
    }
    HANDLERS.store(Box::into_raw(Box::new(list)), Ordering::Release);
    drop(next);
    install();
    id as *mut c_void
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RemoveVectoredExceptionHandler(handle: *mut c_void) -> u32 {
    let _g = CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    let old = HANDLERS.load(Ordering::Acquire);
    // SAFETY: as above.
    let mut list = unsafe { old.as_ref() }.cloned().unwrap_or_default();
    let before = list.len();
    list.retain(|&(id, _)| id != handle as usize);
    let removed = list.len() != before;
    HANDLERS.store(Box::into_raw(Box::new(list)), Ordering::Release);
    u32::from(removed)
}

/// Runs the vectored handlers for a SIGSEGV or SIGBUS; true if one of
/// them resumed the thread (its context is then in `uc`).
pub unsafe fn dispatch(sig: i32, info: *mut libc::siginfo_t, uc: *mut c_void) -> bool {
    // SAFETY: lists stored here are never freed.
    let Some(list) = (unsafe { HANDLERS.load(Ordering::Acquire).as_ref() }) else {
        return false;
    };
    if list.is_empty() || uc.is_null() {
        return false;
    }
    // SAFETY: the kernel's signal frame.
    let (uc, info) = unsafe { (&mut *uc.cast::<libc::ucontext_t>(), &*info) };
    let g = &mut uc.uc_mcontext.gregs;
    let err = g[libc::REG_ERR as usize] as usize;
    // SAFETY: the faulting address of a memory fault.
    let at = unsafe { info.si_addr() } as usize;
    let access = if err & 0x10 != 0 {
        8
    } else if err & 0x2 != 0 {
        1
    } else {
        0
    };
    // SAFETY: plain data.
    let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
    record.ExceptionAddress = g[libc::REG_RIP as usize] as *mut c_void;
    record.ExceptionInformation[0] = access;
    // A general protection fault (no address) is reported at -1, as there.
    record.ExceptionInformation[1] = if info.si_code == libc::SI_KERNEL { usize::MAX } else { at };
    if sig == libc::SIGBUS {
        record.ExceptionCode = EXCEPTION_IN_PAGE_ERROR;
        record.NumberParameters = 3;
        record.ExceptionInformation[2] = STATUS_IN_PAGE_IO_ERROR;
    } else {
        record.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        record.NumberParameters = 2;
    }
    // SAFETY: plain data.
    let mut context: CONTEXT = unsafe { std::mem::zeroed() };
    {
        use libc::*;
        let r = |i: i32| g[i as usize] as u64;
        context.ContextFlags = CONTEXT_FLAGS;
        context.Rax = r(REG_RAX);
        context.Rbx = r(REG_RBX);
        context.Rcx = r(REG_RCX);
        context.Rdx = r(REG_RDX);
        context.Rsi = r(REG_RSI);
        context.Rdi = r(REG_RDI);
        context.Rbp = r(REG_RBP);
        context.Rsp = r(REG_RSP);
        context.R8 = r(REG_R8);
        context.R9 = r(REG_R9);
        context.R10 = r(REG_R10);
        context.R11 = r(REG_R11);
        context.R12 = r(REG_R12);
        context.R13 = r(REG_R13);
        context.R14 = r(REG_R14);
        context.R15 = r(REG_R15);
        context.Rip = r(REG_RIP);
        context.EFlags = r(REG_EFL) as u32;
        let segs = r(REG_CSGSFS);
        context.SegCs = segs as u16;
        context.SegGs = (segs >> 16) as u16;
        context.SegFs = (segs >> 32) as u16;
    }
    let fpu = uc.uc_mcontext.fpregs as usize;
    if fpu != 0 {
        context.ContextFlags |= CONTEXT_FLOATING_POINT;
        // SAFETY: the kernel's FXSAVE image (512 bytes), the same layout as
        // XSAVE_FORMAT; both are plain data.
        unsafe {
            std::ptr::copy_nonoverlapping(fpu as *const u8, (&raw mut context.Anonymous.FltSave).cast::<u8>(), 512);
            context.MxCsr = context.Anonymous.FltSave.MxCsr;
        }
    }
    let previous = XSTATE.with(|x| x.replace((&raw const context as usize, fpu)));
    let mut pointers = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: &mut context };
    for &(_, handler) in list {
        // SAFETY: a handler registered for exactly this.
        if unsafe { handler(&mut pointers) } == EXCEPTION_CONTINUE_EXECUTION {
            use libc::*;
            let mut w = |i: i32, v: u64| g[i as usize] = v as i64;
            w(REG_RAX, context.Rax);
            w(REG_RBX, context.Rbx);
            w(REG_RCX, context.Rcx);
            w(REG_RDX, context.Rdx);
            w(REG_RSI, context.Rsi);
            w(REG_RDI, context.Rdi);
            w(REG_RBP, context.Rbp);
            w(REG_RSP, context.Rsp);
            w(REG_R8, context.R8);
            w(REG_R9, context.R9);
            w(REG_R10, context.R10);
            w(REG_R11, context.R11);
            w(REG_R12, context.R12);
            w(REG_R13, context.R13);
            w(REG_R14, context.R14);
            w(REG_R15, context.R15);
            w(REG_RIP, context.Rip);
            w(REG_EFL, u64::from(context.EFlags));
            if fpu != 0 {
                // SAFETY: as above, the state part only.
                unsafe {
                    std::ptr::copy_nonoverlapping((&raw const context.Anonymous.FltSave).cast::<u8>(), fpu as *mut u8, FXSAVE_STATE)
                };
            }
            XSTATE.with(|x| x.set(previous));
            return true;
        }
    }
    XSTATE.with(|x| x.set(previous));
    false
}

extern "C" fn on_signal(sig: i32, info: *mut libc::siginfo_t, uc: *mut c_void) {
    // SAFETY: the kernel's signal frame.
    if unsafe { dispatch(sig, info, uc) } {
        return;
    }
    let i = usize::from(sig == libc::SIGBUS);
    // SAFETY: written once by `install` before this action was set.
    let previous = unsafe { (&raw const PREVIOUS[i]).cast::<libc::sigaction>().read() };
    let h = previous.sa_sigaction;
    if h == libc::SIG_DFL || h == libc::SIG_IGN {
        // The default action: the fault happens again on return, and kills.
        // SAFETY: plain system calls.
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

unsafe extern "C" {
    fn backtrace(buffer: *mut *mut c_void, size: i32) -> i32;
}

/// `RtlCaptureStackBackTrace` on glibc's `backtrace`. Windows' frame 0 is
/// the return address into the caller; glibc's is inside this function,
/// so it is dropped.
#[unsafe(no_mangle)]
#[inline(never)]
pub unsafe extern "system" fn RtlCaptureStackBackTrace(skip: u32, count: u32, out: *mut *mut c_void, hash: *mut u32) -> u16 {
    let want = (skip as usize + count as usize + 1).min(256);
    let mut frames = [std::ptr::null_mut(); 256];
    // SAFETY: our buffer of `want` entries.
    let n = unsafe { backtrace(frames.as_mut_ptr(), want as i32) }.max(0) as usize;
    // Frame 0 is in this function.
    let got: Vec<*mut c_void> = frames[..n].iter().skip(1 + skip as usize).take(count as usize).copied().collect();
    // SAFETY: the caller's `count` entries and hash.
    unsafe {
        for (i, &f) in got.iter().enumerate() {
            *out.add(i) = f;
        }
        if !hash.is_null() {
            *hash = got.iter().fold(0u32, |h, &f| h.wrapping_add(f as usize as u32));
        }
    }
    got.len() as u16
}

/// No unwind information is known for any address (the title's is in its
/// PE image, which the host maps; ours is DWARF): null. larp-gpu's
/// diagnostics stack walk (`writers.rs`) then takes every frame for a leaf,
/// so its chains are words off the stack, not frames.
#[unsafe(no_mangle)]
pub extern "system" fn RtlLookupFunctionEntry(_pc: u64, base: *mut u64, _history: *mut c_void) -> *mut c_void {
    if !base.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *base = 0 };
    }
    std::ptr::null_mut()
}

/// Not reached while [`RtlLookupFunctionEntry`] finds nothing; changes no
/// context and returns no handler.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn RtlVirtualUnwind(
    _kind: u32,
    _base: u64,
    _pc: u64,
    _entry: *const c_void,
    _context: *mut c_void,
    _data: *mut *mut c_void,
    _frame: *mut u64,
    _pointers: *mut c_void,
) -> *mut c_void {
    crate::unsupported!("RtlVirtualUnwind");
    std::ptr::null_mut()
}

/// The signals whose actions LLVM (in DXC's `libdxcompiler.so` and
/// `libdxil.so`) takes over when it is loaded or compiles: its handler
/// puts back the actions that were there before it and re-raises, so a
/// fault taken while it stands is not the vectored handlers', and one taken
/// after it put back actions older than ours is not either (a test process
/// with DXC loaded before the first `AddVectoredExceptionHandler` died at
/// its next guarded write, 2026-11-27).
const LLVM_SIGNALS: [i32; 16] = [
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGPIPE,
    libc::SIGTERM,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGILL,
    libc::SIGTRAP,
    libc::SIGABRT,
    libc::SIGFPE,
    libc::SIGBUS,
    libc::SIGSEGV,
    libc::SIGQUIT,
    libc::SIGSYS,
    libc::SIGXCPU,
    libc::SIGXFSZ,
];

/// Keeps the process's signal actions from a DXC library: made before a call
/// that may load DXC or have it compile, it puts back, when dropped, every
/// action of [`LLVM_SIGNALS`] that now runs code of a library whose file
/// name holds "dxcompiler" or "dxil" (and nothing else: an action someone
/// else set meanwhile stays).
pub(crate) struct KeepSignals([libc::sigaction; LLVM_SIGNALS.len()]);

impl KeepSignals {
    pub(crate) fn new() -> KeepSignals {
        // SAFETY: plain data, filled by the queries.
        let mut saved: [libc::sigaction; LLVM_SIGNALS.len()] = unsafe { std::mem::zeroed() };
        for (i, &sig) in LLVM_SIGNALS.iter().enumerate() {
            // SAFETY: a query into our own structure.
            unsafe { libc::sigaction(sig, std::ptr::null(), &mut saved[i]) };
        }
        KeepSignals(saved)
    }
}

/// Whether `handler` (an action's function) lies in a DXC library.
fn of_dxc(handler: usize) -> bool {
    if handler == libc::SIG_DFL || handler == libc::SIG_IGN {
        return false;
    }
    // SAFETY: plain data the loader fills in.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: an address; the loader only looks it up.
    if unsafe { libc::dladdr(handler as *const c_void, &mut info) } == 0 || info.dli_fname.is_null() {
        return false;
    }
    // SAFETY: the loader's NUL-terminated name.
    let name = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy();
    name.contains("dxcompiler") || name.contains("dxil")
}

impl Drop for KeepSignals {
    fn drop(&mut self) {
        let mut put_back = Vec::new();
        for (i, &sig) in LLVM_SIGNALS.iter().enumerate() {
            // SAFETY: plain data, filled by the query.
            let mut now: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: a query into our own structure.
            unsafe { libc::sigaction(sig, std::ptr::null(), &mut now) };
            if now.sa_sigaction != self.0[i].sa_sigaction && of_dxc(now.sa_sigaction) {
                // SAFETY: the action that was in place before the call.
                unsafe { libc::sigaction(sig, &self.0[i], std::ptr::null_mut()) };
                put_back.push(sig);
            }
        }
        if !put_back.is_empty() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(
                    signals = ?put_back,
                    "win32-linux: DXC's LLVM set signal handlers of its own; the ones before it are back (said once)"
                )
            });
        }
    }
}

/// `sigaction` as a DXC library sees it once [`tame_dxc`] has run: nothing is
/// changed, and the action asked about is the one in place, so LLVM keeps
/// that as the one "before" it and never puts a handler of its own in front
/// of ours. (It would otherwise do so during compiles, on other threads'
/// faults too: a test process lost a write fault on guarded memory to it,
/// 2026-11-27.)
unsafe extern "C" fn dxc_sigaction(sig: i32, _act: *const libc::sigaction, old: *mut libc::sigaction) -> i32 {
    if !old.is_null() {
        // SAFETY: the caller's out pointer; a query only.
        return unsafe { libc::sigaction(sig, std::ptr::null(), old) };
    }
    0
}

/// `signal` likewise: the handler in place, nothing changed.
unsafe extern "C" fn dxc_signal(sig: i32, _handler: libc::sighandler_t) -> libc::sighandler_t {
    // SAFETY: plain data, filled by the query.
    let mut now: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a query.
    unsafe { libc::sigaction(sig, std::ptr::null(), &mut now) };
    now.sa_sigaction
}

/// Points the `sigaction` and `signal` imports of every loaded DXC library
/// (a file name holding "dxcompiler" or "dxil") at [`dxc_sigaction`] and
/// [`dxc_signal`], by their GOT slots. Called after such a library loads
/// (its constructors' actions are put back by [`KeepSignals`]). Each library
/// once.
pub(crate) fn tame_dxc() {
    static DONE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    unsafe extern "C" fn each(info: *mut libc::dl_phdr_info, _size: usize, data: *mut c_void) -> i32 {
        // SAFETY: the loader's description of one object, for this call.
        let info = unsafe { &*info };
        if info.dlpi_name.is_null() {
            return 0;
        }
        // SAFETY: the loader's NUL-terminated name.
        let name = unsafe { std::ffi::CStr::from_ptr(info.dlpi_name) }.to_string_lossy();
        if !(name.contains("dxcompiler") || name.contains("dxil")) {
            return 0;
        }
        let base = info.dlpi_addr as usize;
        {
            let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
            if done.contains(&base) {
                return 0;
            }
            done.push(base);
        }
        // SAFETY: the object's own program headers and dynamic section, as
        // the loader mapped them.
        let patched = unsafe { patch_got(info, base) };
        // Nothing is logged here: the loader holds its lock over this walk, and a first
        // event on a thread registers a thread-local destructor, which takes the lock
        // `dlopen` holds while it waits for this one.
        // SAFETY: `data` is the caller's list, alive for the walk.
        unsafe { &mut *data.cast::<Vec<(String, usize)>>() }.push((name.into_owned(), patched));
        0
    }
    // SAFETY: the loader's walk over the loaded objects.
    let mut found: Vec<(String, usize)> = Vec::new();
    unsafe { libc::dl_iterate_phdr(Some(each), (&raw mut found).cast()) };
    for (name, patched) in found {
        tracing::info!(library = %name, patched, "win32-linux: DXC's signal-handler calls go nowhere (LLVM keeps none of its own in front of ours)");
    }
}

/// Rewrites the object's GOT slots of `sigaction` and `signal`; how many.
unsafe fn patch_got(info: &libc::dl_phdr_info, base: usize) -> usize {
    const DT_NULL: i64 = 0;
    const DT_PLTRELSZ: i64 = 2;
    const DT_STRTAB: i64 = 5;
    const DT_SYMTAB: i64 = 6;
    const DT_RELA: i64 = 7;
    const DT_RELASZ: i64 = 8;
    const DT_JMPREL: i64 = 23;
    const R_X86_64_GLOB_DAT: u64 = 6;
    const R_X86_64_JUMP_SLOT: u64 = 7;
    // SAFETY (all): the loader's mapping of the object; slots written are
    // its GOT entries, made writable for the write.
    unsafe {
        let headers = std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize);
        let Some(dynamic) = headers.iter().find(|h| h.p_type == libc::PT_DYNAMIC) else { return 0 };
        let mut d = (base + dynamic.p_vaddr as usize) as *const [i64; 2];
        let (mut strtab, mut symtab, mut tables) = (0usize, 0usize, [(0usize, 0usize); 2]);
        // glibc relocates these in place on x86-64; an unrelocated one is
        // below the base.
        let at = |p: i64| if (p as usize) < base { base + p as usize } else { p as usize };
        while (*d)[0] != DT_NULL {
            let [tag, value] = *d;
            match tag {
                DT_STRTAB => strtab = at(value),
                DT_SYMTAB => symtab = at(value),
                DT_JMPREL => tables[0].0 = at(value),
                DT_PLTRELSZ => tables[0].1 = value as usize,
                DT_RELA => tables[1].0 = at(value),
                DT_RELASZ => tables[1].1 = value as usize,
                _ => {}
            }
            d = d.add(1);
        }
        if strtab == 0 || symtab == 0 {
            return 0;
        }
        let mut patched = 0;
        for (table, bytes) in tables {
            if table == 0 {
                continue;
            }
            // Elf64_Rela: offset, info, addend.
            for r in std::slice::from_raw_parts(table as *const [u64; 3], bytes / 24) {
                let kind = r[1] & 0xffff_ffff;
                if kind != R_X86_64_JUMP_SLOT && kind != R_X86_64_GLOB_DAT {
                    continue;
                }
                // Elf64_Sym: name (u32), info, other, section (u16), value, size.
                let sym = (symtab + 24 * (r[1] >> 32) as usize) as *const u32;
                let name = std::ffi::CStr::from_ptr((strtab + *sym as usize) as *const libc::c_char).to_bytes();
                let to = match name {
                    b"sigaction" | b"__sigaction" => dxc_sigaction as *const () as usize,
                    b"signal" | b"sysv_signal" | b"__sysv_signal" | b"bsd_signal" => dxc_signal as *const () as usize,
                    _ => continue,
                };
                let slot = base + r[0] as usize;
                // (The page stays writable: whether it was before, RELRO
                // or not, is not known here, and the next page may be data.)
                let page = slot & !4095;
                if libc::mprotect(page as *mut c_void, 4096, libc::PROT_READ | libc::PROT_WRITE) != 0 {
                    continue;
                }
                (slot as *mut usize).write_volatile(to);
                patched += 1;
            }
        }
        patched
    }
}
