//! Fault-inject the Vulkan calls made before AMD publishes its backend context.
//! Instance commands are interposed in this test executable only, never in the
//! lib-test binary that runs the real ignored device tests.
#![cfg(larp_vk_fsr)]
use ash::vk::{self, Handle};
use larp_gpu as _;
use std::{
    ffi::{CStr, c_char, c_void},
    sync::atomic::{AtomicU8, Ordering::Relaxed},
};

static FAIL: AtomicU8 = AtomicU8::new(0);
static ACQUIRED: AtomicU8 = AtomicU8::new(0);
static LIVE: AtomicU8 = AtomicU8::new(0);
const POOL: u8 = 1;
const BUFFER: u8 = 2;
const MEMORY: u8 = 4;
const MAPPED: u8 = 8;

#[unsafe(no_mangle)]
unsafe extern "system" fn vkEnumerateDeviceExtensionProperties(
    _: vk::PhysicalDevice,
    _: *const c_char,
    n: *mut u32,
    _: *mut vk::ExtensionProperties,
) -> vk::Result {
    unsafe { *n = 0 };
    vk::Result::SUCCESS
}
#[unsafe(no_mangle)]
unsafe extern "system" fn vkGetPhysicalDeviceProperties(
    _: vk::PhysicalDevice,
    out: *mut vk::PhysicalDeviceProperties,
) {
    unsafe {
        *out = Default::default();
        (*out).limits.min_uniform_buffer_offset_alignment = 256;
    }
}
#[unsafe(no_mangle)]
unsafe extern "system" fn vkGetPhysicalDeviceMemoryProperties(
    _: vk::PhysicalDevice,
    out: *mut vk::PhysicalDeviceMemoryProperties,
) {
    unsafe {
        *out = Default::default();
        (*out).memory_type_count = 1;
        (*out).memory_types[0].property_flags = if FAIL.load(Relaxed) == 3 {
            vk::MemoryPropertyFlags::HOST_VISIBLE
        } else {
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT
        };
    }
}
macro_rules! alloc {
    ($name:ident,$info:ty,$handle:ty,$step:expr,$bit:ident) => {
        unsafe extern "system" fn $name(
            _: vk::Device,
            _: *const $info,
            _: *const vk::AllocationCallbacks<'_>,
            out: *mut $handle,
        ) -> vk::Result {
            if FAIL.load(Relaxed) == $step {
                return vk::Result::ERROR_OUT_OF_DEVICE_MEMORY;
            }
            unsafe { *out = <$handle>::from_raw($bit.into()) };
            ACQUIRED.fetch_or($bit, Relaxed);
            LIVE.fetch_or($bit, Relaxed);
            vk::Result::SUCCESS
        }
    };
}
macro_rules! free {
    ($name:ident,$handle:ty,$bit:ident) => {
        unsafe extern "system" fn $name(
            _: vk::Device,
            h: $handle,
            _: *const vk::AllocationCallbacks<'_>,
        ) {
            if !h.is_null() {
                LIVE.fetch_and(!$bit, Relaxed);
            }
        }
    };
}
alloc!(
    pool,
    vk::DescriptorPoolCreateInfo<'_>,
    vk::DescriptorPool,
    1,
    POOL
);
alloc!(buffer, vk::BufferCreateInfo<'_>, vk::Buffer, 2, BUFFER);
alloc!(
    memory,
    vk::MemoryAllocateInfo<'_>,
    vk::DeviceMemory,
    4,
    MEMORY
);
free!(destroy_pool, vk::DescriptorPool, POOL);
free!(destroy_buffer, vk::Buffer, BUFFER);
free!(free_memory, vk::DeviceMemory, MEMORY);
unsafe extern "system" fn requirements(
    _: vk::Device,
    _: vk::Buffer,
    out: *mut vk::MemoryRequirements,
) {
    unsafe {
        *out = vk::MemoryRequirements {
            alignment: 256,
            size: 4096,
            memory_type_bits: 1,
        };
    }
}
unsafe extern "system" fn map(
    _: vk::Device,
    _: vk::DeviceMemory,
    _: u64,
    _: u64,
    _: vk::MemoryMapFlags,
    out: *mut *mut c_void,
) -> vk::Result {
    if FAIL.load(Relaxed) == 5 {
        return vk::Result::ERROR_MEMORY_MAP_FAILED;
    }
    unsafe { *out = std::ptr::dangling_mut() };
    ACQUIRED.fetch_or(MAPPED, Relaxed);
    LIVE.fetch_or(MAPPED, Relaxed);
    vk::Result::SUCCESS
}
unsafe extern "system" fn unmap(_: vk::Device, _: vk::DeviceMemory) {
    LIVE.fetch_and(!MAPPED, Relaxed);
}
unsafe extern "system" fn bind(
    _: vk::Device,
    _: vk::Buffer,
    _: vk::DeviceMemory,
    _: u64,
) -> vk::Result {
    vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
}
unsafe extern "system" fn gdpa(_: vk::Device, name: *const c_char) -> vk::PFN_vkVoidFunction {
    let p = match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"vkCreateDescriptorPool" => pool as *const (),
        b"vkDestroyDescriptorPool" => destroy_pool as _,
        b"vkCreateBuffer" => buffer as _,
        b"vkDestroyBuffer" => destroy_buffer as _,
        b"vkGetBufferMemoryRequirements" => requirements as _,
        b"vkAllocateMemory" => memory as _,
        b"vkMapMemory" => map as _,
        b"vkUnmapMemory" => unmap as _,
        b"vkFreeMemory" => free_memory as _,
        b"vkBindBufferMemory" => bind as _,
        _ => return None,
    };
    Some(unsafe { std::mem::transmute::<*const (), unsafe extern "system" fn()>(p) })
}
unsafe extern "C" {
    fn larp_fsr_release(handle: usize);
    fn larp_fsr_create(
        p: vk::PhysicalDevice,
        d: vk::Device,
        gdpa: vk::PFN_vkGetDeviceProcAddr,
        desc: &[u64; 6],
        handle: &mut usize,
    ) -> u32;
}
#[test]
fn preactivation_errors_release_all_acquired_handles() {
    let mut desc = [0u64; 6];
    desc[2] = 320 << 32;
    desc[3] = (640 << 32) | 180;
    desc[4] = 360;
    for step in 1..=6 {
        FAIL.store(step, Relaxed);
        ACQUIRED.store(0, Relaxed);
        let mut handle = usize::MAX;
        let result = unsafe {
            larp_fsr_create(
                vk::PhysicalDevice::from_raw(1),
                vk::Device::from_raw(2),
                gdpa,
                &desc,
                &mut handle,
            )
        };
        assert_ne!(result, 0, "step {step}");
        let acquired = [
            0,
            POOL,
            POOL | BUFFER,
            POOL | BUFFER,
            POOL | BUFFER | MEMORY,
            POOL | BUFFER | MEMORY | MAPPED,
        ];
        assert_eq!(
            ACQUIRED.load(Relaxed),
            acquired[(step - 1) as usize],
            "wrong allocation path at step {step}"
        );
        assert_ne!(handle, 0, "creation must hand the partial owner back to Rust");
        unsafe { larp_fsr_release(handle) };
        assert_eq!(LIVE.load(Relaxed), 0, "leaked objects after step {step}");
    }
}
