//! Native SR only; never publishes a D3D12 NGX vtable to frame generation.
use super::{DLSS, Feature, Frame, lock, missing, parse_negate_jitter, preset, result_text, succeeded};
use crate::host::HostList;
use crate::vk_interop::{Device, Scope, Usage, View};
use ash::vk;
use std::ffi::c_void;
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering::Relaxed},
};
use crate::d3d12::*;
use windows::core::Interface;

#[repr(C)]
struct Paths {
    data: *const i32,
    models: *const *const i32,
    count: u32,
}
#[repr(C)]
#[derive(Default, Copy, Clone)]
struct Image {
    view: vk::ImageView,
    image: vk::Image,
    format: vk::Format,
    aspect: u32,
    mip: u32,
    layer: u32,
    width: u32,
    height: u32,
}
const _: () = assert!(size_of::<Paths>() == 24 && size_of::<Image>() == 40 && size_of::<Frame>() == 36);
unsafe extern "C" {
    fn larp_sr_requirements(
        i: vk::Instance,
        p: vk::PhysicalDevice,
        paths: &Paths,
        device: bool,
        n: &mut u32,
        props: &mut *mut vk::ExtensionProperties,
    ) -> u32;
    fn larp_sr_init(
        i: vk::Instance,
        p: vk::PhysicalDevice,
        d: vk::Device,
        gipa: vk::PFN_vkGetInstanceProcAddr,
        gdpa: vk::PFN_vkGetDeviceProcAddr,
        paths: &Paths,
        capability: &mut [i32; 3],
        trace: bool,
        initialized: &mut bool,
        caps: &mut usize,
    ) -> u32;
    fn larp_sr_shutdown(device: vk::Device);
    fn larp_sr_create(
        d: vk::Device,
        cmd: vk::CommandBuffer,
        render: &[u32; 2],
        output: &[u32; 2],
        quality: i32,
        flags: i32,
        preset: u32,
        h: &mut usize,
        p: &mut usize,
    ) -> u32;
    fn larp_sr_eval(cmd: vk::CommandBuffer, h: usize, p: usize, images: &[Image; 5], frame: &Frame) -> u32;
    fn larp_sr_release(h: usize, p: usize) -> u32;
}
struct Search {
    data: Vec<i32>,
    names: Vec<Vec<i32>>,
    pointers: Vec<*const i32>,
    description: String,
}
// All pointers address immutable owned allocations, not fields of Search.
unsafe impl Sync for Search {}
unsafe impl Send for Search {}
fn model_path(value: Option<String>) -> String {
    super::folder_of(value).unwrap_or_else(|| "/usr/lib/open4k:/usr/share/nvidia/ngx:/usr/lib".into())
}
impl Search {
    fn new(model: Option<String>) -> Result<Self, String> {
        let description = model_path(model);
        let wide = |s: &str| s.chars().map(|c| c as i32).chain([0]).collect::<Vec<_>>();
        let names: Vec<_> = description.split(':').filter(|p| !p.is_empty()).map(wide).collect();
        if names.is_empty() {
            return Err("empty DLSS model search path".into());
        }
        let pointers = names.iter().map(|n| n.as_ptr()).collect();
        let dir = std::env::var_os("XDG_CACHE_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))
            .ok_or("no NGX cache directory")?
            .join("larp/ngx");
        std::fs::create_dir_all(&dir).map_err(|e| format!("NGX cache: {e}"))?;
        Ok(Self {
            data: wide(dir.to_str().ok_or("non-Unicode NGX cache path")?),
            names,
            pointers,
            description,
        })
    }
    fn paths(&self) -> Paths {
        Paths {
            data: self.data.as_ptr(),
            models: self.pointers.as_ptr(),
            count: self.names.len() as u32,
        }
    }
}
pub(super) struct Provider {
    bridge: std::sync::Arc<Device>,
    search: Search,
    pub preset: u32,
    pub negate_jitter: bool,
}
static PROVIDER: OnceLock<Result<Provider, String>> = OnceLock::new();
static DISABLED: AtomicBool = AtomicBool::new(false);
pub(super) fn sr() -> Option<&'static Provider> {
    if DISABLED.load(Relaxed) {
        None
    } else {
        PROVIDER.get()?.as_ref().ok()
    }
}
pub(super) fn disable(why: &str) {
    if !DISABLED.swap(true, Relaxed) {
        missing(DLSS, why);
        tracing::warn!(
            why,
            "native DLSS unavailable; returning to title selection at frame reset"
        );
    }
}
fn check(op: &str, r: u32) -> Result<(), String> {
    if succeeded(r) {
        Ok(())
    } else {
        Err(format!("{op}: {}", result_text(r)))
    }
}
fn capable([available, update, init]: [i32; 3]) -> Result<(), String> {
    check("NGX SR FeatureInitResult", init as u32)?;
    if available == 1 && update == 0 {
        Ok(())
    } else {
        Err(format!(
            "NGX SR unavailable: SuperSampling.Available={available}, NeedsUpdatedDriver={update}"
        ))
    }
}
fn requirements(bridge: &Device, search: &Search) -> Result<(), String> {
    for (device, scope, enabled) in [
        (false, Scope::Instance, &bridge.instance_extensions),
        (true, Scope::Device, &bridge.device_extensions),
    ] {
        let (mut n, mut props) = (0, std::ptr::null_mut());
        check("NGX SR extension requirements", unsafe {
            larp_sr_requirements(
                bridge.instance.handle(),
                bridge.physical,
                &search.paths(),
                device,
                &mut n,
                &mut props,
            )
        })?;
        if n != 0 {
            if props.is_null() {
                return Err(format!("NGX returned no {} extension names", scope.name()));
            }
            let required = unsafe { std::slice::from_raw_parts(props, n as usize) };
            let names = required
                .iter()
                .map(|ext| ext.extension_name_as_c_str().map_err(|e| e.to_string()))
                .collect::<Result<Vec<_>, _>>()?;
            tracing::info!(scope=scope.name(), required=?names, "checking native SR requirements against vkd3d enabled extensions");
            for name in names {
                bridge.core.require(scope, enabled, name)?;
            }
        }
    }
    Ok(())
}
const HEAP_INCOMPATIBLE: &str = "native DLSS needs VKD3D_CONFIG=no_descriptor_heap: NGX does not write its output while vkd3d uses VK_EXT_descriptor_heap";

// On the RTX 5090 EvaluateFeature returns Success with this extension, but
// even a copy from the output *before interop End* sees only the old pixels.
// Inspect creation-time enablement, not driver support or the environment.
fn check_descriptor_mode(enabled: &[std::ffi::CString]) -> Result<(), &'static str> {
    if enabled.iter().any(|e| e.as_c_str() == c"VK_EXT_descriptor_heap") {
        Err(HEAP_INCOMPATIBLE)
    } else {
        Ok(())
    }
}

// Startup needs a synchronous cleanup result before publishing the provider.
// Do not enter vendor init (or cache failure) from a protected queue turn.
pub(super) fn prepare() -> Result<String, String> {
    if crate::release_scope::locked() {
        return Err("NGX preparation inside a protected renderer lock".into());
    }
    let p = PROVIDER
        .get_or_init(|| {
            let host = crate::host::host().ok_or("no host D3D12 device")?;
            let bridge = Device::query(&host.device, host.graphics_queue())?;
            check_descriptor_mode(&bridge.device_extensions)?;
            let search = Search::new(std::env::var("LARP_DLSS_PATH").ok())?;
            requirements(&bridge, &search)?;
            let _guard = lock();
            let mut capability = [0; 3];
            let (mut initialized, mut caps) = (false, 0);
            let init = check("NGX Vulkan init/capability", unsafe {
                larp_sr_init(
                    bridge.instance.handle(),
                    bridge.physical,
                    bridge.device.handle(),
                    bridge.entry.static_fn().get_instance_proc_addr,
                    bridge.instance.fp_v1_0().get_device_proc_addr,
                    &search.paths(),
                    &mut capability,
                    crate::vk_interop::trace(), &mut initialized, &mut caps,
                )
            });
            if let Err(e) = init.and(release_checked(0, caps)) {
                if initialized { unsafe { larp_sr_shutdown(bridge.device.handle()) }; }
                return Err(e);
            }
            let p = Provider {
                bridge: bridge.into(),
                search,
                preset: preset(),
                negate_jitter: parse_negate_jitter(std::env::var("LARP_DLSS_JITTER").ok().as_deref()),
            };
            // A feature-create failure must not arm the hooks. Record and abandon a
            // private list (never submitted), then release the probe; the real feature
            // has the title's flags and is created on its current list.
            let probe = capable(capability).and_then(|()| {
                let alloc: ID3D12CommandAllocator =
                    unsafe { host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                        .map_err(|e| e.to_string())?;
                let list: ID3D12GraphicsCommandList = unsafe {
                    host.device
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                }
                .map_err(|e| e.to_string())?;
                probe_feature(
                    (list, alloc),
                    |(list, _), hp| {
                        p.create_on(
                            list,
                            [640, 360],
                            [1280, 720],
                            0,
                            super::DLSS_MV_LOW_RES | super::DLSS_AUTO_EXPOSURE,
                            hp,
                        )
                    },
                    |(list, _)| unsafe { list.Close() }.map_err(|e| e.to_string()),
                    |(h, p)| release_checked(h, p),
                )
            });
            if let Err(e) = probe {
                unsafe { larp_sr_shutdown(p.bridge.device.handle()) };
                return Err(e);
            }
            Ok(p)
        })
        .as_ref()
        .map_err(Clone::clone)?;
    if DISABLED.load(Relaxed) {
        return Err("native SR disabled after dispatch failure".into());
    }
    Ok(format!(
        "Vulkan NGX SR create succeeded on vkd3d device; model search {}",
        p.search.description
    ))
}
fn probe_feature<L>(
    list: L,
    create: impl FnOnce(&L, &mut (usize, usize)) -> Result<(), String>,
    close: impl FnOnce(&L) -> Result<(), String>,
    release: impl FnOnce((usize, usize)) -> Result<(), String>,
) -> Result<(), String> {
    let mut hp = (0, 0);
    let result = create(&list, &mut hp);
    let closed = close(&list);
    drop(list);
    let released = release(hp);
    result.and(closed).and(released)
}
impl Provider {
    fn create_on(
        &self,
        list: &ID3D12GraphicsCommandList,
        render: [u32; 2],
        output: [u32; 2],
        quality: i32,
        flags: i32,
        hp: &mut (usize, usize),
    ) -> Result<(), String> {
        self.bridge.record(list, &[], |cmd| {
            check("creating Vulkan SR", unsafe {
                larp_sr_create(
                    self.bridge.device.handle(),
                    cmd,
                    &render,
                    &output,
                    quality,
                    flags,
                    self.preset,
                    &mut hp.0,
                    &mut hp.1,
                )
            })?;
            if hp.0 == 0 || hp.1 == 0 {
                return Err("NGX returned a null feature/map".into());
            }
            Ok(())
        })
    }
    pub fn create(
        &self,
        list: &HostList,
        render: [u32; 2],
        output: [u32; 2],
        quality: i32,
        flags: i32,
    ) -> Option<(usize, usize)> {
        let mut hp = (0, 0);
        if let Err(e) = self.create_on(&list.list, render, output, quality, flags, &mut hp) {
            // Even a refused create (or failed End) can have recorded work.
            list.hold(Box::new(crate::release_scope::Owner::from(Retired(hp.0, hp.1))));
            disable(&e);
            return None;
        }
        Some(hp)
    }
    pub fn evaluate(&self, list: &HostList, feature: &Feature, raw: [*mut c_void; 5], frame: Frame, recorded: Option<impl Fn([u32; 2])>) -> u32 {
        self.evaluate_observed(list, feature, raw, frame, |_, _, after| {
            if after && let Some(recorded) = &recorded { recorded(feature.output); }
        })
    }

    // The after hook observes a recorded output, even if End subsequently
    // fails. Device tests also use the hooks to read the exact image and cmd
    // given to NGX before any D3D12 layout transition.
    fn evaluate_observed(
        &self,
        list: &HostList,
        feature: &Feature,
        raw: [*mut c_void; 5],
        frame: Frame,
        mut observe: impl FnMut(vk::CommandBuffer, Image, bool),
    ) -> u32 {
        let mut vendor_result = None;
        let result = (|| {
            let mut views = Vec::with_capacity(5);
            let mut images = [Image::default(); 5];
            for (i, r) in raw.iter().enumerate() {
                if i == 4 && r.is_null() {
                    continue;
                }
                let resource = unsafe { ID3D12Resource::from_raw_borrowed(r) }.ok_or("missing SR texture")?;
                let view = self.bridge.view(
                    resource,
                    if i == 3 { Usage::Storage } else { Usage::Sampled },
                    0,
                    0,
                    |f| supported(i, f),
                )?;
                if views.iter().any(|v: &View| v.image == view.image) {
                    return Err("overlapping SR images".into());
                }
                let need = match i {
                    2 if feature.display_resolution_mv => feature.output,
                    3 => feature.output,
                    4 => [1, 1],
                    _ => frame.render,
                };
                if view.size[0] < need[0] || view.size[1] < need[1] {
                    return Err("SR subrect exceeds image".into());
                }
                images[i] = Image {
                    image: view.image,
                    view: view.view,
                    format: view.format,
                    aspect: view.range.aspect_mask.as_raw(),
                    mip: view.range.base_mip_level,
                    layer: view.range.base_array_layer,
                    width: view.size[0],
                    height: view.size[1],
                };
                views.push(view);
            }
            crate::vk_interop::retain_recording(
                views,
                |views| {
                    self.bridge.record(&list.list, views, |cmd| {
                        observe(cmd, images[3], false);
                        let r = unsafe { larp_sr_eval(cmd, feature.handle, feature.params, &images, &frame) };
                        vendor_result = Some(r);
                        if crate::vk_interop::trace() {
                            eprintln!(
                                "SR Evaluate cmd={cmd:?} handle={:#x} output={:?} view={:?} NVSDK_NGX_Result={}",
                                feature.handle,
                                images[3].image,
                                images[3].view,
                                result_text(r)
                            );
                        }
                        eval_result(r)?;
                        observe(cmd, images[3], true);
                        Ok(r)
                    })
                },
                |views| list.hold(Box::new(views)),
            )
        })();
        result.unwrap_or_else(|e| {
            disable(&e);
            // Preserve a documented SDK failure. Bridge failures and unknown
            // results must not look like Success to the guest dispatch path.
            vendor_result.filter(|&r| !succeeded(r)).unwrap_or(0xbad00000)
        })
    }
}
fn eval_result(r: u32) -> Result<(), String> {
    // Success is 1, not HRESULT's 0. NGX_FAILED only tests for the BAD prefix.
    if r == 1 {
        Ok(())
    } else {
        Err(format!("evaluating Vulkan SR: {}", result_text(r)))
    }
}

pub(super) fn declared_states(resources: &[crate::ffx::Resource; 5]) -> bool {
    use crate::ffx::{STATE_COMPUTE_READ, STATE_UNORDERED_ACCESS};
    resources.iter().enumerate().all(|(i, r)| {
        r.resource.is_null()
            || if i == 3 {
                r.state == STATE_UNORDERED_ACCESS
            } else {
                r.state & STATE_COMPUTE_READ != 0
            }
    })
}
use crate::vk_interop::{requires_srgb_decode, supported};
pub(super) fn check_sampled_formats(resources: &[crate::ffx::Resource; 5]) -> Result<(), String> {
    for (slot, r) in resources.iter().enumerate() {
        if slot != 3 && !r.resource.is_null() {
            let dxgi = crate::resource::declared_format(r.resource.cast());
            if requires_srgb_decode(r.description.format, dxgi) {
                return Err(format!(
                    "SR input {slot} needs an sRGB sampled view (DXGI {dxgi}, FidelityFX {})",
                    r.description.format
                ));
            }
        }
    }
    Ok(())
}

// Caller holds the NGX mutex and no command buffer can still execute this pair.
pub(super) fn release(h: usize, p: usize) {
    if let Err(e) = release_checked(h, p) { disable(&e); }
}
fn release_checked(h: usize, p: usize) -> Result<(), String> {
    #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
    crate::gputest::witness("Vulkan NGX release");
    check("Vulkan NGX release", unsafe { larp_sr_release(h, p) })
}
struct Retired(usize, usize);
impl Drop for Retired {
    fn drop(&mut self) {
        let _guard = lock();
        release(self.0, self.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_probe_cannot_enter_ngx_inside_a_release_scope() {
        let mutex = crate::release_scope::Mutex::<()>::new(());
        let _guard = mutex.lock().unwrap();
        assert_eq!(prepare().unwrap_err(), "NGX preparation inside a protected renderer lock");
    }
    #[test]
    fn explicit_model_override_replaces_both_system_search_locations() {
        assert_eq!(model_path(Some("/models:/extra".into())), "/models:/extra");
        assert_eq!(
            model_path(Some(" ".into())),
            "/usr/lib/open4k:/usr/share/nvidia/ngx:/usr/lib"
        );
    }
    #[test]
    fn old_layout_is_not_guessed_for_a_non_readable_input_or_non_uav_output() {
        let mut r = [crate::ffx::Resource::NONE; 5];
        r[0].resource = std::ptr::dangling_mut();
        r[3].resource = std::ptr::dangling_mut();
        r[0].state = crate::ffx::STATE_PIXEL_COMPUTE_READ;
        r[3].state = crate::ffx::STATE_UNORDERED_ACCESS;
        assert!(declared_states(&r));
        r[3].state = 1;
        assert!(!declared_states(&r));
        r[3].state = crate::ffx::STATE_UNORDERED_ACCESS;
        r[0].state = 1 << 8;
        assert!(!declared_states(&r));
    }
    #[test]
    fn typeless_host_color_cannot_silently_drop_srgb_decode() {
        assert!(requires_srgb_decode(9, 29)); // typeless FFX description, title RGBA8_SRGB
        assert!(requires_srgb_decode(12, 27)); // sRGB view, typeless guest resource
        assert!(requires_srgb_decode(15, 90));
        assert!(requires_srgb_decode(14, 91));
        assert!(!requires_srgb_decode(10, 28));
    }
    #[test]
    fn reject_unsupported_view_types_before_borrowing_command_buffer() {
        use vk::Format as F;
        assert!(!supported(0, F::BC1_RGB_UNORM_BLOCK));
        assert!(!supported(2, F::R32_UINT));
        assert!(!supported(3, F::D32_SFLOAT));
        assert!(supported(2, F::R16G16_SFLOAT));
        assert!(supported(1, F::D32_SFLOAT));
        assert!(supported(4, F::R32_SFLOAT));
    }
    #[test]
    fn heap_mode_refuses_sr_but_descriptor_buffers_do_not() {
        let buffer = c"VK_EXT_descriptor_buffer".to_owned();
        assert_eq!(check_descriptor_mode(&[]), Ok(()));
        assert_eq!(check_descriptor_mode(std::slice::from_ref(&buffer)), Ok(()));
        assert_eq!(
            check_descriptor_mode(&[buffer, c"VK_EXT_descriptor_heap".to_owned()]),
            Err(HEAP_INCOMPATIBLE)
        );
    }
    #[test]
    fn evaluate_requires_documented_ngx_success_and_reports_raw_errors() {
        assert!(eval_result(1).is_ok());
        for r in [0, 2, 0xbad00002] {
            assert!(eval_result(r).unwrap_err().contains(&format!("{r:#x}")));
        }
    }
    #[test]
    fn capability_rejects_missing_sr_an_old_driver_or_a_failed_feature_init() {
        for caps in [[0, 0, 1], [1, 1, 1], [1, 0, 0xBAD0000Bu32 as i32]] {
            assert!(capable(caps).is_err());
        }
        assert!(capable([1, 0, 1]).is_ok());
    }
    #[test]
    fn successful_probe_is_not_published_if_cleanup_fails() {
        assert!(probe_feature((), |_, _| Ok(()), |_| Ok(()), |_| Err("release failed".into())).is_err());
    }
    #[test]
    fn failed_create_never_publishes_and_releases_partial_map_after_list_is_discarded() {
        use std::cell::Cell;
        struct List<'a>(&'a Cell<bool>);
        impl Drop for List<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let discarded = Cell::new(false);
        let released = Cell::new(false);
        let result = probe_feature(
            List(&discarded),
            |_, hp| {
                *hp = (0, 42);
                Err("create failed".into())
            },
            |_| Ok(()),
            |hp| {
                assert_eq!(hp, (0, 42));
                assert!(discarded.get());
                released.set(true);
                Ok(())
            },
        );
        assert!(released.get());
        assert_eq!(result, Err("create failed".into()));
    }
}
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
mod device_test;
