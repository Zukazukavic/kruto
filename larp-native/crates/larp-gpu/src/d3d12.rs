//! Renderer-owned interfaces. The native ABI and QueryInterface identity are
//! unchanged. A COM refcount cannot be sampled to decide whether Release is
//! final (another thread can release concurrently), so transfer the reference
//! itself when destruction is prohibited. No extra AddRef or fence wait.
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Direct3D12 as abi;
pub use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, IUnknown, Interface};

// Implemented here only for the generated IUnknown-derived interfaces.
// SAFETY: implementors must have an IUnknown prefix and the pointer niche.
pub unsafe trait Com: Interface {}
unsafe impl Com for IUnknown {}
impl windows::core::imp::CanInto<IUnknown> for Owned<IUnknown> {}

#[repr(transparent)]
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Owned<T: Com>(ManuallyDrop<T>);
impl<T: Com> std::ops::Deref for Owned<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
// SAFETY: repr(transparent) over the identical generated interface. Keeps
// the non-null pointer niche required by the Option<T> COM out-param ABI.
unsafe impl<T: Com> Interface for Owned<T> {
    type Vtable = T::Vtable;
    const IID: GUID = T::IID;
}
impl<T: Com> Drop for Owned<T> {
    fn drop(&mut self) {
        // SAFETY: every interface aliased below derives from IUnknown. Move
        // our one reference, using its IUnknown prefix without a query.
        crate::release_scope::com(unsafe { IUnknown::from_raw(self.as_raw()) });
    }
}
macro_rules! interface {
    ($name:ident $(, $parent:ident)*) => {
        pub type $name = Owned<abi::$name>;
        unsafe impl Com for abi::$name {}
        impl windows::core::imp::CanInto<abi::$name> for $name {}
        $(impl windows::core::imp::CanInto<abi::$parent> for $name {})*
        impl windows::core::imp::CanInto<IUnknown> for $name {}
    }
}
interface!(
    ID3D12Resource,
    ID3D12Pageable,
    ID3D12DeviceChild,
    ID3D12Object
);
interface!(ID3D12Heap, ID3D12Pageable, ID3D12DeviceChild, ID3D12Object);
interface!(
    ID3D12DescriptorHeap,
    ID3D12Pageable,
    ID3D12DeviceChild,
    ID3D12Object
);
interface!(
    ID3D12CommandAllocator,
    ID3D12Pageable,
    ID3D12DeviceChild,
    ID3D12Object
);
interface!(
    ID3D12GraphicsCommandList,
    ID3D12CommandList,
    ID3D12DeviceChild,
    ID3D12Object
);
interface!(ID3D12CommandList, ID3D12DeviceChild, ID3D12Object);
interface!(ID3D12Fence, ID3D12Pageable, ID3D12DeviceChild, ID3D12Object);
interface!(ID3D12DeviceRemovedExtendedData1);
interface!(ID3D12QueryHeap, ID3D12Pageable, ID3D12DeviceChild, ID3D12Object);
interface!(ID3D12CommandSignature, ID3D12Pageable, ID3D12DeviceChild, ID3D12Object);
interface!(ID3D12RootSignature, ID3D12DeviceChild, ID3D12Object);
interface!(ID3D12PipelineState, ID3D12Pageable, ID3D12DeviceChild, ID3D12Object);
interface!(ID3D12CommandQueue, ID3D12Pageable, ID3D12DeviceChild, ID3D12Object);
interface!(ID3D12GraphicsCommandList1);
interface!(ID3D12GraphicsCommandList2);
interface!(ID3D12GraphicsCommandList4);
interface!(ID3D12GraphicsCommandList6);
interface!(ID3D12GraphicsCommandList7);

/// The API only borrows this array for the duration of the call. In
/// particular, do not convert the elements to independently owned ABI refs.
pub(crate) fn borrow_slice<T: Com>(owned: &[Option<Owned<T>>]) -> &[Option<T>] {
    // SAFETY: Owned is transparent over T including its null niche. No
    // mutable or owned access escapes with the raw binding's drop glue.
    unsafe { std::slice::from_raw_parts(owned.as_ptr().cast(), owned.len()) }
}

impl From<ID3D12GraphicsCommandList> for ID3D12CommandList {
    fn from(list: ID3D12GraphicsCommandList) -> Self {
        // SAFETY: generated interface hierarchy is a vtable prefix.
        unsafe { Self::from_raw(list.into_raw()) }
    }
}

// DXGI creation returns the base interface before we query the one used
// for scanout. Both references, including failed negotiation, are owners.
unsafe impl Com for windows::Win32::Graphics::Dxgi::IDXGISwapChain1 {}
unsafe impl Com for windows::Win32::Graphics::Dxgi::IDXGISwapChain3 {}
impl<T: Com> From<T> for Owned<T> {
    fn from(interface: T) -> Self {
        Self(ManuallyDrop::new(interface))
    }
}
