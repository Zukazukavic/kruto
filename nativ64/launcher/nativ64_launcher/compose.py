"""The environment of a run.

Order (a later step wins): the table's defaults, the known settings in
victory-settings.txt (an empty value unsets), the launcher's own
choices, the fixed run variables (host binary, vkd3d-proton, timeout), the frame
captures, then the extra VAR=value line. The input variables are always unset.

The Graphics card setting ("nvidia", the default, or "amd") gives NATIV64_GPU, the part of the
card's Vulkan name config.toml names for it, and the driver's shader cache variables: NVIDIA's
`__GL_SHADER_DISK_CACHE_*` or Mesa's `MESA_SHADER_CACHE_*`, in a folder of the title's own.
With NVIDIA the environment is what it was before the setting. With AMD the run also gets what
the 2026-12-01 runs on that card used (branch amd-target-bringup, targets.py): Mesa's radv manifest as the only Vulkan driver, NVIDIA's layers off,
DRI_PRIME on the card, and no NVPRESENT_* or __GL_* variable from the settings. The extra line
still wins.
"""

from __future__ import annotations

import re
import shlex
from dataclasses import dataclass, field, replace
from pathlib import Path

from . import WINDOW_TITLE, cards
from .paths import CARDS, Paths
from .settings import Table

INPUT_VARS = ("NATIV64_INPUT_SCRIPT", "NATIV64_INPUT_SOCKET")
# larp-gpu does not implement the alternate layout in nativ64-larp/src/xg.rs.
LARP_UNSET = ("VICTORY_XG_CONSOLE_DEFAULTS",)
# win32-linux::setting checks VICTORY_{name} if LARP_{name} is absent.
SHIM_LIBRARY_OVERRIDES = ("VICTORY_DXGI_LIBRARY", "VICTORY_DXCOMPILER")
RUN_DIR = "<run dir>"
# The Graphics card setting's id and values (switches.toml).
CARD_ID = "card"
NVIDIA, AMD = CARDS
# run-native.sh's NATIV64_GPU when none is given.
RUN_NATIVE_GPU = "RTX 5090"
NAME = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


def captures(run_dir: str) -> list[tuple[str, str]]:
    return [
        ("LARP_CAPTURE", f"{run_dir}/frames"),
        ("LARP_CAPTURE_WORLD", "1"),
        ("LARP_CAPTURE_BEFORE_WORLD", "0"),
        ("LARP_CAPTURE_WORLD_EVERY", "64"),
        ("LARP_CAPTURE_FRAMES", "150,300,600,1200"),
    ]


def parse_extra(text: str) -> tuple[list[tuple[str, str | None]], list[str]]:
    """The extra line: VAR=value words and `-u VAR` pairs. Returns (items, errors);
    a None value means unset."""
    try:
        words = shlex.split(text)
    except ValueError as e:
        return [], [f"extra line: {e}"]
    items: list[tuple[str, str | None]] = []
    errors = []
    i = 0
    while i < len(words):
        w = words[i]
        if w == "-u" and i + 1 < len(words) and NAME.match(words[i + 1]):
            items.append((words[i + 1], None))
            i += 2
            continue
        k, eq, v = w.partition("=")
        if eq and NAME.match(k):
            items.append((k, v))
        else:
            errors.append(f"extra line: {w!r} is not VAR=value")
        i += 1
    return items, errors


@dataclass
class Composed:
    set: dict[str, str] = field(default_factory=dict)
    unset: list[str] = field(default_factory=list)
    source: dict[str, str] = field(default_factory=dict)
    vkd3d_prefix: str = "prefix-player"
    hang_watch: bool = False
    errors: list[str] = field(default_factory=list)
    notes: list[str] = field(default_factory=list)
    header: list[str] = field(default_factory=list)  # more comment lines for run.env
    card: str = NVIDIA  # the Graphics card setting
    run_dir: str = RUN_DIR
    warnings: list[str] = field(default_factory=list)

    def for_base(self, base: dict) -> Composed:
        """Resolve the native upscaler's vkd3d requirement against the child's base."""
        def effective(key: str, default: str) -> str:
            return self.set.get(key, default if key in self.unset else base.get(key, default))

        # preinit supplies off only when absent. larp probes DLSS for an
        # automatic selection, FSR for fsr, fsr4 or 2, and neither for own or DittoSR.
        if effective("LARP_UPSCALER", "off").strip().lower() in {"off", "0", "dittosr", "3"}:
            return self
        key = "VKD3D_CONFIG"
        config = effective(key, "")
        if "no_descriptor_heap" in (flag.strip() for flag in config.split(",")):
            return self
        value = f"{config},no_descriptor_heap" if config else "no_descriptor_heap"
        return replace(self, set={**self.set, key: value}, source={**self.source, key: "upscaler"},
                       unset=[k for k in self.unset if k != key])

    def environ(self, base: dict) -> dict:
        resolved = self.for_base(base)
        env = dict(base)
        for k in resolved.unset:
            env.pop(k, None)
        env.update(resolved.set)
        return env

    def lines(self) -> list[str]:
        return [f"-u {k}" for k in self.unset] + [f"{k}={v}" for k, v in self.set.items()]


DRIVER_CACHE_BYTES = 16 * 1024 ** 3
# The variables that name a driver cache's folder (the first of driver_cache's list).
DRIVER_CACHE_DIRS = ("__GL_SHADER_DISK_CACHE_PATH", "MESA_SHADER_CACHE_DIR")


def driver_cache(state: Path, card: str = NVIDIA) -> list[tuple[str, str]]:
    """The variables that give a run and a prepare the title's own shader cache of the card's
    driver, 16 GiB, the folder first. NVIDIA: `larp-cache/nvidia-glcache`, no cleanup.
    AMD (Mesa): `larp-cache/mesa-cache`. Other drivers ignore them."""
    if card == AMD:
        return [("MESA_SHADER_CACHE_DIR", str(state / "larp-cache" / "mesa-cache")),
                ("MESA_SHADER_CACHE_MAX_SIZE", f"{DRIVER_CACHE_BYTES // 1024 ** 3}G")]
    return [("__GL_SHADER_DISK_CACHE_PATH", str(state / "larp-cache" / "nvidia-glcache")),
            ("__GL_SHADER_DISK_CACHE_SIZE", str(DRIVER_CACHE_BYTES)),
            ("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1")]


# NVIDIA's driver variables, unset with the AMD card.
NVIDIA_PREFIXES = ("NVPRESENT_", "__GL_")
# The loader's layers of NVIDIA's driver, off with the AMD card.
NVIDIA_LAYERS = "VK_LAYER_NV_*,VK_LAYER_NVIDIA_*"


def amd_card(paths: Paths) -> tuple[list[tuple[str, str]], list[str]]:
    """The AMD card's device variables (after the driver's cache), and notes on what was not
    found: the radv manifest names the only Vulkan driver, NVIDIA's layers are off, and DRI_PRIME
    picks the card (config.toml's card_amd_pci, else the one AMD render node whose pci.ids name
    holds the card's name)."""
    name = paths.card_name(AMD)
    out, notes = [], []
    icd = cards.radeon_icd(paths.icd_dir)
    if icd:
        out += [("VK_DRIVER_FILES", str(icd)), ("VK_ICD_FILENAMES", str(icd))]
    else:
        notes.append(f"AMD card: no Mesa radv manifest (radeon_icd*.json) in {paths.icd_dir}; "
                     "VK_DRIVER_FILES and VK_ICD_FILENAMES not set")
    out.append(("VK_LOADER_LAYERS_DISABLE", NVIDIA_LAYERS))
    if paths.card_amd_pci:
        out.append(("DRI_PRIME", cards.dri_prime(paths.card_amd_pci)))
    else:
        found = cards.amd_cards(paths.drm, paths.pci_ids, name)
        if len(found) == 1:
            out.append(("DRI_PRIME", cards.dri_prime(found[0])))
        else:
            notes.append(f"AMD card: {len(found)} AMD cards named {name!r} found, not one; DRI_PRIME not set "
                         "(card_amd_pci in config.toml names the card)")
    return out, notes


def make_driver_cache(env: dict[str, str]) -> None:
    """Makes the folder `__GL_SHADER_DISK_CACHE_PATH` or `MESA_SHADER_CACHE_DIR` names, if
    the environment has one."""
    for var in DRIVER_CACHE_DIRS:
        path = env.get(var)
        if path:
            try:
                Path(path).mkdir(parents=True, exist_ok=True)
            except OSError:
                pass  # the driver then keeps no cache; the run goes on


def compose(paths: Paths, table: Table, file_lines: dict[str, str], values: dict[str, str],
            extra: str, run_dir: str = RUN_DIR) -> Composed:
    c = Composed(run_dir=run_dir)
    unset: list[str] = list(INPUT_VARS)

    def put(k: str, v: str, src: str) -> None:
        c.set.pop(k, None)
        c.set[k] = v
        c.source[k] = src

    def drop(k: str, src: str) -> None:
        c.set.pop(k, None)
        c.source[k] = src
        unset.append(k)

    for s in table.switches:
        # preinit supplies Off if absent. Do not mask an inherited caller choice.
        if s.var == "LARP_UPSCALER":
            continue
        if s.apply == "env" and s.var and s.default:
            put(s.var, s.default, "default")

    # Keep retired keys on disk, but do not pass them to the runner. Read the XG
    # override too so the layout guard below can explain why it was dropped.
    for k, v in file_lines.items():
        known = table.by_var(k)
        if not (known and known.in_victory_file) and k not in LARP_UNSET and k not in SHIM_LIBRARY_OVERRIDES:
            continue
        if v:
            put(k, v, "settings file")
        else:
            drop(k, "settings file")

    # The launcher's own choices.
    for s in table.switches:
        value = values.get(s.id, s.default)
        if s.apply == "vkd3d-prefix":
            c.vkd3d_prefix = value or s.default
        elif s.apply == "hang-watch":
            c.hang_watch = value == "on"
        elif s.apply == "card":
            if value in CARDS:
                c.card = value
            else:
                c.notes.append(f"{s.label}: {value!r} is not a card the launcher knows; NVIDIA's is used")
        elif s.apply == "env" and s.var and not s.in_victory_file and value != s.default:
            if value:
                put(s.var, value, "launcher")
            else:
                drop(s.var, "launcher")

    # The run's fixed variables (they came after the settings file in play-run.sh too).
    lib = paths.vkd3d / c.vkd3d_prefix / "lib"
    put("LD_PRELOAD", f"{lib}/libvkd3d-proton-d3d12core.so {lib}/libvkd3d-proton-d3d12.so", "fixed")
    put("NATIV64_RUN", str(paths.larp_binary), "engine")
    put("NATIV64_D3D12", "larp", "engine")
    # The card's variables: "fixed" with NVIDIA, as before the setting, "card" with AMD.
    card_src = "fixed" if c.card == NVIDIA else "card"
    put("NATIV64_GPU", paths.card_name(c.card), card_src)
    put("NATIV64_WINDOW_TITLE", WINDOW_TITLE, "fixed")
    put("NATIV64_TIMEOUT", "0", "fixed")
    # The driver's shader cache, in a folder of the title's own. In NVIDIA's default folder
    # every program that starts applies its own size limit to all of it and removes what is
    # over (2026-11-30: the title's 1 GB was gone at the next start, and the run after it
    # compiled 3,900 pipelines while the opening played: two minutes of dropped draws).
    for k, v in driver_cache(paths.state, c.card):
        put(k, v, "engine" if k in DRIVER_CACHE_DIRS else card_src)
    if c.card == AMD:
        found, notes = amd_card(paths)
        for k, v in found:
            put(k, v, card_src)
        c.notes += notes
        # NVIDIA's driver variables the settings would set; the extra line may still set them.
        for k in [k for k in c.set if k.startswith(NVIDIA_PREFIXES)]:
            c.notes.append(f"AMD card: {k}={c.set[k]} is for NVIDIA's driver; unset with this card")
            drop(k, "card")
    items, errors = parse_extra(extra)
    c.errors += errors
    try:
        cap = table.by_id("captures")
        if values.get(cap.id, cap.default) == "on":
            for k, v in captures(run_dir):
                put(k, v, "captures")
    except KeyError:
        pass

    for k, v in items:
        if k in INPUT_VARS:
            c.notes.append(f"{k} is always unset for a run (manual input only); ignored")
            continue
        if k == "NATIV64_D3D12" and v is not None and v != "larp":
            c.warnings.append(f"{k}={v} ignored: the runner only accepts larp")
            continue
        if v is None:
            drop(k, "extra")
        else:
            put(k, v, "extra")
    gpu = c.set.get("NATIV64_GPU", RUN_NATIVE_GPU)  # unset: run-native.sh's
    if c.source.get("NATIV64_GPU") == "extra" and gpu != paths.card_name(c.card):
        c.notes.append(f"NATIV64_GPU={gpu} from the extra line picks the card; the driver's cache variables "
                       f"still follow the Graphics card setting ({c.card})")

    for k in LARP_UNSET:
        if k in c.set:
            c.warnings.append(f"larp: {k}={c.set[k]} ignored to keep XG and renderer texture layouts in sync")
        drop(k, "engine")

    for k in INPUT_VARS:
        c.set.pop(k, None)
        c.source[k] = "fixed"
    seen: list[str] = []
    for k in unset:
        if k not in c.set and k not in seen:
            seen.append(k)
    c.unset = seen
    return c.for_base({})


def defaults(paths: Paths, table: Table, run_dir: str = RUN_DIR) -> Composed:
    return compose(paths, table, {}, {s.id: s.default for s in table.switches}, "", run_dir)


def differences(now: Composed, base: Composed) -> list[str]:
    """What `now` does that `base` does not, one line each, with where it comes from."""
    out = []
    now_set, base_set = now.set, base.set
    for k, v in now_set.items():
        if base_set.get(k) != v:
            out.append(f"{k}={v}    [{now.source.get(k, '?')}]")
    for k in now.unset:
        if k not in base.unset:
            was = f" (default {k}={base_set[k]})" if k in base_set else ""
            out.append(f"-u {k}{was}    [{now.source.get(k, '?')}]")
    for k in base_set:
        if k not in now_set and k not in now.unset:
            out.append(f"{k} not set (default {k}={base_set[k]})")
    if now.vkd3d_prefix != base.vkd3d_prefix:
        out.append(f"vkd3d-proton from {now.vkd3d_prefix} (default {base.vkd3d_prefix})")
    if now.hang_watch != base.hang_watch:
        out.append("hang watcher " + ("on" if now.hang_watch else "off"))
    return out
