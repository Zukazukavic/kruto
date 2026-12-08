use super::*;

// A multi-draw must keep its GPU-written arguments and count at the original
// draw point, not at recording or prefix-upload time. Only active records are
// read, and the original count buffer is still used by ExecuteIndirect.
const PACK: &str = r#"
cbuffer Words : register(b0) { uint stride, roots, tail, first, n, srcBias, dstBias, countWord; };
StructuredBuffer<uint> header : register(t0);
StructuredBuffer<uint> args : register(t1);
StructuredBuffer<uint> counts : register(t2);
RWStructuredBuffer<uint> result : register(u0);
[numthreads(64,1,1)] void main(uint i : SV_DispatchThreadID) {
    if (i >= n) return;
    if ((countWord & 4) != 0 && first + i >= counts[countWord & 3]) return;
    uint dst = dstBias + i * (roots + tail);
    for (uint j = 0; j < roots; ++j) result[dst+j] = header[j];
    for (uint k = 0; k < tail; ++k) result[dst+roots+k] = args[srcBias+i*stride+k];
}"#;

pub(crate) fn record(
    list: &HostList,
    header: &ID3D12Resource,
    src: &ID3D12Resource,
    at: u64,
    stride: u32,
    dst: &ID3D12Resource,
    head_bytes: u32,
    tail_bytes: u32,
    max: u32,
    count: Option<(&ID3D12Resource, u64)>,
) -> Option<()> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    let pass = PASS
        .get_or_init(|| {
            pass(
                &host()?.device,
                "graphics trace arguments",
                PACK,
                &RootShape {
                    constants: 8,
                    srvs: 3,
                    uavs: 1,
                    extra_srv: false,
                },
            )
        })
        .as_ref()?;
    if stride < tail_bytes || stride % 4 != 0 || at % 4 != 0 {
        return None;
    }
    let output_stride = head_bytes + tail_bytes;
    pass.bind(list);
    unsafe {
        let l = &list.list;
        let header_gpu = header.GetGPUVirtualAddress();
        let count = count.map(|(b, off)| b.GetGPUVirtualAddress() + off);
        l.SetComputeRootShaderResourceView(1, header_gpu);
        l.SetComputeRootShaderResourceView(3, count.unwrap_or(header_gpu) & !15);
        let mut first = 0;
        while first < max {
            // Bound both the dispatch and its uint indices; rebase each root
            // on a 16-byte boundary even for a four-byte guest offset.
            let n = (max - first)
                .min(65535 * 64)
                .min((u32::MAX - 16) / (stride.max(output_stride) / 4));
            let from = src.GetGPUVirtualAddress() + at + u64::from(first) * u64::from(stride);
            let into = dst.GetGPUVirtualAddress() + u64::from(first) * u64::from(output_stride);
            let bias = |v: u64| ((v & 15) / 4) as u32;
            let words = [
                stride / 4,
                head_bytes / 4,
                tail_bytes / 4,
                first,
                n,
                bias(from),
                bias(into),
                count.map_or(0, |v| 4 | bias(v)),
            ];
            l.SetComputeRoot32BitConstants(0, 8, words.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(2, from & !15);
            l.SetComputeRootUnorderedAccessView(4, into & !15);
            l.Dispatch(n.div_ceil(64), 1, 1);
            first += n;
        }
        l.ResourceBarrier(&[
            transition(
                dst,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            ),
            transition(
                header,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ),
        ]);
    }
    Some(())
}
