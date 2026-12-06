//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

// Linux: the Win32 functions the host path calls (see crates/win32-linux).
#[cfg(victory_linux_d3d12)]
extern crate win32_linux;
#[cfg(host_d3d12)]
mod ahead;
#[cfg(host_d3d12)]
mod ambient;
#[cfg(host_d3d12)]
mod mirror;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod audit;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod capture;
#[cfg(host_d3d12)]
mod compose;
pub mod console;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod copystat;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod faultbook;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod flash;
#[cfg(host_d3d12)]
mod cores;
#[cfg(host_d3d12)]
mod crumbs;
pub mod descriptor;
pub mod device;
#[cfg(all(host_d3d12, feature = "direct-vulkan"))]
pub mod vulkan;
#[cfg(host_d3d12)]
mod drvwatch;
#[cfg(host_d3d12)]
mod stallend;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod stalldump;
#[cfg(host_d3d12)]
mod draw;
/// The title's acceleration-structure builder, watched for sizes answered
/// at its call (`VICTORY_BVH_SIZE_ANSWER=1`).
#[cfg(host_d3d12)]
pub mod dxr;
pub mod dxgi;
#[cfg(host_d3d12)]
mod external;
pub mod fence;
pub mod frame;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod book;
#[cfg(host_d3d12)]
mod heap_marks;
#[cfg(host_d3d12)]
mod host;
/// The F1 settings menu is shown (`host/menu.rs`): the title gets no keyboard meanwhile
/// (read by the input module).
pub static SETTINGS_MENU_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(host_d3d12)]
mod indirect;
#[cfg(host_d3d12)]
mod inplace;
#[cfg(host_d3d12)]
mod port;
/// Renderer port #2: the title's descriptor stores tell their slots (`VICTORY_PORT_DESCRIPTORS`).
#[cfg(host_d3d12)]
pub mod port_descriptors;
#[cfg(host_d3d12)]
mod land;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod linecap;
#[cfg(host_d3d12)]
mod lazy;
pub mod list;
pub mod object;
pub mod pipeline;
#[cfg(all(host_d3d12, not(windows)))]
mod posfile;
#[cfg(host_d3d12)]
mod picked;
#[cfg(host_d3d12)]
mod pool;
#[cfg(host_d3d12)]
mod probe;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod popwatch;
#[cfg(host_d3d12)]
mod primitive;
pub mod query;
pub mod queue;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
pub mod replay;
#[cfg(host_d3d12)]
mod residency;
pub mod resource;
pub mod root;
#[cfg(host_d3d12)]
mod safecopy;
#[cfg(host_d3d12)]
pub mod prepare;
#[cfg(host_d3d12)]
mod sampler;
#[cfg(host_d3d12)]
pub mod shader_cache;
#[cfg(host_d3d12)]
mod memory;
#[cfg(host_d3d12)]
mod shadow;
#[cfg(host_d3d12)]
mod tiles;
pub mod signature;
#[cfg(host_d3d12)]
#[doc(hidden)]
pub mod stage_probe;
#[cfg(host_d3d12)]
mod stats;
// DLSS and frame generation through NVIDIA's Streamline: Windows DLLs.
#[cfg(windows)]
pub mod streamline;
// Elsewhere every Streamline call answers "not asked for".
#[cfg(all(host_d3d12, not(windows)))]
#[path = "streamline_off.rs"]
mod streamline;
mod switch;
// The way back for five changes of the third import (`VICTORY_IMPORT3_NOT`).
mod import3;
// Switches a file changes while the title runs (`VICTORY_HOT_AB`).
#[cfg(host_d3d12)]
mod hot;
#[cfg(all(host_d3d12, feature = "diagnostics"))]
mod ab;
// Windows' timeout detection and recovery, read from the registry.
#[cfg(windows)]
mod tdr;
#[cfg(host_d3d12)]
mod texture;
#[cfg(host_d3d12)]
mod passtime;
pub mod timeline;
#[cfg(host_d3d12)]
pub mod titlewrite;
#[cfg(host_d3d12)]
mod upload;
#[cfg(host_d3d12)]
mod watch;
#[cfg(host_d3d12)]
mod texback;

#[cfg(host_d3d12)]
pub use host::on_failure;
/// Reserves the address space for memory shaders read by address; call it
/// first thing, before the process's other allocations can fill [4 GiB, 2^37).
#[cfg(windows)]
pub use upload::reserve_space as reserve_upload_space;

/// Whether `switch` is on now, if it is one of those `VICTORY_AB` turns on and
/// off while the title runs (`ab`).
#[cfg(all(host_d3d12, feature = "diagnostics"))]
pub fn switched(switch: &str) -> Option<bool> {
    ab::pick(switch)
}

/// What the frame is at (`copystat::phase`), for the sampling profiler.
#[cfg(all(host_d3d12, feature = "diagnostics"))]
pub fn frame_phase() -> u32 {
    copystat::phase()
}

/// Frames the title has begun (its frame waits that ended), for logs.
pub fn frames_begun() -> u64 {
    frame::current()
}
#[cfg(host_d3d12)]
pub use inplace::{title_memory_freeing, title_memory_section, title_memory_section_gone, title_memory_view};
#[cfg(host_d3d12)]
pub use lazy::{title_memory_ahead, title_memory_is_private, title_memory_private};
#[cfg(host_d3d12)]
#[doc(hidden)]
pub use shadow::title_memory_lazy_test;
#[cfg(host_d3d12)]
pub use shadow::{
    title_memory_gpu_readonly, title_memory_gpu_writable, title_memory_has_gpu_readonly, title_memory_is_gpu_readonly,
    title_memory_is_write_combined, title_memory_write_combined,
};
#[cfg(host_d3d12)]
pub use watch::{
    SoftViews, kernel_will_read, kernel_will_write, kernel_writing, soft_view_guards, title_memory_allocated,
    title_memory_freed, title_memory_made_real, title_memory_protecting, title_memory_reading, title_memory_remapped,
    title_memory_remapping, title_memory_splitting, title_memory_unmapping, title_memory_write_watch, title_memory_written,
    use_lazy_views, use_soft_views,
};
