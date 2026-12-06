"""Processes, read from /proc (no pgrep, no psutil)."""

from __future__ import annotations

import os
from dataclasses import dataclass

TITLE = "nativ64-run"


@dataclass
class Proc:
    pid: int
    comm: str
    state: str
    ppid: int
    sid: int
    start: int  # clock ticks after boot


def read(pid: int) -> Proc | None:
    try:
        with open(f"/proc/{pid}/stat", "rb") as f:
            raw = f.read().decode("utf-8", "replace")
    except OSError:
        return None
    left, right = raw.find("("), raw.rfind(")")
    if left < 0 or right < 0:
        return None
    comm = raw[left + 1:right]
    rest = raw[right + 2:].split()
    try:
        return Proc(pid, comm, rest[0], int(rest[1]), int(rest[3]), int(rest[19]))
    except (IndexError, ValueError):
        return None


def all_procs() -> list[Proc]:
    out = []
    for name in os.listdir("/proc"):
        if name.isdigit():
            p = read(int(name))
            if p:
                out.append(p)
    return out


def cmdline(pid: int) -> list[str]:
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            raw = f.read()
    except OSError:
        return []
    return [w.decode("utf-8", "replace") for w in raw.split(b"\0") if w]


def args_of(cmd: list[str]) -> list[str]:
    """The program's own words: a script run by its interpreter has the interpreter first."""
    if len(cmd) > 1 and os.path.basename(cmd[0]).startswith("python"):
        return cmd[1:]
    return cmd


def is_prepare(cmd: list[str]) -> bool:
    """`nativ64-run --prepare`: a prepare's own process, not one of its children."""
    return "--prepare" in cmd[1:2]


def is_prepare_any(cmd: list[str]) -> bool:
    """A prepare or one of its children (`--prepare-child`): never a title."""
    return bool(cmd[1:2]) and cmd[1] in ("--prepare", "--prepare-child")


def named(name: str = TITLE) -> list[Proc]:
    """Live processes of that name (as `pgrep <name>` matches the 15-character name)."""
    return [p for p in all_procs() if p.comm == name[:15] and p.state not in ("Z", "X")]


def alive(pid: int, start: int | None = None) -> bool:
    """Whether pid is a live process (and the same one, if its start time is given)."""
    p = read(pid)
    return p is not None and p.state not in ("Z", "X") and (start is None or p.start == start)


def titles(name: str = TITLE) -> list[Proc]:
    """Live processes of that name that are titles, not prepares."""
    return [p for p in named(name) if not is_prepare_any(args_of(cmdline(p.pid)))]


def descendants_named(root_pid: int, root_start: int, name: str = TITLE) -> list[Proc]:
    """The processes of that name started under root_pid: in its session, or below it."""
    procs = all_procs()
    by_pid = {p.pid: p for p in procs}
    out = []
    for p in procs:
        if p.comm != name[:15] or p.state in ("Z", "X") or p.start < root_start:
            continue
        if p.sid == root_pid:
            out.append(p)
            continue
        q, hops = p, 0
        while q and q.ppid > 1 and hops < 64:
            if q.ppid == root_pid:
                out.append(p)
                break
            q, hops = by_pid.get(q.ppid), hops + 1
    return out
