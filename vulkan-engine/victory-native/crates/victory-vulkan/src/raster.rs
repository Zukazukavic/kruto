//! Single-target triangle pipelines. Expensive driver compilation runs on
//! one worker. Pending jobs keep the device and the driver cache alive.
use super::{
    Blend, Buffer, Device, GraphicsDesc, Host, Image, Submission, VertexElement, cache::Cache,
    raster_state::Baked,
};
use crate::{ComputeShader, Heaps, Root, stage_set::StageLayout};
use anyhow::{Result, ensure};
use ash::vk;
use std::collections::BTreeMap;
use std::{
    rc::Rc,
    sync::{Arc, mpsc},
    thread,
};
use victory_shader::{HwStage, emit::HostShader};

/// Decoded fields of the supported console PSO. One per-vertex float4 in
/// input slot zero, one render target, solid fill, no depth or stencil.
#[derive(Clone, Copy)]
pub struct RasterRecipe {
    pub target_dxgi: u32,
    pub vertex_dxgi: u32,
    pub stride: u32,
    pub attribute_offset: u32,
    pub write_mask: u8,
    pub cull_mode: u32,
    pub front_ccw: bool,
    pub src_alpha_blend: bool,
    pub depth: bool,
    pub stencil: bool,
    pub samples: u32,
    pub topology_type: u32,
}

pub(super) struct Worker {
    jobs: Option<mpsc::Sender<Box<dyn FnOnce() + Send>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub(super) fn new() -> Result<Self> {
        let (send, recv) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let thread = thread::Builder::new()
            .name("victory-vk-pipelines".into())
            .spawn(move || {
                for job in recv {
                    let _in_driver = crate::exit::in_driver();
                    job();
                }
            })?;
        Ok(Self {
            jobs: Some(send),
            thread: Some(thread),
        })
    }
}
impl Worker {
    pub(super) fn enqueue(&self, job: impl FnOnce() + Send + 'static) -> Result<()> {
        self.jobs
            .as_ref()
            .unwrap()
            .send(Box::new(job))
            .map_err(|_| anyhow::anyhow!("pipeline worker stopped"))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

pub struct RasterShaders {
    device: Arc<Device>,
    vertex: ComputeShader,
    pixel: ComputeShader,
    counts: [[u32; 2]; 2],
    geometry: Option<Vec<u32>>,
}
impl RasterShaders {
    /// Number of compacted view and sampler slots for each stage, in VS/PS order.
    pub fn set_heap_counts(&mut self, counts: [[u32; 2]; 2]) {
        self.counts = counts;
    }

    pub fn vertex(&self) -> &[u32] {
        &self.vertex.spirv
    }
    pub fn pixel(&self) -> &[u32] {
        &self.pixel.spirv
    }
}

pub type RasterJob = super::PipelineJob<RasterPipeline>;
struct Pipeline {
    device: Arc<Device>,
    state: Baked,
    sets: [Arc<StageLayout>; 2],
    legacy_stride: u32,
    raw: vk::Pipeline,
    layout: vk::PipelineLayout,
}
#[derive(Clone)]
pub struct RasterPipeline(Arc<Pipeline>);

impl Drop for Pipeline {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_pipeline(self.raw, None);
            self.device.raw.destroy_pipeline_layout(self.layout, None);
        }
    }
}

impl Pipeline {
    fn build(
        device: Arc<Device>,
        cache: &Cache,
        state: Baked,
        legacy_stride: u32,
        shaders: RasterShaders,
    ) -> Result<RasterPipeline> {
        let api = &device.raw;
        let [[v, s], [pv, ps]] = shaders.counts;
        let images = if shaders.vertex.textures { v } else { 0 };
        let vertex = StageLayout::new(
            device.clone(),
            shaders.vertex,
            v,
            s,
            images,
            vk::ShaderStageFlags::VERTEX,
            1,
        )?;
        let images = if shaders.pixel.textures { pv } else { 0 };
        let pixel = StageLayout::new(
            device.clone(),
            shaders.pixel,
            pv,
            ps,
            images,
            vk::ShaderStageFlags::FRAGMENT,
            2,
        )?;
        let geometry = shaders.geometry.as_deref();
        let mut made = Self {
            device: device.clone(),
            state,
            legacy_stride,
            sets: [vertex, pixel],
            raw: vk::Pipeline::null(),
            layout: vk::PipelineLayout::null(),
        };
        let state = &made.state;
        let recipe = &state.desc;
        unsafe {
            made.layout = api.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[made.sets[0].set_layout, made.sets[1].set_layout]),
                None,
            )?;
            let vs = api.create_shader_module(
                &vk::ShaderModuleCreateInfo::default().code(&made.sets[0].shader.spirv),
                None,
            )?;
            let ps = match api.create_shader_module(
                &vk::ShaderModuleCreateInfo::default().code(&made.sets[1].shader.spirv),
                None,
            ) {
                Ok(ps) => ps,
                Err(e) => {
                    api.destroy_shader_module(vs, None);
                    return Err(e.into());
                }
            };
            let stage = |flag, module| {
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(flag)
                    .module(module)
                    .name(c"main")
            };
            let mut stages = vec![
                stage(vk::ShaderStageFlags::VERTEX, vs),
                stage(vk::ShaderStageFlags::FRAGMENT, ps),
            ];
            let gs = if let Some(code) = geometry {
                match api
                    .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(code), None)
                {
                    Ok(m) => {
                        stages.push(stage(vk::ShaderStageFlags::GEOMETRY, m));
                        Some(m)
                    }
                    Err(e) => {
                        api.destroy_shader_module(ps, None);
                        api.destroy_shader_module(vs, None);
                        return Err(e.into());
                    }
                }
            } else {
                None
            };
            let vi = vk::PipelineVertexInputStateCreateInfo::default()
                .vertex_binding_descriptions(&state.bindings)
                .vertex_attribute_descriptions(&state.attributes);
            let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(state.topology);
            let viewport = vk::PipelineViewportStateCreateInfo::default()
                .viewport_count(1)
                .scissor_count(1);
            let mut dynamic = vec![
                vk::DynamicState::VIEWPORT,
                vk::DynamicState::SCISSOR,
                vk::DynamicState::VERTEX_INPUT_BINDING_STRIDE,
                vk::DynamicState::PRIMITIVE_TOPOLOGY,
                vk::DynamicState::PRIMITIVE_RESTART_ENABLE,
                vk::DynamicState::STENCIL_REFERENCE,
                vk::DynamicState::BLEND_CONSTANTS,
            ];
            if recipe.bounds {
                dynamic.push(vk::DynamicState::DEPTH_BOUNDS);
            }
            let ds = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
            let mut conservative = vk::PipelineRasterizationConservativeStateCreateInfoEXT::default()
                .conservative_rasterization_mode(vk::ConservativeRasterizationModeEXT::OVERESTIMATE)
                .extra_primitive_overestimation_size(0.);
            let rs = vk::PipelineRasterizationStateCreateInfo::default()
                .polygon_mode(state.fill)
                .line_width(1.)
                .front_face(if recipe.front_ccw {
                    vk::FrontFace::COUNTER_CLOCKWISE
                } else {
                    vk::FrontFace::CLOCKWISE
                })
                .cull_mode(state.cull)
                .depth_clamp_enable(!recipe.depth_clip)
                .depth_bias_enable(recipe.slope_bias != 0.)
                .depth_bias_slope_factor(recipe.slope_bias)
                .depth_bias_clamp(recipe.bias_clamp);
            // Checked against the device in `graphics_state`.
            let rs = if recipe.conservative {
                rs.push_next(&mut conservative)
            } else {
                rs
            };
            let mask = [recipe.sample_mask];
            let ms = vk::PipelineMultisampleStateCreateInfo::default()
                .rasterization_samples(state.samples)
                .sample_mask(&mask)
                .alpha_to_coverage_enable(recipe.alpha_to_coverage);
            let cb = vk::PipelineColorBlendStateCreateInfo::default()
                .logic_op_enable(state.logic.is_some())
                .logic_op(state.logic.unwrap_or(vk::LogicOp::COPY))
                .attachments(&state.blends);
            let depth = vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(recipe.depth_test && state.depth != vk::Format::UNDEFINED)
                .depth_write_enable(
                    recipe.depth_write && recipe.depth_test && state.depth != vk::Format::UNDEFINED,
                )
                .depth_bounds_test_enable(recipe.bounds)
                .depth_compare_op(state.compare)
                .stencil_test_enable(recipe.stencil)
                .front(state.front)
                .back(state.back);
            let mut targets = vk::PipelineRenderingCreateInfo::default()
                .color_attachment_formats(&state.formats)
                .depth_attachment_format(state.depth)
                .stencil_attachment_format(state.stencil);
            let info = vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vi)
                .input_assembly_state(&ia)
                .viewport_state(&viewport)
                .rasterization_state(&rs)
                .multisample_state(&ms)
                .color_blend_state(&cb)
                .depth_stencil_state(&depth)
                .dynamic_state(&ds)
                .layout(made.layout)
                .push_next(&mut targets);
            let result =
                api.create_graphics_pipelines(*cache.handle.lock().unwrap(), &[info], None);
            if let Some(gs) = gs {
                api.destroy_shader_module(gs, None);
            }
            api.destroy_shader_module(vs, None);
            api.destroy_shader_module(ps, None);
            made.raw = match result {
                Ok(p) => p[0],
                Err((partial, e)) => {
                    for p in partial {
                        api.destroy_pipeline(p, None);
                    }
                    return Err(e.into());
                }
            };
        }
        Ok(RasterPipeline(Arc::new(made)))
    }
}

/// The indexed-draw form of a console command signature. Its five dwords
/// match VkDrawIndexedIndirectCommand when the signature sets no root state.
pub enum IndexedArgs<'a> {
    Direct { first: u32, count: u32 },
    Indirect { arguments: &'a Buffer, offset: u64 },
}

impl super::Compiler {
    pub fn translate_raster(
        &mut self,
        vertex: &HostShader,
        pixel: &HostShader,
    ) -> Result<RasterShaders> {
        if vertex.stage != HwStage::Vs || pixel.stage != HwStage::Ps {
            return Err(self.unsupported("raster-shader-stages"));
        }
        let vs = self.translate_stage(vertex)?;
        let ps = self.translate_stage(pixel)?;
        Ok(RasterShaders {
            device: self.device.clone(),
            vertex: vs,
            pixel: ps,
            counts: [[0; 2]; 2],
            geometry: None,
        })
    }

    pub fn translate_rectangles(
        &mut self,
        vertex: &HostShader,
        pixel: &HostShader,
    ) -> Result<RasterShaders> {
        if !self.caps.geometry {
            return Err(self.unsupported("rectangle-geometry"));
        }
        let mut result = self.translate_raster(vertex, pixel)?;
        let mut geometry = vertex.clone();
        geometry.stage = HwStage::Gs;
        geometry.dxil = victory_shader::emit::rect_list_gs(&vertex.dxil, Some(&pixel.dxil))?;
        result.geometry = Some(self.translate_stage(&geometry)?.spirv);
        Ok(result)
    }
}
impl Host {
    pub(super) fn pipeline_worker(&mut self) -> Result<&Worker> {
        if self.raster_worker.is_none() {
            self.raster_worker = Some(Worker::new()?);
        }
        Ok(self.raster_worker.as_ref().unwrap())
    }
    pub fn translate_raster(
        &mut self,
        vertex: &HostShader,
        pixel: &HostShader,
    ) -> Result<RasterShaders> {
        self.compiler().translate_raster(vertex, pixel)
    }
    pub fn translate_rectangles(
        &mut self,
        vertex: &HostShader,
        pixel: &HostShader,
    ) -> Result<RasterShaders> {
        self.compiler().translate_rectangles(vertex, pixel)
    }
    /// # Safety
    /// Both validated SPIR-V modules must use the specified interface. Only
    /// location zero float4 vertex input and one location zero color are bound.
    pub unsafe fn raster_pipeline(
        &mut self,
        recipe: RasterRecipe,
        shaders: RasterShaders,
    ) -> Result<RasterJob> {
        if recipe.depth || recipe.stencil {
            return Err(self.unsupported("depth-format-required"));
        }
        let blend = Blend {
            enabled: recipe.src_alpha_blend,
            color: [5, 6, 1],
            alpha: [2, 1, 1],
            write_mask: recipe.write_mask,
            logic: None,
        };
        let desc = GraphicsDesc {
            inputs: vec![VertexElement {
                slot: 0,
                location: 0,
                offset: recipe.attribute_offset,
                dxgi: recipe.vertex_dxgi,
                instance: false,
                step: 0,
            }],
            colors: vec![(recipe.target_dxgi, blend)],
            samples: recipe.samples,
            cull: recipe.cull_mode,
            front_ccw: recipe.front_ccw,
            topology_type: recipe.topology_type,
            ..Default::default()
        };
        unsafe { self.build_graphics(desc, shaders, recipe.stride) }
    }

    /// # Safety
    /// The shader interfaces must match the inputs and targets of the decoded description.
    pub unsafe fn graphics_pipeline(
        &mut self,
        desc: GraphicsDesc,
        shaders: RasterShaders,
    ) -> Result<RasterJob> {
        unsafe { self.build_graphics(desc, shaders, 0) }
    }

    unsafe fn build_graphics(
        &mut self,
        desc: GraphicsDesc,
        shaders: RasterShaders,
        legacy_stride: u32,
    ) -> Result<RasterJob> {
        let state = self.compiler().graphics_state(desc, &shaders)?;
        let (send, recv) = mpsc::channel();
        let device = self.device.clone();
        let cache = self.cache.clone();
        let job = Box::new(move || {
            let _ = send.send(Pipeline::build(
                device,
                &cache,
                state,
                legacy_stride,
                shaders,
            ));
        });
        self.pipeline_worker()?.enqueue(job)?;
        Ok(super::PipelineJob(recv))
    }

    pub fn prepare_graphics(
        &mut self,
        desc: GraphicsDesc,
        vertex: Arc<HostShader>,
        pixel: Arc<HostShader>,
        counts: [[u32; 2]; 2],
    ) -> Result<RasterJob> {
        let mut compiler = self.compiler();
        let cache = self.cache.clone();
        let (send, recv) = mpsc::channel();
        self.pipeline_worker()?.enqueue(move || {
            let result = (|| {
                let mut shaders = if desc.topology_type == 19 {
                    compiler.translate_rectangles(&vertex, &pixel)?
                } else {
                    compiler.translate_raster(&vertex, &pixel)?
                };
                shaders.set_heap_counts(counts);
                let state = compiler.graphics_state(desc, &shaders)?;
                Pipeline::build(compiler.device.clone(), &cache, state, 0, shaders)
            })();
            let _ = send.send(result);
        })?;
        Ok(super::PipelineJob(recv))
    }
    /// # Safety
    /// All indices in the submitted range must name vertices in the supplied
    /// buffer. The five indirect argument words must describe a valid indexed
    /// draw, with first instance zero. Synchronize CPU aliases before submitting.
    pub unsafe fn draw_indexed(
        &mut self,
        pipeline: &RasterPipeline,
        target: &Image,
        vertices: &Buffer,
        indices: &Buffer,
        args: IndexedArgs<'_>,
    ) -> Result<Submission> {
        let targets = [RenderTarget {
            image: target,
            resolve: None,
        }];
        let streams = [VertexStream {
            buffer: vertices,
            slot: 0,
            offset: 0,
            size: vertices.size() as u64,
            stride: pipeline.0.legacy_stride,
        }];
        unsafe {
            self.draw_graphics(
                pipeline,
                &targets,
                None,
                &streams,
                Some((indices, 0, 42)),
                args,
                &DrawState::default(),
            )
        }
    }
}

pub struct RenderTarget<'a> {
    pub image: &'a Image,
    pub resolve: Option<&'a Image>,
}
pub struct VertexStream<'a> {
    pub buffer: &'a Buffer,
    pub slot: u32,
    pub offset: u64,
    pub size: u64,
    pub stride: u32,
}
#[derive(Clone)]
pub struct DrawState {
    pub viewport: Option<[f32; 6]>,
    pub scissor: Option<[i32; 4]>,
    pub stencil_reference: u32,
    pub depth_bounds: [f32; 2],
    pub blend_constants: [f32; 4],
    pub topology: u32,
    pub first_instance: u32,
    pub instance_count: u32,
    pub base_vertex: i32,
}
impl Default for DrawState {
    fn default() -> Self {
        Self {
            viewport: None,
            scissor: None,
            stencil_reference: 0,
            depth_bounds: [0., 1.],
            blend_constants: [1.; 4],
            topology: 4,
            first_instance: 0,
            instance_count: 1,
            base_vertex: 0,
        }
    }
}
impl Host {
    /// # Safety
    /// Vertex, index and indirect accesses must stay within the bound resources.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn draw_graphics(
        &mut self,
        pipeline: &RasterPipeline,
        targets: &[RenderTarget<'_>],
        depth: Option<&Image>,
        streams: &[VertexStream<'_>],
        indices: Option<(&Buffer, u64, u32)>,
        args: IndexedArgs<'_>,
        dynamic: &DrawState,
    ) -> Result<Submission> {
        unsafe {
            self.draw_bound_graphics(
                pipeline,
                targets,
                depth,
                streams,
                indices,
                args,
                dynamic,
                [None, None],
            )
        }
    }

    /// # Safety
    /// Every index generated by a shader must refer to its supplied heap.
    /// All indexed and indirect accesses must satisfy draw_graphics' bounds.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn draw_bound_graphics(
        &mut self,
        pipeline: &RasterPipeline,
        targets: &[RenderTarget<'_>],
        depth: Option<&Image>,
        streams: &[VertexStream<'_>],
        indices: Option<(&Buffer, u64, u32)>,
        args: IndexedArgs<'_>,
        dynamic: &DrawState,
        stages: [Option<&StageArgs<'_>>; 2],
    ) -> Result<Submission> {
        if matches!(dynamic.topology, 18..=20) {
            return unsafe {
                self.draw_expanded(
                    pipeline, targets, depth, streams, indices, args, dynamic, stages,
                )
            };
        }
        let p = &pipeline.0;
        let s = &p.state;
        ensure!(Arc::ptr_eq(&self.device, &p.device), "foreign pipeline");
        ensure!(
            targets.len() == s.formats.len()
                && depth.map_or(vk::Format::UNDEFINED, Image::format) == s.depth,
            "targets differ from pipeline"
        );
        let first = targets
            .first()
            .map(|t| t.image)
            .or(depth)
            .ok_or_else(|| anyhow::anyhow!("no attachments"))?;
        let extent = first.0.extent;
        let mut images = Vec::<Image>::new();
        let mut keep: Vec<Rc<dyn std::any::Any>> = vec![Rc::new(pipeline.clone())];
        let mut check = |im: &Image, f, samples| -> Result<()> {
            ensure!(
                Arc::ptr_eq(&self.device, &im.0.device)
                    && im.0.extent == extent
                    && im.format() == f
                    && im.0.samples == samples
                    && im.range().level_count == 1
                    && im.range().layer_count == first.range().layer_count
                    && !images
                        .iter()
                        .any(|other| crate::transfers::overlap(other, im)),
                "incompatible attachment"
            );
            images.push(im.clone());
            keep.push(im.0.clone());
            Ok(())
        };
        for (target, &f) in targets.iter().zip(&s.formats) {
            ensure!(
                target
                    .image
                    .0
                    .storage
                    .usage
                    .contains(vk::ImageUsageFlags::COLOR_ATTACHMENT),
                "image cannot be a color attachment"
            );
            check(target.image, f, s.samples)?;
            if let Some(r) = target.resolve {
                ensure!(
                    s.samples != vk::SampleCountFlags::TYPE_1,
                    "resolve of single sample"
                );
                check(r, f, vk::SampleCountFlags::TYPE_1)?;
            }
        }
        if let Some(d) = depth {
            check(d, s.depth, s.samples)?;
        }
        let mut buffers = Vec::new();
        for b in &s.bindings {
            let v = streams
                .iter()
                .find(|v| v.slot == b.binding)
                .ok_or_else(|| anyhow::anyhow!("missing vertex binding {}", b.binding))?;
            self.owns(v.buffer)?;
            ensure!(
                v.size > 0
                    && v.offset
                        .checked_add(v.size)
                        .is_some_and(|end| end <= v.buffer.size() as u64)
                    && v.stride <= self.device.props.limits.max_vertex_input_binding_stride,
                "invalid vertex binding"
            );
            buffers.push(v.buffer.clone());
        }
        let index_type = if let Some((ib, off, format)) = indices {
            self.owns(ib)?;
            let (ty, bytes) = match format {
                42 => (vk::IndexType::UINT32, 4),
                57 => (vk::IndexType::UINT16, 2),
                _ => return Err(self.unsupported("index-format")),
            };
            ensure!(
                (off + ib.offset() as u64).is_multiple_of(bytes) && off < ib.size() as u64,
                "invalid index offset"
            );
            if let IndexedArgs::Direct { first, count } = args {
                ensure!(
                    (u64::from(first) + u64::from(count)) * bytes <= ib.size() as u64 - off,
                    "invalid index range"
                );
            }
            buffers.push(ib.clone());
            Some(ty)
        } else {
            None
        };
        if let IndexedArgs::Indirect { arguments, offset } = args {
            self.owns(arguments)?;
            ensure!(
                (offset + arguments.offset() as u64).is_multiple_of(4)
                    && offset
                        .checked_add(if indices.is_some() { 20 } else { 16 })
                        .is_some_and(|end| end <= arguments.size() as u64),
                "invalid indirect range"
            );
            buffers.push(arguments.clone());
        }
        let (class, topology) = match dynamic.topology {
            1 => (1, vk::PrimitiveTopology::POINT_LIST),
            2 => (2, vk::PrimitiveTopology::LINE_LIST),
            3 => (2, vk::PrimitiveTopology::LINE_STRIP),
            4 => (3, vk::PrimitiveTopology::TRIANGLE_LIST),
            5 => (3, vk::PrimitiveTopology::TRIANGLE_STRIP),
            6 => (3, vk::PrimitiveTopology::TRIANGLE_FAN),
            17 if s.desc.topology_type == 19 => (3, vk::PrimitiveTopology::TRIANGLE_LIST),
            _ => return Err(self.unsupported("draw-topology")),
        };
        ensure!(
            class == s.desc.topology_type
                || (class == 3 && matches!(s.desc.topology_type, 19 | 32)),
            "topology class mismatch"
        );
        let restart =
            s.desc.strip_cut != 0 && index_type.is_some() && matches!(dynamic.topology, 3 | 5);
        if restart {
            let expected = if s.desc.strip_cut == 1 {
                vk::IndexType::UINT16
            } else {
                vk::IndexType::UINT32
            };
            if index_type != Some(expected) {
                return Err(self.unsupported("strip-restart-index-width"));
            }
        }
        if s.desc.bounds {
            ensure!(
                dynamic.depth_bounds.iter().all(|z| (0. ..=1.).contains(z))
                    && dynamic.depth_bounds[0] <= dynamic.depth_bounds[1],
                "invalid depth bounds"
            );
        }
        let rect = vk::Rect2D::default().extent(vk::Extent2D {
            width: extent.width,
            height: extent.height,
        });
        let [left, top, right, bottom] =
            dynamic
                .scissor
                .unwrap_or([0, 0, extent.width as i32, extent.height as i32]);
        let x = left.clamp(0, extent.width as i32);
        let y = top.clamp(0, extent.height as i32);
        let scissor = vk::Rect2D {
            offset: vk::Offset2D { x, y },
            extent: vk::Extent2D {
                width: (right.clamp(x, extent.width as i32) - x) as u32,
                height: (bottom.clamp(y, extent.height as i32) - y) as u32,
            },
        };
        let [x, y, w, h, z0, z1] =
            dynamic
                .viewport
                .unwrap_or([0., 0., extent.width as f32, extent.height as f32, 0., 1.]);
        let lim = self.device.props.limits;
        ensure!(
            w > 0.
                && h > 0.
                && w <= lim.max_viewport_dimensions[0] as f32
                && h <= lim.max_viewport_dimensions[1] as f32
                && x >= lim.viewport_bounds_range[0]
                && y >= lim.viewport_bounds_range[0]
                && x + w <= lim.viewport_bounds_range[1]
                && y + h <= lim.viewport_bounds_range[1]
                && (0. ..=1.).contains(&z0)
                && (0. ..=1.).contains(&z1),
            "invalid viewport"
        );
        let viewport = vk::Viewport::default()
            .x(x)
            .y(y + h)
            .width(w)
            .height(-h)
            .min_depth(z0)
            .max_depth(z1);
        let mut bound = [None, None];
        for (i, (layout, args)) in p.sets.iter().zip(stages).enumerate() {
            if layout.shader.user_data.is_empty()
                && layout.shader.roots.is_empty()
                && layout.heap_size == 0
                && layout.sampler_count == 0
                && layout.shader.fixed_samplers.is_empty()
            {
                continue;
            }
            let args = args.ok_or_else(|| anyhow::anyhow!("missing raster stage bindings"))?;
            ensure!(
                !args.heaps.images.iter().any(|sample| images
                    .iter()
                    .any(|attachment| crate::transfers::overlap(sample, attachment))),
                "sampled image overlaps active attachment"
            );
            let (lease, used, _) = self.bind_stage(layout, args.roots, &args.heaps)?;
            bound[i] = Some(lease.set);
            buffers.extend(used);
            keep.push(lease);
        }
        self.record(buffers, keep, |api, cmd| unsafe {
            let shader = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            let color = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
            let ds = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
            let attachment = |im: &Image, layout| {
                vk::RenderingAttachmentInfo::default()
                    .image_view(im.0.view)
                    .image_layout(layout)
                    .load_op(vk::AttachmentLoadOp::LOAD)
                    .store_op(vk::AttachmentStoreOp::STORE)
            };
            let mut colors = Vec::new();
            for t in targets {
                t.image.0.barrier(cmd, shader, color);
                let mut a = attachment(t.image, color);
                if let Some(r) = t.resolve {
                    r.0.barrier(cmd, shader, color);
                    a = a
                        .resolve_mode(
                            if crate::formats::numeric(t.image.0.dxgi)
                                == crate::formats::Numeric::Float
                            {
                                vk::ResolveModeFlags::AVERAGE
                            } else {
                                vk::ResolveModeFlags::SAMPLE_ZERO
                            },
                        )
                        .resolve_image_view(r.0.view)
                        .resolve_image_layout(color);
                }
                colors.push(a);
            }
            let depth_info = depth.map(|im| {
                im.0.barrier(cmd, shader, ds);
                attachment(im, ds)
            });
            let mut info = vk::RenderingInfo::default()
                .render_area(rect)
                .layer_count(first.range().layer_count)
                .color_attachments(&colors);
            if let Some(ref d) = depth_info {
                info = info.depth_attachment(d);
                if s.stencil != vk::Format::UNDEFINED {
                    info = info.stencil_attachment(d);
                }
            }
            api.cmd_begin_rendering(cmd, &info);
            api.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, p.raw);
            for (i, set) in bound.into_iter().enumerate() {
                if let Some(set) = set {
                    api.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        p.layout,
                        i as u32,
                        &[set],
                        &[],
                    );
                }
            }
            api.cmd_set_viewport(cmd, 0, &[viewport]);
            api.cmd_set_scissor(cmd, 0, &[scissor]);
            api.cmd_set_primitive_topology(cmd, topology);
            api.cmd_set_primitive_restart_enable(cmd, restart);
            if s.desc.bounds {
                api.cmd_set_depth_bounds(cmd, dynamic.depth_bounds[0], dynamic.depth_bounds[1]);
            }
            api.cmd_set_stencil_reference(
                cmd,
                vk::StencilFaceFlags::FRONT_AND_BACK,
                dynamic.stencil_reference,
            );
            api.cmd_set_blend_constants(cmd, &dynamic.blend_constants);
            for b in &s.bindings {
                let v = streams.iter().find(|v| v.slot == b.binding).unwrap();
                api.cmd_bind_vertex_buffers2(
                    cmd,
                    v.slot,
                    &[v.buffer.0.raw],
                    &[v.offset + v.buffer.offset() as u64],
                    Some(&[v.size]),
                    Some(&[u64::from(v.stride)]),
                );
            }
            if let Some(((ib, off, _), ty)) = indices.zip(index_type) {
                api.cmd_bind_index_buffer(cmd, ib.0.raw, off + ib.offset() as u64, ty);
            }
            match (args, indices.is_some()) {
                (IndexedArgs::Direct { first, count }, true) => api.cmd_draw_indexed(
                    cmd,
                    count,
                    dynamic.instance_count,
                    first,
                    dynamic.base_vertex,
                    dynamic.first_instance,
                ),
                (IndexedArgs::Direct { first, count }, false) => api.cmd_draw(
                    cmd,
                    count,
                    dynamic.instance_count,
                    first,
                    dynamic.first_instance,
                ),
                (IndexedArgs::Indirect { arguments, offset }, true) => api
                    .cmd_draw_indexed_indirect(
                        cmd,
                        arguments.0.raw,
                        offset + arguments.offset() as u64,
                        1,
                        20,
                    ),
                (IndexedArgs::Indirect { arguments, offset }, false) => api.cmd_draw_indirect(
                    cmd,
                    arguments.0.raw,
                    offset + arguments.offset() as u64,
                    1,
                    16,
                ),
            }
            api.cmd_end_rendering(cmd);
            for t in targets {
                t.image.0.barrier(cmd, color, shader);
                if let Some(r) = t.resolve {
                    r.0.barrier(cmd, color, shader);
                }
            }
            if let Some(d) = depth {
                d.0.barrier(cmd, ds, shader);
            }
        })
    }
}

impl Host {
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_expanded(
        &mut self,
        pipeline: &RasterPipeline,
        targets: &[RenderTarget<'_>],
        depth: Option<&Image>,
        streams: &[VertexStream<'_>],
        indices: Option<(&Buffer, u64, u32)>,
        args: IndexedArgs<'_>,
        state: &DrawState,
        stages: [Option<&StageArgs<'_>>; 2],
    ) -> Result<Submission> {
        let mut dynamic = state.clone();
        let (first, count) = match args {
            IndexedArgs::Direct { first, count } => (first, count),
            IndexedArgs::Indirect { arguments, offset } => {
                ensure!(offset.is_multiple_of(4), "unaligned indirect offset");
                let bytes = self.read_range(
                    arguments,
                    usize::try_from(offset)?,
                    if indices.is_some() { 20 } else { 16 },
                )?;
                let word = |i: usize| u32::from_le_bytes(bytes[4 * i..][..4].try_into().unwrap());
                dynamic.instance_count = word(1);
                dynamic.first_instance = word(if indices.is_some() { 4 } else { 3 });
                dynamic.base_vertex = if indices.is_some() { word(3) as i32 } else { 0 };
                (word(2), word(0))
            }
        };
        let original = if let Some((ib, off, f)) = indices {
            let bytes = match f {
                42 => 4,
                57 => 2,
                _ => return Err(self.unsupported("index-format")),
            };
            let offset = usize::try_from(off)?
                .checked_add(first as usize * bytes)
                .ok_or_else(|| anyhow::anyhow!("index offset overflow"))?;
            self.read_range(ib, offset, count as usize * bytes)?
                .chunks_exact(bytes)
                .map(|b| {
                    if bytes == 4 {
                        u32::from_le_bytes(b.try_into().unwrap())
                    } else {
                        u32::from(u16::from_le_bytes(b.try_into().unwrap()))
                    }
                })
                .collect::<Vec<_>>()
        } else {
            let end = first
                .checked_add(count)
                .ok_or_else(|| anyhow::anyhow!("vertex range overflow"))?;
            (first..end).collect()
        };
        let mut expanded = Vec::new();
        match dynamic.topology {
            18 => {
                for pair in original.windows(2) {
                    expanded.extend_from_slice(pair);
                }
                if original.len() >= 2 {
                    expanded.extend([*original.last().unwrap(), original[0]]);
                }
                dynamic.topology = 2;
            }
            19 => {
                for q in original.chunks_exact(4) {
                    expanded.extend([q[0], q[1], q[2], q[0], q[2], q[3]]);
                }
                dynamic.topology = 4;
            }
            20 => {
                for q in original.windows(4).step_by(2) {
                    expanded.extend([q[0], q[1], q[3], q[0], q[3], q[2]]);
                }
                dynamic.topology = 4;
            }
            _ => unreachable!(),
        }
        let n = u32::try_from(expanded.len())?;
        let ib = self.staging((expanded.len() * 4).max(4))?;
        self.write(
            &ib,
            &expanded
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )?;
        unsafe {
            self.draw_bound_graphics(
                pipeline,
                targets,
                depth,
                streams,
                Some((&ib, 0, 42)),
                IndexedArgs::Direct { first: 0, count: n },
                &dynamic,
                stages,
            )
        }
    }
}

pub struct StageArgs<'a> {
    pub roots: &'a BTreeMap<u8, Root<'a>>,
    pub heaps: Heaps<'a>,
}

impl super::Compiler {
    fn graphics_state(&mut self, desc: GraphicsDesc, shaders: &RasterShaders) -> Result<Baked> {
        ensure!(
            Arc::ptr_eq(&self.device, &shaders.device),
            "foreign shaders"
        );
        if !self.caps.dynamic_rendering {
            return Err(self.unsupported("dynamic-rendering"));
        }
        let limits = self.device.props.limits;
        let mut total = [0u64; 4];
        for (stage, [views, samplers]) in [&shaders.vertex, &shaders.pixel]
            .into_iter()
            .zip(shaders.counts)
        {
            let storage = u64::from(views) + (stage.roots.len() - stage.uniform_roots.len()) as u64;
            let samplers = samplers
                .checked_add(stage.fixed_samplers.len() as u32)
                .ok_or_else(|| anyhow::anyhow!("sampler limit"))?;
            let images = if stage.textures { views } else { 0 };
            ensure!(
                (!stage.buffers && !stage.textures || views != 0)
                    && stage.samplers == (samplers > stage.fixed_samplers.len() as u32),
                "raster shader heap layout mismatch"
            );
            if (stage.buffers || stage.textures || stage.samplers) && !self.caps.storage_array {
                return Err(self.unsupported("storage-buffer-array-indexing"));
            }
            if (stage.textures || stage.samplers) && !self.caps.sampled_array {
                return Err(self.unsupported("sampled-image-array-indexing"));
            }
            ensure!(
                (u64::from(stage.uniform) + stage.uniform_roots.len() as u64)
                    <= limits.max_per_stage_descriptor_uniform_buffers.into()
                    && storage <= limits.max_per_stage_descriptor_storage_buffers.into()
                    && images <= limits.max_per_stage_descriptor_sampled_images
                    && samplers <= limits.max_per_stage_descriptor_samplers
                    && storage
                        + u64::from(images)
                        + u64::from(samplers)
                        + (u64::from(stage.uniform) + stage.uniform_roots.len() as u64)
                        <= limits.max_per_stage_resources.into(),
                "raster stage descriptor limits"
            );
            for (sum, n) in total.iter_mut().zip([
                storage,
                u64::from(images),
                u64::from(samplers),
                (u64::from(stage.uniform) + stage.uniform_roots.len() as u64),
            ]) {
                *sum += n;
            }
        }
        ensure!(
            total
                .iter()
                .zip([
                    limits.max_descriptor_set_storage_buffers,
                    limits.max_descriptor_set_sampled_images,
                    limits.max_descriptor_set_samplers,
                    limits.max_descriptor_set_uniform_buffers
                ])
                .all(|(&n, l)| n <= u64::from(l)),
            "aggregate raster descriptor limits"
        );
        self.bake_state(desc)
    }
}

#[cfg(feature = "compiler-probe")]
impl Host {
    /// Block the compiler until the synthetic client returns from ExecuteCommandLists.
    pub fn hold_compiler(&mut self) -> Result<mpsc::Sender<()>> {
        let (entered, ready) = mpsc::sync_channel(0);
        let (release, held) = mpsc::channel();
        self.pipeline_worker()?.enqueue(move || {
            if entered.send(()).is_ok() {
                let _ = held.recv_timeout(std::time::Duration::from_secs(15));
            }
        })?;
        ready.recv()?;
        Ok(release)
    }
}
