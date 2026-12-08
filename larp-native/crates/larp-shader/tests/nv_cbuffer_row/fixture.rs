#[path = "../common/container.rs"]
mod fixture;
#[path = "../common/switch.rs"]
mod switch;

// A pixel shader that exports root constant s0 to its render target.
pub fn container() -> Vec<u8> {
    const PATCH_BYTES: usize = 4 + 10 * 10 * 4;
    let mut stage = vec![0; 0x14c + 8 * PATCH_BYTES];
    for patch in stage[0x14c..].chunks_exact_mut(PATCH_BYTES) {
        patch[..4].copy_from_slice(&u32::MAX.to_le_bytes()); // No export patch.
    }
    // One OSG1 row: SV_Target0.x, float32, register 0.
    let mut outputs: Vec<u8> = [1u32, 8, 0, 40, 0, 64, 3, 0, 1, 0]
        .into_iter().flat_map(u32::to_le_bytes).collect();
    outputs.extend_from_slice(b"SV_Target\0");
    fixture::container(&[
        0x7e00_0200,              // v_mov_b32 v0, s0
        0xf800_1801, 0x0000_0000, // exp mrt0 v0, off, off, off done vm
        0xbf81_0000,              // s_endpgm
    ], 1, 0x30, 0x66, &stage, &outputs)
}

/// Digests from 4975561c with the row switch unset and set to `1`, respectively.
pub fn check_modes(off: &str, on: &str, digest: impl FnOnce() -> blake3::Hash) {
    switch::check_modes("LARP_NV_CBUFFER_ROW", &[], off, on, || {
        larp_shader::emit::set_host_nvidia(true);
        digest()
    });
}
