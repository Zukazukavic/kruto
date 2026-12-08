#[path = "precise_rcp/fixture.rs"]
mod rcp;

#[test]
fn reciprocal_translation_bytes() {
    rcp::check_modes(
        "11fab4ecb640f0c3cbb15dbc05e6d0519fbb308157a1b47d81f8a0d830da1930",
        "cf46aa15107942da4b2bb1c8037a4e2818001f0b33ecac80582cab53b4857f32",
        || blake3::hash(&larp_shader::emit::translate(&rcp::container()).unwrap().dxil),
    );
}
