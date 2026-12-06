"""Checks the direct Vulkan smoke test (scripts/test-direct-vulkan.sh) makes on each run.

  card            the Vulkan device the card's filter selects, from `vulkaninfo --summary`
  probe LOG       one probe process's log: which devices it made, no PC D3D12 call, and the
                  renderer's summary file when there is one
  frames FILE     the frame probe's readback: two frames whose pixels differ, and the integer
                  each frame read back after its fence
  elf BINARY      the libraries and D3D12 symbols a binary links
  summary DIR     the run's verdict, from the records the other commands wrote in DIR

The expected card comes from the environment the script sets: NATIV64_VK_EXPECT_NAME (a
regular expression for the device name), NATIV64_VK_EXPECT_LIB (one for the driver library
the Vulkan loader loads) and NATIV64_VK_EXPECT_DRIVER (a VkDriverId name, or empty).
NATIV64_VK_REQUIRE_SUMMARY=1: a probe process that made a device must leave the summary file.
Each command exits 0 when its check passes, 1 when it fails and 77 when it cannot be made.
"""
import argparse
import json
import os
import re
import struct
import subprocess
import sys
from pathlib import Path

# The loader prints one of these for each vkCreateDevice when VK_LOADER_DEBUG has "driver".
USING = re.compile(r'Using "(?P<name>[^"]*)" with driver: "(?P<lib>[^"]*)"')
TRAPPED = re.compile(r"^reference call: (\S+)", re.MULTILINE)
# What a direct-only process must not load or bind. libdxil-spirv-c-shared is the direct
# host's own shader converter and is allowed.
REFERENCE_LIB = re.compile(r"lib(vkd3d[\w.-]*|d3d12[\w.-]*|dxgi[\w.-]*|dxcompiler|dxil)\.so")
NONCES = (0x97BE321F, ((0x97BE321F << 9) | (0x97BE321F >> 23)) & 0xFFFFFFFF)


def expected():
    return (os.environ.get("NATIV64_VK_EXPECT_NAME", ""),
            os.environ.get("NATIV64_VK_EXPECT_LIB", ""),
            os.environ.get("NATIV64_VK_EXPECT_DRIVER", ""))


def record(directory, kind, **fields):
    if directory:
        with open(Path(directory, "checks.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps({"kind": kind, **fields}) + "\n")


def vulkaninfo_devices():
    """The GPU blocks of `vulkaninfo --summary`, in enumeration order."""
    out = subprocess.run(["vulkaninfo", "--summary"], capture_output=True, text=True,
                         timeout=60).stdout
    devices, current = [], None
    for line in out.splitlines():
        if re.match(r"^GPU\d+:", line.strip()):
            current = {}
            devices.append(current)
        elif current is not None and "=" in line:
            key, value = (part.strip() for part in line.split("=", 1))
            current[key] = value
    return devices


def api_at_least_13(version):
    major, minor = (int(x) for x in version.split(".")[:2])
    return (major, minor) >= (1, 3)


def check_card(args):
    """The device VIctory's filter picks (the first whose name contains VICTORY_VK_DEVICE,
    without regard to case, with Vulkan 1.3), and whether it is the card asked for."""
    name_re, _, driver = expected()
    filt = os.environ.get("VICTORY_VK_DEVICE", "").lower()
    try:
        devices = vulkaninfo_devices()
    except (OSError, subprocess.SubprocessError) as e:
        print(f"SKIP card identity: vulkaninfo unavailable ({e})")
        return 77
    picked = next((d for d in devices if filt in d.get("deviceName", "").lower()
                   and api_at_least_13(d.get("apiVersion", "0.0"))), None)
    if picked is None:
        names = ", ".join(d.get("deviceName", "?") for d in devices) or "none"
        print(f"SKIP card identity: no Vulkan 1.3 device matches {filt!r} (devices: {names})")
        return 77
    identity = {k: picked.get(k, "") for k in ("deviceName", "driverID", "driverName", "driverInfo",
                                               "driverVersion", "apiVersion", "vendorID",
                                               "deviceID", "deviceType", "deviceUUID")}
    record(args.record, "card", **identity)
    print("card: {deviceName}; {driverID} {driverInfo}; vendor {vendorID} device {deviceID}; "
          "uuid {deviceUUID}".format(**identity))
    problems = []
    if name_re and not re.search(name_re, identity["deviceName"]):
        problems.append(f"name {identity['deviceName']!r} is not /{name_re}/")
    if driver and identity["driverID"] != driver:
        problems.append(f"driver {identity['driverID']} is not {driver}")
    if problems:
        print("FAIL card identity: " + "; ".join(problems))
        return 1
    print("PASS card identity")
    return 0


def parse_summary(path):
    """The renderer's summary file (VICTORY_VK_DIAG_FILE, `format=victory-vk-diag 1`): one
    `key=value` a line, the value up to the end of the line. None when there is no file."""
    try:
        text = Path(path).read_text(encoding="utf-8", errors="replace")
    except FileNotFoundError:
        return None
    values = {}
    for line in text.splitlines():
        key, sep, value = line.partition("=")
        if sep:
            values[key.strip()] = value.strip()
    return values


def summary_problems(values, expect, name_re):
    """What the renderer's summary says against what the probe expects: `clean` (no fatal
    reason, the queue healthy, every attempted draw and dispatch retained), `refusal` (no
    fatal reason, a counted refusal) or `fatal` (a fatal reason). The device it names must be
    the card asked for whatever the probe."""
    problems = []
    if not values.get("format", "").startswith("victory-vk-diag "):
        return [f"unknown format {values.get('format')!r}"]
    device = values.get("device", "-")
    if device != "-" and name_re:
        m = re.search(r'name="([^"]*)"', device)
        if not m or not re.search(name_re, m.group(1)):
            problems.append(f"device {device!r} is not the card asked for (/{name_re}/)")
    if expect == "any":
        return problems
    fatal = values.get("fatal.reason") or ""
    stopped = values.get("queue") == "stopped"
    def number(key):
        v = values.get(key, "")
        return int(v) if v.isdigit() else None
    if expect in ("clean", "refusal") and (fatal or stopped):
        problems.append(f"fatal reason {fatal!r}, queue {values.get('queue')}")
    if expect == "fatal" and not (fatal or stopped):
        problems.append("no fatal reason")
    if expect == "clean":
        for work in ("draws", "dispatches"):
            a, r = number(f"{work}_attempted"), number(f"{work}_retained")
            if a is None or r is None:
                problems.append(f"no {work} figures")
            elif a != r:
                problems.append(f"{work} attempted {a} but retained {r}")
    if expect == "refusal" and values.get("first_counted.reason") is None:
        problems.append("no counted refusal")
    return problems


def check_probe(args):
    name_re, lib_re, _ = expected()
    log = Path(args.log).read_text(encoding="utf-8", errors="replace")
    devices = [(m["name"], m["lib"]) for m in USING.finditer(log)]
    trapped = TRAPPED.findall(log)
    problems = []
    if trapped:
        problems.append("PC D3D12 entry point called: " + ", ".join(sorted(set(trapped))))
    for name, lib in devices:
        if name_re and not re.search(name_re, name):
            problems.append(f"device {name!r} is not the card asked for (/{name_re}/)")
        if lib_re and not re.search(lib_re, lib):
            problems.append(f"driver {lib} is not /{lib_re}/")
    if args.devices == "one" and len(devices) != 1:
        problems.append(f"{len(devices)} Vulkan devices made, expected the direct host's one")
    if args.devices == "some" and not devices:
        problems.append("no Vulkan device made")
    summary = None
    if args.diag:
        summary = parse_summary(args.diag)
        if summary is None and devices and os.environ.get("NATIV64_VK_REQUIRE_SUMMARY") == "1":
            problems.append(f"no renderer summary in {args.diag}")
        if summary is not None:
            problems += [f"renderer summary: {p}" for p in summary_problems(summary, args.expect, name_re)]
    record(args.record, "probe", probe=args.label, rule=args.devices, devices=devices, trapped=trapped,
           summary=summary, expect=args.expect, problems=problems)
    if problems:
        for p in problems:
            print(f"FAIL {args.label}: {p}")
        return 1
    return 0


def check_frames(args):
    data = Path(args.file).read_bytes()
    problems = []
    if len(data) != 72:
        problems.append(f"{len(data)} bytes, expected two 36-byte frames")
    else:
        frames = [data[:36], data[36:]]
        for i, frame in enumerate(frames):
            word = struct.unpack_from("<I", frame)[0]
            if word != NONCES[i]:
                problems.append(f"frame {i} read {word:#x} after its fence, expected {NONCES[i]:#x}")
        changed = sum(1 for a, b in zip(frames[0][4:], frames[1][4:]) if abs(a - b) > 8)
        if changed == 0:
            problems.append("the two frames' pixels are the same")
    record(args.record, "frames", problems=problems)
    if problems:
        for p in problems:
            print(f"FAIL frames: {p}")
        return 1
    print("PASS frames: pixels changed between frames; each frame's integer read back after its fence")
    return 0


def check_elf(args):
    binary = Path(args.binary)
    needed = re.findall(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]",
                        subprocess.run(["readelf", "-d", str(binary)], capture_output=True,
                                       text=True, check=True).stdout)
    ldd = subprocess.run(["ldd", str(binary)], capture_output=True, text=True).stdout
    resolved = re.findall(r"^\s*(\S+) => (\S+)", ldd, re.MULTILINE)
    undefined = re.findall(r"^\s+U (D3D12\w+)", subprocess.run(
        ["nm", "-D", "--undefined-only", str(binary)], capture_output=True, text=True).stdout,
        re.MULTILINE)
    reference = sorted({n for n in needed if REFERENCE_LIB.search(n)}
                       | {n for n, _ in resolved if REFERENCE_LIB.search(n)})
    converter = [p for n, p in resolved if n.startswith("libdxil-spirv")]
    hosts = args.hosts.split()
    detail = (f"links {', '.join(reference) or 'no D3D12 library'}"
              f"{'; binds ' + ', '.join(sorted(set(undefined))) if undefined else ''}")
    if converter:
        detail += f"; converter {converter[0]}"
    record(args.record, "elf", label=args.label, hosts=hosts, reference=reference,
           undefined=sorted(set(undefined)), converter=converter)
    if not reference and not undefined:
        print(f"PASS {args.label}: {detail}")
        return 0
    if "d3d12" in hosts:
        print(f"SKIP {args.label}: a dual-host binary (hosts {' '.join(hosts)}) {detail}; "
              "the runtime checks stand for the direct path")
        return 77
    print(f"FAIL {args.label}: {detail}")
    return 1


def check_summary(args):
    records = []
    path = Path(args.dir, "checks.jsonl")
    if path.exists():
        records = [json.loads(line) for line in path.read_text().splitlines() if line.strip()]
    card = next((r for r in records if r["kind"] == "card"), None)
    probes = [r for r in records if r["kind"] == "probe"]
    frames = [r for r in records if r["kind"] == "frames"]
    elf = [r for r in records if r["kind"] == "elf"]
    passed = set(args.passed.split(",")) if args.passed else set()
    lines = []
    verdict = 0
    if card:
        lines.append("device: {deviceName}; {driverID} {driverInfo}; {vendorID}:{deviceID}; "
                     "uuid {deviceUUID}".format(**card))
    made = [d for r in probes for d in r["devices"]]
    seen = sorted({f"{n} via {lib}" for n, lib in made})
    identity_bad = [p for r in probes for p in r["problems"] if "device" in p or "driver" in p]
    if not made:
        lines.append("device identity: not observed (no probe made a device)")
        verdict = max(verdict, 77)
    elif identity_bad:
        lines.append(f"device identity: FAIL ({identity_bad[0]})")
        verdict = 1
    else:
        lines.append(f"device identity: pass ({len(made)} devices in {len(probes)} processes, "
                     f"all {'; '.join(seen)})")
    if not frames:
        lines.append("changed pixels: not checked")
        verdict = max(verdict, 77) if verdict != 1 else 1
    elif any(r["problems"] for r in frames):
        lines.append("changed pixels: FAIL")
        verdict = 1
    else:
        lines.append("changed pixels: pass (frame probe readback; the two-plane and frame-token "
                     "probes compare their presented pixels)")
    fence_probes = {"--memory-order --device11", "--memory-order --private"}
    if frames and not any(r["problems"] for r in frames) and fence_probes & passed:
        lines.append("fence publication: pass (frame probe integers behind their fences; "
                     + ", ".join(sorted(fence_probes & passed)) + ")")
    else:
        lines.append("fence publication: not shown (needs the frame readback and a memory-order probe)")
        verdict = verdict if verdict == 1 else max(verdict, 77)
    trapped = sorted({t for r in probes for t in r["trapped"]})
    single = [r for r in probes if r.get("rule") == "one"]
    extra = [r["probe"] for r in single if len(r["devices"]) != 1]
    elf_text = "; ".join(
        f"{r['label']} {'clean' if not r['reference'] and not r['undefined'] else 'links ' + ', '.join(r['reference'] + r['undefined'])}"
        for r in elf)
    if trapped:
        lines.append(f"no PC D3D12 calls: FAIL (called {', '.join(trapped)})")
        verdict = 1
    else:
        lines.append(f"no PC D3D12 calls: pass at run time ({len(probes)} processes with every "
                     f"vkd3d-proton export trapped; {len(single) - len(extra)} of {len(single)} probe processes made "
                     f"exactly one Vulkan device{': not ' + ', '.join(extra) if extra else ''}); "
                     f"ELF: {elf_text or 'not checked'}")
    summaries = [r for r in probes if r.get("summary") is not None]
    reported = sorted({r["summary"].get("device", "-") for r in summaries} - {"-"})
    for device in reported:
        lines.append(f"renderer's device line: {device}")
    if summaries:
        bad = [p for r in summaries for p in r["problems"] if p.startswith("renderer summary")]
        lines.append(f"renderer summary: {'FAIL (' + bad[0] + ')' if bad else 'pass'} "
                     f"({len(summaries)} of {len(probes)} processes wrote one)")
    else:
        lines.append("renderer summary: not written by this renderer build (VICTORY_VK_DIAG_FILE)")
    print("\n".join(lines))
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--record", help="the run's folder for checks.jsonl")
    sub = ap.add_subparsers(dest="command", required=True)
    sub.add_parser("card")
    p = sub.add_parser("probe")
    p.add_argument("log")
    p.add_argument("--label", required=True)
    p.add_argument("--devices", choices=("one", "some", "any"), default="one")
    p.add_argument("--diag")
    p.add_argument("--expect", choices=("clean", "refusal", "fatal", "any"), default="any")
    f = sub.add_parser("frames")
    f.add_argument("file")
    e = sub.add_parser("elf")
    e.add_argument("binary")
    e.add_argument("--label", required=True)
    e.add_argument("--hosts", default="vulkan")
    s = sub.add_parser("summary")
    s.add_argument("dir")
    s.add_argument("--passed", default="")
    args = ap.parse_args()
    return {"card": check_card, "probe": check_probe, "frames": check_frames, "elf": check_elf,
            "summary": check_summary}[args.command](args)


if __name__ == "__main__":
    sys.exit(main())
