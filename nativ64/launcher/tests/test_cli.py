"""The command-line options and the desktop entry, against temporary homes."""

import io
import os
import shlex
import subprocess
import sys
import unittest
from unittest.mock import patch

from helpers import TempHome, wait_for

from nativ64_launcher import cli, paths
from nativ64_launcher.core import Core

SCRIPT = paths.LAUNCHER_DIR / "nativ64-launcher"


class Cli(TempHome):
    def run_cli(self, *argv, core=None):
        out = io.StringIO()
        code = cli.main(list(argv), core=core or Core(self.paths), out=out)
        return code, out.getvalue()

    def test_version(self):
        self.with_xdg()
        r = subprocess.run([sys.executable, str(SCRIPT), "--version"], env=self.env,
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.strip(), "nativ64 launcher 1.3.0")

    def test_retired_engine_is_rejected_before_changing_settings(self):
        r = subprocess.run([sys.executable, str(SCRIPT), "--engine", "larp", "--card", "amd"],
                           env=self.env, capture_output=True, text=True)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("unrecognized arguments: --engine", r.stderr)
        self.assertFalse(self.paths.own_settings.exists())

    def test_print_env_by_the_script(self):
        self.with_xdg()
        # The script checks the selected binary even when it only prints the environment.
        binary = self.fake_larp_binary()
        Core(self.paths).store.set_many({}, extra=f"NATIV64_RUN={shlex.quote(str(binary))}")
        r = subprocess.run([sys.executable, str(SCRIPT), "--print-env"], env=self.env, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        lines = r.stdout.splitlines()
        self.assertIn("-u NATIV64_INPUT_SCRIPT", lines)
        self.assertIn("VICTORY_REFRESH_CHECK=1", lines)
        self.assertIn("LARP_CAPTURE=<run dir>/frames", lines)
        self.assertFalse(any(line.startswith("VICTORY_MENU_FILE=") for line in lines))
        self.assertFalse((self.root / "state").exists(), "--print-env wrote something")

    def test_print_env_resolves_inherited_upscaler_in_diagnostics(self):
        self.fake_larp_binary()
        core = Core(self.paths)
        core.store.apply_snapshot(core.presets.get("diagnostics"))
        with patch.dict(os.environ, {"LARP_UPSCALER": "2"}):
            code, out = self.run_cli("--print-env", core=core)
        self.assertEqual(code, 0, out)
        self.assertIn("VKD3D_CONFIG=fault,breadcrumbs,no_descriptor_heap", out.splitlines())

    def test_config_file_sets_the_game_folder(self):
        self.with_xdg()
        cfg = self.root / "config" / "nativ64-launcher"
        cfg.mkdir(parents=True)
        (cfg / "config.toml").write_text('game_dir = "/some/game"\ntree = "other"\n')
        p = paths.load(self.env)
        self.assertEqual(str(p.game), "/some/game")
        self.assertTrue(str(p.larp_binary).endswith("target/larp/release/nativ64-run"))
        self.assertEqual(str(paths.load(self.env, game="/x").game), "/x")
        self.assertEqual(paths.load({"HOME": str(self.home)}).game, paths.REPO_DIR.parent)

    def test_play_history_stop(self):
        core, name = self.core()
        core.store.set_many({}, extra="FAKE_MODE=hold")
        code, out = self.run_cli("--stop", core=core)
        self.assertEqual(code, 1)
        code, out = self.run_cli("--play", core=core)
        self.assertEqual(code, 0, out)
        d = out.strip()
        self.assertTrue(os.path.isdir(d))
        rec = core.runner.current()
        wait_for(lambda: core.runner.titles_of(rec))
        code, out = self.run_cli("--play", core=core)
        self.assertEqual(code, 1)
        self.assertIn("already up", out)
        wait_for(lambda: "draws/frame" in rec.log.read_text())
        code, out = self.run_cli("--history", core=core)
        self.assertIn(os.path.basename(d), out)
        self.assertIn(" up ", out)
        code, out = self.run_cli("--stop", core=core)
        self.assertEqual(code, 0, out)
        self.assertIn("SIGTERM sent", out)
        wait_for(lambda: not core.runner.running(rec))
        code, out = self.run_cli("--history", core=core)
        self.assertIn("143", out)
        self.assertIn("FAKE_MODE=hold", out)

    def test_install_desktop_entry_in_a_temporary_data_home(self):
        self.with_xdg()
        r = subprocess.run([sys.executable, str(SCRIPT), "--install-desktop-entry"], env=self.env,
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        target = self.root / "data" / "applications" / "nativ64-launcher.desktop"
        self.assertEqual(r.stdout.strip(), str(target))
        text = target.read_text()
        self.assertIn(f"Exec={SCRIPT.resolve()}", text)
        self.assertIn("Type=Application", text)
        self.assertIn("Name=nativ64 launcher", text)
        if subprocess.run(["which", "desktop-file-validate"], capture_output=True).returncode == 0:
            v = subprocess.run(["desktop-file-validate", str(target)], capture_output=True, text=True)
            self.assertEqual(v.returncode, 0, v.stdout + v.stderr)

    def test_exec_quoting(self):
        from nativ64_launcher.desktop import _exec_arg
        self.assertEqual(_exec_arg("/a b/c"), '"/a b/c"')
        self.assertEqual(_exec_arg("/plain/path"), "/plain/path")


if __name__ == "__main__":
    unittest.main()
