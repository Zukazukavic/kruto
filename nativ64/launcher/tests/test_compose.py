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
        self.assertEqual((got.set["NATIV64_VICTORY_HOST"], got.source["NATIV64_VICTORY_HOST"]), ("larp", "default"))
        self.assertEqual(got.set["NATIV64_D3D12"], "larp")
        self.assertEqual(got.set["NATIV64_RUN"], str(self.paths.larp_binary))
        self.assertIn("VICTORY_XG_CONSOLE_DEFAULTS", got.unset)
        self.assertEqual(set(got.unset) - {"VICTORY_XG_CONSOLE_DEFAULTS"}, {"NATIV64_INPUT_SCRIPT", "NATIV64_INPUT_SOCKET"})
        lib = self.paths.vkd3d / "prefix-diag2" / "lib"
        self.assertEqual(got.set["LD_PRELOAD"], f"{lib}/libvkd3d-proton-d3d12core.so {lib}/libvkd3d-proton-d3d12.so")
        self.assertEqual(got.vkd3d_prefix, "prefix-diag2")
        self.assertTrue(got.hang_watch)
        self.assertEqual(got.set["VICTORY_CAPTURE"], f"{RUN}/frames")
        self.assertEqual(got.set["VICTORY_MENU_FILE"], str(self.paths.victory_settings))
        self.assertEqual(core.differences(got), [])

    def test_table_defaults_agree_with_the_played_set(self):
        played = dict(compose.read_played_set(self.paths.played_set))
        for s in load_table().switches:
            if s.var in played:
                self.assertEqual(s.default, played[s.var], s.var)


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


class Composition(TempHome):
    def test_settings_file_lines_apply_and_menu_lines_do_not(self):
        self.paths.victory_settings.parent.mkdir(parents=True)
        self.paths.victory_settings.write_text(
            "# comment\r\nVICTORY_MENU_DLSS=quality\r\nVICTORY_AMBIENT=1\r\nVICTORY_AMBIENT_AIR=\r\n"
            " VICTORY_SOMETHING = 7 \r\nNOT_VICTORY=1\r\n")
        c = Core(self.paths).compose(RUN)
        self.assertEqual(c.set["VICTORY_AMBIENT"], "1")
        self.assertNotIn("VICTORY_AMBIENT_AIR", c.set)
        self.assertIn("VICTORY_AMBIENT_AIR", c.unset)
        self.assertEqual(c.set["VICTORY_SOMETHING"], "7")
        self.assertNotIn("VICTORY_MENU_DLSS", c.set)
        self.assertNotIn("NOT_VICTORY", c.set)

    def test_ultrawide_reaches_the_run_only_when_chosen(self):
        core = Core(self.paths)
        self.assertNotIn("VICTORY_ULTRAWIDE", core.compose(RUN).set)
        core.store.set("VICTORY_ULTRAWIDE", "3440x1440")
        self.assertEqual(core.compose(RUN).set["VICTORY_ULTRAWIDE"], "3440x1440")

    def test_view_finish_guard_is_turned_off_only_when_chosen(self):
        core = Core(self.paths)
        self.assertNotIn("VICTORY_VIEW_FINISH_GUARD", core.compose(RUN).set)
        core.store.set("VICTORY_VIEW_FINISH_GUARD", "0")
        self.assertEqual(core.compose(RUN).set["VICTORY_VIEW_FINISH_GUARD"], "0")

    def test_a_typed_stream_budget_reaches_the_run(self):
        core = Core(self.paths)
        self.assertNotIn("VICTORY_STREAM_BUDGET_MB", core.compose(RUN).set)
        core.store.set("VICTORY_STREAM_BUDGET_MB", "1800")
        self.assertEqual(core.compose(RUN).set["VICTORY_STREAM_BUDGET_MB"], "1800")

    def test_root_sizes_reach_the_run(self):
        core = Core(self.paths)
        self.assertNotIn("VICTORY_ROOT_SIZES", core.compose(RUN).set)
        core.store.set("VICTORY_ROOT_SIZES", "check")
        self.assertEqual(core.compose(RUN).set["VICTORY_ROOT_SIZES"], "check")

    def test_own_switches_and_bundles(self):
        core = Core(self.paths)
        core.store.set("NATIV64_WINDOW", "windowed")
        core.store.set("VKD3D_PREFIX", "prefix-diag2s")
        core.store.set("captures", "off")
        core.store.set("hang-watch", "off")
        core.store.set("VKD3D_CONFIG", "")
        c = core.compose(RUN)
        self.assertEqual(c.set["NATIV64_WINDOW"], "windowed")
        self.assertNotIn("VKD3D_PREFIX", c.set)
        self.assertIn("/prefix-diag2s/lib/libvkd3d-proton-d3d12core.so", c.set["LD_PRELOAD"])
        self.assertFalse(any(k.startswith("VICTORY_CAPTURE") for k in c.set))
        self.assertFalse(c.hang_watch)
        self.assertIn("VKD3D_CONFIG", c.unset)
        diffs = core.differences(c)
        text = "\n".join(diffs)
        for part in ("NATIV64_WINDOW=windowed", "prefix-diag2s", "hang watcher off", "-u VKD3D_CONFIG",
                     "VICTORY_CAPTURE not set"):
            self.assertIn(part, text)
        self.assertFalse(self.paths.victory_settings.exists(), "no VICTORY_* switch was changed")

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
        self.assertEqual(env["VICTORY_THIN"], "1")


if __name__ == "__main__":
    unittest.main()
