//! Premultiplied display planes share the same offscreen and Wayland destination.
use super::*;
use crate::cache::Cache;
use std::{io::Cursor, rc::Rc};

pub(crate) struct Composer {
    device: Arc<Device>,
    set: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipe: vk::Pipeline,
    sampler: vk::Sampler,
}
impl Drop for Composer {
    fn drop(&mut self) {
        unsafe {
            let d = &self.device.raw;
            d.destroy_pipeline(self.pipe, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.set, None);
            d.destroy_sampler(self.sampler, None);
        }
    }
}
struct Bindings {
    composer: Arc<Composer>,
    pool: vk::DescriptorPool,
}
impl Drop for Bindings {
    fn drop(&mut self) {
        unsafe {
            self.composer
                .device
                .raw
                .destroy_descriptor_pool(self.pool, None);
        }
    }
}
impl Composer {
    fn build(device: Arc<Device>, cache: Arc<Cache>) -> Result<Arc<Self>> {
        let mut p = Self {
            device: device.clone(),
            set: Default::default(),
            layout: Default::default(),
            pipe: Default::default(),
            sampler: Default::default(),
        };
        let d = &device.raw;
        let stage = vk::ShaderStageFlags::COMPUTE;
        let binding = |slot, kind| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(slot)
                .descriptor_type(kind)
                .descriptor_count(1)
                .stage_flags(stage)
        };
        let combined = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;
        let storage = vk::DescriptorType::STORAGE_IMAGE;
        let words = ash::util::read_spv(&mut Cursor::new(
            include_bytes!(concat!(env!("OUT_DIR"), "/planes.spv")).as_slice(),
        ))?;
        unsafe {
            p.sampler = d.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .min_filter(vk::Filter::LINEAR)
                    .mag_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?;
            p.set = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&[
                    binding(0, combined),
                    binding(1, combined),
                    binding(2, storage),
                ]),
                None,
            )?;
            p.layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&[p.set]),
                None,
            )?;
            let module =
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let info = vk::ComputePipelineCreateInfo::default()
                .layout(p.layout)
                .stage(
                    vk::PipelineShaderStageCreateInfo::default()
                        .module(module)
                        .name(c"main")
                        .stage(stage),
                );
            let result = d.create_compute_pipelines(*cache.handle.lock().unwrap(), &[info], None);
            d.destroy_shader_module(module, None);
            p.pipe = match result {
                Ok(v) => v[0],
                Err((partial, e)) => {
                    for pipe in partial {
                        d.destroy_pipeline(pipe, None);
                    }
                    return Err(e.into());
                }
            };
        }
        Ok(Arc::new(p))
    }
}
impl Host {
    pub fn compose_planes(
        &mut self,
        base: &Image,
        overlay: &Image,
        dst: &Image,
    ) -> Result<Submission> {
        for im in [base, overlay] {
            if !Arc::ptr_eq(&self.device, &im.0.device)
                || im.0.samples != vk::SampleCountFlags::TYPE_1
                || im.kind() != vk::ImageViewType::TYPE_2D
                || im.range().aspect_mask != vk::ImageAspectFlags::COLOR
                || crate::formats::numeric(im.0.dxgi) != crate::formats::Numeric::Float
                || !self.format_support(im.0.dxgi).filtered
                || im.0.raw == dst.0.raw
            {
                return Err(self.unsupported("display-plane-sampling"));
            }
        }
        ensure!(
            Arc::ptr_eq(&self.device, &dst.0.device)
                && dst.format() == vk::Format::R8G8B8A8_UNORM
                && dst.0.storage.usage.contains(vk::ImageUsageFlags::STORAGE),
            "invalid display plane destination"
        );
        if self.composer.is_none() {
            let d = self.device.clone();
            let cache = self.cache.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            self.pipeline_worker()?.enqueue(move || {
                let _ = tx.send(Composer::build(d, cache));
            })?;
            self.composer = Some(rx.recv()??);
        }
        let p = self.composer.as_ref().unwrap().clone();
        let combined = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;
        let storage = vk::DescriptorType::STORAGE_IMAGE;
        let sizes = [
            vk::DescriptorPoolSize {
                ty: combined,
                descriptor_count: 2,
            },
            vk::DescriptorPoolSize {
                ty: storage,
                descriptor_count: 1,
            },
        ];
        let lease = Rc::new(Bindings {
            composer: p.clone(),
            pool: unsafe {
                self.device.raw.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(1)
                        .pool_sizes(&sizes),
                    None,
                )?
            },
        });
        let shader = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let output = vk::ImageLayout::GENERAL;
        let set = unsafe {
            self.device.raw.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(lease.pool)
                    .set_layouts(&[p.set]),
            )?
        }[0];
        let infos =
            [base, overlay, dst].map(|v| vk::DescriptorImageInfo::default().image_view(v.0.view));
        let infos = [
            infos[0].image_layout(shader).sampler(p.sampler),
            infos[1].image_layout(shader).sampler(p.sampler),
            infos[2].image_layout(output),
        ];
        let writes: [_; 3] = std::array::from_fn(|i| {
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(i as u32)
                .descriptor_type(if i < 2 { combined } else { storage })
                .image_info(std::slice::from_ref(&infos[i]))
        });
        unsafe {
            self.device.raw.update_descriptor_sets(&writes, &[]);
        }
        self.record(
            vec![],
            vec![base.0.clone(), overlay.0.clone(), dst.0.clone(), lease],
            |d, cmd| unsafe {
                dst.0.barrier(cmd, shader, output);
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, p.pipe);
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    p.layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_dispatch(
                    cmd,
                    dst.extent().width.div_ceil(8),
                    dst.extent().height.div_ceil(8),
                    1,
                );
                dst.0.barrier(cmd, output, shader);
            },
        )
    }
}
