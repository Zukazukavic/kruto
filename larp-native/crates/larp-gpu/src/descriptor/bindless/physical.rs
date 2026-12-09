//! Physical heap identity is the Pool, never a guest CPU address. It doesn't
//! reference the current logical root, so a replay lease can't form a cycle.
use super::writer::{Desc, Samplers, Writer, confirmed};
use super::{Arena, Error, Kind, Result, arena::serial};
use crate::descriptor::host::{NullShape, buffer_view_ok};
use crate::lifetime::backing::{self, Owner, Pin};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use crate::d3d12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

// Host layout, with already-resolved addresses, formats, offsets and ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    Null(NullShape),
    Constant(u64, u32),
    Shader([u32; 10]),
    Unordered([u32; 10]),
    Sampler([u32; 13]),
}
/// Construct while lookup still owns the backing. Do not recover ownership from an address.
pub(crate) struct Target {
    _pin: Option<Pin>,
    extent: Option<Arc<crate::pieces::Extent>>,
    build: Option<crate::rt::Dependencies>,
    resource: ID3D12Resource,
}
impl Target {
    pub(crate) fn new(
        resource: ID3D12Resource,
        extent: Option<Arc<crate::pieces::Extent>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            _pin: backing::pin(&resource, Owner::Slot),
            extent,
            build: None,
            resource,
        })
    }
    pub(crate) fn from_structure(shown: &crate::rt::Shown) -> Arc<Self> {
        Arc::new(Self {
            _pin: backing::pin(&shown.resource, Owner::Slot),
            extent: None,
            build: Some(shown.snapshot()),
            resource: shown.resource.clone(),
        })
    }
    fn buffer_range(&self, offset: u64, bytes: u64) -> Result<()> {
        // SAFETY: immutable description of the same retained COM resource.
        let d = unsafe { self.resource.GetDesc() };
        if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
            && bytes != 0
            && offset.checked_add(bytes).is_some_and(|end| end <= d.Width)
            && self
                .extent
                .as_ref()
                .is_none_or(|e| e.covers(&self.resource, offset, bytes))
        {
            Ok(())
        } else {
            Err(Error::Recipe)
        }
    }
    fn at_va(&self, va: u64, bytes: u64) -> Result<()> {
        // SAFETY: called only for a resolved buffer recipe.
        let base = unsafe { self.resource.GetGPUVirtualAddress() };
        if base == 0 {
            return Err(Error::Recipe);
        }
        self.buffer_range(va.checked_sub(base).ok_or(Error::Recipe)?, bytes)
    }
    fn elements(
        &self,
        format: DXGI_FORMAT,
        first: u64,
        count: u32,
        stride: u32,
        raw: bool,
    ) -> Result<u64> {
        let width = unsafe { self.resource.GetDesc().Width };
        if format.0 < 0 || !buffer_view_ok(format, first, count, stride, raw, width) {
            return Err(Error::Recipe);
        }
        let unit = if raw {
            4
        } else if stride > 0 {
            u64::from(stride)
        } else {
            crate::resource::element(format.0 as u32)
                .ok_or(Error::Recipe)?
                .0
        };
        // buffer_view_ok already checked the complete product against width.
        self.buffer_range(first * unit, u64::from(count) * unit)?;
        Ok(unit)
    }
}
#[derive(Clone)]
pub(crate) struct Recipe {
    pub shape: Shape,
    pub target: Option<Arc<Target>>,
    pub class: u8,
    pub stride_format: u32,
    pub shift_structure: u32,
    pub length: u32,
}
impl Recipe {
    fn same(&self, rhs: &Self) -> bool {
        self.class == rhs.class
            && self.stride_format == rhs.stride_format
            && self.shift_structure == rhs.shift_structure
            && self.length == rhs.length
            && self.shape == rhs.shape
            && match (&self.target, &rhs.target) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
    fn fits_buffer(&self, bytes: u64) -> Result<()> {
        let bias = self.shift_structure;
        if matches!(bias, 0 | 4 | 8 | 12) && u64::from(self.length) + u64::from(bias) <= bytes {
            Ok(())
        } else {
            Err(Error::Recipe)
        }
    }
    fn validate(&self, kind: Kind) -> Result<()> {
        let ok = match &self.shape {
            Shape::Sampler(_) => {
                kind == Kind::Samplers
                    && self.target.is_none()
                    && (
                        self.class,
                        self.stride_format,
                        self.shift_structure,
                        self.length,
                    ) == (0, 0, 0, 0)
            }
            Shape::Null(_) => kind == Kind::Views && self.target.is_none(),
            _ => kind == Kind::Views && self.target.is_some(),
        };
        if ok && self.class != u8::MAX {
            Ok(())
        } else {
            Err(Error::Recipe)
        }
    }
}

pub(super) trait Slots: Send + Sync {
    fn make(&self, index: u32, recipe: &Recipe, written: &mut i32) -> Result<()>;
    fn clear(&self, index: u32) -> Result<()>;
}
pub(super) const VIEW_NULLS: [NullShape; 4] = [
    NullShape::UNKNOWN,
    NullShape::RAW_BUFFER,
    NullShape::RAW_UNORDERED_BUFFER,
    NullShape::NULL_CBV,
];
pub(super) struct DeviceSlots {
    writer: Writer,
    device: ID3D12Device,
    _heap: ID3D12DescriptorHeap,
    start: usize,
    step: usize,
    samplers: Option<Samplers>,
}
impl DeviceSlots {
    pub(super) fn create(
        device: &ID3D12Device,
        writer: Writer,
        kind: Kind,
        count: u32,
    ) -> Result<Arc<dyn Slots>> {
        let ty = match kind {
            Kind::Samplers => D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
            Kind::Views => D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        };
        let samplers = if kind == Kind::Samplers {
            Some(Samplers::new(device, &writer)?)
        } else {
            None
        };
        // SAFETY: this private heap never aliases the directly indexed legacy heap.
        let heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: ty,
                NumDescriptors: count,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
        .map_err(|_| Error::Budget)?;
        // SAFETY: live heap, matching descriptor type.
        let (start, step) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                device.GetDescriptorHandleIncrementSize(ty) as usize,
            )
        };
        let slots = Self {
            writer,
            device: device.clone(),
            _heap: heap,
            start,
            step,
            samplers,
        };
        match kind {
            Kind::Samplers => slots.clear(0)?,
            Kind::Views => {
                for (i, shape) in VIEW_NULLS.iter().enumerate() {
                    confirmed(|w| slots.writer.null(*shape, slots.at(i as u32), w))?;
                }
            }
        }
        Ok(Arc::new(slots))
    }
    fn at(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.start + self.step * i as usize,
        }
    }
}
impl Slots for DeviceSlots {
    fn make(&self, i: u32, r: &Recipe, written: &mut i32) -> Result<()> {
        let at = self.at(i);
        let target = r.target.as_ref().map(|t| &t.resource);
        // SAFETY: validated kind; exclusive in-range reservation; words in the
        // resolved host layout, not a guest pointer; target held across the write.
        unsafe {
            match &r.shape {
                Shape::Null(n) => self.writer.null(*n, at, written),
                Shape::Sampler(words) => {
                    let d = std::mem::transmute::<[u32; 13], D3D12_SAMPLER_DESC>(*words);
                    self.writer.write(Desc::Sampler(&d), at, written)
                }
                Shape::Constant(address, bytes) => {
                    if !address.is_multiple_of(256) || !bytes.is_multiple_of(256) || *bytes > 65536
                    {
                        return Err(Error::Recipe);
                    }
                    r.fits_buffer((*bytes).into())?;
                    r.target
                        .as_ref()
                        .ok_or(Error::Recipe)?
                        .at_va(*address, u64::from(*bytes))?;
                    self.writer.write(
                        Desc::Constant(&D3D12_CONSTANT_BUFFER_VIEW_DESC {
                            BufferLocation: *address,
                            SizeInBytes: *bytes,
                        }),
                        at,
                        written,
                    )
                }
                Shape::Shader(words) => {
                    let desc =
                        std::mem::transmute::<[u32; 10], D3D12_SHADER_RESOURCE_VIEW_DESC>(*words);
                    let owner = r.target.as_ref().ok_or(Error::Recipe)?;
                    match desc.ViewDimension {
                        D3D12_SRV_DIMENSION_BUFFER => {
                            let b = desc.Anonymous.Buffer;
                            let unit = owner.elements(
                                desc.Format,
                                b.FirstElement,
                                b.NumElements,
                                b.StructureByteStride,
                                b.Flags == D3D12_BUFFER_SRV_FLAG_RAW,
                            )?;
                            r.fits_buffer(u64::from(b.NumElements) * unit)?;
                            let desc = crate::byteviews::mapped_desc(&self.device, &desc, unit)
                                .ok_or(Error::Recipe)?;
                            self.writer.write(Desc::Shader(target, &desc), at, written)
                        }
                        D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE => {
                            if owner.build.is_none() {
                                return Err(Error::Recipe);
                            }
                            owner.at_va(
                                desc.Anonymous.RaytracingAccelerationStructure.Location,
                                1,
                            )?;
                            self.writer.write(Desc::Shader(None, &desc), at, written)
                        }
                        _ if owner.extent.is_some() => Err(Error::Recipe),
                        _ => self.writer.write(Desc::Shader(target, &desc), at, written),
                    }
                }
                Shape::Unordered(words) => {
                    let desc =
                        std::mem::transmute::<[u32; 10], D3D12_UNORDERED_ACCESS_VIEW_DESC>(*words);
                    let owner = r.target.as_ref().ok_or(Error::Recipe)?;
                    if desc.ViewDimension == D3D12_UAV_DIMENSION_BUFFER {
                        let b = desc.Anonymous.Buffer;
                        if b.CounterOffsetInBytes != 0 {
                            return Err(Error::Recipe);
                        }
                        let unit = owner.elements(
                            desc.Format,
                            b.FirstElement,
                            b.NumElements,
                            b.StructureByteStride,
                            b.Flags == D3D12_BUFFER_UAV_FLAG_RAW,
                        )?;
                        r.fits_buffer(u64::from(b.NumElements) * unit)?;
                    } else if owner.extent.is_some() {
                        return Err(Error::Recipe);
                    }
                    self.writer
                        .write(Desc::Unordered(target, &desc), at, written)
                }
            }
        }
    }
    fn clear(&self, i: u32) -> Result<()> {
        if let Some(s) = &self.samplers {
            s.clear(&self.device, self.at(i));
            Ok(())
        } else {
            confirmed(|w| self.writer.null(NullShape::UNKNOWN, self.at(i), w))
        }
    }
}

struct Free {
    next: u32,
    holes: Vec<u32>,
    quarantined: u32,
    samplers: HashMap<[u32; 13], Weak<Generation>>,
}
pub(super) struct Pool {
    pub arena: Arc<Arena>,
    pub kind: Kind,
    pub begin: u32,
    pub end: u32,
    free: Mutex<Free>,
    slots: Arc<dyn Slots>,
}
impl Pool {
    pub fn new(
        arena: Arc<Arena>,
        kind: Kind,
        end: u32,
        slots: Arc<dyn Slots>,
    ) -> Result<Arc<Self>> {
        let begin = if kind == Kind::Views {
            VIEW_NULLS.len() as u32
        } else {
            1
        };
        if end <= begin || end > 1 << 24 {
            return Err(Error::Range);
        }
        Ok(Arc::new(Self {
            arena,
            kind,
            begin,
            end,
            slots,
            free: Mutex::new(Free {
                next: begin,
                holes: Vec::new(),
                quarantined: 0,
                samplers: HashMap::new(),
            }),
        }))
    }
    // Only the owning Map's writer calls make; final releases may run anywhere.
    pub fn make(self: &Arc<Self>, r: Recipe) -> Result<Arc<Generation>> {
        r.validate(self.kind)?;
        let mut f = self.free.lock().unwrap();
        if let Shape::Sampler(words) = &r.shape
            && let Some(g) = f.samplers.get(words).and_then(Weak::upgrade)
        {
            return Ok(g);
        }
        let id = serial(&self.arena.serials)?;
        let slot = if let Some(i) = f.holes.pop() {
            i
        } else if f.next < self.end {
            let i = f.next;
            f.next += 1;
            i
        } else {
            let available = self.end - f.next + f.holes.len() as u32;
            return Err(Error::SlotBudget {
                live: self.end - self.begin - available - f.quarantined,
                quarantined: f.quarantined,
                available,
            });
        };
        drop(f);
        self.arena.generation(true);
        let g = Arc::new(Generation {
            pool: self.clone(),
            slot,
            serial: id,
            recipe: r,
        });
        // A missing receipt drops the unreachable generation and clears its slot.
        confirmed(|written| self.slots.make(slot, &g.recipe, written))?;
        if let Shape::Sampler(words) = g.recipe.shape {
            self.free
                .lock()
                .unwrap()
                .samplers
                .insert(words, Arc::downgrade(&g));
        }
        Ok(g)
    }
}
pub(super) struct Generation {
    pool: Arc<Pool>,
    pub slot: u32,
    pub serial: u64,
    pub recipe: Recipe,
}
impl Generation {
    pub fn same(&self, r: &Recipe) -> bool {
        self.recipe.same(r)
    }
    pub fn entry(&self) -> [u32; 4] {
        let r = &self.recipe;
        [
            self.slot | u32::from(r.class) << 24,
            r.stride_format,
            r.shift_structure,
            r.length,
        ]
    }
}
impl Drop for Generation {
    fn drop(&mut self) {
        let cleared = self.pool.slots.clear(self.slot); // still owns resource/pin/extent
        let mut free = self.pool.free.lock().unwrap();
        if let Shape::Sampler(words) = self.recipe.shape
            && free
                .samplers
                .get(&words)
                .is_some_and(|w| std::ptr::eq(w.as_ptr(), self))
        {
            free.samplers.remove(&words);
        }
        // A slot without a confirmed clear stays unavailable until heap destruction.
        if cleared.is_ok() {
            free.holes.push(self.slot);
        } else {
            free.quarantined += 1;
        }
        self.pool.arena.generation(false);
    }
}
