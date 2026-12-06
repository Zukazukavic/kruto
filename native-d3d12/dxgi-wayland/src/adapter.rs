//! `IDXGIAdapter4` and its ancestors, for one Vulkan physical device. No outputs.

use crate::vulkan::Gpu;
use crate::{PrivateData, query};
use ash::vk;
use core::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, HANDLE, LUID};
use windows::Win32::Graphics::Dxgi::*;
use windows_core::{GUID, IUnknown, Ref, implement};

pub fn luid(g: &Gpu) -> LUID {
    LUID {
        LowPart: u32::from_le_bytes(g.luid[0..4].try_into().unwrap()),
        HighPart: i32::from_le_bytes(g.luid[4..8].try_into().unwrap()),
    }
}

#[implement(IDXGIAdapter4)]
pub struct Adapter {
    gpu: usize,
    factory: IDXGIFactory7,
    reserved: [AtomicU64; 2],
    private: PrivateData,
}

impl Adapter {
    pub fn create(gpu: usize, factory: IDXGIFactory7) -> IDXGIAdapter4 {
        Adapter { gpu, factory, reserved: Default::default(), private: PrivateData::default() }.into()
    }

    fn gpu(&self) -> &'static Gpu {
        &crate::vulkan::get().expect("adapters exist only with Vulkan").gpus[self.gpu]
    }

    fn desc3(&self) -> DXGI_ADAPTER_DESC3 {
        let g = self.gpu();
        let mut d = DXGI_ADAPTER_DESC3 {
            VendorId: g.vendor,
            DeviceId: g.device,
            SubSysId: 0,
            Revision: 0,
            DedicatedVideoMemory: if g.kind == vk::PhysicalDeviceType::CPU { 0 } else { g.local as usize },
            DedicatedSystemMemory: 0,
            SharedSystemMemory: g.shared as usize,
            AdapterLuid: luid(g),
            Flags: if g.kind == vk::PhysicalDeviceType::CPU { DXGI_ADAPTER_FLAG3_SOFTWARE } else { DXGI_ADAPTER_FLAG3_NONE },
            GraphicsPreemptionGranularity: DXGI_GRAPHICS_PREEMPTION_DMA_BUFFER_BOUNDARY,
            ComputePreemptionGranularity: DXGI_COMPUTE_PREEMPTION_DMA_BUFFER_BOUNDARY,
            ..Default::default()
        };
        for (i, c) in g.name.encode_utf16().take(127).enumerate() {
            d.Description[i] = c;
        }
        d
    }
}

impl IDXGIObject_Impl for Adapter_Impl {
    fn SetPrivateData(&self, name: *const GUID, size: u32, data: *const c_void) -> windows_core::Result<()> {
        self.private.set(name, size, data)
    }
    fn SetPrivateDataInterface(&self, name: *const GUID, object: Ref<IUnknown>) -> windows_core::Result<()> {
        self.private.set_interface(name, object.as_ref())
    }
    fn GetPrivateData(&self, name: *const GUID, size: *mut u32, data: *mut c_void) -> windows_core::Result<()> {
        self.private.get(name, size, data)
    }
    fn GetParent(&self, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        unsafe { query(&self.factory, riid, out) }
    }
}

impl IDXGIAdapter_Impl for Adapter_Impl {
    fn EnumOutputs(&self, _index: u32) -> windows_core::Result<IDXGIOutput> {
        // Wayland gives no global positions or modes to make outputs of.
        Err(DXGI_ERROR_NOT_FOUND.into())
    }
    fn GetDesc(&self) -> windows_core::Result<DXGI_ADAPTER_DESC> {
        let d = self.desc3();
        Ok(DXGI_ADAPTER_DESC {
            Description: d.Description,
            VendorId: d.VendorId,
            DeviceId: d.DeviceId,
            SubSysId: d.SubSysId,
            Revision: d.Revision,
            DedicatedVideoMemory: d.DedicatedVideoMemory,
            DedicatedSystemMemory: d.DedicatedSystemMemory,
            SharedSystemMemory: d.SharedSystemMemory,
            AdapterLuid: d.AdapterLuid,
        })
    }
    fn CheckInterfaceSupport(&self, _name: *const GUID) -> windows_core::Result<i64> {
        // As on Windows for D3D12 (and there is no D3D10/11 here).
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
}

impl IDXGIAdapter1_Impl for Adapter_Impl {
    fn GetDesc1(&self) -> windows_core::Result<DXGI_ADAPTER_DESC1> {
        let d = self.desc3();
        Ok(DXGI_ADAPTER_DESC1 {
            Description: d.Description,
            VendorId: d.VendorId,
            DeviceId: d.DeviceId,
            SubSysId: d.SubSysId,
            Revision: d.Revision,
            DedicatedVideoMemory: d.DedicatedVideoMemory,
            DedicatedSystemMemory: d.DedicatedSystemMemory,
            SharedSystemMemory: d.SharedSystemMemory,
            AdapterLuid: d.AdapterLuid,
            Flags: d.Flags.0 as u32,
        })
    }
}

impl IDXGIAdapter2_Impl for Adapter_Impl {
    fn GetDesc2(&self) -> windows_core::Result<DXGI_ADAPTER_DESC2> {
        let d = self.desc3();
        Ok(DXGI_ADAPTER_DESC2 {
            Description: d.Description,
            VendorId: d.VendorId,
            DeviceId: d.DeviceId,
            SubSysId: d.SubSysId,
            Revision: d.Revision,
            DedicatedVideoMemory: d.DedicatedVideoMemory,
            DedicatedSystemMemory: d.DedicatedSystemMemory,
            SharedSystemMemory: d.SharedSystemMemory,
            AdapterLuid: d.AdapterLuid,
            Flags: d.Flags.0 as u32,
            GraphicsPreemptionGranularity: d.GraphicsPreemptionGranularity,
            ComputePreemptionGranularity: d.ComputePreemptionGranularity,
        })
    }
}

impl IDXGIAdapter3_Impl for Adapter_Impl {
    fn RegisterHardwareContentProtectionTeardownStatusEvent(&self, _event: HANDLE) -> windows_core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn UnregisterHardwareContentProtectionTeardownStatus(&self, _cookie: u32) {}

    /// `VK_EXT_memory_budget` on our own instance: budget and use of this process, summed
    /// over the device-local heaps (`LOCAL`) or the others (`NON_LOCAL`).
    fn QueryVideoMemoryInfo(
        &self,
        node: u32,
        group: DXGI_MEMORY_SEGMENT_GROUP,
        info: *mut DXGI_QUERY_VIDEO_MEMORY_INFO,
    ) -> windows_core::Result<()> {
        let info = unsafe { info.as_mut() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let local = match group {
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL => true,
            DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL => false,
            _ => return Err(E_INVALIDARG.into()),
        };
        if node != 0 {
            return Err(E_INVALIDARG.into());
        }
        let v = crate::vulkan::get().ok_or(windows_core::Error::from(DXGI_ERROR_INVALID_CALL))?;
        let (budget, usage) = v.budget(self.gpu(), local);
        *info = DXGI_QUERY_VIDEO_MEMORY_INFO {
            Budget: budget,
            CurrentUsage: usage,
            AvailableForReservation: budget / 2,
            CurrentReservation: self.reserved[!local as usize].load(Ordering::Relaxed),
        };
        Ok(())
    }
    fn SetVideoMemoryReservation(&self, node: u32, group: DXGI_MEMORY_SEGMENT_GROUP, reservation: u64) -> windows_core::Result<()> {
        let i = match group {
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL => 0,
            DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL => 1,
            _ => return Err(E_INVALIDARG.into()),
        };
        if node != 0 {
            return Err(E_INVALIDARG.into());
        }
        // Recorded and reported back; nothing is held for it.
        self.reserved[i].store(reservation, Ordering::Relaxed);
        Ok(())
    }
    fn RegisterVideoMemoryBudgetChangeNotificationEvent(&self, _event: HANDLE) -> windows_core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn UnregisterVideoMemoryBudgetChangeNotification(&self, _cookie: u32) {}
}

impl IDXGIAdapter4_Impl for Adapter_Impl {
    fn GetDesc3(&self) -> windows_core::Result<DXGI_ADAPTER_DESC3> {
        Ok(self.desc3())
    }
}
