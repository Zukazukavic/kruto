"""Command line: no option opens the window; the options work on the same core."""

from __future__ import annotations

import argparse
import sys
import time

from . import compose, desktop, engine, history, paths, ziplogs
from .core import Core
from .paths import mask_user
from .prepare import PIPELINES, PrepareError, PrepareSkipped, Progress
from .runs import RunError


# --engine words and the values of the engine switch.
ENGINES = {"larp": engine.LARP, "vulkan": engine.VULKAN}


def parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="nativ64-launcher", description="Settings and play runs for the nativ64 port.")
    ap.add_argument("--game-dir", help="the game folder (default: the parent of the nativ64 checkout)")
    g = ap.add_mutually_exclusive_group()
    g.add_argument("--print-env", action="store_true", help="print the environment of the next run")
    g.add_argument("--play", action="store_true", help="start a play run with the current settings")
    g.add_argument("--prepare", action="store_true",
                   help="translate the shaders and make the pipelines earlier runs used, without the title")
    g.add_argument("--stop", action="store_true", help="send SIGTERM to a prepare, else to the current run's title")
    g.add_argument("--history", action="store_true", help="list past runs")
    g.add_argument("--presets", action="store_true",
                   help="list the presets: yours and the built-in profiles (marked built-in)")
    g.add_argument("--check", action="store_true", help="run the windowless import check with the chosen engine's binary")
    g.add_argument("--install-desktop-entry", action="store_true", help="add the launcher to the desktop menu")
    g.add_argument("--zip-logs", nargs="?", const="", metavar="RUN",
                   help="zip a run's logs and the settings for a bug report, the user's name masked, no saves "
                        "(default: the newest run)")
    ap.add_argument("--load-preset", metavar="NAME",
                    help="load a preset or built-in profile into the settings, as the Settings page's Load "
                         "does (before --engine and --card)")
    ap.add_argument("--engine", choices=ENGINES,
                    help="store the graphics engine of the next runs, as the Settings page does: larp "
                         "(Direct3D 12 over vkd3d-proton on the larp base, the default, experimental) or "
                         "vulkan (Native Vulkan, experimental)")
    ap.add_argument("--card", choices=paths.CARDS,
                    help="store the graphics card of the next runs and prepares, as the Settings page does: "
                         "nvidia (the default) or amd (played only on 2026-12-01 on a branch build); config.toml's card_nvidia "
                         "and card_amd name them")
    ap.add_argument("--kill", action="store_true", help="with --stop: SIGKILL instead of SIGTERM")
    ap.add_argument("--pipelines", choices=PIPELINES, default="used",
                    help="with --prepare: which host pipelines to make (default: used)")
    return ap


def follow_prepare(core: Core, out, poll: float = 0.2) -> int:
    """Prints the prepare's lines as they come; its exit code. Ctrl-C stops the prepare."""
    log = core.preparer.log
    progress = Progress()
    offset, rest = 0, b""
    stopping = gone = False
    while True:
        try:
            try:
                with open(log, "rb") as f:
                    f.seek(offset)
                    data = f.read()
            except FileNotFoundError:
                data = b""
            offset += len(data)
            lines = (rest + data).split(b"\n")
            rest = lines.pop()
            for raw in lines:
                line = raw.decode("utf-8", "replace")
                progress.feed(line)
                if not line.startswith("exit "):
                    print(mask_user(line), file=out, flush=True)
            if progress.exit is not None:
                core.preparer.finish()  # the card record of a prepare that did everything
                return progress.exit
            if not core.preparer.running():
                if gone:
                    print("the prepare ended without an exit line", file=out)
                    return 1
                gone = True  # (read the log once more: the exit line comes just before the end)
            time.sleep(poll)
        except KeyboardInterrupt:
            if not stopping:
                stopping = True
                core.preparer.stop()
                print("stopping the prepare (it finishes the item in hand)", file=out, flush=True)


def history_table(core: Core, out) -> None:
    cur = core.current_run()
    runs = history.load_all(core.paths.state, core.cache, cur.dir if cur else None)
    print(f"{'run':<22} {'start':<16} {'length':>8} {'exit':>5} {'front':>6} {'world':>6} {'min':>5} "
          f"{'p25':>5} {'p75':>5} save  differs", file=out)
    for r in runs:
        s = r.summary
        w, f = s.get("world") or {}, s.get("front") or {}
        num = lambda d, k: f"{d[k]:.1f}" if k in d else "-"  # noqa: E731
        diff = "unknown" if r.differs is None else (", ".join(d.split("    [")[0] for d in r.differs) or "-")
        print(f"{r.name:<22} {time.strftime('%Y-%m-%d %H:%M', time.localtime(r.start)):<16} "
              f"{history.fmt_length(r.length):>8} {'up' if r.running else (r.exit if r.exit is not None else '-'):>5} "
              f"{num(f, 'median'):>6} {num(w, 'median'):>6} {num(w, 'min'):>5} {num(w, 'p25'):>5} {num(w, 'p75'):>5} "
              f"{'yes' if s.get('saves') else 'no':<5} {diff}", file=out)


def presets_list(core: Core, out) -> None:
    """One line a preset: its name, then "built-in" and whether it has been played, or "yours"."""
    presets = core.presets
    names = presets.names()
    width = max((len(n) for n in names), default=0)
    for name in names:
        if presets.is_builtin(name):
            p = presets.profiles()[name]
            what = "built-in, " + ("played" if p.played else "never run")
        elif name in presets.profiles():
            what = "yours, in place of the built-in"
        else:
            what = "yours"
        print(f"{name:<{width}}  {what}", file=out)


def main(argv: list[str] | None = None, core: Core | None = None, out=None, err=None) -> int:
    out = out or sys.stdout
    err = err or sys.stderr
    a = parser().parse_args(argv)
    action = any([a.print_env, a.play, a.prepare, a.stop, a.history, a.presets, a.check, a.install_desktop_entry,
                  a.zip_logs is not None])
    stores = a.load_preset is not None or a.engine is not None or a.card is not None
    if not action and not stores:
        from .gui import run_gui
        return run_gui(core or Core(paths.load(game=a.game_dir)))
    core = core or Core(paths.load(game=a.game_dir))

    if a.load_preset is not None:
        try:
            snap = core.presets.get(a.load_preset)
        except KeyError:
            print(f"no preset named {a.load_preset!r} (--presets lists them)", file=err)
            return 1
        core.store.apply_snapshot(snap)
        print(f"preset loaded: {a.load_preset}", file=err)
    if a.engine is not None:
        s = core.table.by_id(engine.VAR)
        core.store.set(s.id, ENGINES[a.engine])
        print(f"engine: {s.choice_for(ENGINES[a.engine]).label}", file=err)
    if a.card is not None:
        s = core.table.by_id(compose.CARD_ID)
        core.store.set(s.id, a.card)
        print(f"card: {s.choice_for(a.card).label} ({core.paths.card_name(a.card)})", file=err)
    if stores and not action:
        return 0

    if a.install_desktop_entry:
        print(desktop.install(core.paths), file=out)
        return 0
    if a.print_env:
        c = core.compose()
        try:
            if engine.vulkan(c):
                engine.use(c, *engine.resolve(core.paths, c))
            elif engine.larp(c):
                engine.use_larp(c, *engine.larp_binary(core.paths, c))
        except engine.EngineError as e:
            c.errors.append(str(e))
        for line in c.errors + c.notes:
            for part in line.splitlines():
                print(f"# {part}", file=out)
        print(f"# vkd3d-proton: {c.vkd3d_prefix}; hang watcher: {'on' if c.hang_watch else 'off'}", file=out)
        for line in c.header:
            print(f"# {line}", file=out)
        for line in c.lines():
            print(line, file=out)
        return 1 if c.errors else 0
    if a.play:
        for w in engine.warnings(core.compose()):
            print(mask_user(f"warning: {w}"), file=err)
        try:
            rec = core.play()
        except RunError as e:
            print(mask_user(f"not started: {e}"), file=out)
            return 1
        print(rec.dir, file=out)
        return 0
    if a.prepare:
        try:
            core.prepare(a.pipelines)
        except PrepareSkipped as e:
            print(mask_user(str(e)), file=out)
            return 0
        except PrepareError as e:
            print(mask_user(f"not started: {e}"), file=out)
            return 1
        return follow_prepare(core, out)
    if a.stop and core.preparer.running():
        if not core.preparer.ours():
            pids = ", ".join(str(p.pid) for p in core.preparer.procs())
            print(f"a prepare not started by the launcher is up (pid {pids}): not signalled", file=out)
            return 1
        sent = core.preparer.stop(kill=a.kill)
        if not sent:
            print("no prepare process found yet", file=out)
            return 1
        print(f"{'SIGKILL' if a.kill else 'SIGTERM'} sent to the prepare {', '.join(map(str, sent))}", file=out)
        return 0
    if a.stop:
        rec = core.current_run()
        if rec is None:
            print("no run of this launcher is up", file=out)
            return 1
        sent = core.runner.stop(rec, kill=a.kill)
        if not sent:
            print(mask_user(f"no {rec.name} found for {rec.dir} yet"), file=out)
            return 1
        print(f"{'SIGKILL' if a.kill else 'SIGTERM'} sent to {', '.join(map(str, sent))}", file=out)
        return 0
    if a.history:
        history_table(core, out)
        return 0
    if a.presets:
        presets_list(core, out)
        return 0
    if a.zip_logs is not None:
        try:
            dest, put = ziplogs.write(core.paths, a.zip_logs)
        except (ziplogs.ZipError, OSError) as e:
            print(mask_user(f"no zip: {e}", core.paths.home), file=out)
            return 1
        for name, size in put:
            print(f"in the zip: {name} ({size} bytes)", file=out)
        kb = (dest.stat().st_size + 1023) // 1024
        print(mask_user(f"logs zipped ({kb} KB, the user's name masked, no saves): {dest}", core.paths.home), file=out)
        return 0
    if a.check:
        code, text = core.check()
        out.write(mask_user(text))
        print(f"check: exit {code}", file=out)
        return 0 if code == 0 else 1
    return 0
