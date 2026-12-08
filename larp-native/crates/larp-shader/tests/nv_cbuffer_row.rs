#[path = "nv_cbuffer_row/fixture.rs"]
mod row;

#[test]
fn pixel_row_translation_bytes() {
    row::check_modes(
        "f964d16d1fbf171dc310b67a123fe06de5c78763fc5e08ac331d8d9d5f15fb76",
        "91dc68eff903242e4c4d78e2312ee74f9bce8a12e26d0b0316a831286d0f8a93",
        || blake3::hash(&larp_shader::emit::translate(&row::container()).unwrap().dxil),
    );
}
