#[path = "page_boundaries/page_boundary_input.rs"]
mod fixture;

fn shader(lds: bool) -> Vec<u8> {
    let mut code = vec![0x7e00_0200, 0x7e02_0201, 0x7e08_0202]; // address s[0:1], data s2
    code.extend(if lds {
        [0xd834_0000, 0x0000_0400] // ds_write_b32 v0, v4
    } else {
        [0xdc70_8000, 0x007d_0400] // global_store_dword v[0:1], v4
    });
    code.extend([0xbf8a_0000, 0xbf81_0000]); // s_barrier; s_endpgm
    fixture::boundary_container(&code, 5, (1 << 15) | (4 << 1), [64, 1, 1])
}

#[allow(dead_code)]
#[path = "common/switch.rs"]
mod switch;

// Golden DXIL checked with dxc -dumpbin. Both shaders keep their store
// followed by dx.op.barrier(80, 9); the fenced global shader alone uses 11.
#[test]
fn global_store_before_barrier() {
    switch::check_default("LARP_FENCE_GLOBAL_WRITES", &[], false,
        "178166f7aa0bd5851cdae78066219f31b7497b4cafa615fd7e5d9553abc7c029",
        "91afda19dd301adcc329e60e42538080a827af694d007020f9c64f4c1b73da62",
        || blake3::hash(&larp_shader::emit::translate(&shader(false)).unwrap().dxil));
}

#[test]
fn lds_store_before_barrier() {
    let original = "dce68ef9349f02efeb1ae15250a7f823af7a8600d535a02d320e377a49ccab27";
    switch::check_default("LARP_FENCE_GLOBAL_WRITES", &[], false, original, original,
        || blake3::hash(&larp_shader::emit::translate(&shader(true)).unwrap().dxil));
}
