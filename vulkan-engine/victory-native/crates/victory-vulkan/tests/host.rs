//! Synthetic queue clients. Each test can be skipped independently by capability.
#[cfg(feature = "dxil")]
#[path = "fixtures/compute.rs"]
mod compute;
#[cfg(feature = "dxil")]
#[path = "fixtures/container.rs"]
mod container;
#[path = "fixtures/images.rs"]
mod images;
#[cfg(feature = "dxil")]
#[path = "fixtures/raster.rs"]
mod raster;
#[cfg(feature = "compare")]
#[path = "fixtures/reference.rs"]
mod reference;
#[cfg(feature = "dxil")]
#[path = "fixtures/sample.rs"]
mod sample;
#[cfg(feature = "dxil")]
#[path = "fixtures/views.rs"]
mod views;
use anyhow::{Result, ensure};
use std::{
    ffi::c_void,
    fs::{self, File},
    os::fd::{AsRawFd, FromRawFd},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use victory_vulkan::Host;

type Case = (&'static str, fn(&mut Host) -> Result<Option<String>>);

fn main() -> Result<()> {
    let cases: &[Case] = &[
        ("staged_copy_and_guest_fence", staged_copy_and_guest_fence),
        ("integer_clear_is_numeric", integer_clear_is_numeric),
        (
            "refused_import_stages_only_its_buffer",
            refused_import_stages_only_its_buffer,
        ),
        (
            "composed_frame_matches_output_blit",
            composed_frame_matches_output_blit,
        ),
        (
            "import_sees_both_aliases_after_va_reuse",
            import_sees_both_aliases_after_va_reuse,
        ),
        #[cfg(feature = "dxil")]
        (
            "gfx10_root_table_and_constants",
            compute::root_table_and_constants,
        ),
        #[cfg(feature = "compare")]
        ("gfx10_compute_matches_d3d12", compute::compare),
        #[cfg(feature = "dxil")]
        (
            "sample_after_clear_and_copied_descriptors",
            sample::sample_after_clear_and_copied_descriptors,
        ),
        (
            "detiled_mip_survives_attachment_clear",
            images::detiled_mip_survives_attachment_clear,
        ),
        #[cfg(feature = "dxil")]
        (
            "indexed_draw_changes_half_the_target",
            raster::indexed_draw_changes_half_the_target,
        ),
        #[cfg(feature = "dxil")]
        ("draw_then_sample", raster::draw_then_sample),
        #[cfg(feature = "compare")]
        ("raster_matches_d3d12", raster::raster_matches_d3d12),
        (
            "pipeline_cache_checks_device_and_contents",
            pipeline_cache_checks_device_and_contents,
        ),
        #[cfg(feature = "dxil")]
        (
            "spilled_root_uses_uniform_buffer",
            compute::spilled_root_uses_uniform_buffer,
        ),
        (
            "placed_fallback_tracks_the_original_file",
            placed_fallback_tracks_the_original_file,
        ),
        #[cfg(feature = "dxil")]
        (
            "concurrent_cache_writers_retain_both_pipelines",
            compute::concurrent_cache_writers_retain_both_pipelines,
        ),
        #[cfg(feature = "dxil")]
        (
            "float_packed_and_srgb_views",
            views::float_packed_and_srgb_views,
        ),
        #[cfg(feature = "dxil")]
        ("compressed_formats", views::compressed_formats),
        #[cfg(feature = "dxil")]
        (
            "ranged_cube_array_and_volume",
            views::ranged_cube_array_and_volume,
        ),
        #[cfg(feature = "dxil")]
        (
            "depth_stencil_plane_views",
            views::depth_stencil_plane_views,
        ),
        #[cfg(feature = "dxil")]
        (
            "root_cbv_and_uav_change_the_result",
            compute::root_cbv_and_uav_change_the_result,
        ),
        #[cfg(feature = "dxil")]
        (
            "immediate_sampler_address_is_immutable",
            views::immediate_sampler_address_is_immutable,
        ),
        #[cfg(feature = "dxil")]
        (
            "broadcast_reads_the_first_active_lane",
            compute::broadcast_reads_the_first_active_lane,
        ),
    ];
    let mut host = Host::open()?;
    let mut passed = 0;
    let mut skipped = 0;
    let mut failed = 0;
    for &(name, run) in cases {
        let result = match &mut host {
            Some(host) => run(host),
            None => Ok(Some(format!(
                "no matching Vulkan device ({:?})",
                std::env::var("VICTORY_VK_DEVICE").ok()
            ))),
        };
        match result {
            Ok(None) => {
                println!("PASS {name}");
                passed += 1;
            }
            Ok(Some(reason)) => {
                println!("SKIP {name}: {reason}");
                skipped += 1;
            }
            Err(e) => {
                eprintln!("FAIL {name}: {e:#}");
                failed += 1;
            }
        }
    }
    if let Some(host) = host {
        println!("unsupported counts: {:?}", host.unsupported_counts());
    }
    println!("host tests: {passed} passed, {failed} failed, {skipped} skipped");
    ensure!(failed == 0, "Vulkan test failure");
    Ok(())
}

fn staged_copy_and_guest_fence(host: &mut Host) -> Result<Option<String>> {
    let upload = host.staging(64)?;
    let device = host.device_buffer(64)?;
    let read = host.staging(64)?;
    let guest = Arc::new(AtomicU64::new(0));
    for (seed, fence) in [(0x53u8, 19), (0x81, 7)] {
        let pattern: Vec<_> = (0..64).map(|i| seed.wrapping_add(i * 3)).collect();
        host.write(&upload, &pattern)?;
        host.copy(&upload, &device, 64)?;
        host.copy(&device, &read, 64)?;
        let ticket = host.signal(guest.clone(), fence)?;
        host.wait(&ticket)?;
        let mut actual = [0; 64];
        host.read(&read, &mut actual)?;
        ensure!(
            actual[..] == pattern && guest.load(Ordering::Acquire) == fence,
            "staging bytes or guest signal differed"
        );
    }
    ensure!(
        host.copy(&upload, &upload, 64).is_err() && host.copy(&upload, &read, 65).is_err(),
        "invalid copy accepted"
    );
    for value in [42, 3] {
        let hold = host.hold_queue()?;
        let ticket = host.signal(guest.clone(), value)?;
        ensure!(!host.is_complete(&ticket)? && guest.load(Ordering::Acquire) != value);
        hold.release()?;
        // The guest polls its fence address. No host call may be needed here.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while guest.load(Ordering::Acquire) != value {
            ensure!(
                std::time::Instant::now() < deadline,
                "fence publication needed a host poll"
            );
            std::thread::yield_now();
        }
    }
    Ok(None)
}

struct Alias {
    ptr: *mut c_void,
    len: usize,
}

impl Alias {
    fn new(file: &File, len: usize) -> Result<Self> {
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self { ptr, len })
    }
    fn replace(&mut self, file: &File) -> Result<()> {
        // Replace exactly our own guest VMA. The old import is still in flight.
        let p = unsafe {
            libc::mmap(
                self.ptr,
                self.len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                file.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(p == self.ptr);
        Ok(())
    }
    fn write(&mut self, n: u32) {
        unsafe {
            ptr::write_volatile(self.ptr.cast(), n);
        }
    }
    fn read(&self) -> u32 {
        unsafe { ptr::read_volatile(self.ptr.cast()) }
    }
}
impl Drop for Alias {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr, self.len);
        }
    }
}

fn backing(size: usize) -> Result<File> {
    let fd = unsafe { libc::memfd_create(c"victory-vulkan-test".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let f = unsafe { File::from_raw_fd(fd) };
    f.set_len(size as u64)?;
    Ok(f)
}

fn import_sees_both_aliases_after_va_reuse(host: &mut Host) -> Result<Option<String>> {
    let Some(alignment) = host.capabilities().import_alignment else {
        let f = backing(4096)?;
        ensure!(unsafe { host.import_file(&f, 0, 4096) }.is_err());
        return Ok(Some("VK_EXT_external_memory_host unavailable".into()));
    };
    let size = usize::try_from(alignment)?.max(65536);
    let old = backing(size)?;
    let new = backing(size)?;
    let mut guest = Alias::new(&old, size)?;
    let old_alias = Alias::new(&old, size)?;
    ensure!(
        unsafe { host.import_file(&old, 0, size - 1) }.is_err(),
        "short import unexpectedly succeeded"
    );
    // An explicit staged copy after a refused import is only a snapshot.
    guest.write(0x435aba17);
    let snapshot = host.staging(4)?;
    host.write(&snapshot, &guest.read().to_ne_bytes())?;
    let imported = match unsafe { host.import_file(&old, 0, size) } {
        Ok(b) => b,
        Err(e) if e.is::<victory_vulkan::Unsupported>() => return Ok(Some(e.to_string())),
        Err(e) => return Err(e),
    };
    let read = host.staging(4)?;
    let gpu = host.staging(4)?;
    host.write(&gpu, &0x087a9654u32.to_ne_bytes())?;
    for nonce in [0x317b9d82u32, 0xf0e12036] {
        guest.write(nonce);
        host.copy(&imported, &read, 4)?;
        let mut out = [0; 4];
        host.read(&read, &mut out)?;
        ensure!(u32::from_ne_bytes(out) == nonce);
        host.copy(&snapshot, &read, 4)?;
        host.read(&read, &mut out)?;
        ensure!(
            u32::from_ne_bytes(out) == 0x435aba17,
            "a staged snapshot unexpectedly followed the alias"
        );
    }
    let hold = host.hold_queue()?;
    let ticket = host.copy(&gpu, &imported, 4)?;
    drop(imported);
    guest.replace(&new)?;
    guest.write(0xd82174bc);
    ensure!(!host.is_complete(&ticket)? && old_alias.read() == 0xf0e12036);
    hold.release()?;
    host.wait(&ticket)?;
    ensure!(
        old_alias.read() == 0x087a9654 && guest.read() == 0xd82174bc,
        "old GPU write reached wrong mapping"
    );
    let new_import = unsafe { host.import_file(&new, 0, size)? };
    host.copy(&new_import, &read, 4)?;
    drop(new_import);
    drop(guest);
    let mut out = [0; 4];
    host.read(&read, &mut out)?;
    ensure!(u32::from_ne_bytes(out) == 0xd82174bc);
    Ok(None)
}

fn pipeline_cache_checks_device_and_contents(host: &mut Host) -> Result<Option<String>> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("pipelines");
    ensure!(!host.load_cache(&file)?);
    host.save_cache(&file)?;
    let mut restarted =
        Host::open()?.ok_or_else(|| anyhow::anyhow!("selected adapter disappeared"))?;
    ensure!(restarted.load_cache(&file)?);
    let mut bytes = fs::read(&file)?;
    bytes[48] ^= 0x80; // UUID in the driver header.
    fs::write(&file, &bytes)?;
    ensure!(!host.load_cache(&file)?);
    let digest = blake3::hash(&bytes[32..]);
    bytes[..32].copy_from_slice(digest.as_bytes());
    fs::write(&file, &bytes)?;
    ensure!(!host.load_cache(&file)?);
    Ok(None)
}

fn placed_fallback_tracks_the_original_file(host: &mut Host) -> Result<Option<String>> {
    use std::os::unix::fs::FileExt;
    let file = Arc::new(backing(65536)?);
    let original = 0xb87623d4u32;
    file.write_all_at(&original.to_le_bytes(), 12)?;
    let start = host.staged_fallbacks();
    let source = victory_vulkan::Backing {
        file: file.clone(),
        runs: vec![(12, 4)].into(),
        lease: Arc::new(()),
    };
    let placed = unsafe { host.placed_buffer(source)? };
    ensure!(placed.staged() && host.staged_fallbacks() == start + 1);
    let gpu = host.staging(4)?;
    host.copy(&placed.buffer, &gpu, 4)?;
    let mut bytes = [0; 4];
    host.read(&gpu, &mut bytes)?;
    ensure!(bytes == original.to_le_bytes());
    for nonce in [0x20398415u32, 0x82f71150] {
        host.write(&gpu, &nonce.to_le_bytes())?;
        host.copy(&gpu, &placed.buffer, 4)?;
        placed.publish(host)?;
        file.read_exact_at(&mut bytes, 12)?;
        ensure!(bytes == nonce.to_le_bytes());
    }
    Ok(None)
}

fn composed_frame_matches_output_blit(h: &mut Host) -> Result<Option<String>> {
    if ![28, 87, 91].into_iter().all(|f| h.format_support(f).color) {
        return Ok(Some("8-bit RGBA/BGRA output formats unavailable".into()));
    }
    let input = h.attachment(28, 2, 1, 1)?;
    for left in [[128, 31, 5, 193], [4, 81, 208, 17]] {
        let right = [19, 181, 51, 112];
        let two = [left, right].concat();
        h.write_panel(&input, 2, 1, &two)?;
        for format in [28, 87, 91] {
            let output = h.attachment(format, 4, 2, 1)?;
            let actual = h.verify_output_blit(&input, &output)?;
            let row = [left, left, right, right].concat();
            let expected = [row.as_slice(), row.as_slice()].concat();
            ensure!(
                actual.len() == expected.len()
                    && actual
                        .iter()
                        .zip(expected)
                        .all(|(&a, b)| a.abs_diff(b) <= 1),
                "format {format}: {actual:?}"
            );
        }
    }
    Ok(None)
}

fn integer_clear_is_numeric(h: &mut Host) -> Result<Option<String>> {
    if !h.capabilities().dynamic_rendering
        || ![30, 32].into_iter().all(|f| h.format_support(f).color)
    {
        return Ok(Some("integer color attachments unavailable".into()));
    }
    for (format, g, b) in [(30, 0, 255), (32, 237, 127)] {
        let image = h.attachment(format, 2, 1, 1)?;
        for (x, r) in [11.75, 74.75].into_iter().enumerate() {
            h.clear_color(
                &image,
                ash::vk::Rect2D {
                    offset: ash::vk::Offset2D { x: x as i32, y: 0 },
                    extent: ash::vk::Extent2D {
                        width: 1,
                        height: 1,
                    },
                },
                [r, -19.5, 600., f32::NAN],
            )?;
        }
        ensure!(
            h.read_color(&image)? == [11, g, b, 0, 74, g, b, 0],
            "typed integer clear DXGI {format}"
        );
    }
    Ok(None)
}

fn refused_import_stages_only_its_buffer(h: &mut Host) -> Result<Option<String>> {
    use std::os::unix::fs::FileExt;
    let Some(alignment) = h.capabilities().import_alignment else {
        return Ok(Some("external host import unavailable".into()));
    };
    let len = usize::try_from(alignment.max(unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64))?;
    let file = tempfile::NamedTempFile::new()?;
    file.as_file().set_len(len as u64)?;
    // A shared writable mmap of this fd must fail. The backing remains
    // readable and the independent CPU writer can still change the data.
    let read_only = Arc::new(File::open(file.path())?);
    let Err(err) = (unsafe { h.import_file(&read_only, 0, len) }) else {
        anyhow::bail!("imported a read-only handle as writable memory");
    };
    let Some(reason) = err.downcast_ref::<victory_vulkan::Unsupported>() else {
        return Err(err);
    };
    if reason.0 != "host-import-mapping" {
        return Ok(Some(format!(
            "driver refused imports before testing the read-only mapping: {reason}"
        )));
    }
    let before = h.staging_reasons().get(reason.0).copied().unwrap_or(0);
    let place = unsafe {
        h.placed_buffer(victory_vulkan::Backing {
            file: read_only,
            runs: vec![(0, len)].into(),
            lease: Arc::new(()),
        })?
    };
    ensure!(place.staged() && h.staging_reasons().get(reason.0) == Some(&(before + 1)));
    let device = h.device_buffer(4)?;
    let cpu = h.staging(4)?;
    for tag in [0x74ae1892u32, 0xb26010fc] {
        file.as_file().write_all_at(&tag.to_le_bytes(), 0)?;
        place.refresh(h)?;
        h.copy(&place.buffer, &device, 4)?;
        h.copy(&device, &cpu, 4)?;
        let mut got = [0; 4];
        h.read(&cpu, &mut got)?;
        ensure!(got == tag.to_le_bytes());
    }
    Ok(None)
}
