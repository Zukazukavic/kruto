// Inverse source hunks for the byte-identical fence-off translator.
&[
    // crates/larp-shader/src/emit/lower.rs
    (764942, "962a81c6d6f0403a5294c7e647429d11168dea060c99e3d5256f9f51ef19e5bb", &[
        (14220, 14543, ""),
        (17074, 17522, ""),
        (161905, 161977, "            writes_uavs: fixed.writes_uavs,\n"),
    ]),
    // crates/larp-shader/src/emit/mod.rs
    (77992, "7c726d6bdb0436ac112c2fb1b78bbde615e6f4e18c2c33a97d2387744c89c0a6", &[
        (6987, 7091, "pub use lower::{nv_cbuffer_row, precise_rcp, set_host_nvidia, with_original_rows};\n"),
    ]),
    // crates/larp-gpu/src/shader_cache.rs
    (20059, "e93f7a31abd0c1f3ba8e2772a391ff8c65dbcd2fa77f30bfed4e2817ea435a41", &[
        (2902, 3020, "    build_key_for_modes(coherent, nv_row, larp_shader::emit::precise_rcp())\n"),
        (3023, 3137, "fn build_key_for_modes(coherent: bool, nv_row: Option<bool>, precise_rcp: bool) -> [u8; 32] {\n"),
        (3411, 3572, "    source_compat::feed(&mut hash, nv_row.is_some(), precise_rcp);\n"),
    ]),
]
