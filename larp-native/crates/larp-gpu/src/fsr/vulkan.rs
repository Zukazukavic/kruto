use super::{CreateUpscale, DispatchUpscale};
use crate::{
    ffx,
    host::HostList,
    vk_interop::{self, Device, Usage, View},
};
use ash::vk;
use std::{
    ffi::CString,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{
            AtomicBool, AtomicU8,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

#[derive(Default, Clone, Copy)]
#[repr(C)]
struct Image {
    image: vk::Image,
    view: vk::ImageView,
    format: vk::Format,
    width: u32,
    height: u32,
}
const _: () = assert!(size_of::<Image>() == 32);
unsafe extern "C" {
    fn larp_fsr_create(
        p: vk::PhysicalDevice,
        d: vk::Device,
        gdpa: vk::PFN_vkGetDeviceProcAddr,
        init: &CreateUpscale,
        handle: &mut usize,
    ) -> u32;
    fn larp_fsr_eval(
        h: usize,
        cmd: vk::CommandBuffer,
        images: &[Image; 7],
        desc: &DispatchUpscale,
        slot: &SlotArgs,
    ) -> u32;
    fn larp_fsr_release(h: usize);
    fn larp_fsr_memory(h: usize, bytes: &mut [u64; 2]) -> u32;
    fn ffxFsr3UpscalerGetJitterPhaseCount(render: i32, display: i32) -> i32;
    fn ffxFsr3UpscalerGetJitterOffset(x: *mut f32, y: *mut f32, index: i32, count: i32) -> u32;
}

pub(super) trait ContextBackend: Send + Sync {
    fn evaluate(
        &self,
        list: &HostList,
        host: &[Option<&ID3D12Resource>],
        d: &mut DispatchUpscale,
    ) -> Result<(), String>;
    fn query(&self, desc: *mut u8) -> Option<u32>;
}
type ContextFactory =
    Box<dyn Fn(&CreateUpscale) -> Result<Box<dyn ContextBackend>, String> + Send + Sync>;
static PROVIDER: OnceLock<Result<ContextFactory, String>> = OnceLock::new();
static DISABLED: AtomicBool = AtomicBool::new(false);
pub(super) fn ready() -> bool {
    !DISABLED.load(Relaxed) && PROVIDER.get().is_some_and(Result::is_ok)
}
pub(super) fn disable(why: &str) {
    if !DISABLED.swap(true, Relaxed) {
        crate::dlss::missing(crate::dlss::FSR, why);
        tracing::warn!(
            why,
            "native FSR unavailable; returning to title selection at frame reset"
        );
    }
}
const HEAP_INCOMPATIBLE: &str = "native FSR needs VKD3D_CONFIG=no_descriptor_heap: the FidelityFX Vulkan backend binds classic descriptor sets";
fn requirements(ext: &[CString], f: &vk::PhysicalDeviceFeatures) -> Result<(), String> {
    if ext
        .iter()
        .any(|e| e.as_c_str() == c"VK_EXT_descriptor_heap")
    {
        return Err(HEAP_INCOMPATIBLE.into());
    }
    if f.shader_storage_image_write_without_format != vk::TRUE
        || f.shader_storage_image_extended_formats != vk::TRUE
    {
        return Err("vkd3d did not enable shaderStorageImageWriteWithoutFormat and shaderStorageImageExtendedFormats".into());
    }
    Ok(())
}
pub(super) fn prepare() -> Result<String, String> {
    // The FSR-only build validates the AMD backend independently, but the
    // host must leave title selection alone in this build configuration.
    if !cfg!(larp_vk_ngx) {
        return Err("native FSR unavailable in this build without NGX".into());
    }
    PROVIDER
        .get_or_init(|| {
            let host = crate::host::host().ok_or("no host D3D12 device")?;
            let dev = Arc::new(Device::query(&host.device, host.graphics_queue())?);
            requirements(&dev.device_extensions, &dev.enabled_features)?;
            // FP32/LDS and Vulkan 1.1 SPIR-V: no optional extension names, no fp16
            // or subgroup-size-control feature. The SDK creates every pass eagerly.
            drop(Feature::new(
                dev.clone(),
                &CreateUpscale {
                    header: ffx::Header::new(ffx::CREATE_UPSCALE),
                    flags: 0,
                    max_render: [320, 180],
                    max_upscale: [640, 360],
                    message: None,
                },
            )?);
            Ok(Box::new(move |init| {
                Ok(Box::new(Feature::new(dev.clone(), init)?) as Box<dyn ContextBackend>)
            }))
        })
        .as_ref()
        .map_err(Clone::clone)?;
    if !ready() {
        return Err("native FSR disabled after dispatch failure".into());
    }
    Ok("FSR 3.1.6 Vulkan context created on vkd3d device".into())
}

// A retained recording can still be submitted again. Reuse its descriptor
// sets and constants only when the list drops its reference, not at a fence.
struct Slots<T>(Vec<Arc<T>>);
impl<T> Slots<T> {
    fn record<R>(
        &mut self,
        make: impl FnOnce(usize) -> Result<T, String>,
        record: impl FnOnce(usize, &T) -> R,
        retain: impl FnOnce(Arc<T>),
    ) -> Result<R, String> {
        let (index, slot) = self.reserve(make)?;
        let result = record(index, &slot);
        // Even a refused evaluation can have recorded commands.
        retain(slot);
        Ok(result)
    }
    fn reserve(
        &mut self,
        make: impl FnOnce(usize) -> Result<T, String>,
    ) -> Result<(usize, Arc<T>), String> {
        if let Some((i, free)) = self
            .0
            .iter()
            .enumerate()
            .find(|(_, s)| Arc::strong_count(s) == 1)
        {
            return Ok((i, free.clone()));
        }
        let i = self.0.len();
        let slot = Arc::new(make(i)?);
        self.0.push(slot.clone());
        Ok((i, slot))
    }
}
struct Slot {
    dev: Arc<Device>,
    pool: vk::DescriptorPool,
}
#[derive(Default)]
#[repr(C)]
struct SlotArgs {
    index: u32,
    pool: vk::DescriptorPool,
    buffer: vk::Buffer,
    offset: u64,
    size: u64,
    mapped: *mut u8,
}
const _: () = assert!(size_of::<SlotArgs>() == 48);
impl Slot {
    fn new(dev: Arc<Device>, i: usize) -> Result<Self, String> {
        let pool = if i < 4 {
            vk::DescriptorPool::null()
        } else {
            // One FSR dispatch uses at most eleven pass layouts. Leave room
            // for repeated passes and both immutable samplers per set.
            let sizes = [
                (vk::DescriptorType::SAMPLER, 128),
                (vk::DescriptorType::SAMPLED_IMAGE, 512),
                (vk::DescriptorType::STORAGE_IMAGE, 512),
                (vk::DescriptorType::UNIFORM_BUFFER, 128),
            ]
            .map(|(ty, descriptor_count)| vk::DescriptorPoolSize {
                ty,
                descriptor_count,
            });
            unsafe {
                dev.device.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(64)
                        .pool_sizes(&sizes),
                    None,
                )
            }
            .map_err(|e| e.to_string())?
        };
        Ok(Self { dev, pool })
    }
    fn args(&self, index: usize, list: &HostList) -> Result<SlotArgs, String> {
        let mut args = SlotArgs {
            index: index.try_into().map_err(|_| "too many FSR recordings")?,
            pool: self.pool,
            ..Default::default()
        };
        if self.pool != vk::DescriptorPool::null() {
            unsafe {
                self.dev
                    .device
                    .reset_descriptor_pool(self.pool, Default::default())
            }
            .map_err(|e| e.to_string())?;
            const BYTES: u64 = 64 * 1024;
            let (resource, offset, _, mapped) = list
                .scratch_view(BYTES)
                .ok_or("FSR uniform scratch allocation failed")?;
            let (buffer, base) = self.dev.buffer(&resource)?;
            args.buffer = buffer;
            args.offset = base + offset;
            args.mapped = mapped;
            args.size = BYTES;
        }
        Ok(args)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        unsafe { self.dev.device.destroy_descriptor_pool(self.pool, None) }
    }
}
// SDK initialization copies, clears, and history rotation are *consumed* at
// record time. A reset flag cannot reconstruct them if the list never runs.
const PENDING: u8 = 0;
const SUBMITTED: u8 = 1;
const DISCARDED: u8 = 2;
struct Receipt(Arc<AtomicU8>);
impl Receipt {
    fn submitted(&self) {
        self.0.store(SUBMITTED, Release);
    }
}
impl Drop for Receipt {
    fn drop(&mut self) {
        let _ = self
            .0
            .compare_exchange(PENDING, DISCARDED, Release, Relaxed);
    }
}
struct History<T> {
    current: Arc<T>,
    last: Option<(u64, Arc<AtomicU8>)>,
}
impl<T> History<T> {
    fn new(context: T) -> Self {
        Self {
            current: Arc::new(context),
            last: None,
        }
    }
    fn recording(
        &mut self,
        list: u64,
        recreate: impl FnOnce() -> Result<T, String>,
    ) -> Result<(Arc<T>, Option<Receipt>), String> {
        if let Some((id, status)) = &self.last {
            match status.load(Acquire) {
                PENDING if *id == list => return Ok((self.current.clone(), None)),
                SUBMITTED => (),
                // A different, still-pending list might never submit (or
                // might submit later). Do not build on its unexecuted history.
                _ => self.current = Arc::new(recreate()?),
            }
        }
        let status = Arc::new(AtomicU8::new(PENDING));
        self.last = Some((list, status.clone()));
        Ok((self.current.clone(), Some(Receipt(status))))
    }
}
struct Sdk(usize);
impl Drop for Sdk {
    fn drop(&mut self) {
        unsafe { larp_fsr_release(self.0) };
    }
}
struct RecordingState {
    slots: Slots<Slot>,
    history: History<Sdk>,
}
pub(super) struct Feature {
    dev: Arc<Device>,
    state: Mutex<RecordingState>,
    max_render: [u32; 2],
    max_output: [u32; 2],
    flags: u32,
}
pub(super) fn create(init: &CreateUpscale) -> Result<Box<dyn ContextBackend>, String> {
    PROVIDER
        .get()
        .and_then(|r| r.as_ref().ok())
        .ok_or("FSR not prepared")?(init)
}
impl Feature {
    fn new(dev: Arc<Device>, init: &CreateUpscale) -> Result<Self, String> {
        if init
            .max_render
            .into_iter()
            .chain(init.max_upscale)
            .any(|n| !(2..=16384).contains(&n))
        {
            return Err("invalid FSR context dimensions".into());
        }
        let sdk = Sdk::new(&dev, init)?;
        Ok(Self {
            dev,
            state: Mutex::new(RecordingState {
                slots: Slots(Vec::new()),
                history: History::new(sdk),
            }),
            max_render: init.max_render,
            max_output: init.max_upscale,
            flags: init.flags,
        })
    }
}
impl Sdk {
    fn new(dev: &Device, init: &CreateUpscale) -> Result<Self, String> {
        let mut handle = 0;
        let code = unsafe {
            larp_fsr_create(
                dev.physical,
                dev.device.handle(),
                dev.instance.fp_v1_0().get_device_proc_addr,
                init,
                &mut handle,
            )
        };
        if code != 0 || handle == 0 {
            return Err(format!("creating Vulkan FSR context: {code:#x}"));
        }
        Ok(Self(handle))
    }
}
fn sdk_dispatch_flags(title: u32) -> u32 {
    // The FSR 3.1 core's only dispatch flag requests a second write to the
    // borrowed output after accumulation/RCAS. Do not schedule that debug
    // pass: the interop bracket currently orders the normal single writer.
    const DRAW_DEBUG_VIEW: u32 = 1;
    if title & DRAW_DEBUG_VIEW != 0 {
        static NOTICE: std::sync::Once = std::sync::Once::new();
        NOTICE.call_once(|| {
            tracing::warn!("native FSR: ignoring DRAW_DEBUG_VIEW on the borrowed output")
        });
    }
    0
}
impl ContextBackend for Feature {
    fn evaluate(
        &self,
        list: &HostList,
        host: &[Option<&ID3D12Resource>],
        d: &mut DispatchUpscale,
    ) -> Result<(), String> {
        if !ready() {
            return Err("FSR disabled".into());
        }
        d.flags = sdk_dispatch_flags(d.flags);
        if d.pre_exposure == 0. {
            d.pre_exposure = 1.;
        }
        if !d.pre_exposure.is_finite() || d.pre_exposure < 0. {
            return Err("invalid FSR pre-exposure".into());
        }
        if d.upscale == [0, 0] {
            d.upscale = self.max_output;
        }
        let fits =
            |size: [u32; 2], max: [u32; 2]| (0..2).all(|i| size[i] != 0 && size[i] <= max[i]);
        if !fits(d.render, self.max_render) || !fits(d.upscale, self.max_output) {
            return Err("FSR dispatch outside context sizes".into());
        }
        let mut views = Vec::new();
        let mut images = [Image::default(); 7];
        for (i, res) in host.iter().enumerate() {
            let Some(res) = res else {
                if matches!(i, 0..=2 | 6) || !d.resources[i].resource.is_null() {
                    return Err(format!("missing FSR image {i}"));
                }
                continue;
            };
            let view = self.dev.view(
                res,
                if i == 6 {
                    Usage::Storage
                } else {
                    Usage::Sampled
                },
                0,
                0,
                |f| match i {
                    0..=2 => vk_interop::supported(i, f),
                    6 => vk_interop::supported(3, f),
                    3 => vk_interop::supported(4, f) || f == vk::Format::R32G32_SFLOAT,
                    _ => matches!(
                        f,
                        vk::Format::R8_UNORM
                            | vk::Format::R16_SFLOAT
                            | vk::Format::R8G8B8A8_UNORM
                            | vk::Format::R32_SFLOAT
                    ),
                },
            )?;
            if views.iter().any(|v: &View| v.image == view.image) {
                return Err("overlapping FSR images".into());
            }
            let size = match i {
                3 => [1, 1],
                6 => d.upscale,
                2 if self.flags & super::DISPLAY_RESOLUTION_MV != 0 => d.upscale,
                _ => d.render,
            };
            if !fits(size, view.size) {
                return Err(format!("FSR subrect exceeds image {i}"));
            }
            images[i] = Image {
                image: view.image,
                view: view.view,
                format: view.format,
                width: view.size[0],
                height: view.size[1],
            };
            views.push(view);
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (sdk, receipt) = state.history.recording(list.id(), || {
            Sdk::new(
                &self.dev,
                &CreateUpscale {
                    header: ffx::Header::new(ffx::CREATE_UPSCALE),
                    flags: self.flags,
                    max_render: self.max_render,
                    max_upscale: self.max_output,
                    message: None,
                },
            )
        })?;
        // HostList runs deferred host steps on submission; clearing/dropping
        // an unsubmitted recording just drops the closure and its receipt.
        if let Some(receipt) = receipt {
            list.defer_host(move || receipt.submitted());
        }
        state.slots.record(
            |i| Slot::new(self.dev.clone(), i),
            |i, slot| {
                let args = slot.args(i, list)?;
                vk_interop::retain_recording(
                    views,
                    |views| {
                        self.dev.record(&list.list, views, |cmd| {
                            let code = unsafe { larp_fsr_eval(sdk.0, cmd, &images, d, &args) };
                            (code == 0)
                                .then_some(())
                                .ok_or_else(|| format!("evaluating Vulkan FSR: {code:#x}"))
                        })
                    },
                    |views| list.hold(Box::new((views, sdk.clone()))),
                )
            },
            |slot| list.hold(Box::new(slot)),
        )?
    }
    fn query(&self, desc: *mut u8) -> Option<u32> {
        if let Some(result) = jitter_query(desc) {
            return Some(result);
        }
        unsafe {
            if desc.cast::<ffx::Header>().read_unaligned().kind != ffx::QUERY_UPSCALE_GPU_MEMORY {
                return None;
            }
            let out = desc.add(16).cast::<*mut [u64; 2]>().read_unaligned();
            if out.is_null() {
                return Some(ffx::ERROR);
            }
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut bytes = [0; 2];
            let code = larp_fsr_memory(state.history.current.0, &mut bytes);
            out.write_unaligned(bytes);
            Some(code)
        }
    }
}
fn jitter_query(desc: *mut u8) -> Option<u32> {
    unsafe {
        let args = || {
            (
                desc.add(16).cast::<i32>().read_unaligned(),
                desc.add(20).cast::<i32>().read_unaligned(),
            )
        };
        match desc.cast::<ffx::Header>().read_unaligned().kind {
            ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT => {
                let (a, b) = args();
                let out = desc.add(24).cast::<*mut i32>().read_unaligned();
                if a <= 0 || b <= 0 {
                    return Some(ffx::ERROR);
                }
                if !out.is_null() {
                    out.write_unaligned(ffxFsr3UpscalerGetJitterPhaseCount(a, b));
                }
                Some(0)
            }
            ffx::QUERY_UPSCALE_JITTER_OFFSET => {
                let (a, b) = args();
                let x = desc.add(24).cast::<*mut f32>().read_unaligned();
                let y = desc.add(32).cast::<*mut f32>().read_unaligned();
                let (mut jitter_x, mut jitter_y) = (0.0, 0.0);
                let code = ffxFsr3UpscalerGetJitterOffset(&mut jitter_x, &mut jitter_y, a, b);
                if code == ffx::OK {
                    if !x.is_null() {
                        x.write_unaligned(jitter_x);
                    }
                    if !y.is_null() {
                        y.write_unaligned(jitter_y);
                    }
                }
                Some(code)
            }
            _ => None,
        }
    }
}

#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs a Vulkan GPU under the GPU lock, VKD3D_CONFIG=no_descriptor_heap"]
fn device_fsr_jittered_pan_then_d3d12_draw_readback() {
    let gpu = crate::gputest::gpu();
    prepare().expect("Vulkan FSR 3.1.6 probe");
    let dev = Device::query(gpu.device(), gpu.host.graphics_queue()).unwrap();
    crate::vk_interop::device_test::pan(
        &gpu,
        &dev,
        false,
        |_| {
            create(&CreateUpscale {
                header: ffx::Header::new(ffx::CREATE_UPSCALE),
                flags: 0,
                max_render: [320, 180],
                max_upscale: [640, 360],
                message: None,
            })
            .unwrap()
        },
        |l, f, [color, depth, mv, out, exposure], jitter, reset, _| {
            let mut d = DispatchUpscale {
                header: ffx::Header::new(ffx::DISPATCH_UPSCALE),
                command_list: std::ptr::null_mut(),
                resources: [ffx::Resource::NONE; 7],
                jitter: [jitter, 0.],
                vectors_scale: [1.; 2],
                render: [320, 180],
                upscale: [640, 360],
                sharpen: 0,
                sharpness: 0.,
                frame_ms: 16.67,
                pre_exposure: 1.,
                reset: u8::from(reset),
                planes: [0.1, 1000.],
                fov: 1.,
                meters: 1.,
                flags: 0,
            };
            f.evaluate(
                l,
                &[
                    Some(color),
                    Some(depth),
                    Some(mv),
                    Some(exposure),
                    None,
                    None,
                    Some(out),
                ],
                &mut d,
            )
            .unwrap();
        },
    );
}
#[cfg(test)]
mod tests;
