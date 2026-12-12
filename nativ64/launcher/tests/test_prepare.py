"""Prepare: the line forms, the stamp, the CLI and the window, with a fake prepare program.

The fake prints the lines `nativ64-run --prepare` documents and does no work; nothing here
starts the real program or the title.
"""

import fcntl
import io
import os
import sys
import time
import unittest
from pathlib import Path
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from helpers import close_window, TempHome, fake_name, wait_for  # noqa: E402

from nativ64_launcher import cli, procs  # noqa: E402
from nativ64_launcher import prepare as prep  # noqa: E402
from nativ64_launcher.core import Core  # noqa: E402
from nativ64_launcher.prepare import Preparer  # noqa: E402
from nativ64_launcher.runs import RunError  # noqa: E402

# FAKE_PREPARE: done (default) | hold (progress until SIGTERM) | fail
FAKE_PREPARE = r'''#!{python}
import os, signal, sys, time
mode = os.environ.get("FAKE_PREPARE", "done")
args = sys.argv[1:]
assert args == ["--prepare"], args
pipelines = "none"
stop = []
signal.signal(signal.SIGTERM, lambda *_: stop.append(1))
def say(t):
    print("prepare: " + t, flush=True)
say(f"begin shaders=40 pipelines={{pipelines}} jobs=2")
say("host Fake GPU key=00112233aabbccdd")
say("step shaders total=40")
print("err: a library line on standard error", file=sys.stderr, flush=True)
print("1f:info:vkd3d_instance_init: a library's info line", file=sys.stderr, flush=True)
n = 0
while n < 40:
    n += 10
    say(f"shaders {{n}}/40 translated={{n - 1}} there=0 failed=1")
    time.sleep(0.02)
say("failed shader 6b82bc7d22016cb5 LDS over the host's 8192")
if mode == "fail":
    say("end failed seconds=1 shaders_translated=39 shaders_there=0 shaders_failed=1 pipelines_made=0 pipelines_there=0 pipelines_failed=0 why=no host device")
    sys.exit(3)
say("step pipelines total=20 there=0 failed-before=0 todo=20 fingerprint=ffee")
done = 0
while True:
    if stop:
        say("stopping asked to stop")
        say(f"end stopped seconds=2 shaders_translated=39 shaders_there=0 shaders_failed=1 pipelines_made={{done}} pipelines_there=0 pipelines_failed=0 why=asked to stop")
        sys.exit(4)
    if done < 20:
        done += 5
        say(f"pipelines {{done}}/20 made={{done}} failed=0")
    elif mode != "hold":
        break
    time.sleep(0.05)
stamp = os.environ.get("FAKE_STAMP")
if stamp:
    b = os.environ["FAKE_BINARY"]
    st = os.stat(b)
    os.makedirs(os.path.dirname(stamp), exist_ok=True)
    with open(stamp, "w") as f:
        f.write(f"binary={{b}}\nbinary_size={{st.st_size}}\nbinary_mtime={{int(st.st_mtime)}}\nkey=00112233aabbccdd\n"
                f"pipelines={{pipelines}}\nshaders_translated=39\nshaders_there=0\nshaders_failed=1\n"
                f"pipelines_made=20\npipelines_there=0\npipelines_failed=0\nseconds=2\nfinished={{int(time.time())}}\n")
say("end done seconds=2 shaders_translated=39 shaders_there=0 shaders_failed=1 pipelines_made=20 pipelines_there=0 pipelines_failed=0")
'''


class PrepareHome(TempHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()
        self.c, self.name = self.core()
        # A repository of its own, so that the default engine's (larp's) binary is a file of
        # the test's.
        repo = self.root / "repo"
        self.paths.repo = repo
        self.binary = self.paths.larp_binary
        self.binary.parent.mkdir(parents=True)
        self.binary.write_bytes(b"#!/bin/sh\n# a play binary\nexit 0\n")
        self.binary.chmod(0o755)
        pname = "fkp-" + fake_name()[6:]
        script = self.root / pname
        script.write_text(FAKE_PREPARE.format(python=sys.executable), encoding="utf-8")
        script.chmod(0o755)
        self.preparer = Preparer(self.paths, command=[str(script)], process_name=pname)
        self.c = Core(self.paths, runner=self.c.runner, preparer=self.preparer)
        self.mode("done")

    def mode(self, mode: str) -> None:
        self.c.store.set_many({}, extra=f"FAKE_PREPARE={mode} FAKE_STAMP={self.preparer.stamp} "
                                         f"FAKE_BINARY={self.binary}")

    def tearDown(self):
        self.preparer.stop(kill=True)
        wait_for(lambda: not self.preparer.running())
        for p in self.preparer._children:
            if p.poll() is None:
                p.kill()
            p.wait()
        super().tearDown()

    def run_cli(self, *argv):
        out = io.StringIO()
        code = cli.main(list(argv), core=self.c, out=out)
        return code, out.getvalue()


class Lines(unittest.TestCase):
    def test_progress_and_end_lines_are_read(self):
        p = prep.Progress()
        p.feed("prepare: begin shaders=19110 pipelines=used jobs=16")
        self.assertEqual(p.status(), "Starting…")
        p.feed("prepare: step shaders total=19110")
        self.assertEqual((p.step, p.total, p.done), ("shaders", 19110, 0))
        p.feed("prepare: shaders 1200/19110 translated=1100 there=97 failed=3")
        self.assertEqual(p.status(), "Shaders: 1200 of 19110 (1100 translated, 97 already there, 0 skipped (expected), 3 failed)")
        self.assertAlmostEqual(p.fraction(), 1200 / 19110)
        p.feed("prepare: failed shader 6b82bc7d22016cb5 LDS")
        p.feed("prepare: step pipelines total=2553 there=3 failed-before=0 todo=2550 fingerprint=ab")
        self.assertEqual((p.step, p.total), ("pipelines", 2550))
        p.feed("prepare: pipelines 300/2550 made=299 failed=1")
        self.assertEqual(p.status(), "Pipelines: 300 of 2550 (299 made, 1 failed)")
        p.feed("prepare: end stopped seconds=12 shaders_translated=1 shaders_there=2 shaders_failed=3 "
               "pipelines_made=4 pipelines_there=5 pipelines_failed=6 why=a play run started")
        p.feed("exit 4")
        self.assertEqual((p.end, p.exit, p.failures), ("stopped", 4, 1))
        self.assertEqual(p.status(), "Prepare stopped in 12 s. Shaders: 1 translated, 2 already there, 0 skipped (expected), 3 failed. "
                                     "Pipelines: 4 made, 5 already there, 6 failed. (a play run started)")
        r = prep.Progress()
        r.feed("prepare: refused a play run is up (pid 7): prepare once it has ended")
        self.assertEqual(r.status(), "Not started: a play run is up (pid 7): prepare once it has ended")

    def test_expected_skips_are_separate_from_failures(self):
        p = prep.Progress()
        p.feed("prepare: skipped shader 123 malformed shader: no DXIL part "
               "(expected: PC shader in a package DLL the title does not load)")
        self.assertEqual(p.failures, 0)
        p.feed("prepare: shaders 26599/26599 translated=25753 there=0 failed=0 skipped=232 duplicates=614 unreadable=0")
        self.assertIn("232 skipped (expected), 0 failed", p.status())
        p.feed("prepare: end done seconds=72 shaders_skipped=232 shaders_failed=1")
        self.assertIn("232 skipped (expected), 1 failed", p.status())

    def test_prepares_are_never_titles(self):
        run = ["/x/release/nativ64-run", "--timeout", "0", "--data", "/g", "/g/t.exe"]
        self.assertFalse(procs.is_prepare_any(run))
        self.assertTrue(procs.is_prepare(["/x/nativ64-run", "--prepare", "--pipelines", "used"]))
        self.assertTrue(procs.is_prepare_any(["/x/nativ64-run", "--prepare-child", "shaders"]))
        self.assertFalse(procs.is_prepare(["/x/nativ64-run", "--prepare-child", "shaders"]))
        self.assertEqual(procs.args_of(["/usr/bin/python3.14", "/t/fkp", "--prepare"]), ["/t/fkp", "--prepare"])


class Stamp(TempHome):
    def test_shader_readiness_distinguishes_why_prepare_is_needed(self):
        binary = self.root / "runner"
        self.assertEqual(prep.shader_state(binary, {}), "missing-binary")
        binary.touch()
        self.assertEqual(prep.shader_state(binary, {}), "never")
        stamp = dict(binary=str(binary), binary_size="0", binary_mtime=str(int(binary.stat().st_mtime)))
        self.assertEqual(prep.shader_state(binary, stamp), "ready")
        self.assertEqual(prep.shader_state(binary, dict(stamp, binary_size="1")), "earlier-build")
        self.assertEqual(prep.shader_state(binary, dict(stamp, host="AMD"), "NVIDIA"), "other-card")
        self.assertEqual(prep.shader_state(binary, stamp, "NVIDIA", "AMD"), "other-card")

    def test_an_appimage_runner_is_the_same_in_every_mount(self):
        """The AppImage mounts at a new /tmp/.mount_* folder each start; a stamp of the same
        runner in an earlier mount still counts, a runner elsewhere does not."""
        same = prep.same_binary
        now = Path("/tmp/.mount_nativ6Ab12Cd/app/nativ64/target/larp/release/nativ64-run")
        before = "/tmp/.mount_nativ6Zz99Yy/app/nativ64/target/larp/release/nativ64-run"
        self.assertTrue(same(str(now), now, ""))
        self.assertTrue(same(before, now, "/tmp/.mount_nativ6Ab12Cd"))
        self.assertFalse(same(before, now, ""), "not in an AppImage: the path must match")
        self.assertFalse(same("/opt/release/app/nativ64/target/larp/release/nativ64-run", now,
                              "/tmp/.mount_nativ6Ab12Cd"), "the same tail outside a mount")
        self.assertFalse(same(before.replace("/larp/", "/larp-diag/"), now, "/tmp/.mount_nativ6Ab12Cd"))
        self.assertFalse(same(None, now, "/tmp/.mount_nativ6Ab12Cd"))
        self.assertFalse(same(before, Path("/elsewhere/nativ64-run"), "/tmp/.mount_nativ6Ab12Cd"))

    def test_the_hint_follows_the_binary(self):
        b = self.root / "nativ64-run"
        self.assertFalse(prep.unprepared(b, {}), "no binary: nothing to prepare")
        b.write_bytes(b"one")
        self.assertTrue(prep.unprepared(b, {}))
        st = b.stat()
        stamp = {"binary": str(b), "binary_size": str(st.st_size), "binary_mtime": str(int(st.st_mtime))}
        self.assertFalse(prep.unprepared(b, stamp))
        os.utime(b, (st.st_atime, st.st_mtime + 60))
        self.assertTrue(prep.unprepared(b, stamp), "rebuilt after the prepare")
        self.assertTrue(prep.unprepared(b, {**stamp, "binary": "/elsewhere/nativ64-run"}))
        path = self.root / "prepare-stamp.txt"
        path.write_text("# a comment\nbinary=/b\nkey=00ff\n")
        self.assertEqual(prep.read_stamp(path), {"binary": "/b", "key": "00ff"})
        self.assertEqual(prep.read_stamp(self.root / "none.txt"), {})


class Cli(PrepareHome):
    def test_prepare_shows_its_progress_and_returns_its_code(self):
        code, out = self.run_cli("--prepare")
        self.assertEqual(code, 0, out)
        self.assertIn("prepare: begin shaders=40 pipelines=none jobs=2", out)
        self.assertIn("prepare: shaders 40/40 translated=39 there=0 failed=1", out)
        self.assertIn("prepare: end done", out)
        self.assertIn("err: a library line", out)
        self.assertFalse(self.preparer.unprepared(), "the stamp names this binary")
        self.mode("fail")
        code, out = self.run_cli("--prepare")
        self.assertEqual(code, 3, out)
        self.assertIn("why=no host device", out)

    def test_stop_stops_a_prepare_and_play_waits_for_it(self):
        self.mode("hold")
        self.c.prepare()
        self.assertTrue(wait_for(lambda: self.preparer.procs()))
        self.assertTrue(wait_for(lambda: "pipelines 20/20" in self.preparer.log.read_text()))
        self.assertEqual(self.c.runner.title_up(), [], "a prepare is not a title")
        code, out = self.run_cli("--play")
        self.assertEqual(code, 1)
        self.assertIn("a prepare is running", out)
        with self.assertRaises(RunError):
            self.c.play()
        with self.assertRaises(prep.PrepareError):
            self.c.prepare()
        code, out = self.run_cli("--stop")
        self.assertEqual(code, 0, out)
        self.assertIn("SIGTERM sent to the prepare", out)
        self.assertTrue(wait_for(lambda: self.preparer.progress().exit == 4))
        self.assertEqual(self.preparer.progress().end, "stopped")
        self.assertTrue(wait_for(lambda: not self.preparer.running()))

    def test_a_prepare_started_elsewhere_holds_play_and_is_not_signalled(self):
        import subprocess
        env = dict(os.environ, FAKE_PREPARE="hold")
        other = subprocess.Popen([*self.preparer.command, "--prepare"], env=env, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL)
        try:
            self.assertTrue(wait_for(lambda: self.preparer.procs()))
            self.assertTrue(self.preparer.running())
            self.assertFalse(self.preparer.ours())
            code, out = self.run_cli("--stop")
            self.assertEqual(code, 1)
            self.assertIn("not started by the launcher", out)
            self.assertIsNone(other.poll(), "not signalled")
            with self.assertRaises(RunError):
                self.c.play()
        finally:
            other.kill()
            other.wait()

    def test_no_prepare_while_a_run_is_up(self):
        self.c.store.set_many({}, extra="FAKE_MODE=hold")
        rec = self.c.play()
        self.assertTrue(wait_for(lambda: self.c.runner.titles_of(rec)))
        code, out = self.run_cli("--prepare")
        self.assertEqual(code, 1)
        self.assertIn("a run is up", out)
        self.c.runner.stop(rec, kill=True)
        wait_for(lambda: not self.c.runner.running(rec))


class Rebuild(PrepareHome):
    def test_confirmed_cache_only_then_prepare_for_selected_card(self):
        c, cache = self.c, self.preparer.cache
        c.store.set("card", "amd")
        entries = ["shaders/aa/bin", "pipelines/library", "mesa-cache/a", "nvidia-glcache/b",
                   "prepare-files.txt", "prepare-failed.txt", "prepare-stamp.txt", "prepare-card.txt",
                   "vkd3d/vkd3d-proton.nativ64-run.cache", "vkd3d/vkd3d-proton.nativ64-run.cache.write"]
        for path in [*entries, "unrelated", "vkd3d/other", "prepare.lock"]:
            (cache / path).parent.mkdir(parents=True, exist_ok=True)
            (cache / path).write_text("original")
        (cache / "shaders" / "link").symlink_to(cache / "unrelated")
        lock_inode = self.preparer.lock.stat().st_ino
        plan = c.cache_inventory()
        self.assertGreater(plan.size, 0)
        self.assertIn("shaders", dict(plan.entries))
        self.assertNotIn("unrelated", dict(plan.entries))
        # The fixture records a new stamp only when asked.
        c.store.set_many({}, extra="FAKE_PREPARE=done")
        rec = c.prepare(clear=plan)
        self.preparer.finish()
        self.assertIn("end done", self.preparer.log.read_text())
        self.assertEqual(rec.card, self.paths.card_name("amd"))
        for name in entries:
            self.assertFalse((cache / name).exists(), name)
        for name in ("unrelated", "vkd3d/other", "prepare.lock"):
            self.assertEqual((cache / name).read_text(), "original")
        self.assertEqual(self.preparer.lock.stat().st_ino, lock_inode)

    def test_refuses_game_prepare_and_locked_cache_after_preview(self):
        cache = self.preparer.cache
        cache.mkdir(parents=True)
        marker = self.preparer.stamp
        marker.write_text("keep")
        plan = self.c.cache_inventory()
        for target, method in ((self.c, "run_up"), (self.preparer, "running")):
            with patch.object(target, method, return_value=True), self.assertRaisesRegex(prep.PrepareError, "finish"):
                self.c.prepare(clear=plan)
        with self.preparer.lock.open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            with self.assertRaisesRegex(prep.PrepareError, "prepare.lock"):
                self.c.prepare(clear=plan)
        self.assertEqual(marker.read_text(), "keep")
        self.assertFalse(self.preparer.log.exists())

    def test_custom_vkd3d_directory_and_other_program_caches_stay_put(self):
        cache = self.preparer.cache
        custom = self.root / "shared"
        custom.mkdir()
        (cache / "vkd3d").mkdir(parents=True)
        survivors = [custom / "vkd3d-proton.nativ64-run.cache", cache / "vkd3d/vkd3d-proton.other.cache",
                     cache / "vkd3d/vkd3d-proton.nativ64-run.cache"]
        for path in survivors:
            path.write_text("keep")
        self.c.store.set_many({}, extra=f"VKD3D_SHADER_CACHE_PATH={custom}")
        self.c.prepare(clear=self.c.cache_inventory())
        self.preparer.finish()
        for path in survivors:
            self.assertEqual(path.read_text(), "keep")

    def test_launcher_cannot_start_play_while_rebuild_owns_start_lock(self):
        from nativ64_launcher.shader_cache import launch_lock
        with launch_lock(self.paths.state):
            with self.assertRaisesRegex(RunError, "rebuilding shaders"):
                self.c.play()
            with self.assertRaisesRegex(prep.PrepareError, "rebuilding shaders"):
                self.c.prepare()

    def test_refuses_link_and_save_overlap_and_new_entries_after_preview(self):
        cache = self.preparer.cache
        cache.mkdir(parents=True)
        shaders = cache / "shaders"
        shaders.symlink_to(self.root, target_is_directory=True)
        with self.assertRaisesRegex(prep.PrepareError, "file type"):
            self.c.cache_inventory()
        shaders.unlink()
        shaders.mkdir()
        plan = self.c.cache_inventory()
        self.preparer.stamp.touch()
        with self.assertRaisesRegex(prep.PrepareError, "changed"):
            self.c.prepare(clear=plan)
        self.c.store.set_many({}, extra=f"XDG_DATA_HOME={shaders}")
        with self.assertRaisesRegex(prep.PrepareError, "protected folder"):
            self.c.cache_inventory()
        self.assertTrue(shaders.is_dir())


class Window(PrepareHome):
    def setUp(self):
        super().setUp()
        from PySide6 import QtWidgets

        from nativ64_launcher import gui
        self.app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
        self.fake_game(installed=True)
        self.w = gui.MainWindow(self.c)

    def tearDown(self):
        rec = self.c.runner.current()
        if rec and self.c.runner.running(rec):
            self.c.runner.stop(rec, kill=True)
            wait_for(lambda: not self.c.runner.running(rec))
        close_window(self.w)
        super().tearDown()

    def pump(self, pred=lambda: False, timeout=10.0):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self.app.processEvents()
            if pred():
                return True
            time.sleep(0.02)
        self.app.processEvents()
        return pred()

    def ticked(self, pred):
        return self.pump(lambda: (self.w.tick() or True) and pred())

    def test_last_prepare_without_stamp(self):
        self.assertFalse(self.preparer.stamp.exists())
        self.assertEqual(self.w.prepare_page.last.text(), "never")

    def test_shader_details_warn_only_for_failures(self):
        page, play = self.w.prepare_page, self.w.run_page
        self.preparer.cache.mkdir(parents=True, exist_ok=True)
        self.preparer.log.parent.mkdir(parents=True, exist_ok=True)
        for failed in (1, 0):
            with self.subTest(failed=failed):
                self.preparer.stamp.write_text(f"finished=1\nshaders_skipped=232\nshaders_failed={failed}\n")
                page.show_stamp()
                play.show_shaders("ready", True, None, page.stamp)
                self.preparer.log.write_text(f"prepare: end done shaders_skipped=232 shaders_failed={failed}\n")
                page.follow()
                for label in (page.last, page.status, play.shaders):
                    self.assertIn(f"232 skipped (expected), {failed} failed", label.text())
                for label in (page.last, page.status):
                    self.assertEqual(bool(label.styleSheet()), bool(failed))
                self.assertEqual(play.badges["Shaders"].text(), "check" if failed else "ok")
                self.assertIn("PC shaders", play.shader_details.toolTip())

    def test_last_prepare_without_valid_finish_time(self):
        self.preparer.cache.mkdir(parents=True, exist_ok=True)
        for entry in ("finished=0", "binary=/fixture", "finished=unknown", "finished=1e999"):
            with self.subTest(entry=entry):
                self.preparer.stamp.write_text(entry + "\n")
                self.w.prepare_page.show_stamp()
                self.assertEqual(self.w.prepare_page.last.text(), "never")

    def test_last_prepare_with_unreadable_stamp(self):
        self.preparer.stamp.mkdir(parents=True)
        self.w.prepare_page.show_stamp()
        self.assertEqual(self.w.prepare_page.last.text(), "never")

    def test_both_rebuild_actions_confirm_before_deleting(self):
        from PySide6.QtWidgets import QMessageBox
        cache = self.preparer.cache
        cache.mkdir(parents=True)
        self.preparer.stamp.write_text("keep")
        with patch.object(QMessageBox, "question", return_value=QMessageBox.StandardButton.Cancel) as confirm:
            self.w.run_page.rebuild.trigger()
            self.w.prepare_page.rebuild.click()
        self.assertEqual(confirm.call_count, 2)
        prompt = confirm.call_args.args[2]
        for text in ("prepare-stamp.txt", "on disk", "12 minutes", "stutter"):
            self.assertIn(text, prompt)
        self.assertEqual(self.preparer.stamp.read_text(), "keep")
        with patch.object(QMessageBox, "question", return_value=QMessageBox.StandardButton.Yes):
            self.w.prepare_page.rebuild.click()
        self.preparer.finish()
        self.assertIn("end done", self.preparer.log.read_text())

    def test_the_prepare_page_follows_a_prepare_and_play_waits(self):
        page = self.w.prepare_page
        self.assertTrue(self.w.run_page.hint.isVisibleTo(self.w.run_page), "no stamp yet: the hint shows")
        self.assertIn("has not prepared its shaders", self.w.run_page.hint.text())
        self.mode("hold")
        self.w.tabs.setCurrentWidget(self.w.settings)
        page.start_btn.click()
        self.assertIs(self.w.tabs.currentWidget(), self.w.settings)
        self.assertTrue(self.ticked(lambda: "Pipelines: 20 of 20" in page.status.text()), page.status.text())
        self.assertEqual(page.bar.value(), 1000)
        self.assertIn("prepare: failed shader 6b82bc7d22016cb5", page.log.toPlainText())
        self.assertNotIn("1f:info:", page.log.toPlainText(), "vkd3d-proton's info lines are left out")
        self.assertFalse(self.w.play_btn.isEnabled())
        self.assertIn("A prepare is running: Play is off", self.w.state.text())
        self.assertFalse(page.start_btn.isEnabled())
        self.assertTrue(page.stop_btn.isEnabled())
        page.stop_btn.click()
        self.assertTrue(self.ticked(lambda: "Prepare stopped" in page.status.text()), page.status.text())
        self.assertTrue(self.ticked(lambda: self.w.play_btn.isEnabled()))
        self.mode("done")
        page.start_btn.click()
        self.assertTrue(self.ticked(lambda: "Prepare done" in page.status.text()), page.status.text())
        self.assertTrue(self.ticked(lambda: "has not prepared" not in self.w.run_page.hint.text()))
        self.assertIn("39 shaders translated", page.last.text())

    def test_prepare_is_off_while_a_run_is_up(self):
        self.c.store.set_many({}, extra="FAKE_MODE=hold")
        self.w.play_btn.click()
        self.assertTrue(self.ticked(lambda: self.w.stop_btn.isEnabled()))
        page = self.w.prepare_page
        self.assertFalse(page.start_btn.isEnabled())
        self.assertEqual(page.why.text(), "A run is up: Prepare is off until it ends.")


if __name__ == "__main__":
    unittest.main()
