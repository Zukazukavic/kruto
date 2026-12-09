use super::*;
use crate::list::{TestList, hud_tests::{isolated, submit}};
use crate::queue::split_tests::Target;
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};

fn output() -> Target {
    Target::committed(D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 3840, Height: 2160,
        DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    }, 0x8)
}

fn descriptor(output: &Target) -> DispatchUpscale {
    // SAFETY: this C descriptor contains only scalars and raw pointers.
    let mut d: DispatchUpscale = unsafe { std::mem::zeroed() };
    d.header = Header::new(ffx::DISPATCH_UPSCALE);
    d.resources[OUTPUT].resource = output.0.cast_mut().cast();
    d.resources[OUTPUT].state = ffx::STATE_UNORDERED_ACCESS;
    d
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_missing_fsr_input_does_not_write_output() {
    isolated(|| {
        let output = output();
        let copy = crate::resource::host_copy(output.0).unwrap();
        copy.hud_content.corrected_draw();
        assert!(copy.hud_content.presented());
        // Validation precedes the provider call. No SDK context to destroy.
        assert!(ffx::api(ffx::Library::Amd).is_none());
        let ctx = Context { runtime: Some(Arc::new(Runtime {
            max_upscale: [3840, 2160],
            #[cfg(larp_vk_fsr)] native: None,
            library: ffx::Library::Amd, context: Mutex::new(std::ptr::null_mut()),
        })) };
        let d = descriptor(&output);
        let list = TestList::new();
        assert_eq!(dispatch(&ctx, 0, std::ptr::from_ref(&d).cast(), list.0), ffx::ERROR);
        submit(list);
        assert!(copy.hud_content.presented(), "validation failure did not record pixels");
    });
}

#[cfg(larp_vk_fsr)]
#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_upscaler_output_coverage() { check_provider(true); }

#[cfg(larp_vk_fsr)]
#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_disabled_upscaler_has_no_observer() { check_provider(false); }

#[cfg(larp_vk_fsr)]
fn check_provider(edges: bool) {
    // A provider double records actual pixels with no SDK or shaders.
    struct Clear(bool);
    impl vulkan::ContextBackend for Clear {
        fn evaluate(&self, list: &crate::host::HostList, host: &[Option<&crate::d3d12::ID3D12Resource>], d: &mut DispatchUpscale,
            recorded: Option<&dyn Fn([u32; 2])>,
        ) -> Result<(), String> {
            let dst = host[OUTPUT].unwrap();
            let rtv = crate::host::host().unwrap().rtv(0, Some(dst), None);
            let (uav, rt) = (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_RENDER_TARGET);
            let rect = windows::Win32::Foundation::RECT { right: d.upscale[0] as i32, bottom: d.upscale[1] as i32, ..Default::default() };
            // SAFETY: live RTV; the caller holds this output in UAV state.
            unsafe {
                list.list.ResourceBarrier(&[crate::host::transition(dst, uav, rt)]);
                list.list.ClearRenderTargetView(rtv, &[0.; 4], Some(&[rect]));
                list.list.ResourceBarrier(&[crate::host::transition(dst, rt, uav)]);
            }
            assert_eq!(recorded.is_some(), self.0);
            if let Some(recorded) = recorded { recorded(d.upscale); }
            Ok(())
        }
        fn query(&self, _: *mut u8) -> Option<u32> { None }
    }
    crate::list::hud_tests::isolated_with(edges, || {
        let output = output();
        let copy = crate::resource::host_copy(output.0).unwrap();
        let input = crate::list::hud_tests::surface(1, 1, 0x40);
        let mut d = descriptor(&output);
        for i in REQUIRED {
            d.resources[i].resource = input.0.cast_mut().cast();
            d.resources[i].state = ffx::STATE_COMPUTE_READ;
        }
        let ctx = Context { runtime: Some(Arc::new(Runtime {
            max_upscale: [3840, 2160], native: Some(Box::new(Clear(edges))),
            library: ffx::Library::Amd, context: Mutex::new(std::ptr::null_mut()),
        })) };
        for (extent, presented, corrected) in [([1, 1], false, true), ([1, 1], true, false), ([3840, 2160], false, false)] {
            copy.hud_content.corrected_draw();
            if presented { assert!(copy.hud_content.presented()); }
            d.upscale = extent;
            let list = TestList::new();
            assert_eq!(dispatch(&ctx, 0, std::ptr::from_ref(&d).cast(), list.0), ffx::OK);
            submit(list);
            assert_eq!(copy.hud_content.presented(), !edges || corrected, "{extent:?} over presented={presented}");
        }
    });
}
