"""Temporary homes and a fake run command for the tests. Nothing here starts the title."""

from __future__ import annotations

import os
import random
import string
import sys
import tempfile
import time
import unittest
from unittest.mock import patch
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from nativ64_launcher import paths as paths_mod  # noqa: E402
from nativ64_launcher.core import Core  # noqa: E402
from nativ64_launcher.prepare import Preparer  # noqa: E402
from nativ64_launcher.runs import Runner  # noqa: E402

# The fake title: writes log lines in the title's format, then exits or waits for SIGTERM.
# FAKE_MODE: exit (default) | hold | hang (stops writing after 'decoration bake').
FAKE = r'''#!{python}
import os, signal, sys, time
mode = os.environ.get("FAKE_MODE", "exit")
print("2026-01-01T10:00:00.000001Z  INFO nativ64_larp: fake start", flush=True)
for v in ("FAKE_SHOW", ):
    if os.environ.get(v):
        print("env " + os.environ[v] + "=" + os.environ.get(os.environ[v], "<unset>"), flush=True)
for i in range(3):
    print(f"2026-01-01T10:00:0{{i+1}}.000001Z  INFO larp_gpu::host: 30.0 fps, 33.3 ms/frame (x), 12 draws/frame, y", flush=True)
if mode == "hang":
    print("2026-01-01T10:00:05.000001Z  INFO larp_gpu: decoration bake 1", flush=True)
    while True:
        time.sleep(0.05)
for i in range(4):
    print(f"2026-01-01T10:01:0{{i}}.000001Z  INFO larp_gpu::host: {{9.0 + i}} fps, 100.0 ms/frame (x), 4000 draws/frame, y", flush=True)
print("nativ64: XGameSave saved SARC0001 (2 blobs, 100 bytes, 100 new)", flush=True)
if mode == "hold":
    n = 0
    while True:
        n += 1
        print(f"2026-01-01T10:02:00.000001Z  INFO larp_gpu::host: 12.5 fps, 80.0 ms/frame (x), 3000 draws/frame, n {{n}}", flush=True)
        time.sleep(0.05)
sys.exit(int(os.environ.get("FAKE_EXIT", "0")))
'''


def fake_name() -> str:
    return "fkn64-" + "".join(random.choice(string.ascii_lowercase) for _ in range(6))


class TempHome(unittest.TestCase):
    """Each test gets its own HOME and XDG folders under a temporary directory."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory(prefix="n64l-")
        self.root = Path(self._tmp.name)
        self.home = self.root / "home"
        self.home.mkdir()
        self.env = {"HOME": str(self.home), "PATH": os.environ.get("PATH", "/usr/bin:/bin")}
        self.paths = paths_mod.load(self.env, drm=self.root / "drm", pci_ids=self.root / "pci.ids")
        self.started: list[int] = []
        self.runners: list[Runner] = []

    def tearDown(self):
        # Children of this test only: fake runs and their watchers.
        for r in self.runners:
            for p in r._children:
                if p.poll() is None:
                    try:
                        os.killpg(p.pid, 9)
                    except (ProcessLookupError, PermissionError):
                        p.kill()
                p.wait()
        self._tmp.cleanup()

    def with_xdg(self):
        """Separate XDG_* folders instead of the HOME defaults."""
        self.env.update({"XDG_STATE_HOME": str(self.root / "state"), "XDG_DATA_HOME": str(self.root / "data"),
                         "XDG_CONFIG_HOME": str(self.root / "config")})
        self.enterContext(patch.dict(os.environ, self.env))
        self.paths = paths_mod.load(self.env, drm=self.root / "drm", pci_ids=self.root / "pci.ids")

    def fake_game(self, installed: bool = False) -> Path:
        game = self.root / "game"
        game.mkdir(exist_ok=True)
        if installed:
            # What the launcher checks before Play: a config that names a readable executable.
            (game / "MicrosoftGame.config").write_text(
                '<Game><ExecutableList><Executable Name="game.exe"/></ExecutableList></Game>')
            (game / "game.exe").write_bytes(b"MZ")
        self.paths.game = game
        return game

    def fake_repo(self) -> Path:
        """A launcher checkout of its own, so no real binary is found."""
        repo = self.root / "checkout" / "nativ64"
        self.paths.repo = repo
        return repo

    def fake_larp_binary(self, text: str = "#!/bin/sh\nexit 0\n") -> Path:
        """A larp binary in the fake checkout: the default engine's runs start (their command is
        a fake title, so the script itself never runs unless a test calls it)."""
        self.fake_repo()
        path = self.paths.larp_binary
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755)
        return path

    def fake_command(self, name: str | None = None) -> tuple[list[str], str]:
        name = name or fake_name()
        p = self.root / name
        p.write_text(FAKE.format(python=sys.executable), encoding="utf-8")
        p.chmod(0o755)
        return [str(p)], name

    def core(self, mode_env: dict | None = None, engine: str | None = "larp", **runner_kw) -> tuple[Core, str]:
        """A Core with a fake game and runner. `engine`: the engine saved as chosen (larp, so the larp tests do not
        follow the default and the computer's cards); None leaves none chosen."""
        self.fake_game()
        self.fake_larp_binary()
        command, name = self.fake_command()
        runner = Runner(self.paths, command=command, process_name=name,
                        **runner_kw)
        self.runners.append(runner)
        # (A prepare of a name of its own: a real prepare on this computer is not the test's.)
        core = Core(self.paths, runner=runner, preparer=Preparer(self.paths, process_name="fkp-" + name[6:]))
        if engine:
            core.store.set_engine(engine)
        return core, name


def close_window(window) -> None:
    """Destroy the window and its polling timers before the fixture removes its files."""
    from PySide6.QtCore import QCoreApplication, QEvent
    window.close()
    window.deleteLater()
    # These tests pump events without exec(), so deferred deletes need explicit delivery.
    QCoreApplication.sendPostedEvents(window, QEvent.Type.DeferredDelete)


def wait_for(pred, timeout: float = 10.0, step: float = 0.05):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        v = pred()
        if v:
            return v
        time.sleep(step)
    return pred()
