"""Switches, settings.json, named presets and built-in profiles.

Presets are the user's, in presets.json. Built-in profiles come with the launcher
(profiles.toml) and are listed with them; a preset of the same name takes a built-in's place.
"""

from __future__ import annotations

import json
import shutil
import os
import re
import shlex
import tempfile
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

TABLE = Path(__file__).with_name("switches.toml")
PROFILES = Path(__file__).with_name("profiles.toml")
KEY = re.compile(r"^[A-Z0-9_]+$")
# The engines a run can use: larp (Direct3D 12 over vkd3d-proton) and vkx (experimental).
ENGINES = ("larp", "vkx")
ENGINE_LABELS = {"larp": "larp", "vkx": "vkx (experimental)"}


@dataclass
class Choice:
    value: str
    label: str
    aliases: tuple[str, ...] = ()

    def means(self, value: str) -> bool:
        return value == self.value or value in self.aliases


@dataclass
class Switch:
    id: str
    var: str | None
    group: str
    label: str
    description: str
    default: str
    choices: list[Choice]
    experiment: bool = False
    apply: str = "env"
    # True: any value may also be typed in, besides the choices (a connector name, say).
    free: bool = False
    page: str = "advanced"
    section: str = ""
    # The engines it applies to (switches.toml `engines`; default both).
    engines: tuple[str, ...] = ENGINES

    def applies(self, engine: str) -> bool:
        return engine in self.engines

    def choice_for(self, value: str) -> Choice | None:
        for c in self.choices:
            if c.means(value):
                return c
        return None

    def is_default(self, value: str) -> bool:
        c = self.choice_for(value)
        return c is not None and c.means(self.default)


@dataclass
class Table:
    groups: list[tuple[str, str]]
    switches: list[Switch]
    pages: list[tuple[str, str]] = field(default_factory=list)

    def by_id(self, sid: str) -> Switch:
        for s in self.switches:
            if s.id == sid:
                return s
        raise KeyError(sid)

    def for_engine(self, engine: str) -> list[Switch]:
        return [s for s in self.switches if s.applies(engine)]

    def by_var(self, var: str) -> Switch | None:
        for s in self.switches:
            if s.var == var:
                return s
        return None


def load_table(path: Path = TABLE) -> Table:
    with open(path, "rb") as f:
        data = tomllib.load(f)
    groups = [(g["id"], g["label"]) for g in data["group"]]
    known = {g for g, _ in groups}
    pages = [(p["id"], p["label"]) for p in data["page"]]
    known_pages = dict(pages)
    if len(known_pages) != len(pages):
        raise ValueError("two pages share an id")
    switches = []
    for e in data["switch"]:
        var = e.get("var")
        sid = e.get("id") or var
        choices = [Choice(c["value"], c["label"], tuple(c.get("aliases", ()))) for c in e["choices"]]
        s = Switch(sid, var, e["group"], e["label"], e["description"], e.get("default", ""), choices,
                   bool(e.get("experiment", False)), e.get("apply", "env"), bool(e.get("free", False)),
                   e.get("page", "advanced"), e.get("section", ""), tuple(e.get("engines", ENGINES)))
        if not s.engines or set(s.engines) - set(ENGINES):
            raise ValueError(f"{sid}: engines must be some of {ENGINES}")
        if s.page not in known_pages:
            raise ValueError(f"{sid}: unknown page {s.page}")
        if s.group not in known:
            raise ValueError(f"{sid}: unknown group {s.group}")
        if s.choice_for(s.default) is None:
            raise ValueError(f"{sid}: the default {s.default!r} is not one of its choices")
        switches.append(s)
    ids = [s.id for s in switches]
    if len(ids) != len(set(ids)):
        raise ValueError("two switches share an id")
    return Table(groups, switches, pages)


# Only these retired spellings had a reader in the larp runner. Never
# forward arbitrary menu keys from an old settings file.
LEGACY_NAMES = {
    "VICTORY_DSP_CONVOLVE": "LARP_DSP_CONVOLVE",
    "VICTORY_DSP_GAIN": "LARP_DSP_GAIN",
    "VICTORY_REFRESH_CHECK": "NATIV64_REFRESH_CHECK",
    "VICTORY_XG_CONSOLE_DEFAULTS": "NATIV64_XG_CONSOLE_DEFAULTS",
    "VICTORY_DXCOMPILER": "LARP_DXCOMPILER",
    "VICTORY_DXGI_LIBRARY": "LARP_DXGI_LIBRARY",
    "NATIV64_VICTORY_ALIAS_SPLIT": "NATIV64_ALIAS_SPLIT",
    "NATIV64_VICTORY_ALIAS_WATCH": "NATIV64_ALIAS_WATCH",
    "NATIV64_VICTORY_ALIAS_SPLIT_CHECK": "NATIV64_ALIAS_SPLIT_CHECK",
    "NATIV64_VICTORY_REMAP_CREDIT": "NATIV64_REMAP_CREDIT",
    "NATIV64_VICTORY_FAILED_ASK": "NATIV64_FAILED_ASK",
    "NATIV64_VICTORY_DECOMMIT": "NATIV64_DECOMMIT",
    "NATIV64_VICTORY_KEEP_MARKS": "NATIV64_KEEP_MARKS",
    "NATIV64_VICTORY_TOUCH_KEEP": "NATIV64_TOUCH_KEEP",
    "NATIV64_VICTORY_TOUCH_VIEWS": "NATIV64_TOUCH_VIEWS",
}


def canonical(values: dict) -> dict:
    out = dict(values)
    for old, new in LEGACY_NAMES.items():
        if old in out:
            out.setdefault(new, out.pop(old))
    return out



def parse_line(line: str) -> tuple[str, str] | None:
    """A KEY=value line as the old play-run.sh read it: blanks around the key and value dropped."""
    if "=" not in line:
        return None
    k, v = line.split("=", 1)
    k = re.sub(r"\s", "", k)
    v = v.rstrip("\r").strip()
    if not KEY.match(k):
        return None
    return k, v


def _atomic_write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.")
    try:
        with os.fdopen(fd, "w", encoding="utf-8", errors="surrogateescape", newline="") as f:
            f.write(text)
        os.replace(tmp, path)
    except BaseException:
        os.unlink(tmp)
        raise


# The launcher's own settings


@dataclass
class OwnSettings:
    values: dict[str, str] = field(default_factory=dict)  # switch id -> value
    extra: str = ""
    ui: dict[str, bool] = field(default_factory=dict)
    # The profile last loaded with each engine, while its values are still the profile's.
    loaded_profiles: dict[str, str] = field(default_factory=dict)
    # The engine chosen (outside the profiles); the one a run uses unless it is not available. Empty: none chosen,
    # use the default for the detected GPU.
    engine: str = ""
    # The profile last picked with each engine (the list shows it when the engine comes back).
    picked_profiles: dict[str, str] = field(default_factory=dict)

    @property
    def loaded_profile(self) -> str | None:
        """The profile loaded with the chosen engine."""
        return self.loaded_profiles.get(self.engine)

    @loaded_profile.setter
    def loaded_profile(self, name: str | None) -> None:
        if name:
            self.loaded_profiles[self.engine] = name
        else:
            self.loaded_profiles.pop(self.engine, None)


def read_own(path: Path) -> OwnSettings:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (FileNotFoundError, ValueError):
        return OwnSettings()
    values = {str(k): str(v) for k, v in dict(data.get("values", {})).items()}
    ui = data.get("ui", {})
    loaded = {str(k): str(v) for k, v in dict(data.get("loaded_profiles", {})).items() if k in ENGINES and v}
    # Before the engines (one list): the loaded profile was larp's.
    profile = data.get("loaded_profile")
    if isinstance(profile, str) and profile and "loaded_profiles" not in data:
        loaded["larp"] = profile
    engine = data.get("engine")
    picked = {str(k): str(v) for k, v in dict(data.get("picked_profiles", {})).items() if k in ENGINES and v}
    return OwnSettings(values, str(data.get("extra", "")), ui if isinstance(ui, dict) else {}, loaded,
                       engine if engine in ENGINES else "", picked)


def write_own(path: Path, own: OwnSettings) -> None:
    data = {"values": own.values, "extra": own.extra}
    if own.loaded_profiles:
        data["loaded_profiles"] = own.loaded_profiles
        if own.loaded_profiles.get("larp"):
            data["loaded_profile"] = own.loaded_profiles["larp"]  # what a launcher before the engines reads
    if own.engine:
        data["engine"] = own.engine
    if own.picked_profiles:
        data["picked_profiles"] = own.picked_profiles
    if own.ui:
        data["ui"] = own.ui
    _atomic_write(path, json.dumps(data, indent=2, sort_keys=True) + "\n")


class Store:
    """Store settings in JSON; archive the old line-based file on first use."""

    def __init__(self, table: Table, victory_file: Path, own_file: Path, *, default_engine: str):
        self.default_engine = default_engine
        self.table = table
        self.own_file = own_file
        archive = victory_file.with_suffix(".txt.imported")
        importing = victory_file.is_file() and not victory_file.is_symlink() and not os.path.lexists(archive)
        own = self.own()
        migrated = canonical(own.values)
        if importing:
            # Refuse to overwrite malformed JSON with defaults during import.
            if own_file.exists():
                json.loads(own_file.read_text(encoding="utf-8"))
            lines = dict(kv for line in victory_file.read_text(encoding="utf-8", errors="replace").splitlines()
                         if (kv := parse_line(line)) and kv[0] in LEGACY_NAMES)
            overrides = []
            for old, value in lines.items():
                key = LEGACY_NAMES[old]
                if table.by_var(key):
                    migrated.setdefault(key, value)
                else:
                    overrides.extend([f"{key}={value}"] if value else ["-u", key])
            # Existing explicit overrides win over imported ones.
            own.extra = " ".join(filter(None, (shlex.join(overrides), own.extra)))
        if importing or migrated != own.values:
            own.loaded_profile = None
            own.values = migrated
            write_own(own_file, own)
        if importing:
            victory_file.rename(archive)

    def own(self) -> OwnSettings:
        return read_own(self.own_file)

    def set_ui(self, key: str, value: bool) -> None:
        own = self.own()
        own.ui[key] = value
        write_own(self.own_file, own)

    def values(self) -> dict[str, str]:
        """Each switch's saved value, or its default."""
        own = self.own().values
        return {s.id: own.get(s.id, s.default) for s in self.table.switches}

    def extra(self) -> str:
        return self.own().extra

    def set_many(self, values: dict[str, str | None], extra: str | None = None) -> None:
        """Stores the given choices. None resets a switch to its default."""
        own = self.own()
        if self._update_choices(own, values, extra):
            # The profiles loaded with the engines these switches apply to are no longer what runs.
            touched = {e for sid in values for e in self.table.by_id(sid).engines} or set(ENGINES)
            if extra is not None:
                touched = set(ENGINES)
            for e in touched:
                own.loaded_profiles.pop(e, None)
            write_own(self.own_file, own)

    def _update_choices(self, own: OwnSettings, values: dict[str, str | None], extra: str | None) -> bool:
        own_changed = False
        for sid, choice in values.items():
            s = self.table.by_id(sid)
            value = s.default if choice is None else choice
            # A chosen card stays chosen even if the detected vendor changes.
            if choice is None or (s.apply != "card" and s.is_default(value)):
                own_changed |= own.values.pop(sid, None) is not None
            elif own.values.get(sid) != value:
                own.values[sid] = value
                own_changed = True
        if extra is not None and extra != own.extra:
            own.extra = extra
            own_changed = True
        return own_changed

    def set(self, sid: str, value: str) -> None:
        self.set_many({sid: value})

    @property
    def engine(self) -> str:
        """The engine chosen, or the GPU default when none is (Core.engine says which one a run uses)."""
        return self.own().engine or self.default_engine

    @property
    def engine_chosen(self) -> bool:
        """Whether an engine was chosen, not just the default."""
        return bool(self.own().engine)

    def set_engine(self, engine: str) -> None:
        if engine not in ENGINES:
            raise ValueError(f"no engine {engine!r}")
        own = self.own()
        if own.engine != engine:
            own.engine = engine
            write_own(self.own_file, own)

    def picked_profile(self, engine: str) -> str | None:
        return self.own().picked_profiles.get(engine)

    def set_picked_profile(self, engine: str, name: str | None) -> None:
        own = self.own()
        if own.picked_profiles.get(engine) != name:
            if name:
                own.picked_profiles[engine] = name
            else:
                own.picked_profiles.pop(engine, None)
            write_own(self.own_file, own)

    def defaults(self, engine: str | None = None) -> None:
        """Reset the engine's switches (all of them without one) and clear the extra line."""
        self.apply_snapshot({}, engine=engine)

    def snapshot(self, engine: str | None = None) -> dict:
        """The values of the engine's switches (all without one) and the extra line."""
        values = self.values()
        if engine is not None:
            values = {s.id: values[s.id] for s in self.table.for_engine(engine)}
        if "card" not in self.own().values:
            values.pop("card", None)  # Keep automatic selection when loading this preset.
        return {"values": values, "extra": self.extra()}

    def apply_snapshot(self, snap: dict, *, profile: str | None = None, engine: str | None = None) -> None:
        """Ordinary snapshots reset unspecified switches. A changes-only profile keeps
        other choices and the extra line so the same scene can be compared."""
        switches = self.table.switches if engine is None else self.table.for_engine(engine)
        partial = snap.get("changes_only") is True
        choices = canonical(snap.get("values", {}))
        vals: dict[str, str | None] = {s.id: None for s in switches if not partial or s.id in choices}
        for k, v in choices.items():
            if k in vals:
                vals[k] = str(v)
        own = self.own()
        changed = self._update_choices(own, vals, None if partial else str(snap.get("extra", "")))
        target = engine or own.engine or self.default_engine
        if changed:
            for e in {e for sid in vals for e in self.table.by_id(sid).engines} - {target}:
                own.loaded_profiles.pop(e, None)
        if changed or own.loaded_profiles.get(target) != profile:
            if profile:
                own.loaded_profiles[target] = profile
            else:
                own.loaded_profiles.pop(target, None)
            write_own(self.own_file, own)

    def forget_profile(self, name: str, engine: str | None = None) -> None:
        own = self.own()
        engine = engine or own.engine or self.default_engine
        changed = own.loaded_profiles.get(engine) == name and own.loaded_profiles.pop(engine, None) is not None
        if own.picked_profiles.get(engine) == name:
            own.picked_profiles.pop(engine)
            changed = True
        if changed:
            write_own(self.own_file, own)


# Built-in profiles


@dataclass
class Profile:
    name: str
    values: dict[str, str]  # switch id -> value, the ones that differ from the defaults
    extra: str = ""
    played: bool = False
    about: str = ""
    base_profile: str | None = None  # another built-in profile
    base_preset: str | None = None  # the user's preset of this name, if there is one
    engine: str = "larp"  # the engine whose list it is in
    changes_only: bool = False


def load_profiles(path: Path = PROFILES) -> dict[str, Profile]:
    """The profiles of profiles.toml, in the file's order. Ids and values are checked against
    the table by `check_profiles` (a test), not here."""
    with open(path, "rb") as f:
        data = tomllib.load(f)
    out: dict[str, Profile] = {}
    for e in data.get("profile", []):
        name = str(e.get("name", "")).strip()
        if not name:
            raise ValueError(f"{path.name}: a profile without a name")
        if name in out:
            raise ValueError(f"{path.name}: two profiles named {name!r}")
        extra = e.get("extra", "")
        if isinstance(extra, list):
            extra = " ".join(str(w) for w in extra)
        base = dict(e.get("base", {}))
        if set(base) - {"profile", "preset"} or len(base) > 1:
            raise ValueError(f"{path.name}: {name}: base is {{ profile = ... }} or {{ preset = ... }}")
        engine = str(e.get("engine", "larp"))
        if engine not in ENGINES:
            raise ValueError(f"{path.name}: {name}: engine is one of {ENGINES}")
        out[name] = Profile(name, {str(k): str(v) for k, v in dict(e.get("values", {})).items()}, str(extra),
                            bool(e.get("played", False)), str(e.get("about", "")),
                            base.get("profile"), base.get("preset"), engine, e.get("changes_only") is True)
    return out


def check_profiles(table: Table, profiles: dict[str, Profile]) -> list[str]:
    """What is wrong in the profiles: unknown switch ids, values a switch does not offer, bases
    that are not there or that go round, extra lines that do not read."""
    from .compose import parse_extra  # (compose imports this module)

    errors = []
    for p in profiles.values():
        for sid, value in p.values.items():
            try:
                s = table.by_id(sid)
            except KeyError:
                errors.append(f"{p.name}: no switch {sid}")
                continue
            if s.choice_for(value) is None and not (s.free and value):
                errors.append(f"{p.name}: {sid}={value!r} is not one of the switch's values")
            if not s.applies(p.engine):
                errors.append(f"{p.name}: {sid} is not a setting of the {p.engine} engine")
        if p.base_profile is not None and p.base_profile not in profiles:
            errors.append(f"{p.name}: no built-in profile {p.base_profile!r} to start from")
        elif p.base_profile is not None and profiles[p.base_profile].engine != p.engine:
            errors.append(f"{p.name}: its base {p.base_profile!r} is another engine's")
        errors += [f"{p.name}: {e}" for e in parse_extra(p.extra)[1]]
        seen, at = {p.name}, p
        while at.base_profile in profiles:
            at = profiles[at.base_profile]
            if at.name in seen:
                errors.append(f"{p.name}: its bases go round")
                break
            seen.add(at.name)
    return errors


# A profile exported to a file of its own (Presets.export_to / import_from).
EXPORT_FORMAT = "nativ64-launcher profile"


def presets_file(config: Path, engine: str) -> Path:
    """The user's presets of an engine: larp's are presets.json (as before the engines)."""
    return config / ("presets.json" if engine == "larp" else f"presets-{engine}.json")


ENGINE_LAYOUT = "profiles-by-engine"


def separate_engine_profiles(config: Path) -> Path | None:
    """Once, before the engines' separate profile lists are used: copies today's settings.json and
    presets.json to a backup folder (nothing is moved: presets.json stays the larp list as it is),
    then marks the layout. Returns the backup folder, or None when there was nothing to do."""
    marker = config / ENGINE_LAYOUT
    if marker.exists():
        return None
    found = [config / n for n in ("settings.json", "presets.json") if (config / n).is_file()]
    backup = None
    if found:
        backup = config / "backup-before-engines"
        n = 1
        while backup.exists():
            n += 1
            backup = config / f"backup-before-engines-{n}"
        backup.mkdir(parents=True)
        for f in found:
            shutil.copy2(f, backup / f.name)
            if (backup / f.name).read_bytes() != f.read_bytes():
                raise OSError(f"the backup copy of {f} differs from it")
    config.mkdir(parents=True, exist_ok=True)
    _atomic_write(marker, "Each engine has its own profile list: presets.json is larp's, presets-vkx.json vkx's.\n")
    return backup


class Presets:
    """An engine's profile list: the user's presets (presets.json for larp, presets-<engine>.json
    for another) and the engine's built-in profiles (profiles.toml), one list. A preset of the
    user's with a built-in's name takes its place."""

    def __init__(self, path: Path, profiles: Path = PROFILES, engine: str = "larp"):
        self.path = path
        self.profiles_path = profiles
        self.engine = engine
        self._profiles: dict[str, Profile] | None = None

    def user(self) -> dict[str, dict]:
        """The user's presets, as presets.json holds them."""
        try:
            data = json.loads(self.path.read_text(encoding="utf-8"))
        except (FileNotFoundError, ValueError):
            return {}
        return {str(k): v for k, v in dict(data).items() if isinstance(v, dict)}

    def profiles(self) -> dict[str, Profile]:
        if self._profiles is None:
            every = load_profiles(self.profiles_path) if self.profiles_path.is_file() else {}
            self._profiles = {n: p for n, p in every.items() if p.engine == self.engine}
        return self._profiles

    def is_builtin(self, name: str) -> bool:
        """Whether the name in the list is a built-in profile (no preset of the user's has it)."""
        return name in self.profiles() and name not in self.user()

    def profile(self, name: str, user: dict[str, dict] | None = None, seen: tuple[str, ...] = ()) -> dict:
        """The built-in profile as a preset: its base, then its values and extra line."""
        p = self.profiles()[name]
        if name in seen:
            raise ValueError(f"the bases of the profile {name!r} go round")
        user = self.user() if user is None else user
        if p.base_profile is not None:
            base = self.profile(p.base_profile, user, (*seen, name))
        elif p.base_preset is not None and p.base_preset in user:
            base = user[p.base_preset]
        else:
            base = {}
        values = {str(k): str(v) for k, v in dict(base.get("values", {})).items()}
        values.update(p.values)
        extra = " ".join(x for x in (str(base.get("extra", "")).strip(), p.extra) if x)
        if p.changes_only:
            return {"values": values, "extra": "", "changes_only": True}
        return {"values": values, "extra": extra}

    def all(self) -> dict[str, dict]:
        user = self.user()
        out = {name: self.profile(name, user) for name in self.profiles() if name not in user}
        out.update(user)
        return out

    def names(self) -> list[str]:
        profiles = self.profiles()
        return [*profiles, *sorted(self.user().keys() - profiles.keys(), key=str.casefold)]

    def save(self, name: str, snap: dict) -> None:
        """Saves a preset of the user's (under a built-in's name too: it then takes its place)."""
        name = name.strip()
        if not name:
            raise ValueError("a preset needs a name")
        data = self.user()
        data[name] = snap
        _atomic_write(self.path, json.dumps(data, indent=2, sort_keys=True) + "\n")

    def get(self, name: str) -> dict:
        user = self.user()
        if name in user:
            return user[name]
        if name in self.profiles():
            return self.profile(name, user)
        raise KeyError(name)

    def rename(self, old: str, new: str) -> None:
        """Renames a preset of the user's (a built-in profile keeps its name)."""
        new = new.strip()
        data = self.user()
        if old not in data:
            raise ValueError(f"{old!r} is a built-in profile; it cannot be renamed" if old in self.profiles()
                             else f"no preset {old!r}")
        if not new:
            raise ValueError("a preset needs a name")
        if new in data and new != old:
            raise ValueError(f"there is already a preset {new!r}")
        data[new] = data.pop(old)
        _atomic_write(self.path, json.dumps(data, indent=2, sort_keys=True) + "\n")

    def export_to(self, name: str, file: Path) -> None:
        """Writes the profile to a file of its own, which says its engine."""
        snap = self.get(name)
        data = {"format": EXPORT_FORMAT, "engine": self.engine, "name": name,
                "values": dict(snap.get("values", {})), "extra": str(snap.get("extra", ""))}
        if snap.get("changes_only") is True:
            data["changes_only"] = True
        _atomic_write(file, json.dumps(data, indent=2, sort_keys=True) + "\n")

    def import_from(self, file: Path) -> str:
        """Adds the profile of an exported file to this engine's list; returns its name. A file of
        another engine's profile is refused."""
        try:
            data = json.loads(file.read_text(encoding="utf-8"))
        except (OSError, ValueError) as e:
            raise ValueError(f"{file.name} is not a profile file: {e}") from e
        if not isinstance(data, dict) or data.get("format") != EXPORT_FORMAT:
            raise ValueError(f"{file.name} is not a profile exported by the launcher")
        engine = data.get("engine")
        if engine != self.engine:
            label = ENGINE_LABELS.get(engine, str(engine))
            raise ValueError(f"{file.name} is a profile of the {label} engine. Switch the engine to "
                             f"{label} to import it.")
        name = str(data.get("name", "")).strip() or file.stem
        base, n = name, 1
        while name in self.user() or name in self.profiles():
            n += 1
            name = f"{base} ({n})"
        snap = {"values": {str(k): str(v) for k, v in dict(data.get("values", {})).items()},
                "extra": str(data.get("extra", ""))}
        if data.get("changes_only") is True:
            snap["changes_only"] = True
        self.save(name, snap)
        return name

    def delete(self, name: str) -> None:
        """Deletes the user's preset of that name. A built-in profile cannot be deleted."""
        data = self.user()
        if data.pop(name, None) is not None:
            _atomic_write(self.path, json.dumps(data, indent=2, sort_keys=True) + "\n")
        elif name in self.profiles():
            raise ValueError(f"{name!r} is a built-in profile; it cannot be deleted")
