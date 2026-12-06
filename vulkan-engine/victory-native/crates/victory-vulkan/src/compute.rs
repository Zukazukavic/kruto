use super::stage_set::StageLayout;
use super::{Buffer, Device, Host, Image, Sampler, Submission};
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char},
    ptr,
    rc::Rc,
};
use victory_shader::{
    HwStage, RootType,
    emit::{HostShader, UserData},
};

#[repr(C)]
struct Translation {
    bytes: *mut u32,
    size: usize,
    unsupported: *const c_char,
    roots: [u8; 256],
    fixed_samplers: [u8; 256],
    textures: u8,
    samplers: u8,
    buffers: u8,
    uniform: u8,
    set: u8,
    writes: u8,
    wave_min: u32,
    wave_max: u32,
    wave_preferred: u32,
    local_size: [u32; 3],
}

unsafe extern "C" {
    fn victory_compile(dxil: *const u8, size: usize, words: u32, result: *mut Translation) -> i32;
}

impl Drop for Translation {
    fn drop(&mut self) {
        unsafe {
            libc::free(self.bytes.cast());
        }
    }
}

pub struct ComputeShader {
    device: std::sync::Arc<Device>,
    pub(super) spirv: Vec<u32>,
    pub(super) words: u32,
    pub(super) user_data: Vec<UserData>,
    pub(super) roots: Vec<u8>,
    pub(super) uniform_roots: Vec<u8>,
    pub(super) fixed_samplers: Vec<(u32, Sampler)>,
    pub(super) textures: bool,
    pub(super) samplers: bool,
    pub(super) buffers: bool,
    pub(super) uniform: bool,
    required_size: Option<u32>,
    pub(super) image_kind: Option<vk::ImageViewType>,
    pub(super) image_numeric: Option<crate::formats::Numeric>,
}
impl ComputeShader {
    pub fn uses_uniform_data(&self) -> bool {
        self.uniform
    }
    pub fn spirv(&self) -> &[u32] {
        &self.spirv
    }
}

pub enum Root<'a> {
    Constants(&'a [u32]),
    /// Byte offset from the bound 32-byte view heap.
    Table(u32),
    SamplerTable(u32),
    Buffer(&'a Buffer),
    Directory(&'a Buffer, u32),
}

#[derive(Default)]
pub struct Heaps<'a> {
    pub buffers: &'a [Buffer],
    pub images: &'a [Image],
    pub samplers: &'a [Sampler],
}

#[derive(Clone)]
pub struct ComputePipeline(std::sync::Arc<Pipeline>);
impl ComputePipeline {
    pub fn compiler_thread(&self) -> std::thread::ThreadId {
        self.0.compiler
    }
    pub fn application_cache_hit(&self) -> Option<bool> {
        self.0.cache_hit
    }
}
pub type ComputeJob = super::PipelineJob<ComputePipeline>;
struct Pipeline {
    compiler: std::thread::ThreadId,
    cache_hit: Option<bool>,
    device: std::sync::Arc<Device>,
    raw: vk::Pipeline,
    layout: vk::PipelineLayout,
    set: std::sync::Arc<StageLayout>,
}
impl Drop for Pipeline {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_pipeline(self.raw, None);
            self.device.raw.destroy_pipeline_layout(self.layout, None);
        }
    }
}

impl Host {
    pub fn release_retired_sets(&mut self) {
        for cached in &mut self.last_sets {
            if cached.as_ref().is_some_and(|s| !s.reusable()) {
                *cached = None;
            }
        }
    }
    pub fn descriptor_snapshots(&self) -> u64 {
        self.descriptor_sets
    }
    pub fn translate_compute(&mut self, shader: &HostShader) -> Result<ComputeShader> {
        self.compiler().translate_compute(shader)
    }
}
impl super::Compiler {
    pub fn translate_compute(&mut self, shader: &HostShader) -> Result<ComputeShader> {
        if shader.stage != HwStage::Cs {
            return Err(self.unsupported("non-compute-stage"));
        }
        self.translate_stage(shader)
    }

    pub(super) fn translate_stage(&mut self, shader: &HostShader) -> Result<ComputeShader> {
        if shader.user_data.iter().any(|u| {
            !matches!(
                u.root,
                RootType::Table
                    | RootType::Constants
                    | RootType::Other(
                        victory_shader::emit::USER_VIEW_BIAS
                            | victory_shader::emit::USER_MEMORY_BASE
                            | victory_shader::emit::USER_DISPATCH_THREADS_X
                    )
            )
        }) {
            return Err(self.unsupported("shader-user-data-kind"));
        }
        let limits = self.device.props.limits;
        if shader
            .user_data
            .iter()
            .any(|u| u.index >= limits.max_uniform_buffer_range / 4)
        {
            return Err(self.unsupported("shader-uniform-range"));
        }
        let words = shader.user_data_dwords();
        let uniform = words != 0
            && (shader.stage != HwStage::Cs || words * 4 > limits.max_push_constants_size);
        let mut out = Translation {
            bytes: ptr::null_mut(),
            size: 0,
            unsupported: ptr::null(),
            roots: [0; 256],
            fixed_samplers: [0; 256],
            textures: 0,
            samplers: 0,
            buffers: 0,
            uniform: u8::from(uniform),
            set: u8::from(shader.stage == HwStage::Ps),
            writes: 0,
            wave_min: 0,
            wave_max: 0,
            wave_preferred: 0,
            local_size: [0; 3],
        };
        let modules = self.modules.clone();
        let key = modules.as_ref().map(|m| m.key(&shader.dxil, words, &out));
        let cached = modules
            .as_ref()
            .zip(key)
            .and_then(|(m, k)| m.load(k, &mut out));
        let from_disk = cached.is_some();
        let spirv = if let Some(spirv) = cached {
            spirv
        } else {
            let code = unsafe {
                victory_compile(shader.dxil.as_ptr(), shader.dxil.len(), words, &mut out)
            };
            if !out.unsupported.is_null() {
                // All refusal strings are static literals in the linked bridge.
                let kind: &'static str = unsafe { CStr::from_ptr(out.unsupported) }.to_str()?;
                return Err(self.unsupported(kind));
            }
            if matches!(code, -2 | -3) {
                return Err(self
                    .unsupported("dxil-conversion")
                    .context(format!("dxil-spirv result {code}")));
            }
            ensure!(code == 0, "dxil-spirv failed ({code})");
            ensure!(
                !out.bytes.is_null() && out.size >= 20 && out.size.is_multiple_of(4),
                "incomplete SPIR-V"
            );
            unsafe { std::slice::from_raw_parts(out.bytes, out.size / 4) }.to_vec()
        };
        let image_numeric = self.check_shader(&spirv, shader.stage)?;
        ensure!(
            image_numeric.is_some() == (out.textures != 0),
            "sampled image reflection disagrees with binding"
        );
        validate_if_requested(&spirv)?;
        if !from_disk && let Some((m, k)) = modules.as_ref().zip(key) {
            m.save(k, &out, &spirv);
        }
        let roots = out
            .roots
            .iter()
            .enumerate()
            .filter_map(|(i, &used)| (used != 0).then_some(i as u8))
            .collect();
        if out.writes != 0
            && ((shader.stage == HwStage::Vs && !self.caps.vertex_writes)
                || (shader.stage == HwStage::Ps && !self.caps.pixel_writes))
        {
            return Err(self.unsupported("raster-storage-writes"));
        }
        let sg = self.caps.subgroups;
        let required_size = if out.wave_min != 0 && shader.stage == HwStage::Cs {
            let max = if out.wave_max == 0 {
                out.wave_min
            } else {
                out.wave_max
            };
            let selected = [out.wave_preferred, sg.size, sg.min.max(out.wave_min)]
                .into_iter()
                .find(|&n| {
                    n.is_power_of_two()
                        && n >= out.wave_min
                        && n <= max
                        && n >= sg.min
                        && n <= sg.max
                });
            let Some(n) = selected else {
                return Err(self.unsupported("required-wave-size"));
            };
            if sg.control && sg.required_stages.contains(vk::ShaderStageFlags::COMPUTE) {
                let lanes = out
                    .local_size
                    .into_iter()
                    .try_fold(1u64, |p, n| p.checked_mul(u64::from(n)))
                    .context("local size overflow")?;
                if lanes > u64::from(n) * u64::from(sg.max_compute_subgroups) {
                    return Err(self.unsupported("required-wave-workgroup-limit"));
                }
                Some(n)
            } else if sg.min == sg.max && n == sg.size {
                None
            } else {
                return Err(self.unsupported("required-wave-size"));
            }
        } else {
            None
        };
        let mut fixed_samplers = Vec::new();
        for (i, _) in out
            .fixed_samplers
            .iter()
            .enumerate()
            .filter(|(_, v)| **v != 0)
        {
            let raw = shader
                .samplers
                .get(i)
                .context("missing immediate sampler words")?;
            if raw[3] >> 30 == 3 {
                return Err(self.unsupported("immediate-custom-border"));
            }
            if [0, 3, 6]
                .into_iter()
                .any(|shift| matches!((raw[0] >> shift) & 7, 4 | 5 | 7))
            {
                return Err(self.unsupported("immediate-half-border"));
            }
            let sampler = shader
                .static_samplers
                .get(i)
                .context("shader lacks declared static sampler")?;
            let border = match sampler.border {
                0 => [0.; 4],
                1 => [0., 0., 0., 1.],
                2 => [1.; 4],
                _ => return Err(self.unsupported("static-sampler-border")),
            };
            let b = border.map(f32::to_bits);
            let desc = [
                sampler.filter,
                sampler.address[0],
                sampler.address[1],
                sampler.address[2],
                sampler.mip_lod_bias.to_bits(),
                sampler.max_anisotropy,
                sampler.comparison,
                b[0],
                b[1],
                b[2],
                b[3],
                sampler.min_lod.to_bits(),
                sampler.max_lod.to_bits(),
            ];
            fixed_samplers.push((i as u32, self.standard_sampler(&desc)?));
        }
        Ok(ComputeShader {
            device: self.device.clone(),
            spirv,
            words,
            user_data: shader.user_data.clone(),
            roots,
            fixed_samplers,
            required_size,
            uniform_roots: out
                .roots
                .iter()
                .enumerate()
                .filter_map(|(i, &v)| (v == 3).then_some(i as u8))
                .collect(),
            textures: out.textures != 0,
            samplers: out.samplers != 0,
            buffers: out.buffers != 0,
            uniform,
            image_numeric,
            image_kind: match out.textures {
                0 => None,
                1 => Some(vk::ImageViewType::TYPE_1D),
                2 => Some(vk::ImageViewType::TYPE_2D),
                4 => Some(vk::ImageViewType::TYPE_3D),
                5 => Some(vk::ImageViewType::CUBE),
                6 => Some(vk::ImageViewType::TYPE_1D_ARRAY),
                7 => Some(vk::ImageViewType::TYPE_2D_ARRAY),
                9 => Some(vk::ImageViewType::CUBE_ARRAY),
                _ => anyhow::bail!("unknown sampled dimension"),
            },
        })
    }

    // Only admit shader capabilities and execution modes enabled on this
    // device. New shader classes must declare how their features are enabled.
    fn check_shader(
        &mut self,
        words: &[u32],
        stage: HwStage,
    ) -> Result<Option<crate::formats::Numeric>> {
        use crate::formats::Numeric;
        use spirv::{Capability, ExecutionMode, Op};
        let limits = self.device.props.limits;
        let flag = match stage {
            HwStage::Cs => vk::ShaderStageFlags::COMPUTE,
            HwStage::Ps => vk::ShaderStageFlags::FRAGMENT,
            HwStage::Vs => vk::ShaderStageFlags::VERTEX,
            HwStage::Gs => vk::ShaderStageFlags::GEOMETRY,
            _ => return Err(self.unsupported("shader-stage")),
        };
        let wave = |op| {
            self.caps.subgroups.stages.contains(flag) && self.caps.subgroups.operations.contains(op)
        };
        let mut scalars = std::collections::HashMap::new();
        let mut image_numeric = None;
        let mut instructions = &words[5..];
        while let Some(&header) = instructions.first() {
            let size = (header >> 16) as usize;
            ensure!(
                size != 0 && size <= instructions.len(),
                "invalid SPIR-V instruction"
            );
            let (inst, tail) = instructions.split_at(size);
            instructions = tail;
            match Op::from_u32(header & 0xffff) {
                Some(Op::TypeFloat) if inst.len() == 3 => {
                    scalars.insert(inst[1], Numeric::Float);
                }
                Some(Op::TypeInt) if inst.len() == 4 => {
                    scalars.insert(
                        inst[1],
                        if inst[3] == 0 {
                            Numeric::Uint
                        } else {
                            Numeric::Sint
                        },
                    );
                }
                Some(Op::TypeImage) if inst.len() >= 9 && inst[7] == 1 => {
                    let ty = *scalars
                        .get(&inst[2])
                        .context("unknown sampled component type")?;
                    if image_numeric.replace(ty).is_some_and(|prior| prior != ty) {
                        return Err(self.unsupported("mixed-image-component-types"));
                    }
                }
                Some(Op::Capability) => {
                    let cap = inst.get(1).and_then(|n| Capability::from_u32(*n));
                    let enabled = match cap {
                        Some(
                            Capability::Shader
                            | Capability::Sampled1D
                            | Capability::Matrix
                            | Capability::ImageQuery
                            | Capability::DerivativeControl,
                        ) => true,
                        Some(Capability::Float64) => self.caps.f64,
                        Some(Capability::Int64) => self.caps.i64,
                        Some(Capability::Float16) => self.caps.f16,
                        Some(Capability::Int16) => self.caps.i16,
                        Some(Capability::Int8) => self.caps.i8,
                        Some(Capability::ClipDistance) => self.caps.clip_distance,
                        Some(Capability::CullDistance) => self.caps.cull_distance,
                        Some(Capability::ImageGatherExtended) => self.caps.gather_extended,
                        Some(Capability::SampleRateShading | Capability::InterpolationFunction) => {
                            self.caps.sample_rate_shading
                        }
                        Some(Capability::VulkanMemoryModelDeviceScope) => self.caps.device_scope,
                        Some(Capability::GroupNonUniform) => wave(vk::SubgroupFeatureFlags::BASIC),
                        Some(Capability::GroupNonUniformArithmetic) => {
                            wave(vk::SubgroupFeatureFlags::ARITHMETIC)
                        }
                        Some(Capability::GroupNonUniformVote) => {
                            wave(vk::SubgroupFeatureFlags::VOTE)
                        }
                        Some(Capability::GroupNonUniformBallot) => {
                            wave(vk::SubgroupFeatureFlags::BALLOT)
                        }
                        Some(Capability::GroupNonUniformShuffle) => {
                            wave(vk::SubgroupFeatureFlags::SHUFFLE)
                        }
                        Some(Capability::GroupNonUniformShuffleRelative) => {
                            wave(vk::SubgroupFeatureFlags::SHUFFLE_RELATIVE)
                        }
                        Some(Capability::GroupNonUniformClustered) => {
                            wave(vk::SubgroupFeatureFlags::CLUSTERED)
                        }
                        Some(Capability::GroupNonUniformQuad) => {
                            wave(vk::SubgroupFeatureFlags::QUAD)
                        }
                        Some(Capability::SampledCubeArray | Capability::ImageCubeArray) => {
                            self.caps.cube_arrays
                        }
                        Some(Capability::Geometry) => self.caps.geometry,
                        Some(
                            Capability::RuntimeDescriptorArray
                            | Capability::ShaderNonUniform
                            | Capability::StorageBufferArrayNonUniformIndexing
                            | Capability::StorageBufferArrayDynamicIndexing,
                        ) => self.caps.storage_array,
                        Some(
                            Capability::SampledImageArrayDynamicIndexing
                            | Capability::SampledImageArrayNonUniformIndexing,
                        ) => self.caps.sampled_array,
                        Some(Capability::VulkanMemoryModel) => self.caps.vulkan_memory_model,
                        _ => false,
                    };
                    if !enabled {
                        return Err(self
                            .unsupported("spirv-capability")
                            .context(format!("capability {cap:?}")));
                    }
                }
                Some(Op::ExecutionMode)
                    if inst.get(2) == Some(&(ExecutionMode::LocalSize as u32)) && size == 6 =>
                {
                    let dims = &inst[3..6];
                    let product = dims.iter().try_fold(1u32, |a, b| a.checked_mul(*b));
                    if dims
                        .iter()
                        .zip(limits.max_compute_work_group_size)
                        .any(|(&a, b)| a == 0 || a > b)
                        || product.is_none_or(|n| n > limits.max_compute_work_group_invocations)
                    {
                        return Err(self.unsupported("compute-local-size"));
                    }
                }
                Some(Op::ExecutionMode)
                    if stage == HwStage::Ps
                        && matches!(
                            inst.get(2).and_then(|n| ExecutionMode::from_u32(*n)),
                            Some(
                                ExecutionMode::OriginUpperLeft | ExecutionMode::EarlyFragmentTests
                            )
                        ) => {}
                Some(Op::ExecutionMode)
                    if stage == HwStage::Gs
                        && matches!(
                            inst.get(2).and_then(|v| ExecutionMode::from_u32(*v)),
                            Some(
                                ExecutionMode::Triangles
                                    | ExecutionMode::OutputTriangleStrip
                                    | ExecutionMode::Invocations
                                    | ExecutionMode::OutputVertices
                            )
                        ) => {}
                Some(Op::ExecutionMode | Op::ExecutionModeId) => {
                    return Err(self.unsupported("shader-execution-mode"));
                }
                _ => {}
            }
        }
        Ok(image_numeric)
    }
}
impl Host {
    /// # Safety
    /// The translated module must be validated for Vulkan 1.3 and compatible
    /// with the selected device, including its local workgroup limits.
    pub unsafe fn compute_pipeline(
        &mut self,
        shader: ComputeShader,
        heap_size: u32,
        sampler_count: u32,
    ) -> Result<ComputePipeline> {
        unsafe { self.compute_job(shader, heap_size, sampler_count)? }.wait()
    }
    /// # Safety
    /// The shader module must meet the same interface contract as compute_pipeline.
    pub unsafe fn compute_job(
        &mut self,
        shader: ComputeShader,
        heap_size: u32,
        sampler_count: u32,
    ) -> Result<ComputeJob> {
        let images = self
            .compiler()
            .compute_images(&shader, heap_size, sampler_count)?;
        let device = self.device.clone();
        let cache = self.cache.clone();
        let (send, recv) = std::sync::mpsc::channel();
        self.pipeline_worker()?.enqueue(move || {
            let _ = send.send(build_compute(
                device,
                cache,
                shader,
                heap_size,
                sampler_count,
                images,
            ));
        })?;
        Ok(super::PipelineJob(recv))
    }
    /// Translate and create the pipeline on the same worker. The caller can
    /// retain the job with a closed list and submit it when compilation finishes.
    pub fn prepare_compute(
        &mut self,
        shader: std::sync::Arc<HostShader>,
        views: u32,
        samplers: u32,
    ) -> Result<ComputeJob> {
        let mut compiler = self.compiler();
        let cache = self.cache.clone();
        let (send, recv) = std::sync::mpsc::channel();
        self.pipeline_worker()?.enqueue(move || {
            let result = (|| {
                let module = compiler.translate_compute(&shader)?;
                let images = compiler.compute_images(&module, views, samplers)?;
                build_compute(
                    compiler.device.clone(),
                    cache,
                    module,
                    views,
                    samplers,
                    images,
                )
            })();
            let _ = send.send(result);
        })?;
        Ok(super::PipelineJob(recv))
    }
    /// # Safety
    /// Every descriptor index the shader computes must be within the supplied
    /// heap. Callers must synchronize aliasing CPU access to imported buffers.
    pub unsafe fn dispatch(
        &mut self,
        pipeline: &ComputePipeline,
        roots: &BTreeMap<u8, Root<'_>>,
        heap: &Heaps<'_>,
        groups: [u32; 3],
    ) -> Result<Submission> {
        unsafe { self.dispatch_size(pipeline, roots, heap, DispatchSize::Groups(groups)) }
    }

    /// # Safety
    /// In addition to the binding contract of dispatch, the indirect counts
    /// must lie within the device's workgroup limits at GPU execution time.
    pub unsafe fn dispatch_size(
        &mut self,
        pipeline: &ComputePipeline,
        roots: &BTreeMap<u8, Root<'_>>,
        heap: &Heaps<'_>,
        size: DispatchSize<'_>,
    ) -> Result<Submission> {
        let groups = match size {
            DispatchSize::Groups(g) => g,
            DispatchSize::Indirect(b, off) => {
                self.owns(b)?;
                ensure!(
                    off.is_multiple_of(4)
                        && off
                            .checked_add(12)
                            .is_some_and(|end| end <= b.size() as u64),
                    "indirect dispatch range"
                );
                [0; 3]
            }
        };
        let p = &pipeline.0;
        ensure!(
            std::sync::Arc::ptr_eq(&self.device, &p.device),
            "pipeline belongs to another host"
        );
        ensure!(
            groups
                .iter()
                .zip(self.device.props.limits.max_compute_work_group_count)
                .all(|(&n, max)| n <= max),
            "group count exceeds limit"
        );
        let (lease, mut buffers, words) = self.bind_stage(&p.set, roots, heap)?;
        let set = lease.set;
        if let DispatchSize::Indirect(b, _) = size {
            buffers.push(b.clone());
        }
        let keep: Vec<Rc<dyn std::any::Any>> = vec![lease];
        unsafe {
            self.record(buffers, keep, |api, command| {
                api.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, p.raw);
                api.cmd_bind_descriptor_sets(
                    command,
                    vk::PipelineBindPoint::COMPUTE,
                    p.layout,
                    0,
                    &[set],
                    &[],
                );
                if !words.is_empty() && !p.set.shader.uniform {
                    let bytes = std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4);
                    api.cmd_push_constants(
                        command,
                        p.layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        bytes,
                    );
                }
                match size {
                    DispatchSize::Groups(g) => api.cmd_dispatch(command, g[0], g[1], g[2]),
                    DispatchSize::Indirect(b, offset) => {
                        api.cmd_dispatch_indirect(command, b.0.raw, b.offset() as u64 + offset)
                    }
                }
            })
        }
    }
}

fn build_compute(
    device: std::sync::Arc<Device>,
    cache: std::sync::Arc<super::cache::Cache>,
    shader: ComputeShader,
    heap_size: u32,
    sampler_count: u32,
    images: u32,
) -> Result<ComputePipeline> {
    let set = StageLayout::new(
        device.clone(),
        shader,
        heap_size,
        sampler_count,
        images,
        vk::ShaderStageFlags::COMPUTE,
        0,
    )?;
    let mut pipeline = Pipeline {
        compiler: std::thread::current().id(),
        device: device.clone(),
        raw: vk::Pipeline::null(),
        layout: vk::PipelineLayout::null(),
        set,
        cache_hit: None,
    };
    let api = &device.raw;
    unsafe {
        let sets = [pipeline.set.set_layout];
        let ranges = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .size(pipeline.set.shader.words * 4)];
        let layout = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&sets)
            .push_constant_ranges(
                if pipeline.set.shader.words > 0 && !pipeline.set.shader.uniform {
                    &ranges
                } else {
                    &[]
                },
            );
        pipeline.layout = api.create_pipeline_layout(&layout, None)?;
        let module = api.create_shader_module(
            &vk::ShaderModuleCreateInfo::default().code(&pipeline.set.shader.spirv),
            None,
        )?;
        let mut stage = vk::PipelineShaderStageCreateInfo::default()
            .module(module)
            .name(c"main")
            .stage(vk::ShaderStageFlags::COMPUTE);
        let mut size_info = vk::PipelineShaderStageRequiredSubgroupSizeCreateInfo::default();
        if let Some(n) = pipeline.set.shader.required_size {
            size_info.required_subgroup_size = n;
            stage = stage.push_next(&mut size_info);
        }
        let mut feedback = vk::PipelineCreationFeedback::default();
        let mut feedback_info = vk::PipelineCreationFeedbackCreateInfo::default()
            .pipeline_creation_feedback(&mut feedback);
        let info = vk::ComputePipelineCreateInfo::default()
            .push_next(&mut feedback_info)
            .stage(stage)
            .layout(pipeline.layout);
        let result = api.create_compute_pipelines(*cache.handle.lock().unwrap(), &[info], None);
        pipeline.cache_hit = feedback
            .flags
            .contains(vk::PipelineCreationFeedbackFlags::VALID)
            .then_some(
                feedback
                    .flags
                    .contains(vk::PipelineCreationFeedbackFlags::APPLICATION_PIPELINE_CACHE_HIT),
            );
        api.destroy_shader_module(module, None);
        pipeline.raw = match result {
            Ok(made) => made[0],
            Err((partial, e)) => {
                for p in partial {
                    api.destroy_pipeline(p, None);
                }
                return Err(e.into());
            }
        };
    }
    Ok(ComputePipeline(std::sync::Arc::new(pipeline)))
}

#[derive(Clone, Copy)]
pub enum DispatchSize<'a> {
    Groups([u32; 3]),
    Indirect(&'a Buffer, u64),
}

// Validation is an opt-in diagnostic. It runs on the actual translated module.
fn validate_if_requested(words: &[u32]) -> Result<()> {
    use std::{
        io::Write,
        process::{Command, Stdio},
        sync::OnceLock,
    };
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var("VICTORY_VK_VALIDATE").as_deref() == Ok("1")) {
        return Ok(());
    }
    let mut child = Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3", "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("run spirv-val")?;
    let bytes = words
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect::<Vec<_>>();
    let write = child.stdin.take().unwrap().write_all(&bytes);
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "SPIR-V validation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    write?;
    Ok(())
}

impl super::Compiler {
    fn compute_images(
        &self,
        shader: &ComputeShader,
        heap_size: u32,
        sampler_count: u32,
    ) -> Result<u32> {
        ensure!(
            std::sync::Arc::ptr_eq(&shader.device, &self.device),
            "shader was translated for a different device"
        );
        if !self.caps.storage_array {
            return Err(self.unsupported("storage-buffer-array-indexing"));
        }
        let limits = &self.device.props.limits;
        let cbvs = shader.uniform_roots.len() as u64 + u64::from(shader.uniform);
        ensure!(
            cbvs <= u64::from(
                limits
                    .max_per_stage_descriptor_uniform_buffers
                    .min(limits.max_descriptor_set_uniform_buffers)
            ),
            "uniform buffer descriptor limit"
        );
        let count = u64::from(heap_size) + (shader.roots.len() - shader.uniform_roots.len()) as u64;
        ensure!(
            heap_size != 0
                && count
                    <= u64::from(
                        limits
                            .max_per_stage_descriptor_storage_buffers
                            .min(limits.max_descriptor_set_storage_buffers)
                            .min(limits.max_per_stage_resources)
                    ),
            "storage descriptor limit"
        );
        if (shader.textures || shader.samplers) && !self.caps.sampled_array {
            return Err(self.unsupported("sampled-image-array-indexing"));
        }
        ensure!(
            (sampler_count != 0) == shader.samplers,
            "sampler heap disagrees with shader"
        );
        let all_samplers = u64::from(sampler_count) + shader.fixed_samplers.len() as u64;
        let images = if shader.textures { heap_size } else { 0 };
        ensure!(
            images
                <= limits
                    .max_per_stage_descriptor_sampled_images
                    .min(limits.max_descriptor_set_sampled_images)
                && all_samplers
                    <= u64::from(
                        limits
                            .max_per_stage_descriptor_samplers
                            .min(limits.max_descriptor_set_samplers)
                    )
                && count + u64::from(images) + all_samplers + cbvs
                    <= u64::from(limits.max_per_stage_resources),
            "image or sampler descriptor limit"
        );
        Ok(images)
    }
}

pub(crate) mod module_cache;
impl Host {
    pub fn use_module_cache(&mut self, dir: std::path::PathBuf) -> Result<()> {
        self.modules = Some(module_cache::Modules::open(dir)?);
        Ok(())
    }
    pub fn module_cache_stats(&self) -> (u64, u64) {
        self.modules.as_ref().map_or((0, 0), |m| m.stats())
    }
}
