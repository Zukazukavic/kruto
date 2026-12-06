//! vkd3d-proton's own presentation interfaces (`vkd3d_swapchain_factory.idl`), which a
//! native build reaches by `QueryInterface` on an `ID3D12CommandQueue`.

#![allow(non_snake_case, non_camel_case_types, clippy::upper_case_acronyms)]

use core::ffi::c_void;
use windows::Win32::Foundation::{HANDLE, RECT};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_COLOR_SPACE_TYPE, DXGI_RGB};
use windows::Win32::Graphics::Dxgi::{
    DXGI_HDR_METADATA_HDR10, DXGI_HDR_METADATA_TYPE, DXGI_PRESENT_PARAMETERS, DXGI_SWAP_CHAIN_DESC1,
};
use windows_core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, interface};

/// `VkInstance`, `VkPhysicalDevice`: dispatchable handles (pointers).
pub type VkHandle = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DXGI_VK_HDR_METADATA {
    pub Type: DXGI_HDR_METADATA_TYPE,
    pub HDR10: DXGI_HDR_METADATA_HDR10,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct DXGI_VK_FRAME_STATISTICS {
    pub PresentCount: u64,
    /// On a native build: `CLOCK_MONOTONIC` nanoseconds (vkd3d-proton's
    /// `vkd3d_get_current_time_ns`), not QPC ticks.
    pub PresentQPCTime: u64,
}

#[interface("1e7895a1-1bc3-4f9c-a670-290a4bc9581a")]
pub unsafe trait IDXGIVkSurfaceFactory: IUnknown {
    /// Returns a `VkResult`; writes a `VkSurfaceKHR` (a 64-bit handle).
    pub fn CreateSurface(&self, instance: VkHandle, physical_device: VkHandle, surface: *mut u64) -> i32;
}

#[interface("e4a9059e-b569-46ab-8de7-501bd2bc7f7a")]
pub unsafe trait IDXGIVkSwapChain: IUnknown {
    pub fn GetDesc(&self, desc: *mut DXGI_SWAP_CHAIN_DESC1) -> HRESULT;
    pub fn GetAdapter(&self, riid: *const GUID, object: *mut *mut c_void) -> HRESULT;
    pub fn GetDevice(&self, riid: *const GUID, device: *mut *mut c_void) -> HRESULT;
    pub fn GetImage(&self, buffer: u32, riid: *const GUID, object: *mut *mut c_void) -> HRESULT;
    pub fn GetImageIndex(&self) -> u32;
    pub fn GetFrameLatency(&self) -> u32;
    pub fn GetFrameLatencyEvent(&self) -> HANDLE;
    pub fn ChangeProperties(
        &self,
        desc: *const DXGI_SWAP_CHAIN_DESC1,
        node_masks: *const u32,
        present_queues: *const *mut c_void,
    ) -> HRESULT;
    pub fn SetPresentRegion(&self, region: *const RECT) -> HRESULT;
    pub fn SetGammaControl(&self, count: u32, points: *const DXGI_RGB) -> HRESULT;
    pub fn SetFrameLatency(&self, max_latency: u32) -> HRESULT;
    pub fn Present(&self, sync_interval: u32, flags: u32, parameters: *const DXGI_PRESENT_PARAMETERS) -> HRESULT;
    pub fn CheckColorSpaceSupport(&self, color_space: DXGI_COLOR_SPACE_TYPE) -> u32;
    pub fn SetColorSpace(&self, color_space: DXGI_COLOR_SPACE_TYPE) -> HRESULT;
    pub fn SetHDRMetaData(&self, metadata: *const DXGI_VK_HDR_METADATA) -> HRESULT;
}

#[interface("785326d4-b77b-4826-ae70-8d08308ee6d1")]
pub unsafe trait IDXGIVkSwapChain1: IDXGIVkSwapChain {
    pub fn GetLastPresentCount(&self, count: *mut u64);
    pub fn GetFrameStatistics(&self, statistics: *mut DXGI_VK_FRAME_STATISTICS);
}

#[interface("aed91093-e02e-458c-bdef-a97da1a7e6d2")]
pub unsafe trait IDXGIVkSwapChain2: IDXGIVkSwapChain1 {
    pub fn SetTargetFrameRate(&self, frame_rate: f64);
}

#[interface("e7d6c3ca-23a0-4e08-9f2f-ea5231df6633")]
pub unsafe trait IDXGIVkSwapChainFactory: IUnknown {
    pub fn CreateSwapChain(
        &self,
        surface_factory: *mut c_void,
        desc: *const DXGI_SWAP_CHAIN_DESC1,
        swap_chain: *mut *mut c_void,
    ) -> HRESULT;
}
