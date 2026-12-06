//! Owned PSO data, after the console parser has consumed the pointer-bearing stream.
use super::{
    Compiler,
    formats::{aspects, format},
};
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct VertexElement {
    pub location: u32,
    pub slot: u32,
    pub dxgi: u32,
    pub offset: u32,
    pub instance: bool,
    pub step: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blend {
    pub enabled: bool,
    pub color: [u32; 3],
    pub alpha: [u32; 3],
    pub write_mask: u8,
    pub logic: Option<u32>,
}
impl Default for Blend {
    fn default() -> Self {
        Self {
            enabled: false,
            color: [2, 1, 1],
            alpha: [2, 1, 1],
            write_mask: 15,
            logic: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StencilFace {
    pub fail: u32,
    pub depth_fail: u32,
    pub pass: u32,
    pub compare: u32,
}
impl Default for StencilFace {
    fn default() -> Self {
        Self {
            fail: 1,
            depth_fail: 1,
            pass: 1,
            compare: 8,
        }
    }
}

#[derive(Clone, Debug)]
pub struct GraphicsDesc {
    pub inputs: Vec<VertexElement>,
    pub colors: Vec<(u32, Blend)>,
    pub depth_format: u32,
    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_compare: u32,
    pub bounds: bool,
    pub strip_cut: u32,
    pub stencil: bool,
    pub stencil_read: u8,
    pub stencil_write: u8,
    pub front: StencilFace,
    pub back: StencilFace,
    pub fill: u32,
    pub cull: u32,
    pub front_ccw: bool,
    pub depth_clip: bool,
    pub depth_bias: i32,
    pub slope_bias: f32,
    pub bias_clamp: f32,
    pub samples: u32,
    pub sample_mask: u32,
    pub alpha_to_coverage: bool,
    pub topology_type: u32,
    /// D3D12's conservative rasterization: every pixel the primitive touches is covered
    /// (overestimation, `VK_EXT_conservative_rasterization`).
    pub conservative: bool,
}
impl Default for GraphicsDesc {
    fn default() -> Self {
        Self {
            inputs: vec![],
            colors: vec![],
            depth_format: 0,
            depth_test: false,
            depth_write: false,
            depth_compare: 2,
            bounds: false,
            strip_cut: 0,
            stencil: false,
            stencil_read: 255,
            stencil_write: 255,
            front: StencilFace::default(),
            back: StencilFace::default(),
            fill: 3,
            cull: 3,
            front_ccw: false,
            depth_clip: true,
            depth_bias: 0,
            slope_bias: 0.,
            bias_clamp: 0.,
            samples: 1,
            sample_mask: u32::MAX,
            alpha_to_coverage: false,
            topology_type: 3,
            conservative: false,
        }
    }
}

pub(super) struct Baked {
    pub desc: GraphicsDesc,
    pub bindings: Vec<vk::VertexInputBindingDescription>,
    pub attributes: Vec<vk::VertexInputAttributeDescription>,
    pub formats: Vec<vk::Format>,
    pub depth: vk::Format,
    pub stencil: vk::Format,
    pub samples: vk::SampleCountFlags,
    pub blends: Vec<vk::PipelineColorBlendAttachmentState>,
    pub logic: Option<vk::LogicOp>,
    pub compare: vk::CompareOp,
    pub front: vk::StencilOpState,
    pub back: vk::StencilOpState,
    pub fill: vk::PolygonMode,
    pub cull: vk::CullModeFlags,
    pub topology: vk::PrimitiveTopology,
}

fn blend_factor(n: u32, alpha: bool) -> Option<vk::BlendFactor> {
    use vk::BlendFactor as B;
    Some(match n {
        1 => B::ZERO,
        2 => B::ONE,
        3 => B::SRC_COLOR,
        4 => B::ONE_MINUS_SRC_COLOR,
        5 => B::SRC_ALPHA,
        6 => B::ONE_MINUS_SRC_ALPHA,
        7 => B::DST_ALPHA,
        8 => B::ONE_MINUS_DST_ALPHA,
        9 => B::DST_COLOR,
        10 => B::ONE_MINUS_DST_COLOR,
        11 => B::SRC_ALPHA_SATURATE,
        14 if alpha => B::CONSTANT_ALPHA,
        15 if alpha => B::ONE_MINUS_CONSTANT_ALPHA,
        14 => B::CONSTANT_COLOR,
        15 => B::ONE_MINUS_CONSTANT_COLOR,
        _ => return None,
    })
}
fn equation(
    parts: [u32; 3],
    alpha: bool,
) -> Result<(vk::BlendFactor, vk::BlendFactor, vk::BlendOp)> {
    ensure!((1..=5).contains(&parts[2]), "invalid blend operation");
    Ok((
        blend_factor(parts[0], alpha).context("unsupported source blend factor")?,
        blend_factor(parts[1], alpha).context("unsupported destination blend factor")?,
        vk::BlendOp::from_raw(parts[2] as i32 - 1),
    ))
}
fn comparison(n: u32) -> Result<vk::CompareOp> {
    ensure!((1..=8).contains(&n), "invalid comparison");
    Ok(vk::CompareOp::from_raw(n as i32 - 1))
}
fn face(face: StencilFace, read: u8, write: u8) -> Result<vk::StencilOpState> {
    let op = |n| {
        // The console numbers invert before wrapping increment/decrement.
        [
            vk::StencilOp::KEEP,
            vk::StencilOp::ZERO,
            vk::StencilOp::REPLACE,
            vk::StencilOp::INCREMENT_AND_CLAMP,
            vk::StencilOp::DECREMENT_AND_CLAMP,
            vk::StencilOp::INVERT,
            vk::StencilOp::INCREMENT_AND_WRAP,
            vk::StencilOp::DECREMENT_AND_WRAP,
        ]
        .get((n as usize).wrapping_sub(1))
        .copied()
        .context("invalid stencil operation")
    };
    Ok(vk::StencilOpState::default()
        .fail_op(op(face.fail)?)
        .depth_fail_op(op(face.depth_fail)?)
        .pass_op(op(face.pass)?)
        .compare_op(comparison(face.compare)?)
        .compare_mask(read.into())
        .write_mask(write.into()))
}

impl Compiler {
    pub(super) fn bake_state(&mut self, d: GraphicsDesc) -> Result<Baked> {
        let lim = self.device.props.limits;
        if d.bounds && !self.caps.depth_bounds {
            return Err(self.unsupported("depth-bounds"));
        }
        ensure!(d.strip_cut <= 2, "invalid strip restart value");
        ensure!(
            d.colors.len() <= lim.max_color_attachments as usize,
            "too many render targets"
        );
        if d.colors.len() > 1
            && d.colors.windows(2).any(|x| x[0].1 != x[1].1)
            && !self.caps.independent_blend
        {
            return Err(self.unsupported("independent-blend"));
        }
        let mut blends = Vec::new();
        let mut formats = Vec::new();
        let requested_logic = d.colors.first().and_then(|(_, b)| b.logic);
        if d.colors.iter().any(|(_, b)| b.logic != requested_logic) {
            return Err(self.unsupported("independent-logic-op"));
        }
        if requested_logic.is_some() && !self.caps.logic_op {
            return Err(self.unsupported("logic-op"));
        }
        // Vulkan and D3D list the same operations in different orders.
        use vk::LogicOp as L;
        let logic = requested_logic
            .map(|n| {
                [
                    L::CLEAR,
                    L::SET,
                    L::COPY,
                    L::COPY_INVERTED,
                    L::NO_OP,
                    L::INVERT,
                    L::AND,
                    L::NAND,
                    L::OR,
                    L::NOR,
                    L::XOR,
                    L::EQUIVALENT,
                    L::AND_REVERSE,
                    L::AND_INVERTED,
                    L::OR_REVERSE,
                    L::OR_INVERTED,
                ]
                .get(n as usize)
                .copied()
                .context("invalid logic operation")
            })
            .transpose()?;

        for &(dxgi, b) in &d.colors {
            let Some(f) = format(dxgi) else {
                return Err(self.unsupported("color-image-format"));
            };
            let flags = unsafe {
                self.device
                    .instance
                    .raw
                    .get_physical_device_format_properties(self.device.physical, f)
            }
            .optimal_tiling_features;
            if !flags.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT) {
                return Err(self.unsupported("color-image-usage"));
            }
            if b.enabled && !flags.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND) {
                return Err(self.unsupported("attachment-blend"));
            }
            ensure!(
                !(b.enabled && b.logic.is_some()),
                "blending and logic op both enabled"
            );
            let mut desc = vk::PipelineColorBlendAttachmentState::default().color_write_mask(
                vk::ColorComponentFlags::from_raw(u32::from(b.write_mask) & 15),
            );
            if b.enabled {
                let (Ok((src, dst, op)), Ok((sa, da, oa))) =
                    (equation(b.color, false), equation(b.alpha, true))
                else {
                    return Err(self.unsupported("blend-equation"));
                };
                desc = desc
                    .blend_enable(true)
                    .src_color_blend_factor(src)
                    .dst_color_blend_factor(dst)
                    .color_blend_op(op)
                    .src_alpha_blend_factor(sa)
                    .dst_alpha_blend_factor(da)
                    .alpha_blend_op(oa);
            }
            formats.push(f);
            blends.push(desc);
        }
        let depth = if d.depth_format == 0 {
            vk::Format::UNDEFINED
        } else {
            format(d.depth_format)
                .filter(|f| aspects(*f).contains(vk::ImageAspectFlags::DEPTH))
                .context("invalid depth target")?
        };
        let stencil = if aspects(depth).contains(vk::ImageAspectFlags::STENCIL) {
            depth
        } else {
            vk::Format::UNDEFINED
        };
        ensure!(
            !d.stencil || stencil != vk::Format::UNDEFINED,
            "stencil enabled without stencil target"
        );
        let fill = match d.fill {
            3 => vk::PolygonMode::FILL,
            2 if self.caps.non_solid => vk::PolygonMode::LINE,
            2 => return Err(self.unsupported("wireframe")),
            _ => anyhow::bail!("invalid fill mode"),
        };
        if !d.depth_clip && !self.caps.depth_clamp {
            return Err(self.unsupported("depth-clamp"));
        }
        if d.conservative && !self.caps.conservative {
            return Err(self.unsupported("conservative-raster"));
        }
        // Constant depth bias in D3D units depends on the depth format, particularly for floating point.
        if d.depth_bias != 0 {
            return Err(self.unsupported("depth-bias"));
        }
        ensure!(
            d.slope_bias.is_finite() && d.bias_clamp.is_finite(),
            "invalid slope bias"
        );
        if d.bias_clamp != 0. && !self.caps.bias_clamp {
            return Err(self.unsupported("depth-bias-clamp"));
        }
        let cull = match d.cull {
            1 => vk::CullModeFlags::NONE,
            2 => vk::CullModeFlags::FRONT,
            3 => vk::CullModeFlags::BACK,
            _ => anyhow::bail!("invalid cull mode"),
        };
        let topology = match d.topology_type {
            1 => vk::PrimitiveTopology::POINT_LIST,
            2 => vk::PrimitiveTopology::LINE_LIST,
            3 | 19 | 32 => vk::PrimitiveTopology::TRIANGLE_LIST,
            _ => return Err(self.unsupported("primitive-topology-class")),
        };
        ensure!(
            [1, 2, 4, 8, 16, 32].contains(&d.samples),
            "invalid sample count"
        );
        let samples = vk::SampleCountFlags::from_raw(d.samples);
        for f in formats
            .iter()
            .copied()
            .chain((depth != vk::Format::UNDEFINED).then_some(depth))
        {
            let usage = if f == depth {
                vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
            } else {
                vk::ImageUsageFlags::COLOR_ATTACHMENT
            };
            let support = unsafe {
                self.device
                    .instance
                    .raw
                    .get_physical_device_image_format_properties(
                        self.device.physical,
                        f,
                        vk::ImageType::TYPE_2D,
                        vk::ImageTiling::OPTIMAL,
                        usage,
                        vk::ImageCreateFlags::empty(),
                    )
            };
            if !support.is_ok_and(|p| p.sample_counts.contains(samples)) {
                return Err(self.unsupported("attachment-sample-count"));
            }
        }
        let mut slots = BTreeMap::new();
        let mut attrs = Vec::new();
        for e in &d.inputs {
            ensure!(
                e.slot < lim.max_vertex_input_bindings
                    && e.location < lim.max_vertex_input_attributes
                    && e.offset <= lim.max_vertex_input_attribute_offset,
                "vertex input exceeds limits"
            );
            let Some(f) = format(e.dxgi) else {
                return Err(self.unsupported("vertex-format"));
            };
            if !unsafe {
                self.device
                    .instance
                    .raw
                    .get_physical_device_format_properties(self.device.physical, f)
            }
            .buffer_features
            .contains(vk::FormatFeatureFlags::VERTEX_BUFFER)
            {
                return Err(self.unsupported("vertex-format"));
            }
            if e.instance && e.step != 1 {
                return Err(self.unsupported("vertex-instance-divisor"));
            }
            let rate = if e.instance {
                vk::VertexInputRate::INSTANCE
            } else {
                vk::VertexInputRate::VERTEX
            };
            ensure!(
                slots.insert(e.slot, rate).is_none_or(|r| r == rate),
                "inconsistent input slot rate"
            );
            ensure!(
                !attrs
                    .iter()
                    .any(|a: &vk::VertexInputAttributeDescription| a.location == e.location),
                "duplicate input location"
            );
            attrs.push(
                vk::VertexInputAttributeDescription::default()
                    .location(e.location)
                    .binding(e.slot)
                    .format(f)
                    .offset(e.offset),
            );
        }
        let bindings = slots
            .into_iter()
            .map(|(slot, rate)| {
                vk::VertexInputBindingDescription::default()
                    .binding(slot)
                    .input_rate(rate)
            })
            .collect();
        let compare = if d.depth_test {
            comparison(d.depth_compare)?
        } else {
            vk::CompareOp::ALWAYS
        };
        let (front, back) = if d.stencil {
            (
                face(d.front, d.stencil_read, d.stencil_write)?,
                face(d.back, d.stencil_read, d.stencil_write)?,
            )
        } else {
            Default::default()
        };
        Ok(Baked {
            desc: d,
            bindings,
            attributes: attrs,
            formats,
            depth,
            stencil,
            samples,
            blends,
            logic,
            compare,
            front,
            back,
            fill,
            cull,
            topology,
        })
    }
}
