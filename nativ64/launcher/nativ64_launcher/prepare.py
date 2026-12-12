"""Prepare: `nativ64-run --prepare` with the environment of the next run.

Under vkx the same command fills vkx's pipeline store (beside it: prepare-stamp.txt, base=vkx)
with the game's shipped shader stages, so the game loads without compiling them. The rest of
this text is larp's prepare.

The program translates the title's shaders into the larp base's shader cache, without the
title. The runner holds larp-cache/prepare.lock and writes prepare-stamp.txt there
when it finishes. The stamp identifies the runner and card. After a prepare ends with
everything done, the launcher writes the prepare's NATIV64_GPU into larp-cache/prepare-card.txt. A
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
from .compose import INPUT_VARS, RUN_NATIVE_GPU, Composed, make_driver_cache
from .paths import Paths
from .runs import WRAPPER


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


SKIP_HINT = ("Expected skips are unused shader stages, PC shaders in a package DLL the title does not load, "
             "or shaders that larp replaces.")


def shader_outcomes(counts: dict[str, str], prefix: str = "shaders_") -> str:
    return (f"{counts.get(prefix + 'skipped', '0')} skipped (expected), "
            f"{counts.get(prefix + 'failed', '0')} failed")


def has_shader_failures(counts: dict[str, str], prefix: str = "shaders_") -> bool:
    if counts.get("base") == "vkx":
        prefix = "pipelines_"
    try:
        return int(counts.get(prefix + "failed", "0")) > 0
    except ValueError:
        return False


def stamp_outcome(stamp: dict[str, str]) -> str:
    """What the last prepare did, for the Prepare page's line."""
    g = lambda k: stamp.get(k, "0")  # noqa: E731
    if stamp.get("base") == "vkx":
        return (f"{g('pipelines_made')} shaders built, {g('pipelines_failed')} failed, "
                f"{g('pipelines_refused')} without a translation, {stamp.get('seconds', '?')} s")
    return (f"{g('shaders_translated')} shaders translated, {g('shaders_there')} already there, "
            f"{shader_outcomes(stamp)}, {stamp.get('seconds', '?')} s")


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
                    f"{c.get('there', '0')} already there, {shader_outcomes(c, '')})")
        if "compiled" in c:  # vkx's prebuild
            return f"Shaders: {self.done} of {self.total} ({c.get('made', '0')} built, {c.get('failed', '0')} failed)"
        return f"Pipelines: {self.done} of {self.total} ({c.get('made', '0')} made, {c.get('failed', '0')} failed)"


def summary_text(end: str, s: dict[str, str]) -> str:
    g = lambda k: s.get(k, "0")  # noqa: E731
    if s.get("base") == "vkx":
        text = (f"Prepare {end} in {g('seconds')} s. Shaders: {g('pipelines_made')} built, "
                f"{g('pipelines_failed')} failed, {g('pipelines_refused')} without a translation.")
        return text + (f" ({s['why']})" if s.get("why") else "")
    text = (f"Prepare {end} in {g('seconds')} s. Shaders: {g('shaders_translated')} translated, "
            f"{g('shaders_there')} already there, {shader_outcomes(s)}. Pipelines: "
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
    except OSError:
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


def same_binary(recorded: str | None, binary: Path, appdir: str | None = None) -> bool:
    """Whether a stamp's `binary=` names `binary`. The AppImage mounts itself in a new folder at
    each start ($APPDIR, /tmp/.mount_<name><random>): there the path inside the mount counts."""
    if recorded == str(binary):
        return True
    appdir = os.environ.get("APPDIR") if appdir is None else appdir
    if not recorded or not appdir:
        return False
    try:
        inner = binary.relative_to(appdir).parts
    except ValueError:
        return False
    rec = Path(recorded).parts
    n = len(inner)
    return 0 < n < len(rec) and rec[-n:] == inner and rec[-n - 1].startswith(".mount_")


def shader_state(binary: Path, stamp: dict[str, str], card: str | None = None,
                 prepared_for: str | None = None) -> str:
    try:
        st = binary.stat()
    except OSError:
        return "missing-binary"
    if not stamp:
        return "never"
    if other_card(stamp, card) or (card and prepared_for is not None and prepared_for != card):
        return "other-card"
    if (not same_binary(stamp.get("binary"), binary) or stamp.get("binary_size") != str(st.st_size)
            or stamp.get("binary_mtime") != str(int(st.st_mtime))):
        return "earlier-build"
    return "ready"


def unprepared(binary: Path, stamp: dict[str, str], card: str | None = None,
               prepared_for: str | None = None) -> bool:
    return shader_state(binary, stamp, card, prepared_for) not in {"ready", "missing-binary"}


HINT = "This build has not prepared its shaders: the first run will stutter more. The Prepare page does it."
HINT_CARD = ("The shader cache was prepared for another card. Check Settings > Graphics card, "
             "then press Prepare for the selected card.")


# Starting, finding and stopping


class PrepareError(Exception):
    pass


@dataclass
class PrepareRecord:
    wrapper_pid: int
    wrapper_start: int
    started: float
    log: str
    card: str = ""  # the prepare's NATIV64_GPU
    base: str = "larp"  # Older records may refer to a different cache.


class Preparer:
    def __init__(self, paths: Paths, *, command: list[str] | None = None, process_name: str = procs.TITLE):
        self.paths = paths
        self.command = command  # None: the run's binary
        self.name = process_name
        # The run's NATIV64_GPU, for the stamp's card (Core sets it; None: not checked).
        self.card: Callable[[], str | None] = lambda: None
        # The engine the next run uses, and vkx's pipeline store (Core sets them): a vkx prepare's
        # stamp is beside its store.
        self.engine: Callable[[], str] = lambda: "larp"
        self.vkx_cache: Callable[[], Path | None] = lambda: None
        self._children: list[subprocess.Popen] = []
        self._settled: float | None = None  # the start time of the last prepare whose card is recorded

    @property
    def cache(self) -> Path:
        return self.paths.state / "larp-cache"

    @property
    def lock(self) -> Path:
        return self.cache / "prepare.lock"

    @property
    def stamp(self) -> Path:
        if self.engine() == "vkx":
            store = self.vkx_cache()
            return store / "prepare-stamp.txt" if store else self.cache / "no-vkx-pipeline-cache"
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
            record = json.loads(self.current_file.read_text(encoding="utf-8"))
            if isinstance(record, dict):
                record.pop("pipelines", None)  # Older running prepares.
            return PrepareRecord(**record)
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

    def card_file(self) -> Path:
        return self.cache / "prepare-card.txt"

    def prepared_for(self) -> str:
        """The card (NATIV64_GPU) of the base's last prepare the launcher saw end well; with no
        record, NVIDIA's (every prepare before the Graphics card setting was for it)."""
        try:
            return self.card_file().read_text(encoding="utf-8").strip() or self.paths.card_name("nvidia")
        except OSError:
            return self.paths.card_name("nvidia")

    def settle(self) -> None:
        """Writes the card record of the last prepare this launcher started, once it has ended
        with everything done and written its stamp."""
        rec = self.current()
        if rec is None or rec.base != "larp" or not rec.card or self._settled == rec.started:
            return
        if procs.alive(rec.wrapper_pid, rec.wrapper_start):
            return
        self._settled = rec.started
        if read_progress(Path(rec.log)).exit != DONE:
            return
        try:
            if self.stamp.stat().st_mtime < rec.started - 1:
                return  # no stamp of this prepare
        except FileNotFoundError:
            return
        path = self.card_file()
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

    def readiness(self, binary: Path | None = None) -> str:
        self.settle()
        card = self.card()
        larp = self.engine() != "vkx"  # larp-cache's card record is larp's
        return shader_state(binary or self.paths.larp_binary, read_stamp(self.stamp), card,
                            self.prepared_for() if card and larp else None)

    def unprepared(self) -> bool:
        return self.readiness() not in {"ready", "missing-binary"}

    def other_card(self) -> bool:
        return self.readiness() == "other-card"

    def start(self, composed: Composed, *, base_env: dict | None = None,
              run_up: bool = False) -> PrepareRecord:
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
        program = self.command or [env.get("NATIV64_RUN") or str(self.paths.larp_binary)]
        if self.command is None and not os.access(program[0], os.X_OK):
            raise PrepareError(f"no play binary at {program[0]}")
        self.paths.own_state.mkdir(parents=True, exist_ok=True)
        log = self.log
        # The last prepare's log is kept beside (and never read as this one's).
        if log.exists():
            os.replace(log, log.with_name(log.name + ".1"))
        composed.ensure_preload_link()
        make_driver_cache(env)
        wrapper = subprocess.Popen(
            ["bash", "-c", WRAPPER, "nativ64-prepare", str(log), *program, "--prepare"],
            cwd=self.paths.game if self.paths.game.is_dir() else None, env=env, start_new_session=True,
            close_fds=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self._children.append(wrapper)
        info = procs.read(wrapper.pid)
        rec = PrepareRecord(wrapper.pid, info.start if info else 0, time.time(), str(log),
                            env["NATIV64_GPU"], self.engine())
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
