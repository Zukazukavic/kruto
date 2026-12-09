"""The switch table, victory-settings.txt, the launcher's own file and presets."""

import json
import tempfile
import tomllib
import unittest
from pathlib import Path

from helpers import TempHome

from nativ64_launcher.core import Core
from nativ64_launcher.settings import TABLE, load_table, read_victory_file


class Table(unittest.TestCase):
    def test_every_entry_is_complete(self):
        t = load_table()
        self.assertGreaterEqual(len(t.switches), 49)
        for s in t.switches:
            self.assertTrue(s.label and s.description and s.choices, s.id)
            self.assertIsNotNone(s.choice_for(s.default), s.id)
            self.assertNotIn("\n", s.description)
            values = [c.value for c in s.choices]
            self.assertEqual(len(values), len(set(values)), s.id)

    def test_one_entry_adds_a_switch(self):
        data = TABLE.read_text() + '''
[[switch]]
var = "VICTORY_NEW_THING"
group = "window"
label = "New thing"
description = "A test entry."
default = ""
choices = [{ value = "", label = "Off" }, { value = "1", label = "On" }]
'''
        tomllib.loads(data)
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "t.toml"
            p.write_text(data)
            t = load_table(p)
        s = t.by_id("VICTORY_NEW_THING")
        self.assertTrue(s.in_victory_file)

    def test_experiments_are_marked(self):
        t = load_table()
        for g in ("speed",):
            for s in t.switches:
                if s.group == g:
                    self.assertTrue(s.experiment, s.id)

    def test_the_gamepad_can_be_left_unread(self):
        s = load_table().by_var("NATIV64_PAD")
        self.assertEqual((s.label, s.group, s.default, s.apply, s.experiment),
                         ("Gamepad", "console", "", "env", False))
        self.assertEqual([c.value for c in s.choices], ["", "sdl", "js", "off"])

    def test_keyboard_and_mouse_switches_are_off_by_default(self):
        # nativ64 gameinput.rs `Look::from`, gameinput/bindings.rs `asked`
        t = load_table()
        for var, values in (("NATIV64_CONTROLS", ["", "pc"]), ("NATIV64_CONTROLS_INI", [""]),
                            ("NATIV64_MOUSE_DEADZONE", ["", "0.24"]), ("NATIV64_MOUSE_INVERT_Y", ["", "1"]),
                            ("NATIV64_WHEEL_INVERT", ["", "1"])):
            s = t.by_var(var)
            self.assertEqual((s.group, s.default, s.apply, s.in_victory_file), ("console", "", "env", False), var)
            self.assertEqual([c.value for c in s.choices], values, var)
        self.assertTrue(t.by_var("NATIV64_CONTROLS_INI").free)

    def test_rumble_and_dualsense_switches_are_off_by_default(self):
        # nativ64 gameinput/rumble.rs `enabled`, gameinput/playstation.rs `parse_lightbar`,
        t = load_table()
        rumble = t.by_var("NATIV64_RUMBLE")
        self.assertEqual((rumble.default, [c.value for c in rumble.choices], rumble.in_victory_file), ("", ["", "1"], False))
        light = t.by_var("NATIV64_DS_LIGHTBAR")
        self.assertEqual((light.default, light.free, light.in_victory_file), ("", True, False))

    def test_console_is_a_choice_not_an_experiment(self):
        t = load_table()
        s = t.by_var("NATIV64_CONSOLE_MODE")
        self.assertEqual((s.label, s.group, s.default, s.apply, s.experiment),
                         ("Console", "console", "", "env", False))
        self.assertIn(("console", "Console"), t.groups)
        self.assertEqual([(c.value, c.label) for c in s.choices], [
            ("", "Series X (as before)"),
            ("series-x", "Series X (told in the registry)"),
            ("series-s", "Series S (smaller picture; crashed in run 28)"),
        ])
        self.assertIn("crashed in its one run", s.description)
        self.assertFalse(s.in_victory_file)

    def test_window_choices_are_values_the_backend_knows(self):
        # wsi/wayland.rs `parse_mode`: not set, fullscreen, windowed, windowed:WxH
        import re
        s = load_table().by_var("NATIV64_WINDOW")
        self.assertIn("floating window", s.description)
        self.assertEqual((s.default, s.apply, s.experiment), ("", "env", False))
        values = [c.value for c in s.choices]
        self.assertEqual(values[:3], ["", "fullscreen", "windowed"])
        sizes = [v.removeprefix("windowed:") for v in values[3:]]
        self.assertEqual(sizes, ["1280x720", "1600x900", "1920x1080", "2560x1440"])
        for size in sizes:
            w, h = map(int, re.fullmatch(r"(\d+)x(\d+)", size).groups())
            self.assertEqual(w * 9, h * 16, size)
        self.assertEqual(s.choice_for("").label, "Maximized")
        self.assertFalse(s.free)

    def test_the_screen_is_typed_in_and_unset_by_default(self):
        # wsi/wayland.rs `pick_output`: a connector name, or not set
        t = load_table()
        s = t.by_var("NATIV64_OUTPUT")
        self.assertEqual((s.label, s.group, s.default, s.apply, s.experiment, s.free),
                         ("Screen", "window", "", "env", False, True))
        ids = [x.id for x in t.switches]
        self.assertEqual(ids.index("NATIV64_OUTPUT"), ids.index("NATIV64_WINDOW") + 1)
        self.assertEqual([c.value for c in s.choices], [""])
        self.assertIn("HDMI-A-3", s.description)
        self.assertIn("kscreen-doctor -o", s.description)
        self.assertFalse(s.in_victory_file)
        self.assertTrue(s.is_default(""))
        self.assertIsNone(s.choice_for("HDMI-A-3"))
        self.assertFalse(s.is_default("HDMI-A-3"))
        self.assertEqual([x.id for x in t.switches if x.free and x.group == "window"],
                         ["NATIV64_OUTPUT", "NATIV64_WINDOW_SIZE"])

    def test_the_window_size_is_typed_in_and_unset_by_default(self):
        # wsi/wayland.rs `mode_with_size`: WxH, or not set
        s = load_table().by_var("NATIV64_WINDOW_SIZE")
        self.assertEqual((s.label, s.group, s.default, s.apply, s.experiment, s.free),
                         ("Window size", "window", "", "env", False, True))
        self.assertEqual([c.value for c in s.choices], [""])
        self.assertIn("1920x1080", s.description)
        self.assertTrue(s.is_default(""))
        self.assertIsNone(s.choice_for("3000x1300"))

    def test_what_the_game_is_told_is_an_experiment(self):
        # wsi/wayland.rs `parse_told`: not set, own (WxH is for tests, not a choice here)
        s = load_table().by_var("NATIV64_WINDOW_TOLD")
        self.assertEqual((s.default, s.apply, s.experiment, s.free), ("", "env", True, False))
        self.assertEqual([c.value for c in s.choices], ["", "own"])


class VictoryFile(TempHome):
    def write(self, text: str):
        self.paths.victory_settings.parent.mkdir(parents=True, exist_ok=True)
        self.paths.victory_settings.write_bytes(text.encode())

    def read(self) -> str:
        return self.paths.victory_settings.read_bytes().decode()

    def test_a_change_keeps_every_other_line(self):
        self.write("# Saved by the F1 menu\r\nVICTORY_MENU_DLSS=quality\r\nVICTORY_DLSS_PRESET=\r\n"
                   "VICTORY_DSP_GAIN=1\r\nVICTORY_PANEL=0\r\n")
        core = Core(self.paths)
        core.store.set("VICTORY_DSP_GAIN", "3")
        core.store.set("VICTORY_DSP_CONVOLVE", "0")
        self.assertEqual(self.read(), "# Saved by the F1 menu\r\nVICTORY_MENU_DLSS=quality\r\n"
                         "VICTORY_DLSS_PRESET=\r\nVICTORY_DSP_GAIN=3\r\nVICTORY_PANEL=0\r\n"
                         "VICTORY_DSP_CONVOLVE=0\r\n")

    def test_back_to_default_removes_the_line_and_empty_means_unset(self):
        core = Core(self.paths)
        core.store.set("VICTORY_REFRESH_CHECK", "")
        self.assertEqual(self.read(), "VICTORY_REFRESH_CHECK=\n")
        self.assertEqual(core.store.values()["VICTORY_REFRESH_CHECK"], "")
        self.assertIn("VICTORY_REFRESH_CHECK", core.compose().unset)
        core.store.set("VICTORY_REFRESH_CHECK", "1")
        self.assertEqual(self.read(), "")
        self.assertEqual(core.store.values()["VICTORY_REFRESH_CHECK"], "1")

    def test_aliases_show_as_their_choice_and_stay_untouched(self):
        self.write("VICTORY_REFRESH_CHECK=\n")
        core = Core(self.paths)
        s = core.table.by_id("VICTORY_REFRESH_CHECK")
        self.assertEqual(s.choice_for(core.store.values()[s.id]).value, "0")
        core.store.set("VICTORY_DSP_GAIN", "1")
        self.assertIn("VICTORY_REFRESH_CHECK=\n", self.read())

    def test_a_menu_change_shows_in_the_launcher(self):
        core = Core(self.paths)
        core.store.set("VICTORY_REFRESH_CHECK", "0")
        # The F1 menu rewrites the file (CRLF, header, its own order).
        self.write("# Saved by the F1 menu\r\nVICTORY_REFRESH_CHECK=0\r\nVICTORY_DSP_GAIN=1\r\n")
        self.assertEqual(core.store.values()["VICTORY_DSP_GAIN"], "1")
        self.assertEqual(core.compose().set["VICTORY_DSP_GAIN"], "1")

    def test_non_victory_choices_go_to_the_own_file(self):
        core = Core(self.paths)
        core.store.set("NATIV64_WINDOW", "fullscreen")
        core.store.set("NATIV64_VICTORY_ALIAS_SPLIT", "1")
        self.assertFalse(self.paths.victory_settings.exists())
        self.assertEqual(core.store.own().values, {"NATIV64_WINDOW": "fullscreen", "NATIV64_VICTORY_ALIAS_SPLIT": "1"})
        core.store.set("NATIV64_WINDOW", "")
        self.assertEqual(core.store.own().values, {"NATIV64_VICTORY_ALIAS_SPLIT": "1"})

    def test_defaults_keep_unknown_lines(self):
        self.write("VICTORY_MENU_FPS=60\nVICTORY_DLSS_PRESET=\nVICTORY_DSP_GAIN=1\nVICTORY_DSP_CONVOLVE=0\n")
        core = Core(self.paths)
        core.store.set("NATIV64_WINDOW", "windowed")
        core.store.set_many({}, extra="A=1")
        core.store.defaults()
        self.assertEqual(self.read(), "VICTORY_MENU_FPS=60\nVICTORY_DLSS_PRESET=\n")
        self.assertEqual(core.store.own().values, {})
        self.assertEqual(core.store.extra(), "")
        self.assertEqual(read_victory_file(self.paths.victory_settings),
                         {"VICTORY_MENU_FPS": "60", "VICTORY_DLSS_PRESET": ""})

    def test_saved_legacy_engine_and_switches_are_ignored(self):
        self.paths.config.mkdir(parents=True)
        old = {"engine": "legacy", "RETIRED_SETTING": "1", "NATIV64_VICTORY_BCPACK": "1"}
        self.paths.own_settings.write_text(json.dumps({"values": {**old, "NATIV64_OUTPUT": "DP-1"}}))
        core = Core(self.paths)
        c = core.compose()
        self.assertEqual(c.errors, [])
        self.assertEqual((c.set["NATIV64_D3D12"], c.set["NATIV64_RUN"], c.set["NATIV64_OUTPUT"]),
                         ("larp", str(self.paths.larp_binary), "DP-1"))
        self.assertTrue(old.keys().isdisjoint(c.set))
        self.assertTrue(old.keys().isdisjoint(core.store.values()))

    def test_old_settings_and_presets_load_without_warnings(self):
        removed = "VICTORY_ULTRAWIDE"
        self.paths.config.mkdir(parents=True)
        self.paths.own_settings.write_text(json.dumps({"values": {removed: "3440x1440"}}))
        self.paths.presets.write_text(json.dumps({"old": {"values": {
            removed: "5120x1440", "NATIV64_WINDOW": "windowed"}}}))
        core = Core(self.paths)
        core.store.apply_snapshot(core.presets.get("old"))
        self.assertNotIn(removed, core.store.values())
        c = core.compose()
        self.assertNotIn(removed, c.set)
        self.assertEqual(c.set["NATIV64_WINDOW"], "windowed")
        self.assertEqual((c.errors, c.notes), ([], []))

        # Keep obsolete settings on disk without applying them.
        self.write(f"{removed}=3440x1440\n")
        c = core.compose()
        self.assertNotIn(removed, c.set)
        self.assertNotIn(removed, c.unset)
        self.assertEqual(self.read(), f"{removed}=3440x1440\n")
        self.assertNotIn(removed, core.store.values())
        self.assertEqual((c.errors, c.notes), ([], []))

    def test_presets(self):
        core = Core(self.paths)
        core.store.set("VICTORY_DSP_GAIN", "1")
        core.store.set("NATIV64_WINDOW", "windowed")
        core.store.set_many({}, extra="X=1")
        core.presets.save("bright", core.store.snapshot())
        core.store.defaults()
        self.assertEqual(core.differences(), [])
        core.store.apply_snapshot(core.presets.get("bright"))
        v = core.store.values()
        self.assertEqual((v["VICTORY_DSP_GAIN"], v["NATIV64_WINDOW"], core.store.extra()), ("1", "windowed", "X=1"))
        builtins = list(core.presets.profiles())
        self.assertEqual(list(core.presets.user()), ["bright"])
        self.assertEqual(set(core.presets.names()), {"bright", *builtins}, "listed with the built-in profiles")
        core.presets.delete("bright")
        self.assertEqual(sorted(core.presets.names()), sorted(builtins))
        with self.assertRaises(ValueError):
            core.presets.save("  ", {})


if __name__ == "__main__":
    unittest.main()
