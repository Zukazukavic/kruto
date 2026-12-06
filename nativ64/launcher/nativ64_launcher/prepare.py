"""Prepare: `nativ64-run --prepare` with the environment of the next run.

The program translates the title's shaders into the larp base's shader cache, without the
title (see `nativ64-run --prepare` in the nativ64-larp crate). Only the larp base has a
prepare: the Native Vulkan engine has none yet, and the old base's Direct3D 12 engine, whose
prepare also made host pipelines, was removed on 2026-12-06. This module starts it detached, as a run is started: a bash
wrapper writes its output to <state>/launcher/prepare.log and appends `exit N`, and
current-prepare.json remembers the wrapper. Its lines all begin with `prepare: `; the
forms read here are those the program documents.

The program holds <base>-cache/prepare.lock while it runs and writes its pid there; at
the end of a prepare that did all it was asked it writes <base>-cache/prepare-stamp.txt
(key=value lines naming the binary by path, size and modification time). The base is the
chosen engine's: larp-cache with the larp base. Its stamp has a `host=` key, the card it
translated for (its name in pci.ids). A stamp with a `host=` that does not hold the run's
NATIV64_GPU was made for another card; a stamp without one (the old base's) cannot tell.

So the launcher keeps its own record of the card: when a prepare it started ends with
everything done, it writes the prepare's NATIV64_GPU into <base>-cache/prepare-card.txt. A
record of another card than the run's means not prepared; no record means NVIDIA's name, the
card of every prepare before the Graphics card setting. Each card needs its own prepare: the
translated shaders of both cards stay side by side, but the host pipeline library and
vkd3d-proton's cache are one file each, which their owners throw away and start again when
the card changes.
"""

from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Callable

from . import procs
from .compose import INPUT_VARS, LARP, RUN_NATIVE_GPU, Composed, make_driver_cache
from .paths import Paths
from .runs import WRAPPER

PIPELINES = ("used", "all", "none")

# Exit codes of the program.
DONE, FAILED, STOPPED, REFUSED, USAGE = 0, 3, 4, 5, 64
EXIT_WORDS = {DONE: "done", FAILED: "failed", STOPPED: "stopped", REFUSED: "refused", USAGE: "wrong use"}

PROGRESS = re.compile(r"^prepare: (shaders|pipelines) (\d+)/(\d+) (.*)$")
STEP = re.compile(r"^prepare: step (shaders|pipelines) (.*)$")
END = re.compile(r"^prepare: end (done|stopped|failed) (.*)$")
EXIT = re.compile(r"^exit (-?\d+)$")
# vkd3d-proton's info and fixme lines (its errors and warnings are kept in the window's box).
NOISE = re.compile(r"^[0-9a-f]+:(info|fixme):")


def words(text: str) -> dict[str, str]:
    """The key=value words of a line (a `why=` takes the rest of the line)."""
    out: dict[str, str] = {}
    head, sep, why = text.partition(" why=")
    for w in head.split():
        k, eq, v = w.partition("=")
        if eq:
            out[k] = v
    if sep:
        out["why"] = why
    return out


@dataclass
class Progress:
    """What the lines read so far say."""
    step: str = ""  # shaders | pipelines
    done: int = 0
    total: int = 0
    counts: dict[str, str] = field(default_factory=dict)
    end: str | None = None  # done | stopped | failed
    summary: dict[str, str] = field(default_factory=dict)
    exit: int | None = None
    refused: str | None = None
    failures: int = 0

    def feed(self, line: str) -> None:
        line = line.rstrip("\r\n")
        if m := PROGRESS.match(line):
            self.step, self.done, self.total = m[1], int(m[2]), int(m[3])
            self.counts = words(m[4])
        elif m := STEP.match(line):
            self.step, self.done, self.counts = m[1], 0, {}
            w = words(m[2])
            self.total = int(w.get("todo", w.get("total", "0")) or 0)
        elif m := END.match(line):
            self.end, self.summary = m[1], words(m[2])
        elif line.startswith("prepare: refused "):
            self.refused = line.removeprefix("prepare: refused ")
        elif line.startswith("prepare: failed "):
            self.failures += 1
        elif m := EXIT.match(line):
            self.exit = int(m[1])

    def fraction(self) -> float:
        return self.done / self.total if self.total else (1.0 if self.end else 0.0)

    def status(self) -> str:
        """One line for the window and the terminal."""
        if self.refused:
            return f"Not started: {self.refused}"
        if self.end:
            return summary_text(self.end, self.summary)
        if not self.step:
            return "Starting…"
        c = self.counts
        if self.step == "shaders":
            return (f"Shaders: {self.done} of {self.total} ({c.get('translated', '0')} translated, "
                    f"{c.get('there', '0')} already there, {c.get('failed', '0')} failed)")
        return f"Pipelines: {self.done} of {self.total} ({c.get('made', '0')} made, {c.get('failed', '0')} failed)"


def summary_text(end: str, s: dict[str, str]) -> str:
    g = lambda k: s.get(k, "0")  # noqa: E731
    text = (f"Prepare {end} in {g('seconds')} s. Shaders: {g('shaders_translated')} translated, "
            f"{g('shaders_there')} already there, {g('shaders_failed')} failed. Pipelines: "
            f"{g('pipelines_made')} made, {g('pipelines_there')} already there, {g('pipelines_failed')} failed.")
    if s.get("why"):
        text += f" ({s['why']})"
    return text


def read_progress(log: Path) -> Progress:
    p = Progress()
    try:
        for line in log.read_text(encoding="utf-8", errors="replace").splitlines():
            p.feed(line)
    except FileNotFoundError:
        pass
    return p


# The stamp


def read_stamp(path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except FileNotFoundError:
        return out
    for line in text.splitlines():
        if line.startswith("#") or "=" not in line:
            continue
        k, _, v = line.partition("=")
        out[k.strip()] = v.strip()
    return out


def other_card(stamp: dict[str, str], card: str | None) -> bool:
    """Whether the stamp was made for another card than `card` (the run's NATIV64_GPU): its
    `host=` does not hold that name. A stamp without `host=` cannot tell: False."""
    return bool(card) and "host" in stamp and card not in stamp["host"]


def unprepared(binary: Path, stamp: dict[str, str], card: str | None = None,
               prepared_for: str | None = None) -> bool:
    """Whether the play binary has not been prepared: no stamp, a stamp of another binary
    (path, size or modification time differ), or a prepare of another card (the stamp's
    `host=`, or `prepared_for`, the launcher's record)."""
    try:
        st = binary.stat()
    except FileNotFoundError:
        return False  # nothing to prepare yet
    if not stamp:
        return True
    return (stamp.get("binary") != str(binary) or stamp.get("binary_size") != str(st.st_size)
            or stamp.get("binary_mtime") != str(int(st.st_mtime)) or other_card(stamp, card)
            or bool(card and prepared_for is not None and prepared_for != card))


HINT = "This build has not prepared its shaders: the first run will stutter more. The Prepare page does it."
HINT_CARD = ("The last prepare was for another card: the first run on this card will stutter more. "
             "The Prepare page does it.")


# Starting, finding and stopping


class PrepareError(Exception):
    pass


class PrepareSkipped(PrepareError):
    """Not an error: the chosen engine has no prepare step. Shown as a line, not a failure."""


@dataclass
class PrepareRecord:
    wrapper_pid: int
    wrapper_start: int
    started: float
    pipelines: str
    log: str
    card: str = ""  # the prepare's NATIV64_GPU
    base: str = "victory"


class Preparer:
    def __init__(self, paths: Paths, *, command: list[str] | None = None, process_name: str = procs.TITLE,
                 base: Callable[[], str] | None = None):
        self.paths = paths
        self.command = command  # None: the run's binary
        self.name = process_name
        # The chosen engine's renderer base, "larp" or "victory" (Core sets it; Native Vulkan,
        # the only engine on the old base, has no prepare).
        self.base: Callable[[], str] = base or (lambda: LARP)
        # The run's NATIV64_GPU, for the stamp's card (Core sets it; None: not checked).
        self.card: Callable[[], str | None] = lambda: None
        self._children: list[subprocess.Popen] = []
        self._settled: float | None = None  # the start time of the last prepare whose card is recorded

    @property
    def cache(self) -> Path:
        return self.paths.cache(self.base())

    def binary(self, base: str | None = None) -> Path:
        """The binary a prepare of the base is for (the stamp names it)."""
        base = base or self.base()
        return self.paths.larp_binary if base == LARP else self.paths.host_binary

    @property
    def lock(self) -> Path:
        return self.cache / "prepare.lock"

    @property
    def stamp(self) -> Path:
        return self.cache / "prepare-stamp.txt"

    @property
    def log(self) -> Path:
        return self.paths.own_state / "prepare.log"

    @property
    def current_file(self) -> Path:
        return self.paths.own_state / "current-prepare.json"

    def procs(self) -> list[procs.Proc]:
        """Live prepares (their own processes), whoever started them."""
        return [p for p in procs.named(self.name) if procs.is_prepare(procs.args_of(procs.cmdline(p.pid)))]

    def current(self) -> PrepareRecord | None:
        try:
            return PrepareRecord(**json.loads(self.current_file.read_text(encoding="utf-8")))
        except (FileNotFoundError, ValueError, TypeError):
            return None

    def ours(self) -> bool:
        """Whether the prepare this launcher started last is still up."""
        rec = self.current()
        return rec is not None and procs.alive(rec.wrapper_pid, rec.wrapper_start)

    def running(self) -> bool:
        self._children = [p for p in self._children if p.poll() is None]
        rec = self.current()
        return bool(self.procs()) or (rec is not None and procs.alive(rec.wrapper_pid, rec.wrapper_start))

    def card_file(self, base: str | None = None) -> Path:
        return self.paths.cache(base or self.base()) / "prepare-card.txt"

    def prepared_for(self, base: str | None = None) -> str:
        """The card (NATIV64_GPU) of the base's last prepare the launcher saw end well; with no
        record, NVIDIA's (every prepare before the Graphics card setting was for it)."""
        try:
            return self.card_file(base).read_text(encoding="utf-8").strip() or self.paths.card_name("nvidia")
        except OSError:
            return self.paths.card_name("nvidia")

    def settle(self) -> None:
        """Writes the card record of the last prepare this launcher started, once it has ended
        with everything done and written its stamp."""
        rec = self.current()
        if rec is None or not rec.card or self._settled == rec.started:
            return
        if procs.alive(rec.wrapper_pid, rec.wrapper_start):
            return
        self._settled = rec.started
        if read_progress(Path(rec.log)).exit != DONE:
            return
        try:
            if (self.paths.cache(rec.base) / "prepare-stamp.txt").stat().st_mtime < rec.started - 1:
                return  # no stamp of this prepare
        except FileNotFoundError:
            return
        path = self.card_file(rec.base)
        try:
            if path.read_text(encoding="utf-8").strip() == rec.card:
                return
        except OSError:
            pass
        try:
            path.write_text(rec.card + "\n", encoding="utf-8")
        except OSError:
            pass

    def finish(self, timeout: float = 5.0) -> None:
        """After the exit line: waits for the wrapper to end, then records the card."""
        end = time.monotonic() + timeout
        while self.ours() and time.monotonic() < end:
            time.sleep(0.05)
        self.settle()

    def unprepared(self) -> bool:
        self.settle()
        base = self.base()
        card = self.card()
        return unprepared(self.binary(base), read_stamp(self.paths.cache(base) / "prepare-stamp.txt"), card,
                          self.prepared_for(base) if card else None)

    def other_card(self) -> bool:
        """Whether the chosen engine's last prepare was for another card than the run's."""
        self.settle()
        card = self.card()
        stamp = read_stamp(self.stamp)
        return bool(card and stamp) and (other_card(stamp, card) or self.prepared_for() != card)

    def start(self, composed: Composed, pipelines: str = "used", base_env: dict | None = None,
              run_up: bool = False) -> PrepareRecord:
        if pipelines not in PIPELINES:
            raise PrepareError(f"--pipelines {pipelines}: one of {', '.join(PIPELINES)}")
        if run_up:
            raise PrepareError("a run is up: prepare once it has ended")
        if self.running():
            raise PrepareError("a prepare is already running")
        if composed.errors:
            raise PrepareError("; ".join(composed.errors))
        env = composed.environ(os.environ if base_env is None else base_env)
        for k in INPUT_VARS:
            env.pop(k, None)
        if not env.get("NATIV64_GPU"):
            # run-native.sh's default: the shader cache's key holds the card (the larp base's
            # by its vendor), so the prepare must name the card the run will.
            env["NATIV64_GPU"] = RUN_NATIVE_GPU
        base = self.base()
        program = self.command or [env.get("NATIV64_RUN") or str(self.binary())]
        if self.command is None and not os.access(program[0], os.X_OK):
            raise PrepareError(f"no play binary at {program[0]}")
        self.paths.own_state.mkdir(parents=True, exist_ok=True)
        log = self.log
        # The last prepare's log is kept beside (and never read as this one's).
        if log.exists():
            os.replace(log, log.with_name(log.name + ".1"))
        make_driver_cache(env)
        wrapper = subprocess.Popen(
            ["bash", "-c", WRAPPER, "nativ64-prepare", str(log), *program, "--prepare", "--pipelines", pipelines],
            cwd=self.paths.game if self.paths.game.is_dir() else None, env=env, start_new_session=True,
            close_fds=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self._children.append(wrapper)
        info = procs.read(wrapper.pid)
        rec = PrepareRecord(wrapper.pid, info.start if info else 0, time.time(), pipelines, str(log),
                            env["NATIV64_GPU"], base)
        self.current_file.write_text(json.dumps(asdict(rec)) + "\n", encoding="utf-8")
        return rec

    def own_procs(self) -> list[procs.Proc]:
        """The prepare processes of the prepare this launcher started last."""
        rec = self.current()
        if rec is None:
            return []
        return [p for p in procs.descendants_named(rec.wrapper_pid, rec.wrapper_start, self.name)
                if procs.is_prepare(procs.args_of(procs.cmdline(p.pid)))]

    def stop(self, kill: bool = False) -> list[int]:
        """SIGTERM (or SIGKILL) to the prepare this launcher started (it lets the item in hand
        finish). A prepare started elsewhere is not signalled."""
        sig = signal.SIGKILL if kill else signal.SIGTERM
        sent = []
        for p in self.own_procs():
            try:
                os.kill(p.pid, sig)
                sent.append(p.pid)
            except ProcessLookupError:
                pass
        return sent

    def progress(self) -> Progress:
        return read_progress(self.log)
