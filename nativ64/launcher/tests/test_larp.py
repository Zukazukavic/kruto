"""The larp engine: a second renderer base in a binary of its own, with its own caches.

It is the default engine since the old base's Direct3D 12 engine was removed. The run and the prepare use the larp
binary and NATIV64_D3D12=larp, the prepare's lock and stamp are in larp-cache, the driver's
cache is larp-cache/nvidia-glcache, and the launcher names the old base's switches the larp
base ignores. The binaries here are scripts of the tests; no real nativ64-run starts.
Every test points the launcher's checkout at a temporary folder.
"""

import io
import os
import sys
import time
import unittest
from pathlib import Path
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from helpers import fake_name, wait_for  # noqa: E402
from test_engine import EngineHome  # noqa: E402
from test_prepare import FAKE_PREPARE  # noqa: E402

from nativ64_launcher import cli, compose, engine, history  # noqa: E402
from nativ64_launcher import prepare as prep  # noqa: E402
from nativ64_launcher.core import Core  # noqa: E402
from nativ64_launcher.prepare import PrepareError, Preparer  # noqa: E402
from nativ64_launcher.runs import Runner, RunError  # noqa: E402
from nativ64_launcher.settings import load_table  # noqa: E402

RUN = "/RUN-DIR"
VAR = engine.VAR
LABEL = "Direct3D 12 over vkd3d-proton, larp base (experimental)"
XG = "VICTORY_XG_CONSOLE_DEFAULTS"


class LarpHome(EngineHome):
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
        core.store.set(VAR, engine.LARP)
        return core


class Default(LarpHome):
    """The larp base is the default engine (the old base's Direct3D 12 engine was removed)."""

    def test_the_default_environment_is_the_larp_bases(self):
        core = Core(self.paths)
        c = core.compose(RUN)
        lib = self.paths.vkd3d / "prefix-diag2" / "lib"
        self.assertEqual((c.set[VAR], c.source[VAR]), ("larp", "default"))
        self.assertEqual(c.set["NATIV64_RUN"], str(self.paths.larp_binary))
        self.assertEqual(c.set["NATIV64_D3D12"], "larp")
        self.assertEqual(c.set["__GL_SHADER_DISK_CACHE_PATH"],
                         str(self.paths.state / "larp-cache" / "nvidia-glcache"))
        self.assertEqual(c.set["LD_PRELOAD"], f"{lib}/libvkd3d-proton-d3d12core.so {lib}/libvkd3d-proton-d3d12.so")
        self.assertEqual(c.unset, [*compose.INPUT_VARS, XG])
        self.assertEqual(core.differences(c), [])
        self.assertEqual(engine.base(c), "larp")

    def test_the_default_prepare_is_in_larp_cache_for_the_larp_binary(self):
        core = Core(self.paths)
        cache = self.paths.state / "larp-cache"
        self.assertEqual((core.preparer.cache, core.preparer.lock, core.preparer.stamp),
                         (cache, cache / "prepare.lock", cache / "prepare-stamp.txt"))
        self.assertEqual(core.preparer.binary(), self.paths.larp_binary)
        self.assertEqual(Preparer(self.paths).cache, cache, "a preparer on its own is the default's")


class Choice(LarpHome):
    def test_the_first_choice_of_the_setting_and_its_default(self):
        s = load_table().by_id(VAR)
        self.assertEqual([(c.value, c.label) for c in s.choices],
                         [("larp", LABEL), ("vulkan", "Native Vulkan (experimental)")])
        self.assertEqual(s.default, "larp")
        self.assertIn("larp base", s.description)
        self.assertEqual(engine.LARP_LABEL, LABEL)

    def test_the_cli_stores_it_in_the_settings(self):
        core = Core(self.paths)
        err = io.StringIO()
        self.assertEqual(cli.main(["--engine", "vulkan"], core=core, out=io.StringIO(), err=io.StringIO()), 0)
        self.assertIn('"NATIV64_VICTORY_HOST": "vulkan"', self.paths.own_settings.read_text())
        self.assertEqual(cli.main(["--engine", "larp"], core=core, out=io.StringIO(), err=err), 0)
        self.assertEqual(err.getvalue(), f"engine: {LABEL}\n")
        self.assertEqual(core.store.values()[VAR], "larp")
        self.assertNotIn(VAR, core.store.own().values, "the default is stored as no entry")
        self.assertEqual(Core(self.paths).store.values()[VAR], "larp", "read back from the settings file")
        with self.assertRaises(SystemExit), patch("sys.stderr", io.StringIO()):
            cli.parser().parse_args(["--engine", "larp-base"])

    def test_presets_and_differences_show_it_like_any_setting(self):
        core = self.larp_core()
        self.assertEqual(core.differences(core.compose(RUN)), [], "the default")
        core.presets.save("larp", core.store.snapshot())
        self.assertEqual(core.presets.get("larp")["values"][VAR], "larp")
        core.store.set(VAR, "vulkan")
        self.assertIn(f"{VAR}=vulkan    [launcher]", core.differences())
        core.store.apply_snapshot(core.presets.get("larp"))
        self.assertEqual(core.compose(RUN).set[VAR], "larp")
        self.assertEqual(core.differences(), [])


class Environment(LarpHome):
    def test_a_larp_run_differs_from_the_old_bases_composition_in_these_variables_only(self):
        """The old base's: Native Vulkan's, before engine.py puts its binary in NATIV64_RUN."""
        core = Core(self.paths)
        core.store.set(VAR, "vulkan")
        base = core.compose(RUN)
        self.assertEqual(base.set["NATIV64_RUN"], str(self.paths.host_binary))
        core.store.set(VAR, "larp")
        c = core.compose(RUN)
        changed = {k: c.set[k] for k in c.set if base.set.get(k) != c.set[k]}
        self.assertEqual(changed, {
            VAR: "larp",
            "NATIV64_RUN": str(self.paths.larp_binary),
            "NATIV64_D3D12": "larp",
            "__GL_SHADER_DISK_CACHE_PATH": str(self.paths.state / "larp-cache" / "nvidia-glcache"),
        })
        self.assertEqual([k for k in base.set if k not in c.set], [], "nothing removed")
        self.assertEqual(c.unset, [*compose.INPUT_VARS, XG])
        self.assertEqual(c.set["LD_PRELOAD"], base.set["LD_PRELOAD"], "the vkd3d-proton choice still applies")
        self.assertEqual(c.set["NATIV64_GPU"], "RTX 5090")
        # The values replace the old base's in place: run.env keeps its order.
        self.assertEqual([k for k in c.set if k != VAR], [k for k in base.set if k != VAR])

    def test_the_vkd3d_choice_picks_the_preloaded_build(self):
        core = self.larp_core()
        core.store.set("VKD3D_PREFIX", "prefix-diag2s")
        lib = self.paths.vkd3d / "prefix-diag2s" / "lib"
        self.assertEqual(core.compose(RUN).set["LD_PRELOAD"],
                         f"{lib}/libvkd3d-proton-d3d12core.so {lib}/libvkd3d-proton-d3d12.so")

    def test_the_extra_line_still_wins_and_the_input_variables_stay_unset(self):
        core = self.larp_core()
        core.store.set_many({}, extra=f"NATIV64_RUN=/own/nativ64-run LARP_UPSCALER=on NATIV64_INPUT_SCRIPT=/s {XG}=1")
        c = core.compose(RUN)
        self.assertEqual((c.set["NATIV64_RUN"], c.source["NATIV64_RUN"]), ("/own/nativ64-run", "extra"))
        self.assertEqual(c.set["NATIV64_D3D12"], "larp")
        self.assertEqual(c.set["LARP_UPSCALER"], "on")
        for k in (*compose.INPUT_VARS, XG):
            self.assertNotIn(k, c.set)
            self.assertIn(k, c.unset)
        self.assertEqual(c.dropped, [f"{XG}=1"])
        self.assertIn(f"larp base: {XG} is always unset with this base ({XG}=1 ignored)", c.notes)
        env = c.environ({"NATIV64_INPUT_SOCKET": "/x", XG: "1", "HOME": "/h"})
        self.assertEqual({k for k in (*compose.INPUT_VARS, XG) if k in env}, set())


class Warnings(LarpHome):
    def group_line(self, w: list[str]) -> str:
        return [line for line in w if "of the played set" in line][0]

    def test_the_defaults_give_two_lines(self):
        c = self.larp_core().compose(RUN)
        w = engine.warnings(c)
        old = [k for k in c.set if k.startswith("VICTORY_") and k not in engine.LARP_READS]
        self.assertGreater(len(old), 20)
        self.assertEqual(w, [
            engine.LARP_NOT_YET,
            f"larp base: {len(old)} VICTORY_* switches of the played set, the defaults and the frame captures are "
            "the old base's; this base ignores them, and none of the old base's title patches run",
        ])
        self.assertTrue(set(w) <= set(c.notes), "the box of differences shows them")

    def test_one_line_for_each_switch_the_user_set_and_none_for_the_shared_ones(self):
        core = self.larp_core()
        core.store.set_many({"VICTORY_RAYS_MISS": "1", "VICTORY_REFRESH_CHECK": "1", "VICTORY_DSP_GAIN": "1",
                             "NATIV64_VICTORY_ALIAS_SPLIT": "1"},
                            extra="VICTORY_RENDER_1080P=1 NATIV64_VICTORY_TOUCH_KEEP=1 LARP_RESOLUTION=1920x1080")
        w = engine.warnings(core.compose(RUN))
        self.assertIn("larp base: VICTORY_RAYS_MISS=1 is a switch of the old base; this base ignores it", w)
        self.assertIn("larp base: VICTORY_RENDER_1080P=1 is a switch of the old base; this base ignores it", w)
        for shared in ("VICTORY_REFRESH_CHECK", "VICTORY_DSP_GAIN", "ALIAS_SPLIT", "TOUCH_KEEP", "LARP_"):
            self.assertFalse([line for line in w if shared in line], shared)
        self.assertIn("other VICTORY_* switches", self.group_line(w))
        self.assertEqual(len(w), 4)

    def test_many_switches_are_named_on_one_line(self):
        core = self.larp_core()
        mine = ["VICTORY_NATIVE_RT", "VICTORY_BVH_BUILDER", "VICTORY_AMBIENT_RT", "VICTORY_WATER_LIGHT",
                "VICTORY_DYNAMIC_WAIT", "VICTORY_NATIVE_RT_DECODE"]
        core.store.set_many({}, extra=" ".join(f"{k}=1" for k in mine))
        w = engine.warnings(core.compose(RUN))
        self.assertEqual(len(w), 3)
        self.assertEqual(w[1], "larp base: 6 switches you set are the old base's; this base ignores them: "
                               + ", ".join(mine))

    def test_play_prints_them_on_standard_error(self):
        core, _ = self.core()
        self.larp_binary()
        core.store.set_many({VAR: "larp", "VICTORY_RAYS_MISS": "1"})
        err = io.StringIO()
        self.assertEqual(cli.main(["--play"], core=core, out=io.StringIO(), err=err), 0, err.getvalue())
        self.assertIn("warning: larp base (experimental): a later generation", err.getvalue())
        self.assertIn("warning: larp base: VICTORY_RAYS_MISS=1 is a switch of the old base", err.getvalue())
        rec = core.runner.current()
        wait_for(lambda: not core.runner.running(rec), timeout=15)


class Runs(LarpHome):
    def test_a_larp_run_says_which_engine_ran(self):
        core, _ = self.core()
        larp = self.larp_binary()
        core.store.set_many({VAR: "larp"}, extra="FAKE_SHOW=NATIV64_D3D12")
        self.assertEqual(cli.main(["--play"], core=core, out=io.StringIO(), err=io.StringIO()), 0)
        rec = core.runner.current()
        wait_for(lambda: not core.runner.running(rec), timeout=15)
        self.assertTrue(Path(rec.dir).name.startswith("victory-world-"), "the folder naming is kept")
        env = (Path(rec.dir) / "run.env").read_text().splitlines()
        self.assertIn(f"# engine: {LABEL}", env)
        self.assertIn(f"# engine binary: {larp} (target/larp of the launcher's checkout)", env)
        self.assertIn(f"# warning: {engine.LARP_NOT_YET}", env)
        self.assertIn(f"NATIV64_RUN={larp}", env)
        self.assertIn("NATIV64_D3D12=larp", env)
        self.assertIn(f"-u {XG}", env)
        self.assertIn("env NATIV64_D3D12=larp", (Path(rec.dir) / "title.log").read_text())
        differs = history.parse_run_env(Path(rec.dir) / "run.env")
        self.assertEqual(differs, ["FAKE_SHOW=NATIV64_D3D12    [extra]"], "the default engine")

    def test_no_binary_no_run_and_the_message_says_how_to_build_it(self):
        core, _ = self.core()
        self.paths.larp_binary.unlink()
        core.store.set(VAR, "larp")
        with self.assertRaises(RunError) as e:
            core.play()
        self.assertEqual(str(e.exception).splitlines(), [
            f"The larp base needs a nativ64-run built with the larp feature: {self.paths.larp_binary} "
            "(target/larp of the launcher's checkout) is not there.",
            f"Build it in {self.paths.repo} with",
            "  cargo --config crates/nativ64-larp/linux-native-larp.toml build --locked --offline --release "
            "-p nativ64-loader --bin nativ64-run --features larp --target-dir target/larp",
            'See docs/launcher.md, "Graphics engine".',
        ])
        self.assertEqual(list(self.paths.state.glob("victory-world-*")), [])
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
        self.assertIn(f"#   {engine.LARP_BUILD}", out.getvalue().splitlines())
        larp = self.larp_binary()
        out = io.StringIO()
        self.assertEqual(cli.main(["--print-env"], core=core, out=out, err=io.StringIO()), 0)
        lines = out.getvalue().splitlines()
        self.assertIn(f"# engine binary: {larp} (target/larp of the launcher's checkout)", lines)
        self.assertIn("NATIV64_D3D12=larp", lines)
        self.assertIn(f"# {engine.LARP_NOT_YET}", lines)


class Prepare(LarpHome):
    def test_the_lock_and_the_stamp_are_in_larp_cache_and_follow_the_choice(self):
        core = Core(self.paths)
        victory, larp = self.paths.state / "victory-cache", self.paths.state / "larp-cache"
        core.store.set(VAR, "vulkan")
        self.assertEqual(core.preparer.stamp, victory / "prepare-stamp.txt")
        core.store.set(VAR, "larp")
        self.assertEqual((core.preparer.cache, core.preparer.lock, core.preparer.stamp),
                         (larp, larp / "prepare.lock", larp / "prepare-stamp.txt"))
        self.assertEqual(core.preparer.binary(), self.paths.larp_binary)
        self.assertFalse(core.preparer.unprepared(), "no larp binary: nothing to prepare")
        b = self.larp_binary()
        self.assertTrue(core.preparer.unprepared())
        # A stamp of the old base's binary in victory-cache does not count for the larp base.
        st = self.binary(self.paths.host_binary, "#!/bin/sh\n").stat()
        victory.mkdir(parents=True)
        (victory / "prepare-stamp.txt").write_text(
            f"binary={self.paths.host_binary}\nbinary_size={st.st_size}\nbinary_mtime={int(st.st_mtime)}\n")
        self.assertTrue(core.preparer.unprepared())
        st = b.stat()
        larp.mkdir(parents=True)
        (larp / "prepare-stamp.txt").write_text(
            f"base=larp\nbinary={b}\nbinary_size={st.st_size}\nbinary_mtime={int(st.st_mtime)}\n")
        self.assertFalse(core.preparer.unprepared())
        core.store.set(VAR, "vulkan")
        self.assertEqual(core.preparer.stamp, victory / "prepare-stamp.txt")

    def test_it_is_not_skipped_and_gets_the_runs_binary_and_values(self):
        core = self.larp_core()
        larp = self.larp_binary()
        core.store.set_many({}, extra="LARP_UPSCALER=on LARP_HOST_MAX_WAVE=64 NATIV64_GPU=RTX_4090")
        self.assertIsNone(engine.prepare_skipped(core.compose()))
        with patch("nativ64_launcher.prepare.subprocess.Popen") as popen:
            popen.return_value.pid = 1 << 30  # no such process
            core.prepare("used")
        args, kw = popen.call_args
        self.assertEqual(args[0][5:], [str(larp), "--prepare", "--pipelines", "used"])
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
        for k in (*compose.INPUT_VARS, XG):
            self.assertNotIn(k, env)

    def test_a_card_left_out_of_the_extra_line_is_run_native_shs_default(self):
        core = self.larp_core()
        self.larp_binary()
        core.store.set_many({}, extra="-u NATIV64_GPU")
        with patch("nativ64_launcher.prepare.subprocess.Popen") as popen:
            popen.return_value.pid = 1 << 30
            core.prepare("used")
        self.assertEqual(popen.call_args[1]["env"]["NATIV64_GPU"], "RTX 5090", "as run-native.sh gives the run")

    def test_no_binary_no_prepare(self):
        core = self.larp_core()
        with self.assertRaises(PrepareError) as e:
            core.prepare()
        self.assertIn(engine.LARP_BUILD, str(e.exception))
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
        self.w = gui.MainWindow(self.c)

    def tearDown(self):
        self.w.timer.stop()
        self.w.close()
        self.w.deleteLater()
        self.app.processEvents()
        super().tearDown()

    def test_larp_keeps_prepare_and_shows_its_lines(self):
        combo = self.w.settings.combos[VAR]
        self.assertEqual(combo.findText(LABEL + " (default)"), 0)
        self.larp_binary()
        self.c.store.set("VICTORY_RAYS_MISS", "1")
        self.w.settings.refresh()
        combo.setCurrentIndex(combo.findData("larp"))
        self.assertEqual(self.c.store.values()[VAR], "larp")
        diff = self.w.settings.diff.toPlainText()
        self.assertNotIn("NATIV64_D3D12=larp", diff, "the default engine")
        self.assertIn("note: larp base: VICTORY_RAYS_MISS=1 is a switch of the old base", diff)
        self.w.tick()
        self.assertTrue(self.w.prepare_page.start_btn.isEnabled())
        self.assertEqual(self.w.prepare_page.why.text(), "")
        hint = self.w.run_page.hint.text().splitlines()
        self.assertEqual(hint[0], engine.LARP_NOT_YET)
        self.assertEqual(hint[-1], prep.HINT, "the larp binary has no stamp in larp-cache")
        self.assertEqual(self.w.prepare_page.last.text(), "none finished yet")
        larp = self.paths.state / "larp-cache"
        larp.mkdir(parents=True)
        (larp / "prepare-stamp.txt").write_text(f"binary=/elsewhere\nfinished={int(time.time())}\n"
                                                "shaders_translated=7\nseconds=3\n")
        combo.setCurrentIndex(combo.findData("vulkan"))
        combo.setCurrentIndex(combo.findData("larp"))
        self.assertIn("7 shaders translated", self.w.prepare_page.last.text())
        combo.setCurrentIndex(combo.findData("vulkan"))
        self.w.tick()
        self.assertEqual(self.w.prepare_page.last.text(), "none finished yet")
        self.assertNotIn("larp", self.w.run_page.hint.text())


if __name__ == "__main__":
    unittest.main()


class CheatsSwitch(LarpHome):
    """NATIV64_CHEATS: the larp base's Cheats page. Off unless chosen, in no built-in profile; with
    another engine the launcher says that engine ignores it."""

    def test_the_switch_is_off_or_on_and_off_by_default(self):
        s = load_table().by_var(engine.CHEATS)
        self.assertEqual((s.id, s.group, s.label, s.default, s.apply, s.experiment, s.free),
                         (engine.CHEATS, "gameplay", "Cheats", "", "env", False, False))
        self.assertEqual([(c.value, c.label) for c in s.choices], [("", "Off"), ("1", "On")])
        for words in ("F10 menu", "larp engine", "marks the save as cheated", "real cash"):
            self.assertIn(words, s.description)

    def test_no_built_in_profile_turns_it_on(self):
        from nativ64_launcher.settings import load_profiles
        for name, p in load_profiles().items():
            self.assertNotIn(engine.CHEATS, p.values, name)
            self.assertNotIn(engine.CHEATS, p.extra, name)

    def test_off_puts_nothing_in_the_environment(self):
        c = self.larp_core().compose(RUN)
        self.assertNotIn(engine.CHEATS, c.set)
        self.assertFalse(any(engine.CHEATS in line for line in c.lines()))

    def test_on_with_the_larp_engine_is_in_the_environment_with_no_warning(self):
        core = self.larp_core()
        core.store.set(engine.CHEATS, "1")
        c = core.compose(RUN)
        self.assertEqual(c.set[engine.CHEATS], "1")
        self.assertNotIn(engine.CHEATS_ELSEWHERE, engine.warnings(c))

    def test_on_with_another_engine_is_named_as_ignored(self):
        for other in (engine.VULKAN,):  # (the only other engine since the D3D12 engine went)
            core = Core(self.paths)
            core.store.set(VAR, other)
            core.store.set(engine.CHEATS, "1")
            self.assertIn(engine.CHEATS_ELSEWHERE, engine.warnings(core.compose(RUN)), other)
