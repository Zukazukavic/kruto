"""Built-in profiles (profiles.toml): listed with the user's presets and marked, loaded as a
preset is, never deleted or written over, and every id and value the table's.

The profiles' values are checked against switches.toml here, so a change of the table that
leaves a profile behind fails a test. Nothing here starts the title or uses a card.
"""

import io
import json
import os
import unittest
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from helpers import close_window, TempHome  # noqa: E402

from nativ64_launcher import cli, compose  # noqa: E402
from nativ64_launcher.core import Core  # noqa: E402
from nativ64_launcher.settings import PROFILES, Presets, check_profiles, load_profiles, load_table  # noqa: E402

RUN = "/RUN-DIR"
CARD = compose.CARD_ID
PLAY_PROFILES = {
    f"{card} {label}{suffix}": (card, resolution, value if external else None, scale if external else None)
    for card, provider, value in (("NVIDIA", "DLSS", "dlss"), ("AMD", "FSR", "fsr4"))
    for external in (False, True)
    for label, resolution, scale in (("1080p", "1920x1080", "1"),
                                     ("1440p", "2560x1440", "0.6666667"),
                                     ("4K", "3840x2160", "0.6666667"))
    for suffix in ((f" {provider}",) if external else ("", " native"))
    # Native TAA2 smears above a 2560x1440 render, so 4K has no native profile.
    if not (label == "4K" and suffix == " native")
}
REPORT_PROFILES = {f"{card} diagnostics": card for card in ("NVIDIA", "AMD")}
TRACE_EXTRAS = ["LARP_NAME_OBJECTS=1", "LARP_TRACE_HEAPS=1", "LARP_TRACE_LIFETIME=1"]
REPORT_SWITCHES = {"captures": "on", "NATIV64_REFRESH_CHECK": "1", "VKD3D_CONFIG": "fault", "hang-watch": "on",
                   "LARP_POOL_CHECK": "1"}
PLAY_SWITCHES = {"captures": "off", "NATIV64_REFRESH_CHECK": "0", "VKD3D_CONFIG": "", "hang-watch": "off",
                 "LARP_POOL_CHECK": ""}
# Written out in every profile, defaults included, so loading one turns them back on.
PORT_FIXES = {"NATIV64_FRAMERATE_FIXES": "", "NATIV64_WATER_STEP": "", "NATIV64_GI_CADENCE": "",
              "NATIV64_FENCE_WAIT": "", "NATIV64_CLWB": "", "NATIV64_TITLE_FIXES": "1"}
# The native profiles test a larger hold against texture flashing.
NATIVE_EXTRAS = ["LARP_HOLD_RELEASED_MB=6144"]
PROFILES_IN_ORDER = [*REPORT_PROFILES, *PLAY_PROFILES]
PROFILE_CARDS = {**REPORT_PROFILES,
                 **{name: card for name, (card, *_) in PLAY_PROFILES.items()}}
CARDS = {"NVIDIA": ("nvidia", "NVIDIA"), "AMD": ("amd", "AMD")}
# The first is where vkx's list starts.
VKX_DLSS_PROFILES = ["vkx 1440p DLSS", "vkx 1080p DLSS", "vkx 4K DLSS", "vkx 1440p DLSS 5"]
VKX_PROFILES = VKX_DLSS_PROFILES + ["vkx RTX 30/40 Compatibility (experimental)",
                                   "vkx Square shadows (disable batching)", "vkx diagnostics"]
LARP_EXTRAS = ["LARP_KEEP_ALL=1",
               "LARP_NULL_RETURNED_SLOTS=1", "LARP_HOLD_RELEASED_S=60", "LARP_HOLD_HEAPS_S=600",
               "LARP_QUAD_VARIANT_STRICT=1"]



def larp_profiles():
    """The built-in profiles of larp's list (the engines' lists are separate)."""
    return {n: p for n, p in load_profiles().items() if p.engine == "larp"}

class TheFile(unittest.TestCase):
    def test_the_profiles_in_this_order(self):
        self.assertEqual(list(larp_profiles()), PROFILES_IN_ORDER)
        self.assertEqual([n for n, p in load_profiles().items() if p.engine == "vkx"], VKX_PROFILES)

    def test_every_id_and_value_is_the_tables(self):
        self.assertEqual(check_profiles(load_table(), load_profiles()), [])

    def test_only_overrides_besides_card_fullscreen_size_and_explicit_reporting_switches(self):
        table = load_table()
        for p in load_profiles().values():
            for sid, value in p.values.items():
                if sid == "NATIV64_WINDOW_SIZE" and p.values.get("NATIV64_WINDOW") == "fullscreen":
                    self.assertEqual(value, "", p.name)
                elif sid != CARD and sid not in PORT_FIXES and not (p.name in REPORT_PROFILES and (sid in REPORT_SWITCHES or sid == "VKD3D_PREFIX")):
                    self.assertNotEqual(value, table.by_id(sid).default, f"{p.name}: {sid}")

    def test_each_names_its_card(self):
        # The card is a larp setting; vkx's profiles run on the NVIDIA card.
        for p in larp_profiles().values():
            card = PROFILE_CARDS[p.name]
            self.assertEqual(p.values[CARD], CARDS[card][0], p.name)

    def test_what_has_been_played(self):
        # vkx's DLSS 5 settings are what the 2026-12-10 neural rendering runs used.
        self.assertEqual([n for n, p in load_profiles().items() if p.played], ["vkx 1440p DLSS 5"])

    def test_vkx_play_profiles_cap_at_60_with_dlss_and_ray_reconstruction(self):
        table, profiles = load_table(), load_profiles()
        for name in VKX_DLSS_PROFILES + ["vkx diagnostics"]:
            values, at = {}, profiles[name]
            while at is not None:  # its own values over its bases'
                values = {**at.values, **values}
                at = profiles.get(at.base_profile) if at.base_profile else None
            self.assertEqual(values["LARP_FRAME_RATE"], "60", name)
            self.assertEqual(values["LARP_UPSCALER"], "dlss", name)
            self.assertEqual(values["NATIV64_VKX_DLSS_RR"], "on", name)
            self.assertNotIn("card", values, name)
            for sid in values:
                self.assertTrue(table.by_id(sid).applies("vkx"), (name, sid))

    def test_each_play_profile_says_it_has_not_run(self):
        profiles = load_profiles()
        for name in PLAY_PROFILES:
            self.assertIn("Not yet played", profiles[name].about, name)

    def test_each_value_or_group_has_a_comment_line_above_it(self):
        """Its evidence. A value line follows a comment line or another value line of the group."""
        lines = PROFILES.read_text().splitlines()
        in_values = False
        for i, line in enumerate(lines):
            if line.startswith("["):
                in_values = line == "[profile.values]"
                continue
            if not in_values or "=" not in line or line.startswith("#"):
                continue
            key = line.split("=")[0].strip()
            if key == CARD:
                continue
            above = lines[i - 1]
            self.assertTrue(above.startswith("# ") or ("=" in above and above.split("=")[0].strip() != CARD
                                                       and not above.startswith("[")), f"line {i + 1}: {line}")

    def test_no_value_rests_on_a_guess(self):
        body = PROFILES.read_text().split("\n[[profile]]\n", 1)[1]
        self.assertNotIn("guess", body)

    def test_no_wave_rdna_card_memory_or_radv_variable_on_amd(self):
        for name, x in larp_profiles().items():
            if x.values[CARD] != "amd":
                continue
            # These larp settings do not select a card or driver.
            allowed = LARP_EXTRAS + NATIVE_EXTRAS + (TRACE_EXTRAS if name in REPORT_PROFILES else [])
            extra = [w for w in x.extra.split() if w not in allowed]
            text = " ".join([*extra, *(x.values.keys() - {"LARP_FRAME_RATE", "LARP_RESOLUTION",
                                                           "LARP_UPSCALER", "LARP_UPSCALER_SCALE", "LARP_NATIVE_RENDER",
                                                           "LARP_POOL_CHECK"})])
            for word in ("WAVE", "RDNA", "RADV", "ACO_", "CARD_WINDOWS", "CARD_HARD", "VRAM", "LARP_", "NVPRESENT"):
                self.assertNotIn(word, text, name)


class Checks(TempHome):
    def write(self, text: str):
        path = self.root / "profiles.toml"
        path.write_text(text)
        return path

    def test_unknown_ids_values_bases_and_extra_lines_are_named(self):
        path = self.write('''
[[profile]]
name = "a"
base = { profile = "nowhere" }
extra = ["FOO=1", "not a word"]
[profile.values]
NO_SUCH_SWITCH = "1"
LARP_DSP_GAIN = "0.65"
NATIV64_WINDOW_SIZE = "2560x1440"

[[profile]]
name = "b"
base = { profile = "c" }
[[profile]]
name = "c"
base = { profile = "b" }
''')
        errors = check_profiles(load_table(), load_profiles(path))
        self.assertIn("a: no switch NO_SUCH_SWITCH", errors)
        self.assertIn("a: LARP_DSP_GAIN='0.65' is not one of the switch's values", errors)
        self.assertIn("a: no built-in profile 'nowhere' to start from", errors)
        self.assertIn("a: extra line: 'not' is not VAR=value", errors)
        self.assertIn("b: its bases go round", errors)
        self.assertFalse([e for e in errors if "NATIV64_WINDOW_SIZE" in e], "a typed value of a free switch")

    def test_a_file_that_cannot_be_read_says_why(self):
        with self.assertRaisesRegex(ValueError, "two profiles named 'a'"):
            load_profiles(self.write('[[profile]]\nname = "a"\n[[profile]]\nname = "a"\n'))
        with self.assertRaisesRegex(ValueError, "without a name"):
            load_profiles(self.write('[[profile]]\nabout = "x"\n'))
        with self.assertRaisesRegex(ValueError, "base is"):
            load_profiles(self.write('[[profile]]\nname = "a"\nbase = { profile = "b", preset = "c" }\n'))

    def test_a_base_profile_and_a_base_preset(self):
        path = self.write('''
[[profile]]
name = "base"
extra = ["A=1"]
[profile.values]
LARP_DSP_GAIN = "1"
NATIV64_WINDOW = "windowed"

[[profile]]
name = "on top"
base = { profile = "base" }
extra = ["B=2"]
[profile.values]
LARP_DSP_GAIN = "3"

[[profile]]
name = "on mine"
base = { preset = "Mine" }
extra = ["C=3"]
[profile.values]
card = "amd"
''')
        presets = Presets(self.paths.presets, path)
        self.assertEqual(presets.get("on top"),
                         {"values": {"LARP_DSP_GAIN": "3", "NATIV64_WINDOW": "windowed"}, "extra": "A=1 B=2"})
        self.assertEqual(presets.get("on mine"), {"values": {"card": "amd"}, "extra": "C=3"}, "no preset Mine")
        presets.save("Mine", {"values": {"LARP_DSP_GAIN": "1", "card": "nvidia"}, "extra": "D=4"})
        self.assertEqual(presets.get("on mine"), {"values": {"LARP_DSP_GAIN": "1", "card": "amd"}, "extra": "D=4 C=3"})


class InTheList(TempHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()

    def test_play_settings_and_diagnostics(self):
        profiles = Core(self.paths).presets.all()
        common = {"NATIV64_CONSOLE_MODE": "series-x", "NATIV64_APU_MAP_ONE_ARG": "1",
                  "NATIV64_XAPU_WORKER": "1", "NATIV64_THREAD_PRIORITY": "1",
                  "LARP_FRAME_RATE": "60",
                  "NATIV64_WINDOW": "fullscreen", "NATIV64_WINDOW_SIZE": ""} | PORT_FIXES
        for name, (card, resolution, provider, scale) in PLAY_PROFILES.items():
            with self.subTest(name=name):
                expected = common | {CARD: card.lower(), "LARP_RESOLUTION": resolution}
                if name.endswith(" native"):
                    expected["LARP_NATIVE_RENDER"] = "1"
                if provider:
                    expected.update(LARP_UPSCALER=provider, LARP_UPSCALER_SCALE=scale)
                self.assertEqual(profiles[name]["values"], expected)
                self.assertEqual(profiles[name]["extra"].split(),
                                 LARP_EXTRAS + (NATIVE_EXTRAS if name.endswith(" native") else []), name)
        for name, card in REPORT_PROFILES.items():
            base = profiles[f"{card} 1440p"]
            self.assertEqual(profiles[name]["values"], base["values"] | REPORT_SWITCHES | {"VKD3D_PREFIX": "prefix-diag2"}, name)
            self.assertEqual(profiles[name]["extra"].split(), base["extra"].split() + TRACE_EXTRAS, name)

    def test_composed_diagnostics_for_every_builtin(self):
        core = Core(self.paths)
        switches = [s.id for s in core.table.switches if s.group == "diagnostics"]
        for name in core.presets.profiles():
            with self.subTest(profile=name):
                reporting = name in REPORT_PROFILES
                core.store.apply_snapshot(core.presets.get(name))
                values = core.store.values()
                expected = (REPORT_SWITCHES if reporting else PLAY_SWITCHES) | {
                    "VKD3D_DISABLE_EXTENSIONS": "", "NATIV64_VKD3D_DESCRIPTOR_HEAP": ""}
                self.assertEqual({sid: values[sid] for sid in switches}, expected)
                composed = core.compose(RUN)
                env = composed.environ({})
                self.assertEqual(env.get("LARP_CAPTURE"), f"{RUN}/frames" if reporting else None)
                self.assertEqual(composed.hang_watch, reporting)
                self.assertEqual(env["NATIV64_REFRESH_CHECK"], expected["NATIV64_REFRESH_CHECK"])
                self.assertNotIn("VKD3D_DISABLE_EXTENSIONS", env)
                config = "fault,no_descriptor_heap" if reporting else "no_descriptor_heap"
                self.assertEqual(env["VKD3D_CONFIG"], config)
                for setting in TRACE_EXTRAS:
                    key, value = setting.split("=")
                    self.assertEqual(env.get(key), value if reporting else None)
                self.assertNotIn("LARP_NOTE_BUFFERS", env)
                self.assertNotIn("LARP_LOG", env)

    def test_every_play_profile_keeps_the_older_path_with_upscaler_off_on_either_card(self):
        core = Core(self.paths)
        for name in PLAY_PROFILES:
            core.load_preset(name)
            for card in ("amd", "nvidia"):
                with self.subTest(profile=name, card=card):
                    core.store.set_many({CARD: card, "LARP_UPSCALER": "off"})
                    env = core.compose(RUN).environ({})
                    self.assertNotIn("LARP_UPSCALER", env)
                    self.assertEqual(env["VKD3D_CONFIG"], "no_descriptor_heap")

    def test_listed_with_the_users_presets_and_marked(self):
        core = Core(self.paths)
        core.presets.save("mine", core.store.snapshot())
        self.assertEqual(core.presets.names(), [*PROFILES_IN_ORDER, "mine"])
        self.assertEqual([n for n in core.presets.names() if core.presets.is_builtin(n)], PROFILES_IN_ORDER)
        self.assertFalse(core.presets.is_builtin("mine"))
        self.assertEqual(set(core.presets.all()), {"mine", *PROFILES_IN_ORDER})
        self.assertEqual(list(json.loads(self.paths.presets.read_text())), ["mine"], "no built-in in the user's file")

    def test_loading_one_is_loading_a_preset(self):
        core = Core(self.paths)
        core.store.apply_snapshot(core.presets.get("AMD 1080p FSR"))
        v = core.store.values()
        self.assertEqual(v[CARD], "amd")
        diffs = sorted(core.differences())  # (sorted: the settings file keeps its lines' order)
        text = "\n".join(diffs)
        self.assertNotIn("VKD3D_CONFIG", text)  # Same descriptor path as the base.
        self.assertIn("NATIV64_CONSOLE_MODE=series-x    [launcher]", text)
        # A preset saved now is the same snapshot: it compares with the built-in as equal.
        core.presets.save("copy", core.store.snapshot())
        core.store.defaults()
        core.store.apply_snapshot(core.presets.get("copy"))
        self.assertEqual(sorted(core.differences()), diffs)

    def test_each_profile_composes_and_selects_its_card(self):
        core = Core(self.paths)
        for name in PROFILES_IN_ORDER:
            core.store.defaults()
            core.store.apply_snapshot(core.presets.get(name))
            c = core.compose(RUN)
            card = PROFILE_CARDS[name]
            self.assertEqual(c.errors, [], name)
            self.assertEqual((c.card, c.set["NATIV64_GPU"]), CARDS[card], name)
            self.assertEqual("MESA_SHADER_CACHE_DIR" in c.set, card == "AMD", name)
            if card == "AMD":
                self.assertFalse([k for k in c.set if k.startswith(("NVPRESENT_", "__GL_"))], name)

    def test_play_profiles_compose(self):
        core = Core(self.paths)
        for name, (card, resolution, provider, scale) in PLAY_PROFILES.items():
            with self.subTest(name=name):
                core.store.apply_snapshot(core.presets.get(name))
                env = core.compose(RUN).environ({})
                self.assertEqual(env["LARP_RESOLUTION"], resolution)
                self.assertEqual(env.get("LARP_UPSCALER"), provider)
                self.assertEqual(env.get("LARP_UPSCALER_SCALE"), scale)
                self.assertEqual(env.get("LARP_NATIVE_RENDER"), "1" if name.endswith(" native") else None)
                self.assertNotIn("LARP_SHARPENING", env)
                self.assertEqual(env["LARP_FRAME_RATE"], "60")
                self.assertNotIn("NVPRESENT_ENABLE_SMOOTH_MOTION", env)
                self.assertEqual(env.get("NATIV64_WINDOW"), "fullscreen")
                self.assertNotIn("NATIV64_WINDOW_SIZE", env)

    def test_title_scale_inherits_unless_explicitly_selected(self):
        core = Core(self.paths)
        key = "LARP_NATIVE_RENDER"
        switch = core.table.by_id(key)
        self.assertEqual((switch.group, switch.default), ("engine", ""))
        self.assertEqual([choice.value for choice in switch.choices], ["", "0", "1"])
        base = {key: "1"}
        self.assertEqual(core.compose(RUN).environ(base)[key], "1")
        for value in ("0", "1"):
            core.store.set(key, value)
            env = core.compose(RUN).environ(base)
            self.assertEqual(env[key], value)
            self.assertNotIn("LARP_UPSCALER", env)

    def test_a_users_preset_of_the_same_name_wins(self):
        core = Core(self.paths)
        mine = {"values": {"LARP_DSP_GAIN": "1"}, "extra": "X=1"}
        core.presets.save("AMD 1080p FSR", mine)
        self.assertFalse(core.presets.is_builtin("AMD 1080p FSR"))
        self.assertEqual(core.presets.get("AMD 1080p FSR"), mine)
        self.assertEqual(core.presets.all()["AMD 1080p FSR"], mine)
        self.assertEqual(core.presets.names().count("AMD 1080p FSR"), 1)
        core.presets.delete("AMD 1080p FSR")
        self.assertTrue(core.presets.is_builtin("AMD 1080p FSR"), "the built-in comes back")
        self.assertEqual(core.presets.get("AMD 1080p FSR")["values"][CARD], "amd")

    def test_a_built_in_cannot_be_deleted(self):
        core = Core(self.paths)
        with self.assertRaisesRegex(ValueError, "built-in profile"):
            core.presets.delete("AMD 1080p FSR")
        self.assertIn("AMD 1080p FSR", core.presets.names())
        self.assertFalse(self.paths.presets.exists())
        with self.assertRaises(KeyError):
            core.presets.get("no such preset")
        core.presets.delete("no such preset")  # nothing to do


class Cli(TempHome):
    def test_cli_load_records_profile_even_when_values_match(self):
        core, _ = self.core()
        self.assertEqual(cli.main(["--load-preset", "NVIDIA 1440p"], core=core, err=io.StringIO()), 0)
        self.assertEqual(core.store.own().loaded_profile, "NVIDIA 1440p")
        core.presets.save("Same settings", core.store.snapshot())
        core.load_preset("Same settings")
        self.assertEqual(core.store.own().loaded_profile, "Same settings")
        core.store.set_many({}, extra="FOO=1")
        self.assertIsNone(core.store.own().loaded_profile)

    def setUp(self):
        super().setUp()
        self.with_xdg()

    def test_the_listing_marks_the_built_ins(self):
        core = Core(self.paths)
        core.presets.save("Mine", {"values": {}, "extra": ""})
        core.presets.save("AMD 1080p FSR", {"values": {}, "extra": ""})
        out = io.StringIO()
        self.assertEqual(cli.main(["--presets"], core=core, out=out, err=io.StringIO()), 0)
        labels = {name: "built-in, never run" for name in PROFILES_IN_ORDER}
        labels.update({"AMD 1080p FSR": "yours, in place of the built-in", "Mine": "yours"})
        width = max(map(len, labels))
        self.assertEqual(out.getvalue().splitlines(),
                         [f"{name:<{width}}  {labels[name]}" for name in [*PROFILES_IN_ORDER, "Mine"]])

    def test_print_env_matches_play_for_each_profile(self):
        self.fake_larp_binary()
        core = Core(self.paths)
        for name in PROFILES_IN_ORDER:
            with self.subTest(name=name):
                core.store.apply_snapshot(core.presets.get(name))
                out = io.StringIO()
                self.assertEqual(cli.main(["--print-env"], core=core, out=out, err=io.StringIO()), 0)
                printed = [line for line in out.getvalue().splitlines() if not line.startswith("#")]
                play = core.run_compose()(compose.RUN_DIR).for_base(os.environ)
                self.assertEqual(printed, play.lines())

    def test_load_preset_then_the_card(self):
        core = Core(self.paths)
        err = io.StringIO()
        self.assertEqual(cli.main(["--load-preset", "NVIDIA 1080p DLSS", "--card", "amd"], core=core,
                                  out=io.StringIO(), err=err), 0)
        self.assertEqual(err.getvalue().splitlines(), ["preset loaded: NVIDIA 1080p DLSS", "card: AMD (AMD)"])
        v = Core(self.paths).store.values()
        self.assertEqual((v["NATIV64_CONSOLE_MODE"], v[CARD]), ("series-x", "amd"))
        err = io.StringIO()
        self.assertEqual(cli.main(["--load-preset", "nothing"], core=core, out=io.StringIO(), err=err), 1)
        self.assertIn("no preset named 'nothing'", err.getvalue())


class Window(TempHome):
    def setUp(self):
        super().setUp()
        from PySide6 import QtCore, QtWidgets

        from nativ64_launcher import gui
        self.QtWidgets = QtWidgets
        self.app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
        self.tip = QtCore.Qt.ItemDataRole.ToolTipRole
        self.with_xdg()
        self.c, _ = self.core()
        self.c.presets.save("Mine", {"values": {"LARP_DSP_GAIN": "1"}, "extra": ""})
        self.w = gui.MainWindow(self.c)
        self.s = self.w.settings

    def tearDown(self):
        close_window(self.w)
        super().tearDown()

    def items(self) -> list[str]:
        return [self.s.preset.itemText(i) for i in range(self.s.preset.count())]

    def pick(self, name: str) -> None:
        self.s.preset.setCurrentIndex(self.s.preset.findData(name))

    def test_built_ins_are_marked_and_cannot_be_deleted(self):
        self.assertEqual(self.items(), [*(f"{n} (built-in)" for n in PROFILES_IN_ORDER), "Mine"])
        self.pick("NVIDIA 1080p DLSS")
        self.assertTrue(self.s.load_btn.isEnabled())
        self.assertFalse(self.s.del_btn.isEnabled())
        self.assertNotIn("Played.", self.s.preset.itemData(self.s.preset.currentIndex(), self.tip))
        self.pick("Mine")
        self.assertTrue(self.s.del_btn.isEnabled())

    def test_loading_a_built_in_shows_in_the_differences(self):
        self.pick("AMD 1080p FSR")
        self.s.load_btn.click()
        self.assertEqual(self.s.combos[CARD].currentData(), "amd")
        diff = self.s.diff.toPlainText()
        self.assertIn("NATIV64_GPU=AMD    [card]", diff)
        self.assertEqual(self.s.preset.currentData(), "AMD 1080p FSR", "the choice stays")

    def test_saving_under_a_built_ins_name_makes_a_preset_of_the_users(self):
        Q = self.QtWidgets
        self.c.store.set("LARP_DSP_GAIN", "3")
        self.pick("NVIDIA 1080p DLSS")
        with patch.object(Q.QInputDialog, "getText", return_value=("NVIDIA 1080p DLSS", True)) as ask, \
                patch.object(Q.QMessageBox, "question", return_value=Q.QMessageBox.StandardButton.Yes) as sure:
            self.s.save_btn.click()
        self.assertEqual(ask.call_args.kwargs["text"], "NVIDIA 1080p DLSS")
        self.assertIn("is a built-in profile", sure.call_args.args[2])
        self.assertIn("NVIDIA 1080p DLSS", self.items())
        self.assertNotIn("NVIDIA 1080p DLSS (built-in)", self.items())
        self.assertEqual(self.c.presets.user()["NVIDIA 1080p DLSS"]["values"]["LARP_DSP_GAIN"], "3")
        self.assertTrue(self.s.del_btn.isEnabled())
        with patch.object(Q.QMessageBox, "question", return_value=Q.QMessageBox.StandardButton.Yes) as sure:
            self.s.del_btn.click()
        self.assertIn("The built-in profile of this name comes back.", sure.call_args.args[2])
        self.assertIn("NVIDIA 1080p DLSS (built-in)", self.items())


if __name__ == "__main__":
    unittest.main()
