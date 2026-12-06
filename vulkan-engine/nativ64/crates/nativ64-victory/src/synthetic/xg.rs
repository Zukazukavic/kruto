use super::*;
use crate::xg::{slot, ResourceDesc, This};

pub(super) fn run(base: usize, lookup: Resolver) -> Result<()> {
    let export = lookup("xg_xs", "XGCreateTextureComputer").context("no XG computer")?;
    let create: unsafe extern "win64" fn(*const ResourceDesc, *mut This) -> i32 =
        unsafe { std::mem::transmute(export.addr) };
    let desc = ResourceDesc {
        dimension: 3,
        width: 128,
        height: 128,
        depth_or_array: 1,
        mips: 1,
        format: 28,
        samples: 1,
        flags: 1,
        ..Default::default()
    };
    let mut c = ptr::null_mut();
    ensure!(unsafe { create(&desc, &mut c) } == 0 && !c.is_null());
    let table = unsafe { *c.cast::<*const usize>() };
    let release: slot::Release = unsafe { std::mem::transmute(*table.add(1)) };
    let check = || -> Result<()> {
        let size: unsafe extern "win64" fn(This) -> u64 =
            unsafe { std::mem::transmute(*table.add(3)) };
        let align: unsafe extern "win64" fn(This) -> u64 =
            unsafe { std::mem::transmute(*table.add(4)) };
        ensure!(unsafe { size(c) } == PAGE as u64 && unsafe { align(c) } == PAGE as u64);
        let element: slot::ElementOffset = unsafe { std::mem::transmute(*table.add(6)) };
        let put: slot::CopyInto = unsafe { std::mem::transmute(*table.add(8)) };
        let get: slot::CopyFrom = unsafe { std::mem::transmute(*table.add(9)) };
        let array = (base + 0x1100) as *mut u8;
        let mask = if nativ64::console::current() == nativ64::console::Model::SeriesS {
            0xe700
        } else {
            0x9f00
        };
        let bias = array as usize & mask;
        for seed in [0x7d, 0xb3] {
            let mut linear = (0..PAGE)
                .map(|n| ((n >> 4) as u8).wrapping_mul(17) ^ n as u8 ^ seed)
                .collect::<Vec<_>>();
            ensure!(unsafe { put(c, array, 0, 0, linear.as_ptr(), 512, PAGE as u32) } == 0);
            for (x, y) in [(0, 0), (99, 37), (127, 127)] {
                let mut bit = 99;
                let off = unsafe { element(c, 0, 0, x as u64, y, 0, 0, &mut bit) } as usize;
                ensure!(bit == 0 && off + 4 <= PAGE);
                let packed = unsafe { std::slice::from_raw_parts(array.add(off ^ bias), 4) };
                let at = 4 * (x as usize + y as usize * 128);
                ensure!(
                    packed == &linear[at..at + 4],
                    "XG wrote the wrong texel ({x},{y})"
                );
            }
            unsafe {
                array.add(bias).write(seed ^ 0xee);
            }
            linear[0] = seed ^ 0xee;
            let mut copy = vec![0; PAGE];
            ensure!(
                unsafe { get(c, copy.as_mut_ptr(), 0, 0, 0, array, 512, PAGE as u32) } == 0
                    && copy == linear
            );
        }
        Ok(())
    };
    let result = check();
    unsafe {
        release(c);
    }
    result
}
