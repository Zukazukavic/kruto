//! Stage-local descriptor layouts shared by compute and raster PSOs.
use super::{Buffer, ComputeShader, Device, Heaps, Host, Image, Root, Sampler};
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::{collections::BTreeMap, rc::Rc, sync::Arc};
use victory_shader::RootType;
pub(super) struct StageLayout {
    pub device: Arc<Device>,
    pub set_layout: vk::DescriptorSetLayout,
    pub shader: ComputeShader,
    pub heap_size: u32,
    pub sampler_count: u32,
    cache_slot: usize,
}
impl Drop for StageLayout {
    fn drop(&mut self) {
        unsafe {
            self.device
                .raw
                .destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}
impl StageLayout {
    pub(super) fn new(
        device: Arc<Device>,
        shader: ComputeShader,
        heap_size: u32,
        sampler_count: u32,
        images: u32,
        stage: vk::ShaderStageFlags,
        cache_slot: usize,
    ) -> Result<Arc<Self>> {
        let binding = |slot, count, ty| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(slot)
                .descriptor_count(count)
                .descriptor_type(ty)
                .stage_flags(stage)
        };
        let storage = vk::DescriptorType::STORAGE_BUFFER;
        let mut bindings = Vec::new();
        if heap_size != 0 {
            bindings.push(binding(0, heap_size, storage));
        }
        bindings.extend(shader.roots.iter().map(|&slot| {
            binding(
                1 + u32::from(slot),
                1,
                if shader.uniform_roots.contains(&slot) {
                    vk::DescriptorType::UNIFORM_BUFFER
                } else {
                    storage
                },
            )
        }));
        if images > 0 {
            bindings.push(binding(257, images, vk::DescriptorType::SAMPLED_IMAGE));
        }
        if sampler_count > 0 {
            bindings.push(binding(258, sampler_count, vk::DescriptorType::SAMPLER));
        }
        if shader.uniform {
            bindings.push(binding(259, 1, vk::DescriptorType::UNIFORM_BUFFER));
        }
        let fixed = shader
            .fixed_samplers
            .iter()
            .map(|(_, s)| [s.0.raw])
            .collect::<Vec<_>>();
        for ((i, _), handle) in shader.fixed_samplers.iter().zip(&fixed) {
            bindings
                .push(binding(300 + *i, 1, vk::DescriptorType::SAMPLER).immutable_samplers(handle));
        }
        let api = &device.raw;
        unsafe {
            let set_layout = api.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            Ok(Arc::new(Self {
                device,
                set_layout,
                shader,
                heap_size,
                sampler_count,
                cache_slot,
            }))
        }
    }
}
pub(super) struct Bindings {
    pub(super) set: vk::DescriptorSet,
    buffers: Vec<Buffer>,
    uniform_words: Option<Box<[u32]>>,
    images: Vec<Image>,
    samplers: Vec<Sampler>,
    layout: Arc<StageLayout>,
    pool: vk::DescriptorPool,
}
impl Bindings {
    pub(super) fn reusable(&self) -> bool {
        self.buffers.iter().all(Buffer::reusable)
    }
    fn matches(
        &self,
        p: &Arc<StageLayout>,
        buffers: &[Buffer],
        uniform: Option<&[u32]>,
        heap: &Heaps<'_>,
    ) -> bool {
        std::sync::Arc::ptr_eq(&self.layout, p)
            && self.uniform_words.as_deref() == uniform
            && self.buffers.len() == buffers.len() + usize::from(uniform.is_some())
            && self.buffers.iter().zip(buffers).all(|(a, b)| {
                Rc::ptr_eq(&a.0, &b.0) && a.offset() == b.offset() && a.size() == b.size()
            })
            && self.images.len() == heap.images.len()
            && self
                .images
                .iter()
                .zip(heap.images)
                .all(|(a, b)| Rc::ptr_eq(&a.0, &b.0))
            && self.samplers.len() == heap.samplers.len()
            && self
                .samplers
                .iter()
                .zip(heap.samplers)
                .all(|(a, b)| Arc::ptr_eq(&a.0, &b.0))
    }
}
impl Drop for Bindings {
    fn drop(&mut self) {
        unsafe {
            self.layout
                .device
                .raw
                .destroy_descriptor_pool(self.pool, None);
        }
    }
}

impl Host {
    pub(super) fn bind_stage(
        &mut self,
        p: &Arc<StageLayout>,
        roots: &BTreeMap<u8, Root<'_>>,
        heap: &Heaps<'_>,
    ) -> Result<(Rc<Bindings>, Vec<Buffer>, Vec<u32>)> {
        ensure!(
            heap.buffers.len() == p.heap_size as usize
                && heap.samplers.len() == p.sampler_count as usize
                && heap.images.len()
                    == if p.shader.textures {
                        p.heap_size as usize
                    } else {
                        0
                    },
            "heap length differs from layout"
        );
        ensure!(
            heap.images
                .iter()
                .all(|im| std::sync::Arc::ptr_eq(&im.0.device, &self.device))
                && heap
                    .samplers
                    .iter()
                    .all(|s| std::sync::Arc::ptr_eq(&s.0.device, &self.device)),
            "image or sampler belongs to another host"
        );
        if let Some(kind) = p.shader.image_kind {
            for im in heap.images {
                let numeric = if im.range().aspect_mask == vk::ImageAspectFlags::STENCIL {
                    crate::formats::Numeric::Uint
                } else {
                    crate::formats::numeric(im.0.dxgi)
                };
                if Some(numeric) != p.shader.image_numeric {
                    return Err(self.unsupported("sampled-view-numeric-type"));
                }
                if im.kind() != kind {
                    return Err(self.unsupported("sampled-view-dimension"));
                }
                if heap
                    .samplers
                    .iter()
                    .chain(p.shader.fixed_samplers.iter().map(|(_, s)| s))
                    .any(|s| s.0.reduction)
                    && !unsafe {
                        self.device
                            .instance
                            .raw
                            .get_physical_device_format_properties(
                                self.device.physical,
                                im.format(),
                            )
                    }
                    .optimal_tiling_features
                    .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_MINMAX)
                {
                    return Err(self.unsupported("image-minmax-filtering"));
                }
                if heap
                    .samplers
                    .iter()
                    .chain(p.shader.fixed_samplers.iter().map(|(_, s)| s))
                    .any(|s| s.0.linear)
                    && !unsafe {
                        self.device
                            .instance
                            .raw
                            .get_physical_device_format_properties(
                                self.device.physical,
                                im.format(),
                            )
                    }
                    .optimal_tiling_features
                    .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR)
                {
                    return Err(self.unsupported("sampled-linear-format"));
                }
            }
        }
        let mut words = vec![0u32; p.shader.words as usize];
        for u in &p.shader.user_data {
            words[u.index as usize] = match (u.root, roots.get(&u.slot)) {
                (RootType::Constants, Some(Root::Constants(values))) => {
                    *values.get(u.dword as usize).context("missing constant")?
                }
                (RootType::Table, Some(Root::Table(offset)))
                    if offset.is_multiple_of(32) && offset / 32 < p.heap_size =>
                {
                    *offset
                }
                (RootType::Table, Some(Root::SamplerTable(offset)))
                    if offset.is_multiple_of(16) && offset / 16 < p.sampler_count =>
                {
                    *offset
                }
                // Each direct buffer descriptor begins at the exact root address.
                // Unaligned roots use an aligned buffer window with the same byte zero.
                (RootType::Other(victory_shader::emit::USER_VIEW_BIAS), Some(Root::Buffer(_))) => 0,
                (RootType::Other(victory_shader::emit::USER_MEMORY_BASE), _) => {
                    let Some(Root::Directory(_, base)) =
                        roots.get(&victory_shader::emit::SLOT_MEMORY)
                    else {
                        anyhow::bail!("missing raw address directory");
                    };
                    *base
                }
                // Dispatch and DispatchIndirect specify complete threadgroups.
                (RootType::Other(victory_shader::emit::USER_DISPATCH_THREADS_X), _) => 0,
                _ => anyhow::bail!("invalid binding for root {}", u.slot),
            };
        }
        let mut buffers = heap.buffers.to_vec();
        for slot in &p.shader.roots {
            let Some(Root::Buffer(buf) | Root::Directory(buf, _)) = roots.get(slot) else {
                anyhow::bail!("missing root buffer {slot}");
            };
            buffers.push((*buf).clone());
        }
        for (i, buffer) in buffers.iter().enumerate() {
            self.owns(buffer)?;
            let cbv = i >= heap.buffers.len()
                && p.shader
                    .uniform_roots
                    .contains(&p.shader.roots[i - heap.buffers.len()]);
            let lim = self.device.props.limits;
            let (align, max) = if cbv {
                (
                    lim.min_uniform_buffer_offset_alignment,
                    lim.max_uniform_buffer_range,
                )
            } else {
                (
                    lim.min_storage_buffer_offset_alignment,
                    lim.max_storage_buffer_range,
                )
            };
            ensure!(
                (buffer.offset() as u64).is_multiple_of(align)
                    && buffer.size() as u64 <= u64::from(max),
                "invalid buffer descriptor range"
            );
        }
        let uniform_words = p.shader.uniform.then_some(words.as_slice());
        if let Some(lease) = self.last_sets[p.cache_slot]
            .as_ref()
            .filter(|c| c.matches(p, &buffers, uniform_words, heap))
        {
            return Ok((lease.clone(), lease.buffers.clone(), words));
        }
        let uniform = if p.shader.uniform {
            let bytes = words
                .iter()
                .copied()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>();
            let b = self.staging(bytes.len())?;
            self.write(&b, &bytes)?;
            Some(b)
        } else {
            None
        };
        let mut sizes = Vec::new();
        let storage_count = buffers.len() - p.shader.uniform_roots.len();
        if storage_count != 0 {
            sizes.push(
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(storage_count as u32),
            );
        }
        for (ty, len) in [
            (vk::DescriptorType::SAMPLED_IMAGE, heap.images.len()),
            (
                vk::DescriptorType::SAMPLER,
                heap.samplers.len() + p.shader.fixed_samplers.len(),
            ),
        ] {
            if len != 0 {
                sizes.push(
                    vk::DescriptorPoolSize::default()
                        .ty(ty)
                        .descriptor_count(len as u32),
                );
            }
        }
        let ubos = p.shader.uniform_roots.len() + usize::from(uniform.is_some());
        if ubos != 0 {
            sizes.push(
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(ubos as u32),
            );
        }
        let api = &self.device.raw;
        unsafe {
            let pool = api.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&sizes),
                None,
            )?;
            let mut lease = Bindings {
                set: vk::DescriptorSet::null(),
                buffers: vec![],
                uniform_words: uniform_words.map(Into::into),
                images: heap.images.to_vec(),
                samplers: heap.samplers.to_vec(),
                layout: p.clone(),
                pool,
            };
            let layouts = [p.set_layout];
            let set = api.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&layouts),
            )?[0];
            let infos: Vec<_> = buffers
                .iter()
                .map(|b| {
                    vk::DescriptorBufferInfo::default()
                        .buffer(b.0.raw)
                        .offset(b.offset() as u64)
                        .range(b.size() as u64)
                })
                .collect();
            let write = |binding| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(binding)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            };
            let mut writes = Vec::new();
            if !heap.buffers.is_empty() {
                writes.push(write(0).buffer_info(&infos[..heap.buffers.len()]));
            }
            for (i, &slot) in p.shader.roots.iter().enumerate() {
                writes.push(
                    write(1 + u32::from(slot))
                        .descriptor_type(if p.shader.uniform_roots.contains(&slot) {
                            vk::DescriptorType::UNIFORM_BUFFER
                        } else {
                            vk::DescriptorType::STORAGE_BUFFER
                        })
                        .buffer_info(std::slice::from_ref(&infos[heap.buffers.len() + i])),
                );
            }
            let images: Vec<_> = heap
                .images
                .iter()
                .map(|im| {
                    vk::DescriptorImageInfo::default()
                        .image_view(im.0.view)
                        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                })
                .collect();
            let samplers: Vec<_> = heap
                .samplers
                .iter()
                .map(|s| vk::DescriptorImageInfo::default().sampler(s.0.raw))
                .collect();
            if !images.is_empty() {
                writes.push(
                    write(257)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&images),
                );
            }
            if !samplers.is_empty() {
                writes.push(
                    write(258)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .image_info(&samplers),
                );
            }
            let uniform_info = uniform.as_ref().map(|b| {
                vk::DescriptorBufferInfo::default()
                    .buffer(b.0.raw)
                    .range(b.size() as u64)
            });
            if let Some(ref info) = uniform_info {
                writes.push(
                    write(259)
                        .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                        .buffer_info(std::slice::from_ref(info)),
                );
            }
            api.update_descriptor_sets(&writes, &[]);
            lease.set = set;
            lease
                .buffers
                .extend(buffers.iter().chain(&uniform).cloned());
            let lease = Rc::new(lease);
            self.last_sets[p.cache_slot] = Some(lease.clone());
            self.descriptor_sets += 1;
            buffers.extend(uniform);
            Ok((lease, buffers, words))
        }
    }
}
