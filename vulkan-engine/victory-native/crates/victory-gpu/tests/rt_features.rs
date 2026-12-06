//! What the host Direct3D 12 says of ray tracing (not run by default:
//! `cargo test ... --test rt_features -- --ignored --nocapture`).
//!
//! It makes a device and asks for features. Nothing is recorded, built or
//! drawn. `VKD3D_FILTER_DEVICE_NAME` chooses the card.
#![cfg(any(windows, victory_linux_d3d12))]

// Linked for its Linux side: `win32-linux` brings the Direct3D 12 library.
use victory_gpu as _;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

#[test]
#[ignore = "a feasibility check, run by hand on a chosen card"]
fn what_the_host_says_of_ray_tracing() {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creation.
    let made = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) };
    println!("rt-check: card filter {:?}", std::env::var("VKD3D_FILTER_DEVICE_NAME").ok());
    println!("rt-check: D3D12CreateDevice(12_0) = {made:?}");
    let Some(device) = device else {
        println!("rt-check: no device");
        return;
    };

    let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: the feature query writes the structure of the given size.
    let asked =
        unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32) };
    println!(
        "rt-check: OPTIONS5 = {asked:?}: RaytracingTier {} (10 = 1.0, 11 = 1.1, 12 = 1.2), RenderPassesTier {}, SRVOnlyTiledResourceTier3 {}",
        o5.RaytracingTier.0, o5.RenderPassesTier.0, o5.SRVOnlyTiledResourceTier3.0
    );

    // The highest shader model, asked from 6.9 downwards (a host answers
    // E_INVALIDARG to a model it has never heard of).
    for ask in [0x69, 0x68, 0x67, 0x66, 0x65] {
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL(ask) };
        // SAFETY: as above.
        let asked = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32)
        };
        if asked.is_ok() {
            println!("rt-check: SHADER_MODEL asked {ask:#x} = highest {:#x}", model.HighestShaderModel.0);
            break;
        }
        println!("rt-check: SHADER_MODEL asked {ask:#x} = {asked:?}");
    }

    let mut levels = [D3D_FEATURE_LEVEL_12_0, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_1, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_2];
    let mut fl = D3D12_FEATURE_DATA_FEATURE_LEVELS {
        NumFeatureLevels: levels.len() as u32,
        pFeatureLevelsRequested: levels.as_mut_ptr(),
        ..Default::default()
    };
    // SAFETY: as above; `levels` outlives the call.
    let asked =
        unsafe { device.CheckFeatureSupport(D3D12_FEATURE_FEATURE_LEVELS, (&raw mut fl).cast(), size_of_val(&fl) as u32) };
    println!("rt-check: FEATURE_LEVELS = {asked:?}: highest {:#x}", fl.MaxSupportedFeatureLevel.0);

    println!("rt-check: ID3D12Device5 = {}", device.cast::<ID3D12Device5>().is_ok());
    println!("rt-check: ID3D12Device8 = {}", device.cast::<ID3D12Device8>().is_ok());
}
