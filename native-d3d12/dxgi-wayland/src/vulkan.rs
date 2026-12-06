//! The adapters, from a Vulkan instance of our own (vkd3d-proton keeps its own and does not
//! export it). Made once per process and kept: memory budgets are asked of it later.
//!
//! The order follows what a native vkd3d-proton does in `D3D12CreateDevice` (which ignores
//! the adapter it is given): `VKD3D_VULKAN_DEVICE` (an index), else the first discrete GPU,
//! else the first integrated one, else the first device, among those at Vulkan 1.3 or later
//! whose name contains `VKD3D_FILTER_DEVICE_NAME`. That device is adapter 0, so adapter 0 is
//! the card a D3D12 device lands on; the others follow in Vulkan order.

use ash::vk;
use std::ffi::CStr;
use std::sync::OnceLock;

pub struct Gpu {
    pub physical: vk::PhysicalDevice,
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub kind: vk::PhysicalDeviceType,
    pub api: u32,
    pub uuid: [u8; 16],
    pub luid: [u8; 8],
    /// The size of the device-local heaps, and of the others.
    pub local: u64,
    pub shared: u64,
    pub budget: bool,
}

pub struct Vulkan {
    instance: ash::Instance,
    /// Adapter order (see the module text); `selected` is index 0.
    pub gpus: Vec<Gpu>,
}

// The instance is only read after creation.
unsafe impl Send for Vulkan {}
unsafe impl Sync for Vulkan {}

static VULKAN: OnceLock<Option<Vulkan>> = OnceLock::new();
static ENTRY: OnceLock<Option<ash::Entry>> = OnceLock::new();

/// `libvulkan.so.1`, the one vkd3d-proton opens too.
pub fn entry() -> Option<&'static ash::Entry> {
    ENTRY
        .get_or_init(|| match unsafe { ash::Entry::load() } {
            Ok(e) => Some(e),
            Err(e) => {
                eprintln!("dxgi-wayland: no Vulkan loader: {e}");
                None
            }
        })
        .as_ref()
}

pub fn get() -> Option<&'static Vulkan> {
    VULKAN
        .get_or_init(|| match unsafe { Vulkan::new() } {
            Ok(v) => Some(v),
            Err(e) => {
                eprintln!("dxgi-wayland: no Vulkan adapters: {e}");
                None
            }
        })
        .as_ref()
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

impl Vulkan {
    unsafe fn new() -> Result<Vulkan, String> {
        let entry = entry().ok_or("no Vulkan loader")?;
        let app = vk::ApplicationInfo::default()
            .application_name(c"dxgi-wayland")
            .api_version(vk::API_VERSION_1_1);
        let info = vk::InstanceCreateInfo::default().application_info(&app);
        let instance = unsafe { entry.create_instance(&info, None) }.map_err(|e| format!("vkCreateInstance: {e}"))?;
        let physical = unsafe { instance.enumerate_physical_devices() }.map_err(|e| e.to_string())?;
        let mut all = Vec::new();
        for (i, &p) in physical.iter().enumerate() {
            all.push(unsafe { describe(&instance, p, i) });
        }
        // vkd3d-proton's choice.
        let filter = env("VKD3D_FILTER_DEVICE_NAME");
        let index = env("VKD3D_VULKAN_DEVICE").and_then(|s| s.parse::<usize>().ok());
        let usable = |g: &Gpu| g.api >= vk::API_VERSION_1_3;
        let mut chosen = index.filter(|&i| i < all.len() && usable(&all[i]));
        if chosen.is_none() {
            let passes = |g: &Gpu| usable(g) && filter.as_deref().is_none_or(|f| g.name.contains(f));
            chosen = all
                .iter()
                .position(|g| passes(g) && g.kind == vk::PhysicalDeviceType::DISCRETE_GPU)
                .or_else(|| all.iter().position(|g| passes(g) && g.kind == vk::PhysicalDeviceType::INTEGRATED_GPU));
        }
        let chosen = chosen.unwrap_or(0);
        let mut gpus = Vec::with_capacity(all.len());
        if !all.is_empty() {
            gpus.push(all.remove(chosen));
        }
        gpus.extend(all);
        Ok(Vulkan { instance, gpus })
    }

    /// Budget and use of the device-local heaps (`local`) or of the others, in bytes:
    /// `VK_EXT_memory_budget` (this process), else the heap sizes and no use.
    pub fn budget(&self, gpu: &Gpu, local: bool) -> (u64, u64) {
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut props = vk::PhysicalDeviceMemoryProperties2::default();
        if gpu.budget {
            props = props.push_next(&mut budget);
        }
        unsafe { self.instance.get_physical_device_memory_properties2(gpu.physical, &mut props) };
        let heaps = props.memory_properties.memory_heaps_as_slice().to_vec();
        let mut out = (0u64, 0u64);
        for (i, h) in heaps.iter().enumerate() {
            if h.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL) != local {
                continue;
            }
            if gpu.budget {
                out.0 += budget.heap_budget[i];
                out.1 += budget.heap_usage[i];
            } else {
                out.0 += h.size;
            }
        }
        out
    }
}

unsafe fn describe(instance: &ash::Instance, p: vk::PhysicalDevice, index: usize) -> Gpu {
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
    unsafe { instance.get_physical_device_properties2(p, &mut props) };
    let base = props.properties;
    let name = unsafe { CStr::from_ptr(base.device_name.as_ptr()) }.to_string_lossy().into_owned();
    let memory = unsafe { instance.get_physical_device_memory_properties(p) };
    let (mut local, mut shared) = (0, 0);
    for h in memory.memory_heaps_as_slice() {
        if h.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL) {
            local += h.size;
        } else {
            shared += h.size;
        }
    }
    let budget = unsafe { instance.enumerate_device_extension_properties(p) }
        .unwrap_or_default()
        .iter()
        .any(|e| e.extension_name_as_c_str().is_ok_and(|n| n == ash::ext::memory_budget::NAME));
    // A LUID of our own when the driver gives none (NVIDIA and Mesa on Linux do not):
    // the device UUID folded, never zero, so it stays the same across runs.
    let luid = if id.device_luid_valid != 0 {
        id.device_luid
    } else {
        let mut l = [0u8; 8];
        for (i, b) in id.device_uuid.iter().enumerate() {
            l[i % 8] ^= *b;
        }
        l[7] = 0x40 | (index as u8 & 0x3f);
        l
    };
    Gpu {
        physical: p,
        name,
        vendor: base.vendor_id,
        device: base.device_id,
        kind: base.device_type,
        api: base.api_version,
        uuid: id.device_uuid,
        luid,
        local,
        shared,
        budget,
    }
}
