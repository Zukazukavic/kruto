use super::*;
pub(super) fn schedule(dev: Object) -> Result<()> {
    succeeded(method!(dev,78,Object,u32,u32,u32=>i32)(
        dev,
        ptr::null(),
        16667,
        1,
        0,
    ))?;
    succeeded(method!(dev,79,u32,u32,*const u8,u32=>i32)(
        dev,
        0,
        0,
        ptr::null(),
        0,
    ))
}
pub(super) fn origin(dev: Object) -> Result<u64> {
    let mut token = 0;
    succeeded(method!(dev,80,u32,u32,*const u8,u32,*mut u64=>i32)(
        dev,
        0,
        0,
        ptr::null(),
        2,
        &mut token,
    ))?;
    ensure!(token != 0, "frame origin did not mint a token");
    Ok(token)
}
fn present(q: Object, rt: Object, shift: usize, token: u64) -> Result<()> {
    let plane = Plane {
        token,
        count: 1,
        resources: &rt,
        source_rects: 0,
        destination: 0,
        color_space: 0,
        options: [0; 7],
    };
    succeeded(method!(q,30+shift,u32,*const Plane,*const c_void=>i32)(
        q,
        1,
        &plane,
        ptr::null(),
    ))
}
/// # Safety
/// The device and console page range must remain valid until both queues finish.
pub unsafe fn ordering(
    dev: Object,
    base: usize,
    newer: bool,
    pending: fn() -> Result<usize>,
    pixels: fn() -> Result<Vec<u8>>,
) -> Result<()> {
    let shift = usize::from(newer) * 2;
    let queue = || {
        made(|o| method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, o))
    };
    let graphics = queue()?;
    let display = queue()?;
    let rt_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 2,
        Height: 2,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let rt = made(|o| {
        method!(dev,133,u64,*const D3D12_RESOURCE_DESC,u32,*const c_void,*const Guid,*mut Object=>i32)(
            dev,
            base as u64,
            &rt_desc,
            0,
            ptr::null(),
            &IUNK,
            o,
        )
    })?;
    let handle = (base + PAGE) as u64;
    let desc = PlacedHeap {
        desc: [2, 1, 0, 0],
        at: handle,
        size: 128,
    };
    let _heap = made(|o| {
        method!(dev,14,*const PlacedHeap,*const Guid,*mut Object=>i32)(dev, &desc, &IUNK, o)
    })?;
    method!(dev,20,Object,*const [u32;6],u64=>())(dev, rt.0, ptr::null(), handle);
    let a = made(|o| method!(dev,9,u32,*const Guid,*mut Object=>i32)(dev, 0, &IUNK, o))?;
    let fence =
        || made(|o| method!(dev,36,u64,u32,*const Guid,*mut Object=>i32)(dev, 0, 0, &IUNK, o));
    let gate = fence()?;
    let completed = fence()?;
    let clear = |rgba: &[f32; 4], token| -> Result<()> {
        let list = made(|o| {
            method!(dev,12,u32,u32,Object,Object,*const Guid,*mut Object=>i32)(
                dev,
                0,
                0,
                a.0,
                ptr::null(),
                &IUNK,
                o,
            )
        })?;
        method!(list.0,52,u64,*const [f32;4],u32,*const c_void=>())(
            list.0,
            handle,
            rgba,
            0,
            ptr::null(),
        );
        succeeded(method!(list.0,9,=>i32)(list.0))?;
        method!(graphics.0,33+shift,u32,*const Object,u64,u32=>())(
            graphics.0, 1, &list.0, token, 0,
        );
        Ok(())
    };
    clear(&[0., 0., 1., 1.], 0)?;
    succeeded(method!(graphics.0,14+shift,Object,u64=>i32)(
        graphics.0,
        completed.0,
        1,
    ))?;
    fence_wait(completed.0, 1)?;
    schedule(dev)?;
    let token = origin(dev)?;
    succeeded(method!(graphics.0,15+shift,Object,u64=>i32)(
        graphics.0, gate.0, 1,
    ))?;
    clear(&[1., 0., 0., 1.], token)?;
    // Without the tag dependency this queue still sees the previous blue frame.
    present(display.0, rt.0, shift, 0)?;
    ensure!(pixels()? == [0, 0, 255, 255].repeat(4));
    let q = display.0 as usize;
    let target = rt.0 as usize;
    std::thread::scope(|scope| -> Result<()> {
        let front = scope.spawn(move || present(q as Object, target as Object, shift, token));
        let check = (|| -> Result<()> {
            let until = Instant::now() + Duration::from_secs(10);
            while pending()? == 0 {
                ensure!(
                    !front.is_finished() && Instant::now() < until,
                    "tagged present did not wait"
                );
                std::thread::yield_now();
            }
            ensure!(pixels()? == [0, 0, 255, 255].repeat(4));
            Ok(())
        })();
        succeeded(method!(gate.0,10,u64=>i32)(gate.0, 1))?;
        front
            .join()
            .map_err(|_| anyhow::anyhow!("present thread failed"))??;
        check
    })?;
    ensure!(
        pixels()? == [255, 0, 0, 255].repeat(4),
        "tagged present missed the producer"
    );
    Ok(())
}

/// # Safety
/// The caller owns a Device11 graphics interface and two mapped guest pages.
pub unsafe fn two_planes(
    dev: Object,
    base: usize,
    mut read: impl FnMut(usize) -> Result<(u32, u32, Vec<u8>)>,
) -> Result<()> {
    let make = |at: usize, width| -> Result<Com> {
        let d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        made(|o| {
            method!(dev,133,u64,*const D3D12_RESOURCE_DESC,u32,*const c_void,*const Guid,*mut Object=>i32)(
                dev,
                at as u64,
                &d,
                0,
                ptr::null(),
                &IUNK,
                o,
            )
        })
    };
    let image = make(base, 4)?;
    let over = make(base + PAGE, 2)?;
    let q = made(|o| {
        method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, o)
    })?;
    let base_rgb = [160u8, 32, 16, 255];
    unsafe {
        ptr::copy_nonoverlapping(base_rgb.repeat(4).as_ptr(), base as *mut u8, 16);
    }
    schedule(dev)?;
    for (frame, alpha) in [128u8, 192].into_iter().enumerate() {
        let colors = [[32u8, 64, 0, alpha], [0, 32, 80, alpha]];
        unsafe {
            ptr::copy_nonoverlapping(colors.as_ptr().cast::<u8>(), (base + PAGE) as *mut u8, 8);
        }
        let token = origin(dev)?;
        let planes = [&image.0, &over.0].map(|p| Plane {
            token,
            count: 1,
            resources: p,
            source_rects: 0,
            destination: 0,
            color_space: 0,
            options: [0; 7],
        });
        succeeded(method!(q.0,32,u32,*const Plane,*const c_void=>i32)(
            q.0,
            2,
            planes.as_ptr(),
            ptr::null(),
        ))?;
        let (w, h, bytes) = read(frame)?;
        ensure!(w > 0 && h > 0 && bytes.len() == w as usize * h as usize * 4);
        for (i, pixel) in bytes.chunks_exact(4).enumerate() {
            let x = (i % w as usize) as f32 + 0.5;
            let t = (2. * x / w as f32 - 0.5).clamp(0., 1.);
            for k in 0..3 {
                let value = (1. - t) * f32::from(colors[0][k])
                    + t * f32::from(colors[1][k])
                    + f32::from(base_rgb[k]) * (1. - f32::from(alpha) / 255.);
                ensure!(
                    pixel[k].abs_diff(value.round() as u8) <= 1,
                    "plane {frame}, pixel {i}, channel {k}: {} vs {value}",
                    pixel[k]
                );
            }
            ensure!(pixel[3] == 255, "composed display alpha");
        }
    }
    Ok(())
}

/// # Safety
/// The caller retains the selected device while checking its console display objects.
pub unsafe fn display_identity(dev: Object) -> Result<()> {
    // IDXGIDevice, then its adapter and first output. The device must query back to the selected D3D12 object.
    let dxgi_iid = [
        0xfa, 0x77, 0xec, 0x54, 0x77, 0x13, 0xe6, 0x44, 0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8,
        0x4c,
    ];
    let device_iid = [
        0xf1, 0x19, 0x98, 0x18, 0xb6, 0x1d, 0x57, 0x4b, 0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85,
        0xf7,
    ];
    let query =
        |o: Object, iid: &Guid| made(|out| method!(o,0,*const Guid,*mut Object=>i32)(o, iid, out));
    let dxgi = query(dev, &dxgi_iid)?;
    ensure!(
        query(dxgi.0, &device_iid)?.0 == dev,
        "DXGI returned a foreign D3D device"
    );
    let adapter = made(|out| method!(dxgi.0,7,*mut Object=>i32)(dxgi.0, out))?;
    let output = made(|out| method!(adapter.0,7,u32,*mut Object=>i32)(adapter.0, 0, out))?;
    succeeded(method!(dev,78,Object,u32,u32,u32=>i32)(
        dev, output.0, 16667, 1, 0,
    ))?;
    let missing = made(|out| method!(adapter.0,7,u32,*mut Object=>i32)(adapter.0, 1, out));
    ensure!(missing.is_err(), "enumerated a nonexistent second output");
    Ok(())
}
