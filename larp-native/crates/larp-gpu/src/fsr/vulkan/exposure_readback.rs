//! Read the actual current/previous exposure pair after each title-format dispatch.
use super::{Device, HostList};
use crate::{gputest, vk_interop::device_test::EXPOSURE_PHASE};
use ash::vk;
use crate::d3d12::*;

const FRAMES: usize = 3 * EXPOSURE_PHASE;
pub(super) struct Samples {
    back: ID3D12Resource,
    buffer: vk::Buffer,
    base: u64,
    frames: usize,
}
impl Samples {
    pub fn new(gpu: &gputest::Gpu, dev: &Device) -> Self {
        let back = gputest::buffer(
            gpu.device(),
            D3D12_HEAP_TYPE_READBACK,
            (FRAMES * 8) as u64,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let (buffer, base) = dev.readback_buffer(&back);
        Self {
            back,
            buffer,
            base,
            frames: 0,
        }
    }
    pub fn copy(&mut self, dev: &Device, list: &HostList, image: vk::Image) {
        assert!(self.frames < FRAMES);
        let sampled = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let transfer = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let all = vk::PipelineStageFlags::ALL_COMMANDS;
        let rw = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
        let barrier = vk::ImageMemoryBarrier::default()
            .image(image)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1),
            );
        dev.record(&list.list, &[], |cmd| unsafe {
            dev.device.cmd_pipeline_barrier(
                cmd,
                all,
                vk::PipelineStageFlags::TRANSFER,
                Default::default(),
                &[],
                &[],
                &[barrier
                    .old_layout(sampled)
                    .new_layout(transfer)
                    .src_access_mask(rw)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)],
            );
            let region = vk::BufferImageCopy::default()
                .buffer_offset(self.base + self.frames as u64 * 8)
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: 2,
                    height: 1,
                    depth: 1,
                });
            dev.device
                .cmd_copy_image_to_buffer(cmd, image, transfer, self.buffer, &[region]);
            dev.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                all | vk::PipelineStageFlags::HOST,
                Default::default(),
                &[vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::HOST_READ)],
                &[],
                &[barrier
                    .old_layout(transfer)
                    .new_layout(sampled)
                    .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .dst_access_mask(rw)],
            );
            Ok(())
        })
        .unwrap();
        self.frames += 1;
    }
    pub fn check(&self) {
        assert_eq!(self.frames, FRAMES);
        let words = gputest::words(&self.back, 2 * FRAMES);
        let pairs: Vec<_> = words
            .chunks_exact(2)
            .map(|p| [f32::from_bits(p[0]), f32::from_bits(p[1])])
            .collect();
        eprintln!("FSR4 current/previous automatic exposure: {pairs:?}");
        for (frame, &[current, previous]) in pairs.iter().enumerate() {
            assert!(current.is_finite() && current > 0.);
            assert_eq!(
                previous,
                if frame == 0 { 1. } else { pairs[frame - 1][0] },
                "previous exposure at frame {frame}"
            );
        }
        let [a, b, c] = [1, 2, 3].map(|i| pairs[i * EXPOSURE_PHASE - 1][0]);
        assert!(
            b > 2. * a && b > 2. * c && (a - c).abs() < a * 0.05,
            "expected inverse exposure for bright/dark/bright: {a} {b} {c}"
        );
    }
}
