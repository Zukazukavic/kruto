"""The composed environment."""

import unittest

from helpers import TempHome

from nativ64_launcher import compose
from nativ64_launcher.core import Core
from nativ64_launcher.settings import load_table

RUN = "/RUN-DIR"


class Defaults(TempHome):
    """With every setting at its default the run is the larp base's (the old base's Direct3D 12
    engine, the default until 2026-12-06, was removed)."""

    def test_the_defaults_are_the_larp_base(self):
        core = Core(self.paths)
        self.assertFalse(self.paths.victory_settings.exists())
        got = core.compose(RUN)
        self.assertEqual(got.errors, [])
        self.assertEqual(got.set["NATIV64_D3D12"], "larp")
        self.assertEqual(got.set["NATIV64_RUN"], str(self.paths.larp_binary))
        self.assertEqual(set(got.unset), {"NATIV64_INPUT_SCRIPT", "NATIV64_INPUT_SOCKET", "NATIV64_XG_CONSOLE_DEFAULTS", "LARP_OWNED_DURABLES"})
        lib = self.paths.vkd3d / "prefix-player" / "lib"
        self.assertEqual(got.set["LD_PRELOAD"], f"{lib}/libvkd3d-proton-d3d12core.so {lib}/libvkd3d-proton-d3d12.so")
        self.assertEqual(got.vkd3d_prefix, "prefix-player")
        self.assertFalse(got.hang_watch)
        self.assertNotIn("LARP_CAPTURE", got.set)
        self.assertEqual(got.environ({})["VKD3D_CONFIG"], "no_descriptor_heap")
        self.assertEqual(got.set["NATIV64_REFRESH_CHECK"], "0")
        self.assertNotIn("VICTORY_MENU_FILE", got.set)
        self.assertNotIn("VICTORY_THIN", got.set)
        self.assertEqual(core.differences(got), [])

    def test_rebar_only_emits_opt_in_values(self):
        core = Core(self.paths)
        key = "LARP_UPLOAD_REBAR"
        self.assertNotIn(key, core.compose(RUN).set)
        for value in ("auto", "1"):
            core.store.set(key, value)
            self.assertEqual(core.compose(RUN).set[key], value)
        core.store.set(key, "")
        self.assertNotIn(key, core.compose(RUN).set)


class DriverCache(TempHome):
    def test_a_run_gets_the_titles_own_driver_cache(self):
        got = Core(self.paths).compose(RUN)
        folder = self.paths.state / "larp-cache" / "nvidia-glcache"
        self.assertEqual(got.set["__GL_SHADER_DISK_CACHE_PATH"], str(folder))
        self.assertEqual(got.set["__GL_SHADER_DISK_CACHE_SIZE"], str(16 * 1024 ** 3))
        self.assertEqual(got.set["__GL_SHADER_DISK_CACHE_SKIP_CLEANUP"], "1")
        self.assertEqual(got.source["__GL_SHADER_DISK_CACHE_PATH"], "engine")
        self.assertFalse(folder.exists())
        compose.make_driver_cache(got.environ({}))
        self.assertTrue(folder.is_dir())
        compose.make_driver_cache({})  # no variable: nothing to make


class UpscalerOptions(TempHome):
    def assert_options(self, choices, typed):
        core = Core(self.paths)
        for profile in core.presets.profiles():
            core.store.apply_snapshot(core.presets.get(profile))
            defaults = choices.keys() - ({"LARP_UPSCALER_SCALE"} if profile.endswith((" DLSS", " FSR")) else set())
            self.assertTrue(defaults.isdisjoint(core.compose(RUN).environ({})), profile)
        for key, offered in choices.items():
            with self.subTest(key=key):
                switch = core.table.by_id(key)
                self.assertEqual((switch.group, switch.default), ("engine", ""))
                self.assertEqual([c.value for c in switch.choices], ["", *offered])
                self.assertEqual(switch.free, key in typed)
                for value in [*offered, *([typed[key]] if key in typed else [])]:
                    core.store.set(key, value)
                    self.assertEqual(core.compose(RUN).set[key], value)
                core.store.set(key, "")
                self.assertEqual(core.compose(RUN).environ({key: "inherited"})[key], "inherited")

    def test_native_super_resolution_options(self):
        self.assert_options({
            "LARP_UPSCALER_SCALE": ["1", "0.77", "0.6666667", "0.58", "0.5", "0.33333334"],
            "LARP_SHARPENING": ["0", *(f"0.{i}" for i in range(1, 10)), "1"],
            "LARP_DLSS_PRESET": ["0", *"ABCDEFGHIJKLMNO"],
            "LARP_DLSS_JITTER": ["normal", "negate"],
            "LARP_DLSS_PATH": [],
            "LARP_FSR_AUTO_EXPOSURE": ["1", "0"],
            "LARP_FSR_PRE_EXPOSURE": ["0.5", "1", "2"],
            "LARP_DLSS_VK_TRACE": ["0", "1"],
        }, {"LARP_UPSCALER_SCALE": "0.71", "LARP_SHARPENING": "0.45",
            "LARP_DLSS_PATH": "/opt/my models:/opt/ngx", "LARP_FSR_PRE_EXPOSURE": "0.125"})

    def test_motion_vector_frame_generation_options(self):
        self.assert_options({
            "LARP_FRAME_GENERATOR": ["mvfg"],
            "LARP_FRAME_GENERATION": ["off", "2x", "3x", "4x", "5x", "6x"],
            "LARP_FG_HUDLESS": ["1", "0"],
            "LARP_FG_PACE_MADE": ["1", "0"],
            "LARP_MVFG_OFF": ["nogap", "noedge", "noshade", "nocore", "noboth", "nofringe", "mvflip"],
        }, {"LARP_MVFG_OFF": "nofringe,mvflip"})


class Composition(TempHome):
    def setUp(self):
        super().setUp()
        self.fake_larp_binary()

    def test_the_window_icon_goes_to_the_run_once_the_launcher_wrote_it(self):
        core = Core(self.paths)
        self.assertNotIn("NATIV64_WINDOW_ICON_PNG", core.compose(RUN).environ({}))
        self.paths.window_icon.parent.mkdir(parents=True, exist_ok=True)
        self.paths.window_icon.write_bytes(b"\x89PNG")
        self.assertEqual(core.compose(RUN).environ({})["NATIV64_WINDOW_ICON_PNG"], str(self.paths.window_icon))

    def test_dlss_keeps_other_vkd3d_flags_and_disables_descriptor_heap(self):
        core = Core(self.paths)
        for saved in (False, True):
            if saved:
                core.store.set("LARP_UPSCALER", "off")
            off = core.compose(RUN)
            self.assertNotIn("LARP_UPSCALER", off.environ({}))
            self.assertEqual(off.environ({"LARP_UPSCALER": "dlss"})["LARP_UPSCALER"], "dlss")
        core.store.set("LARP_UPSCALER", "dlss")
        for extra, expected in (
            ("", "no_descriptor_heap"),
            ("VKD3D_CONFIG=fault,breadcrumbs,custom", "fault,breadcrumbs,custom,no_descriptor_heap"),
            ("VKD3D_CONFIG=no_descriptor_heap,fault", "no_descriptor_heap,fault"),
            ("-u VKD3D_CONFIG", "no_descriptor_heap"),
        ):
            with self.subTest(extra=extra):
                core.store.set_many({}, extra=extra)
                env = core.compose(RUN).environ({})
                self.assertEqual(env["LARP_UPSCALER"], "dlss")
                self.assertEqual(env["VKD3D_CONFIG"], expected)
        core.store.set_many({}, extra="LARP_UPSCALER=off VKD3D_CONFIG=fault,custom")
        self.assertEqual(core.compose(RUN).environ({})["VKD3D_CONFIG"], "fault,custom,no_descriptor_heap")

    def test_fsr_disables_descriptor_heap_without_replacing_other_flags(self):
        core = Core(self.paths)
        switch = core.table.by_id("LARP_UPSCALER")
        self.assertEqual([(c.value, c.label) for c in switch.choices], [
            ("off", "Off"), ("dlss", "DLSS (experimental, NVIDIA only)"),
            ("fsr4", "FSR 4 (experimental)"), ("fsr", "FSR 3.1"),
        ])
        self.assertNotIn("LARP_UPSCALER", core.compose(RUN).environ({}))
        for setting, extra, expected in (
            ("fsr4", "-u VKD3D_CONFIG", "no_descriptor_heap"),
            ("fsr", "-u VKD3D_CONFIG", "no_descriptor_heap"),
            ("fsr", "VKD3D_CONFIG=fault", "fault,no_descriptor_heap"),
            ("off", "LARP_UPSCALER=fsr VKD3D_CONFIG=fault,breadcrumbs", "fault,breadcrumbs,no_descriptor_heap"),
            ("off", "VKD3D_CONFIG=fault", "fault,no_descriptor_heap"),
        ):
            with self.subTest(setting=setting, extra=extra):
                core.store.set_many({"LARP_UPSCALER": setting}, extra=extra)
                self.assertEqual(core.compose(RUN).environ({})["VKD3D_CONFIG"], expected)

    def test_descriptor_path_merges_inherited_flags(self):
        c = Core(self.paths).compose(RUN)
        for config, expected in (("fault,custom", "fault,custom,no_descriptor_heap"),
                                 ("no_descriptor_heap,fault", "no_descriptor_heap,fault")):
            self.assertEqual(c.environ({"VKD3D_CONFIG": config})["VKD3D_CONFIG"], expected)

    def test_descriptor_heap_experiment_skips_only_the_automatic_flag(self):
        core = Core(self.paths)
        key = "NATIV64_VKD3D_DESCRIPTOR_HEAP"
        switch = core.table.by_id(key)
        self.assertEqual((switch.page, switch.experiment), ("developer", True))
        core.store.set("LARP_UPSCALER", "dlss")
        self.assertNotIn("VKD3D_CONFIG", core.compose(RUN).environ({key: "1"}))
        core.store.set(key, "1")
        for config in ("fault", "fault,no_descriptor_heap"):
            self.assertEqual(core.compose(RUN).environ({"VKD3D_CONFIG": config})["VKD3D_CONFIG"], config)

    def test_resolution_leaves_the_default_alone_and_honors_overrides(self):
        core = Core(self.paths)
        key = "LARP_RESOLUTION"
        switch = core.table.by_id(key)
        self.assertEqual(switch.choices[0].label, "No launcher override")
        wide = ["2560x1080", "3440x1440", "5120x1440"]
        self.assertEqual([c.value for c in switch.choices], ["", "1920x1080", "2560x1440", "3840x2160", *wide])
        self.assertNotIn(key, core.compose(RUN).environ({}))
        default = core.compose(RUN).set
        for size in ["2560x1440", *wide]:
            core.store.set(key, size)
            self.assertEqual(core.compose(RUN).set, {**default, key: size})
        core.store.set_many({key: ""}, extra="")
        self.assertEqual(core.compose(RUN).environ({key: "1920x1080"})[key], "1920x1080")
        core.store.set_many({}, extra="LARP_RESOLUTION=3840x2160")
        self.assertEqual(core.compose(RUN).environ({key: "1920x1080"})[key], "3840x2160")

    def test_frame_rate_cap_in_play_profiles(self):
        core = Core(self.paths)
        key = "LARP_FRAME_RATE"
        switch = core.table.by_id(key)
        self.assertEqual((switch.group, switch.default, switch.free), ("engine", "", False))
        self.assertEqual([c.value for c in switch.choices], ["", "30", "40", "60", "120", "240"])
        for profile in core.presets.profiles():
            with self.subTest(profile=profile):
                core.store.apply_snapshot(core.presets.get(profile))
                self.assertEqual(core.compose(RUN).environ({})[key], "60")
                core.store.set(key, "120")
                self.assertEqual(core.compose(RUN).environ({key: "40"})[key], "120")
                core.store.set(key, "")
                c = core.compose(RUN)
                self.assertNotIn(key, c.environ({}))
                self.assertEqual(c.environ({key: "40"})[key], "40")

    def test_saved_frame_rate_extra_still_wins(self):
        core = Core(self.paths)
        key = "LARP_FRAME_RATE"
        core.store.apply_snapshot({"values": {}, "extra": "LARP_FRAME_RATE=60"})
        core.store.set(key, "120")
        c = core.compose(RUN)
        self.assertEqual(c.errors + c.warnings, [])
        self.assertEqual([line for line in c.lines() if key in line], ["LARP_FRAME_RATE=60"])
        self.assertEqual(c.environ({key: "40"})[key], "60")

    def test_window_title_unless_the_extra_line_sets_it(self):
        core = Core(self.paths)
        self.assertEqual(core.compose(RUN).set["NATIV64_WINDOW_TITLE"], "nativ64 launcher 1.5.0")
        core.store.set_many({}, extra='NATIV64_WINDOW_TITLE="My window"')
        self.assertEqual(core.compose(RUN).set["NATIV64_WINDOW_TITLE"], "My window")

    def test_settings_file_lines_apply_and_menu_lines_do_not(self):
        self.paths.victory_settings.parent.mkdir(parents=True)
        self.paths.victory_settings.write_text(
            "# comment\r\nVICTORY_MENU_DLSS=quality\r\nVICTORY_DSP_GAIN=1\r\nVICTORY_REFRESH_CHECK=\r\n"
            " VICTORY_SOMETHING = 7 \r\nNOT_VICTORY=1\r\n")
        c = Core(self.paths).compose(RUN)
        self.assertEqual(c.set["LARP_DSP_GAIN"], "1")
        self.assertNotIn("NATIV64_REFRESH_CHECK", c.set)
        self.assertIn("NATIV64_REFRESH_CHECK", c.unset)
        self.assertNotIn("VICTORY_SOMETHING", c.set)
        self.assertNotIn("VICTORY_MENU_DLSS", c.set)
        self.assertNotIn("NOT_VICTORY", c.set)

    def test_win32_shim_still_reads_legacy_library_overrides(self):
        self.paths.victory_settings.parent.mkdir(parents=True)
        self.paths.victory_settings.write_text("VICTORY_DXGI_LIBRARY=/dxgi.so\nVICTORY_DXCOMPILER=/dxc.so\n")
        env = Core(self.paths).compose(RUN).set
        self.assertEqual((env["LARP_DXGI_LIBRARY"], env["LARP_DXCOMPILER"]), ("/dxgi.so", "/dxc.so"))

    def test_extra_engine_assignments_cannot_select_an_invalid_runner(self):
        core = Core(self.paths)
        for value in ("", "victory", "LARP", "larp"):
            with self.subTest(value=value):
                core.store.set_many({}, extra=f"NATIV64_D3D12={value} OTHER=kept")
                c = core.compose(RUN)
                self.assertEqual(c.set["NATIV64_D3D12"], "larp")
                self.assertEqual(c.set["OTHER"], "kept")
                self.assertEqual(len(c.warnings), int(value != "larp"))
                if c.warnings:
                    self.assertIn(f"NATIV64_D3D12={value}", c.warnings[0])

    def test_xg_layout_override_is_dropped(self):
        var = "NATIV64_XG_CONSOLE_DEFAULTS"
        self.paths.victory_settings.parent.mkdir(parents=True)
        self.paths.victory_settings.write_text("VICTORY_XG_CONSOLE_DEFAULTS=1\n")
        core = Core(self.paths)
        for extra in (core.store.extra(), f"{var}=1"):
            with self.subTest(extra=extra):
                core.store.set_many({}, extra=extra)
                c = core.compose(RUN)
                self.assertIn(var, c.unset)
                self.assertNotIn(var, c.environ({var: "1"}))
                warnings = c.warnings
                self.assertEqual(len(warnings), 1)
                self.assertIn(f"{var}=1", warnings[0])
                self.assertEqual(c.notes, warnings)

    def test_captures_use_the_larp_bundle(self):
        core = Core(self.paths)
        core.store.set("captures", "on")
        folder = f"{RUN}/frames"
        expected = {"LARP_CAPTURE": folder, "LARP_CAPTURE_WORLD": "1", "LARP_CAPTURE_BEFORE_WORLD": "0",
                    "LARP_CAPTURE_WORLD_EVERY": "64", "LARP_CAPTURE_FRAMES": "150,300,600,1200"}
        c = core.compose(RUN)
        self.assertEqual({k: v for k, v in c.set.items() if k.startswith(("LARP_CAPTURE", "VICTORY_CAPTURE"))}, expected)
        core.store.set("captures", "off")
        self.assertFalse(any(k.startswith("LARP_CAPTURE") for k in core.compose(RUN).set))

    def test_extra_line_can_override_or_unset_capture_variables(self):
        core = Core(self.paths)
        core.store.set_many({"captures": "on"}, extra="LARP_CAPTURE=/custom -u LARP_CAPTURE_FRAMES")
        c = core.compose(RUN)
        self.assertIn("LARP_CAPTURE_FRAMES", c.unset)
        self.assertEqual(c.set["LARP_CAPTURE"], "/custom")
        self.assertIn("LARP_CAPTURE=/custom    [extra]", core.differences(c))

    def test_own_switches_and_bundles(self):
        core = Core(self.paths)
        core.store.set("NATIV64_WINDOW", "windowed")
        core.store.set("VKD3D_PREFIX", "prefix-diag2s")
        core.store.set("captures", "on")
        core.store.set("hang-watch", "on")
        core.store.set("VKD3D_CONFIG", "fault")
        c = core.compose(RUN)
        self.assertEqual(c.set["NATIV64_WINDOW"], "windowed")
        self.assertNotIn("VKD3D_PREFIX", c.set)
        self.assertIn("/prefix-diag2s/lib/libvkd3d-proton-d3d12core.so", c.set["LD_PRELOAD"])
        self.assertEqual(c.set["LARP_CAPTURE"], f"{RUN}/frames")
        self.assertTrue(c.hang_watch)
        self.assertEqual(c.environ({})["VKD3D_CONFIG"], "fault,no_descriptor_heap")
        diffs = core.differences(c)
        text = "\n".join(diffs)
        for part in ("NATIV64_WINDOW=windowed", "prefix-diag2s", "hang watcher on", "VKD3D_CONFIG=fault",
                     f"LARP_CAPTURE={RUN}/frames"):
            self.assertIn(part, text)
        self.assertFalse(self.paths.victory_settings.exists(), "no VICTORY_* switch was changed")

    def test_title_affinity_is_opt_in(self):
        core = Core(self.paths)
        key = "NATIV64_THREAD_AFFINITY"
        switch = core.table.by_id(key)
        self.assertEqual((switch.group, switch.default), ("console", ""))
        self.assertNotIn(key, core.compose(RUN).environ({}))
        core.store.set(key, "1")
        self.assertEqual(core.compose(RUN).environ({})[key], "1")
        for profile in core.presets.profiles():
            core.store.apply_snapshot(core.presets.get(profile))
            self.assertNotIn(key, core.compose(RUN).environ({}), profile)

    def test_processor_count_is_unset_by_default_and_takes_typed_numbers(self):
        core = Core(self.paths)
        key = "NATIV64_CPU_LIMIT"
        switch = core.table.by_id(key)
        self.assertTrue(switch.free)
        self.assertNotIn(key, core.compose(RUN).environ({}))
        for value in ("16", "28"):
            core.store.set(key, value)
            self.assertEqual(core.compose(RUN).environ({})[key], value)
        core.store.set(key, "auto")
        self.assertNotIn(key, core.compose(RUN).environ({}))

    def test_frame_generation_is_the_drivers_variable_and_off_by_default(self):
        core = Core(self.paths)
        self.assertNotIn("NVPRESENT_ENABLE_SMOOTH_MOTION", core.compose(RUN).set)
        core.store.set("NVPRESENT_ENABLE_SMOOTH_MOTION", "1")
        c = core.compose(RUN)
        self.assertEqual(c.set["NVPRESENT_ENABLE_SMOOTH_MOTION"], "1")
        self.assertIn("NVPRESENT_ENABLE_SMOOTH_MOTION=1", "\n".join(core.differences(c)))
        self.assertFalse(self.paths.victory_settings.exists(), "not a VICTORY_* switch")

    def test_the_screen_is_passed_through_and_absent_when_unset(self):
        core = Core(self.paths)
        c = core.compose(RUN)
        self.assertNotIn("NATIV64_OUTPUT", c.set)
        self.assertNotIn("NATIV64_OUTPUT", c.unset)
        self.assertNotIn("NATIV64_OUTPUT", c.environ({}))
        core.store.set("NATIV64_OUTPUT", "HDMI-A-3")
        c = core.compose(RUN)
        self.assertEqual(c.set["NATIV64_OUTPUT"], "HDMI-A-3")
        self.assertEqual(c.source["NATIV64_OUTPUT"], "launcher")
        self.assertIn("NATIV64_OUTPUT=HDMI-A-3", "\n".join(core.differences(c)))
        self.assertFalse(self.paths.victory_settings.exists(), "not a VICTORY_* switch")
        core.store.set("NATIV64_OUTPUT", "")
        c = core.compose(RUN)
        self.assertNotIn("NATIV64_OUTPUT", c.set)
        self.assertNotIn("NATIV64_OUTPUT", c.unset)
        self.assertNotIn("NATIV64_OUTPUT", core.store.own().values)

    def test_extra_line(self):
        core = Core(self.paths)
        core.store.set_many({}, extra="FOO=1 'BAR=a b' -u VICTORY_THIN NATIV64_INPUT_SCRIPT=/x bad")
        c = core.compose(RUN)
        self.assertEqual(c.set["FOO"], "1")
        self.assertEqual(c.set["BAR"], "a b")
        self.assertIn("VICTORY_THIN", c.unset)
        self.assertIn("NATIV64_INPUT_SCRIPT", c.unset)
        self.assertNotIn("NATIV64_INPUT_SCRIPT", c.set)
        self.assertTrue(c.notes)
        self.assertEqual(len(c.errors), 1)

    def test_environ_applies_unsets_then_sets(self):
        c = Core(self.paths).compose(RUN)
        env = c.environ({"NATIV64_INPUT_SCRIPT": "x", "KEEP": "1", "VICTORY_THIN": "0"})
        self.assertNotIn("NATIV64_INPUT_SCRIPT", env)
        self.assertEqual(env["KEEP"], "1")
        self.assertEqual(env["VICTORY_THIN"], "0")


if __name__ == "__main__":
    unittest.main()
