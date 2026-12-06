//! A host that owns its Wayland window: it makes the `xdg_toplevel` on its own connection,
//! describes the surface with a `DxgiWaylandWindow` (`kind` 0) and passes that as the `HWND`.
//! Clears 120 frames to changing colours, reads the last one back and checks every pixel.
//!
//! `cargo run --release --example external_surface` (with vkd3d-proton's lib directory in
//! `LD_LIBRARY_PATH` and `-L`/`-l d3d12` reachable, see the smoke crate's build script).

use dxgi::DxgiWaylandWindow;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

#[derive(Default)]
struct Host {
    configured: bool,
}

delegate_noop!(Host: ignore wl_compositor::WlCompositor);
delegate_noop!(Host: ignore wl_surface::WlSurface);
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Host {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Host {
    fn event(_: &mut Self, b: &xdg_wm_base::XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            b.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for Host {
    fn event(h: &mut Self, s: &xdg_surface::XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = e {
            s.ack_configure(serial);
            h.configured = true;
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Host {
    fn event(_: &mut Self, _: &xdg_toplevel::XdgToplevel, _: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
        ..Default::default()
    }
}

fn main() -> windows::core::Result<()> {
    let (w, h) = (320u32, 180u32);
    // ---- the host's window ----
    let conn = Connection::connect_to_env().expect("Wayland");
    let (globals, mut queue) = registry_queue_init::<Host>(&conn).expect("registry");
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).expect("wl_compositor");
    let base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).expect("xdg_wm_base");
    let surface = compositor.create_surface(&qh, ());
    let xdg = base.get_xdg_surface(&surface, &qh, ());
    let top = xdg.get_toplevel(&qh, ());
    top.set_title("dxgi-wayland external surface".into());
    top.set_app_id("dxgi-wayland-external".into());
    surface.commit();
    let mut host = Host::default();
    while !host.configured {
        queue.blocking_dispatch(&mut host).expect("dispatch");
    }
    let window = DxgiWaylandWindow::external(
        conn.backend().display_ptr().cast::<c_void>(),
        surface.id().as_ptr().cast::<c_void>(),
        w,
        h,
    );
    let hwnd = HWND(&window as *const DxgiWaylandWindow as *mut c_void);

    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?;
        let device = device.unwrap();
        let queue12: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?;
        // Width/Height 0: the descriptor's size.
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let chain: IDXGISwapChain3 = factory.CreateSwapChainForHwnd(&queue12, hwnd, &desc, None, None)?.cast()?;
        let d = chain.GetDesc1()?;
        println!("swap chain on the host's surface: {}x{} x{}", d.Width, d.Height, d.BufferCount);
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 3,
            ..Default::default()
        })?;
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        let rtv = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + i as usize * step };
        let buffers: Vec<ID3D12Resource> = (0..3).map(|i| chain.GetBuffer(i)).collect::<windows::core::Result<_>>()?;
        for (i, b) in buffers.iter().enumerate() {
            device.CreateRenderTargetView(b, None, rtv(i as u32));
        }
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
        list.Close()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let pitch = (w * 4).div_ceil(256) * 256;
        let mut readback: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: (pitch * h) as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut readback,
        )?;
        let readback = readback.unwrap();
        let frames = 120u64;
        let start = std::time::Instant::now();
        let mut last = [0u8; 4];
        for n in 0..frames {
            // The host serves its own connection (pings, configures).
            queue.dispatch_pending(&mut host).ok();
            conn.flush().ok();
            let i = chain.GetCurrentBackBufferIndex();
            // One list: wait for the previous frame.
            if fence.GetCompletedValue() < n {
                fence.SetEventOnCompletion(n, HANDLE::default())?;
            }
            alloc.Reset()?;
            list.Reset(&alloc, None)?;
            let b = &buffers[i as usize];
            list.ResourceBarrier(&[transition(b, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            // BGRA in memory: [b, g, r, a].
            let rgb = [(n * 2) as u8, 100, 255 - (n * 2) as u8];
            last = [rgb[2], rgb[1], rgb[0], 255];
            list.ClearRenderTargetView(rtv(i), &[rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0, 1.0], None);
            let read = n == frames - 1;
            if read {
                list.ResourceBarrier(&[transition(b, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyTextureRegion(
                    &D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&readback),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                    Width: w,
                                    Height: h,
                                    Depth: 1,
                                    RowPitch: pitch,
                                },
                            },
                        },
                    },
                    0,
                    0,
                    0,
                    &D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(b),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    },
                    None,
                );
                list.ResourceBarrier(&[transition(b, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT)]);
            } else {
                list.ResourceBarrier(&[transition(b, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT)]);
            }
            list.Close()?;
            queue12.ExecuteCommandLists(&[Some(list.cast()?)]);
            chain.Present(1, DXGI_PRESENT(0)).ok()?;
            queue12.Signal(&fence, n + 1)?;
        }
        fence.SetEventOnCompletion(frames, HANDLE::default())?;
        let rate = frames as f64 / start.elapsed().as_secs_f64();
        let mut p = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut p))?;
        let bytes = std::slice::from_raw_parts(p.cast::<u8>(), (pitch * h) as usize);
        let wrong = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| bytes[(y * pitch + x * 4) as usize..][..4] != last)
            .count();
        readback.Unmap(0, None);
        println!("last frame BGRA {last:?}: {wrong} of {} pixels differ; {rate:.1} presents/s", w * h);
        drop(buffers);
        drop(chain);
        println!("{}", if wrong == 0 { "RESULT: PASS" } else { "RESULT: FAIL" });
        // The host tears down its own window after the swap chain is gone.
        top.destroy();
        xdg.destroy();
        surface.destroy();
        conn.roundtrip().ok();
        if wrong != 0 {
            std::process::exit(1);
        }
    }
    Ok(())
}
