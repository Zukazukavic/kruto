//! Private vkd3d interface from `vkd3d/checked-descriptors.patch`.
use super::{Error, Result};
use std::ffi::c_void;
use crate::d3d12::*;
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

type Raw = *mut c_void;
type At = D3D12_CPU_DESCRIPTOR_HANDLE;
type Write<T> = unsafe extern "system" fn(Raw, *const T, At, *mut i32) -> HRESULT;
type WriteView<T> = unsafe extern "system" fn(Raw, Raw, *const T, At, *mut i32) -> HRESULT;
#[repr(C)]
pub(super) struct Table {
    base: IUnknown_Vtbl,
    sampler: Write<D3D12_SAMPLER_DESC>,
    pub(super) srv: WriteView<D3D12_SHADER_RESOURCE_VIEW_DESC>,
    pub(super) uav: unsafe extern "system" fn(
        Raw,
        Raw,
        Raw,
        *const D3D12_UNORDERED_ACCESS_VIEW_DESC,
        At,
        *mut i32,
    ) -> HRESULT,
    cbv: Write<D3D12_CONSTANT_BUFFER_VIEW_DESC>,
}
#[repr(transparent)]
#[derive(Clone)]
pub(super) struct Writer(IUnknown);
// SAFETY: ILarpDescriptorWriter's local IUnknown ABI (not the sampler-only IID).
unsafe impl Interface for Writer {
    type Vtable = Table;
    const IID: GUID = GUID::from_u128(0x684746dd_d43f_4219_8ee8_162ff7c68da7);
}
// SAFETY: this is a free-threaded D3D12 device interface; destinations are
// separately reserved physical slots, never aliases of published descriptors.
unsafe impl Send for Writer {}
unsafe impl Sync for Writer {}
pub(super) enum Desc<'a> {
    Sampler(&'a D3D12_SAMPLER_DESC),
    Shader(
        Option<&'a ID3D12Resource>,
        &'a D3D12_SHADER_RESOURCE_VIEW_DESC,
    ),
    Unordered(
        Option<&'a ID3D12Resource>,
        &'a D3D12_UNORDERED_ACCESS_VIEW_DESC,
    ),
    Constant(&'a D3D12_CONSTANT_BUFFER_VIEW_DESC),
}
impl Writer {
    pub fn query(device: &ID3D12Device) -> Result<Option<Self>> {
        match device.cast() {
            Ok(writer) => Ok(Some(writer)),
            Err(e) if e.code() == windows::Win32::Foundation::E_NOINTERFACE => Ok(None),
            Err(_) => Err(Error::Recipe),
        }
    }
    pub fn write(&self, desc: Desc<'_>, at: At, written: &mut i32) -> Result<()> {
        let raw = |r: Option<&ID3D12Resource>| r.map_or(std::ptr::null_mut(), Interface::as_raw);
        let t = self.vtable();
        // SAFETY: matched IDL slot and live arguments, reserved destination of the same kind.
        let hr = unsafe {
            match desc {
                Desc::Sampler(d) => (t.sampler)(self.as_raw(), d, at, written),
                Desc::Shader(r, d) => (t.srv)(self.as_raw(), raw(r), d, at, written),
                Desc::Unordered(r, d) => {
                    (t.uav)(self.as_raw(), raw(r), std::ptr::null_mut(), d, at, written)
                }
                Desc::Constant(d) => (t.cbv)(self.as_raw(), d, at, written),
            }
        };
        write_status(hr)
    }
    pub fn null(
        &self,
        shape: crate::descriptor::host::NullShape,
        at: At,
        written: &mut i32,
    ) -> Result<()> {
        use crate::descriptor::host::NullDesc;
        match shape.desc() {
            NullDesc::Shader(d) => self.write(Desc::Shader(None, &d), at, written),
            NullDesc::Unordered(d) => self.write(Desc::Unordered(None, &d), at, written),
            NullDesc::Constant => self.write(Desc::Constant(&Default::default()), at, written),
        }
    }
}

fn write_status(hr: HRESULT) -> Result<()> {
    if hr == windows::Win32::Foundation::S_OK {
        Ok(())
    } else {
        Err(Error::Recipe)
    }
}

#[test]
fn s_false_is_not_a_write_receipt_even_with_true() {
    assert_eq!(
        confirmed(|written| {
            *written = 1;
            write_status(windows::Win32::Foundation::S_FALSE)
        }),
        Err(Error::Recipe)
    );
}

/// Accept only an explicit receipt for this write, never merely a successful call.
pub(super) fn confirmed(write: impl FnOnce(&mut i32) -> Result<()>) -> Result<()> {
    let mut written = 0;
    write(&mut written)?;
    if written == 1 {
        Ok(())
    } else {
        Err(Error::Recipe)
    }
}

pub(super) struct Samplers {
    fallback: ID3D12DescriptorHeap, // immutable CPU-only copy source, never bound
}
impl Samplers {
    pub fn new(device: &ID3D12Device, writer: &Writer) -> Result<Self> {
        let desc = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            MaxLOD: f32::MAX,
            MaxAnisotropy: 1,
            ..Default::default()
        };
        // SAFETY: one CPU descriptor. First initialize it with the same checked
        // writer used for live slots. Do not expose a heap with a missing fallback.
        let fallback: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                NumDescriptors: 1,
                ..Default::default()
            })
        }
        .map_err(|_| Error::Budget)?;
        let at = unsafe { fallback.GetCPUDescriptorHandleForHeapStart() };
        confirmed(|written| writer.write(Desc::Sampler(&desc), at, written))?;
        Ok(Self { fallback })
    }
    pub fn clear(&self, device: &ID3D12Device, dest: D3D12_CPU_DESCRIPTOR_HANDLE) {
        // SAFETY: same-device sampler slots; immutable non-shader-visible source,
        // exclusive destination. A descriptor copy does not create a sampler view.
        unsafe {
            device.CopyDescriptorsSimple(
                1,
                dest,
                self.fallback.GetCPUDescriptorHandleForHeapStart(),
                D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
            )
        };
    }
}
