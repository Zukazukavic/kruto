"""The Engine setting: the larp base is the default (the old base's Direct3D 12 engine was
removed); Native Vulkan sets its variable, finds a binary with that engine, skips Prepare and
warns about the switches it ignores.

The binaries here are small shell scripts that print engine names; no real nativ64-run starts.
Every test that picks Native Vulkan points the launcher's checkout at a temporary folder.
"""

import contextlib
import io
import os
import time
import unittest
from pathlib import Path
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from helpers import TempHome, wait_for  # noqa: E402

from nativ64_launcher import cli, compose, engine, history  # noqa: E402
from nativ64_launcher.core import Core  # noqa: E402
from nativ64_launcher.prepare import PrepareSkipped  # noqa: E402
from nativ64_launcher.runs import RunError  # noqa: E402
from nativ64_launcher.settings import load_table, update_victory_file  # noqa: E402

RUN = "/RUN-DIR"
VAR = engine.VAR
# A binary: refuses to answer with the legacy preinit variable set (the probe must drop it).
HOSTS = '#!/bin/sh\n[ -n "$NATIV64_D3D12" ] && exit 9\n[ "$1" = --renderer-hosts ] || exit 8\nprintf "{hosts}"\n'
OLD = '#!/bin/sh\necho "usage: nativ64-run <title>" >&2\nexit 2\n'


class EngineHome(TempHome):
    def binary(self, path: Path, text: str) -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755)
        return path

    def places(self) -> dict[str, Path]:
        repo = self.paths.repo
        return {"config": self.root / "mine" / "nativ64-run",
                "play": repo / "target" / "victory-opt" / "release" / "nativ64-run",
                "own vk": repo / "target" / "vk" / "release" / "nativ64-run",
                "direct": repo.parent / "vk" / "nativ64" / "target" / "vk" / "release" / "nativ64-run"}


class DefaultEngine(EngineHome):
    """The larp base is the default; the old base's Direct3D 12 engine ("" until 2026-12-06) is gone."""

    def test_the_setting_is_first_on_the_page_and_not_an_experiment(self):
        t = load_table()
        self.assertEqual(t.groups[0], ("engine", "Engine"))
        s = t.switches[0]
        self.assertEqual((s.id, s.group, s.default, s.experiment), (VAR, "engine", "larp", False))
        self.assertEqual([c.label for c in s.choices],
                         ["Direct3D 12 over vkd3d-proton, larp base (experimental)", "Native Vulkan (experimental)"])
        self.assertIs(s.choice_for(""), s.choices[0], "a saved Direct3D 12 choice reads as larp")
        self.assertTrue(s.is_default(""))
        self.assertIn("has not yet shown a frame", s.description)
        self.assertIn("Direct3D 12 engine was removed", s.description)

    def test_a_saved_direct3d_12_choice_runs_the_larp_base_with_a_note(self):
        self.fake_repo()
        core = Core(self.paths)
        self.paths.own_settings.parent.mkdir(parents=True, exist_ok=True)
        self.paths.own_settings.write_text('{"values": {"NATIV64_VICTORY_HOST": ""}, "extra": ""}\n')
        self.assertEqual(core.store.values()[VAR], "")
        c = core.compose(RUN)
        self.assertEqual(c.errors, [])
        self.assertEqual((c.set[VAR], c.set["NATIV64_D3D12"]), ("larp", "larp"))
        self.assertEqual(c.set["NATIV64_RUN"], str(self.paths.larp_binary))
        self.assertIn("Graphics engine: the Direct3D 12 engine of the old base was removed on 2026-12-06; "
                      "Direct3D 12 over vkd3d-proton, larp base (experimental) is used", c.notes)
        self.assertTrue(engine.larp(c))
        # A preset saved with it: loading it stores the default (no entry).
        core.store.apply_snapshot({"values": {VAR: ""}, "extra": ""})
        self.assertNotIn(VAR, core.store.own().values)
        self.assertEqual(core.compose(RUN).set[VAR], "larp")

    def test_an_unknown_saved_value_is_the_default_with_a_note(self):
        core = Core(self.paths)
        self.paths.own_settings.parent.mkdir(parents=True, exist_ok=True)
        self.paths.own_settings.write_text('{"values": {"NATIV64_VICTORY_HOST": "d3d12"}, "extra": ""}\n')
        c = core.compose(RUN)
        self.assertEqual((c.errors, c.set[VAR]), ([], "larp"))
        self.assertIn("Graphics engine: 'd3d12' is not an engine the launcher has; "
                      "Direct3D 12 over vkd3d-proton, larp base (experimental) is used", c.notes)

    def test_an_engine_from_the_extra_line_the_launcher_does_not_run_stops_the_run(self):
        core, _ = self.core()
        for extra, value in (("NATIV64_VICTORY_HOST=d3d12", "d3d12"), ("-u NATIV64_VICTORY_HOST", "")):
            core.store.set_many({}, extra=extra)
            c = core.compose(RUN)
            self.assertEqual(c.errors, [f"{VAR}={value}: not an engine the launcher runs (larp or vulkan; "
                                        "the Direct3D 12 engine of the old base was removed on 2026-12-06)"], extra)
            with self.assertRaisesRegex(RunError, "not an engine the launcher runs"):
                core.play()
            code, text = core.check()
            self.assertEqual(code, -1)
            self.assertIn("not an engine the launcher runs", text)
        self.assertEqual(list(self.paths.state.glob("victory-world-*")), [])

    def test_the_default_run_probes_nothing(self):
        core, _ = self.core()
        with patch("nativ64_launcher.engine.subprocess.run") as run:
            c = core.run_compose()(RUN)
            run.assert_not_called()
        self.assertEqual(c.header[0], f"engine: {engine.LARP_LABEL}")
        self.assertEqual(c.set["NATIV64_RUN"], str(self.paths.larp_binary))


class NativeVulkan(EngineHome):
    def test_it_sets_the_variable_and_is_part_of_presets_and_differences(self):
        core = Core(self.paths)
        base = core.compose(RUN)
        core.store.set(VAR, "vulkan")
        c = core.compose(RUN)
        # The old base's fixed variables, where the larp base has its own.
        old = {VAR: "vulkan", "NATIV64_RUN": str(self.paths.host_binary), "NATIV64_D3D12": "victory",
               "__GL_SHADER_DISK_CACHE_PATH": str(self.paths.cache("victory") / "nvidia-glcache")}
        self.assertEqual(c.set, {**base.set, **old})
        self.assertEqual(c.unset, [k for k in base.unset if k != "VICTORY_XG_CONSOLE_DEFAULTS"])
        self.assertEqual(c.errors, [])
        self.assertIn(f"{VAR}=vulkan    [launcher]", core.differences(c))
        self.assertIn('"NATIV64_VICTORY_HOST": "vulkan"', self.paths.own_settings.read_text())
        core.presets.save("vk", core.store.snapshot())
        core.store.defaults()
        self.assertEqual(core.compose(RUN).set[VAR], "larp")
        core.store.apply_snapshot(core.presets.get("vk"))
        self.assertEqual(core.compose(RUN).set[VAR], "vulkan")

    def test_ray_tracing_and_the_other_ignored_switches_are_warned_about(self):
        core = Core(self.paths)
        core.store.set(VAR, "vulkan")
        # (no longer on the Settings page: an older settings file still holds them)
        update_victory_file(self.paths.victory_settings, {"VICTORY_NATIVE_RT": "1", "VICTORY_PORT_DESCRIPTORS": "1"})
        notes = core.compose(RUN).notes
        self.assertIn("Native Vulkan: hardware ray tracing is ignored by this engine (VICTORY_NATIVE_RT=1)", notes)
        self.assertIn("Native Vulkan: the descriptor store patch is refused by this engine "
                      "(VICTORY_PORT_DESCRIPTORS=1)", notes)
        self.assertEqual(len(notes), 2)
        update_victory_file(self.paths.victory_settings, {"VICTORY_NATIVE_RT": None})
        self.assertEqual(len(core.compose(RUN).notes), 1)

    def test_prepare_is_skipped_with_a_line(self):
        core = Core(self.paths)
        core.store.set(VAR, "vulkan")
        with self.assertRaises(PrepareSkipped) as e:
            core.prepare()
        self.assertEqual(str(e.exception), engine.PREPARE_SKIPPED)
        out = io.StringIO()
        self.assertEqual(cli.main(["--prepare"], core=core, out=out, err=io.StringIO()), 0)
        self.assertEqual(out.getvalue(), engine.PREPARE_SKIPPED + "\n")
        self.assertFalse(core.preparer.log.exists())
        self.assertFalse(core.preparer.current_file.exists())


class Resolution(EngineHome):
    def setUp(self):
        super().setUp()
        self.fake_repo()
        self.core = Core(self.paths)
        self.core.store.set(VAR, "vulkan")
        self.at = self.places()

    def resolve(self):
        return engine.resolve(self.paths, self.core.compose(RUN), base_env=self.env)

    def test_the_first_place_with_the_vulkan_engine_wins_in_order(self):
        self.paths.vulkan_run = self.at["config"]
        for p in self.at.values():
            self.binary(p, HOSTS.format(hosts="d3d12\\nvulkan\\n"))
        self.assertEqual(self.resolve()[0], self.at["config"])
        self.assertIn("vulkan_run in", self.resolve()[1])
        self.binary(self.at["config"], HOSTS.format(hosts="d3d12\\n"))
        self.assertEqual(self.resolve(), (self.at["play"], "tree victory-opt of the launcher's checkout"))
        self.binary(self.at["play"], OLD)
        self.assertEqual(self.resolve()[0], self.at["own vk"])
        self.at["own vk"].unlink()
        self.assertEqual(self.resolve(), (self.at["direct"], "the direct Vulkan checkout"))

    def test_the_config_file_names_a_binary(self):
        self.with_xdg()
        cfg = self.root / "config" / "nativ64-launcher"
        cfg.mkdir(parents=True)
        (cfg / "config.toml").write_text(f'vulkan_run = "{self.root}/vk/nativ64-run"\n')
        from nativ64_launcher import paths
        self.assertEqual(paths.load(self.env).vulkan_run, self.root / "vk" / "nativ64-run")
        self.assertIsNone(paths.load({"HOME": str(self.home)}).vulkan_run)

    def test_none_found_names_every_place_and_how_to_build_one(self):
        self.paths.vulkan_run = self.at["config"]
        self.binary(self.at["config"], HOSTS.format(hosts="d3d12\\n"))
        self.binary(self.at["play"], OLD)
        self.binary(self.at["own vk"], "#!/bin/sh\n")
        self.at["own vk"].chmod(0o644)
        with self.assertRaises(engine.EngineError) as e:
            self.resolve()
        text = str(e.exception)
        cfg = self.paths.config_file
        self.assertEqual(text.splitlines(), [
            "Native Vulkan needs a nativ64-run built with direct-vulkan, and none was found. Tried:",
            f"  {self.at['config']} (vulkan_run in {cfg}): --renderer-hosts lists d3d12, not vulkan",
            f"  {self.at['play']} (tree victory-opt of the launcher's checkout): --renderer-hosts exited 2 (a build without the flag)",
            f"  {self.at['own vk']} (target/vk of the launcher's checkout): not executable",
            f"  {self.at['direct']} (the direct Vulkan checkout): not there",
            f"Build one in {self.paths.repo.parent / 'vk' / 'nativ64'} with",
            f"  {engine.BUILD}",
            f'or name one as vulkan_run in {cfg}. See docs/launcher.md, "Graphics engine".',
        ])

    def test_a_binary_that_does_not_answer_is_passed_over(self):
        self.binary(self.at["play"], "#!/bin/sh\nexec sleep 5\n")
        self.binary(self.at["direct"], HOSTS.format(hosts="vulkan\\n"))
        with patch.object(engine, "PROBE_SECONDS", 0.3):
            started = time.monotonic()
            self.assertEqual(self.resolve()[0], self.at["direct"])
            self.assertLess(time.monotonic() - started, 4)

    def test_a_binary_in_the_extra_line_is_the_only_place(self):
        own = self.binary(self.root / "own-run", HOSTS.format(hosts="d3d12\\n"))
        self.binary(self.at["direct"], HOSTS.format(hosts="vulkan\\n"))
        self.core.store.set_many({}, extra=f"NATIV64_RUN={own}")
        with self.assertRaisesRegex(engine.EngineError, "NATIV64_RUN in the extra line"):
            self.resolve()
        self.binary(own, HOSTS.format(hosts="vulkan\\n"))
        self.assertEqual(self.resolve()[0], own)


class Runs(EngineHome):
    def test_a_vulkan_run_uses_the_found_binary_and_says_so(self):
        core, _ = self.core()
        self.fake_repo()
        vk = self.binary(self.places()["direct"], HOSTS.format(hosts="d3d12\nvulkan\n"))
        core.store.set(VAR, "vulkan")
        update_victory_file(self.paths.victory_settings, {"VICTORY_NATIVE_RT": "1"})
        err = io.StringIO()
        code = cli.main(["--play"], core=core, out=io.StringIO(), err=err)
        self.assertEqual(code, 0, err.getvalue())
        self.assertIn("warning: Native Vulkan: hardware ray tracing is ignored by this engine", err.getvalue())
        self.assertEqual(core.store.file_lines()["VICTORY_NATIVE_RT"], "1")  # the user's setting stays
        rec = core.runner.current()
        wait_for(lambda: not core.runner.running(rec), timeout=15)
        env = (Path(rec.dir) / "run.env").read_text().splitlines()
        self.assertIn("# engine: Native Vulkan (experimental)", env)
        self.assertIn(f"# engine binary: {vk} (the direct Vulkan checkout)", env)
        self.assertIn("# warning: Native Vulkan: hardware ray tracing is ignored by this engine "
                      "(VICTORY_NATIVE_RT=1)", env)
        self.assertIn(f"NATIV64_RUN={vk}", env)
        self.assertIn(f"{VAR}=vulkan", env)
        differs = history.parse_run_env(Path(rec.dir) / "run.env")
        self.assertIn(f"{VAR}=vulkan    [launcher]", differs)
        self.assertIn(f"NATIV64_RUN={vk}    [engine]", differs)

    def test_a_default_run_is_the_larp_bases(self):
        core, _ = self.core()
        self.assertEqual(cli.main(["--play"], core=core, out=io.StringIO(), err=io.StringIO()), 0)
        rec = core.runner.current()
        wait_for(lambda: not core.runner.running(rec), timeout=15)
        text = (Path(rec.dir) / "run.env").read_text()
        self.assertIn(f"# engine: {engine.LARP_LABEL}\n", text)
        self.assertIn(f"NATIV64_RUN={self.paths.larp_binary}\n", text)

    def test_no_binary_no_run(self):
        core, _ = self.core()
        self.fake_repo()
        core.store.set(VAR, "vulkan")
        with self.assertRaisesRegex(RunError, "none was found"):
            core.play()
        self.assertEqual(list(self.paths.state.glob("victory-world-*")), [])
        out = io.StringIO()
        self.assertEqual(cli.main(["--play"], core=core, out=out, err=io.StringIO()), 1)
        self.assertIn("not started: Native Vulkan needs", out.getvalue())


class Cli(EngineHome):
    def test_engine_option_stores_the_choice(self):
        core = Core(self.paths)
        err = io.StringIO()
        self.assertEqual(cli.main(["--engine", "vulkan"], core=core, out=io.StringIO(), err=err), 0)
        self.assertEqual(err.getvalue(), "engine: Native Vulkan (experimental)\n")
        self.assertEqual(core.store.values()[VAR], "vulkan")
        self.assertEqual(cli.main(["--engine", "larp"], core=core, out=io.StringIO(), err=io.StringIO()), 0)
        self.assertNotIn(VAR, core.store.own().values)
        with contextlib.redirect_stderr(io.StringIO()) as said, self.assertRaises(SystemExit):
            cli.main(["--engine", "d3d12"], core=core, out=io.StringIO(), err=io.StringIO())
        self.assertIn("invalid choice: 'd3d12'", said.getvalue())

    def test_print_env_shows_the_binary_or_why_there_is_none(self):
        core = Core(self.paths)
        self.fake_repo()
        out = io.StringIO()
        self.assertEqual(cli.main(["--engine", "vulkan", "--print-env"], core=core, out=out, err=io.StringIO()), 1)
        self.assertIn("# Native Vulkan needs a nativ64-run built with direct-vulkan", out.getvalue())
        vk = self.binary(self.places()["own vk"], HOSTS.format(hosts="vulkan\n"))
        out = io.StringIO()
        self.assertEqual(cli.main(["--print-env"], core=core, out=out, err=io.StringIO()), 0)
        lines = out.getvalue().splitlines()
        self.assertIn(f"NATIV64_RUN={vk}", lines)
        self.assertIn(f"{VAR}=vulkan", lines)
        self.assertIn(f"# engine binary: {vk} (target/vk of the launcher's checkout)", lines)


class Window(EngineHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()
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

    def test_the_engine_box_is_first_and_vulkan_skips_prepare_and_warns(self):
        from PySide6 import QtWidgets
        boxes = self.w.settings.findChildren(QtWidgets.QGroupBox)
        self.assertEqual(boxes[0].title(), "Engine")
        combo = self.w.settings.combos[VAR]
        self.assertIs(combo.parent(), boxes[0])
        self.assertEqual(combo.currentText(), "Direct3D 12 over vkd3d-proton, larp base (experimental) (default)")
        self.assertTrue(self.w.prepare_page.start_btn.isEnabled())
        update_victory_file(self.paths.victory_settings, {"VICTORY_NATIVE_RT": "1"})
        self.w.settings.refresh()
        combo.setCurrentIndex(combo.findData("vulkan"))
        self.assertEqual(self.c.store.values()[VAR], "vulkan")
        self.assertIn("note: Native Vulkan: hardware ray tracing is ignored", self.w.settings.diff.toPlainText())
        self.w.tick()
        self.assertFalse(self.w.prepare_page.start_btn.isEnabled())
        self.assertEqual(self.w.prepare_page.why.text(), engine.PREPARE_SKIPPED)
        hint = self.w.run_page.hint.text()
        self.assertIn("Native Vulkan engine (experimental)", hint)
        self.assertIn("hardware ray tracing is ignored", hint)
        self.w.prepare()  # (the button is off; a call anyway shows the line, no dialog)
        self.assertEqual(self.w.prepare_page.status.text(), engine.PREPARE_SKIPPED)
        combo.setCurrentIndex(combo.findData("larp"))
        self.w.tick()
        self.assertTrue(self.w.prepare_page.start_btn.isEnabled())
        self.assertEqual(self.w.prepare_page.why.text(), "")
        self.assertNotIn("Native Vulkan", self.w.run_page.hint.text())


if __name__ == "__main__":
    unittest.main()
