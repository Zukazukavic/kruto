//! Record the guest commands and inspect the same tag the compositor consumes.
use super::*;
use crate::queue::split_tests::{Target, execute_batches};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};

// Native output is a process-wide OnceLock. Do not set it for unrelated tests.
pub(crate) fn isolated(body: impl FnOnce()) {
    isolated_with(true, body);
}

pub(crate) fn isolated_with(edges: bool, body: impl FnOnce()) {
    const CHILD: &str = "LARP_TEST_HUD_CHILD";
    if std::env::var_os(CHILD).is_some() {
        larp_core::NATIVE_OUTPUT.set((5120, 1440)).unwrap();
        crate::hud_layout::ask_placement(f64::from(edges));
        let _gpu = crate::gputest::gpu();
        body();
        crate::gputest::check("HUD command submission");
    } else {
        let _gpu = crate::gputest::gpu();
        let thread = std::thread::current();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", thread.name().unwrap()])
            .env(CHILD, "1").env_remove("VKD3D_LOG_FILE").output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains("1 passed;"), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
    }
}

pub(crate) fn surface(mips: u16, samples: u32, state: u32) -> Target {
    Target::committed(D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 3840, Height: 2160,
        DepthOrArraySize: 1, MipLevels: mips, Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default()
    }, state)
}

pub(crate) fn submit(list: TestList) {
    list.close();
    execute_batches(&[&[list.0]], false);
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_plain_resolve_replaces_an_unpresented_hud() {
    isolated(|| {
        let a = surface(1, 1, 0x1000);
        let msaa = surface(1, 4, 0x2000);
        let target = crate::resource::host_copy(a.0).unwrap();
        assert!(target.hud_draw_target);
        let list = TestList::new();
        host_list(list.0).unwrap().note_corrected_hud(target.clone(), HudWrite::Subresource(0));
        resolve(list.0, a.0, 0, msaa.0, 0, 28);
        submit(list);
        assert!(!target.hud_content.presented(), "plain resolved pixels must be centered");

        let list = TestList::new();
        host_list(list.0).unwrap().note_corrected_hud(crate::resource::host_copy(msaa.0).unwrap(), HudWrite::Subresource(0));
        resolve(list.0, a.0, 0, msaa.0, 0, 28);
        submit(list);
        assert!(target.hud_content.presented(), "a corrected MSAA source transfers its layout");
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_mip_one_clear_preserves_the_presented_base_hud() {
    isolated(|| {
        let a = surface(2, 1, 4);
        let b = surface(1, 1, COPY_DEST);
        let dest = crate::resource::host_copy(b.0).unwrap();
        let base = |resource| CopyLocation { resource, kind: 0, footprint: crate::resource::PlacedFootprint::row(0, 28, 3840) };
        let copy = |list| copy_texture_region(list, &base(b.0), 0, 0, 0, &base(a.0), std::ptr::null());
        let list = TestList::new();
        let host = host_list(list.0).unwrap();
        host.note_corrected_hud(crate::resource::host_copy(a.0).unwrap(), HudWrite::Subresource(0));
        crate::barriers::title_transition(host, a.0 as usize, 0, 4, COPY_SOURCE);
        copy(list.0);
        submit(list);
        assert!(dest.hud_content.presented());

        let list = TestList::new();
        let mut slot = [0u64; 14];
        let handle = slot.as_mut_ptr() as u64;
        crate::descriptor::create_rtv(std::ptr::null(), a.0, &[28, 4, 1, 0, 0, 0], handle);
        clear_rtv(list.0, handle, &[0.; 4], 0, std::ptr::null());
        copy(list.0);
        submit(list);
        assert!(dest.hud_content.presented(), "mip 0 still contains the corrected HUD");

        // The mip-only clear must not consume the write notification for a
        // subsequent base-plane RTV clear in the same use class.
        let list = TestList::new();
        let host = host_list(list.0).unwrap();
        clear_rtv(list.0, handle, &[0.; 4], 0, std::ptr::null());
        crate::barriers::title_transition(host, a.0 as usize, 0, COPY_SOURCE, 4);
        crate::descriptor::create_rtv(std::ptr::null(), a.0, &[28, 4, 0, 0, 0, 0], handle);
        clear_rtv(list.0, handle, &[0.; 4], 1, &Rect { left: 0, top: 0, right: 1, bottom: 1 });
        crate::barriers::title_transition(host, a.0 as usize, 0, 4, COPY_SOURCE);
        copy(list.0);
        submit(list);
        assert!(!dest.hud_content.presented(), "a base write after present starts a new picture");
    });
}

fn location(resource: This, sub: u32) -> CopyLocation {
    CopyLocation { resource, kind: 0, footprint: crate::resource::PlacedFootprint::row(u64::from(sub), 28, 3840) }
}

/// Present through a single-slice B. On fresh lists, write first to the other
/// slice of A and then to its base; copy the base back to B after each write.
pub(crate) fn check_slice_write(state: u32, mut write: impl FnMut(This, This, u32)) {
    check_slice_steps(state, &[(1, true), (0, true)], |l, d, s, _| write(l, d, s));
}

pub(crate) fn check_slice_steps(state: u32, steps: &[(u32, bool)], mut write: impl FnMut(This, This, u32, bool)) {
    let a = Target::committed(D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 3840, Height: 2160,
        DepthOrArraySize: 2, MipLevels: 1, Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }, state);
    let b = surface(1, 1, COPY_DEST);
    let dest = crate::resource::host_copy(b.0).unwrap();
    let copy = |list| copy_texture_region(list, &location(b.0, 0), 0, 0, 0, &location(a.0, 0), std::ptr::null());
    let list = TestList::new();
    let host = host_list(list.0).unwrap();
    host.note_corrected_hud(crate::resource::host_copy(a.0).unwrap(), HudWrite::Subresource(0));
    crate::barriers::title_transition(host, a.0 as usize, 0, state, COPY_SOURCE);
    copy(list.0);
    submit(list);
    assert!(dest.hud_content.presented());

    for &(sub, issue) in steps {
        let list = TestList::new();
        let host = host_list(list.0).unwrap();
        if sub == 0 { crate::barriers::title_transition(host, a.0 as usize, 0, COPY_SOURCE, state); }
        write(list.0, a.0, sub, issue);
        if sub == 0 { crate::barriers::title_transition(host, a.0 as usize, 0, state, COPY_SOURCE); }
        copy(list.0);
        submit(list);
        assert_eq!(dest.hud_content.presented(), sub != 0 || !issue, "B after binding slice {sub}, issued={issue}");
    }
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_array_resolve() {
    isolated(|| {
        let msaa = surface(1, 4, 0x2000);
        check_slice_write(0x1000, |list, dst, sub| resolve(list, dst, sub, msaa.0, 0, 28));
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_array_region_copy() {
    isolated(|| {
        let src = surface(1, 1, COPY_SOURCE);
        check_slice_write(COPY_DEST, |list, dst, sub| {
            copy_texture_region(list, &location(dst, sub), 0, 0, 0, &location(src.0, 0), std::ptr::null());
        });
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_array_buffer_upload() {
    isolated(|| {
        // A single row: the HUD write notification, not full-plane replacement.
        let (buffer, _) = Target::buffer(3840 * 4);
        let src = CopyLocation { resource: buffer.0, kind: 1, footprint: crate::resource::PlacedFootprint::row(0, 28, 3840) };
        check_slice_write(COPY_DEST, |list, dst, sub| {
            copy_texture_region(list, &location(dst, sub), 0, 0, 0, &src, std::ptr::null());
        });
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_object_upload_before_list_copies() {
    isolated(|| {
        let a = surface(2, 1, COPY_SOURCE);
        let b = surface(2, 1, COPY_DEST);
        let src = crate::resource::host_copy(a.0).unwrap();
        let dst = crate::resource::host_copy(b.0).unwrap();
        src.hud_content.corrected_draw();
        assert!(src.hud_content.presented());
        let device = &crate::host::host().unwrap().device;
        for sub in [1, 0] {
            let list = TestList::new();
            copy_resource(list.0, b.0, a.0);
            let mut footprint = Default::default();
            let mut bytes = 0;
            // SAFETY: query one existing subresource of a live texture.
            unsafe { device.GetCopyableFootprints(&src.texture.GetDesc(), sub, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes)) };
            let buffer = crate::gputest::buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes,
                D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
            crate::texevents::ObjectUpload { host: src.clone(), buffer, copies: vec![(sub, footprint)] }.enqueue();
            assert!(src.hud_content.presented(), "enqueue is not a write");
            submit(list);
            assert_eq!(dst.hud_content.presented(), sub != 0, "copy after upload of mip {sub}");
        }
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_empty_copy_preserves_picture() {
    isolated(|| {
        let a = surface(1, 1, COPY_DEST);
        let b = surface(1, 1, COPY_SOURCE);
        let dst = crate::resource::host_copy(a.0).unwrap();
        dst.hud_content.corrected_draw();
        assert!(dst.hud_content.presented());
        for (region, corrected) in [([0, 0, 0, 0, 1, 1], true), ([0, 0, 0, 1, 1, 1], false)] {
            let list = TestList::new();
            copy_texture_region(list.0, &location(a.0, 0), 0, 0, 0, &location(b.0, 0), &region);
            submit(list);
            assert_eq!(dst.hud_content.presented(), corrected, "source box {region:?}");
        }
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_copy_through_srgb() {
    isolated(|| {
        let a = surface(1, 1, COPY_SOURCE);
        let b = surface(1, 1, COPY_DEST);
        let srgb = Target::sized(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 3840, 2160);
        let list = TestList::new();
        let host = host_list(list.0).unwrap();
        crate::resource::host_copy(a.0).unwrap().hud_content.corrected_draw();
        crate::barriers::title_transition(host, srgb.0 as usize, 0, 4, COPY_DEST);
        copy_resource(list.0, srgb.0, a.0);
        crate::barriers::title_transition(host, srgb.0 as usize, 0, COPY_DEST, COPY_SOURCE);
        copy_resource(list.0, b.0, srgb.0);
        submit(list);
        assert!(crate::resource::host_copy(b.0).unwrap().hud_content.presented());
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_placed_view_copy() {
    isolated(|| {
        let a = surface(1, 1, COPY_SOURCE);
        let b = surface(1, 1, COPY_DEST);
        let src = crate::resource::host_copy(a.0).unwrap();
        let dst = crate::resource::host_copy(b.0).unwrap();
        src.hud_content.corrected_draw();
        let list = TestList::new();
        let host = host_list(list.0).unwrap();
        assert!(crate::texture::alias(host, b.0, crate::resource::Ticket::at(a.0 as usize).unwrap().acquire().unwrap()));
        submit(list);
        assert!(dst.hud_content.presented(), "alias copy lost the picture");

        let plain = surface(1, 1, COPY_SOURCE);
        let list = TestList::new();
        let host = host_list(list.0).unwrap();
        assert!(crate::texture::alias(host, b.0, crate::resource::Ticket::at(a.0 as usize).unwrap().acquire().unwrap()));
        // B is overwritten, but A is still in the same read class: the
        // second alias lookup reuses the copy and must not retag B.
        copy_resource(list.0, b.0, plain.0);
        assert!(crate::texture::alias(host, b.0, crate::resource::Ticket::at(a.0 as usize).unwrap().acquire().unwrap()));
        submit(list);
        assert!(!dst.hud_content.presented());
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_upload_before_present() { upload_before_present(false, true); }

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_upload_on_other_queue_before_present() { upload_before_present(true, true); }

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_disabled_frame() { isolated_with(false, || frame(false, 4)); }

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_edge_frames_submit_without_landing() {
    isolated(|| { for candidates in [0, 2, 4] { frame(true, candidates); } });
}

fn frame(edges: bool, candidates: usize) {
    use crate::host::{CPU_WAITS, NOTES, READBACKS, SNAPSHOTS};
    use crate::queue::split_tests::PresentQueue;
    let host = crate::host::host().unwrap();
    let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
    crate::output_mode::set_present_size(5120, 1440);
    let screen = crate::host::chain::Offscreen::install(host, 5120, 1440, fmt);
    let base = Target::sized(fmt, 5120, 1440);
    let a = surface(1, 1, 4);
    let overlay = surface(1, 1, COPY_DEST);
    crate::hud_layout::ask_placement(f64::from(!edges)); // too late to change this run
    crate::hud_layout::ask_scale(1.5);
    assert_eq!(crate::hud_layout::active(), edges);
    assert_eq!(crate::hud_layout::viewport(Default::default(), true).map(|vp| vp.Height), edges.then_some(2160.));
    let q = PresentQueue::new();
    let guest = TestList::new();
    let list = host_list(guest.0).unwrap();
    base.clear(list, [1., 0., 0., 1.]);
    let mut slot = [0u64; 14];
    let handle = slot.as_mut_ptr() as u64;
    crate::descriptor::create_rtv(std::ptr::null(), a.0, &[28, 4, 0, 0, 0, 0], handle);
    CPU_WAITS.set(0);
    NOTES.set(0);
    READBACKS.set(0);
    SNAPSHOTS.set(0);
    clear_rtv(guest.0, handle, &[0., 1., 0., 1.], 0, std::ptr::null());
    crate::draw::hud_write_tests::frame_candidates(guest.0, a.0, candidates);
    crate::barriers::title_transition(host_list(guest.0).unwrap(), a.0 as usize, 0, 4, COPY_SOURCE);
    copy_resource(guest.0, overlay.0, a.0);
    guest.close();
    let splits = guest.parts().len() - 1;
    q.execute(guest.0);
    if !edges {
        // Poison the tag: a default present must not even snapshot it.
        crate::resource::host_copy(overlay.0).unwrap().hud_content.corrected_draw();
    }
    assert_eq!(q.planes(&[(&base, 0), (&overlay, 0)]), S_OK);
    assert_eq!((splits, CPU_WAITS.get(), READBACKS.get()), (0, 0, 0),
        "(list splits, CPU waits, readbacks) for {candidates} indirect commands");
    if edges {
        assert_eq!(SNAPSHOTS.get(), 2);
        assert!(NOTES.get() >= candidates);
    } else {
        assert_eq!((NOTES.get(), SNAPSHOTS.get()), (0, 0));
    }
    // Test-only wait and readback, outside the measured frame. The 2560-pixel
    // authored stage begins at x=1280; the base alone fills both margins.
    let row = screen.first_row(host, 5120);
    for (x, expected) in [(1279, [255,0,0,255]), (1280, [0,255,0,255]),
                          (3839, [0,255,0,255]), (3840, [255,0,0,255])] {
        assert_eq!(row[x].to_le_bytes(), expected, "scanout at {x}");
    }
    screen.uninstall(host);
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_disabled_upload_on_present_submission() { upload_before_present(false, false); }

fn upload_before_present(other_queue: bool, edges: bool) {
    isolated_with(edges, || {
        use crate::queue::split_tests::PresentQueue;
        let host = crate::host::host().unwrap();
        let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
        crate::output_mode::set_present_size(5120, 1440);
        let screen = crate::host::chain::Offscreen::install(host, 5120, 1440, fmt);
        let base = Target::sized(fmt, 5120, 1440);
        let overlay = surface(1, 1, 4);
        let init = host.new_list().unwrap();
        base.clear(&init, [1., 0., 0., 1.]);
        overlay.clear(&init, [0., 0., 1., 1.]);
        init.close();
        host.execute(&[&init]);
        let q = PresentQueue::new();
        let planes = [(&base, 0), (&overlay, 0)];
        let src = crate::resource::host_copy(overlay.0).unwrap();
        src.hud_content.corrected_draw();
        assert_eq!(q.planes(&planes), S_OK);
        assert_eq!(screen.pixel(host).to_le_bytes(), if edges { [0, 0, 255, 255] } else { [255, 0, 0, 255] });

        let mut footprint = Default::default();
        let mut bytes = 0;
        unsafe { host.device.GetCopyableFootprints(&src.texture.GetDesc(), 0, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes)) };
        let upload = |word| {
            let buffer = crate::gputest::buffer(&host.device, D3D12_HEAP_TYPE_UPLOAD, bytes,
                D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
            crate::gputest::fill(&buffer, &vec![word; bytes as usize / 4]);
            crate::texevents::ObjectUpload { host: src.clone(), buffer, copies: vec![(0, footprint)] }
        };
        upload(0xff00ff00).enqueue();
        if edges && !other_queue {
            let next = upload(0xffff0000);
            crate::host::AFTER_PLANE_SNAPSHOT.set(Some(Box::new(move || next.enqueue())));
        }
        let worker = other_queue.then(|| {
            let (taken, ready) = std::sync::mpsc::channel();
            let (resume, wait) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let guest = TestList::new();
                guest.close();
                crate::host::AFTER_OBJECT_TAKE.set(Some(Box::new(move || {
                    taken.send(()).unwrap();
                    wait.recv().unwrap();
                })));
                execute_batches(&[&[guest.0]], true);
            });
            ready.recv().unwrap();
            crate::host::RELEASE_OBJECT_DRAIN.set(Some(Box::new(move || resume.send(()).unwrap())));
            worker
        });
        let started = crate::host::submissions().0;
        crate::host::CPU_WAITS.set(0);
        assert_eq!(q.planes(&planes), S_OK);
        if !other_queue {
            assert_eq!(crate::host::submissions().0 - started, 1, "extra submission just to inspect tags");
            assert_eq!(crate::host::CPU_WAITS.get(), 0);
        }
        if let Some(worker) = worker { worker.join().unwrap(); }
        let row = screen.first_row(host, 1281);
        assert_eq!(row[0].to_le_bytes(), [255, 0, 0, 255], "new plain overlay must be centered on its first present");
        assert_eq!(row[1280].to_le_bytes(), [0, 255, 0, 255], "uploaded pixels on the first present");
        if edges && !other_queue {
            assert_eq!(q.planes(&planes), S_OK);
            assert_eq!(screen.first_row(host, 1281)[1280].to_le_bytes(), [0, 0, 255, 255], "later upload belongs to the next picture");
        }
        screen.uninstall(host);
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_empty_clear_preserves_picture() {
    isolated(|| {
        let a = surface(1, 1, 4);
        let target = crate::resource::host_copy(a.0).unwrap();
        let mut slot = [0u64; 14];
        let handle = slot.as_mut_ptr() as u64;
        crate::descriptor::create_rtv(std::ptr::null(), a.0, &[28, 4, 0, 0, 0, 0], handle);
        target.hud_content.corrected_draw();
        assert!(target.hud_content.presented());
        let rects = [Rect { left: 10, top: 10, right: 10, bottom: 15 },
            Rect { left: -20, top: -20, right: 0, bottom: 20 }];
        for count in [2, 0] {
            let list = TestList::new();
            clear_rtv(list.0, handle, &[0.; 4], count, rects.as_ptr());
            submit(list);
            assert_eq!(target.hud_content.presented(), count != 0, "rectangle count {count}");
        }
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_exhausted_overlay_not_consumed() {
    isolated(|| {
        let host = crate::host::host().unwrap();
        let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
        crate::output_mode::set_present_size(5120, 1440);
        let screen = crate::host::chain::Offscreen::install(host, 5120, 1440, fmt);
        let base = Target::sized(fmt, 5120, 1440);
        let overlay = surface(1, 1, 4);
        let src = crate::resource::host_copy(overlay.0).unwrap();
        let q = crate::queue::split_tests::PresentQueue::new();
        let mut views = crate::planes::Views::default();
        while views.reserve().is_some() {}
        src.hud_content.corrected_draw();
        assert_eq!(q.planes(&[(&base, 0), (&overlay, 0)]), S_OK);
        views.flight(0);
        partial_clear(overlay.0);
        assert!(src.hud_content.presented(), "descriptor exhaustion consumed the skipped overlay");
        // A fresh picture that does get drawn is consumed.
        src.hud_content.corrected_draw();
        assert_eq!(q.planes(&[(&base, 0), (&overlay, 0)]), S_OK);
        partial_clear(overlay.0);
        assert!(!src.hud_content.presented());
        screen.uninstall(host);
    });
}

fn partial_clear(resource: This) {
    let mut slot = [0u64; 14];
    let handle = slot.as_mut_ptr() as u64;
    crate::descriptor::create_rtv(std::ptr::null(), resource, &[28, 4, 0, 0, 0, 0], handle);
    let list = TestList::new();
    clear_rtv(list.0, handle, &[0.; 4], 1, &Rect { left: 0, top: 0, right: 1, bottom: 1 });
    submit(list);
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_primary_copy_consumes_shared_picture() {
    isolated(|| {
        let host = crate::host::host().unwrap();
        let screen = crate::host::chain::Offscreen::install(host, 3840, 2160, DXGI_FORMAT_R8G8B8A8_UNORM);
        let a = surface(1, 1, COPY_SOURCE);
        let b = surface(1, 1, COPY_DEST);
        let src = crate::resource::host_copy(a.0).unwrap();
        src.hud_content.corrected_draw();
        let list = TestList::new();
        copy_resource(list.0, b.0, a.0);
        crate::barriers::title_transition(host_list(list.0).unwrap(), a.0 as usize, 0, COPY_SOURCE, 4);
        submit(list);
        assert_eq!(crate::queue::split_tests::PresentQueue::new().present(&b), S_OK);
        partial_clear(a.0);
        assert!(!src.hud_content.presented(), "showing the copy as primary must consume A's picture");
        screen.uninstall(host);
    });
}

#[test]
#[ignore = "needs the card: run under the GPU lock, --no-default-features"]
fn device_hud_empty_depth_clear() {
    isolated(|| {
        let a = Target::committed(D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 3840, Height: 2160,
            DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_D32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, ..Default::default()
        }, 0x10);
        let target = crate::resource::host_copy(a.0).unwrap();
        let mut slot = [0u64; 14];
        let handle = slot.as_mut_ptr() as u64;
        crate::descriptor::create_dsv(std::ptr::null(), a.0, &[40, 3, 0, 0, 0, 0], handle);
        target.hud_content.corrected_draw();
        assert!(target.hud_content.presented());
        for count in [1, 0] {
            let list = TestList::new();
            clear_dsv(list.0, handle, 1, 1., 0, count, &Rect { left: -7, top: 0, right: 0, bottom: 10 });
            submit(list);
            assert_eq!(target.hud_content.presented(), count != 0, "depth rectangle count {count}");
        }
    });
}
