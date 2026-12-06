//! The opt-in native compute bundle at run time (`bundle.rs` describes the files).
//!
//! `NATIV64_DXIL_CS_DIR` unset: nothing here runs, and the device is created as before.
//! Set: the bundle is read once; a compute pipeline whose stage bytes equal `input.dxbc`
//! exactly is dispatched through the bundle's SPIR-V instead of the built-in translator. Any
//! other pipeline, and every dispatch the checks below refuse, behaves as without the bundle
//! (a refused dispatch is skipped and counted, never half-bound).
//!
//! Per dispatch every row is resolved from the compute root table's live descriptor, checked
//! against the row (live DXGI format, structure stride, buffer flags; ranges, alignment,
//! device limits), and written to a descriptor set allocated for that dispatch alone. Buffer
//! views and sets live until the submission has completed (`NativeState::retire`, called after
//! the fence wait). Samplers are immutable samplers of the set layout, from `samplers.tsv`.
//! Textures are the image views `textures.rs` made resident for this submission.
//!
//! The pipeline and its layout are built once and cached (a failure too). The module's
//! capabilities must all be enabled on the device: those that depend on optional features
//! (robustBufferAccess for bounds, the Vulkan memory model, Int16, subgroup ballot) are
//! requested at device creation only when the opt-in is set, and a missing one refuses the bundle.

use super::bindless::{buffer_view, HostBuf};
use super::bundle::{Bundle, Kind, Row};
use super::compute::{view_index_at, MAX_GROUPS};
use super::device::NativeCaps;
use super::draw::Skip;
use super::replay::{global_barrier, VkBackend};
use super::sampler::{SamplerCache, Spec};
use super::{log_once, Gpu};
use crate::d3d12::descriptor::{view_at, View};
use crate::d3d12::pipeline::PipelineData;
use crate::shader::resource::SamplerDesc;
use ash::{vk, Device};
use std::sync::OnceLock;

/// The loaded bundle (None: not opted in, or refused with a logged reason).
pub(super) fn bundle() -> Option<&'static Bundle> {
    static BUNDLE: OnceLock<Option<Bundle>> = OnceLock::new();
    BUNDLE
        .get_or_init(|| {
            if !super::device::native_opt_in() {
                return None;
            }
            let dir = std::env::var_os("NATIV64_DXIL_CS_DIR")?;
            match Bundle::load(std::path::Path::new(&dir)) {
                Ok(b) => {
                    eprintln!(
                        "nativ64-gpu: native CS bundle {}: {} rows, {} samplers, {} input bytes",
                        std::path::Path::new(&dir).display(),
                        b.rows.len(),
                        b.samplers.len(),
                        b.dxbc.len()
                    );
                    Some(b)
                }
                Err(e) => {
                    eprintln!("nativ64-gpu: native CS bundle refused: {e}");
                    None
                }
            }
        })
        .as_ref()
}

/// The bundle, when `pd`'s compute stage is exactly its input.
pub(super) fn matching(pd: &PipelineData) -> Option<&'static Bundle> {
    let b = bundle()?;
    let stage = pd.stages.iter().find(|s| s.name == "compute")?;
    (stage.bytes[..] == b.dxbc[..]).then_some(b)
}

/// Capabilities the device can run, given what was enabled (see the module documentation).
pub(super) fn check_capabilities(
    caps: &[u32],
    memory_model: u32,
    n: &NativeCaps,
    subgroup_ops: vk::SubgroupFeatureFlags,
    subgroup_compute: bool,
) -> Result<(), String> {
    if !n.opted_in || !n.robust_buffer_access {
        return Err("robustBufferAccess is not enabled on the device".into());
    }
    for &c in caps {
        let ok = match c {
            // Matrix, Shader, Int64 (enabled), SampledBuffer, ImageBuffer, ImageQuery,
            // DerivativeControl, ReadWithoutFormat, WriteWithoutFormat, RuntimeDescriptorArray
            0 | 1 | 11 | 46 | 47 | 50 | 51 | 55 | 56 | 5302 => true,
            22 => n.int16,
            49 => n.extended_formats,
            5345 => n.memory_model,
            5346 => n.memory_model_device_scope,
            61 => subgroup_compute && subgroup_ops.contains(vk::SubgroupFeatureFlags::BASIC),
            64 => {
                subgroup_compute
                    && subgroup_ops.contains(vk::SubgroupFeatureFlags::BASIC)
                    && subgroup_ops.contains(vk::SubgroupFeatureFlags::BALLOT)
            }
            _ => false,
        };
        if !ok {
            return Err(format!("capability {c} is not enabled on the device"));
        }
    }
    if memory_model == 3 && !caps.contains(&5345) {
        return Err("Vulkan memory model without its capability".into());
    }
    Ok(())
}

fn uint_format(dxgi: u32) -> Result<(vk::Format, u64), String> {
    super::format::uint_view(dxgi)
        .map(|(f, n)| (f, u64::from(n)))
        .ok_or_else(|| format!("DXGI {dxgi} is not an unsigned integer format"))
}

/// What a buffer row comes to: the title address and byte size of the exact range, and the
/// view format (`UNDEFINED` for a constant buffer). Pure: the live descriptor in, a reason out.
pub(super) fn check_buffer(row: &Row, view: &View) -> Result<(u64, u64, vk::Format), String> {
    if row.kind == Kind::Cbv {
        return match view {
            View::Constant(a, s) if *s > 0 && a % 16 == 0 => {
                Ok((*a, u64::from(*s), vk::Format::UNDEFINED))
            }
            View::Constant(..) => Err("a constant buffer view that is empty or not 16-byte aligned".into()),
            _ => Err("not a constant buffer view".into()),
        };
    }
    let srv = matches!(row.kind, Kind::RawSrv | Kind::UintSrv);
    let (w, stride): ([u32; 10], u32) = match (srv, view) {
        (true, View::Shader(_, Some(d))) => (*d, d[7]),
        (true, View::Placed(false, _, vd)) => {
            let mut w = [0; 10];
            w.copy_from_slice(&vd[..10]);
            (w, w[7])
        }
        (false, View::Unordered(_, counter, Some(d))) => {
            if *counter != 0 || d[6] != 0 || d[7] != 0 {
                return Err("an unordered access view with a counter".into());
            }
            (*d, d[5])
        }
        _ => {
            return Err(
                "not an ordinary buffer view of that kind with a description (placed UAVs refused)"
                    .into(),
            )
        }
    };
    if w[1] != 1 {
        return Err(format!("view dimension {} is not a buffer", w[1]));
    }
    if w[0] != row.format {
        return Err(format!("live format {} differs from the bundle's {}", w[0], row.format));
    }
    if row.kind == Kind::UintSrv && w[2] & 7 != 0 {
        return Err(format!("typed X fetch needs source R, live component mapping {:#x}", w[2]));
    }
    if stride != row.stride {
        return Err(format!("live structure stride {stride} differs from the bundle's {}", row.stride));
    }
    if w[8] != row.flags {
        return Err(format!("live buffer flags {} differ from the bundle's {}", w[8], row.flags));
    }
    let Some((_, addr, size, _)) = buffer_view(view) else {
        return Err("the descriptor's range does not fit its resource".into());
    };
    let (format, elem) = if row.kind.is_buffer_view() && matches!(row.kind, Kind::RawSrv | Kind::RawUav) {
        (vk::Format::R32_UINT, 4)
    } else {
        if w[8] & 1 != 0 {
            return Err("a raw-flag buffer where a typed uint buffer is expected".into());
        }
        uint_format(row.format)?
    };
    if size == 0 || size % elem != 0 || addr % elem != 0 {
        return Err(format!(
            "{size} bytes at {addr:#x} are not a whole, aligned number of {elem}-byte texels"
        ));
    }
    Ok((addr, size, format))
}

/// The limits the checks use.
#[derive(Clone, Copy)]
struct Limits {
    max_ubo_range: u64,
    ubo_align: u64,
    texel_align: u64,
    max_texel_elements: u64,
}

/// Pending device-side copy: record only after all bindings were accepted.
struct CbvCopy<'g> {
    src: vk::Buffer,
    region: vk::BufferCopy,
    dst: HostBuf<'g>,
}

impl CbvCopy<'_> {
    fn record(&self, d: &Device, cb: vk::CommandBuffer) {
        // SAFETY: source and destination are distinct, in range, and live until the fence.
        unsafe { d.cmd_copy_buffer(cb, self.src, self.dst.buffer, &[self.region]) };
    }
}

fn prepare_cbv<'g>(gpu: &'g Gpu, src: vk::Buffer, offset: u64, size: u64, align: u64)
    -> Result<(vk::DescriptorBufferInfo, Option<CbvCopy<'g>>), String>
{
    if offset % align != 0 {
        if offset % 4 != 0 || size == 0 || size % 4 != 0 {
            return Err(format!("cannot word-copy {size} CBV bytes at {offset}"));
        }
        let dst = HostBuf::with_usage(gpu, usize::try_from(size).map_err(|_| "CBV size overflow")?,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::UNIFORM_BUFFER)
            .map_err(|e| format!("allocating aligned constant buffer: {e}"))?;
        let info = vk::DescriptorBufferInfo { buffer: dst.buffer, offset: 0, range: size };
        let region = vk::BufferCopy { src_offset: offset, dst_offset: 0, size };
        return Ok((info, Some(CbvCopy { src, region, dst })));
    }
    Ok((vk::DescriptorBufferInfo { buffer: src, offset, range: size }, None))
}

struct Pipe {
    pipeline: vk::Pipeline,
    layout: vk::PipelineLayout,
    set_layout: vk::DescriptorSetLayout,
    sizes: Vec<vk::DescriptorPoolSize>,
    limits: Limits,
}

/// Sets per pool.
const POOL_SETS: u32 = 32;

pub(super) struct NativeState<'g> {
    gpu: &'g Gpu,
    pipe: Option<Result<Pipe, String>>,
    /// Descriptor pools and the sets allocated from each since the last `retire`.
    pools: Vec<(vk::DescriptorPool, u32)>,
    /// Texel buffer views of the submission in progress.
    views: Vec<vk::BufferView>,
    cbv_copies: Vec<CbvCopy<'g>>,
}

fn descriptor_type(k: Kind) -> vk::DescriptorType {
    match k {
        Kind::Cbv => vk::DescriptorType::UNIFORM_BUFFER,
        Kind::RawSrv | Kind::UintSrv => vk::DescriptorType::UNIFORM_TEXEL_BUFFER,
        Kind::RawUav | Kind::UintUav => vk::DescriptorType::STORAGE_TEXEL_BUFFER,
        Kind::TexFloat | Kind::TexUint => vk::DescriptorType::SAMPLED_IMAGE,
        Kind::Sampler => vk::DescriptorType::SAMPLER,
    }
}

/// An immutable sampler from four S# words; sampler features this code does not model are
/// refused rather than approximated.
fn sampler_spec(words: [u32; 4]) -> Result<Spec, String> {
    let d = SamplerDesc::from_words(words);
    if d.reduction != 0 {
        return Err(format!("sampler {words:x?}: reduction filter {}", d.reduction));
    }
    if d.compare != 0 {
        return Err(format!("sampler {words:x?}: depth compare {}", d.compare));
    }
    if d.border == 3 {
        return Err(format!("sampler {words:x?}: a border colour from the hardware table"));
    }
    Ok(Spec::from_static(&d))
}

impl<'g> NativeState<'g> {
    pub(super) fn new(gpu: &'g Gpu) -> Self {
        NativeState {
            gpu,
            pipe: None,
            pools: Vec::new(),
            views: Vec::new(),
            cbv_copies: Vec::new(),
        }
    }

    fn limits(&self) -> Limits {
        // SAFETY: a query on our physical device.
        let l = unsafe { self.gpu.instance.get_physical_device_properties(self.gpu.phys) }.limits;
        Limits {
            max_ubo_range: u64::from(l.max_uniform_buffer_range),
            ubo_align: l.min_uniform_buffer_offset_alignment.max(1),
            texel_align: l.min_texel_buffer_offset_alignment.max(1),
            max_texel_elements: u64::from(l.max_texel_buffer_elements),
        }
    }

    fn build(&mut self, b: &Bundle, samplers: &mut SamplerCache<'_>) -> Result<Pipe, String> {
        let gpu = self.gpu;
        let d = &gpu.device;
        // SAFETY: queries on our physical device.
        let (ops, stages) = unsafe {
            let mut p11 = vk::PhysicalDeviceVulkan11Properties::default();
            let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut p11);
            gpu.instance.get_physical_device_properties2(gpu.phys, &mut p2);
            (p11.subgroup_supported_operations, p11.subgroup_supported_stages)
        };
        check_capabilities(
            &b.module.capabilities,
            b.module.memory_model,
            &gpu.caps.native,
            ops,
            stages.contains(vk::ShaderStageFlags::COMPUTE),
        )?;
        // immutable samplers, per binding in element order
        let mut immutable: Vec<(u32, Vec<vk::Sampler>)> = Vec::new();
        for bind in b.bindings.iter().filter(|x| x.kind == Kind::Sampler) {
            let mut v = vec![vk::Sampler::null(); bind.count as usize];
            for r in b.rows.iter().filter(|r| r.binding == bind.binding) {
                let spec = sampler_spec(b.samplers[r.offset as usize])?;
                v[r.element as usize] = samplers
                    .get(spec)
                    .ok_or_else(|| format!("the device refused sampler {}", r.offset))?;
            }
            immutable.push((bind.binding, v));
        }
        let layout_bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = b
            .bindings
            .iter()
            .map(|x| {
                let lb = vk::DescriptorSetLayoutBinding::default()
                    .binding(x.binding)
                    .descriptor_type(descriptor_type(x.kind))
                    .descriptor_count(x.count)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE);
                match immutable.iter().find(|(n, _)| *n == x.binding) {
                    Some((_, s)) => lb.immutable_samplers(s),
                    None => lb,
                }
            })
            .collect();
        let mut sizes: Vec<vk::DescriptorPoolSize> = Vec::new();
        for x in &b.bindings {
            let ty = descriptor_type(x.kind);
            match sizes.iter_mut().find(|s| s.ty == ty) {
                Some(s) => s.descriptor_count += x.count * POOL_SETS,
                None => sizes.push(
                    vk::DescriptorPoolSize::default()
                        .ty(ty)
                        .descriptor_count(x.count * POOL_SETS),
                ),
            }
        }
        // SAFETY: each object is destroyed on the error paths below or kept in the `Pipe`.
        unsafe {
            let set_layout = d
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&layout_bindings),
                    None,
                )
                .map_err(|e| format!("vkCreateDescriptorSetLayout: {e}"))?;
            let layouts = [set_layout];
            let layout = match d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts),
                None,
            ) {
                Ok(l) => l,
                Err(e) => {
                    d.destroy_descriptor_set_layout(set_layout, None);
                    return Err(format!("vkCreatePipelineLayout: {e}"));
                }
            };
            let module = match d.create_shader_module(
                &vk::ShaderModuleCreateInfo::default().code(&b.words),
                None,
            ) {
                Ok(m) => m,
                Err(e) => {
                    d.destroy_pipeline_layout(layout, None);
                    d.destroy_descriptor_set_layout(set_layout, None);
                    return Err(format!("vkCreateShaderModule: {e}"));
                }
            };
            let name = std::ffi::CString::new(b.module.entry_name.clone())
                .map_err(|_| "entry point name".to_string());
            let result = name.and_then(|name| {
                let stage = vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::COMPUTE)
                    .module(module)
                    .name(&name);
                d.create_compute_pipelines(
                    vk::PipelineCache::null(),
                    &[vk::ComputePipelineCreateInfo::default()
                        .stage(stage)
                        .layout(layout)],
                    None,
                )
                .map_err(|(_, e)| format!("vkCreateComputePipelines: {e}"))
            });
            d.destroy_shader_module(module, None);
            match result {
                Ok(p) => Ok(Pipe {
                    pipeline: p[0],
                    layout,
                    set_layout,
                    sizes,
                    limits: self.limits(),
                }),
                Err(e) => {
                    d.destroy_pipeline_layout(layout, None);
                    d.destroy_descriptor_set_layout(set_layout, None);
                    Err(e)
                }
            }
        }
    }

    fn alloc_set(&mut self, d: &Device) -> Result<vk::DescriptorSet, String> {
        let Some(Ok(pipe)) = &self.pipe else {
            return Err("no pipeline".into());
        };
        let layouts = [pipe.set_layout];
        for (pool, used) in &mut self.pools {
            if *used < POOL_SETS {
                // SAFETY: the pool is ours and idle; sets are freed by resetting it.
                let r = unsafe {
                    d.allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(*pool)
                            .set_layouts(&layouts),
                    )
                };
                if let Ok(s) = r {
                    *used += 1;
                    return Ok(s[0]);
                }
            }
        }
        // SAFETY: a new pool, destroyed in `Drop`.
        let pool = unsafe {
            d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(POOL_SETS)
                    .pool_sizes(&pipe.sizes),
                None,
            )
        }
        .map_err(|e| format!("vkCreateDescriptorPool: {e}"))?;
        self.pools.push((pool, 0));
        let last = self.pools.last_mut().unwrap();
        // SAFETY: as above.
        let s = unsafe {
            d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&layouts),
            )
        }
        .map_err(|e| format!("vkAllocateDescriptorSets: {e}"))?;
        last.1 += 1;
        Ok(s[0])
    }

    /// After the submission completed: the sets and the texel buffer views go.
    pub(super) fn retire(&mut self) {
        self.cbv_copies.clear();
        let d = &self.gpu.device;
        // SAFETY: the queue is idle (the submission was waited for); both are ours.
        unsafe {
            for v in self.views.drain(..) {
                d.destroy_buffer_view(v, None);
            }
            for (pool, used) in &mut self.pools {
                if *used > 0 {
                    let _ = d.reset_descriptor_pool(*pool, vk::DescriptorPoolResetFlags::empty());
                    *used = 0;
                }
            }
        }
    }
}

impl Drop for NativeState<'_> {
    fn drop(&mut self) {
        self.retire();
        let d = &self.gpu.device;
        // SAFETY: the queue is idle when the backend drops.
        unsafe {
            for (pool, _) in self.pools.drain(..) {
                d.destroy_descriptor_pool(pool, None);
            }
            if let Some(Ok(p)) = self.pipe.take() {
                d.destroy_pipeline(p.pipeline, None);
                d.destroy_pipeline_layout(p.layout, None);
                d.destroy_descriptor_set_layout(p.set_layout, None);
            }
        }
    }
}

/// One resolved row: the live descriptor behind it.
struct Resolved {
    row: Row,
    index: usize,
    view: View,
}

enum Info {
    Buffer(vk::DescriptorBufferInfo),
    Texel(vk::BufferView),
    Image(vk::DescriptorImageInfo),
}

impl VkBackend<'_> {
    /// Records the dispatch of a pipeline that matched `b`.
    pub(super) fn native_dispatch(
        &mut self,
        d: &Device,
        cb: vk::CommandBuffer,
        groups: [u32; 3],
        serial: u64,
        b: &'static Bundle,
    ) -> Result<(), Skip> {
        if groups.iter().any(|&g| g > MAX_GROUPS) {
            return Err(Skip::State(format!("native CS: group counts {groups:?} above {MAX_GROUPS}")));
        }
        if self.native.pipe.is_none() {
            let built = self.native.build(b, &mut self.draw.samplers);
            if let Err(e) = &built {
                log_once(format!("native CS bundle pipeline refused: {e}"));
            }
            self.native.pipe = Some(built);
        }
        let (pipeline, layout, limits) = match self.native.pipe.as_ref() {
            Some(Ok(p)) => (p.pipeline, p.layout, p.limits),
            Some(Err(e)) => return Err(Skip::Pipeline(format!("native CS bundle: {e}"))),
            None => unreachable!(),
        };
        let fail = |row: &Row, why: String| {
            Skip::State(format!(
                "native CS {serial} binding {}[{}] ({:?} slot {} +{}): {why}",
                row.binding, row.element, row.kind, row.slot, row.offset
            ))
        };
        // 1. the live descriptors
        let mut resolved = Vec::new();
        for row in b.rows.iter().filter(|r| r.kind != Kind::Sampler) {
            let Some(table) = self.draw.list.croot.tables.get(&row.slot) else {
                return Err(fail(row, "the root table is unset".into()));
            };
            let Some(addr) = table.checked_add(u64::from(row.offset)) else {
                return Err(fail(row, "address overflow".into()));
            };
            let Some(index) = view_index_at(addr) else {
                return Err(fail(row, "no readable view descriptor".into()));
            };
            let Some(view) = view_at(index) else {
                return Err(fail(row, format!("view {index} is not registered")));
            };
            resolved.push(Resolved { row: *row, index, view });
        }
        // 2. checks and device objects
        let mut copies = Vec::new();
        let mut infos: Vec<(Row, Info)> = Vec::new();
        for r in &resolved {
            let row = &r.row;
            let info = if row.kind.is_buffer_view() || row.kind == Kind::Cbv {
                let (addr, size, format) = check_buffer(row, &r.view).map_err(|e| fail(row, e))?;
                let m = self.draw.mem.translate(addr, size).ok_or_else(|| {
                    Skip::Memory(format!(
                        "native CS {serial} binding {}[{}]: {size} bytes at {addr:#x} are not GPU memory",
                        row.binding, row.element
                    ))
                })?;
                if row.kind == Kind::Cbv {
                    if size > limits.max_ubo_range {
                        return Err(fail(row, format!("{size} bytes exceed maxUniformBufferRange")));
                    }
                    let (info, copy) = prepare_cbv(self.gpu, m.buffer, m.offset, size, limits.ubo_align)
                        .map_err(|e| fail(row, e))?;
                    copies.extend(copy);
                    Info::Buffer(info)
                } else {
                    let elem = super::format::uint_view(row.format).map_or(4, |(_, n)| u64::from(n));
                    if size / elem > limits.max_texel_elements {
                        return Err(fail(row, "more texels than maxTexelBufferElements".into()));
                    }
                    if m.offset % limits.texel_align != 0 {
                        return Err(fail(
                            row,
                            format!("offset {} is not {}-aligned (minTexelBufferOffsetAlignment)", m.offset, limits.texel_align),
                        ));
                    }
                    let uav = matches!(row.kind, Kind::RawUav | Kind::UintUav);
                    // SAFETY: a query on our physical device.
                    let props = unsafe {
                        self.gpu
                            .instance
                            .get_physical_device_format_properties(self.gpu.phys, format)
                    };
                    let need = if uav {
                        vk::FormatFeatureFlags::STORAGE_TEXEL_BUFFER
                    } else {
                        vk::FormatFeatureFlags::UNIFORM_TEXEL_BUFFER
                    };
                    if !props.buffer_features.contains(need) {
                        return Err(fail(row, format!("{format:?} lacks texel buffer support ({need:?})")));
                    }
                    // SAFETY: the buffer is a live import; the view is destroyed by `retire`.
                    let view = unsafe {
                        self.gpu.device.create_buffer_view(
                            &vk::BufferViewCreateInfo::default()
                                .buffer(m.buffer)
                                .format(format)
                                .offset(m.offset)
                                .range(size),
                            None,
                        )
                    }
                    .map_err(|e| fail(row, format!("vkCreateBufferView: {e}")))?;
                    self.native.views.push(view);
                    Info::Texel(view)
                }
            } else {
                let uint = row.kind == Kind::TexUint;
                let view = if uint && matches!(row.format, 22 | 47) {
                    self.native_image_view_used(r.index, row.format, uint,
                        b.module.consumed_channels(row.binding, row.element))
                } else {
                    self.native_image_view(r.index, row.format, uint)
                }.map_err(|e| fail(row, e))?;
                Info::Image(vk::DescriptorImageInfo {
                    sampler: vk::Sampler::null(),
                    image_view: view,
                    image_layout: vk::ImageLayout::GENERAL,
                })
            };
            infos.push((*row, info));
        }
        if groups.contains(&0) {
            return Ok(());
        }
        // 3. one set for this dispatch, never written again
        let set = self
            .native
            .alloc_set(d)
            .map_err(|e| Skip::State(format!("native CS {serial}: {e}")))?;
        let buffers: Vec<[vk::DescriptorBufferInfo; 1]> = infos
            .iter()
            .filter_map(|(_, i)| if let Info::Buffer(b) = i { Some([*b]) } else { None })
            .collect();
        let images: Vec<[vk::DescriptorImageInfo; 1]> = infos
            .iter()
            .filter_map(|(_, i)| if let Info::Image(b) = i { Some([*b]) } else { None })
            .collect();
        let texels: Vec<[vk::BufferView; 1]> = infos
            .iter()
            .filter_map(|(_, i)| if let Info::Texel(b) = i { Some([*b]) } else { None })
            .collect();
        let (mut bi, mut ii, mut ti) = (0, 0, 0);
        let writes: Vec<vk::WriteDescriptorSet<'_>> = infos
            .iter()
            .map(|(row, i)| {
                let w = vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(row.binding)
                    .dst_array_element(row.element)
                    .descriptor_type(descriptor_type(row.kind));
                match i {
                    Info::Buffer(_) => {
                        bi += 1;
                        w.buffer_info(&buffers[bi - 1])
                    }
                    Info::Image(_) => {
                        ii += 1;
                        w.image_info(&images[ii - 1])
                    }
                    Info::Texel(_) => {
                        ti += 1;
                        w.texel_buffer_view(&texels[ti - 1])
                    }
                }
            })
            .collect();
        if !copies.is_empty() {
            global_barrier(d, cb);
            for copy in &copies { copy.record(d, cb); }
            global_barrier(d, cb);
            self.native.cbv_copies.extend(copies);
        }
        let bind = vk::PipelineBindPoint::COMPUTE;
        // SAFETY: `cb` is recording outside a rendering instance; the set, views, images and
        // imports stay alive until the submission completes (`retire`, the next `sync`).
        unsafe {
            d.update_descriptor_sets(&writes, &[]);
            d.cmd_bind_pipeline(cb, bind, pipeline);
            d.cmd_bind_descriptor_sets(cb, bind, layout, 0, &[set], &[]);
            d.cmd_dispatch(cb, groups[0], groups[1], groups[2]);
        }
        global_barrier(d, cb);
        self.note_recorded_pipeline(cb, "native compute", serial);
        self.stats.native_dispatched += 1;
        log_once(format!("native CS bundle dispatch of pipeline {serial}, groups {groups:?}"));
        if std::env::var("NATIV64_TRACE_DISPATCH").ok().and_then(|v| v.parse::<u64>().ok()) == Some(serial) {
            log_once(format!("recorded native dispatch {serial} groups {groups:?}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: Kind, format: u32, stride: u32, flags: u32) -> Row {
        Row { binding: 0, element: 0, kind, slot: 0, offset: 0, format, stride, flags }
    }

    /// A placed buffer SRV of `count` 4-byte words at `address`: resource description width
    /// words 4 and 5, view words 0..10 (format, dimension, mapping, 0, first (2), count,
    /// stride, flags) then the address in 10 and 11.
    fn placed(address: u64, format: u32, count: u32, stride: u32, flags: u32) -> View {
        let mut rd = [0u32; 14];
        rd[0] = 1;
        rd[4] = 1 << 16;
        let mut vd = [0u32; 16];
        vd[0] = format;
        vd[1] = 1;
        vd[6] = count;
        vd[7] = stride;
        vd[8] = flags;
        vd[10] = address as u32;
        vd[11] = (address >> 32) as u32;
        View::Placed(false, rd, vd)
    }

    #[test]
    fn misaligned_title_cbv_copies_only_live_gpu_bytes() {
        let Some(gpu) = super::super::tests::gpu_or_skip() else { return };
        let offset = 1_571_504;
        let size = 544;
        let src = HostBuf::with_usage(&gpu, (offset + size + 16) as usize,
            vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST).unwrap();
        let (info, copy) = prepare_cbv(&gpu, src.buffer, offset, size, 64).unwrap();
        let copy = copy.expect("the unaligned guest offset needs its own aligned binding");
        assert_eq!((info.buffer, info.offset, info.range), (copy.dst.buffer, 0, size));
        gpu.submit_once(|d, cb| {
            // Guest data produced by an earlier GPU command, not available at record time.
            unsafe { d.cmd_fill_buffer(cb, src.buffer, offset, size, 0x0123_abcd); }
            global_barrier(d, cb);
            copy.record(d, cb);
            global_barrier(d, cb);
        }).unwrap();
        assert_eq!(copy.dst.read(0, size as usize), 0x0123_abcdu32.to_ne_bytes().repeat(size as usize / 4));
        let (aligned, none) = prepare_cbv(&gpu, src.buffer, 64, size, 64).unwrap();
        assert_eq!((aligned.buffer, aligned.offset, aligned.range), (src.buffer, 64, size));
        assert!(none.is_none());
    }

    #[test]
    fn constant_buffers_need_a_size_and_alignment() {
        let r = row(Kind::Cbv, 0, 0, 0);
        assert_eq!(check_buffer(&r, &View::Constant(0x1000, 128)).unwrap().1, 128);
        assert!(check_buffer(&r, &View::Constant(0x1004, 128)).is_err());
        assert!(check_buffer(&r, &View::Constant(0x1000, 0)).is_err());
        assert!(check_buffer(&r, &placed(0x1000, 0, 4, 0, 0)).is_err());
    }

    #[test]
    fn raw_buffers_are_checked_against_live_format_stride_and_flags() {
        let r = row(Kind::RawSrv, 39, 0, 1);
        let (a, s, f) = check_buffer(&r, &placed(0x4000, 39, 16, 0, 1)).unwrap();
        assert_eq!((a, s, f), (0x4000, 64, vk::Format::R32_UINT));
        // each of format, stride and flags changed
        assert!(check_buffer(&r, &placed(0x4000, 42, 16, 0, 1)).is_err());
        assert!(check_buffer(&r, &placed(0x4000, 39, 16, 8, 1)).is_err());
        assert!(check_buffer(&r, &placed(0x4000, 39, 16, 0, 0)).is_err());
        // a range beyond the resource, an unaligned base, a view that is not a buffer
        assert!(check_buffer(&r, &placed(0x4000, 39, 1 << 20, 0, 1)).is_err());
        assert!(check_buffer(&r, &placed(0x4002, 39, 16, 0, 1)).is_err());
        // a structured view over words
        let s = row(Kind::RawSrv, 0, 2044, 0);
        assert_eq!(check_buffer(&s, &placed(0x4000, 0, 2, 2044, 0)).unwrap().1, 4088);
        // a structured view whose size is not whole words
        let odd = row(Kind::RawSrv, 0, 6, 0);
        assert!(check_buffer(&odd, &placed(0x4000, 0, 1, 6, 0)).is_err());
        // an SRV row against a UAV kind, and a placed UAV
        assert!(check_buffer(&row(Kind::RawUav, 39, 0, 1), &placed(0x4000, 39, 16, 0, 1)).is_err());
    }

    #[test]
    fn typed_uint_buffers_need_a_uint_format() {
        let r = row(Kind::UintSrv, 42, 0, 0);
        let (_, s, f) = check_buffer(&r, &placed(0x4000, 42, 8, 0, 0)).unwrap();
        assert_eq!((s, f), (32, vk::Format::R32_UINT));
        let mut remapped = placed(0x4000, 42, 8, 0, 0);
        if let View::Placed(_, _, ref mut words) = remapped { words[2] = 0x1689; }
        assert!(check_buffer(&r, &remapped).unwrap_err().contains("0x1689"));
        // a float format, and a raw-flag view
        assert!(check_buffer(&row(Kind::UintSrv, 41, 0, 0), &placed(0x4000, 41, 8, 0, 0)).is_err());
        assert!(check_buffer(&r, &placed(0x4000, 42, 8, 0, 1)).is_err());
    }

    #[test]
    fn capabilities_follow_what_the_device_enabled() {
        let on = NativeCaps {
            opted_in: true,
            robust_buffer_access: true,
            memory_model: true,
            ..Default::default()
        };
        let ops = vk::SubgroupFeatureFlags::BASIC | vk::SubgroupFeatureFlags::BALLOT;
        let caps = [1, 11, 46, 47, 56, 64, 5302, 5345];
        assert!(check_capabilities(&caps, 3, &on, ops, true).is_ok());
        // no ballot, no compute subgroups, no memory model, no robustness, an unknown one
        assert!(check_capabilities(&caps, 3, &on, vk::SubgroupFeatureFlags::BASIC, true).is_err());
        assert!(check_capabilities(&caps, 3, &on, ops, false).is_err());
        let no_mm = NativeCaps { memory_model: false, ..on };
        assert!(check_capabilities(&caps, 3, &no_mm, ops, true).is_err());
        let no_robust = NativeCaps { robust_buffer_access: false, ..on };
        assert!(check_capabilities(&caps, 3, &no_robust, ops, true).is_err());
        assert!(check_capabilities(&[1, 5301], 1, &on, ops, true).is_err());
        assert!(check_capabilities(&[1], 3, &on, ops, true).is_err());
    }

    #[test]
    fn unmodelled_sampler_features_are_refused() {
        // trilinear 4x anisotropic wrap (the console-compiled words of shader.rs's test)
        assert!(sampler_spec([0x400, 0x00c0_0000, 0x18f0_0000, 0]).is_ok());
        assert!(sampler_spec([0x2000_0000, 0, 0, 0]).is_err());
        assert!(sampler_spec([0x1000, 0, 0, 0]).is_err());
        assert!(sampler_spec([0, 0, 0, 0xc000_0000]).is_err());
    }
}
