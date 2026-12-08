#[path = "../page_boundaries/page_boundary_input.rs"]
mod fixture;

// A live reciprocal of a root constant, stored through another root address.
pub fn container() -> Vec<u8> {
    fixture::boundary_container(&[
        0x7e00_0200, 0x7e02_0201, // v_mov_b32 v[0:1], s[0:1] (address)
        0x7e08_5402,              // v_rcp_f32 v4, s2
        0xdc70_8000, 0x007d_0400, // global_store_dword at v[0:1], v4
        0xbf81_0000,              // s_endpgm
    ], 5, 4 << 1, [1; 3])
}

#[path = "../common/switch.rs"]
mod switch;

pub fn check_modes(off: &str, on: &str, digest: impl FnOnce() -> blake3::Hash) {
    // These 2e04caf7 digests predate the change to the row default.
    switch::check_modes("LARP_PRECISE_RCP", &[("LARP_NV_CBUFFER_ROW", "0")], off, on, digest);
}
