"""Where things are: the game folder, the nativ64 checkout, and the XDG folders."""

from __future__ import annotations

import os
import re
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

APP = "nativ64-launcher"
# The Graphics card setting's values and the part of each card's Vulkan name that picks it
# (NATIV64_GPU), unless config.toml names others (card_nvidia, card_amd). These are the
# cards of the computer the port is made on.
CARDS = ("nvidia", "amd")
CARD_NAMES = {"nvidia": "RTX 5090", "amd": "RX 9070"}
PCI_IDS = (Path("/usr/share/hwdata/pci.ids"), Path("/usr/share/misc/pci.ids"), Path("/usr/share/pci.ids"))


def _pci_ids() -> Path:
    return next((p for p in PCI_IDS if p.is_file()), PCI_IDS[0])
LAUNCHER_DIR = Path(__file__).resolve().parent.parent  # nativ64/launcher
REPO_DIR = LAUNCHER_DIR.parent  # the nativ64 checkout


def mask_user(text: str, home: str | os.PathLike | None = None) -> str:
    """`text` as the launcher shows it to people: the home folder is written `~`, and the
    user's name as a folder of any other path is written `user`. A log line or a path in a
    screenshot or a pasted log then does not carry the name. Only what is shown is changed:
    the files, the run's environment and what other programs read keep the real paths."""
    home = str(home or os.environ.get("HOME") or os.path.expanduser("~")).rstrip("/")
    name = os.path.basename(home)
    if not name:  # no home known, or "/"
        return text
    text = re.sub(re.escape(home) + r"(?![\w.-])", "~", text)
    return re.sub(r"(?<=/)" + re.escape(name) + r"(?![\w.-])", "user", text)


def _xdg(env: dict, name: str, home: Path, fallback: str) -> Path:
    value = env.get(name, "")
    return Path(value) if value and os.path.isabs(value) else home / fallback


@dataclass
class Paths:
    home: Path
    game: Path  # the game folder: run-native.sh and the title files
    repo: Path  # the nativ64 checkout
    config: Path  # ~/.config/nativ64-launcher
    state: Path  # ~/.local/state/nativ64-launcher (run folders, victory-settings.txt, caches)
    data: Path  # ~/.local/share
    # run.sh: NATIV64_TREE=larp, the only tree a build of the public tree has.
    tree: str = os.environ.get("NATIV64_TREE") or "victory-opt"  # nativ64/target/<tree>/release/nativ64-run
    vkd3d_root: Path | None = None
    vulkan_run: Path | None = None  # a nativ64-run with the native Vulkan engine (config.toml)
    # The part of each card's Vulkan name that NATIV64_GPU gives (config.toml: card_<value>).
    cards: dict[str, str] = field(default_factory=lambda: dict(CARD_NAMES))
    # The AMD card's PCI address for DRI_PRIME (config.toml: card_amd_pci); None: found in sysfs.
    card_amd_pci: str | None = None
    # Where the AMD card and Mesa's manifest are looked for (cards.py); the tests give their own.
    drm: Path = Path("/sys/class/drm")
    pci_ids: Path = field(default_factory=_pci_ids)
    icd_dir: Path = Path("/usr/share/vulkan/icd.d")

    def card_name(self, card: str) -> str:
        """NATIV64_GPU for the Graphics card setting's value (an unknown value: NVIDIA's)."""
        return self.cards.get(card) or self.cards["nvidia"]

    @property
    def own_state(self) -> Path:
        """The launcher's own state: summary cache and the current run."""
        return self.state / "launcher"

    @property
    def victory_settings(self) -> Path:
        return self.state / "victory-settings.txt"

    @property
    def own_settings(self) -> Path:
        return self.config / "settings.json"

    @property
    def presets(self) -> Path:
        return self.config / "presets.json"

    @property
    def config_file(self) -> Path:
        return self.config / "config.toml"

    @property
    def played_set(self) -> Path:
        return self.repo / "crates" / "nativ64-victory" / "played-set.env"

    @property
    def run_native(self) -> Path:
        # The public tree's run script (NATIV64_RUN_TITLE, set by run.sh), else the game
        # folder's own run-native.sh.
        named = os.environ.get("NATIV64_RUN_TITLE", "")
        return Path(named) if named else self.game / "run-native.sh"

    @property
    def host_binary(self) -> Path:
        return self.repo / "target" / self.tree / "release" / "nativ64-run"

    @property
    def larp_binary(self) -> Path:
        """The larp base's nativ64-run (the loader's `larp` feature, its own target folder)."""
        return self.repo / "target" / "larp" / "release" / "nativ64-run"

    def cache(self, base: str = "victory") -> Path:
        """A renderer base's caches: victory-cache or larp-cache (shaders, pipelines, the
        prepare's lock and stamp, the driver's cache)."""
        return self.state / f"{base}-cache"

    @property
    def vkd3d(self) -> Path:
        named = os.environ.get("NATIV64_VKD3D_ROOT", "")  # run.sh: the bundled builds
        return self.vkd3d_root or (Path(named) if named else self.state / "vkd3d-native")

    @property
    def saves(self) -> Path:
        return self.data / "nativ64"

    @property
    def backups(self) -> Path:
        return self.saves / "backups"

    @property
    def checksums(self) -> Path:
        return self.state / "checksums" / "xbox-1.0.2.1.txt"

    @property
    def applications(self) -> Path:
        return self.data / "applications"


def load(env: dict | None = None, game: str | None = None) -> Paths:
    """Paths from the environment, the config file, then the --game-dir option."""
    env = dict(os.environ if env is None else env)
    home = Path(env.get("HOME") or os.path.expanduser("~"))
    config = _xdg(env, "XDG_CONFIG_HOME", home, ".config") / APP
    paths = Paths(
        home=home,
        game=REPO_DIR.parent,
        repo=REPO_DIR,
        config=config,
        state=_xdg(env, "XDG_STATE_HOME", home, ".local/state") / APP,
        data=_xdg(env, "XDG_DATA_HOME", home, ".local/share"),
    )
    for card in CARDS:  # run.sh: the cards it found (config.toml's card_* still win)
        if env.get(f"NATIV64_CARD_{card.upper()}", "").strip():
            paths.cards[card] = env[f"NATIV64_CARD_{card.upper()}"].strip()
    cfg_file = config / "config.toml"
    if cfg_file.is_file():
        with open(cfg_file, "rb") as f:
            cfg = tomllib.load(f)
        if cfg.get("game_dir"):
            paths.game = Path(os.path.expanduser(str(cfg["game_dir"])))
        if cfg.get("tree"):
            paths.tree = str(cfg["tree"])
        if cfg.get("vkd3d_root"):
            paths.vkd3d_root = Path(os.path.expanduser(str(cfg["vkd3d_root"])))
        if cfg.get("vulkan_run"):
            paths.vulkan_run = Path(os.path.expanduser(str(cfg["vulkan_run"])))
        for card in CARDS:
            if str(cfg.get(f"card_{card}", "")).strip():
                paths.cards[card] = str(cfg[f"card_{card}"]).strip()
        if str(cfg.get("card_amd_pci", "")).strip():
            paths.card_amd_pci = str(cfg["card_amd_pci"]).strip()
    if game:
        paths.game = Path(os.path.expanduser(game))
    return paths
