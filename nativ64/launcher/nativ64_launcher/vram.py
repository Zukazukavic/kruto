"""Video-memory (VRAM) detection and the launcher's VRAM estimate.

Two halves:

* `available_gb` reads the graphics card's video memory from the system. AMD cards report it
  through sysfs (`mem_info_vram_total`, already carried by `cards.Device`); NVIDIA cards report
  it in `/proc/driver/nvidia/gpus/<address>/information`. The card the run is aimed at is the
  one whose vendor matches the Graphics card setting.
* `estimate_gb` turns the graphics choices into a *rough* VRAM figure. It is a transparent
  heuristic, not a measurement: the game's own memory use is not readable from outside, so the
  numbers are an order-of-magnitude guide that reacts to the settings and warns when the
  estimate approaches or exceeds the card's memory.

The estimate is shown in the Graphics & VRAM page and is intentionally conservative.
"""

from __future__ import annotations

import re
from pathlib import Path

from .paths import Paths

# 1080p in pixels: the reference point of the model.
FHD = 1920 * 1080
NVIDIA_INFO = Path("/proc/driver/nvidia/gpus")
# "Video RAM (total available memory) : 24564 MiB" and the shorter "Video Ram: ... MiB".
NVIDIA_VRAM = re.compile(r"video\s*ram[^0-9]*([0-9][0-9,\.]*)\s*mib", re.IGNORECASE)


def _preferred(devices) -> list:
    """The best cards of a set: discrete first, then the most video memory."""
    if not devices:
        return []
    rank = lambda d: (not d.integrated, d.vram)  # noqa: E731
    best = max(map(rank, devices))
    return [d for d in devices if rank(d) == best]


def _nvidia_vram(address: str) -> int | None:
    """A NVIDIA card's video memory in bytes, from its /proc information file."""
    try:
        text = (NVIDIA_INFO / address / "information").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    m = NVIDIA_VRAM.search(text)
    if not m:
        return None
    try:
        mib = float(m.group(1).replace(",", ""))
    except ValueError:
        return None
    return int(mib * 1024 * 1024)


def available_gb(paths: Paths, card: str) -> float | None:
    """The selected card's video memory in GiB, or None when it cannot be read.

    `card` is the Graphics card setting's value (`nvidia` / `amd`). The matching, preferred
    render device is chosen; its video memory is returned.
    """
    want = {"nvidia": "nvidia", "amd": "amd"}.get(card, "nvidia")
    devices = [d for d in paths.detected.devices if d.vendor == want and d.render]
    for d in _preferred(devices):
        if d.vendor == "amd":
            vram = d.vram
        else:
            vram = _nvidia_vram(d.address)
        if vram:
            return vram / 2 ** 30
    return None


def parse_resolution(text: str) -> tuple[int, int] | None:
    """'3840x2160' (or '3840X2160') as (w, h), or None."""
    m = re.fullmatch(r"\s*(\d{2,5})\s*[xX]\s*(\d{2,5})\s*", text or "")
    if not m:
        return None
    return int(m.group(1)), int(m.group(2))


def _quality(value: str, table: dict[str, float], default: float) -> float:
    """A quality choice's multiplier: its value, or the default when it is unset/preset."""
    return table.get((value or "").strip().lower(), default)


# Quality multipliers. Unset ("preset's") leans conservative.
TEXTURE = {"low": 0.70, "medium": 0.85, "high": 1.00, "ultra": 1.25}
SHADOW = {"low": 0.70, "medium": 0.88, "high": 1.05, "ultra": 1.30}
TERRAIN = {"low": 0.75, "medium": 0.90, "high": 1.05, "ultra": 1.25}
LOD = {"75": 0.80, "100": 0.95, "125": 1.05, "150": 1.15, "200": 1.30, "300": 1.50}


def estimate_gb(values: dict[str, str], engine: str) -> float:
    """A rough VRAM figure (GiB) for the graphics choices in `values`.

    The model is linear in the render resolution and additive over the memory pools the
    settings clearly move: the render targets/swapchain, the texture pool, ray-tracing
    buffers, shadow maps and the terrain/LOD streaming pool. It is a guide, not a promise.
    """
    resolution = parse_resolution(values.get("LARP_RESOLUTION", ""))
    if resolution is None:
        size = values.get("NATIV64_WINDOW_SIZE", "")
        resolution = parse_resolution(size)
    if resolution is None:
        resolution = (1920, 1080)
    w, h = resolution
    pixels = w * h

    # The resolution the game renders at: an active upscaler scales it down.
    upscaler = (values.get("LARP_UPSCALER", "off") or "off").strip().lower()
    scale_text = (values.get("LARP_UPSCALER_SCALE", "") or "").strip()
    if upscaler in ("dlss", "fsr", "fsr4") and scale_text:
        try:
            render_scale = max(0.1, min(1.0, float(scale_text)))
        except ValueError:
            render_scale = 1.0
    else:
        render_scale = 1.0
    render_pixels = pixels * render_scale * render_scale
    rel = render_pixels / FHD  # 1.0 at 1080p

    # Render targets, g-buffer and swapchain.
    base = 0.50 + 1.05 * rel

    # Texture pool: grows with the texture quality and the render resolution.
    textures = 1.15 * _quality(values.get("NATIV64_VKX_TEXTURE_QUALITY", ""), TEXTURE, 0.90) * (0.8 + 0.3 * rel)

    # Ray tracing: BVH/RT detail turns the big RT buffers on.
    rt_detail = (values.get("NATIV64_VKX_BVH_QUALITY", "") or "").strip().lower()
    rt_on = bool(rt_detail) and rt_detail not in ("off", "none", "preset's")
    rt = 2.6 * rel if rt_on else 0.55 * rel

    # Shadow maps.
    shadow = 0.85 * _quality(values.get("NATIV64_VKX_SHADOW_QUALITY", ""), SHADOW, 0.90) * (0.7 + 0.4 * rel)

    # Terrain and LOD streaming.
    terrain = 0.45 * _quality(values.get("NATIV64_VKX_TERRAIN_QUALITY", ""), TERRAIN, 0.90)
    lod_text = (values.get("NATIV64_VKX_LOD_SCALE", "") or "").strip()
    lod = 0.40 * _quality(lod_text, LOD, 1.00)

    total = base + textures + rt + shadow + terrain + lod
    return round(max(0.4, total), 2)


def warning(estimate: float, available: float | None) -> str:
    """A one-line warning when the estimate is at or over the card's memory."""
    if not available:
        return ""
    if estimate >= available:
        return (f"The estimate reaches {estimate:.1f} GB, over the card's {available:.1f} GB: "
                "lower a quality setting or the render scale.")
    if estimate >= 0.85 * available:
        return (f"The estimate is {estimate:.1f} GB of the card's {available:.1f} GB: "
                "little headroom left.")
    return ""
