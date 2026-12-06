//! Native PE32+ loader: parses an image, maps it, applies relocations and binds its imports
//! to `nativ64` exports (or to trap stubs), and runs its entry point on a thread with a
//! fake TEB/PEB and static TLS.

mod error;
mod exports;
pub mod fault;
mod image;
mod pe;
mod stubs;
pub mod teb;
mod threads;
mod tls;

pub use error::LoadError;
/// The image patch hook's types (`LoadOptions::patches`); they live in `nativ64` so that a
/// provider can be written without depending on the loader.
pub use nativ64::image_patch as patch;
/// The import binding hook's types (`LoadOptions::imports`), in `nativ64` for the same reason.
pub use nativ64::import_hook;
pub use image::{Image, ImportEntry, LoadOptions};
pub use pe::{DataDir, Pe, Section};
pub use stubs::trace_calls;

#[cfg(feature = "vulkan-client")]
pub use image::host_export;
