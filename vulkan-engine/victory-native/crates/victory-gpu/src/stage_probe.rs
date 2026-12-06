//! One console compute stage through the host path, for tools and tests:
//! the host device as the layer makes it (`crate::host::host`), the
//! stage's translation (`crate::pipeline::translate`), its host root
//! signature and compute pipeline (`HostPipeline::new`, as a title's
//! `CreateComputePipelineState` gets them), and optionally one group
//! dispatched with zeroed user data, every root view on a zeroed buffer and
//! empty descriptor heaps. Used by `victory-stage-survey` and the smoke
//! test below; nothing in the layer calls it.

use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

use crate::pipeline::host::{HostPipeline, REFUSAL, bounded_root_srvs};

/// What the translation made of the stage.
#[derive(Debug, Clone)]
pub struct Translation {
    /// The layer's shader hash (the first 16 hex digits of the
    /// container's BLAKE3, as its logs name shaders).
    pub hash: String,
    pub user_data_dwords: u32,
    /// Root CBVs, SRVs and UAVs of the translated shader.
    pub root_views: [usize; 3],
    pub threads: [u32; 3],
    pub dxil_bytes: usize,
    pub millis: f64,
}

/// One stage's way through the host path.
#[derive(Debug)]
pub struct Report {
    pub translated: Result<Translation, String>,
    /// Root signature and pipeline made (milliseconds), or why not; `None`
    /// when the stage did not translate.
    pub pipeline: Option<Result<f64, String>>,
    /// The dispatch's outcome, when one was asked for and the pipeline was
    /// made.
    pub dispatched: Option<Result<(), String>>,
}

/// The host device, made as the layer makes it; its adapter's name.
pub fn device() -> Result<String, String> {
    let host = crate::host::host().ok_or("no host Direct3D 12 device")?;
    // SAFETY: a plain query.
    let luid = unsafe { host.device.GetAdapterLuid() };
    Ok(format!("host device ready (adapter LUID {:#x}:{:#x})", luid.HighPart, luid.LowPart))
}

/// Takes `container` (a console compute stage) through the host path.
pub fn compute(container: &[u8], dispatch: bool) -> Report {
    let none = |e: String| Report { translated: Err(e), pipeline: None, dispatched: None };
    let Some(host) = crate::host::host() else {
        return none("no host Direct3D 12 device".into());
    };
    let started = Instant::now();
    let t = match crate::pipeline::translate(container) {
        Ok(t) => t,
        Err(e) => return none(e),
    };
    let info = Translation {
        hash: blake3::hash(container).to_hex()[..16].to_owned(),
        user_data_dwords: t.host.user_data_dwords(),
        root_views: [t.host.root_cbvs.len(), t.host.root_srvs.len(), t.host.root_uavs.len()],
        threads: t.threads.unwrap_or([0; 3]),
        dxil_bytes: t.host.dxil.len(),
        millis: started.elapsed().as_secs_f64() * 1000.0,
    };
    let shader = crate::pipeline::shader("compute", container);
    REFUSAL.with(|r| r.borrow_mut().take());
    let started = Instant::now();
    let made = HostPipeline::new(&[shader], None);
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    let Some(p) = made else {
        let why = REFUSAL.with(|r| r.borrow_mut().take()).unwrap_or_else(|| "no host pipeline (no reason noted)".into());
        return Report { translated: Ok(info), pipeline: Some(Err(why)), dispatched: None };
    };
    let dispatched = dispatch.then(|| run(host, &p));
    Report { translated: Ok(info), pipeline: Some(Ok(ms)), dispatched }
}

fn hr(what: &str, e: windows::core::Error) -> String {
    format!("{what}: {:#010x} {}", e.code().0 as u32, e.message())
}

/// One group of `p` with zeroed bindings; waits for it and asks whether
/// the device survived.
fn run(host: &crate::host::Host, p: &HostPipeline) -> Result<(), String> {
    use victory_shader::emit::{SLOT_FAULTS, SLOT_MEMORY, SLOT_STRIDES};
    const BYTES: u64 = 1 << 20;
    let device = &host.device;
    // SAFETY: plain object creation and recording on objects of our own,
    // which live until the list has run (`execute` waits).
    unsafe {
        let heap = |kind, n| {
            device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: n,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        };
        let views = heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 65536).map_err(|e| hr("view heap", e))?;
        let samplers = heap(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, 2048).map_err(|e| hr("sampler heap", e))?;
        let mut buffer: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: BYTES,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_UNKNOWN,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                None,
                &mut buffer,
            )
            .map_err(|e| hr("scratch buffer", e))?;
        let buffer = buffer.ok_or("no scratch buffer")?;
        let va = buffer.GetGPUVirtualAddress();
        let table = views.GetGPUDescriptorHandleForHeapStart();
        let list = host.new_list().map_err(|e| hr("host list", e))?;
        let l = &list.list;
        l.SetDescriptorHeaps(&[Some(views.clone()), Some(samplers.clone())]);
        l.SetComputeRootSignature(&p.root);
        l.SetPipelineState(&p.pso);
        for stage in &p.stages {
            if let Some((param, dwords)) = stage.user_data {
                let zeros = vec![0u32; dwords as usize];
                l.SetComputeRoot32BitConstants(param, dwords, zeros.as_ptr().cast(), 0);
            }
            for &(_, param) in &stage.root_cbvs {
                l.SetComputeRootConstantBufferView(param, va);
            }
            // As `HostPipeline::new` lays them out: the title's root views
            // are one-view tables, ours stay root descriptors.
            for &(slot, param) in &stage.root_srvs {
                if slot != SLOT_STRIDES && slot != SLOT_MEMORY && bounded_root_srvs() {
                    l.SetComputeRootDescriptorTable(param, table);
                } else {
                    l.SetComputeRootShaderResourceView(param, va);
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if slot != SLOT_FAULTS && bounded_root_srvs() {
                    l.SetComputeRootDescriptorTable(param, table);
                } else {
                    l.SetComputeRootUnorderedAccessView(param, va);
                }
            }
        }
        l.Dispatch(1, 1, 1);
        list.close();
        host.execute(&[&list]);
        device.GetDeviceRemovedReason().map_err(|e| hr("device removed after the dispatch", e))
    }
}

#[cfg(test)]
mod tests {
    /// `VICTORY_SMOKE_STAGE=<a captured *-compute.dxbc>`: the layer's own
    /// device, the stage's translation, root signature and compute
    /// pipeline, and one group dispatched on the card.
    #[test]
    #[ignore = "needs a captured console compute stage: VICTORY_SMOKE_STAGE=<file>"]
    fn a_captured_compute_stage_runs_on_the_host() {
        let path = std::env::var_os("VICTORY_SMOKE_STAGE").expect("VICTORY_SMOKE_STAGE names a stage file");
        let bytes = std::fs::read(&path).expect("the stage file");
        eprintln!("{}", super::device().expect("the host device"));
        let r = super::compute(&bytes, true);
        eprintln!("{r:#?}");
        let t = r.translated.expect("the stage translates");
        assert!(t.dxil_bytes > 0);
        r.pipeline.expect("a pipeline was asked for").expect("root signature and pipeline made");
        r.dispatched.expect("a dispatch was asked for").expect("the dispatch ran and the device lives");
    }
}
