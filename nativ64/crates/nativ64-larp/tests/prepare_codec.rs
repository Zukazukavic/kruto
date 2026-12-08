//! A VSH1 entry independent of either writer: pin field order, widths and list lengths.
use larp_shader::emit::{HostShader, StaticSampler, UserData};
use larp_shader::resource::RootIndexedView;
use larp_shader::{HwStage, RootType};
use nativ64_larp::prepare;

#[test]
fn prepared_and_runtime_vsh1_entries_are_interchangeable() {
    let shader = HostShader {
        stage: HwStage::Cs, dxil: vec![0xaa, 0xbb],
        user_data: vec![UserData { index: 17, slot: 2, root: RootType::Table, dword: 6 }],
        samplers: vec![[1, 2, 3, 4]],
        static_samplers: vec![StaticSampler { filter: 5, address: [6, 7, 8], mip_lod_bias: -1.,
            max_anisotropy: 9, comparison: 10, border: 11, min_lod: 0., max_lod: 2. }],
        root_cbvs: vec![12], root_srvs: vec![13, 14], root_uavs: vec![15],
        root_indexed_views: vec![RootIndexedView { table_slot: 16, constant_slot: 17, constant_dword: 18,
            byte_offset: 19, shift: 2 }], half_views: vec![(20, 21)], half_accesses: 22,
        lds_meetings: [23, 24], constant_reads: vec![(25, 26, 27, 28)], slot_views: vec![(29, 30)],
    };
    fn words(buf: &mut Vec<u8>, values: &[u32]) {
        buf.extend(values.iter().flat_map(|v| v.to_le_bytes()));
    }
    let mut bytes = b"VSH1".to_vec();
    words(&mut bytes, &[7, 2]);
    bytes.extend([0xaa, 0xbb]);
    words(&mut bytes, &[1, 17, 2, 2, 6, 1, 1, 2, 3, 4, 1, 5, 6, 7, 8, 0xbf800000, 9, 10, 11, 0, 0x40000000]);
    for list in [&[12u8][..], &[13, 14], &[15]] {
        words(&mut bytes, &[list.len() as u32]);
        bytes.extend(list);
    }
    words(&mut bytes, &[1, 16, 17, 18, 19, 2, 1, 20, 21, 22, 23, 24, 1, 25, 26, 27, 28, 1, 29, 30]);
    assert_eq!(prepare::encode(&shader), bytes);
    assert_eq!(larp_gpu::shader_cache::decode(&bytes).unwrap(), shader);
    assert_eq!(prepare::decode(&larp_gpu::shader_cache::encode(&shader)).unwrap(), shader);
    for n in 0..bytes.len() {
        assert!(prepare::decode(&bytes[..n]).is_none());
    }
    bytes.push(0);
    assert!(prepare::decode(&bytes).is_none());
}
