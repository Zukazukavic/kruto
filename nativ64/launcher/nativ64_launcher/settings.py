"""The switch table, the two settings files, named presets and the built-in profiles.

VICTORY_* choices live in victory-settings.txt for compatibility with existing installs
(KEY=value lines, an empty value unsets the switch). The launcher changes only the line
of the switch that changed and leaves every other line as it was. Every other choice
lives in the launcher's own settings.json.

Presets are the user's, in presets.json. Built-in profiles come with the launcher
(profiles.toml) and are listed with them; a preset of the same name takes a built-in's place.
"""

from __future__ import annotations

import json
import os
import re
import tempfile
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

TABLE = Path(__file__).with_name("switches.toml")
PROFILES = Path(__file__).with_name("profiles.toml")
KEY = re.compile(r"^[A-Z0-9_]+$")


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

    @property
    def in_victory_file(self) -> bool:
        return self.apply == "env" and bool(self.var) and self.var.startswith("VICTORY_")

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

    def by_id(self, sid: str) -> Switch:
        for s in self.switches:
            if s.id == sid:
                return s
        raise KeyError(sid)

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
    switches = []
    for e in data["switch"]:
        var = e.get("var")
        sid = e.get("id") or var
        choices = [Choice(c["value"], c["label"], tuple(c.get("aliases", ()))) for c in e["choices"]]
        s = Switch(sid, var, e["group"], e["label"], e["description"], e.get("default", ""), choices,
                   bool(e.get("experiment", False)), e.get("apply", "env"), bool(e.get("free", False)))
        if s.group not in known:
            raise ValueError(f"{sid}: unknown group {s.group}")
        if s.choice_for(s.default) is None:
            raise ValueError(f"{sid}: the default {s.default!r} is not one of its choices")
        switches.append(s)
    ids = [s.id for s in switches]
    if len(ids) != len(set(ids)):
        raise ValueError("two switches share an id")
    return Table(groups, switches)


# victory-settings.txt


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


def read_victory_file(path: Path) -> dict[str, str]:
    """Every VICTORY_* line of the file, in order (the last of a key wins), menu keys included."""
    out: dict[str, str] = {}
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except FileNotFoundError:
        return out
    for line in text.splitlines():
        kv = parse_line(line)
        if kv and kv[0].startswith("VICTORY_"):
            out.pop(kv[0], None)
            out[kv[0]] = kv[1]
    return out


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


def update_victory_file(path: Path, changes: dict[str, str | None]) -> None:
    """Sets (str) or removes (None) the given keys' lines; every other line stays as it is.

    A removed key means "back to the default" (no line at all), which is not the same as
    an empty value (unset)."""
    try:
        text = path.read_bytes().decode("utf-8", errors="surrogateescape")
    except FileNotFoundError:
        text = ""
    eol = "\r\n" if "\r\n" in text else "\n"
    lines = text.splitlines(keepends=True)
    done: set[str] = set()
    out: list[str] = []
    for line in lines:
        kv = parse_line(line)
        if kv and kv[0] in changes:
            k = kv[0]
            if k in done or changes[k] is None:
                continue  # an earlier line already holds it, or it is removed
            ending = line[len(line.rstrip("\r\n")):] or eol
            out.append(f"{k}={changes[k]}{ending}")
            done.add(k)
        else:
            out.append(line)
    if out and not out[-1].endswith(("\n", "\r")):
        out[-1] += eol
    for k, v in changes.items():
        if v is not None and k not in done:
            out.append(f"{k}={v}{eol}")
    if not out and not path.exists():
        return
    _atomic_write(path, "".join(out))


# The launcher's own settings


@dataclass
class OwnSettings:
    values: dict[str, str] = field(default_factory=dict)  # switch id -> value
    extra: str = ""


def read_own(path: Path) -> OwnSettings:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (FileNotFoundError, ValueError):
        return OwnSettings()
    values = {str(k): str(v) for k, v in dict(data.get("values", {})).items()}
    return OwnSettings(values, str(data.get("extra", "")))


def write_own(path: Path, own: OwnSettings) -> None:
    _atomic_write(path, json.dumps({"values": own.values, "extra": own.extra}, indent=2, sort_keys=True) + "\n")


class Store:
    """The choices of every switch, read from and written to the two files."""

    def __init__(self, table: Table, victory_file: Path, own_file: Path):
        self.table = table
        self.victory_file = victory_file
        self.own_file = own_file

    def file_lines(self) -> dict[str, str]:
        return read_victory_file(self.victory_file)

    def own(self) -> OwnSettings:
        return read_own(self.own_file)

    def values(self) -> dict[str, str]:
        """Each switch's value now: its line or setting, else its default."""
        file = self.file_lines()
        own = self.own().values
        out = {}
        for s in self.table.switches:
            if s.in_victory_file:
                out[s.id] = file.get(s.var, s.default)
            else:
                out[s.id] = own.get(s.id, s.default)
        return out

    def extra(self) -> str:
        return self.own().extra

    def set_many(self, values: dict[str, str], extra: str | None = None) -> None:
        """Stores the given choices. A default is stored as no line / no entry."""
        file_changes: dict[str, str | None] = {}
        own = self.own()
        current = self.values()
        own_changed = False
        for sid, value in values.items():
            s = self.table.by_id(sid)
            if s.in_victory_file:
                if current[sid] == value:
                    continue  # unchanged: its line (if any) stays as it is
                file_changes[s.var] = None if s.is_default(value) else value
            else:
                if s.is_default(value):
                    own_changed |= own.values.pop(sid, None) is not None
                elif own.values.get(sid) != value:
                    own.values[sid] = value
                    own_changed = True
        if extra is not None and extra != own.extra:
            own.extra = extra
            own_changed = True
        if file_changes:
            update_victory_file(self.victory_file, file_changes)
        if own_changed:
            write_own(self.own_file, own)

    def set(self, sid: str, value: str) -> None:
        self.set_many({sid: value})

    def defaults(self) -> None:
        """Every known switch back to its default and the extra line emptied.
        Lines of switches the launcher does not know stay in the file."""
        self.set_many({s.id: s.default for s in self.table.switches}, extra="")

    def snapshot(self) -> dict:
        return {"values": self.values(), "extra": self.extra()}

    def apply_snapshot(self, snap: dict) -> None:
        vals = {s.id: s.default for s in self.table.switches}
        for k, v in dict(snap.get("values", {})).items():
            if k in vals:
                vals[k] = str(v)
        self.set_many(vals, extra=str(snap.get("extra", "")))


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
        out[name] = Profile(name, {str(k): str(v) for k, v in dict(e.get("values", {})).items()}, str(extra),
                            bool(e.get("played", False)), str(e.get("about", "")),
                            base.get("profile"), base.get("preset"))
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
        if p.base_profile is not None and p.base_profile not in profiles:
            errors.append(f"{p.name}: no built-in profile {p.base_profile!r} to start from")
        errors += [f"{p.name}: {e}" for e in parse_extra(p.extra)[1]]
        seen, at = {p.name}, p
        while at.base_profile in profiles:
            at = profiles[at.base_profile]
            if at.name in seen:
                errors.append(f"{p.name}: its bases go round")
                break
            seen.add(at.name)
    return errors


class Presets:
    """The user's presets (presets.json) and the built-in profiles (profiles.toml), one list.
    A preset of the user's with a built-in's name takes its place."""

    def __init__(self, path: Path, profiles: Path = PROFILES):
        self.path = path
        self.profiles_path = profiles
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
            self._profiles = load_profiles(self.profiles_path) if self.profiles_path.is_file() else {}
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

    def delete(self, name: str) -> None:
        """Deletes the user's preset of that name. A built-in profile cannot be deleted."""
        data = self.user()
        if data.pop(name, None) is not None:
            _atomic_write(self.path, json.dumps(data, indent=2, sort_keys=True) + "\n")
        elif name in self.profiles():
            raise ValueError(f"{name!r} is a built-in profile; it cannot be deleted")
