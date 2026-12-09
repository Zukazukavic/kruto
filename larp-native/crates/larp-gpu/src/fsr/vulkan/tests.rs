use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, c_char},
    mem::{MaybeUninit, offset_of},
};

#[test]
fn slow_dispatch_threshold_is_strict_and_keeps_each_hitch() {
    assert_eq!(slow_total_us(Duration::from_millis(50)), None);
    for us in [50_001, 50_002, 1_700_000] {
        assert_eq!(slow_total_us(Duration::from_micros(us)), Some(us));
    }
}
#[test]
fn descriptor_layout_matches_amd_api() {
    assert_eq!(size_of::<CreateUpscale>(), 48);
    assert_eq!(offset_of!(CreateUpscale, message), 40);
    assert_eq!(
        (
            size_of::<DispatchUpscale>(),
            offset_of!(DispatchUpscale, resources)
        ),
        (432, 24)
    );
    assert_eq!(
        (
            offset_of!(DispatchUpscale, jitter),
            offset_of!(DispatchUpscale, flags)
        ),
        (360, 428)
    );
    assert_eq!(
        (
            size_of::<Image>(),
            offset_of!(Image, format),
            offset_of!(Image, height)
        ),
        (32, 16, 24)
    );
}
#[test]
fn query_title_out_pointers_using_sdk_phase_and_halton_sequence() {
    let mut count = 0i32;
    let mut phase = [
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT,
        0,
        (1920u64 << 32) | 1280,
        (&raw mut count) as u64,
    ];
    assert_eq!(jitter_query(phase.as_mut_ptr().cast()), Some(0));
    assert_eq!(count, 18);
    let (mut x, mut y) = (0f32, 0f32);
    let mut offset = [
        ffx::QUERY_UPSCALE_JITTER_OFFSET,
        0,
        (18u64 << 32) | 19,
        (&raw mut x) as u64,
        (&raw mut y) as u64,
    ];
    assert_eq!(jitter_query(offset.as_mut_ptr().cast()), Some(0));
    assert_eq!(x, -0.25);
    assert!((y - 1. / 6.).abs() < 1e-6);
    offset[2] = 0;
    assert_ne!(jitter_query(offset.as_mut_ptr().cast()), Some(0));
}
#[test]
fn jitter_query_writes_only_requested_components_on_success() {
    for (want_x, want_y) in [(true, false), (false, true), (false, false)] {
        let (mut x, mut y) = (42.0f32, 42.0f32);
        let mut query = [
            ffx::QUERY_UPSCALE_JITTER_OFFSET,
            0,
            (18u64 << 32) | 19,
            if want_x { (&raw mut x) as u64 } else { 0 },
            if want_y { (&raw mut y) as u64 } else { 0 },
        ];
        assert_eq!(jitter_query(query.as_mut_ptr().cast()), Some(ffx::OK));
        assert_eq!(x, if want_x { -0.25 } else { 42.0 });
        assert!((y - if want_y { 1.0 / 6.0 } else { 42.0 }).abs() < 1e-6);
        query[2] = 0;
        (x, y) = (42., 42.);
        assert_ne!(jitter_query(query.as_mut_ptr().cast()), Some(ffx::OK));
        assert_eq!((x, y), (42., 42.));
    }
    let mut phase = [
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT,
        0,
        (1920u64 << 32) | 1280,
        0,
    ];
    assert_eq!(jitter_query(phase.as_mut_ptr().cast()), Some(ffx::OK));
}
#[test]
fn debug_view_cannot_add_a_second_borrowed_output_writer() {
    for title_flags in [0, 1, 2, 3, u32::MAX] {
        assert_eq!(sdk_dispatch_flags(title_flags), 0);
    }
}
#[test]
fn classic_descriptors_require_enabled_shader_features_and_no_heap() {
    let mut f = vk::PhysicalDeviceFeatures::default();
    assert!(requirements(&[], &f).is_err());
    f.shader_storage_image_write_without_format = 1;
    assert!(requirements(&[], &f).is_err());
    f.shader_storage_image_extended_formats = 1;
    assert!(requirements(&[], &f).is_ok());
    assert_eq!(
        requirements(&[c"VK_EXT_descriptor_heap".into()], &f).unwrap_err(),
        HEAP_INCOMPATIBLE
    );
}
#[test]
fn more_than_64_retained_recordings_preserve_distinct_storage() {
    use std::sync::atomic::AtomicU32;
    let mut slots = Slots(Vec::new());
    let mut list = Vec::new();
    for frame in 0..81 {
        slots
            .record(
                |_| Ok(AtomicU32::new(u32::MAX)),
                |slot, storage| {
                    assert_eq!(slot, frame);
                    storage.store(frame as u32, Relaxed);
                },
                |lease| list.push(lease),
            )
            .unwrap();
    }
    for (frame, storage) in list.iter().enumerate() {
        assert_eq!(storage.load(Relaxed), frame as u32);
    }
    drop(list.remove(3));
    slots
        .record(
            |_| panic!("reuse the released slot"),
            |slot, storage| {
                assert_eq!(slot, 3);
                storage.store(17, Relaxed);
            },
            |lease| list.push(lease),
        )
        .unwrap();
    assert_eq!(list[0].load(Relaxed), 0);
}

#[test]
fn discarded_recording_recreates_sdk_initialization_before_next_dispatch() {
    use std::cell::Cell;
    struct FakeSdk {
        init_copy_queued: Cell<bool>,
    }
    let create = || FakeSdk {
        init_copy_queued: Cell::new(true),
    };
    let mut history = History::new(create());
    let (a, receipt) = history.recording(1, |_| unreachable!()).unwrap();
    assert!(a.init_copy_queued.replace(false)); // SDK consumed the copy at record time
    let submitted = move || receipt.as_ref().unwrap().submitted();
    drop(submitted); // reset without running the deferred step
    let (b, receipt) = history.recording(2, |why| { assert_eq!(why, "discarded"); Some(create()) }).unwrap();
    assert!(!Arc::ptr_eq(&a, &b));
    assert!(b.init_copy_queued.replace(false));
    let (same, extra) = history.recording(2, |_| unreachable!()).unwrap();
    assert!(Arc::ptr_eq(&b, &same) && extra.is_none());
    receipt.as_ref().unwrap().submitted();
    drop(receipt);
    let (c, _pending) = history.recording(3, |_| unreachable!()).unwrap();
    assert!(Arc::ptr_eq(&b, &c) && !c.init_copy_queued.get());
}

#[test]
fn independent_unsubmitted_lists_do_not_depend_on_discardable_history() {
    let mut history = History::new(1);
    let (old, pending) = history.recording(31, |_| unreachable!()).unwrap();
    let (new, sent) = history.recording(32, |why| { assert_eq!(why, "different-pending-list"); Some(2) }).unwrap();
    assert_eq!((*old, *new), (1, 2));
    drop(pending); // cannot invalidate the replacement
    sent.unwrap().submitted();
    assert!(Arc::ptr_eq(
        &new,
        &history.recording(33, |_| unreachable!()).unwrap().0
    ));
}

#[cfg(not(feature = "linux-dxgi-forward"))]
#[test]
#[ignore = "requires native Vulkan FSR"]
fn device_outer_unlock_last_fsr_sdk_history_owner() {
    let gpu = crate::gputest::gpu();
    let dev = Device::query(gpu.device(), gpu.host.graphics_queue()).unwrap();
    let feature = Feature::new(Arc::new(dev), &CreateUpscale {
        header: ffx::Header::new(ffx::CREATE_UPSCALE), flags: 0,
        max_render: [320, 180], max_upscale: [640, 360], message: None,
    }, None).unwrap();
    let (state, sdk, receipt) = feature.recording(1).unwrap();
    drop(state);
    let displaced = Arc::downgrade(&sdk);
    drop((sdk, receipt)); // discard the list; history is the sole owner
    let before = SDK_RELEASES.get();
    let (state, _, receipt) = feature.recording(2).unwrap();
    assert!(receipt.is_some());
    assert_eq!(displaced.strong_count(), 1, "transfer the history reference itself");
    assert_eq!(SDK_RELEASES.get(), before, "native teardown inside history lock");
    drop(state);
    assert_eq!(displaced.strong_count(), 0);
    assert_eq!(SDK_RELEASES.get(), before + 1);
}

#[cfg(not(feature = "linux-dxgi-forward"))]
#[test]
#[ignore = "requires native Vulkan FSR"]
fn device_outer_unlock_vulkan_pool_and_image_view() {
    use crate::queue::split_tests::{PresentQueue, Target};
    let gpu = crate::gputest::gpu();
    let dev = Arc::new(Device::query(gpu.device(), gpu.host.graphics_queue()).unwrap());
    let target = Target::of(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM);
    let resource = crate::resource::host_resource(target.0).unwrap();
    let view = dev.view(resource, Usage::Sampled, 0, 0, |_| true).unwrap();
    let slot = Slot::new(dev.clone(), true).unwrap(); // first real descriptor pool
    PresentQueue::new().during_turn(|| {
        drop((view, slot));
        assert_eq!(Arc::strong_count(&dev), 3);
    });
    assert_eq!(Arc::strong_count(&dev), 1);
}

#[cfg(not(feature = "linux-dxgi-forward"))]
#[test]
#[ignore = "requires native Vulkan FSR"]
fn device_outer_unlock_rgb9e5_slot_replacement_and_rollback() {
    let gpu = crate::gputest::gpu();
    let dev = Arc::new(Device::query(gpu.device(), gpu.host.graphics_queue()).unwrap());
    let slot = Slot::new(dev.clone(), false).unwrap();
    crate::queue::split_tests::PresentQueue::new().during_turn(|| {
        let mut cache = slot.pack.lock().unwrap();
        let pipeline = Arc::new(rgb9e5::Pipeline::new(dev.clone()).unwrap());
        *cache = Some(rgb9e5::Target::new(pipeline.clone(), [16, 16]).unwrap());
        *cache = Some(rgb9e5::Target::new(pipeline.clone(), [32, 16]).unwrap());
        assert!(rgb9e5::Target::new(pipeline.clone(), [0, 0]).is_err());
        drop(cache.take());
        drop(cache);
        // Both targets and the failed allocation keep the pipeline through the gate.
        assert_eq!(Arc::strong_count(&pipeline), 4);
    });
    drop(slot);
    assert_eq!(Arc::strong_count(&dev), 1);
}

#[test]
fn replay_of_an_older_retained_list_invalidates_only_its_history_generation() {
    let mut history = History::new(1);
    let (a, first) = history.recording(1, |_| unreachable!()).unwrap();
    let first = first.unwrap();
    first.submitted();
    let (_, second) = history.recording(2, |_| unreachable!()).unwrap();
    second.unwrap().submitted();
    first.submitted();
    let (b, next) = history.recording(3, |why| { assert_eq!(why, "replayed"); Some(2) }).unwrap();
    assert!(!Arc::ptr_eq(&a, &b));
    first.submitted();
    next.unwrap().submitted();
    assert!(Arc::ptr_eq(
        &b,
        &history.recording(4, |_| unreachable!()).unwrap().0
    ));
}

// Read the actual blob returned by AMD's per-pass switch and permutation keys,
// not a test-only manifest. Check every slot, set, count, name and resource class.
#[repr(C)]
struct Group {
    names: *const *const c_char,
    slots: *const u32,
    counts: *const u32,
    spaces: *const u32,
}
#[repr(C)]
struct Blob {
    data: *const u32,
    size: u32,
    entry: *const c_char,
    counts: [u32; 7],
    groups: [Group; 7],
}
unsafe extern "C" {
    fn fsr3UpscalerGetPermutationBlobByIndex(pass: u32, key: u32, out: *mut Blob) -> u32;
}
fn text(words: &[u32]) -> String {
    let bytes = words
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .take_while(|&b| b != 0)
        .collect();
    String::from_utf8(bytes).unwrap()
}
fn check_blob(blob: &Blob) {
    assert_eq!(unsafe { CStr::from_ptr(blob.entry) }, c"CS");
    assert!(!blob.data.is_null() && blob.size > 20 && blob.size % 4 == 0);
    let words = unsafe { std::slice::from_raw_parts(blob.data, blob.size as usize / 4) };
    assert_eq!(words[0], 0x07230203);
    let mut words = &words[5..];
    let (mut names, mut bindings, mut sets, mut pointee, mut kinds, mut vars) = (
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeMap::new(),
    );
    let mut entry = false;
    while !words.is_empty() {
        let n = (words[0] >> 16) as usize;
        let a = &words[1..n];
        match words[0] & 0xffff {
            5 => {
                names.insert(a[0], text(&a[1..]));
            } // OpName
            15 => {
                entry |= a[0] == 5 && text(&a[2..]) == "CS";
            }
            // Exactly the enabled 1.1 + storage-image subset. In particular no
            // compute shader derivatives from QuadReadAcross, no read-without-format.
            17 => assert!(
                matches!(a[0], 1 | 49 | 50 | 56),
                "unexpected capability {}",
                a[0]
            ),
            71 if a[1] == 33 => {
                bindings.insert(a[0], a[2]);
            }
            71 if a[1] == 34 => {
                sets.insert(a[0], a[2]);
            }
            25 => {
                assert_eq!(a[2], 1);
                kinds.insert(a[0], a[6] as usize);
            } // OpTypeImage, 2D; Sampled = 1 or 2
            26 => {
                kinds.insert(a[0], 5);
            } // OpTypeSampler
            30 => {
                kinds.insert(a[0], 0);
            } // UBO struct (arrays have no such mapping)
            32 => {
                pointee.insert(a[0], a[2]);
            }
            59 => {
                vars.insert(a[1], a[0]);
            }
            _ => {}
        }
        words = &words[n..];
    }
    assert!(entry);
    let mut spv = BTreeSet::new();
    for (var, slot) in bindings {
        let kind = kinds[&pointee[&vars[&var]]];
        assert_eq!(sets[&var], 0);
        assert!(spv.insert((kind, slot, names[&var].clone())));
    }
    let mut table = BTreeSet::new();
    for (kind, (n, g)) in blob.counts.into_iter().zip(&blob.groups).enumerate() {
        for i in 0..n as usize {
            unsafe {
                assert_eq!(*g.counts.add(i), 1);
                assert_eq!(*g.spaces.add(i), 0);
                let name = CStr::from_ptr(*g.names.add(i)).to_str().unwrap().to_owned();
                let slot = *g.slots.add(i);
                assert!(match kind {
                    0 => (128..192).contains(&slot),
                    1 => slot < 64,
                    2 => (64..128).contains(&slot),
                    5 => (320..322).contains(&slot),
                    _ => false,
                });
                assert!(table.insert((kind, slot, name)));
            }
        }
    }
    assert!(!table.is_empty());
    assert_eq!(table, spv);
}
#[test]
fn every_portable_pass_and_option_key_has_matching_spirv_reflection() {
    let mut seen = BTreeSet::new();
    for pass in 0..11 {
        for key in 0..64 {
            let mut blob = MaybeUninit::uninit();
            assert_eq!(
                unsafe { fsr3UpscalerGetPermutationBlobByIndex(pass, key, blob.as_mut_ptr()) },
                0
            );
            let blob = unsafe { blob.assume_init() };
            assert_ne!(blob.size, 0, "pass {pass} key {key}");
            if seen.insert(blob.data as usize) {
                check_blob(&blob);
            }
        }
    }
    assert!(
        seen.len() > 11,
        "permutations collapsed to a single module per pass"
    );
}

#[test]
fn failed_dispatch_keeps_live_handle_and_routes_next_create_to_title() {
    use crate::dlss;
    use std::{
        ffi::c_void,
        ptr::{null, null_mut},
        sync::atomic::AtomicU32,
    };
    // Registration and readiness persist for the process. Substitute only the
    // device factory: create, the missing-list dispatch, and destroy are real.
    const CASE: &str = "LARP_TEST_FSR_OWNER";
    if std::env::var_os(CASE).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "fsr::vulkan::tests::failed_dispatch_keeps_live_handle_and_routes_next_create_to_title"])
            .env(CASE,"1").env("LARP_UPSCALER", "fsr").output().unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    static DROPS: AtomicU32 = AtomicU32::new(0);
    struct CpuContext;
    impl ContextBackend for CpuContext {
        fn evaluate(
            &self,
            _: &HostList,
            _: &[Option<&ID3D12Resource>],
            _: &mut DispatchUpscale,
            _: Option<&dyn Fn([u32; 2])>,
        ) -> Result<(), String> {
            unreachable!("no host list")
        }
        fn query(&self, _: *mut u8) -> Option<u32> {
            Some(27)
        }
    }
    impl Drop for CpuContext {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Relaxed);
        }
    }
    extern "win64" fn create(slot: *mut *mut c_void, _: *const u8, _: *const c_void) -> u32 {
        unsafe { slot.write(41usize as _) };
        10
    }
    extern "win64" fn destroy(slot: *mut *mut c_void, _: *const c_void) -> u32 {
        if unsafe { slot.replace(null_mut()) } as usize == 41 {
            11
        } else {
            99
        }
    }
    extern "win64" fn dispatch(_: *mut *mut c_void, _: *const u8) -> u32 {
        12
    }
    extern "win64" fn query(_: *mut *mut c_void, _: *mut u8) -> u32 {
        13
    }
    dlss::register_originals(dlss::Originals {
        create,
        destroy,
        dispatch,
        query,
    })
    .unwrap();
    assert!(
        PROVIDER
            .set(Ok(Box::new(|_| Ok(Box::new(CpuContext)))))
            .is_ok()
    );
    dlss::ask_upscaler(Some(dlss::FSR));
    let mut init = [0u64; 6];
    init[0] = ffx::CREATE_UPSCALE;
    let mut ours = null_mut();
    assert_eq!(
        dlss::create_context(&mut ours, init.as_ptr().cast(), null()),
        ffx::OK
    );
    assert!(ready() && !ours.is_null());
    let mut dispatch_desc = [0u64; 54];
    dispatch_desc[0] = ffx::DISPATCH_UPSCALE;
    assert_eq!(
        dlss::dispatch(&mut ours, dispatch_desc.as_ptr().cast()),
        ffx::ERROR
    );
    assert!(!ready());
    let mut theirs = null_mut();
    assert_eq!(
        dlss::create_context(&mut theirs, init.as_ptr().cast(), null()),
        10
    );
    assert_eq!(theirs as usize, 41);
    assert_eq!(dlss::query(&mut ours, init.as_mut_ptr().cast()), 27);
    assert_eq!(DROPS.load(Relaxed), 0);
    assert_eq!(dlss::destroy_context(&mut ours, null()), ffx::OK);
    assert!(ours.is_null());
    assert_eq!(DROPS.load(Relaxed), 1);
    assert_eq!(dlss::destroy_context(&mut theirs, null()), 11);
    assert!(theirs.is_null());
}

#[test]
fn rejected_interop_resource_identifies_each_role_and_use() {
    let mut guest = ffx::Resource::NONE;
    guest.description.format = 29;
    for (i, role) in [
        "color",
        "depth",
        "motion",
        "exposure",
        "reactive",
        "transparency",
        "output",
    ]
    .iter()
    .enumerate()
    {
        let usage = if i == 6 { "storage" } else { "sampled" };
        let message = rejection(
            i,
            &guest,
            Some((
                vk::Format::E5B9G9R9_UFLOAT_PACK32,
                vk::ImageLayout::GENERAL,
                [2560, 1440],
            )),
            "not supported",
        );
        assert_eq!(
            message,
            format!(
                "FSR slot {i} {role} ({usage}), guest FFX format 29, VkFormat E5B9G9R9_UFLOAT_PACK32, layout GENERAL, 2560x1440: not supported"
            )
        );
    }
}
