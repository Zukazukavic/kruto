"""Finding the AMD card for a run: its PCI address (for DRI_PRIME) and Mesa's radv manifest
(for the Vulkan loader). Read from sysfs, pci.ids and the ICD folder; the folders are fields
of Paths, so the tests give their own.

A card is a render node under /sys/class/drm with AMD's PCI vendor whose pci.ids name holds
the card's name, as the larp prepare matches it (crates/nativ64-larp/src/prepare.rs,
`Host::of` and `pci_name`). The name matters: the integrated Radeon 610M is AMD's too.
"""

from __future__ import annotations

import functools
import re
from pathlib import Path

AMD_VENDOR = 0x1002
# Mesa's radv manifests, the 64-bit one first.
RADEON_ICDS = ("radeon_icd.x86_64.json", "radeon_icd.json")


def pci_name(ids: str, vendor: int, device: int) -> str:
    """`<vendor name> <device name>` from pci.ids text (empty parts when not listed)."""
    v, d = f"{vendor:04x}  ", f"\t{device:04x}  "
    lines = iter(ids.splitlines())
    for line in lines:
        if line.startswith(v):
            vendor_name = line[len(v):]
            break
    else:
        return ""
    device_name = ""
    for line in lines:
        if not (line.startswith("\t") or line.startswith("#")):
            break
        if line.startswith(d):
            device_name = line[len(d):]
            break
    return f"{vendor_name} {device_name}".strip()


def _hex(path: Path) -> int | None:
    try:
        return int(path.read_text().strip().removeprefix("0x"), 16)
    except (OSError, ValueError):
        return None


@functools.lru_cache(maxsize=16)
def _amd_cards(drm: str, ids_file: str, name: str) -> tuple[str, ...]:
    try:
        ids = Path(ids_file).read_text(encoding="utf-8", errors="replace")
    except OSError:
        ids = ""
    found = []
    try:
        nodes = sorted(Path(drm).glob("renderD*"))
    except OSError:
        nodes = []
    for node in nodes:
        vendor, device = _hex(node / "device" / "vendor"), _hex(node / "device" / "device")
        if vendor != AMD_VENDOR or device is None:
            continue
        if name in pci_name(ids, vendor, device):
            found.append((node / "device").resolve().name)
    return tuple(dict.fromkeys(found))


def amd_cards(drm: Path, ids_file: Path, name: str) -> list[str]:
    """The PCI addresses (0000:05:00.0) of the AMD render nodes whose pci.ids name holds `name`."""
    return list(_amd_cards(str(drm), str(ids_file), name))


def dri_prime(address: str) -> str:
    """Mesa's DRI_PRIME value for a PCI address: `pci-0000_05_00_0!` (the `!` makes it the only
    card Mesa's device selection offers). A value already in that form is kept."""
    if address.startswith("pci-"):
        return address
    return "pci-" + re.sub(r"[:.]", "_", address) + "!"


def radeon_icd(folder: Path) -> Path | None:
    """Mesa's radv manifest in the loader's ICD folder, if there is one."""
    for name in RADEON_ICDS:
        if (folder / name).is_file():
            return folder / name
    others = sorted(folder.glob("radeon_icd*.json")) if folder.is_dir() else []
    return others[0] if others else None
