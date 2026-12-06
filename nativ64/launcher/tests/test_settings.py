"""The switch table, victory-settings.txt, the launcher's own file and presets."""

import tomllib
import unittest

from helpers import TempHome

from nativ64_launcher.core import Core
from nativ64_launcher.settings import TABLE, load_table, read_victory_file


class Table(unittest.TestCase):
    def test_every_entry_is_complete(self):
        t = load_table()
        self.assertGreaterEqual(len(t.switches), 25)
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
group = "picture"
label = "New thing"
description = "A test entry."
default = ""
choices = [{ value = "", label = "Off" }, { value = "1", label = "On" }]
'''
        tomllib.loads(data)
        import tempfile
        from pathlib import Path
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


    def test_switch_experiments_start_unset(self):
        t = load_table()
        for var in ("VICTORY_HEAP_RECHECK_LONG", "VICTORY_OBJECT_NOTES",
                    "VICTORY_PAGE_WRITES", "VICTORY_SUBMIT_FRAMES", "VICTORY_SUBMIT_DEPTH",
                    "VICTORY_REAPER", "VICTORY_BAKE_TEXTURES_MS", "VICTORY_AMBIENT_SHADE",
                    "VICTORY_RAYS_MISS", "VICTORY_AMBIENT_FLOOR", "VICTORY_AMBIENT_SETTLE",
                    "VICTORY_AMBIENT_RT", "VICTORY_CARD_HARD_PERCENT", "VICTORY_BAKE_ROOM"):
            s = t.by_var(var)
            self.assertIsNotNone(s, var)
            self.assertTrue(s.experiment, var)
            self.assertEqual(s.default, "", var)
            self.assertEqual(s.apply, "env", var)

    def test_the_gamepad_can_be_left_unread(self):
        s = load_table().by_var("NATIV64_PAD")
        self.assertEqual((s.label, s.group, s.default, s.apply, s.experiment),
                         ("Gamepad", "console", "", "env", False))
        self.assertEqual([c.value for c in s.choices], ["", "off"])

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
        # nativ64-victory patches/dualsense.rs `Asked::parse`
        t = load_table()
        rumble = t.by_var("NATIV64_RUMBLE")
        self.assertEqual((rumble.default, [c.value for c in rumble.choices], rumble.in_victory_file), ("", ["", "1"], False))
        light = t.by_var("NATIV64_DS_LIGHTBAR")
        self.assertEqual((light.default, light.free, light.in_victory_file), ("", True, False))
        triggers = t.by_var("VICTORY_DS_TRIGGERS")
        self.assertEqual((triggers.default, triggers.experiment, triggers.in_victory_file), ("", True, True))
        self.assertEqual([c.value for c in triggers.choices], ["", "1", "2", "3"])

    def test_darner_mouse_switches_are_off_by_default(self):
        # nativ64-victory patches/mousehook.rs `Asked::from`
        t = load_table()
        mnk = t.by_var("VICTORY_MNK")
        self.assertEqual((mnk.default, mnk.experiment, mnk.in_victory_file, [c.value for c in mnk.choices]),
                         ("", True, True, ["", "1"]))
        for var in ("VICTORY_MOUSE_SENS", "VICTORY_WHEEL_SENS", "VICTORY_NATIVE_MOUSE", "VICTORY_MNK_BINDINGS",
                    "VICTORY_BINDINGS_ONLY"):
            s = t.by_var(var)
            self.assertEqual((s.default, s.group), ("", "console"), var)

    def test_prompts_are_a_title_patch_off_by_default(self):
        # nativ64-victory patches/prompts.rs `Asked::parse`
        t = load_table()
        s = t.by_var("VICTORY_PROMPTS")
        self.assertEqual((s.default, s.experiment, s.in_victory_file), ("", True, True))
        self.assertEqual([c.value for c in s.choices], ["", "playstation", "keys", "auto"])
        self.assertTrue(t.by_var("VICTORY_PROMPT_FONT").free)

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

    def test_ultrawide_is_a_title_patch_off_by_default(self):
        # nativ64-victory patches/ultrawide.rs `size`: WxH, 640x360 to 7680x4320
        import re
        s = load_table().by_var("VICTORY_ULTRAWIDE")
        self.assertEqual((s.label, s.group, s.default, s.apply, s.experiment, s.free),
                         ("Patch: ultrawide output", "console", "", "env", True, False))
        values = [c.value for c in s.choices]
        self.assertEqual(values[0], "")
        self.assertIn("3440x1440", values)
        for v in values[1:]:
            w, h = map(int, re.fullmatch(r"(\d+)x(\d+)", v).groups())
            self.assertTrue(640 <= w <= 7680 and 360 <= h <= 4320 and w * 9 > h * 16, v)
        self.assertTrue(s.in_victory_file)

    def test_view_finish_guard_is_on_unless_set_to_zero(self):
        # nativ64-victory patches/mod.rs: VICTORY_VIEW_FINISH_GUARD=0 alone leaves it out
        s = load_table().by_var("VICTORY_VIEW_FINISH_GUARD")
        self.assertEqual((s.group, s.default, s.apply, s.experiment, s.free), ("diagnostics", "", "env", True, False))
        self.assertEqual([c.value for c in s.choices], ["", "0"])
        self.assertTrue(s.in_victory_file)

    def test_watchdog_feed_is_off_by_default(self):
        # nativ64-victory patches/mod.rs: VICTORY_WATCHDOG_FEED=1
        s = load_table().by_var("VICTORY_WATCHDOG_FEED")
        self.assertEqual((s.group, s.default, s.apply, s.experiment), ("diagnostics", "", "env", True))
        self.assertEqual([c.value for c in s.choices], ["", "1"])

    def test_first_person_choices_are_values_the_patch_knows(self):
        # nativ64-victory patches/first_person.rs `asked`: "", 0, off, 1, on, key
        s = load_table().by_var("VICTORY_FIRST_PERSON")
        self.assertEqual((s.group, s.default, s.apply, s.experiment), ("console", "", "env", True))
        self.assertEqual([c.value for c in s.choices], ["", "key", "1"])
        self.assertIn("F7", s.description)

    def test_slot_hold_is_off_by_default(self):
        # nativ64-victory patches/mod.rs: VICTORY_SLOT_HOLD=1
        s = load_table().by_var("VICTORY_SLOT_HOLD")
        self.assertEqual((s.group, s.default, s.apply, s.experiment), ("picture", "", "env", True))
        self.assertEqual([c.value for c in s.choices], ["", "1"])

    def test_stream_budget_choices_are_values_the_patch_takes(self):
        # nativ64-victory patches/stream_budget.rs `asked`: MB from 64
        s = load_table().by_var("VICTORY_STREAM_BUDGET_MB")
        self.assertEqual((s.group, s.default, s.apply, s.experiment, s.free), ("console", "", "env", True, True))
        values = [c.value for c in s.choices]
        self.assertEqual(values[0], "")
        for v in values[1:]:
            self.assertTrue(64 <= int(v) <= 1 << 20, v)

    def test_root_sizes_choices_are_values_the_patch_takes(self):
        # nativ64-victory patches/root_size.rs `asked`: 1, check, or off
        s = load_table().by_var("VICTORY_ROOT_SIZES")
        self.assertEqual((s.group, s.default, s.apply, s.experiment, s.free), ("console", "", "env", True, False))
        self.assertEqual([c.value for c in s.choices], ["", "1", "check"])

    def test_window_choices_are_values_the_backend_knows(self):
        # wsi/wayland.rs `parse_mode`: not set, fullscreen, windowed, windowed:WxH
        import re
        s = load_table().by_var("NATIV64_WINDOW")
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
        self.assertEqual([x.id for x in t.switches if x.free],
                         ["NATIV64_OUTPUT", "NATIV64_WINDOW_SIZE", "NATIV64_CONTROLS_INI", "NATIV64_DS_LIGHTBAR", "VICTORY_MOUSE_SENS", "VICTORY_WHEEL_SENS", "VICTORY_MNK_BINDINGS", "VICTORY_PROMPT_FONT", "VICTORY_STREAM_BUDGET_MB"])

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
                   "VICTORY_AMBIENT=1\r\nVICTORY_PANEL=0\r\n")
        core = Core(self.paths)
        core.store.set("VICTORY_AMBIENT", "0.5")
        core.store.set("VICTORY_BVH_BUILDER", "1")
        self.assertEqual(self.read(), "# Saved by the F1 menu\r\nVICTORY_MENU_DLSS=quality\r\n"
                         "VICTORY_DLSS_PRESET=\r\nVICTORY_AMBIENT=0.5\r\nVICTORY_PANEL=0\r\n"
                         "VICTORY_BVH_BUILDER=1\r\n")

    def test_back_to_default_removes_the_line_and_empty_means_unset(self):
        core = Core(self.paths)
        core.store.set("VICTORY_AMBIENT", "")
        self.assertEqual(self.read(), "VICTORY_AMBIENT=\n")
        self.assertEqual(core.store.values()["VICTORY_AMBIENT"], "")
        self.assertIn("VICTORY_AMBIENT", core.compose().unset)
        core.store.set("VICTORY_AMBIENT", "0.8")
        self.assertEqual(self.read(), "")
        self.assertEqual(core.store.values()["VICTORY_AMBIENT"], "0.8")

    def test_aliases_show_as_their_choice_and_stay_untouched(self):
        self.write("VICTORY_PANEL=0\nVICTORY_FPS_LINE=1\n")
        core = Core(self.paths)
        s = core.table.by_id("VICTORY_PANEL")
        v = core.store.values()["VICTORY_PANEL"]
        self.assertEqual(v, "0")
        self.assertEqual(s.choice_for(v).label, "Hidden")
        self.assertTrue(s.is_default(v))
        core.store.set("VICTORY_AMBIENT", "1")
        self.assertIn("VICTORY_PANEL=0\n", self.read())

    def test_a_menu_change_shows_in_the_launcher(self):
        core = Core(self.paths)
        core.store.set("VICTORY_FPS_LINE", "0")
        # The F1 menu rewrites the file (CRLF, header, its own order).
        self.write("# Saved by the F1 menu\r\nVICTORY_FPS_LINE=0\r\nVICTORY_PANEL=1\r\n")
        self.assertEqual(core.store.values()["VICTORY_PANEL"], "1")
        self.assertEqual(core.compose().set["VICTORY_PANEL"], "1")

    def test_non_victory_choices_go_to_the_own_file(self):
        core = Core(self.paths)
        core.store.set("NATIV64_WINDOW", "fullscreen")
        core.store.set("NATIV64_VICTORY_ALIAS_SPLIT", "1")
        self.assertFalse(self.paths.victory_settings.exists())
        self.assertEqual(core.store.own().values, {"NATIV64_WINDOW": "fullscreen", "NATIV64_VICTORY_ALIAS_SPLIT": "1"})
        core.store.set("NATIV64_WINDOW", "")
        self.assertEqual(core.store.own().values, {"NATIV64_VICTORY_ALIAS_SPLIT": "1"})

    def test_defaults_keep_unknown_lines(self):
        self.write("VICTORY_MENU_FPS=60\nVICTORY_DLSS_PRESET=\nVICTORY_AMBIENT=1\nVICTORY_SKIP_PIPELINES=\n")
        core = Core(self.paths)
        core.store.set("NATIV64_WINDOW", "windowed")
        core.store.set_many({}, extra="A=1")
        core.store.defaults()
        self.assertEqual(self.read(), "VICTORY_MENU_FPS=60\nVICTORY_DLSS_PRESET=\n")
        self.assertEqual(core.store.own().values, {})
        self.assertEqual(core.store.extra(), "")
        self.assertEqual(read_victory_file(self.paths.victory_settings),
                         {"VICTORY_MENU_FPS": "60", "VICTORY_DLSS_PRESET": ""})

    def test_presets(self):
        core = Core(self.paths)
        core.store.set("VICTORY_AMBIENT", "1")
        core.store.set("NATIV64_WINDOW", "windowed")
        core.store.set_many({}, extra="X=1")
        core.presets.save("bright", core.store.snapshot())
        core.store.defaults()
        self.assertEqual(core.differences(), [])
        core.store.apply_snapshot(core.presets.get("bright"))
        v = core.store.values()
        self.assertEqual((v["VICTORY_AMBIENT"], v["NATIV64_WINDOW"], core.store.extra()), ("1", "windowed", "X=1"))
        builtins = list(core.presets.profiles())
        self.assertEqual(list(core.presets.user()), ["bright"])
        self.assertEqual(set(core.presets.names()), {"bright", *builtins}, "listed with the built-in profiles")
        core.presets.delete("bright")
        self.assertEqual(sorted(core.presets.names()), sorted(builtins))
        with self.assertRaises(ValueError):
            core.presets.save("  ", {})


if __name__ == "__main__":
    unittest.main()
