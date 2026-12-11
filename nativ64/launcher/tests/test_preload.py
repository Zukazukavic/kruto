"""vkd3d preloads must select one build even if the runner has DT_RPATH."""

import io
import shutil
import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

from helpers import TempHome
from nativ64_launcher import cli, history

LIBS = ("libvkd3d-proton-d3d12core.so", "libvkd3d-proton-d3d12.so")


class Preload(TempHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()
        self.launcher, _ = self.core()  # fake binary, game and process names
        self.paths.vkd3d_root = self.root / "My Drive" / "vkd3d"

    def print_env(self):
        out = io.StringIO()
        code = cli.main(["--print-env"], core=self.launcher, out=out)
        self.assertEqual(code, 0, out.getvalue())
        return next(v for v in out.getvalue().splitlines() if v.startswith("LD_PRELOAD=")).split("=", 1)[1]

    def test_preview_is_pure_and_print_env_publishes_or_repairs_the_link(self):
        first = None
        for root in ("My Drive", "My:Drive"):
            self.paths.vkd3d_root = self.root / root
            c = self.launcher.compose()
            self.assertEqual(c.errors, [])
            value = c.set["LD_PRELOAD"]
            objects = list(map(Path, value.split(" ")))
            self.assertEqual([p.name for p in objects], list(LIBS))
            link = objects[0].parent
            self.assertTrue(all(p.parent == link for p in objects))
            self.assertNotIn(":", str(link))
            self.assertTrue(link.is_relative_to(self.paths.state))
            self.assertFalse(link.is_symlink())
            self.assertEqual(self.print_env(), value)
            target = self.paths.vkd3d / "prefix-player/lib"
            self.assertEqual(link.readlink(), target)
            inode = link.lstat().st_ino
            self.assertEqual(self.print_env(), value)
            self.assertEqual(link.lstat().st_ino, inode)
            link.unlink()
            link.symlink_to(self.root / "obsolete")
            self.assertEqual(self.print_env(), value)
            self.assertEqual(link.readlink(), target)
            if first is None:
                first = link, target
            else:
                # Publishing for a second installation doesn't redirect the first.
                self.assertEqual(first[0].readlink(), first[1])

    def test_state_with_separator_errors_only_when_a_link_is_needed(self):
        for state in ("state space", "state:colon"):
            self.paths.state = self.root / state
            self.paths.vkd3d_root = self.root / "My Drive"
            out = io.StringIO()
            self.assertEqual(cli.main(["--print-env"], core=self.launcher, out=out), 1)
            self.assertIn(str(self.paths.state), out.getvalue())
            self.assertIn("XDG_STATE_HOME", out.getvalue())
            self.assertFalse(self.paths.state.exists())
            self.paths.vkd3d_root = self.root / "plain"
            lib = self.paths.vkd3d / "prefix-player/lib"
            self.assertEqual(self.print_env(), " ".join(str(lib / name) for name in LIBS))
            self.assertFalse(self.paths.state.exists())

    def test_extra_preload_still_wins_and_library_path_is_untouched(self):
        self.paths.state.mkdir(parents=True)
        self.paths.victory_settings.write_text("LD_LIBRARY_PATH=/ignored\n")
        self.launcher.store.set_many({}, extra="LD_PRELOAD=override.so")
        self.assertEqual(self.print_env(), "override.so")
        self.assertFalse((self.paths.state / "vkd3d-links").exists())
        c = self.launcher.compose()
        self.assertNotIn("LD_LIBRARY_PATH", c.set)
        self.assertEqual(c.environ({"LD_LIBRARY_PATH": "/caller lib"})["LD_LIBRARY_PATH"], "/caller lib")

    def test_play_prepare_and_pad_probe_publish_the_same_preload_they_pass(self):
        self.launcher.store.set("VKD3D_PREFIX", "prefix-diag2")
        value = self.launcher.compose().set["LD_PRELOAD"]
        link = Path(value.split(" ")[0]).parent
        target = self.paths.vkd3d / "prefix-diag2/lib"
        with patch("subprocess.Popen") as spawn:
            spawn.return_value.pid = 1 << 30
            run = self.launcher.play()
            self.assertEqual(spawn.call_args.kwargs["env"]["LD_PRELOAD"], value)
            self.assertEqual(link.readlink(), target)
            record = Path(run.dir) / "run.env"
            self.assertIn(f"LD_PRELOAD={value}", record.read_text().splitlines())
            self.assertIn(f"LD_PRELOAD={value}    [fixed]", history.parse_run_env(record))
            link.unlink()
            self.launcher.prepare()
            self.assertEqual(spawn.call_args.kwargs["env"]["LD_PRELOAD"], value)
            self.assertEqual(link.readlink(), target)
        link.unlink()
        with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 0, stdout="")) as probe:
            self.assertEqual(self.launcher.list_pads(), (0, ""))
            self.assertEqual(probe.call_args.kwargs["env"]["LD_PRELOAD"], value)
            self.assertEqual(link.readlink(), target)

    @unittest.skipUnless(shutil.which("cc"), "loader fixture needs a C compiler")
    def test_selected_libraries_win_over_dt_rpath_without_loading_two_copies(self):
        def cc(source, *args):
            subprocess.run(["cc", "-x", "c", "-", *args], input=source, text=True, check=True)

        for prefix in ("prefix-player", "prefix-diag2"):
            lib = self.paths.vkd3d / prefix / "lib"
            lib.mkdir(parents=True)
            for name in LIBS:
                source = ('#include <stdio.h>\n__attribute__((constructor)) '
                          f'static void loaded(void) {{ puts("{prefix}/{name}"); }}\n')
                cc(source, "-shared", "-fPIC", f"-Wl,-soname,{name}", "-o", lib / name)
        runner = self.root / "fixture"
        diag = self.paths.vkd3d / "prefix-diag2/lib"
        cc("int main(void) { return 64; }", "-Wl,--disable-new-dtags,-rpath," + str(diag),
           "-Wl,--no-as-needed", "-L" + str(diag), *("-l:" + name for name in LIBS), "-o", runner)
        for prefix in ("prefix-player", "prefix-diag2"):
            self.launcher.store.set("VKD3D_PREFIX", prefix)
            printed = self.print_env()
            env = self.launcher.compose().environ({})
            self.assertEqual(env["LD_PRELOAD"], printed)
            result = subprocess.run([runner], env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 64, result.stderr)
            self.assertEqual(result.stderr, "")
            self.assertCountEqual(result.stdout.splitlines(), [f"{prefix}/{name}" for name in LIBS])
