#!/usr/bin/env bash
# Runs the port from this folder (the release, or build/stage of a source build).
#
#   ./run.sh                        open the launcher's window
#   ./run.sh --self-check           check the files, libraries and tools; needs no game files
#   ./run.sh --check --game-dir DIR the windowless import check: loads the game's executable,
#                                   runs none of it, opens no window
#   ./run.sh [launcher options]     anything else goes to the launcher, for example
#                                   --game-dir DIR, --load-preset "NVIDIA 1080p DLSS", --play,
#                                   --prepare, --print-env (./run.sh --help lists them)
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
launcher="$here/nativ64/launcher/nativ64-launcher"

# What the launcher and the run script find here (each only when not set already).
export NATIV64_RUN_TITLE=${NATIV64_RUN_TITLE:-$here/scripts/run-title.sh}
export NATIV64_VKD3D_ROOT=${NATIV64_VKD3D_ROOT:-$here/lib/vkd3d}
export LARP_SHADER_REPLACE=${LARP_SHADER_REPLACE:-$here/nativ64/target/shader-replace}
export LARP_DXCOMPILER=${LARP_DXCOMPILER:-$here/lib/dxc/libdxcompiler.so}

export LARP_FSR4_LIBRARY=${LARP_FSR4_LIBRARY:-$here/lib/fsr4/liblarp_fsr4.so}
if [[ -d $here/lib/fsr4/assets ]]; then
    export LARP_FSR4_ASSETS=${LARP_FSR4_ASSETS:-$here/lib/fsr4/assets}
fi

# The launcher's card names: the first NVIDIA and the first AMD card by PCI vendor, each named
# by the part of its pci.ids name that its Vulkan name holds too ("GeForce RTX 4080",
# "Radeon RX 7900 XT"), else "NVIDIA" or "AMD". config.toml's card_nvidia and card_amd win.
detect_cards() {
    python3 -I - <<'PY'
import re
from pathlib import Path
ids = ""
for f in ("/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids", "/usr/share/pci.ids"):
    try:
        ids = Path(f).read_text(encoding="utf-8", errors="replace")
        break
    except OSError:
        pass
def device_name(vendor, device):
    m = re.search(rf"^{vendor:04x}  .*?\n((?:[\t#].*\n)*)", ids, re.M)
    d = m and re.search(rf"^\t{device:04x}  (.*)$", m.group(1), re.M)
    return d.group(1) if d else ""
found = {}
for node in sorted(Path("/sys/class/drm").glob("renderD*")):
    try:
        vendor = int((node / "device/vendor").read_text(), 16)
        device = int((node / "device/device").read_text(), 16)
    except (OSError, ValueError):
        continue
    card = {0x10DE: "nvidia", 0x1002: "amd"}.get(vendor)
    if not card or card in found:
        continue
    m = re.search(r"\[([^\]]+)\]", device_name(vendor, device))
    found[card] = m.group(1).split("/")[0].strip() if m else ("NVIDIA" if card == "nvidia" else "AMD")
for card, name in found.items():
    print(card, name)
PY
}
detected_nvidia= detected_amd=
while read -r card name; do
    case $card in
        nvidia) detected_nvidia=$name; export NATIV64_CARD_NVIDIA=${NATIV64_CARD_NVIDIA:-$name} ;;
        amd) detected_amd=$name; export NATIV64_CARD_AMD=${NATIV64_CARD_AMD:-$name} ;;
    esac
done < <(command -v python3 >/dev/null && detect_cards 2>/dev/null || true)

ok=0 bad=0
pass() { printf '  ok    %s\n' "$*"; ok=$((ok + 1)); }
fail() { printf '  FAIL  %s\n' "$*"; bad=$((bad + 1)); }
note() { printf '  note  %s\n' "$*"; }

# ldd_clean <file>: every library the file needs is found (with the release's own copies).
ldd_clean() {
    local out
    out=$(LD_LIBRARY_PATH="$here/lib/deps:$here/lib/dxc:$here/lib/dxil-spirv${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" ldd "$1" 2>&1) || {
        fail "$(basename -- "$1"): cannot inspect ELF dependencies: $out"
        return
    }
    # ldd includes transitive dependencies. Neither runner may require X libraries
    # at process startup; the X11 backend loads libxcb only when selected.
    if [[ ${1##*/} == nativ64-run ]] && grep -Eq '^[[:space:]]*([^[:space:]]*/)?lib(X11|xcb|Xi)[.-]' <<<"$out"; then
        fail "$(basename -- "$1"): X11 libraries in startup dependency closure"
        return
    fi
    if grep -q 'not found' <<<"$out"; then
        fail "$(basename -- "$1"): $(grep 'not found' <<<"$out" | awk '{print $1}' | tr '\n' ' ')not found"
        return
    fi
    pass "$(realpath --relative-to="$here" "$1"): its libraries are found"
}

self_check() {
    echo "Checking $here (no game files are read)"
    local bin
    for bin in nativ64/target/larp/release/nativ64-run nativ64/target/larp-diag/release/nativ64-run; do
        [[ -e $here/$bin ]] || { [[ $bin == */larp/* ]] && fail "$bin is missing"; continue; }
        ldd_clean "$here/$bin"
        # With no executable named it prints its usage and exits 64: it starts, nothing more.
        local out code=0
        out=$(env -u WAYLAND_DISPLAY -u DISPLAY "$here/$bin" 2>&1) || code=$?
        if [[ $code == 64 && $out == *usage:* ]]; then pass "$bin starts"; else fail "$bin did not start (exit $code): $out"; fi
    done
    local lib
    for lib in "$here"/lib/vkd3d/prefix-*/lib/*.so "$here"/lib/dxc/*.so "$here"/lib/dxil-spirv/*.so; do
        [[ -e $lib ]] && ldd_clean "$lib"
    done
    [[ -f $NATIV64_VKD3D_ROOT/prefix-diag2/lib/libvkd3d-proton-d3d12core.so ]] \
        && pass "vkd3d-proton: $(cd "$NATIV64_VKD3D_ROOT" && ls -d prefix-* | tr '\n' ' ')" \
        || fail "no vkd3d-proton prefix-diag2 in $NATIV64_VKD3D_ROOT"
    [[ -f $LARP_DXCOMPILER ]] && pass "DirectX Shader Compiler library" || fail "no libdxcompiler.so at $LARP_DXCOMPILER"
    ldd_clean "$LARP_FSR4_LIBRARY"
    if [[ -d $here/lib/fsr4/assets ]]; then
        (cd "$here/lib/fsr4/assets" && sha256sum --quiet -c ../assets.sha256) \
            && pass "bundled model and shader checksums" || fail "damaged model assets"
    else
        note "no bundled model assets; native FSR 3.1 remains available"
    fi
    local n
    n=$(find "$LARP_SHADER_REPLACE" -name '*.dxil' 2>/dev/null | wc -l)
    [[ $n -gt 0 ]] && pass "larp's replacement shaders: $n compiled" || fail "no compiled replacement shaders in $LARP_SHADER_REPLACE"
    # glibc: the newest version the binaries ask for, against this system's.
    if [[ -f $here/BUILD-INFO ]]; then
        local need have
        need=$(sed -n 's/^glibc needed: \([0-9.]*\).*/\1/p' "$here/BUILD-INFO")
        have=$(ldd --version 2>/dev/null | head -n 1 | grep -o '[0-9]\+\.[0-9]\+$' || true)
        if [[ -n $need && -n $have ]]; then
            printf '%s\n%s\n' "$need" "$have" | sort -V -C && pass "glibc $have (needs $need)" || fail "glibc $have is older than the $need the binaries need: build from source"
        fi
    fi
    # The system's side: the Vulkan loader and a driver, display libraries, systemd's user scopes.
    local cache
    cache=$(ldconfig -p 2>/dev/null || /sbin/ldconfig -p 2>/dev/null || true)
    if grep -q 'libvulkan\.so\.1 ' <<<"$cache"; then pass "Vulkan loader (libvulkan.so.1)"; else fail "no Vulkan loader (libvulkan.so.1): install vulkan-icd-loader / libvulkan1"; fi
    if compgen -G '/usr/share/vulkan/icd.d/*.json' >/dev/null || compgen -G '/etc/vulkan/icd.d/*.json' >/dev/null; then
        pass "Vulkan drivers: $(ls /usr/share/vulkan/icd.d/ /etc/vulkan/icd.d/ 2>/dev/null | grep '\.json$' | tr '\n' ' ')"
    else
        fail "no Vulkan driver manifest in /usr/share/vulkan/icd.d or /etc/vulkan/icd.d"
    fi
    if grep -q 'libwayland-client\.so\.0 ' <<<"$cache"; then pass "Wayland client library"; else note "no libwayland-client.so.0 for Wayland"; fi
    if grep -q 'libxcb\.so\.1 ' <<<"$cache"; then pass "X11 client library"; else note "no libxcb.so.1 for X11"; fi
    if [[ -n ${WAYLAND_DISPLAY:-} || -n ${DISPLAY:-} ]]; then
        pass "graphical display configured (Wayland or X11)"
    else
        note "no graphical display configured: play needs Wayland or X11 unless explicitly headless"
    fi
    [[ -z $detected_nvidia ]] || pass "Detected NVIDIA card: $detected_nvidia"
    [[ -z $detected_amd ]] || pass "Detected AMD card: $detected_amd"
    if [[ -z $detected_nvidia && -z $detected_amd ]]; then
        note "No NVIDIA or AMD render node detected. Check your graphics driver."
    else
        note "One vendor is enough. Select your card under Settings > Graphics card."
    fi
    command -v systemd-run >/dev/null && pass "systemd-run (memory bound of a run)" || note "no systemd-run: runs are not memory bounded"
    # The launcher, in a throwaway configuration so that nothing of the user's is touched.
    if command -v python3 >/dev/null && python3 -c 'import sys; sys.exit(sys.version_info < (3, 11))'; then
        pass "$(python3 --version)"
        local tmp
        tmp=$(mktemp -d)
        if XDG_CONFIG_HOME="$tmp/config" XDG_STATE_HOME="$tmp/state" XDG_DATA_HOME="$tmp/data" \
                python3 "$launcher" --presets >"$tmp/presets.txt" 2>&1; then
            pass "launcher: $(grep -c . "$tmp/presets.txt") presets and profiles ($(grep -o '^larp [A-Z]*' "$tmp/presets.txt" | tr '\n' ',' | sed 's/,$//'))"
        else
            fail "the launcher does not start: $(tail -n 3 "$tmp/presets.txt")"
        fi
        rm -rf "$tmp"
        python3 -c 'import PySide6' 2>/dev/null && pass "PySide6 (the launcher's window)" ||
            note "no PySide6: the launcher's window needs it; its command line works without it." \
                 "Arch/CachyOS: sudo pacman -S pyside6; Fedora: sudo dnf install python3-pyside6;" \
                 "Debian/Ubuntu: sudo apt install python3-pyside6.qtwidgets; other distributions: python3 -m pip install --user PySide6"
    else
        fail "python3 3.11 or later is needed for the launcher"
    fi
    echo "$ok passed, $bad failed"
    [[ $bad == 0 ]]
}

case ${1:-} in
    --self-check) self_check; exit ;;
    -h|--help) sed -n '2,10p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; echo; exec python3 "$launcher" --help ;;
esac
# The edition's add-on ids ship beside this script. Seed the launcher's config with them once
# so the offline store reports them owned; an existing file is never touched. "Base game only"
# under Settings > Advanced > Add-ons turns them off.
config=${XDG_CONFIG_HOME:-$HOME/.config}/nativ64-launcher
if [[ ! -e $config/owned-addons.txt && -f $here/owned-addons.txt ]]; then
    mkdir -p "$config"
    cp "$here/owned-addons.txt" "$config/owned-addons.txt"
fi
exec python3 "$launcher" "$@"
