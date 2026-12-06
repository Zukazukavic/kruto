"""The hang watcher, started next to a run (python3 -I hangwatch.py --dir D --pid P --start T).

Once loading has begun ('decoration bake' in the log), if the log shows no frame or
pipeline progress for 20 s while the title lives, every thread's stack is written to
<run dir>/stacks-<n>.txt (at most twice). It ends when the run's wrapper and title are gone.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from nativ64_launcher import procs  # noqa: E402

BEGUN = b"decoration bake"
PROGRESS = re.compile(rb"first bind pipeline|frame saved|decoration bake|skin-bake|host pipeline shaders|frame times:")
DUMP = ["timeout", "25", "gdb", "-p", "{pid}", "-batch", "-ex", "set pagination off", "-ex", "thread apply all bt 14"]


class LogCounter:
    """Reads the log as it grows and counts its progress lines."""

    def __init__(self, path: Path):
        self.path = path
        self.offset = 0
        self.rest = b""
        self.count = 0
        self.begun = False

    def poll(self) -> None:
        try:
            with open(self.path, "rb") as f:
                f.seek(self.offset)
                data = f.read()
        except FileNotFoundError:
            return
        self.offset += len(data)
        lines = (self.rest + data).split(b"\n")
        self.rest = lines.pop()
        for line in lines:
            if BEGUN in line:
                self.begun = True
            if PROGRESS.search(line):
                self.count += 1


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", required=True)
    ap.add_argument("--pid", type=int, required=True)
    ap.add_argument("--start", type=int, required=True)
    ap.add_argument("--name", default=procs.TITLE)
    ap.add_argument("--interval", type=float, default=2.0)
    ap.add_argument("--still", type=float, default=20.0)
    ap.add_argument("--most", type=int, default=2)
    ap.add_argument("--dump", nargs="+", default=DUMP, help="stack command; {pid} is replaced")
    a = ap.parse_args(argv)

    d = Path(a.dir)
    log = LogCounter(d / "title.log")
    written, last, still = 0, -1, 0.0
    while True:
        time.sleep(a.interval)
        log.poll()
        titles = procs.descendants_named(a.pid, a.start, a.name)
        if not titles:
            if not procs.alive(a.pid, a.start):
                return 0
            continue
        if not log.begun:
            continue
        if log.count == last:
            still += a.interval
        else:
            still, last = 0.0, log.count
        if still >= a.still and written < a.most:
            written += 1
            still = 0.0
            out = d / f"stacks-{written}.txt"
            cmd = [w.replace("{pid}", str(titles[0].pid)) for w in a.dump]
            with open(out, "wb") as f:
                f.write(time.strftime("%H:%M:%S\n").encode())
                f.flush()
                try:
                    subprocess.run(cmd, stdout=f, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, timeout=60)
                except (OSError, subprocess.TimeoutExpired) as e:
                    f.write(f"{e}\n".encode())
            print(f"stacks written: {out}", flush=True)


if __name__ == "__main__":
    sys.exit(main())
