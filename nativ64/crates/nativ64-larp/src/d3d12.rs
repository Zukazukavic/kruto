//! `d3d12_xs.dll` from `larp-gpu`: what the title and its side DLLs import. The entry points
//! are larp-gpu's own (`extern "win64"` on Linux); device creation first hands the renderer
//! what it takes from the runtime ([`setup`]).
//!
//! A copy of the earlier integration's `d3d12.rs` with `victory_gpu` read as `larp_gpu`. Differences:
//! no page mapper (larp-gpu has no `use_page_mapper`; its queue's page-mapping copies are not
//! run), the caches in `larp-cache`, the card budget from `NATIV64_LARP_CARD_BUDGET_MB`, and the
//! console model told in `preinit` ([`early`]), since larp's hook package reads it.

use std::ffi::c_void;
use std::sync::Once;

use larp_gpu::device;
use larp_gpu::object::{Iid, Object, HRESULT};
use nativ64::{Export, Status};

/// `D3D12XboxCreateDevice(adapter, parameters, iid, out)`.
extern "win64" fn create_device(
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HRESULT {
    setup();
    device::create(adapter, parameters, iid, out)
}

/// `XMemAlloc` (the title's allocation hooks included) for committed resources.
extern "win64" fn alloc(size: usize, attributes: u64) -> *mut c_void {
    nativ64_gpu::xmem::alloc(size, attributes)
}

extern "win64" fn free(at: *mut c_void, attributes: u64) {
    nativ64_gpu::xmem::free(at, attributes)
}

/// A host GPU failure ends the run, as the console ends a title.
fn failed(what: &str) -> ! {
    // One failure ends the run: a second thread that fails meanwhile does not print over the
    // first; the first one's exit ends it.
    static ENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ENDING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        loop {
            std::thread::park();
        }
    }
    tracing::error!("nativ64-larp: host GPU failure: {what}");
    eprintln!("nativ64-larp: host GPU failure: {what}");
    // SAFETY: ends the process without unwinding through the title's frames.
    unsafe { libc::_exit(3) }
}

/// The renderer's model for the run's (`nativ64::console`, from `NATIV64_CONSOLE_MODE`).
fn renderer_console(model: nativ64::console::Model) -> larp_gpu::console::Console {
    match model {
        nativ64::console::Model::SeriesX => larp_gpu::console::Console::SeriesX,
        nativ64::console::Model::SeriesS => larp_gpu::console::Console::SeriesS,
    }
}

#[cfg(test)]
mod console_tests {
    use super::renderer_console;
    use larp_gpu::console::Console;
    use nativ64::console::{model_for, Model};

    #[test]
    fn the_renderer_is_told_the_runs_model() {
        assert_eq!(renderer_console(Model::SeriesX), Console::SeriesX);
        assert_eq!(renderer_console(Model::SeriesS), Console::SeriesS);
        // unset, 0x64 and any other number: Series X; 0x60: Series S
        for (mode, console) in [(None, Console::SeriesX), (Some(0x64), Console::SeriesX),
                                (Some(0x61), Console::SeriesX), (Some(0x60), Console::SeriesS)] {
            assert_eq!(renderer_console(model_for(mode)), console, "{mode:?}");
        }
        // what the renderer then reports: its own figures for that model
        assert_eq!(Console::SeriesS.title_memory(), Model::SeriesS.title_memory());
        assert_eq!(Console::SeriesX.title_memory(), Model::SeriesX.title_memory());
    }

    #[test]
    fn the_model_is_told_before_the_first_device() {
        // What `preinit` does; the hook package reads the model before any device is made.
        super::early();
        assert_eq!(larp_gpu::console::current(), renderer_console(nativ64::console::current()));
    }
}

/// `NATIV64_LARP_CARD_BUDGET_MB`: a budget of the card's memory in MiB, in place of the
/// system's where it is lower (larp's `--card-budget`). Unset, empty or not a number: none.
fn card_budget() -> Option<u64> {
    let mb = std::env::var("NATIV64_LARP_CARD_BUDGET_MB").ok()?;
    match mb.trim().parse::<u64>() {
        Ok(mb) if mb > 0 => Some(mb << 20),
        _ => {
            eprintln!("nativ64-larp: NATIV64_LARP_CARD_BUDGET_MB={mb}: not a number of MiB, ignored");
            None
        }
    }
}

/// What the renderer is told before the title's image is loaded (`crate::preinit`): the
/// console model (the run's, `nativ64::console`) and the card budget. The hook package reads
/// the model when the provider places it (`hooks::install`: the UI pool's size for an output
/// size), which is before the first device, so [`setup`] is too late for it. Once.
pub fn early() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        larp_gpu::console::set(renderer_console(nativ64::console::current()));
        larp_gpu::cardmem::ask(card_budget());
    });
}

/// Before the first device: [`early`] (if `preinit` did not run it), the allocator, the
/// failure report and the cache folders.
pub fn setup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        early();
        larp_gpu::resource::use_allocator(alloc, free);
        larp_gpu::on_failure(failed);
        let cache = crate::cache_dir();
        // (the folder `nativ64-run --prepare` fills ahead of the run)
        let shaders = crate::prepare::shaders_dir();
        let pipelines = cache.join("pipelines");
        for d in [&shaders, &pipelines] {
            if let Err(e) = std::fs::create_dir_all(d) {
                tracing::warn!(dir = %d.display(), %e, "nativ64-larp: no cache folder");
            }
        }
        larp_gpu::pipeline::use_pipeline_cache(pipelines);
        larp_gpu::shader_cache::use_shader_cache(shaders);
    });
}

const fn export(name: &'static str, addr: *const ()) -> Export {
    Export {
        module: "d3d12_xs",
        name,
        addr,
        status: Status::Native,
    }
}

pub static EXPORTS: &[Export] = &[
    export(
        "D3D12ConfigureVirtualMemoryX",
        device::configure_virtual_memory as *const (),
    ),
    export("D3D12XboxCreateDevice", create_device as *const ()),
    export(
        "D3D12SerializeRootSignature",
        larp_gpu::root::serialize as *const (),
    ),
    export(
        "D3D12SerializeVersionedRootSignature",
        larp_gpu::root::serialize_versioned as *const (),
    ),
    // The AMD upscaler's (a side DLL).
    export(
        "D3D12CreateRootSignatureDeserializer",
        larp_gpu::root::create_deserializer as *const (),
    ),
    // A data import: the title reads the id at this address.
    export("IID_ID3D12Device", (&raw const device::IID).cast()),
];
