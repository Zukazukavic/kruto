//! Buffer shader resource views by byte offset.
//!
//! `ID3D12Device::CreateShaderResourceView` places a buffer view by element
//! and, on Microsoft's runtime, takes none that ends past the buffer's
//! first 4 GiB: it removes the device (DXGI_ERROR_INVALID_CALL), with or
//! without the debug layer, for raw, typed and structured views alike
//! (measured on D3D12Core 10.0.26100.9278 and on the Agility SDK's
//! 1.620.2; a raw view ending at byte
//! 0xFFFFFFC0 is taken, one ending at 0xFFFFFFF0 is not; unordered access
//! views are not held to it; vkd3d-proton takes any). A view inside a
//! host copy longer than 4 GiB needs a byte offset; the buffers of pieces
//! (`crate::pieces`) are far shorter.
//!
//! `ID3D12Device15::TryCreateShaderResourceView` with
//! `D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET` places the view by a 64-bit
//! byte offset and size (Microsoft's `D3D12RevisedCreateViews.md`), is
//! taken anywhere in the buffer, and answers a view it refuses with an
//! error in place of the removal. It needs the Agility SDK's runtime
//! (`apps/larp` names it to the loader) and a driver that reports
//! `D3D12_OPTIONS22.CreateByteOffsetViewsSupported`. Where the device has
//! it every buffer view is made that way; where it has not, by element as
//! before. The native vkd3d-proton the Linux port links has it (the device
//! test below).
//!
//! `LARP_BYTE_VIEWS=0` makes every buffer view by element, as on a device
//! without them, so a device removal that goes with this path can be told
//! from one that does not (a view ending past 4 GiB is then made null, as on
//! any device without byte offset views; see [`srv`]).

use std::ffi::c_void;
use std::sync::OnceLock;

use crate::d3d12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// `ID3D12Device15`.
const DEVICE15: GUID = GUID::from_u128(0x76cff76f_1e9b_4450_8cdc_34f1af788e5b);
/// `D3D12_FEATURE_D3D12_OPTIONS22`.
const OPTIONS22: D3D12_FEATURE = D3D12_FEATURE(65);
/// `D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET`.
const BYTE_OFFSET: D3D12_SRV_DIMENSION = D3D12_SRV_DIMENSION(12);
/// The last byte a view by element may end at on Microsoft's runtime (measured: a raw view
/// ending at 0xFFFFFFC0 is taken, one ending at 0xFFFFFFF0 is not; see the module notes).
const LIMIT: u64 = 0xFFFF_FFC0;

/// `D3D12_SHADER_RESOURCE_VIEW_DESC` with its `D3D12_BUFFER_SRV_BYTE_OFFSET`.
#[repr(C)]
struct Desc {
    format: DXGI_FORMAT,
    dimension: D3D12_SRV_DIMENSION,
    mapping: u32,
    offset: u64,
    size: u64,
    stride: u32,
    flags: D3D12_BUFFER_SRV_FLAGS,
}
const _: () = assert!(size_of::<Desc>() == size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>());

type TryCreate =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const Desc, D3D12_CPU_DESCRIPTOR_HANDLE) -> HRESULT;

/// The device as `ID3D12Device15`, with its `TryCreateShaderResourceView`.
struct ByOffset {
    device: IUnknown,
    create: TryCreate,
}
// SAFETY: a D3D12 device is free-threaded.
unsafe impl Send for ByOffset {}
// SAFETY: as above.
unsafe impl Sync for ByOffset {}

/// Asked of the host device once, and said.
fn by_offset(device: &ID3D12Device) -> Option<&'static ByOffset> {
    static BY_OFFSET: OnceLock<Option<ByOffset>> = OnceLock::new();
    BY_OFFSET
        .get_or_init(|| {
            if std::env::var("LARP_BYTE_VIEWS").is_ok_and(|v| matches!(v.trim(), "0" | "off")) {
                tracing::info!(
                    "buffer views by byte offset: off (LARP_BYTE_VIEWS=0), every buffer view is made by element"
                );
                return None;
            }
            // `D3D12_FEATURE_DATA_D3D12_OPTIONS22`: BOOL ShaderExecutionReorderingActuallyReorders,
            // BOOL CreateByteOffsetViewsSupported, UINT Max1DDispatchSize, UINT Max1DDispatchMeshSize.
            let mut options = [0i32; 4];
            // SAFETY: writes `options` of the given size.
            let asked =
                unsafe { device.CheckFeatureSupport(OPTIONS22, options.as_mut_ptr().cast(), size_of_val(&options) as u32) };
            let supported = asked.is_ok() && options[1] != 0;
            let mut raw: *mut c_void = std::ptr::null_mut();
            // SAFETY: a live device; `raw` takes a reference of its own.
            let device15 = unsafe { device.query(&DEVICE15, &mut raw) }
                .ok()
                .ok()
                .filter(|()| !raw.is_null())
                // SAFETY: the reference `query` gave.
                .map(|()| unsafe { IUnknown::from_raw(raw) });
            tracing::info!(
                device15 = device15.is_some(),
                asked = ?asked.as_ref().err(),
                supported,
                "buffer views by byte offset (ID3D12Device15, D3D12_OPTIONS22): without them a view ending past a \
                 buffer's first 4 GiB is refused by Microsoft's runtime, which removes the device"
            );
            let device = device15.filter(|_| supported)?;
            // `ID3D12Device15` adds RegisterTrimNotificationCallback,
            // UnregisterTrimNotificationCallback and then
            // TryCreateShaderResourceView to `ID3D12Device14`'s methods.
            let index = size_of::<ID3D12Device14_Vtbl>() / size_of::<usize>() + 2;
            // SAFETY: a COM object's first word is its table of methods,
            // which for this interface has more than `index` entries.
            let create = unsafe { *(*device.as_raw().cast::<*const TryCreate>()).add(index) };
            Some(ByOffset { device, create })
        })
        .as_ref()
}

/// A sanitized null buffer SRV description (`FirstElement = 0`, `NumElements = 1`,
/// `ViewDimension = D3D12_SRV_DIMENSION_BUFFER`) preserving `Format`,
/// `Shader4ComponentMapping`, `StructureByteStride`, and `Flags` (matching `descriptor/host.rs`).
fn null_buffer_srv_desc(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    // SAFETY: the caller's view is a buffer's.
    let view = unsafe { desc.Anonymous.Buffer };
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: desc.Format,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: desc.Shader4ComponentMapping,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: 1,
                StructureByteStride: view.StructureByteStride,
                Flags: view.Flags,
            },
        },
    }
}

/// Builds a byte-offset buffer SRV description, returning `None` if `FirstElement * element`,
/// `NumElements * element`, or `offset + size` overflows `u64`.
fn byte_offset_desc(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC, element: u64) -> Option<Desc> {
    // SAFETY: the caller's view is a buffer's.
    let view = unsafe { desc.Anonymous.Buffer };
    let offset = view.FirstElement.checked_mul(element)?;
    let size = u64::from(view.NumElements).checked_mul(element)?;
    offset.checked_add(size)?;
    Some(Desc {
        format: desc.Format,
        dimension: BYTE_OFFSET,
        mapping: desc.Shader4ComponentMapping,
        offset,
        size,
        stride: view.StructureByteStride,
        flags: view.Flags,
    })
}

/// Preserve the byte-offset policy when the actual write goes through the native
/// receipt interface. vkd3d also accepts the original 64-bit element offset.
pub(crate) fn mapped_desc(
    device: &ID3D12Device,
    desc: &D3D12_SHADER_RESOURCE_VIEW_DESC,
    element: u64,
) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    let bytes = byte_offset_desc(desc, element)?;
    Some(if by_offset(device).is_some() {
        // SAFETY: Desc is the repr(C) BYTE_OFFSET member of this SDK descriptor.
        unsafe { std::mem::transmute::<Desc, D3D12_SHADER_RESOURCE_VIEW_DESC>(bytes) }
    } else {
        *desc
    })
}

/// The buffer view `desc` (dimension BUFFER) of `buffer` into the slot `at`:
/// by byte offset where the device has it, else by element. `element` is the
/// bytes of one of its elements (4 for a raw view, the stride of a
/// structured one, the format's size of a typed one). A view the runtime
/// refuses by byte offset is made a null view of the same kind instead,
/// said once: whatever the slot held before must not stay there (larp
/// #1181 review, finding 4). `false`: the slot holds that null, not the
/// view (as also where a view by element is made null).
pub(crate) fn srv(
    device: &ID3D12Device,
    buffer: &ID3D12Resource,
    desc: &D3D12_SHADER_RESOURCE_VIEW_DESC,
    element: u64,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    let null = || {
        let safe = null_buffer_srv_desc(desc);
        // SAFETY: a sanitized null of the original kind into our slot.
        unsafe { device.CreateShaderResourceView(None, Some(&safe), at) };
        crate::shows::wrote(at, None, "as a null buffer view");
        false
    };
    let Some(by_bytes) = byte_offset_desc(desc, element) else {
        return null();
    };
    let Some(by_offset) = by_offset(device).filter(|_| element > 0) else {
        // byte_offset_desc checked this end for overflow on either backend.
        let end = by_bytes.offset + by_bytes.size;
        if end > LIMIT && !crate::host::on_vkd3d() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(end, "buffer element view exceeds runtime limit: made null (said once)"));
            return null();
        }
        // SAFETY: a live buffer and a slot of a heap of ours.
        unsafe { device.CreateShaderResourceView(buffer, Some(desc), at) };
        crate::shows::wrote(at, Some(buffer), "as a buffer view");
        return true;
    };
    // SAFETY: the device's own method, a live buffer, a slot of a heap of ours.
    let made = unsafe { (by_offset.create)(by_offset.device.as_raw(), buffer.as_raw(), &by_bytes, at) };
    if made.is_ok() {
        crate::shows::wrote(at, Some(buffer), "as a buffer view");
        return true;
    }
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = %windows::core::Error::from(made),
                format = desc.Format.0,
                offset = format_args!("{:#x}", by_bytes.offset),
                size = format_args!("{:#x}", by_bytes.size),
                stride = by_bytes.stride,
                flags = by_bytes.flags.0,
                "buffer view by byte offset: refused, made a null view of its kind (said once)"
            );
        });
    }
    null()
}

/// The view by byte offset on the host device (stage 1 review: a raw call through the device's
/// method table, slot 85, live on a vkd3d-proton that answers `ID3D12Device15`): a raw view
/// made by [`srv`] at a byte offset into a buffer, read by a compute program on the card, and
/// what it read checked.
#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
mod tests {
    use crate::d3d12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS;
    use windows::core::Interface;

    use crate::gputest::{self, buffer, check, compute, fill, finish, queue, transition, words};

    /// Copies `to.len()` words from the view `t0` to `u0`.
    const COPY: &str = r#"
        #define ROOT "DescriptorTable(SRV(t0), UAV(u0))"
        ByteAddressBuffer from : register(t0);
        RWByteAddressBuffer to : register(u0);
        [RootSignature(ROOT)]
        [numthreads(64, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID) { to.Store(id.x * 4, from.Load(id.x * 4)); }
    "#;

    #[test]
    #[ignore = "needs the card: run under the GPU lock, --no-default-features (gputest.rs)"]
    fn device_buffer_view_by_byte_offset_reads_from_its_offset() {
        let gpu = gputest::gpu();
        let device = gpu.device();
        let by_offset = super::by_offset(device);
        check("the device's ID3D12Device15 and D3D12_OPTIONS22");
        let by_offset = by_offset.expect("no view by byte offset on this device: the path under test is not the one taken");
        // The slot the call goes through is the host's own TryCreateShaderResourceView.
        // SAFETY: the table's first word, as `by_offset` read it.
        let table = unsafe { *by_offset.device.as_raw().cast::<*const usize>() };
        eprintln!(
            "device test: ID3D12Device15 table {table:p}, TryCreateShaderResourceView at slot {} = {:#x}",
            size_of::<ID3D12Device14_Vtbl>() / 8 + 2,
            by_offset.create as usize
        );

        // 1024 words, read from word 64 on: 256 bytes in.
        let source: Vec<u32> = (0..1024u32).map(|i| i.wrapping_mul(0x0101_0101) ^ 0xA5A5_0000).collect();
        let (first, count) = (64usize, 64usize);
        let from = buffer(device, D3D12_HEAP_TYPE_UPLOAD, 4096, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
        fill(&from, &source);
        let to = buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            4 * count as u64,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, 4 * count as u64, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let (root, pipeline) = compute(device, COPY);
        // SAFETY: plain creation; the views are written into slots of the heap, of live buffers.
        let heap: ID3D12DescriptorHeap = unsafe {
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .expect("a view heap");
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart();
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: first as u64,
                        NumElements: count as u32,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            assert!(super::srv(device, &from, &view, 4, start), "the view made");
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: count as u32,
                        StructureByteStride: 0,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    },
                },
            };
            let second = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + step };
            device.CreateUnorderedAccessView(&to, None, Some(&uav), second);
            heap
        };
        check("the view by byte offset made");
        let direct = queue(device, D3D12_COMMAND_LIST_TYPE_DIRECT);
        // SAFETY: plain recording on objects that live until `finish` returns.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pipeline).unwrap();
            list.SetDescriptorHeaps(crate::d3d12::borrow_slice(&[Some(heap.clone())]));
            list.SetComputeRootSignature(&root);
            list.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(&to, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &to, 0, 4 * count as u64);
            list.Close().unwrap();
            direct.ExecuteCommandLists(crate::d3d12::borrow_slice(&[Some(list.cast().unwrap())]));
            finish(device, &direct, "a compute read through the view by byte offset");
        }
        let read = words(&back, count);
        assert!(
            read == source[first..first + count],
            "the view read {:#x?}... where the buffer holds {:#x?}... at its offset",
            &read[..4],
            &source[first..first + 4]
        );
    }
}

#[cfg(test)]
mod checked_range_tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_UNKNOWN,
    };

    fn make_buffer_srv_desc(
        format: DXGI_FORMAT,
        mapping: u32,
        first: u64,
        count: u32,
        stride: u32,
        flags: D3D12_BUFFER_SRV_FLAGS,
    ) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
        D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: mapping,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: first,
                    NumElements: count,
                    StructureByteStride: stride,
                    Flags: flags,
                },
            },
        }
    }

    #[test]
    fn null_buffer_srv_desc_sanitizes_range_and_preserves_kind() {
        let cases = [
            make_buffer_srv_desc(
                DXGI_FORMAT_R32_TYPELESS,
                D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                0x4000_0000,
                1024,
                0,
                D3D12_BUFFER_SRV_FLAG_RAW,
            ),
            make_buffer_srv_desc(
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                0x0053,
                0x1000_0000,
                512,
                0,
                D3D12_BUFFER_SRV_FLAG_NONE,
            ),
            make_buffer_srv_desc(
                DXGI_FORMAT_UNKNOWN,
                D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                0x0400_0000,
                256,
                64,
                D3D12_BUFFER_SRV_FLAG_NONE,
            ),
        ];

        for orig in cases {
            let orig_view = unsafe { orig.Anonymous.Buffer };
            let null = null_buffer_srv_desc(&orig);
            let null_view = unsafe { null.Anonymous.Buffer };
            assert_eq!(null.Format, orig.Format);
            assert_eq!(null.ViewDimension, D3D12_SRV_DIMENSION_BUFFER);
            assert_eq!(null.Shader4ComponentMapping, orig.Shader4ComponentMapping);
            assert_eq!(null_view.FirstElement, 0);
            assert_eq!(null_view.NumElements, 1);
            assert_eq!(null_view.StructureByteStride, orig_view.StructureByteStride);
            assert_eq!(null_view.Flags, orig_view.Flags);
        }

        let mut non_buffer = make_buffer_srv_desc(
            DXGI_FORMAT_R32_TYPELESS,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0x4000_0000,
            64,
            0,
            D3D12_BUFFER_SRV_FLAG_RAW,
        );
        non_buffer.ViewDimension = D3D12_SRV_DIMENSION_UNKNOWN;
        assert_eq!(
            null_buffer_srv_desc(&non_buffer).ViewDimension,
            D3D12_SRV_DIMENSION_BUFFER
        );
    }

    #[test]
    fn byte_offset_desc_checks_overflow() {
        let normal = make_buffer_srv_desc(
            DXGI_FORMAT_UNKNOWN,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            10,
            20,
            64,
            D3D12_BUFFER_SRV_FLAG_NONE,
        );
        let built = byte_offset_desc(&normal, 64).expect("normal byte offset fits in u64");
        assert_eq!(built.format, DXGI_FORMAT_UNKNOWN);
        assert_eq!(built.dimension, BYTE_OFFSET);
        assert_eq!(built.mapping, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING);
        assert_eq!(built.offset, 640);
        assert_eq!(built.size, 1280);
        assert_eq!(built.stride, 64);
        assert_eq!(built.flags, D3D12_BUFFER_SRV_FLAG_NONE);

        let large = make_buffer_srv_desc(DXGI_FORMAT_UNKNOWN, 0, 1 << 30, 2, 4, D3D12_BUFFER_SRV_FLAG_NONE);
        assert_eq!(byte_offset_desc(&large, 4).unwrap().offset, 1 << 32);

        let first_overflow = make_buffer_srv_desc(
            DXGI_FORMAT_R32_TYPELESS,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            u64::MAX / 4 + 1,
            1,
            0,
            D3D12_BUFFER_SRV_FLAG_RAW,
        );
        assert!(byte_offset_desc(&first_overflow, 4).is_none());

        let count_overflow = make_buffer_srv_desc(
            DXGI_FORMAT_UNKNOWN,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0,
            2,
            0,
            D3D12_BUFFER_SRV_FLAG_NONE,
        );
        assert!(byte_offset_desc(&count_overflow, u64::MAX / 2 + 1).is_none());

        let range_overflow = make_buffer_srv_desc(
            DXGI_FORMAT_R32_TYPELESS,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            u64::MAX / 4,
            2,
            0,
            D3D12_BUFFER_SRV_FLAG_RAW,
        );
        assert!(byte_offset_desc(&range_overflow, 4).is_none());
    }
}
