"""The graphics engine of a run: Direct3D 12 over vkd3d-proton on the larp base (the default)
or native Vulkan. The old base's Direct3D 12 engine was removed on 2026-12-06.

The choice is the NATIV64_VICTORY_HOST switch of the table ("larp" or "vulkan").
Only a nativ64-run built with the direct-vulkan feature has the native Vulkan engine, and a
binary names its engines with `nativ64-run --renderer-hosts`, one per line. For a Native
Vulkan run this module finds such a binary, says why a prepare is skipped, and names the
settings that engine ignores.

The larp base is a later generation of the renderer, in a binary of its own
(target/larp, the loader's `larp` feature; the two bases cannot be in one binary). compose.py
puts its binary, NATIV64_D3D12=larp and its driver cache in the run's environment; this
module checks that the binary is there and names the old base's switches it ignores.
"""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

from .compose import AMD, ENGINE_VAR, INPUT_VARS, LARP, VULKAN, Composed
from .paths import Paths

VAR = ENGINE_VAR
PROBE_SECONDS = 10
RUN = Path("release") / "nativ64-run"

# From vk/merge-2026-11-30-report.md, "A first title run". Run in the direct Vulkan checkout.
BUILD = ("cargo --config crates/nativ64-victory/linux-direct-vulkan.toml build --offline --locked --release "
         "-p nativ64-loader --bin nativ64-run --features victory-diagnostics,direct-vulkan --target-dir target/vk")

PREPARE_SKIPPED = "Prepare skipped: the Native Vulkan engine has no prepare step yet."

# Settings the native Vulkan engine refuses, or that the merge report says to leave off with it
# (vk/merge-2026-11-30-report.md). A run with one of them set still starts; the switch is ignored.
# All but VICTORY_BVH_BUILDER were the removed Direct3D 12 engine's alone, and the Settings page
# no longer offers them; victory-settings.txt or the extra line can still set them.
IGNORED = (
    ("VICTORY_NATIVE_RT", "hardware ray tracing is ignored by this engine"),
    ("VICTORY_BVH_SIZE_ANSWER", "the ray tracing builder's size answers are ignored by this engine"),
    ("VICTORY_BVH_BUILDER", "the title's ray tracing has not been tried with this engine; leave it off"),
    ("VICTORY_PORT_DESCRIPTORS", "the descriptor store patch is refused by this engine"),
    ("VICTORY_PORT_COPIES", "the descriptor copy patch is refused by this engine"),
)


# The larp base. Its build command, run in the launcher's checkout.
LARP_BUILD = ("cargo --config crates/nativ64-larp/linux-native-larp.toml build --locked --offline --release "
              "-p nativ64-loader --bin nativ64-run --features larp --target-dir target/larp")
LARP_LABEL = "Direct3D 12 over vkd3d-proton, larp base (experimental)"
LARP_NOT_YET = ("larp base (experimental): a later generation of the renderer; "
                "first played on 2026-12-06.")
# The old base's names the larp base still reads: the write-watch modules it shares with
# that base, the DSP and the refresh check. Every other VICTORY_* switch is ignored by it.
LARP_READS = frozenset({
    "NATIV64_VICTORY_DECOMMIT", "NATIV64_VICTORY_TOUCH_VIEWS", "NATIV64_VICTORY_KEEP_MARKS",
    "NATIV64_VICTORY_TOUCH_KEEP", "NATIV64_VICTORY_ALIAS_WATCH", "NATIV64_VICTORY_REMAP_CREDIT",
    "NATIV64_VICTORY_FAILED_ASK", "NATIV64_VICTORY_ALIAS_SPLIT", "NATIV64_VICTORY_ALIAS_SPLIT_CHECK",
    "VICTORY_REFRESH_CHECK", "VICTORY_DSP_CONVOLVE", "VICTORY_DSP_GAIN",
})
# Where a choice of the user's comes from (compose.py's sources); the rest are the played
# set, the table's defaults, the frame captures and the fixed variables.
USER_SOURCES = ("launcher", "settings file", "settings file (not in the launcher)", "extra")
# More ignored switches of the user's than this are named on one line.
ONE_BY_ONE = 5
# The Graphics card setting at AMD (compose.py) with the Native Vulkan engine. larp was played
# on the AMD card on 2026-12-06; the Vulkan engine has drawn no title frame on any card.
AMD_NEVER = ("AMD card ({name}): never played with this engine; on this card only larp has been "
             "played (2026-12-06).")


# The Cheats switch: read only by the larp base's binary (nativ64-larp `hooks::install`).
CHEATS = "NATIV64_CHEATS"
CHEATS_ELSEWHERE = "Cheats: on, but only the larp engine has the Cheats page; this engine ignores it."


class EngineError(Exception):
    pass


def vulkan(composed: Composed) -> bool:
    return composed.set.get(VAR) == VULKAN


def larp(composed: Composed) -> bool:
    return composed.set.get(VAR) == LARP


def base(composed: Composed) -> str:
    """The renderer base the run uses: its caches are `<base>-cache`."""
    return LARP if larp(composed) else "victory"


def warnings(composed: Composed) -> list[str]:
    """Native Vulkan: one line for each set switch it ignores. larp: that it is experimental,
    then the old base's switches it ignores. Then, with the Cheats switch on and another
    engine than larp, that it is ignored. Then, with the AMD card and the Native Vulkan engine,
    that it was never played there."""
    out = []
    if vulkan(composed):
        out = [f"Native Vulkan: {why} ({var}={composed.set[var]})"
               for var, why in IGNORED if composed.set.get(var, "") not in ("", "0")]
    elif larp(composed):
        out = larp_warnings(composed)
    if composed.set.get(CHEATS) == "1" and not larp(composed):
        out.append(CHEATS_ELSEWHERE)
    if composed.card == AMD and vulkan(composed):
        out.append(AMD_NEVER.format(name=composed.set.get("NATIV64_GPU", "not set")))
    return out


def larp_warnings(composed: Composed) -> list[str]:
    out = [LARP_NOT_YET]
    for line in composed.dropped:
        out.append(f"larp base: {line.partition('=')[0]} is always unset with this base ({line} ignored)")
    mine, others = [], []
    for k, v in composed.set.items():
        if not k.startswith("VICTORY_") or k in LARP_READS:
            continue
        if composed.source.get(k) in USER_SOURCES:
            mine.append((k, v))
        else:
            others.append(k)
    if len(mine) <= ONE_BY_ONE:
        out += [f"larp base: {k}={v} is a switch of the old base; this base ignores it" for k, v in mine]
    else:
        out.append(f"larp base: {len(mine)} switches you set are the old base's; this base ignores them: "
                   + ", ".join(k for k, _ in mine))
    if others:
        out.append(f"larp base: {len(others)} {'other ' if mine else ''}VICTORY_* switches of the played set, "
                   "the defaults and the frame captures are the old base's; this base ignores them, "
                   "and none of the old base's title patches run")
    return out


def larp_binary(paths: Paths, composed: Composed) -> tuple[Path, str]:
    """The larp base's nativ64-run, and where it comes from. A NATIV64_RUN in the extra line
    is the user's own pick. Raises EngineError, with the build command, if it is missing."""
    if composed.source.get("NATIV64_RUN") == "extra":
        path, why = Path(composed.set["NATIV64_RUN"]), "NATIV64_RUN in the extra line"
    else:
        path, why = paths.larp_binary, "target/larp of the launcher's checkout"
    if path.is_file() and os.access(path, os.X_OK):
        return path, why
    no = "not executable" if path.is_file() else "not there"
    raise EngineError(
        f"The larp base needs a nativ64-run built with the larp feature: {path} ({why}) is {no}.\n"
        f"Build it in {paths.repo} with\n  {LARP_BUILD}\n"
        'See docs/launcher.md, "Graphics engine".')


def prepare_skipped(composed: Composed) -> str | None:
    return PREPARE_SKIPPED if vulkan(composed) else None


def candidates(paths: Paths, composed: Composed) -> list[tuple[Path, str]]:
    """Where to look, in order, each with where it comes from. A NATIV64_RUN in the extra
    line is the user's own pick: it is the only place then."""
    if composed.source.get("NATIV64_RUN") == "extra":
        return [(Path(composed.set["NATIV64_RUN"]), "NATIV64_RUN in the extra line")]
    out = []
    if paths.vulkan_run:
        out.append((paths.vulkan_run, f"vulkan_run in {paths.config_file}"))
    out += [(paths.host_binary, f"tree {paths.tree} of the launcher's checkout"),
            (paths.repo / "target" / "vk" / RUN, "target/vk of the launcher's checkout"),
            (direct_checkout(paths) / "target" / "vk" / RUN, "the direct Vulkan checkout")]
    seen: set[str] = set()
    unique = []
    for path, why in out:
        key = os.path.normpath(path)
        if key not in seen:
            seen.add(key)
            unique.append((path, why))
    return unique


def direct_checkout(paths: Paths) -> Path:
    """vk/nativ64 beside the launcher's checkout, as on the test machine."""
    return paths.repo.parent / "vk" / "nativ64"


def probe(binary: Path, env: dict[str, str]) -> str | None:
    """None when the binary lists the vulkan engine; else why not."""
    if not binary.is_file():
        return "not there"
    if not os.access(binary, os.X_OK):
        return "not executable"
    # An older binary takes the flag for an unknown one and prints its usage. The legacy
    # preinit stays out of the probe.
    env = dict(env)
    env.pop("NATIV64_D3D12", None)
    for k in INPUT_VARS:
        env.pop(k, None)
    try:
        r = subprocess.run([str(binary), "--renderer-hosts"], env=env, capture_output=True, text=True,
                           timeout=PROBE_SECONDS, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        return f"no answer to --renderer-hosts in {PROBE_SECONDS} s"
    except OSError as e:
        return f"could not start: {e}"
    if r.returncode:
        return f"--renderer-hosts exited {r.returncode} (a build without the flag)"
    hosts = r.stdout.split()
    if VULKAN not in hosts:
        return f"--renderer-hosts lists {', '.join(hosts) or 'nothing'}, not vulkan"
    return None


def resolve(paths: Paths, composed: Composed, base_env: dict | None = None) -> tuple[Path, str]:
    """The first candidate that lists the vulkan engine, and where it comes from."""
    env = composed.environ(os.environ if base_env is None else base_env)
    tried = []
    for path, why in candidates(paths, composed):
        no = probe(path, env)
        if no is None:
            return path, why
        tried.append(f"  {path} ({why}): {no}")
    raise EngineError(
        "Native Vulkan needs a nativ64-run built with direct-vulkan, and none was found. Tried:\n"
        + "\n".join(tried) + "\n"
        f"Build one in {direct_checkout(paths)} with\n  {BUILD}\n"
        f"or name one as vulkan_run in {paths.config_file}. See docs/launcher.md, \"Graphics engine\".")


def use(composed: Composed, binary: Path, why: str) -> Composed:
    """The environment with the resolved binary, and the engine's lines for run.env's header."""
    composed.set["NATIV64_RUN"] = str(binary)
    if composed.source.get("NATIV64_RUN") != "extra":
        composed.source["NATIV64_RUN"] = "engine"
    composed.header += ["engine: Native Vulkan (experimental)", f"engine binary: {binary} ({why})"]
    return composed


def use_larp(composed: Composed, binary: Path, why: str) -> Composed:
    """run.env's header lines of a larp run (compose.py has put the binary in NATIV64_RUN)."""
    composed.header += [f"engine: {LARP_LABEL}", f"engine binary: {binary} ({why})"]
    return composed
