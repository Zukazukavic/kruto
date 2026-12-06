//! `d3d12_xs.dll` from `victory-gpu`: what the title and its side DLLs import. The entry
//! points are victory-gpu's own (`extern "win64"`); device creation first hands the
//! renderer what it takes from the runtime ([`setup`]).

use std::ffi::c_void;
use std::sync::Once;

use nativ64::{Export, Status};
use victory_gpu::device;
use victory_gpu::object::{Iid, Object, HRESULT};

/// `D3D12XboxCreateDevice(adapter, parameters, iid, out)`.
extern "win64" fn create_device(
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HRESULT {
    match crate::host_choice() {
        Ok("d3d12") => {}
        #[cfg(feature = "direct-vulkan")]
        Ok("vulkan") => {
            crate::direct::setup();
            return unsafe { victory_gpu::vulkan::create_device(adapter, parameters, iid, out) };
        }
        why => {
            eprintln!("nativ64-victory: renderer selection failed: {why:?}");
            if !out.is_null() {
                unsafe {
                    out.write(std::ptr::null());
                }
            }
            return 0x80004001u32 as HRESULT;
        }
    }
    setup();
    device::create(adapter, parameters, iid, out.cast())
}

/// `XMemAlloc` (the title's allocation hooks included) for committed resources.
pub(crate) extern "win64" fn alloc(size: usize, attributes: u64) -> *mut c_void {
    nativ64_gpu::xmem::alloc(size, attributes)
}

pub(crate) extern "win64" fn free(at: *mut c_void, attributes: u64) {
    nativ64_gpu::xmem::free(at, attributes)
}

const PAGE: u64 = 64 << 10;

/// The queues' page-mapping copies: the pages shown at `[from, from + len)` shown at `to`
/// too (`from` 0: fresh zeros). The page observer brackets the change with
/// `title_memory_remapping` / `title_memory_remapped` and reports the new views.
pub(crate) fn map_alias(to: u64, from: u64, len: u64) -> bool {
    if len == 0 || len % PAGE != 0 {
        return false;
    }
    let pages = (len / PAGE) as usize;
    if from == 0 {
        return nativ64_gpu::xmem::unmap_pages(to as usize, pages);
    }
    let src: Vec<usize> = (0..pages as u64)
        .map(|k| (from + k * PAGE) as usize)
        .collect();
    nativ64_gpu::xmem::alias_pages(to as usize, &src)
}

/// A host GPU failure ends the run, as the console ends a title.
fn failed(what: &str) -> ! {
    // One failure ends the run: a second thread that fails meanwhile (victory-gpu holds such
    // failures back until a stalled card's report is written, then lets them go) does not
    // print over the first; the first one's exit ends it.
    static ENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ENDING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        loop {
            std::thread::park();
        }
    }
    tracing::error!("nativ64-victory: host GPU failure: {what}");
    eprintln!("nativ64-victory: host GPU failure: {what}");
    // SAFETY: ends the process without unwinding through the title's frames.
    unsafe { libc::_exit(3) }
}

/// The renderer's model for the run's (`nativ64::console`, from `NATIV64_CONSOLE_MODE`).
pub(crate) fn renderer_console(model: nativ64::console::Model) -> victory_gpu::console::Console {
    match model {
        nativ64::console::Model::SeriesX => victory_gpu::console::Console::SeriesX,
        nativ64::console::Model::SeriesS => victory_gpu::console::Console::SeriesS,
    }
}

#[cfg(test)]
mod console_tests {
    use super::renderer_console;
    use nativ64::console::{model_for, Model};
    use victory_gpu::console::Console;

    #[test]
    fn the_renderer_is_told_the_runs_model() {
        assert_eq!(renderer_console(Model::SeriesX), Console::SeriesX);
        assert_eq!(renderer_console(Model::SeriesS), Console::SeriesS);
        // unset, 0x64 and any other number: Series X, as before; 0x60: Series S
        for (mode, console) in [(None, Console::SeriesX), (Some(0x64), Console::SeriesX),
                                (Some(0x61), Console::SeriesX), (Some(0x60), Console::SeriesS)] {
            assert_eq!(renderer_console(model_for(mode)), console, "{mode:?}");
        }
        // what the renderer then reports: its own figures for that model
        assert_eq!(Console::SeriesS.title_memory(), Model::SeriesS.title_memory());
        assert_eq!(Console::SeriesX.title_memory(), Model::SeriesX.title_memory());
    }
}

/// A prepare's child (`crate::prepare`): the failure report and the console model as a run
/// has them. The caches are the prepare's to choose; no title memory is allocated.
pub(crate) fn setup_prepare() {
    victory_gpu::on_failure(failed);
    victory_gpu::console::set(renderer_console(nativ64::console::current()));
}

/// Before the first device: the allocator, the page mapper, the failure report, the console
/// model (the run's, `nativ64::console`) and the cache folders.
pub fn setup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        victory_gpu::resource::use_allocator(alloc, free);
        victory_gpu::resource::use_page_mapper(map_alias);
        victory_gpu::on_failure(failed);
        victory_gpu::console::set(renderer_console(nativ64::console::current()));
        let cache = crate::cache_dir();
        let shaders = cache.join("shaders");
        let pipelines = cache.join("pipelines");
        for d in [&shaders, &pipelines] {
            if let Err(e) = std::fs::create_dir_all(d) {
                tracing::warn!(dir = %d.display(), %e, "nativ64-victory: no cache folder");
            }
        }
        victory_gpu::pipeline::use_pipeline_cache(pipelines);
        victory_gpu::shader_cache::use_shader_cache(shaders);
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
        victory_gpu::root::serialize as *const (),
    ),
    export(
        "D3D12SerializeVersionedRootSignature",
        victory_gpu::root::serialize_versioned as *const (),
    ),
    // The AMD upscaler's (a side DLL).
    export(
        "D3D12CreateRootSignatureDeserializer",
        victory_gpu::root::create_deserializer as *const (),
    ),
    // A data import: the title reads the id at this address.
    export("IID_ID3D12Device", (&raw const device::IID).cast()),
];
