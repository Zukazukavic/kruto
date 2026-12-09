//! Diagnostic only: do not change device creation, provider selection or image formats.
use super::Device;
use ash::vk;
use std::ffi::{CStr, c_void};

// VK_EXT_shader_float8 postdates ash's Vulkan 1.3.281 headers.
#[repr(C)]
struct Float8Features {
    s_type: vk::StructureType,
    p_next: *mut c_void,
    shader_float8: vk::Bool32,
    shader_float8_cooperative_matrix: vk::Bool32,
}
unsafe impl vk::TaggedStructure for Float8Features {
    const STRUCTURE_TYPE: vk::StructureType = vk::StructureType::from_raw(1_000_567_000);
}
const E4M3: vk::ComponentTypeKHR = vk::ComponentTypeKHR::from_raw(1_000_491_002);

/// The caller borrows vkd3d's live, immutable VkDeviceCreateInfo feature chain.
unsafe fn node<'a, T: vk::TaggedStructure>(
    head: &'a vk::PhysicalDeviceFeatures2<'_>,
) -> Option<&'a T> {
    let mut p = head.p_next.cast::<vk::BaseOutStructure<'_>>();
    unsafe {
        while let Some(header) = p.as_ref() {
            if header.s_type == T::STRUCTURE_TYPE {
                return p.cast::<T>().as_ref();
            }
            p = header.p_next;
        }
    }
    None
}

fn matches_shape(m: &vk::CooperativeMatrixPropertiesKHR<'_>, input: vk::ComponentTypeKHR) -> bool {
    m.scope == vk::ScopeKHR::SUBGROUP
        && [m.m_size, m.n_size, m.k_size] == [16; 3]
        && m.a_type == input
        && m.b_type == input
        && m.c_type == vk::ComponentTypeKHR::FLOAT32
        && m.result_type == vk::ComponentTypeKHR::FLOAT32
        && m.saturating_accumulation == vk::FALSE
}

fn e4_accumulator(m: &vk::CooperativeMatrixPropertiesKHR<'_>) -> bool {
    m.scope == vk::ScopeKHR::SUBGROUP && m.m_size == 16 && m.n_size == 16 && m.c_type == E4M3
}

#[derive(Default)]
struct Checks(Vec<(&'static str, bool)>);
impl Checks {
    fn add(&mut self, name: &'static str, pass: bool) {
        self.0.push((name, pass));
    }
    fn missing(&self) -> Vec<&'static str> {
        self.0
            .iter()
            .filter_map(|&(name, pass)| (!pass).then_some(name))
            .collect()
    }
}
#[derive(Default)]
struct Paths {
    shared: Checks,
    fp8: Checks,
    int8: Checks,
}
impl Paths {
    fn verdict(&self) -> String {
        let (shared, fp8, int8) = (
            self.shared.missing(),
            self.fp8.missing(),
            self.int8.missing(),
        );
        let best = if shared.is_empty() && fp8.is_empty() {
            "FP8 possible"
        } else if shared.is_empty() && int8.is_empty() {
            "INT8 possible"
        } else {
            "neither"
        };
        format!("{best}; missing shared={shared:?} FP8={fp8:?} INT8={int8:?}")
    }
}

fn descriptors(
    check: &mut Checks,
    l: &vk::PhysicalDeviceLimits,
    b: &vk::PhysicalDeviceDescriptorBufferPropertiesEXT<'_>,
) {
    // resources.cpp: one combined sampler/resource buffer, six compute-visible sets of 128.
    let bindings = [
        b.max_descriptor_buffer_bindings,
        b.max_resource_descriptor_buffer_bindings,
        b.max_sampler_descriptor_buffer_bindings,
    ];
    let sizes = [
        b.sampled_image_descriptor_size,
        b.storage_buffer_descriptor_size,
        b.sampler_descriptor_size,
        b.storage_image_descriptor_size,
        b.storage_buffer_descriptor_size,
        b.uniform_buffer_descriptor_size,
    ];
    let align = b.descriptor_buffer_offset_alignment;
    eprintln!(
        "FSR4 descriptor limits: bindings(total/resource/sampler)={bindings:?} align={align} sizes(by set)={sizes:?} ranges(resource/sampler)={}/{} addressSpace(total/resource/sampler)={}/{}/{} maxBoundSets={} maxPerStageResources={}",
        b.max_resource_descriptor_buffer_range,
        b.max_sampler_descriptor_buffer_range,
        b.descriptor_buffer_address_space_size,
        b.resource_descriptor_buffer_address_space_size,
        b.sampler_descriptor_buffer_address_space_size,
        l.max_bound_descriptor_sets,
        l.max_per_stage_resources
    );
    check.add(
        "one resource+sampler descriptor buffer",
        bindings.iter().all(|&v| v >= 1),
    );
    check.add(
        "maxBoundDescriptorSets>=6",
        l.max_bound_descriptor_sets >= 6,
    );
    check.add(
        "maxPerStageResources>=640",
        l.max_per_stage_resources >= 640,
    ); // pure samplers don't count
    for (name, stage, layout, count) in [
        (
            "sampled images>=128",
            l.max_per_stage_descriptor_sampled_images,
            l.max_descriptor_set_sampled_images,
            128,
        ),
        (
            "storage buffers>=256",
            l.max_per_stage_descriptor_storage_buffers,
            l.max_descriptor_set_storage_buffers,
            256,
        ),
        (
            "samplers>=128",
            l.max_per_stage_descriptor_samplers,
            l.max_descriptor_set_samplers,
            128,
        ),
        (
            "storage images>=128",
            l.max_per_stage_descriptor_storage_images,
            l.max_descriptor_set_storage_images,
            128,
        ),
        (
            "uniform buffers>=128",
            l.max_per_stage_descriptor_uniform_buffers,
            l.max_descriptor_set_uniform_buffers,
            128,
        ),
    ] {
        eprintln!("FSR4 descriptor {name}: perStage={stage} layout={layout}");
        check.add(name, stage >= count && layout >= count);
    }
    // Lower bound only: the provider obtains actual layout sizes after creation.
    if align > 0 && !sizes.contains(&0) {
        let stride = (128 * *sizes.iter().max().unwrap() as u64).next_multiple_of(align);
        check.add(
            "descriptor buffer ranges",
            b.max_resource_descriptor_buffer_range >= 5 * stride + 128 * sizes[5] as u64
                && b.max_sampler_descriptor_buffer_range >= 2 * stride + 128 * sizes[2] as u64,
        );
        let pool = 64 * 6 * stride;
        check.add(
            "descriptor buffer address space (64 frames)",
            [
                b.descriptor_buffer_address_space_size,
                b.resource_descriptor_buffer_address_space_size,
                b.sampler_descriptor_buffer_address_space_size,
            ]
            .into_iter()
            .all(|space| space >= pool),
        );
    } else {
        check.add("descriptor sizes/alignment", false);
    }
}

// Keep enabled-bit parsing independent of physical-device properties, including
// when an extension was advertised but vkd3d omitted its name or cleared its bit.
unsafe fn enabled(
    paths: &mut Paths,
    extensions: &[std::ffi::CString],
    head: &vk::PhysicalDeviceFeatures2<'_>,
) {
    let ext = |name| extensions.iter().any(|e| e.as_c_str() == name);
    let has_desc = ext(c"VK_EXT_descriptor_buffer");
    let has_fp8 = ext(c"VK_EXT_shader_float8");
    let has_coop = ext(c"VK_KHR_cooperative_matrix");
    paths.shared.add("VK_EXT_descriptor_buffer", has_desc);
    paths.fp8.add("VK_EXT_shader_float8", has_fp8);
    paths.fp8.add("VK_KHR_cooperative_matrix", has_coop);
    unsafe {
        let v12 = node::<vk::PhysicalDeviceVulkan12Features>(head);
        let v13 = node::<vk::PhysicalDeviceVulkan13Features>(head);
        let f8 = node::<Float8Features>(head);
        let size = node::<vk::PhysicalDeviceSubgroupSizeControlFeatures>(head);
        macro_rules! bit {
            ($chain:expr, $field:ident) => {
                $chain.is_some_and(|f| f.$field == vk::TRUE)
            };
        }
        let bda = bit!(v12, buffer_device_address)
            || bit!(
                node::<vk::PhysicalDeviceBufferDeviceAddressFeatures>(head),
                buffer_device_address
            );
        let sync = bit!(v13, synchronization2)
            || bit!(
                node::<vk::PhysicalDeviceSynchronization2Features>(head),
                synchronization2
            );
        let f16 = bit!(v12, shader_float16)
            || bit!(
                node::<vk::PhysicalDeviceShaderFloat16Int8Features>(head),
                shader_float16
            );
        let dot = bit!(v13, shader_integer_dot_product)
            || bit!(
                node::<vk::PhysicalDeviceShaderIntegerDotProductFeatures>(head),
                shader_integer_dot_product
            );
        let control = bit!(v13, subgroup_size_control) || bit!(size, subgroup_size_control);
        let full = bit!(v13, compute_full_subgroups) || bit!(size, compute_full_subgroups);
        let desc = bit!(
            node::<vk::PhysicalDeviceDescriptorBufferFeaturesEXT>(head),
            descriptor_buffer
        );
        let coop = bit!(
            node::<vk::PhysicalDeviceCooperativeMatrixFeaturesKHR>(head),
            cooperative_matrix
        );
        let float8 = bit!(f8, shader_float8);
        let float8_coop = bit!(f8, shader_float8_cooperative_matrix);
        eprintln!(
            "FSR4 enabled: VK_EXT_descriptor_buffer={has_desc} descriptorBuffer={desc} bufferDeviceAddress={bda} synchronization2={sync} VK_EXT_shader_float8={has_fp8} shaderFloat8={float8} shaderFloat8CooperativeMatrix={float8_coop} VK_KHR_cooperative_matrix={has_coop} cooperativeMatrix={coop} shaderFloat16={f16} shaderIntegerDotProduct={dot} subgroupSizeControl={control} computeFullSubgroups={full}"
        );
        for (name, pass) in [
            ("descriptorBuffer", desc),
            ("bufferDeviceAddress", bda),
            ("synchronization2", sync),
            ("subgroupSizeControl", control),
            ("computeFullSubgroups", full),
        ] {
            paths.shared.add(name, pass);
        }
        for (name, pass) in [
            ("shaderFloat8", float8),
            ("shaderFloat8CooperativeMatrix", float8_coop),
            ("cooperativeMatrix", coop),
            ("shaderFloat16", f16),
        ] {
            paths.fp8.add(name, pass);
        }
        paths.int8.add("shaderIntegerDotProduct", dot);
    }
}

/// All handles refer to the adapter selected by vkd3d. Only immutable limits,
/// formats and matrix shapes come from physical queries; never features.
pub(super) unsafe fn report(dev: &Device, head: &vk::PhysicalDeviceFeatures2<'_>) {
    let mut paths = Paths::default();
    unsafe {
        let (i, p) = (&dev.instance, dev.physical);
        // Extension properties describe physical support even if vkd3d disabled the feature.
        let supported = i
            .enumerate_device_extension_properties(p)
            .unwrap_or_else(|e| {
                eprintln!("FSR4 physical extension enumeration failed: {e:?}");
                Vec::new()
            });
        let advertised = |name: &CStr| {
            supported
                .iter()
                .any(|e| e.extension_name_as_c_str() == Ok(name))
        };
        let mut buf = vk::PhysicalDeviceDescriptorBufferPropertiesEXT::default();
        let mut matrix = vk::PhysicalDeviceCooperativeMatrixPropertiesKHR::default();
        let mut subgroup = vk::PhysicalDeviceSubgroupSizeControlProperties::default();
        let mut driver = vk::PhysicalDeviceDriverProperties::default();
        let mut props = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut subgroup)
            .push_next(&mut driver);
        if advertised(c"VK_EXT_descriptor_buffer") {
            props = props.push_next(&mut buf);
        }
        if advertised(c"VK_KHR_cooperative_matrix") {
            props = props.push_next(&mut matrix);
        }
        i.get_physical_device_properties2(p, &mut props);
        let props = props.properties;
        eprintln!(
            "FSR4 device={} driver={} version={:#x} queueFamily={}",
            CStr::from_ptr(props.device_name.as_ptr()).to_string_lossy(),
            CStr::from_ptr(driver.driver_name.as_ptr()).to_string_lossy(),
            props.driver_version,
            dev.queue.1
        );
        enabled(&mut paths, &dev.device_extensions, head);
        let proc = |n: &CStr| {
            i.get_device_proc_addr(dev.device.handle(), n.as_ptr())
                .is_some()
        };
        for (n, alias) in [
            (c"vkCmdWriteTimestamp2", Some(c"vkCmdWriteTimestamp2KHR")),
            (c"vkCmdPipelineBarrier2", Some(c"vkCmdPipelineBarrier2KHR")),
            (
                c"vkGetBufferDeviceAddress",
                Some(c"vkGetBufferDeviceAddressKHR"),
            ),
            (c"vkGetDescriptorEXT", None),
            (c"vkCmdBindDescriptorBuffersEXT", None),
            (c"vkCmdSetDescriptorBufferOffsetsEXT", None),
            (c"vkGetDescriptorSetLayoutSizeEXT", None),
            (c"vkGetDescriptorSetLayoutBindingOffsetEXT", None),
        ] {
            paths
                .shared
                .add(n.to_str().unwrap(), proc(n) || alias.is_some_and(proc));
        }
        let q = i.get_physical_device_queue_family_properties(p)[dev.queue.1 as usize];
        let compute = vk::ShaderStageFlags::COMPUTE;
        let wave32 = subgroup.min_subgroup_size <= 32
            && subgroup.max_subgroup_size >= 32
            && subgroup.required_subgroup_size_stages.contains(compute);
        eprintln!(
            "FSR4 queue={:?} timestampValidBits={} timestampPeriod={}ns subgroupRange={}..{} requiredSubgroupSizeStages={:?} wave32={wave32}",
            q.queue_flags,
            q.timestamp_valid_bits,
            props.limits.timestamp_period,
            subgroup.min_subgroup_size,
            subgroup.max_subgroup_size,
            subgroup.required_subgroup_size_stages
        );
        paths.shared.add(
            "compute queue",
            q.queue_flags.contains(vk::QueueFlags::COMPUTE),
        );
        paths
            .shared
            .add("queue timestamps", q.timestamp_valid_bits > 0);
        paths
            .shared
            .add("required compute subgroup size 32", wave32);
        descriptors(&mut paths.shared, &props.limits, &buf);
        let mut shapes = [false; 2];
        let mut accumulator = false;
        if advertised(c"VK_KHR_cooperative_matrix") {
            let khr = ash::khr::cooperative_matrix::Instance::new(&dev.entry, i);
            match khr.get_physical_device_cooperative_matrix_properties(p) {
                Ok(list) => {
                    for m in list {
                        accumulator |= e4_accumulator(&m);
                        let ty = |t: vk::ComponentTypeKHR| {
                            if t == E4M3 {
                                "E4M3".into()
                            } else {
                                format!("{t:?}")
                            }
                        };
                        eprintln!(
                            "FSR4 matrix {:?} {}x{}x{} {}*{}+{}->{} saturating={}",
                            m.scope,
                            m.m_size,
                            m.n_size,
                            m.k_size,
                            ty(m.a_type),
                            ty(m.b_type),
                            ty(m.c_type),
                            ty(m.result_type),
                            m.saturating_accumulation
                        );
                        for (n, t) in [vk::ComponentTypeKHR::FLOAT16, E4M3]
                            .into_iter()
                            .enumerate()
                        {
                            shapes[n] |= matches_shape(&m, t);
                        }
                    }
                }
                Err(e) => eprintln!("FSR4 matrix enumeration failed: {e:?}"),
            }
        }
        eprintln!(
            "FSR4 matrix stages={:?} subgroup 16x16x16 non-saturating FP32 accumulate/result: FP16={} E4M3={}",
            matrix.cooperative_matrix_supported_stages, shapes[0], shapes[1]
        );
        paths.fp8.add(
            "compute matrix stage",
            matrix.cooperative_matrix_supported_stages.contains(compute),
        );
        paths.fp8.add("16x16x16 FP16 matrix", shapes[0]);
        paths.fp8.add("16x16x16 E4M3 matrix", shapes[1]);
        paths.fp8.add("16x16 E4M3 accumulator", accumulator);
        use vk::Format as F;
        for (n, format) in [
            F::R16G16B16A16_SFLOAT,
            F::R32_SFLOAT,
            F::R16G16_SFLOAT,
            F::E5B9G9R9_UFLOAT_PACK32,
        ]
        .into_iter()
        .enumerate()
        {
            let flags = i
                .get_physical_device_format_properties(p, format)
                .optimal_tiling_features;
            let sampled = flags.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE);
            let storage = flags.contains(vk::FormatFeatureFlags::STORAGE_IMAGE);
            eprintln!("FSR4 optimal {format:?}: sampled={sampled} storage={storage}");
            // Report the packed output separately: even a storage-capable RGB9E5 image
            // is not a supported provider destination. Model verdict assumes RGBA16F egress.
            match n {
                0 => paths
                    .shared
                    .add("RGBA16F sampled/storage", sampled && storage),
                1 => paths.shared.add("R32F sampled", sampled),
                2 => paths.shared.add("RG16F sampled", sampled),
                _ => (),
            }
        }
    }
    eprintln!("FSR4 model preflight (RGBA16F output): {}", paths.verdict());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_blocker_prevents_both_models_but_int8_needs_no_matrix() {
        let mut paths = Paths::default();
        paths.fp8.add("matrix", true);
        paths.int8.add("dot", false);
        assert!(paths.verdict().starts_with("FP8 possible"));
        paths.fp8.add("shaderFloat8", false);
        assert!(paths.verdict().starts_with("neither"));
        paths.int8 = Checks(vec![("dot", true)]);
        assert_eq!(
            paths.verdict(),
            "INT8 possible; missing shared=[] FP8=[\"shaderFloat8\"] INT8=[]"
        );
        paths.shared.add("descriptorBuffer", false);
        assert!(
            paths
                .verdict()
                .starts_with("neither; missing shared=[\"descriptorBuffer\"]")
        );
    }

    #[test]
    fn extension_name_does_not_enable_an_absent_or_cleared_bit() {
        let extensions = [
            c"VK_EXT_descriptor_buffer".into(),
            c"VK_KHR_cooperative_matrix".into(),
        ];
        let mut desc = vk::PhysicalDeviceDescriptorBufferFeaturesEXT::default();
        let mut sync = vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
        let mut v12 = vk::PhysicalDeviceVulkan12Features::default().buffer_device_address(true);
        let head = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut sync)
            .push_next(&mut v12)
            .push_next(&mut desc);
        let mut paths = Paths::default();
        unsafe { enabled(&mut paths, &extensions, &head) };
        assert_eq!(
            paths.shared.missing(),
            [
                "descriptorBuffer",
                "subgroupSizeControl",
                "computeFullSubgroups"
            ]
        );
        assert!(paths.fp8.missing().contains(&"cooperativeMatrix"));
        assert!(!paths.fp8.missing().contains(&"VK_KHR_cooperative_matrix"));
    }

    #[test]
    fn fp8_shape_requires_exact_scope_types_and_non_saturating_accumulation() {
        let m = vk::CooperativeMatrixPropertiesKHR::default()
            .scope(vk::ScopeKHR::SUBGROUP)
            .m_size(16)
            .n_size(16)
            .k_size(16)
            .a_type(E4M3)
            .b_type(E4M3)
            .c_type(vk::ComponentTypeKHR::FLOAT32)
            .result_type(vk::ComponentTypeKHR::FLOAT32);
        assert!(matches_shape(&m, E4M3));
        assert!(!e4_accumulator(&m)); // RADV: E4M3 inputs, FP32 accumulator
        assert!(e4_accumulator(&m.c_type(E4M3)));
        assert!(!matches_shape(&m, vk::ComponentTypeKHR::FLOAT16));
        for bad in [
            m.scope(vk::ScopeKHR::WORKGROUP),
            m.saturating_accumulation(true),
            m.k_size(32),
            m.b_type(vk::ComponentTypeKHR::FLOAT16),
            m.c_type(E4M3),
            m.result_type(E4M3),
        ] {
            assert!(!matches_shape(&bad, E4M3));
        }
    }
}
