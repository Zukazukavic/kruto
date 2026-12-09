use super::*;
use crate::gputest;
#[test]
#[ignore = "needs NVIDIA GPU and native NGX; run separately under GPU lock"]
fn device_dlss_jittered_pan_then_d3d12_draw_readback() {
    let gpu = gputest::gpu();
    let dev = gpu.device();
    let bridge = Device::query(dev, gpu.host.graphics_queue())
        .expect("inspect the device vkd3d actually created");
    let heap_enabled = bridge
        .device_extensions
        .iter()
        .any(|ext| ext.as_c_str() == c"VK_EXT_descriptor_heap");
    drop(bridge);
    let prepared = prepare();
    if heap_enabled {
        assert_eq!(prepared.unwrap_err(), HEAP_INCOMPATIBLE);
        assert!(sr().is_none(), "refused provider was published");
        eprintln!("{HEAP_INCOMPATIBLE} (expected refusal)");
        return;
    }
    prepared.expect("Vulkan SR preparation (including extension check and create probe)");
    let provider = sr().unwrap();
    let mut retained = None;
    crate::vk_interop::device_test::pan(
        &gpu,
        &provider.bridge,
        crate::vk_interop::trace(),
        crate::vk_interop::device_test::Output::Float,
        |l| {
            let hp = {
                let _guard = lock();
                provider
                    .create(l, [320, 180], [640, 360], 0, super::super::DLSS_MV_LOW_RES)
                    .unwrap()
            };
            let feature = std::sync::Arc::new(Feature::from(super::super::NativeFeature {
                handle: hp.0,
                params: hp.1,
                render: [320, 180],
                output: [640, 360],
                auto_exposure: false,
                display_resolution_mv: false,
                history: Default::default(),
            }));
            retained = Some(feature.clone());
            feature
        },
        |l, feature, resources, jitter, reset, observe| {
            let _guard = lock();
            let result = provider.evaluate_observed(
                l,
                feature,
                resources.map(Interface::as_raw),
                Frame {
                    render: [320, 180],
                    jitter: [jitter, 0.],
                    scale: [1.; 2],
                    exposure: 1.,
                    ms: 16.67,
                    reset: i32::from(reset),
                },
                |cmd, image, after| observe(cmd, image.image, after),
            );
            assert!(succeeded(result), "NGX eval");
        },
    );
    let feature = retained.unwrap();
    assert_eq!(std::sync::Arc::strong_count(&feature), 1);
    let before = super::super::RELEASED.load(Relaxed);
    crate::queue::split_tests::PresentQueue::new().during_turn(|| {
        drop(feature);
        assert_eq!(super::super::RELEASED.load(Relaxed), before);
    });
    assert_eq!(super::super::RELEASED.load(Relaxed), before + 1);
}
