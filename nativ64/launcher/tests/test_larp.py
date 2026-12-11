"""The default larp engine uses its own binary and caches. Tests use fake binaries."""

import io
import os
import subprocess
import sys
import time
import unittest
from pathlib import Path
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from helpers import TempHome, close_window, fake_name, wait_for  # noqa: E402
from test_prepare import FAKE_PREPARE  # noqa: E402

from nativ64_launcher import cli, compose, history  # noqa: E402
from nativ64_launcher import prepare as prep  # noqa: E402
from nativ64_launcher.core import Core, LARP_BUILD, controller_env  # noqa: E402
from nativ64_launcher.prepare import PrepareError, Preparer  # noqa: E402
from nativ64_launcher.runs import Runner, RunError  # noqa: E402
from nativ64_launcher.settings import load_table  # noqa: E402

RUN = "/RUN-DIR"
CHEATS = "NATIV64_CHEATS"
LABEL = "Direct3D 12 over vkd3d-proton, larp base"


class LarpHome(TempHome):
    def binary(self, path: Path, text: str) -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755)
        return path

    def setUp(self):
        super().setUp()
        self.with_xdg()
        self.fake_repo()

    def larp_binary(self, text: str = "#!/bin/sh\nexit 0\n") -> Path:
        return self.binary(self.paths.larp_binary, text)

    def larp_core(self, preparer: Preparer | None = None) -> Core:
        """A core with the larp engine chosen, whose run and prepare have names of their own
        (a real run or prepare on this computer is not the test's)."""
        name = fake_name()
        runner = Runner(self.paths, command=["/bin/false"], process_name=name)
        self.runners.append(runner)
        preparer = preparer or Preparer(self.paths, process_name="fkp-" + name[6:])
        core = Core(self.paths, runner=runner, preparer=preparer)
        core.store.set_engine("larp")
        return core


class Default(LarpHome):
    """The larp base is the default engine (the old base's Direct3D 12 engine was removed)."""

    def test_the_default_environment_is_the_larp_bases(self):
        core = Core(self.paths)
        c = core.compose(RUN)
        lib = self.paths.vkd3d / "prefix-player" / "lib"
        self.assertEqual(c.set["NATIV64_RUN"], str(self.paths.larp_binary))
        self.assertEqual(c.set["NATIV64_D3D12"], "larp")
        self.assertEqual(c.set["__GL_SHADER_DISK_CACHE_PATH"],
                         str(self.paths.state / "larp-cache" / "nvidia-glcache"))
        self.assertEqual(c.set["LD_PRELOAD"], f"{lib}/libvkd3d-proton-d3d12core.so {lib}/libvkd3d-proton-d3d12.so")
        self.assertEqual(c.unset, [*compose.INPUT_VARS, "NATIV64_XG_CONSOLE_DEFAULTS", "LARP_OWNED_DURABLES"])
        self.assertEqual(core.differences(c), [])

    def test_the_default_prepare_is_in_larp_cache_for_the_larp_binary(self):
        core = Core(self.paths)
        cache = self.paths.state / "larp-cache"
        self.assertEqual((core.preparer.cache, core.preparer.lock, core.preparer.stamp),
                         (cache, cache / "prepare.lock", cache / "prepare-stamp.txt"))
        self.assertEqual(Preparer(self.paths).cache, cache, "a preparer on its own is the default's")


class Composition(LarpHome):
    def test_input_and_radar_choices_do_not_change_profiles_or_pick_a_pad(self):
        core = self.larp_core()
        self.assertEqual(core.table.by_id("LARP_PROMPTS").choices[0].label, "Use environment (normally stock)")
        selected = {"LARP_MNK": "1", "LARP_PROMPTS": "keys",
                    "LARP_HUD_PLACEMENT": "screen edges", "LARP_HUD_SCALE": "75%"}
        for name, choices in {"LARP_MNK": ["", "0", "1"], "LARP_PROMPTS": ["", "xbox", "keys", "playstation"],
                              "LARP_HUD_PLACEMENT": ["", "centered", "screen edges"],
                              "LARP_HUD_SCALE": ["", "50%", "75%", "100%", "125%", "150%"]}.items():
            self.assertEqual([c.value for c in core.table.by_id(name).choices], choices)
        for profile in core.presets.profiles():
            core.store.apply_snapshot(core.presets.get(profile))
            self.assertTrue(selected.keys().isdisjoint(core.compose(RUN).set), profile)
        default = core.compose(RUN).set
        core.store.set_many(selected)
        self.assertEqual(core.compose(RUN).set, {**default, **selected})
        # Explicit Off and Stock override both the saved On and inherited requests.
        core.store.set_many({"LARP_MNK": "0", "LARP_PROMPTS": "xbox"})
        env = self.larp_core().compose(RUN).environ(selected)
        self.assertEqual((env["LARP_MNK"], env["LARP_PROMPTS"]), ("0", "xbox"))

    def test_the_vkd3d_choice_picks_the_preloaded_build(self):
        core = self.larp_core()
        core.store.set("VKD3D_PREFIX", "prefix-diag2s")
        lib = self.paths.vkd3d / "prefix-diag2s" / "lib"
        self.assertEqual(core.compose(RUN).set["LD_PRELOAD"],
                         f"{lib}/libvkd3d-proton-d3d12core.so {lib}/libvkd3d-proton-d3d12.so")

    def test_the_extra_line_still_wins_and_the_input_variables_stay_unset(self):
        core = self.larp_core()
        core.store.set_many({}, extra="NATIV64_RUN=/own/nativ64-run LARP_UPSCALER=on NATIV64_INPUT_SCRIPT=/s")
        c = core.compose(RUN)
        self.assertEqual((c.set["NATIV64_RUN"], c.source["NATIV64_RUN"]), ("/own/nativ64-run", "extra"))
        self.assertEqual(c.set["NATIV64_D3D12"], "larp")
        self.assertEqual(c.set["LARP_UPSCALER"], "on")
        for k in compose.INPUT_VARS:
            self.assertNotIn(k, c.set)
            self.assertIn(k, c.unset)
        env = c.environ({"NATIV64_INPUT_SOCKET": "/x", "HOME": "/h"})
        self.assertEqual({k for k in compose.INPUT_VARS if k in env}, set())


class Runs(LarpHome):
    def test_list_pads_uses_only_the_check_and_current_pad_selection(self):
        self.larp_binary('#!/bin/sh\nprintf "%s %s %s\\n" "$#" "$1" "$NATIV64_PAD_NAME"\n')
        core = self.larp_core()
        core.store.set_many({}, extra="NATIV64_PAD_NAME=8BitDo")
        out = io.StringIO()
        self.assertEqual(cli.main(["--list-pads"], core=core, out=out), 0)
        self.assertIn("1 --list-pads 8BitDo", out.getvalue())
        self.assertIsNone(core.current_run())

    def test_cli_detect_lists_usable_choices_and_stores_the_same_key_for_play(self):
        key = "SDL3/2dc8:310b//Pad One"
        self.larp_binary(f'#!/bin/sh\ntest "$1 $2" = "--list-pads --picker" || exit 5\n'
                         f'printf "PAD\\tyes\\tyes\\tinput3\\t{key}\\tmapped\\n"\n'
                         'printf "PAD\\tno\\tno\\tinput4\\tevdev/0000:0001//Keyboard\\tno axes\\n"\n')
        core = self.larp_core()
        out = io.StringIO()
        self.assertEqual(cli.main(["--detect-controllers"], core=core, out=out), 0)
        self.assertIn(key, out.getvalue())
        self.assertNotIn("Keyboard", out.getvalue())
        self.assertEqual(cli.main(["--detect-controllers", "--show-all-devices"], core=core, out=out), 0)
        self.assertIn("Keyboard", out.getvalue())
        self.assertEqual(cli.main(["--controller", "evdev/0000:0001//Keyboard"], core=core), 1)
        self.assertEqual(cli.main(["--controller", key], core=core), 0)
        reopened = self.larp_core()
        self.assertEqual(reopened.run_compose()(RUN).set["NATIV64_PAD_PREFERRED"], key)
        self.assertEqual(cli.main(["--controller", "auto"], core=reopened), 0)
        self.assertNotIn("NATIV64_PAD_PREFERRED", core.compose().set)

    def test_controllers_uses_the_release_library_directory_before_inherited_paths(self):
        self.larp_binary('#!/bin/sh\nprintf "%s\\n" "$LD_LIBRARY_PATH"\n')
        deps = self.paths.repo.parent / "lib/deps"
        deps.mkdir(parents=True)
        core = self.larp_core()
        core.store.set_many({}, extra="NATIV64_SYSTEM_LIBS=0 LD_LIBRARY_PATH=/existing")
        code, output = core.list_pads()
        self.assertEqual(code, 0)
        self.assertIn(f"{deps}:/existing", output.splitlines())

    def test_auto_uses_bundled_libraries_only_for_missing_dependencies(self):
        deps = self.paths.repo.parent / "lib/deps"
        deps.mkdir(parents=True)
        binary = self.paths.larp_binary
        with patch("nativ64_launcher.core.subprocess.run") as probe:
            self.assertNotIn("LD_LIBRARY_PATH", controller_env(deps, binary, {"NATIV64_SYSTEM_LIBS": "1"}))
            probe.assert_not_called()
            probe.return_value = subprocess.CompletedProcess([], 0, stdout="libxyz => /lib/libxyz")
            self.assertNotIn("LD_LIBRARY_PATH", controller_env(deps, binary, {}))
            probe.return_value.stdout = "libxyz => not found"
            self.assertEqual(controller_env(deps, binary, {})["LD_LIBRARY_PATH"], str(deps))

    def test_a_larp_run_says_which_engine_ran(self):
        core, _ = self.core()
        larp = self.larp_binary()
        core.store.set_many({}, extra="FAKE_SHOW=NATIV64_D3D12 NATIV64_XG_CONSOLE_DEFAULTS=1")
        err = io.StringIO()
        self.assertEqual(cli.main(["--play"], core=core, out=io.StringIO(), err=err), 0)
        self.assertIn("warning: larp: NATIV64_XG_CONSOLE_DEFAULTS=1 ignored", err.getvalue())
        rec = core.runner.current()
        wait_for(lambda: not core.runner.running(rec), timeout=15)
        self.assertTrue(Path(rec.dir).name.startswith("nativ64-run-"), "the folder naming is kept")
        env = (Path(rec.dir) / "run.env").read_text().splitlines()
        self.assertIn(f"# engine: {LABEL}", env)
        self.assertIn(f"# engine binary: {larp} (target/larp of the launcher's checkout)", env)
        self.assertIn(f"NATIV64_RUN={larp}", env)
        self.assertIn("NATIV64_D3D12=larp", env)
        self.assertIn("env NATIV64_D3D12=larp", (Path(rec.dir) / "title.log").read_text())
        differs = history.parse_run_env(Path(rec.dir) / "run.env")
        self.assertEqual(differs, ["FAKE_SHOW=NATIV64_D3D12    [extra]"], "the default engine")

    def test_no_binary_no_run_and_the_message_says_how_to_build_it(self):
        core, _ = self.core()
        self.paths.larp_binary.unlink()
        with self.assertRaises(RunError) as e:
            core.play()
        self.assertEqual(str(e.exception).splitlines(), [
            f"The larp base needs a nativ64-run built with the larp feature: {self.paths.larp_binary} "
            "(target/larp of the launcher's checkout) is not there.",
            f"Build it in {self.paths.repo.parent} with",
            "  ./build.sh",
            'See docs/launcher.md, "Graphics engine".',
        ])
        self.assertEqual(list(self.paths.state.glob("nativ64-run-*")), [])
        out = io.StringIO()
        self.assertEqual(cli.main(["--play"], core=core, out=out, err=io.StringIO()), 1)
        self.assertIn("not started: The larp base needs a nativ64-run", out.getvalue())
        self.binary(self.paths.larp_binary, "").chmod(0o644)
        with self.assertRaisesRegex(RunError, "is not executable"):
            core.play()

    def test_print_env_shows_the_binary_or_why_there_is_none(self):
        core = self.larp_core()
        out = io.StringIO()
        self.assertEqual(cli.main(["--print-env"], core=core, out=out, err=io.StringIO()), 1)
        self.assertIn("# The larp base needs a nativ64-run built with the larp feature", out.getvalue())
        self.assertIn(f"#   {LARP_BUILD}", out.getvalue().splitlines())
        larp = self.larp_binary()
        out = io.StringIO()
        self.assertEqual(cli.main(["--print-env"], core=core, out=out, err=io.StringIO()), 0)
        lines = out.getvalue().splitlines()
        self.assertIn(f"# engine binary: {larp} (target/larp of the launcher's checkout)", lines)
        self.assertIn("NATIV64_D3D12=larp", lines)


class Prepare(LarpHome):
    def test_the_stamp_tracks_the_larp_binary(self):
        core = Core(self.paths)
        larp = self.paths.state / "larp-cache"
        self.assertEqual((core.preparer.cache, core.preparer.lock, core.preparer.stamp),
                         (larp, larp / "prepare.lock", larp / "prepare-stamp.txt"))
        self.assertFalse(core.preparer.unprepared(), "no larp binary: nothing to prepare")
        b = self.larp_binary()
        self.assertTrue(core.preparer.unprepared())
        st = b.stat()
        larp.mkdir(parents=True)
        (larp / "prepare-stamp.txt").write_text(
            f"base=larp\nbinary={b}\nbinary_size={st.st_size}\nbinary_mtime={int(st.st_mtime)}\n")
        self.assertFalse(core.preparer.unprepared())

    def test_it_is_not_skipped_and_gets_the_runs_binary_and_values(self):
        core = self.larp_core()
        larp = self.larp_binary()
        core.store.set_many({}, extra="LARP_UPSCALER=on LARP_HOST_MAX_WAVE=64 NATIV64_GPU=RTX_4090")
        with patch("nativ64_launcher.prepare.subprocess.Popen") as popen:
            popen.return_value.pid = 1 << 30  # no such process
            core.prepare()
        args, kw = popen.call_args
        self.assertEqual(args[0][5:], [str(larp), "--prepare"])
        env = kw["env"]
        run = core.run_compose()(RUN).environ(os.environ)
        for k in ("NATIV64_RUN", "NATIV64_D3D12", "NATIV64_GPU", "LARP_UPSCALER", "LARP_HOST_MAX_WAVE",
                  "LD_PRELOAD", "__GL_SHADER_DISK_CACHE_PATH"):
            self.assertEqual(env.get(k), run.get(k), k)
        self.assertEqual(env["NATIV64_D3D12"], "larp")
        self.assertEqual(env["NATIV64_GPU"], "RTX_4090")
        self.assertEqual(env["__GL_SHADER_DISK_CACHE_PATH"], str(self.paths.state / "larp-cache" / "nvidia-glcache"))
        self.assertTrue((self.paths.state / "larp-cache" / "nvidia-glcache").is_dir())
        self.assertFalse((self.paths.state / "victory-cache").exists())
        for k in compose.INPUT_VARS:
            self.assertNotIn(k, env)

    def test_a_card_left_out_of_the_extra_line_is_run_native_shs_default(self):
        core = self.larp_core()
        self.larp_binary()
        core.store.set_many({}, extra="-u NATIV64_GPU")
        with patch("nativ64_launcher.prepare.subprocess.Popen") as popen:
            popen.return_value.pid = 1 << 30
            core.prepare()
        self.assertEqual(popen.call_args[1]["env"]["NATIV64_GPU"], "RTX 5090", "as run-native.sh gives the run")

    def test_no_binary_no_prepare(self):
        core = self.larp_core()
        with self.assertRaises(PrepareError) as e:
            core.prepare()
        self.assertIn(LARP_BUILD, str(e.exception))
        out = io.StringIO()
        self.assertEqual(cli.main(["--prepare"], core=core, out=out, err=io.StringIO()), 1)
        self.assertIn("not started: The larp base needs a nativ64-run", out.getvalue())
        self.assertFalse(core.preparer.log.exists())
        self.assertFalse(core.preparer.current_file.exists())

    def test_a_prepare_of_the_binary_in_the_extra_line_writes_its_stamp_in_larp_cache(self):
        self.fake_game()
        pname = "fkp-" + fake_name()[6:]
        script = self.root / pname
        script.write_text(FAKE_PREPARE.format(python=sys.executable), encoding="utf-8")
        script.chmod(0o755)
        preparer = Preparer(self.paths, process_name=pname)
        core = self.larp_core(preparer=preparer)
        core.store.set_many({}, extra=f"NATIV64_RUN={script} FAKE_STAMP={preparer.stamp} FAKE_BINARY={script}")
        try:
            out = io.StringIO()
            self.assertEqual(cli.main(["--prepare"], core=core, out=out, err=io.StringIO()), 0, out.getvalue())
            self.assertIn("prepare: end done", out.getvalue())
        finally:
            preparer.stop(kill=True)
            wait_for(lambda: not preparer.running())
            for p in preparer._children:
                p.wait()
        stamp = prep.read_stamp(self.paths.state / "larp-cache" / "prepare-stamp.txt")
        self.assertEqual(stamp["binary"], str(script))
        self.assertFalse((self.paths.state / "victory-cache" / "prepare-stamp.txt").exists())


class Window(LarpHome):
    def setUp(self):
        super().setUp()
        from PySide6 import QtWidgets

        from nativ64_launcher import gui
        self.app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
        self.c, _ = self.core()
        self.fake_game(installed=True)
        self.w = gui.MainWindow(self.c)

    def tearDown(self):
        close_window(self.w)
        super().tearDown()

    def test_larp_keeps_prepare_and_shows_its_lines(self):
        self.larp_binary()
        self.w.tick()
        self.assertTrue(self.w.prepare_page.start_btn.isEnabled())
        self.assertEqual(self.w.prepare_page.why.text(), "")
        hint = self.w.run_page.hint.text().splitlines()
        self.assertEqual(hint[-1], prep.HINT, "the larp binary has no stamp in larp-cache")
        self.assertEqual(self.w.prepare_page.last.text(), "never")
        larp = self.paths.state / "larp-cache"
        larp.mkdir(parents=True)
        (larp / "prepare-stamp.txt").write_text(f"binary=/elsewhere\nfinished={int(time.time())}\n"
                                                "shaders_translated=7\nseconds=3\n")
        self.w.prepare_page.show_stamp()
        self.assertIn("7 shaders translated", self.w.prepare_page.last.text())


if __name__ == "__main__":
    unittest.main()


class CheatsSwitch(LarpHome):
    """NATIV64_CHEATS: the larp base's Cheats page. Off unless chosen, in no built-in profile."""

    def test_the_switch_is_off_or_on_and_off_by_default(self):
        s = load_table().by_var(CHEATS)
        self.assertEqual((s.id, s.group, s.label, s.default, s.apply, s.experiment, s.free),
                         (CHEATS, "gameplay", "Cheats", "", "env", False, False))
        self.assertEqual([(c.value, c.label) for c in s.choices], [("", "Off"), ("1", "On")])
        for words in ("F10 menu", "stays in your save"):
            self.assertIn(words, s.description)

    def test_no_built_in_profile_turns_it_on(self):
        from nativ64_launcher.settings import load_profiles
        for name, p in load_profiles().items():
            self.assertNotIn(CHEATS, p.values, name)
            self.assertNotIn(CHEATS, p.extra, name)

    def test_off_puts_nothing_in_the_environment(self):
        c = self.larp_core().compose(RUN)
        self.assertNotIn(CHEATS, c.set)
        self.assertFalse(any(CHEATS in line for line in c.lines()))

    def test_on_with_the_larp_engine_is_in_the_environment_with_no_warning(self):
        core = self.larp_core()
        core.store.set(CHEATS, "1")
        c = core.compose(RUN)
        self.assertEqual(c.set[CHEATS], "1")
        self.assertFalse(any(CHEATS in note for note in c.notes))

    def test_speedometer_units_are_opt_in(self):
        var = "NATIV64_SPEEDOMETER"
        switch = load_table().by_var(var)
        self.assertEqual([(c.value, c.label) for c in switch.choices], [("", "Off"), ("1", "km/h"), ("mph", "mph")])
        core = self.larp_core()
        self.assertNotIn(var, core.compose(RUN).set)
        core.store.set(var, "mph")
        self.assertEqual(core.compose(RUN).set[var], "mph")
        self.assertNotIn(CHEATS, core.compose(RUN).set)
