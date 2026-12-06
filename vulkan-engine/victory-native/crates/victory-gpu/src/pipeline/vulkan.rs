//! The stream walker in pipeline.rs supplies owned graphics state and shader
//! bytes. No host D3D resource or pipeline has been allocated at this point.
use super::{PIPELINE_IIDS, Shader, host::GraphicsState};
use crate::object::{self, HRESULT, Iid, Object, Table, This};
use anyhow::{Context, Result, bail, ensure};
use std::{collections::HashMap, ffi::CStr, sync::Arc};
use victory_shader::{
    Container, FourCC,
    emit::{self, HostShader},
};
use victory_vulkan::{Blend, GraphicsDesc, Host, RasterJob, StencilFace, VertexElement};
use windows::Win32::Graphics::Direct3D12::*;

pub mod address;
pub mod census;

#[derive(Default)]
pub(super) struct Stream {
    pub seen: u32,
    pub root: This,
    /// Why the pipeline is left out, when its stream says so (see [`Stream::check`]).
    pub why: Option<String>,
}
impl Stream {
    /// One subobject of a size `pipeline.rs` knows (`subobject`). Nothing here fails the
    /// creation: the reference host hands out a pipeline for every stream it can walk, and the
    /// title stops at its own breakpoint when a creation fails (title runs of 2026-12-06). A
    /// stream this host cannot take is noted in [`Stream::why`] and its pipeline is left out.
    ///
    /// Taken as on the reference host, which reads none of them: the node mask (one GPU), the
    /// pipeline flags, a cached blob (a hint for the driver), view instancing and stream output.
    pub(super) unsafe fn check(&mut self, kind: u32, at: *const u8) {
        let bit = 1u32 << kind.min(31);
        if !(at as usize).is_multiple_of(8)
            || self.seen & bit != 0
            || matches!(kind, 11 | 21) && self.seen & ((1 << 11) | (1 << 21)) != 0
        {
            self.why.get_or_insert_with(|| "pipeline-stream-layout".into());
        }
        self.seen |= bit;
        if kind == 0 {
            self.root = unsafe { at.add(8).cast::<This>().read_unaligned() };
        }
    }
    /// The stream ends in a subobject of a kind this host does not know (`subobject`): the
    /// reference host ignores the rest of the stream; this host leaves the pipeline out, counted
    /// as `pipeline-subobject-<kind>`.
    pub(super) fn unknown(&mut self, kind: u32) {
        self.why.get_or_insert_with(|| format!("pipeline-subobject-{kind}"));
    }
    /// The stream ends inside a subobject: the reference host ignores the rest; this host
    /// leaves the pipeline out (`pipeline-stream-truncated`).
    pub(super) fn truncated(&mut self) {
        self.why.get_or_insert_with(|| "pipeline-stream-truncated".into());
    }
}
pub enum Plan {
    Graphics {
        /// Its shaders, for diagnostics ([`names`]).
        name: Arc<str>,
        root: Option<[u8; 32]>,
        vertex_reads: Arc<[TableRead]>,
        pixel_reads: Arc<[TableRead]>,
        state: GraphicsDesc,
        vertex: Arc<HostShader>,
        pixel: Arc<HostShader>,
    },
    Compute {
        /// Its shaders, for diagnostics ([`names`]).
        name: Arc<str>,
        root: Option<[u8; 32]>,
        shader: Arc<HostShader>,
        reads: Arc<[TableRead]>,
        raw: Arc<[address::Access]>,
    },
}
#[derive(Clone, Copy)]
pub struct TableRead {
    pub slot: u8,
    pub offset: u32,
    pub kind: victory_shader::ResourceType,
    index: Option<victory_shader::resource::RootIndexedView>,
    first: u32,
    pub end: u32,
}

impl TableRead {
    pub(crate) fn byte_offset(
        &self,
        args: &std::collections::BTreeMap<u8, crate::vulkan::commands::Arg>,
    ) -> Result<u32> {
        let Some(idx) = self.index else {
            return Ok(self.offset);
        };
        let Some(crate::vulkan::commands::Arg::Constants(words)) = args.get(&idx.constant_slot)
        else {
            bail!("missing descriptor index constant")
        };
        let value = *words
            .get(idx.constant_dword as usize)
            .context("missing index dword")?;
        let offset = self
            .offset
            .wrapping_add(value.wrapping_shl(idx.shift.into()));
        let stride = if self.kind == victory_shader::ResourceType::Sampler {
            16
        } else {
            32
        };
        ensure!(
            offset % stride == 0 && (self.first..self.end).contains(&(offset / stride)),
            "descriptor index outside declared table"
        );
        Ok(offset)
    }
}
/// The root-constant index proof of each descriptor whose table address has a
/// dynamic term, by the descriptor's site.
///
/// The tracker lists its proofs without their descriptors
/// (`Resources::root_indexed_views`, at most one per descriptor that is a
/// resource loaded from a root table at a dynamic address). A proof belongs
/// to a descriptor with the same table slot and byte offset. Where the
/// descriptors at one slot and offset outnumber their proofs, none of them
/// is listed (the caller refuses `gpu-dependent-descriptor-index`); where
/// they have one proof each but the proofs differ, which proof belongs to
/// which is unknown, and each is listed as `ambiguous-descriptor-index`.
///
/// (The tracker in victory-shader is left as the play branch has it: its
/// sources are part of the D3D12 host's shader cache key.)
fn root_indexed_sites(
    res: &victory_shader::resource::Resources,
    layout: &[victory_shader::native::RootParam],
) -> HashMap<victory_shader::resource::Site, Result<victory_shader::resource::RootIndexedView, &'static str>> {
    use victory_shader::{
        RootType,
        resource::{Role, Source},
    };
    let mut sites: HashMap<(u8, u32), Vec<victory_shader::resource::Site>> = HashMap::new();
    for d in &res.descriptors {
        if d.role != Role::Resource {
            continue;
        }
        let Source::Loaded { load, first } = d.source else {
            continue;
        };
        let Ok(i) = res.scalar.binary_search_by_key(&load, |(site, _)| *site) else {
            continue;
        };
        let address = res.scalar[i].1;
        if address.dynamic.is_none() {
            continue;
        }
        let Some(base) = layout.get(address.param).filter(|b| b.root == RootType::Table) else {
            continue;
        };
        let key = (base.slot, address.offset.wrapping_add(u32::from(first) * 4));
        sites.entry(key).or_default().push(d.site);
    }
    let mut proofs: HashMap<(u8, u32), Vec<victory_shader::resource::RootIndexedView>> = HashMap::new();
    for view in &res.root_indexed_views {
        proofs.entry((view.table_slot, view.byte_offset)).or_default().push(*view);
    }
    let mut out = HashMap::new();
    for (key, at) in sites {
        let Some(found) = proofs.get(&key) else {
            continue;
        };
        if found.len() != at.len() {
            continue;
        }
        let proof = if found.iter().all(|v| *v == found[0]) {
            Ok(found[0])
        } else {
            Err("ambiguous-descriptor-index")
        };
        for site in at {
            out.insert(site, proof);
        }
    }
    out
}

/// Whether a program's ray-tracing node tests (`image_bvh_intersect_ray` and its 64-bit form,
/// `nodes` saying where each reads its nodes) can run on this host. A walk through the title's
/// structures reads nodes at addresses the walk itself computes, which this host's raw
/// addressing cannot prove, and it binds no structure of its own: refused, as before. With
/// `VICTORY_RAYS_MISS=1` (the structure builder off), the translator makes every node test a
/// miss without reading its node (`victory_shader::emit::rays_miss`, the reference host's
/// picture in the played preset); a node test whose descriptor names title memory by number
/// then reads nothing and binds nothing, and the program is an ordinary compute program. A node
/// test whose descriptor comes from a table would still bind that descriptor, which this host
/// does not decode, and stays refused.
fn node_tests_run(
    nodes: impl IntoIterator<Item = victory_shader::resource::BvhNodes>,
    rays_miss: bool,
) -> bool {
    let mut nodes = nodes.into_iter().peekable();
    nodes.peek().is_none()
        || rays_miss
            && nodes.all(|n| matches!(n, victory_shader::resource::BvhNodes::Memory { .. }))
}

fn reads(
    bytes: &[u8],
    stage: victory_shader::HwStage,
) -> Result<(Vec<TableRead>, Vec<address::Access>)> {
    use victory_shader::{
        RootType,
        resource::{Role, Source},
    };
    let c = Container::parse(bytes)?;
    let part = c
        .part(FourCC::DXIL)
        .or_else(|| c.part(FourCC::ACCC))
        .context("no compute program")?;
    let mut n = victory_shader::native_programs(part.data)?
        .into_iter()
        .find(|p| p.stage == stage)
        .context("missing compute program")?;
    emit::host_form(&c, &mut n);
    let p = victory_shader::spill::build(&n)?;
    let st = victory_shader::structure::structure(&p)?;
    let res = victory_shader::resource::track(&p, &n.layout, n.stage, Some(&st))?;
    let indices = root_indexed_sites(&res, &n.layout);
    let raw = address::prove(&p, &n, &res)?;
    ensure!(
        node_tests_run(res.bvh.iter().map(|(_, nodes)| *nodes), emit::rays_miss()),
        "ray-query-without-acceleration-structure"
    );
    let mut reads = vec![];
    for d in &res.descriptors {
        for leaf in d.source.leaves() {
            let (load, first) = match leaf {
                Source::Constant(_) if d.role == Role::Sampler => continue,
                Source::Loaded { load, first } => (*load, *first),
                Source::Built { address, .. }
                    if n.layout
                        .get(address.param)
                        .is_some_and(|p| p.root == RootType::Descriptor) =>
                {
                    continue;
                }
                _ => bail!("dynamic-descriptor-source"),
            };
            let a = res
                .scalar
                .iter()
                .find(|(at, _)| *at == load)
                .context("descriptor-address")?
                .1;
            let param = n.layout.get(a.param).context("raw-descriptor-address")?;
            // A descriptor read from a heap by an index (SM 6.6 dynamic resources and samplers,
            // `ResourceDescriptorHeap[i]`, `SamplerDescriptorHeap[i]`) or through a root view:
            // this host binds table entries it can name before the draw, not whole heaps.
            match param.root {
                RootType::Table => {}
                RootType::SamplerHeap => bail!("dynamic-descriptor-index/sampler-heap"),
                RootType::ResourceHeap => bail!("dynamic-descriptor-index/resource-heap"),
                RootType::Descriptor => bail!("dynamic-descriptor-index/root-view"),
                RootType::Constants => bail!("dynamic-descriptor-index/root-constants"),
                _ => bail!("dynamic-descriptor-index"),
            }
            let offset = a
                .offset
                .checked_add(u32::from(first) * 4)
                .context("descriptor overflow")?;
            let entry = n
                .used
                .iter()
                .find(|u| {
                    u.slot == param.slot
                        && u.root == RootType::Table
                        && u.table_offset_dwords.checked_mul(4) == Some(offset)
                })
                .context("unknown-descriptor-type")?;
            ensure!(
                (entry.kind == victory_shader::ResourceType::Sampler) == (d.role == Role::Sampler),
                "descriptor-kind-mismatch"
            );
            let index = if a.dynamic.is_some() {
                ensure!(
                    d.role == Role::Resource && matches!(d.source, Source::Loaded { .. }),
                    "gpu-dependent-descriptor-index"
                );
                let proof = match indices.get(&d.site) {
                    Some(Ok(proof)) => *proof,
                    Some(Err(why)) => bail!(*why),
                    None => bail!("gpu-dependent-descriptor-index"),
                };
                ensure!(
                    proof.table_slot == param.slot && proof.byte_offset == offset,
                    "ambiguous-descriptor-index"
                );
                Some(proof)
            } else {
                None
            };
            let stride = if entry.kind == victory_shader::ResourceType::Sampler {
                16
            } else {
                32
            };
            reads.push(TableRead {
                index,
                first: offset / stride,
                end: offset / stride + 1,
                slot: param.slot,
                offset,
                kind: entry.kind,
            });
        }
    }
    Ok((reads, raw))
}

#[repr(C)]
struct Pso {
    object: Object,
    packet: [u32; 8],
    /// `None`: left out ([`create`]); draws and dispatches with it are left out too.
    plan: Option<Arc<Plan>>,
}
extern "win64" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        object::PIPELINE,
        iid,
        object::is(iid, &PIPELINE_IIDS).then_some(this),
        out,
    )
}
extern "win64" fn release(this: This) -> u32 {
    object::release_boxed::<Pso>(this)
}
static METHODS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<{ object::PIPELINE }, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as _;
    Table(f)
};

/// # Safety
/// The pointer must designate a live console pipeline from this host.
pub(crate) unsafe fn plan(p: *const Object) -> Option<Arc<Plan>> {
    unsafe { &*p.cast::<Pso>() }.plan.clone()
}

impl Plan {
    /// # Safety
    /// Vertex and render target formats must be compatible with the shaders.
    pub(crate) fn raster_job(&self, host: &mut Host) -> Result<RasterJob> {
        let Self::Graphics {
            state,
            vertex,
            pixel,
            vertex_reads,
            pixel_reads,
            ..
        } = self
        else {
            bail!("compute PSO used for graphics");
        };
        host.prepare_graphics(
            state.clone(),
            vertex.clone(),
            pixel.clone(),
            [
                crate::vulkan::runtime::bind::table_layout(vertex_reads)?.1,
                crate::vulkan::runtime::bind::table_layout(pixel_reads)?.1,
            ],
        )
    }
}

fn signature(vs: &[u8]) -> Result<HashMap<(String, u32), (u32, victory_vulkan::formats::Numeric)>> {
    let c = Container::parse(vs)?;
    let mut result = HashMap::new();
    let Some(part) = c.part(FourCC::ISG1) else {
        return Ok(result);
    };
    let data = part.data;
    let word = |at: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(
            data.get(at..at + 4)
                .context("short input signature")?
                .try_into()?,
        ))
    };
    let base = word(4)? as usize;
    for i in 0..word(0)? as usize {
        let at = base + 32 * i;
        if word(at + 12)? != 0 {
            continue;
        }
        let tail = data
            .get(word(at + 4)? as usize..)
            .context("input semantic outside signature")?;
        let name = CStr::from_bytes_until_nul(tail)?
            .to_str()?
            .to_ascii_uppercase();
        use victory_vulkan::formats::Numeric;
        let numeric = match word(at + 16)? {
            1 | 4 | 7 => Numeric::Uint,
            2 | 5 | 8 => Numeric::Sint,
            3 | 6 | 9 => Numeric::Float,
            _ => bail!("unknown-vertex-component-type"),
        };
        result.insert((name, word(at + 8)?), (word(at + 20)?, numeric));
    }
    Ok(result)
}
fn state(g: GraphicsState, vs: &HostShader) -> Result<GraphicsDesc> {
    ensure!(g.targets.NumRenderTargets <= 8, "too many targets");
    let r = g.rasterizer;
    let d = g.depth;
    // Conservative rasterization is made where the device has VK_EXT_conservative_rasterization
    // (refused as `conservative-raster` on the pipeline worker otherwise).
    ensure!(
        r.ForcedSampleCount == 0 && !r.AntialiasedLineEnable.as_bool(),
        "raster-extensions"
    );
    ensure!(g.samples.Quality == 0, "sample-quality");
    let mut colors = Vec::new();
    for i in 0..g.targets.NumRenderTargets as usize {
        let b = g.blend.RenderTarget[if g.blend.IndependentBlendEnable.as_bool() {
            i
        } else {
            0
        }];
        colors.push((
            g.targets.RTFormats[i].0 as u32,
            Blend {
                enabled: b.BlendEnable.as_bool(),
                color: [
                    b.SrcBlend.0 as u32,
                    b.DestBlend.0 as u32,
                    b.BlendOp.0 as u32,
                ],
                alpha: [
                    b.SrcBlendAlpha.0 as u32,
                    b.DestBlendAlpha.0 as u32,
                    b.BlendOpAlpha.0 as u32,
                ],
                write_mask: b.RenderTargetWriteMask,
                logic: b.LogicOpEnable.as_bool().then_some(b.LogicOp.0 as u32),
            },
        ));
    }
    let mut locations = signature(&vs.dxil)?;
    let mut offsets = HashMap::<u32, u32>::new();
    let mut inputs = Vec::new();
    for (e, name) in g.inputs.iter().zip(&g.names) {
        let dxgi = e.Format.0 as u32;
        let bytes = if matches!(dxgi, 6..=8) {
            12
        } else {
            victory_formats::texture::format(dxgi)
                .context("vertex-format")?
                .bytes
        };
        let end = offsets.entry(e.InputSlot).or_default();
        let offset = if e.AlignedByteOffset == u32::MAX {
            end.next_multiple_of(bytes.min(4))
        } else {
            e.AlignedByteOffset
        };
        *end = offset
            .checked_add(bytes)
            .context("vertex offset overflow")?;
        let Some((location, numeric)) =
            locations.remove(&(name.to_str()?.to_ascii_uppercase(), e.SemanticIndex))
        else {
            continue;
        }; // Unused in this vertex program.
        ensure!(
            victory_vulkan::formats::numeric(dxgi) == numeric,
            "vertex-component-type"
        );
        ensure!(matches!(e.InputSlotClass.0, 0 | 1), "input-slot-class");
        inputs.push(VertexElement {
            location,
            slot: e.InputSlot,
            dxgi,
            offset,
            instance: e.InputSlotClass.0 == 1,
            step: e.InstanceDataStepRate,
        });
    }
    ensure!(locations.is_empty(), "unbound vertex shader input");
    let face = |f: D3D12_DEPTH_STENCILOP_DESC| StencilFace {
        fail: f.StencilFailOp.0 as u32,
        depth_fail: f.StencilDepthFailOp.0 as u32,
        pass: f.StencilPassOp.0 as u32,
        compare: f.StencilFunc.0 as u32,
    };
    Ok(GraphicsDesc {
        colors,
        inputs,
        depth_format: g.depth_format.0 as u32,
        depth_test: d.DepthEnable.as_bool(),
        depth_write: d.DepthWriteMask.0 == 1,
        depth_compare: d.DepthFunc.0 as u32,
        bounds: g.depth_bounds,
        strip_cut: g.strip_cut.0 as u32,
        stencil: d.StencilEnable.as_bool(),
        stencil_read: d.StencilReadMask,
        stencil_write: d.StencilWriteMask,
        front: face(d.FrontFace),
        back: face(d.BackFace),
        fill: r.FillMode.0 as u32,
        cull: r.CullMode.0 as u32,
        front_ccw: r.FrontCounterClockwise.as_bool(),
        depth_clip: r.DepthClipEnable.as_bool(),
        depth_bias: r.DepthBias,
        slope_bias: r.SlopeScaledDepthBias,
        bias_clamp: r.DepthBiasClamp,
        samples: g.samples.Count,
        sample_mask: g.sample_mask,
        alpha_to_coverage: g.blend.AlphaToCoverageEnable.as_bool(),
        topology_type: g.topology.0 as u32,
        conservative: r.ConservativeRaster.0 != 0,
    })
}
#[derive(Clone)]
pub(super) struct ShaderStage {
    raw: Arc<[address::Access]>,
    host: Arc<HostShader>,
    reads: Arc<[TableRead]>,
}
fn compiled(shared: &Shader, kind: victory_shader::HwStage) -> Result<ShaderStage> {
    let cached = shared
        .direct_stage
        .get_or_init(|| {
            let compile = || -> Result<ShaderStage> {
                let host = emit::translate(&shared.container)?;
                let (used, raw) = reads(&shared.container, host.stage)?;
                let directory = host
                    .user_data
                    .iter()
                    .any(|u| u.root == victory_shader::RootType::Other(emit::USER_MEMORY_BASE));
                ensure!(
                    directory == !raw.is_empty(),
                    "unproved-raw-address-directory"
                );
                Ok(ShaderStage {
                    host: Arc::new(host),
                    reads: used.into(),
                    raw: raw.into(),
                })
            };
            compile().map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|s| anyhow::anyhow!("{s}"))?;
    ensure!(
        cached.host.stage == kind,
        "shader container does not match stream stage"
    );
    Ok(cached.clone())
}

/// The root signature a pipeline is planned against.
#[derive(Clone, Copy)]
pub(crate) enum Rooted<'a> {
    /// The one the title gave (none: no root signature subobject).
    Given(Option<&'a crate::root::vulkan::Layout>),
    /// Not known (the offline [`census`] of a pipeline whose containers hold no root
    /// signature): what depends on it is not checked.
    Unknown,
}
fn sized(reads: Arc<[TableRead]>, root: Rooted<'_>) -> Result<Arc<[TableRead]>> {
    if !reads.iter().any(|r| r.index.is_some()) {
        return Ok(reads);
    }
    let root = match root {
        Rooted::Given(root) => root.context("dynamic-table-needs-root-signature")?,
        Rooted::Unknown => return Ok(reads),
    };
    let mut reads = reads.to_vec();
    for r in &mut reads {
        if r.index.is_some() {
            (r.first, r.end) = root.span(r)?;
        }
    }
    Ok(reads.into())
}
fn decode(shaders: &[Arc<Shader>], g: GraphicsState, seen: u32, root: Rooted<'_>) -> Result<Plan> {
    let stage = |name: &str, kind| -> Result<ShaderStage> {
        let code = shaders
            .iter()
            .find(|s| s.stage == name)
            .context("missing pipeline shader")?;
        compiled(code, kind)
    };
    let layout = match root {
        Rooted::Given(layout) => layout,
        Rooted::Unknown => None,
    };
    if seen & (1 << 6) != 0 {
        // Graphics state beside a compute program is ignored, as on the reference host;
        // another program is not.
        ensure!(
            seen & ((0b11_1110) | (1 << 23) | (1 << 24)) == 0,
            "mixed-compute-stream"
        );
        let mut s = stage("compute", victory_shader::HwStage::Cs)?;
        s.reads = sized(s.reads, root)?;
        if let Some(layout) = layout {
            layout.check(&s.host, &s.reads)?;
        }
        crate::vulkan::runtime::bind::table_layout(&s.reads)?;
        return Ok(Plan::Compute {
            name: names(shaders),
            root: layout.map(|r| r.key),
            shader: s.host,
            reads: s.reads,
            raw: s.raw,
        });
    }
    let mut v = stage("vertex", victory_shader::HwStage::Vs)?;
    let mut p = stage("pixel", victory_shader::HwStage::Ps)?;
    v.reads = sized(v.reads, root)?;
    p.reads = sized(p.reads, root)?;
    if let Some(layout) = layout {
        layout.check(&v.host, &v.reads)?;
        layout.check(&p.host, &p.reads)?;
    }
    crate::vulkan::runtime::bind::table_layout(&v.reads)?;
    crate::vulkan::runtime::bind::table_layout(&p.reads)?;
    Ok(Plan::Graphics {
        name: names(shaders),
        state: state(g, &v.host)?,
        vertex: v.host,
        pixel: p.host,
        vertex_reads: v.reads,
        pixel_reads: p.reads,
        root: layout.map(|r| r.key),
    })
}
/// What this host makes of a pipeline the title creates: its plan, or why it is left out.
/// Shared by [`create`] and the offline [`census`].
///
/// Left out, as the reference host leaves them out or cannot run them either:
/// - `left-out`: a shader named in `VICTORY_LEAVE_OUT` (the played set names the decal heap's
///   defragmentation and the heat haze);
/// - `left-out: <why>`: what else the reference host leaves out (`make.rs`, `left_out`): with
///   the structure builder off, the ray-tracing hit resolve (`CS_RaytracingResolve`, unless
///   `VICTORY_RT_RESOLVE=1`) and, with `VICTORY_RAYS_MISS=1`, the skinning for rays; the passes
///   `VICTORY_RT_SKIP_DEAD`, `VICTORY_RT_SKIP_GATHER_COPY`, `VICTORY_ACTIVATE_RAYS=0` and
///   `VICTORY_WATER_LIGHT=0` name;
/// - `structure-builder-off`: a program of the console's ray-tracing structure builder
///   (`XboxBvhBuilder.dll`, a compute program whose root parameters are spilled to memory). The
///   reference host creates these and drops every dispatch of theirs unless
///   `VICTORY_BVH_BUILDER=1` (`draw.rs`, `builder_runs`); this host has no builder at all;
/// - `unsupported-stage-<stage>`: a hull, domain, geometry, amplification or mesh program.
///
/// Anything else is the reason [`decode`] gives.
pub(crate) fn plan_for(shaders: &[Arc<Shader>], g: GraphicsState, seen: u32, root: Rooted<'_>) -> Result<Plan, String> {
    if super::make::named_left_out(shaders) {
        return Err("left-out".into());
    }
    if let Some(why) = super::make::left_out(shaders) {
        return Err(format!("left-out: {why}"));
    }
    if let Some(s) = shaders.iter().find(|s| !matches!(s.stage, "vertex" | "pixel" | "compute")) {
        return Err(format!("unsupported-stage-{}", s.stage));
    }
    if super::of_builder(shaders) {
        return Err("structure-builder-off".into());
    }
    decode(shaders, g, seen, root).map_err(|e| e.to_string())
}
/// A pipeline's shaders as diagnostics name them: `<stage>:<hash>` joined by `+`, with the
/// hashes the log and `VICTORY_LEAVE_OUT` use.
pub(crate) fn names(shaders: &[Arc<Shader>]) -> Arc<str> {
    shaders
        .iter()
        .map(|s| format!("{}:{}", s.stage, s.hash))
        .collect::<Vec<_>>()
        .join("+")
        .into()
}
/// A pipeline for the title. It always gets one, as on the reference host (which hands out a
/// pipeline for every stream it walks and drops the draws of one it cannot translate): a
/// failed creation stops the title at its own breakpoint or C++ exception (title run 5,
/// 2026-12-06). A pipeline this host cannot make has no plan; the refusal is counted under its
/// reason (`why`, a stream refusal, or `pipeline/<reason>` from [`plan_for`], or
/// `prepare/<reason>`), and its draws and dispatches are left out and counted
/// (`list/draw-without-pipeline`, `list/dispatch-without-pipeline`).
pub(super) fn create(
    shaders: Vec<Arc<Shader>>,
    g: GraphicsState,
    seen: u32,
    root: This,
    why: Option<String>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let _site = crate::vulkan::diag::scope(|s| {
        s.command = Some(crate::vulkan::diag::Command::Pipeline);
        s.pipeline = (!shaders.is_empty()).then(|| names(&shaders));
        s.queue = None;
        s.token = 0;
    });
    let plan = match why {
        Some(why) => {
            crate::vulkan::refused(why);
            None
        }
        None => match plan_for(&shaders, g, seen, Rooted::Given(crate::root::vulkan::layout(root).as_deref())) {
            Ok(plan) => {
                let plan = Arc::new(plan);
                match crate::vulkan::runtime::prepare(plan.clone()) {
                    Ok(()) => Some(plan),
                    Err(e) => {
                        crate::vulkan::report_error("prepare", &e);
                        None
                    }
                }
            }
            Err(e) => {
                crate::vulkan::refused(format!("pipeline/{e}"));
                None
            }
        },
    };
    object::hand_out(
        object::PIPELINE,
        Box::new(Pso {
            object: Object::new(&METHODS),
            packet: [0; 8],
            plan,
        }),
        iid,
        &PIPELINE_IIDS,
        out,
    )
}

impl Plan {
    /// Its shaders ([`names`]).
    pub(crate) fn name(&self) -> Arc<str> {
        match self {
            Self::Graphics { name, .. } | Self::Compute { name, .. } => name.clone(),
        }
    }
    pub(crate) fn root_check(&self, bound: Option<&crate::root::vulkan::Layout>) -> Result<()> {
        let expected = match self {
            Self::Graphics { root, .. } | Self::Compute { root, .. } => root,
        };
        if let Some(key) = expected {
            ensure!(
                bound.is_some_and(|r| r.key == *key),
                "pipeline-root-signature-mismatch"
            );
            // The same serialized layout was checked during PSO creation.
            return Ok(());
        }
        if let Some(r) = bound {
            match self {
                Self::Graphics {
                    vertex,
                    pixel,
                    vertex_reads,
                    pixel_reads,
                    ..
                } => {
                    r.check(vertex, vertex_reads)?;
                    r.check(pixel, pixel_reads)?;
                }
                Self::Compute { shader, reads, .. } => r.check(shader, reads)?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use victory_shader::resource::BvhNodes;

    #[test]
    fn stream_options_the_reference_host_ignores_are_taken() {
        let data = [0u64; 8];
        let mut s = Stream::default();
        // Node mask 2, flags 1, a cached blob, view instancing, stream output.
        for kind in [18, 20, 19, 22, 7] {
            unsafe { s.check(kind, data.as_ptr().cast()) };
        }
        assert!(s.why.is_none(), "{:?}", s.why);
        unsafe { s.check(18, data.as_ptr().cast()) };
        assert_eq!(s.why.as_deref(), Some("pipeline-stream-layout"), "a subobject twice");
        let mut s = Stream::default();
        s.unknown(105);
        s.truncated();
        assert_eq!(s.why.as_deref(), Some("pipeline-subobject-105"), "the first reason is kept");
    }

    #[test]
    fn other_stages_are_left_out() {
        let mesh = super::super::shader("mesh", b"stage-test mesh");
        let pixel = super::super::shader("pixel", b"stage-test pixel");
        let why = plan_for(&[mesh, pixel], GraphicsState::default(), 1 << 2, Rooted::Unknown).err();
        assert_eq!(why.as_deref(), Some("unsupported-stage-mesh"));
    }

    #[test]
    fn node_tests_run_only_as_misses_on_title_memory() {
        let memory = BvhNodes::Memory { word1: 0, word3: 0 };
        assert!(node_tests_run([], false), "no node test");
        assert!(!node_tests_run([memory], false), "a walk is refused");
        assert!(node_tests_run([memory, memory], true), "misses read nothing");
        assert!(!node_tests_run([BvhNodes::Resource], true), "a table's descriptor is still bound");
        assert!(!node_tests_run([memory, BvhNodes::Resource], true));
    }
}
