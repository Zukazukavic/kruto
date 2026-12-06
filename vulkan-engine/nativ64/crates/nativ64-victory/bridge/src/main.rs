//! Can vkd3d-proton's swap chain live on the `wl_surface` of nativ64's own Wayland window
//! backend (`nativ64_gpu::wsi::wayland::WaylandBackend`, as `nativ64-run` installs it)?
//!
//! The backend makes the `xdg_toplevel` and commits it without a buffer; the compositor's
//! first configure is acked only when the title thread polls (`poll_events`, each
//! `PeekMessage`), and the window is mapped by the first buffer a swap chain presents. Here
//! the surface is wrapped with `dxgi_wayland_window_wrap`, a D3D12 device and swap chain are
//! made on it, 90 frames are cleared to changing colours and presented, the last one is read
//! back and every pixel checked, and the Wayland connection is asked for a protocol error.
//!
//! Modes (first argument):
//! * `pump`: the title's order: one poll right after the window is made, then one per frame.
//! * `no-pump`: nothing polls before the first present (a title that makes its swap chain and
//!   presents before its first `PeekMessage`); polling starts after it.
//! * `late-pump`: nothing polls for the first 45 frames (half of them): buffers are presented
//!   with the first configure certainly not acked.
//! * `ready`: `WaylandBackend::wait_configured` first (the first configure acked), then as
//!   `pump`.
//! * `fit W H`: a window of client size W x H, the swap chain at 3840x2160 on the window's
//!   content surface (`content_surface`, then `set_content_size`, as nativ64-victory does), every
//!   frame a magenta field with a 24-pixel green border; the readback checks every pixel. With
//!   `BRIDGE_SHOT=<file>` a screenshot of the whole desktop is taken at frame 150 (spectacle)
//!   while frames keep coming, for a program to measure where the colours landed. Exits
//!   within 15 s.
//!
//! Prints `RESULT: PASS` or `RESULT: FAIL`; exits within 10 s (an alarm ends it otherwise).
//! Run with `LD_LIBRARY_PATH=<vkd3d prefix>/lib` and `VKD3D_FILTER_DEVICE_NAME` set.

use nativ64::windowing::{RawSurface, WindowBackend};
use nativ64_gpu::wsi::wayland::WaylandBackend;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use windows::core::Interface;
use windows::Win32::Foundation::{HANDLE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

fn transition(
    r: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed for the barrier only (not released).
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
        ..Default::default()
    }
}

/// `wl_display_get_error` of the connection (0: none), through libwayland-client itself.
fn protocol_error(display: *mut c_void) -> i32 {
    // SAFETY: plain dlopen/dlsym of the library the backend already loaded.
    unsafe {
        let lib = libc::dlopen(
            c"libwayland-client.so.0".as_ptr(),
            libc::RTLD_NOW | libc::RTLD_NOLOAD,
        );
        if lib.is_null() {
            return -1;
        }
        let f = libc::dlsym(lib, c"wl_display_get_error".as_ptr());
        if f.is_null() {
            return -1;
        }
        let f: extern "C" fn(*mut c_void) -> i32 = std::mem::transmute(f);
        f(display)
    }
}

struct Outcome {
    wrong: usize,
    pixels: u32,
    presents_failed: u32,
    rate: f64,
}

/// Border of the `fit` frames, in source pixels.
const BORDER: u32 = 24;
/// Their colours, as `[r, g, b]`: inside and border.
const INSIDE: [u8; 3] = [255, 0, 200];
const EDGE: [u8; 3] = [0, 255, 0];

/// Swap chain made: the `pump` call before frame 0 gets this frame number instead.
const MADE: u64 = u64::MAX;

/// The D3D12 part: device, swap chain on `hwnd` (`framed`: at w x h exactly, else the
/// window's size), `frames` clears and presents, `pump` after the swap chain is made
/// ([`MADE`]) and before each frame, readback of the last frame.
fn render(
    hwnd: HWND,
    w: u32,
    h: u32,
    framed: bool,
    frames: u64,
    mut pump: impl FnMut(u64),
) -> windows::core::Result<Outcome> {
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?;
        let device = device.unwrap();
        let queue: ID3D12CommandQueue =
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Width: if framed { w } else { 0 },
            Height: if framed { h } else { 0 },
            ..Default::default()
        };
        let chain: IDXGISwapChain3 = factory
            .CreateSwapChainForHwnd(&queue, hwnd, &desc, None, None)?
            .cast()?;
        pump(MADE);
        let d = chain.GetDesc1()?;
        println!(
            "swap chain on nativ64's surface: {}x{} x{}",
            d.Width, d.Height, d.BufferCount
        );
        let heap: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 3,
                ..Default::default()
            })?;
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        let rtv = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + i as usize * step,
        };
        let buffers: Vec<ID3D12Resource> = (0..3)
            .map(|i| chain.GetBuffer(i))
            .collect::<windows::core::Result<_>>()?;
        for (i, b) in buffers.iter().enumerate() {
            device.CreateRenderTargetView(b, None, rtv(i as u32));
        }
        let alloc: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
        list.Close()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let pitch = (w * 4).div_ceil(256) * 256;
        let mut readback: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: (pitch * h) as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut readback,
        )?;
        let readback = readback.unwrap();
        let start = std::time::Instant::now();
        let mut last = [0u8; 4];
        let mut presents_failed = 0;
        for n in 0..frames {
            pump(n);
            let i = chain.GetCurrentBackBufferIndex();
            if fence.GetCompletedValue() < n {
                fence.SetEventOnCompletion(n, HANDLE::default())?;
            }
            alloc.Reset()?;
            list.Reset(&alloc, None)?;
            let b = &buffers[i as usize];
            list.ResourceBarrier(&[transition(
                b,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            // BGRA in memory: [b, g, r, a].
            let rgb = if framed {
                EDGE
            } else {
                [(n * 2) as u8, 160, 255 - (n * 2) as u8]
            };
            last = [rgb[2], rgb[1], rgb[0], 255];
            let f = |c: [u8; 3]| {
                [
                    c[0] as f32 / 255.0,
                    c[1] as f32 / 255.0,
                    c[2] as f32 / 255.0,
                    1.0,
                ]
            };
            list.ClearRenderTargetView(rtv(i), &f(rgb), None);
            if framed {
                let inner = RECT {
                    left: BORDER as i32,
                    top: BORDER as i32,
                    right: (w - BORDER) as i32,
                    bottom: (h - BORDER) as i32,
                };
                list.ClearRenderTargetView(rtv(i), &f(INSIDE), Some(&[inner]));
            }
            if n == frames - 1 {
                list.ResourceBarrier(&[transition(
                    b,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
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
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: 0,
                        },
                    },
                    None,
                );
                list.ResourceBarrier(&[transition(
                    b,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_PRESENT,
                )]);
            } else {
                list.ResourceBarrier(&[transition(
                    b,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_PRESENT,
                )]);
            }
            list.Close()?;
            queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            let hr = chain.Present(1, DXGI_PRESENT(0));
            if hr.is_err() {
                presents_failed += 1;
                if presents_failed == 1 {
                    println!("frame {n}: Present failed: {hr:?}");
                }
            }
            queue.Signal(&fence, n + 1)?;
        }
        fence.SetEventOnCompletion(frames, HANDLE::default())?;
        let rate = frames as f64 / start.elapsed().as_secs_f64();
        let mut p = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut p))?;
        let bytes = std::slice::from_raw_parts(p.cast::<u8>(), (pitch * h) as usize);
        let inside = [INSIDE[2], INSIDE[1], INSIDE[0], 255];
        let wrong = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let edge = x < BORDER || y < BORDER || x >= w - BORDER || y >= h - BORDER;
                let want = if framed && !edge { inside } else { last };
                bytes[(y * pitch + x * 4) as usize..][..4] != want
            })
            .count();
        readback.Unmap(0, None);
        // The swap chain goes before the window it lives on.
        drop(buffers);
        drop(chain);
        Ok(Outcome {
            wrong,
            pixels: w * h,
            presents_failed,
            rate,
        })
    }
}

fn main() {
    // SAFETY: plain alarm; SIGALRM's default action ends the process (the 10 s bound).
    unsafe { libc::alarm(15) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().cloned().unwrap_or_else(|| "pump".into());
    let window_size = (mode == "fit").then(|| {
        let n = |i: usize| args.get(i).and_then(|v| v.parse::<u32>().ok());
        n(1).zip(n(2))
    });
    if !matches!(
        mode.as_str(),
        "pump" | "no-pump" | "late-pump" | "ready" | "fit"
    ) || window_size == Some(None)
    {
        eprintln!("usage: nativ64-window-bridge [pump|no-pump|late-pump|ready|fit W H]");
        std::process::exit(64);
    }
    let framed = mode == "fit";
    let (cw, ch) = window_size.flatten().unwrap_or((320, 180));
    // the swap chain: the title's size on the content surface, else the window's
    let (w, h) = if framed { (3840u32, 2160u32) } else { (cw, ch) };
    let hwnd = 0x1_0000usize;
    let mut backend = WaylandBackend::new().expect("a Wayland compositor");
    // One caption per size: compositors that remember window sizes (KWin) do so per caption.
    let caption = if framed {
        format!("nativ64 window bridge {cw}x{ch}")
    } else {
        "nativ64 window bridge".into()
    };
    backend.on_create(hwnd, cw as i32, ch as i32, &caption);
    let raw = if framed {
        backend.content_surface(hwnd)
    } else {
        backend.surface(hwnd)
    };
    let Some(RawSurface::Wayland { display, surface }) = raw else {
        panic!("no surface from nativ64's backend");
    };
    match mode.as_str() {
        "pump" => drop(backend.poll_events()),
        "ready" => {
            let t = std::time::Instant::now();
            let ok = backend.wait_configured(hwnd, 2000);
            println!("wait_configured: {ok} after {:?}", t.elapsed());
            assert!(ok, "no configure");
        }
        _ => {}
    }
    let window = dxgi::dxgi_wayland_window_wrap(display, surface, w, h);
    assert!(!window.is_null());
    let mut messages = 0;
    let first_poll = match mode.as_str() {
        "no-pump" => 1,
        "late-pump" => 45,
        _ => 0,
    };
    let shot = std::env::var_os("BRIDGE_SHOT").filter(|_| framed);
    let mut shooting: Option<std::process::Child> = None;
    let frames = if shot.is_some() { 600 } else { 90 };
    let outcome = render(HWND(window), w, h, framed, frames, |n| {
        if n == MADE {
            // what nativ64-victory's `presenting` hook does
            if framed {
                backend.set_content_size(hwnd, w, h);
            }
            return;
        }
        if n >= first_poll {
            messages += backend.poll_events().len();
        }
        if n == 150 {
            if let Some(path) = &shot {
                shooting = std::process::Command::new("spectacle")
                    .args(["-b", "-f", "-n", "-o"])
                    .arg(path)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .ok();
            }
        }
        // keep presenting while the screenshot is taken
        if let Some(c) = shooting.as_mut() {
            if matches!(c.try_wait(), Ok(Some(_))) {
                shooting = None;
            }
        }
    });
    if let Some(mut c) = shooting {
        let _ = c.wait();
    }
    let error = protocol_error(display);
    // SAFETY: made by the wrap above; the swap chain is gone.
    unsafe { dxgi::dxgi_wayland_destroy_window(window) };
    backend.on_destroy(hwnd);
    drop(backend);
    let pass = match &outcome {
        Ok(o) => {
            println!(
                "mode {mode}: last frame: {} of {} pixels differ; {} presents failed; {:.1} presents/s; {messages} window messages; wl_display error {error}",
                o.wrong, o.pixels, o.presents_failed, o.rate
            );
            o.wrong == 0 && o.presents_failed == 0 && error == 0
        }
        Err(e) => {
            println!("mode {mode}: D3D12 error {e:?}; wl_display error {error}");
            false
        }
    };
    println!("{}", if pass { "RESULT: PASS" } else { "RESULT: FAIL" });
    std::process::exit(if pass { 0 } else { 1 });
}
