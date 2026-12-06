//! The offscreen and Wayland outputs consume the same composed color image.
use super::{Device, Host, Image, Submission};
use anyhow::{Context, Result, bail, ensure};
use ash::{khr, vk};
use std::sync::Arc;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowTarget {
    pub display: usize,
    pub surface: usize,
    pub width: u32,
    pub height: u32,
}

struct Chain {
    raw: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    extent: vk::Extent2D,
    format: vk::Format,
    readable: bool,
}
pub struct WaylandOutput {
    device: Arc<Device>,
    queue: vk::Queue,
    surfaces: khr::surface::Instance,
    swap: khr::swapchain::Device,
    raw: vk::SurfaceKHR,
    window: WindowTarget,
    chain: Option<Chain>,
    resize: bool,
    recreations: u64,
    verify: bool,
    readback: Option<Vec<u8>>,
}
impl Drop for WaylandOutput {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.raw.queue_wait_idle(self.queue);
            if let Some(c) = self.chain.take() {
                self.swap.destroy_swapchain(c.raw, None);
            }
            self.surfaces.destroy_surface(self.raw, None);
        }
    }
}
impl WaylandOutput {
    pub fn target(&self) -> WindowTarget {
        self.window
    }
    pub fn recreations(&self) -> u64 {
        self.recreations
    }
    /// Synthetic WSI verification reads the acquired image before it is returned to the compositor.
    pub fn verify_copies(&mut self) {
        self.verify = true;
    }
    pub fn last_copy(&self) -> Option<&[u8]> {
        self.readback.as_deref()
    }
    fn configure(&mut self, window: WindowTarget) -> Result<()> {
        let phy = self.device.physical;
        let caps = unsafe {
            self.surfaces
                .get_physical_device_surface_capabilities(phy, self.raw)?
        };
        ensure!(
            caps.supported_usage_flags
                .contains(vk::ImageUsageFlags::TRANSFER_DST),
            "surface lacks transfer destination"
        );
        let formats = unsafe {
            self.surfaces
                .get_physical_device_surface_formats(phy, self.raw)?
        };
        let mut chosen = None;
        for f in [
            vk::Format::B8G8R8A8_UNORM,
            vk::Format::R8G8B8A8_UNORM,
            vk::Format::B8G8R8A8_SRGB,
            vk::Format::R8G8B8A8_SRGB,
        ] {
            if let Some(entry) = formats.iter().find(|p| {
                (p.format == f || p.format == vk::Format::UNDEFINED)
                    && p.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
            }) && unsafe {
                self.device
                    .instance
                    .raw
                    .get_physical_device_format_properties(phy, f)
            }
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::BLIT_DST)
            {
                chosen = Some((f, entry.color_space));
                break;
            }
        }
        let (format, space) = chosen.context("no presentable 8-bit color format")?;
        let extent = if caps.current_extent.width != u32::MAX {
            caps.current_extent
        } else {
            vk::Extent2D {
                width: window
                    .width
                    .clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: window
                    .height
                    .clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            }
        };
        ensure!(
            extent.width > 0 && extent.height > 0,
            "surface has zero extent"
        );
        let mut count = caps.min_image_count.saturating_add(1);
        if caps.max_image_count != 0 {
            count = count.min(caps.max_image_count);
        }
        let alpha = [
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::INHERIT,
        ]
        .into_iter()
        .find(|v| caps.supported_composite_alpha.contains(*v))
        .context("no composite alpha")?;
        unsafe {
            self.device.raw.queue_wait_idle(self.queue)?;
            let old = self.chain.take();
            let prior = old.as_ref().map_or(vk::SwapchainKHR::null(), |c| c.raw);
            let readable = self.verify
                && caps
                    .supported_usage_flags
                    .contains(vk::ImageUsageFlags::TRANSFER_SRC);
            let mut usage = vk::ImageUsageFlags::TRANSFER_DST;
            if readable {
                usage |= vk::ImageUsageFlags::TRANSFER_SRC;
            }
            let info = vk::SwapchainCreateInfoKHR::default()
                .surface(self.raw)
                .min_image_count(count)
                .image_format(format)
                .image_color_space(space)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(usage)
                .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                .pre_transform(caps.current_transform)
                .composite_alpha(alpha)
                .present_mode(vk::PresentModeKHR::FIFO)
                .clipped(true)
                .old_swapchain(prior);
            let result = self.swap.create_swapchain(&info, None);
            if old.is_some() {
                self.swap.destroy_swapchain(prior, None);
            }
            let raw = result?;
            let images = match self.swap.get_swapchain_images(raw) {
                Ok(v) => v,
                Err(e) => {
                    self.swap.destroy_swapchain(raw, None);
                    return Err(e.into());
                }
            };
            self.chain = Some(Chain {
                raw,
                images,
                readable,
                extent,
                format,
            });
        }
        self.window = window;
        self.resize = false;
        self.recreations += 1;
        Ok(())
    }
    /// CPU waits bracket the copy on this bring-up path. This also keeps
    /// acquisition fences and old swapchains out of in-flight submissions.
    pub fn present(&mut self, host: &mut Host, source: &Image, window: WindowTarget) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&host.device, &self.device)
                && self.window.display == window.display
                && self.window.surface == window.surface,
            "foreign surface or device"
        );
        for _ in 0..2 {
            if self.resize || self.window != window || self.chain.is_none() {
                self.configure(window)?;
            }
            let c = self.chain.as_ref().unwrap();
            unsafe {
                let fence = self
                    .device
                    .raw
                    .create_fence(&vk::FenceCreateInfo::default(), None)?;
                let acquired = self.swap.acquire_next_image(
                    c.raw,
                    5_000_000_000,
                    vk::Semaphore::null(),
                    fence,
                );
                let result = acquired.and_then(|v| {
                    self.device.raw.wait_for_fences(&[fence], true, u64::MAX)?;
                    Ok(v)
                });
                self.device.raw.destroy_fence(fence, None);
                let (index, suboptimal) = match result {
                    Ok(v) => v,
                    Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                        self.resize = true;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                };
                let ticket = host.blit_present(
                    source,
                    c.images[index as usize],
                    c.format,
                    c.extent,
                    vk::ImageLayout::UNDEFINED,
                    if c.readable {
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL
                    } else {
                        vk::ImageLayout::PRESENT_SRC_KHR
                    },
                    None,
                )?;
                if c.readable {
                    self.readback = Some(host.copy_output_pixels(
                        c.images[index as usize],
                        c.extent,
                        c.format,
                        vk::ImageLayout::PRESENT_SRC_KHR,
                    )?);
                } else {
                    host.wait(&ticket)?;
                }
                let swaps = [c.raw];
                let indices = [index];
                let result = self.swap.queue_present(
                    self.queue,
                    &vk::PresentInfoKHR::default()
                        .swapchains(&swaps)
                        .image_indices(&indices),
                );
                match result {
                    Ok(changed) => {
                        self.resize = changed || suboptimal;
                        return Ok(());
                    }
                    Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.resize = true,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        bail!("Wayland swapchain stayed out of date")
    }
}

impl Host {
    /// # Safety
    /// These libwayland handles must remain alive until the output is dropped.
    pub unsafe fn wayland_output(&mut self, window: WindowTarget) -> Result<WaylandOutput> {
        if !self.caps.wayland {
            return Err(self.unsupported("wayland-swapchain"));
        }
        ensure!(
            window.surface != 0 && window.display != 0,
            "null Wayland handle"
        );
        let instance = &self.device.instance;
        let wl = khr::wayland_surface::Instance::new(&instance._loader, &instance.raw);
        let surfaces = khr::surface::Instance::new(&instance._loader, &instance.raw);
        let swap = khr::swapchain::Device::new(&instance.raw, &self.device.raw);
        let raw = unsafe {
            wl.create_wayland_surface(
                &vk::WaylandSurfaceCreateInfoKHR::default()
                    .display(window.display as *mut _)
                    .surface(window.surface as *mut _),
                None,
            )?
        };
        let output = WaylandOutput {
            device: self.device.clone(),
            queue: self.queue,
            surfaces,
            swap,
            raw,
            window,
            chain: None,
            resize: true,
            recreations: 0,
            verify: false,
            readback: None,
        };
        if !unsafe {
            output.surfaces.get_physical_device_surface_support(
                self.device.physical,
                self.caps.queue_family,
                raw,
            )?
        } {
            return Err(self.unsupported("wayland-present-queue"));
        }
        Ok(output)
    }
    pub fn compose_frame(&mut self, src: &Image, dst: &Image) -> Result<Submission> {
        ensure!(
            Arc::ptr_eq(&self.device, &dst.0.device)
                && src.0.raw != dst.0.raw
                && dst.range().base_mip_level == 0
                && dst.range().base_array_layer == 0,
            "invalid present target"
        );
        let e = dst.extent();
        self.blit_present(
            src,
            dst.0.raw,
            dst.format(),
            vk::Extent2D {
                width: e.width,
                height: e.height,
            },
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            Some(dst),
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn blit_present(
        &mut self,
        src: &Image,
        dst: vk::Image,
        format: vk::Format,
        extent: vk::Extent2D,
        old: vk::ImageLayout,
        new: vk::ImageLayout,
        keep: Option<&Image>,
    ) -> Result<Submission> {
        let c = &src.0;
        // A transfer blit addresses the image allocation, not its sampled view.
        if crate::formats::format(c.storage.dxgi) != Some(src.format()) || c.mapping != 5768 {
            return Err(self.unsupported("present-blit-view-cast"));
        }
        ensure!(
            Arc::ptr_eq(&self.device, &c.device)
                && c.samples == vk::SampleCountFlags::TYPE_1
                && c.range.aspect_mask == vk::ImageAspectFlags::COLOR,
            "present needs resolved color"
        );
        for (f, flag) in [
            (src.format(), vk::FormatFeatureFlags::BLIT_SRC),
            (format, vk::FormatFeatureFlags::BLIT_DST),
        ] {
            if !unsafe {
                self.device
                    .instance
                    .raw
                    .get_physical_device_format_properties(self.device.physical, f)
            }
            .optimal_tiling_features
            .contains(flag)
            {
                return Err(self.unsupported("present-blit-format"));
            }
        }
        let layer = vk::ImageSubresourceLayers::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .layer_count(1);
        let offsets = |w, h| {
            [
                vk::Offset3D::default(),
                vk::Offset3D {
                    x: w as i32,
                    y: h as i32,
                    z: 1,
                },
            ]
        };
        let region = vk::ImageBlit::default()
            .src_subresource(
                layer
                    .mip_level(c.range.base_mip_level)
                    .base_array_layer(c.range.base_array_layer),
            )
            .src_offsets(offsets(c.extent.width, c.extent.height))
            .dst_subresource(layer)
            .dst_offsets(offsets(extent.width, extent.height));
        let mut objects: Vec<std::rc::Rc<dyn std::any::Any>> = vec![c.clone()];
        if let Some(im) = keep {
            objects.push(im.0.clone());
        }
        self.record(vec![], objects, |api, cmd| unsafe {
            let barrier = |before, after| {
                let b = vk::ImageMemoryBarrier::default()
                    .image(dst)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .old_layout(before)
                    .new_layout(after)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    )
                    .src_access_mask(if before == vk::ImageLayout::UNDEFINED {
                        vk::AccessFlags::empty()
                    } else {
                        vk::AccessFlags::MEMORY_WRITE | vk::AccessFlags::MEMORY_READ
                    })
                    .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
                api.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[b],
                );
            };
            c.barrier(
                cmd,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            );
            barrier(old, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            api.cmd_blit_image(
                cmd,
                c.raw,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                dst,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
                vk::Filter::NEAREST,
            );
            barrier(vk::ImageLayout::TRANSFER_DST_OPTIMAL, new);
            c.barrier(
                cmd,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
        })
    }

    fn copy_output_pixels(
        &mut self,
        image: vk::Image,
        extent: vk::Extent2D,
        format: vk::Format,
        final_layout: vk::ImageLayout,
    ) -> Result<Vec<u8>> {
        let size = (extent.width as usize)
            .checked_mul(extent.height as usize)
            .and_then(|n| n.checked_mul(4))
            .context("surface readback size")?;
        let b = self.staging(size)?;
        let ticket = self.record(vec![b.clone()], vec![], |api, cmd| unsafe {
            let region = vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: extent.width,
                    height: extent.height,
                    depth: 1,
                });
            api.cmd_copy_image_to_buffer(
                cmd,
                image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                b.0.raw,
                &[region],
            );
            let barrier = vk::ImageMemoryBarrier::default()
                .image(image)
                .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .new_layout(final_layout)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                .dst_access_mask(vk::AccessFlags::MEMORY_READ)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                );
            api.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        })?;
        self.wait(&ticket)?;
        let mut bytes = vec![0; size];
        self.read(&b, &mut bytes)?;
        normalize_output(format, &mut bytes)?;
        Ok(bytes)
    }

    /// Exercise the swapchain blit and readback using an ordinary single-level color image.
    pub fn verify_output_blit(&mut self, src: &Image, dst: &Image) -> Result<Vec<u8>> {
        ensure!(
            Arc::ptr_eq(&self.device, &dst.0.device)
                && src.0.raw != dst.0.raw
                && dst.0.samples == vk::SampleCountFlags::TYPE_1
                && dst.range().level_count == 1
                && dst.range().base_mip_level == 0
                && dst.range().base_array_layer == 0
                && dst.range().layer_count == 1,
            "invalid output probe image"
        );
        let extent = vk::Extent2D {
            width: dst.extent().width,
            height: dst.extent().height,
        };
        self.blit_present(
            src,
            dst.0.raw,
            dst.format(),
            extent,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            Some(dst),
        )?;
        self.copy_output_pixels(
            dst.0.raw,
            extent,
            dst.format(),
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        )
    }
    pub fn write_panel(
        &mut self,
        dst: &Image,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Submission> {
        ensure!(
            Arc::ptr_eq(&dst.0.device, &self.device)
                && dst.format() == vk::Format::R8G8B8A8_UNORM
                && width > 0
                && height > 0
                && width <= dst.extent().width
                && height <= dst.extent().height
                && rgba.len() == width as usize * height as usize * 4,
            "invalid panel rectangle"
        );
        let b = self.staging(rgba.len())?;
        self.write(&b, rgba)?;
        self.record(vec![b.clone()], vec![dst.0.clone()], |api, cmd| unsafe {
            let c = &dst.0;
            c.barrier(
                cmd,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            );
            let r = vk::BufferImageCopy::default()
                .image_extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                })
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                );
            api.cmd_copy_buffer_to_image(
                cmd,
                b.0.raw,
                c.raw,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[r],
            );
            c.barrier(
                cmd,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
        })
    }
}

fn normalize_output(format: vk::Format, bytes: &mut [u8]) -> Result<()> {
    use vk::Format as F;
    ensure!(
        matches!(
            format,
            F::R8G8B8A8_UNORM | F::R8G8B8A8_SRGB | F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB
        ),
        "unexpected swapchain format"
    );
    for p in bytes.chunks_exact_mut(4) {
        if matches!(format, F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB) {
            p.swap(0, 2);
        }
        if matches!(format, F::R8G8B8A8_SRGB | F::B8G8R8A8_SRGB) {
            for b in &mut p[..3] {
                let s = f32::from(*b) / 255.;
                let linear = if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                };
                *b = (255. * linear).round() as u8;
            }
        }
    }
    Ok(())
}

#[cfg(feature = "dxil")]
pub(crate) mod planes;
