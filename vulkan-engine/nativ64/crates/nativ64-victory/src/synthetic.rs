//! A standalone process using the same import lookup, device creation, XMem
//! and console COM slots as the loader. No title executable is involved.
use anyhow::{ensure, Context, Result};
use nativ64_gpu::xmem::{
    XMemAllocatePhysicalPages, XMemFreePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc,
};
use std::{
    ffi::c_void,
    path::PathBuf,
    ptr,
    sync::{
        atomic::{AtomicU64, Ordering},
        OnceLock,
    },
};
use victory_vulkan_client::workload::{self, PAGE, PAGES};
pub(crate) static CACHE: OnceLock<PathBuf> = OnceLock::new();

static SIZE: AtomicU64 = AtomicU64::new(0);
pub(crate) fn requested_size() -> Option<(u32, u32)> {
    let v = SIZE.load(Ordering::Relaxed);
    (v != 0).then_some(((v >> 32) as u32, v as u32))
}
unsafe extern "win64" fn proc(hwnd: usize, msg: u32, w: usize, l: isize) -> isize {
    nativ64::windowing::def_window_proc(hwnd, msg, w, l)
}
fn create_window() -> Result<usize> {
    use nativ64::windowing::{self, WndClassExA, WS_VISIBLE};
    let backend =
        nativ64_gpu::wsi::wayland::WaylandBackend::new().map_err(|e| anyhow::anyhow!("{e}"))?;
    windowing::set_backend(Box::new(backend));
    let name = c"nativ64-vulkan-test";
    let wc = WndClassExA {
        cb_size: size_of::<WndClassExA>() as u32,
        style: 0,
        wnd_proc: proc as *const () as usize,
        cb_cls_extra: 0,
        cb_wnd_extra: 0,
        h_instance: 0,
        h_icon: 0,
        h_cursor: 0,
        hbr_background: 0,
        menu_name: ptr::null(),
        class_name: name.as_ptr().cast(),
        h_icon_sm: 0,
    };
    ensure!(
        unsafe { windowing::register_class(&wc) } != 0,
        "register test window"
    );
    let hwnd = unsafe {
        windowing::create_window(
            0,
            name.as_ptr().cast(),
            c"VIctory Vulkan test".as_ptr().cast(),
            WS_VISIBLE,
            0,
            0,
            320,
            240,
            0,
            0,
            0,
            0,
        )
    };
    ensure!(
        hwnd != 0 && windowing::wait_window_configured(hwnd, 5000),
        "configure test window"
    );
    Ok(hwnd)
}

struct Pages {
    compiler: Option<std::sync::mpsc::Sender<()>>,
    base: usize,
    alias: usize,
    slots: Vec<usize>,
    hwnd: Option<usize>,
    panel: bool,
    unreadable_surface: bool,
    alpha: u8,
    red: u8,
}
impl Pages {
    fn new(fragmented: bool) -> Result<Self> {
        let reserve =
            |n| unsafe { XMemVirtualAlloc(ptr::null_mut(), n * PAGE, 0x2000, 3, 4) } as usize;
        let base = reserve(PAGES);
        let alias = reserve(1);
        ensure!(base != 0 && alias != 0, "reserve synthetic title pages");
        let mut slots = vec![0; PAGES + 2];
        let mut n = slots.len();
        ensure!(
            unsafe { XMemAllocatePhysicalPages(0, &mut n, slots.as_mut_ptr()) } == 1
                && n == slots.len(),
            "allocate physical pages"
        );
        let result = Self {
            compiler: None,
            base,
            alias,
            slots,
            hwnd: None,
            panel: false,
            unreadable_surface: false,
            alpha: 128,
            red: 255,
        };
        result.map(base, &result.slots[..PAGES])?;
        if fragmented {
            result.map(base + 4 * PAGE, &result.slots[PAGES + 1..PAGES + 2])?;
        }
        result.map(alias, &result.slots[3..4])?;
        Ok(result)
    }
    fn map(&self, at: usize, slots: &[usize]) -> Result<()> {
        ensure!(
            unsafe { XMemMapPhysicalPages(at as *mut c_void, slots.len(), slots.as_ptr()) }
                as usize
                == at,
            "map physical pages"
        );
        Ok(())
    }
}
impl Drop for Pages {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd.take() {
            nativ64::windowing::destroy_window(hwnd);
        }
        unsafe {
            XMemFreePhysicalPages(self.slots.len(), self.slots.as_ptr());
        }
    }
}
impl workload::Observer for Pages {
    fn submitted(&mut self) -> Result<()> {
        if let Some(release) = self.compiler.take() {
            release
                .send(())
                .context("submission waited for the compiler")?;
        }
        Ok(())
    }
    fn remap_output(&mut self) -> Result<usize> {
        self.map(self.base + 3 * PAGE, &self.slots[PAGES..PAGES + 1])?;
        unsafe {
            ptr::write_bytes((self.base + 3 * PAGE) as *mut u8, 0xcd, PAGE);
        }
        Ok(self.alias)
    }
    fn presented(&mut self, frame: usize) -> Result<()> {
        if super::host_choice() != Ok("vulkan") {
            return Ok(());
        }
        let (count, recreated, bytes) = victory_gpu::vulkan::runtime::presented_frame()?;
        ensure!(count == frame as u64 + 1, "missing presentation");
        let rgba = if frame == 0 {
            [self.red, 0, 0, self.alpha]
        } else {
            [0, 0, 0, self.alpha]
        };
        if self.panel {
            let width = 192;
            ensure!(bytes.len() == width * 64 * 4, "wrong offscreen resize");
            let glyph = |col: usize, row: usize| -> Vec<u8> {
                (0..7)
                    .map(|y| {
                        (0..5).fold(0, |bits, x| {
                            let at = 4 * ((3 + 9 * row + y) * width + 3 + 6 * col + x);
                            (bits << 1) | u8::from(bytes[at..at + 4] == [255; 4])
                        })
                    })
                    .collect()
            };
            // Read the host label and count from the composed pixels.
            ensure!(
                glyph(5, 0) == [17, 17, 17, 17, 17, 10, 4],
                "VULKAN label missing"
            );
            let expected_digit = if frame == 0 {
                [14, 17, 19, 21, 25, 17, 14]
            } else {
                [14, 17, 1, 6, 8, 16, 31]
            };
            ensure!(
                glyph(12, 1) == expected_digit,
                "unsupported-count glyph {:?}",
                glyph(12, 1)
            );
            ensure!(
                bytes[bytes.len() - 4..]
                    .iter()
                    .zip(rgba)
                    .all(|(&a, b)| a.abs_diff(b) <= 1),
                "panel covered frame outside its box"
            );
        } else {
            ensure!(
                bytes
                    .chunks_exact(4)
                    .all(|px| px.iter().zip(rgba).all(|(&a, b)| a.abs_diff(b) <= 1)),
                "presentation readback differs from drawn target"
            );
        }
        if self.hwnd.is_some() {
            ensure!(
                recreated >= frame as u64 + 1,
                "swapchain was not recreated on requested resize"
            );
            if let Some(actual) = victory_gpu::vulkan::runtime::wayland_pixels()? {
                ensure!(
                    actual.len() == bytes.len()
                        && actual.iter().zip(&bytes).all(|(&v, &b)| v.abs_diff(b) <= 1),
                    "swapchain image differs from composed frame"
                );
            } else {
                self.unreadable_surface = true;
            }
            SIZE.store((96u64 << 32) | 64, Ordering::Relaxed);
        }
        Ok(())
    }
}
pub(super) type Resolver = fn(&str, &str) -> Option<&'static nativ64::Export>;
fn check(args: &[String], lookup: Resolver) -> Result<u8> {
    ensure!(super::selected(), "set NATIV64_D3D12=victory");
    let host = super::host_choice().map_err(anyhow::Error::msg)?;
    let held = args.iter().any(|s| s == "--held");
    let indirect = args.iter().any(|s| s == "--indirect");
    let fragmented = args.iter().any(|s| s == "--fragmented");
    let alias = args.iter().any(|s| s == "--alias");
    let private = args.iter().any(|s| s == "--private");
    let render_only = args.iter().any(|s| s == "--render-only");
    let frame_token = args.iter().any(|s| s == "--frame-token");
    let device11 = args.iter().any(|s| s == "--device11");
    let keep_samples = args.iter().any(|s| s == "--keep-samples");
    let msaa = keep_samples || args.iter().any(|s| s == "--msaa");
    let quarter_alpha = args.iter().any(|s| s == "--quarter-alpha");
    let panel = args.iter().any(|s| s == "--overlay");
    let window = args.iter().any(|s| s == "--wayland");
    let mut path = None;
    let mut image_probe = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--held"
            | "--wayland"
            | "--fragmented"
            | "--indirect"
            | "--private"
            | "--alias"
            | "--raster"
            | "--root-bindings"
            | "--null-cbv"
            | "--wrong-root-type"
            | "--ownership"
            | "--exports"
            | "--raw-address"
            | "--raw-address-refusal"
            | "--xg"
            | "--placed-heap"
            | "--msaa"
            | "--keep-samples"
            | "--memory-order"
            | "--pipeline-pending"
            | "--frame-token"
            | "--two-planes"
            | "--token-order"
            | "--device11"
            | "--quarter-alpha"
            | "--overlay"
            | "--render-only" => {}
            "--image-views" => image_probe = Some(it.next().context("missing image probe name")?),
            "--output" => path = Some(it.next().context("missing output file")?),
            _ => anyhow::bail!("unknown self-test argument {arg}"),
        }
    }
    ensure!(
        !held || host == "vulkan",
        "--held tests the direct host's mapping lease"
    );
    let dir = tempfile::tempdir()?;
    let _ = CACHE.set(dir.path().to_path_buf());
    super::default_env(
        "VKD3D_SHADER_CACHE_PATH",
        dir.path().join("vkd3d").as_os_str(),
    );
    std::fs::create_dir_all(dir.path().join("vkd3d"))?;
    super::default_env("VICTORY_DRIVER_WATCH", "0");
    super::default_env(
        "VICTORY_MENU_FILE",
        dir.path().join("settings.txt").as_os_str(),
    );
    if host == "d3d12" && !victory_gpu::vulkan::reference_available() {
        println!("SKIP console-process: reference D3D12 device unavailable");
        return Ok(77);
    }
    if panel {
        ensure!(
            host == "vulkan" && !window,
            "--overlay checks offscreen output"
        );
        std::env::set_var("VICTORY_PANEL", "1");
        SIZE.store((192u64 << 32) | 64, Ordering::Relaxed);
    }
    super::install();
    ensure!(
        !private || !held,
        "a held private write has no second CPU alias; use --fragmented for the remap test"
    );
    let mut pages = Pages::new(fragmented)?;
    pages.panel = panel;
    if quarter_alpha {
        pages.alpha = 64;
    }
    if msaa {
        pages.red = 64;
        pages.alpha /= 4;
    }
    if alias && !private {
        pages.map(pages.base + 10 * PAGE, &pages.slots[1..2])?;
    }
    if private {
        ensure!(
            nativ64_gpu::xmem::unmap_pages(pages.base + PAGE, 1)
                && nativ64_gpu::xmem::unmap_pages(pages.base + 3 * PAGE, 1),
            "make private test ranges"
        );
    }
    if window {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            println!("SKIP Wayland surface: WAYLAND_DISPLAY unavailable");
            return Ok(77);
        }
        victory_gpu::vulkan::runtime::verify_wayland_copies();
        pages.hwnd = Some(create_window()?);
        SIZE.store((64u64 << 32) | 48, Ordering::Relaxed);
    }
    if args.iter().any(|s| s == "--xg") {
        ensure!(
            host == "vulkan",
            "XG equation probe selects the direct host"
        );
        xg::run(pages.base, lookup)?;
        ensure!(
            victory_gpu::vulkan::unsupported_counts().is_empty(),
            "XG refused a layout operation"
        );
        println!(
            "PASS console-xg-copies model={:?}",
            nativ64::console::current()
        );
        return Ok(0);
    }
    if args.iter().any(|s| s == "--exports") {
        ensure!(host == "vulkan", "direct namespace probe");
        for _ in 0..2 {
            ensure!(lookup("D3D12_XS.dll", "GeneratedMissing").is_none());
        }
        ensure!(lookup("xg_xs.dll", "XGCreateTextureComputer").is_some());
        ensure!(
            victory_gpu::vulkan::unsupported_counts().get("export/d3d12_xs/GeneratedMissing")
                == Some(&2)
        );
        println!("PASS console-export-ownership");
        return Ok(0);
    }
    let export = lookup("d3d12_xs", "D3D12XboxCreateDevice").context("no console device entry")?;
    type Create = extern "win64" fn(
        *const c_void,
        *const u32,
        *const victory_gpu::object::Iid,
        *mut *const victory_gpu::object::Object,
    ) -> i32;
    let create: Create = unsafe { std::mem::transmute(export.addr) };
    let mut device = ptr::null();
    let newer = victory_gpu::object::guid(
        0x5405c344,
        0xd457,
        0x444e,
        [0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39],
    );
    let hr = create(
        ptr::null(),
        &victory_gpu::device::CHECKED_VERSION,
        if device11 {
            &newer
        } else {
            &victory_gpu::device::IID
        },
        &mut device,
    );
    if host == "vulkan"
        && hr < 0
        && victory_gpu::vulkan::unsupported_counts()
            .keys()
            .any(|k| k == "device/no matching Vulkan device")
    {
        println!("SKIP console-process: no matching Vulkan device");
        return Ok(77);
    }
    ensure!(
        hr == 0 && !device.is_null(),
        "console device creation {hr:#x}"
    );
    if host == "vulkan" {
        let caps = victory_gpu::vulkan::runtime::capabilities()?;
        let transfer = args.iter().any(|s| {
            matches!(
                s.as_str(),
                "--placed-heap" | "--memory-order" | "--token-order"
            )
        });
        if window && !caps.wayland {
            println!("SKIP Wayland surface: device lacks swapchain support");
            return Ok(77);
        }
        if !transfer
            && (!caps.storage_array
                || !caps.vulkan_memory_model
                || (!args.iter().any(|s| s.starts_with("--raw-address")) && !caps.sampled_array))
        {
            println!("SKIP console-process: required shader memory model or descriptor indexing unavailable");
            return Ok(77);
        }
        if image_probe.is_none()
            && !transfer
            && !args.iter().any(|s| s.starts_with("--raw-address"))
            && !caps.dynamic_rendering
        {
            println!("SKIP console-process: dynamic rendering unavailable");
            return Ok(77);
        }
    }
    let base = pages.base;
    let serializer =
        lookup("d3d12_xs", "D3D12SerializeRootSignature").context("no root serializer")?;
    let serialize: workload::Serialize = unsafe { std::mem::transmute(serializer.addr) };
    if args.iter().any(|s| s == "--raster") {
        ensure!(
            !device11,
            "the raster comparison uses the base console slots"
        );
        if host == "vulkan" && !victory_gpu::vulkan::runtime::capabilities()?.independent_blend {
            println!("SKIP console-raster: independent blending unavailable");
            return Ok(77);
        }
        let data = unsafe { workload::raster::compare_frames(device.cast())? };
        if host == "vulkan" {
            victory_gpu::vulkan::finish()?;
            ensure!(
                victory_gpu::vulkan::unsupported_counts().is_empty()
                    && victory_gpu::vulkan::runtime::metrics()?.1.is_empty()
            );
        }
        if let Some(path) = path {
            std::fs::write(path, &data)?;
        }
        println!("PASS console-raster host={host} bytes={}", data.len());
        return Ok(0);
    }
    let wrong_root = args.iter().any(|s| s == "--wrong-root-type");
    let null_cbv = args.iter().any(|s| s == "--null-cbv");
    if wrong_root || null_cbv || args.iter().any(|s| s == "--root-bindings") {
        ensure!(
            !device11 && (!wrong_root || host == "vulkan"),
            "base ABI required for root probe"
        );
        let data =
            unsafe { workload::root_dispatch::run(device.cast(), base, serialize, wrong_root, null_cbv)? };
        if wrong_root {
            ensure!(
                victory_gpu::vulkan::unsupported_counts().get("list/root-parameter-type-or-range")
                    == Some(&1)
                    && !victory_gpu::vulkan::healthy()
            );
        } else if host == "vulkan" {
            victory_gpu::vulkan::finish()?;
            ensure!(
                victory_gpu::vulkan::unsupported_counts().is_empty()
                    && victory_gpu::vulkan::runtime::metrics()?.1.is_empty()
            );
        }
        if let Some(path) = path {
            std::fs::write(path, data)?;
        }
        println!("PASS console-root-bindings host={host} wrong-type={wrong_root} null-cbv={null_cbv}");
        return Ok(0);
    }
    if args.iter().any(|s| s == "--ownership") {
        ensure!(host == "vulkan", "the ownership probe starts on Vulkan");
        unsafe {
            workload::frame::display_identity(device.cast())?;
        }
        let mut old = device;
        let hr = victory_gpu::device::create(
            ptr::null(),
            &victory_gpu::device::CHECKED_VERSION,
            &victory_gpu::device::IID,
            &mut old,
        );
        ensure!(
            hr < 0
                && old.is_null()
                && victory_gpu::vulkan::unsupported_counts()
                    .get("process-already-owns-vulkan-host")
                    == Some(&1)
        );
        let data = unsafe { workload::heap::run(device.cast())? };
        victory_gpu::vulkan::finish()?;
        ensure!(data.len() == 8, "the original owner stopped executing");
        println!("PASS console-single-owner");
        return Ok(0);
    }
    let invalid_raw = args.iter().any(|s| s == "--raw-address-refusal");
    if invalid_raw || args.iter().any(|s| s == "--raw-address") {
        ensure!(
            host == "vulkan" && !private && !device11,
            "raw address lease probe uses physical pages and base console ABI"
        );
        unsafe {
            workload::address::run(device.cast(), base, serialize, &mut pages, invalid_raw)?;
        }
        let counts = victory_gpu::vulkan::unsupported_counts();
        if invalid_raw {
            // The dispatch is left out and counted; the queue goes on (its output was checked
            // untouched by the workload).
            victory_gpu::vulkan::finish()?;
            ensure!(
                counts.get("execute/raw-address-outside-directory") == Some(&1)
                    && victory_gpu::vulkan::healthy(),
                "invalid raw VA passed: {counts:?}"
            );
        } else {
            victory_gpu::vulkan::finish()?;
            ensure!(
                counts.is_empty() && victory_gpu::vulkan::runtime::metrics()?.1.is_empty(),
                "raw operation refused"
            );
        }
        println!("PASS console-raw-address invalid={invalid_raw}");
        return Ok(0);
    }
    if args.iter().any(|s| s == "--two-planes") {
        ensure!(
            host == "vulkan" && device11,
            "two-plane test requires direct Device11"
        );
        unsafe {
            workload::frame::two_planes(device.cast(), base, |frame| {
                let (count, recreated, bytes) = victory_gpu::vulkan::runtime::presented_frame()?;
                ensure!(count == 1 + frame as u64);
                let (w, h) = requested_size().unwrap_or((4, 1));
                if window {
                    ensure!(
                        recreated >= 1 + frame as u64,
                        "two-plane swapchain did not resize"
                    );
                    if let Some(actual) = victory_gpu::vulkan::runtime::wayland_pixels()? {
                        ensure!(
                            actual.len() == bytes.len()
                                && actual.iter().zip(&bytes).all(|(&a, &b)| a.abs_diff(b) <= 1),
                            "two-plane swapchain differs"
                        );
                    } else {
                        pages.unreadable_surface = true;
                    }
                    SIZE.store((96u64 << 32) | 64, Ordering::Relaxed);
                }
                Ok((w, h, bytes))
            })?;
        }
        victory_gpu::vulkan::finish()?;
        ensure!(
            victory_gpu::vulkan::unsupported_counts().is_empty()
                && victory_gpu::vulkan::runtime::metrics()?.1.is_empty(),
            "display plane refused"
        );
        if pages.unreadable_surface {
            println!("SKIP two-plane swapchain readback: surface lacks TRANSFER_SRC");
            return Ok(77);
        }
        println!("PASS console-two-planes wayland={window}");
        return Ok(0);
    }
    if args.iter().any(|s| s == "--token-order") {
        ensure!(
            host == "vulkan" && !window,
            "the token-order test uses the offscreen direct surface"
        );
        unsafe {
            workload::frame::ordering(
                device.cast(),
                base,
                device11,
                victory_gpu::vulkan::runtime::pending_presents,
                || Ok(victory_gpu::vulkan::runtime::presented_frame()?.2),
            )?;
        }
        victory_gpu::vulkan::finish()?;
        ensure!(
            victory_gpu::vulkan::unsupported_counts().is_empty(),
            "frame work refused"
        );
        println!("PASS console-frame-token-order");
        return Ok(0);
    }
    if args.iter().any(|s| s == "--placed-heap") {
        let data = unsafe { workload::heap::run(device.cast())? };
        if host == "vulkan" {
            victory_gpu::vulkan::finish()?;
            ensure!(
                victory_gpu::vulkan::unsupported_counts().is_empty(),
                "heap operation refused"
            );
        }
        if let Some(path) = path {
            std::fs::write(path, data)?;
        }
        println!("PASS console-placed-heap host={host}");
        return Ok(0);
    }
    if args.iter().any(|s| s == "--memory-order") {
        ensure!(
            host == "vulkan",
            "the memory-order probe uses direct queue semantics"
        );
        unsafe {
            workload::memory_order::run(device.cast(), base, device11)?;
        }
        victory_gpu::vulkan::finish()?;
        ensure!(
            victory_gpu::vulkan::unsupported_counts().is_empty()
                && victory_gpu::vulkan::runtime::metrics()?.1.is_empty(),
            "memory order refused"
        );
        println!("PASS console-memory-order device11={device11} private={private}");
        return Ok(0);
    }
    if let Some(name) = image_probe {
        ensure!(!device11, "use the base layout for image-only probes");
        let answer = unsafe {
            workload::views::run(
                device.cast(),
                base,
                serialize,
                name,
                nativ64::console::current() == nativ64::console::Model::SeriesS,
            )
        };
        if name == "wrong-image-type" {
            ensure!(
                host == "vulkan"
                    && answer.is_err()
                    && victory_gpu::vulkan::runtime::metrics()?
                        .1
                        .get("sampled-view-numeric-type")
                        == Some(&1),
                "integer view was sampled as float"
            );
            println!("PASS console-sampled-type-refusal");
            return Ok(0);
        }
        let Some(bytes) = answer? else {
            println!("SKIP console-image-{name}: device lacks sampled format");
            return Ok(77);
        };
        if host == "vulkan" {
            victory_gpu::vulkan::finish()?;
            let (hit, miss) = victory_gpu::vulkan::runtime::module_cache_stats()?;
            println!("module-cache hits={hit} misses={miss}");
            let (_, counts) = victory_gpu::vulkan::runtime::metrics()?;
            ensure!(
                counts.is_empty() && victory_gpu::vulkan::unsupported_counts().is_empty(),
                "unimplemented work in image probe"
            );
        }
        if let Some(path) = path {
            std::fs::write(path, &bytes)?;
        }
        println!(
            "PASS console-image-{name} host={host} bytes={}",
            bytes.len()
        );
        return Ok(0);
    }
    if args.iter().any(|s| s == "--pipeline-pending") {
        ensure!(
            host == "vulkan" && !held,
            "the compiler probe requires a runnable direct queue"
        );
        pages.compiler = Some(victory_gpu::vulkan::runtime::hold_compiler()?);
    }
    if msaa {
        let support: extern "win64" fn(
            *const victory_gpu::object::Object,
            u32,
            *mut u32,
            u32,
        ) -> i32 = unsafe {
            let table = device.cast::<*const usize>().read();
            std::mem::transmute(*table.add(13))
        };
        let mut query = [28, 4, 0, 0];
        ensure!(
            support(device, 4, query.as_mut_ptr(), 16) == 0,
            "sample query"
        );
        if query[3] == 0 {
            println!("SKIP console MSAA: four-sample color unavailable");
            return Ok(77);
        }
    }
    let rendered = unsafe {
        workload::run(
            device.cast(),
            base,
            serialize,
            workload::Options {
                held,
                fragmented,
                present: !render_only && (host == "vulkan" || window),
                indirect,
                alias,
                private,
                refusals: panel,
                quarter_alpha,
                device11,
                frame_token,
                msaa,
                keep_samples,
            },
            &mut pages,
        )
    };
    if keep_samples {
        let counts = victory_gpu::vulkan::unsupported_counts();
        ensure!(
            host == "vulkan"
                && rendered.is_err()
                && counts.get("execute/multisample-write-needs-discard") == Some(&1),
            "unpreserved samples were accepted: {counts:?}"
        );
        println!("PASS console-msaa-refusal");
        return Ok(0);
    }
    let bytes = rendered?;
    if host == "vulkan" {
        if panel {
            let stats = victory_gpu::vulkan::unsupported_counts();
            ensure!(
                stats.get("pipeline-subobject-105") == Some(&2)
                    && stats.get("list/viewport-count") == Some(&1)
                    && !victory_gpu::vulkan::healthy(),
                "unexpected refusal accounting {stats:?}"
            );
            ensure!(
                victory_gpu::vulkan::finish().is_err(),
                "failed queue reported successful completion"
            );
        } else {
            victory_gpu::vulkan::finish()?;
        }
        println!(
            "staging causes={:?}",
            victory_gpu::vulkan::runtime::staging_reasons()?
        );
        let (fallbacks, counts) = victory_gpu::vulkan::runtime::metrics()?;
        ensure!(
            !(fragmented || private) || fallbacks > 0,
            "fragmented backing was not staged"
        );
        if !panel {
            ensure!(
                counts.is_empty() && victory_gpu::vulkan::unsupported_counts().is_empty(),
                "unexpected unsupported operation"
            );
        }
        let (image_reads, reuses) = victory_gpu::vulkan::runtime::image_metrics()?;
        ensure!(
            image_reads > 0 && reuses > 0,
            "image backing was not reused within a submission"
        );
        println!("image reads={image_reads} within-submit reuses={reuses}");
        let (read, decoded, sets) = victory_gpu::vulkan::runtime::descriptor_metrics()?;
        ensure!(
            read > decoded && decoded >= 4,
            "external descriptor edits or reuse not observed: {read}/{decoded}"
        );
        println!("descriptors read={read} decoded={decoded} sets={sets}");
        println!(
            "host=vulkan staged-buffers={fallbacks} unsupported={:?} host-refusals={counts:?}",
            victory_gpu::vulkan::unsupported_counts()
        );
    }
    if pages.unreadable_surface {
        println!("SKIP Wayland image comparison: presentation and resize completed, surface lacks TRANSFER_SRC");
        return Ok(77);
    }
    if let Some(path) = path {
        std::fs::write(path, &bytes)?;
    }
    println!(
        "PASS console-process host={host} bytes={} held={held}",
        bytes.len()
    );
    Ok(0)
}
pub fn run(args: Vec<String>, lookup: Resolver) -> u8 {
    match check(&args, lookup) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("FAIL console-process: {e:#}");
            1
        }
    }
}

mod xg;
