//! One process for this test: the renderer's translator settings are process-wide.
use nativ64_larp::prepare::{self, Card, Host};

#[test]
fn selected_cards_prepare_the_runtime_keys() {
    // A fresh translator for each case. Pass the expected result separately from the switch.
    const CHILD: &str = "NATIV64_TEST_PREPARE_ADAPTER_CHILD";
    const SWITCH: &str = "LARP_NV_CBUFFER_ROW";
    let Ok(expected) = std::env::var(CHILD) else {
        for (mode, rows) in [(None, true), (Some("1"), true), (Some(""), true), (Some("0"), false)] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "selected_cards_prepare_the_runtime_keys"])
                .env(CHILD, rows.to_string());
            match mode {
                Some(value) => child.env(SWITCH, value),
                None => child.env_remove(SWITCH),
            };
            assert!(child.status().unwrap().success(), "{SWITCH}={mode:?}");
        }
        return;
    };
    let rows = expected.parse::<bool>().unwrap();
    let cards = [
        Card { name: "GeForce RTX 5090".into(), vendor: 0x10de, device: 0x2b85 },
        Card { name: "Radeon RX 6800 XT".into(), vendor: 0x1002, device: 0x73bf },
        Card { name: "Radeon RX 9070 XT".into(), vendor: 0x1002, device: 0x7550 },
    ];
    let mut keys = std::collections::HashSet::new();
    for (i, card) in cards.iter().enumerate() {
        let host = Host::of(&cards, Some(&card.name), None, None);
        host.apply();
        let prepared_build = prepare::build_key();
        let offline = prepare::entry_key(&prepared_build, b"fixture");
        // Before prepare supplied the vendor, the translator's NVIDIA flag stayed false.
        larp_shader::emit::set_host_nvidia(false);
        let old_key = prepare::entry_key(&prepare::build_key(), b"fixture");
        assert_eq!(offline != old_key, rows && i == 0, "{}", card.name);
        // Independent expected runtime facts, not values obtained from Host::of.
        larp_shader::emit::set_host_nvidia(i == 0);
        larp_shader::emit::set_host_amd(i != 0);
        assert_eq!(larp_gpu::native_rdna2(card.vendor.into(), card.device.into()), i == 1);
        larp_shader::emit::set_host_rdna2(i == 1);
        larp_shader::emit::set_host_wave_caps(32, if i == 0 { 32 } else { 64 });
        larp_gpu::descriptor::translate_as_host(999_999);
        let fingerprint = larp_gpu::shader_cache::translation_build_key();
        assert_eq!(prepared_build, fingerprint, "wave caps for {}", card.name);
        assert_eq!(offline, prepare::entry_key(&fingerprint, b"fixture"), "{}", card.name);
        assert!(keys.insert(fingerprint), "aliased key for {}", card.name);
    }
}
