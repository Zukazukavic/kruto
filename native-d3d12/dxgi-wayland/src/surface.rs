//! The `IDXGIVkSurfaceFactory` vkd3d-proton asks for a `VkSurfaceKHR` on its own instance:
//! a Wayland surface for the window's `wl_display`/`wl_surface`. While it is at it, it
//! records what the surface offers (formats, colour spaces, present modes, image counts).

use crate::vkd3d::{IDXGIVkSurfaceFactory, IDXGIVkSurfaceFactory_Impl, VkHandle};
use ash::vk::{self, Handle};
use core::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_core::implement;

#[derive(Clone, Debug, Default)]
pub struct SurfaceReport {
    /// The device vkd3d-proton presents from.
    pub device: String,
    pub formats: Vec<(vk::Format, vk::ColorSpaceKHR)>,
    pub present_modes: Vec<vk::PresentModeKHR>,
    pub min_images: u32,
    pub max_images: u32,
    pub current_extent: (u32, u32),
    pub composite_alpha: vk::CompositeAlphaFlagsKHR,
    pub usage: vk::ImageUsageFlags,
}

impl std::fmt::Display for SurfaceReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let formats: Vec<String> = self.formats.iter().map(|(fm, cs)| format!("{fm:?}/{cs:?}")).collect();
        let extent = if self.current_extent.0 == u32::MAX {
            "undefined (the swap chain sets it)".to_string()
        } else {
            format!("{}x{}", self.current_extent.0, self.current_extent.1)
        };
        write!(
            f,
            "device {}; formats [{}]; present modes [{}]; images {}..{}; current extent {}; composite alpha {:?}; usage {:?}",
            self.device,
            formats.join(", "),
            self.present_modes.iter().map(|&m| mode_name(m)).collect::<Vec<_>>().join(", "),
            self.min_images,
            if self.max_images == 0 { "unbounded".to_string() } else { self.max_images.to_string() },
            extent,
            self.composite_alpha,
            self.usage
        )
    }
}

fn mode_name(m: vk::PresentModeKHR) -> String {
    match m.as_raw() {
        1000361000 => "FIFO_LATEST_READY".into(),
        1000111000 => "SHARED_DEMAND_REFRESH".into(),
        1000111001 => "SHARED_CONTINUOUS_REFRESH".into(),
        _ => format!("{m:?}"),
    }
}

#[implement(IDXGIVkSurfaceFactory)]
pub struct WaylandSurfaceFactory {
    display: *mut c_void,
    surface: *mut c_void,
    pub report: Mutex<Option<SurfaceReport>>,
    log_next_report: AtomicBool,
}

// The two pointers are only handed to Vulkan.
unsafe impl Send for WaylandSurfaceFactory {}
unsafe impl Sync for WaylandSurfaceFactory {}

impl WaylandSurfaceFactory {
    pub fn new(display: *mut c_void, surface: *mut c_void) -> Self {
        WaylandSurfaceFactory { display, surface, report: Mutex::new(None), log_next_report: AtomicBool::new(false) }
    }

    pub(crate) fn swap_chain_created(&self) -> Option<SurfaceReport> {
        let report = self.report.lock().unwrap_or_else(|e| e.into_inner());
        if crate::present_logging() {
            if let Some(report) = report.as_ref() {
                eprintln!("dxgi-wayland: surface: {report}");
            } else {
                // The provider can ask for its Vulkan surface after creating the chain.
                self.log_next_report.store(true, Ordering::Relaxed);
            }
        }
        report.clone()
    }
}

impl IDXGIVkSurfaceFactory_Impl for WaylandSurfaceFactory_Impl {
    unsafe fn CreateSurface(&self, instance: VkHandle, physical: VkHandle, out: *mut u64) -> i32 {
        let Some(entry) = crate::vulkan::entry() else {
            return vk::Result::ERROR_INITIALIZATION_FAILED.as_raw();
        };
        let instance = unsafe { ash::Instance::load(entry.static_fn(), vk::Instance::from_raw(instance as u64)) };
        let physical = vk::PhysicalDevice::from_raw(physical as u64);
        let wayland = ash::khr::wayland_surface::Instance::new(entry, &instance);
        let info = vk::WaylandSurfaceCreateInfoKHR::default()
            .display(self.display.cast())
            .surface(self.surface.cast());
        let surface = match unsafe { wayland.create_wayland_surface(&info, None) } {
            Ok(s) => s,
            Err(e) => {
                eprintln!("dxgi-wayland: vkCreateWaylandSurfaceKHR: {e}");
                return e.as_raw();
            }
        };
        unsafe { *out = surface.as_raw() };
        let khr = ash::khr::surface::Instance::new(entry, &instance);
        let report = unsafe {
            let props = instance.get_physical_device_properties(physical);
            let caps = khr.get_physical_device_surface_capabilities(physical, surface).unwrap_or_default();
            SurfaceReport {
                device: std::ffi::CStr::from_ptr(props.device_name.as_ptr()).to_string_lossy().into_owned(),
                formats: khr
                    .get_physical_device_surface_formats(physical, surface)
                    .unwrap_or_default()
                    .iter()
                    .map(|f| (f.format, f.color_space))
                    .collect(),
                present_modes: khr.get_physical_device_surface_present_modes(physical, surface).unwrap_or_default(),
                min_images: caps.min_image_count,
                max_images: caps.max_image_count,
                current_extent: (caps.current_extent.width, caps.current_extent.height),
                composite_alpha: caps.supported_composite_alpha,
                usage: caps.supported_usage_flags,
            }
        };
        if !crate::present_logging() {
            crate::log!("surface: {report}");
        }
        if let Some(adapter0) = crate::vulkan::get().and_then(|v| v.gpus.first())
            && adapter0.name != report.device
        {
            eprintln!(
                "dxgi-wayland: vkd3d-proton presents from {} but adapter 0 is {}: the adapter order does not match the device",
                report.device, adapter0.name
            );
        }
        let mut latest = self.report.lock().unwrap_or_else(|e| e.into_inner());
        if self.log_next_report.swap(false, Ordering::Relaxed) {
            eprintln!("dxgi-wayland: surface: {report}");
        }
        *latest = Some(report);
        vk::Result::SUCCESS.as_raw()
    }
}
