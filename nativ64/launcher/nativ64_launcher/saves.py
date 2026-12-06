"""The save folder ($XDG_DATA_HOME/nativ64): listing, backups and restore.

Nothing here writes into the save folder except restore(), which first backs up what
is there. Backups live in the save folder's backups/ subfolder."""

from __future__ import annotations

import os
import shutil
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable

BACKUPS = "backups"


@dataclass
class Entry:
    path: str  # relative to the save folder
    size: int
    mtime: float
    is_dir: bool


def _skip(name: str) -> bool:
    return name == BACKUPS or name.startswith(".restore-")


def listing(root: Path) -> list[Entry]:
    out: list[Entry] = []
    if not root.is_dir():
        return out
    for dirpath, dirnames, filenames in os.walk(root):
        rel = os.path.relpath(dirpath, root)
        if rel == ".":
            dirnames[:] = [d for d in dirnames if not _skip(d)]
        dirnames.sort()
        for name in sorted(dirnames) + sorted(filenames):
            p = os.path.join(dirpath, name)
            try:
                st = os.lstat(p)
            except OSError:
                continue
            is_dir = name in dirnames
            if rel == "." and _skip(name):
                continue
            out.append(Entry(os.path.normpath(os.path.join(rel, name)), 0 if is_dir else st.st_size,
                             st.st_mtime, is_dir))
    return out


def top_items(root: Path) -> list[Path]:
    if not root.is_dir():
        return []
    return sorted(p for p in root.iterdir() if not _skip(p.name))


def tree_size(p: Path) -> int:
    if p.is_file():
        return p.stat().st_size
    total = 0
    for dirpath, _, files in os.walk(p):
        for f in files:
            try:
                total += os.lstat(os.path.join(dirpath, f)).st_size
            except OSError:
                pass
    return total


def backup(root: Path, backups: Path, label: str = "") -> Path:
    """Copies the save folder (without backups/) into backups/<time>[-label]/."""
    items = top_items(root)
    if not items:
        raise FileNotFoundError(f"nothing to back up in {root}")
    backups.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y-%m-%d_%H-%M-%S")
    name = stamp + (f"-{label}" if label else "")
    final = backups / name
    n = 2
    while final.exists():
        final = backups / f"{name}-{n}"
        n += 1
    tmp = backups / f".partial-{final.name}"
    if tmp.exists():
        shutil.rmtree(tmp)
    tmp.mkdir()
    try:
        for item in items:
            if item.is_dir() and not item.is_symlink():
                shutil.copytree(item, tmp / item.name, symlinks=True)
            else:
                shutil.copy2(item, tmp / item.name, follow_symlinks=False)
        os.rename(tmp, final)
    except BaseException:
        shutil.rmtree(tmp, ignore_errors=True)
        raise
    return final


def list_backups(backups: Path) -> list[tuple[Path, int, float]]:
    if not backups.is_dir():
        return []
    out = [(p, tree_size(p), p.stat().st_mtime) for p in backups.iterdir()
           if p.is_dir() and not p.name.startswith(".")]
    return sorted(out, key=lambda t: t[0].name, reverse=True)


class RestoreRefused(Exception):
    pass


def restore(root: Path, backups: Path, chosen: Path, title_up: Callable[[], bool]) -> Path | None:
    """Puts a backup back. Refused while a run is up. Backs up the current saves first
    (returns that backup, None if there was nothing to back up)."""
    if title_up():
        raise RestoreRefused("a run is up: restore only with no run")
    chosen = chosen.resolve()
    if chosen.parent != backups.resolve() or not chosen.is_dir():
        raise RestoreRefused(f"not a backup in {backups}: {chosen}")
    items = sorted(chosen.iterdir())
    if not items:
        raise RestoreRefused("that backup is empty")
    before = backup(root, backups, "before-restore") if top_items(root) else None
    stamp = str(int(time.time() * 1000))
    new, old = root / f".restore-new-{stamp}", root / f".restore-old-{stamp}"
    shutil.copytree(chosen, new, symlinks=True)
    old.mkdir()
    try:
        for item in top_items(root):
            os.rename(item, old / item.name)
        for item in sorted(new.iterdir()):
            os.rename(item, root / item.name)
    except BaseException:
        # Put back what was moved away.
        for item in old.iterdir():
            if not (root / item.name).exists():
                os.rename(item, root / item.name)
        raise
    shutil.rmtree(old)
    new.rmdir()
    return before
