//! Check a vendor's extension names against the *created* device, not the
//! physical device's advertised extensions/features. A core promotion removes
//! the name requirement; it does not turn on optional device features.
use ash::vk;
use std::ffi::{CStr, CString};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Instance,
    Device,
}
impl Scope {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Instance => "instance",
            Self::Device => "device",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Features {
    buffer_device_address: bool,
    timeline_semaphore: bool,
    synchronization2: bool,
    dynamic_rendering: bool,
    maintenance4: bool,
}
impl Features {
    /// `GetDeviceFeatures` returns vkd3d's enabled VkDeviceCreateInfo chain.
    /// Copy the bits while the interface owns the nodes. An absent aggregate
    /// is not evidence that a feature was enabled (do not query support).
    pub(super) unsafe fn read(head: &vk::PhysicalDeviceFeatures2<'_>) -> Self {
        let mut f = Self::default();
        let mut node = head.p_next.cast::<vk::BaseOutStructure<'_>>();
        // SAFETY: vkd3d owns the chain; each sType identifies that node's ABI.
        unsafe {
            while let Some(header) = node.as_ref() {
                match header.s_type {
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES => {
                        let v = &*node.cast::<vk::PhysicalDeviceVulkan12Features<'_>>();
                        f.buffer_device_address = v.buffer_device_address == vk::TRUE;
                        f.timeline_semaphore = v.timeline_semaphore == vk::TRUE;
                    }
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_3_FEATURES => {
                        let v = &*node.cast::<vk::PhysicalDeviceVulkan13Features<'_>>();
                        f.synchronization2 = v.synchronization2 == vk::TRUE;
                        f.dynamic_rendering = v.dynamic_rendering == vk::TRUE;
                        f.maintenance4 = v.maintenance4 == vk::TRUE;
                    }
                    _ => {}
                }
                node = header.p_next;
            }
        }
        f
    }
}

pub(crate) struct Core {
    instance: u32,
    device: u32,
    features: Features,
}
impl Core {
    pub(crate) fn device_version(&self) -> u32 { self.device }
    pub(super) fn negotiated(loader: u32, physical: u32, features: Features) -> Self {
        // Vulkan has no VkInstance apiVersion getter. Mirror the native
        // vkd3d build's instance_init / create_vk_device (libs/vkd3d/device.c):
        // VkApplicationInfo.apiVersion = min(loader, VKD3D_MAX_API_VERSION).
        // This build's include/vkd3d.h sets both MIN and MAX to Vulkan 1.3.
        let instance = loader.min(vk::API_VERSION_1_3);
        Self {
            instance,
            device: physical.min(instance),
            features,
        }
    }

    pub(crate) fn require(&self, scope: Scope, enabled: &[CString], name: &CStr) -> Result<(), String> {
        use Scope::*;
        let version = if scope == Instance { self.instance } else { self.device };
        // Only listed, unconditional promotions or promotions with a verified
        // enable bit. In particular neither external_memory_fd nor NVX is core.
        let (since, feature) = match (scope, name.to_bytes()) {
            (
                Instance,
                b"VK_KHR_get_physical_device_properties2"
                | b"VK_KHR_device_group_creation"
                | b"VK_KHR_external_memory_capabilities"
                | b"VK_KHR_external_semaphore_capabilities"
                | b"VK_KHR_external_fence_capabilities",
            ) => (vk::API_VERSION_1_1, None),
            (
                Device,
                b"VK_KHR_maintenance1"
                | b"VK_KHR_maintenance2"
                | b"VK_KHR_maintenance3"
                | b"VK_KHR_bind_memory2"
                | b"VK_KHR_get_memory_requirements2"
                | b"VK_KHR_dedicated_allocation"
                | b"VK_KHR_external_memory"
                | b"VK_KHR_external_semaphore"
                | b"VK_KHR_external_fence"
                | b"VK_KHR_device_group"
                | b"VK_KHR_descriptor_update_template"
                | b"VK_KHR_storage_buffer_storage_class"
                | b"VK_KHR_relaxed_block_layout",
            ) => (vk::API_VERSION_1_1, None),
            (
                Device,
                b"VK_KHR_create_renderpass2"
                | b"VK_KHR_image_format_list"
                | b"VK_KHR_shader_float_controls"
                | b"VK_KHR_spirv_1_4"
                | b"VK_KHR_driver_properties"
                | b"VK_KHR_depth_stencil_resolve",
            ) => (vk::API_VERSION_1_2, None),
            (Device, b"VK_KHR_buffer_device_address") => (
                vk::API_VERSION_1_2,
                Some(("bufferDeviceAddress", self.features.buffer_device_address)),
            ),
            (Device, b"VK_KHR_timeline_semaphore") => (
                vk::API_VERSION_1_2,
                Some(("timelineSemaphore", self.features.timeline_semaphore)),
            ),
            (Device, b"VK_KHR_copy_commands2" | b"VK_KHR_format_feature_flags2") => (vk::API_VERSION_1_3, None),
            (Device, b"VK_KHR_synchronization2") => (
                vk::API_VERSION_1_3,
                Some(("synchronization2", self.features.synchronization2)),
            ),
            (Device, b"VK_KHR_dynamic_rendering") => (
                vk::API_VERSION_1_3,
                Some(("dynamicRendering", self.features.dynamic_rendering)),
            ),
            (Device, b"VK_KHR_maintenance4") => {
                (vk::API_VERSION_1_3, Some(("maintenance4", self.features.maintenance4)))
            }
            _ => (u32::MAX, None),
        };
        if version < since && !enabled.iter().any(|e| e.as_c_str() == name) {
            return Err(format!(
                "vkd3d did not enable {} extension {} (core {}.{})",
                scope.name(),
                name.to_string_lossy(),
                vk::api_version_major(version),
                vk::api_version_minor(version)
            ));
        }
        if let Some((bit, false)) = feature {
            return Err(format!(
                "vkd3d did not enable device feature {bit} required by {}",
                name.to_string_lossy()
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Scope::*;
    #[test]
    fn omitted_promoted_names_use_their_own_scope_and_negotiated_version() {
        let core = Core::negotiated(vk::API_VERSION_1_3, vk::API_VERSION_1_1, Features::default());
        for name in [
            c"VK_KHR_get_physical_device_properties2",
            c"VK_KHR_external_memory_capabilities",
            c"VK_KHR_external_fence_capabilities",
            c"VK_KHR_external_semaphore_capabilities",
            c"VK_KHR_device_group_creation",
        ] {
            core.require(Instance, &[], name).unwrap();
            assert!(core.require(Device, &[], name).is_err());
        }
        core.require(Device, &[], c"VK_KHR_external_memory").unwrap();
        assert!(core.require(Device, &[], c"VK_KHR_create_renderpass2").is_err());
        assert!(
            Core::negotiated(vk::API_VERSION_1_0, vk::API_VERSION_1_3, Features::default())
                .require(Instance, &[], c"VK_KHR_get_physical_device_properties2")
                .is_err()
        );
        let newer = vk::make_api_version(0, 1, 4, 0);
        let capped = Core::negotiated(newer, newer, Features::default());
        assert_eq!(
            (capped.instance, capped.device),
            (vk::API_VERSION_1_3, vk::API_VERSION_1_3)
        );
    }
    #[test]
    fn unpromoted_names_still_require_explicit_enablement() {
        let core = Core::negotiated(vk::API_VERSION_1_3, vk::API_VERSION_1_3, Features::default());
        for name in [c"VK_NVX_image_view_handle", c"VK_KHR_external_memory_fd", c"VK_made_up"] {
            assert!(
                core.require(Device, &[c"VK_NVX_binary_import".into()], name)
                    .unwrap_err()
                    .contains(&format!("device extension {}", name.to_string_lossy()))
            );
            core.require(Device, &[name.into()], name).unwrap();
        }
    }
    #[test]
    fn read_enabled_bits_from_device_creation_chain_not_version_or_extension_name() {
        let mut v12 = vk::PhysicalDeviceVulkan12Features::default().buffer_device_address(true);
        let mut v13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true);
        let head = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut v12)
            .push_next(&mut v13);
        let core = Core::negotiated(vk::API_VERSION_1_3, vk::API_VERSION_1_3, unsafe {
            Features::read(&head)
        });
        for name in [c"VK_KHR_buffer_device_address", c"VK_KHR_dynamic_rendering"] {
            core.require(Device, &[], name).unwrap();
        }
        for (name, bit) in [
            (c"VK_KHR_synchronization2", "synchronization2"),
            (c"VK_KHR_timeline_semaphore", "timelineSemaphore"),
        ] {
            for names in [vec![], vec![name.into()]] {
                assert!(core.require(Device, &names, name).unwrap_err().contains(bit));
            }
        }
    }
}
