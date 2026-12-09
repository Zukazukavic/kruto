//! The windowless device tests' common part. The tests are `#[ignore]`d and named `device_*`;
//! they need the card and run without a title, a window or a swap chain:
//!
//! - the host device is the one larp-gpu makes ([`crate::host::host`]: `D3D12CreateDevice(None)`
//!   on native vkd3d-proton, which picks the card by `VKD3D_FILTER_DEVICE_NAME`, as a play run
//!   sets it from `NATIV64_GPU`); its adapter comes from dxgi-wayland, linked into the test
//!   binary as nativ64-larp links it (larp-gpu without `linux-dxgi-forward`);
//! - one test at a time ([`gpu`] holds a lock while the test runs);
//! - [`check`]: a removed device, or an `err` line in vkd3d-proton's log since the last check,
//!   fails the test. vkd3d-proton has no D3D12 debug layer; its log is where it reports what
//!   it refuses. The log goes to a file of the test's (`VKD3D_LOG_FILE`, set before the first
//!   device unless given), which [`check`] reads and echoes.
//!
//! Run them under the GPU lock, without the forwarder (and with `diagnostics` for the render
//! pass counter's test):
//!
//! ```text
//! cargo --config linux-native.toml test --release -p larp-gpu --no-default-features \
//!     [--features diagnostics] -- --ignored device_
//! ```

// The DXGI the glue links: the windows crate's `CreateDXGIFactory2` resolves to its export,
// as in nativ64-run (nothing else defines it without `linux-dxgi-forward`).
extern crate dxgi as _;

use std::io::{Read, Seek, SeekFrom};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::d3d12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::s;

use crate::host::Host;

/// The host device for one test, held alone while the test runs.
pub(crate) struct Gpu {
    pub(crate) host: &'static Host,
    _alone: MutexGuard<'static, ()>,
}

impl Gpu {
    pub(crate) fn device(&self) -> &ID3D12Device {
        &self.host.device
    }
}

// A COM callback must not unwind across the vtable. Report from Rust at
// the test boundary, including destruction by a renderer helper thread.
static LOCKED_DROPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) fn witness_destruction() { witness("GPU destruction"); }
pub(crate) fn witness(event: &str) {
    use crate::release_scope::{GATE, LOOKUP, SUBMIT, holds};
    let [gate, submit, lookup] = [GATE, SUBMIT, LOOKUP].map(holds);
    if gate || submit || lookup {
        LOCKED_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        eprintln!("{event} inside protected lock (gate={gate}, submitted={submit}, lookup={lookup}): {}", std::backtrace::Backtrace::force_capture());
    }
}
impl Drop for Gpu {
    fn drop(&mut self) {
        let violations = LOCKED_DROPS.swap(0, std::sync::atomic::Ordering::Relaxed);
        if !std::thread::panicking() { assert_eq!(violations, 0, "GPU release under a protected lock"); }
    }
}

static ALONE: Mutex<()> = Mutex::new(());

/// vkd3d-proton's log file, and how far [`check`] has read it.
static LOG: OnceLock<std::path::PathBuf> = OnceLock::new();
static READ: Mutex<u64> = Mutex::new(0);

/// Exercise synchronous presentation separately from late-mode coverage.
/// Timing mode is cached per process.
pub(crate) fn synchronous() -> bool {
    if std::env::var_os("LARP_GPU_TIMING").as_deref() != Some(std::ffi::OsStr::new("1")) {
        let dir = std::env::temp_dir().join(format!("larp-sync-present-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", std::thread::current().name().unwrap()])
            .env("LARP_GPU_TIMING", "1").env("VKD3D_LOG_FILE", dir.join("device.log")).output().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(child.status.success(), "{}{}", String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
        return false;
    }
    true
}

/// The host device, made on first use; the test fails without one.
pub(crate) fn gpu() -> Gpu {
    let alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    LOG.get_or_init(|| {
        if let Some(given) = std::env::var_os("VKD3D_LOG_FILE") {
            return given.into();
        }
        let path = std::env::temp_dir().join(format!("larp-gpu-device-tests-{}.vkd3d.log", std::process::id()));
        // SAFETY: before the first device (vkd3d-proton reads it at its first log line), with
        // the device tests' lock held; the other device tests wait on that lock and no other
        // thread of the test process reads the environment while a device test is starting.
        unsafe { std::env::set_var("VKD3D_LOG_FILE", &path) };
        path
    });
    let host = crate::host::host().expect("no host device: D3D12CreateDevice failed (its error is logged above)");
    check("the host device's making");
    Gpu { host, _alone: alone }
}

/// Fails the test, naming `what`, if the device was removed or vkd3d-proton logged an error
/// since the last check. The new lines of its log are echoed.
#[track_caller]
pub(crate) fn check(what: &str) {
    let host = crate::host::host().expect("no host device");
    // SAFETY: a plain query.
    if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
        panic!("{what}: the device was removed: {e}");
    }
    let lines = new_log_lines();
    for line in &lines {
        eprintln!("vkd3d-proton: {line}");
    }
    let errors: Vec<&String> = lines.iter().filter(|l| l.contains(":err:")).collect();
    assert!(errors.is_empty(), "{what}: vkd3d-proton logged errors:\n{}", errors.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n"));
}

/// The lines vkd3d-proton wrote to its log since the last call.
fn new_log_lines() -> Vec<String> {
    let Some(path) = LOG.get() else { return Vec::new() };
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(mut file) = std::fs::File::open(path) else {
        // vkd3d-proton makes the file at its first line.
        return Vec::new();
    };
    let mut text = String::new();
    if file.seek(SeekFrom::Start(*read)).is_err() || file.read_to_string(&mut text).is_err() {
        return vec![format!(":err: (test) vkd3d-proton's log {} could not be read", path.display())];
    }
    // Whole lines only; a partial last line is read again next time.
    let whole = text.rfind('\n').map_or(0, |n| n + 1);
    *read += whole as u64;
    text[..whole].lines().map(str::to_owned).collect()
}

/// Runs what is on `queue` to its end (a fence of its own), then [`check`]s.
#[track_caller]
pub(crate) fn finish(device: &ID3D12Device, queue: &ID3D12CommandQueue, what: &str) {
    // SAFETY: plain object creation and a signal on a live queue.
    let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("a fence");
    // SAFETY: as above.
    unsafe { queue.Signal(&fence, 1) }.expect("a signal");
    let started = Instant::now();
    // SAFETY: a plain query (a removed device answers u64::MAX, which `check` then names).
    while unsafe { fence.GetCompletedValue() } < 1 {
        if started.elapsed() > Duration::from_secs(10) {
            check(what);
            panic!("{what}: the card did not finish in 10 s");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    check(what);
}

/// A queue of `kind` of the test's own on the host device.
pub(crate) fn queue(device: &ID3D12Device, kind: D3D12_COMMAND_LIST_TYPE) -> ID3D12CommandQueue {
    // SAFETY: plain object creation.
    unsafe { device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }) }.expect("a queue")
}

/// A committed buffer of `size` bytes in a heap of `heap`.
pub(crate) fn buffer(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    size: u64,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let properties = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation with whole descriptions.
    unsafe { device.CreateCommittedResource(&properties, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
        .expect("a buffer");
    made.expect("a buffer")
}

/// `words` written to the start of an upload buffer.
pub(crate) fn fill(buffer: &ID3D12Resource, words: &[u32]) {
    let mut at = std::ptr::null_mut();
    // SAFETY: an upload buffer of at least that size, mapped whole, written, unmapped.
    unsafe {
        buffer.Map(0, None, Some(&mut at)).expect("mapped");
        std::ptr::copy_nonoverlapping(words.as_ptr(), at.cast::<u32>(), words.len());
        buffer.Unmap(0, None);
    }
}

/// The first `count` words of a read-back buffer.
pub(crate) fn words(buffer: &ID3D12Resource, count: usize) -> Vec<u32> {
    let mut at = std::ptr::null_mut();
    let mut out = vec![0u32; count];
    // SAFETY: a read-back buffer of at least that size, mapped whole, read, unmapped.
    unsafe {
        buffer.Map(0, None, Some(&mut at)).expect("mapped");
        std::ptr::copy_nonoverlapping(at.cast::<u32>(), out.as_mut_ptr(), count);
        buffer.Unmap(0, Some(&D3D12_RANGE::default()));
    }
    out
}

/// A compute program `main` of `source` (with its `[RootSignature]`), compiled as larp-gpu
/// compiles its own (`crate::host::compile`: `D3DCompile`, the shim's DXC), and its pipeline.
pub(crate) fn compute(device: &ID3D12Device, source: &str) -> (ID3D12RootSignature, ID3D12PipelineState) {
    compute_model(device, source, s!("cs_5_1"))
}

pub(crate) fn compute_model(device: &ID3D12Device, source: &str, model: windows::core::PCSTR) -> (ID3D12RootSignature, ID3D12PipelineState) {
    let code = crate::host::compile(source, s!("main"), model).expect("the test's program compiles (LARP_DXCOMPILER)");
    // SAFETY: the container holds the root signature; the description points at live data and
    // its root signature reference is borrowed, not released.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).expect("the program's root signature");
        let pipeline = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
            .expect("a compute pipeline");
        (root, pipeline)
    }
}

/// A fullscreen triangle with no render target. The test pixel shader writes
/// its observations through a UAV; its container supplies the root signature.
pub(crate) fn pixel(device: &ID3D12Device, source: &str) -> (ID3D12RootSignature, ID3D12PipelineState) {
    pixel_with_target(device, source, None)
}

pub(crate) fn pixel_with_target(device: &ID3D12Device, source: &str, format: Option<windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT>) -> (ID3D12RootSignature, ID3D12PipelineState) {
    graphics_shaders(device, r#"
        float4 main(uint v : SV_VertexID) : SV_Position {
            return float4(v == 2 ? 3 : -1, v == 1 ? 3 : -1, 0, 1);
        }"#, source, format)
}

pub(crate) fn graphics_shaders(device: &ID3D12Device, vertex: &str, source: &str, format: Option<windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT>) -> (ID3D12RootSignature, ID3D12PipelineState) {
    let vs = crate::host::compile(vertex, s!("main"), s!("vs_6_0")).unwrap();
    let ps = crate::host::compile(source, s!("main"), s!("ps_6_5")).unwrap();
    let code = |b: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr().cast(), BytecodeLength: b.len() };
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &ps).unwrap();
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root), VS: code(&vs), PS: code(&ps),
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(), ..Default::default()
            },
            SampleMask: u32::MAX, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, ..Default::default()
        };
        let mut desc = desc;
        if let Some(format) = format {
            desc.NumRenderTargets = 1;
            desc.RTVFormats[0] = format;
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 15;
        }
        (root, device.CreateGraphicsPipelineState(&desc).unwrap())
    }
}

/// A transition of all of `resource`.
pub(crate) fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    crate::host::transition(resource, before, after)
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features (gputest.rs)"]
fn device_is_made_on_the_card_a_play_run_uses() {
    use windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_DESC1;
    // The title's first device call: the D3D12.X device, which makes nothing on the host yet.
    let parameters = [crate::device::CHECKED_VERSION, 0, 0, 0, 0, 0, 0, 0];
    let mut out: crate::object::This = std::ptr::null();
    let made = crate::device::create(std::ptr::null(), parameters.as_ptr(), &crate::device::IID, &mut out);
    assert_eq!(made, crate::object::S_OK, "D3D12XboxCreateDevice");
    assert!(!out.is_null());

    let gpu = gpu();
    let adapter = gpu.host.adapter().expect("an adapter from DXGI (dxgi-wayland) for the device's LUID");
    // SAFETY: a plain query.
    let desc: DXGI_ADAPTER_DESC1 = unsafe { adapter.GetDesc1() }.expect("the adapter's description");
    let name = String::from_utf16_lossy(&desc.Description);
    let name = name.trim_end_matches('\0');
    let mut lanes = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    // SAFETY: writes `lanes` of the given size.
    unsafe {
        gpu.device()
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut lanes).cast(), size_of_val(&lanes) as u32)
    }
    .expect("D3D12_OPTIONS1");
    let memory = gpu.host.video_memory().expect("the card's memory budget (QueryVideoMemoryInfo)");
    eprintln!(
        "device test: adapter {name:?} (vendor {:#06x}, device {:#06x}, {} MB of its own memory; budget {} MB, in use {} \
         MB); the D3D12 device's waves: {} to {} lanes; VKD3D_FILTER_DEVICE_NAME={:?}",
        desc.VendorId,
        desc.DeviceId,
        desc.DedicatedVideoMemory >> 20,
        memory[0] >> 20,
        memory[1] >> 20,
        lanes.WaveLaneCountMin,
        lanes.WaveLaneCountMax,
        std::env::var("VKD3D_FILTER_DEVICE_NAME").ok(),
    );
    // The play run's card: vkd3d-proton and dxgi-wayland both take the first discrete device
    // whose name holds VKD3D_FILTER_DEVICE_NAME (nativ64-larp's preinit sets it from
    // NATIV64_GPU, which the launcher sets to "RTX 5090"; linux-native.toml sets the same).
    if let Ok(filter) = std::env::var("VKD3D_FILTER_DEVICE_NAME") {
        assert!(name.contains(&filter), "DXGI's adapter {name:?} is not the card {filter:?}");
    }
    // And the device is on that card, not only the adapter object: NVIDIA's cards run waves of
    // 32 lanes only, AMD's RDNA cards 32 to 64.
    if desc.VendorId == 0x10de {
        assert_eq!((lanes.WaveLaneCountMin, lanes.WaveLaneCountMax), (32, 32), "the D3D12 device is not on the NVIDIA card");
    }
    check("the adapter's queries");
}

#[test]
#[ignore = "requires the device and guest queue"]
fn device_outer_unlock_command_objects() {
    use crate::queue::split_tests::PresentQueue;
    let gpu = gpu();
    let guest = PresentQueue::new();
    let device = gpu.device();
    let queue = queue(device, D3D12_COMMAND_LIST_TYPE_DIRECT);
    // SAFETY: fresh, never submitted device children, with live descriptors.
    let (fence, queries, signature) = unsafe {
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let mut queries: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: 1, NodeMask: 0 }, &mut queries).unwrap();
        let arg = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, ..Default::default() };
        let mut signature: Option<ID3D12CommandSignature> = None;
        device.CreateCommandSignature(&D3D12_COMMAND_SIGNATURE_DESC { ByteStride: 12, NumArgumentDescs: 1,
            pArgumentDescs: &arg, NodeMask: 0 }, None, &mut signature).unwrap();
        (fence, queries.unwrap(), signature.unwrap())
    };
    let (root, pipeline) = compute(device, r#"[RootSignature("")] [numthreads(1,1,1)] void main() {}"#);
    let observe = |object: &ID3D12Object| {
        let (probe, rx) = guest.probe();
        assert!(crate::host::on_destroy(object, probe));
        rx
    };
    let destroyed = [observe(&fence), observe(&queries), observe(&signature), observe(&pipeline), observe(&root), observe(&queue)];
    guest.during_turn(|| drop((fence, queries, signature, pipeline, root, queue)));
    for rx in destroyed { assert_eq!(rx.try_recv().unwrap(), (true, true)); }
}

// Negative control for the device suite itself. Bypass the renderer binding
// deliberately: the native private-store callback must catch the final raw
// Release, without unwinding through COM. The Rust test guard reports it.
#[test]
#[ignore = "requires the device"]
#[should_panic(expected = "GPU release under a protected lock")]
fn device_witness_rejects_raw_destruction_under_lookup() {
    use windows::core::{IUnknown, Interface};
    let gpu = gpu();
    let resource = buffer(gpu.device(), D3D12_HEAP_TYPE_UPLOAD, 64, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
    assert!(crate::host::on_destroy(&resource, || {}));
    let lookup = crate::release_scope::Mutex::<()>::new(());
    let _guard = lookup.lock().unwrap();
    // SAFETY: transfer this fresh resource's only reference to its IUnknown prefix.
    drop(unsafe { IUnknown::from_raw(resource.into_raw()) });
}
