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

from helpers import TempHome  # noqa: E402

from nativ64_launcher import cli, compose, engine  # noqa: E402
from nativ64_launcher.core import Core  # noqa: E402
from nativ64_launcher.settings import PROFILES, Presets, check_profiles, load_profiles, load_table  # noqa: E402

RUN = "/RUN-DIR"
VAR = engine.VAR
CARD = compose.CARD_ID
FOUR = ["Vulkan NVIDIA", "Vulkan AMD", "larp NVIDIA", "larp AMD"]
ENGINES = {"Vulkan": "vulkan", "larp": "larp"}
CARDS = {"NVIDIA": ("nvidia", "RTX 5090"), "AMD": ("amd", "RX 9070")}


class TheFile(unittest.TestCase):
    def test_the_four_profiles_in_this_order(self):
        self.assertEqual(list(load_profiles()), FOUR)

    def test_every_id_and_value_is_the_tables(self):
        self.assertEqual(check_profiles(load_table(), load_profiles()), [])

    def test_only_values_that_differ_from_the_defaults_besides_the_engine_and_the_card(self):
        table = load_table()
        for p in load_profiles().values():
            for sid, value in p.values.items():
                if sid not in (VAR, CARD):
                    self.assertFalse(table.by_id(sid).is_default(value), f"{p.name}: {sid}={value!r} is the default")

    def test_each_names_its_engine_and_card(self):
        for p in load_profiles().values():
            eng, card = p.name.split()
            self.assertEqual((p.values[VAR], p.values[CARD]), (ENGINES[eng], CARDS[card][0]), p.name)

    def test_what_has_been_played(self):
        self.assertEqual([p.name for p in load_profiles().values() if p.played],
                         ["larp NVIDIA", "larp AMD"])

    def test_each_says_what_has_run(self):
        about = {name: p.about for name, p in load_profiles().items()}
        for name in ("Vulkan NVIDIA", "Vulkan AMD"):
            self.assertIn("This engine has never drawn a title frame", about[name])
        for name in ("larp NVIDIA", "larp AMD"):
            self.assertIn("Played on 2026-12-06 with larp merged with upstream", about[name])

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
            if key in (VAR, CARD):
                continue
            above = lines[i - 1]
            self.assertTrue(above.startswith("# ") or ("=" in above and above.split("=")[0].strip() not in (VAR, CARD)
                                                       and not above.startswith("[")), f"line {i + 1}: {line}")

    def test_no_value_rests_on_a_guess(self):
        body = PROFILES.read_text().split("\n[[profile]]\n", 1)[1]
        self.assertNotIn("guess", body)

    def test_the_profiles_follow_from_one_another_as_decided(self):
        p = {name: dict(x.values) for name, x in load_profiles().items()}
        smooth = "NVPRESENT_ENABLE_SMOOTH_MOTION"
        # The "No ray tracing" preset's values, as the Direct3D 12 engine played them.
        self.assertEqual(len(p["Vulkan NVIDIA"]), 26, "24 values, the engine and the card")
        self.assertEqual([k for k in p["Vulkan NVIDIA"] if "_RT" in k], [])
        for sid, value in ((VAR, "vulkan"), (smooth, "1"), ("VICTORY_RAYS_MISS", "1"), ("captures", "off"),
                           ("NATIV64_CONSOLE_MODE", "series-x"), ("VICTORY_CUT_TABLES", "1")):
            self.assertEqual(p["Vulkan NVIDIA"][sid], value, sid)
        self.assertEqual(p["Vulkan AMD"], {k: v for k, v in p["Vulkan NVIDIA"].items() if k != smooth} | {CARD: "amd"})
        self.assertEqual(p["larp NVIDIA"], {VAR: "larp", CARD: "nvidia", "NATIV64_CONSOLE_MODE": "series-x",
                                            "NATIV64_WINDOW_SIZE": "1920x1080", "NATIV64_APU_MAP_ONE_ARG": "1",
                                            "NATIV64_XAPU_WORKER": "1", "NATIV64_THREAD_PRIORITY": "1", smooth: "1",
                                            "captures": "off", "VICTORY_REFRESH_CHECK": "0",
                                            "VKD3D_CONFIG": "fault,no_descriptor_heap"})
        self.assertEqual(p["larp AMD"], {k: v for k, v in p["larp NVIDIA"].items() if k != smooth} | {CARD: "amd"})
        three = "VICTORY_SKIP_PIPELINES=fdd56d97a806bcca VICTORY_WC_NO_BACK_MIN_KB=1024 VICTORY_SYNC_PRELUDE_TS=1"
        extra = {name: x.extra for name, x in load_profiles().items()}
        self.assertEqual([extra[n] for n in ("Vulkan NVIDIA", "Vulkan AMD")], [three] * 2)
        self.assertEqual([extra["larp NVIDIA"], extra["larp AMD"]], ["LARP_FRAME_RATE=60 LARP_KEEP_ALL=1 LARP_PERF_OVERLAY=1"] * 2)

    def test_no_wave_rdna_card_memory_or_radv_variable_on_amd(self):
        for name, x in load_profiles().items():
            if x.values[CARD] != "amd":
                continue
            # (the frame-rate cap, keeping every pipeline and the performance panel are the same on every card)
            text = " ".join([x.extra.replace("LARP_FRAME_RATE=60", "").replace("LARP_KEEP_ALL=1", "").replace("LARP_PERF_OVERLAY=1", ""), *x.values])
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
VICTORY_AMBIENT = "0.65"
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
        self.assertIn("a: VICTORY_AMBIENT='0.65' is not one of the switch's values", errors)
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
VICTORY_AMBIENT = "1"
NATIV64_WINDOW = "windowed"

[[profile]]
name = "on top"
base = { profile = "base" }
extra = ["B=2"]
[profile.values]
VICTORY_AMBIENT = "0.5"

[[profile]]
name = "on mine"
base = { preset = "Mine" }
extra = ["C=3"]
[profile.values]
card = "amd"
''')
        presets = Presets(self.paths.presets, path)
        self.assertEqual(presets.get("on top"),
                         {"values": {"VICTORY_AMBIENT": "0.5", "NATIV64_WINDOW": "windowed"}, "extra": "A=1 B=2"})
        self.assertEqual(presets.get("on mine"), {"values": {"card": "amd"}, "extra": "C=3"}, "no preset Mine")
        presets.save("Mine", {"values": {"VICTORY_AMBIENT": "1", "card": "nvidia"}, "extra": "D=4"})
        self.assertEqual(presets.get("on mine"), {"values": {"VICTORY_AMBIENT": "1", "card": "amd"}, "extra": "D=4 C=3"})


class InTheList(TempHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()

    def test_listed_with_the_users_presets_and_marked(self):
        core = Core(self.paths)
        core.presets.save("mine", core.store.snapshot())
        self.assertEqual(core.presets.names(), sorted(["mine", *FOUR], key=str.casefold))
        self.assertEqual([n for n in core.presets.names() if core.presets.is_builtin(n)], sorted(FOUR, key=str.casefold))
        self.assertFalse(core.presets.is_builtin("mine"))
        self.assertEqual(set(core.presets.all()), {"mine", *FOUR})
        self.assertEqual(list(json.loads(self.paths.presets.read_text())), ["mine"], "no built-in in the user's file")

    def test_loading_one_is_loading_a_preset(self):
        core = Core(self.paths)
        core.store.apply_snapshot(core.presets.get("larp AMD"))
        v = core.store.values()
        self.assertEqual((v[VAR], v[CARD]), ("larp", "amd"))
        core.store.apply_snapshot(core.presets.get("Vulkan NVIDIA"))
        v = core.store.values()
        self.assertEqual((v[VAR], v[CARD], v["VICTORY_RAYS_MISS"], v["captures"]), ("vulkan", "nvidia", "1", "off"))
        self.assertTrue(core.store.extra().startswith("VICTORY_SKIP_PIPELINES=fdd56d97a806bcca "))
        diffs = sorted(core.differences())  # (sorted: the settings file keeps its lines' order)
        text = "\n".join(diffs)
        for part in ("VICTORY_RAYS_MISS=1    [settings file]", "VICTORY_SYNC_PRELUDE_TS=1    [extra]",
                     "VICTORY_CAPTURE not set", "NATIV64_CONSOLE_MODE=series-x    [launcher]"):
            self.assertIn(part, text)
        # A preset saved now is the same snapshot: it compares with the built-in as equal.
        core.presets.save("copy", core.store.snapshot())
        core.store.defaults()
        core.store.apply_snapshot(core.presets.get("copy"))
        self.assertEqual(sorted(core.differences()), diffs)

    def test_each_of_the_four_composes_and_gives_its_engine_and_card(self):
        core = Core(self.paths)
        for name in FOUR:
            core.store.defaults()
            core.store.apply_snapshot(core.presets.get(name))
            c = core.compose(RUN)
            eng, card = name.split()
            self.assertEqual(c.errors, [], name)
            self.assertEqual(c.set.get(VAR, ""), ENGINES[eng], name)
            self.assertEqual((c.card, c.set["NATIV64_GPU"]), CARDS[card], name)
            self.assertEqual(engine.base(c), "larp" if eng == "larp" else "victory", name)
            self.assertEqual("MESA_SHADER_CACHE_DIR" in c.set, card == "AMD", name)
            if card == "AMD":
                self.assertFalse([k for k in c.set if k.startswith(("NVPRESENT_", "__GL_"))], name)

    def test_a_users_preset_of_the_same_name_wins(self):
        core = Core(self.paths)
        mine = {"values": {"VICTORY_AMBIENT": "1"}, "extra": "X=1"}
        core.presets.save("Vulkan AMD", mine)
        self.assertFalse(core.presets.is_builtin("Vulkan AMD"))
        self.assertEqual(core.presets.get("Vulkan AMD"), mine)
        self.assertEqual(core.presets.all()["Vulkan AMD"], mine)
        self.assertEqual(core.presets.names().count("Vulkan AMD"), 1)
        core.presets.delete("Vulkan AMD")
        self.assertTrue(core.presets.is_builtin("Vulkan AMD"), "the built-in comes back")
        self.assertEqual(core.presets.get("Vulkan AMD")["values"][CARD], "amd")

    def test_a_built_in_cannot_be_deleted(self):
        core = Core(self.paths)
        with self.assertRaisesRegex(ValueError, "built-in profile"):
            core.presets.delete("larp AMD")
        self.assertIn("larp AMD", core.presets.names())
        self.assertFalse(self.paths.presets.exists())
        with self.assertRaises(KeyError):
            core.presets.get("no such preset")
        core.presets.delete("no such preset")  # nothing to do


class Cli(TempHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()

    def test_the_listing_marks_the_built_ins(self):
        core = Core(self.paths)
        core.presets.save("Mine", {"values": {}, "extra": ""})
        core.presets.save("larp AMD", {"values": {}, "extra": ""})
        out = io.StringIO()
        self.assertEqual(cli.main(["--presets"], core=core, out=out, err=io.StringIO()), 0)
        self.assertEqual(out.getvalue().splitlines(), [
            "larp AMD       yours, in place of the built-in",
            "larp NVIDIA    built-in, played",
            "Mine           yours",
            "Vulkan AMD     built-in, never run",
            "Vulkan NVIDIA  built-in, never run",
        ])

    def test_load_preset_then_the_card(self):
        core = Core(self.paths)
        err = io.StringIO()
        self.assertEqual(cli.main(["--load-preset", "Vulkan NVIDIA", "--card", "amd"], core=core,
                                  out=io.StringIO(), err=err), 0)
        self.assertEqual(err.getvalue().splitlines(), ["preset loaded: Vulkan NVIDIA", "card: AMD (RX 9070)"])
        v = Core(self.paths).store.values()
        self.assertEqual((v[VAR], v["VICTORY_RAYS_MISS"], v[CARD]), ("vulkan", "1", "amd"))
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
        self.c.presets.save("Mine", {"values": {"VICTORY_AMBIENT": "1"}, "extra": ""})
        self.w = gui.MainWindow(self.c)
        self.s = self.w.settings

    def tearDown(self):
        self.w.timer.stop()
        self.w.close()
        self.w.deleteLater()
        self.app.processEvents()
        super().tearDown()

    def items(self) -> list[str]:
        return [self.s.preset.itemText(i) for i in range(self.s.preset.count())]

    def pick(self, name: str) -> None:
        self.s.preset.setCurrentIndex(self.s.preset.findData(name))

    def test_built_ins_are_marked_and_cannot_be_deleted(self):
        self.assertEqual(self.items(), ["larp AMD (built-in)", "larp NVIDIA (built-in)", "Mine",
                                        "Vulkan AMD (built-in)", "Vulkan NVIDIA (built-in)"])
        self.pick("larp NVIDIA")
        self.assertTrue(self.s.load_btn.isEnabled())
        self.assertFalse(self.s.del_btn.isEnabled())
        self.assertIn("Played.", self.s.preset.itemData(self.s.preset.currentIndex(), self.tip))
        self.pick("Mine")
        self.assertTrue(self.s.del_btn.isEnabled())

    def test_loading_a_built_in_shows_in_the_differences(self):
        self.pick("Vulkan AMD")
        self.s.load_btn.click()
        self.assertEqual(self.c.store.values()[VAR], "vulkan")
        self.assertEqual(self.s.combos[CARD].currentData(), "amd")
        diff = self.s.diff.toPlainText()
        self.assertIn("NATIV64_VICTORY_HOST=vulkan    [launcher]", diff)
        self.assertIn("NATIV64_GPU=RX 9070    [card]", diff)
        self.assertEqual(self.s.preset.currentData(), "Vulkan AMD", "the choice stays")

    def test_saving_under_a_built_ins_name_makes_a_preset_of_the_users(self):
        Q = self.QtWidgets
        self.c.store.set("VICTORY_AMBIENT", "0.5")
        self.pick("larp NVIDIA")
        with patch.object(Q.QInputDialog, "getText", return_value=("larp NVIDIA", True)) as ask, \
                patch.object(Q.QMessageBox, "question", return_value=Q.QMessageBox.StandardButton.Yes) as sure:
            self.s.save_btn.click()
        self.assertEqual(ask.call_args.kwargs["text"], "larp NVIDIA")
        self.assertIn("is a built-in profile", sure.call_args.args[2])
        self.assertIn("larp NVIDIA", self.items())
        self.assertNotIn("larp NVIDIA (built-in)", self.items())
        self.assertEqual(self.c.presets.user()["larp NVIDIA"]["values"]["VICTORY_AMBIENT"], "0.5")
        self.assertTrue(self.s.del_btn.isEnabled())
        with patch.object(Q.QMessageBox, "question", return_value=Q.QMessageBox.StandardButton.Yes) as sure:
            self.s.del_btn.click()
        self.assertIn("The built-in profile of this name comes back.", sure.call_args.args[2])
        self.assertIn("larp NVIDIA (built-in)", self.items())


if __name__ == "__main__":
    unittest.main()
