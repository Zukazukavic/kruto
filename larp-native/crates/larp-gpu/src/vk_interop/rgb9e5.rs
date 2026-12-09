//! RGB9E5 egress for Vulkan SR providers. Share a Pipeline on one device;
//! reserve a Target per *recording* (not per submitted frame). Between begin
//! and finish the provider writes `image`/`view` as an RGBA16F UAV in GENERAL.
//! The caller brackets the destination in TRANSFER_DST_OPTIMAL and retains
//! the target, descriptors and destination through list retirement/resubmit.
use super::Device;
use crate::release_scope::Owner;
use ash::vk;
use std::sync::Arc;

pub(crate) const FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;
const COMPUTE: vk::PipelineStageFlags = vk::PipelineStageFlags::COMPUTE_SHADER;
const TRANSFER: vk::PipelineStageFlags = vk::PipelineStageFlags::TRANSFER;
fn range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1)
}
pub(crate) struct Pipeline {
    dev: Arc<Device>,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}
const TYPES: [vk::DescriptorType; 2] = [
    vk::DescriptorType::SAMPLED_IMAGE,
    vk::DescriptorType::STORAGE_BUFFER,
];
struct Module(Arc<Device>, vk::ShaderModule);
impl Drop for Module {
    fn drop(&mut self) {
        #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
        crate::gputest::witness("RGB9E5 shader module destruction");
        unsafe { self.0.device.destroy_shader_module(self.1, None) }
    }
}
impl Pipeline {
    pub fn new(dev: Arc<Device>) -> Result<Owner<Self>, vk::Result> {
        Owner::try_init(Self {
            dev,
            set_layout: Default::default(),
            layout: Default::default(),
            pipeline: Default::default(),
        }, Self::init)
    }

    fn init(&mut self) -> Result<(), vk::Result> {
        let d = &self.dev.device;
        let bindings = [0, 1].map(|i| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(i)
                .descriptor_type(TYPES[i as usize])
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
        });
        unsafe {
            self.set_layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            self.layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&[self.set_layout]),
                None,
            )?;
            let code = ash::util::read_spv(&mut std::io::Cursor::new(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/rgb9e5.spv"
            ))))
            .expect("DXC SPIR-V");
            let module =
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?;
            let module = Owner::from(Module(self.dev.clone(), module));
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .module(module.1)
                .name(c"main")
                .stage(vk::ShaderStageFlags::COMPUTE);
            let result = d.create_compute_pipelines(
                vk::PipelineCache::null(),
                &[vk::ComputePipelineCreateInfo::default()
                    .stage(stage)
                    .layout(self.layout)],
                None,
            );
            self.pipeline = result.map_err(|(partial, e)| {
                // One create-info: take its (possibly null) rollback handle.
                self.pipeline = partial.into_iter().next().unwrap_or_default();
                e
            })?[0];
        }
        Ok(())
    }
}
impl Drop for Pipeline {
    fn drop(&mut self) {
        #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
        crate::gputest::witness("RGB9E5 pipeline destruction");
        unsafe {
            let d = &self.dev.device;
            d.destroy_pipeline(self.pipeline, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}
pub(crate) struct Target {
    p: Arc<Owner<Pipeline>>,
    pub size: [u32; 2],
    pub image: vk::Image,
    pub view: vk::ImageView,
    buffer: vk::Buffer,
    memory: [vk::DeviceMemory; 2],
    pub allocated_bytes: u64,
    pool: vk::DescriptorPool,
    set: vk::DescriptorSet,
}
impl Target {
    pub fn new(p: Arc<Owner<Pipeline>>, size: [u32; 2]) -> Result<Owner<Self>, vk::Result> {
        Owner::try_init(Self {
            p,
            size,
            image: Default::default(),
            view: Default::default(),
            buffer: Default::default(),
            memory: Default::default(),
            allocated_bytes: 0,
            pool: Default::default(),
            set: Default::default(),
        }, Self::init)
    }

    fn init(&mut self) -> Result<(), vk::Result> {
        let size = self.size;
        let dev = &self.p.dev;
        let d = &dev.device;
        let bytes = u64::from(size[0]) * u64::from(size[1]) * 4;
        unsafe {
            let limits = dev
                .instance
                .get_physical_device_properties(dev.physical)
                .limits;
            if bytes == 0 || bytes > limits.max_storage_buffer_range.into() {
                return Err(vk::Result::ERROR_FEATURE_NOT_PRESENT);
            }
            self.image = d.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(FORMAT)
                    .extent(self.extent())
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED),
                None,
            )?;
            self.buffer = d.create_buffer(
                &vk::BufferCreateInfo::default().size(bytes).usage(
                    vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::STORAGE_BUFFER,
                ),
                None,
            )?;
            let props = dev
                .instance
                .get_physical_device_memory_properties(dev.physical);
            for (i, (req, mut dedicated)) in [
                (
                    d.get_image_memory_requirements(self.image),
                    vk::MemoryDedicatedAllocateInfo::default().image(self.image),
                ),
                (
                    d.get_buffer_memory_requirements(self.buffer),
                    vk::MemoryDedicatedAllocateInfo::default().buffer(self.buffer),
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let index = (0..props.memory_type_count)
                    .find(|j| {
                        req.memory_type_bits & (1 << j) != 0
                            && props.memory_types[*j as usize]
                                .property_flags
                                .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                    })
                    .ok_or(vk::Result::ERROR_FEATURE_NOT_PRESENT)?;
                self.allocated_bytes += req.size;
                self.memory[i] = d.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .memory_type_index(index)
                        .allocation_size(req.size)
                        .push_next(&mut dedicated),
                    None,
                )?;
            }
            d.bind_image_memory(self.image, self.memory[0], 0)?;
            d.bind_buffer_memory(self.buffer, self.memory[1], 0)?;
            self.view = d.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(self.image)
                    .format(FORMAT)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .subresource_range(range()),
                None,
            )?;
            let sizes = TYPES.map(|ty| vk::DescriptorPoolSize {
                ty,
                descriptor_count: 1,
            });
            self.pool = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&sizes),
                None,
            )?;
            self.set = d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.pool)
                    .set_layouts(&[self.p.set_layout]),
            )?[0];
            let img = [vk::DescriptorImageInfo::default()
                .image_view(self.view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let buf = [vk::DescriptorBufferInfo::default()
                .buffer(self.buffer)
                .range(bytes)];
            let write = vk::WriteDescriptorSet::default().dst_set(self.set);
            d.update_descriptor_sets(
                &[
                    write
                        .dst_binding(0)
                        .descriptor_type(TYPES[0])
                        .image_info(&img),
                    write
                        .dst_binding(1)
                        .descriptor_type(TYPES[1])
                        .buffer_info(&buf),
                ],
                &[],
            );
        }
        Ok(())
    }
    fn extent(&self) -> vk::Extent3D {
        vk::Extent3D {
            width: self.size[0],
            height: self.size[1],
            depth: 1,
        }
    }
    pub fn begin(&self, cmd: vk::CommandBuffer) {
        let b = vk::ImageMemoryBarrier::default()
            .image(self.image)
            .subresource_range(range())
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::GENERAL)
            .dst_access_mask(vk::AccessFlags::SHADER_WRITE);
        unsafe {
            self.p.dev.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::ALL_COMMANDS,
                COMPUTE,
                Default::default(),
                &[],
                &[],
                &[b],
            );
        }
    }
    pub fn finish(&self, cmd: vk::CommandBuffer, dst: vk::Image) {
        let d = &self.p.dev.device;
        let b = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::SHADER_WRITE);
        unsafe {
            d.cmd_pipeline_barrier(
                cmd,
                COMPUTE,
                COMPUTE,
                Default::default(),
                &[b.dst_access_mask(vk::AccessFlags::SHADER_READ)],
                &[],
                &[],
            );
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.p.pipeline);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.p.layout,
                0,
                &[self.set],
                &[],
            );
            d.cmd_dispatch(cmd, self.size[0].div_ceil(8), self.size[1].div_ceil(8), 1);
            d.cmd_pipeline_barrier(
                cmd,
                COMPUTE,
                TRANSFER,
                Default::default(),
                &[b.dst_access_mask(vk::AccessFlags::TRANSFER_READ)],
                &[],
                &[],
            );
            let copy = vk::BufferImageCopy::default()
                .image_extent(self.extent())
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                );
            d.cmd_copy_buffer_to_image(
                cmd,
                self.buffer,
                dst,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[copy],
            );
        }
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
        crate::gputest::witness("RGB9E5 target destruction");
        unsafe {
            let d = &self.p.dev.device;
            d.destroy_descriptor_pool(self.pool, None);
            d.destroy_image_view(self.view, None);
            d.destroy_image(self.image, None);
            d.destroy_buffer(self.buffer, None);
            for m in self.memory {
                d.free_memory(m, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn shader_pack_rounds_fp16_channels_and_saturates_independently() {
        unsafe extern "C" {
            fn larp_test_pack_rgb9e5(r: f32, g: f32, b: f32) -> u32;
        }
        let small = 2f32.powi(-24);
        for (c, e, m) in [
            ([0.; 3], 0, [0, 0, 0]),
            ([small, 2. * small, 3. * small], 0, [1, 2, 3]),
            ([-2., f32::NAN, 1.], 16, [0, 0, 256]),
            ([65408., 65504., 128.], 31, [511, 511, 1]),
            ([0.99951171875, 0.5, 0.25], 16, [256, 128, 64]),
            ([12., 3., 1.], 19, [384, 96, 32]),
        ] {
            let w = unsafe { larp_test_pack_rgb9e5(c[0], c[1], c[2]) };
            assert_eq!(w, (e << 27) | (m[2] << 18) | (m[1] << 9) | m[0]);
            let unit = 2f32.powi((w >> 27) as i32 - 24);
            for i in 0..3 {
                let decoded = ((w >> (i * 9)) & 511) as f32 * unit;
                assert!((decoded - c[i].max(0.).min(65408.)).abs() <= unit * 0.5);
            }
        }
    }
}
