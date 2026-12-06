//! Two console GLOBAL instructions take guest virtual addresses from root
//! constants. Encodings follow victory-shader's GPL GFX10 decoder fixtures.
use super::*;

/// # Safety
/// The caller owns the device and the XMem pages until all fences complete.
pub unsafe fn run(
    dev: Object,
    base: usize,
    serialize: Serialize,
    observer: &mut dyn Observer,
    invalid: bool,
) -> Result<()> {
    let code = [
        0x7e040200u32,
        0x7e060201,
        0x7e080202,
        0x7e0a0203, // address pairs from s0..s3
        0xdc308000,
        0x007d0002, // global_load_dword v0, v[2:3], off
        0xdc708000,
        0x007d0004, // global_store_dword v[4:5], v0, off
        0xbf810000,
    ];
    let n = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 4,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 4 << 1,
            threads: [1; 3],
        }),
        code: code.into_iter().flat_map(u32::to_le_bytes).collect(),
    };
    let bytes = container::compute(&n)?;
    let param = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: 0,
                Num32BitValues: 4,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 1,
        pParameters: &param,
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
    let pipeline = made(|o| {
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
    let allocator = made(|o| method!(dev,9,u32,*const Guid,*mut Object=>i32)(dev, 0, &IUNK, o))?;
    let queue = made(|o| {
        method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, o)
    })?;
    let fence =
        || made(|o| method!(dev,36,u64,u32,*const Guid,*mut Object=>i32)(dev, 0, 0, &IUNK, o));
    let gate = fence()?;
    let finished = fence()?;
    let src = (base + PAGE) as u64;
    let dst = (base + 3 * PAGE + 28) as u64;
    let values = [0x8f7a312cu32, 0x481c8f4e];
    unsafe {
        ptr::copy_nonoverlapping(values.as_ptr(), src as *mut u32, 2);
        (dst as *mut u32).write(0xcccccccc);
    }
    for (pass, value) in values.into_iter().enumerate() {
        let list = made(|o| {
            method!(dev,12,u32,u32,Object,Object,*const Guid,*mut Object=>i32)(
                dev,
                0,
                0,
                allocator.0,
                pipeline.0,
                &IUNK,
                o,
            )
        })?;
        let at = if invalid {
            1u64 << 39
        } else {
            src + 4 * pass as u64
        };
        let args = [at as u32, (at >> 32) as u32, dst as u32, (dst >> 32) as u32];
        method!(list.0,33,Object=>())(list.0, root.0);
        method!(list.0,39,u32,u32,*const u32,u32=>())(list.0, 0, 4, args.as_ptr(), 0);
        method!(list.0,14,u32,u32,u32=>())(list.0, 1, 1, 1);
        succeeded(method!(list.0,9,=>i32)(list.0))?;
        if pass == 0 && !invalid {
            succeeded(method!(queue.0,15,Object,u64=>i32)(queue.0, gate.0, 1))?;
        }
        method!(queue.0,10,u32,*const Object=>())(queue.0, 1, &list.0);
        if invalid {
            ensure!(
                unsafe { (dst as *const u32).read() } == 0xcccccccc,
                "invalid submission modified title memory"
            );
            return Ok(());
        }
        let read_at = if pass == 0 {
            let alias = observer.remap_output()?;
            succeeded(method!(gate.0,10,u64=>i32)(gate.0, 1))?;
            alias + 28
        } else {
            dst as usize
        };
        succeeded(method!(queue.0,14,Object,u64=>i32)(
            queue.0,
            finished.0,
            1 + pass as u64,
        ))?;
        fence_wait(finished.0, 1 + pass as u64)?;
        let got = unsafe { (read_at as *const u32).read() };
        ensure!(got == value, "GLOBAL dword {got:#x}, expected {value:#x}");
        if pass == 0 {
            ensure!(
                unsafe { (dst as *const u32).read() } == 0xcdcdcdcd,
                "GLOBAL store reached replacement page"
            );
        }
    }
    Ok(())
}
