//! What larp's hook package and settings call under `larp_hle::`, shaped like larp's
//! `larp-hle` crate (`larp-hle/src/lib.rs`) as far as they need it, so that a copied hook
//! file needs `use crate::hle as larp_hle;` and no other path edit (seam spec 2.5, rule R4).
//!
//! - The renderer's modules, re-exported from larp-gpu as larp-hle does.
//! - [`settings`], [`rainrange`], [`firstperson`] and [`cheats`]: copies of larp-hle's files (GPL-3.0-or-later)
//!   with rules R1 and R9 to R11 and `crate::` made `crate::hle::`; edition 2024, as upstream.
//! - [`modules`]: the four functions of larp-hle's modules the hooks and the settings name,
//!   over nativ64's own XMem and storage.
//!
//! Nothing here is larp-hle's import resolver or its Win32 modules: nativ64 serves the
//! title's imports itself.

pub use larp_gpu::bvh;
pub use larp_gpu::cardmem;
pub use larp_gpu::cardzones;
pub use larp_gpu::console;
pub use larp_gpu::copyback;
pub use larp_gpu::descriptor::translate_as_host;
pub use larp_gpu::descriptor::view_slot_freed;
pub use larp_gpu::descriptor::view_slot_freeing;
pub use larp_gpu::dlss;
pub use larp_gpu::dlssfg;
pub use larp_gpu::ffx;
pub use larp_gpu::fsr;
pub use larp_gpu::heapfeed;
pub use larp_gpu::mips;
pub use larp_gpu::pager;
pub use larp_gpu::pieces;
pub use larp_gpu::reflex;
pub use larp_gpu::rootsize;
pub use larp_gpu::sharpen;
pub use larp_gpu::slotfree;
pub use larp_gpu::streamed;
pub use larp_gpu::tablefill;
#[cfg(feature = "diagnostics")]
pub use larp_gpu::tableslots;
pub use larp_gpu::texevents;
pub use larp_gpu::title_wc_heap;
pub use larp_gpu::wcdemand;
pub use larp_gpu::wcheap;

pub mod cheats;
pub mod firstperson;
pub mod rainrange;
pub mod settings;

use std::sync::atomic::{AtomicUsize, Ordering};

/// The count of pages the title asks for its alias pool, 0 when not known.
static ALIAS_POOL_PAGES: AtomicUsize = AtomicUsize::new(0);

/// The title's alias pool is the allocation of `count` physical pages (the count the build's
/// hooks gave the title in place of the console's). larp keeps the pool's views uncommitted
/// and commits a page on an access from a fault handler; nativ64's physical pages are a
/// sparse file, so pages mapped and never touched cost nothing already, and no handler is
/// placed (seam spec 4.2). Recorded for the log and for the glue, which must not touch the
/// pool's views. Call before the title runs.
pub fn alias_pool_pages(count: usize) {
    ALIAS_POOL_PAGES.store(count, Ordering::Relaxed);
    tracing::debug!("alias pool: {count} physical pages asked for (no fault handler: the pages are sparse)");
}

/// What [`alias_pool_pages`] was told, 0 if nothing.
pub fn alias_pool_page_count() -> usize {
    ALIAS_POOL_PAGES.load(Ordering::Relaxed)
}

/// larp-hle's modules, as far as the hooks and the settings name them.
pub mod modules {
    /// XMem as the hooks call it from Rust.
    pub mod xmem {
        use std::ffi::c_void;

        /// `XMemVirtualAlloc`: nativ64's (`nativ64_gpu::xmem::virtual_alloc`), whose page
        /// observer (the glue's) hears of it as of the title's own calls, as larp-hle's
        /// tells larp-gpu's regions.
        #[allow(non_snake_case)]
        pub extern "win64" fn XMemVirtualAlloc(
            base: *mut c_void,
            size: usize,
            kind: u32,
            flags: u64,
            protect: u32,
        ) -> *mut c_void {
            nativ64_gpu::xmem::virtual_alloc(base, size, kind, flags, protect)
        }
    }

    /// Storage as the pager asks it.
    pub mod dstorage {
        /// Whether a storage read enqueued and not yet run writes title memory in
        /// `[at, at + len)` by address: nativ64's index of reads in flight
        /// (`nativ64_gpu::xcrdapi`). Takes only the index's own lock.
        pub fn destination_in_flight(at: usize, len: usize) -> bool {
            nativ64_gpu::xcrdapi::destination_in_flight(at, len)
        }
    }

    pub mod d3d12x {
        pub use larp_gpu::pipeline::wait_until_all_made;
    }

    pub mod gameinput {
        /// larp's mouse and keyboard mode (Darner's mouse). nativ64 has its own
        /// (the earlier integration's `mousehook` patch), not ported to this base (rule R11).
        pub mod mnk {
            /// The settings' `darner_mouse` option: a no-op on this base.
            pub fn set_enabled(on: bool) {
                let _ = on;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::settings;

    // load() replaces the process-wide settings. Do not overlap manager fixtures.
    static MANAGER: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn world_lod_follows_apply_on_idle_frames_and_without_a_condition_hook() {
        use std::{
            sync::atomic::{AtomicU32, Ordering::Relaxed},
            time::{Duration, Instant},
        };
        let _lock = MANAGER.lock().unwrap();
        let path = std::env::temp_dir().join(format!("nativ64-world-lod-{}.ini", std::process::id()));
        let table = larp_game::hooks::hooks(larp_game::KNOWN_BUILDS[0].blake3)
            .unwrap()
            .settings
            .as_ref()
            .unwrap();
        let manager = vec![0u8; table.current_at + larp_game::settings::BLOCK_SIZE + 0x100];
        let manager_at = manager.as_ptr() as usize;
        let mut block = vec![0u8; larp_game::settings::BLOCK_SIZE];
        let two = 2.0f32.to_bits();
        for (live, choice) in [(true, "2"), (true, "default"), (false, "2")] {
            std::fs::write(&path, format!("lod_scale = {choice}\n")).unwrap();
            settings::load(path.clone());
            settings::hooked(table, live);
            let cells = [AtomicU32::new(73), AtomicU32::new(0)];
            settings::lod_scale_rva(Some(4));
            // SAFETY: cells[1] stands in for the scale global for the entire
            // scoped run; both settings block and manager span the table fields.
            unsafe {
                settings::with_world_lod(cells.as_ptr() as usize, || {
                    settings::applying(block.as_mut_ptr());
                    if live {
                        for clobber in [1.0f32.to_bits(), 0] {
                            cells[1].store(clobber, Relaxed);
                            settings::asking(manager_at); // no queued menu change
                            assert_eq!(
                                cells[1].load(Relaxed),
                                if choice == "default" { clobber } else { two }
                            );
                        }
                    } else {
                        // No asks at all: only the fallback can put back the scale.
                        let end = Instant::now() + Duration::from_secs(5);
                        while cells[1].load(Relaxed) != two && Instant::now() < end {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        assert_eq!(cells[1].load(Relaxed), two);
                    }
                })
            };
            assert_eq!(cells[0].load(Relaxed), 73);
        }
        std::fs::remove_file(path).unwrap();
    }

    /// The settings with no menu input wired (stage 2): the condition of the title's settings
    /// manager's update, asked every frame, gives nothing and reads nothing of the manager.
    /// The manager here is zeroes: its vtable pointer is null, so a call of its set would
    /// fault.
    #[test]
    fn with_no_menu_input_the_managers_condition_gives_nothing() {
        let _lock = MANAGER.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("nativ64-larp-hle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("larp-settings.ini");
        // no file: written with its defaults, then read
        settings::load(path.clone());
        assert!(std::fs::read_to_string(&path).unwrap().contains('='));
        let hooks = larp_game::hooks::hooks(larp_game::KNOWN_BUILDS[0].blake3).unwrap();
        let table = hooks.settings.as_ref().unwrap();
        settings::hooked(table, true);
        let manager = vec![0u8; table.current_at + larp_game::settings::BLOCK_SIZE + 0x100];
        let at = manager.as_ptr() as usize;
        for _ in 0..3 {
            // SAFETY: memory of the test's own, as large as the manager's fields.
            unsafe { settings::asking(at) };
        }
        // a poll with nothing held opens nothing and queues nothing
        assert!(!settings::input(0, false));
        assert!(!settings::is_open());
        unsafe { settings::asking(at) };
        assert!(manager.iter().all(|&b| b == 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_modules_the_hooks_name_are_there() {
        super::alias_pool_pages(0x8000);
        assert_eq!(super::alias_pool_page_count(), 0x8000);
        assert!(!super::modules::dstorage::destination_in_flight(0x1000_0000, 0x1000));
        super::modules::gameinput::mnk::set_enabled(true);
        let _: fn() = super::modules::d3d12x::wait_until_all_made;
        let _: extern "win64" fn(*mut std::ffi::c_void, usize, u32, u64, u32) -> *mut std::ffi::c_void =
            super::modules::xmem::XMemVirtualAlloc;
    }
}
