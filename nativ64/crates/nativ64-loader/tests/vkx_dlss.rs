//! DLSS under vkx on this machine's card, before any title runs: vkx selected as the runner
//! selects it (its memory, the thread adopter, nativ64's PE loader for DLSS-NR's DLL), a
//! headless device started with the DLSS features the launcher's settings ask for (the runner's
//! own mapping, `settings::from_env_at`), then each feature created once and released
//! (`vkx_dlss_probe`). Uses the GPU, so it runs only when asked:
//! `NATIV64_VKX_GPU_TEST=1 NATIV64_GPU="GeForce RTX 5090" LARP_UPSCALER=dlss ... cargo test -p
//! nativ64-loader --features vkx --test vkx_dlss -- --ignored`. One device per process: run it
//! once per combination of settings.
#![cfg(feature = "vkx")]

#[test]
#[ignore = "uses the GPU: NATIV64_VKX_GPU_TEST=1"]
fn the_dlss_features_the_settings_ask_for_start_and_create() {
    if std::env::var_os("NATIV64_VKX_GPU_TEST").is_none() {
        eprintln!("skipped: set NATIV64_VKX_GPU_TEST=1");
        return;
    }
    nativ64_loader::vkx::select(&nativ64_vkx::memory::Config {
        title_budget: "stock".into(),
        trace_vm: false,
    })
    .unwrap();
    let settings = nativ64_vkx::settings::from_env_at(|k| std::env::var(k).ok(), None);
    for line in settings.lines() {
        eprintln!("vkx setting:  {line}");
    }
    for note in &settings.notes {
        eprintln!("vkx note:     {note}");
    }
    let (w, h) = (2560, 1440);
    nativ64_vkx::device::start(&nativ64_vkx::device::Config {
        window: nativ64_vkx::device::Window::Headless,
        title: "vkx dlss test".into(),
        width: w,
        height: h,
        device_name: settings.device_name.clone(),
        dlss: settings.dlss.clone(),
        ..Default::default()
    })
    .unwrap();
    let d = &settings.dlss;
    let want = u32::from(d.sr != 0) | (u32::from(d.fg != 0) << 1) | (u32::from(d.rr) << 2) | (u32::from(d.nr) << 3);
    let status = nativ64_vkx::device::dlss_probe(w, h).unwrap();
    let names = |m: u32| {
        ["SR", "FG", "RR", "NR"]
            .iter()
            .enumerate()
            .filter(|(i, _)| m & (1 << i) != 0)
            .map(|(_, n)| *n)
            .collect::<Vec<_>>()
            .join(" ")
    };
    eprintln!(
        "vkx DLSS: asked [{}], started [{}], created at {w}x{h} [{}], FG frames {}, why: {}",
        names(want),
        names(status.active),
        names(status.created),
        status.fg_frames,
        if status.why.is_empty() { "-" } else { &status.why }
    );
    // The device stopped before the process ends: the driver's own exit teardown must not meet
    // vkx's memory thread still at work.
    nativ64_vkx::device::stop();
    assert_eq!(status.active, want, "{}", status.why);
    assert_eq!(status.created, want, "{}", status.why);
}
