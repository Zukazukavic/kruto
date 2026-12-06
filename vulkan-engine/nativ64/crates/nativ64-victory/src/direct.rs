use anyhow::Result;
use std::sync::{Arc, Once};
use victory_vulkan::Backing;
struct Physical(Arc<nativ64_gpu::xmem::PinnedRange>);
impl victory_vulkan::PageLease for Physical {
    fn reusable(&self) -> bool {
        self.0.reusable()
    }
}
fn backing(at: usize, size: usize) -> Result<Option<Backing>> {
    let Some(pin) = nativ64_gpu::xmem::pin_backing(at, size)? else {
        return Ok(None);
    };
    Ok(Some(Backing {
        file: pin.file.clone(),
        runs: pin.runs.clone(),
        lease: Arc::new(Physical(pin)),
    }))
}
pub(super) fn setup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        victory_gpu::vulkan::select_direct();
        victory_gpu::resource::use_allocator(super::d3d12::alloc, super::d3d12::free);
        // CopyPageMappingsBatchX maps pool pages into tiled resources through it, as for the
        // reference host. Work in flight keeps the physical pages it leased (`backing`).
        victory_gpu::resource::use_page_mapper(super::d3d12::map_alias);
        victory_gpu::console::set(super::d3d12::renderer_console(nativ64::console::current()));
        victory_gpu::vulkan::runtime::use_cache(
            std::env::var_os("VICTORY_VK_CACHE_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| super::cache_dir().join("vulkan")),
        );
        victory_gpu::vulkan::install_backing(backing);
        victory_vulkan::tiling::install_xor_codec(tiling::codec);
        nativ64_gpu::xmem::on_pin_retirement(victory_gpu::vulkan::runtime::evict_retired_pages);
        victory_gpu::vulkan::runtime::install_private(private);
        victory_gpu::vulkan::install_present(present);
        nativ64::windowing::on_surface_release(detach);
    });
}

fn detach() {
    if victory_gpu::vulkan::active() {
        if let Err(e) = victory_gpu::vulkan::runtime::detach_output() {
            eprintln!("nativ64-victory: retire output: {e}");
        }
    }
}
fn present(queue: u64, resource: usize, overlay: Option<usize>, tokens: [u64; 2]) -> Result<()> {
    use anyhow::Context;
    use nativ64::windowing::{self, RawSurface};
    #[cfg(feature = "vulkan-client")]
    let offscreen_size = super::synthetic::requested_size();
    #[cfg(not(feature = "vulkan-client"))]
    let offscreen_size = None;
    if std::env::var("NATIV64_WINDOW").as_deref() == Ok("headless") {
        return unsafe {
            victory_gpu::vulkan::runtime::present_to(
                queue,
                resource,
                victory_gpu::vulkan::runtime::Output::Offscreen(offscreen_size),
                overlay,
                tokens,
            )
        };
    }
    let hwnd = windowing::main_window().context("no window for PresentX")?;
    #[cfg(feature = "vulkan-client")]
    let size = super::synthetic::requested_size();
    #[cfg(not(feature = "vulkan-client"))]
    let size = None;
    windowing::with_content_output(
        hwnd,
        size,
        |RawSurface::Wayland { display, surface }, width, height| {
            let target = victory_vulkan::WindowTarget {
                display: display as usize,
                surface: surface as usize,
                width,
                height,
            };
            unsafe {
                victory_gpu::vulkan::runtime::present_to(
                    queue,
                    resource,
                    victory_gpu::vulkan::runtime::Output::Wayland(target),
                    overlay,
                    tokens,
                )
            }
        },
    )
    .context("Wayland content surface unavailable")?
}

extern "win64" fn deserialize(
    _: *const std::ffi::c_void,
    _: usize,
    _: *const victory_gpu::object::Iid,
    out: *mut *mut std::ffi::c_void,
) -> i32 {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    victory_gpu::vulkan::unsupported_export("root-signature-deserializer")
}
pub(super) static DESERIALIZER: nativ64::Export = nativ64::Export {
    module: "d3d12_xs",
    name: "D3D12CreateRootSignatureDeserializer",
    addr: deserialize as *const (),
    status: nativ64::Status::Native,
};

struct Private(nativ64_gpu::xmem::PrivateRange);
impl victory_gpu::vulkan::runtime::PrivateBacking for Private {
    fn id(&self) -> u64 {
        self.0.id()
    }
    fn read(&self) -> Result<Option<Vec<u8>>> {
        Ok(self.0.access(false, |at, len| {
            let mut bytes = vec![0; len];
            unsafe { std::ptr::copy_nonoverlapping(at, bytes.as_mut_ptr(), len) };
            bytes
        })?)
    }
    fn merge(&self, before: &[u8], after: &[u8]) -> Result<bool> {
        anyhow::ensure!(before.len() == after.len(), "staged writeback length");
        Ok(self
            .0
            .access(true, |at, len| -> Result<()> {
                anyhow::ensure!(len == after.len(), "version length");
                let mut i = 0;
                while i < len {
                    if before[i] == after[i] {
                        i += 1;
                        continue;
                    }
                    let start = i;
                    i += 1;
                    while i < len && before[i] != after[i] {
                        i += 1;
                    }
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            after.as_ptr().add(start),
                            at.add(start),
                            i - start,
                        )
                    };
                }
                Ok(())
            })?
            .transpose()?
            .is_some())
    }
}
fn private(
    at: usize,
    len: usize,
) -> Result<Option<Arc<dyn victory_gpu::vulkan::runtime::PrivateBacking>>> {
    Ok(nativ64_gpu::xmem::track_private(at, len)?
        .map(|r| Arc::new(Private(r)) as Arc<dyn victory_gpu::vulkan::runtime::PrivateBacking>))
}

pub(super) static MEMORY_CONFIG: nativ64::Export = nativ64::Export {
    module: "d3d12_xs",
    name: "D3D12ConfigureVirtualMemoryX",
    addr: victory_gpu::device::configure_direct_memory as *const (),
    status: nativ64::Status::Native,
};

mod tiling;
