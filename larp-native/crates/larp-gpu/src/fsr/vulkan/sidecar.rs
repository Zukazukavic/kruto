//! Private provider ABI v2. All handles are borrowed; the library outlives every context.
use super::{CreateUpscale, Device, DispatchUpscale, Image};
use ash::vk;
use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
use std::{
    ffi::{CStr, CString, OsStr, c_char},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicU64, Ordering::Relaxed}},
};

#[repr(C)]
struct DeviceArgs<'a> {
    instance: vk::Instance,
    physical: vk::PhysicalDevice,
    device: vk::Device,
    gipa: vk::PFN_vkGetInstanceProcAddr,
    gdpa: vk::PFN_vkGetDeviceProcAddr,
    features: &'a vk::PhysicalDeviceFeatures2<'a>,
    extensions: *const *const c_char,
    count: u32,
    api: u32,
}
#[repr(C)]
struct Config {
    flags: u32,
    render: [u32; 2],
    output: [u32; 2],
}
#[repr(C)]
struct Frame {
    render: [u32; 2],
    output: [u32; 2],
    jitter: [f32; 2],
    vectors: [f32; 2],
    pre_exposure: f32,
    reset: u32,
    slot: u32,
}
#[derive(Default)]
#[repr(C)]
pub(super) struct Timings {
    pub conversion_us: u64,
    pub model_us: u64,
    pub new_slot_bytes: u64,
}
type DispatchTimed = unsafe extern "C" fn(usize, vk::CommandBuffer, &[Image; 7], &Frame, &mut Message, &mut Timings) -> i32;
type Message = [c_char; 512];
fn text(m: &Message) -> String {
    let bytes = m.map(|b| b as u8);
    CStr::from_bytes_until_nul(&bytes)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "invalid provider diagnostic".into())
}
fn install_dir(xdg: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    xdg.filter(|p| p.is_absolute())
        .map(Path::to_owned)
        .or_else(|| {
            home.filter(|p| p.is_absolute())
                .map(|p| p.join(".local/share"))
        })
        .map(|p| p.join("larp/fsr4"))
}
fn path(
    name: &str,
    value: Option<&OsStr>,
    dir: Option<&Path>,
    file: &str,
) -> Result<PathBuf, String> {
    match value.map(Path::new) {
        Some(p) if p.is_absolute() => Ok(p.to_owned()),
        Some(_) => Err(format!("{name} requires an absolute path")),
        None => dir
            .map(|p| p.join(file))
            .ok_or_else(|| format!("no install directory for {name}")),
    }
}
fn check_version(v: u32) -> Result<(), String> {
    if v == 2 {
        Ok(())
    } else {
        Err(format!("unsupported sidecar ABI {v} (expected 2)"))
    }
}
pub(super) fn requested(up: Option<&str>, backend: Option<&str>) -> bool {
    up.is_some_and(|s| {
        let s = s.trim();
        s.eq_ignore_ascii_case("fsr4") || (s.eq_ignore_ascii_case("fsr") && backend == Some("4"))
    })
}
pub(super) struct Api {
    _library: Library,
    assets: CString,
    probe: unsafe extern "C" fn(&DeviceArgs, &mut Message) -> u32,
    create:
        unsafe extern "C" fn(&DeviceArgs, *const c_char, &Config, &mut usize, &mut Message) -> i32,
    configure: unsafe extern "C" fn(usize, u32, &mut Message) -> i32,
    query: unsafe extern "C" fn(usize) -> u32,
    dispatch:
        unsafe extern "C" fn(usize, vk::CommandBuffer, &[Image; 7], &Frame, &mut Message) -> i32,
    dispatch_timed: Option<DispatchTimed>,
    destroy: unsafe extern "C" fn(usize),
}
impl Api {
    pub(super) fn load() -> Result<Arc<Self>, String> {
        let so = std::env::var_os("LARP_FSR4_LIBRARY");
        let assets = std::env::var_os("LARP_FSR4_ASSETS");
        let dir = install_dir(
            std::env::var_os("XDG_DATA_HOME").as_deref().map(Path::new),
            std::env::var_os("HOME").as_deref().map(Path::new),
        );
        let so = path(
            "LARP_FSR4_LIBRARY",
            so.as_deref(),
            dir.as_deref(),
            "liblarp_fsr4.so",
        )?;
        let assets = path(
            "LARP_FSR4_ASSETS",
            assets.as_deref(),
            dir.as_deref(),
            "assets",
        )?;
        Self::load_from(&so, &assets)
    }
    fn load_from(so: &Path, assets: &Path) -> Result<Arc<Self>, String> {
        if !so.is_file() {
            return Err("FSR 4 library not installed".into());
        }
        if !assets.is_dir() {
            return Err("FSR 4 assets not installed".into());
        }
        let assets = CString::new(assets.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        // Only open the resolved absolute path, never search the dynamic linker path.
        unsafe {
            let lib = Library::open(Some(so), RTLD_LOCAL | RTLD_NOW).map_err(|e| e.to_string())?;
            let version = lib
                .get::<unsafe extern "C" fn() -> u32>(b"larp_fsr4_version\0")
                .map_err(|e| e.to_string())?;
            check_version(version())?;
            macro_rules! sym {
                ($s:literal) => {
                    *lib.get(concat!("larp_fsr4_", $s, "\0").as_bytes())
                        .map_err(|e| e.to_string())?
                };
            }
            Ok(Arc::new(Self {
                probe: sym!("probe"),
                create: sym!("create"),
                configure: sym!("configure"),
                query: sym!("query"),
                dispatch: sym!("dispatch"),
                dispatch_timed: lib.get::<DispatchTimed>(b"larp_fsr4_dispatch_timed\0").ok().map(|f| *f),
                destroy: sym!("destroy"),
                _library: lib,
                assets,
            }))
        }
    }
    fn with_device<T>(dev: &Device, f: impl FnOnce(&DeviceArgs) -> Result<T, String>) -> Result<T, String> {
        dev.with_enabled_features(|features| {
            let ext: Vec<_> = dev.device_extensions.iter().map(|s| s.as_ptr()).collect();
            let args = DeviceArgs {
                instance: dev.instance.handle(),
                physical: dev.physical,
                device: dev.device.handle(),
                gipa: dev.entry.static_fn().get_instance_proc_addr,
                gdpa: dev.instance.fp_v1_0().get_device_proc_addr,
                features,
                extensions: ext.as_ptr(),
                count: ext.len() as u32,
                api: dev.core.device_version(),
            };
            f(&args)
        })
    }

    fn model(&self, args: &DeviceArgs) -> Result<u32, String> {
        let mut m = [0; 512];
        let model = unsafe { (self.probe)(args, &mut m) };
        tracing::debug!("FSR4 device probe: {}", text(&m));
        if matches!(model, 1 | 2) { Ok(model) } else { Err(text(&m)) }
    }

    // Don't compile a throwaway model for the capability probe. The real
    // context validates its own assets/flags and retains the 3.1 fallback.
    pub(super) fn supported(&self, dev: &Device) -> Result<u32, String> {
        Self::with_device(dev, |args| self.model(args))
    }

    pub(super) fn context(
        self: &Arc<Self>,
        dev: &Device,
        init: &CreateUpscale,
        reason: &str,
    ) -> Result<crate::release_scope::Owner<Context>, String> {
        Self::with_device(dev, |args| {
            let config = Config {
                flags: init.flags,
                render: init.max_render,
                output: init.max_upscale,
            };
            let mut m = [0; 512];
            let mut h = 0;
            unsafe {
                let model = self.model(args)?;
                let start = std::time::Instant::now();
                if (self.create)(args, self.assets.as_ptr(), &config, &mut h, &mut m) != 0
                    || h == 0
                {
                    return Err(text(&m));
                }
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let generation = NEXT.fetch_add(1, Relaxed);
                let ctx = crate::release_scope::Owner::from(Context {
                    h, generation,
                    api: self.clone(),
                });
                if (self.query)(h) != model {
                    return Err("provider model changed after probe".into());
                }
                if (self.configure)(h, 0, &mut m) != 0 {
                    return Err(text(&m));
                }
                tracing::info!(generation, reason, create_us=start.elapsed().as_micros() as u64, render=?config.render, output=?config.output, "FSR 4 context created");
                Ok(ctx)
            }
        })
    }
}
pub(super) struct Context {
    h: usize,
    pub generation: u64,
    api: Arc<Api>,
}
impl Context {
    // Optional diagnostic query; never required for loading or playing.
    #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
    pub(super) fn exposure_image(&self) -> vk::Image {
        unsafe {
            let get = self
                .api
                ._library
                .get::<unsafe extern "C" fn(usize) -> vk::Image>(b"larp_fsr4_query_exposure\0")
                .unwrap();
            let image = get(self.h);
            assert_ne!(image, vk::Image::null());
            image
        }
    }

    pub(super) fn eval(
        &self,
        cmd: vk::CommandBuffer,
        images: &[Image; 7],
        d: &DispatchUpscale,
        slot: u32,
        times: &mut Timings,
    ) -> Result<(), String> {
        if d.sharpen != 0 || d.flags != 0 {
            return Err("FSR4 ABI 2: sharpening/debug flags not supported".into());
        }
        let frame = Frame {
            render: d.render,
            output: d.upscale,
            jitter: d.jitter,
            vectors: d.vectors_scale,
            pre_exposure: d.pre_exposure,
            reset: d.reset.into(),
            slot,
        };
        let mut m = [0; 512];
        let code = unsafe {
            match self.api.dispatch_timed {
                Some(dispatch) => dispatch(self.h, cmd, images, &frame, &mut m, times),
                // Older ABI 2 library: total host time still includes its SDK work.
                None => (self.api.dispatch)(self.h, cmd, images, &frame, &mut m),
            }
        };
        if code == 0 {
            Ok(())
        } else {
            Err(text(&m))
        }
    }
}
impl Drop for Context {
    fn drop(&mut self) {
        #[cfg(all(test, not(feature = "linux-dxgi-forward")))]
        crate::gputest::witness("Vulkan FSR4 SDK release");
        unsafe { (self.api.destroy)(self.h) }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn select_fsr4_or_legacy_override() {
        for b in [None, Some("3"), Some("3.1"), Some("4")] {
            assert!(requested(Some(" FsR4 "), b));
        }
        assert!(requested(Some("fsr"), Some("4")));
        for (up, b) in [
            (None, Some("4")),
            (Some("dlss"), Some("4")),
            (Some("fsr"), None),
            (Some("fsr"), Some("3.1")),
            (Some("fsr"), Some("3")),
        ] {
            assert!(!requested(up, b));
        }
    }
    #[test]
    fn resolve_install_and_independent_overrides() {
        let home = Path::new("/home/somebody");
        let xdg = Path::new("/data");
        let dir = install_dir(Some(xdg), Some(home)).unwrap();
        assert_eq!(dir, xdg.join("larp/fsr4"));
        for invalid in [None, Some(Path::new("")), Some(Path::new("relative"))] {
            assert_eq!(
                install_dir(invalid, Some(home)).unwrap(),
                home.join(".local/share/larp/fsr4")
            );
        }
        assert_eq!(
            path("assets", None, Some(&dir), "assets").unwrap(),
            dir.join("assets")
        );
        for base in [None, Some(dir.as_path())] {
            assert_eq!(
                path("lib", Some(OsStr::new("/custom/lib.so")), base, "lib.so").unwrap(),
                Path::new("/custom/lib.so")
            );
            assert!(path("lib", Some(OsStr::new("relative.so")), base, "lib.so").is_err());
        }
        assert!(path("lib", None, None, "lib.so").is_err());
    }
    #[test]
    fn missing_install_does_not_try_to_load_a_provider() {
        let file = std::env::current_exe().unwrap();
        let absent = file.join("not-a-directory");
        assert_eq!(
            Api::load_from(&absent, &absent).err().unwrap(),
            "FSR 4 library not installed"
        );
        assert_eq!(
            Api::load_from(&file, &absent).err().unwrap(),
            "FSR 4 assets not installed"
        );
    }
    #[test]
    fn reject_other_abi_versions() {
        assert!(check_version(2).is_ok());
        assert!(check_version(1).is_err());
    }
}
