"""Exercise two independent compiler processes publishing into one module cache."""
import concurrent.futures
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def run(binary, directory, name):
    env = {**os.environ, "NATIV64_D3D12": "victory", "NATIV64_VICTORY_HOST": "vulkan",
           "NATIV64_WINDOW": "headless", "NATIV64_AUDIO": "null",
           "VICTORY_VK_CACHE_DIR": str(directory)}
    proc = subprocess.run([binary, "--renderer-self-test", "--image-views", name],
                          env=env, capture_output=True, text=True, timeout=90)
    if proc.returncode == 77:
        return None
    if proc.returncode:
        raise RuntimeError(proc.stdout + proc.stderr)
    match = re.search(r"^module-cache hits=(\d+) misses=(\d+)$", proc.stdout, re.MULTILINE)
    if not match or f"PASS console-image-{name} " not in proc.stdout:
        raise ValueError(f"missing shader readback or cache counters: {proc.stdout}")
    return tuple(map(int, match.groups()))


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp)

        def both():
            with concurrent.futures.ThreadPoolExecutor(2) as pool:
                jobs = [pool.submit(run, binary, directory, n) for n in ("half", "array")]
                return [j.result() for j in jobs]

        cold = both()
        if None in cold:
            print("SKIP overlapping_module_writers: device or sampled format unavailable")
            return 77
        warm = both()
        if cold != [(0, 1), (0, 1)] or warm != [(1, 0), (1, 0)]:
            raise ValueError(f"expected two distinct stored and reused programs: {cold}, {warm}")
        entries = list((directory / "modules").glob("*.module"))
        if len(entries) != 2:
            raise ValueError(f"expected two module records, found {len(entries)}")
        # Preserve both filenames. Corrupt one independently of compilation.
        data = bytearray(entries[0].read_bytes())
        data[-1] ^= 0x10
        entries[0].write_bytes(data)
        if sorted(both()) != [(0, 1), (1, 0)] or both() != warm:
            raise ValueError("the damaged entry was reused or the other program was lost")
    print("PASS overlapping_module_writers: both shader readbacks survived reload and repair")
    return 0


if __name__ == "__main__":
    sys.exit(main())
