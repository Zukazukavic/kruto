// Exact inverse edits for the reviewed source versions (see source_compat).
&[
    // crates/larp-shader/src/emit/lower.rs
    (747964, "bb465d48407043b0de19e4d6be8b1aeef727163d323ce1c5e139b98e008aad1a", &[
        (103087, 103352, ""),
        (242311, 244909, ""),
        (508833, 509215, "                // shortcut: the hardware reciprocal is approximate (1 ULP); this divides.\n"),
        (509370, 509450, ""),
        (724498, 727721, ""),
    ]),
    // crates/larp-shader/src/emit/mod.rs
    (76680, "a8832428043895bb1893f88854a271454d9ee7cf40451097c6f0df54516de57b", &[
        (6987, 7070, "pub use lower::{nv_cbuffer_row, set_host_nvidia, with_original_rows};\n"),
    ]),
    // crates/larp-gpu/src/shader_cache.rs
    (19687, "6c7801becb8a131e1ee5fcc2c7189b27e31711a157cc4829b4a14abbd2c59ecc", &[
        (2902, 3075, ""),
        (3349, 3487, "    source_compat::feed(&mut hash, nv_row.is_some());\n"),
    ]),
]
