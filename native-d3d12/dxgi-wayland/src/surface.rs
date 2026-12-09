//! The `IDXGIVkSurfaceFactory` vkd3d-proton asks for a `VkSurfaceKHR` on its own instance:
//! a Wayland or XCB surface for the supplied native window. While it is at it, it
//! records what the surface offers (formats, colour spaces, present modes, image counts).

use crate::vkd3d::{IDXGIVkSurfaceFactory, IDXGIVkSurfaceFactory_Impl, VkHandle};
use crate::window::Window;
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

#[derive(Clone, Copy)]
enum NativeSurface {
    Wayland { display: *mut c_void, surface: *mut c_void },
    Xcb { connection: *mut c_void, window: u32 },
}

impl NativeSurface {
    unsafe fn create(self, entry: &ash::Entry, instance: &ash::Instance) -> Result<vk::SurfaceKHR, vk::Result> {
        match self {
            Self::Wayland { display, surface } => {
                let wayland = ash::khr::wayland_surface::Instance::new(entry, instance);
                let info = vk::WaylandSurfaceCreateInfoKHR::default().display(display.cast()).surface(surface.cast());
                unsafe { wayland.create_wayland_surface(&info, None) }.inspect_err(|e| {
                    eprintln!("dxgi-wayland: vkCreateWaylandSurfaceKHR: {e}");
                })
            }
            Self::Xcb { connection, window } => {
                // ash installs panic stubs for missing extension procedures. Check on
                // this particular provider instance, not DXGI's enumeration instance.
                if unsafe { entry.get_instance_proc_addr(instance.handle(), c"vkCreateXcbSurfaceKHR".as_ptr()) }.is_none() {
                    eprintln!("dxgi-wayland: provider instance lacks vkCreateXcbSurfaceKHR (VK_KHR_xcb_surface)");
                    return Err(vk::Result::ERROR_EXTENSION_NOT_PRESENT);
                }
                let xcb = ash::khr::xcb_surface::Instance::new(entry, instance);
                let info = vk::XcbSurfaceCreateInfoKHR::default().connection(connection.cast()).window(window);
                unsafe { xcb.create_xcb_surface(&info, None) }.inspect_err(|e| {
                    eprintln!("dxgi-wayland: vkCreateXcbSurfaceKHR for window {window:#x}: {e}");
                })
            }
        }
    }
}

#[implement(IDXGIVkSurfaceFactory)]
pub struct SurfaceFactory {
    native: NativeSurface,
    pub report: Mutex<Option<SurfaceReport>>,
    log_next_report: AtomicBool,
}

pub use {SurfaceFactory as WaylandSurfaceFactory, SurfaceFactory_Impl as WaylandSurfaceFactory_Impl};

// The borrowed native handles are only handed to Vulkan.
unsafe impl Send for SurfaceFactory {}
unsafe impl Sync for SurfaceFactory {}

impl SurfaceFactory {
    pub fn new(display: *mut c_void, surface: *mut c_void) -> Self {
        Self::with_native(NativeSurface::Wayland { display, surface })
    }

    pub(crate) fn for_window(window: Window<'_>) -> Self {
        match window {
            Window::Wayland(w) => Self::new(w.display, w.surface),
            Window::Xcb(w) => Self::with_native(NativeSurface::Xcb { connection: w.connection, window: w.window }),
        }
    }

    fn with_native(native: NativeSurface) -> Self {
        Self { native, report: Mutex::new(None), log_next_report: AtomicBool::new(false) }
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

impl IDXGIVkSurfaceFactory_Impl for SurfaceFactory_Impl {
    unsafe fn CreateSurface(&self, instance: VkHandle, physical: VkHandle, out: *mut u64) -> i32 {
        let Some(entry) = crate::vulkan::entry() else {
            return vk::Result::ERROR_INITIALIZATION_FAILED.as_raw();
        };
        let instance = unsafe { ash::Instance::load(entry.static_fn(), vk::Instance::from_raw(instance as u64)) };
        let physical = vk::PhysicalDevice::from_raw(physical as u64);
        let surface = match unsafe { self.native.create(entry, &instance) } {
            Ok(s) => s,
            Err(e) => return e.as_raw(),
        };
        if let NativeSurface::Xcb { window, .. } = self.native {
            crate::log!("XCB surface for window {window:#x}");
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_xcb_proc_returns_extension_error() {
        unsafe extern "system" fn missing(_: vk::Instance, _: *const core::ffi::c_char) -> vk::PFN_vkVoidFunction {
            None
        }
        unsafe {
            let entry = ash::Entry::from_static_fn(ash::StaticFn { get_instance_proc_addr: missing });
            let instance = ash::Instance::load(entry.static_fn(), vk::Instance::null());
            let native = NativeSurface::Xcb { connection: core::ptr::dangling_mut(), window: 1 };
            assert_eq!(native.create(&entry, &instance), Err(vk::Result::ERROR_EXTENSION_NOT_PRESENT));
        }
    }
}
