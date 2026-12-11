"""Local owner switch. Never infer ownership from a profile or the parent process."""

import re
import subprocess
from dataclasses import replace

SWITCH = "owner-durables"
ENV = "LARP_OWNED_DURABLES"


def capable(binary):
    try:
        result = subprocess.run([binary, "--check", "--build-features"], capture_output=True, timeout=2)
    except (OSError, subprocess.TimeoutExpired):
        return False
    return result.returncode == 0 and SWITCH.encode() in result.stdout.splitlines()


def visible_table(table, paths):
    # Players without the ids file see no switch and no warning; owners get it by default.
    if capable(paths.larp_binary) and (paths.config / "owned-addons.txt").is_file():
        return table
    return replace(table, switches=[s for s in table.switches if s.id != SWITCH])


def apply(c, paths, table, values):
    # Base mode wins even over a stale saved extra line or inherited environment.
    c.set.pop(ENV, None)
    if ENV not in c.unset:
        c.unset.append(ENV)
    c.source[ENV] = "launcher"
    if values.get(SWITCH) != "owned" or not any(s.id == SWITCH for s in table.switches):
        return
    if c.set.get("NATIV64_RUN") != str(paths.larp_binary):
        c.warnings.append("Owned add-ons requires the checkout's installed runner; base game only.")
        return
    path = paths.config / "owned-addons.txt"
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        # The file can vanish between the visibility check and the run; fall back, never block.
        c.warnings.append(f"Owned add-ons: {path} is missing; base game only. "
                          "Create it with the store IDs of your add-ons, separated by commas.")
        return
    except (OSError, UnicodeError) as e:
        c.errors.append(f"Cannot read {path}: {e}. Enter the store IDs of your add-ons, separated by commas.")
        return
    ids = [part.strip() for part in text.split(",") if part.strip()]
    if not all(re.fullmatch(r"[A-Za-z0-9]+", item) for item in ids):
        c.errors.append(f"Expected comma-separated alphanumeric store IDs in {path}.")
    elif ids:
        c.set[ENV] = ",".join(ids)
        c.unset.remove(ENV)
