//! A queue stops inside its list. A different queue writes the word it waits for.
use super::*;

/// # Safety
/// The client owns the console device and PAGES live guest pages for this run.
pub unsafe fn run(dev: Object, base: usize, newer: bool) -> Result<()> {
    let shift = usize::from(newer) * 2;
    let make_queue = || {
        made(|o| method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, o))
    };
    let consumer = make_queue()?;
    let producer = make_queue()?;
    let fence =
        || made(|o| method!(dev,36,u64,u32,*const Guid,*mut Object=>i32)(dev, 0, 0, &IUNK, o));
    let stopped = fence()?;
    let step = fence()?;
    let allocator = made(|o| method!(dev,9,u32,*const Guid,*mut Object=>i32)(dev, 0, &IUNK, o))?;
    let list = || {
        made(|o| {
            method!(dev,12,u32,u32,Object,Object,*const Guid,*mut Object=>i32)(
                dev,
                0,
                0,
                allocator.0,
                ptr::null(),
                &IUNK,
                o,
            )
        })
    };
    let submit = |q: Object, l: Object| -> Result<()> {
        succeeded(method!(l,9,=>i32)(l))?;
        method!(q,10,u32,*const Object=>())(q, 1, &l);
        Ok(())
    };
    let write32 = |l, value, at| method!(l,69+shift,u64,u32,u32,u32=>())(l, at, value, 0, 0);
    let write64 = |l, value, at| method!(l,70+shift,u64,u64,u32,u32=>())(l, at, value, 0, 0);
    let signal = |q, f, v| succeeded(method!(q,14+shift,Object,u64=>i32)(q, f, v));
    let early = (base + PAGE) as u64;
    let gate = (base + 3 * PAGE) as u64;
    let src = (base + 5 * PAGE) as u64;
    let dst = (base + 6 * PAGE) as u64;
    let read = |at: u64| unsafe { ptr::read_volatile(at as *const u64) };
    let wanted = 0x0213_a4b5_c6d7_e8f9u64;
    let payload = 0x0274_f304_1b98_ac1cu64;
    let sentinel = 0xaaaa_aaaa_aaaa_aaaau64;
    unsafe {
        (src as *mut u64).write(payload);
        (dst as *mut u64).write(sentinel);
        (early as *mut u64).write(sentinel);
        (gate as *mut u64).write(0);
    }
    let c = list()?;
    let l = c.0;
    write32(l, 0x12345678, early);
    method!(l,72+shift,u64,u32,u64=>())(l, gate, 3, wanted);
    method!(l,60+shift,u64,u64,u64,u32=>())(l, dst, src, 8, 0);
    // The narrow comparison ignores the high bits of the reference.
    method!(l,71+shift,u64,u32,u64=>())(l, gate, 3, wanted ^ 0xff00_0000_0000_0000);
    write32(l, 0x1865_013f, early);
    submit(consumer.0, l)?;
    signal(consumer.0, stopped.0, 1)?;
    for (i, value) in [wanted ^ (1 << 36), wanted].into_iter().enumerate() {
        let p = list()?;
        write64(p.0, value, gate);
        submit(producer.0, p.0)?;
        signal(producer.0, step.0, 1 + i as u64)?;
        fence_wait(step.0, 1 + i as u64)?;
        ensure!(read(gate) == value, "producer wrote the wrong word");
        if i == 0 {
            ensure!(
                read(early) == 0xaaaa_aaaa_1234_5678 && read(dst) == sentinel,
                "work crossed an unmet memory comparison"
            );
            ensure!(
                method!(stopped.0,8,=>u64)(stopped.0) == 0,
                "consumer fence was signalled early"
            );
        }
    }
    succeeded(method!(stopped.0,9,u64,*mut c_void=>i32)(
        stopped.0,
        1,
        ptr::null_mut(),
    ))?;
    ensure!(
        read(dst) == payload && read(early) == 0xaaaa_aaaa_1865_013f,
        "consumer did not resume correctly"
    );
    Ok(())
}
