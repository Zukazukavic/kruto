use super::{Device, Host, Submission};
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::{
    ffi::c_void,
    fs::File,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    ptr,
    rc::Rc,
};

const HOST: vk::ExternalMemoryHandleTypeFlags =
    vk::ExternalMemoryHandleTypeFlags::HOST_ALLOCATION_EXT;

fn usage() -> vk::BufferUsageFlags {
    vk::BufferUsageFlags::UNIFORM_BUFFER
        | vk::BufferUsageFlags::TRANSFER_SRC
        | vk::BufferUsageFlags::TRANSFER_DST
        | vk::BufferUsageFlags::STORAGE_BUFFER
        | vk::BufferUsageFlags::VERTEX_BUFFER
        | vk::BufferUsageFlags::INDEX_BUFFER
        | vk::BufferUsageFlags::INDIRECT_BUFFER
}

struct Mapping {
    reserve: *mut c_void,
    reserved: usize,
    ptr: *mut c_void,
    backing: (u64, u64),
    offset: u64,
}

impl Mapping {
    fn new(file: &File, offset: u64, len: usize, alignment: usize) -> Result<Self> {
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })?;
        let alignment = alignment.max(page);
        ensure!(
            alignment.is_power_of_two()
                && len.is_multiple_of(page)
                && offset.is_multiple_of(page as u64),
            "unaligned file range"
        );
        let meta = file.metadata()?;
        ensure!(
            offset
                .checked_add(len as u64)
                .is_some_and(|end| end <= meta.len()),
            "file range outside backing"
        );
        let off = i64::try_from(offset)?;
        let reserved = len.checked_add(alignment).context("mapping too large")?;
        unsafe {
            // MAP_FIXED is confined to a reservation this object just acquired.
            let reserve = libc::mmap(
                ptr::null_mut(),
                reserved,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            if reserve == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error().into());
            }
            let at = (reserve as usize).next_multiple_of(alignment) as *mut c_void;
            let mut mapping = Self {
                reserve,
                reserved,
                ptr: at,
                backing: (meta.dev(), meta.ino()),
                offset,
            };
            let view = libc::mmap(
                at,
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                file.as_raw_fd(),
                off,
            );
            if view == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error().into());
            }
            mapping.ptr = view;
            Ok(mapping)
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.reserve, self.reserved);
        }
    }
}

pub(super) struct Allocation {
    pub(super) device: std::sync::Arc<Device>,
    pub(super) raw: vk::Buffer,
    pub(super) last_use: std::cell::Cell<u64>,
    memory: vk::DeviceMemory,
    flags: vk::MemoryPropertyFlags,
    mapping: Option<Mapping>,
    pub(super) lease: Option<std::sync::Arc<dyn super::PageLease>>,
}

impl Drop for Allocation {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_buffer(self.raw, None);
            self.device.raw.free_memory(self.memory, None);
        }
        // The stable mapping outlives the imported VkDeviceMemory.
    }
}

#[derive(Clone)]
pub struct Buffer(pub(super) Rc<Allocation>, usize, usize);

impl Buffer {
    pub fn size(&self) -> usize {
        self.2
    }

    pub fn offset(&self) -> usize {
        self.1
    }
    pub fn reusable(&self) -> bool {
        self.0.lease.as_ref().is_none_or(|l| l.reusable())
    }
    pub fn same_range(&self, other: &Buffer) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
            && self.offset() == other.offset()
            && self.size() == other.size()
    }
    pub fn overlaps(&self, other: &Buffer) -> bool {
        let (a, b) = if Rc::ptr_eq(&self.0, &other.0) {
            (self.offset() as u64, other.offset() as u64)
        } else if let (Some(a), Some(b)) = (&self.0.mapping, &other.0.mapping) {
            if a.backing != b.backing {
                return false;
            }
            (
                a.offset + self.offset() as u64,
                b.offset + other.offset() as u64,
            )
        } else {
            return false;
        };
        a < b + other.size() as u64 && b < a + self.size() as u64
    }
    pub fn slice(&self, start: usize, len: usize) -> Result<Self> {
        ensure!(
            len != 0 && start.checked_add(len).is_some_and(|end| end <= self.size()),
            "buffer view outside resource"
        );
        Ok(Self(self.0.clone(), self.offset() + start, len))
    }
}

impl Host {
    pub fn staging(&mut self, size: usize) -> Result<Buffer> {
        self.allocate(size, vk::MemoryPropertyFlags::HOST_VISIBLE, None)
    }

    pub fn device_buffer(&mut self, size: usize) -> Result<Buffer> {
        self.allocate(size, vk::MemoryPropertyFlags::DEVICE_LOCAL, None)
    }

    /// Import physical pages through a private stable VA. The caller owns
    /// guest VA lookup and must serialize CPU writes against GPU access.
    ///
    /// # Safety
    /// The file must stay allocated and accessible over this range through
    /// completion of every use. Never truncate it or concurrently modify a
    /// range the GPU is accessing through this or another alias.
    pub unsafe fn import_file(&mut self, file: &File, offset: u64, size: usize) -> Result<Buffer> {
        unsafe { self.try_import_file(file, offset, size) }.map_err(|e| {
            if let Some(&super::Unsupported(kind)) = e.downcast_ref() {
                self.unsupported(kind)
            } else {
                e
            }
        })
    }
    pub(super) unsafe fn try_import_file(
        &mut self,
        file: &File,
        offset: u64,
        size: usize,
    ) -> Result<Buffer> {
        let Some(alignment) = self.caps.import_alignment else {
            return Err(super::Unsupported("host-import-extension").into());
        };
        ensure!(
            size != 0 && (size as u64).is_multiple_of(alignment),
            "import size must be a nonzero multiple of {alignment}"
        );
        let info = vk::PhysicalDeviceExternalBufferInfo::default()
            .usage(usage())
            .handle_type(HOST);
        let mut props = vk::ExternalBufferProperties::default();
        unsafe {
            self.device
                .instance
                .raw
                .get_physical_device_external_buffer_properties(
                    self.device.physical,
                    &info,
                    &mut props,
                );
        }
        if !props
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
        {
            return Err(super::Unsupported("host-import-buffer-usage").into());
        }
        let mapping =
            Mapping::new(file, offset, size, usize::try_from(alignment)?).map_err(|e| {
                if e.is::<std::io::Error>() {
                    anyhow::Error::new(super::Unsupported("host-import-mapping")).context(e)
                } else {
                    e
                }
            })?;
        self.allocate(
            size,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            Some(mapping),
        )
    }

    fn allocate(
        &mut self,
        size: usize,
        required: vk::MemoryPropertyFlags,
        mapping: Option<Mapping>,
    ) -> Result<Buffer> {
        ensure!(
            size != 0 && size <= isize::MAX as usize,
            "invalid buffer size"
        );
        let mut ext = vk::ExternalMemoryBufferCreateInfo::default().handle_types(HOST);
        let mut info = vk::BufferCreateInfo::default()
            .size(size as u64)
            .usage(if mapping.is_some() {
                usage()
            } else {
                usage() | vk::BufferUsageFlags::UNIFORM_BUFFER
            })
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        if mapping.is_some() {
            info = info.push_next(&mut ext);
        }
        let device = self.device.clone();
        let api = &device.raw;
        unsafe {
            let raw = api.create_buffer(&info, None)?;
            let mut allocation = Allocation {
                device: device.clone(),
                raw,
                last_use: std::cell::Cell::new(0),
                memory: vk::DeviceMemory::null(),
                flags: required,
                mapping,
                lease: None,
            };
            let req = api.get_buffer_memory_requirements(raw);
            let mut bits = req.memory_type_bits;
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(raw);
            let mut alloc = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .push_next(&mut dedicated);
            let mut import = vk::ImportMemoryHostPointerInfoEXT::default().handle_type(HOST);
            if let Some(map) = &allocation.mapping {
                if req.size > size as u64 {
                    return Err(super::Unsupported("host-import-allocation-size").into());
                }
                let mut props = vk::MemoryHostPointerPropertiesEXT::default();
                let query = device
                    .external
                    .as_ref()
                    .unwrap()
                    .fp()
                    .get_memory_host_pointer_properties_ext;
                let result = query(api.handle(), HOST, map.ptr, &mut props);
                if result == vk::Result::ERROR_INVALID_EXTERNAL_HANDLE {
                    return Err(super::Unsupported("host-import-pointer").into());
                }
                result.result()?;
                bits &= props.memory_type_bits;
                import.p_host_pointer = map.ptr;
                alloc = alloc.allocation_size(size as u64).push_next(&mut import);
            }
            let types = &device.memory.memory_types[..device.memory.memory_type_count as usize];
            let memory_type = types
                .iter()
                .enumerate()
                .filter(|(i, ty)| bits & (1 << i) != 0 && ty.property_flags.contains(required))
                .max_by_key(|(_, ty)| {
                    ty.property_flags
                        .contains(vk::MemoryPropertyFlags::HOST_COHERENT)
                });
            let Some((i, ty)) = memory_type else {
                if allocation.mapping.is_some() {
                    return Err(super::Unsupported("host-import-coherent-memory-type").into());
                }
                anyhow::bail!("no compatible memory type for {required:?}");
            };
            allocation.flags = ty.property_flags;
            allocation.memory = match api.allocate_memory(&alloc.memory_type_index(i as u32), None)
            {
                Err(vk::Result::ERROR_INVALID_EXTERNAL_HANDLE) if allocation.mapping.is_some() => {
                    return Err(super::Unsupported("host-import-pointer").into());
                }
                other => other?,
            };
            api.bind_buffer_memory(raw, allocation.memory, 0)?;
            Ok(Buffer(Rc::new(allocation), 0, size))
        }
    }

    pub fn copy(&mut self, from: &Buffer, to: &Buffer, size: usize) -> Result<Submission> {
        self.copy_range(from, 0, to, 0, size)
    }
    pub fn copy_range(
        &mut self,
        from: &Buffer,
        src: usize,
        to: &Buffer,
        dst: usize,
        size: usize,
    ) -> Result<Submission> {
        self.owns(from)?;
        self.owns(to)?;
        ensure!(
            size != 0
                && src.checked_add(size).is_some_and(|end| end <= from.size())
                && dst.checked_add(size).is_some_and(|end| end <= to.size()),
            "copy exceeds buffer"
        );
        let src = src + from.offset();
        let dst = dst + to.offset();
        let overlapping = if Rc::ptr_eq(&from.0, &to.0) {
            src.abs_diff(dst) < size
        } else if let (Some(a), Some(b)) = (&from.0.mapping, &to.0.mapping) {
            a.backing == b.backing
                && (a.offset + src as u64).abs_diff(b.offset + dst as u64) < size as u64
        } else {
            false
        };
        ensure!(!overlapping, "overlapping copy");
        self.record(vec![from.clone(), to.clone()], vec![], |api, cmd| unsafe {
            api.cmd_copy_buffer(
                cmd,
                from.0.raw,
                to.0.raw,
                &[vk::BufferCopy::default()
                    .src_offset(src as u64)
                    .dst_offset(dst as u64)
                    .size(size as u64)],
            );
        })
    }
    pub fn read_range(&mut self, b: &Buffer, offset: usize, size: usize) -> Result<Vec<u8>> {
        if size == 0 {
            return Ok(vec![]);
        }
        let staging = self.staging(size)?;
        self.copy_range(b, offset, &staging, 0, size)?;
        let mut data = vec![0; size];
        self.read(&staging, &mut data)?;
        Ok(data)
    }

    /// Read or write ordinary host-visible memory after the last queued use.
    fn mapped(&mut self, buffer: &Buffer, write: bool, access: impl FnOnce(*mut u8)) -> Result<()> {
        self.owns(buffer)?;
        let a = &buffer.0;
        ensure!(
            a.mapping.is_none() && a.flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE),
            "expected ordinary mapped memory"
        );
        if a.last_use.get() != 0 {
            self.wait_serial(a.last_use.get())?;
        }
        unsafe {
            let api = &self.device.raw;
            let ptr = api.map_memory(a.memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?;
            let range = [vk::MappedMemoryRange::default()
                .memory(a.memory)
                .size(vk::WHOLE_SIZE)];
            let coherent = a.flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT);
            let result = (|| -> Result<()> {
                if !coherent {
                    api.invalidate_mapped_memory_ranges(&range)?;
                }
                access(ptr.cast::<u8>().add(buffer.offset()));
                if write && !coherent {
                    api.flush_mapped_memory_ranges(&range)?;
                }
                Ok(())
            })();
            api.unmap_memory(a.memory);
            result
        }
    }

    pub fn write(&mut self, buffer: &Buffer, data: &[u8]) -> Result<()> {
        ensure!(data.len() <= buffer.size(), "upload exceeds buffer");
        self.mapped(buffer, true, |p| unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        })
    }

    pub fn read(&mut self, buffer: &Buffer, out: &mut [u8]) -> Result<()> {
        ensure!(out.len() <= buffer.size(), "read exceeds buffer");
        self.mapped(buffer, false, |p| unsafe {
            ptr::copy_nonoverlapping(p, out.as_mut_ptr(), out.len());
        })
    }
}
