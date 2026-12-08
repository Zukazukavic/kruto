/// Package a wave32 program with one four-DWORD root-constants parameter.
pub(crate) fn container(
    code: &[u32], vgprs: u16, slot: usize, program_version: u32, stage_data: &[u8], outputs: &[u8],
) -> Vec<u8> {
    fn write_word(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn write_qword(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    const RECORD: usize = 0x68;
    const STAGE_DATA: usize = RECORD + 0x54;
    let root_layout = STAGE_DATA + stage_data.len();
    let code_offset = root_layout + 20;

    let mut payload = vec![0; code_offset];
    write_qword(&mut payload, 0, 6);
    for slot in [0x08, 0x10, 0x18, 0x20, 0x28, 0x30, 0x48, 0x60] {
        write_qword(&mut payload, slot, 0xDEAD_BEEF_DEAD_BEEF);
    }
    write_qword(&mut payload, slot, RECORD as u64);
    write_qword(&mut payload, RECORD, code_offset as u64);
    write_qword(&mut payload, RECORD + 8, (code.len() * 4) as u64);
    write_word(&mut payload, RECORD + 0x14, 1 << 5); // Wave32.
    write_qword(&mut payload, RECORD + 0x28, root_layout as u64);
    write_word(&mut payload, RECORD + 0x38, 1);
    write_word(&mut payload, RECORD + 0x50, u32::from(vgprs));
    payload[STAGE_DATA..root_layout].copy_from_slice(stage_data);
    write_word(&mut payload, root_layout + 8, 4); // s[0:3].
    payload.extend(code.iter().flat_map(|word| word.to_le_bytes()));

    let mut fssm = b"FSSM".to_vec();
    fssm.extend(0x101_u32.to_le_bytes());
    fssm.extend((payload.len() as u64).to_le_bytes());
    fssm.extend(payload);
    let mut compressed = vec![0; zlib_rs::compress_bound(fssm.len())];
    let (packed, status) = zlib_rs::compress_slice(&mut compressed, &fssm, Default::default());
    assert_eq!(status, zlib_rs::ReturnCode::Ok);

    let dxil_part = if outputs.is_empty() { 36 } else { 40 + 8 + outputs.len().next_multiple_of(4) };
    let part_data = dxil_part + 8;
    let xdat = part_data + 24;
    let native_blob = xdat + 24;

    let mut container = vec![0; native_blob];
    container[..4].copy_from_slice(b"DXBC");
    write_word(&mut container, 20, 1); // Container version.
    write_word(&mut container, 28, if outputs.is_empty() { 1 } else { 2 });
    write_word(&mut container, 32, dxil_part as u32);
    if !outputs.is_empty() {
        write_word(&mut container, 36, 40);
        container[40..44].copy_from_slice(b"OSG1");
        write_word(&mut container, 44, outputs.len() as u32);
        container[48..48 + outputs.len()].copy_from_slice(outputs);
    }
    container[dxil_part..dxil_part + 4].copy_from_slice(b"DXIL");
    write_word(&mut container, part_data, program_version);
    container[part_data + 8..part_data + 12].copy_from_slice(b"DXIL");
    write_word(&mut container, part_data + 12, 0x106);
    container[xdat..xdat + 4].copy_from_slice(b"XDAT");
    write_word(&mut container, xdat + 4, 1);
    write_word(&mut container, xdat + 8, 0x24);
    write_word(&mut container, xdat + 12, 0x0d); // Native code.
    write_word(&mut container, xdat + 16, (native_blob - part_data) as u32);
    write_word(&mut container, xdat + 20, (24 + packed.len()) as u32);
    container.extend(b"XBCH");
    container.extend(3_u32.to_le_bytes());
    container.extend((packed.len() as u64).to_le_bytes());
    container.extend((fssm.len() as u64).to_le_bytes());
    container.extend_from_slice(packed);

    let size = container.len().next_multiple_of(4);
    container.resize(size, 0);
    write_word(&mut container, 24, size as u32);
    write_word(&mut container, dxil_part + 4, (size - part_data) as u32);
    write_word(
        &mut container,
        part_data + 4,
        ((size - part_data) / 4) as u32,
    );
    container
}
