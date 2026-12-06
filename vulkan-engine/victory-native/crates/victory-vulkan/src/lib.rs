//! Vulkan objects owned by one VIctory submission queue.
mod cache;
pub mod exit;
pub mod formats;
mod present;
pub use present::{WaylandOutput, WindowTarget};
#[cfg(feature = "dxil")]
mod raster_state;
#[cfg(feature = "dxil")]
pub use raster_state::{Blend, GraphicsDesc, StencilFace, VertexElement};
mod fences;
pub use fences::QueueHold;
pub mod descriptors;
mod image;
mod texture_views;
mod transfers;
pub use texture_views::ViewRange;
mod memory;
mod placed;
pub use image::{Image, Sampler};
pub use placed::{Backing, PageLease, PlacedBuffer};
#[cfg(feature = "dxil")]
mod compute;
#[cfg(feature = "dxil")]
mod raster;
#[cfg(feature = "dxil")]
mod stage_set;
#[cfg(feature = "dxil")]
pub use compute::{ComputeJob, ComputePipeline, ComputeShader, DispatchSize, Heaps, Root};
#[cfg(feature = "dxil")]
pub use raster::{
    DrawState, IndexedArgs, RasterJob, RasterPipeline, RasterRecipe, RasterShaders, RenderTarget,
    StageArgs, VertexStream,
};

use anyhow::{Context, Result, bail, ensure};
use ash::Entry;
pub use ash::vk;
pub use memory::Buffer;
use std::{
    any::Any,
    collections::{BTreeMap, VecDeque},
    ffi::CStr,
    path::Path,
    rc::Rc,
    sync::{Arc, atomic::AtomicU64},
};

#[derive(Debug)]
pub struct Unsupported(pub &'static str);
impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unsupported Vulkan operation: {}", self.0)
    }
}
impl std::error::Error for Unsupported {}

struct Instance {
    raw: ash::Instance,
    _loader: Entry,
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { self.raw.destroy_instance(None) };
    }
}

struct Device {
    raw: ash::Device,
    instance: Arc<Instance>,
    physical: vk::PhysicalDevice,
    memory: vk::PhysicalDeviceMemoryProperties,
    props: vk::PhysicalDeviceProperties,
    external: Option<ash::ext::external_memory_host::Device>,
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { self.raw.destroy_device(None) };
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Subgroups {
    pub size: u32,
    pub min: u32,
    pub max: u32,
    pub stages: vk::ShaderStageFlags,
    pub operations: vk::SubgroupFeatureFlags,
    pub required_stages: vk::ShaderStageFlags,
    pub max_compute_subgroups: u32,
    pub control: bool,
}
#[derive(Debug, Clone)]
pub struct Capabilities {
    pub subgroups: Subgroups,
    pub vendor_id: u32,
    pub f64: bool,
    pub i64: bool,
    pub i16: bool,
    pub f16: bool,
    pub i8: bool,
    pub device_scope: bool,
    pub gather_extended: bool,
    pub clip_distance: bool,
    pub cull_distance: bool,
    pub sample_rate_shading: bool,
    pub name: String,
    pub api_version: u32,
    pub driver_version: u32,
    /// PCI device id of the selected physical device.
    pub device_id: u32,
    /// `VkPhysicalDeviceDriverProperties`: the driver's id, name and its own version text.
    pub driver_id: i32,
    pub driver_name: String,
    pub driver_info: String,
    pub queue_family: u32,
    pub import_alignment: Option<u64>,
    pub storage_array: bool,
    pub sampled_array: bool,
    pub vulkan_memory_model: bool,
    pub dynamic_rendering: bool,
    pub independent_blend: bool,
    pub non_solid: bool,
    pub depth_clamp: bool,
    /// `VK_EXT_conservative_rasterization`, enabled: overestimating rasterization for D3D12's
    /// conservative rasterization (`D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON`).
    pub conservative: bool,
    pub geometry: bool,
    pub cube_arrays: bool,
    pub anisotropy: bool,
    pub minmax: bool,
    pub mirror_once: bool,
    pub logic_op: bool,
    pub depth_bounds: bool,
    pub bias_clamp: bool,
    pub vertex_writes: bool,
    pub pixel_writes: bool,
    pub bc: bool,
    pub wayland: bool,
}

impl Capabilities {
    /// The driver's version in its vendor's own packing: NVIDIA 10.8.8.6 bits, Intel on
    /// Windows 18.14, everyone else Vulkan's 10.10.12.
    pub fn driver_version_text(&self) -> String {
        let v = self.driver_version;
        match self.vendor_id {
            0x10de => format!(
                "{}.{}.{}.{}",
                v >> 22,
                (v >> 14) & 0xff,
                (v >> 6) & 0xff,
                v & 0x3f
            ),
            _ => format!(
                "{}.{}.{}",
                vk::api_version_major(v),
                vk::api_version_minor(v),
                vk::api_version_patch(v)
            ),
        }
    }
    /// One line naming the selected device and driver, for logs and summaries:
    /// `name="..." vendor=0x.... device=0x.... driver="..." driver-info="..." driver-version=...
    /// (0x........) api=1.4.335`.
    pub fn identity(&self) -> String {
        let a = self.api_version;
        format!(
            "name=\"{}\" vendor={:#06x} device={:#06x} driver=\"{}\" driver-info=\"{}\" driver-version={} ({:#010x}) api={}.{}.{}",
            self.name,
            self.vendor_id,
            self.device_id,
            self.driver_name,
            self.driver_info,
            self.driver_version_text(),
            self.driver_version,
            vk::api_version_major(a),
            vk::api_version_minor(a),
            vk::api_version_patch(a)
        )
    }
}

#[derive(Clone)]
pub struct Submission {
    device: std::sync::Arc<Device>,
    serial: u64,
}

struct Pending {
    serial: u64,
    command: vk::CommandBuffer,
    _buffers: Vec<Buffer>,
    _objects: Vec<Rc<dyn Any>>,
}

pub struct Host {
    device: std::sync::Arc<Device>,
    caps: Capabilities,
    queue: vk::Queue,
    pool: vk::CommandPool,
    timeline: vk::Semaphore,
    signals: Option<fences::Signals>,
    cache: Arc<cache::Cache>,
    #[cfg(feature = "dxil")]
    raster_worker: Option<raster::Worker>,
    #[cfg(feature = "dxil")]
    composer: Option<Arc<present::planes::Composer>>,
    next: u64,
    pending: VecDeque<Pending>,
    staged_fallbacks: u64,
    staged_reasons: BTreeMap<&'static str, u64>,
    #[cfg(feature = "dxil")]
    last_sets: [Option<Rc<stage_set::Bindings>>; 3],
    #[cfg(feature = "dxil")]
    descriptor_sets: u64,
    #[cfg(feature = "dxil")]
    modules: Option<Arc<compute::module_cache::Modules>>,
    unsupported: Refusals,
}

impl Host {
    /// None means the loader has no matching Vulkan 1.3 graphics/compute
    /// adapter with timeline semaphores. Device creation errors are reported.
    pub fn open() -> Result<Option<Self>> {
        let filter = std::env::var("VICTORY_VK_DEVICE")
            .unwrap_or_default()
            .to_lowercase();
        let loader = match unsafe { Entry::load() } {
            Ok(loader) => loader,
            Err(ash::LoadingError::LibraryLoadFailure(_)) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if unsafe { loader.try_enumerate_instance_version()? }.unwrap_or(vk::API_VERSION_1_0)
            < vk::API_VERSION_1_3
        {
            return Ok(None);
        }
        let app = vk::ApplicationInfo::default()
            .application_name(c"VIctory")
            .api_version(vk::API_VERSION_1_3);
        let instance_exts = unsafe { loader.enumerate_instance_extension_properties(None)? };
        let advertised = |name: &CStr| {
            instance_exts
                .iter()
                .any(|e| unsafe { CStr::from_ptr(e.extension_name.as_ptr()) == name })
        };
        let surface_names = [ash::khr::surface::NAME, ash::khr::wayland_surface::NAME];
        let has_surface = surface_names.iter().all(|name| advertised(name));
        let names = surface_names.map(CStr::as_ptr);
        let raw = match unsafe {
            loader.create_instance(
                &vk::InstanceCreateInfo::default()
                    .application_info(&app)
                    .enabled_extension_names(if has_surface { &names } else { &[] }),
                None,
            )
        } {
            Ok(raw) => raw,
            Err(vk::Result::ERROR_INCOMPATIBLE_DRIVER) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let instance = Arc::new(Instance {
            raw,
            _loader: loader,
        });
        let api = &instance.raw;
        for physical in unsafe { api.enumerate_physical_devices()? } {
            let props = unsafe { api.get_physical_device_properties(physical) };
            let name = props.device_name_as_c_str()?.to_string_lossy().into_owned();
            if !name.to_lowercase().contains(&filter) || props.api_version < vk::API_VERSION_1_3 {
                continue;
            }
            let families = unsafe { api.get_physical_device_queue_family_properties(physical) };
            let Some(family) = families.iter().position(|p| {
                p.queue_flags
                    .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
            }) else {
                continue;
            };
            let mut supported12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut supported13 = vk::PhysicalDeviceVulkan13Features::default();
            let mut query = vk::PhysicalDeviceFeatures2::default()
                .push_next(&mut supported12)
                .push_next(&mut supported13);
            unsafe { api.get_physical_device_features2(physical, &mut query) };
            let mut sg = vk::PhysicalDeviceSubgroupProperties::default();
            let mut sizes = vk::PhysicalDeviceSubgroupSizeControlProperties::default();
            let mut driver = vk::PhysicalDeviceDriverProperties::default();
            unsafe {
                api.get_physical_device_properties2(
                    physical,
                    &mut vk::PhysicalDeviceProperties2::default()
                        .push_next(&mut sg)
                        .push_next(&mut sizes)
                        .push_next(&mut driver),
                );
            }
            let features = query.features;
            if supported12.timeline_semaphore == vk::FALSE {
                continue;
            }
            let extensions = unsafe { api.enumerate_device_extension_properties(physical)? };
            let ext = ash::ext::external_memory_host::NAME;
            let has_host = extensions
                .iter()
                .any(|e| unsafe { CStr::from_ptr(e.extension_name.as_ptr()) == ext });
            let mut host_props = vk::PhysicalDeviceExternalMemoryHostPropertiesEXT::default();
            let alignment = has_host.then(|| {
                unsafe {
                    api.get_physical_device_properties2(
                        physical,
                        &mut vk::PhysicalDeviceProperties2::default().push_next(&mut host_props),
                    )
                };
                host_props.min_imported_host_pointer_alignment
            });
            let storage_array = supported12.runtime_descriptor_array != 0
                && supported12.shader_storage_buffer_array_non_uniform_indexing != 0
                && features.shader_storage_buffer_array_dynamic_indexing != 0
                && features.robust_buffer_access != 0;
            let sampled_array = supported12.runtime_descriptor_array != 0
                && supported12.shader_sampled_image_array_non_uniform_indexing != 0
                && features.shader_sampled_image_array_dynamic_indexing != 0;
            let vulkan_memory_model = supported12.vulkan_memory_model != 0;
            let dynamic_rendering = supported13.dynamic_rendering != 0;
            let enabled = vk::PhysicalDeviceFeatures::default()
                .shader_float64(features.shader_float64 != 0)
                .shader_int64(features.shader_int64 != 0)
                .shader_int16(features.shader_int16 != 0)
                .sample_rate_shading(features.sample_rate_shading != 0)
                .shader_image_gather_extended(features.shader_image_gather_extended != 0)
                .shader_clip_distance(features.shader_clip_distance != 0)
                .shader_cull_distance(features.shader_cull_distance != 0)
                .sampler_anisotropy(features.sampler_anisotropy != 0)
                .logic_op(features.logic_op != 0)
                .depth_bounds(features.depth_bounds != 0)
                .depth_bias_clamp(features.depth_bias_clamp != 0)
                .fragment_stores_and_atomics(features.fragment_stores_and_atomics != 0)
                .vertex_pipeline_stores_and_atomics(
                    features.vertex_pipeline_stores_and_atomics != 0,
                )
                .image_cube_array(features.image_cube_array != 0)
                .draw_indirect_first_instance(features.draw_indirect_first_instance != 0)
                .geometry_shader(features.geometry_shader != 0)
                .independent_blend(features.independent_blend != 0)
                .fill_mode_non_solid(features.fill_mode_non_solid != 0)
                .depth_clamp(features.depth_clamp != 0)
                .texture_compression_bc(features.texture_compression_bc != 0)
                .robust_buffer_access(features.robust_buffer_access != 0)
                .shader_storage_buffer_array_dynamic_indexing(storage_array)
                .shader_sampled_image_array_dynamic_indexing(sampled_array);
            let mut enabled12 = vk::PhysicalDeviceVulkan12Features::default()
                .shader_float16(supported12.shader_float16 != 0)
                .shader_int8(supported12.shader_int8 != 0)
                .vulkan_memory_model_device_scope(supported12.vulkan_memory_model_device_scope != 0)
                .shader_subgroup_extended_types(supported12.shader_subgroup_extended_types != 0)
                .sampler_filter_minmax(supported12.sampler_filter_minmax != 0)
                .sampler_mirror_clamp_to_edge(supported12.sampler_mirror_clamp_to_edge != 0)
                .timeline_semaphore(true)
                .runtime_descriptor_array(storage_array || sampled_array)
                .shader_sampled_image_array_non_uniform_indexing(sampled_array)
                .shader_storage_buffer_array_non_uniform_indexing(storage_array)
                .vulkan_memory_model(vulkan_memory_model);
            let mut enabled13 = vk::PhysicalDeviceVulkan13Features::default()
                .dynamic_rendering(dynamic_rendering)
                .subgroup_size_control(supported13.subgroup_size_control != 0);
            let wayland = has_surface
                && extensions.iter().any(|e| unsafe {
                    CStr::from_ptr(e.extension_name.as_ptr()) == ash::khr::swapchain::NAME
                });
            let conservative = extensions.iter().any(|e| unsafe {
                CStr::from_ptr(e.extension_name.as_ptr()) == ash::ext::conservative_rasterization::NAME
            });
            let control = enabled13.subgroup_size_control != 0;
            let caps = Capabilities {
                subgroups: Subgroups {
                    size: sg.subgroup_size,
                    min: if control {
                        sizes.min_subgroup_size
                    } else {
                        sg.subgroup_size
                    },
                    max: if control {
                        sizes.max_subgroup_size
                    } else {
                        sg.subgroup_size
                    },
                    stages: sg.supported_stages,
                    operations: sg.supported_operations,
                    required_stages: sizes.required_subgroup_size_stages,
                    max_compute_subgroups: sizes.max_compute_workgroup_subgroups,
                    control,
                },
                vendor_id: props.vendor_id,
                f64: enabled.shader_float64 != 0,
                i64: enabled.shader_int64 != 0,
                i16: enabled.shader_int16 != 0,
                f16: enabled12.shader_float16 != 0,
                i8: enabled12.shader_int8 != 0,
                device_scope: enabled12.vulkan_memory_model_device_scope != 0,
                gather_extended: enabled.shader_image_gather_extended != 0,
                clip_distance: enabled.shader_clip_distance != 0,
                cull_distance: enabled.shader_cull_distance != 0,
                sample_rate_shading: enabled.sample_rate_shading != 0,
                wayland,
                name,
                api_version: props.api_version,
                driver_version: props.driver_version,
                device_id: props.device_id,
                driver_id: driver.driver_id.as_raw(),
                driver_name: driver
                    .driver_name_as_c_str()
                    .map_or_else(|_| String::new(), |s| s.to_string_lossy().into_owned()),
                driver_info: driver
                    .driver_info_as_c_str()
                    .map_or_else(|_| String::new(), |s| s.to_string_lossy().into_owned()),
                queue_family: family as u32,
                import_alignment: alignment,
                storage_array,
                sampled_array,
                vulkan_memory_model,
                dynamic_rendering,
                geometry: enabled.geometry_shader != 0,
                anisotropy: enabled.sampler_anisotropy != 0,
                minmax: enabled12.sampler_filter_minmax != 0,
                mirror_once: enabled12.sampler_mirror_clamp_to_edge != 0,
                logic_op: enabled.logic_op != 0,
                depth_bounds: enabled.depth_bounds != 0,
                bias_clamp: enabled.depth_bias_clamp != 0,
                vertex_writes: enabled.vertex_pipeline_stores_and_atomics != 0,
                pixel_writes: enabled.fragment_stores_and_atomics != 0,
                cube_arrays: enabled.image_cube_array != 0,
                bc: enabled.texture_compression_bc != 0,
                independent_blend: enabled.independent_blend != 0,
                non_solid: enabled.fill_mode_non_solid != 0,
                depth_clamp: enabled.depth_clamp != 0,
                conservative,
            };
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(caps.queue_family)
                .queue_priorities(&[1.0])];
            let mut names = Vec::new();
            if has_host {
                names.push(ext.as_ptr());
            }
            if wayland {
                names.push(ash::khr::swapchain::NAME.as_ptr());
            }
            if conservative {
                names.push(ash::ext::conservative_rasterization::NAME.as_ptr());
            }
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_features(&enabled)
                .push_next(&mut enabled12)
                .push_next(&mut enabled13)
                .enabled_extension_names(&names);
            let raw = unsafe { api.create_device(physical, &info, None)? };
            let external = has_host.then(|| ash::ext::external_memory_host::Device::new(api, &raw));
            let queue = unsafe { raw.get_device_queue(caps.queue_family, 0) };
            let memory = unsafe { api.get_physical_device_memory_properties(physical) };
            let device = Arc::new(Device {
                raw,
                instance,
                physical,
                memory,
                props,
                external,
            });
            let cache = cache::Cache::new(device.clone())?;
            let mut host = Self {
                device,
                caps,
                queue,
                pool: vk::CommandPool::null(),
                timeline: vk::Semaphore::null(),
                signals: None,
                cache,
                #[cfg(feature = "dxil")]
                raster_worker: None,
                #[cfg(feature = "dxil")]
                composer: None,
                next: 1,
                pending: VecDeque::new(),
                #[cfg(feature = "dxil")]
                last_sets: [None, None, None],
                #[cfg(feature = "dxil")]
                descriptor_sets: 0,
                staged_fallbacks: 0,
                staged_reasons: BTreeMap::new(),
                #[cfg(feature = "dxil")]
                modules: None,
                unsupported: Default::default(),
            };
            let raw = &host.device.raw;
            unsafe {
                host.pool = raw.create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(host.caps.queue_family)
                        .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                    None,
                )?;
                let mut ty = vk::SemaphoreTypeCreateInfo::default()
                    .semaphore_type(vk::SemaphoreType::TIMELINE);
                host.timeline = raw.create_semaphore(
                    &vk::SemaphoreCreateInfo::default().push_next(&mut ty),
                    None,
                )?;
            }
            eprintln!("VIctory Vulkan: {:?}", host.caps);
            return Ok(Some(host));
        }
        Ok(None)
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    pub fn unsupported_counts(&self) -> BTreeMap<&'static str, u64> {
        self.unsupported.0.lock().unwrap().clone()
    }
    fn unsupported(&self, kind: &'static str) -> anyhow::Error {
        self.unsupported.record(kind)
    }
    fn compiler(&self) -> Compiler {
        Compiler {
            device: self.device.clone(),
            caps: self.caps.clone(),
            unsupported: self.unsupported.clone(),
            #[cfg(feature = "dxil")]
            modules: self.modules.clone(),
        }
    }
    pub fn uniform_alignment(&self) -> usize {
        self.device.props.limits.min_uniform_buffer_offset_alignment as usize
    }
    pub fn uniform_limit(&self) -> usize {
        self.device.props.limits.max_uniform_buffer_range as usize
    }
    pub fn storage_offset_alignment(&self) -> usize {
        self.device.props.limits.min_storage_buffer_offset_alignment as usize
    }
    pub fn max_storage_slots(&self) -> u32 {
        self.device
            .props
            .limits
            .max_per_stage_descriptor_storage_buffers
    }
    pub fn max_sampler_slots(&self) -> u32 {
        self.device.props.limits.max_per_stage_descriptor_samplers
    }
    pub fn marker(&mut self) -> Result<Submission> {
        self.record(vec![], vec![], |_, _| {})
    }

    pub fn load_cache(&mut self, file: &Path) -> Result<bool> {
        cache::load(self, file)
    }
    pub fn cache_filename(&self) -> String {
        let p = &self.device.props;
        let uuid = p
            .pipeline_cache_uuid
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        format!("{:04x}-{:04x}-{uuid}.vkcache", p.vendor_id, p.device_id)
    }

    /// The writer holds the device and cache through merge and atomic replace.
    pub fn save_cache_job(
        &self,
        file: std::path::PathBuf,
    ) -> Result<std::thread::JoinHandle<Result<()>>> {
        let cache = self.cache.clone();
        Ok(std::thread::Builder::new()
            .name("victory-vk-cache".into())
            .spawn(move || {
                let _in_driver = exit::in_driver();
                cache.save(&file)
            })?)
    }
    pub fn save_cache(&self, file: &Path) -> Result<()> {
        cache::save(self, file)
    }

    fn record(
        &mut self,
        buffers_used: Vec<Buffer>,
        objects: Vec<Rc<dyn Any>>,
        encode: impl FnOnce(&ash::Device, vk::CommandBuffer),
    ) -> Result<Submission> {
        self.collect()?;
        let serial = self.next;
        let next = serial.checked_add(1).context("queue serial exhausted")?;
        let api = &self.device.raw;
        let allocate = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.pool)
            .command_buffer_count(1);
        unsafe {
            let command = api.allocate_command_buffers(&allocate)?[0];
            let result = (|| -> Result<()> {
                api.begin_command_buffer(
                    command,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                encode(api, command);
                // Conservative dependencies across commands and submissions on this queue.
                api.cmd_pipeline_barrier(
                    command,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::ALL_COMMANDS | vk::PipelineStageFlags::HOST,
                    vk::DependencyFlags::empty(),
                    &[vk::MemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                        .dst_access_mask(
                            vk::AccessFlags::MEMORY_READ
                                | vk::AccessFlags::MEMORY_WRITE
                                | vk::AccessFlags::HOST_READ,
                        )],
                    &[],
                    &[],
                );
                api.end_command_buffer(command)?;
                let values = [serial];
                let mut time =
                    vk::TimelineSemaphoreSubmitInfo::default().signal_semaphore_values(&values);
                let buffers = [command];
                let signals = [self.timeline];
                let submit = vk::SubmitInfo::default()
                    .command_buffers(&buffers)
                    .signal_semaphores(&signals)
                    .push_next(&mut time);
                api.queue_submit(self.queue, &[submit], vk::Fence::null())?;
                Ok(())
            })();
            if let Err(e) = result {
                api.free_command_buffers(self.pool, &[command]);
                return Err(e);
            }
            for b in &buffers_used {
                b.0.last_use.set(serial);
            }
            self.pending.push_back(Pending {
                serial,
                command,
                _buffers: buffers_used,
                _objects: objects,
            });
        }
        self.next = next;
        Ok(Submission {
            device: self.device.clone(),
            serial,
        })
    }

    /// Publish an arbitrary guest value when this point in queue order completes.
    pub fn signal(&mut self, word: Arc<AtomicU64>, value: u64) -> Result<Submission> {
        if self.signals.is_none() {
            self.signals = Some(fences::Signals::new(self.device.clone(), self.timeline)?);
        }
        let point = self.record(Vec::new(), Vec::new(), |_, _| {})?;
        self.signals
            .as_ref()
            .unwrap()
            .arm(point.serial, word, value)?;
        Ok(point)
    }

    pub fn collect(&mut self) -> Result<()> {
        let completed = unsafe { self.device.raw.get_semaphore_counter_value(self.timeline)? };
        self.retire(completed);
        Ok(())
    }

    fn retire(&mut self, completed: u64) {
        if let Some(signals) = &self.signals {
            signals.publish(completed);
        }
        while self.pending.front().is_some_and(|p| p.serial <= completed) {
            let p = self.pending.pop_front().unwrap();
            unsafe {
                self.device
                    .raw
                    .free_command_buffers(self.pool, &[p.command])
            };
        }
    }

    pub fn wait(&mut self, submission: &Submission) -> Result<()> {
        ensure!(
            std::sync::Arc::ptr_eq(&submission.device, &self.device),
            "submission belongs to another host"
        );
        self.wait_serial(submission.serial)
    }

    fn wait_serial(&mut self, serial: u64) -> Result<()> {
        let semaphores = [self.timeline];
        let values = [serial];
        let wait = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        unsafe { self.device.raw.wait_semaphores(&wait, u64::MAX)? };
        self.collect()
    }

    fn owns(&self, buffer: &Buffer) -> Result<()> {
        if !std::sync::Arc::ptr_eq(&self.device, &buffer.0.device) {
            bail!("buffer belongs to another host");
        }
        Ok(())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        unsafe {
            if self.device.raw.device_wait_idle().is_ok() {
                self.retire(u64::MAX);
            }
            self.signals.take();
            self.device.raw.destroy_semaphore(self.timeline, None);
            self.device.raw.destroy_command_pool(self.pool, None);
        }
    }
}

mod format_support;
pub use format_support::FormatSupport;

#[derive(Clone, Default)]
struct Refusals(Arc<std::sync::Mutex<BTreeMap<&'static str, u64>>>);
impl Refusals {
    fn record(&self, kind: &'static str) -> anyhow::Error {
        let mut all = self.0.lock().unwrap();
        let n = all.entry(kind).or_default();
        if *n == 0 {
            eprintln!("VIctory Vulkan: unsupported {kind}");
        }
        *n += 1;
        Unsupported(kind).into()
    }
}
/// Everything the compiler can access while the submission thread records or retires work.
struct Compiler {
    device: Arc<Device>,
    caps: Capabilities,
    unsupported: Refusals,
    #[cfg(feature = "dxil")]
    modules: Option<Arc<compute::module_cache::Modules>>,
}
impl Compiler {
    fn unsupported(&self, kind: &'static str) -> anyhow::Error {
        self.unsupported.record(kind)
    }
}

#[cfg(feature = "dxil")]
mod pipeline_job;
#[cfg(feature = "dxil")]
pub use pipeline_job::PipelineJob;

pub mod tiling;
