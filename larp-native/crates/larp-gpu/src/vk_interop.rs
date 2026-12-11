//! Borrowed Vulkan (native vkd3d-proton only). No Vulkan object obtained from
//! vkd3d is destroyed here. The caller retains Views through list retirement.
mod fsr4_preflight;
mod promotions;
#[cfg(larp_vk_fsr)]
pub(crate) mod rgb9e5;
use ash::vk::Handle;
use ash::{Entry, vk};
pub(crate) use promotions::Scope;
use promotions::{Core, Features};
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Arc;
use crate::d3d12::*;
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

// vkd3d_device_vkd3d_ext.idl. Native vkd3d's STDMETHODCALLTYPE is SysV.
type Raw = *mut c_void;
#[repr(C)]
struct Table {
    base: IUnknown_Vtbl,
    adapter: usize,
    instance_extensions: Extensions,
    device_extensions: Extensions,
    features: unsafe extern "system" fn(Raw, *mut *const vk::PhysicalDeviceFeatures2<'static>) -> HRESULT,
    handles: unsafe extern "system" fn(Raw, *mut vk::Instance, *mut vk::PhysicalDevice, *mut vk::Device) -> HRESULT,
    queue: unsafe extern "system" fn(Raw, Raw, *mut vk::Queue, *mut u32) -> HRESULT,
    layout: unsafe extern "system" fn(Raw, Raw, D3D12_RESOURCE_STATES, *mut vk::ImageLayout),
    info0_lock_unlock: [usize; 3],
    info: unsafe extern "system" fn(Raw, Raw, *mut u64, *mut u64, *mut vk::Format) -> HRESULT,
    create_queue_and_allocator: [usize; 2],
    begin: unsafe extern "system" fn(Raw, Raw, *mut vk::CommandBuffer) -> HRESULT,
    end: unsafe extern "system" fn(Raw, Raw) -> HRESULT,
}
type Extensions = unsafe extern "system" fn(Raw, *mut u32, *mut *const c_char) -> HRESULT;
#[derive(Clone)]
#[repr(transparent)]
struct Dxvk(IUnknown);
unsafe impl Interface for Dxvk {
    type Vtable = Table;
    const IID: GUID = GUID::from_u128(0x902d8115_59eb_4406_9518_fe00f991ee65);
}
// Free-threaded device interface; neither it nor this wrapper owns a command buffer.
unsafe impl Send for Dxvk {}
unsafe impl Sync for Dxvk {}

pub(crate) struct Device {
    dxvk: Dxvk,
    pub entry: Entry,
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub device: ash::Device,
    pub core: Core,
    pub enabled_features: vk::PhysicalDeviceFeatures,
    pub instance_extensions: Vec<CString>,
    pub device_extensions: Vec<CString>,
    #[allow(dead_code)]
    pub queue: (vk::Queue, u32),
}
fn interface<T: Interface>(device: &T) -> Result<Dxvk, String> {
    device
        .cast()
        .map_err(|e| format!("ID3D12DXVKInteropDevice1 unavailable: {e}"))
}
/// Ask the physical device selected by vkd3d, not the first adapter enumerated.
pub(crate) fn driver_version(device: &ID3D12Device) -> Option<u32> {
    physical_query(device, |instance, p| unsafe { instance.get_physical_device_properties(p).driver_version })
}

/// The largest single host-visible device-local heap, not total dedicated VRAM.
pub(crate) fn upload_heap_bytes(device: &ID3D12Device) -> Option<u64> {
    physical_query(device, |instance, p| {
        let props = unsafe { instance.get_physical_device_memory_properties(p) };
        let flags = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::DEVICE_LOCAL;
        props.memory_types_as_slice().iter().filter(|ty| ty.property_flags.contains(flags))
            .map(|ty| props.memory_heaps[ty.heap_index as usize].size).max().unwrap_or(0)
    })
}

fn physical_query<T>(device: &ID3D12Device, query: impl FnOnce(&ash::Instance, vk::PhysicalDevice) -> T) -> Option<T> {
    let dxvk = interface(device).ok()?;
    let (mut i, mut p, mut d) = Default::default();
    // SAFETY: live interop device and its borrowed instance and physical device.
    unsafe {
        (dxvk.vtable().handles)(dxvk.as_raw(), &mut i, &mut p, &mut d).ok().ok()?;
        if i.is_null() || p.is_null() { return None; }
        let entry = Entry::load().ok()?;
        Some(query(&ash::Instance::load(entry.static_fn(), i), p))
    }
}

pub(crate) fn trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_DLSS_VK_TRACE").as_deref() == Some(std::ffi::OsStr::new("1")))
}

/// This backend only builds views of the base VkFormat. Don't silently use
/// linear UNORM in place of a sampled sRGB view of a typeless allocation.
pub(crate) fn requires_srgb_decode(ffx_format: u32, dxgi_format: u32) -> bool {
    matches!(ffx_format, 12 | 15) || crate::resource::SRGB.iter().any(|&(s, _)| dxgi_format == s)
}

pub(crate) fn supported(slot: usize, f: vk::Format) -> bool {
    use vk::Format as F;
    match slot {
        0 | 3 => matches!(
            f,
            F::R16G16B16A16_SFLOAT
                | F::R32G32B32A32_SFLOAT
                | F::B10G11R11_UFLOAT_PACK32
                | F::A2B10G10R10_UNORM_PACK32
                | F::R8G8B8A8_UNORM
                | F::B8G8R8A8_UNORM
        ),
        1 => matches!(
            f,
            F::R32_SFLOAT
                | F::R16_SFLOAT
                | F::R16_UNORM
                | F::D32_SFLOAT
                | F::D16_UNORM
                | F::D32_SFLOAT_S8_UINT
                | F::D24_UNORM_S8_UINT
        ),
        2 => matches!(f, F::R16G16_SFLOAT | F::R32G32_SFLOAT),
        4 => matches!(f, F::R32_SFLOAT | F::R16_SFLOAT),
        _ => false,
    }
}

impl Device {
    pub fn query(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> Result<Self, String> {
        let dxvk = interface(device)?;
        let table = dxvk.vtable();
        let this = dxvk.as_raw();
        let (mut i, mut p, mut d, mut q, mut family) = Default::default();
        // SAFETY: v1 on the live host device; all out slots are of the IDL types.
        unsafe {
            (table.handles)(this, &mut i, &mut p, &mut d)
                .ok()
                .map_err(|e| e.to_string())?;
            (table.queue)(this, queue.as_raw(), &mut q, &mut family)
                .ok()
                .map_err(|e| e.to_string())?;
            if i.is_null() || p.is_null() || d.is_null() || q.is_null() {
                return Err("null vkd3d Vulkan handle".into());
            }
            let extensions = |f: Extensions| -> Result<Vec<CString>, String> {
                let mut n = 0;
                f(this, &mut n, std::ptr::null_mut()).ok().map_err(|e| e.to_string())?;
                let mut names = vec![std::ptr::null(); n as usize];
                f(this, &mut n, names.as_mut_ptr()).ok().map_err(|e| e.to_string())?;
                names
                    .into_iter()
                    .map(|name| {
                        if name.is_null() {
                            Err("null extension name".into())
                        } else {
                            Ok(CStr::from_ptr(name).into())
                        }
                    })
                    .collect()
            };
            let instance_extensions = extensions(table.instance_extensions)?;
            let device_extensions = extensions(table.device_extensions)?;
            if trace() {
                let heap = device_extensions
                    .iter()
                    .any(|e| e.as_c_str() == c"VK_EXT_descriptor_heap");
                eprintln!("SR Vulkan device={d:?} queue={q:?} family={family} VK_EXT_descriptor_heap={heap}");
            }
            let entry = Entry::load().map_err(|e| e.to_string())?;
            let instance = ash::Instance::load(entry.static_fn(), i);
            let loader = entry
                .try_enumerate_instance_version()
                .map_err(|e| e.to_string())?
                .unwrap_or(vk::API_VERSION_1_0);
            let physical_version = instance.get_physical_device_properties(p).api_version;
            let mut features = std::ptr::null();
            (table.features)(this, &mut features)
                .ok()
                .map_err(|e| format!("GetDeviceFeatures: {e}"))?;
            let features = features
                .as_ref()
                .filter(|h| h.s_type == vk::StructureType::PHYSICAL_DEVICE_FEATURES_2)
                .ok_or("invalid GetDeviceFeatures chain")?;
            let core = Core::negotiated(loader, physical_version, Features::read(features));
            let device = ash::Device::load(instance.fp_v1_0(), d);
            let result = Self {
                dxvk,
                core,
                enabled_features: features.features,
                entry,
                instance,
                physical: p,
                device,
                instance_extensions,
                device_extensions,
                queue: (q, family),
            };
            if std::env::var_os("LARP_FSR4_PREFLIGHT").as_deref() == Some(std::ffi::OsStr::new("1")) {
                fsr4_preflight::report(&result, features);
            }
            Ok(result)
        }
    }

    // The feature chain belongs to the live interop interface. Do not retain it.
    pub(crate) fn with_enabled_features<T>(&self, f: impl FnOnce(&vk::PhysicalDeviceFeatures2<'_>) -> Result<T,String>) -> Result<T,String> {
        unsafe {
            let mut features = std::ptr::null();
            (self.dxvk.vtable().features)(self.dxvk.as_raw(), &mut features).ok().map_err(|e| e.to_string())?;
            f(features.as_ref().filter(|v| v.s_type == vk::StructureType::PHYSICAL_DEVICE_FEATURES_2).ok_or("invalid GetDeviceFeatures chain")?)
        }
    }

    fn check_owner(&self, child: &ID3D12DeviceChild) -> Result<(), String> {
        let mut owner: Option<Dxvk> = None;
        unsafe { child.GetDevice(&mut owner) }.map_err(|e| e.to_string())?;
        if owner.is_some_and(|o| o.as_raw() == self.dxvk.as_raw()) {
            Ok(())
        } else {
            Err("foreign interop device".into())
        }
    }

    /// Only call outside a D3D12 render pass/predication. Begin drains vkd3d's
    /// implicit pass and decays tracked depth layouts. End does not synchronize.
    pub fn record<T>(
        &self,
        list: &ID3D12GraphicsCommandList,
        views: &[View],
        f: impl FnOnce(vk::CommandBuffer) -> Result<T, String>,
    ) -> Result<T, String> {
        self.check_owner(list)?;
        if !views.iter().all(|v| std::ptr::eq(v.device.as_ref(), self)) {
            return Err("foreign image view".into());
        }
        let this = self.dxvk.as_raw();
        let t = self.dxvk.vtable();
        bracket(
            || unsafe {
                let mut cmd = vk::CommandBuffer::null();
                (t.begin)(this, list.as_raw(), &mut cmd)
                    .ok()
                    .map_err(|e| e.to_string())?;
                if cmd.is_null() {
                    let _ = (t.end)(this, list.as_raw());
                    return Err("vkd3d returned a null command buffer".into());
                }
                if trace() {
                    eprintln!("SR Begin list={:p} VkCommandBuffer={cmd:?}", list.as_raw());
                }
                Ok(cmd)
            },
            |cmd, enter| {
                // The vendor also has private history/scratch resources; image
                // barriers on the public views alone cannot order those accesses.
                let rw = vk::AccessFlags::MEMORY_WRITE | vk::AccessFlags::MEMORY_READ;
                let memory = vk::MemoryBarrier::default().src_access_mask(rw).dst_access_mask(rw);
                let images: Vec<_> = views.iter().map(|view| view.barrier(enter)).collect();
                unsafe {
                    self.device.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::DependencyFlags::empty(),
                        &[memory],
                        &[],
                        &images,
                    )
                };
            },
            f,
            || unsafe { (t.end)(this, list.as_raw()).ok().map_err(|e| e.to_string()) },
        )
    }

    #[cfg(all(
        test,
        any(larp_vk_fsr, larp_vk_ngx),
        not(feature = "linux-dxgi-forward")
    ))]
    pub(crate) fn readback_buffer(&self, resource: &ID3D12Resource) -> (vk::Buffer, u64) {
        self.buffer(resource).unwrap()
    }

    #[cfg(any(larp_vk_fsr, all(test, larp_vk_ngx, not(feature = "linux-dxgi-forward"))))]
    pub(crate) fn buffer(&self, resource: &ID3D12Resource) -> Result<(vk::Buffer, u64), String> {
        self.check_owner(resource)?;
        if unsafe { resource.GetDesc() }.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
            return Err("expected a host buffer".into());
        }
        let (mut buffer, mut offset) = (0, 0);
        unsafe {
            (self.dxvk.vtable().info)(
                self.dxvk.as_raw(),
                resource.as_raw(),
                &mut buffer,
                &mut offset,
                std::ptr::null_mut(),
            )
            .ok()
            .map_err(|e| e.to_string())?;
        }
        if buffer == 0 {
            return Err("null vkd3d buffer".into());
        }
        Ok((vk::Buffer::from_raw(buffer), offset))
    }

    /// Metadata for a rejection diagnostic. Never query a foreign device's handle.
    #[cfg(larp_vk_fsr)]
    pub fn diagnostic(
        &self,
        resource: &ID3D12Resource,
        usage: Usage,
    ) -> Result<(vk::Format, vk::ImageLayout, [u64; 2]), String> {
        self.check_owner(resource)?;
        let t = self.dxvk.vtable();
        let (mut handle, mut offset, mut format, mut layout) = Default::default();
        unsafe {
            let desc = resource.GetDesc();
            (t.info)(
                self.dxvk.as_raw(),
                resource.as_raw(),
                &mut handle,
                &mut offset,
                &mut format,
            )
            .ok()
            .map_err(|e| e.to_string())?;
            let state = match usage {
                Usage::Sampled => D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                Usage::Storage => D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            };
            if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
                return Err("not an image".into());
            }
            let state = if matches!(usage, Usage::Storage)
                && format == vk::Format::E5B9G9R9_UFLOAT_PACK32
                && !desc
                    .Flags
                    .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
            {
                D3D12_RESOURCE_STATE_COPY_DEST
            } else {
                state
            };
            (t.layout)(self.dxvk.as_raw(), resource.as_raw(), state, &mut layout);
            Ok((format, layout, [desc.Width, desc.Height.into()]))
        }
    }

    /// One explicitly selected 2D subresource of a host texture. Resolve and
    /// validate everything before touching the borrowed command buffer.
    pub fn view(
        self: &Arc<Self>,
        resource: &ID3D12Resource,
        usage: Usage,
        mip: u32,
        layer: u32,
        accept: impl FnOnce(vk::Format) -> bool,
    ) -> Result<View, String> {
        self.view_inner(resource, usage, mip, layer, false, accept)
    }

    #[cfg(larp_vk_fsr)]
    pub fn sr_output(self: &Arc<Self>, resource: &ID3D12Resource) -> Result<View, String> {
        self.view_inner(resource, Usage::Storage, 0, 0, true, |f| supported(3, f))
    }

    fn view_inner(
        self: &Arc<Self>,
        resource: &ID3D12Resource,
        usage: Usage,
        mip: u32,
        layer: u32,
        pack_output: bool,
        accept: impl FnOnce(vk::Format) -> bool,
    ) -> Result<View, String> {
        self.check_owner(resource)?;
        let desc = unsafe { resource.GetDesc() };
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || desc.Layout == D3D12_TEXTURE_LAYOUT_ROW_MAJOR
            || desc.SampleDesc.Count != 1
            || mip >= desc.MipLevels.into()
            || layer >= desc.DepthOrArraySize.into()
            || desc.Width > u32::MAX.into()
        {
            return Err("expected a single-sample 2D subresource".into());
        }
        let (mut handle, mut offset, mut format, mut expected) = Default::default();
        let t = self.dxvk.vtable();
        unsafe {
            (t.info)(
                self.dxvk.as_raw(),
                resource.as_raw(),
                &mut handle,
                &mut offset,
                &mut format,
            )
            .ok()
            .map_err(|e| e.to_string())?;
        }
        // Normal vkd3d 2D resources have TRANSFER_DST usage (D3D12 copies).
        // A transfer needs no VkImageView, mutable format, or typed UAV.
        let packed = pack_output && format == vk::Format::E5B9G9R9_UFLOAT_PACK32;
        let (state, usage_bit, feature, layout) = if packed {
            (
                if desc
                    .Flags
                    .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
                {
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                } else {
                    D3D12_RESOURCE_STATE_COPY_DEST
                },
                vk::ImageUsageFlags::TRANSFER_DST,
                vk::FormatFeatureFlags::TRANSFER_DST,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            )
        } else {
            match usage {
                Usage::Sampled
                    if !desc
                        .Flags
                        .contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE) =>
                {
                    (
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        vk::ImageUsageFlags::SAMPLED,
                        vk::FormatFeatureFlags::SAMPLED_IMAGE,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    )
                }
                Usage::Storage
                    if desc
                        .Flags
                        .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) =>
                {
                    (
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        vk::ImageUsageFlags::STORAGE,
                        vk::FormatFeatureFlags::STORAGE_IMAGE,
                        vk::ImageLayout::GENERAL,
                    )
                }
                _ => return Err("host texture lacks required sampled/storage usage".into()),
            }
        };
        unsafe {
            (t.layout)(self.dxvk.as_raw(), resource.as_raw(), state, &mut expected);
        }
        validate_image(handle, offset, expected, packed || accept(format))
            .map_err(|why| format!("{why}: {format:?}, layout {expected:?}"))?;
        let props = unsafe {
            self.instance
                .get_physical_device_format_properties(self.physical, format)
        };
        if !props.optimal_tiling_features.contains(feature) {
            return Err(format!("{format:?} lacks optimal-tiling feature {feature:?}"));
        }
        let (aspect, barrier_aspect) = aspects(format);
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(aspect)
            .base_mip_level(mip)
            .level_count(1)
            .base_array_layer(layer)
            .layer_count(1);
        let mut restricted = vk::ImageViewUsageCreateInfo::default().usage(usage_bit);
        let image = vk::Image::from_raw(handle);
        let ci = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(range)
            .push_next(&mut restricted);
        let view = if packed {
            vk::ImageView::null()
        } else {
            unsafe { self.device.create_image_view(&ci, None) }
                .map_err(|e| format!("image view: {e}"))?
        };
        if trace() {
            eprintln!(
                "SR view D3D12={:p} image={image:?} view={view:?} {format:?} {usage_bit:?} {aspect:?} mip={mip} layer={layer} {}x{} {expected:?} -> {layout:?} -> {expected:?}",
                resource.as_raw(),
                desc.Width,
                desc.Height
            );
        }
        Ok(NativeView {
            image,
            view,
            format,
            range,
            size: [
                (desc.Width as u32 >> mip).max(1),
                (desc.Height >> mip).max(1),
            ],
            expected,
            layout,
            barrier_aspect,
            device: self.clone(),
            _resource: resource.clone(),
        }.into())
    }
}

fn validate_image(handle: u64, offset: u64, layout: vk::ImageLayout, allowed: bool) -> Result<(), &'static str> {
    if handle == 0 { Err("null host image") }
    else if offset != 0 { Err("nonzero interop image offset") }
    else if layout == vk::ImageLayout::UNDEFINED { Err("undefined host layout") }
    else if !allowed { Err("format not supported for this slot") }
    else { Ok(()) }
}

fn bracket<C: Copy, T>(
    begin: impl FnOnce() -> Result<C, String>,
    barrier: impl Fn(C, bool),
    vendor: impl FnOnce(C) -> Result<T, String>,
    end: impl FnOnce() -> Result<(), String>,
) -> Result<T, String> {
    let cmd = begin()?;
    barrier(cmd, true);
    let result = vendor(cmd);
    barrier(cmd, false);
    end()?;
    result
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Usage {
    Sampled,
    Storage,
}
fn aspects(f: vk::Format) -> (vk::ImageAspectFlags, vk::ImageAspectFlags) {
    use vk::{Format as F, ImageAspectFlags as A};
    match f {
        F::D32_SFLOAT | F::D16_UNORM | F::X8_D24_UNORM_PACK32 => (A::DEPTH, A::DEPTH),
        F::D32_SFLOAT_S8_UINT | F::D24_UNORM_S8_UINT | F::D16_UNORM_S8_UINT => (A::DEPTH, A::DEPTH | A::STENCIL),
        _ => (A::COLOR, A::COLOR),
    }
}
pub(crate) type View = crate::release_scope::Owner<NativeView>;
pub(crate) struct NativeView {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub format: vk::Format,
    pub range: vk::ImageSubresourceRange,
    pub size: [u32; 2],
    layout: vk::ImageLayout,
    expected: vk::ImageLayout,
    barrier_aspect: vk::ImageAspectFlags,
    device: Arc<Device>,
    _resource: ID3D12Resource,
}
impl NativeView {
    fn barrier(&self, enter: bool) -> vk::ImageMemoryBarrier<'static> {
        image_barrier(
            self.image,
            self.range.aspect_mask(self.barrier_aspect),
            self.expected,
            self.layout,
            enter,
        )
    }
}
fn image_barrier(
    image: vk::Image,
    range: vk::ImageSubresourceRange,
    expected: vk::ImageLayout,
    vendor: vk::ImageLayout,
    enter: bool,
) -> vk::ImageMemoryBarrier<'static> {
    // Include non-compute accesses: e.g. NGX may copy or clear internally.
    let access = vk::AccessFlags::MEMORY_WRITE | vk::AccessFlags::MEMORY_READ;
    let (old, new) = if enter { (expected, vendor) } else { (vendor, expected) };
    vk::ImageMemoryBarrier::default()
        .old_layout(old)
        .new_layout(new)
        .src_access_mask(access)
        .dst_access_mask(access)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(range)
}
impl Drop for NativeView {
    fn drop(&mut self) {
        #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
        crate::gputest::witness("Vulkan image view destruction");
        unsafe { self.device.device.destroy_image_view(self.view, None) }
    }
}

/// Move the resources to the list's retirement even if recording failed: a
/// vendor error doesn't roll back commands already in the buffer.
pub(crate) fn retain_recording<T, R>(owned: T, record: impl FnOnce(&T) -> R, retire: impl FnOnce(T)) -> R {
    let result = record(&owned);
    retire(owned);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};
    #[test]
    fn interop_rejection_distinguishes_the_failed_check() {
        let layout = vk::ImageLayout::GENERAL;
        assert_eq!(validate_image(1, 0, layout, true), Ok(()));
        assert_eq!(validate_image(0, 0, layout, true), Err("null host image"));
        assert_eq!(validate_image(1, 1, layout, true), Err("nonzero interop image offset"));
        assert_eq!(validate_image(1, 0, vk::ImageLayout::UNDEFINED, true), Err("undefined host layout"));
        assert_eq!(validate_image(1, 0, layout, false), Err("format not supported for this slot"));
    }
    #[test]
    fn no_dxvk_interface_is_an_error_not_an_invalid_vtable_call() {
        unsafe extern "system" fn query(_: Raw, iid: *const GUID, out: *mut Raw) -> HRESULT {
            unsafe {
                assert_eq!(*iid, Dxvk::IID);
                *out = std::ptr::null_mut();
            }
            windows::Win32::Foundation::E_NOINTERFACE
        }
        unsafe extern "system" fn count(_: Raw) -> u32 {
            1
        }
        static VT: IUnknown_Vtbl = IUnknown_Vtbl {
            QueryInterface: query,
            AddRef: count,
            Release: count,
        };
        let ptr = &VT as *const IUnknown_Vtbl;
        let obj = unsafe { IUnknown::from_raw((&raw const ptr).cast_mut().cast()) };
        assert!(interface(&obj).err().unwrap().contains("ID3D12DXVKInteropDevice1"));
    }
    #[test]
    fn depth_stencil_view_samples_only_depth_but_transitions_both_planes() {
        let a = vk::ImageAspectFlags::DEPTH;
        assert_eq!(
            aspects(vk::Format::D24_UNORM_S8_UINT),
            (a, a | vk::ImageAspectFlags::STENCIL)
        );
        assert_eq!(
            aspects(vk::Format::R32_SFLOAT),
            (vk::ImageAspectFlags::COLOR, vk::ImageAspectFlags::COLOR)
        );
    }
    #[test]
    fn restore_only_the_selected_mip_and_layer_even_when_layout_does_not_change() {
        use vk::ImageLayout as L;
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .base_mip_level(3)
            .level_count(1)
            .base_array_layer(2)
            .layer_count(1);
        for vendor in [L::GENERAL, L::SHADER_READ_ONLY_OPTIMAL] {
            for enter in [true, false] {
                let b = image_barrier(vk::Image::from_raw(42), range, L::GENERAL, vendor, enter);
                assert_eq!(
                    (b.old_layout, b.new_layout),
                    if enter {
                        (L::GENERAL, vendor)
                    } else {
                        (vendor, L::GENERAL)
                    }
                );
                assert_eq!(
                    (b.subresource_range.base_mip_level, b.subresource_range.base_array_layer),
                    (3, 2)
                );
                assert_eq!(
                    (b.subresource_range.level_count, b.subresource_range.layer_count),
                    (1, 1)
                );
                assert!(
                    b.src_access_mask.contains(vk::AccessFlags::MEMORY_WRITE)
                        && b.dst_access_mask.contains(vk::AccessFlags::MEMORY_READ)
                );
            }
        }
    }
    #[test]
    fn vendor_error_restores_layout_and_ends_before_fence_retirement() {
        struct Lease<'a>(&'a RefCell<Vec<&'static str>>);
        impl Drop for Lease<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push("release");
            }
        }
        for refused in [false, true] {
            let events = RefCell::new(Vec::new());
            let mut flight = Vec::new();
            let ctx = Rc::new(Lease(&events));
            let result = retain_recording(
                (ctx.clone(), Lease(&events)),
                |_| {
                    bracket(
                        || {
                            events.borrow_mut().push("begin");
                            Ok(7)
                        },
                        |cmd, enter| {
                            assert_eq!(cmd, 7);
                            events.borrow_mut().push(if enter { "transition" } else { "restore" });
                        },
                        |_| {
                            events.borrow_mut().push("evaluate");
                            if refused { Err("refused".into()) } else { Ok(()) }
                        },
                        || {
                            events.borrow_mut().push("end");
                            Ok(())
                        },
                    )
                },
                |owned| flight.push(owned),
            );
            assert_eq!(result.is_err(), refused);
            drop(ctx);
            assert_eq!(*events.borrow(), ["begin", "transition", "evaluate", "restore", "end"]);
            drop(flight);
            assert_eq!(&events.borrow()[5..], ["release", "release"]);
        }
    }
}

#[cfg(all(
    test,
    any(larp_vk_fsr, larp_vk_ngx),
    not(feature = "linux-dxgi-forward")
))]
pub(crate) mod device_test;
