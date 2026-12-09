//! On a private 24-bit Xvfb: `xcb_pattern :N [--protocol-only]`. The display
//! argument is mandatory. Link and load vkd3d as for `external_surface`.

use dxgi::DxgiXcbWindow;
use std::ffi::CString;
use std::mem::ManuallyDrop;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, HWND, RECT};
use windows::Win32::Graphics::{Direct3D::*, Direct3D12::*, Dxgi::Common::*, Dxgi::*};
use windows::core::Interface;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::xcb_ffi::{XCBConnection, load_libxcb};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Size = (u16, u16);

#[derive(Debug, PartialEq)]
struct Fit {
    x: i16,
    y: i16,
    w: u16,
    h: u16,
}

fn fit((sw, sh): Size, (pw, ph): Size) -> Fit {
    let (w, h) = (u32::from(ph) * u32::from(sw) / u32::from(sh), u32::from(pw) * u32::from(sh) / u32::from(sw));
    let (w, h) = (w.clamp(1, pw.into()) as u16, h.clamp(1, ph.into()) as u16);
    Fit { x: ((pw - w) / 2) as i16, y: ((ph - h) / 2) as i16, w, h }
}

struct Host {
    conn: XCBConnection,
    parent: Window,
    child: Window,
}

impl Host {
    fn new(display: &CString) -> Result<Self> {
        load_libxcb()?;
        let (conn, s) = XCBConnection::connect(Some(display))?;
        let setup = conn.setup();
        let screen = &setup.roots[s];
        let visual =
            screen.allowed_depths.iter().flat_map(|d| &d.visuals).find(|v| v.visual_id == screen.root_visual).unwrap();
        if screen.root_depth != 24
            || setup.image_byte_order != ImageOrder::LSB_FIRST
            || !setup.pixmap_formats.iter().any(|f| f.depth == 24 && f.bits_per_pixel == 32)
            || (visual.red_mask, visual.green_mask, visual.blue_mask) != (0xff0000, 0xff00, 0xff)
        {
            return Err("smoke needs a 24-bit XRGB8888 little-endian X screen".into());
        }
        let parent = conn.generate_id()?;
        let child = conn.generate_id()?;
        let attrs = CreateWindowAux::new().background_pixel(screen.black_pixel);
        for (window, owner) in [(parent, screen.root), (child, parent)] {
            conn.create_window(
                screen.root_depth,
                window,
                owner,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                screen.root_visual,
                &attrs,
            )?
            .check()?;
            conn.map_window(window)?.check()?;
        }
        Ok(Self { conn, parent, child })
    }

    fn configure(&self, parent: Size, f: &Fit) -> Result<()> {
        let c = &self.conn;
        c.configure_window(
            self.parent,
            &ConfigureWindowAux::new().width(u32::from(parent.0)).height(u32::from(parent.1)),
        )?
        .check()?;
        c.configure_window(
            self.child,
            &ConfigureWindowAux::new().x(i32::from(f.x)).y(i32::from(f.y)).width(u32::from(f.w)).height(u32::from(f.h)),
        )?
        .check()?;
        let g = c.get_geometry(self.child)?.reply()?;
        assert_eq!((g.x, g.y, g.width, g.height), (f.x, f.y, f.w, f.h));
        assert_eq!(c.get_window_attributes(self.child)?.reply()?.map_state, MapState::VIEWABLE);
        self.check_bars(parent, f)
    }

    fn pixel(&self, window: Window, x: i16, y: i16) -> Result<u32> {
        let image = self.conn.get_image(ImageFormat::Z_PIXMAP, window, x, y, 1, 1, u32::MAX)?.reply()?;
        Ok(u32::from_le_bytes(image.data[..4].try_into()?) & 0xffffff)
    }

    fn check_bars(&self, (pw, ph): Size, f: &Fit) -> Result<()> {
        let points = if f.x > 0 {
            [(f.x - 1, ph as i16 / 2), (f.x + f.w as i16, ph as i16 / 2)]
        } else {
            assert!(f.y > 0);
            [(pw as i16 / 2, f.y - 1), (pw as i16 / 2, f.y + f.h as i16)]
        };
        for (x, y) in points {
            assert_eq!(self.pixel(self.parent, x, y)?, 0, "nonblack parent bar at {x},{y}");
        }
        Ok(())
    }

    fn corners(&self, f: &Fit) -> Result<[u32; 4]> {
        let (r, b) = (f.w as i16 - 1, f.h as i16 - 1);
        Ok([
            self.pixel(self.child, 0, 0)?,
            self.pixel(self.child, r, 0)?,
            self.pixel(self.child, 0, b)?,
            self.pixel(self.child, r, b)?,
        ])
    }
}

fn transition(
    r: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // Borrow the COM pointer; the buffer is kept alive through the fence.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
        ..Default::default()
    }
}

struct Renderer {
    chain: IDXGISwapChain3,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
}

impl Renderer {
    unsafe fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device)?;
            let device = device.unwrap();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                BufferCount: 2,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Scaling: DXGI_SCALING_ASPECT_RATIO_STRETCH,
                ..Default::default() // Width and height from the live descriptor.
            };
            let chain = factory.CreateSwapChainForHwnd(&queue, hwnd, &desc, None, None)?.cast()?;
            Ok(Self { chain, device, queue })
        }
    }

    fn frame(&self, source: Size, colors: [u32; 4]) -> Result<()> {
        unsafe {
            let b: ID3D12Resource = self.chain.GetBuffer(self.chain.GetCurrentBackBufferIndex())?;
            let d = b.GetDesc();
            assert_eq!((d.Width, d.Height), (source.0.into(), source.1.into()));
            let heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })?;
            let rtv = heap.GetCPUDescriptorHandleForHeapStart();
            self.device.CreateRenderTargetView(&b, None, rtv);
            let alloc: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            list.ResourceBarrier(&[transition(&b, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            let (w, h) = (i32::from(source.0) / 2, i32::from(source.1) / 2);
            for (i, rgb) in colors.into_iter().enumerate() {
                let left = i as i32 % 2 * w;
                let top = i as i32 / 2 * h;
                let [_, r, g, b] = rgb.to_be_bytes();
                let rgba = [r as f32 / 255., g as f32 / 255., b as f32 / 255., 1.];
                list.ClearRenderTargetView(rtv, &rgba, Some(&[RECT { left, top, right: left + w, bottom: top + h }]));
            }
            list.ResourceBarrier(&[transition(&b, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT)]);
            list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            self.queue.Signal(&fence, 1)?;
            fence.SetEventOnCompletion(1, HANDLE::default())?;
            self.chain.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }

    fn verify(&self, host: &Host, parent: Size, f: &Fit, source: Size, phase: usize) -> Result<()> {
        let mut colors = [0xff0000, 0x00ff00, 0x0000ff, 0xffffff];
        colors.rotate_left(phase); // An old WSI image cannot satisfy the next check.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            self.frame(source, colors)?;
            let got = host.corners(f)?;
            if got == colors {
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!("phase {phase}: displayed corners {got:06x?}, expected {colors:06x?}").into());
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        host.check_bars(parent, f)?;
        println!("phase {phase}: parent {parent:?}, child {f:?}, source {source:?}: corners and bars PASS");
        Ok(())
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let display =
        CString::new(args.next().filter(|s| !s.is_empty()).ok_or("usage: xcb_pattern :N [--protocol-only]")?)?;
    let protocol_only = match args.next().as_deref() {
        None => false,
        Some("--protocol-only") => true,
        _ => return Err("unknown argument".into()),
    };
    let host = Host::new(&display)?;
    let source = (240, 120);
    let first = (240, 240);
    let second = (360, 160);
    let f = fit(source, first);
    host.configure(first, &f)?;
    let descriptor =
        DxgiXcbWindow::external(host.conn.get_raw_xcb_connection(), host.child, f.w.into(), f.h.into()).unwrap();
    let hwnd = HWND(std::ptr::from_ref(&*descriptor).cast_mut().cast());
    let renderer = if protocol_only { None } else { Some(unsafe { Renderer::new(hwnd)? }) };
    if let Some(r) = &renderer {
        r.verify(&host, first, &f, source, 0)?;
    }

    // Only the drawable changes; do not ResizeBuffers on a window configure.
    let f = fit(source, second);
    host.configure(second, &f)?;
    descriptor.width.store(f.w.into(), Ordering::Release);
    descriptor.height.store(f.h.into(), Ordering::Release);
    if let Some(r) = &renderer {
        r.verify(&host, second, &f, source, 1)?;
        // Only the source changes, first explicitly, then back to the current drawable.
        for (phase, request, expected) in [(2, (80, 40), (80, 40)), (3, (0, 0), (f.w, f.h))] {
            unsafe {
                r.chain.ResizeBuffers(0, request.0, request.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
            }
            r.verify(&host, second, &f, expected, phase)?;
        }
    } else {
        println!("protocol: mapped child, configured fits and black parent bars PASS (no presentation attempted)");
    }
    drop(renderer);
    drop(descriptor);
    host.conn.destroy_window(host.parent)?.check()?;
    Ok(())
}
