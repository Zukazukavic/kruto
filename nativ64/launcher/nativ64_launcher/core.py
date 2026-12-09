"""One object over everything the GUI and the CLI use."""

from __future__ import annotations

import os
import subprocess
from collections import Counter
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Callable

from . import compose as comp
from . import paths as paths_mod
from .history import Cache
from .prepare import PrepareError, PrepareRecord, Preparer
from .runs import RunError, RunRecord, Runner
from .settings import Presets, Store, Table, load_table


LARP_BUILD = ("./build.sh")
LARP_LABEL = "Direct3D 12 over vkd3d-proton, larp base"


def larp_binary(paths: paths_mod.Paths, composed: comp.Composed) -> tuple[Path, str]:
    """The larp base's nativ64-run, and where it comes from. A NATIV64_RUN in the extra line
    is the user's own pick. Raises RunError, with the build command, if it is missing."""
    if composed.source.get("NATIV64_RUN") == "extra":
        path, why = Path(composed.set["NATIV64_RUN"]), "NATIV64_RUN in the extra line"
    else:
        path, why = paths.larp_binary, "target/larp of the launcher's checkout"
    if path.is_file() and os.access(path, os.X_OK):
        return path, why
    no = "not executable" if path.is_file() else "not there"
    raise RunError(
        f"The larp base needs a nativ64-run built with the larp feature: {path} ({why}) is {no}.\n"
        f"Build it in {paths.repo.parent} with\n  {LARP_BUILD}\n"
        'See docs/launcher.md, "Graphics engine".')


def controller_env(deps: Path, binary: Path, env: dict[str, str]) -> dict[str, str]:
    """Use the packaged run wrapper's library order, including its system-only switch."""
    policy = env.get("NATIV64_SYSTEM_LIBS")
    if not deps.is_dir() or policy == "1":
        return env
    if policy != "0":
        probe = subprocess.run(["ldd", binary], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, text=True, errors="replace", timeout=10)
        if "not found" not in probe.stdout:
            return env
    inherited = env.get("LD_LIBRARY_PATH")
    return {**env, "LD_LIBRARY_PATH": str(deps) + (os.pathsep + inherited if inherited else "")}


def use_larp(composed: comp.Composed, binary: Path, why: str) -> comp.Composed:
    """run.env's header lines of a larp run (compose.py has put the binary in NATIV64_RUN)."""
    composed.header += [f"engine: {LARP_LABEL}", f"engine binary: {binary} ({why})"]
    return composed


PAD_PREFERENCE = "NATIV64_PAD_PREFERRED"


@dataclass(frozen=True)
class Pad:
    key: str
    group: str
    category: str
    automatic: bool
    reason: str
    location: str = ""

    @property
    def usable(self) -> bool:
        return self.category != "diagnostic-only"

    @property
    def label(self) -> str:
        backend, ids, _, name = self.key.split("/", 3)
        status = "auto-picked" if self.automatic else self.category
        if not self.usable:
            status += f"; {self.reason}"
        port = f", {self.location}" if self.location else ""
        return f"{name} ({ids}, {backend}{port}; {status})"


def picker_rows(output: str, show_all: bool) -> list[Pad]:
    inventory = []
    for line in output.splitlines():
        fields = line.split("\t")
        if len(fields) != 6 or fields[0] != "PAD":
            continue
        _, category, auto, group, key, reason = fields
        # Older runners reported only usable=yes/no. Don't save their rejected rows.
        category = {"yes": "automatic", "no": "diagnostic-only"}.get(category, category)
        if len(key.split("/", 3)) == 4 and category in ("automatic", "explicit-only", "diagnostic-only"):
            inventory.append(Pad(key, group, category, auto == "yes", reason))

    keys = Counter(p.key for p in inventory)
    names = Counter(p.key.split("/", 3)[3] for p in inventory)
    rows = []
    groups = set()
    chosen_groups = {p.group for p in inventory if p.automatic and p.group}
    for pad in inventory:
        _, _, location, name = pad.key.split("/", 3)
        if keys[pad.key] > 1:
            pad = replace(pad, category="diagnostic-only", reason="no distinct saved key")
        if names[name] > 1 and location:
            pad = replace(pad, location=location.removeprefix("usb-"))
        if not show_all and not pad.automatic and (
            pad.category != "automatic" or pad.group and pad.group in groups | chosen_groups
        ):
            continue
        rows.append(pad)
        groups.add(pad.group)
    return rows


class Core:
    def __init__(self, paths: paths_mod.Paths | None = None, runner: Runner | None = None,
                 table: Table | None = None, preparer: Preparer | None = None):
        self.paths = paths or paths_mod.load()
        self.table = table or load_table()
        self.store = Store(self.table, self.paths.victory_settings, self.paths.own_settings)
        self.presets = Presets(self.paths.presets)
        self.runner = runner or Runner(self.paths)
        self.preparer = preparer or Preparer(self.paths)
        self.preparer.card = self.card  # and its stamp's card the chosen card
        self.cache = Cache(self.paths.own_state / "history-cache.json")

    def compose(self, run_dir: str = comp.RUN_DIR) -> comp.Composed:
        c = comp.compose(self.paths, self.table, self.store.file_lines(), self.store.values(),
                         self.store.extra(), run_dir)
        c.notes += c.warnings
        return c

    def save_root(self, composed=None) -> Path:
        composed = composed or self.compose()
        if composed.errors:
            raise ValueError('; '.join(composed.errors))
        return paths_mod.play_saves(composed.environ(os.environ), self.paths.game)

    def card(self) -> str:
        """The NATIV64_GPU a run gets: the Graphics card setting's name, or the extra line's
        (left out: run-native.sh's)."""
        return self.compose().set.get("NATIV64_GPU") or comp.RUN_NATIVE_GPU

    def run_compose(self) -> Callable[[str], comp.Composed]:
        """Resolve the runner once and record it in each run header."""
        found: list[tuple] = []

        def make(run_dir: str) -> comp.Composed:
            c = self.compose(run_dir)
            if c.errors:
                return c
            if not found:
                found.append(larp_binary(self.paths, c))
            use_larp(c, *found[0])
            c.header += [f"warning: {w}" for w in c.warnings]
            return c
        return make

    def default_compose(self, run_dir: str = comp.RUN_DIR) -> comp.Composed:
        return comp.defaults(self.paths, self.table, run_dir)

    def differences(self, composed: comp.Composed | None = None) -> list[str]:
        composed = composed or self.compose()
        return comp.differences(composed, self.default_compose(composed.run_dir))

    def play(self) -> RunRecord:
        if self.preparer.running():
            raise RunError("a prepare is running: play once it has ended")
        return self.runner.start(self.run_compose(), self.differences)

    def check(self, base_env: dict | None = None) -> tuple[int, str]:
        """The windowless import check with the larp binary: (exit code, output).
        A missing binary or a composition with errors is code -1 and the reason."""
        c = self.compose()
        if c.errors:
            return -1, "\n".join(c.errors)
        try:
            binary, _ = larp_binary(self.paths, c)
        except RunError as e:
            return -1, str(e)
        runner_env = {"NATIV64_RUN": str(binary)}
        if "NATIV64_D3D12" in c.set:
            runner_env["NATIV64_D3D12"] = c.set["NATIV64_D3D12"]
        return self.runner.check(runner_env, base_env)

    def list_pads(self, picker: bool = False) -> tuple[int, str]:
        c = self.compose()
        if c.errors:
            return -1, "\n".join(c.errors)
        try:
            binary, _ = larp_binary(self.paths, c)
            env = controller_env(self.paths.repo.parent / "lib/deps", binary, c.environ(os.environ))
            result = subprocess.run([binary, "--list-pads", *(["--picker"] if picker else [])], cwd=self.paths.game, env=env,
                                    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                    text=True, errors="replace", timeout=15)
            return result.returncode, result.stdout
        except (RunError, OSError, subprocess.TimeoutExpired) as e:
            return -1, str(e)

    def run_up(self) -> bool:
        return bool(self.runner.title_up()) or self.current_run() is not None

    def prepare(self) -> PrepareRecord:
        """`nativ64-run --prepare` with the environment of the next run."""
        c = self.compose()
        if self.preparer.command is None:
            try:
                larp_binary(self.paths, c)
            except RunError as e:
                raise PrepareError(str(e)) from e
        try:
            return self.preparer.start(c, run_up=self.run_up())
        except OSError as e:
            raise PrepareError(f"could not start the prepare: {e}") from e

    def current_run(self) -> RunRecord | None:
        rec = self.runner.current()
        return rec if self.runner.running(rec) else None
