use super::*;
use crate::object::{E_INVALIDARG, E_NOTIMPL};
use crate::vulkan::{
    diag::{self, Command as Site, Work},
    healthy, poison, runtime,
};
pub(super) fn next_id() -> u64 {
    static ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
fn id(q: This) -> u64 {
    unsafe { (*q.cast::<Queue>()).direct_id }
}
pub(super) fn object() -> Object {
    if crate::device::newer() {
        Object::new(&NEWER)
    } else {
        Object::new(&OLD)
    }
}
extern "win64" fn execute(q: This, n: u32, lists: *const This) {
    submit(q, n, lists, 0);
}
/// Where a queue call happens, for the diagnostics ([`crate::vulkan::diag`]).
fn site(q: This, command: Site, token: u64) -> diag::Scope {
    let queue = id(q);
    diag::scope(|s| {
        s.queue = Some(queue);
        s.token = token;
        s.command = Some(command);
        s.pipeline = None;
    })
}
fn submit(q: This, n: u32, lists: *const This, token: u64) {
    let _site = site(q, Site::Execute, token);
    if n == 0 {
        return;
    }
    if !healthy() {
        // Attempted and never retained: the queue has stopped.
        if !lists.is_null() {
            for &list in unsafe { std::slice::from_raw_parts(lists, n as usize) } {
                if !list.is_null()
                    && let Ok((ops, omitted)) = crate::list::vulkan::commands(list)
                {
                    attempted(&ops, omitted);
                }
            }
        }
        return;
    }
    if lists.is_null() {
        poison("null-submit-array");
        return;
    }
    let mut commands = Vec::new();
    for &list in unsafe { std::slice::from_raw_parts(lists, n as usize) } {
        if list.is_null() {
            poison("null-list");
            return;
        }
        match crate::list::vulkan::commands(list) {
            Ok((ops, omitted)) => {
                attempted(&ops, omitted);
                commands.extend(ops);
            }
            Err(e) => {
                crate::vulkan::poison_error("execute", &e);
                return;
            }
        }
    }
    if let Err(e) = runtime::submit(id(q), commands, token) {
        crate::vulkan::poison_error("execute", &e);
    }
}
/// The draws and dispatches of an executed list, and those left out while it was recorded.
fn attempted(ops: &[crate::vulkan::commands::Command], omitted: [u64; 2]) {
    let mut n = omitted;
    for op in ops {
        if let Some(w) = op.work() {
            n[w as usize] += 1;
        }
    }
    diag::attempted(Work::Draw, n[0]);
    diag::attempted(Work::Dispatch, n[1]);
}
extern "win64" fn execute_x(this: This, n: u32, lists: *const This, token: u64, flags: u32) {
    let _site = site(this, Site::Execute, token);
    if token > crate::frame::current() {
        poison("execute-x-frame-token");
        return;
    }
    // The reference host ignores the submission's console flags; counted here.
    if flags != 0 {
        crate::vulkan::refused("execute-x-flags");
    }
    submit(this, n, lists, token);
}
extern "win64" fn signal(q: This, fence: This, value: u64) -> HRESULT {
    let _site = site(q, Site::Signal, 0);
    if !healthy() {
        return E_NOTIMPL;
    }
    if fence.is_null() {
        return E_INVALIDARG;
    }
    match runtime::signal(id(q), crate::fence::FenceRef::new(fence), value) {
        Ok(()) => S_OK,
        Err(e) => crate::vulkan::poison_error("queue-signal", &e),
    }
}
extern "win64" fn wait(q: This, fence: This, value: u64) -> HRESULT {
    let _site = site(q, Site::Wait, 0);
    if !healthy() {
        return E_NOTIMPL;
    }
    if fence.is_null() {
        return E_INVALIDARG;
    }
    match runtime::wait(id(q), crate::fence::FenceRef::new(fence), value) {
        Ok(()) => S_OK,
        Err(e) => crate::vulkan::poison_error("queue-wait", &e),
    }
}
extern "win64" fn present(q: This, count: u32, p: *const Plane, params: *const u8) -> HRESULT {
    let _site = site(q, Site::Present, 0);
    let hr = present_planes(q, count, p, params);
    if hr < 0 {
        diag::refused_present();
    }
    hr
}
fn present_planes(q: This, count: u32, p: *const Plane, params: *const u8) -> HRESULT {
    if !healthy() {
        return E_NOTIMPL;
    }
    if p.is_null() {
        return E_INVALIDARG;
    }
    if !(1..=2).contains(&count) || (count == 2 && !crate::device::newer()) {
        return crate::vulkan::refused("present-plane-options");
    }
    // PresentX's own parameters, and below each plane's source rectangles, destination, color
    // space and options: the reference host ignores them all and shows each plane's whole
    // resource. So does this host, which counts them (`present-parameters`,
    // `present-plane-transform-or-color-space`) instead of refusing the frame.
    if !params.is_null() {
        crate::vulkan::refused("present-parameters");
    }
    let mut resources = [0; 2];
    let mut tokens = [0; 2];
    for i in 0..count as usize {
        let plane = if crate::device::newer() {
            // Only Device11 supplies the extended plane array.
            let full = unsafe { &*p.cast::<RetailPlane>().add(i) };
            if !full.source_rects.is_null()
                || !full.destination.is_null()
                || full.color_space != 0
                || full.options != [0; 7]
            {
                crate::vulkan::refused("present-plane-transform-or-color-space");
            }
            &full.prefix
        } else {
            unsafe { &*p }
        };
        if plane.count != 1 || plane.resources.is_null() {
            return crate::vulkan::refused("present-plane-resources");
        }
        if plane.token > crate::frame::current() {
            return crate::vulkan::refused("present-frame-token");
        }
        resources[i] = unsafe { *plane.resources } as usize;
        tokens[i] = plane.token;
    }
    match crate::vulkan::present(
        id(q),
        resources[0],
        (count == 2).then_some(resources[1]),
        tokens,
    ) {
        Ok(()) => S_OK,
        Err(e) => crate::vulkan::poison_error("present", &e),
    }
}
/// Signal with sync settings for the top and bottom of the pipe `(fence, value, bottom, top)`:
/// a Signal in the queue's order, which waits for all that came before it anyway.
extern "win64" fn signal2_x(q: This, fence: This, value: u64, _bottom: *const u8, _top: *const u8) -> HRESULT {
    signal(q, fence, value)
}
/// A slot of the older layout, in the layout asked for.
const fn at(newer: bool, slot: usize) -> usize {
    if newer { newer_slot(slot) } else { slot }
}
const fn table(newer: bool) -> Table<36> {
    let mut f = object::d3d12_object(object::missing_table::<QUEUE, 36>());
    f[0] = query as _;
    f[2] = release as _;
    f[7] = object::parent_device as _;
    f[10] = execute as _;
    // SetMarker, BeginEvent, EndEvent: for profilers only, as on the reference host.
    f[11] = marker as _;
    f[12] = marker as _;
    f[13] = marker as _;
    f[at(newer, 14)] = signal as _;
    f[at(newer, 15)] = wait as _;
    // Ticks per second of the timestamps lists write (`crate::queue::gpu_ticks`).
    f[at(newer, 16)] = timestamp_frequency as _;
    f[at(newer, 26)] = desc as _;
    // CopyPageMappingsBatchX: maps pool pages into tiled resources at once, through the
    // loader's page mapper, as on the reference host. Work in flight keeps the pages it
    // leased (`crate::vulkan::install_backing`).
    f[at(newer, 29)] = copy_page_mappings as _;
    f[at(newer, 30)] = present as _;
    f[at(newer, 32)] = signal2_x as _;
    f[at(newer, 33)] = execute_x as _;
    Table(f)
}
static OLD: Table<36> = table(false);
static NEWER: Table<36> = table(true);
