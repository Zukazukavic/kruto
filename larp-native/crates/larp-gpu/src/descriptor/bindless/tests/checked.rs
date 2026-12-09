//! Use a private vkd3d built with `-DLARP_DESCRIPTOR_TEST_HOOKS` for the
//! fault cases. Run each in its own process with only its named fault enabled.
use super::*;
use crate::gputest::{Gpu, check as check_device, gpu};
use crate::d3d12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

fn checked_gpu() -> Gpu {
    let gpu = gpu();
    let adapter = unsafe { gpu.host.adapter().unwrap().GetDesc1().unwrap() };
    let name = String::from_utf16_lossy(&adapter.Description);
    assert!(name.contains(&std::env::var("VKD3D_FILTER_DEVICE_NAME").unwrap()));
    assert!(writer::Writer::query(gpu.device()).unwrap().is_some());
    gpu
}

fn texture(device: &ID3D12Device) -> ID3D12Resource {
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let texture = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 4,
        Height: 4,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    };
    let mut resource = None;
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &texture,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut resource,
        )
    }
    .unwrap();
    resource.unwrap()
}

fn view_heap(device: &ID3D12Device) -> ID3D12DescriptorHeap {
    unsafe {
        device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                ..Default::default()
            })
            .unwrap()
    }
}

fn reserved_buffer(device: &ID3D12Device, size: u64) -> ID3D12Resource {
    // A tile-aligned reserved buffer has a dedicated VA extent, not a shared suballocation.
    let mut buffer: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateReservedResource(
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
            .unwrap()
    };
    buffer.unwrap()
}

fn srv(owner: &Arc<Target>, clamp: f32) -> Recipe {
    // Resolved SRV words: Texture2D starts at word four. Clamping past the only
    // mip makes vkd3d encode VK_NULL_HANDLE, even on a driver with memory to spare.
    Recipe {
        shape: Shape::Shader([
            DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0,
            0,
            1,
            0,
            clamp.to_bits(),
            0,
            0,
        ]),
        target: Some(owner.clone()),
        ..view(0)
    }
}

#[test]
#[ignore = "requires patched vkd3d, GPU lock, LARP_BINDLESS_MAP=1 and no_descriptor_heap"]
fn device_checked_texture_srv_refuses_a_null_image_view() {
    let gpu = checked_gpu();
    let views = Map::configured(1, 1, Kind::Views).unwrap().unwrap();
    let owner = Target::new(texture(gpu.device()), None);
    views.write(0, srv(&owner, 0.0)).unwrap();
    let old = views.capture();
    assert_eq!(views.write(0, srv(&owner, 2.0)), Err(Error::Recipe));
    assert!(Arc::ptr_eq(&old, &views.capture()));
    check_device("checked texture SRV failure");
}

#[test]
#[ignore = "requires private test build, GPU lock, LARP_TEST_FAIL_IMAGE_CACHE_GROWTH=1"]
fn device_checked_view_cache_growth_failure_preserves_root() {
    let gpu = checked_gpu();
    let views = Map::configured(1, 1, Kind::Views).unwrap().unwrap();
    views.write(0, view(1)).unwrap();
    let old = views.capture();
    let owner = Target::new(texture(gpu.device()), None);
    // Both attempts need to insert the first entry in the same resource's cache.
    for _ in 0..2 {
        assert_eq!(views.write(0, srv(&owner, 0.0)), Err(Error::Recipe));
        assert!(Arc::ptr_eq(&old, &views.capture()));
    }
    check_device("failed image view cache growth");
}

fn custom(red: f32) -> Recipe {
    let desc = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        MaxLOD: f32::MAX,
        BorderColor: [red, 0.0, 0.0, 1.0],
        ..Default::default()
    };
    Recipe {
        // SAFETY: the initialized host sampler consists of 13 four-byte fields.
        shape: Shape::Sampler(unsafe {
            std::mem::transmute::<D3D12_SAMPLER_DESC, [u32; 13]>(desc)
        }),
        ..sampler(0)
    }
}

#[test]
#[ignore = "requires private test build, single custom color and a one-shot create or insert fault"]
fn device_checked_custom_sampler_retry_recovers_last_allowance() {
    let _gpu = checked_gpu();
    let map = Map::configured(1, 1, Kind::Samplers).unwrap().unwrap();
    assert_eq!(map.write(0, custom(0.25)), Err(Error::Recipe));
    map.write(0, custom(0.25)).unwrap();
    assert_eq!(map.write(0, custom(0.5)), Err(Error::Recipe));
    check_device("custom sampler reservation rollback");
}

#[test]
#[ignore = "requires private test build, GPU lock, LARP_TEST_ONE_CUSTOM_BORDER_SAMPLER=1"]
fn device_checked_sampler_exhaustion_preserves_root_on_miss_and_hit() {
    let _gpu = checked_gpu();
    let map = Map::configured(1, 1, Kind::Samplers).unwrap().unwrap();
    map.write(0, custom(0.25)).unwrap();
    let old = map.capture();
    for _ in 0..2 {
        assert_eq!(map.write(0, custom(0.5)), Err(Error::Recipe));
        assert!(Arc::ptr_eq(&old, &map.capture()));
    }
    check_device("custom sampler bank exhaustion");
}

#[test]
#[ignore = "requires patched vkd3d and GPU lock"]
fn device_checked_writer_validates_descriptions_before_dispatch() {
    use writer::Desc;
    let gpu = checked_gpu();
    let device = gpu.device();
    let writer = writer::Writer::query(device).unwrap().unwrap();
    let heap = view_heap(device);
    let at = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
    let rejected = |desc: Desc<'_>| {
        let mut written = 1;
        assert_eq!(writer.write(desc, at, &mut written), Err(Error::Recipe));
        assert_eq!(written, 0);
    };
    let texture = texture(device);
    rejected(Desc::Shader(
        Some(&texture),
        &D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION(127),
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        },
    ));
    rejected(Desc::Unordered(
        Some(&texture),
        &D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_UAV_DIMENSION(127),
            ..Default::default()
        },
    ));

    let size = 4 << 20;
    let buffer = reserved_buffer(device, size);
    rejected(Desc::Shader(
        Some(&buffer),
        &D3D12_SHADER_RESOURCE_VIEW_DESC {
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Format: DXGI_FORMAT_AI44,
            ..Default::default()
        },
    ));
    rejected(Desc::Unordered(
        Some(&buffer),
        &D3D12_UNORDERED_ACCESS_VIEW_DESC {
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Format: DXGI_FORMAT_AI44,
            ..Default::default()
        },
    ));
    for stride in [0, 1, 16] {
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Format: DXGI_FORMAT_UNKNOWN,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    NumElements: 1,
                    StructureByteStride: stride,
                    ..Default::default()
                },
            },
        };
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Format: DXGI_FORMAT_UNKNOWN,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: 1,
                    StructureByteStride: stride,
                    ..Default::default()
                },
            },
        };
        for desc in [
            Desc::Shader(Some(&buffer), &srv),
            Desc::Unordered(Some(&buffer), &uav),
        ] {
            if stride == 16 {
                writer::confirmed(|w| writer.write(desc, at, w)).unwrap();
            } else {
                rejected(desc);
            }
        }
    }
    let va = unsafe { buffer.GetGPUVirtualAddress() };
    let cbv = |address, bytes| D3D12_CONSTANT_BUFFER_VIEW_DESC {
        BufferLocation: address,
        SizeInBytes: bytes,
    };
    // Valid final 256 bytes and explicit nulls all receive affirmative receipts.
    writer::confirmed(|w| writer.write(Desc::Constant(&cbv(va + size - 256, 256)), at, w)).unwrap();
    for shape in physical::VIEW_NULLS {
        writer::confirmed(|w| writer.null(shape, at, w)).unwrap();
    }
    for bad in [
        cbv(256, 256),
        cbv(va, 0),
        cbv(va + 1, 256),
        cbv(0, 65536 + 256),
        cbv(va, 65536 + 256),
        cbv(va + size - 256, 512),
    ] {
        rejected(Desc::Constant(&bad));
    }
    check_device("checked descriptor validation");
}

fn structured(stride: u32, offset: u64) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                NumElements: 2,
                StructureByteStride: stride,
                CounterOffsetInBytes: offset,
                ..Default::default()
            },
        },
        ..Default::default()
    }
}

#[test]
#[ignore = "requires patched vkd3d, GPU lock and no_descriptor_heap"]
fn device_checked_counter_arguments() {
    use windows::Win32::Foundation::{E_INVALIDARG, S_OK};
    let gpu = checked_gpu();
    let device = gpu.device();
    let heap = view_heap(device);
    let at = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
    let writer = writer::Writer::query(device).unwrap().unwrap();
    let tex = texture(device);
    let buffer = reserved_buffer(device, 65536);
    let call = |resource: Option<&ID3D12Resource>, counter: Option<&ID3D12Resource>, desc: &_| {
        let mut written = 1;
        // Call the COM entry directly; the recipe writer always passes a null counter.
        let hr = unsafe {
            (writer.vtable().uav)(
                writer.as_raw(),
                resource.map_or(std::ptr::null_mut(), Interface::as_raw),
                counter.map_or(std::ptr::null_mut(), Interface::as_raw),
                desc,
                at,
                &mut written,
            )
        };
        (hr, written)
    };
    let texture_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    let typed = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_UINT,
        ..structured(0, 0)
    };
    let mut raw = structured(4, 0);
    raw.Anonymous.Buffer.Flags = D3D12_BUFFER_UAV_FLAG_RAW;
    for (r, c, d) in [
        (Some(&tex), Some(&buffer), texture_desc),
        (Some(&buffer), Some(&tex), structured(4, 0)),
        (None, Some(&buffer), structured(4, 0)),
        (Some(&buffer), Some(&buffer), typed),
        (Some(&buffer), Some(&buffer), raw),
        (Some(&buffer), None, structured(4, 4096)),
        (Some(&buffer), Some(&buffer), structured(4096, 0)),
        (Some(&buffer), Some(&buffer), structured(4, 1)),
        (Some(&buffer), Some(&buffer), structured(4, 65536)),
    ] {
        assert_eq!(call(r, c, &d), (E_INVALIDARG, 0));
    }
    assert_eq!(
        call(Some(&buffer), Some(&buffer), &structured(4, 4096)),
        (S_OK, 1)
    );
    // Reserve VA without backing the counter with 4 GiB of physical memory.
    // Both offsets are in bounds, but only the first fits in a non-heap descriptor writer.
    let offset = 0x1_0000_0000;
    let counter = reserved_buffer(device, offset + 65536);
    assert_eq!(
        call(Some(&buffer), Some(&counter), &structured(4, offset - 4096)),
        (S_OK, 1)
    );
    assert_eq!(
        call(Some(&buffer), Some(&counter), &structured(4, offset)),
        (E_INVALIDARG, 0)
    );
    check_device("checked UAV counters");
}

#[test]
#[ignore = "requires descriptor sets (disable VK_EXT_descriptor_buffer), image cache fault and GPU lock"]
fn device_checked_descriptor_set_boundary_and_legacy_capture() {
    use std::ffi::c_void;
    use windows::Win32::Foundation::E_INVALIDARG;
    use windows::core::{GUID, HRESULT, IUnknown};
    let gpu = checked_gpu();
    let device = gpu.device();
    let heap = view_heap(device);
    let at = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
    let writer = writer::Writer::query(device).unwrap().unwrap();
    let tex = texture(device);
    let buffer = reserved_buffer(device, 65536);
    let mut options = [0i32; 4]; // D3D12_OPTIONS22; see byteviews.rs
    unsafe { device.CheckFeatureSupport(D3D12_FEATURE(65), options.as_mut_ptr().cast(), 16) }
        .unwrap();
    assert_eq!(
        options[1], 0,
        "requires CreateByteOffsetViewsSupported == FALSE"
    );

    // Current SDK layouts: offset 0, size 16, typed, no counter. The windows crate's
    // older UAV union does not have the full byte-offset member.
    let srv = [
        DXGI_FORMAT_R32_UINT.0 as u64 | (12 << 32),
        u64::from(D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING),
        0,
        16,
        0,
    ];
    let uav = [DXGI_FORMAT_R32_UINT.0 as u64 | (9 << 32), 0, 16, 0, 0, 0];
    let mut written = 1;
    let hr = unsafe {
        (writer.vtable().srv)(
            writer.as_raw(),
            buffer.as_raw(),
            srv.as_ptr().cast(),
            at,
            &mut written,
        )
    };
    assert_eq!((hr, written), (E_INVALIDARG, 0));
    written = 1;
    let hr = unsafe {
        (writer.vtable().uav)(
            writer.as_raw(),
            buffer.as_raw(),
            std::ptr::null_mut(),
            uav.as_ptr().cast(),
            at,
            &mut written,
        )
    };
    assert_eq!((hr, written), (E_INVALIDARG, 0));

    let image = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ..Default::default()
    };
    written = 1;
    assert_eq!(
        writer.write(
            writer::Desc::Unordered(Some(&tex), &image),
            at,
            &mut written
        ),
        Err(Error::Recipe)
    );
    assert_eq!(written, 0, "requires image cache insertion failure");

    // ID3D12DeviceExt::CaptureUAVInfo (seventh method after IUnknown). The output
    // layout is { u32 version, u32 surfaceHandle, u64 gpuVAStart, u64 gpuVASize }.
    let mut raw = std::ptr::null_mut();
    unsafe {
        device
            .query(
                &GUID::from_u128(0x11ea7a1a_0f6a_49bf_b612_3e30f8e201dd),
                &mut raw,
            )
            .ok()
    }
    .unwrap();
    let ext = unsafe { IUnknown::from_raw(raw) };
    type Capture = unsafe extern "system" fn(*mut c_void, *mut u64) -> HRESULT;
    let capture = unsafe { *(*ext.as_raw().cast::<*const Capture>()).add(9) };
    let mut info = [0u64; 3];
    let desc = structured(4, 0);
    unsafe {
        capture(ext.as_raw(), info.as_mut_ptr()).ok().unwrap();
        device.CreateUnorderedAccessView(&buffer, None, Some(&desc), at);
    }
    assert_eq!(info[1], unsafe { buffer.GetGPUVirtualAddress() });
    assert_eq!(info[2], 8);
    info = [0; 3];
    unsafe {
        capture(ext.as_raw(), info.as_mut_ptr()).ok().unwrap();
        device.CreateUnorderedAccessView(&tex, None, Some(&image), at);
        device.CreateUnorderedAccessView(&buffer, None, Some(&desc), at);
    }
    assert_eq!(
        info, [0; 3],
        "failed write must consume but not fill the capture"
    );
    check_device("descriptor set boundary and failed UAV capture");
}
