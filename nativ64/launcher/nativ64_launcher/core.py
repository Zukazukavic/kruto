"""One object over everything the GUI and the CLI use."""

from __future__ import annotations

import os
import subprocess
import xml.etree.ElementTree as ET
from collections import Counter
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Callable

from . import compose as comp
from . import paths as paths_mod, shader_cache
from .history import Cache
from .prepare import PrepareError, PrepareRecord, Preparer
from .runs import RunError, RunRecord, Runner
from .cards import LABELS as CARD_LABELS
from .settings import ENGINE_LABELS, ENGINES, Presets, Store, Table, load_table, presets_file, separate_engine_profiles


LARP_BUILD = ("./build.sh")
LARP_LABEL = "Direct3D 12 over vkd3d-proton, larp base"
VKX_LABEL = "vkx (experimental): the shared port's Vulkan renderer"
NEEDS_NVIDIA = "needs an NVIDIA graphics card"
NO_VKX_RUNNER = "the runner was built without vkx"


def runner_answer(binary: Path) -> tuple[int, str, str]:
    """`nativ64-run --check --engines`: (exit code, its output, why there is none)."""
    if not (binary.is_file() and os.access(binary, os.X_OK)):
        return -1, "", f"the runner is not built ({binary})"
    try:
        r = subprocess.run([binary, "--check", "--engines"], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                           stderr=subprocess.DEVNULL, text=True, errors="replace", timeout=10)
    except (OSError, subprocess.TimeoutExpired) as e:
        return -1, "", f"the runner did not answer ({e})"
    return r.returncode, r.stdout, ""


def engines_of(answer: tuple[int, str, str]) -> tuple[set[str], str]:
    """The engines in the runner's answer, and why vkx is not among them when it is not. A runner
    that is missing or does not know the question: larp."""
    code, out, why = answer
    if why:
        return {"larp"}, why
    line = next((ln for ln in out.splitlines() if ln.startswith("engines:")), None)
    if code != 0 or line is None:
        return {"larp"}, NO_VKX_RUNNER
    found = {e for e in line.removeprefix("engines:").split() if e in ENGINES} | {"larp"}
    return found, "" if "vkx" in found else NO_VKX_RUNNER


def runner_engines(binary: Path) -> tuple[set[str], str]:
    """The engines the runner can start (`nativ64-run --check --engines`)."""
    return engines_of(runner_answer(binary))


def dlssnr_of(answer: tuple[int, str, str]) -> tuple[str | None, str]:
    """DLSS 5's nvngx_dlssnr.dll as the runner finds it with no file set (its `vkx dlss-nr:` line):
    (the path, "") or (None, where it looked). A runner without the line: (None, "")."""
    line = next((ln for ln in answer[1].splitlines() if ln.startswith("vkx dlss-nr:")), None)
    if line is None:
        return None, ""
    rest = line.removeprefix("vkx dlss-nr:").strip()
    if rest.startswith("none"):
        return None, rest.removeprefix("none").strip().strip("()")
    return rest, ""


DLSSNR_VAR = "NATIV64_VKX_DLSS_NR_DLL"


def nativ64_data_dir(env: dict[str, str] | None = None) -> Path:
    """nativ64's own data folder, where the runner looks for its files: $XDG_DATA_HOME (absolute
    only) or ~/.local/share, then nativ64."""
    env = os.environ if env is None else env
    xdg = env.get("XDG_DATA_HOME") or ""
    base = Path(xdg) if xdg.startswith("/") else Path(env.get("HOME") or os.path.expanduser("~")) / ".local/share"
    return base / "nativ64"


def shown_path(path: str, env: dict[str, str] | None = None) -> str:
    """A path as the launcher shows it: inside nativ64's data folder, the part after it; elsewhere
    with the home folder and the user's name masked (paths.mask_user)."""
    try:
        return str(Path(path).relative_to(nativ64_data_dir(env)))
    except ValueError:
        env = os.environ if env is None else env
        return paths_mod.mask_user(path, env.get("HOME"))


def dlssnr_label(found: tuple[str | None, str], env: dict[str, str] | None = None) -> str:
    """The "Not set" choice of the Neural rendering file, with what the runner would use."""
    path, looked = found
    if path:
        return f"Found: {shown_path(path, env)}"
    return "Not set: no nvngx_dlssnr.dll found" if looked else "Not set"


def larp_binary(paths: paths_mod.Paths, composed: comp.Composed) -> tuple[Path, str]:
    """The larp base's nativ64-run, and where it comes from. A NATIV64_RUN in the extra line
    is the user's own pick. Raises RunError, with the build command, if it is missing."""
    if composed.source.get("NATIV64_RUN") == "extra":
        path, why = Path(composed.set["NATIV64_RUN"]), "NATIV64_RUN in the extra line"
    else:
        path, why = paths.larp_binary, "target/larp of the launcher's checkout"
    if path.is_file() and os.access(path, os.X_OK):
        return path, why
    no = "not executable" if path.is_file() else "not there"
    raise RunError(
        f"The larp base needs a nativ64-run built with the larp feature: {path} ({why}) is {no}.\n"
        f"Build it in {paths.repo.parent} with\n  {LARP_BUILD}\n"
        'See docs/launcher.md, "Graphics engine".')


def controller_env(deps: Path, binary: Path, env: dict[str, str]) -> dict[str, str]:
    """Use the packaged run wrapper's library order, including its system-only switch."""
    policy = env.get("NATIV64_SYSTEM_LIBS")
    if not deps.is_dir() or policy == "1":
        return env
    if policy != "0":
        probe = subprocess.run(["ldd", binary], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, text=True, errors="replace", timeout=10)
        if "not found" not in probe.stdout:
            return env
    inherited = env.get("LD_LIBRARY_PATH")
    return {**env, "LD_LIBRARY_PATH": str(deps) + (os.pathsep + inherited if inherited else "")}


def use_larp(composed: comp.Composed, binary: Path, why: str) -> comp.Composed:
    """run.env's header lines of a run (compose.py has put the binary in NATIV64_RUN)."""
    label = VKX_LABEL if composed.engine == "vkx" else LARP_LABEL
    composed.header += [f"engine: {label}", f"engine binary: {binary} ({why})"]
    return composed


PAD_PREFERENCE = "NATIV64_PAD_PREFERRED"


def vkx_cache_note(cache: Path | None) -> str:
    """What vkx's pipeline store holds, for the Play page's Shaders line (its folder's files: a
    few, so cheap to read each second)."""
    if cache is None:
        return "The pipeline cache is off, so each run builds its shaders again."
    try:
        size = sum(f.stat().st_size for f in cache.iterdir() if f.is_file())
    except OSError:
        size = 0
    return f"{size / 2**30:.1f} GiB cached." if size else "Nothing cached yet."


@dataclass(frozen=True)
class Pad:
    key: str
    group: str
    category: str
    automatic: bool
    reason: str
    location: str = ""

    @property
    def usable(self) -> bool:
        return self.category != "diagnostic-only"

    @property
    def label(self) -> str:
        backend, ids, _, name = self.key.split("/", 3)
        status = "auto-picked" if self.automatic else self.category
        if not self.usable:
            status += f"; {self.reason}"
        port = f", {self.location}" if self.location else ""
        return f"{name} ({ids}, {backend}{port}; {status})"


def picker_rows(output: str, show_all: bool) -> list[Pad]:
    inventory = []
    for line in output.splitlines():
        fields = line.split("\t")
        if len(fields) != 6 or fields[0] != "PAD":
            continue
        _, category, auto, group, key, reason = fields
        # Older runners reported only usable=yes/no. Don't save their rejected rows.
        category = {"yes": "automatic", "no": "diagnostic-only"}.get(category, category)
        if len(key.split("/", 3)) == 4 and category in ("automatic", "explicit-only", "diagnostic-only"):
            inventory.append(Pad(key, group, category, auto == "yes", reason))

    keys = Counter(p.key for p in inventory)
    names = Counter(p.key.split("/", 3)[3] for p in inventory)
    rows = []
    groups = set()
    chosen_groups = {p.group for p in inventory if p.automatic and p.group}
    for pad in inventory:
        _, _, location, name = pad.key.split("/", 3)
        if keys[pad.key] > 1:
            pad = replace(pad, category="diagnostic-only", reason="no distinct saved key")
        if names[name] > 1 and location:
            pad = replace(pad, location=location.removeprefix("usb-"))
        if not show_all and not pad.automatic and (
            pad.category != "automatic" or pad.group and pad.group in groups | chosen_groups
        ):
            continue
        rows.append(pad)
        groups.add(pad.group)
    return rows


class Core:
    def __init__(self, paths: paths_mod.Paths | None = None, runner: Runner | None = None,
                 table: Table | None = None, preparer: Preparer | None = None):
        self.paths = paths or paths_mod.load()
        self.table = table or load_table()
        if table is None and (vendor := self.paths.detected.sole_vendor()):
            self.table.by_id(comp.CARD_ID).default = vendor
        self.store = Store(self.table, self.paths.victory_settings, self.paths.own_settings)
        # private build only: begin
        from .owner_addons import visible_table
        self.table = self.store.table = visible_table(self.table, self.paths)
        # private build only: end
        # Each engine has its own profile list (once: a backup of today's files first).
        self.engine_backup = separate_engine_profiles(self.paths.config)
        self._presets: dict[str, Presets] = {}
        self._engines: tuple[int, str, str] | None = None
        self.runner = runner or Runner(self.paths)
        self.preparer = preparer or Preparer(self.paths)
        self.preparer.card = self.card  # and its stamp's card the chosen card
        self.preparer.engine = lambda: self.engine
        self.preparer.vkx_cache = self.vkx_pipeline_cache
        self.cache = Cache(self.paths.own_state / "history-cache.json")

    # The engine

    def runner_answer(self) -> tuple[int, str, str]:
        """The runner's `--check --engines` answer (asked once)."""
        if self._engines is None:
            self._engines = runner_answer(self.paths.larp_binary)
        return self._engines

    def runner_engines(self) -> tuple[set[str], str]:
        """What the runner the launcher starts can run."""
        return engines_of(self.runner_answer())

    def vkx_dlssnr(self) -> tuple[str | None, str]:
        """DLSS 5's file as the runner finds it with none set ([`dlssnr_of`])."""
        return dlssnr_of(self.runner_answer())

    def vkx_dlssnr_note(self, values: dict[str, str]) -> str:
        """One line when vkx's neural rendering is on and the runner finds no file for it."""
        if values.get("NATIV64_VKX_DLSS_NR", "off") != "on" or values.get(DLSSNR_VAR, ""):
            return ""
        path, looked = self.vkx_dlssnr()
        if path or not looked:
            return ""
        return (f"DLSS neural rendering is on, but no nvngx_dlssnr.dll is in {paths_mod.mask_user(looked)}. "
                "Put the file there or type its path in Neural rendering file.")

    def nvidia_present(self) -> bool:
        """An NVIDIA card: found by the card detection, or named in config.toml (card_nvidia)."""
        found = any(d.vendor == "nvidia" for d in self.paths.detected.devices)
        return found or self.paths.cards.get("nvidia", CARD_LABELS["nvidia"]) != CARD_LABELS["nvidia"]

    def engine_available(self, engine: str) -> tuple[bool, str]:
        """Whether the engine can run here, and why not."""
        if engine != "vkx":
            return True, ""
        if not self.nvidia_present():
            return False, NEEDS_NVIDIA
        engines, why = self.runner_engines()
        return ("vkx" in engines), why

    @property
    def engine(self) -> str:
        """The engine a run uses: the one chosen, unless it cannot run here (then larp, this
        session; the choice stays saved)."""
        chosen = self.store.engine
        return chosen if self.engine_available(chosen)[0] else "larp"

    def vkx_pipeline_cache(self) -> Path | None:
        """vkx's pipeline cache folder, by the runner's rule (nativ64-vkx settings.rs
        pipeline_cache_dir): NATIV64_VKX_PIPELINE_CACHE (off, or a folder), else
        $XDG_CACHE_HOME (absolute only) or ~/.cache, then nativ64/vkx-pipelines."""
        env = self.compose().environ(os.environ)
        chosen = (env.get("NATIV64_VKX_PIPELINE_CACHE") or "").strip()
        if chosen == "off":
            return None
        if chosen:
            return Path(chosen)
        xdg = env.get("XDG_CACHE_HOME") or ""
        if xdg.startswith("/"):
            base = Path(xdg)
        elif (env.get("HOME") or "").strip():
            base = Path(env["HOME"]) / ".cache"
        else:
            return None
        return base / "nativ64/vkx-pipelines"

    def engine_note(self) -> str:
        """One line when the chosen engine cannot run this session (none for the default: it falls back quietly)."""
        if not self.store.engine_chosen:
            return ""
        chosen = self.store.engine
        ok, why = self.engine_available(chosen)
        if ok:
            return ""
        return f"{ENGINE_LABELS[chosen]} is chosen but {why}: this session uses larp. The choice stays saved."

    def set_engine(self, engine: str) -> None:
        ok, why = self.engine_available(engine)
        if not ok:
            raise ValueError(f"{ENGINE_LABELS[engine]}: {why}")
        self.store.set_engine(engine)

    def presets_for(self, engine: str) -> Presets:
        if engine not in self._presets:
            self._presets[engine] = Presets(presets_file(self.paths.config, engine), engine=engine)
        return self._presets[engine]

    @property
    def presets(self) -> Presets:
        """The profile list of the engine in use."""
        return self.presets_for(self.engine)

    def load_preset(self, name: str) -> None:
        self.store.apply_snapshot(self.presets.get(name), profile=name, engine=self.engine)

    def compose(self, run_dir: str = comp.RUN_DIR) -> comp.Composed:
        c = comp.compose(self.paths, self.table, self.store.values(),
                         self.store.extra(), run_dir, self.engine)
        c.notes += c.warnings
        if note := self.engine_note():
            c.notes.append(note)
        return c

    def save_root(self, composed=None) -> Path:
        composed = composed or self.compose()
        if composed.errors:
            raise ValueError('; '.join(composed.errors))
        return paths_mod.play_saves(composed.environ(os.environ), self.paths.game)

    def card(self) -> str:
        """The NATIV64_GPU a run gets: the Graphics card setting's name, or the extra line's
        (left out: run-native.sh's)."""
        return self.compose().set.get("NATIV64_GPU") or comp.RUN_NATIVE_GPU

    def title_files(self) -> tuple[bool, str]:
        """Check the game folder, not the runner installation or the optional checksum list."""
        game = self.paths.game
        if not game.is_dir():
            return False, f"{game} is not there. Is the drive mounted?"
        try:
            config = next((p for p in game.iterdir() if p.name.lower() == "microsoftgame.config"), None)
            if config is None:
                return False, "This folder has no MicrosoftGame.config. Set game_dir in config.toml and reopen the launcher."
            if not config.is_file():
                return False, "MicrosoftGame.config is not a regular file."
            root = ET.parse(config).getroot()
            exe = root.find(".//{*}Executable")
            name = exe.get("Name") if exe is not None else None
            if not name:
                return False, "MicrosoftGame.config does not name an executable."
            target = game / name
            if not target.is_file() or not os.access(target, os.R_OK):
                return False, f"MicrosoftGame.config names {name}, but it is missing or unreadable."
        except (OSError, ET.ParseError, ValueError, LookupError) as e:
            return False, f"Cannot read the game files: {e}"
        return True, str(game)

    def card_status(self, composed: comp.Composed) -> str:
        detected = self.paths.detected
        vendor = detected.sole_vendor()
        notes = []
        if not detected.devices:
            notes.append("No NVIDIA or AMD card found. Check your graphics driver.")
        elif vendor and vendor != composed.card:
            notes.append(f"{composed.card.upper()} is chosen, but only {vendor.upper()} was found.")
        elif not vendor:
            notes.append(f"Two graphics cards found. {self.paths.card_name(composed.card)} is selected.")
        for note in composed.notes:
            if note.startswith(("AMD card:", "No AMD card", "Graphics card:", "NATIV64_GPU=")):
                notes.append("Mesa's Vulkan driver for AMD cards was not found."
                             if "no Mesa radv manifest" in note else note)
        return "\n".join(notes)

    def run_compose(self) -> Callable[[str], comp.Composed]:
        """Resolve the runner once and record it in each run header."""
        found: list[tuple] = []

        def make(run_dir: str) -> comp.Composed:
            c = self.compose(run_dir)
            if c.errors:
                return c
            if not found:
                found.append(larp_binary(self.paths, c))
            use_larp(c, *found[0])
            c.header += [f"warning: {w}" for w in c.warnings]
            return c
        return make

    def default_compose(self, run_dir: str = comp.RUN_DIR) -> comp.Composed:
        return comp.defaults(self.paths, self.table, run_dir, self.engine)

    def differences(self, composed: comp.Composed | None = None) -> list[str]:
        composed = composed or self.compose()
        return comp.differences(composed.for_base(os.environ),
                                self.default_compose(composed.run_dir).for_base(os.environ))

    def play(self) -> RunRecord:
        try:
            with shader_cache.launch_lock(self.paths.state):
                if self.preparer.running():
                    raise RunError("a prepare is running: play once it has ended")
                return self.runner.start(self.run_compose(), self.differences)
        except OSError as e:
            raise RunError(str(e)) from e

    def check(self, base_env: dict | None = None) -> tuple[int, str]:
        """The windowless import check with the larp binary: (exit code, output).
        A missing binary or a composition with errors is code -1 and the reason."""
        c = self.compose()
        if c.errors:
            return -1, "\n".join(c.errors)
        try:
            binary, _ = larp_binary(self.paths, c)
        except RunError as e:
            return -1, str(e)
        runner_env = {"NATIV64_RUN": str(binary)}
        for key in ("NATIV64_D3D12", "NATIV64_GPU"):
            if key in c.set:
                runner_env[key] = c.set[key]
        return self.runner.check(runner_env, base_env)

    def list_pads(self, picker: bool = False) -> tuple[int, str]:
        c = self.compose()
        if c.errors:
            return -1, "\n".join(c.errors)
        try:
            binary, _ = larp_binary(self.paths, c)
            c.ensure_preload_link()
            env = controller_env(self.paths.repo.parent / "lib/deps", binary, c.environ(os.environ))
            result = subprocess.run([binary, "--list-pads", *(["--picker"] if picker else [])], cwd=self.paths.game, env=env,
                                    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                    text=True, errors="replace", timeout=15)
            return result.returncode, result.stdout
        except (RunError, OSError, subprocess.TimeoutExpired) as e:
            return -1, str(e)

    def run_up(self) -> bool:
        return bool(self.runner.title_up()) or self.current_run() is not None

    def cache_inventory(self) -> shader_cache.Inventory:
        return self._inspect_cache(self.compose())

    def _inspect_cache(self, c, confirmed=None):
        if self.run_up() or self.preparer.running():
            raise PrepareError("Wait for the game or prepare to finish before clearing the shader cache.")
        if c.errors:
            raise PrepareError("; ".join(c.errors))
        protected = (self.paths.saves, self.save_root(c), self.paths.vkd3d, self.paths.config)
        return shader_cache.inspect(self.paths, c.environ(os.environ), protected, confirmed)

    def prepare(self, *, clear=None) -> PrepareRecord:
        """`nativ64-run --prepare` with the environment of the next run."""
        c = self.compose()
        if c.engine == "vkx" and clear is not None:
            raise PrepareError("Clearing the shader cache is larp's: under vkx, delete its pipeline cache folder.")
        if self.preparer.command is None:
            try:
                larp_binary(self.paths, c)
            except RunError as e:
                raise PrepareError(str(e)) from e
        try:
            with shader_cache.launch_lock(self.paths.state):
                if clear is not None:
                    self._inspect_cache(c, clear)
                return self.preparer.start(c, run_up=self.run_up())
        except OSError as e:
            raise PrepareError(f"could not start the prepare: {e}") from e

    def current_run(self) -> RunRecord | None:
        rec = self.runner.current()
        return rec if self.runner.running(rec) else None
