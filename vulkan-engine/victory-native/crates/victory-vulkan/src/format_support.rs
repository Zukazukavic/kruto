//! Format and sample queries use the same image usage as the allocation path.
use super::{Host, formats, vk};

#[derive(Default, Clone, Copy)]
pub struct FormatSupport {
    pub vertex: bool,
    pub texture_2d: bool,
    pub sampled: bool,
    pub filtered: bool,
    pub color: bool,
    pub blend: bool,
    pub depth: bool,
    pub samples: u32,
}

impl Host {
    pub fn format_support(&self, dxgi: u32) -> FormatSupport {
        let Some(f) = formats::format(dxgi) else {
            return Default::default();
        };
        let instance = &self.device.instance.raw;
        let physical = self.device.physical;
        let p = unsafe { instance.get_physical_device_format_properties(physical, f) };
        let flags = p.optimal_tiling_features;
        let color = flags.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT);
        let depth = flags.contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT);
        let sampled = flags.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE);
        let mut usage = vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST;
        if color {
            usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
        }
        if depth {
            usage |= vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT;
        }
        let props = unsafe {
            instance.get_physical_device_image_format_properties(
                physical,
                f,
                vk::ImageType::TYPE_2D,
                vk::ImageTiling::OPTIMAL,
                usage,
                super::texture_views::image_flags(dxgi, false),
            )
        };
        let texture_2d = props.is_ok() && (self.caps.bc || !matches!(dxgi,70..=84|94..=99));
        FormatSupport {
            vertex: p
                .buffer_features
                .contains(vk::FormatFeatureFlags::VERTEX_BUFFER),
            texture_2d,
            sampled: sampled && texture_2d,
            filtered: texture_2d
                && flags.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR),
            color: texture_2d && color,
            blend: texture_2d && flags.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND),
            depth: texture_2d && depth,
            samples: if texture_2d {
                props.unwrap().sample_counts.as_raw()
            } else {
                0
            },
        }
    }
}
