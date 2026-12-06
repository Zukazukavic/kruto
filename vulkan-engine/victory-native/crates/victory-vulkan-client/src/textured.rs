//! A vertex constant scales the input X coordinate. The pixel stage samples a
//! different table from the dependent compute stage and takes alpha from its
//! own user-data bank. Both stages see the same console root slots.
use super::*;
fn param(root: RootType, slot: u8, user_data: u8, sgprs: u32) -> RootParam {
    RootParam {
        root,
        slot,
        user_data,
        sgprs,
        base_register: 0,
        table_offset_dwords: 0,
    }
}
pub(super) fn shaders() -> Result<(Vec<u8>, Vec<u8>)> {
    let mut vs = NativeProgram {
        stage: HwStage::Vs,
        wave64: false,
        vgprs: 8,
        layout: vec![param(RootType::Constants, 2, 0, 2)],
        used: vec![],
        io: StageIo::Vs {
            inputs: vec![VsInput {
                usage: Usage::Generic,
                row: 0,
                mask: 15,
                vgpr: 4,
            }],
            outputs: vec![],
        },
        code: vec![],
    };
    vs.code = [0x1008_0800u32, 0xF800_08CF, 0x0706_0504, 0xBF81_0000]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let input = signature(&[("POSITION", 0, 0)]);
    let output = signature(&[("SV_Position", 0, 1)]);
    let vertex = container::shader(&vs, &[(FourCC::ISG1, &input), (FourCC::OSG1, &output)])?;
    let used = |kind, slot, user_data, dwords| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords,
        user_data,
        slot,
    };
    let mut ps = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 16,
        layout: vec![
            param(RootType::Table, 0, 0, 1),
            param(RootType::Table, 1, 2, 1),
            param(RootType::Constants, 2, 4, 2),
        ],
        used: vec![
            used(ResourceType::Srv, 0, 0, 8),
            used(ResourceType::Sampler, 1, 2, 4),
        ],
        io: StageIo::Ps {
            inputs: vec![],
            input_addr: 0,
            db_shader_control: 0,
            patches: vec![],
        },
        code: vec![],
    };
    ps.code = [
        0xBE81_0380u32,
        0xBE83_0380,
        0xF40C_0400,
        0xFA00_0000,
        0xF408_0601,
        0xFA00_0000,
        0x7E00_02FF,
        0.25f32.to_bits(),
        0x7E02_02FF,
        0.25f32.to_bits(),
        0xF000_0F08 | (0x27 << 18),
        0x00C4_0A00,
        0x7E02_0280,
        0x7E04_0205,
        0xF800_180F,
        0x0201_010c,
        0xBF81_0000,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let pixel = container::shader(&ps, &[(FourCC::OSG1, &signature(&[("SV_Target", 0, 64)]))])?;
    Ok((vertex, pixel))
}
