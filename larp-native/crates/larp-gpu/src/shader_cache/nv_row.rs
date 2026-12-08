// Exact inverse edits for the reviewed source versions (see source_compat).
&[
    // crates/larp-shader/src/emit/bitcode.rs
    (69872, "b25fbccfdfb37c369ce5ec8d88c483ff71907a3bc95a6de46c4bff0451605801", &[
        (12096, 13015, ""),
    ]),
    // crates/larp-shader/src/emit/buffer_tests.rs
    (71574, "545882720b7f4f3ca4df7cb3fd3ae1b838e7c1180687b5333cfa1bcf9b2e3837", &[
        (26092, 26167, ""),
        (62637, 62708, ""),
    ]),
    // crates/larp-shader/src/emit/lower.rs
    (739011, "42143ab13daf9786faca35b82094b570b562d89cc84e39d0bab40545d9146323", &[
        (2258, 2508, ""),
        (27043, 27218, ""),
        (102313, 103406, ""),
        (156882, 156949, ""),
        (191912, 192025, ""),
        (192245, 192293, ""),
        (209621, 210287, ""),
        (721434, 721573, ""),
        (724423, 724460, "        let lowered = super::lower(&super::Parts {\n"),
        (724714, 729513, "        .expect(\"lower\");\n        lowered.dxil\n"),
    ]),
    // crates/larp-shader/src/emit/lower/perm.rs
    (38352, "7ee2e6481b4dd8ef4441ba38f03fa46709ffbab67f1ab9d0e155acee587049cf", &[
        (24697, 24776, ""),
    ]),
    // crates/larp-shader/src/emit/mod.rs
    (76647, "917ce22ac577bd0bca1a651dc8bf8f507b1b386a1531016d97b2a63f35b957a7", &[
        (6987, 7064, ""),
    ]),
    // crates/larp-shader/src/emit/shader.rs
    (64670, "772220e3e6f975528b50ea205f511f72e3bdc6dac5180dc8e45faffccd5a78de", &[
        (11764, 12363, ""),
    ]),
    // crates/larp-gpu/src/shader_cache.rs
    (18570, "7434bae4a52fa1993753d0031a2fcd5b82c1e25679b45c4a8e1634e8d93f4e01", &[
        (882, 902, ""),
        (2728, 2829, "    build_key_with(larp_shader::emit::coherent_views_enabled())\n"),
        (2832, 2902, "fn build_key_with(coherent: bool) -> [u8; 32] {\n"),
        (3176, 3354, "    for source in larp_shader::sources().iter().copied().chain([include_str!(\"shader_cache.rs\")]) {\n        hash.update(&(source.len() as u64).to_le_bytes());\n        hash.update(source.as_bytes());\n"),
        (5912, 6248, "    assert_ne!(build_key_with(true), build_key_with(false));\n"),
    ]),
]
