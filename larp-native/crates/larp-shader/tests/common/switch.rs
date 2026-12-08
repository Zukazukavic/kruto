/// Check default-on switch digests in fresh processes: the emitter caches its switches.
pub fn check_modes(switch: &str, fixed: &[(&str, &str)], off: &str, on: &str, digest: impl FnOnce() -> blake3::Hash) {
    const EXPECTED: &str = "TEST_SWITCH_EXPECTED_DIGEST";
    if let Ok(expected) = std::env::var(EXPECTED) {
        assert_eq!(digest().to_hex().as_str(), expected);
        return;
    }
    let thread = std::thread::current();
    let test = thread.name().expect("test thread name");
    for (mode, expected) in [(None, on), (Some("1"), on), (Some(""), on), (Some("0"), off)] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("LARP_") {
                child.env_remove(key);
            }
        }
        // Fix the two settings whose defaults differ between Wine and Windows.
        child.env("LARP_LOOP_EXIT", "0").env("LARP_JOIN_EDGES", "0");
        child.envs(fixed.iter().copied());
        if let Some(value) = mode {
            child.env(switch, value);
        }
        let output = child.args(["--exact", test]).env(EXPECTED, expected).output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("1 passed"), "mode {mode:?}: {stdout}");
    }
}
