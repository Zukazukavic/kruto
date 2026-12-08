//! Synthetic console compute container for the page-directory tests.

#[path = "../common/container.rs"]
mod fixture;

/// Packages GFX10 instructions and one four-DWORD root-constants parameter
/// (input and output guest addresses) using the layouts in `native.rs`.
pub(crate) fn boundary_container(
    code: &[u32],
    vgprs: u16,
    rsrc2: u32,
    threads: [u32; 3],
) -> Vec<u8> {
    let mut stage = [0; 0x34];
    stage[0x24..0x28].copy_from_slice(&rsrc2.to_le_bytes());
    for (field, size) in stage[0x28..].chunks_exact_mut(4).zip(threads) {
        field.copy_from_slice(&size.to_le_bytes());
    }
    fixture::container(code, vgprs, 0x60, 0x50066, &stage, &[])
}
