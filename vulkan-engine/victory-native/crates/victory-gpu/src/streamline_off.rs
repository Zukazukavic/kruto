//! `crate::streamline` where there is no Streamline (Linux against native
//! vkd3d-proton): NVIDIA's Streamline, DLSS and Frame Generation are Windows
//! DLLs, so they are compiled out. Every call answers as Streamline does when
//! it is not asked for (`VICTORY_DLSS` and `VICTORY_FRAMEGEN` unset): nothing
//! is proxied, nothing is tagged, one frame is shown per frame rendered.

use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Device, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{IDXGIFactory2, IDXGISwapChain3};

/// The host device was made: no queue of Streamline's.
pub(crate) fn device_made(_device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    None
}

/// A submission went to the card.
pub(crate) fn submitted(_id: u64) {}

/// A submission with a picture without the interface went to the card.
pub(crate) fn hudless_submitted(_id: u64) {}

/// The frame-rate line's Streamline part: none.
pub(crate) fn line(_frames: f64) {}

/// Frames shown for each frame rendered.
pub(crate) fn shown_per_frame() -> u32 {
    1
}

/// Frame generation is on.
pub(crate) fn framegen_live() -> bool {
    false
}

/// The settings menu asked for frame generation: there is none.
pub(crate) fn set_framegen(times: u32) {
    if times > 1 {
        tracing::info!(times, "DLSS Frame Generation asked from the settings menu: not in this build (Windows only)");
    }
}

/// The swap chain is being resized.
pub(crate) fn resizing() {}

/// The planes a present shows.
pub(crate) struct Planes<'a> {
    #[allow(dead_code)]
    pub base: (&'a ID3D12Resource, u32),
    #[allow(dead_code)]
    pub overlay: Option<(&'a ID3D12Resource, u32)>,
    #[allow(dead_code)]
    pub size: [u32; 2],
}

/// What [`present_begins`] began: never anything.
pub(crate) enum Presenting {}

pub(crate) fn present_begins(_frame: u64, _planes: Planes<'_>) -> Option<Presenting> {
    None
}

pub(crate) fn present_called(_presenting: &Option<Presenting>) -> Option<std::time::Instant> {
    None
}

pub(crate) fn present_returned(_called: Option<std::time::Instant>) {}

pub(crate) fn present_ends(_presenting: Option<Presenting>) {}

/// The factory that makes the swap chain: the host's own.
pub(crate) fn swap_chain_factory(_factory: &IDXGIFactory2) -> Option<(IDXGIFactory2, ID3D12CommandQueue)> {
    None
}

pub(crate) fn swap_chain_made(_proxied: bool, _error: Option<&windows::core::Error>) {}

/// The swap chain as made.
pub(crate) fn present_hooked(swap_chain: IDXGISwapChain3) -> IDXGISwapChain3 {
    swap_chain
}

/// Whether draws into the shown picture are watched for the picture without
/// the interface.
pub(crate) fn hudless_wanted() -> bool {
    false
}

pub(crate) fn before_target_draw(
    _list: &crate::host::HostList,
    _target: crate::object::This,
    _pipeline: &crate::pipeline::host::HostPipeline,
    _triangle: bool,
) {
}

/// The lines of the start notice about DLSS and frame generation: none.
pub(crate) fn notice() -> Vec<String> {
    Vec::new()
}

/// The translated shaders' shader model (6.6, `ResourceDescriptorHeap[]`).
pub(crate) const SHADER_MODEL_NEEDED: (u32, u32) = (6, 6);

/// The highest shader model `device` runs, as (major, minor). Asked from 6.9
/// down: a runtime that does not know a model refuses the question. (As in
/// `streamline.rs`, which holds it on Windows.)
pub(crate) fn device_shader_model(device: &ID3D12Device) -> Option<(u32, u32)> {
    use windows::Win32::Graphics::Direct3D12::{D3D_SHADER_MODEL, D3D12_FEATURE_DATA_SHADER_MODEL, D3D12_FEATURE_SHADER_MODEL};
    (0x60..=0x69).rev().find_map(|v| {
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL(v) };
        // SAFETY: writes `model` of the given size.
        let ok = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32)
        }
        .is_ok();
        let m = model.HighestShaderModel.0 as u32;
        ok.then_some((m >> 4, m & 0xF))
    })
    .or(Some((5, 1)))
}

/// The file of the Direct3D 12 runtime this process loaded: Windows'
/// `D3D12Core.dll` there is none of here (vkd3d-proton is linked).
pub(crate) fn d3d12_core_path() -> Option<std::path::PathBuf> {
    None
}
