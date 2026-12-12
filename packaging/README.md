# nativ64 for Linux, release build

A native Linux port of an Xbox Series title. It runs the title's own code as a Linux process,
with no Wine or Proton, from game files you supply. This folder holds no game files.

## Requirements

- The tarball needs glibc 2.44 or newer. `ldd --version` shows your version. The release's
  AppImage holds the same port with its own glibc, Python and PySide6, for older systems.
- Python 3.11 or newer for the launcher.
- PySide6 for the launcher window. Install it with the command for your distribution:
  - Arch/CachyOS: `sudo pacman -S pyside6`
  - Fedora: `sudo dnf install python3-pyside6`
  - Debian/Ubuntu: `sudo apt install python3-pyside6.qtwidgets`
  - Other distributions: `python3 -m pip install --user PySide6`

`./run.sh --self-check` reports whether PySide6 is present. The command line works without it.

## Quick start

You do not need `build.sh`. From this unpacked folder:

1. Run `./run.sh` to open the launcher. On **Play**, click **Choose game folder…** and select
   the folder containing `MicrosoftGame.config`.
2. Choose a profile for your card and screen, then **Load**. The default engine is **vkx** on
   GeForce RTX 50-series cards and **larp** elsewhere. A saved engine choice takes precedence.
   - **Prepare** (Settings > Advanced) builds the shader cache — optional, less first-run stutter.
   - **Saves** (Settings > Advanced) imports saves from a Wine prefix.
   - Graphics card, upscaler, render scale and frame cap are under **Settings**.
   - Press **Play**.

   Optionally run `./run.sh --self-check` first: it checks the package without reading game
   files and lists the cards it found. One vendor is enough. Leave `card_nvidia` and `card_amd`
   unset unless you have several cards from the same vendor.

A cold start can take several minutes while shaders and pipelines build, and the title takes
no input until that is done. Under vkx a corner indicator shows shaders building and F9 steps
the performance overlay; under larp F9 shows the performance panel and F10 opens larp's
settings menu. See GUIDE.md's [Two engines](GUIDE.md#two-engines).

The launcher keeps settings in `~/.config/nativ64-launcher/`, run logs and caches in
`~/.local/state/nativ64-launcher/` and saves in `~/.local/share/nativ64/`.

## Reporting a problem

For vkx, load `vkx diagnostics` to enable GPU memory checks, full breadcrumbs, frame timing
and the hang watcher. For larp, load `NVIDIA diagnostics` or `AMD diagnostics`.
See [Reporting a problem](GUIDE.md#reporting-a-problem).
`./run.sh --zip-logs` packs the newest run's logs for a bug report. `./run.sh --help` lists
every option.

## What is in here

- `nativ64/target/larp/release/nativ64-run`: the loader with the larp and vkx renderers, and
  `nativ64/target/larp-diag/` the same with larp's diagnostics
- `lib/vkd3d/`: vkd3d-proton builds; `lib/dxil-spirv/`, `lib/dxc/`: dxil-spirv and the DirectX
  Shader Compiler library; `lib/deps/`: the C++ runtime it was built with, used only when the
  system's is older (`NATIV64_SYSTEM_LIBS=0` or `1` forces one or the other)
- `lib/fsr4/`: the FSR 4 (experimental) sidecar, models and shaders. AMD FSR presets use
  it by default and fall back to FSR 3.1. Choose FSR 3.1 directly to skip the sidecar.
- `nativ64/target/shader-replace/`: larp's replacement shaders, compiled
- `lib/vkx-shaders/`: the donated renderer's custom shader pack (vkx **Shaders = Custom**)
- `lib/dlss-nr/`: drop-in folder for your own `nvngx_dlssnr.dll` (DLSS 5 neural rendering; not
  bundled — NVIDIA's binary, no redistribution licence). See GUIDE.md.
- `nativ64/launcher/`: the launcher; `scripts/run-title.sh`: what it starts
- `LICENSE`, `LICENSES.md`, `licenses/`: the licences. NGX has separate NVIDIA terms.

See `GUIDE.md` for display, input and save settings. The sources and build scripts are in the repository.
