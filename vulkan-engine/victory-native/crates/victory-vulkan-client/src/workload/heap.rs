//! Heap placement, committed storage and ordinary CPU maps through console methods.
use super::*;
/// # Safety
/// The caller owns a live console device until the readback fence completes.
pub unsafe fn run(dev: Object) -> Result<Vec<u8>> {
    let properties = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    let heap_desc = D3D12_HEAP_DESC {
        SizeInBytes: (2 * PAGE) as u64,
        Properties: properties,
        Alignment: PAGE as u64,
        ..Default::default()
    };
    let heap = made(|o| {
        method!(dev,28,*const D3D12_HEAP_DESC,*const Guid,*mut Object=>i32)(
            dev, &heap_desc, &IUNK, o,
        )
    })?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: PAGE as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let place = |off| {
        made(|o| {
            method!(dev,29,Object,u64,*const D3D12_RESOURCE_DESC,u32,*const c_void,*const Guid,*mut Object=>i32)(
                dev,
                heap.0,
                off,
                &desc,
                0,
                ptr::null(),
                &IUNK,
                o,
            )
        })
    };
    let a = place(0)?;
    let b = place(PAGE as u64)?;
    let alias = place(PAGE as u64)?;
    ensure!(
        place((2 * PAGE) as u64).is_err(),
        "placement outside heap accepted"
    );
    drop(heap);
    let committed = || {
        made(|o| {
            method!(dev,27,*const D3D12_HEAP_PROPERTIES,u32,*const D3D12_RESOURCE_DESC,u32,*const c_void,*const Guid,*mut Object=>i32)(
                dev,
                &properties,
                0,
                &desc,
                0,
                ptr::null(),
                &IUNK,
                o,
            )
        })
    };
    let map = |r: &Com| -> Result<*mut u32> {
        let mut out = ptr::null_mut();
        succeeded(method!(r.0,8,u32,*const c_void,*mut *mut u32=>i32)(
            r.0,
            0,
            ptr::null(),
            &mut out,
        ))?;
        ensure!(!out.is_null());
        Ok(out)
    };
    let q = made(|o| {
        method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, o)
    })?;
    let f = made(|o| method!(dev,36,u64,u32,*const Guid,*mut Object=>i32)(dev, 0, 0, &IUNK, o))?;
    let alloc = made(|o| method!(dev,9,u32,*const Guid,*mut Object=>i32)(dev, 0, &IUNK, o))?;
    let mut result = Vec::new();
    for pass in 0..2 {
        let tmp = committed()?;
        let value = 0x6e4f7a1au32.rotate_left(pass * 11);
        unsafe {
            map(&a)?.write(value);
            map(&b)?.write(0xfeddddef);
        }
        let list = made(|o| {
            method!(dev,12,u32,u32,Object,Object,*const Guid,*mut Object=>i32)(
                dev,
                0,
                0,
                alloc.0,
                ptr::null(),
                &IUNK,
                o,
            )
        })?;
        let copy = method!(list.0,15,Object,u64,Object,u64,u64=>());
        copy(list.0, tmp.0, 16, a.0, 0, 4);
        copy(list.0, b.0, 0, tmp.0, 16, 4);
        succeeded(method!(list.0,9,=>i32)(list.0))?;
        method!(q.0,10,u32,*const Object=>())(q.0, 1, &list.0);
        succeeded(method!(q.0,14,Object,u64=>i32)(
            q.0,
            f.0,
            1 + u64::from(pass),
        ))?;
        fence_wait(f.0, 1 + u64::from(pass))?;
        let actual = unsafe { map(&alias)?.read() };
        ensure!(
            actual == value,
            "committed-to-placed alias output {actual:#x}, expected {value:#x}"
        );
        result.extend(actual.to_le_bytes());
    }
    Ok(result)
}
