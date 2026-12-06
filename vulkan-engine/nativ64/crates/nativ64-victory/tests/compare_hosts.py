"""Run one synthetic console client in separate direct and reference processes."""
import argparse
import os
import re
from pathlib import Path
import subprocess
import sys
import struct
import math
import tempfile


def compare(direct, reference):
    if len(direct) != 72 or len(reference) != len(direct):
        raise ValueError("expected two 36-byte frame readbacks")
    for frame in range(2):
        start = 36 * frame
        a, b = direct[start:start + 36], reference[start:start + 36]
        if a[:4] != b[:4]:
            raise ValueError(f"frame {frame} integer mismatch {a[:4].hex()} vs {b[:4].hex()}")
        for i, (x, y) in enumerate(zip(a[4:], b[4:])):
            if abs(x - y) > 1:
                raise ValueError(f"frame {frame} pixel {i // 4} channel {i % 4}: {x} vs {y}")


def compare_views(kind, direct, reference):
    a, b = (struct.unpack("<8f", data) for data in (direct, reference))
    for i, (x, y) in enumerate(zip(a, b)):
        if kind in ("half", "rgb11", "bc6h"):
            # One half ULP at the channel's magnitude, including subnormals.
            _, exponent = math.frexp(max(abs(x), abs(y)))
            tolerance = max(2.0 ** -24, 2.0 ** (exponent - 11))
        elif kind in ("depth", "d32s8", "d24s8"):
            tolerance = 2.0 ** -23
        elif kind == "d16":
            tolerance = 1.0 / 65535
        elif kind == "rgb10":
            # The fixture keeps the two-bit alpha at its exactly representable endpoint.
            tolerance = 1e-6 if i % 4 == 3 else 1.0 / 1023
        else:
            tolerance = 1.0 / 255
        if not math.isfinite(x) or not math.isfinite(y) or abs(x - y) > tolerance + 1e-8:
            raise ValueError(f"{kind} view channel {i}: {x} vs {y}, tolerance {tolerance}")


def controls():
    data = bytes([53] * 72)
    for offset, delta, allowed in [(0, 1, False), (40, 1, True), (71, 2, False)]:
        edited = bytearray(data)
        edited[offset] += delta
        try:
            compare(data, edited)
        except ValueError:
            if allowed:
                raise
        else:
            if not allowed:
                raise AssertionError("comparison accepted a changed input")


    first = struct.pack("<8f", *([0.0] * 8))
    edited = struct.pack("<8f", 1.0 / 255, *([0.0] * 7))
    compare_views("array", first, edited)
    try:
        compare_views("rgb10", first, edited)
    except ValueError:
        pass
    else:
        raise AssertionError("10-bit comparison accepted a four-code difference")


def check_boundary(binary, env):
    source = Path(__file__).with_name("d3d12-boundary.c")
    with tempfile.TemporaryDirectory() as tmp:
        probe = Path(tmp, "boundary.so")
        subprocess.run(["cc", "-shared", "-fPIC", "-O2", "-o", str(probe), str(source)], check=True)
        env = {**env, "LD_PRELOAD": str(probe), "VKD3D_SHADER_CACHE_PATH": tmp}
        command = [str(binary.resolve()), "--renderer-self-test", "--root-bindings"]
        direct = subprocess.run(command, env={**env, "NATIV64_VICTORY_HOST": "vulkan"}, timeout=90)
        if direct.returncode == 77:
            print("SKIP direct_d3d12_boundary: direct shader device unavailable")
            return 77
        direct.check_returncode()
        env.pop("NATIV64_VICTORY_HOST", None)
        reference = subprocess.run(command, env=env, capture_output=True, text=True, timeout=90)
        if reference.returncode != 86 or "reference call: D3D12CreateDevice" not in reference.stderr:
            raise ValueError("D3D12 interception did not catch the reference device creation")
    print("PASS direct_d3d12_boundary: direct output matched with PC D3D12 entry points trapped")
    return 0


# What the reference D3D12 host does not do, each with the line it prints when a workload
# needs it. The game never asks for these, so the reference was never taught them. The
# direct host has passed its own oracle by the time one of these is looked for. A reference
# failure that matches none of them stays a failure.
REFERENCE_GAPS = (
    ("a destination corner other than the footprint's",
     "no texture-to-buffer copy to a corner other than the footprint's"),
    ('method not implemented object="command list" slot=0x1b8',
     "command-list method 55 (slot 0x1b8) is not implemented"),
    ("no argument clamp: indirect execution dropped",
     "indirect execution needs the DirectX Shader Compiler library, which is not installed"),
    ("console image xor, pass 0: [0.0, 0.0, 0.0, 0.0]",
     "bytes the CPU writes into a render target's XOR-addressed memory are not uploaded"),
)
REFERENCE_DEPTH_GAP = re.compile(r"console image (depth|d16|d24s8|d32s8), pass 0: \[0\.0, 0\.0, 0\.0, 1\.0\]")


def reference_gap(output):
    for marker, reason in REFERENCE_GAPS:
        if marker in output:
            return reason
    if REFERENCE_DEPTH_GAP.search(output):
        return "bytes the CPU writes into a depth texture's memory are not uploaded"
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--check-boundary", action="store_true")
    parser.add_argument("--raster", action="store_true")
    parser.add_argument("--root-bindings", action="store_true")
    parser.add_argument("--placed-heap", action="store_true")
    parser.add_argument("--msaa", action="store_true")
    parser.add_argument("--indirect", action="store_true")
    parser.add_argument("--device11", action="store_true")
    parser.add_argument("--quarter-alpha", action="store_true")
    parser.add_argument("--image-views", choices=("half", "rgb10", "rgb11", "bc1", "bc2", "bc3", "bc4", "bc5", "bc6h", "bc7", "depth", "d16", "d24s8", "d32s8", "array", "cube", "volume", "xor", "cpu-edit"))
    args = parser.parse_args()
    controls()
    env = {**os.environ, "NATIV64_D3D12": "victory", "NATIV64_WINDOW": "headless",
           "NATIV64_AUDIO": "null", "VICTORY_PANEL": "0",
           "VKD3D_FILTER_DEVICE_NAME": os.environ.get("VICTORY_VK_DEVICE", "")}
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("DISPLAY", None)
    if args.check_boundary:
        return check_boundary(args.binary, env)
    with tempfile.TemporaryDirectory() as tmp:
        env["VKD3D_SHADER_CACHE_PATH"] = tmp
        results = {}
        for host in ("vulkan", "d3d12"):
            path = Path(tmp, host)
            child = env.copy()
            if host == "vulkan":
                child["NATIV64_VICTORY_HOST"] = host
            else:
                child.pop("NATIV64_VICTORY_HOST", None)
            command = [str(args.binary.resolve()), "--renderer-self-test", "--render-only",
                       "--output", str(path)]
            if args.raster:
                command.append("--raster")
            if args.root_bindings:
                command.append("--root-bindings")
            if args.placed_heap:
                command.append("--placed-heap")
            if args.device11:
                command.append("--device11")
            if args.image_views:
                command.extend(["--image-views", args.image_views])
            if args.msaa:
                command.append("--msaa")
            if args.indirect:
                command.append("--indirect")
            if args.quarter_alpha:
                command.append("--quarter-alpha")
            if host == "vulkan":
                proc = subprocess.run(command, env=child, timeout=90)
            else:
                # The renderer's log lines and the client's verdict, kept to look for a gap.
                proc = subprocess.run(command, env=child, timeout=90, stdout=subprocess.PIPE,
                                      stderr=subprocess.STDOUT, text=True, errors="replace")
                sys.stdout.write(proc.stdout)
                sys.stdout.flush()
            if proc.returncode == 77:
                print(f"SKIP console differential: {host} device unavailable")
                return 77
            if host == "d3d12" and proc.returncode:
                gap = reference_gap(proc.stdout)
                if gap:
                    print(f"SKIP console differential: the reference host cannot run this workload: {gap}")
                    return 77
            proc.check_returncode()
            results[host] = path.read_bytes()
        if args.raster:
            direct, reference = results["vulkan"], results["d3d12"]
            if len(direct) != 6144 or len(reference) != len(direct):
                raise ValueError("expected six 16x16 color targets")
            for i, (a, b) in enumerate(zip(direct, reference)):
                if abs(a - b) > 1:
                    raise ValueError(f"raster target {i // 1024}, pixel {(i % 1024) // 4} differs")
            print("PASS console differential: six MRT and depth readbacks")
            return 0
        if args.root_bindings:
            if len(results["vulkan"]) != 128 or results["d3d12"] != results["vulkan"]:
                raise ValueError("root/table integer outputs differ")
            print("PASS console differential: four root binding controls")
            return 0
        if args.placed_heap:
            if len(results["vulkan"]) != 8 or results["d3d12"] != results["vulkan"]:
                raise ValueError("placed heap readbacks differ")
            print("PASS console differential: placed heap words")
            return 0
        if args.image_views:
            compare_views(args.image_views, results["vulkan"], results["d3d12"])
            print(f"PASS console differential: two {args.image_views} views")
            return 0
        compare(results["vulkan"], results["d3d12"])
    print("PASS console differential: two integer words and sixteen sampled or copied RGBA pixels")
    return 0


if __name__ == "__main__":
    sys.exit(main())
