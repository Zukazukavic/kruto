"""`nativ64-launcher --zip-logs [RUN]`: one run's logs in a zip to attach to a bug report, with
the user's name masked as the launcher shows paths (`paths.mask_user`). The port of larp's
`larp zip-logs`, for the launcher's run folders.

What goes in: the run folder's own files of the kinds a run writes as text (title.log,
run.env, watch.log, stacks-N.txt, crumbs-*.txt, bcpack-requests.tsv, amdgpu.jsonl and the
like), not its subfolders (frames/, shots/: pictures), and the launcher's settings file
(victory-settings.txt). Never a save: nothing is read from the save folder, a file that
lies there (through a link) is left out, and links are not followed."""

from __future__ import annotations

import os
import zipfile
from pathlib import Path

from .history import run_dirs
from .paths import Paths, mask_user

KINDS = (".log", ".txt", ".env", ".tsv", ".jsonl")


class ZipError(Exception):
    pass


def pick_run(state: Path, which: str = "") -> Path:
    """The run folder `which` names (a folder name under the state folder, or a path); the
    newest run with nothing named."""
    if not which:
        runs = run_dirs(state)
        if not runs:
            raise ZipError(f"no run folder in {state}")
        return runs[0]
    d = Path(which).expanduser()
    if not d.is_absolute() and not d.exists():
        d = state / which
    if not (d / "title.log").is_file():
        raise ZipError(f"{which}: not a run folder (no title.log)")
    return d


def _inside(path: Path, folder: Path) -> bool:
    try:
        path.resolve().relative_to(folder.resolve())
        return True
    except ValueError:
        return False


def members(run: Path, paths: Paths) -> list[tuple[str, Path]]:
    """(name in the zip, file) of what goes in, in order."""
    found: list[tuple[str, Path]] = []
    for f in sorted(run.iterdir()):
        if f.is_symlink() or not f.is_file() or f.suffix not in KINDS:
            continue
        found.append((f"{run.name}/{f.name}", f))
    settings = paths.victory_settings
    if settings.is_file() and not settings.is_symlink():
        found.append((f"settings/{settings.name}", settings))
    return [(name, f) for name, f in found if not _inside(f, paths.saves)]


def masked(data: bytes, home: Path) -> bytes:
    """`data` with the home folder and the user's name masked; other bytes as they were."""
    text = data.decode("utf-8", "surrogateescape")
    return mask_user(text, home).encode("utf-8", "surrogateescape")


def write(paths: Paths, which: str = "", dest: Path | None = None) -> tuple[Path, list[tuple[str, int]]]:
    """Zips the run `which` names (the newest by default) into `dest` (default: <run name>-logs.zip
    in the state folder); the zip and what is in it (name, bytes)."""
    run = pick_run(paths.state, which)
    dest = dest or paths.state / f"{run.name}-logs.zip"
    put: list[tuple[str, int]] = []
    tmp = dest.with_name(dest.name + f".{os.getpid()}.part")
    try:
        with zipfile.ZipFile(tmp, "w", compression=zipfile.ZIP_DEFLATED) as z:
            for name, f in members(run, paths):
                try:
                    data = masked(f.read_bytes(), paths.home)
                except OSError:
                    continue
                z.writestr(name, data)
                put.append((name, len(data)))
        os.replace(tmp, dest)
    finally:
        tmp.unlink(missing_ok=True)
    return dest, put
