//! Program and binding metadata from the GPL victory-vulkan root/table compute fixture.
//! The client here reaches it exclusively through console imports and COM.
//!
//! With `cbv`, table entry 0 is a constant buffer view instead of a shader resource view (the
//! program reads it with the same `s_buffer_load`): table 0 holds one over the first input,
//! table 1 a null one (`CreateConstantBufferView` without a description), whose reads are
//! zeros.
use super::*;
fn program(cbv: bool) -> Result<Vec<u8>> {
    let mut words = vec![
        0x8811_FF0B,
        0x0010_0000, // s17 = high address with stride bits
        0xBE90_030A,
        0xBE92_03C1,
        0xBE93_03FF,
        0x1101_4FAC, // complete s[16:19] around s[10:11]
        0xBE85_0380, // high dword of the heap offset
        0xF408_0202,
        0xFA00_0000, // SRV at table + 0
        0xF408_0302,
        0xFA00_0020, // UAV at table + 32
        0xF428_0608,
        0x0000_0000, // s[24:27] = root buffer at byte s0
        0xF428_0704,
        0x0200_0000, // s[28:31] = table buffer at byte s1
    ];
    for i in 0..8 {
        words.push(0x7E02_0200 | (24 + i)); // v1 = s[24+i]
        words.extend([0xE070_0000 | (4 * i), 0x8003_0100]); // store v1 to the table UAV
    }
    words.push(0xBF81_0000u32);
    let param = |root, sgprs, user_data, slot| RootParam {
        root,
        sgprs,
        user_data,
        slot,
        table_offset_dwords: 0,
        base_register: 0,
    };
    let used = |kind, root, at, user_data, slot| UsedResource {
        kind,
        root,
        table_offset_dwords: at,
        lower_bound: 0,
        stride: 4,
        dwords: 4,
        user_data,
        slot,
    };
    let n = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 4,
        layout: vec![
            param(RootType::Constants, 4, 0, 0),
            param(RootType::Table, 1, 4, 1),
            param(RootType::Descriptor, 2, 10, 2),
        ],
        used: vec![
            used(
                if cbv { ResourceType::Cbv } else { ResourceType::Srv },
                RootType::Table,
                0,
                4,
                1,
            ),
            used(ResourceType::Uav, RootType::Table, 8, 4, 1),
            used(ResourceType::Srv, RootType::Descriptor, 0, 10, 2),
        ],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 12 << 1,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    container::compute(&n)
}

/// # Safety
/// The console device, serialization entry and PAGES guest pages remain live until the last fence.
pub unsafe fn run(
    dev: Object,
    base: usize,
    serialize: Serialize,
    wrong_type: bool,
    cbv: bool,
) -> Result<Vec<u8>> {
    let addr = |i: usize| (base + i * PAGE) as u64;
    let range = |kind, offset| D3D12_DESCRIPTOR_RANGE {
        RangeType: kind,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: offset,
    };
    let ranges = [
        range(
            if cbv {
                D3D12_DESCRIPTOR_RANGE_TYPE_CBV
            } else {
                D3D12_DESCRIPTOR_RANGE_TYPE_SRV
            },
            0,
        ),
        range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1),
    ];
    let param = |kind, data| D3D12_ROOT_PARAMETER {
        ParameterType: kind,
        Anonymous: data,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let params = [
        param(
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
        ),
        param(
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 2,
                    pDescriptorRanges: ranges.as_ptr(),
                },
            },
        ),
        param(
            D3D12_ROOT_PARAMETER_TYPE_SRV,
            D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    ShaderRegister: 2,
                    RegisterSpace: 1,
                },
            },
        ),
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 3,
        pParameters: params.as_ptr(),
        ..Default::default()
    };
    let blob = made(|o| serialize((&raw const desc).cast(), 1, o, ptr::null_mut()))?;
    let root = made(|o| {
        method!(dev,16,u32,*const u8,usize,*const Guid,*mut Object=>i32)(
            dev,
            0,
            method!(blob.0,3,=>*const u8)(blob.0),
            method!(blob.0,4,=>usize)(blob.0),
            &IUNK,
            o,
        )
    })?;
    let bytes = program(cbv)?;
    let mut stream = Stream(vec![]);
    stream.put(0, 8, root.0);
    stream.put(
        6,
        8,
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        },
    );
    let pso = made(|o| {
        method!(dev,86,*const StreamDesc,*const Guid,*mut Object=>i32)(
            dev,
            &StreamDesc {
                len: stream.0.len() * 8,
                data: stream.0.as_ptr(),
            },
            &IUNK,
            o,
        )
    })?;
    let buffer = |i, output| {
        let d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Flags: D3D12_RESOURCE_FLAGS(if output { 4 } else { 0 }),
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        made(|o| {
            method!(dev,133,u64,*const D3D12_RESOURCE_DESC,u32,*const c_void,*const Guid,*mut Object=>i32)(
                dev,
                addr(i),
                &d,
                0,
                ptr::null(),
                &IUNK,
                o,
            )
        })
    };
    let _root_buffer = buffer(0, false)?;
    let _other = buffer(1, false)?;
    let input = [buffer(2, false)?, buffer(3, false)?];
    let output = [buffer(4, true)?, buffer(5, true)?];
    let pattern = |which: usize, word: usize| {
        0x1d076e41u32.wrapping_mul(which as u32 + 1) ^ (word as u32).wrapping_mul(0xad6d5407)
    };
    for i in 0..4 {
        for j in 0..16 {
            unsafe {
                (addr(i) as *mut u32).add(j).write(pattern(i, j));
            }
        }
    }
    let handle = addr(7);
    let d = PlacedHeap {
        desc: [0, 4, 1, 0],
        at: handle,
        size: 128,
    };
    let heap = made(|o| {
        method!(dev,14,*const PlacedHeap,*const Guid,*mut Object=>i32)(dev, &d, &IUNK, o)
    })?;
    for i in 0..2 {
        let mut srv = [0; 10];
        srv[..3].copy_from_slice(&[39, 1, 5768]);
        srv[6] = 16;
        srv[8] = 1;
        let mut uav = [0; 10];
        uav[0] = 39;
        uav[1] = 1;
        uav[4] = 16;
        uav[8] = 1;
        if !cbv {
            method!(dev,18,Object,*const [u32;10],u64=>())(
                dev,
                input[i].0,
                &srv,
                handle + 64 * i as u64,
            );
        } else if i == 0 {
            // Over the first input's page: 256 bytes, the view's unit.
            let at = addr(2);
            let desc = [at as u32, (at >> 32) as u32, 256, 0];
            method!(dev,17,*const [u32;4],u64=>())(dev, &desc, handle);
        } else {
            method!(dev,17,*const [u32;4],u64=>())(dev, ptr::null(), handle + 64);
        }
        method!(dev,19,Object,Object,*const [u32;10],u64=>())(
            dev,
            output[i].0,
            ptr::null(),
            &uav,
            handle + 64 * i as u64 + 32,
        );
    }
    let a = made(|o| method!(dev,9,u32,*const Guid,*mut Object=>i32)(dev, 0, &IUNK, o))?;
    let q = made(|o| {
        method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, o)
    })?;
    let f = made(|o| method!(dev,36,u64,u32,*const Guid,*mut Object=>i32)(dev, 0, 0, &IUNK, o))?;
    let mut result = vec![];
    for (i, (root_page, table, offset)) in [(0, 0, 4), (1, 0, 4), (1, 1, 4), (1, 1, 12)]
        .into_iter()
        .enumerate()
    {
        for n in [4, 5] {
            unsafe {
                ptr::write_bytes(addr(n) as *mut u8, 0xcd, 64);
            }
        }
        let list = made(|o| {
            method!(dev,12,u32,u32,Object,Object,*const Guid,*mut Object=>i32)(
                dev, 0, 0, a.0, pso.0, &IUNK, o,
            )
        })?;
        let l = list.0;
        method!(l,33,Object=>())(l, root.0);
        method!(l,32,u32,*const Object=>())(l, 1, &heap.0);
        method!(l,39,u32,u32,*const u32,u32=>())(l, 0, 4, [offset as u32, 8, 0, 0].as_ptr(), 0);
        method!(l,35,u32,u64=>())(l, 1, handle + 64 * table as u64);
        method!(l,if wrong_type{41}else{43},u32,u64=>())(l, 2, addr(root_page));
        if wrong_type {
            return Ok(vec![]);
        }
        method!(l,14,u32,u32,u32=>())(l, 1, 1, 1);
        succeeded(method!(l,9,=>i32)(l))?;
        method!(q.0,10,u32,*const Object=>())(q.0, 1, &l);
        succeeded(method!(q.0,14,Object,u64=>i32)(q.0, f.0, i as u64 + 1))?;
        fence_wait(f.0, i as u64 + 1)?;
        let want = (0..4)
            .map(|j| pattern(root_page, offset / 4 + j))
            .chain((2..6).map(|j| if cbv && table == 1 { 0 } else { pattern(2 + table, j) }))
            .collect::<Vec<_>>();
        let actual = unsafe { std::slice::from_raw_parts(addr(4 + table) as *const u32, 8) };
        ensure!(
            actual == want,
            "root/table/constants pass {i}: {actual:x?} vs {want:x?}"
        );
        ensure!(
            unsafe { std::slice::from_raw_parts(addr(5 - table) as *const u32, 8) }
                == [0xcdcdcdcdu32; 8],
            "unselected output was written"
        );
        result.extend(actual.iter().flat_map(|v| v.to_le_bytes()));
    }
    Ok(result)
}
