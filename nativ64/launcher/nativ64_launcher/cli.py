"""Command line: no option opens the window; the options work on the same core."""

from __future__ import annotations

import argparse
import os
import sys
import time
from pathlib import Path

from . import WINDOW_TITLE, compose, desktop, history, paths, ziplogs
from .core import Core, PAD_PREFERENCE, larp_binary, picker_rows, use_larp
from .larp_saves import Importer
from .paths import mask_user
from .prepare import PrepareError, Progress
from .runs import RunError


def parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="nativ64-launcher", description="Settings and play runs for the nativ64 port.")
    ap.add_argument("--version", action="version", version=WINDOW_TITLE)
    # Developer options are always shown now; older desktop entries may still pass the flag.
    ap.add_argument("--developer", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--state-json", action="store_true",
                    help="print a read-only JSON snapshot of the current state (for the front-end)")
    ap.add_argument("--game-dir", help="the game folder (default: the parent of the nativ64 checkout)")
    g = ap.add_mutually_exclusive_group()
    g.add_argument("--print-env", action="store_true", help="print the environment of the next run")
    g.add_argument("--play", action="store_true", help="start a play run with the current settings")
    g.add_argument("--prepare", action="store_true",
                   help="translate the shaders without starting the title")
    g.add_argument("--stop", action="store_true", help="send SIGTERM to a prepare, else to the current run's title")
    g.add_argument("--history", action="store_true", help="list past runs")
    g.add_argument("--presets", action="store_true",
                   help="list the presets: yours and the built-in profiles (marked built-in)")
    g.add_argument("--detect-controllers", action="store_true", help="list controller choices for Play")
    ap.add_argument("--show-all-devices", action="store_true", help="include rejected devices with --detect-controllers")
    ap.add_argument("--controller", metavar="KEY", help="save a detected controller key, or auto for Automatic")
    g.add_argument("--list-pads", action="store_true", help="list controllers and the input backend used")
    g.add_argument("--check", action="store_true", help="run the windowless import check with the larp binary")
    g.add_argument("--install-desktop-entry", action="store_true", help="add the launcher to the desktop menu")
    g.add_argument("--zip-logs", nargs="?", const="", metavar="RUN",
                   help="zip a run's logs and the settings for a bug report, the user's name masked, no saves "
                        "(default: the newest run)")
    g.add_argument("--import-saves", nargs="?", const="", metavar="SRC",
                   help="list upstream larp saves, or import from SRC")
    ap.add_argument("--scan-deep", action="store_true", help="with --import-saves: also scan mounted drives")
    ap.add_argument("--dry-run", action="store_true", help="preview a save import without writing")
    ap.add_argument("--config", action="append", metavar="ID", help="native save configuration ID (default: the game's own; ~none for no ID)")
    ap.add_argument("--overwrite", action="store_true", help="replace existing containers when importing")
    ap.add_argument("--load-preset", metavar="NAME",
                    help="load a preset or built-in profile into the settings, as the Settings page's Load "
                         "does (before --card)")
    ap.add_argument("--card", choices=paths.CARDS,
                    help="store the graphics card of the next runs and prepares, as the Settings page does: "
                         "nvidia or amd; config.toml's card_nvidia "
                         "and card_amd name them")
    ap.add_argument("--kill", action="store_true", help="with --stop: SIGKILL instead of SIGTERM")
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
    ap = parser()
    a = ap.parse_args(argv)
    if a.scan_deep and a.import_saves != "":
        ap.error("--scan-deep requires --import-saves without SRC")
    if (a.dry_run or a.overwrite or a.config is not None) and not a.import_saves:
        ap.error("--dry-run, --overwrite and --config require --import-saves SRC")
    stores = a.load_preset is not None or a.card is not None or a.controller is not None
    if a.import_saves is not None and stores:
        ap.error("import saves separately from changing settings")
    action = any([a.print_env, a.play, a.prepare, a.stop, a.history, a.presets, a.check,
                  a.list_pads, a.detect_controllers, a.install_desktop_entry,
                  a.zip_logs is not None, a.import_saves is not None, a.state_json])
    core = core or Core(paths.load(game=a.game_dir))
    if a.state_json:
        import json
        from .state import snapshot
        print(json.dumps(snapshot(core), indent=2, sort_keys=False))
        return 0
    if not action and not stores:
        try:
            from .gui import run_gui
        except ImportError as e:
            if e.name != "PySide6" and not (e.name or "").startswith("PySide6."):
                raise
            print("The launcher window needs PySide6 and Python 3.11 or newer.\n"
                  "Arch/CachyOS: sudo pacman -S pyside6\n"
                  "Fedora: sudo dnf install python3-pyside6\n"
                  "Debian/Ubuntu: sudo apt install python3-pyside6.qtwidgets\n"
                  "Other distributions: python3 -m pip install --user PySide6\n"
                  "./run.sh --help lists the command-line actions, which work without PySide6.", file=err)
            return 1
        return run_gui(core)

    if a.load_preset is not None:
        try:
            core.load_preset(a.load_preset)
        except KeyError:
            print(f"no preset named {a.load_preset!r} (--presets lists them)", file=err)
            return 1
        print(f"preset loaded: {a.load_preset}", file=err)
    if a.card is not None:
        s = core.table.by_id(compose.CARD_ID)
        core.store.set(s.id, a.card)
        print(f"card: {s.choice_for(a.card).label} ({core.paths.card_name(a.card)})", file=err)
    if a.controller is not None:
        if a.controller != "auto":
            code, inventory = core.list_pads(picker=True)
            if code or not any(p.usable and p.key == a.controller for p in picker_rows(inventory, True)):
                print("use a selectable key from --detect-controllers, or auto", file=err)
                return 1
        core.store.set(PAD_PREFERENCE, "" if a.controller == "auto" else a.controller)
    if stores and not action:
        return 0

    if a.import_saves is not None:
        importer = None
        try:
            importer = Importer(core)
            if a.import_saves:
                ok, text = importer.run(Path(a.import_saves), a.dry_run, a.overwrite, a.config)
                print(mask_user(text), file=out)
                return 0 if ok else 1
            print(mask_user(f"Destination: {importer.destination}"), file=out)
            hits = {}
            for walk in ([False, True] if a.scan_deep else [False]):
                for hit in importer.discover(walk, progress=lambda d: print(mask_user(d), file=err)):
                    hits.setdefault(hit.path, hit)
            for hit in sorted(hits.values(), key=lambda h: h.newest, reverse=True):
                print(mask_user(hit.description()), file=out)
            if not hits:
                print("No readable saves found", file=out)
            return 0
        except KeyboardInterrupt:
            return 130
        except (OSError, ValueError, RunError) as e:
            if a.import_saves and importer is not None:
                print(mask_user(f"Destination: {importer.destination}"), file=err)
            print(mask_user(str(e)), file=err)
            return 1
    if a.install_desktop_entry:
        print(desktop.install(core.paths), file=out)
        return 0
    if a.print_env:
        c = core.compose().for_base(os.environ)
        try:
            use_larp(c, *larp_binary(core.paths, c))
            if not c.errors:
                c.ensure_preload_link()  # The printed environment can be used as-is.
        except (RunError, OSError) as e:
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
        for w in core.compose().warnings:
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
            core.prepare()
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
    if a.detect_controllers:
        code, text = core.list_pads(picker=True)
        if code:
            print(mask_user(text), file=err)
            return 1
        rows = picker_rows(text, a.show_all_devices)
        for pad in rows:
            print(f"{pad.label}\t{pad.key}" if pad.usable else pad.label, file=out)
        if not rows:
            print("No controllers found.", file=out)
        return 0
    if a.list_pads:
        code, text = core.list_pads()
        print(mask_user(text.rstrip()), file=out)
        return 0 if code == 0 else 1
    if a.check:
        code, text = core.check()
        out.write(mask_user(text))
        print(f"check: exit {code}", file=out)
        return 0 if code == 0 else 1
    return 0
