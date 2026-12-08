//! Activate the import forwarders and the title overrides as one set, before guest entry.

use crate::imports;
use larp_gpu::{dlss, dlssfg, ffx, fsr};

pub(super) fn install(hash: &str, base: usize, check_only: bool) {
    if !imports::upscaler_wanted() {
        return;
    }
    let outcome = match larp_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode) {
        None => Err("no upscaler hooks for this build".into()),
        Some(mode) => activate(
            check_only,
            prepare,
            |replace| super::place_upscaler(base, &mode, replace),
            || super::camera_source(hash, base),
            || {
                for line in dlssfg::prepare() {
                    tracing::info!("upscaler: {line}");
                }
            },
        ),
    };
    if let Err(why) = &outcome {
        dlss::not_used(why);
        tracing::info!(%why, "upscaler: title-owned; replacement dispatches=0");
    }
    super::done("upscaler", outcome, super::QUIET);
}

fn prepare() -> Result<(), String> {
    // prepare may create the shared host device before D3D12XboxCreateDevice.
    crate::d3d12::setup();
    prepared(
        [
            (dlss::DLSS, "DLSS", dlss::prepare()),
            (dlss::FSR, "FSR", fsr::prepare(ffx::Library::Amd)),
            (dlss::DITTO, "DittoSR", fsr::prepare(ffx::Library::Ditto)),
        ],
        dlss::answers,
    )
}

fn prepared(results: [(u32, &str, Result<String, String>); 3], answers: impl FnOnce() -> bool) -> Result<(), String> {
    let mut any = false;
    for (id, name, result) in results {
        match result {
            Ok(note) => {
                tracing::info!("upscaler: {name}: {note}");
                any = true;
            }
            Err(why) => {
                tracing::info!("upscaler: {name} not available: {why}");
                dlss::missing(id, &why);
            }
        }
    }
    if !any {
        Err("no replacement provider available".into())
    } else if !answers() {
        // A different provider being ready isn't permission to take a native mode-7 context.
        Err("the selected upscaler cannot answer".into())
    } else {
        Ok(())
    }
}

fn activate(
    check_only: bool,
    prepare: impl FnOnce() -> Result<(), String>,
    place: impl FnOnce(bool) -> Result<(), String>,
    camera: impl FnOnce() -> bool,
    prepare_fg: impl FnOnce(),
) -> Result<&'static str, String> {
    let ready = if check_only {
        Err("--check: skipped upscaler provider preparation".into())
    } else if let Some(name) = imports::missing_upscaler_import() {
        Err(format!("no bound import {name}"))
    } else {
        prepare()
    };
    if let Err(why) = ready {
        // Observe the pick without changing it. The unarmed imports call the title even
        // when it picks FidelityFX itself; a pick of 7 alone does not establish a dispatch.
        return Err(match place(false) {
            Ok(()) => why,
            Err(e) => format!("{why}; pick not observed: {e}"),
        });
    }
    place(true)?;
    imports::arm_upscaler()?;
    if !camera() {
        return Ok("4 imports armed; frame generation off: no camera");
    }
    prepare_fg();
    Ok("4 imports armed; camera registered")
}

#[cfg(test)]
mod tests {
    use super::*;
    use nativ64::import_hook::Import;
    use std::{
        cell::RefCell,
        ffi::c_void,
        ptr::{null, null_mut},
    };

    type Slot = *mut *mut c_void;
    extern "win64" fn create(slot: Slot, _: *const u8, _: *const c_void) -> u32 {
        unsafe { slot.write(std::ptr::dangling_mut::<u8>().cast()) };
        10
    }
    extern "win64" fn destroy(_: Slot, _: *const c_void) -> u32 {
        11
    }
    extern "win64" fn dispatch(_: Slot, _: *const u8) -> u32 {
        12
    }
    extern "win64" fn query(_: Slot, _: *mut u8) -> u32 {
        13
    }

    // Both the title imports and the real dlss settings are process-lifetime state. Each
    // case gets its own binder. Substitute only for the stages that need a device/image.
    #[test]
    fn four_calls_switch_together_and_camera_gates_only_fg() {
        const CASE: &str = "NATIV64_TEST_UPSCALER";
        let Ok(case) = std::env::var(CASE) else {
            for case in [
                "check only",
                "missing import",
                "no providers",
                "other provider",
                "detour refused",
                "no camera",
                "ready",
            ] {
                let out = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "hooks::upscaler::tests::four_calls_switch_together_and_camera_gates_only_fg",
                        "--nocapture",
                    ])
                    .env(CASE, case)
                    .env("LARP_UPSCALER", "fsr")
                    .env("LARP_LOG", "info")
                    .output()
                    .unwrap();
                let log = String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success(), "{case}: {log}");
                assert!(
                    log.contains("observed ffxDispatch calls this session dispatches=1"),
                    "{case}: {log}"
                );
                assert!(
                    log.contains("dispatches=1") && log.contains("render=1280x720") && log.contains("output=1920x1080"),
                    "{case}: {log}"
                );
            }
            return;
        };
        crate::logging();
        let mut slots = [
            create as *const (),
            destroy as *const (),
            dispatch as *const (),
            query as *const (),
        ]
        .map(|p| p as usize);
        for (i, slot) in slots.iter_mut().enumerate() {
            if i == 3 && case == "missing import" {
                continue;
            }
            let import = Import {
                importer: "",
                module: imports::UPSCALER_DLL,
                name: imports::UPSCALER[i],
                address: *slot as u64,
                from_package: true,
            };
            *slot = imports::bound(&import).unwrap() as usize;
        }
        let steps = RefCell::new(Vec::new());
        let outcome = activate(
            case == "check only",
            || {
                steps.borrow_mut().push("providers");
                let provider = |ready: bool| {
                    if ready {
                        Ok("ready".into())
                    } else {
                        Err("unavailable".into())
                    }
                };
                prepared(
                    [
                        (dlss::DLSS, "DLSS", provider(case == "other provider")),
                        (
                            dlss::FSR,
                            "FSR",
                            provider(case != "other provider" && case != "no providers"),
                        ),
                        (dlss::DITTO, "DittoSR", provider(false)),
                    ],
                    || case != "other provider",
                )
            },
            |replace| {
                assert!(!imports::upscaler_armed());
                steps.borrow_mut().push(if replace { "detours" } else { "observer" });
                if case == "detour refused" {
                    Err("reset detour refused".into())
                } else {
                    Ok(())
                }
            },
            || {
                assert!(imports::upscaler_armed());
                steps.borrow_mut().push("camera");
                case != "no camera"
            },
            || steps.borrow_mut().push("FG"),
        );
        let expected: &[&str] = match case.as_str() {
            "check only" | "missing import" => &["observer"],
            "no providers" | "other provider" => &["providers", "observer"],
            "detour refused" => &["providers", "detours"],
            "no camera" => &["providers", "detours", "camera"],
            "ready" => &["providers", "detours", "camera", "FG"],
            _ => unreachable!(),
        };
        if case == "check only" {
            assert!(outcome.as_ref().unwrap_err().contains("--check: skipped upscaler provider preparation"));
        }
        assert_eq!(steps.into_inner(), expected);
        let armed = matches!(case.as_str(), "ready" | "no camera");
        assert_eq!(outcome.is_ok(), armed);
        assert_eq!(imports::upscaler_armed(), armed);
        if armed {
            // Preparation succeeded at the fake seam, but the selected provider cannot
            // answer after the reset. Keep the imports armed and create a title context.
            dlss::ask_upscaler(Some(dlss::FSR));
            dlss::missing(dlss::FSR, "simulated provider failure");
            dlss::resetting();
            assert!(!dlss::answers());
        }
        let mut handle = null_mut();
        let mut desc = [0u32; 0x1b0 / 4];
        desc[0] = 0x0001_0001;
        desc[0x178 / 4..0x188 / 4].copy_from_slice(&[1280, 720, 1920, 1080]);
        let result = unsafe {
            let c: extern "win64" fn(Slot, *const u8, *const c_void) -> u32 = std::mem::transmute(slots[0]);
            let d: extern "win64" fn(Slot, *const c_void) -> u32 = std::mem::transmute(slots[1]);
            let f: extern "win64" fn(Slot, *const u8) -> u32 = std::mem::transmute(slots[2]);
            let q: extern "win64" fn(Slot, *mut u8) -> u32 = std::mem::transmute(slots[3]);
            [
                c(&mut handle, null(), null()),
                f(&mut handle, desc.as_ptr().cast()),
                q(&mut handle, null_mut()),
                d(&mut handle, null()),
            ]
        };
        assert_eq!(result, [10, 12, 13, 11]);
        assert_eq!(handle, std::ptr::dangling_mut::<u8>().cast());
        imports::report_upscaler();
    }
}
