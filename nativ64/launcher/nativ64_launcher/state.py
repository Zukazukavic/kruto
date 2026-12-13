"""A read-only JSON snapshot of the launcher's state.

This is the bridge the Flutter front-end reads: one process, one JSON document, no side
effects. It reads exactly what the Python window reads and changes nothing, so the front-end
can poll it to render the current settings, the detected hardware, the current run, history,
presets, the VRAM estimate and the prepare status without touching the backend's logic.

The actions that change state (play, prepare, stop, save/load presets, card, controller,
imports) stay the Python CLI's own; the front-end calls them through ``cli.py`` as before.
"""

from __future__ import annotations

import time

from . import compose as comp
from . import history, vram
from .core import Core
from .settings import ENGINES


def _switches(core: Core) -> list[dict]:
    """Every switch, with its current value and the choices to offer."""
    values = core.store.values()
    out = []
    for s in core.table.switches:
        out.append({
            "id": s.id,
            "var": s.var,
            "group": s.group,
            "page": s.page,
            "section": s.section,
            "label": s.label,
            "description": s.description,
            "default": s.default,
            "value": values.get(s.id, s.default),
            "choices": [{"value": c.value, "label": c.label, "aliases": list(c.aliases)}
                        for c in s.choices],
            "experiment": s.experiment,
            "apply": s.apply,
            "free": s.free,
            "engines": list(s.engines),
        })
    return out


def _presets(core: Core) -> list[dict]:
    presets = core.presets
    names = presets.names()
    out = []
    for name in names:
        builtin = presets.is_builtin(name)
        profile = presets.profiles().get(name)
        out.append({
            "name": name,
            "builtin": builtin,
            "engine": profile.engine if profile else ENGINES[0],
            "played": bool(profile.played) if profile else False,
        })
    return out


def _run(rec) -> dict | None:
    if rec is None:
        return None
    return {
        "dir": rec.dir,
        "name": rec.name,
        "wrapper_pid": rec.wrapper_pid,
        "started": rec.started,
        "running": core_running(rec),
        "log": str(rec.log),
    }


def core_running(rec) -> bool:
    """Whether the run's title is still up (mirrors RunRecord.running's probe)."""
    from . import procs
    return procs.alive(rec.wrapper_pid, rec.wrapper_start) or bool(procs.titles(rec.name))


def _history(core: Core, limit: int = 12) -> list[dict]:
    cur = core.current_run()
    runs = history.load_all(core.paths.state, core.cache, cur.dir if cur else None)
    out = []
    for r in runs[:limit]:
        s = r.summary or {}
        out.append({
            "dir": str(r.dir),
            "name": r.dir.name,
            "start": r.start,
            "length": r.length,
            "running": r.running,
            "exit": r.exit,
            "summary": s,
        })
    return out


def _prepare(core: Core) -> dict:
    prep = core.preparer
    return {
        "running": prep.running(),
        "ours": prep.ours(),
        "log": str(prep.log),
        "stamp": str(prep.stamp),
        "engine": prep.engine(),
    }


def _pads(core: Core) -> dict:
    code, text = core.list_pads()
    return {"code": code, "text": text.rstrip()}


def snapshot(core: Core) -> dict:
    """The full read-only state the front-end renders."""
    values = core.store.values()
    engine = core.engine
    composed = core.compose()
    try:
        est = vram.estimate_gb(values, engine)
    except Exception:
        est = None
    avail = vram.available_gb(core.paths, values.get("card", ""))
    try:
        warn = vram.warning(est, avail)
    except Exception:
        warn = ""
    detected = core.paths.detected
    return {
        "version": __import__("nativ64_launcher").__version__,
        "engine": engine,
        "engine_available": core.engine_available(engine)[0],
        "engine_note": core.engine_note(),
        "card": core.card(),
        "card_status": core.card_status(composed),
        "card_choices": core.paths.detected.sole_vendor() or "nvidia",
        "nvidia_present": core.nvidia_present(),
        "detected": [
            {"vendor": d.vendor, "address": d.address, "render": d.render,
             "pci_name": d.pci_name, "model": d.model, "integrated": d.integrated,
             "vram_gb": round(d.vram / 2 ** 30, 2) if d.vram else None}
            for d in detected.devices
        ],
        "switches": _switches(core),
        "groups": [{"id": g, "label": lab} for g, lab in core.table.groups],
        "pages": [{"id": p, "label": lab} for p, lab in core.table.pages],
        "presets": _presets(core),
        "extra": core.store.extra(),
        "vram": {"estimate": est, "available": avail, "warning": warn},
        "current_run": _run(core.current_run()),
        "history": _history(core),
        "prepare": _prepare(core),
        "pads": _pads(core),
        "differences": core.differences(composed),
        "game_ok": core.title_files()[0],
        "game_dir": str(core.paths.game),
        "checked_at": time.time(),
    }
