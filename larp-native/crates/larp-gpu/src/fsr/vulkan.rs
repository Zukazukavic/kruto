#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
mod exposure_readback;
mod sidecar;
use super::{CreateUpscale, DispatchUpscale};
use crate::{
    ffx,
    host::HostList,
    vk_interop::{self, Device, Usage, View},
};
use ash::vk;
use crate::release_scope::{Guard, Mutex, Owner};
use std::{
    ffi::CString,
    time::{Duration, Instant},
    sync::{
        Arc, Once, OnceLock,
        atomic::{
            AtomicBool, AtomicU8,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
use vk_interop::device_test::Output;
use vk_interop::rgb9e5;
use crate::d3d12::ID3D12Resource;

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
    fn missing_list(&self) { disable("FSR dispatch has no host list"); }
    #[cfg(test)]
    fn is_sidecar(&self) -> bool {
        false
    }
    #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
    fn exposure_image(&self) -> vk::Image {
        panic!("expected FSR4 automatic exposure")
    }
    fn evaluate(
        &self,
        list: &HostList,
        host: &[Option<&ID3D12Resource>],
        d: &mut DispatchUpscale,
        recorded: Option<&dyn Fn([u32; 2])>,
    ) -> Result<(), String>;
    fn query(&self, desc: *mut u8) -> Option<u32>;
}
type ContextFactory =
    Box<dyn Fn(&CreateUpscale) -> Result<Box<dyn ContextBackend>, String> + Send + Sync>;
static PROVIDER: OnceLock<Result<ContextFactory, String>> = OnceLock::new();
static DISABLED: AtomicBool = AtomicBool::new(false);
// Keep FSR eligible while the title rebuilds its frame resources. The next
// context must not retry the sidecar that just rejected those resources.
const FOUR_ALLOWED: u8 = 0;
const RESET_TO_THREE: u8 = 1;
const THREE_ONLY: u8 = 2;
static ROUTE: AtomicU8 = AtomicU8::new(FOUR_ALLOWED);
pub(crate) fn fallback_reset_requested() -> bool { ROUTE.load(Acquire) == RESET_TO_THREE }
pub(crate) fn take_fallback_reset() {
    let _ = ROUTE.compare_exchange(RESET_TO_THREE, THREE_ONLY, Release, Relaxed);
}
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
            let probe = CreateUpscale {
                header: ffx::Header::new(ffx::CREATE_UPSCALE),
                flags: 0,
                max_render: [320, 180],
                max_upscale: [640, 360],
                message: None,
            };
            let requested = sidecar::requested(
                std::env::var("LARP_UPSCALER").ok().as_deref(),
                std::env::var("LARP_FSR_BACKEND").ok().as_deref(),
            );
            let api = if requested {
                sidecar::Api::load().and_then(|a| {
                    a.supported(&dev)?;
                    Ok(a)
                })
            } else {
                Err("FSR 3.1 requested".into())
            };
            if let Err(why) = &api {
                if requested { tracing::warn!(why, "falling back to FSR 3.1"); }
                drop(Feature::new(dev.clone(), &probe, None)?);
            }
            // Report the real context, not the probe: the title's flags or
            // dimensions may still be rejected. Never log in the dispatch path.
            let four = Once::new();
            let three = Once::new();
            Ok(Box::new(move |init| {
                let why = match &api {
                    Ok(a) if ROUTE.load(Acquire) == FOUR_ALLOWED => match Feature::new(dev.clone(), init, Some(a.clone())) {
                        Ok(feature) => {
                            four.call_once(|| tracing::info!("FSR backend: FSR 4"));
                            return Ok(Box::new(Recoverable::new(feature)) as Box<dyn ContextBackend>);
                        }
                        Err(why) => {
                            tracing::warn!(why, "falling back to FSR 3.1");
                            why
                        },
                    },
                    Ok(_) => "FSR 4 dispatch previously failed".into(),
                    Err(why) => why.clone(),
                };
                let feature = Feature::new(dev.clone(), init, None)?;
                three.call_once(|| tracing::info!("FSR backend: FSR 3.1 ({why})"));
                Ok(Box::new(feature) as Box<dyn ContextBackend>)
            }))
        })
        .as_ref()
        .map_err(Clone::clone)?;
    if !ready() {
        return Err("native FSR disabled after dispatch failure".into());
    }
    Ok("Vulkan provider ready on vkd3d device".into())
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
    pack: Mutex<Option<Owner<rgb9e5::Target>>>,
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
    fn new(dev: Arc<Device>, needs_pool: bool) -> Result<Owner<Self>, String> {
        let pool = if !needs_pool {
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
        Ok(Self {
            dev,
            pool,
            pack: Default::default(),
        }.into())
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
        #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
        crate::gputest::witness("Vulkan FSR descriptor pool destruction");
        unsafe { self.dev.device.destroy_descriptor_pool(self.pool, None) }
    }
}
// SDK initialization copies, clears, and history rotation are *consumed* at
// record time. A reset flag cannot reconstruct them if the list never runs.
const PENDING: u8 = 0;
const SUBMITTED: u8 = 1;
const DISCARDED: u8 = 2;
struct Receipt(Arc<AtomicU8>, Arc<AtomicBool>);
impl Receipt {
    fn submitted(&self) {
        if self.0.swap(SUBMITTED, Release) == SUBMITTED {
            // Constants/history were advanced at record time, not replay time.
            self.1.store(true, Release);
        }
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
    replayed: Arc<AtomicBool>,
}
impl<T: 'static> History<T> {
    fn new(context: T) -> Self {
        Self {
            current: Arc::new(context),
            last: None,
            replayed: Default::default(),
        }
    }
    fn recording(
        &mut self,
        list: u64,
        recreate: impl FnOnce(&'static str) -> Option<T>,
    ) -> Option<(Arc<T>, Option<Receipt>)> {
        if let Some((id, status)) = &self.last {
            match (status.load(Acquire), self.replayed.load(Acquire)) {
                (PENDING, false) if *id == list => return Some((self.current.clone(), None)),
                (SUBMITTED, false) => (),
                // A different, still-pending list might never submit (or
                // might submit later). Do not build on its unexecuted history.
                (status, replayed) => {
                    let reason = if replayed { "replayed" } else if status == DISCARDED {
                        "discarded"
                    } else { "different-pending-list" };
                    let old = std::mem::replace(&mut self.current, Arc::new(recreate(reason)?));
                    crate::release_scope::release(old);
                    self.replayed = Default::default();
                }
            }
        }
        let status = Arc::new(AtomicU8::new(PENDING));
        self.last = Some((list, status.clone()));
        Some((self.current.clone(), Some(Receipt(status, self.replayed.clone()))))
    }
}
enum Sdk { Three(Owner<NativeSdk>), Four(Owner<sidecar::Context>) }
struct NativeSdk { handle: usize }
#[cfg(test)]
thread_local! { static SDK_RELEASES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
impl Drop for NativeSdk {
    fn drop(&mut self) {
        #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
        crate::gputest::witness("Vulkan FSR SDK release");
        unsafe { larp_fsr_release(self.handle) };
        #[cfg(test)]
        SDK_RELEASES.update(|count| count + 1);
    }
}
struct RecordingState {
    slots: Slots<Owner<Slot>>,
    pack_pipeline: Option<Arc<Owner<rgb9e5::Pipeline>>>,
    history: History<Sdk>,
}
pub(super) struct Feature {
    dev: Arc<Device>,
    state: Mutex<RecordingState>,
    api: Option<Arc<sidecar::Api>>,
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
    fn recording(&self, list: u64) -> Result<(Guard<'_, RecordingState>, Arc<Sdk>, Option<Receipt>), String> {
        let mut fresh = None;
        loop {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut reason = "";
            if let Some((sdk, receipt)) = state.history.recording(list, |why| {
                reason = why;
                fresh.take()
            }) {
                return Ok((state, sdk, receipt));
            }
            // SDK creation can roll back private Vulkan allocations. Create
            // outside the history lock, then recheck before publishing.
            drop(state);
            fresh = Some(Sdk::new(&self.dev, &CreateUpscale {
                header: ffx::Header::new(ffx::CREATE_UPSCALE), flags: self.flags,
                max_render: self.max_render, max_upscale: self.max_output, message: None,
            }, self.api.as_ref(), reason)?);
        }
    }
    fn new(
        dev: Arc<Device>,
        init: &CreateUpscale,
        api: Option<Arc<sidecar::Api>>,
    ) -> Result<Self, String> {
        if init
            .max_render
            .into_iter()
            .chain(init.max_upscale)
            .any(|n| !(2..=16384).contains(&n))
        {
            return Err("invalid FSR context dimensions".into());
        }
        let sdk = Sdk::new(&dev, init, api.as_ref(), "create")?;
        let pack_pipeline = if api.is_some() {
            let start = Instant::now();
            let pack = rgb9e5::Pipeline::new(dev.clone())
                .map_err(|e| format!("creating RGB9E5 pack pipeline: {e}"))?;
            tracing::info!(pipeline="rgb9e5", create_us=start.elapsed().as_micros() as u64, "FSR 4 pipeline created");
            Some(Arc::new(pack))
        } else { None };
        Ok(Self {
            dev,
            api,
            state: Mutex::new(RecordingState {
                slots: Slots(Vec::new()),
                pack_pipeline,
                history: History::new(sdk),
            }),
            max_render: init.max_render,
            max_output: init.max_upscale,
            flags: init.flags,
        })
    }
}
impl Sdk {
    fn new(
        dev: &Device,
        init: &CreateUpscale,
        api: Option<&Arc<sidecar::Api>>,
        reason: &str,
    ) -> Result<Self, String> {
        if let Some(a) = api {
            return a.context(dev, init, reason).map(Self::Four);
        }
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
        let sdk = (handle != 0).then(|| Self::Three(NativeSdk { handle }.into()));
        if code != 0 || sdk.is_none() {
            return Err(format!("creating Vulkan FSR context: {code:#x}"));
        }
        Ok(sdk.unwrap())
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
const ROLES: [&str; 7] = [
    "color",
    "depth",
    "motion",
    "exposure",
    "reactive",
    "transparency",
    "output",
];
fn rejection(
    i: usize,
    guest: &ffx::Resource,
    meta: Option<(vk::Format, vk::ImageLayout, [u64; 2])>,
    why: &str,
) -> String {
    let (format, layout, size) = match meta {
        Some((f, l, s)) => (format!("{f:?}"), format!("{l:?}"), s),
        None => (
            "unknown".into(),
            "unknown".into(),
            [
                guest.description.width.into(),
                guest.description.height.into(),
            ],
        ),
    };
    format!(
        "FSR slot {i} {} ({}), guest FFX format {}, VkFormat {format}, layout {layout}, {}x{}: {why}",
        ROLES[i],
        if i == 6 { "storage" } else { "sampled" },
        guest.description.format,
        size[0],
        size[1]
    )
}
// A reset normally replaces the guest handle. If it survives instead, give
// it a fresh 3.1 generation. Recorded lists, not this selector, own the old
// views, SDK and slots until even a replay can no longer reference them.
struct Recoverable {
    primary: Mutex<Option<Arc<Feature>>>,
    replacement: OnceLock<Result<Feature, String>>,
    dev: Arc<Device>,
    flags: u32,
    render: [u32; 2],
    output: [u32; 2],
}
impl Recoverable {
    fn new(f: Feature) -> Self {
        Self { dev: f.dev.clone(), flags: f.flags, render: f.max_render, output: f.max_output,
            primary: Mutex::new(Some(Arc::new(f))), replacement: OnceLock::new() }
    }
    fn primary(&self) -> Option<Arc<Feature>> {
        self.primary.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn retire_four(&self, why: &str) {
        let mut primary = self.primary.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = primary.take() {
            let route = if crate::dlss::live() { RESET_TO_THREE } else { THREE_ONLY };
            let _ = ROUTE.compare_exchange(FOUR_ALLOWED, route, Release, Relaxed);
            drop(primary);
            crate::release_scope::release(old);
            tracing::warn!(why, "falling back to FSR 3.1");
        }
    }
}
impl ContextBackend for Recoverable {
    fn missing_list(&self) {
        if self.replacement.get().is_some() { disable("FSR dispatch has no host list"); }
        else { self.retire_four("FSR dispatch has no host list"); }
    }
    #[cfg(test)]
    fn is_sidecar(&self) -> bool { self.primary().is_some() }
    #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
    fn exposure_image(&self) -> vk::Image { self.primary().unwrap().exposure_image() }
    fn evaluate(&self, list: &HostList, host: &[Option<&ID3D12Resource>], d: &mut DispatchUpscale,
                recorded: Option<&dyn Fn([u32; 2])>) -> Result<(), String> {
        if let Some(four) = self.primary() {
            return four.record(list, host, d, recorded).inspect_err(|why| self.retire_four(why));
        }
        if fallback_reset_requested() { return Err("awaiting FSR frame reset".into()); }
        let next = self.replacement.get_or_init(|| Feature::new(self.dev.clone(), &CreateUpscale {
            header: ffx::Header::new(ffx::CREATE_UPSCALE), flags: self.flags,
            max_render: self.render, max_upscale: self.output, message: None,
        }, None).inspect_err(|why| disable(why))).as_ref().map_err(Clone::clone)?;
        next.evaluate(list, host, d, recorded)
    }
    fn query(&self, desc: *mut u8) -> Option<u32> {
        if let Some(four) = self.primary() { return four.query(desc); }
        if let Some(Ok(next)) = self.replacement.get() { return next.query(desc); }
        jitter_query(desc)
    }
}
impl ContextBackend for Feature {
    #[cfg(test)]
    fn is_sidecar(&self) -> bool {
        self.api.is_some()
    }
    #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
    fn exposure_image(&self) -> vk::Image {
        let state = self.state.lock().unwrap();
        let Sdk::Four(ctx) = state.history.current.as_ref() else {
            panic!("expected sidecar")
        };
        ctx.exposure_image()
    }
    fn evaluate(&self, list: &HostList, host: &[Option<&ID3D12Resource>], d: &mut DispatchUpscale,
                recorded: Option<&dyn Fn([u32; 2])>) -> Result<(), String> {
        self.record(list, host, d, recorded).inspect_err(|why| disable(why))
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
            let Sdk::Three(handle) = state.history.current.as_ref() else {
                return Some(ffx::ERROR);
            };
            let code = larp_fsr_memory(handle.handle, &mut bytes);
            out.write_unaligned(bytes);
            Some(code)
        }
    }
}
// Only slow recordings format a message. The threshold itself bounds the rate
// on the serialized recording path; never suppress a second distinct hitch.
struct DispatchTimer {
    start: Instant,
    list: u64,
    generation: Option<u64>,
    slot: Option<u32>,
    sdk: sidecar::Timings,
    pack: Duration,
}
fn slow_total_us(elapsed: Duration) -> Option<u64> {
    (elapsed > Duration::from_millis(50)).then(|| elapsed.as_micros() as u64)
}
impl Drop for DispatchTimer {
    fn drop(&mut self) {
        if let Some(total_us) = slow_total_us(self.start.elapsed()) {
            tracing::info!(list=self.list, generation=self.generation, slot=self.slot,
                total_us, conversion_us=self.sdk.conversion_us,
                model_us=self.sdk.model_us, pack_us=self.pack.as_micros() as u64, "slow FSR dispatch");
        }
    }
}
impl Feature {
    fn record(
        &self,
        list: &HostList,
        host: &[Option<&ID3D12Resource>],
        d: &mut DispatchUpscale,
        recorded: Option<&dyn Fn([u32; 2])>,
    ) -> Result<(), String> {
        let mut timer = DispatchTimer { start: Instant::now(), list: list.id(), generation: None,
            slot: None, sdk: Default::default(), pack: Duration::ZERO };
        if !ready() {
            return Err("FSR disabled".into());
        }
        if self.api.is_none() {
            d.flags = sdk_dispatch_flags(d.flags);
        }
        if d.pre_exposure == 0. {
            d.pre_exposure = 1.;
        }
        if !d.pre_exposure.is_finite() || d.pre_exposure < 0. {
            return Err("invalid FSR pre-exposure".into());
        }
        if d.upscale == [0, 0] {
            d.upscale = self.max_output;
        }
        if self.api.is_some() {
            static INPUTS: Once = Once::new();
            INPUTS.call_once(|| {
                let slots = host.iter().enumerate().map(|(i, r)| {
                    let usage = if i == 6 { Usage::Storage } else { Usage::Sampled };
                    let value = match r {
                        Some(r) => match self.dev.diagnostic(r, usage) {
                            Ok((fmt, _, [w,h])) => format!("{fmt:?} {w}x{h}"),
                            Err(e) => e,
                        },
                        None => "absent".into(),
                    };
                    format!("{i} {}={value}", ROLES[i])
                }).collect::<Vec<_>>().join(", ");
                tracing::info!(render=?d.render, output=?d.upscale, %slots, "FSR 4 inputs");
            });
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
                    return Err(rejection(i, &d.resources[i], None, "no host resource"));
                }
                continue;
            };
            let usage = if i == 6 {
                Usage::Storage
            } else {
                Usage::Sampled
            };
            let rejected = |why: &str| {
                rejection(
                    i,
                    &d.resources[i],
                    self.dev.diagnostic(res, usage).ok(),
                    why,
                )
            };
            if i != 6
                && !d.resources[i].resource.is_null()
                && vk_interop::requires_srgb_decode(
                    d.resources[i].description.format,
                    crate::resource::declared_format(d.resources[i].resource.cast()),
                )
            {
                return Err(rejected("needs an sRGB sampled view"));
            }
            let view = if i == 6 {
                self.dev.sr_output(res)
            } else {
                self.dev.view(res, usage, 0, 0, |f| match i {
                    0 if self.api.is_some() && f == vk::Format::E5B9G9R9_UFLOAT_PACK32 => true,
                    0..=2 => vk_interop::supported(i, f),
                    3 => vk_interop::supported(4, f) || f == vk::Format::R32G32_SFLOAT,
                    _ => matches!(
                        f,
                        vk::Format::R8_UNORM
                            | vk::Format::R16_SFLOAT
                            | vk::Format::R8G8B8A8_UNORM
                            | vk::Format::R32_SFLOAT
                    ),
                })
            }
            .map_err(|why| rejected(&why))?;
            if views.iter().any(|v: &View| v.image == view.image) {
                return Err(rejected("overlapping FSR images"));
            }
            let size = match i {
                3 => [1, 1],
                6 => d.upscale,
                2 if self.flags & super::DISPLAY_RESOLUTION_MV != 0 => d.upscale,
                _ => d.render,
            };
            if !fits(size, view.size) {
                return Err(rejected("FSR subrect exceeds image"));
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
        let (mut state, sdk, receipt) = self.recording(list.id())?;
        let dst = images[6];
        let pipeline = if dst.format == vk::Format::E5B9G9R9_UFLOAT_PACK32 {
            if self.api.is_none() && state.pack_pipeline.is_none() {
                state.pack_pipeline = Some(Arc::new(
                    rgb9e5::Pipeline::new(self.dev.clone())
                        .map_err(|e| format!("creating RGB9E5 pack pipeline: {e}"))?,
                ));
            }
            Some(state.pack_pipeline.clone().ok_or("FSR 4 pack pipeline was not prewarmed")?)
        } else {
            None
        };
        // HostList runs deferred host steps on submission; clearing/dropping
        // an unsubmitted recording just drops the closure and its receipt.
        if let Some(receipt) = receipt {
            list.defer_host(move || receipt.submitted());
        }
        let four = matches!(*sdk, Sdk::Four(_));
        if let Sdk::Four(ctx) = sdk.as_ref() { timer.generation = Some(ctx.generation); }
        state.slots.record(
            |i| Slot::new(self.dev.clone(), !four && i >= 4),
            |i, slot| {
                let index = u32::try_from(i).map_err(|_| "too many FSR recordings")?;
                timer.slot = Some(index);
                let args = if four {
                    SlotArgs::default()
                } else {
                    slot.args(i, list)?
                };
                // Slots::record only lends a slot after the previous recording
                // has dropped its lease. A dimension change cannot free a live target.
                let mut cache = slot.pack.lock().unwrap_or_else(|e| e.into_inner());
                let pack = if let Some(p) = pipeline {
                    if cache.as_ref().is_none_or(|t| t.size != d.upscale) {
                        let start = Instant::now();
                        *cache = Some(
                            rgb9e5::Target::new(p, d.upscale)
                                .map_err(|e| format!("creating RGB9E5 conversion target: {e}"))?,
                        );
                        timer.pack += start.elapsed();
                        if four {
                            tracing::info!(generation=timer.generation, slot=index, bytes=cache.as_ref().unwrap().allocated_bytes,
                                "FSR 4 pack slot allocated");
                        }
                    }
                    cache.as_ref()
                } else {
                    None
                };
                if let Some(t) = pack {
                    images[6] = Image {
                        image: t.image,
                        view: t.view,
                        format: rgb9e5::FORMAT,
                        width: t.size[0],
                        height: t.size[1],
                    };
                }
                vk_interop::retain_recording(
                    views,
                    |views| {
                        let result = self.dev.record(&list.list, views, |cmd| {
                            if let Some(t) = pack {
                                let start = Instant::now();
                                t.begin(cmd);
                                timer.pack += start.elapsed();
                            }
                            match sdk.as_ref() {
                                Sdk::Three(handle) => {
                                    let start = Instant::now();
                                    let code =
                                        unsafe { larp_fsr_eval(handle.handle, cmd, &images, d, &args) };
                                    timer.sdk.model_us = start.elapsed().as_micros() as u64;
                                    if code != 0 {
                                        return Err(format!("evaluating Vulkan FSR: {code:#x}"));
                                    }
                                }
                                Sdk::Four(ctx) => {
                                    let result = ctx.eval(cmd, &images, d, index, &mut timer.sdk);
                                    if timer.sdk.new_slot_bytes != 0 {
                                        tracing::info!(generation=ctx.generation, slot=index, bytes=timer.sdk.new_slot_bytes,
                                            "FSR 4 SDK slot allocated");
                                    }
                                    result?;
                                }
                            }
                            if let Some(t) = pack {
                                let start = Instant::now();
                                t.finish(cmd, dst.image);
                                timer.pack += start.elapsed();
                            }
                            if let Some(recorded) = recorded { recorded(d.upscale); }
                            Ok(())
                        });
                        // Both providers change descriptor bindings behind vkd3d's back.
                        // Force a real rebind before it emits descriptor-buffer offsets.
                        unsafe { list.list.ClearState(None) };
                        result
                    },
                    |views| list.hold(Box::new((views, sdk.clone()))),
                )
            },
            |slot| list.hold(Box::new(slot)),
        )?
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
    device_pan(false, Output::Float);
}
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs installed FSR4 library/assets, locked adapter and no_descriptor_heap"]
fn device_fsr4_pan_readback() {
    validated_pan(Output::Float);
}
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs installed FSR4 library/assets, locked adapter and no_descriptor_heap"]
fn device_fsr4_rgb9e5_pan_readback() {
    validated_pan(Output::PackedReplay);
}
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs installed FSR4 library/assets, locked adapter and no_descriptor_heap"]
fn device_fsr4_rgb9e5_auto_exposure_readback() {
    validated_pan(Output::Automatic);
}
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs FSR4 assets, locked adapter and no_descriptor_heap"]
fn device_fsr4_title_rect_rgb9e5() { validated_pan(Output::TitlePacked); }
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs FSR4 assets, locked adapter and no_descriptor_heap"]
fn device_fsr4_title_rect_storage() { validated_pan(Output::TitleStorage); }
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs FSR4 assets, locked adapter and no_descriptor_heap"]
fn device_fsr4_dispatch_failure_to_fsr31() { validated_pan(Output::Fallback); }
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
fn validated_pan(mode: Output) {
    // VVL can log an error without changing the draw/readback result. Capture
    // both process streams, and verify that the layer actually intercepted the
    // device. The invoking runner must hold the shared GPU lock throughout.
    const CHILD: &str = "LARP_TEST_FSR_VALIDATION_CHILD";
    let four = !matches!(mode, Output::Packed);
    if std::env::var_os(CHILD).is_some() {
        return device_pan(four, mode);
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("LARP_LOG", "larp_gpu::fsr=info")
        .env("VK_LOADER_DEBUG", "layer")
        .env("VK_INSTANCE_LAYERS", "VK_LAYER_KHRONOS_validation");
    if !four { child.env_remove("LARP_FSR_BACKEND"); }
    assert_eq!(
        std::process::Command::new("pgrep")
            .args(["-x", "nativ64-run"])
            .status()
            .unwrap()
            .code(),
        Some(1),
        "cannot run GPU test during play"
    );
    let result = child.output().unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    eprintln!("{log}");
    assert!(result.status.success() && log.contains("1 passed;"));
    if four {
        assert_eq!(log.matches("FSR 4 inputs").count(), 1);
        if !matches!(mode, Output::Fallback) {
            let (before, during) = log.rsplit_once("first FSR evaluate begin").unwrap();
            assert!(before.contains("pipeline=rect-conversion"));
            assert!(!before.contains("FSR 4 SDK slot allocated"));
            assert!(before.lines().any(|l| l.contains("FSR 4 pipeline created") && l.contains("rgb9e5")));
            let expected_contexts = if matches!(mode, Output::PackedReplay) { 2 } else { 1 };
            assert_eq!(before.matches("FSR 4 context created").count(), expected_contexts,
                "capability probe must not create a throwaway pipeline set");
            let (first, _) = during.split_once("first FSR evaluate:").unwrap();
            assert!(!first.contains("FSR 4 pipeline created"), "pipeline creation in first record");
            assert!(first.contains("FSR 4 SDK slot allocated"));
        }
        assert_eq!(log.matches("falling back to FSR 3.1").count(), usize::from(matches!(mode, Output::Fallback)));
    }
    assert!(
        log.contains("Inserted device layer \"VK_LAYER_KHRONOS_validation\""),
        "validation layer not active"
    );
    assert!(
        !log.contains("Validation Error:") && !log.contains("[ VUID-"),
        "Vulkan validation failed"
    );
}
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs a Vulkan GPU under the GPU lock, VKD3D_CONFIG=no_descriptor_heap"]
fn device_fsr_rgb9e5_jittered_pan_then_d3d12_draw_readback() {
    validated_pan(Output::Packed);
}
#[cfg(all(test, not(feature = "linux-dxgi-forward")))]
fn device_pan(four: bool, mode: Output) {
    let gpu = crate::gputest::gpu();
    larp_core::logging::init();
    prepare().expect("native SR probe");
    let dev = Device::query(gpu.device(), gpu.host.graphics_queue()).unwrap();
    if four && matches!(mode, Output::PackedReplay) {
        // A discarded recording can leave its generation as the last sidecar
        // owner. Neither replacing it under history nor exiting just that
        // lock may destroy the context while the guest queue gate is held.
        let api = sidecar::Api::load().unwrap();
        let init = CreateUpscale {
            header: ffx::Header::new(ffx::CREATE_UPSCALE), flags: 0,
            max_render: [320, 180], max_upscale: [640, 360], message: None,
        };
        let ctx = api.context(&dev, &init, "test").unwrap();
        let refs = Arc::strong_count(&api);
        crate::queue::split_tests::PresentQueue::new().during_turn(|| {
            drop(ctx);
            assert_eq!(Arc::strong_count(&api), refs);
        });
        assert_eq!(Arc::strong_count(&api), refs - 1);
    }
    let title = matches!(mode, Output::TitlePacked | Output::TitleStorage);
    let render = if title { [2560,1440] } else { [320,180] };
    let output = if title { [3840,2160] } else { [640,360] };
    let auto = matches!(mode, Output::Automatic) || title;
    let mut history = matches!(mode, Output::Automatic).then(|| exposure_readback::Samples::new(&gpu, &dev));
    crate::vk_interop::device_test::pan(
        &gpu,
        &dev,
        false,
        mode,
        |_| {
            let init = CreateUpscale {
                header: ffx::Header::new(ffx::CREATE_UPSCALE),
                flags: if auto { 0x29 } else { 0 },
                max_render: render,
                max_upscale: output,
                message: None,
            };
            let feature = create(&init).unwrap();
            assert_eq!(feature.is_sidecar(), four, "unexpected FSR backend");
            feature
        },
        |l, f, [color, depth, mv, out, exposure], jitter, reset, _| {
            let mut d = DispatchUpscale {
                header: ffx::Header::new(ffx::DISPATCH_UPSCALE),
                command_list: std::ptr::null_mut(),
                resources: [ffx::Resource::NONE; 7],
                jitter: [jitter, 0.],
                vectors_scale: [1.; 2],
                render,
                upscale: output,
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
            let resources = [Some(color), Some(depth), Some(mv), (!auto).then_some(exposure),
                             None, None, Some(out)];
            if matches!(mode, Output::Fallback) && f.is_sidecar() {
                let mut refused = d;
                refused.render[0] -= 1; // Sidecar ABI 2 requires fixed context dimensions.
                let mut request = 0u8;
                crate::dlss::reset_hooked((&mut request as *mut u8) as usize);
                crate::dlss::render_thread_hooked();
                let why = f.evaluate(l, &resources, &mut refused, None).unwrap_err();
                assert!(why.contains("fixed render size"), "{why}");
                assert!(ready() && fallback_reset_requested());
                crate::dlss::render_frame_begins();
                assert_eq!(request, 1);
                crate::dlss::resetting();
                crate::dlss::reset_hooked(0);
                assert!(!fallback_reset_requested());
                // The title normally recreates the guest context at reset.
                let replacement = create(&CreateUpscale {
                    header: ffx::Header::new(ffx::CREATE_UPSCALE), flags: 0,
                    max_render: render, max_upscale: output, message: None,
                }).unwrap();
                assert!(!replacement.is_sidecar());
            }
            static FIRST: Once = Once::new();
            if !FIRST.is_completed() { eprintln!("first FSR evaluate begin"); }
            let start = std::time::Instant::now();
            f.evaluate(l, &resources, &mut d, None).unwrap();
            FIRST.call_once(|| eprintln!("first FSR evaluate: {} us", start.elapsed().as_micros()));
            if matches!(mode, Output::Fallback) { assert!(!f.is_sidecar() && ready()); }
            if let Some(history) = &mut history {
                history.copy(&dev, l, f.exposure_image());
            }
        },
    );
    if let Some(history) = history {
        history.check();
    }
}
#[cfg(test)]
mod tests;
